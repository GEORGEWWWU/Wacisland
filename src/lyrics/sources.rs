use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::config::LyricSource;
use crate::lyrics::http::{http_get, http_post, url_encode};
use crate::lyrics::lrc::{
    evaluate_lyric_quality, has_word_by_word_data, parse_lrc, parse_netease_yrc, parse_qq_yrc,
    LyricLine,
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

fn search_keyword(query: &TrackQuery) -> String {
    // Strip noisy parenthetical OST/subtitle tags & secondary featured artists for cleaner search recall,
    // while `score_candidate` still scores against the full original `query.clean_title` & `query.clean_artist`.
    let base_title = strip_search_noise(&query.clean_title);
    let title = if base_title.is_empty() {
        query.clean_title.as_str()
    } else {
        base_title.as_str()
    };
    let primary_artist = query
        .clean_artist
        .split(['/', ',', '、', '&'])
        .next()
        .map(str::trim)
        .unwrap_or("");
    if primary_artist.is_empty() {
        title.to_string()
    } else {
        format!("{title} {primary_artist}")
    }
}

fn strip_search_noise(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0u32;
    for ch in s.chars() {
        match ch {
            '(' | '（' | '[' | '【' | '《' => depth += 1,
            ')' | '）' | ']' | '】' | '》' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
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
    let word = url_encode(&search_keyword(query));

    struct QqPick {
        id: Option<i64>,
        mid: Option<String>,
        meta: CandidateMeta,
        score: i32,
    }

    let mut pick: Option<QqPick> = None;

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
                    if pick.as_ref().is_none_or(|p| score > p.score) {
                        pick = Some(QqPick { id, mid, meta, score });
                    }
                }
            }
        }
    }

    // 2) Fallback search: official c.y.qq.com smartbox (~150ms)
    if pick.is_none() && !cancel.load(Ordering::Relaxed) && Instant::now() < deadline {
        let smart_path = format!("/splcloud/fcgi-bin/smartbox_new.fcg?key={word}&format=json&utf8=1");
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
                        let id = item
                            .get("id")
                            .and_then(|v| v.as_str().and_then(|s| s.parse::<i64>().ok()).or_else(|| v.as_i64()));
                        if mid.is_none() && id.is_none() {
                            continue;
                        }
                        if pick.as_ref().is_none_or(|p| score > p.score) {
                            pick = Some(QqPick { id, mid, meta, score });
                        }
                    }
                }
            }
        }
    }

    let picked = pick?;

    // 3) When word-by-word is enabled, fetch vkeys QQ lyric API first (~300ms):
    //    returns BOTH word-by-word `yrc` and standard `lrc` in a single round-trip!
    if want_wbw && !cancel.load(Ordering::Relaxed) && Instant::now() < deadline {
        let vkeys_path = if let Some(ref mid) = picked.mid {
            Some(format!("/v2/music/tencent/lyric?mid={}", url_encode(mid)))
        } else {
            picked.id.map(|id| format!("/v2/music/tencent/lyric?id={id}"))
        };
        if let Some(path) = vkeys_path {
            if let Some((200, body)) = http_get("api.vkeys.cn", &path, "", cancel, deadline) {
                if let Ok(json) = serde_json::from_slice::<Value>(&body) {
                    if let Some(raw_yrc) = json.pointer("/data/yrc").and_then(|v| v.as_str()) {
                        let yrc_lines = parse_qq_yrc(raw_yrc);
                        if has_word_by_word_data(&yrc_lines) {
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
                    if let Some(raw_lrc) = json.pointer("/data/lrc").and_then(|v| v.as_str()) {
                        if let Some(res) = finish_match(
                            LyricSource::QqMusic,
                            picked.score,
                            raw_lrc,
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
                if let Some(raw_lrc) = json.get("lyric").and_then(|v| v.as_str()) {
                    if let Some(res) = finish_match(
                        LyricSource::QqMusic,
                        picked.score,
                        raw_lrc,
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
                if let Some((200, body)) = http_get("api.vkeys.cn", &path, "", cancel, deadline) {
                    if let Ok(json) = serde_json::from_slice::<Value>(&body) {
                        if let Some(raw_lrc) = json.pointer("/data/lrc").and_then(|v| v.as_str()) {
                            return finish_match(
                                LyricSource::QqMusic,
                                picked.score,
                                raw_lrc,
                                picked.meta.duration_secs,
                                picked.meta.title,
                                picked.meta.artist,
                            );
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
    let word = url_encode(&search_keyword(query));
    let fake_ip = pseudo_cn_ip();
    let headers = format!(
        "Content-Type: application/x-www-form-urlencoded\r\nReferer: https://music.163.com/\r\nX-Real-IP: {fake_ip}\r\n"
    );
    let form = format!("s={word}&type=1&limit=15&offset=0");

    struct NePick {
        id: i64,
        meta: CandidateMeta,
        score: i32,
    }

    let mut pick: Option<NePick> = None;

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
                    if pick.as_ref().is_none_or(|p| score > p.score) {
                        pick = Some(NePick { id, meta, score });
                    }
                }
            }
        }
    }

    // 2) Fallback search via vkeys NetEase (in case official search returns anti-bot encrypted payload)
    if pick.is_none() && !cancel.load(Ordering::Relaxed) && Instant::now() < deadline {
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
                        if pick.as_ref().is_none_or(|p| score > p.score) {
                            pick = Some(NePick { id, meta, score });
                        }
                    }
                }
            }
        }
    }

    let picked = pick?;

    // 3) Fetch lyric via official NetEase lyric API (~60ms; yv=1 requests word-by-word YRC inline!)
    let lyric_headers = format!("Referer: https://music.163.com/\r\nX-Real-IP: {fake_ip}\r\n");
    let lyric_path = if want_wbw {
        format!("/api/song/lyric?id={}&lv=-1&kv=-1&tv=-1&yv=1", picked.id)
    } else {
        format!("/api/song/lyric?id={}&lv=-1&kv=-1&tv=-1", picked.id)
    };
    if let Some((200, body)) = http_get("music.163.com", &lyric_path, &lyric_headers, cancel, deadline) {
        if let Ok(json) = serde_json::from_slice::<Value>(&body) {
            if want_wbw {
                if let Some(raw_yrc) = json.pointer("/yrc/lyric").and_then(|v| v.as_str()) {
                    let yrc_lines = parse_netease_yrc(raw_yrc);
                    if has_word_by_word_data(&yrc_lines) {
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
                if let Some(res) = finish_match(
                    LyricSource::Netease,
                    picked.score,
                    raw_lrc,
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
                if want_wbw {
                    if let Some(raw_yrc) = json.pointer("/data/yrc").and_then(|v| v.as_str()) {
                        let yrc_lines = parse_netease_yrc(raw_yrc);
                        if has_word_by_word_data(&yrc_lines) {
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
                    return finish_match(
                        LyricSource::Netease,
                        picked.score,
                        raw_lrc,
                        picked.meta.duration_secs,
                        picked.meta.title,
                        picked.meta.artist,
                    );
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
fn fetch_lrclib(
    query: &TrackQuery,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<SourceMatch> {
    let path = if query.clean_artist.is_empty() {
        format!("/api/search?q={}", url_encode(&query.clean_title))
    } else {
        format!(
            "/api/search?track_name={}&artist_name={}",
            url_encode(&query.clean_title),
            url_encode(&query.clean_artist)
        )
    };

    let (200, body) = http_get("lrclib.net", &path, "", cancel, deadline)? else {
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
// Source 4 (Manual-only): KuGou Music (songsearch.kugou.com + lyrics.kugou.com)
// ---------------------------------------------------------------------------
fn fetch_kugou(
    query: &TrackQuery,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<SourceMatch> {
    let word = url_encode(&search_keyword(query));
    let search_path = format!(
        "/song_search_v2?keyword={word}&page=1&pagesize=10&platform=WebFilter"
    );
    let (200, body) = http_get("songsearch.kugou.com", &search_path, "", cancel, deadline)? else {
        return None;
    };
    let json = serde_json::from_slice::<Value>(&body).ok()?;
    let list = json.pointer("/data/lists").and_then(|v| v.as_array())?;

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
    ranked.sort_by(|a, b| b.0.cmp(&a.0));

    for (meta_score, hash, duration_secs, title, artist) in ranked.into_iter().take(3) {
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
    None
}

// ---------------------------------------------------------------------------
// Source 5 (Manual-only): KuWo Music (search.kuwo.cn + m.kuwo.cn)
// ---------------------------------------------------------------------------
fn fetch_kuwo(
    query: &TrackQuery,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<SourceMatch> {
    let word = url_encode(&search_keyword(query));
    let search_path = format!(
        "/r.s?all={word}&ft=music&client=kt&pn=0&rn=10&rformat=json&encoding=utf8&vipver=1&show_copyright_off=1&mobi=1"
    );
    let (200, body) = http_get("search.kuwo.cn", &search_path, "", cancel, deadline)? else {
        return None;
    };
    let normalized = normalize_single_quoted_json(&String::from_utf8_lossy(&body));
    let json = serde_json::from_str::<Value>(&normalized).ok()?;
    let list = json.get("abslist").and_then(|v| v.as_array())?;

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
        let artist = decode_basic_entities(
            item.get("ARTIST")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .replace('&', " / ")
                .as_str(),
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
    ranked.sort_by(|a, b| b.0.cmp(&a.0));

    for (meta_score, rid, duration_secs, title, artist) in ranked.into_iter().take(3) {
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
        let mut lines: Vec<LyricLine> = Vec::with_capacity(lrclist.len());
        let mut pending_empty_gap = false;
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
            let text = decode_basic_entities(
                row.get("lineLyric")
                    .and_then(|v| v.as_str())
                    .unwrap_or(""),
            );
            let trimmed = text.trim();
            if trimmed.is_empty() {
                if let Some(prev) = lines.last_mut() {
                    if t_secs - prev.time_secs >= 4.5 {
                        prev.explicit_interlude_after = true;
                    }
                }
                pending_empty_gap = true;
                continue;
            }
            if pending_empty_gap {
                if let Some(prev) = lines.last_mut() {
                    if t_secs - prev.time_secs >= 4.5 {
                        prev.explicit_interlude_after = true;
                    }
                }
                pending_empty_gap = false;
            }
            lines.push(LyricLine {
                time_secs: t_secs,
                text: trimmed.to_string(),
                explicit_interlude_after: false,
                words: Vec::new(),
            });
        }
        lines.sort_by(|a, b| a.time_secs.total_cmp(&b.time_secs));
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

fn decode_basic_entities(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .trim()
        .to_string()
}

/// Converts KuWo's single-quoted JS-object response into valid RFC 8259 JSON.
fn normalize_single_quoted_json(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 64);
    let mut in_single = false;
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
        } else if ch == '\'' {
            in_single = true;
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
