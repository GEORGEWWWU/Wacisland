use std::collections::HashSet;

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

/// 使用 Windows 內建 `LCMapStringEx` 將繁體中文轉換為簡體中文（失敗時安全回退原字串）。
pub fn to_simplified_chinese(s: &str) -> String {
    if !s.chars().any(is_cjk_ideograph) {
        return s.to_string();
    }
    // "zh-CN\0" UTF-16
    const LOCALE_ZH_CN: [u16; 6] = [b'z' as u16, b'h' as u16, b'-' as u16, b'C' as u16, b'N' as u16, 0];
    const STACK_CAP: usize = 128;
    let map = |src: &[u16], dst: &mut [u16]| unsafe {
        let (ptr, cap) = if dst.is_empty() { (std::ptr::null_mut(), 0) } else { (dst.as_mut_ptr(), dst.len() as i32) };
        LCMapStringEx(LOCALE_ZH_CN.as_ptr(), LCMAP_SIMPLIFIED_CHINESE, src.as_ptr(), src.len() as i32, ptr, cap, std::ptr::null(), std::ptr::null(), 0)
    };
    // 常見短標題（<=128 UTF-16 單元）走堆疊緩衝，省去 2 次 Vec 分配與 1 次測長 FFI。
    if s.len() <= STACK_CAP {
        let (mut src_buf, mut dst_buf, mut n) = ([0u16; STACK_CAP], [0u16; STACK_CAP], 0usize);
        for u in s.encode_utf16() { src_buf[n] = u; n += 1; }
        if n > 0 {
            let w = map(&src_buf[..n], &mut dst_buf);
            if w > 0 && (w as usize) <= STACK_CAP {
                return String::from_utf16_lossy(&dst_buf[..w as usize]);
            }
        }
    }
    let src: Vec<u16> = s.encode_utf16().collect();
    if src.is_empty() || src.len() > i32::MAX as usize {
        return s.to_string();
    }
    let needed = map(&src, &mut []);
    if needed <= 0 {
        return s.to_string();
    }
    let mut dst = vec![0u16; needed as usize];
    let w = map(&src, &mut dst);
    if w <= 0 || (w as usize) > dst.len() { s.to_string() } else { String::from_utf16_lossy(&dst[..w as usize]) }
}

fn is_cjk_ideograph(c: char) -> bool {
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

/// 預先快取的簡體化與正規化查詢資訊，避免在候選評分迴圈中重複呼叫 `LCMapStringEx` FFI。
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
    pub artist_tokens: HashSet<String>,
}

impl CachedPairQuery {
    fn build(title: &str, artist: &str) -> Self {
        let simplified_title = to_simplified_chinese(title);
        let simplified_artist = to_simplified_chinese(artist);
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
    #[allow(dead_code)]
    pub clean_album: String,
    pub duration_secs: f64,
    pub is_browser: bool,
    pub artist_is_channel: bool,
    pub alt_pairs: Vec<(String, String)>,
    pub(crate) primary_cache: CachedPairQuery,
    pub(crate) alt_caches: Vec<CachedPairQuery>,
    pub(crate) norm_album: String,
}

impl TrackQuery {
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

const PLACEHOLDER_ARTISTS: &[&str] = &[
    "edge",
    "chrome",
    "firefox",
    "potplayer",
    "bilibili",
    "哔哩哔哩",
    "网易云",
    "云音乐",
    "qq音乐",
    "qq 音乐",
    "qqmusic",
    "酷狗",
    "kugou",
    "酷我",
    "kuwo",
    "虾米",
    "咪咕",
    "汽水音乐",
    "spotify",
    "apple music",
    "itunes",
    "youtube music",
    "soundcloud",
    "系统媒体",
];

const BROWSER_VIDEO_SUFFIXES: &[&str] = &[
    "-稍后再看-哔哩哔哩视频",
    "- 稍后再看 - 哔哩哔哩视频",
    "-哔哩哔哩视频",
    "- 哔哩哔哩视频",
    "_哔哩哔哩bilibili",
    "_哔哩哔哩_bilibili",
    "_bilibili",
    "- YouTube Music",
    "- YouTube",
    "- 哔哩哔哩",
    "-哔哩哔哩",
    "-电视剧-高清完整正版视频在线观看-优酷",
    "-电影-高清完整正版视频在线观看-优酷",
    "-综艺-高清完整正版视频在线观看-优酷",
    "-动漫-高清完整正版视频在线观看-优酷",
];

const VERSION_MARKERS: &[&str] = &[
    "live",
    "现场",
    "演唱会",
    "音乐会",
    "remix",
    "混音",
    "伴奏",
    "纯音乐",
    "instrumental",
    "karaoke",
    "钢琴曲",
    "吉他曲",
    "弹唱",
    "翻唱",
    "cover",
    "原唱",
    "独唱",
    "合唱",
    "片段",
    "慢摇",
    "0.8x",
    "1.2x",
    "dj",
    "钢琴版",
    "吉他版",
    "纯音乐版",
    "伴奏版",
    "dj版",
    "慢摇版",
    "翻唱版",
    "女声版",
    "男声版",
    "童声版",
    "加速版",
    "降调版",
    "升调版",
    "消音版",
    "铃声版",
    "live版",
    "现场版",
    "弹唱版",
    "戏腔版",
    "唢呐版",
    "二胡版",
    "古筝版",
    "八音盒",
    "music box",
    "sped up",
    "slowed",
    "nightcore",
    "acoustic",
];

/// 專屬音樂播放器 AUMID / 執行檔關鍵字（必定放行歌詞搜尋）。
const MUSIC_PLAYER_ALLOWLIST: &[&str] = &[
    "cloudmusic",
    "netease",
    "163music",
    "qqmusic",
    "kugou",
    "kuwo",
    "soda",
    "qishui",
    "汽水",
    "migu",
    "spotify",
    "applemusic",
    "apple.music",
    "itunes",
    "cider",
    "youtubemusic",
    "youtube music",
    "ytmusic",
    "lx-music",
    "lxmusic",
    "yesplaymusic",
    "saltplayer",
    "musicfree",
    "listen1",
    "alger",
    "moekoe",
    "foobar",
    "musicbee",
    "aimp",
    "winamp",
    "dopamine",
    "mediamonkey",
    "tidal",
    "deezer",
    "qobuz",
    "amazonmusic",
    "soundcloud",
    "groove",
    "zunemusic",
    "roon",
];

/// 主流瀏覽器精確執行檔名稱（去 `.exe` 後比對），避免 `"arc"` / `"zen"` / `"edge"` / `"opera"` 誤放行非瀏覽器程式。
const BROWSER_EXE_STEMS: &[&str] = &[
    "chrome",
    "chromium",
    "msedge",
    "edge",
    "firefox",
    "brave",
    "vivaldi",
    "opera",
    "opera_gx",
    "operagx",
    "arc",
    "zen",
    "zen_browser",
    "waterfox",
    "floorp",
    "librewolf",
    "thorium",
    "360chrome",
    "qqbrowser",
];

/// 允許接通道尾綴（如 `_beta`、`-esr`、`gx`）的明確瀏覽器執行檔前綴。
const BROWSER_EXE_PREFIXES: &[&str] = &[
    "chrome",
    "chromium",
    "msedge",
    "firefox",
    "brave",
    "vivaldi",
    "opera",
];

/// 高辨識度瀏覽器 AUMID 子字串（不含過短易誤判詞彙）。
const BROWSER_AUMID_FRAGMENTS: &[&str] = &[
    "msedge",
    "microsoftedge",
    "google.chrome",
    "mozilla.firefox",
    "bravesoftware",
    "operasoftware",
    "operagx",
    "operastable",
    "thebrowsercompany.arc",
    "zen_browser",
    "zenbrowser",
    "zen-browser",
];

/// AUMID 經標點切分後可視為瀏覽器的精確 token（排除易與遊戲／系統 App 撞名的短詞）。
const BROWSER_AUMID_EXACT_TOKENS: &[&str] = &[
    "chrome",
    "chromium",
    "msedge",
    "firefox",
    "brave",
    "vivaldi",
];

/// 常見影音頻道／唱片公司／綜藝節目詞彙（瀏覽器來源若命中則視為頻道名而非單一歌手）。
const MEDIA_CHANNEL_KEYWORDS: &[&str] = &[
    "频道",
    "唱片",
    "音乐",
    "music",
    "records",
    "entertainment",
    "studio",
    "tv",
    "media",
    "vevo",
    "娱乐",
    "影音",
    "传媒",
    "电台",
    "歌会",
    "first take",
    "字幕",
    "翻译",
    "搬运",
    "clips",
    "channel",
    "iqiyi",
    "爱奇艺",
    "潮综艺",
    "综艺",
    "精选",
    "卫视",
    "芒果tv",
    "腾讯视频",
    "优酷",
    "哔哩哔哩",
    "get the",
    "官方频道",
    "音乐现场",
    "音乐台",
    "歌单",
    "晚会",
    "variety",
];

/// 瀏覽器標題括號內純影音／畫質／官方標籤（剝離時不影響 Live / Remix / feat.）。
const BROWSER_NOISE_PAREN_TAGS: &[&str] = &[
    "official music video",
    "official mv",
    "official video",
    "official audio",
    "official lyric video",
    "lyric video",
    "lyrics",
    "music video",
    "mv",
    "m/v",
    "4k",
    "4k珍藏",
    "4k修复",
    "4k60fps",
    "1080p",
    "hd", "hi-res", "hires", "hi res", "flac", "mp3", "hq",
    "完整版", "动态歌词", "歌词版", "歌词", "纯享", "纯享版",
    "官方mv", "官方版", "无损", "无损音质", "高音质", "母带", "杜比",
    "高清修复", "高码率", "人声", "纯人声", "熟肉", "歌切", "歌回",
    "歌回切片", "歌曲切片", "clip", "shorts", "visualizer", "audio", "pv",
];

/// 非音樂切片／雜談／遊戲關鍵字（用於純歌名軟備援長相護欄，防止誤配無關歌曲）。
const NON_SONG_SLICE_KEYWORDS: &[&str] = &[
    "杂谈", "聊天", "切片", "破防", "攻略", "开箱", "测评", "评测", "吐槽",
    "回放", "录播", "实况", "日常", "vlog", "吃播", "搞笑", "名场面", "整活",
    "联机", "通关", "速通", "教程", "教学", "科普", "解说",
];

/// 瀏覽器標題尾端裸露修飾詞（純 ASCII 小寫，無括號時從右端安全剝離）。
const BROWSER_TRAILING_NOISE: &[&str] = &[
    "official music video",
    "official lyric video",
    "official video",
    "official audio",
    "official mv",
    "music video",
    "lyric video",
    "m/v",
    "mv",
    "clip",
];

/// 判斷 `app_id` 是否為主流網頁瀏覽器（且非獨立音樂播放器）。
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
        return BROWSER_EXE_PREFIXES.iter().any(|&prefix| {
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
        .any(|tok| !tok.is_empty() && BROWSER_AUMID_EXACT_TOKENS.contains(&tok))
}

/// 瀏覽器來源的明顯非歌曲時長判斷（短於 40 秒或長於 15 分鐘）。
pub fn is_browser_non_song_duration(app_id: &str, duration_secs: f64) -> bool {
    is_browser_app(app_id)
        && duration_secs.is_finite()
        && duration_secs > 1.0
        && (duration_secs < 40.0 || duration_secs > 900.0)
}

/// 明確非音樂類的桌面影片播放器、遊戲啟動器與通訊/剪輯軟體黑名單。
/// 除瀏覽器走專屬過濾外，其餘未命中此黑名單的第三方音樂播放器（如 Folia、SPlayer Next 等）
/// 一律放行，不再因白名單遺漏而無法取得歌詞。
const NON_MUSIC_APP_BLACKLIST: &[&str] = &[
    "bilibili",
    "potplayer",
    "vlc",
    "mpv",
    "mpc-hc",
    "mpc-be",
    "kmplayer",
    "gomplayer",
    "kodi",
    "douyin",
    "iqiyi",
    "youku",
    "qqlive",
    "tencentvideo",
    "mango",
    "mgtv",
    "netflix",
    "primevideo",
    "disney",
    "riot",
    "steam",
    "epicgames",
    "battle.net",
    "wegame",
    "obs64",
    "obs32",
    "jianying",
    "capcut",
    "premiere",
    "davinci",
    "discord",
    "wechat",
    "telegram",
    "zoom",
    "teams",
    "dingtalk",
    "feishu",
    "lark",
    "slack",
];

/// 判斷媒體是否適合觸發歌詞搜尋：
/// - 已知音樂播放器直接放行；
/// - 瀏覽器套用專屬直播/短片/非歌曲過濾；
/// - 明確非音樂類桌面影片/遊戲/通訊軟體攔截；
/// - 其餘未知第三方播放器（如 Folia、SPlayer Next 等）預設放行。
pub fn is_eligible_for_lyrics_with_duration(
    app_id: &str,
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
    if is_browser_app(&app_lower) {
        if is_browser_non_song_duration(&app_lower, duration_secs) {
            return false;
        }
        return !is_likely_non_music_browser_item(t, artist.trim(), duration_secs);
    }
    !NON_MUSIC_APP_BLACKLIST.iter().any(|k| app_lower.contains(k))
}

/// 相容既有呼叫介面的歌詞資格檢查（未提供曲長時以 0.0 處理）。
#[allow(dead_code)]
pub fn is_eligible_for_lyrics(app_id: &str, title: &str, artist: &str) -> bool {
    is_eligible_for_lyrics_with_duration(app_id, title, artist, 0.0)
}

fn is_likely_non_music_browser_item(title: &str, artist: &str, duration_secs: f64) -> bool {
    let t_simp = to_simplified_chinese(title).to_lowercase();
    let a_simp = to_simplified_chinese(artist).to_lowercase();
    let has_valid_duration = duration_secs.is_finite() && duration_secs > 1.0;

    // 1. 明確直播平台標記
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

    // 2. Twitch 實況主格式："顯示名稱 (twitch_login)"
    // 僅限無固定曲長（直播串流）、無音樂訊號，且括號內為全小寫 Twitch 帳號格式，
    // 避免誤殺「周杰倫 (Jay)」「陳奕迅 (Eason)」「YOASOBI (Official)」等正常歌手。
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

    // 3. 無括號直播串流攔截（duration == 0 搭配明確直播指示符）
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
        let has_concert_context = [
            "演唱会",
            "音乐会",
            "音乐节",
            "演奏会",
            "歌会",
            "舞台",
            "现场版",
            "live版",
            "unplugged",
            "concert",
            "session",
            "ryman",
        ]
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

    // 4. 直播／短片指令與常見雜訊
    for marker in [
        "!dc",
        "!魔储",
        "!giveaway",
        "!gearup",
        "24/7 rerun",
        "#shorts",
        "开台",
        "直播中",
    ] {
        if t_simp.contains(marker) || a_simp.contains(marker) {
            return true;
        }
    }

    // 「实况」僅在非音樂演出語境下攔截，避免誤殺演唱會／音樂會實況
    if t_simp.contains("实况") || a_simp.contains("实况") {
        let is_music_performance = [
            "演唱会",
            "音乐会",
            "音乐节",
            "演奏会",
            "歌会",
            "舞台",
            "交响",
            "live",
            "mv",
            "music",
            "《",
            "〈",
        ]
        .iter()
        .any(|k| t_simp.contains(k) || a_simp.contains(k));
        if !is_music_performance {
            return true;
        }
    }

    let has_quote_brackets =
        title.contains('《') || title.contains('〈') || title.contains('「');

    // 5. 短影音／科普常見多 hashtag 堆疊
    if !has_quote_brackets && title.matches('#').count() >= 3 {
        return true;
    }

    // 6. 超長敘事型影片標題（無書名號且無歌手-歌名分隔）
    if title.chars().count() > 85 && !has_quote_brackets && !title.contains(" - ") {
        return true;
    }

    // 7. 無音樂訊號且開頭為明確非音樂分類前導標籤（雜談／搞笑切片／遊戲／攻略等，統一支援 【】、〖〗、[]）
    if !has_music_signal && !has_quote_brackets {
        if let Some((tag_inner, _)) = strip_leading_square_bracket(t_simp.trim()) {
            const NON_MUSIC_LEADING_TAGS: &[&str] = &[
                "杂谈", "搞笑", "搞笑切片", "切片", "游戏", "攻略", "测评", "开箱", "日常", "vlog",
            ];
            if NON_MUSIC_LEADING_TAGS.contains(&tag_inner) {
                return true;
            }
        }
    }

    false
}

/// Cleans raw SMTC metadata into a normalized search query (Title + Artist + Album + Duration).
#[allow(dead_code)]
pub fn build_track_query(title: &str, artist: &str, album: &str, duration_secs: f64) -> TrackQuery {
    build_track_query_for_app("", title, artist, album, duration_secs)
}

/// 依來源應用程式類型（專屬音樂播放器 vs 瀏覽器）拆解與清洗 SMTC 中繼資料。
pub fn build_track_query_for_app(
    app_id: &str,
    title: &str,
    artist: &str,
    album: &str,
    duration_secs: f64,
) -> TrackQuery {
    let is_browser = is_browser_app(app_id);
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

    if is_browser {
        clean_title = strip_browser_title_noise(&clean_title);
        let cover_ann = extract_cover_and_original_annotations(&mut clean_title);
        let has_trusted_smtc = !smtc_artist_norm.is_empty();
        let has_explicit_original = cover_ann.original_artist.is_some();
        // 純歌名軟備援護欄：有明確原唱時一律禁用；有可信 SMTC 歌手時僅在確有翻唱標記才放行。
        let allow_cover_soft_fallback = !has_explicit_original && cover_ann.is_cover;
        let allow_ambiguous_soft_fallback =
            !has_explicit_original && (cover_ann.is_cover || !has_trusted_smtc);

        let mut extracted_via_brackets = false;
        if let Some((quoted_title, maybe_artist, prefix_was_descriptive, prefix_raw)) =
            extract_quoted_song_title(&clean_title)
        {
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
                || rest.contains(" — ");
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
                );
            }
        }

        // 整合標題中明確標註的「原唱：XXX」／「翻唱：XXX」資訊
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
        );
    }

    let clean_album = album.trim().to_string();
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
    let norm_album = normalize_token(&clean_album);

    TrackQuery {
        clean_title,
        clean_artist,
        clean_album,
        duration_secs: dur,
        is_browser,
        artist_is_channel,
        alt_pairs,
        primary_cache,
        alt_caches,
        norm_album,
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
                    if is_browser_noise_tag(&title[next_i..end]) {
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

    // 剝離尾端 hashtag 區塊（要求 `#` 前為空白、剝離後標題非空、且非曲目編號如 `Song #2`，
    // 避免誤砍 `#thatPOWER`、`C# minor`、`Song #2`）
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

    // 反覆剝離尾端裸露的 MV / clip / Official Audio 等純 ASCII 修飾詞（零分配比對）。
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
    if BROWSER_NOISE_PAREN_TAGS.iter().any(|t| simp_lower == *t) {
        return true;
    }
    // 常見複合雜訊標籤（不含 live/remix/feat 等真實版本資訊）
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

fn extract_quoted_song_title(title: &str) -> Option<(String, Option<String>, bool, String)> {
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
            if (1..=40).contains(&char_len) && !is_browser_noise_tag(inner) {
                let prefix = title[..start].trim();
                let (maybe_artist, was_descriptive) = extract_artist_before_quote(prefix);
                return Some((
                    inner.to_string(),
                    maybe_artist,
                    was_descriptive,
                    prefix.to_string(),
                ));
            }
            search_from = end + close.len_utf8();
        }
    }
    None
}

fn extract_artist_before_quote(prefix: &str) -> (Option<String>, bool) {
    if prefix.is_empty() {
        return (None, false);
    }
    // 支援全形豎線「｜」與漢字豎線「丨」（例如「纯享丨TizzyT《Going Go 2022》」），
    // 不拆頓號「、」以保留合唱歌手名單。
    let mut tail = prefix
        .rsplit(['！', '!', '，', '|', '｜', '丨', '：', ':', ']', '】', '〗', '。'])
        .next()
        .map(str::trim)
        .unwrap_or("");

    // 剝除常見節目修飾前綴（以空白隔開者）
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

/// 判斷書名號前綴是否為 UP 主描述句或版本形容詞（例如「乐哥百万运镜版」「下班路上是时候听听」）。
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
        "时候",
        "听听",
        "路上",
        "单曲循环",
        "这首",
        "一首",
        "运镜",
        "百万",
        "开口跪",
        "燃爆",
        "全场",
        "头皮发麻",
        "泪目",
        "神级",
        "宝藏",
        "推荐",
        "必听",
        "太好听",
        "好听到",
        "循环",
        "翻唱",
        "弹唱",
        "纯享",
        "合集",
        "盘点",
        "剪辑",
        "混剪",
        "卡点",
        "踩点",
        "高燃",
        "治愈",
        "伤感",
        "催泪",
        "怀旧",
        "经典老歌",
        "下班",
        "深夜",
        "晚安",
        "开车",
        "车载",
        "晚会",
        "春晚",
        "歌会",
        "音乐节",
        "演唱会",
        "巡演",
        "综艺",
    ];
    if DESCRIPTIVE_PHRASES.iter().any(|p| simp.contains(p)) {
        return true;
    }
    // 無合唱分隔符且純漢字超過 8 字，多半是完整敘述句而非單一歌手名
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

/// 判斷片段是否像合理歌名（純歌名軟備援護欄），合格時直接回傳已標準化的 token。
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
}

/// 擷取瀏覽器標題中明確的「原唱：XXX」／「翻唱：XXX」／「Cover by XXX」標註並剝離對應片段。
fn extract_cover_and_original_annotations(title: &mut String) -> CoverAnnotations {
    let mut ann = CoverAnnotations::default();
    let has_any_signal = title.contains("原唱")
        || title.contains("原曲")
        || title.contains("翻唱")
        || title.contains("弹唱")
        || title.contains("彈唱")
        || title.contains("清唱")
        || contains_ascii_ignore_case(title, "cover")
        || contains_ascii_ignore_case(title, "orig")
        || contains_ascii_ignore_case(title, "vocal");
    if !has_any_signal {
        return ann;
    }

    // 1. 掃描括號內的原唱／翻唱標註（統一支援 ()、（）、[]、【】、〖〗；僅實際剝除時分配）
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
                    let matched = if let Some(orig) = strip_cjk_or_ascii_prefix(
                        inner,
                        &["原唱：", "原唱:", "原唱 ", "原曲：", "原曲:", "original:", "orig:"],
                    ) {
                        (1..=25).contains(&orig.chars().count()).then(|| {
                            ann.original_artist.get_or_insert_with(|| orig.to_string());
                        }).is_some()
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
                        if matches!(
                            simp_lower.as_str(),
                            "翻唱" | "cover" | "女声翻唱" | "男声翻唱" | "人声翻唱" | "翻唱版"
                                | "弹唱" | "吉他弹唱" | "钢琴弹唱" | "清唱"
                        ) {
                            ann.is_cover = true;
                            true
                        } else if let Some(prefix_cov) = inner.strip_suffix("翻唱").map(str::trim) {
                            let p_simp = to_simplified_chinese(prefix_cov).to_lowercase();
                            let generic = matches!(
                                p_simp.as_str(),
                                "" | "女声" | "男声" | "人声" | "吉他" | "钢琴" | "神级" | "绝美"
                                    | "高能" | "开口跪" | "治愈" | "清唱"
                            );
                            (!generic && (1..=20).contains(&prefix_cov.chars().count())).then(|| {
                                ann.cover_artist.get_or_insert_with(|| prefix_cov.to_string());
                                ann.is_cover = true;
                            }).is_some()
                        } else {
                            false
                        }
                    };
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

    // 2. 無括號尾綴（原唱／翻唱／Cover by／裸露尾綴）
    fn split_right_tag<'a>(title: &'a str, seps: &[&str], ascii_ci: bool) -> Option<(usize, &'a str)> {
        for sep in seps {
            let pos = if ascii_ci { rfind_ascii_ignore_case(title, sep) } else { title.rfind(sep) };
            if let Some(p) = pos {
                let (l, r) = (title[..p].trim(), title[p + sep.len()..].trim());
                if !l.is_empty() && (1..=25).contains(&r.chars().count()) {
                    return Some((l.len(), r));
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
    if ends_with_ascii_ignore_case(title, " cover") || ends_with_ascii_ignore_case(title, "/cover") {
        let l = title[..title.len() - 6].trim();
        if !l.is_empty() {
            ann.is_cover = true;
            let new_len = l.len();
            title.truncate(new_len);
        }
    } else if let Some(l) = title.strip_suffix(" 翻唱").or_else(|| title.strip_suffix("/翻唱")).map(str::trim) {
        if !l.is_empty() {
            ann.is_cover = true;
            let new_len = l.len();
            title.truncate(new_len);
        }
    }

    // 3. 句中翻唱訊號（不改動標題文字，僅記錄確有翻唱標記）
    if !ann.is_cover
        && (title.contains("翻唱")
            || title.contains("弹唱")
            || title.contains("彈唱")
            || title.contains("清唱")
            || contains_ascii_word_ignore_case(title, "cover"))
    {
        ann.is_cover = true;
    }

    ann
}

/// 依中文或 ASCII 前綴（不分大小寫）安全剝離前綴並回傳剩餘切片（零分配）。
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

/// 提取前置方括號標題（例如「【折原露露】周旋」、「〖折原露露〗周旋」、「[折原露露] 周旋」），回傳借用切片 `(bracket_inner, rest)`。
fn extract_leading_bracket_title(title: &str) -> Option<(&str, &str)> {
    let (inner, raw_rest) = strip_leading_square_bracket(title.trim())?;
    let rest = raw_rest
        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '：' | '-' | '|' | '｜' | '/'))
        .trim();
    (!inner.is_empty() && !rest.is_empty() && inner.chars().count() <= 35).then_some((inner, rest))
}

/// 提取後置方括號標題（例如「周旋〖折原露露〗」、「周杰倫 Jay Chou【晴天】」），回傳借用切片 `(bracket_inner, prefix)`。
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
        // 若前綴本身已是 "Artist - Title" 結構，後方的 [Remix]/[feat. ...] 屬版本或合唱括號，交由分隔符處理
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
        "feat",
        "ft.",
        "ft ",
        "with ",
        "remix",
        "remaster",
        "version",
        "ver.",
        "acoustic",
        "instrumental",
        "karaoke",
        "cover",
        "live",
        "edit",
        "demo",
        "extended",
        "sped up",
        "slowed",
        "nightcore",
        "explicit",
        "prod.",
        "ncs release",
        "ost",
    ];
    if COLLAB_OR_VERSION_TAGS.iter().any(|k| simp.contains(k)) {
        return true;
    }
    VERSION_MARKERS
        .iter()
        .any(|m| contains_marker(&simp, m))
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

fn has_collab_separator(s: &str) -> bool {
    if s.contains(['/', '、', '&', '×', '+']) {
        return true;
    }
    if !s.contains(['X', 'x']) {
        return false;
    }
    let chars: Vec<char> = s.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        if (ch == 'X' || ch == 'x') && idx > 0 && idx + 1 < chars.len() {
            let prev = chars[idx - 1];
            let next = chars[idx + 1];
            if (prev.is_whitespace() && next.is_whitespace())
                || (is_cjk_ideograph(prev) && is_cjk_ideograph(next))
                || (ch == 'X' && idx >= 2 && is_cjk_ideograph(next))
                || (ch == 'X' && is_cjk_ideograph(prev) && next.is_ascii_uppercase())
            {
                return true;
            }
        }
    }
    false
}

fn looks_like_event_or_show_segment(s: &str) -> bool {
    looks_like_event_or_show_segment_simp(&to_simplified_chinese(s.trim()).to_lowercase())
}

fn looks_like_event_or_show_segment_simp(simp: &str) -> bool {
    if contains_four_digit_year(simp) {
        return true;
    }
    [
        "晚会",
        "春晚",
        "歌会",
        "音乐节",
        "演唱会",
        "巡演",
        "综艺",
        "卫视",
        "跨年",
        "中秋",
        "盛典",
        "声生不息",
        "好声音",
        "新说唱",
        "全开麦",
        "直拍",
        "纯享",
        "精选",
        "完整版",
    ]
    .iter()
    .any(|k| simp.contains(k))
}

/// 清理豎線分段中尾端裸露的影音／節目修飾詞（例如「租购 官方MV」「租购 完整版」）。
fn strip_segment_trailing_noise(seg: &str) -> String {
    let mut cur = seg.trim();
    let mut simp_lower = to_simplified_chinese(cur).to_lowercase();
    let mut cur_chars = cur.chars().count();
    loop {
        let mut changed = false;
        for suffix in [
            "官方mv",
            "官方完整版",
            "完整版",
            "纯享版",
            "纯享",
            "动态歌词",
            "歌词版",
            "高音质",
            "4k修复",
            "4k珍藏",
            "4k",
            "无损",
            "高清",
            "official mv",
            "mv",
        ] {
            let suffix_chars = suffix.chars().count();
            if simp_lower.ends_with(suffix) && cur_chars > suffix_chars {
                if let Some((byte_idx, _)) = cur.char_indices().nth(cur_chars - suffix_chars) {
                    let prefix = &cur[..byte_idx];
                    if prefix.chars().next_back().is_some_and(char::is_whitespace) {
                        cur = prefix.trim_end();
                        simp_lower = to_simplified_chinese(cur).to_lowercase();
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

/// 嘗試從晚會／節目活動段落（例如「2024湾区升明月晚会 王力宏」）抽出乾淨的歌手名稱。
fn extract_artist_from_event_segment(seg: &str) -> Option<String> {
    let tokens: Vec<&str> = seg.split_whitespace().collect();
    if tokens.len() < 2 {
        return None;
    }
    let kept: Vec<&str> = tokens
        .into_iter()
        .filter(|tok| {
            let tok_simp = to_simplified_chinese(tok).to_lowercase();
            !looks_like_event_or_show_segment_simp(&tok_simp)
                && !is_browser_noise_tag_simp(&tok_simp)
                && !is_likely_media_channel_simp(&tok_simp)
        })
        .collect();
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

/// 針對瀏覽器常見豎線分隔標題拆解（支援全形 `｜`、漢字 `丨` 與半形 `|`）：
/// - `若月亮没来｜宝石GemX王宇宙X杨宗纬｜...`
/// - `我们的歌 ｜2024湾区升明月晚会 王力宏...`
/// - `一生所爱｜李泉X古巨基｜...`
/// - `薛之谦｜租购 ...`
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

    // 濾除前導純標籤段（例如「纯享｜歌手｜歌名」）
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

    // 1) 若已有明確非頻道歌手，直接匹配其中一段，另一段當歌名（保留歌手校驗，不產生純歌名軟備援）
    if !clean_artist.is_empty() && !*artist_is_channel {
        let owned_want_a;
        let want_a = if !smtc_artist_norm.is_empty() {
            smtc_artist_norm
        } else {
            owned_want_a = normalize_token(clean_artist);
            owned_want_a.as_str()
        };
        if artist_norm_matches(&normalize_token(&seg0), want_a) {
            *clean_title = seg1;
            return true;
        }
        if artist_norm_matches(&normalize_token(&seg1), want_a) {
            *clean_title = seg0;
            return true;
        }
    }

    // 2) 第 2 段為晚會／節目描述（如「我们的歌 ｜2024湾区升明月晚会 王力宏」）
    if looks_like_event_or_show_segment(&seg1) && !looks_like_event_or_show_segment(&seg0) {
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

    // 3) 第 1 段為晚會／節目描述（如「2024跨年晚会｜若月亮没来｜王宇宙」）
    if looks_like_event_or_show_segment(&seg0) && !looks_like_event_or_show_segment(&seg1) {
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

    // 4) 單側含合作歌手分隔（如「若月亮没来｜宝石GemX王宇宙X杨宗纬」或「李泉X古巨基｜一生所爱」）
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

    // 5) 一般雙段「歌名｜歌手」或「歌手｜歌名」：主次雙向覆蓋，僅確有翻唱標記時才加純歌名軟備援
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

fn split_title_with_separators(
    clean_title: &mut String,
    clean_artist: &mut String,
    artist_is_channel: &mut bool,
    alt_pairs: &mut Vec<(String, String)>,
    is_browser: bool,
    smtc_artist_norm: &str,
    allow_cover_soft_fallback: bool,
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

    // 已有可信非頻道歌手時保留歌手校驗，不產生純歌名軟備援
    if !clean_artist.is_empty() && !*artist_is_channel {
        let owned_want_a;
        let want_a = if !smtc_artist_norm.is_empty() {
            smtc_artist_norm
        } else {
            owned_want_a = normalize_token(clean_artist);
            owned_want_a.as_str()
        };
        if artist_norm_matches(&normalize_token(&l), want_a) {
            *clean_title = r;
        } else if artist_norm_matches(&normalize_token(&r), want_a) {
            *clean_title = l;
        }
        return;
    }

    let (title_part, artist_part) = if is_browser && !is_underscore { (&r, &l) } else { (&l, &r) };
    let alt_a = clean_artist_or_keep(title_part);
    *clean_title = title_part.clone();
    *clean_artist = clean_artist_or_keep(artist_part);
    *artist_is_channel = false;
    push_alt_pair(alt_pairs, artist_part, &alt_a, clean_title, clean_artist);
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
    let trimmed = artist.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_lowercase();
    if PLACEHOLDER_ARTISTS
        .iter()
        .any(|p| lower == *p || (lower.len() <= 16 && lower.contains(*p)))
    {
        return String::new();
    }
    trimmed.to_string()
}

/// Scores a candidate track against SMTC query metadata (Title + Artist + Duration + Album + Version Purity).
/// Returns `None` if the candidate is clearly a different song or wrong artist.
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
        // 若主查詢有指定歌手、備援為純歌名（空歌手），視為軟備援：
        // 僅允許精準歌名命中（title_score >= 30）並給予較低歌手分，讓真歌手永遠優先於純歌名備援。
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
    artist_tokens: &'a HashSet<String>,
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
    // 要求較短歌名至少覆蓋較長歌名的 45%，防止短歌名（如「爱」「love」）誤配長篇無關歌名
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

    // 1. Title score (up to +35)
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

    // 2. Artist score (up to +28; 頻道名或純歌名軟備援於歌名精準命中時不直接一刀切淘汰)
    let want_artists = &pair.artist_tokens;
    let cand_artists = cand.artist_tokens;
    let artist_score = if is_soft_fallback {
        4
    } else if want_artists.is_empty() || cand_artists.is_empty() {
        10
    } else if !want_artists.is_disjoint(cand_artists) {
        28
    } else if has_partial_artist_overlap(want_artists, cand_artists) {
        20
    } else if query.is_browser && query.artist_is_channel && title_score >= 30 {
        4
    } else {
        return None;
    };

    // 3. Duration score (most precise signal when SMTC provides duration! up to +30)
    let duration_score = match (query.duration_secs > 1.0, cand.duration_secs) {
        (true, Some(cd)) if cd > 1.0 => {
            let diff = (cd - query.duration_secs).abs();
            if is_soft_fallback && diff > 35.0 {
                // 純歌名軟備援（無歌手確認）遇上顯著時長落差時直接淘汰，防止雜談／切片誤配
                return None;
            }
            if query.is_browser {
                if diff <= 2.0 {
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
                // Reject obvious wrong-version / short preview / DJ remix (>20s duration mismatch)
                return None;
            }
        }
        _ => 0,
    };

    // 4. Album score (up to +14)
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

    // 5. Version purity (blocks Live / Cover / Remix / Instrumental / 原唱 when not requested)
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

/// Source priority bonus used in Auto mode: QQ Music is highest priority by default,
/// while a clearly higher-scoring match from NetEase or LRCLIB still wins cleanly.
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

/// 切分合作歌手中的 `X` / `x` 連接符（如「宝石GemX王宇宙X杨宗纬」「李泉X古巨基」「A x B」），
/// 同時絕不誤切一般英文藝名（如 `EXO`、`Alex`、`Max`）。
fn split_collab_x_segments(part: &str) -> Vec<&str> {
    let indices: Vec<(usize, char)> = part.char_indices().collect();
    let mut result = Vec::new();
    let mut start = 0usize;
    for i in 0..indices.len() {
        let (byte_idx, ch) = indices[i];
        if (ch == 'X' || ch == 'x') && i > 0 && i + 1 < indices.len() {
            let prev = indices[i - 1].1;
            let next = indices[i + 1].1;
            let is_collab_x = (prev.is_whitespace() && next.is_whitespace())
                || (is_cjk_ideograph(prev) && is_cjk_ideograph(next))
                || (ch == 'X' && i >= 2 && is_cjk_ideograph(next))
                || (ch == 'X' && is_cjk_ideograph(prev) && next.is_ascii_uppercase());
            if is_collab_x {
                let seg = part[start..byte_idx].trim();
                if !seg.is_empty() {
                    result.push(seg);
                }
                start = byte_idx + ch.len_utf8();
            }
        }
    }
    let tail = part[start..].trim();
    if !tail.is_empty() {
        result.push(tail);
    }
    result
}

fn split_simplified_artists(simp: &str) -> HashSet<String> {
    let mut set = HashSet::new();
    for raw_part in simp.split(['/', '、', ',', '，', '&', '×', ';', '；', '|', '｜', '+']) {
        for part in split_collab_x_segments(raw_part) {
            let n = normalize_simplified_token(part);
            if !n.is_empty() {
                set.insert(n);
            }
            if has_mixed_cjk_and_latin(part) {
                let cjk: String = part.chars().filter(|&c| is_cjk_ideograph(c)).collect();
                if cjk.chars().count() >= 2 {
                    set.insert(cjk);
                }
                let latin = extract_latin_only_token(part);
                if latin.len() >= 2 {
                    set.insert(latin);
                }
            }
        }
    }
    set
}

fn has_partial_artist_overlap(a: &HashSet<String>, b: &HashSet<String>) -> bool {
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

fn strip_collaboration_tags(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let close = match c {
            '(' => Some(')'),
            '（' => Some('）'),
            '[' => Some(']'),
            '【' => Some('】'),
            '〖' => Some('〗'),
            _ => None,
        };
        if let Some(close_ch) = close {
            if let Some(rel) = chars[i + 1..].iter().position(|&x| x == close_ch) {
                let end = i + 1 + rel;
                let inner: String = chars[i + 1..end].iter().collect::<String>().to_lowercase();
                if inner.contains("feat") || inner.contains("ft.") || inner.contains("with ") {
                    i = end + 1;
                    continue;
                }
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

fn has_extra_version_marker_prepared(want_lower: &str, cand_lower: &str) -> bool {
    for marker in VERSION_MARKERS {
        if contains_marker(cand_lower, marker) && !contains_marker(want_lower, marker) {
            return true;
        }
    }
    false
}

#[allow(dead_code)]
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
        // Browsers watching livestreams / shorts / long videos -> MUST reject
        assert!(!is_eligible_for_lyrics("chrome.exe", "黑听民的快乐老家 - 綾音Aya - 哔哩哔哩直播，二次元弹幕直播平台", ""));
        assert!(!is_eligible_for_lyrics("chrome.exe", "[貓宮香草] 12/4 大撒幣 ，!DC !魔儲", "香草貓咪 (vanilla_shironeko)"));
        assert!(!is_eligible_for_lyrics("chrome.exe", "老皮 - Twitch", ""));
        assert!(!is_eligible_for_lyrics("chrome.exe", "【老皮】歐齁", "老皮 (mobilmobil)"));
        assert!(!is_eligible_for_lyrics("chrome.exe", "科普大揭秘 #物理 #知識 #萬萬沒想到", "kai fieldmark"));
        assert!(!is_eligible_for_lyrics_with_duration("chrome.exe", "短片試聽", "歌手", 20.0));
        assert!(!is_eligible_for_lyrics_with_duration("chrome.exe", "兩小時歌單合集", "頻道", 3600.0));

        // Local video players & non-browser apps -> MUST reject
        assert!(!is_eligible_for_lyrics("bilibili.exe", "晴天", "周杰伦"));
        assert!(!is_eligible_for_lyrics("PotPlayerMini64.exe", "Movie.mkv", ""));
        assert!(!is_eligible_for_lyrics("vlc.exe", "Video", ""));
        assert!(!is_eligible_for_lyrics("com.riotgames.RiotGames.RiotClient", "Riot Client", ""));

        // Browsers playing normal songs (YouTube / YouTube Music / Bilibili) -> allowed
        assert!(is_eligible_for_lyrics_with_duration("chrome.exe", "晴天", "周杰倫", 269.0));
        assert!(is_eligible_for_lyrics("msedge.exe", "十年", "陳奕迅"));
        assert!(is_eligible_for_lyrics("firefox.exe", "稻香", "周杰倫"));

        // Dedicated music players -> allowed
        assert!(is_eligible_for_lyrics("cloudmusic.exe", "十年", "陈奕迅"));
        assert!(is_eligible_for_lyrics("QQMusic.exe", "晴天", "周杰伦"));
        assert!(is_eligible_for_lyrics("KuGou.exe", "稻香", "周杰伦"));
        assert!(is_eligible_for_lyrics("Spotify.exe", "Blinding Lights", "The Weeknd"));
        assert!(is_eligible_for_lyrics("SodaMusic.exe", "晴天", "周杰伦"));
        assert!(is_eligible_for_lyrics("AppleInc.AppleMusicWin_nzyj5cx40ttqa!App", "晴天", "周杰伦"));
        // Third-party music players not listed in allowlist -> MUST be allowed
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
        // 1. B站書名號＋頻道名＋#tag clip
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

        // 2. YouTube 雙語歌手＋方括號歌名＋Official MV＋唱片公司頻道名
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

        // 3. B站底線分隔 "歌名_歌手_哔哩哔哩_bilibili"
        let q_und = build_track_query_for_app(
            "chrome.exe",
            "烂泥_草东没有派对_哔哩哔哩_bilibili",
            "",
            "",
            162.0,
        );
        assert_eq!(q_und.clean_title, "烂泥");
        assert_eq!(q_und.clean_artist, "草东没有派对");

        // 4. YouTube "Artist - Title" 且 artist 欄位已相符
        let q_live = build_track_query_for_app(
            "chrome.exe",
            "Teddy Swims - Lose Control (Live at The Ryman)",
            "Teddy Swims",
            "",
            210.0,
        );
        assert_eq!(q_live.clean_title, "Lose Control (Live at The Ryman)");
        assert_eq!(q_live.clean_artist, "Teddy Swims");

        // 5. 無 artist 時正反序 "歌名 - 歌手" 透過 alt_pair 也能命中
        let q_rev = build_track_query_for_app("chrome.exe", "爛泥 - 草東沒有派對", "", "", 162.0);
        let cand_caodong = CandidateMeta {
            title: "烂泥".into(),
            artist: "草东没有派对".into(),
            album: "丑奴儿".into(),
            duration_secs: Some(162.0),
        };
        assert!(score_candidate(&q_rev, &cand_caodong).unwrap_or(0) >= 85);

        // 6. 頻道名保留：歌名精準且時長合理時可通過；非精準模糊片語不應通過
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
        // 正常歌手帶英文名／Official 括號不應被誤殺
        assert!(is_eligible_for_lyrics("chrome.exe", "晴天", "周杰倫 (Jay)"));
        assert!(is_eligible_for_lyrics("chrome.exe", "十年", "陳奕迅 (Eason)"));
        assert!(is_eligible_for_lyrics("chrome.exe", "アイドル", "YOASOBI (Official)"));
        assert!(is_eligible_for_lyrics("chrome.exe", "周杰倫 魔天倫演唱會實況", "周杰倫"));
        assert!(is_eligible_for_lyrics("chrome.exe", "交響音樂會實況", "國家交響樂團"));

        // 無括號直播（duration == 0 搭配 🔴 / 24/7 / LIVE）與遊戲實況必須攔截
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

        // 土耳其大寫 İ (U+0130) 經 to_lowercase() 會變長，驗證剝離尾綴不 panic
        let q_unicode = build_track_query_for_app("chrome.exe", "İstanbul MV", "Artist", "", 200.0);
        assert_eq!(q_unicode.clean_title, "İstanbul");

        // 全標點左段不可誤判匹配歌手而顛倒覆蓋標題
        let q_bang = build_track_query_for_app("chrome.exe", "!!! - Artist", "Artist", "", 200.0);
        assert_eq!(q_bang.clean_title, "!!!");

        // [Remix] / [feat. ...] 與動態年份括號不可誤當主歌名提取
        let q_remix = build_track_query_for_app("chrome.exe", "Alan Walker - Faded [Remix]", "", "", 212.0);
        assert_eq!(q_remix.clean_title, "Faded [Remix]");
        assert_eq!(q_remix.clean_artist, "Alan Walker");
        assert!(looks_like_stream_date_or_tag("2028 錄播"));
        assert!(looks_like_version_or_collab_bracket("feat. Drake"));

        // 單字歌名不可透過 contains 誤配超長無關歌名
        let q_short = build_track_query("爱", "小虎队", "", 220.0);
        let unrelated = CandidateMeta {
            title: "我最亲爱的宝贝之夜".into(),
            artist: "小虎队".into(),
            album: "".into(),
            duration_secs: Some(220.0),
        };
        assert!(score_candidate(&q_short, &unrelated).is_none());

        // CJK Extension B 字元識別
        assert!(is_cjk_ideograph('\u{20000}'));
    }

    #[test]
    fn handles_real_world_iqiyi_up_prefix_and_fullwidth_pipe_titles() {
        // 1. iQIYI 潮综艺 + 纯享：合唱歌手《歌名》
        let q_iqiyi1 = build_track_query_for_app(
            "chrome.exe",
            "纯享：黄旭/杨和苏KeyNG《冠军相》| 2025新说唱",
            "iQIYI 潮综艺 - Get the iQIYI APP",
            "",
            210.0,
        );
        assert_eq!(q_iqiyi1.clean_title, "冠军相");
        assert_eq!(q_iqiyi1.clean_artist, "黄旭/杨和苏KeyNG");
        let cand_iqiyi1 = CandidateMeta {
            title: "冠军相".into(),
            artist: "黄旭 / 杨和苏KeyNG".into(),
            album: "".into(),
            duration_secs: Some(210.0),
        };
        assert!(score_candidate(&q_iqiyi1, &cand_iqiyi1).unwrap_or(0) >= 85);

        // 2. 纯享丨TizzyT《Going Go 2022》
        let q_iqiyi2 = build_track_query_for_app(
            "chrome.exe",
            "纯享丨TizzyT《Going Go 2022》",
            "iQIYI 潮综艺 - Get the iQIYI APP",
            "",
            195.0,
        );
        assert_eq!(q_iqiyi2.clean_title, "Going Go 2022");
        assert_eq!(q_iqiyi2.clean_artist, "TizzyT");

        // 3. UP 主描述前綴不鎖死原唱
        let q_up1 = build_track_query_for_app("chrome.exe", "乐哥百万运镜版《周旋》", "乐哥", "", 220.0);
        assert_eq!(q_up1.clean_title, "周旋");
        assert!(q_up1.clean_artist.is_empty());

        let q_up2 = build_track_query_for_app(
            "chrome.exe",
            "下班路上是时候听听《没那么简单》",
            "治愈歌单精选",
            "",
            308.0,
        );
        assert_eq!(q_up2.clean_title, "没那么简单");
        let cand_simple = CandidateMeta {
            title: "没那么简单".into(),
            artist: "黄小琥".into(),
            album: "".into(),
            duration_secs: Some(308.0),
        };
        assert!(score_candidate(&q_up2, &cand_simple).unwrap_or(0) >= 65);

        // 4. 思诺《画心》：保留純歌名軟備援，不因 UP 主名稱淘汰張靚穎原唱
        let q_up3 = build_track_query_for_app("chrome.exe", "思诺《画心》绝美翻唱片段", "思诺", "", 240.0);
        assert_eq!(q_up3.clean_title, "画心");
        assert_eq!(q_up3.alt_pairs, vec![("画心".into(), String::new())]);
        let cand_huaxin = CandidateMeta {
            title: "画心".into(),
            artist: "张靓颖".into(),
            album: "".into(),
            duration_secs: Some(242.0),
        };
        assert!(score_candidate(&q_up3, &cand_huaxin).unwrap_or(0) >= 60);

        // 5. 全形豎線：若月亮没来｜宝石GemX王宇宙X杨宗纬｜...
        let q_pipe1 = build_track_query_for_app(
            "chrome.exe",
            "若月亮没来｜宝石GemX王宇宙X杨宗纬｜2024中秋晚会",
            "CCTV音乐频道",
            "",
            235.0,
        );
        assert_eq!(q_pipe1.clean_title, "若月亮没来");
        let cand_moon = CandidateMeta {
            title: "若月亮没来".into(),
            artist: "王宇宙Leto / 乔浚丞".into(),
            album: "".into(),
            duration_secs: Some(235.0),
        };
        assert!(score_candidate(&q_pipe1, &cand_moon).unwrap_or(0) >= 80);

        // 6. 全形豎線：我们的歌 ｜2024湾区升明月晚会 王力宏
        let q_pipe2 = build_track_query_for_app(
            "chrome.exe",
            "我们的歌 ｜2024湾区升明月晚会 王力宏",
            "CCTV",
            "",
            245.0,
        );
        assert_eq!(q_pipe2.clean_title, "我们的歌");
        assert_eq!(q_pipe2.clean_artist, "王力宏");
        let cand_leehom = CandidateMeta {
            title: "我们的歌".into(),
            artist: "王力宏".into(),
            album: "".into(),
            duration_secs: Some(245.0),
        };
        assert!(score_candidate(&q_pipe2, &cand_leehom).unwrap_or(0) >= 85);

        // 7. 全形豎線：一生所爱｜李泉X古巨基｜...
        let q_pipe3 = build_track_query_for_app(
            "chrome.exe",
            "一生所爱｜李泉X古巨基｜声生不息",
            "芒果TV音乐频道",
            "",
            270.0,
        );
        assert_eq!(q_pipe3.clean_title, "一生所爱");
        let cand_love = CandidateMeta {
            title: "一生所爱".into(),
            artist: "古巨基 / 李泉".into(),
            album: "".into(),
            duration_secs: Some(270.0),
        };
        assert!(score_candidate(&q_pipe3, &cand_love).unwrap_or(0) >= 85);

        // 8. 全形豎線反序：薛之谦｜租购 官方MV
        let q_pipe4 = build_track_query_for_app(
            "chrome.exe",
            "薛之谦｜租购 官方MV",
            "海蝶音乐",
            "",
            258.0,
        );
        let cand_joker = CandidateMeta {
            title: "租购".into(),
            artist: "薛之谦".into(),
            album: "".into(),
            duration_secs: Some(258.0),
        };
        assert!(score_candidate(&q_pipe4, &cand_joker).unwrap_or(0) >= 85);
    }

    fn cand(title: &str, artist: &str, dur: f64) -> CandidateMeta {
        CandidateMeta { title: title.into(), artist: artist.into(), album: "".into(), duration_secs: Some(dur) }
    }

    #[test]
    fn handles_bilibili_and_youtube_cover_titles_and_rejects_non_songs() {
        let orig = cand("周旋", "某原唱", 220.0);
        let cover = cand("周旋", "折原露露", 220.0);

        // 1. 後置／前置括號（統一支援 【】 與 〖〗）：軟備援命中原唱且翻唱音軌高分優先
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

        // 2. 翻唱前導／尾綴／人名翻唱括號／Cover by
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

        // 3. 明確原唱標註
        for (title, artist) in [("周旋（原唱：某原唱）", "折原露露"), ("周旋 / 原唱：某原唱", "")] {
            let q = build_track_query_for_app("chrome.exe", title, artist, "", 220.0);
            assert_eq!((q.clean_title.as_str(), q.clean_artist.as_str()), ("周旋", "某原唱"), "{title}");
            assert!(score_candidate(&q, &orig).unwrap_or(0) >= 85, "{title}");
        }

        // 4. 防誤抓反例：雜談／搞笑切片（【】、〖〗）／時長嚴重不符／單字歌名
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

        // 1. 已知 SMTC 歌手／無翻唱標記的分隔符、豎線、括號、書名號均須保留歌手校驗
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

        // 2. 明確原唱標註與後置 〖〗 且 SMTC 歌手明確相符時均保留歌手校驗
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
}
