use std::borrow::Cow;

use crate::config::LyricSource;

const LCMAP_SIMPLIFIED_CHINESE: u32 = 0x0200_0000;

#[link(name = "kernel32")]
extern "system" {
    fn LCMapStringEx(
        lp_locale_name: *const u16,
        dw_map_flags: u32,
        lp_src_str: *const u16,
        cch_src: i32,
        lp_dest_str: *mut u16,
        cch_dest: i32,
        lp_version_information: *const std::ffi::c_void,
        lp_reserved: *const std::ffi::c_void,
        sort_handle: usize,
    ) -> i32;
}

pub fn to_simplified_chinese(s: &str) -> Cow<'_, str> {
    if !s.chars().any(is_cjk_ideograph) {
        return Cow::Borrowed(s);
    }
    const LOCALE_ZH_CN: [u16; 6] = [b'z' as u16, b'h' as u16, b'-' as u16, b'C' as u16, b'N' as u16, 0];
    const STACK_CAP: usize = 128;
    let map = |src: &[u16], dst: &mut [u16]| unsafe {
        let (ptr, cap) = if dst.is_empty() { (std::ptr::null_mut(), 0) } else { (dst.as_mut_ptr(), dst.len() as i32) };
        LCMapStringEx(LOCALE_ZH_CN.as_ptr(), LCMAP_SIMPLIFIED_CHINESE, src.as_ptr(), src.len() as i32, ptr, cap, std::ptr::null(), std::ptr::null(), 0)
    };
    if s.len() <= STACK_CAP {
        let (mut src_buf, mut dst_buf, mut n) = ([0u16; STACK_CAP], [0u16; STACK_CAP], 0usize);
        for u in s.encode_utf16() { src_buf[n] = u; n += 1; }
        if n > 0 {
            let w = map(&src_buf[..n], &mut dst_buf);
            if w > 0 && (w as usize) <= STACK_CAP {
                return Cow::Owned(String::from_utf16_lossy(&dst_buf[..w as usize]));
            }
        }
    }
    let src: Vec<u16> = s.encode_utf16().collect();
    if src.is_empty() || src.len() > i32::MAX as usize {
        return Cow::Borrowed(s);
    }
    let needed = map(&src, &mut []);
    if needed <= 0 {
        return Cow::Borrowed(s);
    }
    let mut dst = vec![0u16; needed as usize];
    let w = map(&src, &mut dst);
    if w <= 0 || (w as usize) > dst.len() {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(String::from_utf16_lossy(&dst[..w as usize]))
    }
}

pub(crate) fn is_cjk_ideograph(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF   // CJK Extension A
        | 0x4E00..=0x9FFF // CJK Unified Ideographs
        | 0xF900..=0xFAFF // CJK Compatibility Ideographs
        | 0x20000..=0x2A6DF // CJK Extension B
        | 0x2A700..=0x2B73F // CJK Extension C
        | 0x2B740..=0x2B81F // CJK Extension D
        | 0x2B820..=0x2CEAF // CJK Extension E
        | 0x2CEB0..=0x2EBEF // CJK Extension F
        | 0x2F800..=0x2FA1F // CJK Compatibility Ideographs Supplement
        | 0x30000..=0x3134F // CJK Extension G
    )
}

#[derive(Debug, Clone)]
pub(crate) struct CachedPairQuery {
    pub simplified_title: String,
    pub simplified_artist: String,
    pub norm_title: String,
    pub norm_stripped_title: String,
    pub norm_artist: String,
    pub cjk_title: String,
    pub mixed_cjk_latin: bool,
    pub is_chinese_title: bool,
    pub version_title_lower: String,
    pub artist_tokens: Vec<String>,
}

impl CachedPairQuery {
    fn build(title: &str, artist: &str) -> Self {
        let simplified_title = to_simplified_chinese(title).into_owned();
        let simplified_artist = to_simplified_chinese(artist).into_owned();
        let norm_title = normalize_simplified_token(&simplified_title);
        let stripped_simp = strip_parenthetical(&simplified_title);
        let norm_stripped_title = normalize_simplified_token(&stripped_simp);
        let norm_artist = normalize_simplified_token(&simplified_artist);
        let cjk_title = simplified_title
            .chars()
            .filter(|&c| is_cjk_ideograph(c))
            .collect();
        let mixed_cjk_latin = has_mixed_cjk_and_latin(&simplified_title);
        let is_chinese = is_chinese_title(&simplified_title);
        let version_title_lower = strip_collaboration_tags(&simplified_title).to_lowercase();
        let artist_tokens = split_simplified_artists(&simplified_artist);
        Self {
            simplified_title,
            simplified_artist,
            norm_title,
            norm_stripped_title,
            norm_artist,
            cjk_title,
            mixed_cjk_latin,
            is_chinese_title: is_chinese,
            version_title_lower,
            artist_tokens,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TrackQuery {
    pub clean_title: String,
    pub clean_artist: String,
    pub duration_secs: f64,
    pub is_browser: bool,
    pub artist_is_channel: bool,
    pub alt_pairs: Vec<(String, String)>,
    pub(crate) primary_cache: CachedPairQuery,
    pub(crate) alt_caches: Vec<CachedPairQuery>,
    pub(crate) norm_album: String,
    pub(crate) lyric_hint_norm: String,
}

impl TrackQuery {
    pub(crate) fn has_lyric_hint(&self) -> bool {
        !self.lyric_hint_norm.is_empty()
    }

    pub(crate) fn lyric_hint(&self) -> &str {
        &self.lyric_hint_norm
    }
    pub(crate) fn cache_title_key(&self) -> &str {
        &self.primary_cache.norm_title
    }

    pub(crate) fn cache_artist_key(&self) -> &str {
        &self.primary_cache.norm_artist
    }

    pub(crate) fn simplified_title(&self) -> &str {
        &self.primary_cache.simplified_title
    }

    pub(crate) fn simplified_artist(&self) -> &str {
        &self.primary_cache.simplified_artist
    }

    pub(crate) fn alt_simplified_pairs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.alt_caches
            .iter()
            .map(|c| (c.simplified_title.as_str(), c.simplified_artist.as_str()))
    }
}

#[derive(Debug, Clone)]
pub struct CandidateMeta {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: Option<f64>,
}

const EXACT_PLACEHOLDER_ARTISTS: &[&str] = &[
    "edge", "chrome", "firefox", "microsoft edge", "google chrome", "mozilla firefox",
];

const PLACEHOLDER_ARTISTS: &[&str] = &[
    "potplayer", "bilibili", "哔哩哔哩", "网易云", "云音乐", "qq音乐", "qq 音乐", "qqmusic",
    "酷狗", "kugou", "酷我", "kuwo", "虾米", "咪咕", "汽水音乐", "spotify", "apple music",
    "itunes", "youtube music", "soundcloud", "系统媒体",
];

const BROWSER_VIDEO_SUFFIXES: &[&str] = &[
    "-稍后再看-哔哩哔哩视频", "- 稍后再看 - 哔哩哔哩视频", "-哔哩哔哩视频", "- 哔哩哔哩视频",
    "_哔哩哔哩bilibili", "_哔哩哔哩_bilibili", "_bilibili", "- YouTube Music", "- YouTube",
    "- 哔哩哔哩", "-哔哩哔哩",
    "-电视剧-高清完整正版视频在线观看-优酷", "-电影-高清完整正版视频在线观看-优酷",
    "-综艺-高清完整正版视频在线观看-优酷", "-动漫-高清完整正版视频在线观看-优酷",
];

const VERSION_MARKERS: &[&str] = &[
    "live", "现场", "演唱会", "音乐会", "remix", "混音", "伴奏", "纯音乐", "instrumental",
    "karaoke", "钢琴曲", "吉他曲", "弹唱", "翻唱", "cover", "原唱", "独唱", "合唱", "片段",
    "慢摇", "0.8x", "1.2x", "dj", "钢琴版", "吉他版", "女声版", "男声版", "童声版",
    "加速版", "降调版", "升调版", "消音版", "铃声版", "戏腔版", "唢呐版", "二胡版",
    "古筝版", "八音盒", "music box", "sped up", "slowed", "nightcore", "acoustic",
];

const MUSIC_PLAYER_ALLOWLIST: &[&str] = &[
    "cloudmusic", "netease", "163music", "qqmusic", "kugou", "kuwo", "soda", "qishui", "汽水",
    "migu", "spotify", "applemusic", "apple.music", "itunes", "cider", "youtubemusic",
    "youtube music", "ytmusic", "lx-music", "lxmusic", "yesplaymusic", "saltplayer", "musicfree",
    "listen1", "alger", "moekoe", "foobar", "musicbee", "aimp", "winamp", "dopamine",
    "mediamonkey", "tidal", "deezer", "qobuz", "amazonmusic", "soundcloud", "groove",
    "zunemusic", "roon",
];

const BROWSER_EXE_STEMS: &[&str] = &[
    "chrome", "chromium", "msedge", "firefox", "brave", "vivaldi", "opera",
    "edge", "opera_gx", "operagx", "arc", "zen", "zen_browser", "waterfox", "floorp",
    "librewolf", "thorium", "360chrome", "qqbrowser",
];

const BROWSER_AUMID_FRAGMENTS: &[&str] = &[
    "msedge", "microsoftedge", "google.chrome", "mozilla.firefox", "bravesoftware",
    "operasoftware", "operagx", "operastable", "thebrowsercompany.arc", "zen_browser",
    "zenbrowser", "zen-browser",
];

const MEDIA_CHANNEL_KEYWORDS: &[&str] = &[
    "频道", "唱片", "音乐", "music", "records", "entertainment", "studio", "tv", "media",
    "vevo", "娱乐", "影音", "传媒", "电台", "歌会", "first take", "字幕", "翻译", "搬运",
    "clips", "channel", "iqiyi", "爱奇艺", "潮综艺", "综艺", "精选", "卫视", "芒果tv",
    "腾讯视频", "优酷", "哔哩哔哩", "get the", "官方频道", "音乐现场", "音乐台", "歌单",
    "晚会", "variety",
];

const CONCERT_STAGE_KEYWORDS: &[&str] = &["演唱会", "音乐会", "音乐节", "演奏会", "歌会", "舞台"];

const SHOW_EVENT_KEYWORDS: &[&str] = &["晚会", "春晚", "歌会", "音乐节", "演唱会", "巡演", "综艺"];

const BROWSER_TRAILING_NOISE: &[&str] = &[
    "official music video", "official lyric video", "official video", "official audio",
    "official mv", "music video", "lyric video", "m/v", "mv", "clip",
];

const BROWSER_NOISE_EXTRA_TAGS: &[&str] = &[
    "lyrics", "4k", "4k珍藏", "4k修复", "4k60fps", "1080p",
    "hd", "hi-res", "hires", "hi res", "flac", "mp3", "hq",
    "完整版", "动态歌词", "歌词版", "歌词", "纯享", "纯享版",
    "官方mv", "官方版", "无损", "无损音质", "高音质", "母带", "杜比",
    "高清修复", "高码率", "人声", "纯人声", "熟肉", "歌切", "歌回",
    "歌回切片", "歌曲切片", "shorts", "visualizer", "audio", "pv",
];

const NON_SONG_SLICE_KEYWORDS: &[&str] = &[
    "杂谈", "聊天", "切片", "破防", "攻略", "开箱", "测评", "评测", "吐槽",
    "回放", "录播", "实况", "日常", "vlog", "吃播", "搞笑", "名场面", "整活",
    "联机", "通关", "速通", "教程", "教学", "科普", "解说",
];

pub fn is_browser_app(app_id: &str) -> bool {
    let lower = app_id.trim().to_ascii_lowercase();
    if lower.is_empty() || MUSIC_PLAYER_ALLOWLIST.iter().any(|k| lower.contains(k)) {
        return false;
    }

    let file_part = lower.rsplit(['\\', '/']).next().unwrap_or(&lower);
    if let Some(stem) = file_part.strip_suffix(".exe") {
        if BROWSER_EXE_STEMS.contains(&stem) {
            return true;
        }
        return BROWSER_EXE_STEMS[..7].iter().any(|&prefix| {
            stem.strip_prefix(prefix).is_some_and(|rest| {
                !rest.is_empty()
                    && (rest.starts_with('-')
                        || rest.starts_with('_')
                        || matches!(
                            rest,
                            "beta" | "dev" | "canary" | "gx" | "stable" | "nightly" | "esr"
                        ))
            })
        });
    }

    if BROWSER_EXE_STEMS.contains(&lower.as_str())
        || BROWSER_AUMID_FRAGMENTS.iter().any(|&f| lower.contains(f))
    {
        return true;
    }

    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| !tok.is_empty() && BROWSER_EXE_STEMS[..6].contains(&tok))
}

pub(crate) fn is_non_song_duration(duration_secs: f64) -> bool {
    duration_secs.is_finite()
        && duration_secs > 1.0
        && (duration_secs < 40.0 || duration_secs > 900.0)
}

#[cfg(test)]
#[allow(dead_code)]
pub fn is_browser_non_song_duration(app_id: &str, duration_secs: f64) -> bool {
    is_browser_app(app_id) && is_non_song_duration(duration_secs)
}

const NON_MUSIC_APP_BLACKLIST: &[&str] = &[
    "bilibili", "potplayer", "vlc", "mpv", "mpc-hc", "mpc-be", "kmplayer", "gomplayer", "kodi",
    "douyin", "iqiyi", "youku", "qqlive", "tencentvideo", "mango", "mgtv", "netflix",
    "primevideo", "disney", "riot", "steam", "epicgames", "battle.net", "wegame", "obs64",
    "obs32", "jianying", "capcut", "premiere", "davinci", "discord", "wechat", "telegram",
    "zoom", "teams", "dingtalk", "feishu", "lark", "slack",
];

pub(crate) fn is_eligible_for_lyrics_inner(
    app_id: &str,
    is_browser: bool,
    title: &str,
    artist: &str,
    duration_secs: f64,
) -> bool {
    let t = title.trim();
    if t.is_empty() || t == "正在播放" {
        return false;
    }
    let app_lower = app_id.trim().to_ascii_lowercase();
    if app_lower.is_empty() {
        return false;
    }
    if MUSIC_PLAYER_ALLOWLIST.iter().any(|k| app_lower.contains(k)) {
        return true;
    }
    if is_browser {
        if is_non_song_duration(duration_secs) {
            return false;
        }
        return !is_likely_non_music_browser_item(t, artist.trim(), duration_secs);
    }
    !NON_MUSIC_APP_BLACKLIST.iter().any(|k| app_lower.contains(k))
}

#[cfg(test)]
pub fn is_eligible_for_lyrics_with_duration(
    app_id: &str,
    title: &str,
    artist: &str,
    duration_secs: f64,
) -> bool {
    is_eligible_for_lyrics_inner(app_id, is_browser_app(app_id), title, artist, duration_secs)
}

#[cfg(test)]
pub fn is_eligible_for_lyrics(app_id: &str, title: &str, artist: &str) -> bool {
    is_eligible_for_lyrics_with_duration(app_id, title, artist, 0.0)
}

fn is_likely_non_music_browser_item(title: &str, artist: &str, duration_secs: f64) -> bool {
    let t_simp = to_simplified_chinese(title).to_lowercase();
    let a_simp = to_simplified_chinese(artist).to_lowercase();
    let has_valid_duration = duration_secs.is_finite() && duration_secs > 1.0;

    for marker in ["哔哩哔哩直播", "弹幕直播平台", "twitch.tv"] {
        if t_simp.contains(marker) || a_simp.contains(marker) {
            return true;
        }
    }
    if t_simp.ends_with("- twitch") || t_simp.ends_with("| twitch") {
        return true;
    }

    let has_music_signal = [
        "mv",
        "music video",
        "official audio",
        "lyric",
        "歌词",
        "《",
        "〈",
        "纯享",
        "演唱会",
        "音乐会",
        "翻唱",
        "cover",
        "歌切",
        "歌回",
        "弹唱",
        "清唱",
    ]
    .iter()
    .any(|m| t_simp.contains(m));

    if !has_music_signal && !has_valid_duration {
        if let Some(open) = artist.rfind(" (") {
            if artist.ends_with(')') {
                let handle = &artist[open + 2..artist.len() - 1];
                let is_common_tag = matches!(
                    handle,
                    "official"
                        | "vevo"
                        | "music"
                        | "topic"
                        | "live"
                        | "cover"
                        | "remix"
                        | "audio"
                        | "video"
                        | "channel"
                        | "studio"
                        | "records"
                        | "band"
                        | "singer"
                        | "artist"
                );
                let all_twitch_chars = handle.len() >= 4
                    && handle
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
                let looks_like_login = handle.contains('_')
                    || handle.bytes().any(|b| b.is_ascii_digit())
                    || handle.len() >= 6;
                if all_twitch_chars && looks_like_login && !is_common_tag {
                    return true;
                }
            }
        }
    }

    if !has_valid_duration {
        for stream_marker in [
            "🔴",
            "24/7",
            "24小时直播",
            "正在直播",
            "直播间",
            "livestream",
            "live stream",
            "lofi hip hop radio",
            "live radio",
        ] {
            if t_simp.contains(stream_marker) || a_simp.contains(stream_marker) {
                return true;
            }
        }
        let has_concert_context = CONCERT_STAGE_KEYWORDS.iter().any(|k| t_simp.contains(k))
            || ["现场版", "live版", "unplugged", "concert", "session", "ryman"]
                .iter()
                .any(|k| t_simp.contains(k));
        if !has_music_signal && !has_concert_context {
            let trimmed_t = t_simp.trim();
            let starts_with_live_tag = [
                "[live]", "【live】", "〖live〗", "(live)", "（live）", "live:", "live：", "live |", "live｜",
            ]
            .iter()
            .any(|p| trimmed_t.starts_with(p));
            let ends_with_live_tag = trimmed_t == "live"
                || [" live", "- live", "| live", "｜live", "[live]", "【live】", "〖live〗"]
                    .iter()
                    .any(|s| trimmed_t.ends_with(s));
            if starts_with_live_tag || ends_with_live_tag {
                return true;
            }
        }
    }

    for marker in [
        "!dc", "!魔储", "!giveaway", "!gearup", "24/7 rerun", "#shorts", "开台", "直播中",
    ] {
        if t_simp.contains(marker) || a_simp.contains(marker) {
            return true;
        }
    }

    if t_simp.contains("实况") || a_simp.contains("实况") {
        let is_music_performance = CONCERT_STAGE_KEYWORDS
            .iter()
            .chain(["交响", "live", "mv", "music", "《", "〈"].iter())
            .any(|k| t_simp.contains(k) || a_simp.contains(k));
        if !is_music_performance {
            return true;
        }
    }

    let has_quote_brackets =
        title.contains('《') || title.contains('〈') || title.contains('「');

    if !has_quote_brackets && title.matches('#').count() >= 3 {
        return true;
    }

    if title.chars().count() > 85 && !has_quote_brackets && !title.contains(" - ") {
        return true;
    }

    if !has_music_signal && !has_quote_brackets {
        if let Some((tag_inner, _)) = strip_leading_square_bracket(t_simp.trim()) {
            if matches!(tag_inner, "游戏" | "搞笑切片")
                || NON_SONG_SLICE_KEYWORDS.contains(&tag_inner)
            {
                return true;
            }
        }
    }

    false
}

#[cfg(test)]
pub fn build_track_query(title: &str, artist: &str, album: &str, duration_secs: f64) -> TrackQuery {
    build_track_query_inner(false, title, artist, album, duration_secs)
}

#[cfg(test)]
pub fn build_track_query_for_app(
    app_id: &str,
    title: &str,
    artist: &str,
    album: &str,
    duration_secs: f64,
) -> TrackQuery {
    build_track_query_inner(is_browser_app(app_id), title, artist, album, duration_secs)
}

pub(crate) fn build_track_query_inner(
    is_browser: bool,
    title: &str,
    artist: &str,
    album: &str,
    duration_secs: f64,
) -> TrackQuery {
    let mut raw_title = title.trim();
    for prefix in ["正在播放: ", "正在播放：", "Now Playing: ", "Playing: "] {
        if let Some(stripped) = raw_title.strip_prefix(prefix) {
            raw_title = stripped.trim();
            break;
        }
    }
    loop {
        let mut changed = false;
        for suffix in BROWSER_VIDEO_SUFFIXES {
            if let Some(stripped) = raw_title.strip_suffix(suffix) {
                raw_title = stripped.trim();
                changed = true;
                break;
            }
        }
        if !changed {
            break;
        }
    }
    let mut clean_title = raw_title.to_string();

    let mut clean_artist = clean_artist(artist);
    if is_browser && !clean_artist.is_empty() {
        clean_artist = strip_browser_artist_suffixes(&clean_artist);
    }
    let mut artist_is_channel = is_browser && is_likely_media_channel(&clean_artist);
    let smtc_artist_norm = if is_browser && !clean_artist.is_empty() && !artist_is_channel {
        normalize_token(&clean_artist)
    } else {
        String::new()
    };
    let mut alt_pairs: Vec<(String, String)> = Vec::new();
    let mut raw_lyric_hint = String::new();

    if is_browser {
        let left_has_source_paren = has_left_side_source_paren(&clean_title);
        clean_title = strip_browser_title_noise(&clean_title);
        let cover_ann = extract_cover_and_original_annotations(&mut clean_title);
        let has_trusted_smtc = !smtc_artist_norm.is_empty();
        let has_explicit_original = cover_ann.original_artist.is_some();
        let allow_cover_soft_fallback = !has_explicit_original && cover_ann.is_cover;
        let allow_ambiguous_soft_fallback =
            !has_explicit_original && (cover_ann.is_cover || !has_trusted_smtc);

        let mut extracted_via_brackets = false;
        if let Some((quoted_title, maybe_artist, prefix_was_descriptive, prefix_raw, hint_raw)) =
            extract_quoted_song_title(&clean_title)
        {
            raw_lyric_hint = hint_raw;
            let prefix_mentions_uploader = !clean_artist.is_empty()
                && prefix_was_descriptive
                && prefix_raw.contains(&clean_artist);
            clean_title = quoted_title;
            if let Some(a) = maybe_artist {
                clean_artist = a;
                artist_is_channel = false;
            } else if prefix_mentions_uploader {
                clean_artist.clear();
                artist_is_channel = false;
            }
            if !clean_artist.is_empty() && !artist_is_channel && allow_ambiguous_soft_fallback {
                push_soft_title_fallback(&mut alt_pairs, &clean_title, &clean_title, &clean_artist, &smtc_artist_norm);
            }
            extracted_via_brackets = true;
        } else if let Some((bracket_inner, prefix_text)) = extract_prefix_bracket_title(&clean_title) {
            let prefix_is_smtc = has_trusted_smtc && artist_norm_matches(&normalize_token(prefix_text), &smtc_artist_norm);
            let inner_is_smtc = has_trusted_smtc && artist_norm_matches(&normalize_token(bracket_inner), &smtc_artist_norm);
            let prefix_looks_like_artist = prefix_is_smtc
                || has_collab_separator(prefix_text)
                || has_mixed_cjk_and_latin(prefix_text);

            if inner_is_smtc || (cover_ann.is_cover && !prefix_looks_like_artist) {
                let (new_title, new_artist) = (prefix_text.to_string(), bracket_inner.to_string());
                if !inner_is_smtc {
                    push_alt_pair(&mut alt_pairs, bracket_inner, prefix_text, &new_title, &new_artist);
                }
                if allow_cover_soft_fallback {
                    push_soft_title_fallback(&mut alt_pairs, &new_title, &new_title, &new_artist, &smtc_artist_norm);
                }
                clean_title = new_title;
                clean_artist = new_artist;
                artist_is_channel = false;
            } else {
                let new_title = bracket_inner.to_string();
                if clean_artist.is_empty() || artist_is_channel {
                    clean_artist = prefix_text.to_string();
                    artist_is_channel = false;
                }
                if prefix_looks_like_artist {
                    if allow_cover_soft_fallback {
                        push_soft_title_fallback(&mut alt_pairs, &new_title, &new_title, &clean_artist, &smtc_artist_norm);
                    }
                } else {
                    push_alt_pair(&mut alt_pairs, prefix_text, bracket_inner, &new_title, &clean_artist);
                    if allow_ambiguous_soft_fallback {
                        push_soft_title_fallback(&mut alt_pairs, prefix_text, &new_title, &clean_artist, &smtc_artist_norm);
                        push_soft_title_fallback(&mut alt_pairs, bracket_inner, &new_title, &clean_artist, &smtc_artist_norm);
                    }
                }
                clean_title = new_title;
            }
            extracted_via_brackets = true;
        } else if let Some((leading_inner, rest)) = extract_leading_bracket_title(&clean_title) {
            let rest_has_sep = rest.contains(['｜', '丨', '|'])
                || rest.contains(" - ")
                || rest.contains(" – ")
                || rest.contains(" — ")
                || rest.contains(" l ");
            if rest_has_sep {
                clean_title = rest.to_string();
            } else {
                let new_title = rest.to_string();
                let leading_is_valid_artist = !looks_like_stream_date_or_tag(leading_inner) && {
                    let leading_simp = to_simplified_chinese(leading_inner).to_lowercase();
                    !is_browser_noise_tag_simp(&leading_simp)
                        && !looks_like_version_or_collab_bracket_simp(&leading_simp)
                        && !is_likely_media_channel_simp(&leading_simp)
                };
                if leading_is_valid_artist {
                    if clean_artist.is_empty() || artist_is_channel {
                        clean_artist = leading_inner.to_string();
                        artist_is_channel = false;
                    }
                    if allow_ambiguous_soft_fallback {
                        push_soft_title_fallback(&mut alt_pairs, &new_title, &new_title, &clean_artist, &smtc_artist_norm);
                    }
                    let leading_is_smtc =
                        has_trusted_smtc && normalize_token(leading_inner) == smtc_artist_norm;
                    if !leading_is_smtc
                        && plausible_song_title_norm(&new_title).is_some()
                        && plausible_song_title_norm(leading_inner).is_some()
                    {
                        push_alt_pair(&mut alt_pairs, leading_inner, &new_title, &new_title, &clean_artist);
                    }
                }
                clean_title = new_title;
                extracted_via_brackets = true;
            }
        }

        if !extracted_via_brackets {
            let handled_by_pipe = split_browser_pipe_title(
                &mut clean_title, &mut clean_artist, &mut artist_is_channel, &mut alt_pairs,
                &smtc_artist_norm, allow_cover_soft_fallback, has_explicit_original,
            );
            if !handled_by_pipe {
                split_title_with_separators(
                    &mut clean_title, &mut clean_artist, &mut artist_is_channel, &mut alt_pairs,
                    true, &smtc_artist_norm, allow_cover_soft_fallback,
                    cover_ann.is_cover, cover_ann.original_on_left || left_has_source_paren,
                );
            }
        }

        if let Some(orig) = cover_ann.original_artist {
            if !clean_artist.is_empty() && !artist_is_channel && !clean_artist.eq_ignore_ascii_case(&orig) {
                let prev_artist = clean_artist.clone();
                push_alt_pair(&mut alt_pairs, &clean_title, &prev_artist, &clean_title, &orig);
            }
            clean_artist = orig;
            artist_is_channel = false;
            alt_pairs.retain(|(_, a)| !a.is_empty());
        } else if cover_ann.cover_artist.is_some() || (cover_ann.is_cover && !clean_artist.is_empty() && !artist_is_channel) {
            if let Some(cov) = cover_ann.cover_artist {
                if clean_artist.is_empty() || artist_is_channel {
                    clean_artist = cov;
                    artist_is_channel = false;
                }
            }
            push_soft_title_fallback(&mut alt_pairs, &clean_title, &clean_title, &clean_artist, &smtc_artist_norm);
        }
    } else {
        split_title_with_separators(
            &mut clean_title,
            &mut clean_artist,
            &mut artist_is_channel,
            &mut alt_pairs,
            false,
            "",
            false,
            false,
            false,
        );
    }

    let dur = if duration_secs.is_finite() && duration_secs > 1.0 {
        duration_secs
    } else {
        0.0
    };

    let primary_cache = CachedPairQuery::build(&clean_title, &clean_artist);
    let mut alt_caches = Vec::with_capacity(alt_pairs.len());
    for (t, a) in &alt_pairs {
        alt_caches.push(CachedPairQuery::build(t, a));
    }
    let norm_album = normalize_token(album.trim());
    let lyric_hint_norm = if is_browser && !raw_lyric_hint.is_empty() {
        extract_lyric_hint_norm(
            &raw_lyric_hint,
            &primary_cache.norm_title,
            &primary_cache.norm_artist,
        )
    } else {
        String::new()
    };

    TrackQuery {
        clean_title,
        clean_artist,
        duration_secs: dur,
        is_browser,
        artist_is_channel,
        alt_pairs,
        primary_cache,
        alt_caches,
        norm_album,
        lyric_hint_norm,
    }
}

fn strip_browser_artist_suffixes(artist: &str) -> String {
    let mut cur = artist.trim();
    loop {
        let mut changed = false;
        for suffix in [
            " - topic",
            " official youtube channel",
            " official channel",
            " official",
            " vevo",
        ] {
            if cur.len() > suffix.len() && ends_with_ascii_ignore_case(cur, suffix) {
                let cut = cur.len() - suffix.len();
                if cur.is_char_boundary(cut) {
                    cur = cur[..cut].trim();
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            break;
        }
    }
    cur.to_string()
}

fn is_likely_media_channel_simp(simp_lower: &str) -> bool {
    !simp_lower.is_empty() && MEDIA_CHANNEL_KEYWORDS.iter().any(|k| simp_lower.contains(k))
}

fn is_likely_media_channel(artist: &str) -> bool {
    let trimmed = artist.trim();
    !trimmed.is_empty() && is_likely_media_channel_simp(&to_simplified_chinese(trimmed).to_lowercase())
}

fn strip_browser_title_noise(title: &str) -> String {
    let mut cleaned = if title.contains(['(', '（', '[', '【', '〖']) {
        let mut out = String::with_capacity(title.len());
        let mut i = 0usize;
        while let Some(c) = title[i..].chars().next() {
            let next_i = i + c.len_utf8();
            if let Some(close_ch) = closing_bracket(c) {
                if let Some(rel) = title[next_i..].find(close_ch) {
                    let end = next_i + rel;
                    let inner = &title[next_i..end];
                    let is_paren_source_ref = matches!(c, '(' | '（')
                        && inner.contains('《')
                        && inner.contains('》')
                        && !has_cover_or_orig_signal(inner);
                    if is_paren_source_ref || is_browser_noise_tag(inner) {
                        i = end + close_ch.len_utf8();
                        continue;
                    }
                }
            }
            out.push(c);
            i = next_i;
        }
        out
    } else {
        title.to_string()
    };

    if cleaned.starts_with(char::is_whitespace) {
        cleaned = cleaned.trim().to_string();
    } else {
        cleaned.truncate(cleaned.trim_end().len());
    }
    while let Some(pos) = cleaned.rfind('#') {
        if pos == 0 {
            break;
        }
        let prefix = &cleaned[..pos];
        let prev_is_space = prefix.chars().next_back().is_some_and(char::is_whitespace);
        let trimmed_prefix = prefix.trim_end();
        let tail = &cleaned[pos..];
        let after_hash = tail[1..].trim_start();
        let first_tag_tok = after_hash.split_whitespace().next().unwrap_or("");
        let is_track_number =
            !first_tag_tok.is_empty() && first_tag_tok.bytes().all(|b| b.is_ascii_digit());
        let has_song_quote =
            tail.contains('《') || tail.contains('〈') || tail.contains('「');
        if prev_is_space
            && !trimmed_prefix.is_empty()
            && !is_track_number
            && !has_song_quote
            && tail.chars().count() <= 40
        {
            let new_len = trimmed_prefix.len();
            cleaned.truncate(new_len);
        } else {
            break;
        }
    }

    loop {
        let mut stripped_any = false;
        for marker in BROWSER_TRAILING_NOISE {
            if cleaned.len() > marker.len() && ends_with_ascii_ignore_case(&cleaned, marker) {
                let cut = cleaned.len() - marker.len();
                let prev_ch = cleaned[..cut].chars().next_back();
                if prev_ch.is_some_and(|ch| {
                    ch.is_whitespace() || ch == '|' || ch == '-' || ch == '/' || ch == ']'
                }) {
                    let new_len = cleaned[..cut]
                        .trim_end_matches(|ch: char| {
                            ch.is_whitespace() || ch == '|' || ch == '-' || ch == '/'
                        })
                        .len();
                    cleaned.truncate(new_len);
                    stripped_any = true;
                    break;
                }
            }
        }
        if !stripped_any {
            break;
        }
    }

    collapse_whitespace_in_place(&mut cleaned);
    cleaned
}

fn is_browser_noise_tag_simp(simp_lower: &str) -> bool {
    if simp_lower.is_empty() {
        return true;
    }
    if BROWSER_TRAILING_NOISE.contains(&simp_lower) || BROWSER_NOISE_EXTRA_TAGS.contains(&simp_lower) {
        return true;
    }
    let has_version_keep = ["live", "remix", "feat", "ft.", "acoustic", "现场", "翻唱"]
        .iter()
        .any(|k| simp_lower.contains(k));
    !has_version_keep
        && ["official", "music video", "lyric video", "4k珍藏", "4k修复", "动态歌词", "高清"]
            .iter()
            .any(|k| simp_lower.contains(k))
}

fn is_browser_noise_tag(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.is_empty() || is_browser_noise_tag_simp(&to_simplified_chinese(trimmed).to_lowercase())
}

fn is_inside_parens(s: &str, byte_pos: usize) -> bool {
    let mut depth = 0usize;
    for ch in s[..byte_pos].chars() {
        match ch {
            '(' | '（' => depth += 1,
            ')' | '）' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    depth > 0
}

fn is_media_source_book_title(inner: &str) -> bool {
    let simp = to_simplified_chinese(inner).to_lowercase();
    contains_ascii_word_ignore_case(&simp, "ost")
        || contains_ascii_word_ignore_case(&simp, "bgm")
        || ["主题曲", "片尾曲", "片头曲", "插曲", "原声带", "原声", "收录曲", "收录"]
            .iter()
            .any(|s| simp.ends_with(s))
}

fn extract_quoted_song_title(title: &str) -> Option<(String, Option<String>, bool, String, String)> {
    for (open, close) in [('《', '》'), ('〈', '〉'), ('「', '」'), ('『', '』')] {
        let mut search_from = 0usize;
        while let Some(rel_start) = title[search_from..].find(open) {
            let start = search_from + rel_start;
            let after_open = start + open.len_utf8();
            let Some(rel_end) = title[after_open..].find(close) else {
                break;
            };
            let end = after_open + rel_end;
            let inner = title[after_open..end].trim();
            let char_len = inner.chars().count();
            let skip_source_ref = open == '《'
                && (is_inside_parens(title, start) || is_media_source_book_title(inner));
            if !skip_source_ref && (1..=40).contains(&char_len) && !is_browser_noise_tag(inner) {
                let prefix = title[..start].trim();
                let suffix = title[end + close.len_utf8()..].trim();
                let (mut maybe_artist, was_descriptive) = extract_artist_before_quote(prefix);
                let mut hint_tail = suffix;
                if maybe_artist.is_none() {
                    if let Some((after_artist, rest_after)) = extract_artist_after_quote(suffix) {
                        maybe_artist = Some(after_artist);
                        hint_tail = rest_after;
                    }
                }
                let hint_raw = if !hint_tail.is_empty() {
                    hint_tail.to_string()
                } else if was_descriptive {
                    prefix.to_string()
                } else {
                    String::new()
                };
                return Some((
                    inner.to_string(),
                    maybe_artist,
                    was_descriptive,
                    prefix.to_string(),
                    hint_raw,
                ));
            }
            search_from = end + close.len_utf8();
        }
    }
    None
}

/// 从书名号/引号歌名后的显式分隔段抽取后置歌手（如 `《海阔天空》- BEYOND -‘原谅我...’`、`「Lemon」/ 米津玄師`）
fn extract_artist_after_quote(suffix: &str) -> Option<(String, &str)> {
    let s = suffix.trim_start();
    let after_sep = if let Some(rest) = s
        .strip_prefix('-')
        .or_else(|| s.strip_prefix('–'))
        .or_else(|| s.strip_prefix('—'))
        .or_else(|| s.strip_prefix('｜'))
        .or_else(|| s.strip_prefix('丨'))
        .or_else(|| s.strip_prefix('|'))
        .or_else(|| s.strip_prefix('/'))
    {
        rest.trim_start()
    } else if s.len() > 3
        && s.as_bytes()[..2].eq_ignore_ascii_case(b"by")
        && s.as_bytes()[2].is_ascii_whitespace()
    {
        s[3..].trim_start()
    } else {
        return None;
    };
    if after_sep.is_empty()
        || after_sep.starts_with(['‘', '’', '“', '”', '"', '\'', '「', '『', '《'])
    {
        return None;
    }

    let cut = after_sep
        .char_indices()
        .find_map(|(i, c)| match c {
            '｜' | '丨' | '|' | '/' | '‘' | '“' | '「' | '『' | '《' => Some(i),
            '-' | '–' | '—' if i > 0 => {
                let prev_ws = after_sep[..i].chars().next_back().is_some_and(char::is_whitespace);
                let next_quote = after_sep[i + c.len_utf8()..]
                    .trim_start()
                    .starts_with(['‘', '“', '"', '\'', '「', '『', '《']);
                (prev_ws || next_quote).then_some(i)
            }
            _ => None,
        })
        .unwrap_or(after_sep.len());

    let seg = after_sep[..cut].trim();
    let rest = after_sep[cut..].trim();
    let char_len = seg.chars().count();
    if !(1..=20).contains(&char_len)
        || seg.chars().any(|c| matches!(c, '~' | '～' | '！' | '!' | '？' | '?' | '，' | '。' | '…'))
    {
        return None;
    }
    let simp = to_simplified_chinese(seg).to_lowercase();
    if is_browser_noise_tag_simp(&simp)
        || is_likely_media_channel_simp(&simp)
        || looks_like_event_or_show_segment_simp(&simp)
        || looks_like_descriptive_prefix_simp(seg, &simp)
        || has_cover_or_orig_signal(seg)
    {
        return None;
    }
    // 排除长句歌词（无合作分隔符时汉字超过 6 字的片段不当作后置歌手）
    if !has_collab_separator(seg) && simp.chars().filter(|&c| is_cjk_ideograph(c)).count() > 6 {
        return None;
    }
    Some((seg.to_string(), rest))
}

/// 从引号外副标题抽取正规化歌词线索（用于无歌手同名歌曲的歌词正文消歧，如 Beyond vs 信乐团/张惠妹《海阔天空》）
fn extract_lyric_hint_norm(raw: &str, title_norm: &str, artist_norm: &str) -> String {
    const NON_LYRIC_HINT_KEYWORDS: &[&str] = &[
        "单曲循环", "开口跪", "百万", "翻唱", "弹唱", "清唱", "纯享", "完整", "正式版",
        "无损", "音质", "修复", "高燃", "泪目", "神级", "宝藏", "推荐", "必听", "太好听",
        "好听到", "原唱", "现场", "直拍", "直播", "合集", "盘点", "剪辑", "混剪", "动态歌词",
        "第一次", "豪庭", "bgm", "cover", "live", "mv", "ost", "feat", "ft.",
    ];

    for part in raw.split(['｜', '丨', '|']) {
        let mut s = part.trim();
        loop {
            let trimmed = s
                .trim_matches(|c: char| {
                    c.is_whitespace()
                        || matches!(
                            c,
                            '-' | '–' | '—' | '/' | ':' | '：' | '‘' | '’' | '“' | '”' | '"' | '\''
                                | '「' | '」' | '『' | '』' | '~' | '～' | '！' | '!' | '。' | '…'
                                | '♪' | '♫' | '🎵' | '🎶'
                        )
                });
            if trimmed.len() == s.len() {
                break;
            }
            s = trimmed;
        }
        if s.is_empty() {
            continue;
        }
        let simp = to_simplified_chinese(s).to_lowercase();
        if is_browser_noise_tag_simp(&simp)
            || is_likely_media_channel_simp(&simp)
            || looks_like_event_or_show_segment_simp(&simp)
            || simp.ends_with('版')
            || NON_SONG_SLICE_KEYWORDS.iter().any(|k| simp.contains(k))
            || NON_LYRIC_HINT_KEYWORDS.iter().any(|k| simp.contains(k))
        {
            continue;
        }
        let norm = normalize_simplified_token(&simp);
        let char_len = norm.chars().count();
        let has_ea = norm.chars().any(is_east_asian_script);
        let len_ok = if has_ea {
            (5..=32).contains(&char_len)
        } else {
            s.contains(char::is_whitespace) && (10..=48).contains(&char_len)
        };
        if !len_ok
            || norm == title_norm
            || (!artist_norm.is_empty() && (norm == artist_norm || artist_norm.contains(&norm)))
        {
            continue;
        }
        return norm;
    }
    String::new()
}

/// 利用标题残留歌词线索对候选歌词正文进行文本实证加减分，解决无歌手同名曲误配。
pub(crate) fn score_lyric_hint(query: &TrackQuery, lines: &[crate::lyrics::lrc::LyricLine]) -> i32 {
    let hint = query.lyric_hint();
    if hint.is_empty() {
        return 0;
    }
    let has_ea = hint.chars().any(is_east_asian_script);
    let char_len = hint.chars().count();
    let (head_sub, tail_sub) = if has_ea && char_len >= 8 {
        let head_end = hint.char_indices().nth(6).map_or(hint.len(), |(i, _)| i);
        let tail_start = hint.char_indices().nth(char_len - 6).map_or(0, |(i, _)| i);
        (&hint[..head_end], &hint[tail_start..])
    } else {
        ("", "")
    };

    let mut prev_norm = String::new();
    let mut pair_buf = String::new();
    let mut partial_hit = false;

    for line in lines {
        if crate::lyrics::lrc::is_credit_line(&line.text) {
            continue;
        }
        let cur_norm = normalize_simplified_token(&to_simplified_chinese(&line.text));
        if cur_norm.is_empty() {
            continue;
        }
        if cur_norm.contains(hint) {
            return 36;
        }
        pair_buf.clear();
        if !prev_norm.is_empty() {
            pair_buf.push_str(&prev_norm);
            pair_buf.push_str(&cur_norm);
            if pair_buf.contains(hint) {
                return 36;
            }
        }
        if !partial_hit
            && !head_sub.is_empty()
            && (cur_norm.contains(head_sub)
                || cur_norm.contains(tail_sub)
                || pair_buf.contains(head_sub)
                || pair_buf.contains(tail_sub))
        {
            partial_hit = true;
        }
        prev_norm = cur_norm;
    }

    if partial_hit {
        26
    } else if query.primary_cache.artist_tokens.is_empty() {
        -30
    } else {
        0
    }
}

fn extract_artist_before_quote(prefix: &str) -> (Option<String>, bool) {
    if prefix.is_empty() {
        return (None, false);
    }
    let mut tail = prefix
        .rsplit(['！', '!', '，', '|', '｜', '丨', '：', ':', ']', '】', '〗', '。'])
        .next()
        .map(str::trim)
        .unwrap_or("");

    for lead in [
        "纯享版", "纯享", "純享版", "純享", "完整版", "现场", "現場", "直拍", "官方", "舞台",
        "原唱", "live", "LIVE",
    ] {
        if let Some(rest) = tail.strip_prefix(lead) {
            let rest_trimmed = rest.trim_start();
            if !rest_trimmed.is_empty() && rest.len() > rest_trimmed.len() {
                tail = rest_trimmed;
                break;
            }
        }
    }

    if tail.is_empty() {
        return (None, false);
    }
    let tail_simp = to_simplified_chinese(tail).to_lowercase();
    if is_browser_noise_tag_simp(&tail_simp) {
        return (None, false);
    }
    if looks_like_descriptive_prefix_simp(tail, &tail_simp) {
        return (None, true);
    }
    let len = tail.chars().count();
    if (1..=25).contains(&len) {
        (Some(tail.to_string()), false)
    } else {
        (None, true)
    }
}

fn looks_like_descriptive_prefix(s: &str) -> bool {
    let trimmed = s.trim();
    !trimmed.is_empty()
        && looks_like_descriptive_prefix_simp(s, &to_simplified_chinese(trimmed).to_lowercase())
}

fn looks_like_descriptive_prefix_simp(raw: &str, simp: &str) -> bool {
    let char_count = simp.chars().count();
    if char_count == 0 {
        return false;
    }
    if char_count >= 3 && simp.ends_with('版') {
        return true;
    }
    const DESCRIPTIVE_PHRASES: &[&str] = &[
        "时候", "听听", "路上", "单曲循环", "这首", "一首", "运镜", "百万", "开口跪", "燃爆",
        "全场", "头皮发麻", "泪目", "神级", "宝藏", "推荐", "必听", "太好听", "好听到", "循环",
        "翻唱", "弹唱", "纯享", "合集", "盘点", "剪辑", "混剪", "卡点", "踩点", "高燃", "治愈",
        "伤感", "催泪", "怀旧", "经典老歌", "下班", "深夜", "晚安", "开车", "车载",
    ];
    if DESCRIPTIVE_PHRASES.iter().any(|p| simp.contains(p))
        || SHOW_EVENT_KEYWORDS.iter().any(|p| simp.contains(p))
    {
        return true;
    }
    if !has_collab_separator(raw) {
        let cjk_count = simp.chars().filter(|&c| is_cjk_ideograph(c)).count();
        if cjk_count >= 8 {
            return true;
        }
    }
    false
}

fn closing_bracket(c: char) -> Option<char> {
    match c {
        '(' => Some(')'), '（' => Some('）'), '[' => Some(']'), '【' => Some('】'), '〖' => Some('〗'),
        _ => None,
    }
}

fn strip_leading_square_bracket(s: &str) -> Option<(&str, &str)> {
    let open = s.chars().next()?;
    let close = match open { '【' => '】', '〖' => '〗', '[' => ']', _ => return None };
    let after_open = open.len_utf8();
    let rel_end = s[after_open..].find(close)?;
    let inner = s[after_open..after_open + rel_end].trim();
    let rest = &s[after_open + rel_end + close.len_utf8()..];
    Some((inner, rest))
}

fn artist_norm_matches(a: &str, b: &str) -> bool {
    !a.is_empty() && !b.is_empty() && (a == b || a.contains(b) || b.contains(a))
}

fn push_alt_pair(
    alt_pairs: &mut Vec<(String, String)>,
    title: &str,
    artist: &str,
    primary_title: &str,
    primary_artist: &str,
) {
    let (t, a) = (title.trim(), artist.trim());
    if alt_pairs.len() >= 3 || t.is_empty() {
        return;
    }
    if t.eq_ignore_ascii_case(primary_title.trim()) && a.eq_ignore_ascii_case(primary_artist.trim()) {
        return;
    }
    if alt_pairs.iter().any(|(et, ea)| et.eq_ignore_ascii_case(t) && ea.eq_ignore_ascii_case(a)) {
        return;
    }
    alt_pairs.push((t.to_string(), a.to_string()));
}

fn plausible_song_title_norm(s: &str) -> Option<String> {
    let trimmed = s.trim();
    let char_len = trimmed.chars().count();
    if char_len == 0 || char_len > 32
        || trimmed.chars().any(|c| matches!(c, '？' | '?' | '！' | '!' | '，' | '。' | '…'))
    {
        return None;
    }
    let simp = to_simplified_chinese(trimmed);
    let norm = normalize_simplified_token(&simp);
    let min_len = if norm.chars().any(is_cjk_ideograph) { 2 } else { 3 };
    if norm.chars().count() < min_len || looks_like_stream_date_or_tag(trimmed) {
        return None;
    }
    let simp_lower = simp.to_lowercase();
    if is_browser_noise_tag_simp(&simp_lower)
        || is_likely_media_channel_simp(&simp_lower)
        || looks_like_event_or_show_segment_simp(&simp_lower)
        || looks_like_descriptive_prefix_simp(trimmed, &simp_lower)
        || NON_SONG_SLICE_KEYWORDS.iter().any(|k| simp_lower.contains(k))
    {
        return None;
    }
    Some(norm)
}

fn push_soft_title_fallback(
    alt_pairs: &mut Vec<(String, String)>,
    title: &str,
    primary_title: &str,
    primary_artist: &str,
    smtc_artist_norm: &str,
) {
    let t = title.trim();
    if alt_pairs.len() >= 3 || t.is_empty() {
        return;
    }
    let Some(title_norm) = plausible_song_title_norm(t) else {
        return;
    };
    if !smtc_artist_norm.is_empty() && title_norm == smtc_artist_norm {
        return;
    }
    push_alt_pair(alt_pairs, t, "", primary_title, primary_artist);
}

fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    let nb = needle.as_bytes();
    nb.is_empty() || haystack.as_bytes().windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb))
}

fn contains_ascii_word_ignore_case(haystack: &str, word: &str) -> bool {
    let (hb, wb) = (haystack.as_bytes(), word.as_bytes());
    !wb.is_empty() && hb.len() >= wb.len() && (0..=hb.len() - wb.len()).any(|i| {
        hb[i..i + wb.len()].eq_ignore_ascii_case(wb)
            && (i == 0 || !hb[i - 1].is_ascii_alphanumeric())
            && (i + wb.len() == hb.len() || !hb[i + wb.len()].is_ascii_alphanumeric())
    })
}

fn rfind_ascii_ignore_case(haystack: &str, needle: &str) -> Option<usize> {
    let (hb, nb) = (haystack.as_bytes(), needle.as_bytes());
    (!nb.is_empty() && hb.len() >= nb.len())
        .then(|| (0..=hb.len() - nb.len()).rev().find(|&i| hb[i..i + nb.len()].eq_ignore_ascii_case(nb)))?
}

fn ends_with_ascii_ignore_case(haystack: &str, suffix: &str) -> bool {
    let (hb, sb) = (haystack.as_bytes(), suffix.as_bytes());
    hb.len() >= sb.len() && hb[hb.len() - sb.len()..].eq_ignore_ascii_case(sb)
}

fn collapse_whitespace_in_place(s: &mut String) {
    let mut prev_space = true;
    let needs_collapse = s.chars().any(|ch| {
        if ch.is_whitespace() {
            let bad = ch != ' ' || prev_space;
            prev_space = true;
            bad
        } else {
            prev_space = false;
            false
        }
    }) || (prev_space && !s.is_empty());
    if needs_collapse {
        let mut out = String::with_capacity(s.len());
        for part in s.split_whitespace() {
            if !out.is_empty() { out.push(' '); }
            out.push_str(part);
        }
        *s = out;
    }
}

#[derive(Default)]
struct CoverAnnotations {
    original_artist: Option<String>,
    cover_artist: Option<String>,
    is_cover: bool,
    original_on_left: bool,
}

fn has_dash_separator(s: &str) -> bool {
    s.contains(" - ") || s.contains(" – ") || s.contains(" — ")
}

fn has_cover_or_orig_signal(s: &str) -> bool {
    s.contains("原唱")
        || s.contains("原曲")
        || s.contains("原创")
        || s.contains("原創")
        || s.contains("翻唱")
        || s.contains("弹唱")
        || s.contains("彈唱")
        || s.contains("清唱")
        || s.contains("歌ってみた")
        || s.contains("カバー")
        || s.contains("弾き語り")
        || contains_ascii_ignore_case(s, "cover")
        || contains_ascii_ignore_case(s, "orig")
        || contains_ascii_ignore_case(s, "vocal")
}

fn has_left_side_source_paren(title: &str) -> bool {
    for sep in [" - ", " – ", " — ", " l "] {
        if let Some((left, _)) = title.split_once(sep) {
            return left.contains(['(', '（']) && left.contains('《') && left.contains('》');
        }
    }
    false
}

fn extract_suffix_original_artist(inner: &str) -> Option<&str> {
    for suf in ["原创曲", "原創曲", "原曲", "原唱"] {
        if let Some(prefix) = inner.strip_suffix(suf).map(str::trim) {
            let p_simp = to_simplified_chinese(prefix).to_lowercase();
            let generic = matches!(
                p_simp.as_str(),
                "" | "原版" | "官方" | "本家" | "日语" | "日文" | "中文" | "韩语" | "韩文"
                    | "英文" | "个人" | "纯"
            );
            if !generic && (1..=25).contains(&prefix.chars().count()) {
                return Some(prefix);
            }
        }
    }
    None
}

fn extract_cover_and_original_annotations(title: &mut String) -> CoverAnnotations {
    let mut ann = CoverAnnotations::default();
    if !has_cover_or_orig_signal(title) {
        return ann;
    }

    if title.contains(['(', '（', '[', '【', '〖']) {
        let mut out: Option<String> = None;
        let mut i = 0usize;
        while let Some(c) = title[i..].chars().next() {
            let next_i = i + c.len_utf8();
            let mut stripped_end: Option<usize> = None;
            if let Some(close_ch) = closing_bracket(c) {
                if let Some(rel) = title[next_i..].find(close_ch) {
                    let end = next_i + rel;
                    let inner = title[next_i..end].trim();
                    let mut got_orig = false;
                    let matched = if let Some(orig) = strip_cjk_or_ascii_prefix(
                        inner,
                        &["原唱：", "原唱:", "原唱 ", "原曲：", "原曲:", "original:", "orig:"],
                    ) {
                        (1..=25).contains(&orig.chars().count()).then(|| {
                            ann.original_artist.get_or_insert_with(|| orig.to_string());
                            got_orig = true;
                        }).is_some()
                    } else if let Some(orig) = extract_suffix_original_artist(inner) {
                        ann.original_artist.get_or_insert_with(|| orig.to_string());
                        got_orig = true;
                        true
                    } else if let Some(cov) = strip_cjk_or_ascii_prefix(
                        inner,
                        &["翻唱：", "翻唱:", "翻唱 ", "cover by ", "covered by ", "cover：", "cover:", "cover.", "vocal：", "vocal:"],
                    ) {
                        (1..=25).contains(&cov.chars().count()).then(|| {
                            ann.cover_artist.get_or_insert_with(|| cov.to_string());
                            ann.is_cover = true;
                        }).is_some()
                    } else {
                        let simp_lower = to_simplified_chinese(inner).to_lowercase();
                        if ASCII_COVER_TAILS.contains(&simp_lower.as_str())
                            || CJK_COVER_TAILS.contains(&simp_lower.as_str())
                            || matches!(simp_lower.as_str(), "人声翻唱" | "吉他弹唱" | "钢琴弹唱")
                        {
                            ann.is_cover = true;
                            true
                        } else if let Some(prefix_cov) = inner.strip_suffix("翻唱").map(str::trim) {
                            let p_simp = to_simplified_chinese(prefix_cov).to_lowercase();
                            let generic = matches!(
                                p_simp.as_str(),
                                "" | "女声" | "男声" | "人声" | "吉他" | "钢琴" | "神级" | "绝美"
                                    | "高能" | "开口跪" | "治愈" | "清唱" | "完整" | "全曲"
                            );
                            (!generic
                                && !prefix_cov.contains(['《', '》', '「', '」', '『', '』'])
                                && (1..=20).contains(&prefix_cov.chars().count()))
                            .then(|| {
                                ann.cover_artist.get_or_insert_with(|| prefix_cov.to_string());
                                ann.is_cover = true;
                            })
                            .is_some()
                        } else {
                            false
                        }
                    };
                    if got_orig && !has_dash_separator(&title[..i]) && has_dash_separator(&title[end..]) {
                        ann.original_on_left = true;
                    }
                    if matched {
                        stripped_end = Some(end + close_ch.len_utf8());
                    }
                }
            }
            if let Some(skip_to) = stripped_end {
                out.get_or_insert_with(|| {
                    let mut buf = String::with_capacity(title.len());
                    buf.push_str(&title[..i]);
                    buf
                });
                i = skip_to;
            } else {
                if let Some(ref mut buf) = out {
                    buf.push(c);
                }
                i = next_i;
            }
        }
        if let Some(mut rebuilt) = out {
            collapse_whitespace_in_place(&mut rebuilt);
            if !rebuilt.is_empty() {
                *title = rebuilt;
            }
        }
    }

    fn split_right_tag<'a>(title: &'a str, seps: &[&str], ascii_ci: bool) -> Option<(usize, &'a str)> {
        for sep in seps {
            let pos = if ascii_ci { rfind_ascii_ignore_case(title, sep) } else { title.rfind(sep) };
            if let Some(p) = pos {
                let (l_end, r) = (title[..p].trim_end(), title[p + sep.len()..].trim());
                if !l_end.trim_start().is_empty() && (1..=25).contains(&r.chars().count()) {
                    return Some((l_end.len(), r));
                }
            }
        }
        None
    }
    if let Some((new_len, r)) = split_right_tag(
        title,
        &[" / 原唱：", " / 原唱:", "/原唱：", "/原唱:", "｜原唱：", "| 原唱：", "| 原唱:"],
        false,
    ) {
        ann.original_artist.get_or_insert_with(|| r.to_string());
        title.truncate(new_len);
    }
    if let Some((new_len, r)) = split_right_tag(title, &[" / 翻唱：", " / 翻唱:", "/翻唱：", "/翻唱:"], false)
        .or_else(|| split_right_tag(title, &[" / cover by ", " covered by ", " cover by "], true))
    {
        ann.cover_artist.get_or_insert_with(|| r.to_string());
        ann.is_cover = true;
        title.truncate(new_len);
    }
    if strip_trailing_cover_segment(title) || strip_cover_suffix(title) {
        ann.is_cover = true;
    }

    if !ann.is_cover
        && (title.contains("翻唱")
            || title.contains("弹唱")
            || title.contains("彈唱")
            || title.contains("清唱")
            || title.contains("歌ってみた")
            || title.contains("カバー")
            || title.contains("弾き語り")
            || contains_ascii_word_ignore_case(title, "cover"))
    {
        ann.is_cover = true;
    }

    ann
}

fn strip_cjk_or_ascii_prefix<'a>(s: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    for p in prefixes {
        if s.len() >= p.len()
            && s.is_char_boundary(p.len())
            && s.as_bytes()[..p.len()].eq_ignore_ascii_case(p.as_bytes())
        {
            let rest = s[p.len()..].trim();
            if !rest.is_empty() {
                return Some(rest);
            }
        }
    }
    None
}

fn extract_leading_bracket_title(title: &str) -> Option<(&str, &str)> {
    let (inner, raw_rest) = strip_leading_square_bracket(title.trim())?;
    let rest = raw_rest
        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '：' | '-' | '|' | '｜' | '/'))
        .trim();
    (!inner.is_empty() && !rest.is_empty() && inner.chars().count() <= 35).then_some((inner, rest))
}

fn extract_prefix_bracket_title(title: &str) -> Option<(&str, &str)> {
    for (open, close) in [('【', '】'), ('〖', '〗'), ('[', ']')] {
        let Some(start) = title.find(open) else {
            continue;
        };
        let after_open = start + open.len_utf8();
        let Some(rel_end) = title[after_open..].find(close) else {
            continue;
        };
        let prefix = title[..start].trim();
        let inner = title[after_open..after_open + rel_end].trim();
        let p_len = prefix.chars().count();
        let i_len = inner.chars().count();
        let prefix_has_dash_sep =
            prefix.contains(" - ") || prefix.contains(" – ") || prefix.contains(" — ");
        if !prefix_has_dash_sep
            && (2..=35).contains(&p_len)
            && (1..=45).contains(&i_len)
            && !looks_like_stream_date_or_tag(inner)
            && {
                let inner_simp = to_simplified_chinese(inner).to_lowercase();
                !is_browser_noise_tag_simp(&inner_simp)
                    && !looks_like_version_or_collab_bracket_simp(&inner_simp)
            }
            && !is_likely_media_channel(prefix)
        {
            return Some((inner, prefix));
        }
    }
    None
}

#[cfg(test)]
fn looks_like_version_or_collab_bracket(inner: &str) -> bool {
    looks_like_version_or_collab_bracket_simp(&to_simplified_chinese(inner.trim()).to_lowercase())
}

fn looks_like_version_or_collab_bracket_simp(simp: &str) -> bool {
    if simp.is_empty() {
        return true;
    }
    const COLLAB_OR_VERSION_TAGS: &[&str] = &[
        "feat", "ft.", "ft ", "with ", "remaster", "version", "ver.", "edit", "demo", "extended",
        "explicit", "prod.", "ncs release", "ost",
        // 保留不易误判长词的连写括号匹配，短词（如 live/cover）继续走严格词边界
        "remix", "acoustic", "instrumental", "karaoke", "nightcore",
    ];
    COLLAB_OR_VERSION_TAGS.iter().any(|k| simp.contains(k))
        || VERSION_MARKERS.iter().any(|m| contains_marker(simp, m))
}

fn contains_four_digit_year(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if bytes[i..i + 4].iter().all(|b| b.is_ascii_digit()) {
            let left_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
            let right_ok = i + 4 == bytes.len() || !bytes[i + 4].is_ascii_digit();
            if left_ok && right_ok {
                if let Ok(year) = s[i..i + 4].parse::<u32>() {
                    if (2000..=2099).contains(&year) {
                        return true;
                    }
                }
            }
            i += 4;
        } else {
            i += 1;
        }
    }
    false
}

fn looks_like_stream_date_or_tag(s: &str) -> bool {
    s.contains('/')
        || contains_four_digit_year(s)
        || contains_ascii_ignore_case(s, "live")
        || contains_ascii_ignore_case(s, "ep.")
        || (s.len() >= 3
            && s.as_bytes()[..2].eq_ignore_ascii_case(b"ep")
            && (s.as_bytes()[2].is_ascii_digit() || s.as_bytes()[2] == b' '))
}

fn is_collab_x_at(s: &str, byte_idx: usize) -> bool {
    let b = s.as_bytes()[byte_idx];
    if b != b'X' && b != b'x' {
        return false;
    }
    let Some(prev) = s[..byte_idx].chars().next_back() else {
        return false;
    };
    let Some(next) = s[byte_idx + 1..].chars().next() else {
        return false;
    };
    (prev.is_whitespace() && next.is_whitespace())
        || (is_cjk_ideograph(prev) && is_cjk_ideograph(next))
        || (b == b'X' && s[..byte_idx].chars().nth_back(1).is_some() && is_cjk_ideograph(next))
        || (b == b'X' && is_cjk_ideograph(prev) && next.is_ascii_uppercase())
}

fn has_collab_separator(s: &str) -> bool {
    s.contains(['/', '、', '&', '×', '+'])
        || s.bytes()
            .enumerate()
            .any(|(i, b)| (b == b'X' || b == b'x') && is_collab_x_at(s, i))
}

fn looks_like_event_or_show_segment(s: &str) -> bool {
    looks_like_event_or_show_segment_simp(&to_simplified_chinese(s.trim()).to_lowercase())
}

fn looks_like_event_or_show_segment_simp(simp: &str) -> bool {
    contains_four_digit_year(simp)
        || SHOW_EVENT_KEYWORDS.iter().any(|k| simp.contains(k))
        || [
            "卫视", "跨年", "中秋", "盛典", "声生不息", "好声音", "新说唱", "全开麦", "直拍",
            "纯享", "精选", "完整版",
        ]
        .iter()
        .any(|k| simp.contains(k))
}

fn strip_segment_trailing_noise(seg: &str) -> String {
    let mut cur = seg.trim();
    let mut simp_lower = to_simplified_chinese(cur).to_lowercase();
    let mut cur_chars = cur.chars().count();
    loop {
        let mut changed = false;
        for suffix in [
            "官方mv", "官方完整版", "完整版", "纯享版", "纯享", "动态歌词", "歌词版", "高音质",
            "4k修复", "4k珍藏", "4k", "无损", "高清", "official mv", "mv",
        ] {
            let suffix_chars = suffix.chars().count();
            if simp_lower.ends_with(suffix) && cur_chars > suffix_chars {
                if let Some((byte_idx, _)) = cur.char_indices().nth(cur_chars - suffix_chars) {
                    let prefix = &cur[..byte_idx];
                    if prefix.chars().next_back().is_some_and(char::is_whitespace) {
                        cur = prefix.trim_end();
                        let simp_cut = simp_lower.len() - suffix.len();
                        let new_simp_len = simp_lower[..simp_cut].trim_end().len();
                        simp_lower.truncate(new_simp_len);
                        cur_chars = cur.chars().count();
                        changed = true;
                        break;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    cur.to_string()
}

const ASCII_COVER_TAILS: &[&str] = &[
    "live cover", "acoustic cover", "vocal cover", "piano cover", "guitar cover",
    "band cover", "full cover", "male cover", "female cover", "cover ver.", "cover ver", "cover",
];

const CJK_COVER_TAILS: &[&str] = &[
    "完整翻唱", "全曲翻唱", "现场翻唱", "女声翻唱", "男声翻唱", "中文翻唱",
    "日文翻唱", "韩文翻唱", "翻唱版", "翻唱", "弹唱版", "弹唱", "清唱版", "清唱",
    "歌ってみた", "弾き語り", "カバー",
];

/// 若片段以翻唱尾标结尾，返回剥离该尾标后的左侧前缀（已去尾空白）。
fn strip_cover_marker_tail(seg: &str) -> Option<&str> {
    let trimmed = seg.trim();
    if trimmed.is_empty() {
        return None;
    }
    for m in ASCII_COVER_TAILS {
        if ends_with_ascii_ignore_case(trimmed, m) {
            let cut = trimmed.len() - m.len();
            if cut == 0 || !trimmed.as_bytes()[cut - 1].is_ascii_alphabetic() {
                return Some(trimmed[..cut].trim_end());
            }
        }
    }
    let simp = to_simplified_chinese(trimmed);
    let cur_chars = trimmed.chars().count();
    for m in CJK_COVER_TAILS {
        let m_chars = m.chars().count();
        if simp.ends_with(m) && cur_chars >= m_chars {
            let cut = if cur_chars == m_chars {
                0
            } else {
                trimmed.char_indices().nth(cur_chars - m_chars).map_or(0, |(idx, _)| idx)
            };
            return Some(trimmed[..cut].trim_end());
        }
    }
    None
}

fn has_embedded_track_structure(s: &str) -> bool {
    if has_dash_separator(s) || s.contains(" l ") {
        return true;
    }
    if [('《', '》'), ('「', '」'), ('『', '』'), ('〈', '〉')]
        .iter()
        .any(|&(o, c)| s.find(o).is_some_and(|i| s[i + o.len_utf8()..].contains(c)))
    {
        return true;
    }
    let mut depth = 0usize;
    for ch in s.chars() {
        match ch {
            '(' | '（' | '[' | '【' | '〖' | '《' | '「' | '『' => depth += 1,
            ')' | '）' | ']' | '】' | '〗' | '》' | '」' | '』' => depth = depth.saturating_sub(1),
            '｜' | '|' | '丨' if depth == 0 => return true,
            _ => {}
        }
    }
    false
}

/// 剥离顶层分隔符（｜/|/丨//）之后的整段翻唱署名（如 "｜翻唱者 完整翻唱" 或 "/ 翻唱者 LIVE Cover"）
fn strip_trailing_cover_segment(title: &mut String) -> bool {
    let (mut depth, mut last_sep) = (0usize, None);
    for (idx, ch) in title.char_indices() {
        match ch {
            '(' | '（' | '[' | '【' | '〖' | '《' | '「' | '『' => depth += 1,
            ')' | '）' | ']' | '】' | '〗' | '》' | '」' | '』' => depth = depth.saturating_sub(1),
            '｜' | '|' | '丨' | '/' if depth == 0 => last_sep = Some((idx, idx + ch.len_utf8())),
            _ => {}
        }
    }
    let Some((sep_start, sep_end)) = last_sep else {
        return false;
    };
    let tail = title[sep_end..].trim();
    let Some(tail_prefix) = strip_cover_marker_tail(tail) else {
        return false;
    };
    let l_end = title[..sep_start].trim_end();
    if l_end.trim_start().is_empty() {
        return false;
    }
    // 防止误砍 "歌手｜歌名 完整翻唱" / "歌手 / 歌名 Cover"：仅当尾段纯为翻唱标记或左段已含完整曲目结构时整段剥离
    if !tail_prefix.is_empty() && !has_embedded_track_structure(l_end) {
        return false;
    }
    let new_len = l_end.len();
    title.truncate(new_len);
    true
}

fn strip_cover_suffix(title: &mut String) -> bool {
    let trimmed = title.trim_end();
    for m in ASCII_COVER_TAILS {
        if trimmed.len() > m.len() && ends_with_ascii_ignore_case(trimmed, m) {
            let cut = trimmed.len() - m.len();
            if let Some(prev) = trimmed[..cut].chars().next_back() {
                if prev.is_whitespace() || prev == '/' {
                    let l_end = trimmed[..cut - prev.len_utf8()].trim_end();
                    if !l_end.trim_start().is_empty() {
                        let new_len = l_end.len();
                        title.truncate(new_len);
                        return true;
                    }
                }
            }
        }
    }
    let simp = to_simplified_chinese(trimmed);
    let cur_chars = trimmed.chars().count();
    for m in CJK_COVER_TAILS {
        let m_chars = m.chars().count();
        if simp.ends_with(m) && cur_chars > m_chars {
            if let Some((byte_idx, _)) = trimmed.char_indices().nth(cur_chars - m_chars) {
                if let Some(prev) = trimmed[..byte_idx].chars().next_back() {
                    if prev.is_whitespace() || prev == '/' {
                        let l_end = trimmed[..byte_idx - prev.len_utf8()].trim_end();
                        if !l_end.trim_start().is_empty() {
                            let new_len = l_end.len();
                            title.truncate(new_len);
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

/// 检查 (a, b) 哪一侧匹配已知艺人；返回 Some(true) 表示 a 为艺人（取 b 为歌名），Some(false) 表示 b 为艺人（取 a 为歌名）
fn match_existing_artist_pair(
    a: &str,
    b: &str,
    clean_artist: &str,
    smtc_artist_norm: &str,
) -> Option<bool> {
    let owned_want_a;
    let want_a = if !smtc_artist_norm.is_empty() {
        smtc_artist_norm
    } else {
        owned_want_a = normalize_token(clean_artist);
        owned_want_a.as_str()
    };
    if artist_norm_matches(&normalize_token(a), want_a) {
        Some(true)
    } else if artist_norm_matches(&normalize_token(b), want_a) {
        Some(false)
    } else {
        None
    }
}

fn extract_artist_from_event_segment(seg: &str) -> Option<String> {
    let tokens: Vec<&str> = seg.split_whitespace().collect();
    if tokens.len() < 2 {
        return None;
    }
    let seg_simp = to_simplified_chinese(seg).to_lowercase();
    let simp_tokens: Vec<&str> = seg_simp.split_whitespace().collect();
    let keep_token = |tok_simp: &str| {
        !looks_like_event_or_show_segment_simp(tok_simp)
            && !is_browser_noise_tag_simp(tok_simp)
            && !is_likely_media_channel_simp(tok_simp)
    };
    let kept: Vec<&str> = if simp_tokens.len() == tokens.len() {
        tokens
            .into_iter()
            .zip(simp_tokens)
            .filter(|(_, tok_simp)| keep_token(tok_simp))
            .map(|(tok, _)| tok)
            .collect()
    } else {
        tokens
            .into_iter()
            .filter(|tok| keep_token(&to_simplified_chinese(tok).to_lowercase()))
            .collect()
    };
    if kept.is_empty() {
        return None;
    }
    let candidate = kept.join(" ");
    let char_len = candidate.chars().count();
    if (1..=20).contains(&char_len) && !looks_like_descriptive_prefix(&candidate) {
        Some(candidate)
    } else {
        None
    }
}

fn split_browser_pipe_title(
    clean_title: &mut String,
    clean_artist: &mut String,
    artist_is_channel: &mut bool,
    alt_pairs: &mut Vec<(String, String)>,
    smtc_artist_norm: &str,
    allow_cover_soft_fallback: bool,
    has_explicit_original: bool,
) -> bool {
    let has_cjk_pipe = clean_title.contains('｜') || clean_title.contains('丨');
    let has_dash_sep =
        clean_title.contains(" - ") || clean_title.contains(" – ") || clean_title.contains(" — ");
    let has_ascii_pipe = !has_dash_sep && clean_title.contains('|');
    if !has_cjk_pipe && !has_ascii_pipe {
        return false;
    }

    let raw_segs: Vec<&str> = clean_title
        .split(['｜', '|', '丨'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if raw_segs.len() < 2 {
        return false;
    }

    let mut segs: Vec<String> = raw_segs
        .into_iter()
        .skip_while(|s| is_browser_noise_tag(s) || matches!(*s, "现场" | "現場" | "官方" | "直拍"))
        .map(strip_segment_trailing_noise)
        .filter(|s| !s.is_empty())
        .collect();

    if segs.is_empty() {
        return false;
    }
    if segs.len() == 1 {
        *clean_title = segs.remove(0);
        return false;
    }

    let seg0 = segs[0].clone();
    let seg1 = segs[1].clone();

    if !clean_artist.is_empty() && !*artist_is_channel {
        if let Some(a_is_artist) =
            match_existing_artist_pair(&seg0, &seg1, clean_artist, smtc_artist_norm)
        {
            *clean_title = if a_is_artist { seg1 } else { seg0 };
            return true;
        }
    }

    let (e0, e1) = (
        looks_like_event_or_show_segment(&seg0),
        looks_like_event_or_show_segment(&seg1),
    );
    if e1 && !e0 {
        *clean_title = seg0.clone();
        if let Some(extracted_artist) = extract_artist_from_event_segment(&seg1) {
            if clean_artist.is_empty() || *artist_is_channel {
                *clean_artist = extracted_artist;
                *artist_is_channel = false;
            }
            if !has_explicit_original {
                push_soft_title_fallback(alt_pairs, &seg0, clean_title, clean_artist, smtc_artist_norm);
            }
        } else if *artist_is_channel {
            clean_artist.clear();
            *artist_is_channel = false;
        }
        return true;
    }

    if e0 && !e1 {
        *clean_title = seg1.clone();
        if let Some(seg2) = segs.get(2).filter(|s| !looks_like_event_or_show_segment(s) && !is_likely_media_channel(s)) {
            *clean_artist = clean_artist_or_keep(seg2);
            *artist_is_channel = false;
            if !has_explicit_original {
                push_soft_title_fallback(alt_pairs, &seg1, clean_title, clean_artist, smtc_artist_norm);
            }
        }
        return true;
    }

    let (c0, c1) = (has_collab_separator(&seg0), has_collab_separator(&seg1));
    if c0 != c1 {
        let (title_seg, artist_seg) = if c1 { (&seg0, &seg1) } else { (&seg1, &seg0) };
        *clean_title = title_seg.clone();
        *clean_artist = clean_artist_or_keep(artist_seg);
        *artist_is_channel = false;
        if !has_explicit_original {
            push_soft_title_fallback(alt_pairs, title_seg, clean_title, clean_artist, smtc_artist_norm);
        }
        return true;
    }

    let artist_from_seg0 = clean_artist_or_keep(&seg0);
    *clean_title = seg0.clone();
    *clean_artist = clean_artist_or_keep(&seg1);
    *artist_is_channel = false;
    push_alt_pair(alt_pairs, &seg1, &artist_from_seg0, clean_title, clean_artist);
    if allow_cover_soft_fallback {
        push_soft_title_fallback(alt_pairs, &seg0, clean_title, clean_artist, smtc_artist_norm);
        push_soft_title_fallback(alt_pairs, &seg1, clean_title, clean_artist, smtc_artist_norm);
    }
    true
}

/// 判断带括号片段是否更像双语艺名（如 "周杰伦 (Jay Chou)"、"아이유(IU)"、"IU (李知恩)"），避免误判为左侧歌名。
fn looks_like_parenthetical_artist_alias(s: &str) -> bool {
    let Some((open_idx, close)) = s.char_indices().find_map(|(i, c)| match c {
        '(' => Some((i, ')')),
        '（' => Some((i, '）')),
        _ => None,
    }) else {
        return false;
    };
    let outside = s[..open_idx].trim();
    let after_open = open_idx + s[open_idx..].chars().next().map_or(1, char::len_utf8);
    let Some(rel_end) = s[after_open..].find(close) else {
        return false;
    };
    let inner = s[after_open..after_open + rel_end].trim();
    if outside.is_empty() || inner.is_empty() {
        return false;
    }
    let inner_low = inner.to_ascii_lowercase();
    if inner_low.starts_with("feat") || inner_low.starts_with("ft.") || inner_low.starts_with("with ") {
        return true;
    }
    let out_ea = outside.chars().any(is_east_asian_script);
    let out_latin = outside.chars().any(|c| c.is_ascii_alphabetic());
    let in_ea = inner.chars().any(is_east_asian_script);
    let in_latin = inner.chars().any(|c| c.is_ascii_alphabetic());
    // 东亚名(拉丁名)（如 周杰伦 (Jay Chou)、아이유(IU)、딘(DEAN)）
    if out_ea && !out_latin && in_latin && !in_ea {
        return true;
    }
    // 简短单词拉丁艺名(2-4字纯汉字译名)（如 IU (李知恩)、G-DRAGON (权志龙)）
    !out_ea
        && out_latin
        && !outside.contains(' ')
        && outside.len() <= 12
        && !in_latin
        && (2..=4).contains(&inner.chars().count())
        && inner.chars().all(is_cjk_ideograph)
}

fn split_title_with_separators(
    clean_title: &mut String,
    clean_artist: &mut String,
    artist_is_channel: &mut bool,
    alt_pairs: &mut Vec<(String, String)>,
    is_browser: bool,
    smtc_artist_norm: &str,
    allow_cover_soft_fallback: bool,
    is_cover: bool,
    prefer_left_title: bool,
) {
    let mut split_hit: Option<(&str, &str, bool)> = None;
    for sep in [" - ", " – ", " — "] {
        if let Some((left, right)) = clean_title.split_once(sep) {
            let (l, r) = (left.trim(), right.trim());
            if !l.is_empty() && !r.is_empty() {
                split_hit = Some((l, r, false));
                break;
            }
        }
    }
    if split_hit.is_none() && is_browser {
        // 兼容用小写 " l " 替代 "|" 的日韩/B站歌切标题（如 "時ノ雨、最終戦争 l Orangestar"）
        if let Some((left, right)) = clean_title.split_once(" l ") {
            let (l, r) = (left.trim(), right.trim());
            if !l.is_empty()
                && !r.is_empty()
                && !right.contains(" l ")
                && (is_cover || !l.is_ascii() || !r.is_ascii())
            {
                split_hit = Some((l, r, false));
            }
        }
    }
    if split_hit.is_none() && is_browser && (clean_artist.is_empty() || *artist_is_channel) {
        if let Some((left, right)) = clean_title.split_once('_') {
            let (l, r) = (left.trim(), right.trim());
            if !l.is_empty() && !r.is_empty() && !r.contains('_') {
                split_hit = Some((l, r, true));
            }
        }
    }

    let Some((l_raw, r_raw, is_underscore)) = split_hit else {
        return;
    };
    let (l, r) = (l_raw.to_string(), r_raw.to_string());

    if !clean_artist.is_empty() && !*artist_is_channel {
        if let Some(a_is_artist) =
            match_existing_artist_pair(&l, &r, clean_artist, smtc_artist_norm)
        {
            *clean_title = if a_is_artist { r } else { l };
            return;
        }
        // 翻唱搬运 UP 主名与曲目左右段均无关时，放行改取标题内真实歌名与原唱
        if !(is_browser && is_cover) {
            return;
        }
    }

    let left_is_title = !is_browser
        || is_underscore
        || prefer_left_title
        || (l.contains(['(', '（'])
            && !r.contains(['(', '（'])
            && !looks_like_parenthetical_artist_alias(&l));
    let (title_part, artist_part) = if left_is_title { (&l, &r) } else { (&r, &l) };
    let alt_a = clean_artist_or_keep(title_part);
    *clean_title = title_part.clone();
    *clean_artist = clean_artist_or_keep(artist_part);
    *artist_is_channel = false;
    if !prefer_left_title {
        push_alt_pair(alt_pairs, artist_part, &alt_a, clean_title, clean_artist);
    }
    if is_browser && allow_cover_soft_fallback {
        push_soft_title_fallback(alt_pairs, title_part, clean_title, clean_artist, smtc_artist_norm);
        push_soft_title_fallback(alt_pairs, artist_part, clean_title, clean_artist, smtc_artist_norm);
    }
}

fn clean_artist_or_keep(raw: &str) -> String {
    let cleaned = clean_artist(raw);
    if cleaned.is_empty() {
        raw.trim().to_string()
    } else {
        cleaned
    }
}

pub fn clean_artist(artist: &str) -> String {
    let mut trimmed = artist.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    for suf in [" 等人", " 等"] {
        if let Some(prefix) = trimmed.strip_suffix(suf).map(str::trim_end) {
            if !prefix.is_empty() {
                trimmed = prefix;
                break;
            }
        }
    }
    let lower = trimmed.to_lowercase();
    if EXACT_PLACEHOLDER_ARTISTS.contains(&lower.as_str())
        || PLACEHOLDER_ARTISTS
            .iter()
            .any(|p| lower == *p || (lower.len() <= 16 && lower.contains(*p)))
    {
        return String::new();
    }
    trimmed.to_string()
}

pub fn score_candidate(query: &TrackQuery, cand: &CandidateMeta) -> Option<i32> {
    let cand_title_simp = to_simplified_chinese(&cand.title);
    let cand_title_norm = normalize_simplified_token(&cand_title_simp);
    if cand_title_norm.is_empty() {
        return None;
    }
    let cand_stripped_norm = normalize_simplified_token(&strip_parenthetical(&cand_title_simp));
    let cand_version_lower = strip_collaboration_tags(&cand_title_simp).to_lowercase();
    let cand_artist_simp = to_simplified_chinese(&cand.artist);
    let cand_artists = split_simplified_artists(&cand_artist_simp);
    let cand_album_norm = if !query.norm_album.is_empty() && !cand.album.trim().is_empty() {
        normalize_token(&cand.album)
    } else {
        String::new()
    };

    let cand_prep = PreparedCandidate {
        norm_title: &cand_title_norm,
        norm_stripped_title: &cand_stripped_norm,
        version_title_lower: &cand_version_lower,
        artist_tokens: &cand_artists,
        norm_album: &cand_album_norm,
        duration_secs: cand.duration_secs,
    };

    let mut best = score_candidate_pair(&query.primary_cache, query, &cand_prep, false);
    for alt_cache in &query.alt_caches {
        let is_soft_fallback =
            alt_cache.artist_tokens.is_empty() && !query.primary_cache.artist_tokens.is_empty();
        if let Some(score) = score_candidate_pair(alt_cache, query, &cand_prep, is_soft_fallback) {
            best = Some(best.map_or(score, |b| b.max(score)));
        }
    }
    best
}

struct PreparedCandidate<'a> {
    norm_title: &'a str,
    norm_stripped_title: &'a str,
    version_title_lower: &'a str,
    artist_tokens: &'a [String],
    norm_album: &'a str,
    duration_secs: Option<f64>,
}

fn is_reliable_title_contains(cand: &str, want: &str) -> bool {
    if !(cand.contains(want) || want.contains(cand)) {
        return false;
    }
    let cand_chars = cand.chars().count();
    let want_chars = want.chars().count();
    let shorter = cand_chars.min(want_chars);
    let longer = cand_chars.max(want_chars);
    if longer == 0 {
        return false;
    }
    let has_cjk = cand.chars().any(is_cjk_ideograph) || want.chars().any(is_cjk_ideograph);
    let min_len = if has_cjk { 2 } else { 3 };
    if shorter < min_len {
        return false;
    }
    shorter * 100 >= longer * 45
}

fn score_candidate_pair(
    pair: &CachedPairQuery,
    query: &TrackQuery,
    cand: &PreparedCandidate<'_>,
    is_soft_fallback: bool,
) -> Option<i32> {
    let want_title = pair.norm_title.as_str();
    let cand_title = cand.norm_title;
    if want_title.is_empty() || cand_title.is_empty() {
        return None;
    }

    let want_stripped = pair.norm_stripped_title.as_str();
    let cand_stripped = cand.norm_stripped_title;
    let want_cjk = pair.cjk_title.as_str();

    let title_score = if cand_title == want_title {
        35
    } else if (!want_stripped.is_empty() && cand_stripped == want_stripped)
        || (want_cjk.chars().count() >= 2
            && pair.mixed_cjk_latin
            && (cand_title == want_cjk
                || (!cand_stripped.is_empty() && cand_stripped == want_cjk)))
    {
        30
    } else if is_reliable_title_contains(cand_title, want_title) {
        24
    } else if !pair.is_chinese_title && is_loose_title_match(cand_title, want_title) {
        16
    } else {
        return None;
    };

    if is_soft_fallback {
        if title_score < 30 {
            return None;
        }
        let has_both_dur = query.duration_secs > 1.0 && cand.duration_secs.is_some_and(|cd| cd > 1.0);
        if !has_both_dur && title_score < 35 {
            return None;
        }
    }

    let want_artists = &pair.artist_tokens;
    let cand_artists = cand.artist_tokens;
    let artist_score = if is_soft_fallback {
        4
    } else if want_artists.is_empty() || cand_artists.is_empty() {
        10
    } else if want_artists.iter().any(|w| cand_artists.iter().any(|c| c == w)) {
        28
    } else if has_partial_artist_overlap(want_artists, cand_artists) {
        20
    } else if query.is_browser && query.artist_is_channel && title_score >= 30 {
        4
    } else {
        return None;
    };

    let relax_hint_dur = query.is_browser
        && query.has_lyric_hint()
        && want_artists.is_empty()
        && title_score >= 30;
    let duration_score = match (query.duration_secs > 1.0, cand.duration_secs) {
        (true, Some(cd)) if cd > 1.0 => {
            let diff = (cd - query.duration_secs).abs();
            if is_soft_fallback && diff > 35.0 {
                return None;
            }
            if query.is_browser {
                let raw_dur = if diff <= 2.0 {
                    30
                } else if diff <= 5.0 {
                    24
                } else if diff <= 12.0 {
                    14
                } else if diff <= 25.0 {
                    2
                } else if diff <= 45.0 {
                    -12
                } else {
                    -30
                };
                // 带歌词线索的无歌手同名曲在进入歌词正文核验前，不因剪辑时差提前淘汰真正原唱
                if relax_hint_dur && diff <= 90.0 {
                    raw_dur.max(-18)
                } else {
                    raw_dur
                }
            } else if diff <= 1.0 {
                30
            } else if diff <= 2.5 {
                25
            } else if diff <= 4.5 {
                16
            } else if diff <= 8.0 {
                4
            } else if diff <= 20.0 {
                -28
            } else {
                return None;
            }
        }
        _ => 0,
    };

    let want_album = query.norm_album.as_str();
    let cand_album = cand.norm_album;
    let album_score = if !want_album.is_empty() && !cand_album.is_empty() {
        if cand_album == want_album {
            14
        } else if cand_album.contains(want_album) || want_album.contains(cand_album) {
            8
        } else {
            -4
        }
    } else {
        0
    };

    let version_penalty =
        if has_extra_version_marker_prepared(&pair.version_title_lower, cand.version_title_lower) {
            -45
        } else {
            0
        };

    let total = title_score + artist_score + duration_score + album_score + version_penalty;
    if total < 20 {
        None
    } else {
        Some(total)
    }
}

fn has_mixed_cjk_and_latin(s: &str) -> bool {
    let mut has_cjk = false;
    let mut has_latin = false;
    for ch in s.chars() {
        if is_cjk_ideograph(ch) {
            has_cjk = true;
        } else if ch.is_ascii_alphabetic() {
            has_latin = true;
        }
        if has_cjk && has_latin {
            return true;
        }
    }
    false
}

fn extract_latin_only_token(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

pub fn auto_source_priority_bonus(source: LyricSource) -> i32 {
    match source {
        LyricSource::QqMusic => 4,
        LyricSource::Netease => 1,
        LyricSource::LrcLib | LyricSource::Kugou | LyricSource::Kuwo => 0,
    }
}

pub fn source_tiebreak_rank(source: LyricSource) -> u8 {
    match source {
        LyricSource::QqMusic => 3,
        LyricSource::Netease => 2,
        LyricSource::LrcLib => 1,
        LyricSource::Kugou | LyricSource::Kuwo => 0,
    }
}

pub fn parse_cn_interval_secs(interval: &str) -> Option<f64> {
    let fen = interval.find('分')?;
    let miao = interval.find('秒')?;
    if miao <= fen {
        return None;
    }
    let mins: f64 = interval[..fen].trim().parse().ok()?;
    let secs: f64 = interval[fen + '分'.len_utf8()..miao].trim().parse().ok()?;
    Some(mins * 60.0 + secs)
}

fn normalize_simplified_token(simp: &str) -> String {
    let mut out = String::with_capacity(simp.len());
    for ch in simp.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

pub fn normalize_token(s: &str) -> String {
    let simp = to_simplified_chinese(s);
    normalize_simplified_token(&simp)
}

fn split_collab_x_segments(part: &str) -> Vec<&str> {
    let mut result = Vec::new();
    let mut start = 0usize;
    for (byte_idx, b) in part.bytes().enumerate() {
        if (b == b'X' || b == b'x') && is_collab_x_at(part, byte_idx) {
            let seg = part[start..byte_idx].trim();
            if !seg.is_empty() {
                result.push(seg);
            }
            start = byte_idx + 1;
        }
    }
    let tail = part[start..].trim();
    if !tail.is_empty() {
        result.push(tail);
    }
    result
}

fn is_east_asian_script(c: char) -> bool {
    is_cjk_ideograph(c)
        || matches!(
            c as u32,
            0x3040..=0x30FF | 0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F
        )
}

fn split_simplified_artists(simp: &str) -> Vec<String> {
    fn push_unique(out: &mut Vec<String>, val: String) {
        if !out.iter().any(|e| e == &val) {
            out.push(val);
        }
    }
    let mut out = Vec::new();
    for raw_part in simp.split(['/', '、', ',', '，', '&', '×', ';', '；', '|', '｜', '+']) {
        for part in split_collab_x_segments(raw_part) {
            let n = normalize_simplified_token(part);
            if !n.is_empty() {
                push_unique(&mut out, n);
            }
            if part.contains(['(', '（']) {
                let outside = normalize_simplified_token(&strip_parenthetical(part));
                if !outside.is_empty() {
                    push_unique(&mut out, outside);
                }
                let mut i = 0usize;
                while let Some(c) = part[i..].chars().next() {
                    let next_i = i + c.len_utf8();
                    if let Some(close) = match c { '(' => Some(')'), '（' => Some('）'), _ => None } {
                        if let Some(rel) = part[next_i..].find(close) {
                            let inner_raw = part[next_i..next_i + rel].trim();
                            let inner_clean = strip_cjk_or_ascii_prefix(
                                inner_raw,
                                &["feat.", "feat ", "ft.", "ft ", "with "],
                            )
                            .unwrap_or(inner_raw);
                            let inner_low = inner_clean.to_lowercase();
                            if !matches!(inner_low.as_str(), "official" | "topic" | "vevo")
                                && !is_browser_noise_tag_simp(&inner_low)
                            {
                                let inner_norm = normalize_simplified_token(inner_clean);
                                if inner_norm.chars().count() >= 2 {
                                    push_unique(&mut out, inner_norm);
                                }
                            }
                            i = next_i + rel + close.len_utf8();
                            continue;
                        }
                    }
                    i = next_i;
                }
            }
            let base_owned;
            let base = if part.contains(['(', '（']) {
                base_owned = strip_parenthetical(part);
                base_owned.as_str()
            } else {
                part
            };
            let has_ea = base.chars().any(is_east_asian_script);
            let has_latin = base.chars().any(|c| c.is_ascii_alphabetic());
            if has_ea && has_latin {
                let ea: String = base.chars().filter(|&c| is_east_asian_script(c)).collect();
                if ea.chars().count() >= 2 {
                    push_unique(&mut out, ea);
                }
                let latin = extract_latin_only_token(base);
                if latin.len() >= 2 {
                    push_unique(&mut out, latin);
                }
            }
        }
    }
    out
}

fn has_partial_artist_overlap(a: &[String], b: &[String]) -> bool {
    for x in a {
        if x.chars().count() < 2 {
            continue;
        }
        for y in b {
            if y.chars().count() >= 2 && (x.contains(y.as_str()) || y.contains(x.as_str())) {
                return true;
            }
        }
    }
    false
}

fn strip_parenthetical(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0usize;
    for ch in s.chars() {
        match ch {
            '(' | '（' | '[' | '【' | '〖' => depth += 1,
            ')' | '）' | ']' | '】' | '〗' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

fn strip_collaboration_tags(s: &str) -> Cow<'_, str> {
    if !s.contains(['(', '（', '[', '【', '〖']) {
        return Cow::Borrowed(s);
    }
    let mut out: Option<String> = None;
    let mut i = 0usize;
    while let Some(c) = s[i..].chars().next() {
        let next_i = i + c.len_utf8();
        if let Some(close_ch) = closing_bracket(c) {
            if let Some(rel) = s[next_i..].find(close_ch) {
                let end = next_i + rel;
                let inner = &s[next_i..end];
                if contains_ascii_ignore_case(inner, "feat")
                    || contains_ascii_ignore_case(inner, "ft.")
                    || contains_ascii_ignore_case(inner, "with ")
                {
                    out.get_or_insert_with(|| {
                        let mut buf = String::with_capacity(s.len());
                        buf.push_str(&s[..i]);
                        buf
                    });
                    i = end + close_ch.len_utf8();
                    continue;
                }
            }
        }
        if let Some(ref mut buf) = out {
            buf.push(c);
        }
        i = next_i;
    }
    match out {
        Some(buf) => Cow::Owned(buf),
        None => Cow::Borrowed(s),
    }
}

fn has_extra_version_marker_prepared(want_lower: &str, cand_lower: &str) -> bool {
    for marker in VERSION_MARKERS {
        if contains_marker(cand_lower, marker) && !contains_marker(want_lower, marker) {
            return true;
        }
    }
    false
}

#[cfg(test)]
pub fn has_extra_version_marker(want_title: &str, cand_title: &str) -> bool {
    let cand = strip_collaboration_tags(&to_simplified_chinese(cand_title)).to_lowercase();
    let want = strip_collaboration_tags(&to_simplified_chinese(want_title)).to_lowercase();
    has_extra_version_marker_prepared(&want, &cand)
}

fn contains_marker(text: &str, marker: &str) -> bool {
    let is_ascii = marker.is_ascii();
    let mut offset = 0;
    while let Some(pos) = text[offset..].find(marker) {
        let start = offset + pos;
        let end = start + marker.len();
        if !is_ascii {
            return true;
        }
        let left_ok = start == 0 || !text.as_bytes()[start - 1].is_ascii_alphabetic();
        let right_ok = end >= text.len() || !text.as_bytes()[end].is_ascii_alphabetic();
        if left_ok && right_ok {
            return true;
        }
        offset = start + 1;
    }
    false
}

fn is_chinese_title(title: &str) -> bool {
    let mut has_han = false;
    for c in title.chars() {
        if ('\u{3040}'..='\u{30FF}').contains(&c) || ('\u{AC00}'..='\u{D7AF}').contains(&c) {
            return false;
        }
        if is_cjk_ideograph(c) {
            has_han = true;
        }
    }
    has_han
}

fn is_loose_title_match(cand: &str, want: &str) -> bool {
    let ca: Vec<char> = cand.chars().collect();
    let wb: Vec<char> = want.chars().collect();
    if ca.len() < 3 || wb.len() < 3 {
        return false;
    }
    let shorter = ca.len().min(wb.len());
    let need = 3usize.max(((shorter as f64) * 0.6).ceil() as usize);
    let mut prev = vec![0usize; wb.len() + 1];
    let mut cur = vec![0usize; wb.len() + 1];
    let mut best = 0usize;
    for &a in &ca {
        for (j, &b) in wb.iter().enumerate() {
            cur[j + 1] = if a == b { prev[j] + 1 } else { 0 };
            best = best.max(cur[j + 1]);
        }
        std::mem::swap(&mut prev, &mut cur);
        cur.fill(0);
    }
    best >= need
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_original_studio_track_over_cover_or_live() {
        let q = build_track_query("晴天", "周杰伦", "叶惠美", 269.0);

        let studio = CandidateMeta {
            title: "晴天".into(),
            artist: "周杰伦".into(),
            album: "叶惠美".into(),
            duration_secs: Some(269.0),
        };
        let live = CandidateMeta {
            title: "晴天 (Live)".into(),
            artist: "周杰伦".into(),
            album: "魔天伦演唱会".into(),
            duration_secs: Some(270.0),
        };
        let cover = CandidateMeta {
            title: "晴天 (原唱 周杰伦)".into(),
            artist: "RyaVocal".into(),
            album: "晴天".into(),
            duration_secs: Some(270.0),
        };

        let s_studio = score_candidate(&q, &studio).expect("studio matches");
        let s_live = score_candidate(&q, &live).unwrap_or(0);
        let s_cover = score_candidate(&q, &cover);

        assert!(s_studio > s_live + 30);
        assert!(s_cover.is_none());
    }

    #[test]
    fn duration_breaks_ties_accurately() {
        let q = build_track_query("Midnight City", "M83", "", 243.0);
        let exact = CandidateMeta {
            title: "Midnight City".into(),
            artist: "M83".into(),
            album: "Hurry Up, We're Dreaming".into(),
            duration_secs: Some(243.5),
        };
        let short_edit = CandidateMeta {
            title: "Midnight City".into(),
            artist: "M83".into(),
            album: "Single".into(),
            duration_secs: Some(195.0),
        };
        assert!(score_candidate(&q, &exact).unwrap() > score_candidate(&q, &short_edit).unwrap_or(0));
    }

    #[test]
    fn does_not_misclassify_alive_or_feat_dj() {
        assert!(!has_extra_version_marker("Alive", "Alive"));
        assert!(!has_extra_version_marker("Deliver", "Deliver"));
        assert!(!has_extra_version_marker("Shape of You", "Shape of You (feat. DJ Snake)"));
        assert!(has_extra_version_marker("晴天", "晴天 (钢琴版)"));
        assert!(has_extra_version_marker("晴天", "晴天 (Live)"));
    }

    #[test]
    fn parses_chinese_interval_format() {
        assert_eq!(parse_cn_interval_secs("4分29秒"), Some(269.0));
        assert_eq!(parse_cn_interval_secs("0分45秒"), Some(45.0));
    }

    #[test]
    fn allows_music_browsers_and_rejects_livestreams_and_video_players() {
        assert!(!is_eligible_for_lyrics("chrome.exe", "黑听民的快乐老家 - 綾音Aya - 哔哩哔哩直播，二次元弹幕直播平台", ""));
        assert!(!is_eligible_for_lyrics("chrome.exe", "[貓宮香草] 12/4 大撒幣 ，!DC !魔儲", "香草貓咪 (vanilla_shironeko)"));
        assert!(!is_eligible_for_lyrics("chrome.exe", "老皮 - Twitch", ""));
        assert!(!is_eligible_for_lyrics("chrome.exe", "【老皮】歐齁", "老皮 (mobilmobil)"));
        assert!(!is_eligible_for_lyrics("chrome.exe", "科普大揭秘 #物理 #知識 #萬萬沒想到", "kai fieldmark"));
        assert!(!is_eligible_for_lyrics_with_duration("chrome.exe", "短片試聽", "歌手", 20.0));
        assert!(!is_eligible_for_lyrics_with_duration("chrome.exe", "兩小時歌單合集", "頻道", 3600.0));

        assert!(!is_eligible_for_lyrics("bilibili.exe", "晴天", "周杰伦"));
        assert!(!is_eligible_for_lyrics("PotPlayerMini64.exe", "Movie.mkv", ""));
        assert!(!is_eligible_for_lyrics("vlc.exe", "Video", ""));
        assert!(!is_eligible_for_lyrics("com.riotgames.RiotGames.RiotClient", "Riot Client", ""));

        assert!(is_eligible_for_lyrics_with_duration("chrome.exe", "晴天", "周杰倫", 269.0));
        assert!(is_eligible_for_lyrics("msedge.exe", "十年", "陳奕迅"));
        assert!(is_eligible_for_lyrics("firefox.exe", "稻香", "周杰倫"));

        assert!(is_eligible_for_lyrics("cloudmusic.exe", "十年", "陈奕迅"));
        assert!(is_eligible_for_lyrics("QQMusic.exe", "晴天", "周杰伦"));
        assert!(is_eligible_for_lyrics("KuGou.exe", "稻香", "周杰伦"));
        assert!(is_eligible_for_lyrics("Spotify.exe", "Blinding Lights", "The Weeknd"));
        assert!(is_eligible_for_lyrics("SodaMusic.exe", "晴天", "周杰伦"));
        assert!(is_eligible_for_lyrics("AppleInc.AppleMusicWin_nzyj5cx40ttqa!App", "晴天", "周杰伦"));
        assert!(is_eligible_for_lyrics("Folia.exe", "晴天", "周杰伦"));
        assert!(is_eligible_for_lyrics("SPlayer.exe", "十年", "陈奕迅"));
        assert!(is_eligible_for_lyrics("SPlayer Next.exe", "稻香", "周杰伦"));
        assert!(is_eligible_for_lyrics("Feishin.exe", "Blinding Lights", "The Weeknd"));
    }

    #[test]
    fn converts_traditional_to_simplified_and_matches_cn_catalog() {
        assert_eq!(to_simplified_chinese("周杰倫"), "周杰伦");
        assert_eq!(to_simplified_chinese("草東沒有派對"), "草东没有派对");
        assert_eq!(to_simplified_chinese("鮮花"), "鲜花");
        assert_eq!(to_simplified_chinese("陳奕迅"), "陈奕迅");
        assert_eq!(to_simplified_chinese("愛人錯過"), "爱人错过");

        let q = build_track_query_for_app("chrome.exe", "晴天", "周杰倫", "葉惠美", 269.0);
        let cand = CandidateMeta {
            title: "晴天".into(),
            artist: "周杰伦".into(),
            album: "叶惠美".into(),
            duration_secs: Some(269.0),
        };
        let score = score_candidate(&q, &cand).expect("traditional query should match simplified catalog");
        assert!(score >= 95, "expected high score >= 95, got {score}");
    }

    #[test]
    fn parses_youtube_and_bilibili_titles_and_scores_correctly() {
        let q_bili = build_track_query_for_app(
            "chrome.exe",
            "【4K珍藏】吉他一响燃爆全场！回春丹《鲜花》摇滚开唱，听得人头皮发麻！#青春歌会 clip",
            "SMG音乐频道",
            "",
            255.0,
        );
        assert_eq!(q_bili.clean_title, "鲜花");
        assert_eq!(q_bili.clean_artist, "回春丹");
        let cand_bili = CandidateMeta {
            title: "鲜花".into(),
            artist: "回春丹".into(),
            album: "耳鬼".into(),
            duration_secs: Some(254.0),
        };
        assert!(score_candidate(&q_bili, &cand_bili).unwrap_or(0) >= 85);

        let q_yt = build_track_query_for_app(
            "chrome.exe",
            "周杰倫 Jay Chou【晴天 Sunny Day】Official MV",
            "杰威爾音樂 JVR Music",
            "",
            275.0,
        );
        assert_eq!(q_yt.clean_title, "晴天 Sunny Day");
        assert_eq!(q_yt.clean_artist, "周杰倫 Jay Chou");
        let cand_jay = CandidateMeta {
            title: "晴天".into(),
            artist: "周杰伦".into(),
            album: "叶惠美".into(),
            duration_secs: Some(269.0),
        };
        assert!(score_candidate(&q_yt, &cand_jay).unwrap_or(0) >= 65);

        let q_und = build_track_query_for_app(
            "chrome.exe",
            "烂泥_草东没有派对_哔哩哔哩_bilibili",
            "",
            "",
            162.0,
        );
        assert_eq!(q_und.clean_title, "烂泥");
        assert_eq!(q_und.clean_artist, "草东没有派对");

        let q_live = build_track_query_for_app(
            "chrome.exe",
            "Teddy Swims - Lose Control (Live at The Ryman)",
            "Teddy Swims",
            "",
            210.0,
        );
        assert_eq!(q_live.clean_title, "Lose Control (Live at The Ryman)");
        assert_eq!(q_live.clean_artist, "Teddy Swims");

        let q_rev = build_track_query_for_app("chrome.exe", "爛泥 - 草東沒有派對", "", "", 162.0);
        let cand_caodong = CandidateMeta {
            title: "烂泥".into(),
            artist: "草东没有派对".into(),
            album: "丑奴儿".into(),
            duration_secs: Some(162.0),
        };
        assert!(score_candidate(&q_rev, &cand_caodong).unwrap_or(0) >= 85);

        let q_chan = build_track_query_for_app("chrome.exe", "十年", "滾石唱片 ROCK RECORDS", "", 205.0);
        assert!(q_chan.artist_is_channel);
        let cand_eason = CandidateMeta {
            title: "十年".into(),
            artist: "陈奕迅".into(),
            album: "黑白灰".into(),
            duration_secs: Some(205.0),
        };
        assert!(score_candidate(&q_chan, &cand_eason).unwrap_or(0) >= 65);
    }

    #[test]
    fn allows_album_edition_tag_and_tolerates_mv_duration_gap() {
        assert!(!has_extra_version_marker("晴天", "晴天 (专辑版)"));
        assert!(!has_extra_version_marker("鲜花", "鲜花 (影视版)"));
        assert!(has_extra_version_marker("晴天", "晴天 (钢琴版)"));
        assert!(has_extra_version_marker("晴天", "晴天 (翻唱版)"));
        assert!(has_extra_version_marker("晴天", "晴天 (Live)"));

        let q_mv = build_track_query_for_app("chrome.exe", "晴天", "周杰倫", "", 284.0);
        let cand_15s = CandidateMeta {
            title: "晴天".into(),
            artist: "周杰伦".into(),
            album: "".into(),
            duration_secs: Some(269.0),
        };
        let cand_60s = CandidateMeta {
            title: "晴天".into(),
            artist: "周杰伦".into(),
            album: "".into(),
            duration_secs: Some(220.0),
        };
        assert!(score_candidate(&q_mv, &cand_15s).unwrap_or(0) >= 60);
        assert!(score_candidate(&q_mv, &cand_60s).unwrap_or(0) < 40);
    }

    #[test]
    fn browser_detection_excludes_false_positive_apps() {
        assert!(!is_browser_app("ZenlessZoneZero.exe"));
        assert!(!is_browser_app("SearchApp.exe"));
        assert!(!is_browser_app("Knowledge.exe"));
        assert!(!is_browser_app("EdgeOfEternity.exe"));
        assert!(!is_browser_app("OperaHouse.exe"));
        assert!(!is_browser_app("ArcRaiders.exe"));

        assert!(is_browser_app("chrome.exe"));
        assert!(is_browser_app("msedge.exe"));
        assert!(is_browser_app("arc.exe"));
        assert!(is_browser_app("zen.exe"));
        assert!(is_browser_app("opera_gx.exe"));
        assert!(is_browser_app("Microsoft.MicrosoftEdge.Stable_8wekyb3d8bbwe!App"));
        assert!(is_browser_app("TheBrowserCompany.Arc_ttt1ap7aakyb4!Arc"));
    }

    #[test]
    fn fixes_twitch_paren_false_positives_and_blocks_bare_livestreams() {
        assert!(is_eligible_for_lyrics("chrome.exe", "晴天", "周杰倫 (Jay)"));
        assert!(is_eligible_for_lyrics("chrome.exe", "十年", "陳奕迅 (Eason)"));
        assert!(is_eligible_for_lyrics("chrome.exe", "アイドル", "YOASOBI (Official)"));
        assert!(is_eligible_for_lyrics("chrome.exe", "周杰倫 魔天倫演唱會實況", "周杰倫"));
        assert!(is_eligible_for_lyrics("chrome.exe", "交響音樂會實況", "國家交響樂團"));

        assert!(!is_eligible_for_lyrics_with_duration("chrome.exe", "🔴 聊天雜談", "某主播", 0.0));
        assert!(!is_eligible_for_lyrics_with_duration("chrome.exe", "24/7 Chill Radio", "LoFi Girl", 0.0));
        assert!(!is_eligible_for_lyrics_with_duration("chrome.exe", "【LIVE】今天打APEX", "實況主", 0.0));
        assert!(!is_eligible_for_lyrics("chrome.exe", "艾爾登法環 遊戲實況精華", "某玩家"));
    }

    #[test]
    fn preserves_hash_titles_unicode_case_and_separator_edge_cases() {
        let q1 = build_track_query_for_app("chrome.exe", "#thatPOWER", "will.i.am", "", 279.0);
        assert_eq!(q1.clean_title, "#thatPOWER");

        let q2 = build_track_query_for_app("chrome.exe", "C# minor", "Chopin", "", 240.0);
        assert_eq!(q2.clean_title, "C# minor");

        let q3 = build_track_query_for_app("chrome.exe", "Song #2", "Blur", "", 122.0);
        assert_eq!(q3.clean_title, "Song #2");

        let q_unicode = build_track_query_for_app("chrome.exe", "İstanbul MV", "Artist", "", 200.0);
        assert_eq!(q_unicode.clean_title, "İstanbul");

        let q_bang = build_track_query_for_app("chrome.exe", "!!! - Artist", "Artist", "", 200.0);
        assert_eq!(q_bang.clean_title, "!!!");

        let q_remix = build_track_query_for_app("chrome.exe", "Alan Walker - Faded [Remix]", "", "", 212.0);
        assert_eq!(q_remix.clean_title, "Faded [Remix]");
        assert_eq!(q_remix.clean_artist, "Alan Walker");
        assert!(looks_like_stream_date_or_tag("2028 錄播"));
        assert!(looks_like_version_or_collab_bracket("feat. Drake"));
        assert!(looks_like_version_or_collab_bracket("DJRemix"));
        assert!(!looks_like_version_or_collab_bracket("Alive"));

        let q_short = build_track_query("爱", "小虎队", "", 220.0);
        let unrelated = CandidateMeta {
            title: "我最亲爱的宝贝之夜".into(),
            artist: "小虎队".into(),
            album: "".into(),
            duration_secs: Some(220.0),
        };
        assert!(score_candidate(&q_short, &unrelated).is_none());

        assert!(is_cjk_ideograph('\u{20000}'));
    }

    #[test]
    fn handles_real_world_iqiyi_up_prefix_and_fullwidth_pipe_titles() {
        for (raw_title, raw_artist, dur, exp_title, exp_artist, exp_alt, score_case) in [
            (
                "纯享：黄旭/杨和苏KeyNG《冠军相》| 2025新说唱",
                "iQIYI 潮综艺 - Get the iQIYI APP",
                210.0,
                Some("冠军相"),
                Some("黄旭/杨和苏KeyNG"),
                None,
                Some((cand("冠军相", "黄旭 / 杨和苏KeyNG", 210.0), 85)),
            ),
            (
                "纯享丨TizzyT《Going Go 2022》",
                "iQIYI 潮综艺 - Get the iQIYI APP",
                195.0,
                Some("Going Go 2022"),
                Some("TizzyT"),
                None,
                None,
            ),
            (
                "乐哥百万运镜版《周旋》",
                "乐哥",
                220.0,
                Some("周旋"),
                Some(""),
                None,
                None,
            ),
            (
                "下班路上是时候听听《没那么简单》",
                "治愈歌单精选",
                308.0,
                Some("没那么简单"),
                None,
                None,
                Some((cand("没那么简单", "黄小琥", 308.0), 65)),
            ),
            (
                "思诺《画心》绝美翻唱片段",
                "思诺",
                240.0,
                Some("画心"),
                None,
                Some(("画心", "")),
                Some((cand("画心", "张靓颖", 242.0), 60)),
            ),
            (
                "若月亮没来｜宝石GemX王宇宙X杨宗纬｜2024中秋晚会",
                "CCTV音乐频道",
                235.0,
                Some("若月亮没来"),
                None,
                None,
                Some((cand("若月亮没来", "王宇宙Leto / 乔浚丞", 235.0), 80)),
            ),
            (
                "我们的歌 ｜2024湾区升明月晚会 王力宏",
                "CCTV",
                245.0,
                Some("我们的歌"),
                Some("王力宏"),
                None,
                Some((cand("我们的歌", "王力宏", 245.0), 85)),
            ),
            (
                "一生所爱｜李泉X古巨基｜声生不息",
                "芒果TV音乐频道",
                270.0,
                Some("一生所爱"),
                None,
                None,
                Some((cand("一生所爱", "古巨基 / 李泉", 270.0), 85)),
            ),
            (
                "薛之谦｜租购 官方MV",
                "海蝶音乐",
                258.0,
                None,
                None,
                None,
                Some((cand("租购", "薛之谦", 258.0), 85)),
            ),
        ] {
            let q = build_track_query_for_app("chrome.exe", raw_title, raw_artist, "", dur);
            if let Some(t) = exp_title {
                assert_eq!(q.clean_title, t, "{raw_title}");
            }
            if let Some(a) = exp_artist {
                assert_eq!(q.clean_artist, a, "{raw_title}");
            }
            if let Some((at, aa)) = exp_alt {
                assert_eq!(q.alt_pairs, vec![(at.into(), aa.into())], "{raw_title}");
            }
            if let Some((c, min_score)) = score_case {
                assert!(score_candidate(&q, &c).unwrap_or(0) >= min_score, "{raw_title}");
            }
        }
    }

    fn cand(title: &str, artist: &str, dur: f64) -> CandidateMeta {
        CandidateMeta { title: title.into(), artist: artist.into(), album: "".into(), duration_secs: Some(dur) }
    }

    #[test]
    fn handles_bilibili_and_youtube_cover_titles_and_rejects_non_songs() {
        let orig = cand("周旋", "某原唱", 220.0);
        let cover = cand("周旋", "折原露露", 220.0);

        for (title, expect_exact) in [
            ("周旋（Hi-Res）【折原露露】", false),
            ("周旋（Hi-Res）〖折原露露〗", false),
            ("【折原露露】周旋（Hi-Res）", true),
            ("〖折原露露〗周旋", true),
        ] {
            let q = build_track_query_for_app("chrome.exe", title, "", "", 220.0);
            if expect_exact {
                assert_eq!((q.clean_title.as_str(), q.clean_artist.as_str()), ("周旋", "折原露露"), "{title}");
            }
            let (s_orig, s_cov) = (score_candidate(&q, &orig).unwrap_or(0), score_candidate(&q, &cover).unwrap_or(0));
            assert!(s_orig >= 60 && s_cov > s_orig, "{title}: orig={s_orig}, cov={s_cov}");
        }

        for (title, artist, exp_title, exp_artist, target, dur) in [
            ("【翻唱】周旋 - 折原露露", "", None, None, &orig, 220.0),
            ("〖翻唱〗周旋 - 折原露露", "", None, None, &orig, 220.0),
            ("折原露露 - 周旋 (Cover)", "", Some("周旋"), None, &orig, 220.0),
            ("周旋【折原露露翻唱】", "", Some("周旋"), Some("折原露露"), &orig, 220.0),
            ("周旋〖折原露露翻唱〗", "折原露露", Some("周旋"), Some("折原露露"), &orig, 220.0),
            ("起风了 (Cover by 折原露露)", "", Some("起风了"), Some("折原露露"), &cand("起风了", "买辣椒也用券", 325.0), 325.0),
        ] {
            let q = build_track_query_for_app("chrome.exe", title, artist, "", dur);
            if let Some(t) = exp_title { assert_eq!(q.clean_title, t, "{title}"); }
            if let Some(a) = exp_artist { assert_eq!(q.clean_artist, a, "{title}"); }
            assert!(score_candidate(&q, target).unwrap_or(0) >= 60, "{title}");
        }

        for (title, artist) in [("周旋（原唱：某原唱）", "折原露露"), ("周旋 / 原唱：某原唱", "")] {
            let q = build_track_query_for_app("chrome.exe", title, artist, "", 220.0);
            assert_eq!((q.clean_title.as_str(), q.clean_artist.as_str()), ("周旋", "某原唱"), "{title}");
            assert!(score_candidate(&q, &orig).unwrap_or(0) >= 85, "{title}");
        }

        let q_chat = build_track_query_for_app("chrome.exe", "【折原露露】今天和大家聊天杂谈一下！", "折原露露", "", 220.0);
        assert!(q_chat.alt_pairs.is_empty());
        for bad in ["【搞笑切片】大吃一惊！", "〖搞笑切片〗大吃一惊！"] {
            assert!(!is_eligible_for_lyrics("chrome.exe", bad, "某切片man"), "{bad}");
        }
        assert!(score_candidate(&build_track_query_for_app("chrome.exe", "周旋【折原露露】", "", "", 600.0), &orig).is_none());
        let q_one = build_track_query_for_app("chrome.exe", "【折原露露】爱", "折原露露", "", 220.0);
        assert!(!q_one.alt_pairs.iter().any(|(_, a)| a.is_empty()));
    }

    #[test]
    fn preserves_artist_verification_when_trusted_smtc_or_original_artist_is_known() {
        let mut jay = cand("晴天", "周杰伦", 269.0);
        jay.album = "叶惠美".into();
        let bad_qingtian = cand("晴天", "完全无关歌手", 269.0);
        let orig_zx = cand("周旋", "某原唱", 220.0);
        let cov_zx = cand("周旋", "折原露露", 220.0);
        let bad_zx = cand("周旋", "完全无关歌手", 220.0);

        let q_jay = build_track_query_for_app("chrome.exe", "周杰伦 - 晴天", "周杰伦", "", 269.0);
        assert!(q_jay.alt_pairs.is_empty());
        for (title, smtc) in [
            ("周杰伦 - 晴天", "周杰伦"),
            ("周杰伦 - 晴天", ""),
            ("周杰伦｜晴天", "周杰伦"),
            ("周杰伦【晴天】", "周杰伦"),
            ("【周杰伦】晴天", "周杰伦"),
            ("周杰伦《晴天》", "周杰伦"),
        ] {
            let q = build_track_query_for_app("chrome.exe", title, smtc, "", 269.0);
            assert!(score_candidate(&q, &jay).unwrap_or(0) >= 85, "{title}");
            assert!(score_candidate(&q, &bad_qingtian).is_none(), "{title} 不得放行無關歌手");
        }

        for title in ["周旋（原唱：某原唱）", "《周旋》（原唱：某原唱）"] {
            let q = build_track_query_for_app("chrome.exe", title, "折原露露", "", 220.0);
            assert!(!q.alt_pairs.iter().any(|(_, a)| a.is_empty()), "{title}");
            assert!(score_candidate(&q, &orig_zx).unwrap_or(0) >= 85, "{title}");
            assert!(score_candidate(&q, &bad_zx).is_none(), "{title}");
        }
        let q_hollow = build_track_query_for_app("chrome.exe", "周旋（Hi-Res）〖折原露露〗", "折原露露", "", 220.0);
        assert!(score_candidate(&q_hollow, &cov_zx).unwrap_or(0) >= 85);
        assert!(score_candidate(&q_hollow, &bad_zx).is_none());
    }

    #[test]
    fn fixes_leading_space_utf8_truncate_panic_and_clean_artist_false_positives() {
        for (input, exp_title, exp_orig, exp_cov) in [
            (" 晴天 / 原唱：周杰伦", " 晴天", Some("周杰伦"), None),
            ("  周旋 / 翻唱：折原露露", "  周旋", None, Some("折原露露")),
            (" 晴天 cover", " 晴天", None, None),
            (" 晴天 翻唱", " 晴天", None, None),
        ] {
            let mut title = input.to_string();
            let ann = extract_cover_and_original_annotations(&mut title);
            assert_eq!(title, exp_title, "input={input}");
            assert_eq!(ann.original_artist.as_deref(), exp_orig, "input={input}");
            assert_eq!(ann.cover_artist.as_deref(), exp_cov, "input={input}");
        }

        assert_eq!(clean_artist("The Edge"), "The Edge");
        assert_eq!(clean_artist("Chromeo"), "Chromeo");
        assert_eq!(clean_artist("Firefox"), "");
        assert_eq!(clean_artist("Edge"), "");
        assert_eq!(clean_artist("Microsoft Edge"), "");
        assert_eq!(clean_artist("Google Chrome"), "");

        assert!(matches!(to_simplified_chinese("Midnight City"), Cow::Borrowed("Midnight City")));
        assert_eq!(to_simplified_chinese("周杰倫"), "周杰伦");
    }

    #[test]
    fn handles_bilibili_cover_clip_collections_and_multilingual_artists() {
        // 括号后缀原唱 + 个人搬运 UP 主 + 全角竖线翻唱尾段
        let q_suisei = build_track_query_for_app(
            "chrome.exe",
            "ビビデバ（星街すいせい原创曲） - 星街彗星｜토키노 메리 完整翻唱",
            "猫屋町レン",
            "",
            160.0,
        );
        assert_eq!(q_suisei.clean_title, "ビビデバ");
        assert_eq!(q_suisei.clean_artist, "星街すいせい");
        assert!(score_candidate(&q_suisei, &cand("ビビデバ", "星街すいせい", 160.0)).unwrap_or(0) >= 90);
        assert!(score_candidate(&q_suisei, &cand("ビビデバ", "星街彗星", 160.0)).unwrap_or(0) >= 90);

        // 括号内《动漫/日剧/专辑》出处不得被误抽为歌名
        for (raw, up, dur, exp_title, target) in [
            (
                "しるし（《文豪野犬》第四季ED） - Lucklife｜토키노 메리 完整翻唱",
                "猫屋町レン",
                236.0,
                "しるし",
                cand("しるし", "ラックライフ / Lucklife", 236.0),
            ),
            (
                "白日（日剧《冤罪律师》主题曲） - King Gnu｜토키노 메리 完整翻唱",
                "猫屋町レン",
                271.0,
                "白日",
                cand("白日", "King Gnu", 271.0),
            ),
            (
                "You (=I)（《RED PLANET》收录曲） - 脸红的思春期｜토키노 메리 完整翻唱",
                "猫屋町レン",
                166.0,
                "You (=I)",
                cand("You(=I)", "볼빨간사춘기", 166.0),
            ),
            (
                "残酷な天使のテーゼ（EVA《新世纪福音战士》主题曲） - 高桥洋子｜토키노 메리 完整翻唱",
                "猫屋町レン",
                240.0,
                "残酷な天使のテーゼ",
                cand("残酷な天使のテーゼ", "高橋洋子", 240.0),
            ),
            (
                "【韩】「APPETITE」《鸣潮 / 安娜 OST》/ 토키노 메리 (常乃メリ TOKINO MARY) Cover",
                "Sumi_0v0",
                175.0,
                "APPETITE",
                cand("APPETITE", "Wuthering Waves", 175.0),
            ),
        ] {
            let q = build_track_query_for_app("chrome.exe", raw, up, "", dur);
            assert_eq!(q.clean_title, exp_title, "{raw}");
            assert!(score_candidate(&q, &target).unwrap_or(0) >= 60, "{raw} -> {:?}", q);
        }

        // 斜线 LIVE Cover 整段剥离、小写 l 分隔、前导感叹框、双向 歌手-歌名、双语括号艺名与"等"字
        for (raw, up, dur, target, min_score) in [
            (
                "핑클 Fin.K.L - 화이트（白色 White）｜토키노 메리 完整翻唱",
                "猫屋町レン",
                214.0,
                cand("화이트", "Fin.K.L", 214.0),
                85,
            ),
            (
                "크리스마스니까（因为是圣诞节） - 成始璄 等｜토키노 메리 完整翻唱",
                "猫屋町レン",
                220.0,
                cand("크리스마스니까", "성시경", 220.0),
                60,
            ),
            (
                "Heartbreaker - G-DRAGON (权志龙)｜토키노 메리 完整翻唱",
                "猫屋町レン",
                206.0,
                cand("Heartbreaker", "G-DRAGON", 206.0),
                85,
            ),
            (
                "紅蓮華 - LiSA / 토키노 메리 (常乃メリ TOKINO MARY) LIVE COVER",
                "Sumi_0v0",
                237.0,
                cand("紅蓮華", "LiSA", 237.0),
                90,
            ),
            (
                "時ノ雨、最終戦争 l Orangestar / 토키노 메리 (常乃メリ TOKINO MARY) Cover",
                "Sumi_0v0",
                222.0,
                cand("時ノ雨、最終戦争", "Orangestar", 222.0),
                90,
            ),
            (
                "【未公开Cover | 这个才是最强的】니요(Ne-Yo) - 소 식(So Sick) / 토키노 메리 (常乃メリ Tokino Mary) Cover",
                "Sumi_0v0",
                169.0,
                cand("So Sick", "Ne-Yo", 169.0),
                80,
            ),
            (
                "딘(DEAN) - D(Half Moon) / 토키노 메리 (常乃メリ Tokino Mary) LIVE Cover",
                "Sumi_0v0",
                227.0,
                cand("D (Half Moon)", "DEAN", 227.0),
                90,
            ),
            (
                "고양이 - 선우정아 (Feat. 아이유) / 토키노 메리 (常乃メリ Tokino Mary) LIVE Cover",
                "Sumi_0v0",
                193.0,
                cand("고양이", "선우정아", 193.0),
                90,
            ),
            (
                "제제(Zeze) - 아이유(IU) / 토키노 메리 (常乃メリ Tokino Mary) LIVE Cover",
                "Sumi_0v0",
                188.0,
                cand("제제", "IU", 188.0),
                85,
            ),
            (
                "ヨルシカ - 言って。/ 토키노 메리 (常乃メリ Tokino Mary) LIVE Cover",
                "Sumi_0v0",
                240.0,
                cand("言って。", "ヨルシカ", 240.0),
                90,
            ),
        ] {
            let q = build_track_query_for_app("chrome.exe", raw, up, "", dur);
            let s = score_candidate(&q, &target).unwrap_or(0);
            assert!(s >= min_score, "{raw}: score={s} < {min_score}, q=({}, {}, {:?})", q.clean_title, q.clean_artist, q.alt_pairs);
        }

        // 不误伤含 cover 子串的英文歌名（如 Discover / Recover）
        let q_disc = build_track_query_for_app("chrome.exe", "Daft Punk - Discovery / Discover", "Daft Punk", "", 210.0);
        assert_eq!(q_disc.clean_title, "Discovery / Discover");

        // 回归防线：双段 "歌手｜歌名 完整翻唱" 不得把歌名整段砍掉
        let q_pipe_cov = build_track_query_for_app("chrome.exe", "LiSA｜紅蓮華 完整翻唱", "猫屋町レン", "", 237.0);
        assert!(score_candidate(&q_pipe_cov, &cand("紅蓮華", "LiSA", 237.0)).unwrap_or(0) >= 85, "{q_pipe_cov:?}");

        // 回归防线：标准 "歌手(双语艺名) - 歌名" 主配对不得颠倒
        for (raw, exp_t, exp_a) in [
            ("周杰伦 (Jay Chou) - 晴天", "晴天", "周杰伦 (Jay Chou)"),
            ("아이유(IU) - Blueming", "Blueming", "아이유(IU)"),
            ("딘(DEAN) - Instagram", "Instagram", "딘(DEAN)"),
        ] {
            let q = build_track_query_for_app("chrome.exe", raw, "", "", 220.0);
            assert_eq!((q.clean_title.as_str(), q.clean_artist.as_str()), (exp_t, exp_a), "{raw}");
        }

        // 回归防线：【《歌名》翻唱】与 (LIVE Cover) 括号
        let q_bk = build_track_query_for_app("chrome.exe", "【《青花瓷》翻唱】周杰伦", "猫屋町レン", "", 239.0);
        assert_eq!(q_bk.clean_title, "青花瓷");
        let q_live_paren = build_track_query_for_app("chrome.exe", "紅蓮華 - LiSA (LIVE Cover)", "Sumi_0v0", "", 237.0);
        assert!(score_candidate(&q_live_paren, &cand("紅蓮華", "LiSA", 237.0)).unwrap_or(0) >= 90, "{q_live_paren:?}");
        assert!(!q_live_paren.clean_title.to_ascii_lowercase().contains("cover"));

        // 回归防线：split_simplified_artists 不把括号内外韩文黏连成脏 token
        let tokens = split_simplified_artists("선우정아 (Feat. 아이유)");
        assert!(tokens.iter().any(|t| t == "선우정아") && tokens.iter().any(|t| t == "아이유"));
        assert!(!tokens.iter().any(|t| t == "선우정아아이유"), "{tokens:?}");
    }

    #[test]
    fn extracts_post_quote_artist_and_disambiguates_homonym_via_lyric_hint() {
        let mk_line = |t: f64, s: &str| crate::lyrics::lrc::LyricLine {
            time_secs: t,
            text: s.to_string(),
            explicit_interlude_after: false,
            words: Vec::new(),
            translation: None,
        };

        // 真实案例 1：无歌手同名曲《海阔天空》带副歌歌词线索，且剪辑时长(275s)比 Beyond(326s) 短 51s、离信乐团/张惠妹(279s) 更近
        let q = build_track_query_for_app(
            "chrome.exe",
            "『海阔天空』 原谅我这一生不羁放纵爱自由~",
            "",
            "",
            275.0,
        );
        assert_eq!(q.clean_title, "海阔天空");
        assert!(q.clean_artist.is_empty());
        assert_eq!(q.lyric_hint(), "原谅我这一生不羁放纵爱自由");

        let beyond_meta = CandidateMeta { title: "海阔天空".into(), artist: "Beyond".into(), album: String::new(), duration_secs: Some(326.0) };
        let shin_meta = CandidateMeta { title: "海阔天空".into(), artist: "信乐团".into(), album: String::new(), duration_secs: Some(280.0) };
        let amei_meta = CandidateMeta { title: "海阔天空".into(), artist: "张惠妹".into(), album: String::new(), duration_secs: Some(279.0) };

        let s_beyond_meta = score_candidate(&q, &beyond_meta).expect("Beyond must survive candidate pre-score");
        let s_shin_meta = score_candidate(&q, &shin_meta).unwrap();
        let s_amei_meta = score_candidate(&q, &amei_meta).unwrap();

        // 跨行拆分也应精确命中 Beyond 副歌，并压倒未命中的信乐团/张惠妹
        let beyond_lines = vec![
            mk_line(60.0, "原谅我这一生"),
            mk_line(64.0, "不羁放纵爱自由"),
        ];
        let shin_lines = vec![mk_line(10.0, "我曾怀疑我 走在沙漠中")];
        let amei_lines = vec![mk_line(10.0, "到了这个时候 还说什么")];

        let beyond_total = s_beyond_meta + score_lyric_hint(&q, &beyond_lines);
        let shin_total = s_shin_meta + score_lyric_hint(&q, &shin_lines);
        let amei_total = s_amei_meta + score_lyric_hint(&q, &amei_lines);
        assert!(beyond_total > shin_total + 20 && beyond_total > amei_total + 20, "beyond={beyond_total} shin={shin_total} amei={amei_total}");

        // 真实案例 2：书名号后置歌手 + 引号歌词线索
        let q2 = build_track_query_for_app(
            "chrome.exe",
            "【𝐇𝐢-𝐑𝐞𝐬无损音质】｜《海阔天空》- BEYOND -‘原谅我这一生不羁放纵爱自由’",
            "",
            "",
            326.0,
        );
        assert_eq!(q2.clean_title, "海阔天空");
        assert_eq!(q2.clean_artist, "BEYOND");
        assert_eq!(q2.lyric_hint(), "原谅我这一生不羁放纵爱自由");

        // 常见后置歌手格式与长句防误判
        let q3 = build_track_query_for_app("chrome.exe", "《晴天》- 周杰伦", "", "", 269.0);
        assert_eq!((q3.clean_title.as_str(), q3.clean_artist.as_str()), ("晴天", "周杰伦"));
        let q4 = build_track_query_for_app("chrome.exe", "《海阔天空》- 原谅我这一生不羁放纵爱自由", "", "", 326.0);
        assert_eq!((q4.clean_title.as_str(), q4.clean_artist.as_str()), ("海阔天空", ""));
        assert_eq!(q4.lyric_hint(), "原谅我这一生不羁放纵爱自由");

        // 回归防线：非歌词感叹副标题不误抽为歌词线索
        let q5 = build_track_query_for_app("chrome.exe", "【阿梓歌】 Beyond《海阔天空》！！！第一次但是豪庭版！", "", "", 326.0);
        assert_eq!((q5.clean_title.as_str(), q5.clean_artist.as_str()), ("海阔天空", "Beyond"));
        assert!(!q5.has_lyric_hint(), "unexpected hint: {}", q5.lyric_hint());
    }
}
