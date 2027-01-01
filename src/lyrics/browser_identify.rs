//! 浏览器来源专属双层歌名识别模块（与原生音乐播放器算法完全隔离）。
//!
//! - 第一层（零扩展）：通过 Windows 原生 UIA 读取浏览器地址栏 URL，
//!   拉取 YouTube 公开页（Content ID 官方音乐卡片、说明栏标注、长视频章节）
//!   或 B 站公开 API（多 P 当前分 P 标题、简介原唱与时长）。
//! - 第二层（低分/未命中兜底）：通过免费免 Key 的 iTunes Search API
//!   配合「原题/频道反向验证」完成跨语种/罗马音/别名标准化，
//!   并支持离线纯本地整串反向兜底。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;
use windows::core::{Interface, VARIANT};
use windows::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM, RPC_E_CHANGED_MODE};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationValuePattern, TreeScope_Descendants,
    UIA_ControlTypePropertyId, UIA_EditControlTypeId, UIA_ValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible,
};

use crate::lyrics::http::{http_get, http_get_with_limit, url_encode};
use crate::lyrics::lrc::LyricLine;
use crate::lyrics::scoring::{
    is_cjk_ideograph, normalize_token, to_simplified_chinese,
};

const YOUTUBE_HTML_MAX_BYTES: usize = 1_800_000;
const YOUTUBE_HTTP_TIMEOUT: Duration = Duration::from_millis(2200);
const BILIBILI_HTTP_TIMEOUT: Duration = Duration::from_millis(1800);
const ITUNES_HTTP_TIMEOUT: Duration = Duration::from_millis(1800);
const PAGE_CACHE_CAP: usize = 16;
const ITUNES_CACHE_CAP: usize = 32;
const MAX_CHAPTERS: usize = 100;
const LONG_VIDEO_CHAPTER_MIN_SECS: f64 = 420.0;
const CHAPTER_SONG_MIN_SECS: f64 = 45.0;
const CHAPTER_SONG_MAX_SECS: f64 = 540.0;
pub(crate) const FALLBACK_TRIGGER_SCORE: i32 = 85;

/// 仅在浏览器来源（`is_browser_app`）构造的轻量上下文，原生播放器为 `None`。
#[derive(Debug, Clone)]
pub(crate) struct BrowserTrackContext {
    pub app_id: String,
    pub raw_title: String,
    pub raw_artist: String,
    pub raw_album: String,
    pub duration_secs: f64,
    pub position_secs: f64,
}

/// 第一层平台官方/结构化识别结果。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ResolvedBrowserTrack {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: f64,
    /// 若命中长合集视频的某一章节，则记录该章节起点以便平移歌词时间轴。
    pub chapter_start_secs: Option<f64>,
    pub source_tag: &'static str,
}

/// 第二层 iTunes / 反向验证标准化结果。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NormalizedBrowserTrack {
    pub title: String,
    pub artist: String,
    pub duration_secs: f64,
    pub source_tag: &'static str,
}

/// 仅驻留于歌词 worker 单线程的小容量识别缓存（总占用 < 64 KB）。
#[derive(Default)]
pub(crate) struct BrowserIdentifyCache {
    youtube_pages: VecDeque<(String, Option<YoutubePageMeta>)>,
    bilibili_pages: VecDeque<(String, Option<BilibiliPageMeta>)>,
    itunes_queries: VecDeque<(String, Option<ItunesResolved>)>,
}

impl BrowserIdentifyCache {
    fn get_youtube(&self, video_id: &str) -> Option<&Option<YoutubePageMeta>> {
        self.youtube_pages
            .iter()
            .find(|(k, _)| k == video_id)
            .map(|(_, v)| v)
    }

    fn put_youtube(&mut self, video_id: String, meta: Option<YoutubePageMeta>) {
        self.youtube_pages.retain(|(k, _)| k != &video_id);
        if self.youtube_pages.len() >= PAGE_CACHE_CAP {
            self.youtube_pages.pop_back();
        }
        self.youtube_pages.push_front((video_id, meta));
    }

    fn get_bilibili(&self, bvid: &str) -> Option<&Option<BilibiliPageMeta>> {
        self.bilibili_pages
            .iter()
            .find(|(k, _)| k == bvid)
            .map(|(_, v)| v)
    }

    fn put_bilibili(&mut self, bvid: String, meta: Option<BilibiliPageMeta>) {
        self.bilibili_pages.retain(|(k, _)| k != &bvid);
        if self.bilibili_pages.len() >= PAGE_CACHE_CAP {
            self.bilibili_pages.pop_back();
        }
        self.bilibili_pages.push_front((bvid, meta));
    }

    fn get_itunes(&self, key: &str) -> Option<&Option<ItunesResolved>> {
        self.itunes_queries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    fn put_itunes(&mut self, key: String, val: Option<ItunesResolved>) {
        self.itunes_queries.retain(|(k, _)| k != &key);
        if self.itunes_queries.len() >= ITUNES_CACHE_CAP {
            self.itunes_queries.pop_back();
        }
        self.itunes_queries.push_front((key, val));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParsedMediaUrl {
    Youtube { video_id: String, is_yt_music: bool },
    Bilibili { bvid: String, page: usize },
}

#[derive(Debug, Clone, PartialEq)]
struct ChapterItem {
    start_secs: f64,
    title: String,
}

#[derive(Debug, Clone, PartialEq)]
struct YoutubePageMeta {
    page_title: String,
    channel_name: String,
    duration_secs: f64,
    music_cards: Vec<(String, String, String)>, // (song, artist, album)
    desc_title: Option<String>,
    desc_artist: Option<String>,
    chapters: Vec<ChapterItem>,
}

#[derive(Debug, Clone, PartialEq)]
struct BilibiliPageItem {
    page: usize,
    part: String,
    duration_secs: f64,
}

#[derive(Debug, Clone, PartialEq)]
struct BilibiliPageMeta {
    title: String,
    owner: String,
    duration_secs: f64,
    desc_title: Option<String>,
    desc_artist: Option<String>,
    pages: Vec<BilibiliPageItem>,
}

#[derive(Debug, Clone, PartialEq)]
struct ItunesResolved {
    title: String,
    artist: String,
    duration_secs: f64,
}

/// 第一层入口：尝试通过 Windows 原生 UIA 获取浏览器 URL 并解析平台官方元信息。
pub(crate) fn resolve_layer1_from_browser(
    ctx: &BrowserTrackContext,
    cache: &mut BrowserIdentifyCache,
    cancel: &AtomicBool,
) -> Option<ResolvedBrowserTrack> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let url = read_browser_url_uia(&ctx.app_id, &ctx.raw_title)?;
    let parsed = parse_supported_media_url(&url)?;

    match parsed {
        ParsedMediaUrl::Youtube {
            video_id,
            is_yt_music,
        } => {
            // YouTube Music 自身 SMTC 已提供标准单曲与歌手，无需再抓页面
            if is_yt_music {
                return None;
            }
            let meta = if let Some(cached) = cache.get_youtube(&video_id) {
                cached.clone()
            } else {
                let fetched = fetch_youtube_page_meta(&video_id, cancel);
                if !cancel.load(Ordering::Relaxed) {
                    cache.put_youtube(video_id, fetched.clone());
                }
                fetched
            }?;
            select_youtube_identity(&meta, ctx)
        }
        ParsedMediaUrl::Bilibili { bvid, page } => {
            let meta = if let Some(cached) = cache.get_bilibili(&bvid) {
                cached.clone()
            } else {
                let fetched = fetch_bilibili_page_meta(&bvid, cancel);
                if !cancel.load(Ordering::Relaxed) {
                    cache.put_bilibili(bvid, fetched.clone());
                }
                fetched
            }?;
            select_bilibili_identity(&meta, page, ctx)
        }
    }
}

/// 第二层入口：浏览器低分/未命中时，使用免费 iTunes Search + 反向验证标准化歌名与原唱。
pub(crate) fn resolve_layer2_itunes(
    ctx: &BrowserTrackContext,
    cache: &mut BrowserIdentifyCache,
    cancel: &AtomicBool,
) -> Option<NormalizedBrowserTrack> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let term = build_itunes_search_term(&ctx.raw_title, &ctx.raw_artist);
    if term.is_empty() {
        return None;
    }
    let country = pick_itunes_country(&term);
    let cache_key = format!(
        "{}|{}|{}",
        country,
        normalize_token(&term),
        (ctx.duration_secs / 5.0).round().max(0.0) as u32
    );
    let resolved = if let Some(cached) = cache.get_itunes(&cache_key) {
        cached.clone()
    } else {
        let fetched = fetch_itunes_reverse_match(&term, country, ctx, cancel);
        if !cancel.load(Ordering::Relaxed) {
            cache.put_itunes(cache_key, fetched.clone());
        }
        fetched
    }?;
    Some(NormalizedBrowserTrack {
        title: resolved.title,
        artist: resolved.artist,
        duration_secs: if ctx.duration_secs > 10.0 {
            ctx.duration_secs
        } else {
            resolved.duration_secs
        },
        source_tag: "iTunes 反向标准化",
    })
}

/// 第二层离线兜底：当无 URL 且 iTunes 未命中时，构造去噪整串无歌手查询以防频道名污染。
pub(crate) fn build_reverse_title_only_fallback(ctx: &BrowserTrackContext) -> Option<String> {
    let stripped = strip_search_tags_for_fallback(&ctx.raw_title);
    let norm = normalize_token(&stripped);
    if norm.chars().count() < 2 {
        return None;
    }
    Some(stripped)
}

/// 浏览器第二层离线兜底结果核验：避免空歌手检索撞上同名无关歌曲。
pub(crate) fn verify_reverse_fallback_match(
    ctx: &BrowserTrackContext,
    matched_title: &str,
    matched_artist: &str,
    matched_duration: Option<f64>,
) -> bool {
    let raw_title_norm = normalize_token(&to_simplified_chinese(&ctx.raw_title));
    let raw_artist_norm = normalize_token(&to_simplified_chinese(&ctx.raw_artist));
    let cand_title_norm = normalize_token(&to_simplified_chinese(matched_title));
    let cand_artist_norm = normalize_token(&to_simplified_chinese(matched_artist));
    if cand_title_norm.is_empty() || raw_title_norm.is_empty() {
        return false;
    }
    let title_hit = token_contains_reliable(&raw_title_norm, &cand_title_norm);
    let artist_hit = artist_token_hits_raw(&cand_artist_norm, &raw_title_norm, &raw_artist_norm);
    let dur_diff = match matched_duration {
        Some(d) if d > 10.0 && ctx.duration_secs > 10.0 => Some((d - ctx.duration_secs).abs()),
        _ => None,
    };
    if matches!(dur_diff, Some(d) if d > 40.0) {
        return false;
    }
    if title_hit && artist_hit {
        return true;
    }
    title_hit && matches!(dur_diff, Some(d) if d <= 8.0)
}

/// 若第一层命中长视频章节，则将单曲歌词时间轴平移至该章节在视频中的起点。
pub(crate) fn shift_lyric_lines(lines: &mut [LyricLine], offset_secs: f64) {
    if !offset_secs.is_finite() || offset_secs <= 0.0 {
        return;
    }
    for line in lines {
        line.time_secs += offset_secs;
        for w in &mut line.words {
            w.start_secs += offset_secs;
            w.end_secs += offset_secs;
        }
    }
}

// ---------------------------------------------------------------------------
// 第一层：Windows 原生 UIA 读取浏览器地址栏 URL
// ---------------------------------------------------------------------------

struct ComInitGuard {
    should_uninit: bool,
}

impl ComInitGuard {
    fn init_mta() -> Option<Self> {
        // SAFETY: 仅在歌词后台工作线程初始化 MTA，且配对释放
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Some(Self { should_uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Some(Self {
                should_uninit: false,
            })
        } else {
            None
        }
    }
}

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: 仅当本守卫成功初始化 COM 时才释放
            unsafe { CoUninitialize() };
        }
    }
}

struct EnumBrowserCtx {
    expected_exe: &'static str,
    title_hint: String,
    fg_hwnd: isize,
    candidates: Vec<(u8, isize)>,
}

fn expected_browser_exe(app_id: &str) -> &'static str {
    let lower = app_id.to_ascii_lowercase();
    if lower.contains("msedge") || lower.contains("edge") {
        "msedge.exe"
    } else if lower.contains("chrome") {
        "chrome.exe"
    } else if lower.contains("firefox") {
        "firefox.exe"
    } else if lower.contains("brave") {
        "brave.exe"
    } else if lower.contains("opera") {
        "opera.exe"
    } else if lower.contains("vivaldi") {
        "vivaldi.exe"
    } else if lower.contains("arc") {
        "arc.exe"
    } else if lower.contains("zen") {
        "zen.exe"
    } else if lower.contains("floorp") {
        "floorp.exe"
    } else if lower.contains("waterfox") {
        "waterfox.exe"
    } else if lower.contains("qqbrowser") {
        "qqbrowser.exe"
    } else {
        ""
    }
}

fn is_known_browser_exe(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        "chrome.exe"
            | "msedge.exe"
            | "firefox.exe"
            | "brave.exe"
            | "opera.exe"
            | "vivaldi.exe"
            | "arc.exe"
            | "zen.exe"
            | "floorp.exe"
            | "waterfox.exe"
            | "360chrome.exe"
            | "360chromex.exe"
            | "qqbrowser.exe"
    )
}

fn query_process_exe_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    // SAFETY: 标准只读进程路径查询，使用后立即关闭句柄
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 260];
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
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        let exe = full.rsplit(['\\', '/']).next()?;
        Some(exe.to_ascii_lowercase())
    }
}

fn get_window_title_string(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: 传入有效栈缓冲区长度
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

unsafe extern "system" fn enum_browser_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumBrowserCtx);
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return BOOL(1);
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let Some(exe) = query_process_exe_name(pid) else {
        return BOOL(1);
    };
    let exe_match = if !ctx.expected_exe.is_empty() {
        exe == ctx.expected_exe
    } else {
        is_known_browser_exe(&exe)
    };
    if !exe_match {
        return BOOL(1);
    }

    let win_title = get_window_title_string(hwnd);
    if win_title.is_empty() {
        return BOOL(1);
    }
    let mut priority = 1u8;
    if !ctx.title_hint.is_empty() {
        let win_norm = normalize_token(&to_simplified_chinese(&win_title));
        if !win_norm.is_empty() && token_contains_reliable(&win_norm, &ctx.title_hint) {
            priority = 3;
        }
    }
    if priority < 3 && hwnd.0 as isize == ctx.fg_hwnd {
        priority = 2;
    }
    ctx.candidates.push((priority, hwnd.0 as isize));
    BOOL(1)
}

fn read_browser_url_uia(app_id: &str, smtc_title: &str) -> Option<String> {
    let _com = ComInitGuard::init_mta()?;
    let fg_hwnd = unsafe { GetForegroundWindow().0 as isize };
    let title_hint = normalize_token(&to_simplified_chinese(smtc_title));
    let mut enum_ctx = EnumBrowserCtx {
        expected_exe: expected_browser_exe(app_id),
        title_hint,
        fg_hwnd,
        candidates: Vec::with_capacity(8),
    };
    // SAFETY: 同步枚举顶层窗口，回调期间 enum_ctx 保持有效
    unsafe {
        let _ = EnumWindows(
            Some(enum_browser_windows_proc),
            LPARAM((&mut enum_ctx as *mut EnumBrowserCtx) as isize),
        );
    }
    if enum_ctx.candidates.is_empty() {
        return None;
    }
    enum_ctx.candidates.sort_by(|a, b| b.0.cmp(&a.0));

    // SAFETY: COM 已在本线程初始化，仅查询只读 Edit 地址栏控件（跳过 TabItem）
    unsafe {
        let uia: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let cond = uia
            .CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_EditControlTypeId.0),
            )
            .ok()?;

        for &(_, raw_hwnd) in enum_ctx.candidates.iter().take(3) {
            let Ok(root) = uia.ElementFromHandle(HWND(raw_hwnd as *mut _)) else {
                continue;
            };
            let Ok(arr) = root.FindAll(TreeScope_Descendants, &cond) else {
                continue;
            };
            let count = arr.Length().unwrap_or(0).clamp(0, 16);
            for i in 0..count {
                let Ok(el) = arr.GetElement(i) else {
                    continue;
                };
                let Ok(pat_unk) = el.GetCurrentPattern(UIA_ValuePatternId) else {
                    continue;
                };
                let Ok(val_pat) = pat_unk.cast::<IUIAutomationValuePattern>() else {
                    continue;
                };
                let Ok(val) = val_pat.CurrentValue() else {
                    continue;
                };
                let text = val.to_string();
                if parse_supported_media_url(&text).is_some() {
                    return Some(text);
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// URL 解析（YouTube / B 站）
// ---------------------------------------------------------------------------

fn parse_supported_media_url(raw: &str) -> Option<ParsedMediaUrl> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let host_end = without_scheme
        .find(['/', '?', '#'])
        .unwrap_or(without_scheme.len());
    let host = without_scheme[..host_end].to_ascii_lowercase();
    let rest = &without_scheme[host_end..];

    let is_yt_music = host == "music.youtube.com";
    if is_yt_music
        || host == "www.youtube.com"
        || host == "youtube.com"
        || host == "m.youtube.com"
    {
        if let Some(vid) = extract_youtube_video_id(rest) {
            return Some(ParsedMediaUrl::Youtube {
                video_id: vid,
                is_yt_music,
            });
        }
        return None;
    }
    if host == "youtu.be" {
        let seg = rest
            .trim_start_matches('/')
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("");
        if is_valid_youtube_id(seg) {
            return Some(ParsedMediaUrl::Youtube {
                video_id: seg.to_string(),
                is_yt_music: false,
            });
        }
        return None;
    }
    if host == "www.bilibili.com" || host == "bilibili.com" || host == "m.bilibili.com" {
        if let Some((bvid, page)) = extract_bilibili_bvid_and_page(rest) {
            return Some(ParsedMediaUrl::Bilibili { bvid, page });
        }
    }
    None
}

fn is_valid_youtube_id(s: &str) -> bool {
    s.len() == 11
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn extract_youtube_video_id(rest: &str) -> Option<String> {
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, q.split('#').next().unwrap_or("")),
        None => (rest.split('#').next().unwrap_or(""), ""),
    };
    if let Some(shorts) = path.strip_prefix("/shorts/") {
        let id = shorts.split('/').next().unwrap_or("");
        if is_valid_youtube_id(id) {
            return Some(id.to_string());
        }
    }
    for pair in query.split('&') {
        if let Some(v) = pair.strip_prefix("v=") {
            if is_valid_youtube_id(v) {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn extract_bilibili_bvid_and_page(rest: &str) -> Option<(String, usize)> {
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, q.split('#').next().unwrap_or("")),
        None => (rest.split('#').next().unwrap_or(""), ""),
    };
    let bvid = path.split('/').find(|seg| {
        seg.len() == 12
            && seg.starts_with("BV")
            && seg[2..].bytes().all(|b| b.is_ascii_alphanumeric())
    })?;
    let mut page = 1usize;
    for pair in query.split('&') {
        if let Some(p_str) = pair.strip_prefix("p=") {
            if let Ok(p) = p_str.parse::<usize>() {
                if (1..=500).contains(&p) {
                    page = p;
                }
            }
        }
    }
    Some((bvid.to_string(), page))
}

// ---------------------------------------------------------------------------
// 第一层：YouTube 公开页流式片段解析（Content ID 卡片 / 说明栏 / 章节）
// ---------------------------------------------------------------------------

fn fetch_youtube_page_meta(video_id: &str, cancel: &AtomicBool) -> Option<YoutubePageMeta> {
    let path = format!("/watch?v={video_id}&hl=en");
    let headers = "Accept-Language: en-US,en;q=0.9\r\nAccept: text/html\r\n";
    let deadline = Instant::now() + YOUTUBE_HTTP_TIMEOUT;
    let (status, body) = http_get_with_limit(
        "www.youtube.com",
        443,
        true,
        &path,
        headers,
        cancel,
        deadline,
        YOUTUBE_HTML_MAX_BYTES,
    )?;
    if status != 200 || body.is_empty() {
        return None;
    }
    parse_youtube_watch_html(&body)
}

#[derive(Deserialize)]
struct YtVideoDetails {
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
struct YtAttrSubtitle {
    #[serde(default)]
    content: String,
}

#[derive(Deserialize)]
struct YtVideoAttrViewModel {
    #[serde(default)]
    title: String,
    #[serde(default)]
    subtitle: String,
    #[serde(rename = "secondarySubtitle")]
    secondary_subtitle: Option<YtAttrSubtitle>,
}

#[derive(Deserialize)]
struct YtTextRun {
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct YtTextField {
    #[serde(rename = "simpleText", default)]
    simple_text: String,
    #[serde(default)]
    runs: Vec<YtTextRun>,
}

impl YtTextField {
    fn into_text(self) -> String {
        if !self.simple_text.is_empty() {
            self.simple_text
        } else {
            self.runs.into_iter().map(|r| r.text).collect()
        }
    }
}

#[derive(Deserialize)]
struct YtMetadataRow {
    title: Option<YtTextField>,
    #[serde(default)]
    contents: Vec<YtTextField>,
}

#[derive(Deserialize)]
struct YtChapterRenderer {
    title: Option<YtTextField>,
    #[serde(rename = "timeRangeStartMillis", default)]
    time_range_start_millis: u64,
}

fn parse_youtube_watch_html(html: &[u8]) -> Option<YoutubePageMeta> {
    let mut page_title = String::new();
    let mut channel_name = String::new();
    let mut duration_secs = 0.0f64;
    let mut short_desc = String::new();

    if let Some(slice) = find_json_object_after_key(html, b"\"videoDetails\":", 128 * 1024) {
        if let Ok(vd) = serde_json::from_slice::<YtVideoDetails>(slice) {
            page_title = vd.title.trim().to_string();
            channel_name = vd.author.trim().to_string();
            duration_secs = vd.length_seconds.parse::<f64>().unwrap_or(0.0);
            short_desc = vd.short_description;
        }
    }

    let music_cards = extract_youtube_music_cards(html);
    let mut chapters = extract_youtube_chapter_renderers(html);
    if chapters.len() < 2 && !short_desc.is_empty() {
        chapters = extract_description_chapters(&short_desc);
    }
    let (desc_title, desc_artist) = extract_description_credits(&short_desc);

    if page_title.is_empty() && music_cards.is_empty() && chapters.is_empty() {
        return None;
    }

    Some(YoutubePageMeta {
        page_title,
        channel_name,
        duration_secs,
        music_cards,
        desc_title,
        desc_artist,
        chapters,
    })
}

fn extract_youtube_music_cards(html: &[u8]) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    // 新版 YouTube 音乐卡片位于 videoDescriptionMusicSectionRenderer 内
    if let Some(sec) =
        find_json_object_after_key(html, b"\"videoDescriptionMusicSectionRenderer\":", 256 * 1024)
    {
        let mut cursor = 0usize;
        let needle = b"\"videoAttributeViewModel\":";
        while let Some(rel) = find_subslice(&sec[cursor..], needle) {
            let obj_start = cursor + rel + needle.len();
            if let Some(obj) = extract_json_object_at(sec, obj_start, 32 * 1024) {
                if let Ok(vm) = serde_json::from_slice::<YtVideoAttrViewModel>(obj) {
                    let song = vm.title.trim().to_string();
                    let artist = vm.subtitle.trim().to_string();
                    let album = vm
                        .secondary_subtitle
                        .map(|s| s.content.trim().to_string())
                        .unwrap_or_default();
                    if !song.is_empty() && !artist.is_empty() {
                        out.push((song, artist, album));
                        if out.len() >= 4 {
                            break;
                        }
                    }
                }
                cursor = obj_start + obj.len();
            } else {
                cursor = obj_start;
            }
        }
        if !out.is_empty() {
            return out;
        }
    }

    // 兼容旧版 metadataRowRenderer（Song / Artist / Album）
    let mut song = String::new();
    let mut artist = String::new();
    let mut album = String::new();
    let needle = b"\"metadataRowRenderer\":";
    let mut cursor = 0usize;
    while let Some(rel) = find_subslice(&html[cursor..], needle) {
        let obj_start = cursor + rel + needle.len();
        if let Some(obj) = extract_json_object_at(html, obj_start, 16 * 1024) {
            if let Ok(row) = serde_json::from_slice::<YtMetadataRow>(obj) {
                let label = row
                    .title
                    .map(YtTextField::into_text)
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase();
                let val = row
                    .contents
                    .into_iter()
                    .next()
                    .map(YtTextField::into_text)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if !val.is_empty() {
                    match label.as_str() {
                        "song" if song.is_empty() => song = val,
                        "artist" if artist.is_empty() => artist = val,
                        "album" if album.is_empty() => album = val,
                        _ => {}
                    }
                }
            }
            cursor = obj_start + obj.len();
        } else {
            cursor = obj_start;
        }
        if !song.is_empty() && !artist.is_empty() && !album.is_empty() {
            break;
        }
    }
    if !song.is_empty() && !artist.is_empty() {
        out.push((song, artist, album));
    }
    out
}

fn extract_youtube_chapter_renderers(html: &[u8]) -> Vec<ChapterItem> {
    let mut out = Vec::new();
    let needle = b"\"chapterRenderer\":";
    let mut cursor = 0usize;
    while out.len() < MAX_CHAPTERS {
        let Some(rel) = find_subslice(&html[cursor..], needle) else {
            break;
        };
        let obj_start = cursor + rel + needle.len();
        if let Some(obj) = extract_json_object_at(html, obj_start, 8 * 1024) {
            if let Ok(ch) = serde_json::from_slice::<YtChapterRenderer>(obj) {
                let title = ch
                    .title
                    .map(YtTextField::into_text)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if !title.is_empty() {
                    let start_secs = ch.time_range_start_millis as f64 / 1000.0;
                    if out
                        .last()
                        .is_none_or(|prev: &ChapterItem| start_secs > prev.start_secs + 1.0)
                    {
                        out.push(ChapterItem { start_secs, title });
                    }
                }
            }
            cursor = obj_start + obj.len();
        } else {
            cursor = obj_start;
        }
    }
    out
}

fn select_youtube_identity(
    meta: &YoutubePageMeta,
    ctx: &BrowserTrackContext,
) -> Option<ResolvedBrowserTrack> {
    let total_dur = if ctx.duration_secs > 10.0 {
        ctx.duration_secs
    } else {
        meta.duration_secs
    };

    // 1. 长视频多章节（歌回/串烧/合集）：按当前播放进度定位章节曲目并平移歌词起点
    if total_dur >= LONG_VIDEO_CHAPTER_MIN_SECS && meta.chapters.len() >= 2 {
        if let Some(ch_res) = pick_chapter_track(&meta.chapters, ctx.position_secs, total_dur) {
            return Some(ch_res);
        }
    }

    // 2. YouTube Content ID 官方单曲卡片（最高可信度）
    if meta.music_cards.len() == 1 {
        let (song, artist, album) = &meta.music_cards[0];
        return Some(ResolvedBrowserTrack {
            title: song.clone(),
            artist: artist.clone(),
            album: album.clone(),
            duration_secs: total_dur,
            chapter_start_secs: None,
            source_tag: "YouTube Content ID",
        });
    }

    // 3. 说明栏明确标注了原曲/原唱
    if meta.desc_title.is_some() || meta.desc_artist.is_some() {
        let title = meta
            .desc_title
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if !meta.page_title.is_empty() {
                    meta.page_title.clone()
                } else {
                    ctx.raw_title.clone()
                }
            });
        let artist = meta
            .desc_artist
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if !ctx.raw_artist.is_empty() {
                    ctx.raw_artist.clone()
                } else {
                    meta.channel_name.clone()
                }
            });
        if title != ctx.raw_title || artist != ctx.raw_artist {
            return Some(ResolvedBrowserTrack {
                title,
                artist,
                album: ctx.raw_album.clone(),
                duration_secs: total_dur,
                chapter_start_secs: None,
                source_tag: "YouTube 说明栏标注",
            });
        }
    }

    None
}

fn pick_chapter_track(
    chapters: &[ChapterItem],
    position_secs: f64,
    total_dur: f64,
) -> Option<ResolvedBrowserTrack> {
    if chapters.len() < 2 || !position_secs.is_finite() {
        return None;
    }
    let pos = position_secs.max(0.0);
    let idx = chapters
        .iter()
        .rposition(|c| pos + 0.5 >= c.start_secs)
        .unwrap_or(0);
    let cur = &chapters[idx];
    let next_start = chapters
        .get(idx + 1)
        .map(|c| c.start_secs)
        .unwrap_or(total_dur);
    let seg_dur = (next_start - cur.start_secs).max(0.0);
    if !(CHAPTER_SONG_MIN_SECS..=CHAPTER_SONG_MAX_SECS).contains(&seg_dur) {
        return None;
    }
    if is_non_song_chapter_title(&cur.title) {
        return None;
    }
    Some(ResolvedBrowserTrack {
        title: cur.title.clone(),
        artist: String::new(),
        album: String::new(),
        duration_secs: seg_dur,
        chapter_start_secs: (cur.start_secs > 1.0).then_some(cur.start_secs),
        source_tag: "YouTube 章节曲目",
    })
}

fn is_non_song_chapter_title(title: &str) -> bool {
    let lower = to_simplified_chinese(title).trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    matches!(
        lower.as_str(),
        "intro"
            | "outro"
            | "opening"
            | "ending"
            | "mc"
            | "talk"
            | "chat"
            | "start"
            | "end"
            | "片头"
            | "片尾"
            | "开场"
            | "结尾"
            | "闲聊"
            | "杂谈"
            | "预告"
            | "简介"
    )
}

// ---------------------------------------------------------------------------
// 第一层：B 站公开 API（多 P 分集真实标题 / 简介原唱）
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct BiliViewResp {
    code: i32,
    data: Option<BiliViewData>,
}

#[derive(Deserialize)]
struct BiliViewData {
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

fn fetch_bilibili_page_meta(bvid: &str, cancel: &AtomicBool) -> Option<BilibiliPageMeta> {
    let path = format!("/x/web-interface/view?bvid={bvid}");
    let headers = "Referer: https://www.bilibili.com/\r\nAccept: application/json\r\n";
    let deadline = Instant::now() + BILIBILI_HTTP_TIMEOUT;
    let (status, body) = http_get("api.bilibili.com", &path, headers, cancel, deadline)?;
    if status != 200 || body.is_empty() {
        return None;
    }
    parse_bilibili_view_json(&body)
}

fn parse_bilibili_view_json(body: &[u8]) -> Option<BilibiliPageMeta> {
    let resp: BiliViewResp = serde_json::from_slice(body).ok()?;
    if resp.code != 0 {
        return None;
    }
    let data = resp.data?;
    let (desc_title, desc_artist) = extract_description_credits(&data.desc);
    let pages = data
        .pages
        .into_iter()
        .take(200)
        .map(|p| BilibiliPageItem {
            page: p.page,
            part: p.part.trim().to_string(),
            duration_secs: p.duration,
        })
        .collect();
    Some(BilibiliPageMeta {
        title: data.title.trim().to_string(),
        owner: data.owner.map(|o| o.name.trim().to_string()).unwrap_or_default(),
        duration_secs: data.duration,
        desc_title,
        desc_artist,
        pages,
    })
}

fn select_bilibili_identity(
    meta: &BilibiliPageMeta,
    page: usize,
    ctx: &BrowserTrackContext,
) -> Option<ResolvedBrowserTrack> {
    // 1. 多 P 合集：直接取当前分 P 的真实标题与分 P 时长
    if meta.pages.len() > 1 {
        let target = meta
            .pages
            .iter()
            .find(|p| p.page == page)
            .or_else(|| meta.pages.first())?;
        if !is_meaningless_part_name(&target.part) {
            let part_dur = if target.duration_secs > 10.0 {
                target.duration_secs
            } else {
                ctx.duration_secs
            };
            let artist = meta.desc_artist.clone().unwrap_or_default();
            return Some(ResolvedBrowserTrack {
                title: target.part.clone(),
                artist,
                album: String::new(),
                duration_secs: part_dur,
                chapter_start_secs: None,
                source_tag: "B站多P分集标题",
            });
        }
    }

    // 2. 单 P 视频：若简介明确标注原唱/歌名则补充
    if meta.desc_title.is_some() || meta.desc_artist.is_some() {
        let title = meta
            .desc_title
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if !meta.title.is_empty() {
                    meta.title.clone()
                } else {
                    ctx.raw_title.clone()
                }
            });
        let artist = meta
            .desc_artist
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if !ctx.raw_artist.is_empty() {
                    ctx.raw_artist.clone()
                } else {
                    meta.owner.clone()
                }
            });
        let dur = if ctx.duration_secs > 10.0 {
            ctx.duration_secs
        } else {
            meta.duration_secs
        };
        if title != ctx.raw_title || artist != ctx.raw_artist {
            return Some(ResolvedBrowserTrack {
                title,
                artist,
                album: ctx.raw_album.clone(),
                duration_secs: dur,
                chapter_start_secs: None,
                source_tag: "B站简介标注",
            });
        }
    }

    None
}

fn is_meaningless_part_name(part: &str) -> bool {
    let trimmed = part.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "video" | "audio" | "未命名" | "无标题") {
        return true;
    }
    let stripped = lower.strip_prefix('p').unwrap_or(&lower);
    !stripped.is_empty() && stripped.bytes().all(|b| b.is_ascii_digit())
}

// ---------------------------------------------------------------------------
// 第二层：免费免 Key iTunes Search API + 反向验证评分器
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct ItunesSearchResp {
    #[serde(default)]
    results: Vec<ItunesSongItem>,
}

#[derive(Deserialize)]
struct ItunesSongItem {
    #[serde(rename = "trackName", default)]
    track_name: String,
    #[serde(rename = "artistName", default)]
    artist_name: String,
    #[serde(rename = "trackTimeMillis", default)]
    track_time_millis: u64,
}

fn fetch_itunes_reverse_match(
    term: &str,
    country: &str,
    ctx: &BrowserTrackContext,
    cancel: &AtomicBool,
) -> Option<ItunesResolved> {
    let path = format!(
        "/search?term={}&entity=song&limit=8&country={}",
        url_encode(term),
        country
    );
    let deadline = Instant::now() + ITUNES_HTTP_TIMEOUT;
    let (status, body) = http_get(
        "itunes.apple.com",
        &path,
        "Accept: application/json\r\n",
        cancel,
        deadline,
    )?;
    if status != 200 || body.is_empty() {
        return None;
    }
    let resp: ItunesSearchResp = serde_json::from_slice(&body).ok()?;
    pick_best_itunes_candidate(&resp.results, ctx)
}

fn pick_best_itunes_candidate(
    candidates: &[ItunesSongItem],
    ctx: &BrowserTrackContext,
) -> Option<ItunesResolved> {
    let raw_title_simp = to_simplified_chinese(&ctx.raw_title);
    let raw_artist_simp = to_simplified_chinese(&ctx.raw_artist);
    let raw_title_norm = normalize_token(&raw_title_simp);
    let raw_artist_norm = normalize_token(&raw_artist_simp);
    let raw_has_non_ascii = ctx.raw_title.chars().any(|c| !c.is_ascii());

    let mut best: Option<(i32, ItunesResolved)> = None;
    for (idx, item) in candidates.iter().enumerate() {
        let title = item.track_name.trim();
        let artist = item.artist_name.trim();
        if title.is_empty() || artist.is_empty() {
            continue;
        }
        let cand_dur = item.track_time_millis as f64 / 1000.0;
        let cand_title_simp = to_simplified_chinese(title);
        let cand_title_norm = normalize_token(&cand_title_simp);
        let cand_title_stripped = normalize_token(&strip_simple_parens(&cand_title_simp));
        let cand_artist_norm = normalize_token(&to_simplified_chinese(artist));
        if cand_title_norm.is_empty() {
            continue;
        }

        let title_hit = token_contains_reliable(&raw_title_norm, &cand_title_norm)
            || (!cand_title_stripped.is_empty()
                && token_contains_reliable(&raw_title_norm, &cand_title_stripped));
        let artist_hit = artist_token_hits_raw(&cand_artist_norm, &raw_title_norm, &raw_artist_norm);

        let dur_diff = if ctx.duration_secs > 10.0 && cand_dur > 10.0 {
            Some((cand_dur - ctx.duration_secs).abs())
        } else {
            None
        };
        if matches!(dur_diff, Some(d) if d > 45.0) {
            continue;
        }

        // 跨语种/罗马音场景：原始标题为纯拉丁（如 Uchiage Hanabi），候选用非 ASCII 原名，
        // 仅允许 iTunes 前 3 顺位且「歌手命中或时长差 <= 4s」双重保险通过
        let cand_has_non_ascii = title.chars().any(|c| !c.is_ascii());
        let cross_script_ok = !title_hit
            && !raw_has_non_ascii
            && cand_has_non_ascii
            && idx < 3
            && (artist_hit || matches!(dur_diff, Some(d) if d <= 4.0));

        if !title_hit && !cross_script_ok {
            continue;
        }

        let mut score = 0i32;
        if title_hit {
            score += if raw_title_norm == cand_title_norm {
                75
            } else {
                60
            };
        } else if cross_script_ok {
            score += 54 - (idx as i32 * 4);
        }

        if artist_hit {
            score += 35;
        }
        if let Some(d) = dur_diff {
            if d <= 3.0 {
                score += 28;
            } else if d <= 8.0 {
                score += 18;
            } else if d <= 18.0 {
                score += 6;
            } else if d > 30.0 {
                score -= 20;
            }
        }
        if idx == 0 {
            score += 5;
        }

        // 必须达到安全门槛：避免仅凭单边短词误判
        if score >= 75 {
            let resolved = ItunesResolved {
                title: title.to_string(),
                artist: artist.to_string(),
                duration_secs: cand_dur,
            };
            if best.as_ref().is_none_or(|(b, _)| score > *b) {
                best = Some((score, resolved));
            }
        }
    }

    best.map(|(_, r)| r)
}

fn build_itunes_search_term(raw_title: &str, raw_artist: &str) -> String {
    let clean_t = strip_search_tags_for_fallback(raw_title);
    if clean_t.is_empty() {
        return String::new();
    }
    let clean_a = raw_artist
        .trim()
        .trim_end_matches(" - Topic")
        .trim_end_matches(" - 主题")
        .trim();
    let t_norm = normalize_token(&to_simplified_chinese(&clean_t));
    let a_norm = normalize_token(&to_simplified_chinese(clean_a));
    let use_artist = !a_norm.is_empty()
        && !t_norm.contains(&a_norm)
        && clean_a.chars().count() <= 24
        && !looks_like_generic_channel(clean_a);
    let combined = if use_artist {
        format!("{clean_t} {clean_a}")
    } else {
        clean_t
    };
    combined.chars().take(80).collect::<String>().trim().to_string()
}

fn pick_itunes_country(term: &str) -> &'static str {
    let mut has_kana = false;
    let mut has_hangul = false;
    let mut has_cjk = false;
    for c in term.chars() {
        match c as u32 {
            0x3040..=0x30FF => has_kana = true,
            0xAC00..=0xD7AF => has_hangul = true,
            _ if is_cjk_ideograph(c) => has_cjk = true,
            _ => {}
        }
    }
    if has_kana {
        "JP"
    } else if has_hangul {
        "KR"
    } else if has_cjk {
        "TW"
    } else {
        "US"
    }
}

fn looks_like_generic_channel(name: &str) -> bool {
    let lower = to_simplified_chinese(name).to_ascii_lowercase();
    const WORDS: &[&str] = &[
        "lyrics",
        "lyric",
        "music",
        "official",
        "channel",
        "studio",
        "tv",
        "fm",
        "vevo",
        "唱片",
        "音乐",
        "歌词",
        "电台",
        "搬运",
        "字幕",
        "翻唱",
        "频道",
        "小站",
    ];
    WORDS.iter().any(|w| lower.contains(w))
}

// ---------------------------------------------------------------------------
// 通用轻量解析辅助函数（JSON 切片 / 说明栏 / 时间轴 / 反向子串比对）
// ---------------------------------------------------------------------------

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn find_json_object_after_key<'a>(
    bytes: &'a [u8],
    key: &[u8],
    max_len: usize,
) -> Option<&'a [u8]> {
    let pos = find_subslice(bytes, key)?;
    extract_json_object_at(bytes, pos + key.len(), max_len)
}

fn extract_json_object_at(bytes: &[u8], mut start: usize, max_len: usize) -> Option<&[u8]> {
    while start < bytes.len() && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    if start >= bytes.len() || bytes[start] != b'{' {
        return None;
    }
    let limit = (start + max_len).min(bytes.len());
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    for (i, &b) in bytes[start..limit].iter().enumerate() {
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&bytes[start..=start + i]);
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_description_credits(desc: &str) -> (Option<String>, Option<String>) {
    if desc.is_empty() {
        return (None, None);
    }
    let mut title = None;
    let mut artist = None;
    const TITLE_KEYS: &[&str] = &["歌名", "曲名", "原曲", "歌曲", "song", "track", "title"];
    const ARTIST_KEYS: &[&str] = &[
        "原唱",
        "原曲演唱",
        "歌手",
        "演唱",
        "original artist",
        "original",
        "artist",
        "vocal",
    ];

    for line in desc.lines().take(40) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.len() > 160 {
            continue;
        }
        let Some(colon_idx) = trimmed.find([':', '：']) else {
            continue;
        };
        let key_raw = trimmed[..colon_idx]
            .trim()
            .trim_matches(|c: char| matches!(c, '[' | ']' | '【' | '】' | '•' | '-' | '*' | '🎵'));
        let key = to_simplified_chinese(key_raw).trim().to_ascii_lowercase();
        let val_start = colon_idx
            + trimmed[colon_idx..]
                .chars()
                .next()
                .map(char::len_utf8)
                .unwrap_or(1);
        let val = trimmed[val_start..]
            .trim()
            .trim_matches(|c: char| matches!(c, '"' | '\'' | '「' | '」' | '《' | '》'));
        if !is_plausible_credit_value(val) {
            continue;
        }
        if title.is_none() && TITLE_KEYS.iter().any(|k| key == *k) {
            title = Some(val.to_string());
        } else if artist.is_none() && ARTIST_KEYS.iter().any(|k| key == *k) {
            artist = Some(val.to_string());
        }
        if title.is_some() && artist.is_some() {
            break;
        }
    }
    (title, artist)
}

fn is_plausible_credit_value(val: &str) -> bool {
    let chars = val.chars().count();
    if chars == 0 || chars > 72 {
        return false;
    }
    let lower = val.to_ascii_lowercase();
    !lower.contains("http://")
        && !lower.contains("https://")
        && !val.contains('@')
        && !val.contains('。')
}

fn extract_description_chapters(desc: &str) -> Vec<ChapterItem> {
    let mut out = Vec::new();
    for line in desc.lines().take(200) {
        if out.len() >= MAX_CHAPTERS {
            break;
        }
        let trimmed = line.trim();
        let Some((secs, rest)) = parse_leading_timestamp(trimmed) else {
            continue;
        };
        let title = rest
            .trim()
            .trim_start_matches(['-', '–', '—', '|', ':', '：', '.', '·', ' '])
            .trim();
        if title.is_empty() || title.chars().count() > 100 {
            continue;
        }
        if out
            .last()
            .is_none_or(|prev: &ChapterItem| secs > prev.start_secs + 1.0)
        {
            out.push(ChapterItem {
                start_secs: secs,
                title: title.to_string(),
            });
        }
    }
    out
}

fn parse_leading_timestamp(line: &str) -> Option<(f64, &str)> {
    let trimmed = line.trim_start_matches(['[', '(', '【', ' ']);
    let end = trimmed
        .find(|c: char| !c.is_ascii_digit() && c != ':')
        .unwrap_or(trimmed.len());
    let ts = &trimmed[..end];
    let rest = trimmed[end..].trim_start_matches([']', ')', '】']);
    let mut parts = ts.split(':');
    let p1 = parts.next()?.parse::<u64>().ok()?;
    let p2 = parts.next()?.parse::<u64>().ok()?;
    let secs = match (parts.next(), parts.next()) {
        (None, None) if p2 < 60 => p1 * 60 + p2,
        (Some(p3_s), None) => {
            let p3 = p3_s.parse::<u64>().ok()?;
            if p2 >= 60 || p3 >= 60 {
                return None;
            }
            p1 * 3600 + p2 * 60 + p3
        }
        _ => return None,
    };
    Some((secs as f64, rest))
}

fn strip_simple_parens(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0usize;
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

fn strip_search_tags_for_fallback(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    // 剥离常见噪声括号标签（保留含歌名的引号或非噪声内容）
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let open = chars[i];
        let close = match open {
            '(' => Some(')'),
            '（' => Some('）'),
            '[' => Some(']'),
            '【' => Some('】'),
            _ => None,
        };
        if let Some(cl) = close {
            if let Some(rel) = chars[i + 1..].iter().position(|&c| c == cl) {
                let inner: String = chars[i + 1..i + 1 + rel].iter().collect();
                if is_noise_bracket_inner(&inner) {
                    out.push(' ');
                    i += rel + 2;
                    continue;
                }
            }
        }
        out.push(open);
        i += 1;
    }
    s = out;
    for noise in [
        "Official Music Video",
        "Official Video",
        "Official Audio",
        "Official MV",
        "Lyrics Video",
        "Lyric Video",
        "HDTV",
        "4K",
        "1080P",
        "60FPS",
        "高音质",
        "无损音质",
        "动态歌词",
        "纯享版",
    ] {
        if let Some(idx) = find_ascii_case_insensitive(&s, noise) {
            s.replace_range(idx..idx + noise.len(), " ");
        }
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_noise_bracket_inner(inner: &str) -> bool {
    let lower = to_simplified_chinese(inner).trim().to_ascii_lowercase();
    const NOISE: &[&str] = &[
        "mv",
        "pv",
        "official",
        "music video",
        "lyric",
        "lyrics",
        "audio",
        "4k",
        "hd",
        "1080p",
        "60fps",
        "高音质",
        "无损",
        "歌词",
        "动态歌词",
        "中日字幕",
        "中文字幕",
        "字幕",
        "完整版",
        "高清",
        "纯享",
        "现场",
        "官方",
    ];
    NOISE.iter().any(|n| lower.contains(n))
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    if needle.is_ascii() {
        let n_bytes = needle.as_bytes();
        let h_bytes = haystack.as_bytes();
        if n_bytes.len() > h_bytes.len() {
            return None;
        }
        for i in 0..=h_bytes.len() - n_bytes.len() {
            if haystack.is_char_boundary(i)
                && haystack.is_char_boundary(i + n_bytes.len())
                && h_bytes[i..i + n_bytes.len()].eq_ignore_ascii_case(n_bytes)
            {
                return Some(i);
            }
        }
        None
    } else {
        haystack.find(needle)
    }
}

fn token_contains_reliable(haystack: &str, needle: &str) -> bool {
    if haystack.is_empty() || needle.is_empty() {
        return false;
    }
    if haystack == needle {
        return true;
    }
    let has_cjk = needle.chars().any(is_cjk_ideograph);
    let min_chars = if has_cjk { 2 } else { 3 };
    let n_chars = needle.chars().count();
    let h_chars = haystack.chars().count();
    if n_chars >= min_chars && haystack.contains(needle) {
        return true;
    }
    if h_chars >= min_chars && needle.contains(haystack) && h_chars * 100 >= n_chars * 50 {
        return true;
    }
    false
}

fn artist_token_hits_raw(cand_artist_norm: &str, raw_title_norm: &str, raw_artist_norm: &str) -> bool {
    if cand_artist_norm.is_empty() {
        return false;
    }
    token_contains_reliable(raw_title_norm, cand_artist_norm)
        || token_contains_reliable(raw_artist_norm, cand_artist_norm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_youtube_and_bilibili_urls() {
        assert_eq!(
            parse_supported_media_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42s"),
            Some(ParsedMediaUrl::Youtube {
                video_id: "dQw4w9WgXcQ".into(),
                is_yt_music: false,
            })
        );
        assert_eq!(
            parse_supported_media_url("music.youtube.com/watch?v=dQw4w9WgXcQ"),
            Some(ParsedMediaUrl::Youtube {
                video_id: "dQw4w9WgXcQ".into(),
                is_yt_music: true,
            })
        );
        assert_eq!(
            parse_supported_media_url("youtu.be/dQw4w9WgXcQ?si=abc"),
            Some(ParsedMediaUrl::Youtube {
                video_id: "dQw4w9WgXcQ".into(),
                is_yt_music: false,
            })
        );
        assert_eq!(
            parse_supported_media_url("https://www.bilibili.com/video/BV1xx411c7mD/?p=3&vd_source=x"),
            Some(ParsedMediaUrl::Bilibili {
                bvid: "BV1xx411c7mD".into(),
                page: 3,
            })
        );
        assert_eq!(parse_supported_media_url("not a url"), None);
    }

    #[test]
    fn extracts_youtube_content_id_new_and_legacy_cards() {
        let html_new = r#"<html><script>var ytInitialPlayerResponse = {"videoDetails":{"title":"深夜听哭的一首歌","author":"小明搬运","lengthSeconds":"255","shortDescription":""}}; var ytInitialData = {"videoDescriptionMusicSectionRenderer":{"carouselLockups":[{"videoAttributeViewModel":{"title":"晴天","subtitle":"周杰伦","secondarySubtitle":{"content":"叶惠美"}}}]}};</script></html>"#.as_bytes();
        let meta = parse_youtube_watch_html(html_new).expect("parse new card");
        let ctx = BrowserTrackContext {
            app_id: "chrome.exe".into(),
            raw_title: "深夜听哭的一首歌".into(),
            raw_artist: "小明搬运".into(),
            raw_album: String::new(),
            duration_secs: 255.0,
            position_secs: 10.0,
        };
        let resolved = select_youtube_identity(&meta, &ctx).expect("select content id");
        assert_eq!(resolved.title, "晴天");
        assert_eq!(resolved.artist, "周杰伦");
        assert_eq!(resolved.album, "叶惠美");
        assert_eq!(resolved.source_tag, "YouTube Content ID");

        let html_legacy = r#"{"videoDetails":{"title":"random","author":"ch","lengthSeconds":"240","shortDescription":""},"metadataRowRenderer":{"title":{"simpleText":"Song"},"contents":[{"simpleText":"Lemon"}]},"metadataRowRenderer":{"title":{"simpleText":"Artist"},"contents":[{"runs":[{"text":"米津玄师"}]}]}}"#.as_bytes();
        let meta2 = parse_youtube_watch_html(html_legacy).expect("parse legacy card");
        let resolved2 = select_youtube_identity(&meta2, &ctx).expect("select legacy");
        assert_eq!(resolved2.title, "Lemon");
        assert_eq!(resolved2.artist, "米津玄师");
    }

    #[test]
    fn selects_youtube_chapter_for_long_medley_and_shifts_lyrics() {
        let html = r#"{"videoDetails":{"title":"2026 日语神曲歌回","author":"某歌势","lengthSeconds":"1200","shortDescription":"00:00 开场\n00:30 Lemon - 米津玄师\n04:45 群青 - YOASOBI\n08:55 片尾"}}"#.as_bytes();
        let meta = parse_youtube_watch_html(html).expect("parse chapters");
        let ctx = BrowserTrackContext {
            app_id: "chrome.exe".into(),
            raw_title: "2026 日语神曲歌回".into(),
            raw_artist: "某歌势".into(),
            raw_album: String::new(),
            duration_secs: 1200.0,
            position_secs: 300.0,
        };
        let resolved = select_youtube_identity(&meta, &ctx).expect("select chapter");
        assert_eq!(resolved.title, "群青 - YOASOBI");
        assert_eq!(resolved.chapter_start_secs, Some(285.0));
        assert!((resolved.duration_secs - 250.0).abs() < 0.1);

        let mut lines = vec![LyricLine {
            time_secs: 12.5,
            text: "test".into(),
            translation: None,
            explicit_interlude_after: false,
            words: vec![],
        }];
        shift_lyric_lines(&mut lines, 285.0);
        assert!((lines[0].time_secs - 297.5).abs() < 1e-6);
    }

    #[test]
    fn parses_bilibili_multipart_and_description_credits() {
        let body = r#"{"code":0,"data":{"title":"深夜精选华语合集","desc":"原唱：周杰伦","duration":600,"owner":{"name":"音乐搬运"},"pages":[{"page":1,"part":"七里香","duration":299},{"page":2,"part":"稻香","duration":223}]}}"#.as_bytes();
        let meta = parse_bilibili_view_json(body).expect("parse bili json");
        let ctx = BrowserTrackContext {
            app_id: "msedge.exe".into(),
            raw_title: "深夜精选华语合集".into(),
            raw_artist: "音乐搬运".into(),
            raw_album: String::new(),
            duration_secs: 223.0,
            position_secs: 5.0,
        };
        let resolved = select_bilibili_identity(&meta, 2, &ctx).expect("select p2");
        assert_eq!(resolved.title, "稻香");
        assert_eq!(resolved.artist, "周杰伦");
        assert_eq!(resolved.source_tag, "B站多P分集标题");
    }

    #[test]
    fn itunes_reverse_matcher_handles_noisy_and_romanized_titles() {
        let items = vec![
            ItunesSongItem {
                track_name: "千本桜".into(),
                artist_name: "黒うさP".into(),
                track_time_millis: 243_000,
            },
            ItunesSongItem {
                track_name: "打上花火".into(),
                artist_name: "DAOKO × 米津玄師".into(),
                track_time_millis: 290_000,
            },
        ];

        // 噪声整串反向双命中
        let ctx1 = BrowserTrackContext {
            app_id: "chrome.exe".into(),
            raw_title: "【初音ミク】千本桜 黒うさP [高音质]".into(),
            raw_artist: "Vocaloid 搬运站".into(),
            raw_album: String::new(),
            duration_secs: 244.0,
            position_secs: 0.0,
        };
        let r1 = pick_best_itunes_candidate(&items, &ctx1).expect("reverse match");
        assert_eq!(r1.title, "千本桜");
        assert_eq!(r1.artist, "黒うさP");

        // 跨语种罗马音 + 时长双重保险
        let ctx2 = BrowserTrackContext {
            app_id: "chrome.exe".into(),
            raw_title: "Uchiage Hanabi Lyrics".into(),
            raw_artist: "Anime Lyrics Channel".into(),
            raw_album: String::new(),
            duration_secs: 291.0,
            position_secs: 0.0,
        };
        let r2 = pick_best_itunes_candidate(&items, &ctx2).expect("cross-script match");
        assert_eq!(r2.title, "打上花火");

        // 时长严重不符拒绝误配
        let ctx3 = BrowserTrackContext {
            app_id: "chrome.exe".into(),
            raw_title: "Totally Unrelated Video".into(),
            raw_artist: "Random".into(),
            raw_album: String::new(),
            duration_secs: 500.0,
            position_secs: 0.0,
        };
        assert!(pick_best_itunes_candidate(&items, &ctx3).is_none());
    }

    #[test]
    fn reverse_fallback_verification_rejects_mismatched_homonyms() {
        let ctx = BrowserTrackContext {
            app_id: "chrome.exe".into(),
            raw_title: "晴天 周杰伦 现场版 [4K]".into(),
            raw_artist: "某独立搬运小站".into(),
            raw_album: String::new(),
            duration_secs: 269.0,
            position_secs: 0.0,
        };
        assert!(verify_reverse_fallback_match(&ctx, "晴天", "周杰伦", Some(270.0)));
        assert!(!verify_reverse_fallback_match(&ctx, "晴天", "某陌生翻唱", Some(180.0)));
    }
}
