use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::config::LyricSource;
use crate::lyrics::http::{http_get, http_post, url_encode};
use crate::lyrics::lrc::{evaluate_lyric_quality, parse_lrc, LyricLine};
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
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<SourceMatch> {
    if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
        return None;
    }
    match source {
        LyricSource::QqMusic => fetch_qq_music(query, cancel, deadline),
        LyricSource::Netease => fetch_netease(query, cancel, deadline),
        LyricSource::LrcLib => fetch_lrclib(query, cancel, deadline),
    }
}

fn search_keyword(query: &TrackQuery) -> String {
    if query.clean_artist.is_empty() {
        query.clean_title.clone()
    } else {
        format!("{} {}", query.clean_title, query.clean_artist)
    }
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
    let quality = evaluate_lyric_quality(&lines)?;
    let fallback_dur = lines.last().map(|l| l.time_secs + 5.0);
    Some(SourceMatch {
        source,
        score: meta_score + quality,
        lines,
        duration_secs: duration_secs.filter(|&d| d > 1.0).or(fallback_dur),
        matched_title,
        matched_artist,
    })
}

// ---------------------------------------------------------------------------
// Source 1: QQ Music (vkeys fast metadata search + c.y.qq.com official lyric
//           with automatic c.y.qq.com smartbox & vkeys lyric fallbacks)
// ---------------------------------------------------------------------------
fn fetch_qq_music(
    query: &TrackQuery,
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

    // 3) Fetch lyric from official c.y.qq.com first (~140ms)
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

    // 4) Fallback lyric fetch via vkeys QQ lyric API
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

    None
}

// ---------------------------------------------------------------------------
// Source 2: NetEase Cloud Music (official search + official lyric, with vkeys fallback)
// ---------------------------------------------------------------------------
fn fetch_netease(
    query: &TrackQuery,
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

    // 3) Fetch lyric via official NetEase lyric API (~60ms)
    let lyric_headers = format!("Referer: https://music.163.com/\r\nX-Real-IP: {fake_ip}\r\n");
    let lyric_path = format!("/api/song/lyric?id={}&lv=-1&kv=-1&tv=-1", picked.id);
    if let Some((200, body)) = http_get("music.163.com", &lyric_path, &lyric_headers, cancel, deadline) {
        if let Ok(json) = serde_json::from_slice::<Value>(&body) {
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
