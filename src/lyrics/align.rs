use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::core::HSTRING;
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};

use crate::audio::VocalFrame;
use crate::lyrics::http::{http_get_with_limit, http_post, url_encode};
use crate::lyrics::lrc::{is_credit_line, unescape_lrc_entities, LyricLine};
use crate::lyrics::scoring::to_simplified_chinese;

const SPONSORBLOCK_TIMEOUT: Duration = Duration::from_millis(2500);
const SPONSORBLOCK_MAX_BYTES: usize = 64 * 1024;
const YOUTUBE_CC_TIMEOUT: Duration = Duration::from_millis(3500);
const YOUTUBE_CC_MAX_BYTES: usize = 512 * 1024;
const MAX_RANSAC_CANDIDATES: usize = 256;
const CC_MIN_JACCARD: f64 = 0.55;
const CC_INLIER_TOLERANCE_SECS: f64 = 1.2;
const CC_MIN_INLIERS: usize = 3;

const VAD_HZ: f64 = 10.0;
const VAD_MAX_CURVE_BINS: usize = 9000;
const VAD_MIN_OBS_FRAMES: usize = 140;
const VAD_FINAL_OBS_FRAMES: usize = 280;
const VAD_MIN_OVERLAP_BINS: usize = 100;
const VAD_ZSCORE_THRESHOLD: f32 = 2.6;
const VAD_FINAL_ZSCORE_THRESHOLD: f32 = 2.8;
const VAD_MID_ZSCORE_THRESHOLD: f32 = 3.0;
const VAD_MID_FINAL_ZSCORE_THRESHOLD: f32 = 3.2;
const VAD_MIN_CORRELATION: f32 = 0.35;
const VAD_MID_MIN_CORRELATION: f32 = 0.42;
const VAD_MIN_PEAK_MARGIN: f32 = 0.12;
const VAD_MID_MIN_PEAK_MARGIN: f32 = 0.16;
const VAD_PEAK_EXCLUSION_BINS: i32 = 30;
const VAD_CONSISTENCY_MAX_DIFF_SECS: f64 = 0.35;
const VAD_MIN_CONFIRM_ADVANCE_MS: u64 = 1500;
const VAD_MAX_EVAL_ATTEMPTS: u16 = 160;

pub const OFFSET_MEMORY_CAPACITY: usize = 256;
const OFFSET_STORE_MAX_BYTES: usize = 128 * 1024;
const OFFSET_CLAMP_SECS: f64 = 300.0;

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// 歌词偏移来源（按精度与用户意图分级）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OffsetSource {
    Manual,
    Bridge,
    SponsorBlock,
    CcRansac,
    Vad,
}

/// 自动对齐估算结果（约定：effective_secs = raw_pos_secs + offset_secs）
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlignEstimate {
    pub offset_secs: f64,
    pub confidence: f32,
    pub inliers: usize,
    pub source: OffsetSource,
}

/// Tier 2 声学对齐器增量评估结果
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AlignResult {
    Pending,
    /// 阶段一粗对齐（14~28s 窗口）：先平滑应用但不落盘，继续采集至 28s+ 精炼
    Tentative(f64),
    Locked(f64),
    GiveUp,
}

/// SponsorBlock 非音乐区间（单位：秒）
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkipSegment {
    pub start: f64,
    pub end: f64,
}

pub(crate) fn is_valid_youtube_video_id(id: &str) -> bool {
    id.len() == 11 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// 原子写盘（独立 PID+序号临时文件 + MoveFileExW 替换），供偏移记忆与扩展生成共享
pub(crate) fn write_file_atomic(target: &Path, data: &[u8]) -> io::Result<()> {
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let base = target.file_name().and_then(|n| n.to_str()).unwrap_or("wacisland.tmp");
    let tmp_path = target.with_file_name(format!("{base}.{}.{seq}.tmp", std::process::id()));
    let write_res = File::create(&tmp_path).and_then(|mut f| {
        f.write_all(data)?;
        f.sync_all()
    });
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    let src_w = HSTRING::from(tmp_path.as_os_str());
    let dst_w = HSTRING::from(target.as_os_str());
    let moved = unsafe {
        MoveFileExW(&src_w, &dst_w, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)
    };
    if let Err(e) = moved {
        let _ = fs::remove_file(&tmp_path);
        return Err(io::Error::other(e.to_string()));
    }
    Ok(())
}

// ========================= Tier 1a: SponsorBlock =========================

fn normalize_skip_segments(segments: &[SkipSegment]) -> Vec<SkipSegment> {
    let mut valid: Vec<SkipSegment> = segments
        .iter()
        .copied()
        .filter(|s| s.start.is_finite() && s.end.is_finite() && s.end > s.start && s.end > 0.0)
        .map(|s| SkipSegment { start: s.start.max(0.0), end: s.end })
        .collect();
    valid.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut merged: Vec<SkipSegment> = Vec::with_capacity(valid.len());
    for seg in valid {
        if let Some(last) = merged.last_mut().filter(|l| seg.start <= l.end) {
            last.end = last.end.max(seg.end);
        } else {
            merged.push(seg);
        }
    }
    merged
}

fn is_normalized_skip_segments(segments: &[SkipSegment]) -> bool {
    let mut prev_end = -1.0f64;
    for s in segments {
        if !s.start.is_finite() || !s.end.is_finite() || s.start < 0.0 || s.end <= s.start || s.start <= prev_end {
            return false;
        }
        prev_end = s.end;
    }
    true
}

#[derive(Deserialize)]
struct RawSkipItem {
    #[serde(default)]
    segment: Vec<f64>,
}

fn parse_sponsorblock_segments(bytes: &[u8]) -> Vec<SkipSegment> {
    let Ok(items) = serde_json::from_slice::<Vec<RawSkipItem>>(bytes) else {
        return Vec::new();
    };
    let out: Vec<SkipSegment> = items
        .into_iter()
        .take(64)
        .filter_map(|item| {
            let start = *item.segment.first()?;
            let end = *item.segment.get(1)?;
            Some(SkipSegment { start, end })
        })
        .collect();
    normalize_skip_segments(&out)
}

/// 查询 YouTube 视频的 SponsorBlock music_offtopic 区间（2.5s 短超时，失败静默回空）
pub fn fetch_sponsorblock_music_offtopic(video_id: &str, cancel: &AtomicBool) -> Vec<SkipSegment> {
    if !is_valid_youtube_video_id(video_id) || cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let path = format!("/api/skipSegments?videoID={}&category=music_offtopic", url_encode(video_id));
    let Some((200, body)) = http_get_with_limit(
        "sponsor.ajay.app",
        443,
        true,
        &path,
        "Accept: application/json\r\n",
        cancel,
        Instant::now() + SPONSORBLOCK_TIMEOUT,
        SPONSORBLOCK_MAX_BYTES,
    ) else {
        return Vec::new();
    };
    if body.is_empty() { Vec::new() } else { parse_sponsorblock_segments(&body) }
}

/// 扣除 raw_pos 之前的非音乐片段时长；落入非音乐区间内时冻结在区间起点对应的音乐时间（热路径零堆分配）
pub fn adjust_position_for_skips(raw_pos: f64, segments: &[SkipSegment]) -> f64 {
    if !raw_pos.is_finite() || raw_pos <= 0.0 {
        return 0.0;
    }
    if segments.is_empty() {
        return raw_pos;
    }
    let scan = |segs: &[SkipSegment]| -> f64 {
        let mut skipped = 0.0f64;
        for seg in segs {
            if raw_pos <= seg.start {
                break;
            }
            if raw_pos < seg.end {
                return (seg.start - skipped).max(0.0);
            }
            skipped += seg.end - seg.start;
        }
        (raw_pos - skipped).max(0.0)
    };
    if is_normalized_skip_segments(segments) {
        scan(segments)
    } else {
        scan(&normalize_skip_segments(segments))
    }
}

// ========================= Tier 1b: YouTube CC 字幕锚定 =========================

/// 歌词主要脚本语系（用于优先筛选匹配语言的 YouTube CC 字幕轨）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LyricScript {
    Chinese,
    Japanese,
    Korean,
    Latin,
}

pub fn detect_lyric_script(lines: &[LyricLine]) -> LyricScript {
    let (mut cjk, mut kana, mut hangul, mut latin) = (0usize, 0usize, 0usize, 0usize);
    for l in lines.iter().take(48) {
        if is_credit_line(&l.text) {
            continue;
        }
        for ch in l.text.chars() {
            match ch as u32 {
                0x3040..=0x30FF | 0x31F0..=0x31FF => kana += 1,
                0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F => hangul += 1,
                0x3400..=0x4DBF | 0x4E00..=0x9FFF => cjk += 1,
                0x41..=0x5A | 0x61..=0x7A => latin += 1,
                _ => {}
            }
        }
    }
    if kana >= 4 && kana * 4 >= cjk {
        LyricScript::Japanese
    } else if hangul >= 6 && hangul >= cjk {
        LyricScript::Korean
    } else if cjk >= 4 {
        LyricScript::Chinese
    } else if latin > 0 {
        LyricScript::Latin
    } else {
        LyricScript::Chinese
    }
}

fn is_allowed_youtube_host(host: &str) -> bool {
    let clean = host.strip_suffix(":443").unwrap_or(host);
    if clean.is_empty()
        || clean.contains(['@', ':', ' ', '\r', '\n', '\\'])
        || clean.contains("..")
    {
        return false;
    }
    let lower = clean.to_ascii_lowercase();
    lower == "youtube.com" || lower.ends_with(".youtube.com")
}

fn parse_https_host_path(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("https://")?;
    let (host, path_tail) = rest.split_once('/')?;
    if !is_allowed_youtube_host(host) {
        return None;
    }
    let host_clean = host.strip_suffix(":443").unwrap_or(host);
    Some((host_clean.to_ascii_lowercase(), format!("/{path_tail}")))
}

fn ensure_json3_fmt(path: &str) -> String {
    if path.contains("fmt=json3") {
        path.to_string()
    } else if path.contains('?') {
        format!("{path}&fmt=json3")
    } else {
        format!("{path}?fmt=json3")
    }
}

fn caption_track_priority(lang_code: Option<&str>, kind: Option<&str>, script: LyricScript) -> i32 {
    let mut score = if kind != Some("asr") { 10 } else { 0 };
    let lang = lang_code.unwrap_or("").to_ascii_lowercase();
    let lang_bonus = match script {
        LyricScript::Chinese => {
            if matches!(lang.as_str(), "zh-hans" | "zh-cn" | "zh-sg") {
                24
            } else if matches!(lang.as_str(), "zh" | "zh-hant" | "zh-tw" | "zh-hk") {
                22
            } else if lang.starts_with("zh") {
                18
            } else {
                0
            }
        }
        LyricScript::Japanese => {
            if lang == "ja" || lang.starts_with("ja-") { 24 } else { 0 }
        }
        LyricScript::Korean => {
            if lang == "ko" || lang.starts_with("ko-") { 24 } else { 0 }
        }
        LyricScript::Latin => {
            if lang == "en" || lang.starts_with("en-") { 20 } else { 0 }
        }
    };
    score += lang_bonus;
    score
}

#[derive(Deserialize)]
struct PlayerResponse {
    #[serde(default)]
    captions: Option<PlayerCaptions>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlayerCaptions {
    #[serde(default)]
    player_captions_tracklist_renderer: Option<CaptionTracklist>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CaptionTracklist {
    #[serde(default)]
    caption_tracks: Vec<CaptionTrack>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CaptionTrack {
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    language_code: Option<String>,
    #[serde(default)]
    kind: Option<String>,
}

fn extract_caption_base_url_from_player_json(bytes: &[u8], script: LyricScript) -> Option<String> {
    let parsed: PlayerResponse = serde_json::from_slice(bytes).ok()?;
    let tracks = parsed.captions?.player_captions_tracklist_renderer?.caption_tracks;
    tracks
        .into_iter()
        .filter_map(|tr| {
            let url = tr.base_url.filter(|u| parse_https_host_path(u).is_some())?;
            let score = caption_track_priority(tr.language_code.as_deref(), tr.kind.as_deref(), script);
            Some((score, url))
        })
        .max_by_key(|(score, _)| *score)
        .map(|(_, url)| url)
}

fn extract_xml_attr<'a>(tag: &'a str, attr: &str) -> Option<&'a str> {
    ['"', '\''].into_iter().find_map(|q| {
        let needle = format!("{attr}={q}");
        let rest = &tag[tag.find(&needle)? + needle.len()..];
        Some(&rest[..rest.find(q)?])
    })
}

fn extract_timedtext_list_path(video_id: &str, xml: &str, script: LyricScript) -> Option<String> {
    let mut rest = xml;
    let mut best: Option<(i32, String, String)> = None;
    while let Some(idx) = rest.find("<track ") {
        rest = &rest[idx + 7..];
        let end = rest.find('>')?;
        let tag = &rest[..end];
        rest = &rest[end + 1..];
        let Some(lang) = extract_xml_attr(tag, "lang_code") else { continue };
        let name = extract_xml_attr(tag, "name").unwrap_or("");
        let kind = extract_xml_attr(tag, "kind");
        let score = caption_track_priority(Some(lang), kind, script);
        if best.as_ref().is_none_or(|(bs, _, _)| score > *bs) {
            best = Some((score, lang.to_string(), name.to_string()));
        }
    }
    let (_, lang, name) = best?;
    let mut path = format!("/api/timedtext?v={}&lang={}&fmt=json3", url_encode(video_id), url_encode(&lang));
    if !name.is_empty() {
        path.push_str("&name=");
        path.push_str(&url_encode(&name));
    }
    Some(path)
}

fn clean_cc_text(raw: &str) -> String {
    let unescaped = unescape_lrc_entities(raw);
    unescaped
        .split(|c: char| matches!(c, '\r' | '\n' | '\t' | ' ' | '\u{3000}'))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Deserialize)]
struct Json3File {
    #[serde(default)]
    events: Vec<Json3Event>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Json3Event {
    #[serde(default)]
    t_start_ms: Option<f64>,
    #[serde(default)]
    segs: Option<Vec<Json3Seg>>,
}

#[derive(Deserialize)]
struct Json3Seg {
    #[serde(default)]
    utf8: Option<String>,
}

fn parse_youtube_cc_json3(bytes: &[u8]) -> Vec<(f64, String)> {
    let Ok(file) = serde_json::from_slice::<Json3File>(bytes) else {
        return Vec::new();
    };
    let mut cues = Vec::with_capacity(file.events.len().min(512));
    for ev in file.events {
        let Some(start_ms) = ev.t_start_ms.filter(|t| t.is_finite() && *t >= 0.0) else {
            continue;
        };
        let Some(segs) = ev.segs else {
            continue;
        };
        let mut joined = String::new();
        for seg in segs {
            if let Some(t) = seg.utf8 {
                joined.push_str(&t);
            }
        }
        let cleaned = clean_cc_text(&joined);
        if !cleaned.is_empty() {
            cues.push((start_ms / 1000.0, cleaned));
        }
    }
    cues
}

fn strip_simple_xml_tags(s: &str) -> String {
    if !s.contains('<') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn parse_youtube_cc_xml(xml: &str) -> Vec<(f64, String)> {
    let mut cues = Vec::new();
    for (open_tag, close_tag, attr, scale) in [("<text", "</text>", "start", 1.0), ("<p", "</p>", "t", 0.001)] {
        let mut rest = xml;
        while let Some(pos) = rest.find(open_tag) {
            rest = &rest[pos + open_tag.len()..];
            if !matches!(rest.as_bytes().first(), Some(b' ' | b'>')) {
                continue;
            }
            let Some(tag_end) = rest.find('>') else { break };
            let tag = &rest[..tag_end];
            rest = &rest[tag_end + 1..];
            if tag.ends_with('/') {
                continue;
            }
            let Some(close_pos) = rest.find(close_tag) else { break };
            let inner = &rest[..close_pos];
            rest = &rest[close_pos + close_tag.len()..];
            let Some(ts) = extract_xml_attr(tag, attr)
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|t| t.is_finite() && *t >= 0.0)
            else {
                continue;
            };
            let cleaned = clean_cc_text(&strip_simple_xml_tags(inner));
            if !cleaned.is_empty() {
                cues.push((ts * scale, cleaned));
            }
        }
        if !cues.is_empty() {
            break;
        }
    }
    cues
}

/// 抓取 YouTube 公开字幕轨与时间轴字幕条目（按歌词语系优选字幕、fields 裁剪响应且严格 <= 512 KB）
pub fn fetch_youtube_cc_cues(video_id: &str, script: LyricScript, cancel: &AtomicBool) -> Vec<(f64, String)> {
    if !is_valid_youtube_video_id(video_id) || cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let total_deadline = Instant::now() + YOUTUBE_CC_TIMEOUT;
    let player_body = format!(
        r#"{{"videoId":"{video_id}","context":{{"client":{{"clientName":"ANDROID","clientVersion":"19.09.37","hl":"en"}}}}}}"#
    );
    // 仅请求 captionTracks 必要字段，避免实网 youtubei/v1/player 响应逼近 512 KB 上限
    let mut target = http_post(
        "www.youtube.com",
        "/youtubei/v1/player?prettyPrint=false&fields=captions.playerCaptionsTracklistRenderer.captionTracks(baseUrl,languageCode,kind)",
        "Content-Type: application/json\r\nAccept: application/json\r\n",
        player_body.as_bytes(),
        cancel,
        (Instant::now() + Duration::from_millis(2000)).min(total_deadline),
    )
    .filter(|(st, _)| *st == 200)
    .and_then(|(_, body)| extract_caption_base_url_from_player_json(&body, script))
    .and_then(|url| parse_https_host_path(&url))
    .map(|(h, p)| (h, ensure_json3_fmt(&p)));

    if target.is_none() && !cancel.load(Ordering::Relaxed) && Instant::now() < total_deadline {
        let list_path = format!("/api/timedtext?type=list&v={}", url_encode(video_id));
        if let Some((200, body)) = http_get_with_limit(
            "www.youtube.com", 443, true, &list_path, "", cancel, total_deadline, 64 * 1024,
        ) {
            if let Some(p) = std::str::from_utf8(&body).ok().and_then(|xml| extract_timedtext_list_path(video_id, xml, script)) {
                target = Some(("www.youtube.com".to_string(), p));
            }
        }
    }

    let Some((host, path)) = target else { return Vec::new() };
    if cancel.load(Ordering::Relaxed) || Instant::now() >= total_deadline {
        return Vec::new();
    }
    let Some((200, raw_cc)) = http_get_with_limit(
        &host, 443, true, &path, "", cancel, total_deadline, YOUTUBE_CC_MAX_BYTES,
    ) else {
        return Vec::new();
    };
    if raw_cc.iter().copied().find(|b| !b.is_ascii_whitespace()) == Some(b'{') {
        parse_youtube_cc_json3(&raw_cc)
    } else {
        std::str::from_utf8(&raw_cc).map(parse_youtube_cc_xml).unwrap_or_default()
    }
}

fn normalize_align_bigrams(raw: &str) -> Vec<(char, char)> {
    // 接入仓库既有繁简归一化，避免繁体 YouTube CC 与简体 LRC 的 bigram 失配
    let simp = to_simplified_chinese(raw);
    let mut chars = Vec::with_capacity(simp.len());
    let (mut b_depth, mut p_depth) = (0u32, 0u32);
    for ch in simp.chars() {
        match ch {
            '[' | '【' => b_depth += 1,
            ']' | '】' => b_depth = b_depth.saturating_sub(1),
            '(' | '（' => p_depth += 1,
            ')' | '）' => p_depth = p_depth.saturating_sub(1),
            '♪' | '♫' | '♬' | '♩' => {}
            _ if b_depth > 0 || p_depth > 0 => {}
            _ if ch.is_ascii_alphanumeric() => chars.push(ch.to_ascii_lowercase()),
            _ if ch.is_alphabetic() || ch.is_numeric() => chars.extend(ch.to_lowercase()),
            _ => {}
        }
    }
    if chars.len() < 2 {
        return Vec::new();
    }
    let mut bg: Vec<(char, char)> = chars.windows(2).map(|w| (w[0], w[1])).collect();
    bg.sort_unstable();
    bg.dedup();
    bg
}

fn bigram_jaccard(a: &[(char, char)], b: &[(char, char)]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let (mut i, mut j, mut inter) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Equal => { inter += 1; i += 1; j += 1; }
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
        }
    }
    inter as f64 / (a.len() + b.len() - inter) as f64
}

fn weighted_median(pairs: &mut [(f64, f64)]) -> f64 {
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total_w: f64 = pairs.iter().map(|(_, w)| *w).sum();
    if total_w <= 0.0 {
        return pairs[pairs.len() / 2].0;
    }
    let mut acc = 0.0;
    for &(val, w) in pairs.iter() {
        acc += w;
        if acc >= total_w * 0.5 {
            return val;
        }
    }
    pairs.last().map_or(0.0, |p| p.0)
}

/// 文本归一化 + 字符 bigram Jaccard >= 0.55 + 1D RANSAC / 加权中位数投票锚定偏移
pub fn align_lyrics_with_cc_ransac(lines: &[LyricLine], cc: &[(f64, String)]) -> Option<AlignEstimate> {
    if lines.len() < CC_MIN_INLIERS || cc.len() < CC_MIN_INLIERS {
        return None;
    }
    let lyric_items: Vec<_> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.time_secs.is_finite() && !is_credit_line(&l.text))
        .filter_map(|(i, l)| {
            let bg = normalize_align_bigrams(&l.text);
            (bg.len() >= 2).then_some((i, l.time_secs, bg))
        })
        .collect();
    let cc_items: Vec<_> = cc
        .iter()
        .enumerate()
        .filter(|(_, (t, _))| t.is_finite() && *t >= 0.0)
        .filter_map(|(i, (t, s))| {
            let bg = normalize_align_bigrams(s);
            (bg.len() >= 2).then_some((i, *t, bg))
        })
        .collect();
    if lyric_items.len() < CC_MIN_INLIERS || cc_items.len() < CC_MIN_INLIERS {
        return None;
    }

    #[derive(Clone, Copy)]
    struct MatchPair { l_idx: usize, c_idx: usize, delta: f64, weight: f64 }

    let mut candidates = Vec::new();
    let is_better_pair = |a: MatchPair, b: MatchPair| -> bool {
        if (a.weight - b.weight).abs() > 1e-4 {
            a.weight > b.weight
        } else {
            // 重复副歌权重相同时，优先保留时间偏移更合理的候选
            a.delta.abs() < b.delta.abs()
        }
    };
    for &(l_idx, l_time, ref l_bg) in &lyric_items {
        let mut best_four: [Option<MatchPair>; 4] = [None, None, None, None];
        for &(c_idx, c_time, ref c_bg) in &cc_items {
            let sim = bigram_jaccard(l_bg, c_bg);
            let delta = l_time - c_time;
            if sim < CC_MIN_JACCARD || !delta.is_finite() || delta.abs() > OFFSET_CLAMP_SECS {
                continue;
            }
            let mp = MatchPair { l_idx, c_idx, delta, weight: sim };
            if let Some(pos) = best_four.iter().position(|slot| slot.is_none_or(|b| is_better_pair(mp, b))) {
                for j in (pos + 1..best_four.len()).rev() {
                    best_four[j] = best_four[j - 1];
                }
                best_four[pos] = Some(mp);
            }
        }
        candidates.extend(best_four.into_iter().flatten());
    }
    if candidates.len() < CC_MIN_INLIERS {
        return None;
    }
    if candidates.len() > MAX_RANSAC_CANDIDATES {
        candidates.sort_by(|a, b| b.weight.total_cmp(&a.weight));
        candidates.truncate(MAX_RANSAC_CANDIDATES);
    }

    let (mut best_inliers, mut best_score) = (Vec::<MatchPair>::new(), 0.0f64);
    let mut near = Vec::new();
    for hyp in &candidates {
        let d0 = hyp.delta;
        near.clear();
        near.extend(candidates.iter().copied().filter(|c| (c.delta - d0).abs() <= CC_INLIER_TOLERANCE_SECS));
        if near.len() < CC_MIN_INLIERS {
            continue;
        }
        // 按高权重优先、残差更小次之贪心取严格一对一内点，防止双侧索引冲突导致重复计票
        near.sort_by(|a, b| {
            b.weight
                .total_cmp(&a.weight)
                .then_with(|| (a.delta - d0).abs().total_cmp(&(b.delta - d0).abs()))
        });
        let mut inliers: Vec<MatchPair> = Vec::new();
        for &c in &near {
            if !inliers.iter().any(|p| p.l_idx == c.l_idx || p.c_idx == c.c_idx) {
                inliers.push(c);
            }
        }
        let score: f64 = inliers.iter().map(|p| p.weight).sum();
        if inliers.len() > best_inliers.len() || (inliers.len() == best_inliers.len() && score > best_score) {
            best_score = score;
            best_inliers = inliers;
        }
    }
    if best_inliers.len() < CC_MIN_INLIERS {
        return None;
    }

    let mut weighted: Vec<_> = best_inliers.iter().map(|p| (p.delta, p.weight)).collect();
    let offset_secs = weighted_median(&mut weighted);
    let mean_res = best_inliers.iter().map(|p| (p.delta - offset_secs).abs()).sum::<f64>() / best_inliers.len() as f64;
    if mean_res > 0.85 {
        return None;
    }
    let avg_jac = best_score / best_inliers.len() as f64;
    let count_f = (best_inliers.len() as f64 / 8.0).min(1.0);
    let tight = (1.0 - mean_res / CC_INLIER_TOLERANCE_SECS).clamp(0.0, 1.0);
    Some(AlignEstimate {
        offset_secs,
        confidence: (0.45 * avg_jac + 0.35 * count_f + 0.20 * tight).clamp(0.0, 1.0) as f32,
        inliers: best_inliers.len(),
        source: OffsetSource::CcRansac,
    })
}

// ========================= Tier 2: WASAPI VAD 先验约束互相关 =========================

/// 基于 10Hz 预期人声曲线与 WASAPI 实时人声特征的先验约束互相关对齐器（两阶段粗对齐→精炼锁定）
pub struct VadAligner {
    expected_curve: Vec<f32>,
    min_lag_bins: i32,
    max_lag_bins: i32,
    first_vocal_secs: f64,
    zero_prior_weight: f32,
    pending_candidate: Option<(f64, u64)>,
    tentative_offset: Option<f64>,
    locked_offset: Option<f64>,
    last_z_score: f32,
    eval_attempts: u16,
}

impl VadAligner {
    pub fn new(lines: &[LyricLine], browser_duration_secs: Option<f64>, cand_duration_secs: Option<f64>) -> Self {
        let (expected_curve, first_vocal_secs) = build_expected_vocal_curve(lines, cand_duration_secs);
        let (min_off, max_off) = compute_vad_search_window(browser_duration_secs, cand_duration_secs);
        // 曲长差较小时（常见于仅片尾多几秒），给予温和零偏先验防低信噪比误拖偏
        let zero_prior_weight = match (browser_duration_secs, cand_duration_secs) {
            (Some(b), Some(c)) if b.is_finite() && c.is_finite() && (b - c).abs() <= 8.0 => 0.05,
            _ => 0.02,
        };
        Self {
            expected_curve,
            min_lag_bins: (min_off * VAD_HZ).floor() as i32,
            max_lag_bins: (max_off * VAD_HZ).ceil() as i32,
            first_vocal_secs,
            zero_prior_weight,
            pending_candidate: None,
            tentative_offset: None,
            locked_offset: None,
            last_z_score: 0.0,
            eval_attempts: 0,
        }
    }

    pub fn search_window_secs(&self) -> (f64, f64) {
        (self.min_lag_bins as f64 / VAD_HZ, self.max_lag_bins as f64 / VAD_HZ)
    }

    pub fn last_z_score(&self) -> f32 {
        self.last_z_score
    }

    /// 发生手动拉进度条时清空未锁定候选与暂定偏移，防止将拖动前的旧音频错配至新位置
    pub fn on_seek(&mut self) {
        self.pending_candidate = None;
        self.tentative_offset = None;
    }

    /// 暂停或缓冲中断时清空待确认候选，防止跨越中断静音完成错误二次确认
    pub fn on_interrupt(&mut self) {
        self.pending_candidate = None;
    }

    /// 喂入当前播放时间与 10Hz VocalFrame 切片（默认 1.0x 倍速）
    #[cfg(test)]
    pub fn update(&mut self, media_pos_secs: f64, frames: &[VocalFrame]) -> AlignResult {
        self.update_with_rate(media_pos_secs, 1.0, frames)
    }

    /// 喂入当前播放时间、播放倍速与 10Hz VocalFrame 切片：14s+ 先粗对齐，28s+ 精炼锁定并防中段周期假峰误锁
    pub fn update_with_rate(&mut self, media_pos_secs: f64, playback_rate: f64, frames: &[VocalFrame]) -> AlignResult {
        if let Some(locked) = self.locked_offset {
            return AlignResult::Locked(locked);
        }
        if !media_pos_secs.is_finite()
            || media_pos_secs < 0.0
            || self.expected_curve.len() < VAD_MIN_OVERLAP_BINS
            || frames.len() < VAD_MIN_OBS_FRAMES
        {
            return AlignResult::Pending;
        }

        // 若发生 seek 或断层 > 1.5s，仅截取最近连续段
        let mut start_idx = frames.len() - 1;
        while start_idx > 0 {
            let (prev, cur) = (frames[start_idx - 1].timestamp_ms, frames[start_idx].timestamp_ms);
            if cur < prev || cur.saturating_sub(prev) > 1500 {
                break;
            }
            start_idx -= 1;
        }
        let contiguous = &frames[start_idx..];
        if contiguous.len() < VAD_MIN_OBS_FRAMES {
            return AlignResult::Pending;
        }
        let latest_ts = contiguous[contiguous.len() - 1].timestamp_ms;
        if self.pending_candidate.is_some_and(|(_, prev_ts)| latest_ts < prev_ts.saturating_add(VAD_MIN_CONFIRM_ADVANCE_MS)) {
            return AlignResult::Pending;
        }

        let (obs_points, music_onset, covers_track_start) =
            build_observed_vocal_series(media_pos_secs, playback_rate, contiguous);
        if obs_points.len() < VAD_MIN_OBS_FRAMES || !has_sufficient_vocal_contrast(&obs_points) {
            return AlignResult::Pending;
        }
        self.eval_attempts = self.eval_attempts.saturating_add(1);
        if self.eval_attempts > VAD_MAX_EVAL_ATTEMPTS {
            self.pending_candidate = None;
            self.tentative_offset = None;
            return AlignResult::GiveUp;
        }

        let ready_for_final = obs_points.len() >= VAD_FINAL_OBS_FRAMES;
        // 拖动进度条至歌曲中段后缺少前奏阶跃先验，提高乐句数与峰谷门槛防止周期副歌误锁
        let min_phrases = match (covers_track_start, ready_for_final) {
            (true, false) => 1,
            (true, true) | (false, false) => 2,
            (false, true) => 3,
        };
        let mut lag_scores = Vec::with_capacity((self.max_lag_bins - self.min_lag_bins + 1).max(0) as usize);
        for lag in self.min_lag_bins..=self.max_lag_bins {
            let Some(corr) = eval_lag_ncc(&self.expected_curve, &obs_points, lag, VAD_MIN_OVERLAP_BINS, min_phrases) else {
                continue;
            };
            let lag_secs = lag as f64 / VAD_HZ;
            let onset_prior = match music_onset {
                Some(onset) if self.first_vocal_secs > 1.0 => {
                    let err = lag_secs + onset;
                    0.08 * (-0.5 * (err / 2.2).powi(2)).exp() as f32
                }
                _ => 0.0,
            };
            let zero_prior = self.zero_prior_weight * (-0.5 * (lag_secs / 1.5).powi(2)).exp() as f32;
            lag_scores.push((lag, corr + onset_prior + zero_prior, corr));
        }
        if lag_scores.len() < 12 {
            self.pending_candidate = None;
            return AlignResult::Pending;
        }

        let best_pos = lag_scores
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
            .unwrap();
        let (best_lag, best_total, best_corr) = lag_scores[best_pos];

        // 排除主峰 ±3.0s 计算背景均值、标准差与最高次峰（防宽主峰肩部拉高背景并拦截周期性假峰）
        let mut second_peak = f32::NEG_INFINITY;
        let bg_stats = |exclude_peak: bool, second_out: &mut f32| -> Option<(f64, f64)> {
            let (mut sum, mut sq, mut n) = (0.0f64, 0.0f64, 0usize);
            for &(lag, score, _) in &lag_scores {
                if exclude_peak && (lag - best_lag).abs() <= VAD_PEAK_EXCLUSION_BINS {
                    continue;
                }
                if exclude_peak && score > *second_out {
                    *second_out = score;
                }
                let s = score as f64;
                sum += s;
                sq += s * s;
                n += 1;
            }
            (n >= 8).then(|| {
                let m = sum / n as f64;
                (m, (sq / n as f64 - m * m).max(0.0).sqrt().max(0.02))
            })
        };
        let (mean, std_dev) = bg_stats(true, &mut second_peak)
            .or_else(|| bg_stats(false, &mut second_peak))
            .unwrap_or((0.0, 0.02));
        let z_score = ((best_total as f64 - mean) / std_dev) as f32;
        let peak_margin = if second_peak.is_finite() { best_total - second_peak } else { best_total };
        self.last_z_score = z_score;

        let (req_z, req_corr, req_margin) = match (covers_track_start, ready_for_final) {
            (true, false) => (VAD_ZSCORE_THRESHOLD, VAD_MIN_CORRELATION, VAD_MIN_PEAK_MARGIN),
            (true, true) => (VAD_FINAL_ZSCORE_THRESHOLD, VAD_MIN_CORRELATION, VAD_MIN_PEAK_MARGIN),
            (false, false) => (VAD_MID_ZSCORE_THRESHOLD, VAD_MID_MIN_CORRELATION, VAD_MID_MIN_PEAK_MARGIN),
            (false, true) => (VAD_MID_FINAL_ZSCORE_THRESHOLD, VAD_MID_MIN_CORRELATION, VAD_MID_MIN_PEAK_MARGIN),
        };
        if z_score < req_z || best_corr < req_corr || peak_margin < req_margin {
            self.pending_candidate = None;
            return AlignResult::Pending;
        }

        // 三点抛物线插值精化亚帧偏移
        let mut refined = best_lag as f64;
        if best_pos > 0 && best_pos + 1 < lag_scores.len() {
            let ((lp, yp, _), (ln, yn, _)) = (lag_scores[best_pos - 1], lag_scores[best_pos + 1]);
            let denom = (yp - 2.0 * best_total + yn) as f64;
            if lp == best_lag - 1 && ln == best_lag + 1 && denom.abs() > 1e-6 {
                refined += (0.5 * (yp - yn) as f64 / denom).clamp(-0.5, 0.5);
            }
        }
        let est_offset = refined / VAD_HZ;

        match self.pending_candidate {
            Some((prev, _)) if (est_offset - prev).abs() <= VAD_CONSISTENCY_MAX_DIFF_SECS => {
                let avg = 0.5 * (prev + est_offset);
                if ready_for_final {
                    self.locked_offset = Some(avg);
                    self.pending_candidate = None;
                    AlignResult::Locked(avg)
                } else {
                    self.pending_candidate = Some((avg, latest_ts));
                    let changed = self.tentative_offset.is_none_or(|old| (avg - old).abs() >= 0.4);
                    self.tentative_offset = Some(avg);
                    if changed { AlignResult::Tentative(avg) } else { AlignResult::Pending }
                }
            }
            _ => {
                self.pending_candidate = Some((est_offset, latest_ts));
                AlignResult::Pending
            }
        }
    }
}

fn has_sufficient_vocal_contrast(obs: &[(i32, f32)]) -> bool {
    let (mut high, mut low) = (0usize, 0usize);
    for &(_, v) in obs {
        if v >= 0.55 {
            high += 1;
        } else if v <= 0.25 {
            low += 1;
        }
    }
    let n = obs.len();
    high * 100 >= n * 15 && low * 100 >= n * 15
}

fn compute_vad_search_window(browser_dur: Option<f64>, cand_dur: Option<f64>) -> (f64, f64) {
    let (Some(d_b), Some(d_c)) = (browser_dur, cand_dur) else {
        return (-15.0, 15.0);
    };
    if !d_b.is_finite() || !d_c.is_finite() || d_b <= 10.0 || d_c <= 10.0 {
        return (-15.0, 15.0);
    }
    let delta_d = d_b - d_c;
    if delta_d > 3.0 {
        ((-delta_d - 4.0).max(-60.0), 4.0)
    } else if delta_d < -3.0 {
        (-4.0, (-delta_d + 4.0).min(60.0))
    } else {
        (-15.0, 15.0)
    }
}

/// 按中/日/韩字数与拉丁词数估算单句演唱时长，用于普通 LRC 保留句间真实换气空拍
fn estimate_line_sing_secs(text: &str) -> f64 {
    let (mut cjk_chars, mut latin_words, mut in_latin) = (0usize, 0usize, false);
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '\'' {
            if !in_latin {
                latin_words += 1;
                in_latin = true;
            }
        } else {
            in_latin = false;
            if ch.is_alphabetic() {
                cjk_chars += 1;
            }
        }
    }
    (cjk_chars as f64 * 0.34 + latin_words as f64 * 0.38 + 0.45).clamp(1.5, 6.0)
}

fn build_expected_vocal_curve(lines: &[LyricLine], cand_duration_secs: Option<f64>) -> (Vec<f32>, f64) {
    let valid: Vec<&LyricLine> = lines
        .iter()
        .filter(|l| l.time_secs.is_finite() && l.time_secs >= 0.0 && !is_credit_line(&l.text))
        .collect();
    if valid.is_empty() {
        return (Vec::new(), 0.0);
    }
    let (first_vocal, last_line) = (valid[0].time_secs, valid[valid.len() - 1].time_secs);
    let total_secs = cand_duration_secs.filter(|d| d.is_finite() && *d > last_line).unwrap_or(last_line + 8.0);
    let total_bins = ((total_secs * VAD_HZ).ceil() as usize).clamp(1, VAD_MAX_CURVE_BINS);
    let mut curve = vec![0.0f32; total_bins];

    for (idx, line) in valid.iter().enumerate() {
        let start = line.time_secs;
        let est = estimate_line_sing_secs(&line.text);
        let end = if let Some(last_w) = line.words.last() {
            last_w.end_secs.max(start + 0.5)
        } else if let Some(next) = valid.get(idx + 1) {
            let gap = next.time_secs - start;
            if line.explicit_interlude_after || gap >= 6.5 {
                (start + est).min(next.time_secs - 0.5).max(start + 0.6)
            } else if gap > est + 0.8 {
                // 句距明显大于字数估时时保留真实句间换气空拍，避免中段预期曲线被抹平为全 1.0
                (start + est).min(next.time_secs - 0.45).max(start + 0.8)
            } else {
                (next.time_secs - 0.15).max(start + 0.5)
            }
        } else {
            start + est
        };
        let b0 = ((start * VAD_HZ).round() as usize).min(total_bins.saturating_sub(1));
        let b1 = ((end * VAD_HZ).round() as usize).clamp(b0 + 1, total_bins);
        // 采用贴近真实元音包络的平滑梯形，避免句首 0.0s 尖刺造成系统性偏负滞后
        let after_pause = b0 < 8 || curve[b0.saturating_sub(8)..b0].iter().all(|&v| v < 0.1);
        let len = b1 - b0;
        for (off, slot) in curve[b0..b1].iter_mut().enumerate() {
            let v = if off == 0 && len >= 4 {
                0.55
            } else if after_pause && (1..=4).contains(&off) {
                1.15
            } else if off + 1 == len && len >= 5 {
                0.70
            } else {
                1.0
            };
            *slot = slot.max(v);
        }
    }
    (curve, first_vocal)
}

fn build_observed_vocal_series(
    media_pos_secs: f64,
    playback_rate: f64,
    frames: &[VocalFrame],
) -> (Vec<(i32, f32)>, Option<f64>, bool) {
    let rate = if playback_rate.is_finite() && playback_rate > 0.0 {
        playback_rate.clamp(0.25, 4.0)
    } else {
        1.0
    };
    let latest_ts = frames[frames.len() - 1].timestamp_ms;
    let mut rms_sorted: Vec<f32> = frames
        .iter()
        .map(|f| if f.rms.is_finite() { f.rms.max(0.0) } else { 0.0 })
        .collect();
    if rms_sorted.iter().copied().fold(0.0f32, f32::max) < 0.002 {
        return (Vec::new(), None, false);
    }
    rms_sorted.sort_by(|a, b| a.total_cmp(b));
    let rms_low = rms_sorted[rms_sorted.len() * 15 / 100];
    let rms_span = (rms_sorted[rms_sorted.len() * 85 / 100] - rms_low).max(0.005);

    let mut raw_scores = Vec::with_capacity(frames.len());
    let first_t_media = media_pos_secs - (latest_ts.saturating_sub(frames[0].timestamp_ms) as f64 / 1000.0) * rate;
    let covers_track_start = first_t_media <= 2.0;
    let (mut max_score, mut quiet_prefix, mut music_onset) = (0.0f32, 0usize, None);
    for f in frames {
        let t_media = media_pos_secs - (latest_ts.saturating_sub(f.timestamp_ms) as f64 / 1000.0) * rate;
        if t_media < 0.0 {
            continue;
        }
        let rms = if f.rms.is_finite() { f.rms.max(0.0) } else { 0.0 };
        if covers_track_start && music_onset.is_none() {
            if rms < (rms_low + rms_span * 0.15).max(0.005) {
                quiet_prefix += 1;
            } else if quiet_prefix >= 25 {
                music_onset = Some(t_media);
            } else {
                quiet_prefix = 0;
            }
        }
        let score = if rms < 0.002 {
            0.0
        } else {
            let rms_n = ((rms - rms_low) / rms_span).clamp(0.0, 1.0);
            let vr = ((f.vocal_ratio - 0.15) / 0.55).clamp(0.0, 1.0);
            let ms = ((f.mid_side_ratio - 0.35) / 0.55).clamp(0.0, 1.0);
            let tonality = (1.0 - f.flatness.clamp(0.0, 1.0)).clamp(0.0, 1.0);
            rms_n * (0.45 * vr + 0.30 * ms + 0.25 * tonality)
        };
        max_score = max_score.max(score);
        raw_scores.push(((t_media * VAD_HZ).round() as i32, score));
    }
    if max_score <= 1e-4 {
        return (Vec::new(), music_onset, covers_track_start);
    }

    let inv_max = 1.0 / max_score;
    // 3 点对称平滑抑制瞬态鼓点尖峰，保持零相位偏移
    let norm: Vec<(i32, f32)> = raw_scores
        .into_iter()
        .map(|(bin, s)| (bin, (s * inv_max).clamp(0.0, 1.0)))
        .collect();
    let series = (0..norm.len())
        .map(|i| {
            let prev = norm[i.saturating_sub(1)].1;
            let cur = norm[i].1;
            let next = norm[(i + 1).min(norm.len() - 1)].1;
            (norm[i].0, 0.25 * prev + 0.50 * cur + 0.25 * next)
        })
        .collect();
    (series, music_onset, covers_track_start)
}

fn eval_lag_ncc(
    expected: &[f32],
    obs: &[(i32, f32)],
    lag_bins: i32,
    min_overlap: usize,
    min_phrases: usize,
) -> Option<f32> {
    let exp_len = expected.len() as i32;
    let (mut n, mut in_song_n, mut active_n, mut sx, mut sy, mut sxx, mut syy, mut sxy) =
        (0usize, 0usize, 0usize, 0.0, 0.0, 0.0, 0.0, 0.0);
    let (mut phrases, mut in_phrase) = (0usize, false);
    for &(t_bin, y_val) in obs {
        let e_bin = t_bin + lag_bins;
        if e_bin >= exp_len {
            continue;
        }
        // e_bin < 0 对应歌曲开始前（预期无人声 0.0），纳入统计防止负偏移丢弃前置人声制造假高峰
        let x_f32 = if e_bin < 0 {
            0.0
        } else {
            in_song_n += 1;
            expected[e_bin as usize]
        };
        let active = x_f32 >= 0.45;
        if active {
            active_n += 1;
            if !in_phrase {
                phrases += 1;
            }
        }
        in_phrase = active;
        let (x, y) = (x_f32 as f64, y_val as f64);
        sx += x;
        sy += y;
        sxx += x * x;
        syy += y * y;
        sxy += x * y;
        n += 1;
    }
    // 要求落入曲内的有效重叠 >= min_overlap，且兼有人声与停顿，杜绝纯前奏或单句误锁
    if in_song_n < min_overlap
        || phrases < min_phrases
        || active_n * 100 < n * 15
        || (n - active_n) * 100 < n * 15
    {
        return None;
    }
    let nf = n as f64;
    let vx = sxx - sx * sx / nf;
    let vy = syy - sy * sy / nf;
    if vx <= 1e-6 || vy <= 1e-6 {
        return None;
    }
    Some(((sxy - sx * sy / nf) / (vx * vy).sqrt()).clamp(-1.0, 1.0) as f32)
}

// ========================= Tier 3: Per-Track Offset 记忆 LRU =========================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OffsetRecord {
    pub key: String,
    pub offset_secs: f64,
    pub source: OffsetSource,
    pub updated_at_unix: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedOffsetFile {
    #[serde(default)]
    entries: Vec<OffsetRecord>,
}

/// 最多 256 笔的 Per-Track 歌词偏移 LRU 持久化存储（尾部为最新使用项）
#[derive(Debug, Clone, Default)]
pub struct OffsetMemoryStore {
    entries: Vec<OffsetRecord>,
}

pub fn make_video_offset_key(video_id: &str) -> String {
    format!("vid:{}", video_id.trim())
}

pub fn make_track_offset_key(track_key: &str, duration_secs: f64) -> String {
    let bucket = if duration_secs.is_finite() && duration_secs > 0.0 {
        (duration_secs / 2.0).round() as u32
    } else {
        0
    };
    format!("trk:{}:{bucket}", track_key.trim())
}

pub fn default_offset_store_path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Wacisland").join("lyric_offsets.json"))
}

impl OffsetMemoryStore {
    pub fn new() -> Self {
        Self { entries: Vec::new() }
    }

    pub fn load_default() -> Self {
        default_offset_store_path().map_or_else(Self::new, |p| Self::load_from_path(&p))
    }

    pub fn load_from_path(path: &Path) -> Self {
        let Ok(meta) = fs::metadata(path) else { return Self::new() };
        if meta.len() == 0 || meta.len() as usize > OFFSET_STORE_MAX_BYTES {
            return Self::new();
        }
        let Ok(bytes) = fs::read(path) else { return Self::new() };
        if bytes.len() > OFFSET_STORE_MAX_BYTES {
            return Self::new();
        }
        let Ok(parsed) = serde_json::from_slice::<PersistedOffsetFile>(&bytes) else {
            return Self::new();
        };
        let mut store = Self::new();
        for mut rec in parsed.entries {
            let trimmed = rec.key.trim();
            if trimmed.is_empty() || trimmed.len() > 256 || !rec.offset_secs.is_finite() || rec.offset_secs.abs() > OFFSET_CLAMP_SECS {
                continue;
            }
            rec.key = trimmed.to_string();
            if let Some(pos) = store.entries.iter().position(|e| e.key == rec.key) {
                store.entries.remove(pos);
            }
            store.entries.push(rec);
        }
        if store.entries.len() > OFFSET_MEMORY_CAPACITY {
            store.entries.drain(0..(store.entries.len() - OFFSET_MEMORY_CAPACITY));
        }
        store
    }

    pub fn save_default(&self) -> bool {
        default_offset_store_path().is_some_and(|p| self.save_to_path(&p))
    }

    pub fn save_to_path(&self, path: &Path) -> bool {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            if fs::create_dir_all(parent).is_err() {
                return false;
            }
        }
        // 确保落盘大小严格 <= 128 KB，超限时裁剪最旧记录
        let mut start = 0usize;
        let payload = loop {
            let Ok(bytes) = serde_json::to_vec(&PersistedOffsetFile { entries: self.entries[start..].to_vec() }) else {
                return false;
            };
            if bytes.len() <= OFFSET_STORE_MAX_BYTES || start >= self.entries.len() {
                break bytes;
            }
            start = (start + 16).min(self.entries.len());
        };
        write_file_atomic(path, &payload).is_ok()
    }

    pub fn get(&mut self, key: &str) -> Option<OffsetRecord> {
        let pos = self.entries.iter().position(|e| e.key == key)?;
        let rec = self.entries.remove(pos);
        self.entries.push(rec.clone());
        Some(rec)
    }

    pub fn put(&mut self, key: &str, offset_secs: f64, source: OffsetSource) {
        let trimmed = key.trim();
        if trimmed.is_empty() || trimmed.len() > 256 || !offset_secs.is_finite() {
            return;
        }
        if let Some(pos) = self.entries.iter().position(|e| e.key == trimmed) {
            self.entries.remove(pos);
        }
        if self.entries.len() >= OFFSET_MEMORY_CAPACITY {
            self.entries.remove(0);
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        self.entries.push(OffsetRecord {
            key: trimmed.to_string(),
            offset_secs: offset_secs.clamp(-OFFSET_CLAMP_SECS, OFFSET_CLAMP_SECS),
            source,
            updated_at_unix: now,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::lrc::parse_lrc;

    #[test]
    fn sponsorblock_parses_merges_and_adjusts_positions() {
        let json = br#"[
            {"segment": [50.0, 65.0], "category": "music_offtopic"},
            {"segment": [0.0, 12.0], "category": "music_offtopic"},
            {"segment": [10.0, 15.0], "category": "music_offtopic"}
        ]"#;
        let segs = parse_sponsorblock_segments(json);
        assert_eq!(segs, vec![SkipSegment { start: 0.0, end: 15.0 }, SkipSegment { start: 50.0, end: 65.0 }]);
        assert!(is_normalized_skip_segments(&segs));
        assert!((adjust_position_for_skips(6.0, &segs) - 0.0).abs() < 1e-6);
        assert!((adjust_position_for_skips(30.0, &segs) - 15.0).abs() < 1e-6);
        assert!((adjust_position_for_skips(58.0, &segs) - 35.0).abs() < 1e-6);
        assert!((adjust_position_for_skips(75.0, &segs) - 45.0).abs() < 1e-6);
        // 未规范化重叠输入同样正确回退归一化
        let raw = [SkipSegment { start: 10.0, end: 15.0 }, SkipSegment { start: 0.0, end: 12.0 }];
        assert!((adjust_position_for_skips(30.0, &raw) - 15.0).abs() < 1e-6);
        assert_eq!(adjust_position_for_skips(f64::NAN, &segs), 0.0);
    }

    #[test]
    fn youtube_cc_parsers_and_ransac_alignment_handle_outliers() {
        let json3 = r#"{
            "events": [
                {"tStartMs": 1000, "segs": [{"utf8": "[Music]"}]},
                {"tStartMs": 22500, "segs": [{"utf8": "故事的小黄花"}]},
                {"tStartMs": 26500, "segs": [{"utf8": "从出生那年就飘着"}]},
                {"tStartMs": 31000, "segs": [{"utf8": "童年的荡秋千"}]},
                {"tStartMs": 35200, "segs": [{"utf8": "随记忆一直晃到现在"}]},
                {"tStartMs": 99000, "segs": [{"utf8": "故事的小黄花"}]}
            ]
        }"#.as_bytes();
        let cues = parse_youtube_cc_json3(json3);
        assert_eq!(cues.len(), 6);
        assert!((cues[1].0 - 22.5).abs() < 1e-6);

        let xml_cues = parse_youtube_cc_xml(r#"<transcript><text start="12.5" dur="3.0">Hello &amp; world</text></transcript>"#);
        assert_eq!(xml_cues.len(), 1);
        assert_eq!(xml_cues[0].1, "Hello & world");

        let lines = parse_lrc(
            "[00:00.00]作词：方文山\n[00:10.00]故事的小黄花\n[00:14.00]从出生那年就飘着！\n[00:18.50]童年的荡秋千\n[00:22.70]随记忆一直晃到现在\n",
        );
        let est = align_lyrics_with_cc_ransac(&lines, &cues).expect("should converge via RANSAC");
        assert_eq!(est.source, OffsetSource::CcRansac);
        assert_eq!(est.inliers, 4);
        assert!((est.offset_secs - (-12.5)).abs() < 0.1, "got {}", est.offset_secs);
        assert!(est.confidence > 0.65);
        assert!(align_lyrics_with_cc_ransac(&lines, &cues[..3]).is_none());

        // 仅两条不同字幕重复交叉匹配时，严格一对一约束下内点数最多为 2，绝不可误凑 3 个内点锁定
        let dup_lines = parse_lrc("[00:10.00]故事的小黄花飘\n[00:10.30]故事的小黄花飘着\n[00:10.60]故事的小黄花\n");
        let dup_cues = vec![
            (20.0, "故事的小黄花飘".into()),
            (20.3, "故事的小黄花飘着".into()),
            (50.0, "完全不相关的另一句话".into()),
        ];
        assert!(align_lyrics_with_cc_ransac(&dup_lines, &dup_cues).is_none());

        // 繁体 CC 字幕对齐简体 LRC 应经繁简归一化顺利收敛
        let trad_cc = vec![
            (22.5, "故事的小黃花".into()),
            (26.5, "從出生那年就飄著".into()),
            (31.0, "童年的蕩秋千".into()),
            (35.2, "隨記憶一直晃到現在".into()),
        ];
        let trad_est = align_lyrics_with_cc_ransac(&lines, &trad_cc).expect("trad CC should align with simp LRC");
        assert!((trad_est.offset_secs - (-12.5)).abs() < 0.1);

        // 重复 3 次副歌（等权 Jaccard=1.0）应放宽至 4 候选并全部计入正确偏移内点
        let chorus_lines = parse_lrc(
            "[00:20.00]这句副歌会被重复唱三遍\n[01:00.00]这句副歌会被重复唱三遍\n[01:40.00]这句副歌会被重复唱三遍\n",
        );
        let chorus_cc = vec![
            (30.0, "这句副歌会被重复唱三遍".into()),
            (70.0, "这句副歌会被重复唱三遍".into()),
            (110.0, "这句副歌会被重复唱三遍".into()),
        ];
        let chorus_est = align_lyrics_with_cc_ransac(&chorus_lines, &chorus_cc).expect("repeated chorus should align");
        assert_eq!(chorus_est.inliers, 3);
        assert!((chorus_est.offset_secs - (-10.0)).abs() < 0.1);

        // 字幕轨选择：按歌词脚本语系优先并校验 *.youtube.com 白名单
        let player_json = br#"{"captions":{"playerCaptionsTracklistRenderer":{"captionTracks":[
            {"baseUrl":"https://evil.example.com/api/timedtext?v=1","languageCode":"zh-CN"},
            {"baseUrl":"https://www.youtube.com/api/timedtext?v=1&lang=en","languageCode":"en"},
            {"baseUrl":"https://www.youtube.com/api/timedtext?v=1&lang=zh-Hant","languageCode":"zh-Hant"}
        ]}}}"#;
        let picked_zh = extract_caption_base_url_from_player_json(player_json, LyricScript::Chinese).unwrap();
        assert!(picked_zh.contains("lang=zh-Hant"));
        assert!(!is_allowed_youtube_host("notyoutube.com"));
        assert!(!is_allowed_youtube_host("youtube.com.evil.com"));
        assert!(is_allowed_youtube_host("www.youtube.com"));
    }

    #[test]
    fn vad_aligner_converges_on_synthetic_offset_and_rejects_low_snr_noise() {
        let lines = parse_lrc(
            "[00:08.00]第一句主歌在这里开始唱起来\n[00:12.00]第二句紧接着旋律继续往前走\n\
             [00:16.50]第三句进入短暂停顿前的收尾\n[00:27.00]间奏结束后第四句副歌重新进场\n\
             [00:31.50]第五句副歌拉长情绪推向高潮\n[00:36.00]第六句平稳过渡回落到结尾\n\
             [00:46.00]第二段间奏后的第七句再次唱响\n[00:50.00]第八句完整结束整段测试歌曲\n",
        );
        let true_offset = -11.0_f64;
        let (expected, _) = build_expected_vocal_curve(&lines, Some(60.0));
        let mut aligner = VadAligner::new(&lines, Some(72.0), Some(60.0));
        let (w_min, w_max) = aligner.search_window_secs();
        assert!(w_min <= true_offset && true_offset <= w_max);

        let build_frames = |end_secs: f64| -> Vec<VocalFrame> {
            (0..(end_secs * VAD_HZ).round() as usize)
                .map(|i| {
                    let t_media = i as f64 / VAD_HZ;
                    let t_lyric = t_media + true_offset;
                    let active = t_lyric >= 0.0 && expected.get((t_lyric * VAD_HZ).round() as usize).copied().unwrap_or(0.0) > 0.5;
                    let (rms, vr, ms, fl) = if t_media < 11.0 {
                        (0.004, 0.15, 0.40, 0.85)
                    } else if active {
                        (0.32, 0.78, 0.86, 0.14)
                    } else {
                        (0.16, 0.22, 0.45, 0.62)
                    };
                    VocalFrame { timestamp_ms: i as u64 * 100, rms, vocal_ratio: vr, mid_side_ratio: ms, flatness: fl }
                })
                .collect()
        };

        // 开播仅 8 秒（少于最小 14 秒门槛）绝不草率锁定
        assert_eq!(aligner.update(8.0, &build_frames(8.0)), AlignResult::Pending);
        assert_eq!(aligner.update(10.0, &build_frames(10.0)), AlignResult::Pending);

        // 28 秒以上完整多句窗口两次一致后直接精炼锁定
        assert_eq!(aligner.update(42.0, &build_frames(42.0)), AlignResult::Pending);
        assert!(aligner.last_z_score() >= VAD_FINAL_ZSCORE_THRESHOLD);
        match aligner.update(44.0, &build_frames(44.0)) {
            AlignResult::Locked(off) => assert!((off - true_offset).abs() <= 0.35, "got {off}"),
            other => panic!("expected VadAligner to lock on second consistent pass, got {other:?}"),
        }

        // 两阶段流程：14~28s 仅输出 Tentative，继续推进至 28s+ 后精炼为 Locked
        let mut two_stage = VadAligner::new(&lines, Some(72.0), Some(60.0));
        let f_mid1 = build_frames(26.0);
        let f_mid2 = build_frames(27.8);
        let _ = two_stage.update(26.0, &f_mid1[100..]);
        if let AlignResult::Tentative(off) = two_stage.update(27.8, &f_mid2[100..]) {
            assert!((off - true_offset).abs() <= 0.8, "tentative offset too far: {off}");
            assert!(two_stage.locked_offset.is_none());
        }
        assert_eq!(two_stage.update(43.0, &build_frames(43.0)), AlignResult::Pending);
        match two_stage.update(45.0, &build_frames(45.0)) {
            AlignResult::Locked(off) => assert!((off - true_offset).abs() <= 0.35, "got {off}"),
            other => panic!("expected final lock after tentative stage, got {other:?}"),
        }

        let mut noisy = VadAligner::new(&lines, Some(72.0), Some(60.0));
        let mut seed = 0x1234_5678u32;
        let noisy_frames: Vec<VocalFrame> = (0..450usize)
            .map(|i| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let u = ((seed >> 16) as f32) / 65536.0;
                VocalFrame { timestamp_ms: i as u64 * 100, rms: 0.15 + 0.02 * u, vocal_ratio: 0.30 + 0.05 * u, mid_side_ratio: 0.50 + 0.03 * u, flatness: 0.80 + 0.05 * u }
            })
            .collect();
        assert_eq!(noisy.update(42.0, &noisy_frames[..420]), AlignResult::Pending);
        assert_eq!(noisy.update(45.0, &noisy_frames), AlignResult::Pending);
        assert!(noisy.locked_offset.is_none());
        noisy.eval_attempts = VAD_MAX_EVAL_ATTEMPTS;
        assert_eq!(noisy.update(45.0, &noisy_frames), AlignResult::GiveUp);

        // 普通 LRC 5.6s 句距且仅 6 字（估唱 ~2.5s）应保留句间真实换气空拍，不再抹平至 6.5s
        let ballad = parse_lrc("[00:10.00]窗外的风吹过\n[00:15.60]轻轻落在肩头\n[00:21.20]回忆慢慢浮现\n");
        let (ballad_curve, _) = build_expected_vocal_curve(&ballad, Some(30.0));
        assert!(ballad_curve[140] < 0.05, "expected breath pause around 14.0s, got {}", ballad_curve[140]);

        // on_seek 清空 tentative 且耗尽尝试后直接 GiveUp，不强行落盘未验证粗偏
        let mut seek_vad = VadAligner::new(&lines, Some(72.0), Some(60.0));
        seek_vad.tentative_offset = Some(11.5);
        seek_vad.on_seek();
        assert!(seek_vad.tentative_offset.is_none());
        seek_vad.tentative_offset = Some(11.5);
        seek_vad.eval_attempts = VAD_MAX_EVAL_ATTEMPTS;
        assert_eq!(seek_vad.update(45.0, &noisy_frames), AlignResult::GiveUp);
        assert!(seek_vad.locked_offset.is_none());
    }

    #[test]
    fn offset_memory_store_lru_eviction_and_atomic_persistence() {
        let mut store = OffsetMemoryStore::new();
        let k0 = make_video_offset_key("vid_0000000");
        store.put(&k0, -5.5, OffsetSource::SponsorBlock);
        for i in 1..OFFSET_MEMORY_CAPACITY {
            store.put(&make_track_offset_key(&format!("app\0song_{i}\0artist"), 180.0), 0.5, OffsetSource::Vad);
        }
        assert_eq!(store.entries.len(), OFFSET_MEMORY_CAPACITY);
        assert!(store.get(&k0).is_some());
        store.put(&make_video_offset_key("vid_newest1"), -12.0, OffsetSource::Manual);
        assert_eq!(store.entries.len(), OFFSET_MEMORY_CAPACITY);
        assert!(store.entries.iter().any(|e| e.key == k0));
        assert!(!store.entries.iter().any(|e| e.key == make_track_offset_key("app\0song_1\0artist", 180.0)));

        let dir = std::env::temp_dir().join(format!("wacisland-offset-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("lyric_offsets.json");
        assert!(store.save_to_path(&path));
        let loaded = OffsetMemoryStore::load_from_path(&path);
        assert_eq!(loaded.entries.len(), OFFSET_MEMORY_CAPACITY);
        let rec = loaded.entries.iter().find(|e| e.key == k0).expect("k0 must survive round-trip");
        assert!((rec.offset_secs - (-5.5)).abs() < 1e-6);
        assert_eq!(rec.source, OffsetSource::SponsorBlock);

        let corrupt = dir.join("corrupt.json");
        fs::write(&corrupt, b"{not valid json").unwrap();
        assert!(OffsetMemoryStore::load_from_path(&corrupt).entries.is_empty());

        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&corrupt);
        let _ = fs::remove_dir(&dir);
    }
}
