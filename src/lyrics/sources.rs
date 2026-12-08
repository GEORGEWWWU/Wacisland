use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::config::LyricSource;
use crate::lyrics::http::{http_get, http_post, url_encode};
use crate::lyrics::lrc::{
    attach_translations, evaluate_lyric_quality, has_word_by_word_data, parse_lrc,
    parse_netease_yrc, parse_qq_yrc, unescape_lrc_entities, LyricLine,
};
use crate::lyrics::scoring::{parse_cn_interval_secs, score_candidate, CandidateMeta, TrackQuery};

#[derive(Debug, Clone)]
pub struct SourceMatch {
    pub source: LyricSource,
    pub score: i32,
    pub lines: Vec<LyricLine>,
    pub duration_secs: Option<f64>,
    pub matched_title: String,
    pub matched_artist: String,
}

pub fn fetch_from_source(
    source: LyricSource,
    query: &TrackQuery,
    want_wbw: bool,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<SourceMatch> {
    if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
        return None;
    }
    match source {
        LyricSource::QqMusic => fetch_qq_music(query, want_wbw, cancel, deadline),
        LyricSource::Netease => fetch_netease(query, want_wbw, cancel, deadline),
        LyricSource::LrcLib => fetch_lrclib(query, cancel, deadline),
        LyricSource::Kugou => fetch_kugou(query, cancel, deadline),
        LyricSource::Kuwo => fetch_kuwo(query, cancel, deadline),
    }
}

/// 產生簡體化搜尋關鍵字清單（中國曲庫專用），複用 `TrackQuery` 預快取簡體欄位，
/// 融合 `v0.6.0` 括號去噪與主歌手擷取，頻道名不污染關鍵字，同時納入 `alt_pair` 並去重（最多 4 組）。
fn search_keywords_cn(query: &TrackQuery) -> Vec<String> {
    let mut keys: Vec<String> = Vec::with_capacity(4);
    fn push_unique(keys: &mut Vec<String>, kw: String) {
        let trimmed = kw.trim();
        if trimmed.is_empty() || keys.len() >= 4 {
            return;
        }
        if !keys.iter().any(|k| k.eq_ignore_ascii_case(trimmed)) {
            keys.push(trimmed.to_string());
        }
    }

    let clean_kw_title = |raw: &str| -> String {
        let stripped = strip_search_noise(raw);
        if stripped.is_empty() {
            raw.trim().to_string()
        } else {
            stripped
        }
    };
    fn primary_artist_of(raw: &str) -> &str {
        raw.split(['/', ',', '、', '&'])
            .next()
            .map(str::trim)
            .unwrap_or("")
    }

    let title_cn = clean_kw_title(query.simplified_title());
    let artist_cn = primary_artist_of(query.simplified_artist());

    if !title_cn.is_empty() {
        if !artist_cn.is_empty() && !query.artist_is_channel {
            push_unique(&mut keys, format!("{title_cn} {artist_cn}"));
        } else {
            push_unique(&mut keys, title_cn.clone());
        }
    }

    // 先納入含歌手的反序／備援配對，再納入純歌名軟備援（最多 4 組）
    for want_artist in [true, false] {
        for (alt_t_raw, alt_a_raw) in query.alt_simplified_pairs() {
            if keys.len() >= 4 { return keys; }
            let alt_a = primary_artist_of(alt_a_raw);
            if (!alt_a.is_empty()) != want_artist { continue; }
            let alt_t = clean_kw_title(alt_t_raw);
            if !alt_t.is_empty() {
                push_unique(&mut keys, if want_artist { format!("{alt_t} {alt_a}") } else { alt_t });
            }
        }
    }

    if query.is_browser && keys.len() < 4 && !title_cn.is_empty() {
        push_unique(&mut keys, title_cn);
    }
    if query.is_browser {
        for (alt_t_raw, _) in query.alt_simplified_pairs() {
            if keys.len() >= 4 {
                break;
            }
            let alt_t = clean_kw_title(alt_t_raw);
            if !alt_t.is_empty() {
                push_unique(&mut keys, alt_t);
            }
        }
    }

    keys
}

fn strip_search_noise(s: &str) -> String {
    let (mut out, mut depth, mut space) = (String::with_capacity(s.len()), 0u32, false);
    for ch in s.chars() {
        match ch {
            '(' | '（' | '[' | '【' | '《' => depth += 1,
            ')' | '）' | ']' | '】' | '》' => depth = depth.saturating_sub(1),
            _ if depth == 0 && ch.is_whitespace() => space = !out.is_empty(),
            _ if depth == 0 => {
                if space { out.push(' '); space = false; }
                out.push(ch);
            }
            _ => {}
        }
    }
    out
}

fn finish_match_lines(
    source: LyricSource,
    meta_score: i32,
    lines: Vec<LyricLine>,
    duration_secs: Option<f64>,
    matched_title: String,
    matched_artist: String,
) -> Option<SourceMatch> {
    let quality = evaluate_lyric_quality(&lines)?;
    let wbw_bonus = if has_word_by_word_data(&lines) { 4 } else { 0 };
    let fallback_dur = lines.last().map(|l| l.time_secs + 5.0);
    Some(SourceMatch {
        source,
        score: meta_score + quality + wbw_bonus,
        lines,
        duration_secs: duration_secs.filter(|&d| d > 1.0).or(fallback_dur),
        matched_title,
        matched_artist,
    })
}

fn finish_match(
    source: LyricSource,
    meta_score: i32,
    raw_lrc: &str,
    duration_secs: Option<f64>,
    matched_title: String,
    matched_artist: String,
) -> Option<SourceMatch> {
    let lines = parse_lrc(raw_lrc);
    finish_match_lines(
        source,
        meta_score,
        lines,
        duration_secs,
        matched_title,
        matched_artist,
    )
}

// ---------------------------------------------------------------------------
// Source 1: QQ Music (vkeys fast metadata search + YRC/LRC with c.y.qq.com fallback)
// ---------------------------------------------------------------------------
fn fetch_qq_music(
    query: &TrackQuery,
    want_wbw: bool,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<SourceMatch> {
    struct QqPick {
        id: Option<i64>,
        mid: Option<String>,
        meta: CandidateMeta,
        score: i32,
    }

    let keywords = search_keywords_cn(query);
    let mut tried_mids: HashSet<String> = HashSet::new();
    let mut tried_ids: HashSet<i64> = HashSet::new();

    for kw in &keywords {
        if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
            break;
        }
        let mut picks: Vec<QqPick> = Vec::new();
        let word = url_encode(kw);

        // 1) Primary search: api.vkeys.cn QQ search (~100ms, includes album + interval duration)
        let vkeys_path = format!("/v2/music/tencent/search/song?word={word}");
        if let Some((200, body)) = http_get("api.vkeys.cn", &vkeys_path, "", cancel, deadline) {
            if let Ok(json) = serde_json::from_slice::<Value>(&body) {
                if let Some(list) = json.get("data").and_then(|v| v.as_array()) {
                    for item in list.iter().take(12) {
                        let title = item.get("song").and_then(|v| v.as_str()).unwrap_or("");
                        let artist = item.get("singer").and_then(|v| v.as_str()).unwrap_or("");
                        let album = item.get("album").and_then(|v| v.as_str()).unwrap_or("");
                        let duration_secs = item
                            .get("interval")
                            .and_then(|v| {
                                v.as_str()
                                    .and_then(parse_cn_interval_secs)
                                    .or_else(|| v.as_f64())
                            })
                            .filter(|&d| d > 1.0);
                        let meta = CandidateMeta {
                            title: title.to_string(),
                            artist: artist.to_string(),
                            album: album.to_string(),
                            duration_secs,
                        };
                        let Some(score) = score_candidate(query, &meta) else {
                            continue;
                        };
                        let id = item.get("id").and_then(|v| v.as_i64());
                        let mid = item
                            .get("mid")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        if id.is_none() && mid.is_none() {
                            continue;
                        }
                        picks.push(QqPick { id, mid, meta, score });
                    }
                }
            }
        }

        // 2) Fallback search: official c.y.qq.com smartbox (~150ms)
        if picks.is_empty() && !cancel.load(Ordering::Relaxed) && Instant::now() < deadline {
            let smart_path =
                format!("/splcloud/fcgi-bin/smartbox_new.fcg?key={word}&format=json&utf8=1");
            if let Some((200, body)) = http_get(
                "c.y.qq.com",
                &smart_path,
                "Referer: https://y.qq.com/\r\n",
                cancel,
                deadline,
            ) {
                if let Ok(json) = serde_json::from_slice::<Value>(&body) {
                    if let Some(items) = json
                        .pointer("/data/song/itemlist")
                        .and_then(|v| v.as_array())
                    {
                        for item in items {
                            let title = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                            let artist = item.get("singer").and_then(|v| v.as_str()).unwrap_or("");
                            let meta = CandidateMeta {
                                title: title.to_string(),
                                artist: artist.to_string(),
                                album: String::new(),
                                duration_secs: None,
                            };
                            let Some(score) = score_candidate(query, &meta) else {
                                continue;
                            };
                            let mid = item
                                .get("mid")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty())
                                .map(str::to_string);
                            let id = item.get("id").and_then(|v| {
                                v.as_str()
                                    .and_then(|s| s.parse::<i64>().ok())
                                    .or_else(|| v.as_i64())
                            });
                            if mid.is_none() && id.is_none() {
                                continue;
                            }
                            picks.push(QqPick { id, mid, meta, score });
                        }
                    }
                }
            }
        }

        if picks.is_empty() {
            continue;
        }

        picks.sort_by_key(|p| std::cmp::Reverse(p.score));
        let mut deduped: Vec<QqPick> = Vec::with_capacity(picks.len().min(3));
        for p in picks {
            let seen_mid = p.mid.as_ref().is_some_and(|m| tried_mids.contains(m));
            let seen_id = p.id.is_some_and(|i| tried_ids.contains(&i));
            if seen_mid || seen_id {
                continue;
            }
            if let Some(ref m) = p.mid {
                tried_mids.insert(m.clone());
            }
            if let Some(i) = p.id {
                tried_ids.insert(i);
            }
            deduped.push(p);
            if deduped.len() >= 3 {
                break;
            }
        }

        for picked in deduped {
            if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
                return None;
            }

            // 3) When word-by-word is enabled, fetch vkeys QQ lyric API first (~300ms):
            //    returns BOTH word-by-word `yrc` and standard `lrc` in a single round-trip!
            if want_wbw && !cancel.load(Ordering::Relaxed) && Instant::now() < deadline {
                let vkeys_path = if let Some(ref mid) = picked.mid {
                    Some(format!("/v2/music/tencent/lyric?mid={}", url_encode(mid)))
                } else {
                    picked.id.map(|id| format!("/v2/music/tencent/lyric?id={id}"))
                };
                if let Some(path) = vkeys_path {
                    if let Some((200, body)) = http_get("api.vkeys.cn", &path, "", cancel, deadline)
                    {
                        if let Ok(json) = serde_json::from_slice::<Value>(&body) {
                            let raw_trans = json
                                .pointer("/data/trans")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            if let Some(raw_yrc) = json.pointer("/data/yrc").and_then(|v| v.as_str())
                            {
                                let mut yrc_lines = parse_qq_yrc(raw_yrc);
                                if has_word_by_word_data(&yrc_lines) {
                                    if !raw_trans.is_empty() {
                                        attach_translations(&mut yrc_lines, raw_trans);
                                    }
                                    if let Some(res) = finish_match_lines(
                                        LyricSource::QqMusic,
                                        picked.score,
                                        yrc_lines,
                                        picked.meta.duration_secs,
                                        picked.meta.title.clone(),
                                        picked.meta.artist.clone(),
                                    ) {
                                        return Some(res);
                                    }
                                }
                            }
                            if let Some(raw_lrc) = json.pointer("/data/lrc").and_then(|v| v.as_str())
                            {
                                let mut lines = parse_lrc(raw_lrc);
                                if !raw_trans.is_empty() {
                                    attach_translations(&mut lines, raw_trans);
                                }
                                if let Some(res) = finish_match_lines(
                                    LyricSource::QqMusic,
                                    picked.score,
                                    lines,
                                    picked.meta.duration_secs,
                                    picked.meta.title.clone(),
                                    picked.meta.artist.clone(),
                                ) {
                                    return Some(res);
                                }
                            }
                        }
                    }
                }
            }

            // 4) Official c.y.qq.com LRC (~140ms)
            if let Some(ref mid) = picked.mid {
                let lrc_path = format!(
                    "/lyric/fcgi-bin/fcg_query_lyric_new.fcg?songmid={}&format=json&nobase64=1",
                    url_encode(mid)
                );
                if let Some((200, body)) = http_get(
                    "c.y.qq.com",
                    &lrc_path,
                    "Referer: https://y.qq.com/\r\n",
                    cancel,
                    deadline,
                ) {
                    if let Ok(json) = serde_json::from_slice::<Value>(&body) {
                        let raw_trans = json.get("trans").and_then(|v| v.as_str()).unwrap_or("");
                        if let Some(raw_lrc) = json.get("lyric").and_then(|v| v.as_str()) {
                            let mut lines = parse_lrc(raw_lrc);
                            if !raw_trans.is_empty() {
                                attach_translations(&mut lines, raw_trans);
                            }
                            if let Some(res) = finish_match_lines(
                                LyricSource::QqMusic,
                                picked.score,
                                lines,
                                picked.meta.duration_secs,
                                picked.meta.title.clone(),
                                picked.meta.artist.clone(),
                            ) {
                                return Some(res);
                            }
                        }
                    }
                }
            }

            // 5) Fallback lyric fetch via vkeys QQ lyric API (when want_wbw was false)
            if !want_wbw {
                if let Some(id) = picked.id {
                    if !cancel.load(Ordering::Relaxed) && Instant::now() < deadline {
                        let path = format!("/v2/music/tencent/lyric?id={id}");
                        if let Some((200, body)) =
                            http_get("api.vkeys.cn", &path, "", cancel, deadline)
                        {
                            if let Ok(json) = serde_json::from_slice::<Value>(&body) {
                                if let Some(raw_lrc) =
                                    json.pointer("/data/lrc").and_then(|v| v.as_str())
                                {
                                    if let Some(res) = finish_match(
                                        LyricSource::QqMusic,
                                        picked.score,
                                        raw_lrc,
                                        picked.meta.duration_secs,
                                        picked.meta.title,
                                        picked.meta.artist,
                                    ) {
                                        return Some(res);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    None
}

// ---------------------------------------------------------------------------
// Source 2: NetEase Cloud Music (official search + official YRC/LRC, with vkeys fallback)
// ---------------------------------------------------------------------------
fn fetch_netease(
    query: &TrackQuery,
    want_wbw: bool,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<SourceMatch> {
    let fake_ip = pseudo_cn_ip();
    let headers = format!(
        "Content-Type: application/x-www-form-urlencoded\r\nReferer: https://music.163.com/\r\nX-Real-IP: {fake_ip}\r\n"
    );

    struct NePick {
        id: i64,
        meta: CandidateMeta,
        score: i32,
    }

    let keywords = search_keywords_cn(query);
    let lyric_headers = format!("Referer: https://music.163.com/\r\nX-Real-IP: {fake_ip}\r\n");
    let mut tried_ids: HashSet<i64> = HashSet::new();

    for kw in &keywords {
        if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
            break;
        }
        let mut picks: Vec<NePick> = Vec::new();
        let word = url_encode(kw);
        let form = format!("s={word}&type=1&limit=15&offset=0");

        // 1) Official NetEase web search (~200-250ms, includes duration ms + album)
        if let Some((200, body)) = http_post(
            "music.163.com",
            "/api/search/get/web",
            &headers,
            form.as_bytes(),
            cancel,
            deadline,
        ) {
            if let Ok(json) = serde_json::from_slice::<Value>(&body) {
                if let Some(songs) = json.pointer("/result/songs").and_then(|v| v.as_array()) {
                    for song in songs {
                        let Some(id) = song.get("id").and_then(|v| v.as_i64()) else {
                            continue;
                        };
                        let title = song.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        let artist = extract_netease_artists(song);
                        let album = song
                            .pointer("/album/name")
                            .or_else(|| song.pointer("/al/name"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        let duration_secs = song
                            .get("duration")
                            .or_else(|| song.get("dt"))
                            .and_then(|v| v.as_f64())
                            .map(|ms| ms / 1000.0)
                            .filter(|&d| d > 1.0);
                        let meta = CandidateMeta {
                            title: title.to_string(),
                            artist,
                            album: album.to_string(),
                            duration_secs,
                        };
                        let Some(score) = score_candidate(query, &meta) else {
                            continue;
                        };
                        picks.push(NePick { id, meta, score });
                    }
                }
            }
        }

        // 2) Fallback search via vkeys NetEase (in case official search returns anti-bot encrypted payload)
        if picks.is_empty() && !cancel.load(Ordering::Relaxed) && Instant::now() < deadline {
            let path = format!("/v2/music/netease?word={word}");
            if let Some((200, body)) = http_get("api.vkeys.cn", &path, "", cancel, deadline) {
                if let Ok(json) = serde_json::from_slice::<Value>(&body) {
                    if let Some(list) = json.get("data").and_then(|v| v.as_array()) {
                        for item in list.iter().take(12) {
                            let Some(id) = item.get("id").and_then(|v| v.as_i64()) else {
                                continue;
                            };
                            let title = item.get("song").and_then(|v| v.as_str()).unwrap_or("");
                            let artist = item.get("singer").and_then(|v| v.as_str()).unwrap_or("");
                            let album = item.get("album").and_then(|v| v.as_str()).unwrap_or("");
                            let meta = CandidateMeta {
                                title: title.to_string(),
                                artist: artist.to_string(),
                                album: album.to_string(),
                                duration_secs: None,
                            };
                            let Some(score) = score_candidate(query, &meta) else {
                                continue;
                            };
                            picks.push(NePick { id, meta, score });
                        }
                    }
                }
            }
        }

        if picks.is_empty() {
            continue;
        }

        picks.sort_by_key(|p| std::cmp::Reverse(p.score));
        let mut deduped: Vec<NePick> = Vec::with_capacity(picks.len().min(3));
        for p in picks {
            if tried_ids.insert(p.id) {
                deduped.push(p);
                if deduped.len() >= 3 {
                    break;
                }
            }
        }

        for picked in deduped {
            if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
                return None;
            }

            // 3) Fetch lyric via official NetEase lyric API (~60ms; yv=1 requests word-by-word YRC inline!)
            let lyric_path = if want_wbw {
                format!("/api/song/lyric?id={}&lv=-1&kv=-1&tv=-1&yv=1", picked.id)
            } else {
                format!("/api/song/lyric?id={}&lv=-1&kv=-1&tv=-1", picked.id)
            };
            if let Some((200, body)) =
                http_get("music.163.com", &lyric_path, &lyric_headers, cancel, deadline)
            {
                if let Ok(json) = serde_json::from_slice::<Value>(&body) {
                    let raw_trans = json
                        .pointer("/tlyric/lyric")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if want_wbw {
                        if let Some(raw_yrc) = json.pointer("/yrc/lyric").and_then(|v| v.as_str()) {
                            let mut yrc_lines = parse_netease_yrc(raw_yrc);
                            if has_word_by_word_data(&yrc_lines) {
                                if !raw_trans.is_empty() {
                                    attach_translations(&mut yrc_lines, raw_trans);
                                }
                                if let Some(res) = finish_match_lines(
                                    LyricSource::Netease,
                                    picked.score,
                                    yrc_lines,
                                    picked.meta.duration_secs,
                                    picked.meta.title.clone(),
                                    picked.meta.artist.clone(),
                                ) {
                                    return Some(res);
                                }
                            }
                        }
                    }
                    if let Some(raw_lrc) = json.pointer("/lrc/lyric").and_then(|v| v.as_str()) {
                        let mut lines = parse_lrc(raw_lrc);
                        if !raw_trans.is_empty() {
                            attach_translations(&mut lines, raw_trans);
                        }
                        if let Some(res) = finish_match_lines(
                            LyricSource::Netease,
                            picked.score,
                            lines,
                            picked.meta.duration_secs,
                            picked.meta.title.clone(),
                            picked.meta.artist.clone(),
                        ) {
                            return Some(res);
                        }
                    }
                }
            }

            // 4) Fallback lyric fetch via vkeys NetEase lyric API
            if !cancel.load(Ordering::Relaxed) && Instant::now() < deadline {
                let path = format!("/v2/music/netease/lyric?id={}", picked.id);
                if let Some((200, body)) = http_get("api.vkeys.cn", &path, "", cancel, deadline) {
                    if let Ok(json) = serde_json::from_slice::<Value>(&body) {
                        let raw_trans = json
                            .pointer("/data/trans")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if want_wbw {
                            if let Some(raw_yrc) =
                                json.pointer("/data/yrc").and_then(|v| v.as_str())
                            {
                                let mut yrc_lines = parse_netease_yrc(raw_yrc);
                                if has_word_by_word_data(&yrc_lines) {
                                    if !raw_trans.is_empty() {
                                        attach_translations(&mut yrc_lines, raw_trans);
                                    }
                                    if let Some(res) = finish_match_lines(
                                        LyricSource::Netease,
                                        picked.score,
                                        yrc_lines,
                                        picked.meta.duration_secs,
                                        picked.meta.title.clone(),
                                        picked.meta.artist.clone(),
                                    ) {
                                        return Some(res);
                                    }
                                }
                            }
                        }
                        let raw_lrc = json
                            .pointer("/data/lrc")
                            .or_else(|| json.pointer("/data/rc"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if !raw_lrc.is_empty() {
                            let mut lines = parse_lrc(raw_lrc);
                            if !raw_trans.is_empty() {
                                attach_translations(&mut lines, raw_trans);
                            }
                            if let Some(res) = finish_match_lines(
                                LyricSource::Netease,
                                picked.score,
                                lines,
                                picked.meta.duration_secs,
                                picked.meta.title,
                                picked.meta.artist,
                            ) {
                                return Some(res);
                            }
                        }
                    }
                }
            }
        }
    }

    None
}

fn extract_netease_artists(song: &Value) -> String {
    let arr = song
        .get("artists")
        .or_else(|| song.get("ar"))
        .and_then(|v| v.as_array());
    let Some(arr) = arr else {
        return String::new();
    };
    let names: Vec<&str> = arr
        .iter()
        .filter_map(|a| a.get("name").and_then(|v| v.as_str()))
        .collect();
    names.join(" / ")
}

fn pseudo_cn_ip() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(12345);
    let b = ((nanos >> 4) % 200) + 20;
    let c = ((nanos >> 12) % 200) + 20;
    let d = ((nanos >> 20) % 200) + 20;
    format!("114.{b}.{c}.{d}")
}

// ---------------------------------------------------------------------------
// Source 3: LRCLIB (single round-trip search with syncedLyrics inline!)
// ---------------------------------------------------------------------------
fn build_lrclib_search_paths(query: &TrackQuery) -> Vec<String> {
    let mut paths: Vec<String> = Vec::with_capacity(5);
    fn push_unique(paths: &mut Vec<String>, path: String) {
        if paths.len() < 5 && !paths.contains(&path) {
            paths.push(path);
        }
    }

    let use_strict = !query.clean_artist.is_empty() && !query.artist_is_channel;
    if use_strict {
        push_unique(&mut paths, format!("/api/search?track_name={}&artist_name={}", url_encode(&query.clean_title), url_encode(&query.clean_artist)));
    } else if !query.clean_title.is_empty() {
        push_unique(&mut paths, format!("/api/search?q={}", url_encode(&query.clean_title)));
    }

    // 納入 alt_pairs（先含歌手的精準反序配對，再純歌名軟備援）
    for want_artist in [true, false] {
        for (alt_t, alt_a) in &query.alt_pairs {
            if paths.len() >= 5 { return paths; }
            if !alt_t.is_empty() && (!alt_a.is_empty()) == want_artist {
                let p = if want_artist {
                    format!("/api/search?track_name={}&artist_name={}", url_encode(alt_t), url_encode(alt_a))
                } else {
                    format!("/api/search?q={}", url_encode(alt_t))
                };
                push_unique(&mut paths, p);
            }
        }
    }

    // 嚴格欄位查不到時，退回寬鬆關鍵字查詢
    if paths.len() < 5 && use_strict && !query.clean_title.is_empty() {
        push_unique(&mut paths, format!("/api/search?q={}", url_encode(&query.clean_title)));
    }
    for (alt_t, alt_a) in &query.alt_pairs {
        if paths.len() >= 5 { return paths; }
        if !alt_t.is_empty() && !alt_a.is_empty() {
            push_unique(&mut paths, format!("/api/search?q={}", url_encode(alt_t)));
        }
    }

    // 繁體歌名未命中時，再以預快取的簡體歌名補查
    let simp_title = query.simplified_title();
    if paths.len() < 5 && !simp_title.is_empty() && simp_title != query.clean_title {
        push_unique(&mut paths, format!("/api/search?q={}", url_encode(simp_title)));
    }
    for (alt_simp_t, _) in query.alt_simplified_pairs() {
        if paths.len() >= 5 { break; }
        if !alt_simp_t.is_empty() {
            push_unique(&mut paths, format!("/api/search?q={}", url_encode(alt_simp_t)));
        }
    }

    paths
}

fn fetch_lrclib(
    query: &TrackQuery,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<SourceMatch> {
    for path in build_lrclib_search_paths(query) {
        if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
            break;
        }
        if let Some(hit) = query_lrclib_path(&path, query, cancel, deadline) {
            return Some(hit);
        }
    }
    None
}

fn query_lrclib_path(
    path: &str,
    query: &TrackQuery,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<SourceMatch> {
    let (200, body) = http_get("lrclib.net", path, "", cancel, deadline)? else {
        return None;
    };
    let list = serde_json::from_slice::<Value>(&body).ok()?;
    let items = list.as_array()?;

    let mut best: Option<SourceMatch> = None;
    for item in items.iter().take(20) {
        let synced = item
            .get("syncedLyrics")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if synced.trim().is_empty() {
            continue;
        }
        let title = item.get("trackName").and_then(|v| v.as_str()).unwrap_or("");
        let artist = item.get("artistName").and_then(|v| v.as_str()).unwrap_or("");
        let album = item.get("albumName").and_then(|v| v.as_str()).unwrap_or("");
        let duration_secs = item
            .get("duration")
            .and_then(|v| v.as_f64())
            .filter(|&d| d > 1.0);
        let meta = CandidateMeta {
            title: title.to_string(),
            artist: artist.to_string(),
            album: album.to_string(),
            duration_secs,
        };
        let Some(meta_score) = score_candidate(query, &meta) else {
            continue;
        };
        if let Some(candidate) = finish_match(
            LyricSource::LrcLib,
            meta_score,
            synced,
            duration_secs,
            meta.title,
            meta.artist,
        ) {
            if best.as_ref().is_none_or(|b| candidate.score > b.score) {
                best = Some(candidate);
            }
        }
    }

    best
}

// ---------------------------------------------------------------------------
// Source 4 (Fallback / Manual): KuGou Music (songsearch.kugou.com + lyrics.kugou.com)
// ---------------------------------------------------------------------------
fn fetch_kugou(
    query: &TrackQuery,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<SourceMatch> {
    let mut tried_hashes: HashSet<String> = HashSet::new();

    for kw in search_keywords_cn(query) {
        if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
            break;
        }
        let word = url_encode(&kw);
        let search_path = format!(
            "/song_search_v2?keyword={word}&page=1&pagesize=10&platform=WebFilter"
        );
        let Some((200, body)) = http_get("songsearch.kugou.com", &search_path, "", cancel, deadline)
        else {
            continue;
        };
        let Ok(json) = serde_json::from_slice::<Value>(&body) else {
            continue;
        };
        let Some(list) = json.pointer("/data/lists").and_then(|v| v.as_array()) else {
            continue;
        };

        let mut ranked: Vec<(i32, String, Option<f64>, String, String)> = Vec::new();
        for item in list.iter().take(10) {
            let hash = item
                .get("FileHash")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if hash.is_empty() {
                continue;
            }
            let title = strip_em_tags(item.get("SongName").and_then(|v| v.as_str()).unwrap_or(""));
            let artist = strip_em_tags(item.get("SingerName").and_then(|v| v.as_str()).unwrap_or(""));
            let album = strip_em_tags(item.get("AlbumName").and_then(|v| v.as_str()).unwrap_or(""));
            let duration_secs = item
                .get("Duration")
                .and_then(|v| v.as_f64())
                .filter(|&d| d > 1.0);
            let meta = CandidateMeta {
                title: title.clone(),
                artist: artist.clone(),
                album,
                duration_secs,
            };
            let Some(score) = score_candidate(query, &meta) else {
                continue;
            };
            ranked.push((score, hash.to_string(), duration_secs, title, artist));
        }
        ranked.sort_by_key(|r| std::cmp::Reverse(r.0));

        let mut tried_this_kw = 0usize;
        for (meta_score, hash, duration_secs, title, artist) in ranked {
            if tried_this_kw >= 3 {
                break;
            }
            if !tried_hashes.insert(hash.clone()) {
                continue;
            }
            tried_this_kw += 1;

            if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
                return None;
            }
            let dur_ms = duration_secs.map(|d| (d * 1000.0).round() as u64).unwrap_or(0);
            let cand_path = format!(
                "/search?ver=1&man=yes&client=pc&hash={}&duration={}",
                url_encode(&hash),
                dur_ms
            );
            let Some((200, cand_body)) =
                http_get("lyrics.kugou.com", &cand_path, "", cancel, deadline)
            else {
                continue;
            };
            let Ok(cand_json) = serde_json::from_slice::<Value>(&cand_body) else {
                continue;
            };
            let Some(first_cand) = cand_json
                .get("candidates")
                .and_then(|v| v.as_array())
                .and_then(|arr| arr.first())
            else {
                continue;
            };
            let id = first_cand
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let accesskey = first_cand
                .get("accesskey")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if id.is_empty() || accesskey.is_empty() {
                continue;
            }
            let dl_path = format!(
                "/download?ver=1&client=pc&id={}&accesskey={}&fmt=lrc&charset=utf8",
                url_encode(id),
                url_encode(accesskey)
            );
            let Some((200, dl_body)) = http_get("lyrics.kugou.com", &dl_path, "", cancel, deadline)
            else {
                continue;
            };
            let Ok(dl_json) = serde_json::from_slice::<Value>(&dl_body) else {
                continue;
            };
            let Some(b64) = dl_json.get("content").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(raw_lrc) = decode_base64_utf8(b64) else {
                continue;
            };
            if let Some(matched) = finish_match(
                LyricSource::Kugou,
                meta_score,
                &raw_lrc,
                duration_secs,
                title,
                artist,
            ) {
                return Some(matched);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Source 5 (Fallback / Manual): KuWo Music (search.kuwo.cn + m.kuwo.cn)
// ---------------------------------------------------------------------------
fn fetch_kuwo(
    query: &TrackQuery,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<SourceMatch> {
    let mut tried_rids: HashSet<String> = HashSet::new();

    for kw in search_keywords_cn(query) {
        if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
            break;
        }
        let word = url_encode(&kw);
        let search_path = format!(
            "/r.s?all={word}&ft=music&client=kt&pn=0&rn=10&rformat=json&encoding=utf8&vipver=1&show_copyright_off=1&mobi=1"
        );
        let Some((200, body)) = http_get("search.kuwo.cn", &search_path, "", cancel, deadline)
        else {
            continue;
        };
        let normalized = normalize_single_quoted_json(&String::from_utf8_lossy(&body));
        let Ok(json) = serde_json::from_str::<Value>(&normalized) else {
            continue;
        };
        let Some(list) = json.get("abslist").and_then(|v| v.as_array()) else {
            continue;
        };

        let mut ranked: Vec<(i32, String, Option<f64>, String, String)> = Vec::new();
        for item in list.iter().take(10) {
            let raw_rid = item
                .get("MUSICRID")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let rid = raw_rid.strip_prefix("MUSIC_").unwrap_or(raw_rid).trim();
            if rid.is_empty() || !rid.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let title = decode_basic_entities(
                item.get("SONGNAME")
                    .or_else(|| item.get("NAME"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(""),
            );
            let artist = decode_kuwo_artist(
                item.get("ARTIST")
                    .and_then(|v| v.as_str())
                    .unwrap_or(""),
            );
            let album = decode_basic_entities(
                item.get("ALBUM").and_then(|v| v.as_str()).unwrap_or(""),
            );
            let duration_secs = item
                .get("DURATION")
                .and_then(|v| {
                    v.as_f64()
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
                })
                .filter(|&d| d > 1.0);
            let meta = CandidateMeta {
                title: title.clone(),
                artist: artist.clone(),
                album,
                duration_secs,
            };
            let Some(score) = score_candidate(query, &meta) else {
                continue;
            };
            ranked.push((score, rid.to_string(), duration_secs, title, artist));
        }
        ranked.sort_by_key(|r| std::cmp::Reverse(r.0));

        let mut tried_this_kw = 0usize;
        for (meta_score, rid, duration_secs, title, artist) in ranked {
            if tried_this_kw >= 3 {
                break;
            }
            if !tried_rids.insert(rid.clone()) {
                continue;
            }
            tried_this_kw += 1;

            if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
                return None;
            }
            let lrc_path = format!("/newh5/singles/songinfoandlrc?musicId={rid}&httpsStatus=1");
            let Some((200, lrc_body)) = http_get("m.kuwo.cn", &lrc_path, "", cancel, deadline) else {
                continue;
            };
            let Ok(lrc_json) = serde_json::from_slice::<Value>(&lrc_body) else {
                continue;
            };
            let Some(lrclist) = lrc_json.pointer("/data/lrclist").and_then(|v| v.as_array()) else {
                continue;
            };
            let mut raw_entries: Vec<(f64, String)> = Vec::with_capacity(lrclist.len());
            for row in lrclist {
                let Some(t_secs) = row
                    .get("time")
                    .and_then(|v| {
                        v.as_f64()
                            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
                    })
                    .filter(|t| t.is_finite() && *t >= 0.0)
                else {
                    continue;
                };
                let text = clean_lyric_body(&decode_basic_entities(
                    row.get("lineLyric")
                        .and_then(|v| v.as_str())
                        .unwrap_or(""),
                ));
                raw_entries.push((t_secs, text));
            }
            // 與標準 LRC 共用後處理管線：先排序再計算顯式間奏，並保留同時間雙語首行原文
            let lines = finalize_lyric_lines(raw_entries);
            let Some(quality) = evaluate_lyric_quality(&lines) else {
                continue;
            };
            let api_dur = lrc_json
                .pointer("/data/songinfo/duration")
                .and_then(|v| {
                    v.as_f64()
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
                })
                .filter(|&d| d > 1.0);
            let fallback_dur = lines.last().map(|l| l.time_secs + 5.0);
            return Some(SourceMatch {
                source: LyricSource::Kuwo,
                score: meta_score + quality,
                lines,
                duration_secs: duration_secs.or(api_dur).or(fallback_dur),
                matched_title: title,
                matched_artist: artist,
            });
        }
    }
    None
}

fn strip_em_tags(s: &str) -> String {
    s.replace("<em>", "")
        .replace("</em>", "")
        .replace("<EM>", "")
        .replace("</EM>", "")
        .trim()
        .to_string()
}

fn clean_lyric_body(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn finalize_lyric_lines(mut raw_entries: Vec<(f64, String)>) -> Vec<LyricLine> {
    raw_entries.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut lines: Vec<LyricLine> = Vec::with_capacity(raw_entries.len());
    let mut saw_blank_gap = false;
    for (time_secs, text) in raw_entries {
        if !time_secs.is_finite() || time_secs < 0.0 {
            continue;
        }
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed == "//" {
            if !lines.is_empty() {
                saw_blank_gap = true;
            }
            continue;
        }
        if let Some(prev) = lines.last_mut() {
            if (time_secs - prev.time_secs).abs() < 0.005 {
                saw_blank_gap = false;
                continue;
            }
            if saw_blank_gap && (time_secs - prev.time_secs) >= 4.5 {
                prev.explicit_interlude_after = true;
            }
        }
        saw_blank_gap = false;
        lines.push(LyricLine {
            time_secs,
            text: trimmed.to_string(),
            explicit_interlude_after: false,
            words: Vec::new(),
            translation: None,
        });
    }
    lines
}

fn decode_basic_entities(s: &str) -> String {
    unescape_lrc_entities(s)
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .trim()
        .to_string()
}

/// 酷我歌手欄位先還原 HTML entity（避免先替換 `&` 撕裂 `&amp;` / `&#39;`），再處理多歌手分隔符。
fn decode_kuwo_artist(raw: &str) -> String {
    let decoded = decode_basic_entities(raw);
    if !decoded.contains('&') {
        return decoded;
    }
    decoded
        .split('&')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" / ")
}

/// Converts KuWo's single-quoted JS-object response into valid RFC 8259 JSON,
/// tracking double-quoted strings so apostrophes like `"Don't"` stay intact.
fn normalize_single_quoted_json(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 64);
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for ch in raw.chars() {
        if in_single {
            if escaped {
                match ch {
                    '\'' => out.push('\''),
                    '"' => out.push_str("\\\""),
                    '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't' | 'u' => {
                        out.push('\\');
                        out.push(ch);
                    }
                    other => out.push(other),
                }
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '\'' {
                in_single = false;
                out.push('"');
            } else if ch == '"' {
                out.push_str("\\\"");
            } else if (ch as u32) < 0x20 {
                out.push(' ');
            } else {
                out.push(ch);
            }
        } else if in_double {
            if escaped {
                out.push('\\');
                out.push(ch);
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
                out.push('"');
            } else if (ch as u32) < 0x20 {
                out.push(' ');
            } else {
                out.push(ch);
            }
        } else if ch == '\'' {
            in_single = true;
            out.push('"');
        } else if ch == '"' {
            in_double = true;
            out.push('"');
        } else {
            out.push(ch);
        }
    }
    out
}

/// Minimal zero-dependency Base64 -> UTF-8 decoder (for KuGou LRC payloads).
fn decode_base64_utf8(input: &str) -> Option<String> {
    let mut buf = Vec::with_capacity(input.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return None,
        };
        acc = (acc << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            buf.push((acc >> bits) as u8);
        }
    }
    let text = String::from_utf8_lossy(&buf);
    Some(text.trim_start_matches('\u{feff}').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_base64_utf8_and_normalizes_kuwo_json() {
        assert_eq!(decode_base64_utf8("5Y2B5bm0").as_deref(), Some("十年"));
        let raw = "{'abslist':[{'MUSICRID':'MUSIC_123','NAME':'Rock \"N\" Roll','ARTIST':'A'}]}";
        let v: Value = serde_json::from_str(&normalize_single_quoted_json(raw)).unwrap();
        assert_eq!(v["abslist"][0]["MUSICRID"], "MUSIC_123");
        assert_eq!(v["abslist"][0]["NAME"], "Rock \"N\" Roll");

        // 雙引號內的單引號（如 Don't）不得被誤判為單引號字串開頭
        let double_quoted = r#"{"abslist":[{"NAME":"Don't Stop","DESC":"Say \"Hi\" 'ok'"}]}"#;
        let v2: Value = serde_json::from_str(&normalize_single_quoted_json(double_quoted)).unwrap();
        assert_eq!(v2["abslist"][0]["NAME"], "Don't Stop");
        assert_eq!(v2["abslist"][0]["DESC"], "Say \"Hi\" 'ok'");
    }

    #[test]
    fn decodes_kuwo_artist_entities_before_splitting_ampersand() {
        assert_eq!(decode_kuwo_artist("周杰伦&amp;费玉清"), "周杰伦 / 费玉清");
        assert_eq!(decode_kuwo_artist("Guns N&#39; Roses"), "Guns N' Roses");
        assert_eq!(decode_kuwo_artist("Simon &amp; Garfunkel"), "Simon / Garfunkel");
    }

    #[test]
    fn includes_alt_pair_in_cn_keywords_and_lrclib_paths() {
        let q_pipe = crate::lyrics::scoring::build_track_query_for_app(
            "chrome.exe",
            "薛之谦｜租购",
            "",
            "",
            258.0,
        );
        let cn_keys = search_keywords_cn(&q_pipe);
        assert!(cn_keys.iter().any(|k| k == "薛之谦 租购"));
        assert!(cn_keys.iter().any(|k| k == "租购 薛之谦"));

        let lrclib_paths = build_lrclib_search_paths(&q_pipe);
        assert!(lrclib_paths.iter().any(|p| p.contains("track_name=%E7%A7%9F%E8%B4%AD")));

        // 驗證 【】 與 〖〗 原樣翻唱標題的中國曲庫關鍵字與 LRCLIB 路徑皆納入純歌名「周旋」且不超過上限
        for raw_title in ["周旋（Hi-Res）【折原露露】", "周旋（Hi-Res）〖折原露露〗", "〖折原露露〗周旋"] {
            let q = crate::lyrics::scoring::build_track_query_for_app("chrome.exe", raw_title, "", "", 220.0);
            let keys = search_keywords_cn(&q);
            assert!(keys.len() <= 4 && keys.iter().any(|k| k == "周旋"), "{raw_title}: {keys:?}");
            let paths = build_lrclib_search_paths(&q);
            assert!(paths.len() <= 5 && paths.iter().any(|p| p == "/api/search?q=%E5%91%A8%E6%97%8B"), "{raw_title}: {paths:?}");
        }
    }

    #[test]
    fn kuwo_shared_finalize_sorts_before_marking_interlude() {
        // 故意亂序傳入：先放 30s、再放 10s 與 12s 空行，驗證排序後正確標記 10s 行間奏
        let lines = finalize_lyric_lines(vec![
            (30.0, clean_lyric_body("副歌\n第一句")),
            (10.0, clean_lyric_body("主歌第一句")),
            (12.0, String::new()),
            (10.0, clean_lyric_body("同時間譯文")),
        ]);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "主歌第一句");
        assert!(lines[0].explicit_interlude_after);
        assert_eq!(lines[1].text, "副歌 第一句");
    }

    #[test]
    #[ignore = "live network check for manual-only KuGou and KuWo sources"]
    fn live_kugou_and_kuwo_manual_sources() {
        use std::time::Duration;
        let cancel = AtomicBool::new(false);
        let q = crate::lyrics::scoring::build_track_query("十年", "陈奕迅", "黑白灰", 205.0);
        for src in [LyricSource::Kugou, LyricSource::Kuwo] {
            let t0 = Instant::now();
            let res = fetch_from_source(src, &q, false, &cancel, t0 + Duration::from_millis(2800));
            let ms = t0.elapsed().as_millis();
            let m = res.unwrap_or_else(|| panic!("{src:?} returned no synced lyrics ({ms}ms)"));
            eprintln!(
                "[LIVE] {} -> score={} lines={} dur={:?} elapsed={}ms matched='{} - {}' first='{}'",
                src.label_zh(),
                m.score,
                m.lines.len(),
                m.duration_secs,
                ms,
                m.matched_title,
                m.matched_artist,
                m.lines[0].text
            );
            assert!(m.lines.len() >= 10, "{src:?} too few lines");
            assert!(ms < 3000, "{src:?} too slow: {ms}ms");
        }
    }
}
