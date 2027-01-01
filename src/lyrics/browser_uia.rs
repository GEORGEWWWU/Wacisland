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
    IUIAutomationElement, IUIAutomationValuePattern, UIA_DocumentControlTypeId,
    UIA_EditControlTypeId, UIA_ValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, GWL_EXSTYLE, GW_OWNER, WS_EX_TOOLWINDOW,
};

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
    pub is_music_site: bool,
}

const MUSIC_SITE_DOMAINS: &[&str] = &[
    "music.youtube.com",
    "open.spotify.com",
    "music.163.com",
    "music.apple.com",
    "y.qq.com",
    "music.qq.com",
    "kugou.com",
    "kuwo.cn",
    "soundcloud.com",
    "tidal.com",
    "listen.tidal.com",
    "deezer.com",
    "kkbox.com",
    "play.kkbox.com",
    "music.line.me",
    "bandcamp.com",
];

fn is_music_domain(domain: &str) -> bool {
    MUSIC_SITE_DOMAINS.contains(&domain) || domain.ends_with(".bandcamp.com")
}

fn is_valid_youtube_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn normalize_bilibili_bvid(raw: &str) -> Option<String> {
    if raw.len() < 10 || raw.len() > 16 {
        return None;
    }
    let bytes = raw.as_bytes();
    if !bytes[0].eq_ignore_ascii_case(&b'b') || !bytes[1].eq_ignore_ascii_case(&b'v') {
        return None;
    }
    if !bytes[2..].iter().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let mut out = String::with_capacity(raw.len());
    out.push_str("BV");
    out.push_str(&raw[2..]);
    Some(out)
}

fn extract_query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if k == key && !v.is_empty() {
            return Some(v);
        }
    }
    None
}

fn extract_youtube_video_id(domain: &str, path: &str, query: &str) -> Option<String> {
    if domain == "youtu.be" {
        let seg = path.trim_start_matches('/').split('/').next()?;
        return is_valid_youtube_id(seg).then(|| seg.to_string());
    }
    let is_yt = domain == "youtube.com"
        || domain == "music.youtube.com"
        || domain == "m.youtube.com"
        || domain == "youtube-nocookie.com";
    if !is_yt {
        return None;
    }
    if let Some(v) = extract_query_param(query, "v") {
        if is_valid_youtube_id(v) {
            return Some(v.to_string());
        }
    }
    let trimmed = path.trim_start_matches('/');
    for prefix in ["shorts/", "embed/", "live/", "v/"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let seg = rest.split('/').next().unwrap_or("");
            if is_valid_youtube_id(seg) {
                return Some(seg.to_string());
            }
        }
    }
    None
}

fn extract_bilibili_bvid(domain: &str, path: &str) -> Option<String> {
    if domain != "bilibili.com" && domain != "m.bilibili.com" {
        return None;
    }
    let trimmed = path.trim_start_matches('/');
    let rest = trimmed.strip_prefix("video/")?;
    let seg = rest.split('/').next().unwrap_or("");
    normalize_bilibili_bvid(seg)
}

/// 纯函数解析浏览器地址栏文本，容错处理省略协议头与内部页面过滤
pub fn parse_browser_url(raw: &str) -> Option<BrowserPageContext> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_BYTES {
        return None;
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }

    let (scheme, after_scheme) = if trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("https://") {
        ("https://", &trimmed[8..])
    } else if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("http://") {
        ("http://", &trimmed[7..])
    } else if trimmed.contains("://") {
        return None;
    } else {
        // 拒绝 about:/chrome:/edge:/javascript:/data:/file: 等非网页协议
        let first_slash = trimmed.find('/').unwrap_or(trimmed.len());
        if let Some(colon) = trimmed[..first_slash].find(':') {
            let after_colon = &trimmed[colon + 1..first_slash];
            // 仅允许 host:port 形式，其余带冒号视作非 HTTP 协议
            if after_colon.is_empty() || !after_colon.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
        }
        ("https://", trimmed)
    };

    if after_scheme.is_empty() {
        return None;
    }

    // 切分 authority / path / query / fragment
    let auth_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..auth_end];
    let remainder = &after_scheme[auth_end..];

    // 剥离可选 userinfo 与端口
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host_raw = host_port.split(':').next().unwrap_or("");
    if host_raw.is_empty() || !host_raw.contains('.') {
        return None;
    }
    if !host_raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        || host_raw.starts_with('.')
        || host_raw.ends_with('.')
        || host_raw.contains("..")
    {
        return None;
    }

    let host_lower = host_raw.to_ascii_lowercase();
    let domain = host_lower
        .strip_prefix("www.")
        .unwrap_or(&host_lower)
        .to_string();

    let before_hash = remainder.split('#').next().unwrap_or("");
    let (path, query) = match before_hash.split_once('?') {
        Some((p, q)) => (p, q),
        None => (before_hash, ""),
    };

    let youtube_video_id = extract_youtube_video_id(&domain, path, query);
    let bilibili_bvid = extract_bilibili_bvid(&domain, path);
    let is_music_site = is_music_domain(&domain);
    let url = format!("{}{}", scheme, after_scheme);

    Some(BrowserPageContext {
        url,
        domain,
        youtube_video_id,
        bilibili_bvid,
        is_music_site,
    })
}

fn resolve_browser_exe_from_app_id(app_id: &str) -> Option<&'static str> {
    struct BrowserRule {
        exe: &'static str,
        exact: &'static [&'static str],
        word: Option<&'static str>,
        contains: &'static [&'static str],
    }

    const RULES: &[BrowserRule] = &[
        BrowserRule {
            exe: "chrome.exe",
            exact: &["chrome"],
            word: Some("chrome"),
            contains: &[],
        },
        BrowserRule {
            exe: "msedge.exe",
            exact: &["msedge", "edge"],
            word: Some("edge"),
            contains: &["msedge", "microsoft edge"],
        },
        BrowserRule {
            exe: "brave.exe",
            exact: &["brave"],
            word: Some("brave"),
            contains: &["bravesoftware"],
        },
        BrowserRule {
            exe: "firefox.exe",
            exact: &["firefox"],
            word: None,
            contains: &["firefox"],
        },
        BrowserRule {
            exe: "vivaldi.exe",
            exact: &["vivaldi"],
            word: Some("vivaldi"),
            contains: &[],
        },
        BrowserRule {
            exe: "opera.exe",
            exact: &["opera"],
            word: Some("opera"),
            contains: &[],
        },
        BrowserRule {
            exe: "arc.exe",
            exact: &["arc", "arc browser"],
            word: None,
            contains: &["thebrowsercompany.arc"],
        },
        BrowserRule {
            exe: "zen.exe",
            exact: &["zen", "zen browser"],
            word: None,
            contains: &["zen-browser", "zenbrowser", "zen.browser"],
        },
    ];

    let lower = app_id.trim().trim_matches('"').to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    let tail = lower.rsplit(['\\', '/', '!']).next().unwrap_or(&lower);

    RULES.iter().find_map(|r| {
        let matched = tail == r.exe
            || r.exact.contains(&tail)
            || r.word.is_some_and(|w| {
                lower
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|tok| tok == w)
            })
            || r.contains.iter().any(|&sub| lower.contains(sub));
        matched.then_some(r.exe)
    })
}

struct ComStaGuard {
    need_uninit: bool,
}

impl ComStaGuard {
    fn init_sta() -> Option<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Some(Self { need_uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            // 线程已在 MTA 模式，沿用现有套间且不配对 CoUninitialize
            Some(Self { need_uninit: false })
        } else {
            None
        }
    }
}

impl Drop for ComStaGuard {
    fn drop(&mut self) {
        if self.need_uninit {
            unsafe {
                CoUninitialize();
            }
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
    let start = slice
        .iter()
        .rposition(|&c| c == b'\\' as u16 || c == b'/' as u16)
        .map_or(0, |i| i + 1);
    let name = &slice[start..];
    let tb = target.as_bytes();
    name.len() == tb.len()
        && name
            .iter()
            .zip(tb.iter())
            .all(|(&w, &b)| w <= 0x7F && (w as u8).eq_ignore_ascii_case(&b))
}

unsafe fn is_probeable_top_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return false;
    }
    if GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
        return false;
    }
    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    (ex & WS_EX_TOOLWINDOW.0) == 0
}

struct EnumTargetCtx {
    exe_name: &'static str,
    skip_hwnd: HWND,
    out: Vec<HWND>,
}

unsafe extern "system" fn enum_browser_hwnds_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumTargetCtx);
    if ctx.out.len() >= MAX_WINDOWS_TO_PROBE {
        return BOOL(0);
    }
    if hwnd == ctx.skip_hwnd || !is_probeable_top_window(hwnd) {
        return BOOL(1);
    }
    if window_matches_exe(hwnd, ctx.exe_name) {
        ctx.out.push(hwnd);
    }
    BOOL(1)
}

unsafe fn collect_candidate_browser_windows(exe_name: &'static str) -> Vec<HWND> {
    let mut out = Vec::with_capacity(MAX_WINDOWS_TO_PROBE);
    let fg = GetForegroundWindow();
    let skip_hwnd = if is_probeable_top_window(fg) && window_matches_exe(fg, exe_name) {
        out.push(fg);
        fg
    } else {
        HWND::default()
    };
    if out.len() < MAX_WINDOWS_TO_PROBE {
        let mut ctx = EnumTargetCtx {
            exe_name,
            skip_hwnd,
            out,
        };
        let _ = EnumWindows(
            Some(enum_browser_hwnds_proc),
            LPARAM(&mut ctx as *mut _ as isize),
        );
        out = ctx.out;
    }
    out
}

unsafe fn create_uia_client() -> Option<IUIAutomation> {
    if let Ok(uia6) =
        CoCreateInstance::<_, IUIAutomation6>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
    {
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
        "address",
        "omnibox",
        "urlbar",
        "url",
        "location",
        "地址",
        "网址",
        "網址",
        "搜索或输入",
        "搜尋或輸入",
    ];
    let n = name.to_ascii_lowercase();
    let id = automation_id.to_ascii_lowercase();
    HINTS.iter().any(|h| n.contains(h) || id.contains(h))
}

unsafe fn read_address_bar_url(
    uia: &IUIAutomation,
    hwnd: HWND,
    deadline: Instant,
) -> Option<BrowserPageContext> {
    if Instant::now() >= deadline {
        return None;
    }
    let root = uia.ElementFromHandle(hwnd).ok()?;
    let walker = uia.ControlViewWalker().ok()?;

    let mut queue: VecDeque<(IUIAutomationElement, usize)> = VecDeque::with_capacity(32);
    queue.push_back((root, 0));

    let mut visited = 0usize;
    let mut fallback_ctx: Option<BrowserPageContext> = None;

    while let Some((node, depth)) = queue.pop_front() {
        if visited >= MAX_VISITED_NODES || Instant::now() >= deadline {
            break;
        }
        visited += 1;

        if depth > 0 {
            if let Ok(ctrl_type) = node.CurrentControlType() {
                // 严禁深入网页 Document DOM 树，避免大文档卡顿与内存暴涨
                if ctrl_type == UIA_DocumentControlTypeId {
                    continue;
                }
                if ctrl_type == UIA_EditControlTypeId {
                    if let Ok(val_pat) =
                        node.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    {
                        if let Ok(bstr) = val_pat.CurrentValue() {
                            if let Some(ctx) = parse_browser_url(&bstr.to_string()) {
                                let name =
                                    node.CurrentName().map(|s| s.to_string()).unwrap_or_default();
                                let auto_id = node
                                    .CurrentAutomationId()
                                    .map(|s| s.to_string())
                                    .unwrap_or_default();
                                if looks_like_address_bar_meta(&name, &auto_id) {
                                    return Some(ctx);
                                }
                                if fallback_ctx.is_none() {
                                    fallback_ctx = Some(ctx);
                                }
                            }
                        }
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
            if enqueued >= MAX_CHILDREN_PER_NODE
                || visited + queue.len() >= MAX_VISITED_NODES
                || Instant::now() >= deadline
            {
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

/// 切歌时在后台线程单次探测对应浏览器窗口地址栏 URL（严格预算 <= 300ms，失败静默返回 None）
pub fn probe_active_browser_url(app_id: &str) -> Option<BrowserPageContext> {
    let exe_name = resolve_browser_exe_from_app_id(app_id)?;
    let deadline = Instant::now() + PROBE_BUDGET;

    let windows = unsafe { collect_candidate_browser_windows(exe_name) };
    if windows.is_empty() || Instant::now() >= deadline {
        return None;
    }

    // _com_guard 必须早于所有 UIA COM 句柄声明，保证逆序释放后才 CoUninitialize
    let _com_guard = ComStaGuard::init_sta()?;
    let uia = unsafe { create_uia_client()? };

    for hwnd in windows {
        if Instant::now() >= deadline {
            break;
        }
        if let Some(ctx) = unsafe { read_address_bar_url(&uia, hwnd, deadline) } {
            return Some(ctx);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_youtube_bilibili_and_music_site_urls() {
        let yt = parse_browser_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42s").unwrap();
        assert_eq!(yt.domain, "youtube.com");
        assert_eq!(yt.youtube_video_id.as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(yt.bilibili_bvid, None);
        assert!(!yt.is_music_site);

        // Chrome/Edge 地址栏常见省略协议头格式
        let yt_no_scheme = parse_browser_url("music.youtube.com/watch?list=RD123&v=abc_DEF-012").unwrap();
        assert_eq!(yt_no_scheme.domain, "music.youtube.com");
        assert_eq!(yt_no_scheme.youtube_video_id.as_deref(), Some("abc_DEF-012"));
        assert!(yt_no_scheme.is_music_site);
        assert!(yt_no_scheme.url.starts_with("https://"));

        let short = parse_browser_url("https://youtu.be/dQw4w9WgXcQ?si=xyz").unwrap();
        assert_eq!(short.domain, "youtu.be");
        assert_eq!(short.youtube_video_id.as_deref(), Some("dQw4w9WgXcQ"));

        let shorts = parse_browser_url("www.youtube.com/shorts/dQw4w9WgXcQ").unwrap();
        assert_eq!(shorts.youtube_video_id.as_deref(), Some("dQw4w9WgXcQ"));

        let bili = parse_browser_url("https://www.bilibili.com/video/BV1xx411c7mD/?p=1").unwrap();
        assert_eq!(bili.domain, "bilibili.com");
        assert_eq!(bili.bilibili_bvid.as_deref(), Some("BV1xx411c7mD"));
        assert_eq!(bili.youtube_video_id, None);
        assert!(!bili.is_music_site);

        for (raw, domain) in [
            ("https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT", "open.spotify.com"),
            ("https://music.163.com/#/song?id=186016", "music.163.com"),
            ("https://music.apple.com/cn/album/test/123", "music.apple.com"),
            ("https://y.qq.com/n/ryqq/songDetail/001", "y.qq.com"),
        ] {
            let ctx = parse_browser_url(raw).unwrap_or_else(|| panic!("should parse {raw}"));
            assert_eq!(ctx.domain, domain);
            assert!(ctx.is_music_site, "{raw} should be recognized as music site");
        }
    }

    #[test]
    fn rejects_non_http_and_invalid_address_bar_inputs() {
        for bad in [
            "",
            "   ",
            "chrome://extensions",
            "edge://settings",
            "about:blank",
            "file:///C:/test.html",
            "javascript:alert(1)",
            "search query with spaces",
            "localhost",
            "not_a_domain",
        ] {
            assert_eq!(parse_browser_url(bad), None, "should reject {bad:?}");
        }
    }

    #[test]
    fn resolves_only_known_browsers_for_uia_probe() {
        assert_eq!(resolve_browser_exe_from_app_id("Chrome"), Some("chrome.exe"));
        assert_eq!(resolve_browser_exe_from_app_id("msedge.exe"), Some("msedge.exe"));
        assert_eq!(resolve_browser_exe_from_app_id("cloudmusic.exe"), None);
        assert_eq!(probe_active_browser_url("cloudmusic.exe"), None);
    }
}
