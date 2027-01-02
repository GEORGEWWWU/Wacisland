use std::collections::VecDeque;
use std::time::{Duration, Instant};

use windows::core::{Interface, HRESULT};
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomation6,
    IUIAutomationValuePattern, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
    UIA_TabItemControlTypeId, UIA_ValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, GWL_EXSTYLE, GW_OWNER, WS_EX_TOOLWINDOW,
};

use super::align::is_valid_youtube_video_id;
use super::scoring::to_simplified_chinese;

const MAX_URL_BYTES: usize = 2048;
const PROBE_BUDGET: Duration = Duration::from_millis(300);
const UIA_TIMEOUT_MS: u32 = 220;
const MAX_WINDOWS_TO_PROBE: usize = 3;
const MAX_WALK_DEPTH: usize = 8;
const MAX_VISITED_NODES: usize = 160;
const MAX_CHILDREN_PER_NODE: usize = 48;
const RPC_E_CHANGED_MODE: HRESULT = HRESULT(0x8001_0106u32 as i32);

/// 浏览器当前页面上下文（由 URL 解析得出，用于 Tier 1 精确对齐与平台识别）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserPageContext {
    pub url: String,
    pub domain: String,
    pub youtube_video_id: Option<String>,
    pub bilibili_bvid: Option<String>,
}

fn normalize_bilibili_bvid(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    if !(10..=16).contains(&bytes.len())
        || !bytes[0].eq_ignore_ascii_case(&b'b')
        || !bytes[1].eq_ignore_ascii_case(&b'v')
        || !bytes[2..].iter().all(|b| b.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(format!("BV{}", &raw[2..]))
}

fn extract_youtube_video_id(domain: &str, path: &str, query: &str) -> Option<String> {
    if domain == "youtu.be" {
        let seg = path.trim_start_matches('/').split('/').next()?;
        return is_valid_youtube_video_id(seg).then(|| seg.to_string());
    }
    if !matches!(domain, "youtube.com" | "music.youtube.com" | "m.youtube.com" | "youtube-nocookie.com") {
        return None;
    }
    if let Some(v) = query
        .split('&')
        .filter_map(|p| p.split_once('='))
        .find_map(|(k, v)| (k == "v" && is_valid_youtube_video_id(v)).then_some(v))
    {
        return Some(v.to_string());
    }
    let trimmed = path.trim_start_matches('/');
    ["shorts/", "embed/", "live/", "v/"].into_iter().find_map(|prefix| {
        let seg = trimmed.strip_prefix(prefix)?.split('/').next()?;
        is_valid_youtube_video_id(seg).then(|| seg.to_string())
    })
}

fn extract_bilibili_bvid(domain: &str, path: &str) -> Option<String> {
    if !matches!(domain, "bilibili.com" | "m.bilibili.com") {
        return None;
    }
    let seg = path.trim_start_matches('/').strip_prefix("video/")?.split('/').next()?;
    normalize_bilibili_bvid(seg)
}

/// 纯函数解析浏览器地址栏文本，容错处理省略协议头与内部页面过滤
pub fn parse_browser_url(raw: &str) -> Option<BrowserPageContext> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_URL_BYTES
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }

    let (scheme, after_scheme) = if trimmed.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://")) {
        ("https://", &trimmed[8..])
    } else if trimmed.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://")) {
        ("http://", &trimmed[7..])
    } else if trimmed.contains("://") {
        return None;
    } else {
        // 拒绝 about:/chrome:/edge:/javascript:/data:/file: 等非网页协议（仅允许 host:port）
        let head = &trimmed[..trimmed.find(['/', '?', '#']).unwrap_or(trimmed.len())];
        if let Some((_, after_colon)) = head.split_once(':') {
            if after_colon.is_empty() || !after_colon.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
        }
        ("https://", trimmed)
    };
    if after_scheme.is_empty() {
        return None;
    }

    let auth_end = after_scheme.find(['/', '?', '#']).unwrap_or(after_scheme.len());
    let host_raw = after_scheme[..auth_end]
        .rsplit('@')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    if host_raw.is_empty()
        || !host_raw.contains('.')
        || host_raw.starts_with('.')
        || host_raw.ends_with('.')
        || host_raw.contains("..")
        || !host_raw.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return None;
    }

    let host_lower = host_raw.to_ascii_lowercase();
    let domain = host_lower.strip_prefix("www.").unwrap_or(&host_lower).to_string();
    let before_hash = after_scheme[auth_end..].split('#').next().unwrap_or("");
    let (path, query) = before_hash.split_once('?').unwrap_or((before_hash, ""));

    Some(BrowserPageContext {
        url: format!("{scheme}{after_scheme}"),
        youtube_video_id: extract_youtube_video_id(&domain, path, query),
        bilibili_bvid: extract_bilibili_bvid(&domain, path),
        domain,
    })
}

fn resolve_browser_exe_from_app_id(app_id: &str) -> Option<&'static str> {
    // (exe, exact_tails, ascii_word, contains_substrings)
    const RULES: &[(&str, &[&str], Option<&str>, &[&str])] = &[
        ("chrome.exe", &["chrome"], Some("chrome"), &[]),
        ("msedge.exe", &["msedge", "edge"], Some("edge"), &["msedge", "microsoft edge"]),
        ("brave.exe", &["brave"], Some("brave"), &["bravesoftware"]),
        ("firefox.exe", &["firefox"], None, &["firefox"]),
        ("vivaldi.exe", &["vivaldi"], Some("vivaldi"), &[]),
        ("opera.exe", &["opera"], Some("opera"), &[]),
        ("arc.exe", &["arc", "arc browser"], None, &["thebrowsercompany.arc"]),
        ("zen.exe", &["zen", "zen browser"], None, &["zen-browser", "zenbrowser", "zen.browser"]),
    ];
    let lower = app_id.trim().trim_matches('"').to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    let tail = lower.rsplit(['\\', '/', '!']).next().unwrap_or(&lower);
    RULES.iter().find_map(|&(exe, exact, word, contains)| {
        let matched = tail == exe
            || exact.contains(&tail)
            || word.is_some_and(|w| lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|t| t == w))
            || contains.iter().any(|&sub| lower.contains(sub));
        matched.then_some(exe)
    })
}

struct ComStaGuard(bool);

impl ComStaGuard {
    fn init_sta() -> Option<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Some(Self(true))
        } else if hr == RPC_E_CHANGED_MODE {
            Some(Self(false)) // 线程已在 MTA 模式，沿用并不配对 CoUninitialize
        } else {
            None
        }
    }
}

impl Drop for ComStaGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

unsafe fn window_matches_exe(hwnd: HWND, target: &str) -> bool {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 {
        return false;
    }
    let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
        return false;
    };
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(
        handle,
        PROCESS_NAME_FORMAT(0),
        windows::core::PWSTR(buf.as_mut_ptr()),
        &mut len,
    )
    .is_ok();
    let _ = CloseHandle(handle);
    if !ok || len == 0 {
        return false;
    }
    let slice = &buf[..len as usize];
    let start = slice.iter().rposition(|&c| c == b'\\' as u16 || c == b'/' as u16).map_or(0, |i| i + 1);
    let name = &slice[start..];
    let tb = target.as_bytes();
    name.len() == tb.len() && name.iter().zip(tb).all(|(&w, &b)| w <= 0x7F && (w as u8).eq_ignore_ascii_case(&b))
}

unsafe fn is_probeable_top_window(hwnd: HWND) -> bool {
    !hwnd.0.is_null()
        && IsWindowVisible(hwnd).as_bool()
        && !GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid())
        && (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0) == 0
}

unsafe fn read_window_title_stack(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = GetWindowTextW(hwnd, &mut buf);
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())])
}

fn norm_win_title(raw: &str) -> String {
    to_simplified_chinese(raw.trim())
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// 轻量化校验证浏览器窗口标题是否匹配目标曲目，防止单窗口背景分页面或多窗口误抓
pub(crate) fn window_title_matches_track(win_title: &str, target_title: &str) -> bool {
    let target = target_title.trim();
    if target.is_empty() {
        return true;
    }
    let wn = norm_win_title(win_title);
    let tn = norm_win_title(target);
    if wn.is_empty() || tn.is_empty() {
        return false;
    }
    if wn.contains(&tn) {
        return true;
    }
    if tn.chars().count() < 2 {
        return false;
    }
    const SEPS: &[char] = &['-', '–', '—', '|', '｜', '/', '(', ')', '（', '）', '[', ']', '【', '】', '《', '》'];
    target.split(SEPS).any(|seg| {
        let n = norm_win_title(seg);
        n.chars().count() >= 2 && wn.contains(&n)
    })
}

/// 纯 Win32 窗口标题白名单预过滤：仅放行 YouTube/YTM 视频（排除 YT Studio/首页）与 B站视频/播单/稍后再看页（排除直播间与简繁首页），
/// 避免在 Twitch、B站直播或普通网页上调用 UIA 唤醒 Chromium 内部无障碍树引发卡顿或崩溃。
fn is_supported_uia_window_title(raw_title: &str) -> bool {
    let trimmed = raw_title.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains(" - youtube studio") {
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

struct EnumTargetCtx {
    exe_name: &'static str,
    target_title: String,
    skip_hwnd: HWND,
    visible: Vec<HWND>,
}

unsafe extern "system" fn enum_browser_hwnds_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumTargetCtx);
    if ctx.visible.len() >= MAX_WINDOWS_TO_PROBE {
        return BOOL(0);
    }
    if hwnd == ctx.skip_hwnd || !is_probeable_top_window(hwnd) || IsIconic(hwnd).as_bool() {
        return BOOL(1);
    }
    // 先按纯 Win32 窗口标题过滤目标平台与曲目，再执行 OpenProcess，避免无故唤醒 UIA
    let title = read_window_title_stack(hwnd);
    if !is_supported_uia_window_title(&title) || !window_title_matches_track(&title, &ctx.target_title) {
        return BOOL(1);
    }
    if !window_matches_exe(hwnd, ctx.exe_name) {
        return BOOL(1);
    }
    ctx.visible.push(hwnd);
    BOOL(1)
}

unsafe fn collect_candidate_browser_windows(exe_name: &'static str, target_title: &str) -> Vec<HWND> {
    let mut visible = Vec::with_capacity(MAX_WINDOWS_TO_PROBE);
    let fg = GetForegroundWindow();
    let skip_hwnd = if is_probeable_top_window(fg) && !IsIconic(fg).as_bool() {
        let fg_title = read_window_title_stack(fg);
        if is_supported_uia_window_title(&fg_title)
            && window_title_matches_track(&fg_title, target_title)
            && window_matches_exe(fg, exe_name)
        {
            visible.push(fg);
            fg
        } else {
            HWND::default()
        }
    } else {
        HWND::default()
    };
    if visible.len() < MAX_WINDOWS_TO_PROBE {
        let mut ctx = EnumTargetCtx {
            exe_name,
            target_title: target_title.to_string(),
            skip_hwnd,
            visible,
        };
        let _ = EnumWindows(Some(enum_browser_hwnds_proc), LPARAM(&mut ctx as *mut _ as isize));
        visible = ctx.visible;
    }
    visible
}

unsafe fn create_uia_client() -> Option<IUIAutomation> {
    if let Ok(uia6) = CoCreateInstance::<_, IUIAutomation6>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) {
        if let Ok(uia2) = uia6.cast::<IUIAutomation2>() {
            let _ = uia2.SetTransactionTimeout(UIA_TIMEOUT_MS);
            let _ = uia2.SetConnectionTimeout(UIA_TIMEOUT_MS);
        }
        if let Ok(base) = uia6.cast::<IUIAutomation>() {
            return Some(base);
        }
    }
    CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()
}

fn looks_like_address_bar_meta(name: &str, automation_id: &str) -> bool {
    const HINTS: &[&str] = &[
        "address", "omnibox", "urlbar", "url", "location",
        "地址", "网址", "網址", "搜索或输入", "搜尋或輸入",
    ];
    let (n, id) = (name.to_ascii_lowercase(), automation_id.to_ascii_lowercase());
    HINTS.iter().any(|h| n.contains(h) || id.contains(h))
}

unsafe fn read_address_bar_url(uia: &IUIAutomation, hwnd: HWND, deadline: Instant) -> Option<BrowserPageContext> {
    if Instant::now() >= deadline {
        return None;
    }
    let root = uia.ElementFromHandle(hwnd).ok()?;
    let walker = uia.ControlViewWalker().ok()?;
    let mut queue = VecDeque::with_capacity(32);
    queue.push_back((root, 0usize));
    let (mut visited, mut fallback_ctx) = (0usize, None);

    while let Some((node, depth)) = queue.pop_front() {
        if visited >= MAX_VISITED_NODES || Instant::now() >= deadline {
            break;
        }
        visited += 1;

        if depth > 0 {
            if let Ok(ctrl) = node.CurrentControlType() {
                // 严禁深入网页 Document DOM 树或标签页内部子树，避免卡顿及多标签页耗尽遍历预算
                if ctrl == UIA_DocumentControlTypeId || ctrl == UIA_TabItemControlTypeId {
                    continue;
                }
                if ctrl == UIA_EditControlTypeId {
                    if let Some(ctx) = node
                        .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                        .ok()
                        .and_then(|p| p.CurrentValue().ok())
                        .and_then(|s| parse_browser_url(&s.to_string()))
                    {
                        let name = node.CurrentName().map(|s| s.to_string()).unwrap_or_default();
                        let aid = node.CurrentAutomationId().map(|s| s.to_string()).unwrap_or_default();
                        if looks_like_address_bar_meta(&name, &aid) {
                            return Some(ctx);
                        }
                        fallback_ctx.get_or_insert(ctx);
                    }
                    continue;
                }
            }
        }
        if depth >= MAX_WALK_DEPTH {
            continue;
        }
        let mut child_opt = walker.GetFirstChildElement(&node).ok();
        let mut enqueued = 0usize;
        while let Some(child) = child_opt {
            if enqueued >= MAX_CHILDREN_PER_NODE || visited + queue.len() >= MAX_VISITED_NODES || Instant::now() >= deadline {
                break;
            }
            let next = walker.GetNextSiblingElement(&child).ok();
            queue.push_back((child, depth + 1));
            enqueued += 1;
            child_opt = next;
        }
    }
    fallback_ctx
}

/// 切歌时在后台线程单次探测对应浏览器窗口地址栏 URL（先按窗口标题校验匹配，严格预算 <= 300ms）
pub fn probe_active_browser_url(app_id: &str, target_title: &str) -> Option<BrowserPageContext> {
    let exe_name = resolve_browser_exe_from_app_id(app_id)?;
    let deadline = Instant::now() + PROBE_BUDGET;
    let windows = unsafe { collect_candidate_browser_windows(exe_name, target_title) };
    if windows.is_empty() || Instant::now() >= deadline {
        return None;
    }
    // _com_guard 必须早于所有 UIA COM 句柄声明，保证逆序释放后才 CoUninitialize
    let _com_guard = ComStaGuard::init_sta()?;
    let uia = unsafe { create_uia_client()? };
    windows.into_iter().find_map(|hwnd| {
        (Instant::now() < deadline).then(|| unsafe { read_address_bar_url(&uia, hwnd, deadline) }).flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_youtube_bilibili_and_music_site_urls() {
        let yt = parse_browser_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42s").unwrap();
        assert_eq!(yt.domain, "youtube.com");
        assert_eq!(yt.youtube_video_id.as_deref(), Some("dQw4w9WgXcQ"));

        let ytm = parse_browser_url("music.youtube.com/watch?list=RD123&v=abc_DEF-012").unwrap();
        assert_eq!(ytm.domain, "music.youtube.com");
        assert_eq!(ytm.youtube_video_id.as_deref(), Some("abc_DEF-012"));
        assert!(ytm.url.starts_with("https://"));

        assert_eq!(parse_browser_url("https://youtu.be/dQw4w9WgXcQ?si=xyz").unwrap().youtube_video_id.as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(parse_browser_url("www.youtube.com/shorts/dQw4w9WgXcQ").unwrap().youtube_video_id.as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(parse_browser_url("youtube.com?v=dQw4w9WgXcQ&t=1:20").unwrap().youtube_video_id.as_deref(), Some("dQw4w9WgXcQ"));

        let bili = parse_browser_url("https://www.bilibili.com/video/BV1xx411c7mD/?p=1").unwrap();
        assert_eq!(bili.bilibili_bvid.as_deref(), Some("BV1xx411c7mD"));

        for (raw, domain) in [
            ("https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT", "open.spotify.com"),
            ("https://music.163.com/#/song?id=186016", "music.163.com"),
            ("https://music.apple.com/cn/album/test/123", "music.apple.com"),
            ("https://y.qq.com/n/ryqq/songDetail/001", "y.qq.com"),
        ] {
            let ctx = parse_browser_url(raw).unwrap();
            assert_eq!(ctx.domain, domain);
        }

        // 标题预校验：防止前台标签页 B 抢走背景标签页 A 的网址
        assert!(window_title_matches_track("周杰倫 Jay Chou【晴天】Official MV - YouTube", "晴天"));
        assert!(window_title_matches_track("听妈妈的话 - YouTube", "周杰倫 - 聽媽媽的話"));
        assert!(!window_title_matches_track("夜曲 - YouTube", "晴天"));
    }

    #[test]
    fn rejects_non_http_and_invalid_address_bar_inputs() {
        for bad in ["", "   ", "chrome://extensions", "edge://settings", "about:blank", "file:///C:/test.html", "javascript:alert(1)", "search query with spaces", "localhost", "not_a_domain"] {
            assert_eq!(parse_browser_url(bad), None, "should reject {bad:?}");
        }
    }

    #[test]
    fn resolves_only_known_browsers_for_uia_probe() {
        assert_eq!(resolve_browser_exe_from_app_id("Chrome"), Some("chrome.exe"));
        assert_eq!(resolve_browser_exe_from_app_id("msedge.exe"), Some("msedge.exe"));
        assert_eq!(resolve_browser_exe_from_app_id("cloudmusic.exe"), None);
        assert_eq!(probe_active_browser_url("cloudmusic.exe", "Song"), None);
    }

    #[test]
    fn uia_window_title_filter_blocks_livestreams_and_non_video_sites() {
        assert!(is_supported_uia_window_title("周杰伦 晴天 - YouTube - Google Chrome"));
        assert!(is_supported_uia_window_title("晴天 - YouTube Music - Google Chrome"));
        assert!(is_supported_uia_window_title("某歌手演唱会直播录像_哔哩哔哩_bilibili - Google Chrome"));
        assert!(is_supported_uia_window_title("【4K】晴天_嗶哩嗶哩_bilibili - Microsoft Edge"));
        assert!(is_supported_uia_window_title("七里香-稍后再看-哔哩哔哩视频 - Google Chrome"));
        assert!(is_supported_uia_window_title("江南-哔哩哔哩视频 - Google Chrome"));

        assert!(!is_supported_uia_window_title("YouTube - Google Chrome"));
        assert!(!is_supported_uia_window_title("仪表板 - YouTube Studio - Google Chrome"));
        assert!(!is_supported_uia_window_title("某主播 - 哔哩哔哩直播，二次元弹幕直播平台 - Google Chrome"));
        assert!(!is_supported_uia_window_title("哔哩哔哩 (゜-゜)つロ 干杯~-bilibili - Google Chrome"));
        assert!(!is_supported_uia_window_title("嗶哩嗶哩 (゜-゜)つロ 乾杯~-bilibili - Google Chrome"));
        assert!(!is_supported_uia_window_title("Faker - Twitch - Google Chrome"));
        assert!(!is_supported_uia_window_title("Spotify - Web Player - Google Chrome"));
    }
}
