use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;

use crate::config::LyricSource;
use crate::lyrics::http::{http_get, http_post, url_encode};
use crate::lyrics::lrc::{
    attach_translations, clean_lyric_body, evaluate_lyric_quality, finalize_timed_lines,
    has_word_by_word_data, parse_lrc, parse_netease_yrc, parse_qq_yrc, unescape_lrc_entities,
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

// ---------------------------------------------------------------------------
// 宽松类型化反序列化 Newtype（跳过无用字段并容忍第三方 API null / 类型混用）
// ---------------------------------------------------------------------------

macro_rules! ignore_other_json {
    (@skip map, $empty:expr) => {
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok($empty)
        }
    };
    (@skip seq, $empty:expr) => {
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok($empty)
        }
    };
    (@skip num, $empty:expr) => {
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok($empty) }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok($empty) }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok($empty) }
    };
    (@skip str, $empty:expr) => {
        fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok($empty) }
    };
    ($empty:expr $(, $skip:ident)*) => {
        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok($empty) }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok($empty) }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok($empty) }
        $(ignore_other_json!(@skip $skip, $empty);)*
    };
}

fn strip_utf8_bom_bytes(body: &[u8]) -> &[u8] {
    body.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(body)
}

fn parse_json<'a, T: Deserialize<'a>>(body: &'a [u8]) -> Option<T> {
    serde_json::from_slice(strip_utf8_bom_bytes(body)).ok()
}

#[derive(Default)]
struct OptStr<'a>(Option<Cow<'a, str>>);

impl<'a> OptStr<'a> {
    fn as_deref(&self) -> Option<&str> { self.0.as_deref() }
    fn into_string(self) -> String { self.0.map(Cow::into_owned).unwrap_or_default() }
    fn into_non_empty(self) -> Option<String> {
        self.0.filter(|s| !s.is_empty()).map(Cow::into_owned)
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for OptStr<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OptStr<'de>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str("opt str") }
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(OptStr(Some(Cow::Borrowed(v))))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(OptStr(Some(Cow::Owned(v.to_string()))))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(OptStr(Some(Cow::Owned(v))))
            }
            ignore_other_json!(OptStr(None), map, seq, num);
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
struct OptI64(Option<i64>);

impl<'de> Deserialize<'de> for OptI64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OptI64;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str("opt i64") }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(OptI64(Some(v))) }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(OptI64(i64::try_from(v).ok()))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                // 防止 1e30 等超大浮点直接 as i64 饱和成 i64::MAX
                const I64_MIN_F64: f64 = i64::MIN as f64;
                const I64_UPPER_EXCL_F64: f64 = 9_223_372_036_854_775_808.0;
                let valid = v.is_finite()
                    && v.fract() == 0.0
                    && v >= I64_MIN_F64
                    && v < I64_UPPER_EXCL_F64;
                Ok(OptI64(valid.then_some(v as i64)))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(OptI64(v.trim().parse::<i64>().ok()))
            }
            ignore_other_json!(OptI64(None), map, seq);
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
struct OptF64(Option<f64>);

impl<'de> Deserialize<'de> for OptF64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OptF64;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str("opt f64") }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                Ok(OptF64(v.is_finite().then_some(v)))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(OptF64(Some(v as f64))) }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok(OptF64(Some(v as f64))) }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(OptF64(v.trim().parse::<f64>().ok().filter(|n| n.is_finite())))
            }
            ignore_other_json!(OptF64(None), map, seq);
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
struct OptInterval(Option<f64>);

impl<'de> Deserialize<'de> for OptInterval {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OptInterval;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str("opt interval") }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                Ok(OptInterval(v.is_finite().then_some(v)))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(OptInterval(Some(v as f64))) }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok(OptInterval(Some(v as f64))) }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(OptInterval(
                    parse_cn_interval_secs(v)
                        .or_else(|| v.trim().parse::<f64>().ok().filter(|n| n.is_finite())),
                ))
            }
            ignore_other_json!(OptInterval(None), map, seq);
        }
        d.deserialize_any(V)
    }
}

struct LossyVec<T>(Vec<T>);

impl<T> Default for LossyVec<T> {
    fn default() -> Self { Self(Vec::new()) }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for LossyVec<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = LossyVec<T>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str("opt seq") }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(32));
                // 逐项使用 LossyObj 静默跳过单笔 null 或异常非对象元素
                while let Some(elem) = seq.next_element::<LossyObj<T>>()? {
                    if let Some(v) = elem.0 {
                        out.push(v);
                    }
                }
                Ok(LossyVec(out))
            }
            ignore_other_json!(LossyVec(Vec::new()), map, num, str);
        }
        d.deserialize_any(V(std::marker::PhantomData))
    }
}

struct LossyObj<T>(Option<T>);

impl<T> Default for LossyObj<T> {
    fn default() -> Self { Self(None) }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for LossyObj<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = LossyObj<T>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str("opt map") }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(de::value::MapAccessDeserializer::new(map)).map(|v| LossyObj(Some(v)))
            }
            ignore_other_json!(LossyObj(None), seq, num, str);
        }
        d.deserialize_any(V(std::marker::PhantomData))
    }
}

// ---------------------------------------------------------------------------
// 各音源精简类型化 API 响应结构
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct VkeysSearchResp<'a> { #[serde(borrow)] data: LossyVec<VkeysSong<'a>> }

#[derive(Deserialize, Default)]
#[serde(default)]
struct VkeysSong<'a> {
    id: OptI64,
    #[serde(borrow)] mid: OptStr<'a>,
    #[serde(borrow)] song: OptStr<'a>,
    #[serde(borrow)] singer: OptStr<'a>,
    #[serde(borrow)] album: OptStr<'a>,
    interval: OptInterval,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct QqSmartboxResp<'a> { #[serde(borrow)] data: LossyObj<QqSmartboxData<'a>> }

#[derive(Deserialize, Default)]
#[serde(default)]
struct QqSmartboxData<'a> { #[serde(borrow)] song: LossyObj<QqSmartboxSong<'a>> }

#[derive(Deserialize, Default)]
#[serde(default)]
struct QqSmartboxSong<'a> { #[serde(borrow)] itemlist: LossyVec<QqSmartboxItem<'a>> }

#[derive(Deserialize, Default)]
#[serde(default)]
struct QqSmartboxItem<'a> {
    id: OptI64,
    #[serde(borrow)] mid: OptStr<'a>,
    #[serde(borrow)] name: OptStr<'a>,
    #[serde(borrow)] singer: OptStr<'a>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct VkeysLyricResp<'a> { #[serde(borrow)] data: LossyObj<VkeysLyricData<'a>> }

#[derive(Deserialize, Default)]
#[serde(default)]
struct VkeysLyricData<'a> {
    #[serde(borrow)] yrc: OptStr<'a>,
    #[serde(borrow)] lrc: OptStr<'a>,
    #[serde(borrow)] rc: OptStr<'a>,
    #[serde(borrow)] trans: OptStr<'a>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct QqDirectLyricResp<'a> { #[serde(borrow)] lyric: OptStr<'a>, #[serde(borrow)] trans: OptStr<'a> }

#[derive(Deserialize, Default)]
#[serde(default)]
struct NeSearchResp<'a> { #[serde(borrow)] result: LossyObj<NeSearchResult<'a>> }

#[derive(Deserialize, Default)]
#[serde(default)]
struct NeSearchResult<'a> { #[serde(borrow)] songs: LossyVec<NeSong<'a>> }

#[derive(Deserialize, Default)]
#[serde(default)]
struct NeNamed<'a> { #[serde(borrow)] name: OptStr<'a> }

#[derive(Deserialize, Default)]
#[serde(default)]
struct NeSong<'a> {
    id: OptI64,
    #[serde(borrow)] name: OptStr<'a>,
    #[serde(borrow)] artists: LossyVec<NeNamed<'a>>,
    #[serde(borrow)] ar: LossyVec<NeNamed<'a>>,
    #[serde(borrow)] album: LossyObj<NeNamed<'a>>,
    #[serde(borrow)] al: LossyObj<NeNamed<'a>>,
    duration: OptF64,
    dt: OptF64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct NeLyricField<'a> { #[serde(borrow)] lyric: OptStr<'a> }

#[derive(Deserialize, Default)]
#[serde(default)]
struct NeLyricResp<'a> {
    #[serde(borrow)] yrc: LossyObj<NeLyricField<'a>>,
    #[serde(borrow)] lrc: LossyObj<NeLyricField<'a>>,
    #[serde(borrow)] tlyric: LossyObj<NeLyricField<'a>>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct LrcLibItem<'a> {
    #[serde(borrow)] synced_lyrics: OptStr<'a>,
    #[serde(borrow)] track_name: OptStr<'a>,
    #[serde(borrow)] artist_name: OptStr<'a>,
    #[serde(borrow)] album_name: OptStr<'a>,
    duration: OptF64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct KugouSearchResp<'a> { #[serde(borrow)] data: LossyObj<KugouSearchData<'a>> }

#[derive(Deserialize, Default)]
#[serde(default)]
struct KugouSearchData<'a> { #[serde(borrow)] lists: LossyVec<KugouSong<'a>> }

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "PascalCase")]
struct KugouSong<'a> {
    #[serde(borrow)] file_hash: OptStr<'a>,
    #[serde(borrow)] song_name: OptStr<'a>,
    #[serde(borrow)] singer_name: OptStr<'a>,
    #[serde(borrow)] album_name: OptStr<'a>,
    duration: OptF64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct KugouCandResp<'a> { #[serde(borrow)] candidates: LossyVec<KugouCand<'a>> }

#[derive(Deserialize, Default)]
#[serde(default)]
struct KugouCand<'a> { #[serde(borrow)] id: OptStr<'a>, #[serde(borrow)] accesskey: OptStr<'a> }

#[derive(Deserialize, Default)]
#[serde(default)]
struct KugouDlResp<'a> { #[serde(borrow)] content: OptStr<'a> }

#[derive(Deserialize, Default)]
#[serde(default)]
struct KuwoSearchResp<'a> { #[serde(borrow)] abslist: LossyVec<KuwoSong<'a>> }

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "UPPERCASE")]
struct KuwoSong<'a> {
    #[serde(borrow)] musicrid: OptStr<'a>,
    #[serde(borrow)] songname: OptStr<'a>,
    #[serde(borrow)] name: OptStr<'a>,
    #[serde(borrow)] artist: OptStr<'a>,
    #[serde(borrow)] album: OptStr<'a>,
    duration: OptF64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct KuwoLyricResp<'a> { #[serde(borrow)] data: LossyObj<KuwoLyricData<'a>> }

#[derive(Deserialize, Default)]
#[serde(default)]
struct KuwoLyricData<'a> {
    #[serde(borrow)] lrclist: LossyVec<KuwoLyricRow<'a>>,
    songinfo: LossyObj<KuwoSongInfo>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct KuwoLyricRow<'a> {
    time: OptF64,
    #[serde(borrow, rename = "lineLyric")] line_lyric: OptStr<'a>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct KuwoSongInfo { duration: OptF64 }

// ---------------------------------------------------------------------------
// 主入口与共用辅助
// ---------------------------------------------------------------------------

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

fn search_keywords_cn(query: &TrackQuery) -> Vec<String> {
    fn push_unique(keys: &mut Vec<String>, kw: &str) {
        let trimmed = kw.trim();
        if !trimmed.is_empty()
            && keys.len() < 4
            && !keys.iter().any(|k| k.eq_ignore_ascii_case(trimmed))
        {
            keys.push(trimmed.to_string());
        }
    }
    fn clean_kw_title(raw: &str) -> Cow<'_, str> {
        let trimmed = raw.trim();
        if !trimmed.contains(['(', '（', '[', '【', '《']) {
            return Cow::Borrowed(trimmed);
        }
        let stripped = strip_search_noise(trimmed);
        if stripped.is_empty() { Cow::Borrowed(trimmed) } else { Cow::Owned(stripped) }
    }
    fn primary_artist_of(raw: &str) -> &str {
        raw.split(['/', ',', '、', '&']).next().map(str::trim).unwrap_or("")
    }

    let mut keys: Vec<String> = Vec::with_capacity(4);
    let title_cn = clean_kw_title(query.simplified_title());
    let artist_cn = primary_artist_of(query.simplified_artist());

    if !title_cn.is_empty() {
        if !artist_cn.is_empty() && !query.artist_is_channel {
            push_unique(&mut keys, &format!("{title_cn} {artist_cn}"));
        } else {
            push_unique(&mut keys, &title_cn);
        }
    }

    for want_artist in [true, false] {
        for (alt_t_raw, alt_a_raw) in query.alt_simplified_pairs() {
            if keys.len() >= 4 {
                return keys;
            }
            let alt_a = primary_artist_of(alt_a_raw);
            if (!alt_a.is_empty()) != want_artist {
                continue;
            }
            let alt_t = clean_kw_title(alt_t_raw);
            if !alt_t.is_empty() {
                if want_artist {
                    push_unique(&mut keys, &format!("{alt_t} {alt_a}"));
                } else {
                    push_unique(&mut keys, &alt_t);
                }
            }
        }
    }

    if query.is_browser && keys.len() < 4 {
        if !title_cn.is_empty() {
            push_unique(&mut keys, &title_cn);
        }
        for (alt_t_raw, alt_a_raw) in query.alt_simplified_pairs() {
            if keys.len() >= 4 {
                break;
            }
            if !primary_artist_of(alt_a_raw).is_empty() {
                let alt_t = clean_kw_title(alt_t_raw);
                if !alt_t.is_empty() {
                    push_unique(&mut keys, &alt_t);
                }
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

fn take_top_n_dedup<T>(
    mut items: Vec<T>,
    limit: usize,
    score_of: impl Fn(&T) -> i32,
    mut accept_new: impl FnMut(&T) -> bool,
) -> Vec<T> {
    items.sort_by_key(|p| std::cmp::Reverse(score_of(p)));
    let mut out = Vec::with_capacity(items.len().min(limit));
    for item in items {
        if accept_new(&item) {
            out.push(item);
            if out.len() >= limit {
                break;
            }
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
    finish_match_lines(source, meta_score, parse_lrc(raw_lrc), duration_secs, matched_title, matched_artist)
}

#[allow(clippy::too_many_arguments)]
fn try_finish_yrc_or_lrc(
    source: LyricSource,
    score: i32,
    meta: &CandidateMeta,
    want_wbw: bool,
    raw_yrc: Option<&str>,
    parse_yrc: fn(&str) -> Vec<LyricLine>,
    raw_lrc: Option<&str>,
    raw_trans: Option<&str>,
) -> Option<SourceMatch> {
    let trans = raw_trans.unwrap_or("");
    if want_wbw {
        if let Some(yrc) = raw_yrc.filter(|s| !s.is_empty()) {
            let mut yrc_lines = parse_yrc(yrc);
            if has_word_by_word_data(&yrc_lines) {
                if !trans.is_empty() {
                    attach_translations(&mut yrc_lines, trans);
                }
                if let Some(res) = finish_match_lines(
                    source, score, yrc_lines, meta.duration_secs, meta.title.clone(), meta.artist.clone(),
                ) {
                    return Some(res);
                }
            }
        }
    }
    if let Some(lrc) = raw_lrc.filter(|s| !s.is_empty()) {
        let mut lines = parse_lrc(lrc);
        if !trans.is_empty() {
            attach_translations(&mut lines, trans);
        }
        return finish_match_lines(
            source, score, lines, meta.duration_secs, meta.title.clone(), meta.artist.clone(),
        );
    }
    None
}

// ---------------------------------------------------------------------------
// 各音源实现
// ---------------------------------------------------------------------------

fn fetch_qq_music(
    query: &TrackQuery,
    want_wbw: bool,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<SourceMatch> {
    struct QqPick { id: Option<i64>, mid: Option<String>, meta: CandidateMeta, score: i32 }

    let keywords = search_keywords_cn(query);
    let mut tried_mids: HashSet<String> = HashSet::new();
    let mut tried_ids: HashSet<i64> = HashSet::new();

    for kw in &keywords {
        if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
            break;
        }
        let mut picks: Vec<QqPick> = Vec::new();
        let word = url_encode(kw);

        let vkeys_path = format!("/v2/music/tencent/search/song?word={word}");
        if let Some((200, body)) = http_get("api.vkeys.cn", &vkeys_path, "", cancel, deadline) {
            if let Some(resp) = parse_json::<VkeysSearchResp>(&body) {
                for item in resp.data.0.into_iter().take(12) {
                    let meta = CandidateMeta {
                        title: item.song.into_string(),
                        artist: item.singer.into_string(),
                        album: item.album.into_string(),
                        duration_secs: item.interval.0.filter(|&d| d > 1.0),
                    };
                    let Some(score) = score_candidate(query, &meta) else { continue };
                    let mid = item.mid.into_non_empty();
                    if item.id.0.is_none() && mid.is_none() {
                        continue;
                    }
                    picks.push(QqPick { id: item.id.0, mid, meta, score });
                }
            }
        }

        if picks.is_empty() && !cancel.load(Ordering::Relaxed) && Instant::now() < deadline {
            let smart_path = format!("/splcloud/fcgi-bin/smartbox_new.fcg?key={word}&format=json&utf8=1");
            if let Some((200, body)) = http_get("c.y.qq.com", &smart_path, "Referer: https://y.qq.com/\r\n", cancel, deadline) {
                if let Some(resp) = parse_json::<QqSmartboxResp>(&body) {
                    if let Some(items) = resp.data.0.and_then(|d| d.song.0).map(|s| s.itemlist.0) {
                        for item in items {
                            let meta = CandidateMeta {
                                title: item.name.into_string(),
                                artist: item.singer.into_string(),
                                album: String::new(),
                                duration_secs: None,
                            };
                            let Some(score) = score_candidate(query, &meta) else { continue };
                            let mid = item.mid.into_non_empty();
                            if mid.is_none() && item.id.0.is_none() {
                                continue;
                            }
                            picks.push(QqPick { id: item.id.0, mid, meta, score });
                        }
                    }
                }
            }
        }

        if picks.is_empty() {
            continue;
        }

        let deduped = take_top_n_dedup(picks, 3, |p| p.score, |p| {
            let seen_mid = p.mid.as_ref().is_some_and(|m| tried_mids.contains(m));
            let seen_id = p.id.is_some_and(|i| tried_ids.contains(&i));
            if seen_mid || seen_id {
                return false;
            }
            if let Some(ref m) = p.mid { tried_mids.insert(m.clone()); }
            if let Some(i) = p.id { tried_ids.insert(i); }
            true
        });

        for picked in deduped {
            if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
                return None;
            }

            if want_wbw {
                let vkeys_path = picked
                    .mid
                    .as_ref()
                    .map(|mid| format!("/v2/music/tencent/lyric?mid={}", url_encode(mid)))
                    .or_else(|| picked.id.map(|id| format!("/v2/music/tencent/lyric?id={id}")));
                if let Some(path) = vkeys_path {
                    if let Some((200, body)) = http_get("api.vkeys.cn", &path, "", cancel, deadline) {
                        if let Some(VkeysLyricResp { data: LossyObj(Some(data)) }) = parse_json::<VkeysLyricResp>(&body) {
                            if let Some(res) = try_finish_yrc_or_lrc(
                                LyricSource::QqMusic, picked.score, &picked.meta, true,
                                data.yrc.as_deref(), parse_qq_yrc, data.lrc.as_deref(), data.trans.as_deref(),
                            ) {
                                return Some(res);
                            }
                        }
                    }
                }
            }

            if let Some(ref mid) = picked.mid {
                let lrc_path = format!("/lyric/fcgi-bin/fcg_query_lyric_new.fcg?songmid={}&format=json&nobase64=1", url_encode(mid));
                if let Some((200, body)) = http_get("c.y.qq.com", &lrc_path, "Referer: https://y.qq.com/\r\n", cancel, deadline) {
                    if let Some(resp) = parse_json::<QqDirectLyricResp>(&body) {
                        if let Some(res) = try_finish_yrc_or_lrc(
                            LyricSource::QqMusic, picked.score, &picked.meta, false,
                            None, parse_qq_yrc, resp.lyric.as_deref(), resp.trans.as_deref(),
                        ) {
                            return Some(res);
                        }
                    }
                }
            }

            if !want_wbw {
                if let Some(id) = picked.id {
                    if !cancel.load(Ordering::Relaxed) && Instant::now() < deadline {
                        let path = format!("/v2/music/tencent/lyric?id={id}");
                        if let Some((200, body)) = http_get("api.vkeys.cn", &path, "", cancel, deadline) {
                            if let Some(VkeysLyricResp { data: LossyObj(Some(data)) }) = parse_json::<VkeysLyricResp>(&body) {
                                if let Some(res) = try_finish_yrc_or_lrc(
                                    LyricSource::QqMusic, picked.score, &picked.meta, false,
                                    None, parse_qq_yrc, data.lrc.as_deref(), data.trans.as_deref(),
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

    None
}

fn fetch_netease(
    query: &TrackQuery,
    want_wbw: bool,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<SourceMatch> {
    struct NePick { id: i64, meta: CandidateMeta, score: i32 }

    let fake_ip = pseudo_cn_ip();
    let headers = format!(
        "Content-Type: application/x-www-form-urlencoded\r\nReferer: https://music.163.com/\r\nX-Real-IP: {fake_ip}\r\n"
    );
    let lyric_headers = format!("Referer: https://music.163.com/\r\nX-Real-IP: {fake_ip}\r\n");
    let keywords = search_keywords_cn(query);
    let mut tried_ids: HashSet<i64> = HashSet::new();

    for kw in &keywords {
        if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
            break;
        }
        let mut picks: Vec<NePick> = Vec::new();
        let word = url_encode(kw);
        let form = format!("s={word}&type=1&limit=15&offset=0");

        if let Some((200, body)) = http_post("music.163.com", "/api/search/get/web", &headers, form.as_bytes(), cancel, deadline) {
            if let Some(NeSearchResp { result: LossyObj(Some(res)) }) = parse_json::<NeSearchResp>(&body) {
                for song in res.songs.0 {
                    let Some(id) = song.id.0 else { continue };
                    let artist_list = if !song.artists.0.is_empty() { &song.artists.0 } else { &song.ar.0 };
                    let artist = artist_list.iter().filter_map(|a| a.name.as_deref()).collect::<Vec<_>>().join(" / ");
                    let album = song.album.0.and_then(|a| a.name.0).or_else(|| song.al.0.and_then(|a| a.name.0))
                        .map(Cow::into_owned).unwrap_or_default();
                    let duration_secs = song.duration.0.or(song.dt.0).map(|ms| ms / 1000.0).filter(|&d| d > 1.0);
                    let meta = CandidateMeta { title: song.name.into_string(), artist, album, duration_secs };
                    let Some(score) = score_candidate(query, &meta) else { continue };
                    picks.push(NePick { id, meta, score });
                }
            }
        }

        if picks.is_empty() && !cancel.load(Ordering::Relaxed) && Instant::now() < deadline {
            let path = format!("/v2/music/netease?word={word}");
            if let Some((200, body)) = http_get("api.vkeys.cn", &path, "", cancel, deadline) {
                if let Some(resp) = parse_json::<VkeysSearchResp>(&body) {
                    for item in resp.data.0.into_iter().take(12) {
                        let Some(id) = item.id.0 else { continue };
                        let meta = CandidateMeta {
                            title: item.song.into_string(),
                            artist: item.singer.into_string(),
                            album: item.album.into_string(),
                            duration_secs: None,
                        };
                        let Some(score) = score_candidate(query, &meta) else { continue };
                        picks.push(NePick { id, meta, score });
                    }
                }
            }
        }

        if picks.is_empty() {
            continue;
        }

        let deduped = take_top_n_dedup(picks, 3, |p| p.score, |p| tried_ids.insert(p.id));
        for picked in deduped {
            if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
                return None;
            }

            let lyric_path = if want_wbw {
                format!("/api/song/lyric?id={}&lv=-1&kv=-1&tv=-1&yv=1", picked.id)
            } else {
                format!("/api/song/lyric?id={}&lv=-1&kv=-1&tv=-1", picked.id)
            };
            if let Some((200, body)) = http_get("music.163.com", &lyric_path, &lyric_headers, cancel, deadline) {
                if let Some(resp) = parse_json::<NeLyricResp>(&body) {
                    if let Some(res) = try_finish_yrc_or_lrc(
                        LyricSource::Netease, picked.score, &picked.meta, want_wbw,
                        resp.yrc.0.as_ref().and_then(|f| f.lyric.as_deref()),
                        parse_netease_yrc,
                        resp.lrc.0.as_ref().and_then(|f| f.lyric.as_deref()),
                        resp.tlyric.0.as_ref().and_then(|f| f.lyric.as_deref()),
                    ) {
                        return Some(res);
                    }
                }
            }

            if !cancel.load(Ordering::Relaxed) && Instant::now() < deadline {
                let path = format!("/v2/music/netease/lyric?id={}", picked.id);
                if let Some((200, body)) = http_get("api.vkeys.cn", &path, "", cancel, deadline) {
                    if let Some(VkeysLyricResp { data: LossyObj(Some(data)) }) = parse_json::<VkeysLyricResp>(&body) {
                        let raw_lrc = data.lrc.as_deref().filter(|s| !s.is_empty()).or(data.rc.as_deref());
                        if let Some(res) = try_finish_yrc_or_lrc(
                            LyricSource::Netease, picked.score, &picked.meta, want_wbw,
                            data.yrc.as_deref(), parse_netease_yrc, raw_lrc, data.trans.as_deref(),
                        ) {
                            return Some(res);
                        }
                    }
                }
            }
        }
    }

    None
}

fn pseudo_cn_ip() -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(12345);
    let b = ((nanos >> 4) % 200) + 20;
    let c = ((nanos >> 12) % 200) + 20;
    let d = ((nanos >> 20) % 200) + 20;
    format!("114.{b}.{c}.{d}")
}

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

    if paths.len() < 5 && use_strict && !query.clean_title.is_empty() {
        push_unique(&mut paths, format!("/api/search?q={}", url_encode(&query.clean_title)));
    }
    for (alt_t, alt_a) in &query.alt_pairs {
        if paths.len() >= 5 { return paths; }
        if !alt_t.is_empty() && !alt_a.is_empty() {
            push_unique(&mut paths, format!("/api/search?q={}", url_encode(alt_t)));
        }
    }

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

fn fetch_lrclib(query: &TrackQuery, cancel: &AtomicBool, deadline: Instant) -> Option<SourceMatch> {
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

fn query_lrclib_path(path: &str, query: &TrackQuery, cancel: &AtomicBool, deadline: Instant) -> Option<SourceMatch> {
    let (200, body) = http_get("lrclib.net", path, "", cancel, deadline)? else { return None };
    let items = parse_json::<LossyVec<LrcLibItem>>(&body)?.0;

    let mut best: Option<SourceMatch> = None;
    for item in items.into_iter().take(20) {
        let Some(synced) = item.synced_lyrics.as_deref().filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        let duration_secs = item.duration.0.filter(|&d| d > 1.0);
        let meta = CandidateMeta {
            title: item.track_name.into_string(),
            artist: item.artist_name.into_string(),
            album: item.album_name.into_string(),
            duration_secs,
        };
        let Some(meta_score) = score_candidate(query, &meta) else { continue };
        if let Some(candidate) = finish_match(LyricSource::LrcLib, meta_score, synced, duration_secs, meta.title, meta.artist) {
            if best.as_ref().is_none_or(|b| candidate.score > b.score) {
                best = Some(candidate);
            }
        }
    }
    best
}

fn fetch_kugou(query: &TrackQuery, cancel: &AtomicBool, deadline: Instant) -> Option<SourceMatch> {
    let mut tried_hashes: HashSet<String> = HashSet::new();

    for kw in search_keywords_cn(query) {
        if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
            break;
        }
        let search_path = format!("/song_search_v2?keyword={}&page=1&pagesize=10&platform=WebFilter", url_encode(&kw));
        let Some((200, body)) = http_get("songsearch.kugou.com", &search_path, "", cancel, deadline) else { continue };
        let Some(KugouSearchResp { data: LossyObj(Some(data)) }) = parse_json::<KugouSearchResp>(&body) else { continue };

        let mut ranked: Vec<(i32, String, Option<f64>, String, String)> = Vec::new();
        for item in data.lists.0.into_iter().take(10) {
            let hash = item.file_hash.as_deref().unwrap_or("").trim();
            if hash.is_empty() { continue; }
            let title = strip_em_tags(item.song_name.as_deref().unwrap_or(""));
            let artist = strip_em_tags(item.singer_name.as_deref().unwrap_or(""));
            let album = strip_em_tags(item.album_name.as_deref().unwrap_or(""));
            let duration_secs = item.duration.0.filter(|&d| d > 1.0);
            let meta = CandidateMeta { title: title.clone(), artist: artist.clone(), album, duration_secs };
            let Some(score) = score_candidate(query, &meta) else { continue };
            ranked.push((score, hash.to_string(), duration_secs, title, artist));
        }

        let top = take_top_n_dedup(ranked, 3, |r| r.0, |r| tried_hashes.insert(r.1.clone()));
        for (meta_score, hash, duration_secs, title, artist) in top {
            if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
                return None;
            }
            let dur_ms = duration_secs.map(|d| (d * 1000.0).round() as u64).unwrap_or(0);
            let cand_path = format!("/search?ver=1&man=yes&client=pc&hash={}&duration={dur_ms}", url_encode(&hash));
            let Some((200, cand_body)) = http_get("lyrics.kugou.com", &cand_path, "", cancel, deadline) else { continue };
            let Some(cand_resp) = parse_json::<KugouCandResp>(&cand_body) else { continue };
            let Some(first_cand) = cand_resp.candidates.0.first() else { continue };
            let (id, accesskey) = (first_cand.id.as_deref().unwrap_or(""), first_cand.accesskey.as_deref().unwrap_or(""));
            if id.is_empty() || accesskey.is_empty() { continue; }
            let dl_path = format!("/download?ver=1&client=pc&id={}&accesskey={}&fmt=lrc&charset=utf8", url_encode(id), url_encode(accesskey));
            let Some((200, dl_body)) = http_get("lyrics.kugou.com", &dl_path, "", cancel, deadline) else { continue };
            let Some(KugouDlResp { content }) = parse_json::<KugouDlResp>(&dl_body) else { continue };
            let Some(raw_lrc) = content.as_deref().and_then(decode_base64_utf8) else { continue };
            if let Some(matched) = finish_match(LyricSource::Kugou, meta_score, &raw_lrc, duration_secs, title, artist) {
                return Some(matched);
            }
        }
    }
    None
}

fn fetch_kuwo(query: &TrackQuery, cancel: &AtomicBool, deadline: Instant) -> Option<SourceMatch> {
    let mut tried_rids: HashSet<String> = HashSet::new();

    for kw in search_keywords_cn(query) {
        if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
            break;
        }
        let search_path = format!(
            "/r.s?all={}&ft=music&client=kt&pn=0&rn=10&rformat=json&encoding=utf8&vipver=1&show_copyright_off=1&mobi=1",
            url_encode(&kw)
        );
        let Some((200, body)) = http_get("search.kuwo.cn", &search_path, "", cancel, deadline) else { continue };
        let normalized = normalize_single_quoted_json(&String::from_utf8_lossy(strip_utf8_bom_bytes(&body)));
        let Ok(resp) = serde_json::from_str::<KuwoSearchResp>(&normalized) else { continue };

        let mut ranked: Vec<(i32, String, Option<f64>, String, String)> = Vec::new();
        for item in resp.abslist.0.into_iter().take(10) {
            let raw_rid = item.musicrid.as_deref().unwrap_or("");
            let rid = raw_rid.strip_prefix("MUSIC_").unwrap_or(raw_rid).trim();
            if rid.is_empty() || !rid.bytes().all(|b| b.is_ascii_digit()) { continue; }
            let title = decode_basic_entities(item.songname.as_deref().or(item.name.as_deref()).unwrap_or(""));
            let artist = decode_kuwo_artist(item.artist.as_deref().unwrap_or(""));
            let album = decode_basic_entities(item.album.as_deref().unwrap_or(""));
            let duration_secs = item.duration.0.filter(|&d| d > 1.0);
            let meta = CandidateMeta { title: title.clone(), artist: artist.clone(), album, duration_secs };
            let Some(score) = score_candidate(query, &meta) else { continue };
            ranked.push((score, rid.to_string(), duration_secs, title, artist));
        }

        let top = take_top_n_dedup(ranked, 3, |r| r.0, |r| tried_rids.insert(r.1.clone()));
        for (meta_score, rid, duration_secs, title, artist) in top {
            if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
                return None;
            }
            let lrc_path = format!("/newh5/singles/songinfoandlrc?musicId={rid}&httpsStatus=1");
            let Some((200, lrc_body)) = http_get("m.kuwo.cn", &lrc_path, "", cancel, deadline) else { continue };
            let Some(KuwoLyricResp { data: LossyObj(Some(data)) }) = parse_json::<KuwoLyricResp>(&lrc_body) else { continue };
            if data.lrclist.0.is_empty() { continue; }
            let raw_entries: Vec<(f64, String)> = data
                .lrclist
                .0
                .into_iter()
                .filter_map(|row| {
                    let t = row.time.0.filter(|t| t.is_finite() && *t >= 0.0)?;
                    let text = clean_lyric_body(&decode_basic_entities(row.line_lyric.as_deref().unwrap_or("")));
                    Some((t, text))
                })
                .collect();
            let lines = finalize_timed_lines(raw_entries, true, true);
            let api_dur = data.songinfo.0.and_then(|s| s.duration.0).filter(|&d| d > 1.0);
            if let Some(matched) = finish_match_lines(LyricSource::Kuwo, meta_score, lines, duration_secs.or(api_dur), title, artist) {
                return Some(matched);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 编码与字符串解码辅助
// ---------------------------------------------------------------------------

fn strip_em_tags(s: &str) -> String {
    if !s.contains('<') {
        return s.trim().to_string();
    }
    s.replace("<em>", "")
        .replace("</em>", "")
        .replace("<EM>", "")
        .replace("</EM>", "")
        .trim()
        .to_string()
}

fn decode_basic_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.trim().to_string();
    }
    unescape_lrc_entities(s)
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .trim()
        .to_string()
}

fn decode_kuwo_artist(raw: &str) -> String {
    let decoded = decode_basic_entities(raw);
    if !decoded.contains('&') {
        return decoded;
    }
    decoded.split('&').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" / ")
}

fn normalize_single_quoted_json(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 64);
    let (mut in_single, mut in_double, mut escaped) = (false, false, false);
    for ch in raw.chars() {
        if in_single {
            if escaped {
                match ch {
                    '\'' => out.push('\''),
                    '"' => out.push_str("\\\""),
                    '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't' | 'u' => { out.push('\\'); out.push(ch); }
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

fn decode_base64_utf8(input: &str) -> Option<String> {
    let mut buf = Vec::with_capacity(input.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u8);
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
    let mut s = match String::from_utf8(buf) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    };
    if s.starts_with('\u{feff}') {
        s.drain(..'\u{feff}'.len_utf8());
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_base64_utf8_and_normalizes_kuwo_json() {
        assert_eq!(decode_base64_utf8("5Y2B5bm0").as_deref(), Some("十年"));
        assert_eq!(decode_base64_utf8("77u/5Y2B5bm0").as_deref(), Some("十年"));

        let raw = "{'abslist':[{'MUSICRID':'MUSIC_123','NAME':'Rock \"N\" Roll','ARTIST':'A','DURATION':'215'}]}";
        let normalized = normalize_single_quoted_json(raw);
        let parsed: KuwoSearchResp = serde_json::from_str(&normalized).unwrap();
        assert_eq!(parsed.abslist.0[0].musicrid.as_deref(), Some("MUSIC_123"));
        assert_eq!(parsed.abslist.0[0].name.as_deref(), Some("Rock \"N\" Roll"));
        assert_eq!(parsed.abslist.0[0].duration.0, Some(215.0));

        #[derive(Deserialize)]
        struct TestKuwo { abslist: Vec<TestKuwoRow> }
        #[derive(Deserialize)]
        struct TestKuwoRow {
            #[serde(rename = "NAME")] name: String,
            #[serde(rename = "DESC")] desc: String,
        }
        let double_quoted = r#"{"abslist":[{"NAME":"Don't Stop","DESC":"Say \"Hi\" 'ok'"}]}"#;
        let v2: TestKuwo = serde_json::from_str(&normalize_single_quoted_json(double_quoted)).unwrap();
        assert_eq!(v2.abslist[0].name, "Don't Stop");
        assert_eq!(v2.abslist[0].desc, "Say \"Hi\" 'ok'");
    }

    #[test]
    fn typed_deserializers_handle_mixed_types_and_qq_non_wbw_attaches_translation() {
        let vkeys_qq = r#"{"data":[{"id":"42","mid":"001abc","song":"晴天","singer":"周杰伦","album":null,"interval":"4分29秒"}]}"#.as_bytes();
        let resp: VkeysSearchResp = serde_json::from_slice(vkeys_qq).unwrap();
        assert_eq!(resp.data.0[0].id.0, Some(42));
        assert_eq!(resp.data.0[0].interval.0, Some(269.0));
        assert!(matches!(resp.data.0[0].song.0, Some(Cow::Borrowed("晴天"))));

        let vkeys_lrc = r#"{"data":{"lrc":"[00:10.00]Hello world\n[00:15.00]Second line\n[00:20.00]Third line","trans":"[00:10.00]你好世界\n[00:15.00]第二行"}}"#.as_bytes();
        let lrc_resp: VkeysLyricResp = parse_json(vkeys_lrc).unwrap();
        let data = lrc_resp.data.0.unwrap();
        let meta = CandidateMeta { title: "Hello".into(), artist: "Singer".into(), album: String::new(), duration_secs: Some(180.0) };
        let matched = try_finish_yrc_or_lrc(
            LyricSource::QqMusic, 80, &meta, false, None, parse_qq_yrc, data.lrc.as_deref(), data.trans.as_deref(),
        )
        .expect("should match non-wbw qq lrc with translation");
        assert_eq!(matched.lines[0].translation.as_deref(), Some("你好世界"));
        assert_eq!(matched.lines[1].translation.as_deref(), Some("第二行"));

        let bad_resp: VkeysSearchResp = serde_json::from_slice(br#"{"data":""}"#).unwrap();
        assert!(bad_resp.data.0.is_empty());

        let ne_mixed: NeLyricResp = serde_json::from_slice(
            br#"{"yrc":"","lrc":{"lyric":"[00:10.00]Line"},"tlyric":[]}"#,
        )
        .unwrap();
        assert!(ne_mixed.yrc.0.is_none());
        assert_eq!(ne_mixed.lrc.0.unwrap().lyric.as_deref(), Some("[00:10.00]Line"));
        assert!(ne_mixed.tlyric.0.is_none());

        // 单笔 null 或异常元素应被 LossyVec 静默跳过而非整包失败
        let lrclib_mixed = br#"[null, "bad", {"trackName":"Ok","artistName":"Artist","syncedLyrics":"[00:10.00]Hi"}]"#;
        let lrclib: LossyVec<LrcLibItem> = parse_json(lrclib_mixed).unwrap();
        assert_eq!(lrclib.0.len(), 1);
        assert_eq!(lrclib.0[0].track_name.as_deref(), Some("Ok"));

        // 带 UTF-8 BOM 的顶层 JSON 与非对象字段应安全解析
        let bom_resp = b"\xEF\xBB\xBF{\"data\":[]}";
        assert!(parse_json::<VkeysLyricResp>(bom_resp).unwrap().data.0.is_none());

        // OptInterval 应拦截 "inf"/"NaN"，OptI64 应拦截超大浮点防止饱和为 i64::MAX
        let bad_nums = br#"{"id":1e30,"interval":"inf"}"#;
        let song: VkeysSong = parse_json(bad_nums).unwrap();
        assert_eq!(song.id.0, None);
        assert_eq!(song.interval.0, None);
        let neg_overflow: VkeysSong = parse_json(br#"{"id":-1e30,"interval":"NaN"}"#).unwrap();
        assert_eq!(neg_overflow.id.0, None);
        assert_eq!(neg_overflow.interval.0, None);
        let ok_float: VkeysSong = parse_json(br#"{"id":-42.0,"interval":"123.5"}"#).unwrap();
        assert_eq!(ok_float.id.0, Some(-42));
        assert_eq!(ok_float.interval.0, Some(123.5));
    }

    #[test]
    fn decodes_kuwo_artist_entities_before_splitting_ampersand() {
        assert_eq!(decode_kuwo_artist("周杰伦&amp;费玉清"), "周杰伦 / 费玉清");
        assert_eq!(decode_kuwo_artist("Guns N&#39; Roses"), "Guns N' Roses");
        assert_eq!(decode_kuwo_artist("Simon &amp; Garfunkel"), "Simon / Garfunkel");
        assert_eq!(strip_em_tags("  晴天  "), "晴天");
        assert_eq!(strip_em_tags("<em>晴天</em>"), "晴天");
    }

    #[test]
    fn includes_alt_pair_in_cn_keywords_and_lrclib_paths() {
        let q_pipe = crate::lyrics::scoring::build_track_query_for_app("chrome.exe", "薛之谦｜租购", "", "", 258.0);
        let cn_keys = search_keywords_cn(&q_pipe);
        assert!(cn_keys.iter().any(|k| k == "薛之谦 租购"));
        assert!(cn_keys.iter().any(|k| k == "租购 薛之谦"));

        let lrclib_paths = build_lrclib_search_paths(&q_pipe);
        assert!(lrclib_paths.iter().any(|p| p.contains("track_name=%E7%A7%9F%E8%B4%AD")));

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
        let lines = finalize_timed_lines(
            vec![
                (30.0, clean_lyric_body("副歌\n第一句")),
                (10.0, clean_lyric_body("主歌第一句")),
                (12.0, String::new()),
                (10.0, clean_lyric_body("同時間譯文")),
            ],
            true,
            true,
        );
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
                src.label_zh(), m.score, m.lines.len(), m.duration_secs, ms, m.matched_title, m.matched_artist, m.lines[0].text
            );
            assert!(m.lines.len() >= 10, "{src:?} too few lines");
            assert!(ms < 3000, "{src:?} too slow: {ms}ms");
        }
    }
}
