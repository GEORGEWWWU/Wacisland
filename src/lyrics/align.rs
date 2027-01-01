use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::core::HSTRING;
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};

use crate::audio::VocalFrame;
use crate::lyrics::http::{http_get_with_limit, http_post, url_encode};
use crate::lyrics::lrc::{is_credit_line, unescape_lrc_entities, LyricLine};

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
const VAD_MIN_OBS_FRAMES: usize = 60;
const VAD_MIN_OVERLAP_BINS: usize = 40;
const VAD_ZSCORE_THRESHOLD: f32 = 2.5;
const VAD_MIN_CORRELATION: f32 = 0.25;
const VAD_CONSISTENCY_MAX_DIFF_SECS: f64 = 0.4;
const VAD_MIN_CONFIRM_ADVANCE_MS: u64 = 800;

pub const OFFSET_MEMORY_CAPACITY: usize = 256;
const OFFSET_STORE_MAX_BYTES: usize = 128 * 1024;
const OFFSET_CLAMP_SECS: f64 = 300.0;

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
    Locked(f64),
}

// ========================= Tier 1a: SponsorBlock =========================

/// SponsorBlock 非音乐区间（单位：秒）
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkipSegment {
    pub start: f64,
    pub end: f64,
}

fn is_valid_youtube_video_id(video_id: &str) -> bool {
    video_id.len() == 11
        && video_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn normalize_skip_segments(segments: &[SkipSegment]) -> Vec<SkipSegment> {
    let mut valid: Vec<SkipSegment> = segments
        .iter()
        .copied()
        .filter(|s| s.start.is_finite() && s.end.is_finite() && s.end > s.start && s.end > 0.0)
        .map(|s| SkipSegment {
            start: s.start.max(0.0),
            end: s.end,
        })
        .collect();
    valid.sort_by(|a, b| a.start.total_cmp(&b.start));

    let mut merged: Vec<SkipSegment> = Vec::with_capacity(valid.len());
    for seg in valid {
        if let Some(last) = merged.last_mut() {
            if seg.start <= last.end {
                last.end = last.end.max(seg.end);
                continue;
            }
        }
        merged.push(seg);
    }
    merged
}

fn parse_sponsorblock_segments(bytes: &[u8]) -> Vec<SkipSegment> {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return Vec::new();
    };
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len().min(32));
    for item in arr.iter().take(64) {
        let Some(seg) = item.get("segment").and_then(|v| v.as_array()) else {
            continue;
        };
        if seg.len() < 2 {
            continue;
        }
        if let (Some(start), Some(end)) = (seg[0].as_f64(), seg[1].as_f64()) {
            out.push(SkipSegment { start, end });
        }
    }
    normalize_skip_segments(&out)
}

/// 查询 YouTube 视频的 SponsorBlock music_offtopic 区间（2.5s 短超时，失败静默回空）
pub fn fetch_sponsorblock_music_offtopic(video_id: &str, cancel: &AtomicBool) -> Vec<SkipSegment> {
    if !is_valid_youtube_video_id(video_id) || cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let path = format!(
        "/api/skipSegments?videoID={}&category=music_offtopic",
        url_encode(video_id)
    );
    let deadline = Instant::now() + SPONSORBLOCK_TIMEOUT;
    let Some((status, body)) = http_get_with_limit(
        "sponsor.ajay.app",
        443,
        true,
        &path,
        "Accept: application/json\r\n",
        cancel,
        deadline,
        SPONSORBLOCK_MAX_BYTES,
    ) else {
        return Vec::new();
    };
    if status != 200 || body.is_empty() {
        return Vec::new();
    }
    parse_sponsorblock_segments(&body)
}

/// 扣除 raw_pos 之前的非音乐片段时长；落入非音乐区间内时冻结在区间起点对应的音乐时间
pub fn adjust_position_for_skips(raw_pos: f64, segments: &[SkipSegment]) -> f64 {
    if !raw_pos.is_finite() || raw_pos <= 0.0 {
        return 0.0;
    }
    if segments.is_empty() {
        return raw_pos;
    }
    let merged = normalize_skip_segments(segments);
    let mut skipped = 0.0f64;
    for seg in merged {
        if raw_pos <= seg.start {
            break;
        }
        if raw_pos < seg.end {
            return (seg.start - skipped).max(0.0);
        }
        skipped += seg.end - seg.start;
    }
    (raw_pos - skipped).max(0.0)
}

// ========================= Tier 1b: YouTube CC 字幕锚定 =========================

fn parse_https_host_path(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("https://")?;
    let slash = rest.find('/')?;
    let host = &rest[..slash];
    let path = &rest[slash..];
    if host.is_empty() || host.contains(['@', ' ', '\r', '\n']) {
        return None;
    }
    Some((host.to_string(), path.to_string()))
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

fn extract_caption_base_url_from_player_json(bytes: &[u8]) -> Option<String> {
    let val = serde_json::from_slice::<serde_json::Value>(bytes).ok()?;
    let tracks = val
        .get("captions")?
        .get("playerCaptionsTracklistRenderer")?
        .get("captionTracks")?
        .as_array()?;
    let mut fallback: Option<String> = None;
    for tr in tracks {
        let Some(base_url) = tr.get("baseUrl").and_then(|v| v.as_str()) else {
            continue;
        };
        if !base_url.starts_with("https://") {
            continue;
        }
        let is_asr = tr.get("kind").and_then(|v| v.as_str()) == Some("asr");
        if !is_asr {
            return Some(base_url.to_string());
        }
        if fallback.is_none() {
            fallback = Some(base_url.to_string());
        }
    }
    fallback
}

fn extract_xml_attr<'a>(tag: &'a str, attr: &str) -> Option<&'a str> {
    for quote in ['"', '\''] {
        let needle = format!("{attr}={quote}");
        if let Some(pos) = tag.find(&needle) {
            let rest = &tag[pos + needle.len()..];
            if let Some(end) = rest.find(quote) {
                return Some(&rest[..end]);
            }
        }
    }
    None
}

fn extract_timedtext_list_path(video_id: &str, xml: &str) -> Option<String> {
    let mut rest = xml;
    let mut fallback: Option<(String, String)> = None;
    while let Some(idx) = rest.find("<track ") {
        rest = &rest[idx + 7..];
        let Some(end) = rest.find('>') else {
            break;
        };
        let tag = &rest[..end];
        if let Some(lang) = extract_xml_attr(tag, "lang_code") {
            let name = extract_xml_attr(tag, "name").unwrap_or("");
            let is_asr = extract_xml_attr(tag, "kind") == Some("asr");
            let candidate = (lang.to_string(), name.to_string());
            if !is_asr {
                let mut path = format!(
                    "/api/timedtext?v={}&lang={}&fmt=json3",
                    url_encode(video_id),
                    url_encode(&candidate.0)
                );
                if !candidate.1.is_empty() {
                    path.push_str("&name=");
                    path.push_str(&url_encode(&candidate.1));
                }
                return Some(path);
            }
            if fallback.is_none() {
                fallback = Some(candidate);
            }
        }
        rest = &rest[end + 1..];
    }
    let (lang, name) = fallback?;
    let mut path = format!(
        "/api/timedtext?v={}&lang={}&fmt=json3",
        url_encode(video_id),
        url_encode(&lang)
    );
    if !name.is_empty() {
        path.push_str("&name=");
        path.push_str(&url_encode(&name));
    }
    Some(path)
}

fn clean_cc_text(raw: &str) -> String {
    let unescaped = unescape_lrc_entities(raw);
    let mut out = String::with_capacity(unescaped.len());
    let mut last_space = false;
    for ch in unescaped.chars() {
        if matches!(ch, '\r' | '\n' | '\t' | ' ' | '\u{3000}') {
            if !last_space && !out.is_empty() {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out.trim().to_string()
}

fn parse_youtube_cc_json3(bytes: &[u8]) -> Vec<(f64, String)> {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return Vec::new();
    };
    let Some(events) = val.get("events").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut cues = Vec::with_capacity(events.len().min(512));
    for ev in events {
        let Some(start_ms) = ev.get("tStartMs").and_then(|v| v.as_f64()) else {
            continue;
        };
        if !start_ms.is_finite() || start_ms < 0.0 {
            continue;
        }
        let Some(segs) = ev.get("segs").and_then(|v| v.as_array()) else {
            continue;
        };
        let mut joined = String::new();
        for seg in segs {
            if let Some(t) = seg.get("utf8").and_then(|v| v.as_str()) {
                joined.push_str(t);
            }
        }
        let cleaned = clean_cc_text(&joined);
        if !cleaned.is_empty() {
            cues.push((start_ms / 1000.0, cleaned));
        }
    }
    cues
}

fn parse_youtube_cc_xml(xml: &str) -> Vec<(f64, String)> {
    let mut cues = Vec::new();
    // 兼容 <text start="12.34">...</text> 与 timedtext v3 <p t="12340">...</p>
    for (open_tag, close_tag, attr, is_ms) in [
        ("<text", "</text>", "start", false),
        ("<p", "</p>", "t", true),
    ] {
        let mut rest = xml;
        while let Some(pos) = rest.find(open_tag) {
            rest = &rest[pos + open_tag.len()..];
            let Some(first) = rest.as_bytes().first().copied() else {
                break;
            };
            if first != b' ' && first != b'>' {
                continue;
            }
            let Some(tag_end) = rest.find('>') else {
                break;
            };
            let tag = &rest[..tag_end];
            rest = &rest[tag_end + 1..];
            if tag.ends_with('/') {
                continue;
            }
            let Some(close_pos) = rest.find(close_tag) else {
                break;
            };
            let inner = &rest[..close_pos];
            rest = &rest[close_pos + close_tag.len()..];
            let Some(ts_str) = extract_xml_attr(tag, attr) else {
                continue;
            };
            let Ok(ts_raw) = ts_str.parse::<f64>() else {
                continue;
            };
            if !ts_raw.is_finite() || ts_raw < 0.0 {
                continue;
            }
            let secs = if is_ms { ts_raw / 1000.0 } else { ts_raw };
            // 剥除嵌套 <s> 标签
            let stripped = strip_simple_xml_tags(inner);
            let cleaned = clean_cc_text(&stripped);
            if !cleaned.is_empty() {
                cues.push((secs, cleaned));
            }
        }
        if !cues.is_empty() {
            break;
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

/// 抓取 YouTube 公开字幕轨与时间轴字幕条目（严格 <= 512 KB，失败静默回空）
pub fn fetch_youtube_cc_cues(video_id: &str, cancel: &AtomicBool) -> Vec<(f64, String)> {
    if !is_valid_youtube_video_id(video_id) || cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let total_deadline = Instant::now() + YOUTUBE_CC_TIMEOUT;

    // 路径 1：通过 player API 获取带签名 captionTracks baseUrl
    let player_body = format!(
        r#"{{"videoId":"{}","context":{{"client":{{"clientName":"ANDROID","clientVersion":"19.09.37","hl":"en"}}}}}}"#,
        video_id
    );
    let player_deadline = (Instant::now() + Duration::from_millis(2000)).min(total_deadline);
    let mut target: Option<(String, String)> = http_post(
        "www.youtube.com",
        "/youtubei/v1/player?prettyPrint=false",
        "Content-Type: application/json\r\nAccept: application/json\r\n",
        player_body.as_bytes(),
        cancel,
        player_deadline,
    )
    .and_then(|(status, body)| {
        (status == 200).then_some(body)
    })
    .and_then(|body| extract_caption_base_url_from_player_json(&body))
    .and_then(|url| parse_https_host_path(&url))
    .map(|(host, path)| (host, ensure_json3_fmt(&path)));

    // 路径 2：回退查询公开 timedtext 轨列表
    if target.is_none() && !cancel.load(Ordering::Relaxed) && Instant::now() < total_deadline {
        let list_path = format!("/api/timedtext?type=list&v={}", url_encode(video_id));
        if let Some((200, list_body)) = http_get_with_limit(
            "www.youtube.com",
            443,
            true,
            &list_path,
            "",
            cancel,
            total_deadline,
            64 * 1024,
        ) {
            if let Ok(xml) = std::str::from_utf8(&list_body) {
                if let Some(track_path) = extract_timedtext_list_path(video_id, xml) {
                    target = Some(("www.youtube.com".to_string(), track_path));
                }
            }
        }
    }

    let Some((host, path)) = target else {
        return Vec::new();
    };
    if cancel.load(Ordering::Relaxed) || Instant::now() >= total_deadline {
        return Vec::new();
    }

    let Some((200, raw_cc)) = http_get_with_limit(
        &host,
        443,
        true,
        &path,
        "",
        cancel,
        total_deadline,
        YOUTUBE_CC_MAX_BYTES,
    ) else {
        return Vec::new();
    };
    if raw_cc.is_empty() {
        return Vec::new();
    }

    let first_non_ws = raw_cc.iter().copied().find(|b| !b.is_ascii_whitespace());
    if first_non_ws == Some(b'{') {
        parse_youtube_cc_json3(&raw_cc)
    } else if let Ok(xml) = std::str::from_utf8(&raw_cc) {
        parse_youtube_cc_xml(xml)
    } else {
        Vec::new()
    }
}

fn normalize_align_chars(raw: &str) -> Vec<char> {
    let mut out = Vec::with_capacity(raw.len());
    let mut bracket_depth = 0u32;
    let mut paren_depth = 0u32;
    for ch in raw.chars() {
        match ch {
            '[' | '【' => {
                bracket_depth += 1;
                continue;
            }
            ']' | '】' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                continue;
            }
            '(' | '（' => {
                paren_depth += 1;
                continue;
            }
            ')' | '）' => {
                paren_depth = paren_depth.saturating_sub(1);
                continue;
            }
            '♪' | '♫' | '♬' | '♩' => continue,
            _ => {}
        }
        if bracket_depth > 0 || paren_depth > 0 {
            continue;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if ch.is_alphabetic() || ch.is_numeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

fn char_bigrams(chars: &[char]) -> Vec<(char, char)> {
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
    let (mut i, mut j, mut inter) = (0usize, 0usize, 0usize);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Equal => {
                inter += 1;
                i += 1;
                j += 1;
            }
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
        }
    }
    let union = a.len() + b.len() - inter;
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

fn weighted_median(pairs: &mut [(f64, f64)]) -> f64 {
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total_w: f64 = pairs.iter().map(|(_, w)| *w).sum();
    if total_w <= 0.0 {
        return pairs[pairs.len() / 2].0;
    }
    let half = total_w * 0.5;
    let mut acc = 0.0;
    for &(val, w) in pairs.iter() {
        acc += w;
        if acc >= half {
            return val;
        }
    }
    pairs.last().map_or(0.0, |p| p.0)
}

/// 文本归一化 + 字符 bigram Jaccard >= 0.55 + 1D RANSAC / 加权中位数投票锚定偏移
pub fn align_lyrics_with_cc_ransac(
    lines: &[LyricLine],
    cc: &[(f64, String)],
) -> Option<AlignEstimate> {
    if lines.len() < CC_MIN_INLIERS || cc.len() < CC_MIN_INLIERS {
        return None;
    }

    let lyric_items: Vec<(usize, f64, Vec<(char, char)>)> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.time_secs.is_finite() && !is_credit_line(&l.text))
        .filter_map(|(idx, l)| {
            let norm = normalize_align_chars(&l.text);
            let bg = char_bigrams(&norm);
            (bg.len() >= 2).then_some((idx, l.time_secs, bg))
        })
        .collect();

    let cc_items: Vec<(usize, f64, Vec<(char, char)>)> = cc
        .iter()
        .enumerate()
        .filter(|(_, (t, _))| t.is_finite() && *t >= 0.0)
        .filter_map(|(idx, (t, text))| {
            let norm = normalize_align_chars(text);
            let bg = char_bigrams(&norm);
            (bg.len() >= 2).then_some((idx, *t, bg))
        })
        .collect();

    if lyric_items.len() < CC_MIN_INLIERS || cc_items.len() < CC_MIN_INLIERS {
        return None;
    }

    #[derive(Clone, Copy)]
    struct MatchPair {
        lyric_idx: usize,
        cc_idx: usize,
        delta: f64,
        weight: f64,
    }

    let mut candidates: Vec<MatchPair> = Vec::new();
    for &(l_idx, l_time, ref l_bg) in &lyric_items {
        let mut best_two: [Option<MatchPair>; 2] = [None, None];
        for &(c_idx, c_time, ref c_bg) in &cc_items {
            let sim = bigram_jaccard(l_bg, c_bg);
            if sim < CC_MIN_JACCARD {
                continue;
            }
            let delta = l_time - c_time;
            if !delta.is_finite() || delta.abs() > OFFSET_CLAMP_SECS {
                continue;
            }
            let mp = MatchPair {
                lyric_idx: l_idx,
                cc_idx: c_idx,
                delta,
                weight: sim,
            };
            if best_two[0].is_none_or(|b| mp.weight > b.weight) {
                best_two[1] = best_two[0];
                best_two[0] = Some(mp);
            } else if best_two[1].is_none_or(|b| mp.weight > b.weight) {
                best_two[1] = Some(mp);
            }
        }
        for mp in best_two.into_iter().flatten() {
            candidates.push(mp);
        }
    }

    if candidates.len() < CC_MIN_INLIERS {
        return None;
    }
    if candidates.len() > MAX_RANSAC_CANDIDATES {
        candidates.sort_by(|a, b| b.weight.total_cmp(&a.weight));
        candidates.truncate(MAX_RANSAC_CANDIDATES);
    }

    let mut best_inliers: Vec<MatchPair> = Vec::new();
    let mut best_score = 0.0f64;

    for hypothesis in &candidates {
        let d0 = hypothesis.delta;
        let mut inliers: Vec<MatchPair> = Vec::new();
        for &cand in &candidates {
            if (cand.delta - d0).abs() > CC_INLIER_TOLERANCE_SECS {
                continue;
            }
            // 同歌词行或同 CC 仅保留最贴近模型且相似度最高的一组，避免副歌重复虚增内点数
            if let Some(existing) = inliers
                .iter_mut()
                .find(|p| p.lyric_idx == cand.lyric_idx || p.cc_idx == cand.cc_idx)
            {
                let cand_err = (cand.delta - d0).abs();
                let exist_err = (existing.delta - d0).abs();
                if cand.weight > existing.weight + 0.05
                    || ((cand.weight - existing.weight).abs() <= 0.05 && cand_err < exist_err)
                {
                    *existing = cand;
                }
            } else {
                inliers.push(cand);
            }
        }
        let score: f64 = inliers.iter().map(|p| p.weight).sum();
        if inliers.len() > best_inliers.len()
            || (inliers.len() == best_inliers.len() && score > best_score)
        {
            best_score = score;
            best_inliers = inliers;
        }
    }

    if best_inliers.len() < CC_MIN_INLIERS {
        return None;
    }

    let mut weighted: Vec<(f64, f64)> = best_inliers.iter().map(|p| (p.delta, p.weight)).collect();
    let offset_secs = weighted_median(&mut weighted);
    let mean_residual = best_inliers
        .iter()
        .map(|p| (p.delta - offset_secs).abs())
        .sum::<f64>()
        / (best_inliers.len() as f64);
    if mean_residual > 0.85 {
        return None;
    }

    let avg_jaccard = best_score / (best_inliers.len() as f64);
    let count_factor = (best_inliers.len() as f64 / 8.0).min(1.0);
    let tightness = (1.0 - mean_residual / CC_INLIER_TOLERANCE_SECS).clamp(0.0, 1.0);
    let confidence = (0.45 * avg_jaccard + 0.35 * count_factor + 0.20 * tightness)
        .clamp(0.0, 1.0) as f32;

    Some(AlignEstimate {
        offset_secs,
        confidence,
        inliers: best_inliers.len(),
        source: OffsetSource::CcRansac,
    })
}

// ========================= Tier 2: WASAPI VAD 先验约束互相关 =========================

/// 基于 10Hz 预期人声曲线与 WASAPI 实时人声特征的先验约束互相关对齐器
pub struct VadAligner {
    expected_curve: Vec<f32>,
    min_lag_bins: i32,
    max_lag_bins: i32,
    first_vocal_secs: f64,
    pending_candidate: Option<(f64, u64)>,
    locked_offset: Option<f64>,
    last_z_score: f32,
}

impl VadAligner {
    /// 根据歌词时间轴与曲长差 ΔD = D_browser - D_cand 构造先验搜索窗口与 10Hz 预期人声曲线
    pub fn new(
        lines: &[LyricLine],
        browser_duration_secs: Option<f64>,
        cand_duration_secs: Option<f64>,
    ) -> Self {
        let (expected_curve, first_vocal_secs) =
            build_expected_vocal_curve(lines, cand_duration_secs);
        let (min_offset, max_offset) =
            compute_vad_search_window(browser_duration_secs, cand_duration_secs);
        Self {
            expected_curve,
            min_lag_bins: (min_offset * VAD_HZ).floor() as i32,
            max_lag_bins: (max_offset * VAD_HZ).ceil() as i32,
            first_vocal_secs,
            pending_candidate: None,
            locked_offset: None,
            last_z_score: 0.0,
        }
    }

    pub fn search_window_secs(&self) -> (f64, f64) {
        (
            self.min_lag_bins as f64 / VAD_HZ,
            self.max_lag_bins as f64 / VAD_HZ,
        )
    }

    #[cfg(test)]
    pub fn locked_offset(&self) -> Option<f64> {
        self.locked_offset
    }

    pub fn last_z_score(&self) -> f32 {
        self.last_z_score
    }

    /// 喂入当前播放时间与 10Hz VocalFrame 切片；满足 Z-score >= 2.5 且连续两次估差 <= 0.4s 才锁定
    pub fn update(&mut self, media_pos_secs: f64, frames: &[VocalFrame]) -> AlignResult {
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

        // 仅取最近连续时间段（若发生 seek 或卡顿断层 > 1.5s，截断到断层之后）
        let mut start_idx = frames.len() - 1;
        while start_idx > 0 {
            let prev_ts = frames[start_idx - 1].timestamp_ms;
            let cur_ts = frames[start_idx].timestamp_ms;
            if cur_ts < prev_ts || cur_ts.saturating_sub(prev_ts) > 1500 {
                break;
            }
            start_idx -= 1;
        }
        let contiguous = &frames[start_idx..];
        if contiguous.len() < VAD_MIN_OBS_FRAMES {
            return AlignResult::Pending;
        }

        let latest_ts = contiguous[contiguous.len() - 1].timestamp_ms;
        // 若尚未前进足够新音频，不重复用旧缓冲触发连续两次确认
        if let Some((_, prev_ts)) = self.pending_candidate {
            if latest_ts < prev_ts.saturating_add(VAD_MIN_CONFIRM_ADVANCE_MS) {
                return AlignResult::Pending;
            }
        }

        // 构建融合人声活动曲线与 music onset 先验
        let (obs_points, music_onset_media) = build_observed_vocal_series(media_pos_secs, contiguous);
        if obs_points.len() < VAD_MIN_OBS_FRAMES {
            return AlignResult::Pending;
        }

        // 计算搜索窗口内各滞后的归一化互相关（NCC）
        let mut lag_scores: Vec<(i32, f32, f32)> = Vec::new();
        for lag in self.min_lag_bins..=self.max_lag_bins {
            let Some(corr) = eval_lag_ncc(&self.expected_curve, &obs_points, lag) else {
                continue;
            };
            let offset_secs = lag as f64 / VAD_HZ;
            let onset_prior = match music_onset_media {
                // 若清晰检测到前奏起点且与偏移推算的曲目 0 秒位置吻合，给温和先验加分
                Some(onset_t) if self.first_vocal_secs > 1.0 => {
                    let err = offset_secs + onset_t;
                    0.12 * (-0.5 * (err / 2.2) * (err / 2.2)).exp() as f32
                }
                _ => 0.0,
            };
            lag_scores.push((lag, corr + onset_prior, corr));
        }

        if lag_scores.len() < 12 {
            self.pending_candidate = None;
            return AlignResult::Pending;
        }

        let Some(best_pos) = lag_scores
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
        else {
            self.pending_candidate = None;
            return AlignResult::Pending;
        };
        let (best_lag, best_total, best_corr) = lag_scores[best_pos];

        // 排除主峰邻域 ±1.5s 计算背景均值与标准差，避免峰宽稀释 Z-score
        let mut bg_sum = 0.0f64;
        let mut bg_sq_sum = 0.0f64;
        let mut bg_count = 0usize;
        for &(lag, score, _) in &lag_scores {
            if (lag - best_lag).abs() > 15 {
                let s = score as f64;
                bg_sum += s;
                bg_sq_sum += s * s;
                bg_count += 1;
            }
        }
        if bg_count < 8 {
            bg_sum = 0.0;
            bg_sq_sum = 0.0;
            bg_count = lag_scores.len();
            for &(_, score, _) in &lag_scores {
                let s = score as f64;
                bg_sum += s;
                bg_sq_sum += s * s;
            }
        }
        let mean = bg_sum / (bg_count as f64);
        let var = (bg_sq_sum / (bg_count as f64) - mean * mean).max(0.0);
        let std_dev = var.sqrt().max(0.02);
        let z_score = ((best_total as f64 - mean) / std_dev) as f32;
        self.last_z_score = z_score;

        if z_score < VAD_ZSCORE_THRESHOLD || best_corr < VAD_MIN_CORRELATION {
            self.pending_candidate = None;
            return AlignResult::Pending;
        }

        // 主峰三点抛物线插值精化亚帧偏移
        let refined_lag = if best_pos > 0 && best_pos + 1 < lag_scores.len() {
            let (l_prev, y_prev, _) = lag_scores[best_pos - 1];
            let (l_next, y_next, _) = lag_scores[best_pos + 1];
            if l_prev == best_lag - 1 && l_next == best_lag + 1 {
                let denom = (y_prev - 2.0 * best_total + y_next) as f64;
                if denom.abs() > 1e-6 {
                    let shift = (0.5 * (y_prev - y_next) as f64 / denom).clamp(-0.5, 0.5);
                    best_lag as f64 + shift
                } else {
                    best_lag as f64
                }
            } else {
                best_lag as f64
            }
        } else {
            best_lag as f64
        };
        let est_offset = refined_lag / VAD_HZ;

        match self.pending_candidate {
            Some((prev_offset, _))
                if (est_offset - prev_offset).abs() <= VAD_CONSISTENCY_MAX_DIFF_SECS =>
            {
                let final_offset = 0.5 * (prev_offset + est_offset);
                self.locked_offset = Some(final_offset);
                self.pending_candidate = None;
                AlignResult::Locked(final_offset)
            }
            _ => {
                self.pending_candidate = Some((est_offset, latest_ts));
                AlignResult::Pending
            }
        }
    }
}

fn compute_vad_search_window(
    browser_duration_secs: Option<f64>,
    cand_duration_secs: Option<f64>,
) -> (f64, f64) {
    let (Some(d_b), Some(d_c)) = (browser_duration_secs, cand_duration_secs) else {
        return (-15.0, 15.0);
    };
    if !d_b.is_finite() || !d_c.is_finite() || d_b <= 10.0 || d_c <= 10.0 {
        return (-15.0, 15.0);
    }
    let delta_d = d_b - d_c;
    if delta_d > 3.0 {
        // MV 长于标准版：片头多出的偏移落在 [-ΔD, 0] 附近，留 ±4s 裕度
        ((-delta_d - 4.0).max(-60.0), 4.0)
    } else if delta_d < -3.0 {
        // 视频短于标准版（如剪去前奏）：偏移落在 [0, -ΔD] 附近
        (-4.0, (-delta_d + 4.0).min(60.0))
    } else {
        (-15.0, 15.0)
    }
}

fn build_expected_vocal_curve(
    lines: &[LyricLine],
    cand_duration_secs: Option<f64>,
) -> (Vec<f32>, f64) {
    let valid_lines: Vec<&LyricLine> = lines
        .iter()
        .filter(|l| l.time_secs.is_finite() && l.time_secs >= 0.0 && !is_credit_line(&l.text))
        .collect();
    if valid_lines.is_empty() {
        return (Vec::new(), 0.0);
    }
    let first_vocal_secs = valid_lines[0].time_secs;
    let last_line_secs = valid_lines[valid_lines.len() - 1].time_secs;
    let total_secs = cand_duration_secs
        .filter(|d| d.is_finite() && *d > last_line_secs)
        .unwrap_or(last_line_secs + 8.0);
    let total_bins = ((total_secs * VAD_HZ).ceil() as usize).clamp(1, VAD_MAX_CURVE_BINS);
    let mut curve = vec![0.0f32; total_bins];

    for (idx, line) in valid_lines.iter().enumerate() {
        let start = line.time_secs;
        let char_est = (line.text.chars().count() as f64 * 0.28).clamp(1.6, 5.5);
        let end = if let Some(last_w) = line.words.last() {
            last_w.end_secs.max(start + 0.5)
        } else if let Some(next) = valid_lines.get(idx + 1) {
            let gap = next.time_secs - start;
            if line.explicit_interlude_after || gap >= 6.5 {
                (start + char_est).min(next.time_secs - 0.5).max(start + 0.6)
            } else {
                (next.time_secs - 0.15).min(start + 6.5).max(start + 0.5)
            }
        } else {
            start + char_est
        };

        let b0 = ((start * VAD_HZ).round() as usize).min(total_bins.saturating_sub(1));
        let b1 = ((end * VAD_HZ).round() as usize).clamp(b0 + 1, total_bins);
        let after_silence = b0 < 5 || curve[b0.saturating_sub(5)..b0].iter().all(|&v| v < 0.1);
        let onset_weight = if after_silence { 1.6 } else { 1.25 };
        for (offset, slot) in curve[b0..b1].iter_mut().enumerate() {
            let val = if offset < 4 { onset_weight } else { 1.0 };
            if val > *slot {
                *slot = val;
            }
        }
    }

    (curve, first_vocal_secs)
}

fn build_observed_vocal_series(
    media_pos_secs: f64,
    frames: &[VocalFrame],
) -> (Vec<(i32, f32)>, Option<f64>) {
    let latest_ts = frames[frames.len() - 1].timestamp_ms;
    let mut rms_sorted: Vec<f32> = frames
        .iter()
        .map(|f| if f.rms.is_finite() { f.rms.max(0.0) } else { 0.0 })
        .collect();
    rms_sorted.sort_by(|a, b| a.total_cmp(b));
    let rms_low = rms_sorted[rms_sorted.len() * 15 / 100];
    let rms_high = rms_sorted[rms_sorted.len() * 85 / 100];
    let rms_span = (rms_high - rms_low).max(0.005);

    let mut raw_scores: Vec<(i32, f32)> = Vec::with_capacity(frames.len());
    let mut max_score = 0.0f32;
    let mut quiet_prefix_count = 0usize;
    let mut music_onset_media: Option<f64> = None;

    for f in frames {
        let dt_secs = latest_ts.saturating_sub(f.timestamp_ms) as f64 / 1000.0;
        let t_media = media_pos_secs - dt_secs;
        if t_media < 0.0 {
            continue;
        }
        let rms = if f.rms.is_finite() { f.rms.max(0.0) } else { 0.0 };
        if music_onset_media.is_none() {
            if rms < (rms_low + rms_span * 0.2).max(0.008) {
                quiet_prefix_count += 1;
            } else if quiet_prefix_count >= 15 {
                // 至少 1.5s 近静音之后首次响起音乐，记录 music onset 先验
                music_onset_media = Some(t_media);
            }
        }

        let score = if rms < 0.002 {
            0.0
        } else {
            let rms_norm = ((rms - rms_low) / rms_span).clamp(0.0, 1.0);
            let vr = ((f.vocal_ratio - 0.15) / 0.55).clamp(0.0, 1.0);
            let ms = ((f.mid_side_ratio - 0.35) / 0.55).clamp(0.0, 1.0);
            let tonality = (1.0 - f.flatness.clamp(0.0, 1.0)).clamp(0.0, 1.0);
            rms_norm * (0.45 * vr + 0.30 * ms + 0.25 * tonality)
        };
        if score > max_score {
            max_score = score;
        }
        raw_scores.push(((t_media * VAD_HZ).round() as i32, score));
    }

    if max_score <= 1e-4 {
        return (Vec::new(), music_onset_media);
    }

    let inv_max = 1.0 / max_score;
    let mut series = Vec::with_capacity(raw_scores.len());
    let mut prev_norm = 0.0f32;
    for (bin, score) in raw_scores {
        let norm = (score * inv_max).clamp(0.0, 1.0);
        // 叠加正上升沿增强，与预期人声曲线的句首上升沿加权对齐
        let onset_boost = (norm - prev_norm).max(0.0) * 0.45;
        prev_norm = norm;
        series.push((bin, norm + onset_boost));
    }
    (series, music_onset_media)
}

fn eval_lag_ncc(expected: &[f32], obs: &[(i32, f32)], lag_bins: i32) -> Option<f32> {
    let exp_len = expected.len() as i32;
    let mut n = 0usize;
    let mut sum_x = 0.0f64;
    let mut sum_y = 0.0f64;
    let mut sum_xx = 0.0f64;
    let mut sum_yy = 0.0f64;
    let mut sum_xy = 0.0f64;

    for &(t_bin, y_val) in obs {
        let e_bin = t_bin + lag_bins;
        if e_bin < 0 || e_bin >= exp_len {
            continue;
        }
        let x = expected[e_bin as usize] as f64;
        let y = y_val as f64;
        sum_x += x;
        sum_y += y;
        sum_xx += x * x;
        sum_yy += y * y;
        sum_xy += x * y;
        n += 1;
    }
    if n < VAD_MIN_OVERLAP_BINS {
        return None;
    }
    let nf = n as f64;
    let vx = sum_xx - (sum_x * sum_x) / nf;
    let vy = sum_yy - (sum_y * sum_y) / nf;
    if vx <= 1e-6 || vy <= 1e-6 {
        return None;
    }
    let cov = sum_xy - (sum_x * sum_y) / nf;
    Some((cov / (vx * vy).sqrt()).clamp(-1.0, 1.0) as f32)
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

/// 最多 256 笔的 Per-Track 歌词偏移 LRU 持久化存储
#[derive(Debug, Clone, Default)]
pub struct OffsetMemoryStore {
    /// 按最近使用顺序排列，尾部为最新使用项
    entries: Vec<OffsetRecord>,
}

pub fn make_video_offset_key(video_id: &str) -> String {
    format!("vid:{}", video_id.trim())
}

pub fn make_track_offset_key(track_key: &str, duration_secs: f64) -> String {
    let dur_bucket = if duration_secs.is_finite() && duration_secs > 0.0 {
        (duration_secs / 2.0).round() as u32
    } else {
        0
    };
    format!("trk:{}:{}", track_key.trim(), dur_bucket)
}

pub fn default_offset_store_path() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(local).join("Wacisland").join("lyric_offsets.json"))
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl OffsetMemoryStore {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn load_default() -> Self {
        match default_offset_store_path() {
            Some(path) => Self::load_from_path(&path),
            None => Self::new(),
        }
    }

    pub fn load_from_path(path: &Path) -> Self {
        let Ok(meta) = fs::metadata(path) else {
            return Self::new();
        };
        if meta.len() == 0 || meta.len() as usize > OFFSET_STORE_MAX_BYTES {
            return Self::new();
        }
        let Ok(bytes) = fs::read(path) else {
            return Self::new();
        };
        if bytes.len() > OFFSET_STORE_MAX_BYTES {
            return Self::new();
        }
        let Ok(parsed) = serde_json::from_slice::<PersistedOffsetFile>(&bytes) else {
            return Self::new();
        };
        let mut store = Self::new();
        for mut rec in parsed.entries {
            if rec.key.trim().is_empty()
                || rec.key.len() > 256
                || !rec.offset_secs.is_finite()
                || rec.offset_secs.abs() > OFFSET_CLAMP_SECS
            {
                continue;
            }
            rec.key = rec.key.trim().to_string();
            if let Some(pos) = store.entries.iter().position(|e| e.key == rec.key) {
                store.entries.remove(pos);
            }
            store.entries.push(rec);
        }
        if store.entries.len() > OFFSET_MEMORY_CAPACITY {
            let drain_count = store.entries.len() - OFFSET_MEMORY_CAPACITY;
            store.entries.drain(0..drain_count);
        }
        store
    }

    pub fn save_default(&self) -> bool {
        match default_offset_store_path() {
            Some(path) => self.save_to_path(&path),
            None => false,
        }
    }

    pub fn save_to_path(&self, path: &Path) -> bool {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && fs::create_dir_all(parent).is_err() {
                return false;
            }
        }
        // 确保落盘大小严格 <= 128 KB，超限时裁剪最旧记录
        let mut start = 0usize;
        let payload = loop {
            let data = PersistedOffsetFile {
                entries: self.entries[start..].to_vec(),
            };
            let Ok(bytes) = serde_json::to_vec(&data) else {
                return false;
            };
            if bytes.len() <= OFFSET_STORE_MAX_BYTES || start >= self.entries.len() {
                break bytes;
            }
            start = (start + 16).min(self.entries.len());
        };

        let tmp_name = format!(
            "{}.{}.tmp",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("lyric_offsets.json"),
            std::process::id()
        );
        let tmp_path = path.with_file_name(tmp_name);
        let write_ok = File::create(&tmp_path)
            .and_then(|mut f| {
                f.write_all(&payload)?;
                f.sync_all()
            })
            .is_ok();
        if !write_ok {
            let _ = fs::remove_file(&tmp_path);
            return false;
        }

        let src_w = HSTRING::from(tmp_path.as_os_str());
        let dst_w = HSTRING::from(path.as_os_str());
        let moved = unsafe {
            MoveFileExW(
                &src_w,
                &dst_w,
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
            .is_ok()
        };
        if moved {
            true
        } else {
            let _ = fs::remove_file(&tmp_path);
            false
        }
    }

    /// 查询并提升该条目至 LRU 最新端
    pub fn get(&mut self, key: &str) -> Option<OffsetRecord> {
        let pos = self.entries.iter().position(|e| e.key == key)?;
        let rec = self.entries.remove(pos);
        self.entries.push(rec.clone());
        Some(rec)
    }

    #[cfg(test)]
    pub fn peek(&self, key: &str) -> Option<&OffsetRecord> {
        self.entries.iter().find(|e| e.key == key)
    }

    /// 写入或更新偏移记录，超出 256 笔自动淘汰最久未使用项
    pub fn put(&mut self, key: &str, offset_secs: f64, source: OffsetSource) {
        let trimmed = key.trim();
        if trimmed.is_empty() || trimmed.len() > 256 || !offset_secs.is_finite() {
            return;
        }
        let clamped = offset_secs.clamp(-OFFSET_CLAMP_SECS, OFFSET_CLAMP_SECS);
        if let Some(pos) = self.entries.iter().position(|e| e.key == trimmed) {
            self.entries.remove(pos);
        }
        if self.entries.len() >= OFFSET_MEMORY_CAPACITY {
            self.entries.remove(0);
        }
        self.entries.push(OffsetRecord {
            key: trimmed.to_string(),
            offset_secs: clamped,
            source,
            updated_at_unix: unix_now_secs(),
        });
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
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
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0], SkipSegment { start: 0.0, end: 15.0 });
        assert_eq!(segs[1], SkipSegment { start: 50.0, end: 65.0 });

        // 落入片头非音乐段 -> 冻结在 0.0
        assert!((adjust_position_for_skips(6.0, &segs) - 0.0).abs() < 1e-6);
        // 片头结束后扣除 15s
        assert!((adjust_position_for_skips(30.0, &segs) - 15.0).abs() < 1e-6);
        // 落入中段对话 [50, 65) -> 冻结在 50 - 15 = 35.0
        assert!((adjust_position_for_skips(58.0, &segs) - 35.0).abs() < 1e-6);
        // 中段结束后共扣除 30s
        assert!((adjust_position_for_skips(75.0, &segs) - 45.0).abs() < 1e-6);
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

        let xml = r#"<transcript><text start="12.5" dur="3.0">Hello &amp; world</text></transcript>"#;
        let xml_cues = parse_youtube_cc_xml(xml);
        assert_eq!(xml_cues.len(), 1);
        assert_eq!(xml_cues[0].1, "Hello & world");

        // 模拟 MV 片头多出 12.5 秒：LRC 10s 对应 CC 22.5s -> 期望 offset = -12.5s
        let lines = parse_lrc(
            "[00:00.00]作词：方文山\n\
             [00:10.00]故事的小黄花\n\
             [00:14.00]从出生那年就飘着！\n\
             [00:18.50]童年的荡秋千\n\
             [00:22.70]随记忆一直晃到现在\n",
        );
        let est = align_lyrics_with_cc_ransac(&lines, &cues).expect("should converge via RANSAC");
        assert_eq!(est.source, OffsetSource::CcRansac);
        assert_eq!(est.inliers, 4);
        assert!((est.offset_secs - (-12.5)).abs() < 0.1, "got {}", est.offset_secs);
        assert!(est.confidence > 0.65);

        // 少于 3 组共鸣内点必须拒绝，绝不返回低信心误对齐
        let too_few = &cues[..3];
        assert!(align_lyrics_with_cc_ransac(&lines, too_few).is_none());
    }

    #[test]
    fn vad_aligner_converges_on_synthetic_offset_and_rejects_low_snr_noise() {
        // 构造带清晰前奏、主歌、间奏与副歌节奏特征的 LRC
        let lrc = "\
[00:08.00]第一句主歌在这里开始唱起来
[00:12.00]第二句紧接着旋律继续往前走
[00:16.50]第三句进入短暂停顿前的收尾
[00:27.00]间奏结束后第四句副歌重新进场
[00:31.50]第五句副歌拉长情绪推向高潮
[00:36.00]第六句平稳过渡回落到结尾
[00:46.00]第二段间奏后的第七句再次唱响
[00:50.00]第八句完整结束整段测试歌曲
";
        let lines = parse_lrc(lrc);
        // 真实情况：MV 片头多 11.0 秒（browser_dur=72s, cand_dur=60s -> 期望 offset = -11.0s）
        let true_offset = -11.0_f64;
        let (expected, _) = build_expected_vocal_curve(&lines, Some(60.0));

        let mut aligner = VadAligner::new(&lines, Some(72.0), Some(60.0));
        let (w_min, w_max) = aligner.search_window_secs();
        assert!(w_min <= true_offset && true_offset <= w_max);

        let build_frames = |end_media_secs: f64| -> Vec<VocalFrame> {
            let total_bins = (end_media_secs * VAD_HZ).round() as usize;
            let mut frames = Vec::with_capacity(total_bins);
            for i in 0..total_bins {
                let t_media = i as f64 / VAD_HZ;
                let t_lyric = t_media + true_offset;
                let active = if t_lyric >= 0.0 {
                    let b = (t_lyric * VAD_HZ).round() as usize;
                    expected.get(b).copied().unwrap_or(0.0) > 0.5
                } else {
                    false
                };
                // 前奏 0..11s 保持低噪声，进入音乐后非唱段有伴奏底噪，唱段高人声特征
                let (rms, vr, ms, fl) = if t_media < 11.0 {
                    (0.004, 0.15, 0.40, 0.85)
                } else if active {
                    (0.32, 0.78, 0.86, 0.14)
                } else {
                    (0.16, 0.22, 0.45, 0.62)
                };
                frames.push(VocalFrame {
                    timestamp_ms: (i as u64) * 100,
                    rms,
                    vocal_ratio: vr,
                    mid_side_ratio: ms,
                    flatness: fl,
                });
            }
            frames
        };

        // 第一次在 42s 处评估：首次过阀应返回 Pending（防止单次误跳）
        let frames_t1 = build_frames(42.0);
        let r1 = aligner.update(42.0, &frames_t1);
        assert_eq!(r1, AlignResult::Pending);
        assert!(aligner.last_z_score() >= VAD_ZSCORE_THRESHOLD);

        // 第二次推进 2 秒到 44s 再次确认：两次估差 <= 0.4s，锁定偏移
        let frames_t2 = build_frames(44.0);
        let r2 = aligner.update(44.0, &frames_t2);
        match r2 {
            AlignResult::Locked(off) => {
                assert!(
                    (off - true_offset).abs() <= 0.35,
                    "expected offset near {true_offset}, got {off}"
                );
            }
            AlignResult::Pending => panic!("expected VadAligner to lock on second consistent pass"),
        }

        // 低信噪比纯平稳噪声测试：安全阀必须始终维持 Pending，绝不误跳
        let mut noisy_aligner = VadAligner::new(&lines, Some(72.0), Some(60.0));
        let mut noisy_frames = Vec::new();
        let mut seed = 0x1234_5678u32;
        for i in 0..450usize {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let u = ((seed >> 16) as f32) / 65536.0;
            noisy_frames.push(VocalFrame {
                timestamp_ms: (i as u64) * 100,
                rms: 0.15 + 0.02 * u,
                vocal_ratio: 0.30 + 0.05 * u,
                mid_side_ratio: 0.50 + 0.03 * u,
                flatness: 0.80 + 0.05 * u,
            });
        }
        assert_eq!(noisy_aligner.update(42.0, &noisy_frames[..420]), AlignResult::Pending);
        assert_eq!(noisy_aligner.update(45.0, &noisy_frames), AlignResult::Pending);
        assert!(noisy_aligner.locked_offset().is_none());
    }

    #[test]
    fn offset_memory_store_lru_eviction_and_atomic_persistence() {
        let mut store = OffsetMemoryStore::new();
        let k0 = make_video_offset_key("vid_0000000");
        store.put(&k0, -5.5, OffsetSource::SponsorBlock);
        for i in 1..OFFSET_MEMORY_CAPACITY {
            let key = make_track_offset_key(&format!("app\0song_{i}\0artist"), 180.0);
            store.put(&key, 0.5, OffsetSource::Vad);
        }
        assert_eq!(store.len(), OFFSET_MEMORY_CAPACITY);
        // 访问 k0 刷新其 LRU 位置，随后插入新条目应淘汰 song_1 而非 k0
        assert!(store.get(&k0).is_some());
        let newest_key = make_video_offset_key("vid_newest1");
        store.put(&newest_key, -12.0, OffsetSource::Manual);
        assert_eq!(store.len(), OFFSET_MEMORY_CAPACITY);
        assert!(store.peek(&k0).is_some());
        assert!(store
            .peek(&make_track_offset_key("app\0song_1\0artist", 180.0))
            .is_none());

        // 原子持久化往返验证
        let dir = std::env::temp_dir().join(format!("wacisland-offset-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("lyric_offsets.json");
        assert!(store.save_to_path(&path));
        let loaded = OffsetMemoryStore::load_from_path(&path);
        assert_eq!(loaded.len(), OFFSET_MEMORY_CAPACITY);
        let rec = loaded.peek(&k0).expect("k0 must survive round-trip");
        assert!((rec.offset_secs - (-5.5)).abs() < 1e-6);
        assert_eq!(rec.source, OffsetSource::SponsorBlock);

        // 非法超限文件与损坏 JSON 必须安全降级为空
        let corrupt = dir.join("corrupt.json");
        fs::write(&corrupt, b"{not valid json").unwrap();
        assert!(OffsetMemoryStore::load_from_path(&corrupt).is_empty());

        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&corrupt);
        let _ = fs::remove_dir(&dir);
    }
}
