//! 本地浏览器桥接服务（Route 4）与方式 A 引导安装精灵（仅监听 127.0.0.1，未启用零开销）

use std::collections::VecDeque;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use windows::core::{w, HSTRING};
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::audio::{VocalFrame, VOCAL_RING_CAPACITY};
use crate::clipboard::write_system_clipboard_text;
use super::align::{is_valid_youtube_video_id, write_file_atomic};
use super::scoring::to_simplified_chinese;

pub const DEFAULT_BRIDGE_PORT: u16 = 29876;
pub const BRIDGE_CONNECTED_TTL: Duration = Duration::from_secs(8);

const MAX_HEADER_BYTES: usize = 8 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024;
const READ_HEAD_TIMEOUT: Duration = Duration::from_millis(350);
const IO_TIMEOUT: Duration = Duration::from_millis(1200);
const WAKE_CONNECT_TIMEOUT: Duration = Duration::from_millis(200);
const WORKER_STACK_BYTES: usize = 256 * 1024;
const MAX_DURATION_SECS: f64 = 7.0 * 86400.0;
const MAX_PAGE_LYRICS: usize = 256;
const MAX_TRACKED_TABS: usize = 6;
const MAX_VOCAL_FRAMES_PER_EVENT: usize = 40;
const SEEK_AUDIO_DROP_MS: u64 = 450;

const EXT_MANIFEST_JSON: &str = include_str!("../../assets/browser_extension/manifest.json");
const EXT_CONTENT_JS: &str = include_str!("../../assets/browser_extension/content.js");
const EXT_BACKGROUND_JS: &str = include_str!("../../assets/browser_extension/background.js");
const EXT_OFFSCREEN_HTML: &str = include_str!("../../assets/browser_extension/offscreen.html");
const EXT_OFFSCREEN_JS: &str = include_str!("../../assets/browser_extension/offscreen.js");

static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 供 60fps 热循环零堆分配读取的标量时间轴快照
#[derive(Debug, Clone, Copy)]
pub struct BridgeTimelineSample {
    pub received_at: Instant,
    pub tab_id: Option<u64>,
    pub seeking: bool,
    pub buffering: bool,
    pub seek_seq: u64,
    pub captured_at_ms: u64,
    pub current_time: f64,
    pub duration: f64,
    pub playback_rate: f64,
    pub paused: bool,
    pub page_lyrics_version: u64,
}

/// 浏览器扩展上报的最新播放状态与页内歌词快照
#[derive(Debug, Clone)]
pub struct BrowserBridgeSnapshot {
    pub received_at: Instant,
    pub tab_id: Option<u64>,
    pub pinned: bool,
    pub seeking: bool,
    pub buffering: bool,
    pub seek_seq: u64,
    pub has_tab_audio: bool,
    pub captured_at_ms: u64,
    pub url: String,
    pub media_uid: Option<String>,
    pub domain: String,
    pub title: String,
    pub norm_title: String,
    pub norm_title_segs: Vec<String>,
    pub current_time: f64,
    pub duration: f64,
    pub playback_rate: f64,
    pub paused: bool,
    pub is_ad: bool,
    pub page_lyrics: Vec<(f64, String)>,
    pub page_lyrics_version: u64,
}

impl BrowserBridgeSnapshot {
    /// 仅当域名属于 YouTube 且 ID 符合 11 位规范时返回 video_id（防 B 站 9 位 av 误打 YouTube API）
    pub fn youtube_video_id(&self) -> Option<&str> {
        let host = self.domain.trim().to_ascii_lowercase();
        let host = host.strip_prefix("www.").unwrap_or(&host);
        let is_yt = matches!(host, "youtube.com" | "m.youtube.com" | "music.youtube.com" | "youtu.be" | "youtube-nocookie.com");
        self.media_uid.as_deref().filter(|id| is_yt && is_valid_youtube_video_id(id))
    }

    fn to_timeline_sample(&self) -> BridgeTimelineSample {
        BridgeTimelineSample {
            received_at: self.received_at,
            tab_id: self.tab_id,
            seeking: self.seeking,
            buffering: self.buffering,
            seek_seq: self.seek_seq,
            captured_at_ms: self.captured_at_ms,
            current_time: self.current_time,
            duration: self.duration,
            playback_rate: self.playback_rate,
            paused: self.paused,
            page_lyrics_version: self.page_lyrics_version,
        }
    }
}

/// 方式 A 安装精灵执行结果
#[derive(Debug, Clone)]
pub struct ExtensionInstallOutcome {
    pub dir_path: String,
    pub clipboard_copied: bool,
    pub browser_opened: bool,
    pub folder_opened: bool,
    pub browser_name: String,
}

#[derive(Default)]
struct BridgeSharedState {
    tabs: Vec<BrowserBridgeSnapshot>,
    last_valid_at: Option<Instant>,
    page_lyrics_seq: u64,
    tab_vocal_ring: VecDeque<VocalFrame>,
    tab_vocal_tab_id: Option<u64>,
    tab_vocal_updated_at: Option<Instant>,
    tab_audio_track_key: String,
    tab_audio_seek_seq: u64,
    tab_audio_drop_until_ms: u64,
}

enum ParsedBridgeEvent {
    Snapshot {
        snapshot: BrowserBridgeSnapshot,
        page_lyrics_provided: bool,
        vocal_frames: Vec<VocalFrame>,
    },
    Action {
        action: BridgeControlAction,
        tab_id: Option<u64>,
    },
}

enum BridgeControlAction {
    Unpin,
    TabRemoved,
}

struct RunningBridge {
    requested_port: u16,
    bound_addr: SocketAddr,
    token: String,
    stop_flag: Arc<AtomicBool>,
    shared: Arc<Mutex<BridgeSharedState>>,
    worker: Option<JoinHandle<()>>,
}

/// 可选本地 HTTP Bridge 服务控制器（未启用时零线程、零端口、零内存开销）
#[derive(Default)]
pub struct BrowserBridgeServer {
    running: Option<RunningBridge>,
}

impl BrowserBridgeServer {
    pub fn new() -> Self {
        Self { running: None }
    }

    #[cfg(test)]
    pub fn start(port: u16, token: String) -> Self {
        let mut s = Self::new();
        s.start_inner(port, token);
        s
    }

    pub fn stop(&mut self) {
        let Some(mut running) = self.running.take() else { return };
        running.stop_flag.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(&running.bound_addr, WAKE_CONNECT_TIMEOUT);
        if let Some(worker) = running.worker.take() {
            let _ = worker.join();
        }
        if let Ok(mut g) = running.shared.lock() {
            *g = BridgeSharedState::default();
        }
        crate::logger::info("BRIDGE", "Browser bridge stopped");
    }

    pub fn set_enabled(&mut self, enabled: bool, port: u16, token: &str) {
        let effective_port = if port == 0 { DEFAULT_BRIDGE_PORT } else { port };
        let trimmed = token.trim();
        if !enabled || trimmed.is_empty() {
            self.stop();
            return;
        }
        if self.running.as_ref().is_some_and(|r| r.requested_port == effective_port && r.token == trimmed) {
            return;
        }
        self.stop();
        self.start_inner(effective_port, trimmed.to_string());
    }

    /// 单遍扫描多标签页槽位：优先命中 pinned 分页，其次按匹配完整度分数与最近更新时间择优
    fn find_best_matching_tab<'a, F>(tabs: &'a [BrowserBridgeSnapshot], max_age: Duration, scorer: F) -> Option<&'a BrowserBridgeSnapshot>
    where
        F: Fn(&BrowserBridgeSnapshot) -> u8,
    {
        let mut best: Option<(u8, &'a BrowserBridgeSnapshot)> = None;
        for snap in tabs {
            if snap.received_at.elapsed() > max_age {
                continue;
            }
            let score = scorer(snap);
            if score == 0 {
                continue;
            }
            if best.is_none_or(|(bs, b)| (snap.pinned, score, snap.received_at) > (b.pinned, bs, b.received_at)) {
                best = Some((score, snap));
            }
        }
        best.map(|(_, s)| s)
    }

    /// 供 60fps 热循环调用的零堆分配标量时间轴查询
    pub fn latest_matching_timeline<F>(&self, max_age: Duration, scorer: F) -> Option<BridgeTimelineSample>
    where
        F: Fn(&BrowserBridgeSnapshot) -> u8,
    {
        if max_age.is_zero() {
            return None;
        }
        let guard = self.running.as_ref()?.shared.lock().ok()?;
        Self::find_best_matching_tab(&guard.tabs, max_age, scorer).map(BrowserBridgeSnapshot::to_timeline_sample)
    }

    /// 仅在 pinned 分页或匹配当前曲目的分页上报播放中广告时返回 true（禁止读取全局 latest）
    pub fn latest_matching_ad_state<F>(&self, max_age: Duration, matcher: F) -> bool
    where
        F: Fn(&BrowserBridgeSnapshot) -> bool,
    {
        if max_age.is_zero() {
            return false;
        }
        let Some(guard) = self.running.as_ref().and_then(|r| r.shared.lock().ok()) else {
            return false;
        };
        guard
            .tabs
            .iter()
            .any(|s| s.received_at.elapsed() <= max_age && s.is_ad && !s.paused && (s.pinned || matcher(s)))
    }

    /// 优先返回已锁定的单标签页快照；否则单遍扫描多标签页槽位按完整度匹配目标曲目
    pub fn latest_matching_snapshot<F>(&self, max_age: Duration, scorer: F) -> Option<BrowserBridgeSnapshot>
    where
        F: Fn(&BrowserBridgeSnapshot) -> u8,
    {
        if max_age.is_zero() {
            return None;
        }
        let guard = self.running.as_ref()?.shared.lock().ok()?;
        Self::find_best_matching_tab(&guard.tabs, max_age, scorer).cloned()
    }

    /// 检查指定标签页在 max_age 内是否有新鲜纯净音频帧（避免热路径无谓 Vec 克隆）
    pub fn has_fresh_tab_vocal_frames(&self, max_age: Duration, tab_id: Option<u64>) -> bool {
        if max_age.is_zero() || tab_id.is_none() {
            return false;
        }
        let Some(guard) = self.running.as_ref().and_then(|r| r.shared.lock().ok()) else {
            return false;
        };
        guard.tab_vocal_tab_id == tab_id
            && guard.tab_vocal_updated_at.is_some_and(|t| t.elapsed() <= max_age)
            && !guard.tab_vocal_ring.is_empty()
    }

    /// 读取绑定到指定 tab_id 的扩展单标签页纯净音频环形缓冲，防止跨标签页音频串歌
    pub fn snapshot_tab_vocal_frames(&self, max_age: Duration, tab_id: Option<u64>) -> Option<Vec<VocalFrame>> {
        if max_age.is_zero() || tab_id.is_none() {
            return None;
        }
        let guard = self.running.as_ref()?.shared.lock().ok()?;
        if guard.tab_vocal_tab_id != tab_id {
            return None;
        }
        let updated = guard.tab_vocal_updated_at?;
        if updated.elapsed() > max_age || guard.tab_vocal_ring.is_empty() {
            return None;
        }
        Some(guard.tab_vocal_ring.iter().copied().collect())
    }

    pub fn clear_tab_vocal_frames(&self) {
        if let Some(running) = self.running.as_ref() {
            if let Ok(mut g) = running.shared.lock() {
                g.tab_vocal_ring.clear();
                g.tab_vocal_updated_at = None;
                // 灵动岛主动拖动进度条时同步推进丢帧冷却，阻挡在途旧音频帧回灌
                let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
                if now_ms > 0 {
                    g.tab_audio_drop_until_ms = g.tab_audio_drop_until_ms.max(now_ms.saturating_add(SEEK_AUDIO_DROP_MS));
                }
            }
        }
    }

    pub fn is_connected(&self) -> bool {
        self.running
            .as_ref()
            .and_then(|r| r.shared.lock().ok())
            .and_then(|g| g.last_valid_at)
            .is_some_and(|t| t.elapsed() <= BRIDGE_CONNECTED_TTL)
    }

    fn start_inner(&mut self, port: u16, token: String) {
        let trimmed = token.trim().to_string();
        if trimmed.is_empty() {
            crate::logger::warn("BRIDGE", "Refusing to start browser bridge with empty token");
            return;
        }
        let bind_addr = SocketAddr::from(([127, 0, 0, 1], port));
        let listener = match TcpListener::bind(bind_addr) {
            Ok(l) => l,
            Err(err) => {
                crate::logger::warn("BRIDGE", &format!("Failed to bind 127.0.0.1:{port}: {err}"));
                return;
            }
        };
        let bound_addr = listener.local_addr().unwrap_or(bind_addr);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(BridgeSharedState::default()));
        let (w_stop, w_shared, w_tok) = (Arc::clone(&stop_flag), Arc::clone(&shared), trimmed.clone());

        match thread::Builder::new()
            .name("wac-browser-bridge".into())
            .stack_size(WORKER_STACK_BYTES)
            .spawn(move || {
                crate::logger::ensure_thread_stack_guarantee();
                run_bridge_loop(listener, w_stop, w_shared, w_tok);
            }) {
            Ok(worker) => {
                crate::logger::info("BRIDGE", &format!("Browser bridge listening on {bound_addr}"));
                self.running = Some(RunningBridge {
                    requested_port: port,
                    bound_addr,
                    token: trimmed,
                    stop_flag,
                    shared,
                    worker: Some(worker),
                });
            }
            Err(err) => crate::logger::warn("BRIDGE", &format!("Failed to spawn browser bridge thread: {err}")),
        }
    }
}

impl Drop for BrowserBridgeServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 若已有非空 token 则沿用，否则生成 32 位小写十六进制随机 token
pub fn ensure_bridge_token(existing: &str) -> String {
    let trimmed = existing.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    let bytes = generate_random_16_bytes();
    let mut hex = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// 方式 A 安装精灵：写入扩展文件、复制目录路径、打开 Chromium 扩展页与资源管理器
pub fn install_browser_extension_guided(port: u16, token: &str) -> Result<ExtensionInstallOutcome, String> {
    let effective_port = if port == 0 { DEFAULT_BRIDGE_PORT } else { port };
    let files = render_extension_files(effective_port, token)?;
    let dir = default_extension_install_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("无法创建扩展目录 {}: {e}", dir.display()))?;
    for (name, content) in files {
        write_file_atomic(&dir.join(name), content.as_bytes()).map_err(|e| format!("写入 {name} 失败: {e}"))?;
    }

    let dir_path = dir.to_string_lossy().into_owned();
    let clipboard_copied = write_system_clipboard_text(&dir_path);
    let (browser_opened, browser_name) = open_chromium_extensions_page();
    let folder_opened = open_folder_in_explorer(&dir_path);
    crate::logger::info(
        "BRIDGE",
        &format!("Extension installed to '{dir_path}' (clipboard={clipboard_copied}, browser='{browser_name}':{browser_opened}, explorer={folder_opened})"),
    );
    Ok(ExtensionInstallOutcome { dir_path, clipboard_copied, browser_opened, folder_opened, browser_name })
}

// ---------------------------------------------------------------------------
// 后台事件循环与最小安全 HTTP/1.1 解析器
// ---------------------------------------------------------------------------

fn run_bridge_loop(
    listener: TcpListener,
    stop_flag: Arc<AtomicBool>,
    shared: Arc<Mutex<BridgeSharedState>>,
    expected_token: String,
) {
    // 在 accept 循环外复用单个请求头缓冲，省去每 650ms 一次的堆分配
    let mut req_buf = Vec::with_capacity(2048);
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                if stop_flag.load(Ordering::Acquire) {
                    break;
                }
                // 缩短读头超时，防止浏览器 preconnect 空连接长时间阻塞单线程监听器
                let _ = stream.set_read_timeout(Some(READ_HEAD_TIMEOUT));
                let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
                let connected = shared
                    .lock()
                    .ok()
                    .and_then(|g| g.last_valid_at)
                    .is_some_and(|t| t.elapsed() <= BRIDGE_CONNECTED_TTL);
                let (resp, parsed) = handle_http_request_with_buf(&mut stream, &expected_token, connected, &mut req_buf);
                if let Some(ev) = parsed {
                    if let Ok(mut g) = shared.lock() {
                        ingest_bridge_event(&mut g, ev);
                    }
                }
                let _ = write_http_response(&mut stream, &resp);
            }
            Err(err) => {
                if stop_flag.load(Ordering::Acquire) {
                    break;
                }
                let delay = if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) { 20 } else { 50 };
                thread::sleep(Duration::from_millis(delay));
            }
        }
    }
}

fn strip_url_query(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

fn clear_tab_vocal_state(state: &mut BridgeSharedState) {
    state.tab_vocal_ring.clear();
    state.tab_vocal_tab_id = None;
    state.tab_vocal_updated_at = None;
    state.tab_audio_track_key.clear();
    state.tab_audio_seek_seq = 0;
    state.tab_audio_drop_until_ms = 0;
}

fn ingest_bridge_event(state: &mut BridgeSharedState, ev: ParsedBridgeEvent) {
    let now = Instant::now();
    state.last_valid_at = Some(now);

    match ev {
        ParsedBridgeEvent::Action { action, tab_id } => {
            match action {
                BridgeControlAction::Unpin => {
                    for slot in &mut state.tabs {
                        if tab_id.is_none() || slot.tab_id == tab_id {
                            slot.pinned = false;
                            slot.has_tab_audio = false;
                        }
                    }
                    if tab_id.is_none() || state.tab_vocal_tab_id == tab_id {
                        clear_tab_vocal_state(state);
                    }
                }
                BridgeControlAction::TabRemoved => {
                    if let Some(tid) = tab_id {
                        state.tabs.retain(|s| s.tab_id != Some(tid));
                        if state.tab_vocal_tab_id == Some(tid) {
                            clear_tab_vocal_state(state);
                        }
                    }
                }
            }
        }
        ParsedBridgeEvent::Snapshot { mut snapshot, page_lyrics_provided, vocal_frames } => {
            // 仅在启用单页音频时构建 audio_key（纳入 url 去 query 防缺 media_uid 撞键），暂停/缓冲一并推进冷却窗
            if snapshot.has_tab_audio {
                let audio_key = format!(
                    "{:?}|{}|{}|{}",
                    snapshot.tab_id,
                    snapshot.media_uid.as_deref().unwrap_or(""),
                    strip_url_query(&snapshot.url),
                    snapshot.title
                );
                let first_bind = state.tab_vocal_tab_id.is_none();
                let tab_or_track_changed = state.tab_vocal_tab_id != snapshot.tab_id || audio_key != state.tab_audio_track_key;
                let seek_changed = snapshot.seeking || (!first_bind && snapshot.seek_seq != state.tab_audio_seek_seq);
                let interrupted = (!first_bind && tab_or_track_changed) || seek_changed || snapshot.paused || snapshot.buffering;
                if first_bind || interrupted {
                    state.tab_vocal_ring.clear();
                    state.tab_vocal_updated_at = None;
                    state.tab_vocal_tab_id = snapshot.tab_id;
                    state.tab_audio_track_key = audio_key;
                    state.tab_audio_seek_seq = snapshot.seek_seq;
                }
                if interrupted {
                    if snapshot.captured_at_ms > 0 {
                        state.tab_audio_drop_until_ms = state
                            .tab_audio_drop_until_ms
                            .max(snapshot.captured_at_ms.saturating_add(SEEK_AUDIO_DROP_MS));
                    }
                } else if !vocal_frames.is_empty() {
                    let drop_until = state.tab_audio_drop_until_ms;
                    let mut pushed = false;
                    for frame in vocal_frames {
                        if frame.timestamp_ms < drop_until {
                            continue;
                        }
                        if state.tab_vocal_ring.len() >= VOCAL_RING_CAPACITY {
                            state.tab_vocal_ring.pop_front();
                        }
                        state.tab_vocal_ring.push_back(frame);
                        pushed = true;
                    }
                    if pushed {
                        state.tab_vocal_updated_at = Some(snapshot.received_at);
                    }
                }
            } else if snapshot.pinned || (state.tab_vocal_tab_id.is_some() && state.tab_vocal_tab_id == snapshot.tab_id) {
                clear_tab_vocal_state(state);
            }

            if snapshot.pinned {
                for other in &mut state.tabs {
                    if other.tab_id != snapshot.tab_id {
                        other.pinned = false;
                    }
                }
            }
            if let Some(slot) = state.tabs.iter_mut().find(|s| match (s.tab_id, snapshot.tab_id) {
                (Some(a), Some(b)) => a == b,
                _ => !snapshot.url.is_empty() && strip_url_query(&s.url) == strip_url_query(&snapshot.url),
            }) {
                // 心跳省略 pageLyrics 时按 media_uid 或去 query 路径判同曲，避免 YouTube 动态改 &t=/&index= 洗白歌词
                let same_track = slot.title == snapshot.title
                    && match (&slot.media_uid, &snapshot.media_uid) {
                        (Some(a), Some(b)) => a == b,
                        (None, None) => strip_url_query(&slot.url) == strip_url_query(&snapshot.url),
                        _ => false,
                    };
                if !page_lyrics_provided && same_track {
                    snapshot.page_lyrics = std::mem::take(&mut slot.page_lyrics);
                    snapshot.page_lyrics_version = slot.page_lyrics_version;
                } else if page_lyrics_provided && !snapshot.page_lyrics.is_empty() {
                    if same_track && slot.page_lyrics == snapshot.page_lyrics {
                        snapshot.page_lyrics_version = slot.page_lyrics_version;
                    } else {
                        state.page_lyrics_seq = state.page_lyrics_seq.wrapping_add(1).max(1);
                        snapshot.page_lyrics_version = state.page_lyrics_seq;
                    }
                }
                *slot = snapshot;
            } else {
                if page_lyrics_provided && !snapshot.page_lyrics.is_empty() {
                    state.page_lyrics_seq = state.page_lyrics_seq.wrapping_add(1).max(1);
                    snapshot.page_lyrics_version = state.page_lyrics_seq;
                }
                if state.tabs.len() >= MAX_TRACKED_TABS {
                    if let Some((oldest_idx, _)) = state.tabs.iter().enumerate().min_by_key(|(_, s)| s.received_at) {
                        state.tabs.remove(oldest_idx);
                    }
                }
                state.tabs.push(snapshot);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HttpResponse {
    status_code: u16,
    reason: &'static str,
    body: &'static str,
}

const fn json_resp(status_code: u16, reason: &'static str, body: &'static str) -> (HttpResponse, Option<ParsedBridgeEvent>) {
    (HttpResponse { status_code, reason, body }, None)
}

fn write_http_response<W: Write>(writer: &mut W, resp: &HttpResponse) -> io::Result<()> {
    // 移除通配 CORS：MV3 背景脚本经 host_permissions 直连，防止任意网页探测本地端口
    let ct = if resp.body.is_empty() { "" } else { "Content-Type: application/json; charset=utf-8\r\n" };
    let head = format!(
        "HTTP/1.1 {} {}\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\
         Content-Length: {}\r\n{ct}\r\n",
        resp.status_code, resp.reason, resp.body.len()
    );
    writer.write_all(head.as_bytes())?;
    if !resp.body.is_empty() {
        writer.write_all(resp.body.as_bytes())?;
    }
    writer.flush()
}

#[cfg(test)]
fn handle_http_request<R: Read>(
    reader: &mut R,
    expected_token: &str,
    connected: bool,
) -> (HttpResponse, Option<ParsedBridgeEvent>) {
    let mut raw = Vec::with_capacity(1024);
    handle_http_request_with_buf(reader, expected_token, connected, &mut raw)
}

fn handle_http_request_with_buf<R: Read>(
    reader: &mut R,
    expected_token: &str,
    connected: bool,
    raw: &mut Vec<u8>,
) -> (HttpResponse, Option<ParsedBridgeEvent>) {
    raw.clear();
    if raw.capacity() > MAX_HEADER_BYTES + 4096 {
        raw.shrink_to(2048);
    }
    let mut chunk = [0u8; 4096];
    let head_deadline = Instant::now() + READ_HEAD_TIMEOUT;
    let header_end = loop {
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            if pos > MAX_HEADER_BYTES {
                return json_resp(400, "Bad Request", r#"{"error":"header_too_large"}"#);
            }
            break pos;
        }
        if raw.len() >= MAX_HEADER_BYTES {
            return json_resp(400, "Bad Request", r#"{"error":"header_too_large"}"#);
        }
        if Instant::now() >= head_deadline {
            return json_resp(408, "Request Timeout", r#"{"error":"header_timeout"}"#);
        }
        match reader.read(&mut chunk) {
            Ok(0) => return json_resp(400, "Bad Request", r#"{"error":"incomplete_request"}"#),
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(_) => return json_resp(400, "Bad Request", r#"{"error":"read_error"}"#),
        }
    };

    let Ok(head_str) = std::str::from_utf8(&raw[..header_end]) else {
        return json_resp(400, "Bad Request", r#"{"error":"invalid_utf8_header"}"#);
    };
    let mut lines = head_str.split("\r\n");
    let Some(req_line) = lines.next() else {
        return json_resp(400, "Bad Request", r#"{"error":"missing_request_line"}"#);
    };
    let mut parts = req_line.split_whitespace();
    let (Some(method), Some(raw_target), Some(version)) = (parts.next(), parts.next(), parts.next()) else {
        return json_resp(400, "Bad Request", r#"{"error":"malformed_request_line"}"#);
    };
    if !version.starts_with("HTTP/1.") {
        return json_resp(400, "Bad Request", r#"{"error":"unsupported_http_version"}"#);
    }
    let path = raw_target.split('?').next().unwrap_or(raw_target);

    let (mut content_length, mut token_header, mut is_chunked) = (None::<usize>, None::<&str>, false);
    for line in lines.filter(|l| !l.is_empty()) {
        let Some((name, val)) = line.split_once(':') else {
            return json_resp(400, "Bad Request", r#"{"error":"malformed_header"}"#);
        };
        let (name, val) = (name.trim(), val.trim());
        if name.eq_ignore_ascii_case("content-length") {
            let Ok(len) = val.parse::<usize>() else {
                return json_resp(400, "Bad Request", r#"{"error":"invalid_content_length"}"#);
            };
            content_length = Some(len);
        } else if name.eq_ignore_ascii_case("x-wacisland-token") {
            token_header = Some(val);
        } else if name.eq_ignore_ascii_case("transfer-encoding") && val.to_ascii_lowercase().contains("chunked") {
            is_chunked = true;
        }
    }

    match (method, path) {
        ("OPTIONS", "/event" | "/health") => json_resp(405, "Method Not Allowed", r#"{"error":"method_not_allowed"}"#),
        ("GET", "/health") => {
            if expected_token.is_empty()
                || !token_header.is_some_and(|t| constant_time_eq(t.as_bytes(), expected_token.as_bytes()))
            {
                return json_resp(401, "Unauthorized", r#"{"error":"unauthorized"}"#);
            }
            let body = if connected { r#"{"ok":true,"connected":true}"# } else { r#"{"ok":true,"connected":false}"# };
            json_resp(200, "OK", body)
        }
        ("POST", "/event") => {
            if is_chunked {
                return json_resp(411, "Length Required", r#"{"error":"chunked_unsupported"}"#);
            }
            let Some(body_len) = content_length else {
                return json_resp(411, "Length Required", r#"{"error":"missing_content_length"}"#);
            };
            if body_len > MAX_BODY_BYTES {
                return json_resp(413, "Payload Too Large", r#"{"error":"payload_too_large"}"#);
            }
            if expected_token.is_empty()
                || !token_header.is_some_and(|t| constant_time_eq(t.as_bytes(), expected_token.as_bytes()))
            {
                return json_resp(401, "Unauthorized", r#"{"error":"unauthorized"}"#);
            }

            let body_start = header_end + 4;
            let mut body = Vec::with_capacity(body_len);
            if let Some(rest) = raw.get(body_start..) {
                body.extend_from_slice(&rest[..rest.len().min(body_len)]);
            }
            while body.len() < body_len {
                let to_read = (body_len - body.len()).min(chunk.len());
                match reader.read(&mut chunk[..to_read]) {
                    Ok(0) => return json_resp(400, "Bad Request", r#"{"error":"truncated_body"}"#),
                    Ok(n) => body.extend_from_slice(&chunk[..n]),
                    Err(_) => return json_resp(400, "Bad Request", r#"{"error":"body_read_error"}"#),
                }
            }
            match parse_bridge_event_json(&body) {
                Ok(snap) => (HttpResponse { status_code: 200, reason: "OK", body: r#"{"ok":true}"# }, Some(snap)),
                Err(_) => json_resp(400, "Bad Request", r#"{"error":"invalid_json"}"#),
            }
        }
        (_, "/event" | "/health") => json_resp(405, "Method Not Allowed", r#"{"error":"method_not_allowed"}"#),
        _ => json_resp(404, "Not Found", r#"{"error":"not_found"}"#),
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (&x, &y)| acc | (x ^ y)) == 0
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawBridgeEvent {
    #[serde(default)] action: Option<String>,
    #[serde(default)] tab_id: Option<u64>,
    #[serde(default)] pinned: bool,
    #[serde(default)] seeking: bool,
    #[serde(default)] buffering: bool,
    #[serde(default)] seek_seq: u64,
    #[serde(default)] has_tab_audio: bool,
    #[serde(default)] captured_at_ms: Option<u64>,
    #[serde(default)] url: String,
    #[serde(default)] video_id: Option<String>,
    #[serde(default)] domain: String,
    #[serde(default)] title: String,
    #[serde(default)] current_time: f64,
    #[serde(default)] duration: f64,
    #[serde(default = "default_playback_rate")] playback_rate: f64,
    #[serde(default)] paused: bool,
    #[serde(default)] is_ad: bool,
    #[serde(default)] page_lyrics: Option<Vec<(f64, String)>>,
    #[serde(default)] vocal_frames: Vec<[f64; 5]>,
}

fn default_playback_rate() -> f64 { 1.0 }

pub(crate) fn normalize_bridge_match_title(raw: &str) -> String {
    to_simplified_chinese(raw.trim())
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

pub(crate) fn is_generic_bridge_title_seg(seg: &str) -> bool {
    const STOPWORDS: &[&str] = &[
        "officialmv", "officialmusicvideo", "officialvideo", "officialaudio", "musicvideo",
        "lyricvideo", "lyricsvideo", "official", "lyrics", "lyric", "mv", "pv", "4k", "hd",
        "1080p", "60fps", "live", "audio", "video", "hd1080p", "4k60fps", "fullver", "ver",
        "官方mv", "官方版", "官方", "完整版", "高音质", "无损", "无损音质", "歌词版", "歌词",
        "动态歌词", "纯享版", "纯享", "现场版", "现场", "高清", "字幕", "中字", "翻唱",
    ];
    STOPWORDS.contains(&seg)
}

/// 预分割并归一化标题片段（过滤通用后缀停用词，最多 6 段，长度 >= 2），供 60fps 热路径零堆分配比对
pub(crate) fn split_normalized_title_segs(raw: &str) -> Vec<String> {
    const SEPS: &[char] = &['-', '–', '—', '|', '｜', '/', '(', ')', '（', '）', '[', ']', '【', '】', '《', '》'];
    raw.split(SEPS)
        .filter_map(|seg| {
            let n = normalize_bridge_match_title(seg);
            (n.chars().count() >= 2 && !is_generic_bridge_title_seg(&n)).then_some(n)
        })
        .take(6)
        .collect()
}

fn sanitize_non_neg_secs(v: f64) -> f64 {
    if v.is_finite() && v >= 0.0 { v.min(MAX_DURATION_SECS) } else { 0.0 }
}

fn truncate_clean(s: &str, max_chars: usize) -> String {
    s.trim().chars().take(max_chars).collect()
}

fn sanitize_timed_lines(raw: Vec<(f64, String)>, max_items: usize, max_chars: usize) -> Vec<(f64, String)> {
    let mut out: Vec<_> = raw
        .into_iter()
        .filter_map(|(t, text)| {
            let clean = truncate_clean(&text, max_chars);
            (t.is_finite() && (0.0..=MAX_DURATION_SECS).contains(&t) && !clean.is_empty()).then_some((t, clean))
        })
        .take(max_items)
        .collect();
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

fn parse_bridge_event_json(body: &[u8]) -> Result<ParsedBridgeEvent, ()> {
    let raw: RawBridgeEvent = serde_json::from_slice(body).map_err(|_| ())?;
    if let Some(action) = raw.action.as_deref() {
        return match action {
            "unpin" => Ok(ParsedBridgeEvent::Action { action: BridgeControlAction::Unpin, tab_id: raw.tab_id }),
            "tab_removed" => Ok(ParsedBridgeEvent::Action { action: BridgeControlAction::TabRemoved, tab_id: raw.tab_id }),
            _ => Err(()),
        };
    }
    let rate = if raw.playback_rate.is_finite() && raw.playback_rate > 0.0 {
        raw.playback_rate.clamp(0.1, 16.0)
    } else {
        1.0
    };
    let vocal_frames = raw
        .vocal_frames
        .into_iter()
        .take(MAX_VOCAL_FRAMES_PER_EVENT)
        .filter_map(|arr| {
            let (ts, rms, vr, ms, fl) = (arr[0], arr[1], arr[2], arr[3], arr[4]);
            (ts.is_finite() && ts >= 0.0 && rms.is_finite() && vr.is_finite() && ms.is_finite() && fl.is_finite()).then(|| VocalFrame {
                timestamp_ms: ts as u64,
                rms: (rms as f32).clamp(0.0, 2.0),
                vocal_ratio: (vr as f32).clamp(0.0, 1.0),
                mid_side_ratio: (ms as f32).clamp(0.0, 1.0),
                flatness: (fl as f32).clamp(0.0, 1.0),
            })
        })
        .collect();
    let title = truncate_clean(&raw.title, 256);
    let norm_title = normalize_bridge_match_title(&title);
    let norm_title_segs = split_normalized_title_segs(&title);
    let page_lyrics_provided = raw.page_lyrics.is_some();
    let page_lyrics = raw.page_lyrics.map(|v| sanitize_timed_lines(v, MAX_PAGE_LYRICS, 200)).unwrap_or_default();
    let snapshot = BrowserBridgeSnapshot {
        received_at: Instant::now(),
        tab_id: raw.tab_id,
        pinned: raw.pinned,
        seeking: raw.seeking,
        buffering: raw.buffering,
        seek_seq: raw.seek_seq,
        has_tab_audio: raw.has_tab_audio,
        captured_at_ms: raw.captured_at_ms.unwrap_or(0),
        url: truncate_clean(&raw.url, 2048),
        media_uid: raw.video_id.map(|s| truncate_clean(&s, 64)).filter(|s| !s.is_empty()),
        domain: truncate_clean(&raw.domain, 256),
        title,
        norm_title,
        norm_title_segs,
        current_time: sanitize_non_neg_secs(raw.current_time),
        duration: sanitize_non_neg_secs(raw.duration),
        playback_rate: rate,
        paused: raw.paused,
        is_ad: raw.is_ad,
        page_lyrics,
        page_lyrics_version: 0,
    };
    Ok(ParsedBridgeEvent::Snapshot { snapshot, page_lyrics_provided, vocal_frames })
}

// ---------------------------------------------------------------------------
// 扩展模板渲染、随机 Token 生成与 Win32 引导辅助
// ---------------------------------------------------------------------------

pub(crate) fn is_valid_bridge_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

fn render_extension_files(port: u16, token: &str) -> Result<[(&'static str, String); 5], String> {
    if port == 0 {
        return Err("无效的本地桥接监听端口".to_string());
    }
    let clean = token.trim();
    if clean.is_empty() {
        return Err("桥接访问令牌不能为空".to_string());
    }
    if !clean.bytes().all(is_valid_bridge_token_char) {
        return Err("桥接访问令牌包含非法字符".to_string());
    }
    let port_str = port.to_string();
    let render = |tpl: &str| tpl.replace("__WACISLAND_PORT__", &port_str).replace("__WACISLAND_TOKEN__", clean);
    Ok([
        ("manifest.json", render(EXT_MANIFEST_JSON)),
        ("content.js", render(EXT_CONTENT_JS)),
        ("background.js", render(EXT_BACKGROUND_JS)),
        ("offscreen.html", EXT_OFFSCREEN_HTML.to_string()),
        ("offscreen.js", EXT_OFFSCREEN_JS.to_string()),
    ])
}

fn default_extension_install_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("Wacisland").join("browser-extension")
}

fn generate_random_16_bytes() -> [u8; 16] {
    let mut out = [0u8; 16];
    let ok = unsafe { BCryptGenRandom(None, &mut out, BCRYPT_USE_SYSTEM_PREFERRED_RNG).is_ok() };
    if ok && out.iter().any(|&b| b != 0) {
        return out;
    }
    // 系统随机源异常时退化为时间 + PID + 单调计数器 splitmix64 混淆
    let mix = |mut x: u64| {
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    };
    let now_ns = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    let seq = TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let s1 = mix(now_ns ^ (u64::from(std::process::id()) << 32) ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let s2 = mix(s1 ^ now_ns.rotate_left(17) ^ seq);
    out[..8].copy_from_slice(&s1.to_le_bytes());
    out[8..].copy_from_slice(&s2.to_le_bytes());
    out
}

// (显示名, exe 名, 扩展页 URL, 默认相对安装路径)
const CHROMIUM_CANDIDATES: [(&str, &str, &str, &str); 3] = [
    ("Microsoft Edge", "msedge.exe", "edge://extensions", r"Microsoft\Edge\Application\msedge.exe"),
    ("Google Chrome", "chrome.exe", "chrome://extensions", r"Google\Chrome\Application\chrome.exe"),
    ("Brave", "brave.exe", "brave://extensions", r"BraveSoftware\Brave-Browser\Application\brave.exe"),
];

fn find_chromium_exe(exe_name: &str, rel_path: &str) -> Option<PathBuf> {
    let key = format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe_name}");
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        if let Some(p) = read_registry_string(root, &key, "").map(|s| PathBuf::from(s.trim_matches('"'))) {
            if p.is_file() {
                return Some(p);
            }
        }
    }
    ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(|k| std::env::var(k).ok())
        .map(|base| PathBuf::from(base).join(rel_path))
        .find(|p| p.is_file())
}

fn open_chromium_extensions_page() -> (bool, String) {
    let prog_id = read_registry_string(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice",
        "ProgId",
    )
    .unwrap_or_default()
    .to_ascii_lowercase();
    let order = if prog_id.contains("chrome") {
        [1, 0, 2]
    } else if prog_id.contains("brave") {
        [2, 0, 1]
    } else {
        [0, 1, 2]
    };
    for idx in order {
        let (name, exe, url, rel) = CHROMIUM_CANDIDATES[idx];
        let Some(exe_path) = find_chromium_exe(exe, rel) else { continue };
        let rc = unsafe {
            ShellExecuteW(None, w!("open"), &HSTRING::from(exe_path.as_os_str()), &HSTRING::from(url), None, SW_SHOWNORMAL)
        };
        if rc.0 as isize > 32 {
            return (true, name.to_string());
        }
    }
    (false, String::new())
}

fn open_folder_in_explorer(dir_path: &str) -> bool {
    let rc = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(dir_path), None, None, SW_SHOWNORMAL) };
    rc.0 as isize > 32
}

fn read_registry_string(root: HKEY, subkey: &str, value: &str) -> Option<String> {
    let (sub_w, val_w) = (HSTRING::from(subkey), HSTRING::from(value));
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
    let mut size = 0u32;
    unsafe {
        if RegGetValueW(root, &sub_w, &val_w, flags, None, None, Some(&mut size)).is_err()
            || !(2..=32 * 1024).contains(&size)
        {
            return None;
        }
        let mut buf = vec![0u16; (size as usize + 1) / 2];
        RegGetValueW(root, &sub_w, &val_w, flags, None, Some(buf.as_mut_ptr().cast()), Some(&mut size)).ok().ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]).trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn sample_event_json() -> &'static str {
        r#"{"url":"https://www.youtube.com/watch?v=dQw4w9WgXcQ","videoId":"dQw4w9WgXcQ","domain":"www.youtube.com","title":"Never Gonna Give You Up","currentTime":42.5,"duration":213.0,"playbackRate":1.25,"capturedAtMs":1700000000000,"paused":false,"isAd":false,"pageLyrics":[[18.8,"We're no strangers to love"],[22.0,"You know the rules"]]}"#
    }

    #[test]
    fn http_post_event_valid_token_parses_snapshot() {
        let body = sample_event_json();
        let req = format!(
            "POST /event HTTP/1.1\r\nHost: 127.0.0.1:29876\r\nContent-Type: application/json\r\nx-wacisland-token: secret_token_1234\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let (resp, parsed) = handle_http_request(&mut Cursor::new(req.into_bytes()), "secret_token_1234", false);
        assert_eq!(resp.status_code, 200);
        let ParsedBridgeEvent::Snapshot { snapshot: snap, page_lyrics_provided, .. } = parsed.expect("应返回有效快照") else {
            panic!("expected Snapshot event");
        };
        assert_eq!(snap.youtube_video_id(), Some("dQw4w9WgXcQ"));
        assert_eq!(snap.title, "Never Gonna Give You Up");
        assert_eq!(snap.captured_at_ms, 1700000000000);
        assert!(page_lyrics_provided);
        assert!((snap.current_time - 42.5).abs() < 1e-6 && (snap.playback_rate - 1.25).abs() < 1e-6);
        assert_eq!(snap.page_lyrics.len(), 2);

        // B 站 9 位 av 号长度恰好 11，不得被视为 YouTube video_id
        let ParsedBridgeEvent::Snapshot { snapshot: bili, .. } = parse_bridge_event_json(
            br#"{"url":"https://www.bilibili.com/video/av123456789","videoId":"av123456789","domain":"www.bilibili.com","title":"Test","currentTime":1.0,"duration":200.0}"#,
        ).unwrap() else {
            panic!("expected Snapshot");
        };
        assert_eq!(bili.media_uid.as_deref(), Some("av123456789"));
        assert_eq!(bili.youtube_video_id(), None);
    }

    #[test]
    fn http_post_event_rejects_wrong_or_missing_token_with_401() {
        let body = sample_event_json();
        for hdr in ["X-Wacisland-Token: wrong\r\n", ""] {
            let req = format!("POST /event HTTP/1.1\r\n{hdr}Content-Length: {}\r\n\r\n{body}", body.len());
            let (resp, snap) = handle_http_request(&mut Cursor::new(req.into_bytes()), "expected_tok", false);
            assert_eq!(resp.status_code, 401);
            assert!(snap.is_none());
        }
    }

    #[test]
    fn http_post_event_rejects_payload_over_64kb_with_413() {
        let req = format!("POST /event HTTP/1.1\r\nX-Wacisland-Token: tok\r\nContent-Length: {}\r\n\r\n", MAX_BODY_BYTES + 1);
        let (resp, snap) = handle_http_request(&mut Cursor::new(req.into_bytes()), "tok", false);
        assert_eq!(resp.status_code, 413);
        assert!(snap.is_none());
    }

    #[test]
    fn http_health_requires_token_and_no_wildcard_cors() {
        let (opt_resp, _) = handle_http_request(&mut Cursor::new(b"OPTIONS /event HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_vec()), "tok", false);
        assert_eq!(opt_resp.status_code, 405);
        let (unauth_health, _) = handle_http_request(&mut Cursor::new(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_vec()), "tok", true);
        assert_eq!(unauth_health.status_code, 401);
        let (health_resp, _) = handle_http_request(&mut Cursor::new(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Wacisland-Token: tok\r\n\r\n".to_vec()), "tok", true);
        assert_eq!(health_resp.status_code, 200);
        assert!(health_resp.body.contains("\"connected\":true"));

        let mut wire = Vec::new();
        write_http_response(&mut wire, &health_resp).unwrap();
        assert!(!String::from_utf8_lossy(&wire).to_ascii_lowercase().contains("access-control-allow-origin"));

        for garbage in [
            b"".as_slice(),
            b"\xff\xfe\xfd\r\n\r\n",
            b"GARBAGE\r\n\r\n",
            b"POST /event HTTP/1.1\r\nX-Wacisland-Token: tok\r\nContent-Length: 5\r\n\r\n{bad",
        ] {
            let (resp, snap) = handle_http_request(&mut Cursor::new(garbage.to_vec()), "tok", false);
            assert_eq!(resp.status_code, 400);
            assert!(snap.is_none());
        }
        let huge_hdr = format!("GET /health HTTP/1.1\r\nX-Pad: {}\r\n\r\n", "a".repeat(MAX_HEADER_BYTES + 16));
        let (resp, snap) = handle_http_request(&mut Cursor::new(huge_hdr.into_bytes()), "tok", false);
        assert_eq!(resp.status_code, 400);
        assert!(snap.is_none());
    }

    #[test]
    fn server_loopback_roundtrip_freshness_and_clean_stop() {
        let token = ensure_bridge_token("");
        assert_eq!(token.len(), 32);
        let mut server = BrowserBridgeServer::start(0, token.clone());
        let addr = server.running.as_ref().expect("本地回环监听应启动成功").bound_addr;
        assert!(!server.is_connected());

        let body = sample_event_json();
        let req = format!(
            "POST /event HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nX-Wacisland-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let mut stream = TcpStream::connect(addr).expect("连接回环桥接服务失败");
        stream.write_all(req.as_bytes()).unwrap();
        let mut resp_text = String::new();
        stream.read_to_string(&mut resp_text).unwrap();
        assert!(resp_text.starts_with("HTTP/1.1 200 OK\r\n"));

        assert!(server.is_connected());
        assert_eq!(server.latest_matching_snapshot(Duration::from_secs(5), |_| 1).unwrap().title, "Never Gonna Give You Up");
        assert!(server.latest_matching_timeline(Duration::from_secs(5), |_| 1).is_some());
        assert!(server.latest_matching_timeline(Duration::ZERO, |_| 1).is_none());

        if let Some(expired_at) = Instant::now().checked_sub(Duration::from_secs(10)) {
            if let Some(running) = &server.running {
                let mut g = running.shared.lock().unwrap();
                for t in &mut g.tabs { t.received_at = expired_at; }
                g.last_valid_at = Some(expired_at);
            }
            assert!(!server.is_connected());
            assert!(server.latest_matching_timeline(Duration::from_secs(5), |_| 1).is_none());
        }
        server.stop();
        assert!(!server.is_connected());
    }

    #[test]
    fn ensure_bridge_token_preserves_existing_and_generates_unique_hex() {
        assert_eq!(ensure_bridge_token("  custom-tok  "), "custom-tok");
        let (a, b) = (ensure_bridge_token(""), ensure_bridge_token("   "));
        assert!(a.len() == 32 && b.len() == 32 && a != b && a.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    #[test]
    fn extension_bundle_renders_valid_manifest_and_injects_port_token() {
        let token = "0123456789abcdef0123456789abcdef";
        let files = render_extension_files(29876, token).expect("模板替换不应失败");
        let manifest: serde_json::Value = serde_json::from_str(&files[0].1).expect("manifest.json 必须是合法 JSON");
        assert_eq!(manifest["manifest_version"], 3);
        let hosts = manifest["host_permissions"].as_array().unwrap();
        for h in [
            "http://127.0.0.1/*", "https://www.youtube.com/*", "https://music.youtube.com/*",
            "https://www.bilibili.com/*", "https://open.spotify.com/*", "https://music.163.com/*",
            "https://music.apple.com/*", "https://y.qq.com/*",
        ] {
            assert!(hosts.iter().any(|v| v == h));
        }
        let perms = manifest["permissions"].as_array().unwrap();
        for p in ["activeTab", "tabCapture", "offscreen", "storage"] {
            assert!(perms.iter().any(|v| v == p));
        }
        assert!(files[2].1.contains("http://127.0.0.1:29876/event") && files[2].1.contains(token));
        assert!(!files[2].1.contains("__WACISLAND_PORT__") && !files[2].1.contains("__WACISLAND_TOKEN__"));
        assert!(!files[1].1.is_empty() && files[3].0 == "offscreen.html" && !files[4].1.is_empty());
        assert!(render_extension_files(0, token).is_err());
        assert!(render_extension_files(29876, "").is_err());
        assert!(render_extension_files(29876, "bad\"token").is_err());

        // 校验多标签页槽位、tab_id 音频绑定、省略 pageLyrics 保留及 unpin/tab_removed 清理
        let mut st = BridgeSharedState::default();
        let ev1 = parse_bridge_event_json(
            br#"{"tabId":10,"pinned":false,"title":"Song A","currentTime":12.0,"duration":200.0}"#,
        ).unwrap();
        let ev2 = parse_bridge_event_json(
            br#"{"tabId":20,"pinned":true,"hasTabAudio":true,"url":"https://music.youtube.com/watch?v=dQw4w9WgXcQ","videoId":"dQw4w9WgXcQ","domain":"music.youtube.com","title":"Song B","currentTime":30.0,"duration":210.0,"pageLyrics":[[10.0,"Hello"]],"vocalFrames":[[1000,0.3,0.7,0.8,0.2]]}"#,
        ).unwrap();
        ingest_bridge_event(&mut st, ev1);
        ingest_bridge_event(&mut st, ev2);
        assert_eq!(st.tabs.len(), 2);
        assert_eq!(st.tab_vocal_tab_id, Some(20));
        assert_eq!(st.tab_vocal_ring.len(), 1);

        // 省略 pageLyrics 的心跳即便 URL 动态带 &t=42s 也应保留已有歌词
        let hb = parse_bridge_event_json(
            br#"{"tabId":20,"pinned":true,"hasTabAudio":true,"url":"https://music.youtube.com/watch?v=dQw4w9WgXcQ&t=42s","videoId":"dQw4w9WgXcQ","domain":"music.youtube.com","title":"Song B","currentTime":31.0,"duration":210.0}"#,
        ).unwrap();
        ingest_bridge_event(&mut st, hb);
        let tab20 = st.tabs.iter().find(|t| t.tab_id == Some(20)).unwrap();
        assert_eq!(tab20.page_lyrics.len(), 1);
        assert!(tab20.page_lyrics_version > 0);
        // 通用后缀停用词（Official MV / 4K / 官方MV）必须被 split_normalized_title_segs 过滤
        assert_eq!(split_normalized_title_segs("周杰伦 - 晴天 (Official MV) [4K]"), vec!["周杰伦", "晴天"]);

        // seeked 同包携带的旧音频帧及 450ms 冷却窗内残帧不得回灌，缓冲结束且越过冷却窗后恢复写入
        let seek_ev = parse_bridge_event_json(
            br#"{"tabId":20,"pinned":true,"hasTabAudio":true,"url":"https://music.youtube.com/watch?v=dQw4w9WgXcQ","videoId":"dQw4w9WgXcQ","domain":"music.youtube.com","title":"Song B","currentTime":80.0,"duration":210.0,"seekSeq":1,"capturedAtMs":5000,"vocalFrames":[[4900,0.4,0.8,0.8,0.1]]}"#,
        ).unwrap();
        ingest_bridge_event(&mut st, seek_ev);
        assert!(st.tab_vocal_ring.is_empty());
        let stale_after_seek = parse_bridge_event_json(
            br#"{"tabId":20,"pinned":true,"hasTabAudio":true,"url":"https://music.youtube.com/watch?v=dQw4w9WgXcQ","videoId":"dQw4w9WgXcQ","domain":"music.youtube.com","title":"Song B","currentTime":80.2,"duration":210.0,"seekSeq":1,"capturedAtMs":5200,"vocalFrames":[[5200,0.4,0.8,0.8,0.1],[5600,0.4,0.8,0.8,0.1]]}"#,
        ).unwrap();
        ingest_bridge_event(&mut st, stale_after_seek);
        assert_eq!(st.tab_vocal_ring.len(), 1);
        assert_eq!(st.tab_vocal_ring[0].timestamp_ms, 5600);
        let buf_ev = parse_bridge_event_json(
            br#"{"tabId":20,"pinned":true,"hasTabAudio":true,"buffering":true,"url":"https://music.youtube.com/watch?v=dQw4w9WgXcQ","videoId":"dQw4w9WgXcQ","domain":"music.youtube.com","title":"Song B","currentTime":80.2,"duration":210.0,"seekSeq":1,"capturedAtMs":5700,"vocalFrames":[[5700,0.0,0.0,0.5,1.0]]}"#,
        ).unwrap();
        ingest_bridge_event(&mut st, buf_ev);
        assert!(st.tab_vocal_ring.is_empty());

        // unpin 立即清空 pinned 与残留音频缓冲
        let unpin = parse_bridge_event_json(br#"{"action":"unpin","tabId":20}"#).unwrap();
        ingest_bridge_event(&mut st, unpin);
        assert_eq!(st.tab_vocal_tab_id, None);
        assert!(st.tab_vocal_ring.is_empty());
        assert!(!st.tabs.iter().find(|t| t.tab_id == Some(20)).unwrap().pinned);

        // tab_removed 立即移除标签页槽位
        let removed = parse_bridge_event_json(br#"{"action":"tab_removed","tabId":10}"#).unwrap();
        ingest_bridge_event(&mut st, removed);
        assert_eq!(st.tabs.len(), 1);

        // 广告屏蔽仅读 pinned 或匹配分页，不得被无关背景分页误杀
        let ad_other = parse_bridge_event_json(
            br#"{"tabId":30,"pinned":false,"isAd":true,"paused":false,"title":"Ad Video","currentTime":5.0,"duration":15.0}"#,
        ).unwrap();
        ingest_bridge_event(&mut st, ad_other);
        let mut srv = BrowserBridgeServer::new();
        srv.running = Some(RunningBridge {
            requested_port: 0,
            bound_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            token: "t".into(),
            stop_flag: Arc::new(AtomicBool::new(false)),
            shared: Arc::new(Mutex::new(st)),
            worker: None,
        });
        assert!(!srv.latest_matching_ad_state(Duration::from_secs(5), |s| s.title == "Song B"));
        assert!(srv.latest_matching_ad_state(Duration::from_secs(5), |s| s.title == "Ad Video"));
        assert!(srv.snapshot_tab_vocal_frames(Duration::from_secs(5), Some(10)).is_none());
        srv.running = None;
    }
}
