//! 浏览器来源专属双层歌名识别模块（与原生音乐播放器算法完全隔离）。
//! - 第一层（零扩展）：Windows 原生 UIA 读取浏览器 URL → YouTube 官方卡片/说明栏/章节 或 B站多P/简介。
//! - 第二层（低分/未命中兜底）：免 Key iTunes Search 跨语种反向标准化 + 离线去噪整串双向核验。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;
use windows::core::{Interface, PWSTR, VARIANT};
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RPC_E_CHANGED_MODE};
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
use crate::lyrics::scoring::{is_cjk_ideograph, normalize_token, to_simplified_chinese};

const YOUTUBE_HTML_MAX_BYTES: usize = 1_800_000;
const HTTP_TIMEOUT_MS: u64 = 1800;
const YOUTUBE_TIMEOUT_MS: u64 = 2200;
pub(crate) const FALLBACK_TRIGGER_SCORE: i32 = 85;

/// 仅浏览器来源构造的上下文，原生音乐播放器为 `None`。
#[derive(Debug, Clone)]
pub(crate) struct BrowserTrackContext {
    pub app_id: String,
    pub raw_title: String,
    pub raw_artist: String,
    pub raw_album: String,
    pub duration_secs: f64,
    pub position_secs: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ResolvedBrowserTrack {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: f64,
    pub chapter_start_secs: Option<f64>,
    pub treat_as_official: bool,
    pub source_tag: &'static str,
}

struct LruMap<V, const CAP: usize>(VecDeque<(String, V)>);
impl<V, const CAP: usize> Default for LruMap<V, CAP> {
    fn default() -> Self { Self(VecDeque::new()) }
}
impl<V: Clone, const CAP: usize> LruMap<V, CAP> {
    fn get_or_fetch(&mut self, key: String, cancel: &AtomicBool, f: impl FnOnce() -> V) -> V {
        if let Some((_, v)) = self.0.iter().find(|(k, _)| k == &key) {
            return v.clone();
        }
        let val = f();
        if !cancel.load(Ordering::Relaxed) {
            self.0.retain(|(k, _)| k != &key);
            if self.0.len() >= CAP {
                self.0.pop_back();
            }
            self.0.push_front((key, val.clone()));
        }
        val
    }
}

/// 驻留于歌词 worker 单线程的小容量识别缓存（常驻 < 64 KB）。
#[derive(Default)]
pub(crate) struct BrowserIdentifyCache {
    youtube: LruMap<Option<YoutubeMeta>, 16>,
    bilibili: LruMap<Option<BiliMeta>, 16>,
    itunes: LruMap<Option<(String, String, f64)>, 32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MediaUrl {
    Youtube { id: String, yt_music: bool },
    Bilibili { bvid: String, page: usize },
}

#[derive(Debug, Clone)]
struct YoutubeMeta {
    title: String,
    channel: String,
    duration: f64,
    cards: Vec<(String, String, String)>,
    credits: (Option<String>, Option<String>),
    chapters: Vec<(f64, String)>,
}

#[derive(Debug, Clone)]
struct BiliMeta {
    title: String,
    owner: String,
    duration: f64,
    credits: (Option<String>, Option<String>),
    pages: Vec<(usize, String, f64)>,
}

pub(crate) fn resolve_layer1(
    ctx: &BrowserTrackContext,
    cache: &mut BrowserIdentifyCache,
    cancel: &AtomicBool,
) -> Option<ResolvedBrowserTrack> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let url = read_browser_url_uia(&ctx.app_id, &ctx.raw_title)?;
    match parse_media_url(&url)? {
        MediaUrl::Youtube { yt_music: true, .. } => None, // YTM SMTC 已含标准曲目
        MediaUrl::Youtube { id, .. } => {
            let meta = cache.youtube.get_or_fetch(id.clone(), cancel, || {
                let path = format!("/watch?v={id}&hl=en");
                let hdrs = "Accept-Language: en-US,en;q=0.9\r\nAccept: text/html\r\n";
                let (st, body) = http_get_with_limit(
                    "www.youtube.com", 443, true, &path, hdrs, cancel,
                    Instant::now() + Duration::from_millis(YOUTUBE_TIMEOUT_MS), YOUTUBE_HTML_MAX_BYTES,
                )?;
                (st == 200 && !body.is_empty()).then(|| parse_youtube_html(&body)).flatten()
            })?;
            select_youtube_identity(&meta, ctx)
        }
        MediaUrl::Bilibili { bvid, page } => {
            let meta = cache.bilibili.get_or_fetch(bvid.clone(), cancel, || {
                let path = format!("/x/web-interface/view?bvid={bvid}");
                let hdrs = "Referer: https://www.bilibili.com/\r\nAccept: application/json\r\n";
                let (st, body) = http_get(
                    "api.bilibili.com", &path, hdrs, cancel,
                    Instant::now() + Duration::from_millis(HTTP_TIMEOUT_MS),
                )?;
                (st == 200 && !body.is_empty()).then(|| parse_bilibili_json(&body)).flatten()
            })?;
            select_bilibili_identity(&meta, page, ctx)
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
    let key = format!("{}|{}|{}", country, normalize_token(&term), (ctx.duration_secs / 5.0).round().max(0.0) as u32);
    let (title, artist, dur) = cache.itunes.get_or_fetch(key, cancel, || {
        let path = format!("/search?term={}&entity=song&limit=8&country={country}", url_encode(&term));
        let (st, body) = http_get(
            "itunes.apple.com", &path, "Accept: application/json\r\n", cancel,
            Instant::now() + Duration::from_millis(HTTP_TIMEOUT_MS),
        )?;
        if st != 200 || body.is_empty() {
            return None;
        }
        let resp: ItunesResp = serde_json::from_slice(&body).ok()?;
        pick_best_itunes(&resp.results, ctx)
    })?;
    Some(ResolvedBrowserTrack {
        title,
        artist,
        album: String::new(),
        duration_secs: if ctx.duration_secs > 10.0 { ctx.duration_secs } else { dur },
        chapter_start_secs: None,
        treat_as_official: true,
        source_tag: "iTunes 反向标准化",
    })
}

pub(crate) fn build_title_only_fallback(raw_title: &str) -> Option<String> {
    let cleaned = strip_noise_tags(raw_title);
    (normalize_token(&cleaned).chars().count() >= 2).then_some(cleaned)
}

pub(crate) fn verify_reverse_match(
    ctx: &BrowserTrackContext,
    matched_title: &str,
    matched_artist: &str,
    matched_duration: Option<f64>,
) -> bool {
    let rt = normalize_token(&to_simplified_chinese(&ctx.raw_title));
    let ra = normalize_token(&to_simplified_chinese(&ctx.raw_artist));
    let ct = normalize_token(&to_simplified_chinese(matched_title));
    let ca = normalize_token(&to_simplified_chinese(matched_artist));
    if ct.is_empty() || rt.is_empty() || !token_hits(&rt, &ct) {
        return false;
    }
    let dur_diff = matched_duration
        .filter(|&d| d > 10.0 && ctx.duration_secs > 10.0)
        .map(|d| (d - ctx.duration_secs).abs());
    if matches!(dur_diff, Some(d) if d > 40.0) {
        return false;
    }
    let artist_hit = !ca.is_empty() && (token_hits(&rt, &ca) || token_hits(&ra, &ca));
    artist_hit || matches!(dur_diff, Some(d) if d <= 8.0)
}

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

// --- Windows 原生 UIA 读取浏览器地址栏 URL ---

const BROWSER_EXES: &[(&str, &str)] = &[
    ("msedge", "msedge.exe"), ("edge", "msedge.exe"), ("chrome", "chrome.exe"),
    ("firefox", "firefox.exe"), ("brave", "brave.exe"), ("opera", "opera.exe"),
    ("vivaldi", "vivaldi.exe"), ("arc", "arc.exe"), ("zen", "zen.exe"),
    ("floorp", "floorp.exe"), ("waterfox", "waterfox.exe"), ("qqbrowser", "qqbrowser.exe"),
    ("360chromex", "360chromex.exe"), ("360chrome", "360chrome.exe"),
];

struct ComGuard(bool);
impl ComGuard {
    fn init_mta() -> Option<Self> {
        // SAFETY: 仅在歌词后台线程配对初始化/释放 MTA
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() { Some(Self(true)) } else if hr == RPC_E_CHANGED_MODE { Some(Self(false)) } else { None }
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

struct EnumCtx {
    expected_exe: &'static str,
    title_hint: String,
    fg_hwnd: isize,
    candidates: Vec<(u8, isize)>,
}

fn process_exe_lower(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    // SAFETY: 只读进程映像查询并立即释放句柄
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if !ok || len == 0 {
            return None;
        }
        String::from_utf16_lossy(&buf[..len as usize])
            .rsplit(['\\', '/'])
            .next()
            .map(str::to_ascii_lowercase)
    }
}

unsafe extern "system" fn enum_browser_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumCtx);
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return BOOL(1);
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let Some(exe) = process_exe_lower(pid) else { return BOOL(1) };
    let ok = if !ctx.expected_exe.is_empty() {
        exe == ctx.expected_exe
    } else {
        BROWSER_EXES.iter().any(|&(_, e)| e == exe)
    };
    if !ok {
        return BOOL(1);
    }
    let mut tbuf = [0u16; 256];
    let tlen = GetWindowTextW(hwnd, &mut tbuf);
    if tlen <= 0 {
        return BOOL(1);
    }
    let win_norm = normalize_token(&to_simplified_chinese(&String::from_utf16_lossy(&tbuf[..tlen as usize])));
    let prio = if !ctx.title_hint.is_empty() && token_hits(&win_norm, &ctx.title_hint) {
        3
    } else if hwnd.0 as isize == ctx.fg_hwnd {
        2
    } else {
        1
    };
    ctx.candidates.push((prio, hwnd.0 as isize));
    BOOL(1)
}

fn read_browser_url_uia(app_id: &str, smtc_title: &str) -> Option<String> {
    let _com = ComGuard::init_mta()?;
    let lower = app_id.to_ascii_lowercase();
    let expected_exe = BROWSER_EXES.iter().find(|&&(k, _)| lower.contains(k)).map_or("", |&(_, e)| e);
    let mut ctx = EnumCtx {
        expected_exe,
        title_hint: normalize_token(&to_simplified_chinese(smtc_title)),
        fg_hwnd: unsafe { GetForegroundWindow().0 as isize },
        candidates: Vec::with_capacity(8),
    };
    // SAFETY: 同步枚举顶层窗口，回调期间 ctx 有效；随后仅查 Edit 地址栏（跳过 TabItem）
    unsafe {
        let _ = EnumWindows(Some(enum_browser_proc), LPARAM((&mut ctx as *mut EnumCtx) as isize));
        ctx.candidates.sort_by(|a, b| b.0.cmp(&a.0));
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let cond = uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_EditControlTypeId.0)).ok()?;
        for &(_, raw_hwnd) in ctx.candidates.iter().take(3) {
            let Ok(root) = uia.ElementFromHandle(HWND(raw_hwnd as *mut _)) else { continue };
            let Ok(arr) = root.FindAll(TreeScope_Descendants, &cond) else { continue };
            for i in 0..arr.Length().unwrap_or(0).clamp(0, 16) {
                let Some(text) = arr.GetElement(i).ok()
                    .and_then(|e| e.GetCurrentPattern(UIA_ValuePatternId).ok())
                    .and_then(|p| p.cast::<IUIAutomationValuePattern>().ok())
                    .and_then(|v| v.CurrentValue().ok())
                    .map(|s| s.to_string()) else { continue };
                if parse_media_url(&text).is_some() {
                    return Some(text);
                }
            }
        }
    }
    None
}

// --- URL 解析（YouTube / B站） ---

fn parse_media_url(raw: &str) -> Option<MediaUrl> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 2048 || s.chars().any(char::is_whitespace) {
        return None;
    }
    let body = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")).unwrap_or(s);
    let end = body.find(['/', '?', '#']).unwrap_or(body.len());
    let host = body[..end].to_ascii_lowercase();
    let rest = &body[end..];
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, q.split('#').next().unwrap_or("")),
        None => (rest.split('#').next().unwrap_or(""), ""),
    };
    let is_yt_id = |v: &str| v.len() == 11 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');

    if matches!(host.as_str(), "www.youtube.com" | "youtube.com" | "m.youtube.com" | "music.youtube.com") {
        let id = path.strip_prefix("/shorts/").and_then(|r| r.split('/').next()).filter(|v| is_yt_id(v))
            .or_else(|| query.split('&').find_map(|p| p.strip_prefix("v=")).filter(|v| is_yt_id(v)))?;
        return Some(MediaUrl::Youtube { id: id.into(), yt_music: host == "music.youtube.com" });
    }
    if host == "youtu.be" {
        let id = path.trim_start_matches('/').split('/').next().filter(|v| is_yt_id(v))?;
        return Some(MediaUrl::Youtube { id: id.into(), yt_music: false });
    }
    if matches!(host.as_str(), "www.bilibili.com" | "bilibili.com" | "m.bilibili.com") {
        let bvid = path.split('/').find(|seg| seg.len() == 12 && seg.starts_with("BV") && seg[2..].bytes().all(|b| b.is_ascii_alphanumeric()))?;
        let page = query.split('&').find_map(|p| p.strip_prefix("p=")).and_then(|n| n.parse().ok()).filter(|p| (1..=500).contains(p)).unwrap_or(1);
        return Some(MediaUrl::Bilibili { bvid: bvid.into(), page });
    }
    None
}

// --- YouTube / B站公开元信息解析 ---

#[derive(Deserialize)]
struct YtVideoDetails {
    #[serde(default)] title: String,
    #[serde(default)] author: String,
    #[serde(rename = "lengthSeconds", default)] length_seconds: String,
    #[serde(rename = "shortDescription", default)] short_description: String,
}
#[derive(Deserialize)]
struct YtAttrSub { #[serde(default)] content: String }
#[derive(Deserialize)]
struct YtAttrVm {
    #[serde(default)] title: String,
    #[serde(default)] subtitle: String,
    #[serde(rename = "secondarySubtitle")] secondary_subtitle: Option<YtAttrSub>,
}
#[derive(Deserialize)]
struct YtTextRun { #[serde(default)] text: String }
#[derive(Deserialize)]
struct YtText {
    #[serde(rename = "simpleText", default)] simple_text: String,
    #[serde(default)] runs: Vec<YtTextRun>,
}
impl YtText {
    fn text(self) -> String {
        if !self.simple_text.is_empty() { self.simple_text } else { self.runs.into_iter().map(|r| r.text).collect() }
    }
}
#[derive(Deserialize)]
struct YtMetaRow { title: Option<YtText>, #[serde(default)] contents: Vec<YtText> }
#[derive(Deserialize)]
struct YtChapter { title: Option<YtText>, #[serde(rename = "timeRangeStartMillis", default)] ms: u64 }

fn parse_youtube_html(html: &[u8]) -> Option<YoutubeMeta> {
    let mut meta = YoutubeMeta {
        title: String::new(), channel: String::new(), duration: 0.0,
        cards: Vec::new(), credits: (None, None), chapters: Vec::new(),
    };
    let mut short_desc = String::new();
    for_each_json_obj(html, b"\"videoDetails\":", 128 * 1024, 1, |slice| {
        if let Ok(vd) = serde_json::from_slice::<YtVideoDetails>(slice) {
            meta.title = vd.title.trim().into();
            meta.channel = vd.author.trim().into();
            meta.duration = vd.length_seconds.parse().unwrap_or(0.0);
            short_desc = vd.short_description;
        }
    });
    // 新版 Content ID 卡片
    for_each_json_obj(html, b"\"videoDescriptionMusicSectionRenderer\":", 256 * 1024, 1, |sec| {
        for_each_json_obj(sec, b"\"videoAttributeViewModel\":", 32 * 1024, 4, |obj| {
            if let Ok(vm) = serde_json::from_slice::<YtAttrVm>(obj) {
                let (s, a) = (vm.title.trim(), vm.subtitle.trim());
                if !s.is_empty() && !a.is_empty() {
                    meta.cards.push((s.into(), a.into(), vm.secondary_subtitle.map(|x| x.content.trim().into()).unwrap_or_default()));
                }
            }
        });
    });
    // 旧版 metadataRowRenderer 兜底
    if meta.cards.is_empty() {
        let (mut song, mut artist, mut album) = (String::new(), String::new(), String::new());
        for_each_json_obj(html, b"\"metadataRowRenderer\":", 16 * 1024, 12, |obj| {
            if let Ok(row) = serde_json::from_slice::<YtMetaRow>(obj) {
                let k = row.title.map(YtText::text).unwrap_or_default().trim().to_ascii_lowercase();
                let v = row.contents.into_iter().next().map(YtText::text).unwrap_or_default().trim().to_string();
                if !v.is_empty() {
                    match k.as_str() {
                        "song" if song.is_empty() => song = v,
                        "artist" if artist.is_empty() => artist = v,
                        "album" if album.is_empty() => album = v,
                        _ => {}
                    }
                }
            }
        });
        if !song.is_empty() && !artist.is_empty() {
            meta.cards.push((song, artist, album));
        }
    }
    for_each_json_obj(html, b"\"chapterRenderer\":", 8 * 1024, 100, |obj| {
        if let Ok(ch) = serde_json::from_slice::<YtChapter>(obj) {
            let t = ch.title.map(YtText::text).unwrap_or_default().trim().to_string();
            let s = ch.ms as f64 / 1000.0;
            if !t.is_empty() && meta.chapters.last().is_none_or(|p| s > p.0 + 1.0) {
                meta.chapters.push((s, t));
            }
        }
    });
    if meta.chapters.len() < 2 && !short_desc.is_empty() {
        meta.chapters = extract_desc_chapters(&short_desc);
    }
    meta.credits = extract_desc_credits(&short_desc);
    (!meta.title.is_empty() || !meta.cards.is_empty() || !meta.chapters.is_empty()).then_some(meta)
}

fn select_youtube_identity(meta: &YoutubeMeta, ctx: &BrowserTrackContext) -> Option<ResolvedBrowserTrack> {
    let total = if ctx.duration_secs > 10.0 { ctx.duration_secs } else { meta.duration };
    if total >= 420.0 && meta.chapters.len() >= 2 && ctx.position_secs.is_finite() {
        let pos = ctx.position_secs.max(0.0);
        let idx = meta.chapters.iter().rposition(|(s, _)| pos + 0.5 >= *s).unwrap_or(0);
        let (start, ref title) = meta.chapters[idx];
        let seg = (meta.chapters.get(idx + 1).map_or(total, |c| c.0) - start).max(0.0);
        let lower = to_simplified_chinese(title).trim().to_ascii_lowercase();
        let non_song = lower.is_empty() || matches!(lower.as_str(),
            "intro" | "outro" | "opening" | "ending" | "mc" | "talk" | "chat" | "start" | "end"
            | "片头" | "片尾" | "开场" | "结尾" | "闲聊" | "杂谈" | "预告" | "简介");
        if (45.0..=540.0).contains(&seg) && !non_song {
            return Some(ResolvedBrowserTrack {
                title: title.clone(), artist: String::new(), album: String::new(),
                duration_secs: seg, chapter_start_secs: (start > 1.0).then_some(start),
                treat_as_official: false, source_tag: "YouTube 章节曲目",
            });
        }
    }
    if meta.cards.len() == 1 {
        let (song, artist, album) = &meta.cards[0];
        return Some(ResolvedBrowserTrack {
            title: song.clone(), artist: artist.clone(), album: album.clone(),
            duration_secs: total, chapter_start_secs: None,
            treat_as_official: true, source_tag: "YouTube Content ID",
        });
    }
    resolve_desc_credits(&meta.credits, &meta.title, &meta.channel, total, ctx, "YouTube 说明栏标注")
}

#[derive(Deserialize)]
struct BiliResp { code: i32, data: Option<BiliData> }
#[derive(Deserialize)]
struct BiliData {
    #[serde(default)] title: String,
    #[serde(default)] desc: String,
    #[serde(default)] duration: f64,
    owner: Option<BiliOwner>,
    #[serde(default)] pages: Vec<BiliPage>,
}
#[derive(Deserialize)]
struct BiliOwner { #[serde(default)] name: String }
#[derive(Deserialize)]
struct BiliPage { #[serde(default)] page: usize, #[serde(default)] part: String, #[serde(default)] duration: f64 }

fn parse_bilibili_json(body: &[u8]) -> Option<BiliMeta> {
    let resp: BiliResp = serde_json::from_slice(body).ok()?;
    let d = (resp.code == 0).then_some(resp.data).flatten()?;
    Some(BiliMeta {
        title: d.title.trim().into(),
        owner: d.owner.map(|o| o.name.trim().into()).unwrap_or_default(),
        duration: d.duration,
        credits: extract_desc_credits(&d.desc),
        pages: d.pages.into_iter().take(200).map(|p| (p.page, p.part.trim().into(), p.duration)).collect(),
    })
}

fn select_bilibili_identity(meta: &BiliMeta, page: usize, ctx: &BrowserTrackContext) -> Option<ResolvedBrowserTrack> {
    if meta.pages.len() > 1 {
        let (_, part, pdur) = meta.pages.iter().find(|p| p.0 == page).or_else(|| meta.pages.first())?;
        let low = part.trim().to_ascii_lowercase();
        let num_only = low.strip_prefix('p').unwrap_or(&low);
        let meaningless = low.is_empty()
            || matches!(low.as_str(), "video" | "audio" | "未命名" | "无标题")
            || (!num_only.is_empty() && num_only.bytes().all(|b| b.is_ascii_digit()));
        if !meaningless {
            return Some(ResolvedBrowserTrack {
                title: part.clone(),
                artist: meta.credits.1.clone().unwrap_or_default(),
                album: String::new(),
                duration_secs: if *pdur > 10.0 { *pdur } else { ctx.duration_secs },
                chapter_start_secs: None,
                treat_as_official: false,
                source_tag: "B站多P分集标题",
            });
        }
    }
    let dur = if ctx.duration_secs > 10.0 { ctx.duration_secs } else { meta.duration };
    resolve_desc_credits(&meta.credits, &meta.title, &meta.owner, dur, ctx, "B站简介标注")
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
    let title = credits.0.clone().unwrap_or_else(|| if !page_title.is_empty() { page_title.into() } else { ctx.raw_title.clone() });
    let artist = credits.1.clone().unwrap_or_else(|| if !ctx.raw_artist.is_empty() { ctx.raw_artist.clone() } else { page_owner.into() });
    (title != ctx.raw_title || artist != ctx.raw_artist).then(|| ResolvedBrowserTrack {
        title, artist, album: ctx.raw_album.clone(), duration_secs: dur,
        chapter_start_secs: None, treat_as_official: false, source_tag: tag,
    })
}

// --- 第二层：免费 iTunes Search API + 反向验证 ---

#[derive(Deserialize)]
struct ItunesResp { #[serde(default)] results: Vec<ItunesItem> }
#[derive(Deserialize)]
struct ItunesItem {
    #[serde(rename = "trackName", default)] track_name: String,
    #[serde(rename = "artistName", default)] artist_name: String,
    #[serde(rename = "trackTimeMillis", default)] track_time_millis: u64,
}

fn pick_best_itunes(items: &[ItunesItem], ctx: &BrowserTrackContext) -> Option<(String, String, f64)> {
    let rt = normalize_token(&to_simplified_chinese(&ctx.raw_title));
    let ra = normalize_token(&to_simplified_chinese(&ctx.raw_artist));
    let raw_non_ascii = ctx.raw_title.chars().any(|c| !c.is_ascii());
    let mut best: Option<(i32, (String, String, f64))> = None;

    for (idx, it) in items.iter().enumerate() {
        let (title, artist) = (it.track_name.trim(), it.artist_name.trim());
        if title.is_empty() || artist.is_empty() {
            continue;
        }
        let dur = it.track_time_millis as f64 / 1000.0;
        let dur_diff = (ctx.duration_secs > 10.0 && dur > 10.0).then(|| (dur - ctx.duration_secs).abs());
        if matches!(dur_diff, Some(d) if d > 45.0) {
            continue;
        }
        let ct_simp = to_simplified_chinese(title);
        let ct = normalize_token(&ct_simp);
        let ct_strip = normalize_token(&strip_parens(&ct_simp));
        let ca = normalize_token(&to_simplified_chinese(artist));
        if ct.is_empty() {
            continue;
        }
        let title_hit = token_hits(&rt, &ct) || (!ct_strip.is_empty() && token_hits(&rt, &ct_strip));
        let artist_hit = !ca.is_empty() && (token_hits(&rt, &ca) || token_hits(&ra, &ca));
        let cross_ok = !title_hit && !raw_non_ascii && title.chars().any(|c| !c.is_ascii())
            && idx < 3 && (artist_hit || matches!(dur_diff, Some(d) if d <= 4.0));
        if !title_hit && !cross_ok {
            continue;
        }

        let mut score = if title_hit { if rt == ct { 75 } else { 60 } } else { 54 - idx as i32 * 4 };
        if artist_hit { score += 35; }
        if let Some(d) = dur_diff {
            score += if d <= 3.0 { 28 } else if d <= 8.0 { 18 } else if d <= 18.0 { 6 } else if d > 30.0 { -20 } else { 0 };
        }
        if idx == 0 { score += 5; }
        if score >= 75 && best.as_ref().is_none_or(|(b, _)| score > *b) {
            best = Some((score, (title.into(), artist.into(), dur)));
        }
    }
    best.map(|(_, v)| v)
}

fn build_itunes_term(raw_title: &str, raw_artist: &str) -> String {
    let ct = strip_noise_tags(raw_title);
    if ct.is_empty() {
        return String::new();
    }
    let ca = raw_artist.trim().trim_end_matches(" - Topic").trim_end_matches(" - 主题").trim();
    let ca_low = to_simplified_chinese(ca).to_ascii_lowercase();
    const GEN_CH: &[&str] = &["lyrics", "lyric", "music", "official", "channel", "studio", "tv", "fm", "vevo",
        "唱片", "音乐", "歌词", "电台", "搬运", "字幕", "翻唱", "频道", "小站"];
    let an = normalize_token(&ca_low);
    let tn = normalize_token(&to_simplified_chinese(&ct));
    let joined = if !an.is_empty() && !tn.contains(&an) && ca.chars().count() <= 24 && !GEN_CH.iter().any(|w| ca_low.contains(w)) {
        format!("{ct} {ca}")
    } else {
        ct
    };
    joined.chars().take(80).collect::<String>().trim().into()
}

fn pick_itunes_country(term: &str) -> &'static str {
    let (mut kana, mut hangul, mut cjk) = (false, false, false);
    for c in term.chars() {
        match c as u32 {
            0x3040..=0x30FF => kana = true,
            0xAC00..=0xD7AF => hangul = true,
            _ if is_cjk_ideograph(c) => cjk = true,
            _ => {}
        }
    }
    if kana { "JP" } else if hangul { "KR" } else if cjk { "TW" } else { "US" }
}

// --- 轻量解析辅助 ---

fn for_each_json_obj(bytes: &[u8], key: &[u8], max_len: usize, limit: usize, mut f: impl FnMut(&[u8])) {
    let (mut cur, mut count) = (0usize, 0usize);
    while count < limit && cur + key.len() < bytes.len() {
        let Some(rel) = bytes[cur..].windows(key.len()).position(|w| w == key) else { break };
        let mut s = cur + rel + key.len();
        while s < bytes.len() && bytes[s].is_ascii_whitespace() { s += 1; }
        if s >= bytes.len() || bytes[s] != b'{' {
            cur = s;
            continue;
        }
        let end_lim = (s + max_len).min(bytes.len());
        let (mut depth, mut in_str, mut esc, mut found) = (0usize, false, false, None);
        for (i, &b) in bytes[s..end_lim].iter().enumerate() {
            if in_str {
                if esc { esc = false; } else if b == b'\\' { esc = true; } else if b == b'"' { in_str = false; }
            } else if b == b'"' {
                in_str = true;
            } else if b == b'{' {
                depth += 1;
            } else if b == b'}' {
                depth = depth.saturating_sub(1);
                if depth == 0 { found = Some(&bytes[s..=s + i]); break; }
            }
        }
        if let Some(obj) = found {
            f(obj);
            count += 1;
            cur = s + obj.len();
        } else {
            cur = s + 1;
        }
    }
}

fn extract_desc_credits(desc: &str) -> (Option<String>, Option<String>) {
    const T_KEYS: &[&str] = &["歌名", "曲名", "原曲", "歌曲", "song", "track", "title"];
    const A_KEYS: &[&str] = &["原唱", "原曲演唱", "歌手", "演唱", "original artist", "original", "artist", "vocal"];
    let (mut title, mut artist) = (None, None);
    for line in desc.lines().take(40) {
        let t = line.trim();
        let Some(idx) = (t.len() <= 160).then(|| t.find([':', '：'])).flatten() else { continue };
        let k = to_simplified_chinese(t[..idx].trim().trim_matches(|c| matches!(c, '[' | ']' | '【' | '】' | '•' | '-' | '*' | '🎵')))
            .trim().to_ascii_lowercase();
        let v = t[idx + t[idx..].chars().next().map_or(1, char::len_utf8)..]
            .trim().trim_matches(|c| matches!(c, '"' | '\'' | '「' | '」' | '《' | '》'));
        let ok = (1..=72).contains(&v.chars().count()) && !v.contains('@') && !v.contains('。') && !v.to_ascii_lowercase().contains("http");
        if !ok { continue; }
        if title.is_none() && T_KEYS.contains(&k.as_str()) { title = Some(v.into()); }
        else if artist.is_none() && A_KEYS.contains(&k.as_str()) { artist = Some(v.into()); }
        if title.is_some() && artist.is_some() { break; }
    }
    (title, artist)
}

fn extract_desc_chapters(desc: &str) -> Vec<(f64, String)> {
    let mut out: Vec<(f64, String)> = Vec::new();
    for line in desc.lines().take(200) {
        if out.len() >= 100 { break; }
        let t = line.trim().trim_start_matches(['[', '(', '【', ' ']);
        let end = t.find(|c: char| !c.is_ascii_digit() && c != ':').unwrap_or(t.len());
        let mut p = t[..end].split(':');
        let (Some(a), Some(b)) = (p.next().and_then(|s| s.parse::<u64>().ok()), p.next().and_then(|s| s.parse::<u64>().ok())) else { continue };
        let secs = match (p.next(), p.next()) {
            (None, None) if b < 60 => a * 60 + b,
            (Some(c), None) if b < 60 => match c.parse::<u64>() { Ok(v) if v < 60 => a * 3600 + b * 60 + v, _ => continue },
            _ => continue,
        } as f64;
        let name = t[end..].trim_start_matches([']', ')', '】', '-', '–', '—', '|', ':', '：', '.', '·', ' ']).trim();
        if !name.is_empty() && name.chars().count() <= 100 && out.last().is_none_or(|prev| secs > prev.0 + 1.0) {
            out.push((secs, name.into()));
        }
    }
    out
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
    const INNER_NOISE: &[&str] = &["mv", "pv", "official", "music video", "lyric", "audio", "4k", "hd", "1080p",
        "60fps", "高音质", "无损", "歌词", "字幕", "完整版", "高清", "纯享", "现场", "官方"];
    const INLINE_NOISE: &[&str] = &["official music video", "official video", "official audio", "official mv",
        "lyrics video", "lyric video", "hdtv", "4k", "1080p", "60fps", "高音质", "无损音质", "动态歌词", "纯享版"];
    let chars: Vec<char> = raw.trim().chars().collect();
    let (mut out, mut i) = (String::with_capacity(raw.len()), 0usize);
    while i < chars.len() {
        let cl = match chars[i] { '(' => Some(')'), '（' => Some('）'), '[' => Some(']'), '【' => Some('】'), _ => None };
        if let Some(close) = cl {
            if let Some(rel) = chars[i + 1..].iter().position(|&c| c == close) {
                let inner: String = chars[i + 1..i + 1 + rel].iter().collect();
                let low = to_simplified_chinese(&inner).to_ascii_lowercase();
                if INNER_NOISE.iter().any(|n| low.contains(n)) {
                    out.push(' ');
                    i += rel + 2;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    for n in INLINE_NOISE {
        let low = out.to_ascii_lowercase();
        if let Some(pos) = low.find(n) {
            if out.is_char_boundary(pos) && out.is_char_boundary(pos + n.len()) {
                out.replace_range(pos..pos + n.len(), " ");
            }
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn token_hits(haystack: &str, needle: &str) -> bool {
    if haystack.is_empty() || needle.is_empty() { return false; }
    if haystack == needle { return true; }
    let min_c = if needle.chars().any(is_cjk_ideograph) { 2 } else { 3 };
    let (nc, hc) = (needle.chars().count(), haystack.chars().count());
    (nc >= min_c && haystack.contains(needle)) || (hc >= min_c && needle.contains(haystack) && hc * 100 >= nc * 50)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_ctx(title: &str, artist: &str, dur: f64, pos: f64) -> BrowserTrackContext {
        BrowserTrackContext {
            app_id: "chrome.exe".into(), raw_title: title.into(), raw_artist: artist.into(),
            raw_album: String::new(), duration_secs: dur, position_secs: pos,
        }
    }

    #[test]
    fn parses_youtube_and_bilibili_urls() {
        assert_eq!(parse_media_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42s"), Some(MediaUrl::Youtube { id: "dQw4w9WgXcQ".into(), yt_music: false }));
        assert_eq!(parse_media_url("music.youtube.com/watch?v=dQw4w9WgXcQ"), Some(MediaUrl::Youtube { id: "dQw4w9WgXcQ".into(), yt_music: true }));
        assert_eq!(parse_media_url("youtu.be/dQw4w9WgXcQ?si=abc"), Some(MediaUrl::Youtube { id: "dQw4w9WgXcQ".into(), yt_music: false }));
        assert_eq!(parse_media_url("https://www.bilibili.com/video/BV1xx411c7mD/?p=3"), Some(MediaUrl::Bilibili { bvid: "BV1xx411c7mD".into(), page: 3 }));
        assert_eq!(parse_media_url("not a url"), None);
    }

    #[test]
    fn parses_youtube_cards_and_chapters_with_shift() {
        let html_new = r#"{"videoDetails":{"title":"深夜听哭的一首歌","author":"小明搬运","lengthSeconds":"255","shortDescription":""},"videoDescriptionMusicSectionRenderer":{"carouselLockups":[{"videoAttributeViewModel":{"title":"晴天","subtitle":"周杰伦","secondarySubtitle":{"content":"叶惠美"}}}]}}"#.as_bytes();
        let r = select_youtube_identity(&parse_youtube_html(html_new).unwrap(), &mk_ctx("深夜听哭的一首歌", "小明搬运", 255.0, 10.0)).unwrap();
        assert_eq!((r.title.as_str(), r.artist.as_str(), r.album.as_str()), ("晴天", "周杰伦", "叶惠美"));

        let html_old = r#"{"videoDetails":{"title":"x","author":"c","lengthSeconds":"240","shortDescription":""},"metadataRowRenderer":{"title":{"simpleText":"Song"},"contents":[{"simpleText":"Lemon"}]},"metadataRowRenderer":{"title":{"simpleText":"Artist"},"contents":[{"runs":[{"text":"米津玄师"}]}]}}"#.as_bytes();
        let r2 = select_youtube_identity(&parse_youtube_html(html_old).unwrap(), &mk_ctx("x", "c", 240.0, 0.0)).unwrap();
        assert_eq!((r2.title.as_str(), r2.artist.as_str()), ("Lemon", "米津玄师"));

        let html_ch = r#"{"videoDetails":{"title":"日语神曲歌回","author":"歌势","lengthSeconds":"1200","shortDescription":"00:00 开场\n00:30 Lemon - 米津玄师\n04:45 群青 - YOASOBI\n08:55 片尾"}}"#.as_bytes();
        let r3 = select_youtube_identity(&parse_youtube_html(html_ch).unwrap(), &mk_ctx("日语神曲歌回", "歌势", 1200.0, 300.0)).unwrap();
        assert_eq!((r3.title.as_str(), r3.chapter_start_secs), ("群青 - YOASOBI", Some(285.0)));

        let mut lines = vec![LyricLine { time_secs: 12.5, text: "a".into(), translation: None, explicit_interlude_after: false, words: vec![] }];
        shift_lyric_lines(&mut lines, 285.0);
        assert!((lines[0].time_secs - 297.5).abs() < 1e-6);
    }

    #[test]
    fn parses_bilibili_multipart_and_itunes_reverse_matching() {
        let body = r#"{"code":0,"data":{"title":"华语合集","desc":"原唱：周杰伦","duration":600,"owner":{"name":"搬运"},"pages":[{"page":1,"part":"七里香","duration":299},{"page":2,"part":"稻香","duration":223}]}}"#.as_bytes();
        let rb = select_bilibili_identity(&parse_bilibili_json(body).unwrap(), 2, &mk_ctx("华语合集", "搬运", 223.0, 5.0)).unwrap();
        assert_eq!((rb.title.as_str(), rb.artist.as_str()), ("稻香", "周杰伦"));

        let items = vec![
            ItunesItem { track_name: "千本桜".into(), artist_name: "黒うさP".into(), track_time_millis: 243_000 },
            ItunesItem { track_name: "打上花火".into(), artist_name: "DAOKO × 米津玄師".into(), track_time_millis: 290_000 },
        ];
        let r1 = pick_best_itunes(&items, &mk_ctx("【初音ミク】千本桜 黒うさP [高音质]", "搬运站", 244.0, 0.0)).unwrap();
        assert_eq!((r1.0.as_str(), r1.1.as_str()), ("千本桜", "黒うさP"));
        let r2 = pick_best_itunes(&items, &mk_ctx("Uchiage Hanabi Lyrics", "Anime Lyrics Channel", 291.0, 0.0)).unwrap();
        assert_eq!(r2.0, "打上花火");
        assert!(pick_best_itunes(&items, &mk_ctx("Unrelated Video", "Random", 500.0, 0.0)).is_none());

        let fb_ctx = mk_ctx("晴天 周杰伦 现场版 [4K]", "某搬运小站", 269.0, 0.0);
        assert!(verify_reverse_match(&fb_ctx, "晴天", "周杰伦", Some(270.0)));
        assert!(!verify_reverse_match(&fb_ctx, "晴天", "陌生翻唱", Some(180.0)));
    }
}
