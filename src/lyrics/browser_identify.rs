//! 浏览器来源专属双层歌名识别模块（与原生音乐播放器算法完全隔离）。
//! - 第一层（零扩展）：Windows 原生 UIA 浅层剪枝读取浏览器 URL → YouTube 流式官方卡片/说明栏 或 B站多P/简介。
//! - 第二层（低分/未命中兜底）：免 Key iTunes Search 跨语种反向标准化 + 收敛离线去噪双向核验。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Deserializer};
use windows::core::{Interface, PWSTR};
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RPC_E_CHANGED_MODE};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationCacheRequest,
    IUIAutomationElement, IUIAutomationValuePattern, UIA_ComboBoxControlTypeId,
    UIA_ControlTypePropertyId, UIA_CustomControlTypeId, UIA_EditControlTypeId,
    UIA_GroupControlTypeId, UIA_PaneControlTypeId, UIA_ToolBarControlTypeId, UIA_ValuePatternId,
    UIA_WindowControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible,
};

use crate::lyrics::http::{http_get, http_get_stream, url_encode, StreamAction};
use crate::lyrics::scoring::{
    build_track_query_inner, is_cjk_ideograph, normalize_token, to_simplified_chinese,
};

const YOUTUBE_STREAM_MAX_BYTES: usize = 4 * 1024 * 1024;
const HTTP_TIMEOUT_MS: u64 = 1800;
const YOUTUBE_TIMEOUT_MS: u64 = 2400;
const TRANSIENT_NEG_TTL: Duration = Duration::from_secs(45);
const UIA_TIMEOUT_MS: u32 = 1500;
const UIA_WALK_BUDGET: Duration = Duration::from_millis(150);
const UIA_TIMEOUT_COOLDOWN: Duration = Duration::from_secs(30);
const UIA_MAX_DEPTH: usize = 10;
const UIA_MAX_NODES: usize = 128;
const UIA_MAX_CHILDREN: usize = 24;
const BILI_MAX_PAGES: usize = 500;
pub(crate) const FALLBACK_TRIGGER_SCORE: i32 = 85;

/// 仅浏览器来源构造的上下文，原生音乐播放器为 `None`。
#[derive(Debug, Clone)]
pub(crate) struct BrowserTrackContext {
    pub app_id: String,
    pub raw_title: String,
    pub raw_artist: String,
    pub raw_album: String,
    pub duration_secs: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ResolvedBrowserTrack {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: f64,
    /// 仅在采用独立录音室时长（如 iTunes）时开启严格时长判定；沿用视频总长时必须走浏览器宽松容差。
    pub use_strict_duration: bool,
    /// B站多P等容易与其他分集共享标题键的结果必须跳过共享缓存。
    pub skip_cache: bool,
    pub source_tag: &'static str,
}

enum FetchOutcome<V> {
    Hit(V),
    NotFound,
    Transient,
}

struct LruMap<V, const CAP: usize>(VecDeque<(String, Option<V>, Option<Instant>)>);

impl<V, const CAP: usize> Default for LruMap<V, CAP> {
    fn default() -> Self {
        Self(VecDeque::new())
    }
}

impl<V: Clone, const CAP: usize> LruMap<V, CAP> {
    fn get(&mut self, key: &str) -> Option<Option<V>> {
        let now = Instant::now();
        let pos = self.0.iter().position(|(k, _, _)| k == key)?;
        if self.0[pos].2.is_some_and(|exp| now >= exp) {
            self.0.remove(pos);
            return None;
        }
        // 命中时移至队首实现真 LRU
        let entry = self.0.remove(pos)?;
        let val = entry.1.clone();
        self.0.push_front(entry);
        Some(val)
    }

    fn insert_outcome(&mut self, key: String, outcome: FetchOutcome<V>) -> Option<V> {
        let now = Instant::now();
        let (val, expires_at) = match outcome {
            FetchOutcome::Hit(v) => (Some(v), None),
            FetchOutcome::NotFound => (None, None),
            FetchOutcome::Transient => (None, Some(now + TRANSIENT_NEG_TTL)),
        };
        self.0.retain(|(k, _, _)| k != &key);
        if self.0.len() >= CAP {
            self.0.pop_back();
        }
        self.0.push_front((key, val.clone(), expires_at));
        val
    }

    fn get_or_fetch(
        &mut self,
        key: String,
        cancel: &AtomicBool,
        f: impl FnOnce() -> FetchOutcome<V>,
    ) -> Option<V> {
        if let Some(cached) = self.get(&key) {
            return cached;
        }
        let outcome = f();
        if cancel.load(Ordering::Relaxed) {
            return match outcome {
                FetchOutcome::Hit(v) => Some(v),
                FetchOutcome::NotFound | FetchOutcome::Transient => None,
            };
        }
        self.insert_outcome(key, outcome)
    }
}

/// 驻留于歌词 worker 单线程的小容量识别缓存与常驻 UIA 实例（常态数十 KB，极端 500P 合集约数百 KB）。
#[derive(Default)]
pub(crate) struct BrowserIdentifyCache {
    youtube: LruMap<YoutubeMeta, 16>,
    bilibili: LruMap<BiliMeta, 16>,
    itunes: LruMap<(String, String, f64), 32>,
    uia: UiaState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MediaUrl {
    Youtube { id: String, yt_music: bool },
    Bilibili { bvid: String, page: usize },
}

#[derive(Debug, Clone, Default)]
struct YoutubeMeta {
    title: String,
    channel: String,
    duration: f64,
    cards: Vec<(String, String, String)>,
    credits: (Option<String>, Option<String>),
}

#[derive(Debug, Clone)]
struct BiliMeta {
    title: String,
    owner: String,
    duration: f64,
    credits: (Option<String>, Option<String>),
    pages: Vec<(usize, String, f64)>,
}

/// 标题含典型多曲合集/歌单/串烧关键词时，跳过 Fast Path 短路并直进 L1 读取真实分集（如 B站 ?p=N）。
pub(crate) fn looks_like_compilation_title(raw_title: &str) -> bool {
    const KEYWORDS: &[&str] = &["合集", "精选", "歌单", "连播", "串烧"];
    let simp = to_simplified_chinese(raw_title);
    KEYWORDS.iter().any(|kw| simp.contains(kw))
}

/// 第一层解析结果：`(识别到的曲目, 是否为多P视频)`；多P 标记即便当集无标题也会传出以防污染共享负缓存。
pub(crate) fn resolve_layer1(
    ctx: &BrowserTrackContext,
    cache: &mut BrowserIdentifyCache,
    cancel: &AtomicBool,
) -> (Option<ResolvedBrowserTrack>, bool) {
    if cancel.load(Ordering::Relaxed) {
        return (None, false);
    }
    let Some((url, win_prio)) = cache.uia.read_browser_url(&ctx.app_id, &ctx.raw_title, cancel)
    else {
        return (None, false);
    };
    let Some(parsed) = parse_media_url(&url) else {
        return (None, false);
    };
    match parsed {
        MediaUrl::Youtube { yt_music: true, .. } => (None, false), // YTM SMTC 已含标准曲目
        MediaUrl::Youtube { id, .. } => {
            let meta = if let Some(cached) = cache.youtube.get(&id) {
                cached
            } else {
                let accept_lang = pick_accept_language(&ctx.raw_title);
                // 移除强制 &hl=en，避免华语/日韩 Content ID 被翻译成英文导致国内词源失配
                let path = format!("/watch?v={id}");
                let hdrs = format!("Accept-Language: {accept_lang}\r\nAccept: text/html\r\n");
                let mut parser = YoutubeStreamParser::new(&id);
                let st = http_get_stream(
                    "www.youtube.com",
                    443,
                    true,
                    &path,
                    &hdrs,
                    cancel,
                    Instant::now() + Duration::from_millis(YOUTUBE_TIMEOUT_MS),
                    YOUTUBE_STREAM_MAX_BYTES,
                    |chunk| parser.push(chunk),
                );
                if cancel.load(Ordering::Relaxed) {
                    return (None, false);
                }
                match st {
                    Some(200) => {
                        let outcome = match parser.finish() {
                            Some(m) => FetchOutcome::Hit(m),
                            None => FetchOutcome::NotFound,
                        };
                        cache.youtube.insert_outcome(id, outcome)
                    }
                    None if parser.got_details => {
                        // 流式超时但主 videoDetails 已就绪：仅本次抢救使用，不写永久缓存也不写负缓存
                        parser.finish()
                    }
                    _ => cache.youtube.insert_outcome(id, FetchOutcome::Transient),
                }
            };
            (meta.and_then(|m| select_youtube_identity(&m, ctx, win_prio)), false)
        }
        MediaUrl::Bilibili { bvid, page } => {
            let Some(meta) = cache.bilibili.get_or_fetch(bvid.clone(), cancel, || {
                let path = format!("/x/web-interface/view?bvid={bvid}");
                let hdrs = "Referer: https://www.bilibili.com/\r\nAccept: application/json\r\n";
                let Some((st, body)) = http_get(
                    "api.bilibili.com",
                    &path,
                    hdrs,
                    cancel,
                    Instant::now() + Duration::from_millis(HTTP_TIMEOUT_MS),
                ) else {
                    return FetchOutcome::Transient;
                };
                if st != 200 || body.is_empty() {
                    return FetchOutcome::Transient;
                }
                parse_bilibili_outcome(&body)
            }) else {
                return (None, false);
            };
            select_bilibili_identity(&meta, page, ctx, win_prio)
        }
    }
}

pub(crate) fn resolve_layer2_itunes(
    ctx: &BrowserTrackContext,
    cache: &mut BrowserIdentifyCache,
    cancel: &AtomicBool,
) -> Option<ResolvedBrowserTrack> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let term = build_itunes_term(&ctx.raw_title, &ctx.raw_artist);
    if term.is_empty() {
        return None;
    }
    let country = pick_itunes_country(&term);
    let key = format!(
        "{}|{}|{}",
        country,
        normalize_token(&term),
        (ctx.duration_secs / 5.0).round().max(0.0) as u32
    );
    let (title, artist, dur) = cache.itunes.get_or_fetch(key, cancel, || {
        let path = format!(
            "/search?term={}&entity=song&limit=8&country={country}",
            url_encode(&term)
        );
        let Some((st, body)) = http_get(
            "itunes.apple.com",
            &path,
            "Accept: application/json\r\n",
            cancel,
            Instant::now() + Duration::from_millis(HTTP_TIMEOUT_MS),
        ) else {
            return FetchOutcome::Transient;
        };
        if st != 200 || body.is_empty() {
            return FetchOutcome::Transient;
        }
        let Ok(resp) = serde_json::from_slice::<ItunesResp>(&body) else {
            return FetchOutcome::Transient;
        };
        match pick_best_itunes(&resp.results, ctx) {
            Some(v) => FetchOutcome::Hit(v),
            None => FetchOutcome::NotFound,
        }
    })?;
    // 优先采用 iTunes 录音室时长并走严格判定；无有效录音室时长时退回视频时长且必须走宽松容差
    let has_studio_dur = dur > 10.0;
    Some(ResolvedBrowserTrack {
        title,
        artist,
        album: String::new(),
        duration_secs: if has_studio_dur { dur } else { ctx.duration_secs },
        use_strict_duration: has_studio_dur,
        skip_cache: false,
        source_tag: "iTunes 反向标准化",
    })
}

/// 生成收敛的离线去噪标题兜底词：剥离括号与词级噪音后，仅当首词含 CJK/假名/韩文时取首词，
/// 纯拉丁多词歌名（如 "Shape of You"）保留去噪后的完整标题避免误斩。
pub(crate) fn build_title_only_fallback(raw_title: &str) -> Option<String> {
    let cleaned = strip_noise_tags(raw_title);
    if cleaned.is_empty() {
        return None;
    }
    if has_title_separator(&cleaned) {
        return (normalize_token(&cleaned).chars().count() >= 2).then_some(cleaned);
    }
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    if words.len() >= 2 {
        let stripped_words: Vec<&str> = words
            .into_iter()
            .filter(|w| !is_standalone_noise_word(w))
            .collect();
        if stripped_words.len() >= 2 {
            let first = stripped_words[0];
            if first.chars().any(is_cjk_like) && normalize_token(first).chars().count() >= 2 {
                return Some(first.to_string());
            }
            let joined = stripped_words.join(" ");
            return (normalize_token(&joined).chars().count() >= 2).then_some(joined);
        }
        if let Some(&only) = stripped_words.first() {
            if normalize_token(only).chars().count() >= 2 {
                return Some(only.to_string());
            }
        }
    }
    (normalize_token(&cleaned).chars().count() >= 2).then_some(cleaned)
}

pub(crate) fn verify_reverse_match(
    ctx: &BrowserTrackContext,
    matched_title: &str,
    matched_artist: &str,
    matched_duration: Option<f64>,
) -> bool {
    let rt = normalize_token(&ctx.raw_title);
    let ra = normalize_token(&ctx.raw_artist);
    let ct = normalize_token(matched_title);
    let ct_strip = normalize_token(&strip_parens(matched_title));
    let title_ok = (!ct.is_empty() && token_hits(&rt, &ct))
        || (!ct_strip.is_empty() && token_hits(&rt, &ct_strip));
    if rt.is_empty() || !title_ok {
        return false;
    }
    let dur_diff = matched_duration
        .filter(|&d| d.is_finite() && d > 10.0 && ctx.duration_secs.is_finite() && ctx.duration_secs > 10.0)
        .map(|d| (d - ctx.duration_secs).abs());
    if matches!(dur_diff, Some(d) if d > 40.0) {
        return false;
    }
    let raw_t_low = to_simplified_chinese(&ctx.raw_title).to_ascii_lowercase();
    let raw_a_low = to_simplified_chinese(&ctx.raw_artist).to_ascii_lowercase();
    let artist_hit = artist_token_hits(&rt, &ra, &raw_t_low, &raw_a_low, matched_artist);
    artist_hit || matches!(dur_diff, Some(d) if d <= 8.0)
}

// --- Windows 原生 UIA（CUIAutomation8 + 超时 + 浅层剪枝 + 线程常驻复用） ---

const BROWSER_EXES: &[(&str, &str)] = &[
    ("msedge", "msedge.exe"),
    ("microsoftedge", "msedge.exe"),
    ("edge", "msedge.exe"),
    ("chrome", "chrome.exe"),
    ("chromium", "chromium.exe"),
    ("firefox", "firefox.exe"),
    ("brave", "brave.exe"),
    ("bravesoftware", "brave.exe"),
    ("opera_gx", "opera.exe"),
    ("operagx", "opera.exe"),
    ("operastable", "opera.exe"),
    ("operasoftware", "opera.exe"),
    ("opera", "opera.exe"),
    ("vivaldi", "vivaldi.exe"),
    ("arc", "arc.exe"),
    ("zen", "zen.exe"),
    ("zen_browser", "zen.exe"),
    ("zenbrowser", "zen.exe"),
    ("floorp", "floorp.exe"),
    ("waterfox", "waterfox.exe"),
    ("librewolf", "librewolf.exe"),
    ("thorium", "thorium.exe"),
    ("qqbrowser", "qqbrowser.exe"),
    ("360chromex", "360chromex.exe"),
    ("360chrome", "360chrome.exe"),
];

struct ComGuard(bool);
impl ComGuard {
    fn init_mta() -> Option<Self> {
        // SAFETY: 仅在歌词后台线程配对初始化/释放 MTA
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Some(Self(true))
        } else if hr == RPC_E_CHANGED_MODE {
            Some(Self(false))
        } else {
            None
        }
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: 仅由本守卫成功初始化时调用
            unsafe { CoUninitialize() };
        }
    }
}

#[derive(Default)]
struct UiaState {
    // 字段顺序强制：uia 必须在 _com 之前声明，确保先释放 COM 接口再 CoUninitialize
    uia: Option<IUIAutomation>,
    _com: Option<ComGuard>,
    init_failed: bool,
    cooldown_until: Option<Instant>,
}

impl UiaState {
    fn ensure_init(&mut self) -> Option<&IUIAutomation> {
        if self.uia.is_some() {
            return self.uia.as_ref();
        }
        if self.init_failed {
            return None;
        }
        let Some(com) = ComGuard::init_mta() else {
            self.init_failed = true;
            return None;
        };
        // SAFETY: 在当前 worker 线程创建常驻 UIA 实例，优先使用带超时控制的 CUIAutomation8
        let uia: Option<IUIAutomation> = unsafe {
            let inst = CoCreateInstance::<_, IUIAutomation>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                .or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER))
                .ok();
            if let Some(ref u) = inst {
                if let Ok(u2) = u.cast::<IUIAutomation2>() {
                    let _ = u2.SetTransactionTimeout(UIA_TIMEOUT_MS);
                    let _ = u2.SetConnectionTimeout(UIA_TIMEOUT_MS);
                }
            }
            inst
        };
        if let Some(u) = uia {
            self._com = Some(com);
            self.uia = Some(u);
            self.uia.as_ref()
        } else {
            self.init_failed = true;
            None
        }
    }

    fn read_browser_url(
        &mut self,
        app_id: &str,
        smtc_title: &str,
        cancel: &AtomicBool,
    ) -> Option<(String, u8)> {
        if cancel.load(Ordering::Relaxed)
            || self.cooldown_until.is_some_and(|until| Instant::now() < until)
        {
            return None;
        }
        let expected_exe = match_expected_browser_exe(app_id);
        let mut ctx = EnumCtx {
            expected_exe,
            title_hint: normalize_token(smtc_title),
            fg_hwnd: unsafe { GetForegroundWindow().0 as isize },
            candidates: Vec::with_capacity(8),
        };
        // SAFETY: 同步枚举顶层窗口，回调期间 ctx 有效
        unsafe {
            let _ = EnumWindows(
                Some(enum_browser_proc),
                LPARAM((&mut ctx as *mut EnumCtx) as isize),
            );
        }
        if ctx.candidates.is_empty() || cancel.load(Ordering::Relaxed) {
            return None;
        }
        ctx.candidates.sort_by(|a, b| b.0.cmp(&a.0));
        let targets = select_uia_candidates(&ctx.candidates);
        let uia = self.ensure_init()?;
        let walk_deadline = Instant::now() + UIA_WALK_BUDGET;
        for &(prio, raw_hwnd) in targets {
            if cancel.load(Ordering::Relaxed) || Instant::now() >= walk_deadline {
                break;
            }
            // SAFETY: raw_hwnd 来自刚完成的 EnumWindows；浅层 BFS 剪枝网页 DOM、标签栏与菜单栏
            unsafe {
                let Ok(root) = uia.ElementFromHandle(HWND(raw_hwnd as *mut _)) else {
                    continue;
                };
                if let Some(url) = find_address_bar_url(uia, root, walk_deadline, cancel) {
                    self.cooldown_until = None;
                    return Some((url, prio));
                }
            }
        }
        // 遍历触及时间预算未命中时进入短暂冷却，避免浏览器高负载期间反复触发 UIA
        if !cancel.load(Ordering::Relaxed) && Instant::now() >= walk_deadline {
            self.cooldown_until = Some(Instant::now() + UIA_TIMEOUT_COOLDOWN);
        }
        None
    }
}

unsafe fn find_address_bar_url(
    uia: &IUIAutomation,
    root: IUIAutomationElement,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Option<String> {
    let walker = uia.ControlViewWalker().ok()?;
    // 预载 ControlType 在入队前过滤，仅将容器节点入队，避免多标签页与工具栏按钮耗尽预算并减半 IPC
    let cache_req: IUIAutomationCacheRequest = uia.CreateCacheRequest().ok()?;
    let _ = cache_req.AddProperty(UIA_ControlTypePropertyId);
    let mut queue: VecDeque<(IUIAutomationElement, usize)> = VecDeque::with_capacity(32);
    queue.push_back((root, 0));
    let mut visited = 0usize;

    while let Some((node, depth)) = queue.pop_front() {
        if visited >= UIA_MAX_NODES || cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
            break;
        }
        visited += 1;

        if depth >= UIA_MAX_DEPTH {
            continue;
        }
        let mut child_opt = walker.GetFirstChildElementBuildCache(&node, &cache_req).ok();
        let mut scanned_siblings = 0usize;
        let mut enqueued = 0usize;
        while let Some(child) = child_opt {
            if enqueued >= UIA_MAX_CHILDREN
                || scanned_siblings >= 64
                || visited + queue.len() >= UIA_MAX_NODES
                || cancel.load(Ordering::Relaxed)
                || Instant::now() >= deadline
            {
                break;
            }
            scanned_siblings += 1;
            let next = walker.GetNextSiblingElementBuildCache(&child, &cache_req).ok();
            if let Ok(ctrl_type) = child.CachedControlType() {
                if ctrl_type == UIA_EditControlTypeId {
                    if let Some(text) = child
                        .GetCurrentPattern(UIA_ValuePatternId)
                        .ok()
                        .and_then(|p| p.cast::<IUIAutomationValuePattern>().ok())
                        .and_then(|v| v.CurrentValue().ok())
                        .map(|s| s.to_string())
                    {
                        if parse_media_url(&text).is_some() {
                            return Some(text);
                        }
                    }
                } else if ctrl_type == UIA_WindowControlTypeId
                    || ctrl_type == UIA_PaneControlTypeId
                    || ctrl_type == UIA_ToolBarControlTypeId
                    || ctrl_type == UIA_GroupControlTypeId
                    || ctrl_type == UIA_CustomControlTypeId
                    || ctrl_type == UIA_ComboBoxControlTypeId
                {
                    queue.push_back((child, depth + 1));
                    enqueued += 1;
                }
            }
            child_opt = next;
        }
    }
    None
}

struct EnumCtx {
    expected_exe: &'static str,
    title_hint: String,
    fg_hwnd: isize,
    candidates: Vec<(u8, isize)>,
}

/// 精确匹配浏览器进程名，防止 contains("arc") / contains("edge") 误判其他应用。
fn match_expected_browser_exe(app_id: &str) -> &'static str {
    let trimmed = app_id.trim();
    if trimmed.is_empty() {
        return "";
    }
    let lower = trimmed.to_ascii_lowercase();
    let tail = lower.rsplit(['\\', '/']).next().unwrap_or(&lower);
    let stem = tail.strip_suffix(".exe").unwrap_or(tail);
    if let Some(&(_, exe)) = BROWSER_EXES.iter().find(|&&(k, _)| k == stem) {
        return exe;
    }
    // 兼容 Windows AUMID（如 Chrome._crx_...、Microsoft.MicrosoftEdge.Stable_...）
    for tok in lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        if tok.is_empty() {
            continue;
        }
        if let Some(&(_, exe)) = BROWSER_EXES.iter().find(|&&(k, _)| k == tok) {
            return exe;
        }
    }
    ""
}

/// 栈上 UTF-16 文件名与 ASCII 小写目标比对，零堆分配。
fn utf16_basename_eq_ascii_lower(path_u16: &[u16], expected_lower_ascii: &str) -> bool {
    let start = path_u16
        .iter()
        .rposition(|&c| c == b'\\' as u16 || c == b'/' as u16)
        .map_or(0, |i| i + 1);
    let base = &path_u16[start..];
    if base.len() != expected_lower_ascii.len() {
        return false;
    }
    base.iter().zip(expected_lower_ascii.bytes()).all(|(&u, eb)| {
        u <= 0x7F && (u as u8).to_ascii_lowercase() == eb
    })
}

fn process_matches_browser(pid: u32, expected_exe: &str) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: 只读进程映像查询并立即释放句柄
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            h,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(h);
        if !ok || len == 0 {
            return false;
        }
        let slice = &buf[..(len as usize).min(buf.len())];
        if !expected_exe.is_empty() {
            utf16_basename_eq_ascii_lower(slice, expected_exe)
        } else {
            BROWSER_EXES
                .iter()
                .any(|&(_, e)| utf16_basename_eq_ascii_lower(slice, e))
        }
    }
}

/// 纯 Win32 窗口标题白名单预过滤：仅放行 YouTube 视频页（排除 YTM/Studio/首页）与 B站视频/播单/稍后再看页（排除直播间/首页），
/// 避免在 Twitch、B站直播或普通网页上调用 UIA 唤醒 Chromium 内部无障碍树导致卡顿或崩溃。
fn is_supported_media_window_title(raw_title: &str) -> bool {
    let trimmed = raw_title.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains(" - youtube music") || lower.contains(" - youtube studio") {
        return false;
    }
    if lower.contains(" - youtube") {
        return true;
    }
    if lower.contains("哔哩哔哩直播")
        || lower.contains("嗶哩嗶哩直播")
        || lower.contains("bilibili直播")
        || lower.contains("live.bilibili")
        || lower.contains("干杯~-bilibili")
        || lower.contains("干杯~ - bilibili")
        || lower.contains("乾杯~-bilibili")
        || lower.contains("乾杯~ - bilibili")
    {
        return false;
    }
    lower.contains("_bilibili")
        || lower.contains("- bilibili")
        || lower.contains("-哔哩哔哩")
        || lower.contains("-嗶哩嗶哩")
}

/// 剥离窗口标题前导未读计数 "(N) " 及尾部平台/浏览器后缀，避免短歌名（"OK"/"7"/"爱"）失去 prio=3。
fn strip_browser_window_chrome(raw_title: &str) -> &str {
    let mut s = raw_title.trim();
    if let Some(rest) = s.strip_prefix('(') {
        if let Some(end) = rest.find(") ") {
            if !rest[..end].is_empty() && rest[..end].bytes().all(|b| b.is_ascii_digit()) {
                s = rest[end + 2..].trim_start();
            }
        }
    }
    let lower = s.to_ascii_lowercase();
    const CUTS: &[&str] = &[
        " - youtube",
        "_哔哩哔哩",
        "_嗶哩嗶哩",
        "-稍后再看-哔哩哔哩",
        "-稍後再看-嗶哩嗶哩",
        "-哔哩哔哩",
        "-嗶哩嗶哩",
        "_bilibili",
        " - bilibili",
    ];
    let mut cut = s.len();
    for pat in CUTS {
        if let Some(pos) = lower.find(pat) {
            if s.is_char_boundary(pos) && pos < cut {
                cut = pos;
            }
        }
    }
    s[..cut].trim()
}

/// 收紧 UIA 探测窗口范围：存在标题直接命中（prio=3）时仅查匹配窗口，否则最多查 1 个最高优先目标窗口。
fn select_uia_candidates(sorted_candidates: &[(u8, isize)]) -> &[(u8, isize)] {
    let Some(&(top_prio, _)) = sorted_candidates.first() else {
        return &[];
    };
    if top_prio >= 3 {
        let hit_count = sorted_candidates
            .iter()
            .take_while(|&&(p, _)| p >= 3)
            .count()
            .min(2);
        &sorted_candidates[..hit_count]
    } else {
        &sorted_candidates[..1]
    }
}

unsafe extern "system" fn enum_browser_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumCtx);
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return BOOL(1);
    }
    // 先查窗口标题并按支持平台白名单预过滤，跳过非目标窗口后再 OpenProcess，避免无故触发 UIA
    if GetWindowTextLengthW(hwnd) <= 0 {
        return BOOL(1);
    }
    let mut tbuf = [0u16; 256];
    let tlen = GetWindowTextW(hwnd, &mut tbuf);
    if tlen <= 0 {
        return BOOL(1);
    }
    let win_title = String::from_utf16_lossy(&tbuf[..tlen as usize]);
    if !is_supported_media_window_title(&win_title) {
        return BOOL(1);
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if !process_matches_browser(pid, ctx.expected_exe) {
        return BOOL(1);
    }
    let stripped = strip_browser_window_chrome(&win_title);
    let win_norm = normalize_token(if stripped.is_empty() { &win_title } else { stripped });
    let title_hit = !ctx.title_hint.is_empty() && token_hits(&win_norm, &ctx.title_hint);
    let prio = if title_hit {
        3
    } else if hwnd.0 as isize == ctx.fg_hwnd {
        2
    } else {
        1
    };
    ctx.candidates.push((prio, hwnd.0 as isize));
    BOOL(1)
}

// --- URL 解析（YouTube / B站） ---

fn parse_media_url(raw: &str) -> Option<MediaUrl> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 2048 || s.chars().any(char::is_whitespace) {
        return None;
    }
    let body = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(s);
    let end = body.find(['/', '?', '#']).unwrap_or(body.len());
    let host = body[..end].to_ascii_lowercase();
    let rest = &body[end..];
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, q.split('#').next().unwrap_or("")),
        None => (rest.split('#').next().unwrap_or(""), ""),
    };
    let is_yt_id = |v: &str| {
        v.len() == 11 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    let is_bvid = |v: &str| {
        v.len() == 12 && v.starts_with("BV") && v[2..].bytes().all(|b| b.is_ascii_alphanumeric())
    };

    if matches!(
        host.as_str(),
        "www.youtube.com" | "youtube.com" | "m.youtube.com" | "music.youtube.com"
    ) {
        let id = path
            .strip_prefix("/shorts/")
            .or_else(|| path.strip_prefix("/live/"))
            .and_then(|r| r.split('/').next())
            .filter(|v| is_yt_id(v))
            .or_else(|| {
                query
                    .split('&')
                    .find_map(|p| p.strip_prefix("v="))
                    .filter(|v| is_yt_id(v))
            })?;
        return Some(MediaUrl::Youtube {
            id: id.into(),
            yt_music: host == "music.youtube.com",
        });
    }
    if host == "youtu.be" {
        let id = path
            .trim_start_matches('/')
            .split('/')
            .next()
            .filter(|v| is_yt_id(v))?;
        return Some(MediaUrl::Youtube {
            id: id.into(),
            yt_music: false,
        });
    }
    if matches!(host.as_str(), "www.bilibili.com" | "bilibili.com" | "m.bilibili.com") {
        let bvid = path
            .split('/')
            .find(|seg| is_bvid(seg))
            .or_else(|| {
                query
                    .split('&')
                    .find_map(|p| p.strip_prefix("bvid="))
                    .filter(|v| is_bvid(v))
            })?;
        let page = query
            .split('&')
            .find_map(|p| p.strip_prefix("p="))
            .and_then(|n| n.parse().ok())
            .filter(|p| (1..=BILI_MAX_PAGES).contains(p))
            .unwrap_or(1);
        return Some(MediaUrl::Bilibili {
            bvid: bvid.into(),
            page,
        });
    }
    None
}

// --- YouTube 真流式分块 HTML 解析 ---

#[derive(Deserialize)]
struct YtVideoDetails {
    #[serde(rename = "videoId", default)]
    video_id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    author: String,
    #[serde(rename = "lengthSeconds", default)]
    length_seconds: String,
    #[serde(rename = "shortDescription", default)]
    short_description: String,
}

#[derive(Deserialize)]
struct YtAttrSub {
    #[serde(default)]
    content: String,
}

/// secondarySubtitle 格式异常时仅忽略专辑字段，不丢弃整张 Content ID 卡片。
fn de_opt_attr_sub<'de, D: Deserializer<'de>>(d: D) -> Result<Option<YtAttrSub>, D::Error> {
    let val = serde_json::Value::deserialize(d).ok();
    Ok(val.and_then(|v| serde_json::from_value::<YtAttrSub>(v).ok()))
}

#[derive(Deserialize)]
struct YtAttrVm {
    #[serde(default)]
    title: String,
    #[serde(default)]
    subtitle: String,
    #[serde(
        rename = "secondarySubtitle",
        default,
        deserialize_with = "de_opt_attr_sub"
    )]
    secondary_subtitle: Option<YtAttrSub>,
}

#[derive(Deserialize)]
struct YtTextRun {
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct YtText {
    #[serde(rename = "simpleText", default)]
    simple_text: String,
    #[serde(default)]
    runs: Vec<YtTextRun>,
}

impl YtText {
    fn text(self) -> String {
        if !self.simple_text.is_empty() {
            self.simple_text
        } else {
            self.runs.into_iter().map(|r| r.text).collect()
        }
    }
}

#[derive(Deserialize)]
struct YtMetaRow {
    title: Option<YtText>,
    #[serde(default)]
    contents: Vec<YtText>,
}

#[derive(Clone, Copy)]
enum CapKind {
    VideoDetails,
    AttrVm,
    MetaRow,
}

impl CapKind {
    fn max_len(self) -> usize {
        match self {
            Self::VideoDetails => 128 * 1024,
            Self::AttrVm => 32 * 1024,
            Self::MetaRow => 16 * 1024,
        }
    }
}

#[derive(Default)]
struct JsonDepth {
    started: bool,
    depth: usize,
    in_str: bool,
    esc: bool,
}

impl JsonDepth {
    fn feed(&mut self, b: u8) -> Option<bool> {
        if !self.started {
            if b.is_ascii_whitespace() {
                return None;
            }
            if b != b'{' {
                return Some(false);
            }
            self.started = true;
            self.depth = 1;
            return None;
        }
        if self.in_str {
            if self.esc {
                self.esc = false;
            } else if b == b'\\' {
                self.esc = true;
            } else if b == b'"' {
                self.in_str = false;
            }
        } else if b == b'"' {
            self.in_str = true;
        } else if b == b'{' {
            self.depth += 1;
        } else if b == b'}' {
            self.depth = self.depth.saturating_sub(1);
            if self.depth == 0 {
                return Some(true);
            }
        }
        None
    }
}

const YT_KEY_DETAILS: &[u8] = b"\"videoDetails\":";
const YT_KEY_MUSIC_SEC: &[u8] = b"\"videoDescriptionMusicSectionRenderer\":";
const YT_KEY_ATTR_VM: &[u8] = b"\"videoAttributeViewModel\":";
const YT_KEY_META_ROW: &[u8] = b"\"metadataRowRenderer\":";

/// 8KB 分块滑动流式解析器：峰值内存远低于 256KB，提取到核心字段后可立即中止下载。
struct YoutubeStreamParser {
    expected_video_id: String,
    meta: YoutubeMeta,
    got_details: bool,
    got_music_sec: bool,
    in_music_sec: bool,
    sec_depth: JsonDepth,
    attr_vm_count: usize,
    meta_row_count: usize,
    legacy_song: String,
    legacy_artist: String,
    legacy_album: String,
    legacy_cards: Vec<(String, String, String)>,
    legacy_songs_seen: Vec<String>,
    tail: Vec<u8>,
    cap_kind: Option<CapKind>,
    cap_depth: JsonDepth,
    cap_buf: Vec<u8>,
}

impl YoutubeStreamParser {
    fn new(expected_video_id: &str) -> Self {
        Self {
            expected_video_id: expected_video_id.to_string(),
            meta: YoutubeMeta::default(),
            got_details: false,
            got_music_sec: false,
            in_music_sec: false,
            sec_depth: JsonDepth::default(),
            attr_vm_count: 0,
            meta_row_count: 0,
            legacy_song: String::new(),
            legacy_artist: String::new(),
            legacy_album: String::new(),
            legacy_cards: Vec::new(),
            legacy_songs_seen: Vec::new(),
            tail: Vec::with_capacity(64),
            cap_kind: None,
            cap_depth: JsonDepth::default(),
            cap_buf: Vec::new(),
        }
    }

    fn flush_legacy_card(&mut self) {
        if !self.legacy_song.is_empty() && !self.legacy_artist.is_empty() {
            self.legacy_cards.push((
                std::mem::take(&mut self.legacy_song),
                std::mem::take(&mut self.legacy_artist),
                std::mem::take(&mut self.legacy_album),
            ));
        } else {
            self.legacy_song.clear();
            self.legacy_artist.clear();
            self.legacy_album.clear();
        }
    }

    fn push(&mut self, chunk: &[u8]) -> StreamAction {
        let mut combined_owned;
        let data = if self.tail.is_empty() {
            chunk
        } else {
            combined_owned = Vec::with_capacity(self.tail.len() + chunk.len());
            combined_owned.extend_from_slice(&self.tail);
            combined_owned.extend_from_slice(chunk);
            self.tail.clear();
            &combined_owned
        };

        let mut i = 0usize;
        while i < data.len() {
            // 外层 musicSection 同步维护括号深度（仅当非进入标记本身后的字节）
            if self.in_music_sec && self.cap_kind.is_none() {
                if !self.sec_depth.in_str
                    && self.attr_vm_count < 4
                    && data[i] == b'"'
                    && starts_or_partial(&data[i..], YT_KEY_ATTR_VM)
                {
                    if data[i..].len() < YT_KEY_ATTR_VM.len() {
                        // 尚未喂入 sec_depth，安全保留到下一 chunk 再整体判定
                        self.tail.extend_from_slice(&data[i..]);
                        break;
                    }
                    for &kb in YT_KEY_ATTR_VM {
                        let _ = self.sec_depth.feed(kb);
                    }
                    self.start_cap(CapKind::AttrVm);
                    self.attr_vm_count += 1;
                    i += YT_KEY_ATTR_VM.len();
                    continue;
                }
                if let Some(done) = self.sec_depth.feed(data[i]) {
                    self.in_music_sec = false;
                    if done {
                        self.got_music_sec = true;
                    }
                }
                i += 1;
                continue;
            }

            if let Some(kind) = self.cap_kind {
                let b = data[i];
                i += 1;
                if self.in_music_sec && matches!(kind, CapKind::AttrVm) {
                    if let Some(ok) = self.sec_depth.feed(b) {
                        self.in_music_sec = false;
                        if ok {
                            self.got_music_sec = true;
                        }
                    }
                }
                if !self.cap_depth.started && b.is_ascii_whitespace() {
                    continue;
                }
                if !self.cap_depth.started && b != b'{' {
                    self.abort_cap();
                    continue;
                }
                if self.cap_buf.len() >= kind.max_len() {
                    self.abort_cap();
                    continue;
                }
                self.cap_buf.push(b);
                if let Some(done) = self.cap_depth.feed(b) {
                    if done {
                        self.finish_cap(kind);
                    } else {
                        self.abort_cap();
                    }
                }
                continue;
            }

            // 顶层扫描：只对 '"' 触发关键标记前缀比对
            let Some(rel) = data[i..].iter().position(|&b| b == b'"') else {
                break;
            };
            i += rel;
            let rem = &data[i..];

            if !self.got_details && starts_or_partial(rem, YT_KEY_DETAILS) {
                if rem.len() < YT_KEY_DETAILS.len() {
                    self.tail.extend_from_slice(rem);
                    break;
                }
                self.start_cap(CapKind::VideoDetails);
                i += YT_KEY_DETAILS.len();
                continue;
            }
            if !self.got_music_sec && !self.in_music_sec && starts_or_partial(rem, YT_KEY_MUSIC_SEC)
            {
                if rem.len() < YT_KEY_MUSIC_SEC.len() {
                    self.tail.extend_from_slice(rem);
                    break;
                }
                self.in_music_sec = true;
                self.sec_depth = JsonDepth::default();
                i += YT_KEY_MUSIC_SEC.len();
                continue;
            }
            if self.meta.cards.is_empty()
                && self.meta_row_count < 12
                && starts_or_partial(rem, YT_KEY_META_ROW)
            {
                if rem.len() < YT_KEY_META_ROW.len() {
                    self.tail.extend_from_slice(rem);
                    break;
                }
                self.start_cap(CapKind::MetaRow);
                self.meta_row_count += 1;
                i += YT_KEY_META_ROW.len();
                continue;
            }
            i += 1;
        }

        if self.got_details && self.got_music_sec {
            return StreamAction::Stop;
        }
        StreamAction::Continue
    }

    fn start_cap(&mut self, kind: CapKind) {
        self.cap_kind = Some(kind);
        self.cap_depth = JsonDepth::default();
        self.cap_buf.clear();
    }

    fn abort_cap(&mut self) {
        self.cap_kind = None;
        self.cap_depth = JsonDepth::default();
        self.cap_buf.clear();
    }

    fn finish_cap(&mut self, kind: CapKind) {
        match kind {
            CapKind::VideoDetails => {
                if let Ok(vd) = serde_json::from_slice::<YtVideoDetails>(&self.cap_buf) {
                    // 校验 videoId 防止广告/预播内嵌片段的 videoDetails 提前锁死并污染缓存
                    let id_ok = self.expected_video_id.is_empty()
                        || vd.video_id.is_empty()
                        || vd.video_id == self.expected_video_id;
                    if id_ok && (!vd.title.trim().is_empty() || !vd.length_seconds.trim().is_empty())
                    {
                        self.meta.title = vd.title.trim().into();
                        self.meta.channel = vd.author.trim().into();
                        self.meta.duration = vd
                            .length_seconds
                            .parse::<f64>()
                            .ok()
                            .filter(|d| d.is_finite() && *d > 0.0)
                            .unwrap_or(0.0);
                        self.meta.credits = extract_desc_credits(&vd.short_description);
                        self.got_details = true;
                    }
                }
            }
            CapKind::AttrVm => {
                if let Ok(vm) = serde_json::from_slice::<YtAttrVm>(&self.cap_buf) {
                    let (s, a) = (vm.title.trim(), vm.subtitle.trim());
                    if !s.is_empty() && !a.is_empty() {
                        let alb = vm
                            .secondary_subtitle
                            .map(|x| x.content.trim().to_string())
                            .unwrap_or_default();
                        self.meta.cards.push((s.into(), a.into(), alb));
                    }
                }
            }
            CapKind::MetaRow => {
                if let Ok(row) = serde_json::from_slice::<YtMetaRow>(&self.cap_buf) {
                    let raw_k = row.title.map(YtText::text).unwrap_or_default();
                    let k_trim = raw_k.trim();
                    let k_low = k_trim.to_ascii_lowercase();
                    let v = row
                        .contents
                        .into_iter()
                        .next()
                        .map(YtText::text)
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    if !v.is_empty() {
                        let kind = match k_low.as_str() {
                            "song" => Some(0u8),
                            "artist" => Some(1),
                            "album" => Some(2),
                            _ => match k_trim {
                                "曲" | "노래" => Some(0),
                                "アーティスト" | "아티스트" | "演出者" => Some(1),
                                "アルバム" | "앨범" => Some(2),
                                _ => match to_simplified_chinese(k_trim).trim() {
                                    "歌曲" | "曲目" => Some(0),
                                    "艺人" | "歌手" => Some(1),
                                    "专辑" => Some(2),
                                    _ => None,
                                },
                            },
                        };
                        match kind {
                            Some(0) => {
                                // 遇第二首歌曲行时先落盘前一张卡片，保留多曲防串烧保护
                                if !self.legacy_song.is_empty() {
                                    self.flush_legacy_card();
                                }
                                let norm = normalize_token(&v);
                                if !norm.is_empty() && !self.legacy_songs_seen.contains(&norm) {
                                    self.legacy_songs_seen.push(norm);
                                }
                                self.legacy_song = v;
                            }
                            Some(1) if self.legacy_artist.is_empty() => self.legacy_artist = v,
                            Some(2) if self.legacy_album.is_empty() => self.legacy_album = v,
                            _ => {}
                        }
                    }
                }
            }
        }
        self.abort_cap();
    }

    fn finish(mut self) -> Option<YoutubeMeta> {
        self.flush_legacy_card();
        if self.meta.cards.is_empty() {
            if self.legacy_songs_seen.len() <= 1 {
                self.meta.cards = self.legacy_cards;
            } else {
                // 多首不同歌曲：即便部分缺歌手也保留多卡标记，触发下游 cards.len() == 1 防串烧闸门
                self.meta.cards = self.legacy_cards;
                if self.meta.cards.len() <= 1 {
                    self.meta.cards.clear();
                }
            }
        }
        dedup_cards(&mut self.meta.cards);
        (!self.meta.title.is_empty() || !self.meta.cards.is_empty()).then_some(self.meta)
    }
}

fn starts_or_partial(rem: &[u8], key: &[u8]) -> bool {
    let n = rem.len().min(key.len());
    rem[..n] == key[..n]
}

fn dedup_cards(cards: &mut Vec<(String, String, String)>) {
    if cards.len() <= 1 {
        return;
    }
    let mut seen: Vec<(String, String)> = Vec::with_capacity(cards.len());
    cards.retain(|(s, a, _)| {
        let key = (normalize_token(s), normalize_token(a));
        if seen.contains(&key) {
            false
        } else {
            seen.push(key);
            true
        }
    });
}

#[cfg(test)]
fn parse_youtube_html(html: &[u8]) -> Option<YoutubeMeta> {
    let mut parser = YoutubeStreamParser::new("");
    let _ = parser.push(html);
    parser.finish()
}

/// 强制页面元信息与 SMTC 交叉验证，防止背景分页串歌与 SPA 切歌瞬间污染缓存。
fn is_page_aligned_with_smtc(
    page_titles: &[&str],
    page_owner: &str,
    page_dur: f64,
    ctx: &BrowserTrackContext,
    win_prio: u8,
) -> bool {
    let rt = normalize_token(&ctx.raw_title);
    let ra = normalize_token(&ctx.raw_artist);
    let raw_t_low = to_simplified_chinese(&ctx.raw_title).to_ascii_lowercase();
    let raw_a_low = to_simplified_chinese(&ctx.raw_artist).to_ascii_lowercase();

    let title_hit = !rt.is_empty()
        && page_titles.iter().any(|pt| {
            let np = normalize_token(pt);
            !np.is_empty() && token_hits(&rt, &np)
        });
    let owner_hit = !page_owner.trim().is_empty()
        && artist_token_hits(&rt, &ra, &raw_t_low, &raw_a_low, page_owner);
    let dur_diff = (page_dur > 10.0 && ctx.duration_secs > 10.0)
        .then(|| (page_dur - ctx.duration_secs).abs());

    if win_prio < 3 {
        // 非窗口标题命中（背景分页/前景 SPA 切换瞬态）：必须标题重合且时长接近
        title_hit && dur_diff.is_none_or(|d| d <= 15.0)
    } else {
        if matches!(dur_diff, Some(d) if d > 35.0) {
            return false;
        }
        title_hit || (owner_hit && matches!(dur_diff, Some(d) if d <= 20.0))
    }
}

fn select_youtube_identity(
    meta: &YoutubeMeta,
    ctx: &BrowserTrackContext,
    win_prio: u8,
) -> Option<ResolvedBrowserTrack> {
    let mut titles = [""; 2];
    let mut n = 0usize;
    if !meta.title.is_empty() {
        titles[n] = &meta.title;
        n += 1;
    }
    if let Some((song, _, _)) = meta.cards.first() {
        if !song.is_empty() {
            titles[n] = song;
            n += 1;
        }
    }
    if !is_page_aligned_with_smtc(&titles[..n], &meta.channel, meta.duration, ctx, win_prio) {
        return None;
    }

    let total = if ctx.duration_secs > 10.0 {
        ctx.duration_secs
    } else {
        meta.duration
    };
    if meta.cards.len() == 1 {
        let (song, artist, album) = &meta.cards[0];
        return Some(ResolvedBrowserTrack {
            title: song.clone(),
            artist: artist.clone(),
            album: album.clone(),
            duration_secs: total,
            // YouTube MV 常含片头/片尾剧情，沿用视频总长必须走浏览器宽松时长容差
            use_strict_duration: false,
            skip_cache: false,
            source_tag: "YouTube Content ID",
        });
    }
    resolve_desc_credits(
        &meta.credits,
        &meta.title,
        &meta.channel,
        total,
        ctx,
        "YouTube 说明栏标注",
    )
}

#[derive(Deserialize)]
struct BiliResp {
    code: i32,
    data: Option<BiliData>,
}
#[derive(Deserialize)]
struct BiliData {
    #[serde(default)]
    title: String,
    #[serde(default)]
    desc: String,
    #[serde(default)]
    duration: f64,
    owner: Option<BiliOwner>,
    #[serde(default)]
    pages: Vec<BiliPage>,
}
#[derive(Deserialize)]
struct BiliOwner {
    #[serde(default)]
    name: String,
}
#[derive(Deserialize)]
struct BiliPage {
    #[serde(default)]
    page: usize,
    #[serde(default)]
    part: String,
    #[serde(default)]
    duration: f64,
}

fn parse_bilibili_outcome(body: &[u8]) -> FetchOutcome<BiliMeta> {
    let Ok(resp) = serde_json::from_slice::<BiliResp>(body) else {
        return FetchOutcome::Transient;
    };
    if resp.code != 0 {
        // -412/-352 等风控限流或临时错误采用短 TTL 负缓存，避免永久锁死
        return FetchOutcome::Transient;
    }
    let Some(d) = resp.data else {
        return FetchOutcome::NotFound;
    };
    FetchOutcome::Hit(BiliMeta {
        title: d.title.trim().into(),
        owner: d.owner.map(|o| o.name.trim().into()).unwrap_or_default(),
        duration: if d.duration.is_finite() && d.duration > 0.0 { d.duration } else { 0.0 },
        credits: extract_desc_credits(&d.desc),
        pages: d
            .pages
            .into_iter()
            .take(BILI_MAX_PAGES)
            .map(|p| {
                let dur = if p.duration.is_finite() && p.duration > 0.0 { p.duration } else { 0.0 };
                (p.page, p.part.trim().into(), dur)
            })
            .collect(),
    })
}

/// 剥离 B站多P 分集名前导序号（如 "01. " / "02、" / "P2 " / "P03-"），保留真实歌名。
fn strip_bili_part_index(part: &str) -> &str {
    let s = part.trim();
    let rest = s.strip_prefix(['P', 'p']).unwrap_or(s);
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || digits > 3 || digits == rest.len() {
        return s;
    }
    let after = &rest[digits..];
    let trimmed = if let Some(r) = after
        .strip_prefix(". ")
        .or_else(|| after.strip_prefix('.'))
        .or_else(|| after.strip_prefix('、'))
        .or_else(|| after.strip_prefix(" - "))
        .or_else(|| after.strip_prefix('-'))
        .or_else(|| after.strip_prefix('_'))
        .or_else(|| after.strip_prefix(' '))
    {
        r.trim()
    } else {
        return s;
    };
    if trimmed.is_empty() { s } else { trimmed }
}

fn select_bilibili_identity(
    meta: &BiliMeta,
    page: usize,
    ctx: &BrowserTrackContext,
    win_prio: u8,
) -> (Option<ResolvedBrowserTrack>, bool) {
    if meta.pages.len() > 1 {
        // 严格匹配分集号，禁止找不到时静默退回 P1
        let Some((_, part, pdur)) = meta.pages.iter().find(|p| p.0 == page) else {
            return (None, true);
        };
        let part_dur = if *pdur > 10.0 {
            *pdur
        } else {
            ctx.duration_secs
        };
        if !is_page_aligned_with_smtc(&[meta.title.as_str(), part.as_str()], &meta.owner, part_dur, ctx, win_prio) {
            return (None, false);
        }
        let low = part.trim().to_ascii_lowercase();
        let num_only = low.strip_prefix('p').unwrap_or(&low);
        let meaningless = low.is_empty()
            || matches!(low.as_str(), "video" | "audio" | "未命名" | "无标题")
            || (!num_only.is_empty() && num_only.bytes().all(|b| b.is_ascii_digit()));
        if !meaningless {
            let clean_part = strip_bili_part_index(part);
            // 分集名自带分隔符（如 "林俊杰 - 江南"）时不盲套全集简介歌手，交由后续自动拆分
            let artist = if has_title_separator(clean_part) {
                String::new()
            } else {
                meta.credits.1.clone().unwrap_or_default()
            };
            return (
                Some(ResolvedBrowserTrack {
                    title: clean_part.to_string(),
                    artist,
                    album: String::new(),
                    duration_secs: part_dur,
                    use_strict_duration: false,
                    skip_cache: true,
                    source_tag: "B站多P分集标题",
                }),
                true,
            );
        }
        // 即便该分集名为无意义占位（如 "P1"），仍标记 multipart 防止合集主标题写入共享正/负缓存
        return (None, true);
    }

    let dur = if ctx.duration_secs > 10.0 {
        ctx.duration_secs
    } else {
        meta.duration
    };
    if !is_page_aligned_with_smtc(&[meta.title.as_str()], &meta.owner, meta.duration, ctx, win_prio) {
        return (None, false);
    }
    (
        resolve_desc_credits(
            &meta.credits,
            &meta.title,
            &meta.owner,
            dur,
            ctx,
            "B站简介标注",
        ),
        false,
    )
}

fn resolve_desc_credits(
    credits: &(Option<String>, Option<String>),
    page_title: &str,
    page_owner: &str,
    dur: f64,
    ctx: &BrowserTrackContext,
    tag: &'static str,
) -> Option<ResolvedBrowserTrack> {
    if credits.0.is_none() && credits.1.is_none() {
        return None;
    }
    let title = credits.0.clone().unwrap_or_else(|| {
        if !page_title.is_empty() {
            page_title.into()
        } else {
            ctx.raw_title.clone()
        }
    });
    let artist = credits.1.clone().unwrap_or_else(|| {
        if !ctx.raw_artist.is_empty() {
            ctx.raw_artist.clone()
        } else {
            page_owner.into()
        }
    });
    (title != ctx.raw_title || artist != ctx.raw_artist).then(|| ResolvedBrowserTrack {
        title,
        artist,
        album: ctx.raw_album.clone(),
        duration_secs: dur,
        use_strict_duration: false,
        skip_cache: false,
        source_tag: tag,
    })
}

// --- 第二层：免费 iTunes Search API + 反向验证 ---

#[derive(Deserialize)]
struct ItunesResp {
    #[serde(default)]
    results: Vec<ItunesItem>,
}
#[derive(Deserialize)]
struct ItunesItem {
    #[serde(rename = "trackName", default)]
    track_name: String,
    #[serde(rename = "artistName", default)]
    artist_name: String,
    #[serde(rename = "trackTimeMillis", default)]
    track_time_millis: u64,
}

fn pick_best_itunes(items: &[ItunesItem], ctx: &BrowserTrackContext) -> Option<(String, String, f64)> {
    let rt = normalize_token(&ctx.raw_title);
    let ra = normalize_token(&ctx.raw_artist);
    let raw_t_low = to_simplified_chinese(&ctx.raw_title).to_ascii_lowercase();
    let raw_a_low = to_simplified_chinese(&ctx.raw_artist).to_ascii_lowercase();
    let raw_has_cjk_like = strip_noise_tags(&ctx.raw_title).chars().any(is_cjk_like);
    let mut best: Option<(i32, (String, String, f64))> = None;

    for (idx, it) in items.iter().enumerate() {
        let (title, artist) = (it.track_name.trim(), it.artist_name.trim());
        if title.is_empty() || artist.is_empty() {
            continue;
        }
        let dur = it.track_time_millis as f64 / 1000.0;
        let dur_diff =
            (ctx.duration_secs.is_finite() && ctx.duration_secs > 10.0 && dur > 10.0)
                .then(|| (dur - ctx.duration_secs).abs());
        if matches!(dur_diff, Some(d) if d > 45.0) {
            continue;
        }
        let ct = normalize_token(title);
        let ct_strip = normalize_token(&strip_parens(title));
        if ct.is_empty() {
            continue;
        }
        let title_hit =
            token_hits(&rt, &ct) || (!ct_strip.is_empty() && token_hits(&rt, &ct_strip));
        let artist_hit = artist_token_hits(&rt, &ra, &raw_t_low, &raw_a_low, artist);
        // 标题命中时必须同时满足歌手命中或时长相近（<=12s），堵住无时长/长差误配漏洞
        let title_ok = title_hit && (artist_hit || dur_diff.is_some_and(|d| d <= 12.0));
        // 仅按去噪后是否含 CJK/假名/韩文判定跨语种，idx==1 时长门槛对齐 <=3.0s 消除死区间
        let cross_ok = !title_hit
            && !raw_has_cjk_like
            && title.chars().any(is_cjk_like)
            && idx < 3
            && (artist_hit
                || (idx == 0 && matches!(dur_diff, Some(d) if d <= 4.0))
                || (idx == 1 && matches!(dur_diff, Some(d) if d <= 3.0)));
        if !title_ok && !cross_ok {
            continue;
        }

        let mut score = if title_hit {
            if rt == ct { 75 } else { 60 }
        } else {
            54 - idx as i32 * 4
        };
        if artist_hit {
            score += 35;
        }
        if let Some(d) = dur_diff {
            score += if d <= 3.0 {
                28
            } else if d <= 8.0 {
                18
            } else if d <= 18.0 {
                6
            } else if d > 30.0 {
                -20
            } else {
                0
            };
        }
        if idx == 0 {
            score += 5;
        }
        if score >= 75 && best.as_ref().is_none_or(|(b, _)| score > *b) {
            best = Some((score, (title.into(), artist.into(), dur)));
        }
    }
    best.map(|(_, v)| v)
}

fn build_itunes_term(raw_title: &str, raw_artist: &str) -> String {
    // 复用浏览器标题解析器（剥离翻唱署名、噪音括号与频道名），避免将搬运 UP 主与翻唱尾段直接送入 iTunes
    let parsed = build_track_query_inner(true, raw_title, raw_artist, "", 0.0);
    let ct = if !parsed.clean_title.is_empty() {
        let cleaned = strip_noise_tags(&parsed.clean_title);
        if cleaned.is_empty() { parsed.clean_title.clone() } else { cleaned }
    } else {
        strip_noise_tags(raw_title)
    };
    if ct.is_empty() {
        return String::new();
    }
    let ca_src = if parsed.artist_is_channel {
        ""
    } else if !parsed.clean_artist.is_empty() {
        parsed.clean_artist.as_str()
    } else {
        raw_artist
    };
    let ca = ca_src
        .trim()
        .trim_end_matches(" - Topic")
        .trim_end_matches(" - 主题")
        .trim_end_matches(" - 主題")
        .trim_end_matches(" - トピック")
        .trim_end_matches(" - 주제")
        .trim();
    let ca_low = to_simplified_chinese(ca).to_ascii_lowercase();
    const GEN_CH: &[&str] = &[
        "lyrics", "lyric", "music", "official", "channel", "studio", "tv", "fm", "vevo",
        "records", "entertainment", "media",
        "唱片", "音乐", "歌词", "电台", "搬运", "字幕", "翻唱", "频道", "小站", "官方", "影音", "传媒",
    ];
    let an = normalize_token(&ca_low);
    let tn = normalize_token(&ct);
    let joined = if !an.is_empty()
        && !tn.contains(&an)
        && ca.chars().count() <= 24
        && !GEN_CH.iter().any(|w| ca_low.contains(w))
    {
        format!("{ct} {ca}")
    } else {
        ct
    };
    joined.chars().take(80).collect::<String>().trim().into()
}

fn pick_script_kind(text: &str) -> (bool, bool, bool) {
    let (mut kana, mut hangul, mut cjk) = (false, false, false);
    for c in text.chars() {
        match c as u32 {
            0x3040..=0x30FF => kana = true,
            0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F => hangul = true,
            _ if is_cjk_ideograph(c) => cjk = true,
            _ => {}
        }
    }
    (kana, hangul, cjk)
}

fn pick_itunes_country(term: &str) -> &'static str {
    let (kana, hangul, cjk) = pick_script_kind(term);
    if kana {
        "JP"
    } else if hangul {
        "KR"
    } else if cjk {
        "TW"
    } else {
        "US"
    }
}

fn pick_accept_language(raw_title: &str) -> &'static str {
    let (kana, hangul, cjk) = pick_script_kind(raw_title);
    if kana {
        "ja-JP,ja;q=0.9,zh-CN;q=0.7,en;q=0.5"
    } else if hangul {
        "ko-KR,ko;q=0.9,en;q=0.5"
    } else if cjk {
        "zh-CN,zh;q=0.9,zh-TW;q=0.8,en;q=0.5"
    } else {
        "en-US,en;q=0.9"
    }
}

// --- 轻量解析与比对辅助 ---

fn is_cjk_like(c: char) -> bool {
    is_cjk_ideograph(c)
        || matches!(
            c as u32,
            0x3040..=0x30FF | 0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F
        )
}

fn has_title_separator(s: &str) -> bool {
    s.contains(['-', '–', '—', '|', '｜', '丨', '/', '《', '》', '「', '」'])
        || s.contains(" l ")
}

fn is_standalone_noise_word(word: &str) -> bool {
    const NOISE: &[&str] = &[
        "mv", "pv", "official", "audio", "lyric", "lyrics", "video", "4k", "hd", "1080p",
        "60fps", "现场版", "现场", "完整版", "纯享版", "纯享", "高音质", "无损", "高清",
        "歌词版", "歌词", "字幕", "动态歌词", "翻唱",
    ];
    let low = to_simplified_chinese(word).to_ascii_lowercase();
    NOISE.contains(&low.trim())
}

fn extract_desc_credits(desc: &str) -> (Option<String>, Option<String>) {
    const T_KEYS: &[&str] = &["歌名", "曲名", "原曲", "歌曲", "song", "track", "title"];
    // 移除裸 "original" 防止误捉 "Original: 2024 Remaster"
    const A_KEYS: &[&str] = &[
        "原唱", "原曲演唱", "歌手", "演唱", "original artist", "artist", "vocal",
    ];
    let (mut title, mut artist) = (None, None);
    for line in desc.lines().take(40) {
        let t = line.trim();
        let Some(idx) = (t.len() <= 160).then(|| t.find([':', '：'])).flatten() else {
            continue;
        };
        let k = to_simplified_chinese(
            t[..idx]
                .trim()
                .trim_matches(|c| matches!(c, '[' | ']' | '【' | '】' | '•' | '-' | '*' | '🎵')),
        )
        .trim()
        .to_ascii_lowercase();
        let v = t[idx + t[idx..].chars().next().map_or(1, char::len_utf8)..]
            .trim()
            .trim_matches(|c| matches!(c, '"' | '\'' | '「' | '」' | '《' | '》'));
        let v_low = v.to_ascii_lowercase();
        let ok = (1..=72).contains(&v.chars().count())
            && !v.contains('@')
            && !v.contains('。')
            && !v_low.contains("http")
            && !matches!(v_low.as_str(), "无" | "暂无" | "無" | "暫無" | "n/a" | "none" | "null" | "unknown" | "-");
        if !ok {
            continue;
        }
        if title.is_none() && T_KEYS.contains(&k.as_str()) {
            // 防止误捉 "Track: 01" 或 "Track: 03/12"
            let is_track_num = k == "track"
                && v.bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'/' | b'-' | b'#' | b' '));
            if !is_track_num {
                title = Some(v.into());
            }
        } else if artist.is_none() && A_KEYS.contains(&k.as_str()) {
            artist = Some(v.into());
        }
        if title.is_some() && artist.is_some() {
            break;
        }
    }
    (title, artist)
}

fn strip_parens(s: &str) -> String {
    let (mut out, mut depth) = (String::with_capacity(s.len()), 0usize);
    for c in s.chars() {
        match c {
            '(' | '（' | '[' | '【' => depth += 1,
            ')' | '）' | ']' | '】' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

fn strip_noise_tags(raw: &str) -> String {
    const INNER_SUB_NOISE: &[&str] = &[
        "official", "music video", "lyric", "audio",
        "高音质", "无损", "歌词", "字幕", "完整版", "高清", "纯享", "现场", "官方",
    ];
    const INNER_WORD_NOISE: &[&str] = &["mv", "pv", "4k", "hd", "1080p", "60fps"];
    const INLINE_NOISE: &[&str] = &[
        "official music video", "official video", "official audio", "official mv",
        "lyrics video", "lyric video",
        "高音质", "无损音质", "动态歌词", "纯享版",
    ];
    const WORD_NOISE: &[&str] = &["lyrics", "lyric", "mv", "pv", "4k", "1080p", "60fps", "hdtv"];

    // 先整体简转一次，防止繁体噪音词（高音質/動態歌詞/無損音質）漏清
    let simp = to_simplified_chinese(raw.trim());
    let chars: Vec<char> = simp.chars().collect();
    let (mut out, mut i) = (String::with_capacity(simp.len()), 0usize);
    while i < chars.len() {
        let cl = match chars[i] {
            '(' => Some(')'),
            '（' => Some('）'),
            '[' => Some(']'),
            '【' => Some('】'),
            _ => None,
        };
        if let Some(close) = cl {
            if let Some(rel) = chars[i + 1..].iter().position(|&c| c == close) {
                let inner: String = chars[i + 1..i + 1 + rel].iter().collect();
                let low = inner.to_ascii_lowercase();
                if INNER_SUB_NOISE.iter().any(|n| low.contains(n))
                    || INNER_WORD_NOISE.iter().any(|w| contains_ascii_word(&low, w))
                {
                    out.push(' ');
                    i += rel + 2;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    let mut low = out.to_ascii_lowercase();
    for n in INLINE_NOISE {
        if let Some(pos) = low.find(n) {
            if out.is_char_boundary(pos) && out.is_char_boundary(pos + n.len()) {
                out.replace_range(pos..pos + n.len(), " ");
                low = out.to_ascii_lowercase();
            }
        }
    }
    // 词边界剥离残留英文噪音词（如 "lyrics"/"mv"/"4k"），避免误伤 "24K Magic" 等正常歌名
    for w in WORD_NOISE {
        loop {
            let Some((start, end)) = find_ascii_word_range(&out, w) else {
                break;
            };
            out.replace_range(start..end, " ");
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn find_ascii_word_range(text: &str, word_lower: &str) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let wlen = word_lower.len();
    if wlen == 0 || bytes.len() < wlen {
        return None;
    }
    let mut start = 0usize;
    while start + wlen <= bytes.len() {
        let end = start + wlen;
        if text.is_char_boundary(start)
            && text.is_char_boundary(end)
            && bytes[start..end].eq_ignore_ascii_case(word_lower.as_bytes())
        {
            let left_ok = !text[..start].chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric());
            let right_ok = !text[end..].chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
            if left_ok && right_ok {
                return Some((start, end));
            }
        }
        start += 1;
    }
    None
}

fn contains_ascii_word(text: &str, word_lower: &str) -> bool {
    find_ascii_word_range(text, word_lower).is_some()
}

fn split_collab_artists(artist: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    for chunk in artist.split(['/', '、', '&', '×', '+', ',', '，', ';', '；']) {
        let mut s = chunk;
        while let Some(pos) = s.find(" x ").or_else(|| s.find(" X ")) {
            let head = s[..pos].trim();
            if !head.is_empty() {
                parts.push(head);
            }
            s = &s[pos + 3..];
        }
        let tail = s.trim();
        if !tail.is_empty() {
            parts.push(tail);
        }
    }
    parts
}

fn artist_token_hits(
    norm_title: &str,
    norm_artist: &str,
    raw_title_low: &str,
    raw_artist_low: &str,
    cand_artist: &str,
) -> bool {
    let full = normalize_token(cand_artist);
    if !full.is_empty() && (token_hits(norm_title, &full) || token_hits(norm_artist, &full)) {
        return true;
    }
    for part in split_collab_artists(cand_artist) {
        let sub = normalize_token(part);
        if sub.is_empty() {
            continue;
        }
        // 2 字母纯拉丁歌手（如 IU）走词边界比对，防止子串误命中
        if sub.len() == 2 && sub.bytes().all(|b| b.is_ascii_alphanumeric()) {
            if contains_ascii_word(raw_title_low, &sub) || contains_ascii_word(raw_artist_low, &sub)
            {
                return true;
            }
        } else if token_hits(norm_title, &sub) || token_hits(norm_artist, &sub) {
            return true;
        }
    }
    false
}

fn token_hits(haystack: &str, needle: &str) -> bool {
    if haystack.is_empty() || needle.is_empty() {
        return false;
    }
    if haystack == needle {
        return true;
    }
    let min_c = if needle.chars().any(is_cjk_like) { 2 } else { 3 };
    let (nc, hc) = (needle.chars().count(), haystack.chars().count());
    (nc >= min_c && haystack.contains(needle))
        || (hc >= min_c && needle.contains(haystack) && hc * 100 >= nc * 50)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_ctx(title: &str, artist: &str, dur: f64) -> BrowserTrackContext {
        BrowserTrackContext {
            app_id: "chrome.exe".into(),
            raw_title: title.into(),
            raw_artist: artist.into(),
            raw_album: String::new(),
            duration_secs: dur,
        }
    }

    #[test]
    fn parses_youtube_live_and_bilibili_query_urls() {
        assert_eq!(
            parse_media_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42s"),
            Some(MediaUrl::Youtube { id: "dQw4w9WgXcQ".into(), yt_music: false })
        );
        assert_eq!(
            parse_media_url("https://www.youtube.com/live/dQw4w9WgXcQ?feature=share"),
            Some(MediaUrl::Youtube { id: "dQw4w9WgXcQ".into(), yt_music: false })
        );
        assert_eq!(
            parse_media_url("music.youtube.com/watch?v=dQw4w9WgXcQ"),
            Some(MediaUrl::Youtube { id: "dQw4w9WgXcQ".into(), yt_music: true })
        );
        assert_eq!(
            parse_media_url("youtu.be/dQw4w9WgXcQ?si=abc"),
            Some(MediaUrl::Youtube { id: "dQw4w9WgXcQ".into(), yt_music: false })
        );
        assert_eq!(
            parse_media_url("https://www.bilibili.com/video/BV1xx411c7mD/?p=3"),
            Some(MediaUrl::Bilibili { bvid: "BV1xx411c7mD".into(), page: 3 })
        );
        assert_eq!(
            parse_media_url("https://www.bilibili.com/list/watchlater?bvid=BV1xx411c7mD&p=2"),
            Some(MediaUrl::Bilibili { bvid: "BV1xx411c7mD".into(), page: 2 })
        );
        assert_eq!(parse_media_url("not a url"), None);
    }

    #[test]
    fn streams_youtube_html_across_tiny_chunks_and_dedups_cards() {
        let html = r#"<html><script>var yt={"videoDetails":{"title":"Midnight Song","author":"Uploader","lengthSeconds":"255","shortDescription":""},"videoDescriptionMusicSectionRenderer":{"carouselLockups":[{"videoAttributeViewModel":{"title":"晴天","subtitle":"周杰伦","secondarySubtitle":{"content":"叶惠美"}}},{"videoAttributeViewModel":{"title":"晴天","subtitle":"周杰伦","secondarySubtitle":"invalid_shape"}}]}};</script><div>trailing content</div></html>"#.as_bytes();
        // 用 7 字节极端小分块验证跨 chunk key 匹配与状态连续性，以及 secondarySubtitle 容错与去重
        let mut parser = YoutubeStreamParser::new("");
        let mut stopped = false;
        for chunk in html.chunks(7) {
            if matches!(parser.push(chunk), StreamAction::Stop) {
                stopped = true;
                break;
            }
        }
        assert!(stopped, "核心卡片结束后应提前中止流式读取");
        let meta = parser.finish().unwrap();
        assert_eq!(meta.cards.len(), 1);
        assert_eq!(
            (meta.cards[0].0.as_str(), meta.cards[0].1.as_str(), meta.cards[0].2.as_str()),
            ("晴天", "周杰伦", "叶惠美")
        );

        let html_zh = "x{\"videoDetails\":{\"title\":\"晴天\",\"author\":\"c\",\"lengthSeconds\":\"240\",\"shortDescription\":\"\"},\"metadataRowRenderer\":{\"title\":{\"simpleText\":\"歌曲\"},\"contents\":[{\"simpleText\":\"晴天\"}]},\"metadataRowRenderer\":{\"title\":{\"simpleText\":\"歌手\"},\"contents\":[{\"runs\":[{\"text\":\"周杰伦\"}]}]}}".as_bytes();
        let r_zh = select_youtube_identity(&parse_youtube_html(html_zh).unwrap(), &mk_ctx("晴天", "c", 240.0), 3).unwrap();
        assert_eq!((r_zh.title.as_str(), r_zh.artist.as_str(), r_zh.use_strict_duration), ("晴天", "周杰伦", false));

        // 校验 videoId 过滤广告预播片段，仅采纳目标主视频 videoDetails
        let html_ad = r#"{"videoDetails":{"videoId":"AD_12345678","title":"Ad Clip","author":"Sponsor","lengthSeconds":"15","shortDescription":""},"videoDetails":{"videoId":"MAIN_123456","title":"Real Song","author":"RealArtist","lengthSeconds":"210","shortDescription":""}}"#.as_bytes();
        let mut p_ad = YoutubeStreamParser::new("MAIN_123456");
        let _ = p_ad.push(html_ad);
        let m_ad = p_ad.finish().unwrap();
        assert_eq!((m_ad.title.as_str(), m_ad.duration), ("Real Song", 210.0));

        // 旧版 MetaRow 出现多首歌曲时必须保留多曲防串烧，且支持日/韩/繁中键名
        let html_multi = r#"{"videoDetails":{"title":"Medley","author":"c","lengthSeconds":"400","shortDescription":""},"metadataRowRenderer":{"title":{"simpleText":"曲"},"contents":[{"simpleText":"歌A"}]},"metadataRowRenderer":{"title":{"simpleText":"アーティスト"},"contents":[{"simpleText":"歌手A"}]},"metadataRowRenderer":{"title":{"simpleText":"曲"},"contents":[{"simpleText":"歌B"}]},"metadataRowRenderer":{"title":{"simpleText":"アーティスト"},"contents":[{"simpleText":"歌手B"}]}}"#.as_bytes();
        assert!(select_youtube_identity(&parse_youtube_html(html_multi).unwrap(), &mk_ctx("Medley", "c", 400.0), 3).is_none());
    }

    #[test]
    fn enforces_layer1_cross_validation_against_wrong_tab() {
        let meta = YoutubeMeta {
            title: "Song Alpha Official MV".into(),
            channel: "ArtistA".into(),
            duration: 210.0,
            cards: vec![("Song Alpha".into(), "ArtistA".into(), String::new())],
            credits: (None, None),
        };
        // 背景分页串歌（win_prio < 3 且标题不匹配）必须拒收
        assert!(select_youtube_identity(&meta, &mk_ctx("Completely Other Track", "Other", 210.0), 2).is_none());
        // prio == 3 但时长差 > 35s（SPA 切歌瞬态）必须拒收
        assert!(select_youtube_identity(&meta, &mk_ctx("Song Alpha", "ArtistA", 280.0), 3).is_none());
        // 标题重合且时长接近正常放行
        assert!(select_youtube_identity(&meta, &mk_ctx("Song Alpha [4K]", "ArtistA", 212.0), 2).is_some());
    }

    #[test]
    fn fixes_bilibili_multipart_artist_skip_cache_and_strict_page() {
        let body = r#"{"code":0,"data":{"title":"群星华语合集","desc":"原唱：周杰伦","duration":600,"owner":{"name":"搬运"},"pages":[{"page":1,"part":"七里香","duration":299},{"page":2,"part":"林俊杰 - 江南","duration":267}]}}"#.as_bytes();
        let FetchOutcome::Hit(meta) = parse_bilibili_outcome(body) else {
            panic!("should parse");
        };
        // 分集自带分隔符时不盲套全集简介歌手，且强制 skip_cache = true、use_strict_duration = false
        let (r2, mp2) = select_bilibili_identity(&meta, 2, &mk_ctx("林俊杰 - 江南", "搬运", 267.0), 3);
        let r2 = r2.unwrap();
        assert!(mp2);
        assert_eq!((r2.title.as_str(), r2.artist.as_str(), r2.skip_cache, r2.use_strict_duration), ("林俊杰 - 江南", "", true, false));
        // 请求不存在的分集号不得静默退回 P1，但仍保持 multipart 标记
        let (r9, mp9) = select_bilibili_identity(&meta, 9, &mk_ctx("群星华语合集", "搬运", 267.0), 3);
        assert!(r9.is_none() && mp9);
        // 分集前导序号剥离与合集关键词识别
        assert_eq!(strip_bili_part_index("01. 七里香"), "七里香");
        assert_eq!(strip_bili_part_index("P02 - 林俊杰 - 江南"), "林俊杰 - 江南");
        assert!(looks_like_compilation_title("周杰伦经典歌曲合集"));
        assert!(!looks_like_compilation_title("周杰伦 - 晴天"));
        // 兼容小写 l、全角竖线变体 丨 与斜线 / 分集标题，避免强套全集歌手
        assert!(has_title_separator("時ノ雨、最終戦争 l Orangestar / Cover"));
        assert!(has_title_separator("周杰伦丨晴天"));
        assert!(has_title_separator("紅蓮華 / LiSA"));
        // B站 -412 风控返回 Transient 以触发短 TTL 负缓存
        assert!(matches!(parse_bilibili_outcome(br#"{"code":-412,"data":null}"#), FetchOutcome::Transient));
    }

    #[test]
    fn supports_collab_korean_kana_two_letter_artist_and_offline_fallback() {
        let items = vec![
            ItunesItem { track_name: "打上花火".into(), artist_name: "DAOKO × 米津玄師".into(), track_time_millis: 290_000 },
            ItunesItem { track_name: "LILAC".into(), artist_name: "IU".into(), track_time_millis: 214_000 },
            ItunesItem { track_name: "Fine".into(), artist_name: "태연".into(), track_time_millis: 209_000 },
        ];
        // 全角括号 + 英文标题跨语种仍可命中
        let r_cross = pick_best_itunes(&items, &mk_ctx("【Uchiage Hanabi】— Lyrics", "Anime Channel", 291.0)).unwrap();
        assert_eq!(r_cross.0, "打上花火");
        // 2 字母拉丁歌手 IU 词边界命中，不误命中 Medium
        let r_iu = pick_best_itunes(&items, &mk_ctx("LILAC - IU", "IU Official", 214.0)).unwrap();
        assert_eq!(r_iu.1, "IU");
        // 2 假名/韩文歌手可命中
        assert!(pick_best_itunes(&items, &mk_ctx("Fine 태연", "SMTOWN", 209.0)).is_some());
        assert!(artist_token_hits("mediumsong", "", "medium song", "", "IU").eq(&false));

        // 离线兜底：CJK 首词截断，纯拉丁多词保留完整标题，且 24K Magic 不被 4k 误伤
        assert_eq!(build_title_only_fallback("晴天 周杰伦 现场版 [4K]"), Some("晴天".into()));
        assert_eq!(build_title_only_fallback("Shape of You Lyrics"), Some("Shape of You".into()));
        assert_eq!(strip_noise_tags("24K Magic [Official Video] 4K"), "24K Magic");
        assert_eq!(strip_noise_tags("晴天 [高音質] 動態歌詞 Lyrics"), "晴天");
        // 多语 Topic 后缀剥离、复用浏览器标题解析剥离翻唱噪音，以及反向核验括号宽容
        assert_eq!(build_itunes_term("晴天", "周杰倫 - 主題"), "晴天 周杰倫");
        assert_eq!(build_itunes_term("周杰伦 - 晴天 (翻唱)", "某搬运小站"), "晴天 周杰伦");
        assert!(verify_reverse_match(&mk_ctx("晴天 周杰伦", "", 269.0), "晴天 (Album Version)", "周杰伦", Some(269.0)));
        // 无时长/大时差且歌手不命中时不得靠标题硬过
        assert!(pick_best_itunes(&items, &mk_ctx("LILAC", "RandomUploader", 0.0)).is_none());
        // extract_desc_credits 不误捉 Original: 2024 Remaster / Track: 01 / 无
        assert_eq!(extract_desc_credits("Original: 2024 Remaster\nTrack: 01\n歌手: 暂无\n歌名: 晴天"), (Some("晴天".into()), None));
    }

    #[test]
    fn true_lru_evicts_least_recently_used_and_expires_transient_negative() {
        let mut lru: LruMap<i32, 2> = LruMap::default();
        let cancel = AtomicBool::new(false);
        assert_eq!(lru.get_or_fetch("a".into(), &cancel, || FetchOutcome::Hit(1)), Some(1));
        assert_eq!(lru.get_or_fetch("b".into(), &cancel, || FetchOutcome::Hit(2)), Some(2));
        // 访问 a 使其升为最新，插入 c 时应淘汰 b
        assert_eq!(lru.get_or_fetch("a".into(), &cancel, || FetchOutcome::Hit(99)), Some(1));
        assert_eq!(lru.get_or_fetch("c".into(), &cancel, || FetchOutcome::Hit(3)), Some(3));
        assert_eq!(lru.get_or_fetch("b".into(), &cancel, || FetchOutcome::Hit(20)), Some(20));

        // 瞬断负缓存过期后可重新请求
        assert_eq!(lru.get_or_fetch("t".into(), &cancel, || FetchOutcome::Transient), None);
        if let Some(entry) = lru.0.iter_mut().find(|(k, _, _)| k == "t") {
            entry.2 = Some(Instant::now() - Duration::from_secs(1));
        }
        assert_eq!(lru.get_or_fetch("t".into(), &cancel, || FetchOutcome::Hit(7)), Some(7));
    }

    #[test]
    fn exact_browser_exe_matching_avoids_false_positives() {
        assert_eq!(match_expected_browser_exe("msedge.exe"), "msedge.exe");
        assert_eq!(match_expected_browser_exe("C:\\Apps\\librewolf.exe"), "librewolf.exe");
        assert_eq!(match_expected_browser_exe("opera_gx"), "opera.exe");
        assert_eq!(match_expected_browser_exe("thorium"), "thorium.exe");
        assert_eq!(match_expected_browser_exe("chromium.exe"), "chromium.exe");
        assert_eq!(match_expected_browser_exe("SearchHost.exe"), "");
        assert_eq!(match_expected_browser_exe("LedgerLive.exe"), "");
        let u16: Vec<u16> = "C:\\Program Files\\Arc\\Arc.exe".encode_utf16().collect();
        assert!(utf16_basename_eq_ascii_lower(&u16, "arc.exe"));
        assert!(!utf16_basename_eq_ascii_lower(&u16, "chrome.exe"));
    }

    #[test]
    fn uia_window_title_whitelist_and_candidate_narrowing() {
        // 支持的 YouTube / B站视频/播单/稍后再看窗口放行（含“直播录像”普通视频）
        assert!(is_supported_media_window_title("周杰伦 晴天 - YouTube - Google Chrome"));
        assert!(is_supported_media_window_title("(2) YOASOBI アイドル - YouTube — Mozilla Firefox"));
        assert!(is_supported_media_window_title("某歌手演唱会直播录像_哔哩哔哩_bilibili - Google Chrome"));
        assert!(is_supported_media_window_title("【4K】晴天_嗶哩嗶哩_bilibili - Microsoft Edge"));
        assert!(is_supported_media_window_title("七里香-稍后再看-哔哩哔哩视频 - Google Chrome"));
        assert!(is_supported_media_window_title("江南-哔哩哔哩视频 - Google Chrome"));

        // 排除 YTM、YT Studio、YouTube 首页、B站直播间/简繁首页、Twitch 及普通网页，彻底避免误触 UIA
        assert!(!is_supported_media_window_title("晴天 - YouTube Music - Google Chrome"));
        assert!(!is_supported_media_window_title("仪表板 - YouTube Studio - Google Chrome"));
        assert!(!is_supported_media_window_title("YouTube - Google Chrome"));
        assert!(!is_supported_media_window_title("某主播的房间 - 哔哩哔哩直播，二次元弹幕直播平台 - Google Chrome"));
        assert!(!is_supported_media_window_title("哔哩哔哩 (゜-゜)つロ 干杯~-bilibili - Google Chrome"));
        assert!(!is_supported_media_window_title("嗶哩嗶哩 (゜-゜)つロ 乾杯~-bilibili - Google Chrome"));
        assert!(!is_supported_media_window_title("Faker - Twitch - Google Chrome"));
        assert!(!is_supported_media_window_title("Spotify - Web Player - Google Chrome"));

        // 窗口平台后缀剥离使 1-2 字短歌名可精准匹配
        assert_eq!(strip_browser_window_chrome("(3) OK - YouTube - Google Chrome"), "OK");
        assert_eq!(strip_browser_window_chrome("爱_哔哩哔哩_bilibili - Edge"), "爱");
        assert_eq!(match_expected_browser_exe("Microsoft.MicrosoftEdge.Stable"), "msedge.exe");
        assert_eq!(match_expected_browser_exe("zenbrowser"), "zen.exe");

        // 有 prio=3 命中时绝不扫描其他非匹配窗口；无 prio=3 时最多查 1 个窗口
        assert_eq!(select_uia_candidates(&[(3, 10), (2, 20), (1, 30)]), &[(3, 10)]);
        assert_eq!(select_uia_candidates(&[(3, 10), (3, 11), (3, 12)]), &[(3, 10), (3, 11)]);
        assert_eq!(select_uia_candidates(&[(2, 20), (1, 30), (1, 40)]), &[(2, 20)]);
        assert_eq!(select_uia_candidates(&[]), &[]);
    }
}
