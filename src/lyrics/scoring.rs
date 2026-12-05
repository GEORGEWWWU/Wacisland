use std::collections::HashSet;

use crate::config::LyricSource;

#[derive(Debug, Clone)]
pub struct TrackQuery {
    pub clean_title: String,
    pub clean_artist: String,
    pub clean_album: String,
    pub duration_secs: f64,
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
    "_哔哩哔哩_bilibili",
    "- 哔哩哔哩",
    "- YouTube",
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
];

/// Dedicated music player AUMID / executable fragments allowed to fetch & display lyrics.
/// Browsers (Edge/Chrome/Firefox/etc.) and video players (Bilibili/PotPlayer/VLC/mpv/etc.)
/// are strictly excluded so watching videos never triggers false lyric matches.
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

/// Returns true ONLY for recognized dedicated music players with a valid track title.
/// All browsers and video apps are rejected so watching videos never shows lyrics.
pub fn is_eligible_for_lyrics(app_id: &str, title: &str, _artist: &str) -> bool {
    let t = title.trim();
    if t.is_empty() || t == "正在播放" {
        return false;
    }
    let app_lower = app_id.to_ascii_lowercase();
    if app_lower.is_empty() {
        return false;
    }
    MUSIC_PLAYER_ALLOWLIST.iter().any(|k| app_lower.contains(k))
}

/// Cleans raw SMTC metadata into a normalized search query (Title + Artist + Album + Duration).
pub fn build_track_query(title: &str, artist: &str, album: &str, duration_secs: f64) -> TrackQuery {
    let mut clean_title = title.trim().to_string();
    for prefix in ["正在播放: ", "正在播放：", "Now Playing: ", "Playing: "] {
        if let Some(stripped) = clean_title.strip_prefix(prefix) {
            clean_title = stripped.trim().to_string();
            break;
        }
    }
    for suffix in BROWSER_VIDEO_SUFFIXES {
        if let Some(stripped) = clean_title.strip_suffix(suffix) {
            clean_title = stripped.trim().to_string();
            break;
        }
    }

    let mut clean_artist = clean_artist(artist);
    // If SMTC puts "Title - Artist" in title and leaves artist blank, split carefully.
    if clean_artist.is_empty() {
        if let Some((left, right)) = clean_title.split_once(" - ") {
            let l = left.trim();
            let r = right.trim();
            if !l.is_empty() && !r.is_empty() {
                let next_title = l.to_string();
                clean_artist = super::scoring::clean_artist(r);
                clean_title = next_title;
            }
        }
    }

    let clean_album = album.trim().to_string();
    let dur = if duration_secs.is_finite() && duration_secs > 1.0 {
        duration_secs
    } else {
        0.0
    };

    TrackQuery {
        clean_title,
        clean_artist,
        clean_album,
        duration_secs: dur,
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
    let want_title = normalize_token(&query.clean_title);
    let cand_title = normalize_token(&cand.title);
    if want_title.is_empty() || cand_title.is_empty() {
        return None;
    }

    // 1. Title score (up to +35)
    let want_stripped = normalize_token(&strip_parenthetical(&query.clean_title));
    let cand_stripped = normalize_token(&strip_parenthetical(&cand.title));

    let title_score = if cand_title == want_title {
        35
    } else if !want_stripped.is_empty() && cand_stripped == want_stripped {
        30
    } else if cand_title.contains(&want_title) || want_title.contains(&cand_title) {
        24
    } else if !is_chinese_title(&query.clean_title) && is_loose_title_match(&cand_title, &want_title) {
        16
    } else {
        return None;
    };

    // 2. Artist score (up to +28, rejects totally mismatched non-empty artists)
    let want_artists = split_artists(&query.clean_artist);
    let cand_artists = split_artists(&cand.artist);
    let artist_score = if want_artists.is_empty() || cand_artists.is_empty() {
        10
    } else if !want_artists.is_disjoint(&cand_artists) {
        28
    } else if has_partial_artist_overlap(&want_artists, &cand_artists) {
        20
    } else {
        return None;
    };

    // 3. Duration score (most precise signal when SMTC provides duration! up to +30)
    let duration_score = match (query.duration_secs > 1.0, cand.duration_secs) {
        (true, Some(cd)) if cd > 1.0 => {
            let diff = (cd - query.duration_secs).abs();
            if diff <= 1.0 {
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
    let want_album = normalize_token(&query.clean_album);
    let cand_album = normalize_token(&cand.album);
    let album_score = if !want_album.is_empty() && !cand_album.is_empty() {
        if cand_album == want_album {
            14
        } else if cand_album.contains(&want_album) || want_album.contains(&cand_album) {
            8
        } else {
            -4
        }
    } else {
        0
    };

    // 5. Version purity (blocks Live / Cover / Remix / Instrumental / 原唱 when not requested)
    let version_penalty = if has_extra_version_marker(&query.clean_title, &cand.title) {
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

pub fn normalize_token(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

fn split_artists(s: &str) -> HashSet<String> {
    let mut set = HashSet::new();
    for part in s.split(['/', '、', ',', '，', '&', '×', ';', '；', '|', '+']) {
        let n = normalize_token(part);
        if !n.is_empty() {
            set.insert(n);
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
            '(' | '（' | '[' | '【' => depth += 1,
            ')' | '）' | ']' | '】' => depth = depth.saturating_sub(1),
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

pub fn has_extra_version_marker(want_title: &str, cand_title: &str) -> bool {
    let cand = strip_collaboration_tags(cand_title).to_lowercase();
    let want = strip_collaboration_tags(want_title).to_lowercase();

    if cand.contains('版') && !want.contains('版') {
        return true;
    }
    for marker in VERSION_MARKERS {
        if contains_marker(&cand, marker) && !contains_marker(&want, marker) {
            return true;
        }
    }
    false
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
        if ('\u{4E00}'..='\u{9FFF}').contains(&c) {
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
    fn rejects_browsers_and_video_players_for_lyrics() {
        // Browsers watching videos (even when UP/Channel is populated as artist!) -> MUST reject
        assert!(!is_eligible_for_lyrics("msedge.exe", "晴天", "某UP主"));
        assert!(!is_eligible_for_lyrics("chrome.exe", "十年", "YouTube Channel"));
        assert!(!is_eligible_for_lyrics("firefox.exe", "稻香", "B站UP"));
        assert!(!is_eligible_for_lyrics("bilibili.exe", "晴天", "周杰伦"));
        assert!(!is_eligible_for_lyrics("PotPlayerMini64.exe", "Movie.mkv", ""));
        assert!(!is_eligible_for_lyrics("vlc.exe", "Video", ""));

        // Dedicated music players -> allowed
        assert!(is_eligible_for_lyrics("cloudmusic.exe", "十年", "陈奕迅"));
        assert!(is_eligible_for_lyrics("QQMusic.exe", "晴天", "周杰伦"));
        assert!(is_eligible_for_lyrics("KuGou.exe", "稻香", "周杰伦"));
        assert!(is_eligible_for_lyrics("Spotify.exe", "Blinding Lights", "The Weeknd"));
        assert!(is_eligible_for_lyrics("SodaMusic.exe", "晴天", "周杰伦"));
        assert!(is_eligible_for_lyrics("AppleInc.AppleMusicWin_nzyj5cx40ttqa!App", "晴天", "周杰伦"));
    }
}
