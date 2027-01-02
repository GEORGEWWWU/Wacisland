use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;

use crate::config::LyricSource;
use crate::lyrics::http::{http_get, http_post, url_encode};
use crate::lyrics::lrc::{
    attach_translations, clean_lyric_body, evaluate_lyric_quality,
    finalize_sorted_timed_lines, has_cjk_ideograph, has_kana_or_hangul, has_word_by_word_data,
    into_trimmed_string, is_credit_line, is_non_lyric_placeholder, is_pure_zh, parse_lrc,
    parse_netease_yrc, parse_qq_yrc, unescape_lrc_entities, LyricLine,
};
use crate::lyrics::scoring::{
    parse_cn_interval_secs, score_candidate, score_lyric_hint, CandidateMeta, TrackQuery,
};

#[derive(Debug, Clone)]
pub struct SourceMatch {
    pub source: LyricSource,
    pub score: i32,
    pub lines: Vec<LyricLine>,
    pub duration_secs: Option<f64>,
    pub matched_title: String,
    pub matched_artist: String,
    pub lyric_hint_matched: bool,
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
struct OptF64<const ALLOW_CN_INTERVAL: bool = false>(Option<f64>);

impl<'de, const ALLOW_CN_INTERVAL: bool> Deserialize<'de> for OptF64<ALLOW_CN_INTERVAL> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<const ALLOW_CN_INTERVAL: bool>;
        impl<'de, const ALLOW_CN_INTERVAL: bool> Visitor<'de> for V<ALLOW_CN_INTERVAL> {
            type Value = OptF64<ALLOW_CN_INTERVAL>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str(if ALLOW_CN_INTERVAL { "opt interval" } else { "opt f64" })
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                Ok(OptF64(v.is_finite().then_some(v)))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(OptF64(Some(v as f64)))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(OptF64(Some(v as f64)))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                let parsed = if ALLOW_CN_INTERVAL {
                    parse_cn_interval_secs(v)
                } else {
                    None
                }
                .or_else(|| v.trim().parse::<f64>().ok().filter(|n| n.is_finite()));
                Ok(OptF64(parsed))
            }
            ignore_other_json!(OptF64(None), map, seq);
        }
        d.deserialize_any(V::<ALLOW_CN_INTERVAL>)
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

macro_rules! api_structs {
    ($(
        $(#[serde($($smeta:tt)*)])?
        struct $name:ident $(<$lt:lifetime>)? {
            $($(#[serde($($fmeta:tt)*)])? $field:ident : $ty:ty),* $(,)?
        }
    )*) => {
        $(
            #[derive(Deserialize, Default)]
            #[serde(default $(, $($smeta)*)?)]
            struct $name $(<$lt>)? { $($(#[serde($($fmeta)*)])? $field: $ty,)* }
        )*
    };
}

api_structs! {
    struct VkeysSearchResp<'a> { #[serde(borrow)] data: LossyVec<VkeysSong<'a>> }
    struct VkeysSong<'a> {
        id: OptI64, #[serde(borrow)] mid: OptStr<'a>, #[serde(borrow)] song: OptStr<'a>,
        #[serde(borrow)] singer: OptStr<'a>, #[serde(borrow)] album: OptStr<'a>, interval: OptF64<true>,
    }
    struct QqSmartboxResp<'a> { #[serde(borrow)] data: LossyObj<QqSmartboxData<'a>> }
    struct QqSmartboxData<'a> { #[serde(borrow)] song: LossyObj<QqSmartboxSong<'a>> }
    struct QqSmartboxSong<'a> { #[serde(borrow)] itemlist: LossyVec<QqSmartboxItem<'a>> }
    struct QqSmartboxItem<'a> {
        id: OptI64, #[serde(borrow)] mid: OptStr<'a>, #[serde(borrow)] name: OptStr<'a>, #[serde(borrow)] singer: OptStr<'a>,
    }
    struct VkeysLyricResp<'a> { #[serde(borrow)] data: LossyObj<VkeysLyricData<'a>> }
    struct VkeysLyricData<'a> {
        #[serde(borrow)] yrc: OptStr<'a>, #[serde(borrow)] lrc: OptStr<'a>, #[serde(borrow)] rc: OptStr<'a>, #[serde(borrow)] trans: OptStr<'a>,
    }
    struct VkeysLrcOnlyResp<'a> { #[serde(borrow)] data: LossyObj<VkeysLrcOnlyData<'a>> }
    struct VkeysLrcOnlyData<'a> {
        #[serde(borrow)] lrc: OptStr<'a>, #[serde(borrow)] rc: OptStr<'a>, #[serde(borrow)] trans: OptStr<'a>,
    }
    struct QqDirectLyricResp<'a> { #[serde(borrow)] lyric: OptStr<'a>, #[serde(borrow)] trans: OptStr<'a> }
    struct NeSearchResp<'a> { #[serde(borrow)] result: LossyObj<NeSearchResult<'a>> }
    struct NeSearchResult<'a> { #[serde(borrow)] songs: LossyVec<NeSong<'a>> }
    struct NeNamed<'a> { #[serde(borrow)] name: OptStr<'a> }
    struct NeSong<'a> {
        id: OptI64, #[serde(borrow)] name: OptStr<'a>, #[serde(borrow)] artists: LossyVec<NeNamed<'a>>,
        #[serde(borrow)] ar: LossyVec<NeNamed<'a>>, #[serde(borrow)] album: LossyObj<NeNamed<'a>>,
        #[serde(borrow)] al: LossyObj<NeNamed<'a>>, duration: OptF64, dt: OptF64,
    }
    struct NeLyricField<'a> { #[serde(borrow)] lyric: OptStr<'a> }
    struct NeLyricResp<'a> {
        #[serde(borrow)] yrc: LossyObj<NeLyricField<'a>>,
        #[serde(borrow)] lrc: LossyObj<NeLyricField<'a>>,
        #[serde(borrow)] tlyric: LossyObj<NeLyricField<'a>>,
        #[serde(borrow)] ytlrc: LossyObj<NeLyricField<'a>>,
    }
    #[serde(rename_all = "camelCase")]
    struct LrcLibItem<'a> {
        #[serde(borrow)] synced_lyrics: OptStr<'a>, #[serde(borrow)] track_name: OptStr<'a>,
        #[serde(borrow)] artist_name: OptStr<'a>, #[serde(borrow)] album_name: OptStr<'a>, duration: OptF64,
    }
    struct KugouSearchResp<'a> { #[serde(borrow)] data: LossyObj<KugouSearchData<'a>> }
    struct KugouSearchData<'a> { #[serde(borrow)] lists: LossyVec<KugouSong<'a>> }
    #[serde(rename_all = "PascalCase")]
    struct KugouSong<'a> {
        #[serde(borrow)] file_hash: OptStr<'a>, #[serde(borrow)] song_name: OptStr<'a>,
        #[serde(borrow)] singer_name: OptStr<'a>, #[serde(borrow)] album_name: OptStr<'a>, duration: OptF64,
    }
    struct KugouCandResp<'a> { #[serde(borrow)] candidates: LossyVec<KugouCand<'a>> }
    struct KugouCand<'a> { #[serde(borrow)] id: OptStr<'a>, #[serde(borrow)] accesskey: OptStr<'a> }
    struct KugouDlResp<'a> { #[serde(borrow)] content: OptStr<'a> }
    struct KuwoSearchResp<'a> { #[serde(borrow)] abslist: LossyVec<KuwoSong<'a>> }
    #[serde(rename_all = "UPPERCASE")]
    struct KuwoSong<'a> {
        #[serde(borrow)] musicrid: OptStr<'a>, #[serde(borrow)] songname: OptStr<'a>, #[serde(borrow)] name: OptStr<'a>,
        #[serde(borrow)] artist: OptStr<'a>, #[serde(borrow)] album: OptStr<'a>, duration: OptF64,
    }
    struct KuwoLyricResp<'a> { #[serde(borrow)] data: LossyObj<KuwoLyricData<'a>> }
    struct KuwoLyricData<'a> { #[serde(borrow)] lrclist: LossyVec<KuwoLyricRow<'a>>, songinfo: LossyObj<KuwoSongInfo> }
    struct KuwoLyricRow<'a> { time: OptF64, #[serde(borrow, rename = "lineLyric")] line_lyric: OptStr<'a> }
    struct KuwoSongInfo { duration: OptF64 }
}

// ---------------------------------------------------------------------------
// 主入口与共用辅助
// ---------------------------------------------------------------------------

#[inline]
fn is_expired(cancel: &AtomicBool, deadline: Instant) -> bool {
    cancel.load(Ordering::Relaxed) || Instant::now() >= deadline
}

/// 第三方 vkeys 接口探测上限、进程级冷却与取消归责阈值
const VKEYS_PROBE_CAP: Duration = Duration::from_millis(1000);
const VKEYS_COOLDOWN: Duration = Duration::from_secs(90);
const VKEYS_CANCEL_BLAME_AFTER: Duration = Duration::from_millis(500);

static VKEYS_COOLDOWN_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
static VKEYS_MONO_ORIGIN: OnceLock<Instant> = OnceLock::new();

fn vkeys_mono_ms() -> u64 {
    VKEYS_MONO_ORIGIN.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn mark_vkeys_failed(failed: &mut bool) {
    *failed = true;
    let next = vkeys_mono_ms().saturating_add(VKEYS_COOLDOWN.as_millis() as u64);
    VKEYS_COOLDOWN_UNTIL_MS.fetch_max(next, Ordering::Relaxed);
}

/// 统一收口 api.vkeys.cn HTTP 探测：本轮短路、90s 进程级冷却与 1s 上限
fn vkeys_get(path: &str, cancel: &AtomicBool, deadline: Instant, failed: &mut bool) -> Option<Vec<u8>> {
    let until = VKEYS_COOLDOWN_UNTIL_MS.load(Ordering::Relaxed);
    if *failed || is_expired(cancel, deadline) || (until != 0 && vkeys_mono_ms() < until) {
        return None;
    }
    let started = Instant::now();
    if let Some((200, body)) = http_get("api.vkeys.cn", path, "", cancel, deadline.min(started + VKEYS_PROBE_CAP)) {
        return Some(body);
    }
    if !cancel.load(Ordering::Relaxed) || started.elapsed() >= VKEYS_CANCEL_BLAME_AFTER {
        mark_vkeys_failed(failed);
    }
    None
}

/// 解析 vkeys 响应体：成功路径仅解析 1 次 JSON；仅非法 JSON（劫持/错误页）触发冷却
fn parse_vkeys_json<'a, T: Deserialize<'a>>(body: &'a [u8], failed: &mut bool) -> Option<T> {
    if let Some(val) = parse_json(body) {
        return Some(val);
    }
    if serde_json::from_slice::<IgnoredAny>(strip_utf8_bom_bytes(body)).is_err() {
        mark_vkeys_failed(failed);
    }
    None
}

pub fn fetch_from_source(
    source: LyricSource,
    query: &TrackQuery,
    want_wbw: bool,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<SourceMatch> {
    if is_expired(cancel, deadline) {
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

fn clean_kw_title(raw: &str) -> Cow<'_, str> {
    let trimmed = raw.trim();
    if !trimmed.contains(['(', '（', '[', '【', '《']) {
        return Cow::Borrowed(trimmed);
    }
    let stripped = strip_search_noise(trimmed);
    if stripped.is_empty()
        || (stripped.chars().count() < 2 && !stripped.chars().any(crate::lyrics::scoring::is_cjk_ideograph))
    {
        // 剥离括号后只剩单字母（如 "D(Half Moon)" -> "D"）时保留括号正文并展开为空格
        let expanded: String = trimmed
            .chars()
            .map(|c| if matches!(c, '(' | ')' | '（' | '）' | '[' | ']' | '【' | '】') { ' ' } else { c })
            .collect();
        let compact = expanded.split_whitespace().collect::<Vec<_>>().join(" ");
        return if compact.is_empty() { Cow::Borrowed(trimmed) } else { Cow::Owned(compact) };
    }
    Cow::Owned(stripped)
}

fn first_top_level_artist(raw: &str) -> &str {
    let mut depth = 0usize;
    for (idx, ch) in raw.char_indices() {
        match ch {
            '(' | '（' => depth += 1,
            ')' | '）' => depth = depth.saturating_sub(1),
            '/' | ',' | '、' | '&' if depth == 0 => return raw[..idx].trim(),
            _ => {}
        }
    }
    raw.trim()
}

fn primary_artist_kw(raw: &str) -> Cow<'_, str> {
    let first = first_top_level_artist(raw);
    if !first.contains(['(', '（']) {
        return Cow::Borrowed(first);
    }
    let outside = strip_search_noise(first);
    if outside.chars().count() >= 2 {
        return Cow::Owned(outside);
    }
    // 括号外仅 1 字（如 "딘(DEAN)"、"린(LYn)"）时优先使用括号内双语艺名用于检索
    if let Some((open_idx, close)) = first.char_indices().find_map(|(i, c)| match c {
        '(' => Some((i + 1, ')')),
        '（' => Some((i + c.len_utf8(), '）')),
        _ => None,
    }) {
        if let Some(rel) = first[open_idx..].find(close) {
            let inner = first[open_idx..open_idx + rel].trim();
            if inner.chars().count() >= 2 {
                let low = inner.to_ascii_lowercase();
                if !low.starts_with("feat") && !low.starts_with("ft.") && !low.starts_with("with ") {
                    return Cow::Owned(inner.to_string());
                }
            }
        }
    }
    if outside.is_empty() { Cow::Borrowed(first) } else { Cow::Owned(outside) }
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

    let mut keys: Vec<String> = Vec::with_capacity(4);
    let title_cn = clean_kw_title(query.simplified_title());
    let artist_cn = primary_artist_kw(query.simplified_artist());

    if !title_cn.is_empty() {
        if !artist_cn.is_empty() && !query.artist_is_channel {
            push_unique(&mut keys, &format!("{title_cn} {artist_cn}"));
        } else {
            push_unique(&mut keys, &title_cn);
            if query.has_lyric_hint() {
                let hint_kw: String = query.lyric_hint().chars().take(16).collect();
                push_unique(&mut keys, &format!("{title_cn} {hint_kw}"));
            }
        }
    }

    for want_artist in [true, false] {
        for (alt_t_raw, alt_a_raw) in query.alt_simplified_pairs() {
            if keys.len() >= 4 {
                return keys;
            }
            let alt_a = primary_artist_kw(alt_a_raw);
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
            if !primary_artist_kw(alt_a_raw).is_empty() {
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
        lyric_hint_matched: false,
    })
}

fn candidate_top_limit(query: &TrackQuery) -> usize {
    if query.has_lyric_hint() && query.primary_cache.artist_tokens.is_empty() {
        5
    } else {
        3
    }
}

fn apply_lyric_hint(query: &TrackQuery, mut m: SourceMatch) -> SourceMatch {
    if query.has_lyric_hint() {
        let delta = score_lyric_hint(query, &m.lines);
        m.score += delta;
        m.lyric_hint_matched = delta > 0;
    }
    m
}

/// 若带标题歌词线索，仅实证命中正文时立即返回；未命中则暂存最高分继续检查后续同名候选
fn accept_candidate_match(
    query: &TrackQuery,
    best: &mut Option<SourceMatch>,
    raw: SourceMatch,
) -> Option<SourceMatch> {
    let m = apply_lyric_hint(query, raw);
    if !query.has_lyric_hint() || m.lyric_hint_matched {
        return Some(m);
    }
    if best.as_ref().is_none_or(|b| m.score > b.score) {
        *best = Some(m);
    }
    None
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
    raw_yrc_trans: Option<&str>,
) -> Option<SourceMatch> {
    let trans = raw_trans.unwrap_or("");
    if want_wbw {
        if let Some(yrc) = raw_yrc.filter(|s| !s.is_empty()) {
            let mut yrc_lines = parse_yrc(yrc);
            if has_word_by_word_data(&yrc_lines) {
                let mut skip_tlyric = false;
                if let Some(ytrans) = raw_yrc_trans.filter(|s| !s.is_empty()) {
                    let attached = attach_translations(&mut yrc_lines, ytrans, false);
                    let vocal_count = yrc_lines.iter().filter(|l| !is_credit_line(&l.text)).count();
                    // ytlrc 覆盖率足够时跳过 tlyric，防止 // 留白被邻句偏移译文跨句污染并省去重复解析
                    skip_tlyric = attached > 0 && attached * 5 >= vocal_count * 4;
                }
                if !skip_tlyric && !trans.is_empty() {
                    attach_translations(&mut yrc_lines, trans, false);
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
            attach_translations(&mut lines, trans, true);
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

fn needs_qq_translation_backfill(lines: &[LyricLine]) -> bool {
    if lines.iter().any(|l| l.translation.is_some()) {
        return false;
    }
    lines
        .iter()
        .filter(|l| !is_credit_line(&l.text) && looks_like_foreign_lyric(&l.text))
        .count()
        >= 2
}

fn try_vkeys_qq_lyric(
    path: &str,
    score: i32,
    meta: &CandidateMeta,
    want_wbw: bool,
    cancel: &AtomicBool,
    deadline: Instant,
    vkeys_failed: &mut bool,
) -> Option<SourceMatch> {
    let body = vkeys_get(path, cancel, deadline, vkeys_failed)?;
    if want_wbw {
        let VkeysLyricResp { data: LossyObj(Some(data)) } = parse_vkeys_json(&body, vkeys_failed)? else {
            return None;
        };
        try_finish_yrc_or_lrc(
            LyricSource::QqMusic,
            score,
            meta,
            true,
            data.yrc.as_deref(),
            parse_qq_yrc,
            data.lrc.as_deref(),
            data.trans.as_deref(),
            None,
        )
    } else {
        let VkeysLrcOnlyResp { data: LossyObj(Some(data)) } = parse_vkeys_json(&body, vkeys_failed)? else {
            return None;
        };
        try_finish_yrc_or_lrc(
            LyricSource::QqMusic,
            score,
            meta,
            false,
            None,
            parse_qq_yrc,
            data.lrc.as_deref(),
            data.trans.as_deref(),
            None,
        )
    }
}

fn backfill_qq_translation_via_vkeys(
    path: &str,
    lines: &mut [LyricLine],
    cancel: &AtomicBool,
    deadline: Instant,
    vkeys_failed: &mut bool,
) {
    let Some(body) = vkeys_get(path, cancel, deadline, vkeys_failed) else {
        return;
    };
    let Some(VkeysLrcOnlyResp { data: LossyObj(Some(data)) }) = parse_vkeys_json(&body, vkeys_failed) else {
        return;
    };
    if let Some(trans) = data.trans.as_deref().filter(|s| !s.is_empty()) {
        attach_translations(lines, trans, true);
    }
}

/// 提取指定 XML 标签闭合边界内的 CDATA 内容，避免前缀碰撞与空标签跨标签吞噬
fn extract_xml_cdata<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut rest = xml;
    while let Some(pos) = rest.find(&open) {
        let after = &rest[pos + open.len()..];
        if !matches!(after.as_bytes().first(), Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')) {
            rest = after;
            continue;
        }
        let gt = after.find('>')?;
        if after[..gt].trim_end().ends_with('/') {
            return None;
        }
        let inner = &after[gt + 1..];
        let body = &inner[..inner.find(&close)?];
        let val = &body[body.find("<![CDATA[")? + 9..];
        let s = val[..val.find("]]>")?].trim();
        return (!s.is_empty()).then_some(s);
    }
    None
}

/// 剥离 QQ 官方 QRC 解密后的 `<Lyric_1 LyricContent="..."/>` XML 外壳并反转义实体
fn extract_qrc_lyric_content(raw: &str) -> Cow<'_, str> {
    let body = raw
        .find("LyricContent=")
        .and_then(|pos| {
            let mut chars = raw[pos + 13..].chars();
            let quote = chars.next().filter(|&c| c == '"' || c == '\'')?;
            let val = chars.as_str();
            let close = if quote == '"' { "\"/>" } else { "'/>" };
            let end = val.find(close).or_else(|| val.find(quote))?;
            Some(&val[..end])
        })
        .unwrap_or(raw)
        .trim_start_matches('\u{FEFF}');
    unescape_lrc_entities(body)
}

/// 通过 QQ 官方 lyric_download 接口获取加密 QRC 并本地解密，作为 vkeys 不可用时 QQ 逐字歌词兜底
fn fetch_qq_official_qrc(
    song_id: i64,
    score: i32,
    meta: &CandidateMeta,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Option<SourceMatch> {
    let path = format!("/qqmusic/fcgi-bin/lyric_download.fcg?version=15&miniversion=99&lrctype=4&musicid={song_id}");
    let (200, body) = http_get("c.y.qq.com", &path, "Referer: https://y.qq.com/\r\n", cancel, deadline)? else {
        return None;
    };
    let xml = String::from_utf8_lossy(&body);
    let qrc_text = crate::lyrics::qrc::decrypt_qrc_text(extract_xml_cdata(&xml, "content")?)?;
    let mut lines = parse_qq_yrc(&extract_qrc_lyric_content(&qrc_text));
    if !has_word_by_word_data(&lines) {
        return None;
    }
    if let Some(trans_raw) = extract_xml_cdata(&xml, "contentts") {
        if let Some(trans_text) = crate::lyrics::qrc::decrypt_qrc_text(trans_raw) {
            let trans = extract_qrc_lyric_content(&trans_text);
            if !trans.trim().is_empty() {
                attach_translations(&mut lines, &trans, false);
            }
        }
    }
    finish_match_lines(LyricSource::QqMusic, score, lines, meta.duration_secs, meta.title.clone(), meta.artist.clone())
}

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
    // 单一短路旗标：vkeys 任一阶段失败后，本轮搜索/歌词/译文补挂全部跳过（配合进程级冷却）
    let mut vkeys_failed = false;
    let mut best: Option<SourceMatch> = None;

    for kw in &keywords {
        if is_expired(cancel, deadline) {
            break;
        }
        let mut picks: Vec<QqPick> = Vec::new();
        let word = url_encode(kw);

        let vkeys_path = format!("/v2/music/tencent/search/song?word={word}");
        if let Some(body) = vkeys_get(&vkeys_path, cancel, deadline, &mut vkeys_failed) {
            if let Some(resp) = parse_vkeys_json::<VkeysSearchResp>(&body, &mut vkeys_failed) {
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

        if picks.is_empty() && !is_expired(cancel, deadline) {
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

        let deduped = take_top_n_dedup(picks, candidate_top_limit(query), |p| p.score, |p| {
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
            if is_expired(cancel, deadline) {
                return best;
            }

            let vkeys_path = picked
                .mid
                .as_ref()
                .map(|mid| format!("/v2/music/tencent/lyric?mid={}", url_encode(mid)))
                .or_else(|| picked.id.map(|id| format!("/v2/music/tencent/lyric?id={id}")));

            if want_wbw {
                if let Some(ref path) = vkeys_path {
                    if let Some(res) = try_vkeys_qq_lyric(
                        path, picked.score, &picked.meta, true, cancel, deadline, &mut vkeys_failed,
                    ) {
                        if let Some(hit) = accept_candidate_match(query, &mut best, res) {
                            return Some(hit);
                        }
                        continue;
                    }
                }
                // vkeys 不可用时走 QQ 官方 lyric_download 的加密 QRC 并本地解密（逐字兜底）
                if let Some(id) = picked.id {
                    if let Some(res) =
                        fetch_qq_official_qrc(id, picked.score, &picked.meta, cancel, deadline)
                    {
                        if let Some(hit) = accept_candidate_match(query, &mut best, res) {
                            return Some(hit);
                        }
                        continue;
                    }
                }
            }

            // 非逐字优先直连 c.y.qq.com 保持官方 CDN 低延迟与 WBW 熔断生效；外语缺译文时再按需通过 vkeys 补挂
            if let Some(ref mid) = picked.mid {
                let lrc_path = format!("/lyric/fcgi-bin/fcg_query_lyric_new.fcg?songmid={}&format=json&nobase64=1", url_encode(mid));
                if let Some((200, body)) = http_get("c.y.qq.com", &lrc_path, "Referer: https://y.qq.com/\r\n", cancel, deadline) {
                    if let Some(resp) = parse_json::<QqDirectLyricResp>(&body) {
                        if let Some(mut res) = try_finish_yrc_or_lrc(
                            LyricSource::QqMusic, picked.score, &picked.meta, false,
                            None, parse_qq_yrc, resp.lyric.as_deref(), resp.trans.as_deref(), None,
                        ) {
                            if needs_qq_translation_backfill(&res.lines) {
                                if let Some(ref path) = vkeys_path {
                                    backfill_qq_translation_via_vkeys(
                                        path, &mut res.lines, cancel, deadline, &mut vkeys_failed,
                                    );
                                }
                            }
                            if let Some(hit) = accept_candidate_match(query, &mut best, res) {
                                return Some(hit);
                            }
                            continue;
                        }
                    }
                }
            }

            if !want_wbw {
                if let Some(ref path) = vkeys_path {
                    if let Some(res) = try_vkeys_qq_lyric(
                        path, picked.score, &picked.meta, false, cancel, deadline, &mut vkeys_failed,
                    ) {
                        if let Some(hit) = accept_candidate_match(query, &mut best, res) {
                            return Some(hit);
                        }
                    }
                }
            }
        }
    }

    best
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
    // 本轮 vkeys 短路旗标：搜索兜底或歌词任一次失败后，后续关键词/候选不再重复卡 1s 探测
    let mut vkeys_failed = false;
    let mut best: Option<SourceMatch> = None;

    for kw in &keywords {
        if is_expired(cancel, deadline) {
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

        if picks.is_empty() && !is_expired(cancel, deadline) {
            let path = format!("/v2/music/netease?word={word}");
            if let Some(body) = vkeys_get(&path, cancel, deadline, &mut vkeys_failed) {
                if let Some(resp) = parse_vkeys_json::<VkeysSearchResp>(&body, &mut vkeys_failed) {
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

        let deduped = take_top_n_dedup(picks, candidate_top_limit(query), |p| p.score, |p| tried_ids.insert(p.id));
        for picked in deduped {
            if is_expired(cancel, deadline) {
                return best;
            }

            let lyric_path = if want_wbw {
                format!("/api/song/lyric?id={}&lv=-1&kv=-1&tv=-1&yv=1&ytv=-1", picked.id)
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
                        resp.ytlrc.0.as_ref().and_then(|f| f.lyric.as_deref()),
                    ) {
                        if let Some(hit) = accept_candidate_match(query, &mut best, res) {
                            return Some(hit);
                        }
                        continue;
                    }
                }
            }

            if !is_expired(cancel, deadline) {
                let path = format!("/v2/music/netease/lyric?id={}", picked.id);
                if let Some(body) = vkeys_get(&path, cancel, deadline, &mut vkeys_failed) {
                    if want_wbw {
                        if let Some(VkeysLyricResp { data: LossyObj(Some(data)) }) = parse_vkeys_json::<VkeysLyricResp>(&body, &mut vkeys_failed) {
                            let raw_lrc = data.lrc.as_deref().filter(|s| !s.is_empty()).or(data.rc.as_deref());
                            if let Some(res) = try_finish_yrc_or_lrc(
                                LyricSource::Netease, picked.score, &picked.meta, true,
                                data.yrc.as_deref(), parse_netease_yrc, raw_lrc, data.trans.as_deref(), None,
                            ) {
                                if let Some(hit) = accept_candidate_match(query, &mut best, res) {
                                    return Some(hit);
                                }
                            }
                        }
                    } else if let Some(VkeysLrcOnlyResp { data: LossyObj(Some(data)) }) = parse_vkeys_json::<VkeysLrcOnlyResp>(&body, &mut vkeys_failed) {
                        let raw_lrc = data.lrc.as_deref().filter(|s| !s.is_empty()).or(data.rc.as_deref());
                        if let Some(res) = try_finish_yrc_or_lrc(
                            LyricSource::Netease, picked.score, &picked.meta, false,
                            None, parse_netease_yrc, raw_lrc, data.trans.as_deref(), None,
                        ) {
                            if let Some(hit) = accept_candidate_match(query, &mut best, res) {
                                return Some(hit);
                            }
                        }
                    }
                }
            }
        }
    }

    best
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

    let clean_t = clean_kw_title(&query.clean_title);
    let clean_a = primary_artist_kw(&query.clean_artist);
    let use_strict = !clean_a.is_empty() && !query.artist_is_channel;
    if use_strict {
        push_unique(&mut paths, format!("/api/search?track_name={}&artist_name={}", url_encode(&clean_t), url_encode(&clean_a)));
    } else if !clean_t.is_empty() {
        push_unique(&mut paths, format!("/api/search?q={}", url_encode(&clean_t)));
    }

    for want_artist in [true, false] {
        for (alt_t, alt_a) in &query.alt_pairs {
            if paths.len() >= 5 { return paths; }
            let ct = clean_kw_title(alt_t);
            let ca = primary_artist_kw(alt_a);
            if !ct.is_empty() && (!ca.is_empty()) == want_artist {
                let p = if want_artist {
                    format!("/api/search?track_name={}&artist_name={}", url_encode(&ct), url_encode(&ca))
                } else {
                    format!("/api/search?q={}", url_encode(&ct))
                };
                push_unique(&mut paths, p);
            }
        }
    }

    if paths.len() < 5 && use_strict && !clean_t.is_empty() {
        push_unique(&mut paths, format!("/api/search?q={}", url_encode(&clean_t)));
    }
    for (alt_t, alt_a) in &query.alt_pairs {
        if paths.len() >= 5 { return paths; }
        let ct = clean_kw_title(alt_t);
        if !ct.is_empty() && !alt_a.is_empty() {
            push_unique(&mut paths, format!("/api/search?q={}", url_encode(&ct)));
        }
    }

    let simp_title = clean_kw_title(query.simplified_title());
    if paths.len() < 5 && !simp_title.is_empty() && simp_title != clean_t {
        push_unique(&mut paths, format!("/api/search?q={}", url_encode(&simp_title)));
    }
    for (alt_simp_t, _) in query.alt_simplified_pairs() {
        if paths.len() >= 5 { break; }
        let ct = clean_kw_title(alt_simp_t);
        if !ct.is_empty() {
            push_unique(&mut paths, format!("/api/search?q={}", url_encode(&ct)));
        }
    }

    paths
}

fn fetch_lrclib(query: &TrackQuery, cancel: &AtomicBool, deadline: Instant) -> Option<SourceMatch> {
    let mut best: Option<SourceMatch> = None;
    for path in build_lrclib_search_paths(query) {
        if is_expired(cancel, deadline) {
            break;
        }
        if let Some(hit) = query_lrclib_path(&path, query, cancel, deadline) {
            if !query.has_lyric_hint() || hit.lyric_hint_matched {
                return Some(hit);
            }
            if best.as_ref().is_none_or(|b| hit.score > b.score) {
                best = Some(hit);
            }
        }
    }
    best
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
        if let Some(raw_cand) = finish_match(LyricSource::LrcLib, meta_score, synced, duration_secs, meta.title, meta.artist) {
            let candidate = apply_lyric_hint(query, raw_cand);
            if best.as_ref().is_none_or(|b| candidate.score > b.score) {
                best = Some(candidate);
            }
        }
    }
    best
}

fn fetch_kugou(query: &TrackQuery, cancel: &AtomicBool, deadline: Instant) -> Option<SourceMatch> {
    let mut tried_hashes: HashSet<String> = HashSet::new();
    let mut best: Option<SourceMatch> = None;

    for kw in search_keywords_cn(query) {
        if is_expired(cancel, deadline) {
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

        let top = take_top_n_dedup(ranked, candidate_top_limit(query), |r| r.0, |r| tried_hashes.insert(r.1.clone()));
        for (meta_score, hash, duration_secs, title, artist) in top {
            if is_expired(cancel, deadline) {
                return best;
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
                if let Some(hit) = accept_candidate_match(query, &mut best, matched) {
                    return Some(hit);
                }
            }
        }
    }
    best
}

fn fetch_kuwo(query: &TrackQuery, cancel: &AtomicBool, deadline: Instant) -> Option<SourceMatch> {
    let mut tried_rids: HashSet<String> = HashSet::new();
    let mut best: Option<SourceMatch> = None;

    for kw in search_keywords_cn(query) {
        if is_expired(cancel, deadline) {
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

        let top = take_top_n_dedup(ranked, candidate_top_limit(query), |r| r.0, |r| tried_rids.insert(r.1.clone()));
        for (meta_score, rid, duration_secs, title, artist) in top {
            if is_expired(cancel, deadline) {
                return best;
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
            let lines = parse_kuwo_lrclist(raw_entries);
            let api_dur = data.songinfo.0.and_then(|s| s.duration.0).filter(|&d| d > 1.0);
            if let Some(matched) = finish_match_lines(LyricSource::Kuwo, meta_score, lines, duration_secs.or(api_dur), title, artist) {
                if let Some(hit) = accept_candidate_match(query, &mut best, matched) {
                    return Some(hit);
                }
            }
        }
    }
    best
}

fn looks_like_foreign_lyric(s: &str) -> bool {
    has_kana_or_hangul(s) || (!has_cjk_ideograph(s) && s.chars().any(|c| c.is_alphabetic()))
}

fn is_kuwo_shifted_bilingual(entries: &[(f64, String)], groups: &[(usize, usize)]) -> bool {
    let (mut pair_count, mut leading_blank_foreign) = (0usize, 0usize);
    let (mut trans_before_foreign, mut foreign_before_trans) = (0usize, 0usize);

    for &(start, end) in groups {
        if end - start < 2 {
            continue;
        }
        let slice = &entries[start..end];
        if slice.iter().all(|(_, s)| is_non_lyric_placeholder(s) || is_credit_line(s)) {
            continue;
        }
        pair_count += 1;
        let a = slice[0].1.trim();
        let last_non_empty = slice[1..]
            .iter()
            .rev()
            .map(|(_, s)| s.trim())
            .find(|s| !is_non_lyric_placeholder(s));
        let Some(b) = last_non_empty else { continue };

        if is_non_lyric_placeholder(a) {
            if looks_like_foreign_lyric(b) {
                leading_blank_foreign += 1;
            }
            continue;
        }
        // 3 行组如 [罗马音, 上句中文译文, 本句外语原文]：检查原文前是否含纯中文译文
        let has_zh_before = slice[..slice.len() - 1]
            .iter()
            .any(|(_, s)| !is_non_lyric_placeholder(s) && is_pure_zh(s.trim()));
        if has_zh_before && looks_like_foreign_lyric(b) {
            trans_before_foreign += 1;
        } else if looks_like_foreign_lyric(a) && is_pure_zh(b) {
            foreign_before_trans += 1;
        }
    }

    // 必须具备正向错位双语证据且压倒反向同位，杜绝纯中文清屏空行歌与正常同位双语误判
    if trans_before_foreign < 2 || trans_before_foreign <= foreign_before_trans * 2 {
        return false;
    }
    if trans_before_foreign * 3 >= pair_count {
        return true;
    }
    let first_single = groups.first().is_some_and(|&(s, e)| e - s == 1);
    let last_single = groups.last().is_some_and(|&(s, e)| e - s == 1);
    pair_count >= 3 && (leading_blank_foreign >= 1 || (first_single && last_single))
}

fn parse_kuwo_lrclist(mut raw_entries: Vec<(f64, String)>) -> Vec<LyricLine> {
    raw_entries.retain(|(t, _)| t.is_finite() && *t >= 0.0);
    if raw_entries.is_empty() {
        return Vec::new();
    }
    raw_entries.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut groups: Vec<(usize, usize)> = Vec::with_capacity(raw_entries.len());
    let mut start = 0usize;
    while start < raw_entries.len() {
        let base_ts = raw_entries[start].0;
        let mut end = start + 1;
        while end < raw_entries.len() && (raw_entries[end].0 - base_ts).abs() < 0.005 {
            end += 1;
        }
        groups.push((start, end));
        start = end;
    }

    if !is_kuwo_shifted_bilingual(&raw_entries, &groups) {
        return finalize_sorted_timed_lines(raw_entries);
    }

    // 酷我双语 lrclist 将上一句译文放在下一句时间戳首位、原文紧随其后，并常以尾行单条译文收束
    let (mut first_zh, mut second_zh, mut both_count) = (0usize, 0usize, 0usize);
    for &(s, e) in &groups {
        if e - s >= 2 {
            let a = raw_entries[s].1.trim();
            let b = raw_entries[e - 1].1.trim();
            if !is_non_lyric_placeholder(a) && !is_non_lyric_placeholder(b) {
                both_count += 1;
                if is_pure_zh(a) { first_zh += 1; }
                if is_pure_zh(b) { second_zh += 1; }
            }
        }
    }
    let trans_mostly_zh = both_count >= 2 && first_zh * 2 > both_count && first_zh > second_zh;

    // 跳过末尾纯空行与尾部翻译/版权署名行，定位真正的末句收尾槽位
    let last_substantive_idx = groups
        .iter()
        .rposition(|&(s, e)| {
            raw_entries[s..e]
                .iter()
                .any(|(_, t)| !is_non_lyric_placeholder(t) && !is_credit_line(t))
        })
        .unwrap_or(groups.len() - 1);

    let mut lines: Vec<LyricLine> = Vec::with_capacity(groups.len());
    let mut pending_empty_ts: Option<f64> = None;

    let attach_prev = |lines: &mut Vec<LyricLine>, raw: String| {
        let tr = raw.trim();
        if !is_non_lyric_placeholder(tr) && !is_credit_line(tr) {
            if let Some(prev) = lines.last_mut() {
                if prev.translation.is_none() && !prev.text.eq_ignore_ascii_case(tr) {
                    prev.translation = Some(into_trimmed_string(raw));
                }
            }
        }
    };

    for (idx, &(s, e)) in groups.iter().enumerate() {
        let ts = raw_entries[s].0;
        let len = e - s;
        let orig = if len >= 2 {
            // 优先选最后一个非空外语（或最后一个非空项）为本句原文，其前方优先选纯中文附挂上一句译文
            let orig_pos = (s + 1..e)
                .rev()
                .find(|&i| !is_non_lyric_placeholder(&raw_entries[i].1) && looks_like_foreign_lyric(&raw_entries[i].1))
                .or_else(|| (s + 1..e).rev().find(|&i| !is_non_lyric_placeholder(&raw_entries[i].1)));
            let trans_end = orig_pos.unwrap_or(e);
            let trans_pos = (s..trans_end)
                .find(|&i| !is_non_lyric_placeholder(&raw_entries[i].1) && !is_credit_line(&raw_entries[i].1) && is_pure_zh(&raw_entries[i].1))
                .or_else(|| (s..trans_end).find(|&i| !is_non_lyric_placeholder(&raw_entries[i].1) && !is_credit_line(&raw_entries[i].1)));
            if let Some(tp) = trans_pos {
                attach_prev(&mut lines, std::mem::take(&mut raw_entries[tp].1));
            }
            orig_pos.map(|op| std::mem::take(&mut raw_entries[op].1))
        } else {
            let single = std::mem::take(&mut raw_entries[s].1);
            let trimmed = single.trim();
            if is_non_lyric_placeholder(trimmed) {
                None
            } else if idx > last_substantive_idx {
                // 尾随版权/翻译署名行直接忽略，不抢占末句译文位置
                continue;
            } else {
                let prev_needs_trans = pending_empty_ts.is_none()
                    && lines
                        .last()
                        .is_some_and(|p| p.translation.is_none() && !is_credit_line(&p.text));
                let is_tail_trans = idx == last_substantive_idx && prev_needs_trans;
                let is_mid_closing_trans = idx < last_substantive_idx
                    && prev_needs_trans
                    && trans_mostly_zh
                    && is_pure_zh(trimmed)
                    && !is_credit_line(trimmed)
                    && lines.last().is_some_and(|p| looks_like_foreign_lyric(&p.text));
                if is_tail_trans || is_mid_closing_trans {
                    attach_prev(&mut lines, single);
                    continue;
                }
                Some(single)
            }
        };

        let Some(body) = orig else {
            let same_ts_as_prev = lines.last().is_some_and(|p| (ts - p.time_secs).abs() < 0.005);
            if !same_ts_as_prev && pending_empty_ts.is_none() && !lines.is_empty() {
                pending_empty_ts = Some(ts);
            }
            continue;
        };
        if let Some(empty_ts) = pending_empty_ts.take() {
            if ts - empty_ts >= 4.5 {
                if let Some(prev) = lines.last_mut() {
                    prev.explicit_interlude_after = true;
                }
            }
        }
        lines.push(LyricLine {
            time_secs: ts,
            text: into_trimmed_string(body),
            translation: None,
            explicit_interlude_after: false,
            words: Vec::new(),
        });
    }

    lines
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
    let (mut quote, mut escaped) = (None::<char>, false);
    for ch in raw.chars() {
        if let Some(q) = quote {
            if escaped {
                if q == '\'' {
                    match ch {
                        '\'' => out.push('\''),
                        '"' => out.push_str("\\\""),
                        '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't' | 'u' => { out.push('\\'); out.push(ch); }
                        other => out.push(other),
                    }
                } else {
                    out.push('\\');
                    out.push(ch);
                }
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
                out.push('"');
            } else if q == '\'' && ch == '"' {
                out.push_str("\\\"");
            } else if (ch as u32) < 0x20 {
                out.push(' ');
            } else {
                out.push(ch);
            }
        } else if matches!(ch, '\'' | '"') {
            quote = Some(ch);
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
            LyricSource::QqMusic, 80, &meta, false, None, parse_qq_yrc, data.lrc.as_deref(), data.trans.as_deref(), None,
        )
        .expect("should match non-wbw qq lrc with translation");
        assert_eq!(matched.lines[0].translation.as_deref(), Some("你好世界"));
        assert_eq!(matched.lines[1].translation.as_deref(), Some("第二行"));

        let bad_resp: VkeysSearchResp = serde_json::from_slice(br#"{"data":""}"#).unwrap();
        assert!(bad_resp.data.0.is_empty());

        let ne_mixed: NeLyricResp = serde_json::from_slice(
            br#"{"yrc":"","lrc":{"lyric":"[00:10.00]Line"},"tlyric":[],"ytlrc":null}"#,
        )
        .unwrap();
        assert!(ne_mixed.yrc.0.is_none());
        assert_eq!(ne_mixed.lrc.0.unwrap().lyric.as_deref(), Some("[00:10.00]Line"));
        assert!(ne_mixed.tlyric.0.is_none());
        assert!(ne_mixed.ytlrc.0.is_none());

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

        // 双语括号艺名与短主干括号歌名（如 "딘(DEAN) - D(Half Moon)"、"love poem（情诗） - IU (李知恩)"）
        let q_dean = crate::lyrics::scoring::build_track_query_for_app(
            "chrome.exe",
            "딘(DEAN) - D(Half Moon) / 토키노 메리 (常乃メリ Tokino Mary) LIVE Cover",
            "Sumi_0v0",
            "",
            227.0,
        );
        let dean_keys = search_keywords_cn(&q_dean);
        assert!(dean_keys.iter().any(|k| k == "D Half Moon DEAN"), "{dean_keys:?}");
        let dean_paths = build_lrclib_search_paths(&q_dean);
        assert!(dean_paths.iter().any(|p| p == "/api/search?track_name=D%20Half%20Moon&artist_name=DEAN"), "{dean_paths:?}");

        let q_iu = crate::lyrics::scoring::build_track_query_for_app(
            "chrome.exe",
            "love poem（情诗） - IU (李知恩)｜토키노 메리 完整翻唱",
            "猫屋町レン",
            "",
            248.0,
        );
        let iu_keys = search_keywords_cn(&q_iu);
        assert!(iu_keys.iter().any(|k| k == "love poem IU"), "{iu_keys:?}");

        // 括号内含 "/" 的多语艺名不得在括号内部截断产生未闭合括号
        assert_eq!(primary_artist_kw("IU (李知恩 / 아이유)"), "IU");
        assert_eq!(primary_artist_kw("선우정아 (Feat. 아이유 / IU)"), "선우정아");
        assert_eq!(primary_artist_kw("딘(DEAN) / 아이유(IU)"), "DEAN");
    }

    #[test]
    fn kuwo_shared_finalize_sorts_before_marking_interlude() {
        let lines = parse_kuwo_lrclist(vec![
            (30.0, clean_lyric_body("副歌\n第一句")),
            (10.0, clean_lyric_body("主歌第一句")),
            (12.0, String::new()),
            (10.0, clean_lyric_body("同時間譯文")),
        ]);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "主歌第一句");
        assert_eq!(lines[0].translation.as_deref(), Some("同時間譯文"));
        assert!(lines[0].explicit_interlude_after);
        assert_eq!(lines[1].text, "副歌 第一句");
    }

    #[test]
    fn kuwo_shifted_bilingual_restores_original_and_aligns_translations() {
        // 复现酷我真实外语歌 lrclist 结构（Fearless / 夜に駆ける）：上一句译文位于下一句时间戳首位
        let lines = parse_kuwo_lrclist(vec![
            (0.0, "Fearless - Taylor Swift".into()),
            (5.08, String::new()),
            (5.08, "Lyrics by：Taylor Swift".into()),
            (20.35, String::new()),
            (20.35, "There's something 'bout the way".into()),
            (25.46, "雨后的街道散发着别样的魅力".into()),
            (25.46, "There's a glow off the pavement".into()),
            (30.26, "人行道上映射出微光".into()),
            (30.26, "Oh yeah".into()),
            (35.0, String::new()),
            (35.0, "We're driving down the road".into()),
            (40.0, "沿着小道缓缓驶过".into()),
        ]);
        assert_eq!(lines.len(), 6);
        assert_eq!(lines[2].text, "There's something 'bout the way");
        assert_eq!(lines[2].translation.as_deref(), Some("雨后的街道散发着别样的魅力"));
        assert_eq!(lines[3].text, "There's a glow off the pavement");
        assert_eq!(lines[3].translation.as_deref(), Some("人行道上映射出微光"));
        assert_eq!(lines[4].text, "Oh yeah");
        assert_eq!(lines[4].translation, None);
        assert_eq!(lines[5].text, "We're driving down the road");
        assert_eq!(lines[5].translation.as_deref(), Some("沿着小道缓缓驶过"));

        // 无 credit 行的日语错位双语也应正确识别并还原末句译文
        let jp = parse_kuwo_lrclist(vec![
            (1.8, "沈むように溶けてゆくように".into()),
            (9.2, "像是沉溺溶化一般".into()),
            (9.2, "二人だけの空が広がる夜に".into()),
            (31.58, "在只有你我二人的广阔夜空之下".into()),
            (31.58, "「さよなら」だけだった".into()),
            (34.29, "你只留下了一句「再见了」".into()),
            (34.29, "二人今 夜に駆け出していく".into()),
            (40.0, "两人现在 向夜晚飞奔而去".into()),
        ]);
        assert_eq!(jp.len(), 4);
        assert_eq!(jp[0].text, "沈むように溶けてゆくように");
        assert_eq!(jp[0].translation.as_deref(), Some("像是沉溺溶化一般"));
        assert_eq!(jp[3].text, "二人今 夜に駆け出していく");
        assert_eq!(jp[3].translation.as_deref(), Some("两人现在 向夜晚飞奔而去"));
    }

    #[test]
    fn kuwo_monolingual_blank_clears_and_inline_bilingual_not_misdetected_as_shifted() {
        // 纯中文歌带多组同时间戳清屏空行，不得误判错位且不得吞掉最后一句主歌词
        let cn = parse_kuwo_lrclist(vec![
            (10.0, String::new()),
            (10.0, "故事的小黄花".into()),
            (15.0, String::new()),
            (15.0, "从出生那年就飘着".into()),
            (20.0, String::new()),
            (20.0, "童年的荡秋千".into()),
            (25.0, "随记忆一直晃到现在".into()),
        ]);
        assert_eq!(cn.len(), 4);
        assert_eq!(cn[3].text, "随记忆一直晃到现在");
        assert_eq!(cn[2].translation, None);

        // 标准同位双语夹杂空行或 // 占位时，原文与译文不得反转
        let inline = parse_kuwo_lrclist(vec![
            (10.0, "Hello world".into()),
            (10.0, "你好世界".into()),
            (15.0, String::new()),
            (15.0, "Second line".into()),
            (20.0, "Third line".into()),
            (20.0, "第三句".into()),
            (25.0, "Fourth line".into()),
            (25.0, "第四句".into()),
        ]);
        assert_eq!(inline.len(), 4);
        assert_eq!(inline[0].text, "Hello world");
        assert_eq!(inline[0].translation.as_deref(), Some("你好世界"));
        assert_eq!(inline[2].text, "Third line");
        assert_eq!(inline[2].translation.as_deref(), Some("第三句"));
    }

    #[test]
    fn kuwo_shifted_bilingual_handles_multi_credit_tail_mid_interlude_and_triplets() {
        // 开头双条同时间戳 credit + 三行组 + 中段单条收束译文 + 含假名尾译 + 尾部翻译署名与空行
        let lines = parse_kuwo_lrclist(vec![
            (0.0, "作词：A".into()),
            (0.0, "作曲：B".into()),
            (10.0, "沈むように溶けてゆくように".into()),
            (15.0, "shizumu you ni".into()),
            (15.0, "像是沉溺溶化一般".into()),
            (15.0, "二人だけの空が広がる夜に".into()),
            (20.0, "在只有你我二人的夜空之下".into()),
            (20.0, "We keep running".into()),
            (25.0, "我们继续奔跑".into()),
            (40.0, "「さよなら」だけだった".into()),
            (45.0, "你只留下「さよなら」".into()),
            (48.0, "翻译：测试员".into()),
            (50.0, String::new()),
        ]);
        assert_eq!(lines.len(), 5);
        assert!(is_credit_line(&lines[0].text));
        assert_eq!(lines[1].text, "沈むように溶けてゆくように");
        assert_eq!(lines[1].translation.as_deref(), Some("像是沉溺溶化一般"));
        assert_eq!(lines[2].text, "二人だけの空が広がる夜に");
        assert_eq!(lines[2].translation.as_deref(), Some("在只有你我二人的夜空之下"));
        assert_eq!(lines[3].text, "We keep running");
        assert_eq!(lines[3].translation.as_deref(), Some("我们继续奔跑"));
        assert!(!lines[3].explicit_interlude_after);
        assert_eq!(lines[4].text, "「さよなら」だけだった");
        assert_eq!(lines[4].translation.as_deref(), Some("你只留下「さよなら」"));

        // 末组为 [末句译文, ""]（!last_single）也应正确挂上末句译文
        let tail_blank_pair = parse_kuwo_lrclist(vec![
            (10.0, "First line".into()),
            (15.0, "第一句".into()),
            (15.0, "Second line".into()),
            (20.0, "第二句".into()),
            (20.0, "Third line".into()),
            (25.0, "第三句".into()),
            (25.0, String::new()),
        ]);
        assert_eq!(tail_blank_pair.len(), 3);
        assert_eq!(tail_blank_pair[2].text, "Third line");
        assert_eq!(tail_blank_pair[2].translation.as_deref(), Some("第三句"));
    }

    #[test]
    fn netease_yrc_prefers_ytlrc_when_tlyric_drifts_beyond_tolerance() {
        let yrc = "\
[20220,2280](20220,300,0)There's (20520,630,0)something\n\
[25410,2700](25410,360,0)There's (25770,500,0)glow\n\
[28110,2040](28110,180,0)You (28290,480,0)walk\n\
[30500,1500](30500,300,0)Oh (30800,400,0)yeah\n\
[33000,2000](33000,400,0)Fifth (33400,400,0)line";
        // tlyric 第 3 句偏差 0.38s > 0.35s，且第 4 句有会跨句污染的邻近译文；ytlrc 覆盖 4/5 句且对第 4 句留白 //
        let tlyric = "[00:20.550]第一句普通译文\n[00:25.566]第二句普通译文\n[00:28.490]第三句偏移译文\n[00:30.600]错误污染译文\n[00:33.000]第五句普通译文";
        let ytlrc = "[00:20.220]第一句精准译文\n[00:25.410]第二句精准译文\n[00:28.110]第三句精准译文\n[00:30.500]//\n[00:33.000]第五句精准译文";
        let meta = CandidateMeta { title: "Fearless".into(), artist: "Taylor Swift".into(), album: String::new(), duration_secs: Some(240.0) };
        let matched = try_finish_yrc_or_lrc(
            LyricSource::Netease, 80, &meta, true, Some(yrc), parse_netease_yrc, None, Some(tlyric), Some(ytlrc),
        )
        .expect("should match netease yrc with ytlrc");
        assert_eq!(matched.lines.len(), 5);
        assert_eq!(matched.lines[0].translation.as_deref(), Some("第一句精准译文"));
        assert_eq!(matched.lines[2].translation.as_deref(), Some("第三句精准译文"));
        assert_eq!(matched.lines[3].translation, None);
        assert_eq!(matched.lines[4].translation.as_deref(), Some("第五句精准译文"));
    }

    #[test]
    fn qq_direct_translation_backfill_helper_and_lrc_only_deserializer() {
        let cn = parse_lrc("[00:10.00]故事的小黄花\n[00:15.00]从出生那年就飘着");
        assert!(!needs_qq_translation_backfill(&cn));
        let en_no_trans = parse_lrc("[00:10.00]There's something\n[00:15.00]There's a glow");
        assert!(needs_qq_translation_backfill(&en_no_trans));
        let en_with_trans = parse_lrc("[00:10.00]There's something\n[00:10.00]有些特别\n[00:15.00]There's a glow");
        assert!(!needs_qq_translation_backfill(&en_with_trans));

        let payload = r#"{"data":{"yrc":"[0,100]huge_ignored_yrc","lrc":"[00:10.00]Hello","trans":"[00:10.00]你好"}}"#.as_bytes();
        let parsed: VkeysLrcOnlyResp = parse_json(payload).unwrap();
        let data = parsed.data.0.unwrap();
        assert_eq!(data.lrc.as_deref(), Some("[00:10.00]Hello"));
        assert_eq!(data.trans.as_deref(), Some("[00:10.00]你好"));
    }

    #[test]
    fn vkeys_validation_and_cooldown_guard() {
        VKEYS_COOLDOWN_UNTIL_MS.store(0, Ordering::Relaxed);
        let mut failed = false;
        // 合法空 JSON 或顶层类型不符（如 null）均不触发冷却；非法 HTML 劫持触发失败与冷却
        assert!(parse_vkeys_json::<VkeysLyricResp>(br#"{"data":null}"#, &mut failed).is_some() && !failed);
        assert!(parse_vkeys_json::<VkeysLyricResp>(b"null", &mut failed).is_none() && !failed);
        assert!(parse_vkeys_json::<VkeysLyricResp>(b"<html>err</html>", &mut failed).is_none() && failed);
        assert!(VKEYS_COOLDOWN_UNTIL_MS.load(Ordering::Relaxed) > 0);
        // 冷却期内直接短路，不再置位新一轮 failed
        let (mut round_failed, cancel) = (false, AtomicBool::new(false));
        let res = vkeys_get("/unused", &cancel, Instant::now() + Duration::from_millis(800), &mut round_failed);
        VKEYS_COOLDOWN_UNTIL_MS.store(0, Ordering::Relaxed);
        assert!(res.is_none() && !round_failed);
    }

    #[test]
    fn xml_cdata_and_qrc_lyric_content_boundaries() {
        // 前缀碰撞（<contentts> 在前）与空标签（不跨标签吞噬 <contentroma>）
        let xml = "<lyric><contentts></contentts><contentroma><![CDATA[ROMA]]></contentroma><content><![CDATA[MAIN]]></content></lyric>";
        assert_eq!(extract_xml_cdata(xml, "content"), Some("MAIN"));
        assert_eq!(extract_xml_cdata(xml, "contentts"), None);
        assert_eq!(extract_xml_cdata("<lyric><contentts/><contentroma><![CDATA[R]]></contentroma></lyric>", "contentts"), None);
        // QRC XML 外壳剥离（含裸双引号）+ &#10;/&lt;/&gt; 反转义 + 无外壳 BOM 剥离
        let qrc_xml = "<QrcInfos><Lyric_1 LyricType=\"1\" LyricContent=\"[ti:Song \"Live\"]&#10;[0,1000]A\"B\"(0,500)C(500,500)&#10;[1000,1000]&lt;D&gt;(1000,500)E(1500,500)\"/></QrcInfos>";
        let lines = parse_qq_yrc(&extract_qrc_lyric_content(qrc_xml));
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "A\"B\"C");
        assert_eq!(lines[1].text, "<D>E");
        assert_eq!(lines[1].words.len(), 2);
        assert_eq!(parse_qq_yrc(&extract_qrc_lyric_content("\u{FEFF}[0,1000]X(0,500)Y(500,500)")).len(), 1);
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
