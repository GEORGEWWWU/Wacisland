//! 本地浏览器桥接服务（Route 4）与方式 A 傻瓜安装精灵
//!
//! - 仅监听 `127.0.0.1:<port>`，零外部依赖（纯 `std::net::TcpListener`）。
//! - 未启用时不启动线程、不绑定端口、零后台开销；启用后单线程低栈占用（< 100 KB）。
//! - 严格校验 `X-Wacisland-Token`、限制 64 KB 请求体与 1.5s 读写超时，面对畸形输入绝不 panic。

use std::ffi::c_void;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use windows::core::{w, HSTRING};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// 默认本地桥接监听端口
#[allow(dead_code)]
pub const DEFAULT_BRIDGE_PORT: u16 = 29876;

/// 判定扩展处于“已连接”状态的最大事件间隔（最近 8 秒有合法事件）
pub const BRIDGE_CONNECTED_TTL: Duration = Duration::from_secs(8);

const MAX_HEADER_BYTES: usize = 8 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024;
const IO_TIMEOUT: Duration = Duration::from_millis(1500);
const WAKE_CONNECT_TIMEOUT: Duration = Duration::from_millis(200);
const WORKER_STACK_BYTES: usize = 256 * 1024;
const MAX_DURATION_SECS: f64 = 7.0 * 86400.0;
const MAX_CHAPTERS: usize = 64;
const MAX_PAGE_LYRICS: usize = 256;
const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 0x0002;
const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;

const EXT_MANIFEST_JSON: &str = include_str!("../../assets/browser_extension/manifest.json");
const EXT_CONTENT_JS: &str = include_str!("../../assets/browser_extension/content.js");
const EXT_BACKGROUND_JS: &str = include_str!("../../assets/browser_extension/background.js");

static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 浏览器扩展上报的最新播放状态与页内歌词快照
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct BrowserBridgeSnapshot {
    pub received_at: Instant,
    pub url: String,
    pub video_id: Option<String>,
    pub domain: String,
    pub is_music_site: bool,
    pub title: String,
    pub artist: String,
    pub current_time: f64,
    pub duration: f64,
    pub playback_rate: f64,
    pub paused: bool,
    pub is_ad: bool,
    pub chapters: Vec<(f64, String)>,
    pub page_lyrics: Vec<(f64, String)>,
}

/// 方式 A 傻瓜安装精灵执行结果
#[allow(dead_code)]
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
    latest: Option<BrowserBridgeSnapshot>,
    last_valid_at: Option<Instant>,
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
pub struct BrowserBridgeServer {
    running: Option<RunningBridge>,
}

impl Default for BrowserBridgeServer {
    fn default() -> Self {
        Self::new()
    }
}

impl BrowserBridgeServer {
    /// 创建未启用的空控制器（零资源开销）
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self { running: None }
    }

    /// 立即在 `127.0.0.1:<port>` 启动监听服务（绑定失败或 token 为空时安全降级为未启动）
    #[allow(dead_code)]
    pub fn start(port: u16, token: String) -> Self {
        let mut server = Self::new();
        server.start_inner(port, token);
        server
    }

    /// 彻底停止监听并回收后台线程与共享快照，不残留系统资源
    pub fn stop(&mut self) {
        let Some(mut running) = self.running.take() else {
            return;
        };
        running.stop_flag.store(true, Ordering::Release);
        // 主动建立一次极短本地回环连接，立刻唤醒阻塞中的 accept()
        let _ = TcpStream::connect_timeout(&running.bound_addr, WAKE_CONNECT_TIMEOUT);
        if let Some(worker) = running.worker.take() {
            let _ = worker.join();
        }
        if let Ok(mut guard) = running.shared.lock() {
            guard.latest = None;
            guard.last_valid_at = None;
        }
        crate::logger::info("BRIDGE", "Browser bridge stopped");
    }

    /// 按开关与配置启停服务；配置未变时不重复重启，关闭时彻底释放资源
    pub fn set_enabled(&mut self, enabled: bool, port: u16, token: &str) {
        if !enabled {
            self.stop();
            return;
        }
        let effective_port = if port == 0 { DEFAULT_BRIDGE_PORT } else { port };
        let trimmed_token = token.trim();
        if trimmed_token.is_empty() {
            self.stop();
            return;
        }
        if let Some(running) = &self.running {
            if running.requested_port == effective_port && running.token == trimmed_token {
                return;
            }
        }
        self.stop();
        self.start_inner(effective_port, trimmed_token.to_string());
    }

    /// 返回距离当前不超过 `max_age` 的最新合法快照
    pub fn latest_fresh_snapshot(&self, max_age: Duration) -> Option<BrowserBridgeSnapshot> {
        if max_age.is_zero() {
            return None;
        }
        let running = self.running.as_ref()?;
        let guard = running.shared.lock().ok()?;
        let snap = guard.latest.as_ref()?;
        if snap.received_at.elapsed() <= max_age {
            Some(snap.clone())
        } else {
            None
        }
    }

    /// 最近 8 秒内收到过合法认证事件即视为已连接
    pub fn is_connected(&self) -> bool {
        let Some(running) = &self.running else {
            return false;
        };
        let Ok(guard) = running.shared.lock() else {
            return false;
        };
        guard
            .last_valid_at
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
                crate::logger::warn(
                    "BRIDGE",
                    &format!("Failed to bind 127.0.0.1:{port}: {err}"),
                );
                return;
            }
        };
        let bound_addr = match listener.local_addr() {
            Ok(addr) => addr,
            Err(_) => bind_addr,
        };

        let stop_flag = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(BridgeSharedState::default()));
        let worker_stop = Arc::clone(&stop_flag);
        let worker_shared = Arc::clone(&shared);
        let worker_token = trimmed.clone();

        let builder = thread::Builder::new()
            .name("wac-browser-bridge".into())
            .stack_size(WORKER_STACK_BYTES);
        match builder.spawn(move || {
            crate::logger::ensure_thread_stack_guarantee();
            run_bridge_loop(listener, worker_stop, worker_shared, worker_token);
        }) {
            Ok(worker) => {
                crate::logger::info(
                    "BRIDGE",
                    &format!("Browser bridge listening on {}", bound_addr),
                );
                self.running = Some(RunningBridge {
                    requested_port: port,
                    bound_addr,
                    token: trimmed,
                    stop_flag,
                    shared,
                    worker: Some(worker),
                });
            }
            Err(err) => {
                crate::logger::warn(
                    "BRIDGE",
                    &format!("Failed to spawn browser bridge thread: {err}"),
                );
            }
        }
    }
}

impl Drop for BrowserBridgeServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 若已有非空 token 则沿用，否则生成 32 位小写十六进制随机 token（零外部依赖）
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

/// 方式 A 傻瓜安装精灵：写入扩展文件、复制目录路径、打开 Chromium 扩展页与资源管理器
pub fn install_browser_extension_guided(
    port: u16,
    token: &str,
) -> Result<ExtensionInstallOutcome, String> {
    let effective_port = if port == 0 { DEFAULT_BRIDGE_PORT } else { port };
    let bundle = render_extension_files(effective_port, token)?;
    let dir = default_extension_install_dir();
    write_extension_bundle(&dir, &bundle)?;

    let dir_path = dir.to_string_lossy().into_owned();
    let clipboard_copied = copy_text_to_clipboard(&dir_path);
    let (browser_opened, browser_name) = open_chromium_extensions_page();
    let folder_opened = open_folder_in_explorer(&dir_path);

    crate::logger::info(
        "BRIDGE",
        &format!(
            "Extension installed to '{}' (clipboard={}, browser='{}':{}, explorer={})",
            dir_path, clipboard_copied, browser_name, browser_opened, folder_opened
        ),
    );

    Ok(ExtensionInstallOutcome {
        dir_path,
        clipboard_copied,
        browser_opened,
        folder_opened,
        browser_name,
    })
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
    loop {
        match listener.accept() {
            Ok((mut stream, _peer)) => {
                if stop_flag.load(Ordering::Acquire) {
                    break;
                }
                let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
                let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

                let connected = shared
                    .lock()
                    .ok()
                    .and_then(|g| g.last_valid_at)
                    .is_some_and(|t| t.elapsed() <= BRIDGE_CONNECTED_TTL);

                let (resp, snapshot) = handle_http_request(&mut stream, &expected_token, connected);
                if let Some(snap) = snapshot {
                    if let Ok(mut guard) = shared.lock() {
                        guard.last_valid_at = Some(snap.received_at);
                        guard.latest = Some(snap);
                    }
                }
                let _ = write_http_response(&mut stream, &resp);
            }
            Err(err) => {
                if stop_flag.load(Ordering::Acquire) {
                    break;
                }
                // 临时性错误短暂退让，避免忙等空转
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) {
                    thread::sleep(Duration::from_millis(20));
                    continue;
                }
                thread::sleep(Duration::from_millis(50));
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

impl HttpResponse {
    const fn json(status_code: u16, reason: &'static str, body: &'static str) -> Self {
        Self {
            status_code,
            reason,
            body,
        }
    }

    const fn no_content() -> Self {
        Self {
            status_code: 204,
            reason: "No Content",
            body: "",
        }
    }
}

fn write_http_response<W: Write>(writer: &mut W, resp: &HttpResponse) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Methods: POST, GET, OPTIONS\r\n\
         Access-Control-Allow-Headers: Content-Type, X-Wacisland-Token\r\n\
         Access-Control-Max-Age: 600\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\
         Content-Length: {}\r\n",
        resp.status_code,
        resp.reason,
        resp.body.len()
    );
    if !resp.body.is_empty() {
        head.push_str("Content-Type: application/json; charset=utf-8\r\n");
    }
    head.push_str("\r\n");
    writer.write_all(head.as_bytes())?;
    if !resp.body.is_empty() {
        writer.write_all(resp.body.as_bytes())?;
    }
    writer.flush()
}

fn handle_http_request<R: Read>(
    reader: &mut R,
    expected_token: &str,
    connected: bool,
) -> (HttpResponse, Option<BrowserBridgeSnapshot>) {
    let mut raw = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    let header_end;

    loop {
        if let Some(pos) = find_header_end(&raw) {
            header_end = pos;
            break;
        }
        if raw.len() >= MAX_HEADER_BYTES {
            return (
                HttpResponse::json(400, "Bad Request", r#"{"error":"header_too_large"}"#),
                None,
            );
        }
        match reader.read(&mut chunk) {
            Ok(0) => {
                return (
                    HttpResponse::json(400, "Bad Request", r#"{"error":"incomplete_request"}"#),
                    None,
                );
            }
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if raw.len() > MAX_HEADER_BYTES + MAX_BODY_BYTES {
                    return (
                        HttpResponse::json(
                            413,
                            "Payload Too Large",
                            r#"{"error":"payload_too_large"}"#,
                        ),
                        None,
                    );
                }
            }
            Err(_) => {
                return (
                    HttpResponse::json(400, "Bad Request", r#"{"error":"read_error"}"#),
                    None,
                );
            }
        }
    }

    let head_bytes = &raw[..header_end];
    let Ok(head_str) = std::str::from_utf8(head_bytes) else {
        return (
            HttpResponse::json(400, "Bad Request", r#"{"error":"invalid_utf8_header"}"#),
            None,
        );
    };

    let mut lines = head_str.split("\r\n");
    let Some(request_line) = lines.next() else {
        return (
            HttpResponse::json(400, "Bad Request", r#"{"error":"missing_request_line"}"#),
            None,
        );
    };
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(raw_target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return (
            HttpResponse::json(400, "Bad Request", r#"{"error":"malformed_request_line"}"#),
            None,
        );
    };
    if !version.starts_with("HTTP/1.") {
        return (
            HttpResponse::json(400, "Bad Request", r#"{"error":"unsupported_http_version"}"#),
            None,
        );
    }

    let path = raw_target.split('?').next().unwrap_or(raw_target);

    let mut content_length: Option<usize> = None;
    let mut token_header: Option<&str> = None;
    let mut is_chunked = false;

    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return (
                HttpResponse::json(400, "Bad Request", r#"{"error":"malformed_header"}"#),
                None,
            );
        };
        let name = name.trim();
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            let Ok(len) = value.parse::<usize>() else {
                return (
                    HttpResponse::json(
                        400,
                        "Bad Request",
                        r#"{"error":"invalid_content_length"}"#,
                    ),
                    None,
                );
            };
            content_length = Some(len);
        } else if name.eq_ignore_ascii_case("x-wacisland-token") {
            token_header = Some(value);
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
        {
            is_chunked = true;
        }
    }

    match (method, path) {
        ("OPTIONS", "/event") | ("OPTIONS", "/health") => (HttpResponse::no_content(), None),
        ("GET", "/health") => {
            if let Some(tok) = token_header {
                if !constant_time_eq(tok.as_bytes(), expected_token.as_bytes()) {
                    return (
                        HttpResponse::json(401, "Unauthorized", r#"{"error":"unauthorized"}"#),
                        None,
                    );
                }
            }
            let body = if connected {
                r#"{"ok":true,"connected":true}"#
            } else {
                r#"{"ok":true,"connected":false}"#
            };
            (HttpResponse::json(200, "OK", body), None)
        }
        ("POST", "/event") => {
            if is_chunked {
                return (
                    HttpResponse::json(411, "Length Required", r#"{"error":"chunked_unsupported"}"#),
                    None,
                );
            }
            let Some(body_len) = content_length else {
                return (
                    HttpResponse::json(411, "Length Required", r#"{"error":"missing_content_length"}"#),
                    None,
                );
            };
            if body_len > MAX_BODY_BYTES {
                return (
                    HttpResponse::json(413, "Payload Too Large", r#"{"error":"payload_too_large"}"#),
                    None,
                );
            }
            let Some(tok) = token_header else {
                return (
                    HttpResponse::json(401, "Unauthorized", r#"{"error":"unauthorized"}"#),
                    None,
                );
            };
            if expected_token.is_empty()
                || !constant_time_eq(tok.as_bytes(), expected_token.as_bytes())
            {
                return (
                    HttpResponse::json(401, "Unauthorized", r#"{"error":"unauthorized"}"#),
                    None,
                );
            }

            let body_start = header_end + 4;
            let already = raw.len().saturating_sub(body_start);
            let mut body = Vec::with_capacity(body_len);
            if already > 0 {
                let take = already.min(body_len);
                body.extend_from_slice(&raw[body_start..body_start + take]);
            }
            while body.len() < body_len {
                let remain = body_len - body.len();
                let to_read = remain.min(chunk.len());
                match reader.read(&mut chunk[..to_read]) {
                    Ok(0) => {
                        return (
                            HttpResponse::json(400, "Bad Request", r#"{"error":"truncated_body"}"#),
                            None,
                        );
                    }
                    Ok(n) => body.extend_from_slice(&chunk[..n]),
                    Err(_) => {
                        return (
                            HttpResponse::json(400, "Bad Request", r#"{"error":"body_read_error"}"#),
                            None,
                        );
                    }
                }
            }

            match parse_bridge_event_json(&body) {
                Ok(snapshot) => (HttpResponse::json(200, "OK", r#"{"ok":true}"#), Some(snapshot)),
                Err(_) => (
                    HttpResponse::json(400, "Bad Request", r#"{"error":"invalid_json"}"#),
                    None,
                ),
            }
        }
        (_, "/event") | (_, "/health") => (
            HttpResponse::json(405, "Method Not Allowed", r#"{"error":"method_not_allowed"}"#),
            None,
        ),
        _ => (
            HttpResponse::json(404, "Not Found", r#"{"error":"not_found"}"#),
            None,
        ),
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// 常数时间字节序列比较，避免令牌验证产生时序侧信道
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawBridgeEvent {
    #[serde(default)]
    url: String,
    #[serde(default)]
    video_id: Option<String>,
    #[serde(default)]
    domain: String,
    #[serde(default)]
    is_music_site: bool,
    #[serde(default)]
    title: String,
    #[serde(default)]
    artist: String,
    #[serde(default)]
    current_time: f64,
    #[serde(default)]
    duration: f64,
    #[serde(default = "default_playback_rate")]
    playback_rate: f64,
    #[serde(default)]
    paused: bool,
    #[serde(default)]
    is_ad: bool,
    #[serde(default)]
    chapters: Vec<(f64, String)>,
    #[serde(default)]
    page_lyrics: Vec<(f64, String)>,
}

fn default_playback_rate() -> f64 {
    1.0
}

fn sanitize_non_neg_secs(val: f64) -> f64 {
    if val.is_finite() && val >= 0.0 {
        val.min(MAX_DURATION_SECS)
    } else {
        0.0
    }
}

fn sanitize_playback_rate(val: f64) -> f64 {
    if val.is_finite() && val > 0.0 {
        val.clamp(0.1, 16.0)
    } else {
        1.0
    }
}

fn truncate_clean(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        trimmed.chars().take(max_chars).collect()
    }
}

fn sanitize_timed_lines(
    raw: Vec<(f64, String)>,
    max_items: usize,
    max_chars: usize,
) -> Vec<(f64, String)> {
    let mut out: Vec<(f64, String)> = raw
        .into_iter()
        .filter_map(|(t, text)| {
            if !t.is_finite() || t < 0.0 || t > MAX_DURATION_SECS {
                return None;
            }
            let clean = truncate_clean(&text, max_chars);
            if clean.is_empty() {
                return None;
            }
            Some((t, clean))
        })
        .take(max_items)
        .collect();
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

fn parse_bridge_event_json(body: &[u8]) -> Result<BrowserBridgeSnapshot, ()> {
    let raw: RawBridgeEvent = serde_json::from_slice(body).map_err(|_| ())?;
    let video_id = raw
        .video_id
        .map(|s| truncate_clean(&s, 64))
        .filter(|s| !s.is_empty());

    Ok(BrowserBridgeSnapshot {
        received_at: Instant::now(),
        url: truncate_clean(&raw.url, 2048),
        video_id,
        domain: truncate_clean(&raw.domain, 256),
        is_music_site: raw.is_music_site,
        title: truncate_clean(&raw.title, 256),
        artist: truncate_clean(&raw.artist, 256),
        current_time: sanitize_non_neg_secs(raw.current_time),
        duration: sanitize_non_neg_secs(raw.duration),
        playback_rate: sanitize_playback_rate(raw.playback_rate),
        paused: raw.paused,
        is_ad: raw.is_ad,
        chapters: sanitize_timed_lines(raw.chapters, MAX_CHAPTERS, 160),
        page_lyrics: sanitize_timed_lines(raw.page_lyrics, MAX_PAGE_LYRICS, 200),
    })
}

// ---------------------------------------------------------------------------
// 扩展文件渲染、原子写入与随机 Token 生成
// ---------------------------------------------------------------------------

struct ExtensionBundle {
    manifest_json: String,
    content_js: String,
    background_js: String,
}

fn render_extension_files(port: u16, token: &str) -> Result<ExtensionBundle, String> {
    if port == 0 {
        return Err("无效的本地桥接监听端口".to_string());
    }
    let clean_token = token.trim();
    if clean_token.is_empty() {
        return Err("桥接访问令牌不能为空".to_string());
    }
    // 防止非法控制字符或引号破坏注入后的 JS 字符串字面量
    if !clean_token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("桥接访问令牌包含非法字符".to_string());
    }

    let port_str = port.to_string();
    let manifest_json = EXT_MANIFEST_JSON
        .replace("__WACISLAND_PORT__", &port_str)
        .replace("__WACISLAND_TOKEN__", clean_token);
    let content_js = EXT_CONTENT_JS
        .replace("__WACISLAND_PORT__", &port_str)
        .replace("__WACISLAND_TOKEN__", clean_token);
    let background_js = EXT_BACKGROUND_JS
        .replace("__WACISLAND_PORT__", &port_str)
        .replace("__WACISLAND_TOKEN__", clean_token);

    Ok(ExtensionBundle {
        manifest_json,
        content_js,
        background_js,
    })
}

fn default_extension_install_dir() -> PathBuf {
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let trimmed = local_app_data.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed)
                .join("Wacisland")
                .join("browser-extension");
        }
    }
    std::env::temp_dir()
        .join("Wacisland")
        .join("browser-extension")
}

fn write_extension_bundle(dir: &Path, bundle: &ExtensionBundle) -> Result<(), String> {
    fs::create_dir_all(dir)
        .map_err(|e| format!("无法创建扩展目录 {}: {e}", dir.display()))?;

    for (name, content) in [
        ("manifest.json", bundle.manifest_json.as_str()),
        ("content.js", bundle.content_js.as_str()),
        ("background.js", bundle.background_js.as_str()),
    ] {
        write_file_atomic(&dir.join(name), content.as_bytes())
            .map_err(|e| format!("写入 {name} 失败: {e}"))?;
    }
    Ok(())
}

fn write_file_atomic(target: &Path, data: &[u8]) -> io::Result<()> {
    let tmp_name = format!(
        "{}.tmp",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("wacisland_ext")
    );
    let tmp = target.with_file_name(tmp_name);
    fs::write(&tmp, data)?;
    if target.exists() {
        let _ = fs::remove_file(target);
    }
    match fs::rename(&tmp, target) {
        Ok(()) => Ok(()),
        Err(_) => {
            let _ = fs::remove_file(&tmp);
            fs::write(target, data)
        }
    }
}

fn generate_random_16_bytes() -> [u8; 16] {
    #[link(name = "bcrypt")]
    extern "system" {
        fn BCryptGenRandom(
            h_algorithm: *mut c_void,
            pb_buffer: *mut u8,
            cb_buffer: u32,
            dw_flags: u32,
        ) -> i32;
    }

    let mut out = [0u8; 16];
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            out.as_mut_ptr(),
            out.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status >= 0 && out.iter().any(|&b| b != 0) {
        return out;
    }

    // 系统随机源异常时退化为时间 + PID + 单调计数器混合混淆
    let now_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let pid = u64::from(std::process::id());
    let seq = TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let s1 = splitmix64(now_ns ^ (pid << 32) ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let s2 = splitmix64(s1 ^ now_ns.rotate_left(17) ^ seq);
    out[..8].copy_from_slice(&s1.to_le_bytes());
    out[8..].copy_from_slice(&s2.to_le_bytes());
    out
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

// ---------------------------------------------------------------------------
// Win32 剪贴板、浏览器检测与 Explorer 唤起
// ---------------------------------------------------------------------------

fn copy_text_to_clipboard(text: &str) -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(hwnd: *mut c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn CloseClipboard() -> i32;
        fn SetClipboardData(format: u32, hmem: *mut c_void) -> *mut c_void;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalFree(hmem: *mut c_void) -> *mut c_void;
        fn GlobalLock(hmem: *mut c_void) -> *const u16;
        fn GlobalUnlock(hmem: *mut c_void) -> i32;
    }

    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * std::mem::size_of::<u16>();

    for attempt in 0..3 {
        let opened = unsafe { OpenClipboard(std::ptr::null_mut()) != 0 };
        if !opened {
            if attempt < 2 {
                thread::sleep(Duration::from_millis(25));
                continue;
            }
            return false;
        }
        let ok = unsafe {
            let _ = EmptyClipboard();
            let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if hmem.is_null() {
                false
            } else {
                let dst = GlobalLock(hmem) as *mut u16;
                if dst.is_null() {
                    let _ = GlobalFree(hmem);
                    false
                } else {
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                    let _ = GlobalUnlock(hmem);
                    let set_ok = !SetClipboardData(CF_UNICODETEXT, hmem).is_null();
                    if !set_ok {
                        let _ = GlobalFree(hmem);
                    }
                    set_ok
                }
            }
        };
        unsafe {
            let _ = CloseClipboard();
        }
        return ok;
    }
    false
}

#[derive(Clone, Copy)]
struct ChromiumCandidate {
    name: &'static str,
    exe_name: &'static str,
    extensions_url: &'static str,
    rel_paths: &'static [&'static str],
}

const CHROMIUM_CANDIDATES: [ChromiumCandidate; 3] = [
    ChromiumCandidate {
        name: "Microsoft Edge",
        exe_name: "msedge.exe",
        extensions_url: "edge://extensions",
        rel_paths: &[r"Microsoft\Edge\Application\msedge.exe"],
    },
    ChromiumCandidate {
        name: "Google Chrome",
        exe_name: "chrome.exe",
        extensions_url: "chrome://extensions",
        rel_paths: &[r"Google\Chrome\Application\chrome.exe"],
    },
    ChromiumCandidate {
        name: "Brave",
        exe_name: "brave.exe",
        extensions_url: "brave://extensions",
        rel_paths: &[r"BraveSoftware\Brave-Browser\Application\brave.exe"],
    },
];

fn detect_preferred_browser_order() -> [usize; 3] {
    let prog_id = read_registry_string(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice",
        "ProgId",
    )
    .unwrap_or_default()
    .to_ascii_lowercase();

    if prog_id.contains("chrome") {
        [1, 0, 2]
    } else if prog_id.contains("brave") {
        [2, 0, 1]
    } else {
        [0, 1, 2]
    }
}

fn find_chromium_exe(candidate: ChromiumCandidate) -> Option<PathBuf> {
    let app_path_key = format!(
        r"Software\Microsoft\Windows\CurrentVersion\App Paths\{}",
        candidate.exe_name
    );
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        if let Some(raw) = read_registry_string(root, &app_path_key, "") {
            let trimmed = raw.trim_matches('"');
            let path = PathBuf::from(trimmed);
            if path.is_file() {
                return Some(path);
            }
        }
    }

    for env_key in ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"] {
        if let Ok(base) = std::env::var(env_key) {
            for rel in candidate.rel_paths {
                let path = PathBuf::from(&base).join(rel);
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }
    None
}

fn open_chromium_extensions_page() -> (bool, String) {
    for idx in detect_preferred_browser_order() {
        let cand = CHROMIUM_CANDIDATES[idx];
        let Some(exe_path) = find_chromium_exe(cand) else {
            continue;
        };
        let exe_w = HSTRING::from(exe_path.as_os_str());
        let url_w = HSTRING::from(cand.extensions_url);
        let rc = unsafe { ShellExecuteW(None, w!("open"), &exe_w, &url_w, None, SW_SHOWNORMAL) };
        if rc.0 as isize > 32 {
            return (true, cand.name.to_string());
        }
    }
    (false, String::new())
}

fn open_folder_in_explorer(dir_path: &str) -> bool {
    let arg_w = HSTRING::from(dir_path);
    let rc = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            w!("explorer.exe"),
            &arg_w,
            None,
            SW_SHOWNORMAL,
        )
    };
    rc.0 as isize > 32
}

fn read_registry_string(root: HKEY, subkey: &str, value: &str) -> Option<String> {
    let subkey_w = HSTRING::from(subkey);
    let value_w = HSTRING::from(value);
    let mut size: u32 = 0;
    unsafe {
        if RegGetValueW(
            root,
            &subkey_w,
            &value_w,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
        .is_err()
            || size < 2
            || size > 32 * 1024
        {
            return None;
        }
        let mut buf = vec![0u16; (size as usize + 1) / 2];
        if RegGetValueW(
            root,
            &subkey_w,
            &value_w,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .is_err()
        {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]).trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn sample_event_json() -> String {
        r#"{
            "url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "videoId": "dQw4w9WgXcQ",
            "domain": "www.youtube.com",
            "isMusicSite": false,
            "title": "Never Gonna Give You Up",
            "artist": "Rick Astley",
            "currentTime": 42.5,
            "duration": 213.0,
            "playbackRate": 1.25,
            "paused": false,
            "isAd": false,
            "chapters": [[0.0, "Intro"], [18.5, "Verse 1"]],
            "pageLyrics": [[18.8, "We're no strangers to love"], [22.0, "You know the rules"]]
        }"#
        .to_string()
    }

    #[test]
    fn http_post_event_valid_token_parses_snapshot() {
        let body = sample_event_json();
        let req = format!(
            "POST /event HTTP/1.1\r\n\
             Host: 127.0.0.1:29876\r\n\
             Content-Type: application/json\r\n\
             x-wacisland-token: secret_token_1234\r\n\
             Content-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        let mut cursor = Cursor::new(req.into_bytes());
        let (resp, snap) = handle_http_request(&mut cursor, "secret_token_1234", false);

        assert_eq!(resp.status_code, 200);
        let snap = snap.expect("应返回有效快照");
        assert_eq!(snap.video_id.as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(snap.domain, "www.youtube.com");
        assert!(!snap.is_music_site);
        assert_eq!(snap.title, "Never Gonna Give You Up");
        assert_eq!(snap.artist, "Rick Astley");
        assert!((snap.current_time - 42.5).abs() < 1e-6);
        assert!((snap.duration - 213.0).abs() < 1e-6);
        assert!((snap.playback_rate - 1.25).abs() < 1e-6);
        assert!(!snap.paused);
        assert!(!snap.is_ad);
        assert_eq!(snap.chapters.len(), 2);
        assert_eq!(snap.page_lyrics.len(), 2);
    }

    #[test]
    fn http_post_event_rejects_wrong_or_missing_token_with_401() {
        let body = sample_event_json();
        let wrong_req = format!(
            "POST /event HTTP/1.1\r\n\
             X-Wacisland-Token: wrong\r\n\
             Content-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        let mut cursor = Cursor::new(wrong_req.into_bytes());
        let (resp, snap) = handle_http_request(&mut cursor, "expected_tok", false);
        assert_eq!(resp.status_code, 401);
        assert!(snap.is_none());

        let missing_req = format!(
            "POST /event HTTP/1.1\r\n\
             Content-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        let mut cursor2 = Cursor::new(missing_req.into_bytes());
        let (resp2, snap2) = handle_http_request(&mut cursor2, "expected_tok", false);
        assert_eq!(resp2.status_code, 401);
        assert!(snap2.is_none());
    }

    #[test]
    fn http_post_event_rejects_payload_over_64kb_with_413() {
        let req = format!(
            "POST /event HTTP/1.1\r\n\
             X-Wacisland-Token: tok\r\n\
             Content-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        );
        let mut cursor = Cursor::new(req.into_bytes());
        let (resp, snap) = handle_http_request(&mut cursor, "tok", false);
        assert_eq!(resp.status_code, 413);
        assert!(snap.is_none());
    }

    #[test]
    fn http_options_cors_and_health_and_malformed_requests_never_panic() {
        let mut opt_cur = Cursor::new(b"OPTIONS /event HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_vec());
        let (opt_resp, _) = handle_http_request(&mut opt_cur, "tok", false);
        assert_eq!(opt_resp.status_code, 204);

        let mut health_cur = Cursor::new(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_vec());
        let (health_resp, _) = handle_http_request(&mut health_cur, "tok", true);
        assert_eq!(health_resp.status_code, 200);
        assert!(health_resp.body.contains("\"connected\":true"));

        for garbage in [
            b"".as_slice(),
            b"\xff\xfe\xfd\r\n\r\n".as_slice(),
            b"GARBAGE\r\n\r\n".as_slice(),
            b"POST /event HTTP/1.1\r\nX-Wacisland-Token: tok\r\nContent-Length: 5\r\n\r\n{bad".as_slice(),
        ] {
            let mut cur = Cursor::new(garbage.to_vec());
            let (resp, snap) = handle_http_request(&mut cur, "tok", false);
            assert_eq!(resp.status_code, 400);
            assert!(snap.is_none());
        }
    }

    #[test]
    fn server_loopback_roundtrip_freshness_and_clean_stop() {
        let token = ensure_bridge_token("");
        assert_eq!(token.len(), 32);
        assert!(token.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));

        let mut server = BrowserBridgeServer::start(0, token.clone());
        let addr = server
            .running
            .as_ref()
            .expect("本地回环监听应启动成功")
            .bound_addr;
        assert!(!server.is_connected());
        assert!(server.latest_fresh_snapshot(Duration::from_secs(5)).is_none());

        let body = sample_event_json();
        let req = format!(
            "POST /event HTTP/1.1\r\n\
             Host: {}\r\n\
             Content-Type: application/json\r\n\
             X-Wacisland-Token: {}\r\n\
             Content-Length: {}\r\n\r\n{}",
            addr,
            token,
            body.len(),
            body
        );
        let mut stream = TcpStream::connect(addr).expect("连接回环桥接服务失败");
        stream.write_all(req.as_bytes()).unwrap();
        let mut resp_text = String::new();
        stream.read_to_string(&mut resp_text).unwrap();
        assert!(resp_text.starts_with("HTTP/1.1 200 OK\r\n"));

        assert!(server.is_connected());
        let fresh = server
            .latest_fresh_snapshot(Duration::from_secs(5))
            .expect("刚收到的快照应处于新鲜窗口内");
        assert_eq!(fresh.title, "Never Gonna Give You Up");
        assert!(server.latest_fresh_snapshot(Duration::ZERO).is_none());

        // 模拟快照与心跳均已过期（超过 10 秒）
        if let Some(expired_at) = Instant::now().checked_sub(Duration::from_secs(10)) {
            if let Some(running) = &server.running {
                let mut guard = running.shared.lock().unwrap();
                if let Some(s) = guard.latest.as_mut() {
                    s.received_at = expired_at;
                }
                guard.last_valid_at = Some(expired_at);
            }
            assert!(!server.is_connected());
            assert!(server.latest_fresh_snapshot(Duration::from_secs(5)).is_none());
        }

        server.stop();
        assert!(!server.is_connected());
        assert!(server.latest_fresh_snapshot(Duration::from_secs(5)).is_none());
    }

    #[test]
    fn ensure_bridge_token_preserves_existing_and_generates_unique_hex() {
        assert_eq!(ensure_bridge_token("  custom-tok  "), "custom-tok");
        let a = ensure_bridge_token("");
        let b = ensure_bridge_token("   ");
        assert_eq!(a.len(), 32);
        assert_eq!(b.len(), 32);
        assert_ne!(a, b);
        assert!(a.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')));
    }

    #[test]
    fn extension_bundle_renders_valid_manifest_and_injects_port_token() {
        let token = "0123456789abcdef0123456789abcdef";
        let bundle = render_extension_files(29876, token).expect("模板替换不应失败");

        let manifest: serde_json::Value =
            serde_json::from_str(&bundle.manifest_json).expect("manifest.json 必须是合法 JSON");
        assert_eq!(manifest["manifest_version"], 3);
        let hosts = manifest["host_permissions"]
            .as_array()
            .expect("host_permissions 必须为数组");
        assert!(hosts.iter().any(|v| v == "http://127.0.0.1/*"));
        assert!(hosts.iter().any(|v| v == "https://www.youtube.com/*"));
        assert!(hosts.iter().any(|v| v == "https://music.youtube.com/*"));
        assert!(hosts.iter().any(|v| v == "https://www.bilibili.com/*"));
        assert!(hosts.iter().any(|v| v == "https://open.spotify.com/*"));
        assert!(hosts.iter().any(|v| v == "https://music.163.com/*"));
        assert!(hosts.iter().any(|v| v == "https://music.apple.com/*"));
        assert!(hosts.iter().any(|v| v == "https://y.qq.com/*"));
        assert!(manifest.get("permissions").is_none());

        assert!(bundle
            .background_js
            .contains("http://127.0.0.1:29876/event"));
        assert!(bundle.background_js.contains(token));
        assert!(!bundle.background_js.contains("__WACISLAND_PORT__"));
        assert!(!bundle.background_js.contains("__WACISLAND_TOKEN__"));
        assert!(!bundle.content_js.is_empty());

        // 校验非法参数防护
        assert!(render_extension_files(0, token).is_err());
        assert!(render_extension_files(29876, "").is_err());
        assert!(render_extension_files(29876, "bad\"token").is_err());
    }
}
