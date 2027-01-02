pub mod align;
pub mod browser_bridge;
pub mod browser_uia;
pub mod http;
pub mod lrc;
pub mod qrc;
pub mod scoring;
pub mod sources;

use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering},
    mpsc::{self, Receiver, RecvTimeoutError, Sender},
    Arc, Mutex, OnceLock,
};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadInformation, ThreadMemoryPriority, MEMORY_PRIORITY_BELOW_NORMAL,
    MEMORY_PRIORITY_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::config::{AppConfig, LyricSource, LyricSourceMode};
use crate::logger;
use crate::lyrics::align::{
    adjust_position_for_skips, align_lyrics_with_cc_ransac, detect_lyric_script,
    fetch_sponsorblock_music_offtopic, fetch_youtube_cc_cues, make_track_offset_key,
    make_video_offset_key, AlignResult, OffsetMemoryStore, OffsetSource, SkipSegment, VadAligner,
};
use crate::lyrics::browser_bridge::{
    ensure_bridge_token, normalize_bridge_match_title, split_normalized_title_segs,
    BridgeTimelineSample, BrowserBridgeServer, BrowserBridgeSnapshot, BRIDGE_CONNECTED_TTL,
};
use crate::lyrics::browser_uia::probe_active_browser_url;
use crate::lyrics::lrc::{has_word_by_word_data, is_credit_line, LyricLine};
use crate::lyrics::scoring::{
    auto_source_priority_bonus, build_track_query_with_media, cross_source_consensus_bonuses,
    is_browser_app, is_eligible_for_lyrics_with_media, is_non_song_duration, source_tiebreak_rank,
    BrowserTrackIntent, TrackQuery,
};
use crate::lyrics::sources::{fetch_from_source, SourceMatch};
use crate::smtc::MediaSnapshot;

pub const WM_APP_LYRICS_UPDATED: u32 = 0x8000 + 103;

const AUTO_FAST_WINDOW: Duration = Duration::from_millis(900);
const AUTO_PRIMARY_TIMEOUT: Duration = Duration::from_millis(2400);
const AUTO_FALLBACK_FAST_WINDOW: Duration = Duration::from_millis(450);
const HARD_TIMEOUT: Duration = Duration::from_millis(4500);
const SKIP_DEBOUNCE: Duration = Duration::from_millis(60);
const CACHE_CAPACITY: usize = 8;
const NEGATIVE_CACHE_CAPACITY: usize = 16;
const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(45);
const MAX_INFLIGHT_SOURCE_THREADS: usize = 6;
static INFLIGHT_SOURCE_THREADS: AtomicUsize = AtomicUsize::new(0);
const MAX_INFLIGHT_TIER1_THREADS: usize = 4;
static INFLIGHT_TIER1_THREADS: AtomicUsize = AtomicUsize::new(0);

pub const COUNTDOWN_WINDOW_SECS: f64 = 3.2;
const INTRO_MIN_LEAD_SECS: f64 = 3.5;
const INTERLUDE_MIN_GAP_SECS: f64 = 10.5;

const WBW_CIRCUIT_BREAKER_THRESHOLD: u32 = 5;
const WBW_PREFERRED_MIN_SCORE: i32 = 68;
const WBW_PREFERRED_MAX_SCORE_GAP: i32 = 45;
const BROWSER_AD_SHIELD_WINDOW: Duration = Duration::from_secs(20);
const BRIDGE_TIMELINE_MAX_AGE: Duration = Duration::from_secs(6);
const BRIDGE_TAB_AUDIO_MAX_AGE: Duration = Duration::from_secs(3);
const VAD_POLL_INTERVAL: Duration = Duration::from_millis(850);
const VAD_DURATION_DIFF_THRESHOLD_SECS: f64 = 3.0;
const AUTO_OFFSET_SLEW_RATE_PER_SEC: f64 = 2.5;

static GLOBAL_BRIDGE: OnceLock<Mutex<BrowserBridgeServer>> = OnceLock::new();
static GLOBAL_BRIDGE_ACTIVE: AtomicBool = AtomicBool::new(false);
static FALLBACK_BRIDGE_TOKEN: OnceLock<String> = OnceLock::new();
static GLOBAL_OFFSET_STORE: OnceLock<Mutex<OffsetMemoryStore>> = OnceLock::new();
static OFFSET_SAVE_DIRTY: AtomicBool = AtomicBool::new(false);
static OFFSET_SAVE_RUNNING: AtomicBool = AtomicBool::new(false);

/// 按当前配置同步本地 Browser Bridge 启停（未启用且从未启动时保持零开销）
pub fn sync_browser_bridge_config(enabled: bool, port: u16, token: &str) {
    GLOBAL_BRIDGE_ACTIVE.store(enabled, Ordering::Release);
    if !enabled && GLOBAL_BRIDGE.get().is_none() {
        return;
    }
    if let Ok(mut guard) = GLOBAL_BRIDGE.get_or_init(|| Mutex::new(BrowserBridgeServer::new())).lock() {
        let tok = if enabled {
            let trimmed = token.trim();
            if trimmed.is_empty() { FALLBACK_BRIDGE_TOKEN.get_or_init(|| ensure_bridge_token("")).as_str() } else { trimmed }
        } else {
            ""
        };
        guard.set_enabled(enabled, port, tok);
    }
}

/// 查询本地 Browser Bridge 最近 8 秒内是否收到扩展心跳
pub fn is_browser_bridge_connected() -> bool {
    if !GLOBAL_BRIDGE_ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    GLOBAL_BRIDGE.get().and_then(|s| s.lock().ok().map(|g| g.is_connected())).unwrap_or(false)
}

fn filter_title_segs_without_artist(raw_title: &str, artist: &str) -> Vec<String> {
    let norm_artist = normalize_bridge_match_title(artist);
    let mut segs = split_normalized_title_segs(raw_title);
    if !norm_artist.is_empty() {
        segs.retain(|s| s != &norm_artist);
    }
    segs
}

fn latest_matching_bridge_snapshot(
    max_age: Duration,
    raw_title: &str,
    clean_title: &str,
    artist: &str,
    duration_secs: f64,
) -> Option<BrowserBridgeSnapshot> {
    if !GLOBAL_BRIDGE_ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    let srv = GLOBAL_BRIDGE.get()?;
    let raw_norm = normalize_bridge_match_title(raw_title);
    let raw_segs = filter_title_segs_without_artist(raw_title, artist);
    let clean_norm = normalize_bridge_match_title(clean_title);
    let clean_segs = if !clean_norm.is_empty() && clean_norm != raw_norm {
        filter_title_segs_without_artist(clean_title, artist)
    } else {
        Vec::new()
    };
    srv.lock().ok().and_then(|g| {
        g.latest_matching_snapshot(max_age, |snap| {
            let s1 = bridge_snapshot_matches_track_score(snap, raw_title, &raw_norm, &raw_segs, duration_secs, false);
            let s2 = if !clean_norm.is_empty() && clean_norm != raw_norm {
                bridge_snapshot_matches_track_score(snap, clean_title, &clean_norm, &clean_segs, duration_secs, false)
            } else {
                0
            };
            s1.max(s2)
        })
    })
}

fn latest_matching_bridge_timeline(
    max_age: Duration,
    raw_title: &str,
    norm_title: &str,
    norm_title_segs: &[String],
    duration_secs: f64,
) -> Option<BridgeTimelineSample> {
    if !GLOBAL_BRIDGE_ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    GLOBAL_BRIDGE.get().and_then(|s| {
        s.lock().ok().and_then(|g| {
            g.latest_matching_timeline(max_age, |snap| {
                bridge_snapshot_matches_track_score(snap, raw_title, norm_title, norm_title_segs, duration_secs, false)
            })
        })
    })
}

fn latest_matching_bridge_ad_state(max_age: Duration, raw_title: &str, artist: &str, duration_secs: f64) -> bool {
    if !GLOBAL_BRIDGE_ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    let Some(srv) = GLOBAL_BRIDGE.get() else {
        return false;
    };
    let norm = normalize_bridge_match_title(raw_title);
    let segs = filter_title_segs_without_artist(raw_title, artist);
    srv.lock().ok().is_some_and(|g| {
        g.latest_matching_ad_state(max_age, |snap| {
            bridge_snapshot_matches_track_score(snap, raw_title, &norm, &segs, duration_secs, true) > 0
        })
    })
}

fn has_fresh_bridge_tab_vocal_frames(tab_id: Option<u64>) -> bool {
    GLOBAL_BRIDGE
        .get()
        .is_some_and(|s| s.lock().ok().is_some_and(|g| g.has_fresh_tab_vocal_frames(BRIDGE_TAB_AUDIO_MAX_AGE, tab_id)))
}

fn snapshot_bridge_tab_vocal_frames(tab_id: Option<u64>) -> Option<Vec<crate::audio::VocalFrame>> {
    GLOBAL_BRIDGE
        .get()
        .and_then(|s| s.lock().ok().and_then(|g| g.snapshot_tab_vocal_frames(BRIDGE_TAB_AUDIO_MAX_AGE, tab_id)))
}

fn clear_bridge_tab_vocal_frames() {
    if let Some(s) = GLOBAL_BRIDGE.get() {
        if let Ok(g) = s.lock() {
            g.clear_tab_vocal_frames();
        }
    }
}

fn offset_store() -> &'static Mutex<OffsetMemoryStore> {
    GLOBAL_OFFSET_STORE.get_or_init(|| Mutex::new(OffsetMemoryStore::load_default()))
}

fn lookup_saved_offset(video_id: Option<&str>, track_offset_key: &str) -> Option<(f64, OffsetSource)> {
    let mut store = offset_store().lock().ok()?;
    video_id
        .and_then(|vid| store.get(&make_video_offset_key(vid)))
        .or_else(|| store.get(track_offset_key))
        .map(|rec| (rec.offset_secs, rec.source))
}

/// 同步更新内存偏移 LRU，并以单线程合并节流方式原子落盘（杜绝连点微调无限起线程）
fn save_offset_record(video_id: Option<&str>, track_offset_key: &str, offset_secs: f64, source: OffsetSource) {
    if !offset_secs.is_finite() {
        return;
    }
    let clamped = offset_secs.clamp(-180.0, 180.0);
    if let Ok(mut store) = offset_store().lock() {
        if let Some(vid) = video_id.filter(|v| !v.is_empty()) {
            store.put(&make_video_offset_key(vid), clamped, source);
        }
        if !track_offset_key.is_empty() {
            store.put(track_offset_key, clamped, source);
        }
    }
    if cfg!(test) {
        return;
    }
    OFFSET_SAVE_DIRTY.store(true, Ordering::Release);
    if OFFSET_SAVE_RUNNING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return;
    }
    if thread::Builder::new()
        .name("wacisland-lrc-save".into())
        .stack_size(256 * 1024)
        .spawn(|| {
            loop {
                OFFSET_SAVE_DIRTY.store(false, Ordering::Release);
                let snapshot = offset_store().lock().ok().map(|s| s.clone());
                if let Some(store) = snapshot {
                    store.save_default();
                }
                if !OFFSET_SAVE_DIRTY.load(Ordering::Acquire) {
                    OFFSET_SAVE_RUNNING.store(false, Ordering::Release);
                    if !OFFSET_SAVE_DIRTY.load(Ordering::Acquire)
                        || OFFSET_SAVE_RUNNING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err()
                    {
                        break;
                    }
                }
            }
        })
        .is_err()
    {
        OFFSET_SAVE_RUNNING.store(false, Ordering::Release);
    }
}

fn page_lyrics_to_lines(page_lyrics: &[(f64, String)]) -> Vec<LyricLine> {
    let mut lines: Vec<LyricLine> = page_lyrics
        .iter()
        .filter_map(|(t, text)| {
            let trimmed = text.trim();
            (t.is_finite() && *t >= 0.0 && !trimmed.is_empty()).then(|| LyricLine {
                time_secs: *t,
                text: trimmed.to_string(),
                explicit_interlude_after: false,
                words: Vec::new(),
                translation: None,
            })
        })
        .collect();
    lines.sort_by(|a, b| a.time_secs.total_cmp(&b.time_secs));
    lines.dedup_by(|a, b| (a.time_secs - b.time_secs).abs() < 0.05 && a.text == b.text);
    lines
}

#[cfg(test)]
fn bridge_snapshot_matches_track(snap: &BrowserBridgeSnapshot, title: &str, duration_secs: f64) -> bool {
    let mn = normalize_bridge_match_title(title);
    let segs = split_normalized_title_segs(title);
    bridge_snapshot_matches_track_score(snap, title, &mn, &segs, duration_secs, false) > 0
}

/// 零堆分配热路径匹配评分函数（0=不匹配，3=全标题精确，2=包含，1=有效去停用词分段命中）
fn bridge_snapshot_matches_track_score(
    snap: &BrowserBridgeSnapshot,
    title: &str,
    mn: &str,
    mn_segs: &[String],
    duration_secs: f64,
    allow_ad: bool,
) -> u8 {
    if (!allow_ad && snap.is_ad) || !snap.current_time.is_finite() || snap.current_time < 0.0 {
        return 0;
    }
    if duration_secs > 1.0 && snap.duration > 1.0 && (duration_secs - snap.duration).abs() > 6.0 {
        return 0;
    }
    let (mt, st) = (title.trim(), snap.title.trim());
    if mt.is_empty() || st.is_empty() {
        return 1;
    }
    let sn = snap.norm_title.as_str();
    if mn.is_empty() || sn.is_empty() {
        return if mt.eq_ignore_ascii_case(st) { 3 } else { 0 };
    }
    if mn == sn {
        return 3;
    }
    if mn.chars().count() < 2 || sn.chars().count() < 2 {
        return 0;
    }
    if mn.contains(sn) || sn.contains(mn) {
        return 2;
    }
    // 兼容 "歌手 - 歌名" 与 "歌名 - 歌手" 词序对调或括号后缀差异（停用词与歌手名已预过滤）
    let seg_hit = if !mn_segs.is_empty() && !snap.norm_title_segs.is_empty() {
        mn_segs.iter().any(|ms| snap.norm_title_segs.iter().any(|ss| ss == ms || ss.contains(ms.as_str()) || ms.contains(ss.as_str())))
    } else {
        mn_segs.iter().any(|seg| sn.contains(seg.as_str()))
            || snap.norm_title_segs.iter().any(|seg| mn.contains(seg.as_str()))
    };
    if seg_hit { 1 } else { 0 }
}

pub(crate) struct TrackAlignState {
    pub auto_offset_secs: f64,
    pub target_offset_secs: f64,
    pub saved_vad_offset_secs: Option<f64>,
    pub offset_source: Option<OffsetSource>,
    pub skip_segments: Vec<SkipSegment>,
    pub video_id: Option<String>,
    pub media_uid: Option<String>,
    pub track_offset_key: String,
    pub active_bridge_tab_id: Option<u64>,
    pub last_page_lyrics_ver: u64,
    pub tier1_locked: bool,
    pub vad_eligible: bool,
    pub vad_aligner: Option<VadAligner>,
    pub last_vad_tick: Option<Instant>,
    pub last_media_pos: Option<(f64, Instant)>,
    pub was_actively_playing: bool,
}

impl std::fmt::Debug for TrackAlignState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "TrackAlignState(off={:.2}->{:.2}, src={:?}, skips={}, locked={}, vad={})",
            self.auto_offset_secs, self.target_offset_secs, self.offset_source,
            self.skip_segments.len(), self.tier1_locked, self.vad_eligible
        )
    }
}

impl TrackAlignState {
    fn new(track_offset_key: String, video_id: Option<String>, media_uid: Option<String>) -> Self {
        Self {
            auto_offset_secs: 0.0,
            target_offset_secs: 0.0,
            saved_vad_offset_secs: None,
            offset_source: None,
            skip_segments: Vec::new(),
            video_id,
            media_uid,
            track_offset_key,
            active_bridge_tab_id: None,
            last_page_lyrics_ver: 0,
            tier1_locked: false,
            vad_eligible: false,
            vad_aligner: None,
            last_vad_tick: None,
            last_media_pos: None,
            was_actively_playing: false,
        }
    }
}

/// 逐字熔断按音源隔离（0: QQ 音乐, 1: 网易云音乐）：计数值 >= 阈值即熔断
struct WbwCircuits([AtomicU32; 2]);

impl WbwCircuits {
    const LABELS: [&'static str; 2] = ["QQ 音乐", "网易云音乐"];
    fn new() -> Self { Self([AtomicU32::new(0), AtomicU32::new(0)]) }
    fn slot(s: LyricSource) -> Option<usize> {
        match s { LyricSource::QqMusic => Some(0), LyricSource::Netease => Some(1), _ => None }
    }
    fn is_source_open(&self, s: LyricSource) -> bool {
        Self::slot(s).is_some_and(|i| self.0[i].load(Ordering::Relaxed) >= WBW_CIRCUIT_BREAKER_THRESHOLD)
    }
    fn record(&self, s: LyricSource, got_wbw: bool) {
        let Some(i) = Self::slot(s) else { return };
        let c = &self.0[i];
        if c.load(Ordering::Relaxed) >= WBW_CIRCUIT_BREAKER_THRESHOLD { return; }
        if got_wbw { c.store(0, Ordering::Relaxed); return; }
        if c.fetch_add(1, Ordering::Relaxed).saturating_add(1) == WBW_CIRCUIT_BREAKER_THRESHOLD {
            logger::warn("LYRICS", &format!(
                "Word-by-word lyrics unavailable via {} for {} consecutive tracks; auto-disabled until re-enabled",
                Self::LABELS[i], WBW_CIRCUIT_BREAKER_THRESHOLD
            ));
        }
    }
    fn reset_all(&self) -> bool {
        self.0.iter().fold(false, |changed, c| c.swap(0, Ordering::Relaxed) != 0 || changed)
    }
}

/// 逐字开关三态边缘检测（0=未初始化, 1=关, 2=开）：仅「关 → 开」返回 true
fn wbw_toggle_just_enabled(state: &AtomicU8, enabled: bool) -> bool {
    state.swap(if enabled { 2 } else { 1 }, Ordering::Relaxed) == 1 && enabled
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LyricDisplayCue<'a> {
    None,
    Line {
        text: &'a str,
        karaoke_scan: Option<(usize, usize, f32)>,
        secondary: Option<&'a str>,
        secondary_is_translation: bool,
    },
    Countdown { remaining_secs: f32 },
}

const MAX_TRACKED_SESSIONS: usize = 8;
const SESSION_EVICT_GRACE: Duration = Duration::from_secs(3);

pub fn make_track_key(app_id: &str, title: &str, artist: &str) -> String {
    format!("{}\0{}\0{}", app_id.to_ascii_lowercase(), title.trim(), artist.trim())
}

pub(crate) fn track_key_matches(key: &str, media: &MediaSnapshot) -> bool {
    let Some((app_id, rest)) = key.split_at_checked(media.app_id.len()) else {
        return false;
    };
    app_id.eq_ignore_ascii_case(&media.app_id)
        && rest.strip_prefix('\0')
            .and_then(|rest| rest.strip_prefix(media.title.trim()))
            .and_then(|rest| rest.strip_prefix('\0')) == Some(media.artist.trim())
}

#[derive(Debug, Clone)]
pub struct LyricTrack {
    pub track_revision: u64,
    pub track_key: String,
    pub source: LyricSource,
    pub score: i32,
    pub lines: Arc<[LyricLine]>,
    pub duration_secs: Option<f64>,
    pub(crate) align: Option<Arc<Mutex<TrackAlignState>>>,
}

impl LyricTrack {
    fn effective_pos_and_auto_offset(&self, raw_pos_secs: f64) -> (f64, f64) {
        let Some(ref align) = self.align else {
            return (raw_pos_secs, 0.0);
        };
        let Ok(st) = align.lock() else {
            return (raw_pos_secs, 0.0);
        };
        let pos = if st.skip_segments.is_empty() {
            raw_pos_secs
        } else {
            adjust_position_for_skips(raw_pos_secs, &st.skip_segments)
        };
        let auto_offset = if st.auto_offset_secs.is_finite() {
            st.auto_offset_secs
        } else {
            0.0
        };
        (pos, auto_offset)
    }

    pub fn line_index_at(&self, effective_secs: f64) -> Option<usize> {
        if self.lines.is_empty() || effective_secs < self.lines[0].time_secs {
            return None;
        }
        let idx = self
            .lines
            .partition_point(|l| l.time_secs <= effective_secs);
        idx.checked_sub(1)
    }

    #[cfg(test)]
    pub fn display_cue_at(&self, effective_secs: f64, allow_wbw: bool) -> LyricDisplayCue<'_> {
        self.display_cue_at_with_options(effective_secs, 0.0, allow_wbw, false)
    }

    #[cfg(test)]
    pub fn display_cue_at_with_offset(
        &self,
        raw_pos_secs: f64,
        offset_secs: f64,
        allow_wbw: bool,
    ) -> LyricDisplayCue<'_> {
        self.display_cue_at_with_options(raw_pos_secs, offset_secs, allow_wbw, false)
    }

    fn resolve_secondary(&self, idx: usize, allow_dual: bool) -> (Option<&str>, bool) {
        if !allow_dual {
            return (None, false);
        }
        if let Some(ref tr) = self.lines[idx].translation {
            let trimmed = tr.trim();
            if !trimmed.is_empty() {
                return (Some(trimmed), true);
            }
        }
        if let Some(next) = self.lines.get(idx + 1) {
            let trimmed = next.text.trim();
            if !trimmed.is_empty() && !is_credit_line(trimmed) {
                return (Some(trimmed), false);
            }
        }
        (None, false)
    }

    pub fn display_cue_at_with_options(
        &self,
        raw_pos_secs: f64,
        offset_secs: f64,
        allow_wbw: bool,
        allow_dual: bool,
    ) -> LyricDisplayCue<'_> {
        if self.lines.is_empty() || !raw_pos_secs.is_finite() {
            return LyricDisplayCue::None;
        }

        let offset = if offset_secs.is_finite() {
            offset_secs
        } else {
            0.0
        };
        let (aligned_pos_secs, auto_offset_secs) = self.effective_pos_and_auto_offset(raw_pos_secs);
        let effective_secs = aligned_pos_secs + offset + auto_offset_secs;

        let first_vocal_idx = self
            .lines
            .iter()
            .position(|l| !is_credit_line(&l.text))
            .unwrap_or(0);
        let cur_idx = self.line_index_at(effective_secs);

        let make_line = |i: usize| {
            let (secondary, secondary_is_translation) = self.resolve_secondary(i, allow_dual);
            LyricDisplayCue::Line {
                text: self.lines[i].text.as_str(),
                karaoke_scan: if allow_wbw {
                    self.lines[i].karaoke_scan_at(effective_secs)
                } else {
                    None
                },
                secondary,
                secondary_is_translation,
            }
        };

        if cur_idx.is_none_or(|i| i < first_vocal_idx) {
            let vocal_time = self.lines[first_vocal_idx].time_secs;
            let rem = vocal_time - effective_secs;
            if vocal_time >= INTRO_MIN_LEAD_SECS && rem > 0.0 && rem <= COUNTDOWN_WINDOW_SECS {
                return LyricDisplayCue::Countdown {
                    remaining_secs: rem as f32,
                };
            }
            return cur_idx.map(make_line).unwrap_or(LyricDisplayCue::None);
        }

        let i = cur_idx.unwrap();
        if let Some(next) = self.lines.get(i + 1) {
            let cur = &self.lines[i];
            let gap = next.time_secs - cur.time_secs;
            let rem = next.time_secs - effective_secs;
            let is_interlude = cur.explicit_interlude_after || gap >= INTERLUDE_MIN_GAP_SECS;
            if is_interlude && rem > 0.0 && rem <= COUNTDOWN_WINDOW_SECS {
                return LyricDisplayCue::Countdown {
                    remaining_secs: rem as f32,
                };
            }
        }

        if i + 1 == self.lines.len() {
            if let Some(dur) = self.duration_secs {
                if dur > 10.0
                    && raw_pos_secs >= (dur - 0.35).max(0.0)
                    && effective_secs >= self.lines[i].time_secs + 4.0
                {
                    return LyricDisplayCue::None;
                }
            }
        }

        make_line(i)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CacheKey {
    mode: LyricSourceMode,
    manual_source: LyricSource,
    want_wbw: bool,
    title: String,
    artist: String,
    duration_bucket: u32,
}

impl CacheKey {
    fn from_request(
        mode: LyricSourceMode,
        manual_source: LyricSource,
        want_wbw: bool,
        query: &TrackQuery,
    ) -> Self {
        let manual_source = if mode == LyricSourceMode::Auto {
            LyricSource::QqMusic
        } else {
            manual_source
        };
        // 酷狗/酷我/LRCLIB 本身不提供逐字时间戳：手动选这些源时缓存键固定按非逐字归属，
        // 否则查询键（true）与写入键（false）不一致会导致这类歌缓存 0% 命中
        let want_wbw = want_wbw
            && !(mode == LyricSourceMode::Manual
                && matches!(
                    manual_source,
                    LyricSource::Kugou | LyricSource::Kuwo | LyricSource::LrcLib | LyricSource::Bridge
                ));
        Self {
            mode,
            manual_source,
            want_wbw,
            title: query.cache_title_key().to_string(),
            artist: query.cache_artist_key().to_string(),
            duration_bucket: (query.duration_secs / 2.0).round().max(0.0) as u32,
        }
    }
}

struct FetchJob {
    generation: u64,
    track_revision: u64,
    app_id: String,
    raw_title: String,
    raw_artist: String,
    track_key: String,
    cache_key: CacheKey,
    query: Arc<TrackQuery>,
    mode: LyricSourceMode,
    manual_source: LyricSource,
    want_wbw: bool,
    browser_auto_align: bool,
    browser_uia_probe: bool,
    art_aspect_bucket: u8,
    user_offset_secs: f64,
    existing_track: Option<Arc<LyricTrack>>,
    cancel: Arc<AtomicBool>,
}

enum WorkerMsg {
    Fetch(Box<FetchJob>),
    Clear,
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RequestSignature {
    track_revision: u64,
    track_key: String,
    mode: LyricSourceMode,
    manual_source: LyricSource,
    want_wbw: bool,
    browser_duration_blocked: bool,
    browser_auto_align: bool,
    browser_uia_probe: bool,
    art_aspect_bucket: u8,
}

fn browser_art_aspect_bucket(is_browser: bool, aspect_ratio: f32) -> u8 {
    if !is_browser || !aspect_ratio.is_finite() || aspect_ratio <= 0.0 {
        0
    } else if (0.92..=1.08).contains(&aspect_ratio) {
        1
    } else if aspect_ratio > 1.35 {
        2
    } else {
        3
    }
}

type SharedLyricCache = Arc<Mutex<VecDeque<(CacheKey, Arc<LyricTrack>)>>>;
type SharedNegativeCache = Arc<Mutex<VecDeque<(CacheKey, Instant)>>>;

fn negative_cache_contains(
    cache: &mut VecDeque<(CacheKey, Instant)>,
    key: &CacheKey,
    now: Instant,
) -> bool {
    cache.retain(|(_, ts)| now.saturating_duration_since(*ts) < NEGATIVE_CACHE_TTL);
    cache.iter().any(|(k, _)| k == key)
}

fn negative_cache_insert(
    cache: &mut VecDeque<(CacheKey, Instant)>,
    key: CacheKey,
    now: Instant,
) {
    cache.retain(|(k, ts)| k != &key && now.saturating_duration_since(*ts) < NEGATIVE_CACHE_TTL);
    while cache.len() >= NEGATIVE_CACHE_CAPACITY {
        cache.pop_back();
    }
    cache.push_front((key, now));
}

fn negative_cache_remove(cache: &mut VecDeque<(CacheKey, Instant)>, key: &CacheKey) {
    cache.retain(|(k, _)| k != key);
}

fn lookup_cached_track(
    shared_cache: &SharedLyricCache,
    cache_key: &CacheKey,
    track_revision: u64,
    track_key: &str,
) -> Option<Arc<LyricTrack>> {
    let mut cache = shared_cache.lock().ok()?;
    let pos = cache.iter().position(|(k, _)| k == cache_key).or_else(|| {
        // 关闭逐字时直接复用同曲已有的逐字键缓存（无论是否含逐字数据，渲染层均按开关关闭高亮）
        (!cache_key.want_wbw).then(|| {
            cache.iter().position(|(k, _)| {
                k.want_wbw
                    && k.mode == cache_key.mode
                    && k.manual_source == cache_key.manual_source
                    && k.duration_bucket == cache_key.duration_bucket
                    && k.title == cache_key.title
                    && k.artist == cache_key.artist
            })
        })?
    })?;
    let (key, cached) = cache.remove(pos)?;
    let retagged = Arc::new(LyricTrack {
        track_revision,
        track_key: track_key.to_string(),
        source: cached.source,
        score: cached.score,
        lines: Arc::clone(&cached.lines),
        duration_secs: cached.duration_secs,
        align: None,
    });
    cache.push_front((key, cached));
    Some(retagged)
}

/// 逐字开关「关 → 开」时驱逐逐字键下无逐字结果及逐字负缓存，确保重新抓取
fn evict_wbw_caches(shared_cache: &SharedLyricCache, shared_neg_cache: &SharedNegativeCache) {
    if let Ok(mut cache) = shared_cache.lock() {
        cache.retain(|(k, t)| !(k.want_wbw && !has_word_by_word_data(&t.lines)));
    }
    if let Ok(mut neg) = shared_neg_cache.lock() {
        neg.retain(|(k, _)| !k.want_wbw);
    }
}

fn set_current_thread_low_memory_priority() {
    unsafe {
        let priority = MEMORY_PRIORITY_INFORMATION {
            MemoryPriority: MEMORY_PRIORITY_BELOW_NORMAL,
        };
        let _ = SetThreadInformation(
            GetCurrentThread(),
            ThreadMemoryPriority,
            (&priority as *const MEMORY_PRIORITY_INFORMATION).cast(),
            std::mem::size_of_val(&priority) as u32,
        );
    }
}

fn run_fetch_once(job: &FetchJob, wbw_circuits: &WbwCircuits) -> Option<SourceMatch> {
    match job.mode {
        LyricSourceMode::Auto => {
            fetch_auto_concurrent(&job.query, job.want_wbw, &job.cancel, wbw_circuits)
        }
        LyricSourceMode::Manual => fetch_from_source(
            job.manual_source,
            &job.query,
            job.want_wbw && !wbw_circuits.is_source_open(job.manual_source),
            &job.cancel,
            Instant::now() + HARD_TIMEOUT,
        ),
    }
}

pub struct LyricController {
    current: Arc<Mutex<Option<Arc<LyricTrack>>>>,
    cache: SharedLyricCache,
    neg_cache: SharedNegativeCache,
    generation: Arc<AtomicU64>,
    wbw_circuits: Arc<WbwCircuits>,
    last_wbw_enabled: AtomicU8,
    active_cancel: Mutex<Arc<AtomicBool>>,
    last_sig: Mutex<Option<RequestSignature>>,
    ad_shield_since: Mutex<Option<Instant>>,
    last_manual_offset_secs: Mutex<Option<f32>>,
    cmd_tx: Sender<WorkerMsg>,
    notify_hwnd: Arc<Mutex<isize>>,
}

impl LyricController {
    pub fn start() -> Self {
        let current = Arc::new(Mutex::new(None));
        let cache: SharedLyricCache = Arc::new(Mutex::new(VecDeque::with_capacity(CACHE_CAPACITY)));
        let neg_cache: SharedNegativeCache =
            Arc::new(Mutex::new(VecDeque::with_capacity(NEGATIVE_CACHE_CAPACITY)));
        let generation = Arc::new(AtomicU64::new(0));
        let wbw_circuits = Arc::new(WbwCircuits::new());
        let notify_hwnd = Arc::new(Mutex::new(0isize));
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerMsg>();

        let cur_clone = Arc::clone(&current);
        let cache_clone = Arc::clone(&cache);
        let neg_clone = Arc::clone(&neg_cache);
        let gen_clone = Arc::clone(&generation);
        let circuits_clone = Arc::clone(&wbw_circuits);
        let hwnd_clone = Arc::clone(&notify_hwnd);

        let _ = thread::Builder::new()
            .name("wacisland-lyrics".into())
            .stack_size(1024 * 1024)
            .spawn(move || {
                logger::ensure_thread_stack_guarantee();
                lyrics_worker_loop(
                    cmd_rx,
                    cur_clone,
                    cache_clone,
                    neg_clone,
                    gen_clone,
                    circuits_clone,
                    hwnd_clone,
                );
            });

        Self {
            current,
            cache,
            neg_cache,
            generation,
            wbw_circuits,
            last_wbw_enabled: AtomicU8::new(0),
            active_cancel: Mutex::new(Arc::new(AtomicBool::new(false))),
            last_sig: Mutex::new(None),
            ad_shield_since: Mutex::new(None),
            last_manual_offset_secs: Mutex::new(None),
            cmd_tx,
            notify_hwnd,
        }
    }

    pub fn set_notify_hwnd(&self, hwnd: HWND) {
        if let Ok(mut g) = self.notify_hwnd.lock() {
            *g = hwnd.0 as isize;
        }
    }

    pub fn current_track(&self) -> Option<Arc<LyricTrack>> {
        self.current.lock().ok().and_then(|g| g.clone())
    }

    pub fn clear(&self) {
        crate::audio::set_vocal_capture_enabled(false);
        if let Ok(mut cur) = self.current.lock() {
            self.generation.fetch_add(1, Ordering::SeqCst);
            *cur = None;
        } else {
            self.generation.fetch_add(1, Ordering::SeqCst);
        }
        if let Ok(mut c) = self.active_cancel.lock() {
            c.store(true, Ordering::Relaxed);
            *c = Arc::new(AtomicBool::new(false));
        }
        if let Ok(mut sig) = self.last_sig.lock() {
            *sig = None;
        }
        if let Ok(mut ad) = self.ad_shield_since.lock() {
            *ad = None;
        }
        let _ = self.cmd_tx.send(WorkerMsg::Clear);
    }

    pub fn sync_media(&self, media: &MediaSnapshot, cfg: &AppConfig) {
        sync_browser_bridge_config(
            cfg.browser_bridge_enabled,
            cfg.browser_bridge_port,
            &cfg.browser_bridge_token,
        );
        // 开关边缘检测置于早退之前，确保停播/无会话期间切换逐字同样重置熔断并清理缓存
        if wbw_toggle_just_enabled(&self.last_wbw_enabled, cfg.word_by_word_lyrics) {
            let had_state = self.wbw_circuits.reset_all();
            evict_wbw_caches(&self.cache, &self.neg_cache);
            if had_state {
                logger::info("LYRICS", "Word-by-word lyrics re-enabled; wbw circuit reset");
            }
        }
        // 用户手动调整全局歌词偏移时，同步回写当前浏览器曲目的 Tier 3 偏移记忆
        let manual_offset_changed = if let Ok(mut prev) = self.last_manual_offset_secs.lock() {
            let changed = prev.is_some_and(|p| (p - cfg.lyrics_offset_secs).abs() >= 0.05);
            *prev = Some(cfg.lyrics_offset_secs);
            changed
        } else {
            false
        };
        if manual_offset_changed && media.has_session && is_browser_app(&media.app_id) {
            if let Some(track) = self.current_track() {
                if let Some(ref align) = track.align {
                    if let Ok(mut st) = align.lock() {
                        // 若当前依赖 SponsorBlock 区间跳段，则不写为常数 Manual 记忆以免下次覆盖跳段；
                        // 若全局偏移归零且当前曲目本非 Manual，也不污染记忆库为 0.0 Manual
                        let is_reset_to_zero = cfg.lyrics_offset_secs.abs() < 0.05
                            && st.offset_source != Some(OffsetSource::Manual);
                        if st.skip_segments.is_empty() && !is_reset_to_zero {
                            let total_offset = st.auto_offset_secs + cfg.lyrics_offset_secs as f64;
                            st.target_offset_secs = st.auto_offset_secs;
                            st.offset_source = Some(OffsetSource::Manual);
                            st.saved_vad_offset_secs = None;
                            st.tier1_locked = true;
                            st.vad_eligible = false;
                            st.vad_aligner = None;
                            crate::audio::set_vocal_capture_enabled(false);
                            let mem_key = st.media_uid.as_deref().or(st.video_id.as_deref());
                            save_offset_record(
                                mem_key,
                                &st.track_offset_key,
                                total_offset,
                                OffsetSource::Manual,
                            );
                        }
                    }
                }
            }
        }
        if !cfg.lyrics_enabled || !media.has_session {
            crate::audio::set_vocal_capture_enabled(false);
            let had_any = self.last_sig.lock().is_ok_and(|g| g.is_some())
                || self.current.lock().is_ok_and(|g| g.is_some());
            if had_any {
                self.clear();
            }
            return;
        }

        let is_browser = is_browser_app(&media.app_id);
        if !is_browser || !cfg.browser_lyrics_auto_align || !media.is_playing {
            crate::audio::set_vocal_capture_enabled(false);
        } else if let Some(track) = self.current_track() {
            if track.track_revision == media.track_revision
                && track_key_matches(&track.track_key, media)
            {
                if let Some(ref align) = track.align {
                    if let Ok(st) = align.lock() {
                        if st.vad_eligible
                            && !st.tier1_locked
                            && !has_fresh_bridge_tab_vocal_frames(st.active_bridge_tab_id)
                            && !crate::audio::is_vocal_capture_enabled()
                        {
                            crate::audio::set_vocal_capture_enabled(true);
                        }
                    }
                }
            }
        }

        // 浏览器插播短广告保护：仅读匹配当前曲目或 pinned 分页的广告状态，杜绝无关分页面误杀
        if is_browser {
            let bridge_is_ad = latest_matching_bridge_ad_state(
                BRIDGE_TIMELINE_MAX_AGE,
                &media.title,
                &media.artist,
                media.duration_secs,
            );
            if media.is_likely_browser_ad() || bridge_is_ad {
                let now = Instant::now();
                let within_shield = if let Ok(mut since) = self.ad_shield_since.lock() {
                    let started = *since.get_or_insert(now);
                    now.saturating_duration_since(started) < BROWSER_AD_SHIELD_WINDOW
                } else {
                    false
                };
                crate::audio::set_vocal_capture_enabled(false);
                if within_shield && self.current.lock().is_ok_and(|g| g.is_some()) {
                    return;
                }
                if self.current.lock().is_ok_and(|g| g.is_some()) {
                    self.clear();
                }
                return;
            } else if let Ok(mut since) = self.ad_shield_since.lock() {
                *since = None;
            }
        }

        let track_key = make_track_key(&media.app_id, &media.title, &media.artist);
        // 各音源逐字熔断在抓取阶段按源单独生效（见 run_fetch_once / fetch_sources_batch），
        // 这里保留用户的逐字开关意图，用于缓存键与熔断统计
        let want_wbw = cfg.word_by_word_lyrics;
        let browser_duration_blocked = is_browser && is_non_song_duration(media.duration_secs);
        let art_aspect_bucket = browser_art_aspect_bucket(is_browser, media.art_aspect_ratio);
        let sig = RequestSignature {
            track_revision: media.track_revision,
            track_key: track_key.clone(),
            mode: cfg.lyrics_source_mode,
            manual_source: if cfg.lyrics_source_mode == LyricSourceMode::Auto {
                LyricSource::QqMusic
            } else {
                cfg.lyrics_manual_source
            },
            want_wbw,
            browser_duration_blocked,
            browser_auto_align: is_browser && cfg.browser_lyrics_auto_align,
            browser_uia_probe: is_browser && cfg.browser_uia_url_probe,
            art_aspect_bucket,
        };
        let same_rev_aspect_recheck = {
            let Ok(mut last) = self.last_sig.lock() else {
                return;
            };
            if last.as_ref() == Some(&sig) {
                return;
            }
            let same_rev = last.as_ref().is_some_and(|p| {
                p.track_revision == sig.track_revision
                    && p.track_key == sig.track_key
                    && p.mode == sig.mode
                    && p.manual_source == sig.manual_source
                    && p.want_wbw == sig.want_wbw
                    && p.browser_duration_blocked == sig.browser_duration_blocked
                    && p.art_aspect_bucket != sig.art_aspect_bucket
            });
            *last = Some(sig);
            same_rev
        };

        let existing_track = if same_rev_aspect_recheck {
            self.current_track().filter(|t| t.track_revision == media.track_revision && track_key_matches(&t.track_key, media))
        } else {
            None
        };

        if existing_track.is_none() {
            crate::audio::set_vocal_capture_enabled(false);
        }
        let next_gen = if let Ok(mut cur) = self.current.lock() {
            let g = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
            // 同曲慢速封面解码仅更新宽高比分桶时不先清空现有歌词，防止闪烁与重复抓词
            if existing_track.is_none() {
                *cur = None;
            }
            g
        } else {
            self.generation.fetch_add(1, Ordering::SeqCst) + 1
        };
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut active) = self.active_cancel.lock() {
            active.store(true, Ordering::Relaxed);
            *active = Arc::clone(&cancel);
        }

        if !is_eligible_for_lyrics_with_media(
            &media.app_id,
            is_browser,
            &media.title,
            &media.artist,
            media.duration_secs,
            media.art_aspect_ratio,
        ) {
            return;
        }

        let query = Arc::new(build_track_query_with_media(
            is_browser,
            &media.title,
            &media.artist,
            &media.album,
            media.duration_secs,
            media.art_aspect_ratio,
        ));
        if query.clean_title.is_empty() {
            return;
        }

        let cache_key = CacheKey::from_request(
            cfg.lyrics_source_mode,
            cfg.lyrics_manual_source,
            want_wbw,
            &query,
        );
        // 非浏览器曲目直接走同步快路径缓存；浏览器曲目交由后台线程挂载对齐状态（仍优先命中内存缓存）
        if !is_browser {
            if let Some(retagged) =
                lookup_cached_track(&self.cache, &cache_key, media.track_revision, &track_key)
            {
                commit_if_current(&self.current, &self.generation, next_gen, Some(retagged));
                return;
            }
            if let Ok(mut neg) = self.neg_cache.lock() {
                if negative_cache_contains(&mut neg, &cache_key, Instant::now()) {
                    return;
                }
            }
        }

        let _ = self.cmd_tx.send(WorkerMsg::Fetch(Box::new(FetchJob {
            generation: next_gen,
            track_revision: media.track_revision,
            app_id: media.app_id.clone(),
            raw_title: media.title.clone(),
            raw_artist: media.artist.clone(),
            track_key,
            cache_key,
            query,
            mode: cfg.lyrics_source_mode,
            manual_source: cfg.lyrics_manual_source,
            want_wbw,
            browser_auto_align: is_browser && cfg.browser_lyrics_auto_align,
            browser_uia_probe: is_browser && cfg.browser_uia_url_probe,
            art_aspect_bucket,
            user_offset_secs: cfg.lyrics_offset_secs as f64,
            existing_track,
            cancel,
        })));
    }
}

impl Drop for LyricController {
    fn drop(&mut self) {
        crate::audio::set_vocal_capture_enabled(false);
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Ok(c) = self.active_cancel.lock() {
            c.store(true, Ordering::Relaxed);
        }
        let _ = self.cmd_tx.send(WorkerMsg::Stop);
    }
}

#[inline]
fn is_job_stale(job: &FetchJob, generation: &AtomicU64) -> bool {
    job.cancel.load(Ordering::Relaxed) || generation.load(Ordering::SeqCst) != job.generation
}

fn commit_if_current(
    current: &Mutex<Option<Arc<LyricTrack>>>,
    generation: &AtomicU64,
    expected_gen: u64,
    value: Option<Arc<LyricTrack>>,
) -> bool {
    current.lock().is_ok_and(|mut cur| {
        if generation.load(Ordering::SeqCst) == expected_gen {
            *cur = value;
            true
        } else {
            false
        }
    })
}

fn post_lyrics_updated(notify_hwnd: &Arc<Mutex<isize>>) {
    if let Ok(raw) = notify_hwnd.lock() {
        let ptr = *raw;
        if ptr != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(ptr as *mut _),
                    WM_APP_LYRICS_UPDATED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
}

fn lyrics_worker_loop(
    rx: Receiver<WorkerMsg>,
    current: Arc<Mutex<Option<Arc<LyricTrack>>>>,
    shared_cache: SharedLyricCache,
    shared_neg_cache: SharedNegativeCache,
    generation: Arc<AtomicU64>,
    wbw_circuits: Arc<WbwCircuits>,
    notify_hwnd: Arc<Mutex<isize>>,
) {
    set_current_thread_low_memory_priority();

    loop {
        let first = match rx.recv() {
            Ok(msg) => msg,
            Err(_) => break,
        };

        let mut pending_job = match first {
            WorkerMsg::Stop => break,
            WorkerMsg::Clear => continue,
            WorkerMsg::Fetch(job) => job,
        };

        let coalesce_until = Instant::now() + SKIP_DEBOUNCE;
        loop {
            let wait = coalesce_until.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                break;
            }
            match rx.recv_timeout(wait) {
                Ok(WorkerMsg::Stop) => return,
                Ok(WorkerMsg::Clear) => {
                    pending_job.cancel.store(true, Ordering::Relaxed);
                    continue;
                }
                Ok(WorkerMsg::Fetch(newer)) => {
                    pending_job.cancel.store(true, Ordering::Relaxed);
                    pending_job = newer;
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }

        if is_job_stale(&pending_job, &generation) {
            continue;
        }

        let cache_key = pending_job.cache_key.clone();
        let is_browser = pending_job.query.is_browser;

        // 慢速封面解码复用已有歌词，不再重打三音源 API，仅补跑浏览器对齐评估
        if is_browser {
            if let Some(existing) = pending_job.existing_track.clone() {
                let ctx = collect_browser_align_context(&pending_job, true);
                let align_state = existing
                    .align
                    .clone()
                    .unwrap_or_else(|| build_initial_align_state(&pending_job, &ctx));
                let track = if existing.align.is_some() {
                    existing
                } else {
                    let t = attach_align_state(existing, Some(Arc::clone(&align_state)));
                    if commit_if_current(&current, &generation, pending_job.generation, Some(Arc::clone(&t))) {
                        post_lyrics_updated(&notify_hwnd);
                    }
                    t
                };
                run_browser_background_align(&pending_job, &track, &ctx, &align_state, &generation, &notify_hwnd);
                continue;
            }
        }

        // 先即时命中内存缓存并推送 UI，绝不被 300ms 同步 UIA 阻塞首帧歌词展示
        if let Some(retagged) = lookup_cached_track(
            &shared_cache,
            &cache_key,
            pending_job.track_revision,
            &pending_job.track_key,
        ) {
            if commit_if_current(&current, &generation, pending_job.generation, Some(Arc::clone(&retagged))) {
                post_lyrics_updated(&notify_hwnd);
            }
            if is_browser && !is_job_stale(&pending_job, &generation) {
                let ctx = collect_browser_align_context(&pending_job, true);
                let align_state = build_initial_align_state(&pending_job, &ctx);
                let track = attach_align_state(retagged, Some(Arc::clone(&align_state)));
                if commit_if_current(&current, &generation, pending_job.generation, Some(Arc::clone(&track))) {
                    post_lyrics_updated(&notify_hwnd);
                }
                run_browser_background_align(&pending_job, &track, &ctx, &align_state, &generation, &notify_hwnd);
            }
            continue;
        }

        let neg_hit = shared_neg_cache
            .lock()
            .is_ok_and(|mut neg| negative_cache_contains(&mut neg, &cache_key, Instant::now()));
        let mut browser_ctx = if is_browser && neg_hit {
            Some(collect_browser_align_context(&pending_job, false))
        } else {
            None
        };
        if neg_hit && browser_ctx.as_ref().is_none_or(|c| c.page_lyrics.len() < 2) {
            continue;
        }

        let t0 = Instant::now();
        let mut fetched = if neg_hit {
            None
        } else {
            run_fetch_once(&pending_job, &wbw_circuits)
        };
        if fetched.is_none()
            && !neg_hit
            && !is_browser
            && !is_job_stale(&pending_job, &generation)
        {
            let retry_at = Instant::now() + Duration::from_millis(750);
            while Instant::now() < retry_at {
                if is_job_stale(&pending_job, &generation) {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            if !is_job_stale(&pending_job, &generation) {
                fetched = run_fetch_once(&pending_job, &wbw_circuits);
            }
        }
        let elapsed_ms = t0.elapsed().as_millis();

        if is_job_stale(&pending_job, &generation) {
            continue;
        }

        if pending_job.want_wbw {
            if let Some(ref m) = fetched {
                wbw_circuits.record(m.source, has_word_by_word_data(&m.lines));
            }
        }

        // 未命中三音源时先快速查 Bridge 页内歌词兜底（零 UIA 延迟）
        if is_browser && fetched.is_none() && browser_ctx.is_none() {
            browser_ctx = Some(collect_browser_align_context(&pending_job, false));
        }

        let mut from_bridge_fallback = false;
        let result_arc = if let Some(m) = fetched {
            logger::info(
                "LYRICS",
                &format!(
                    "Matched '{}' - '{}' => '{}' - '{}' via {} (score={}, lines={}, browser={}, intent={:?}, {}ms)",
                    pending_job.query.clean_title,
                    pending_job.query.clean_artist,
                    m.matched_title,
                    m.matched_artist,
                    m.source.label_zh(),
                    m.score,
                    m.lines.len(),
                    pending_job.query.is_browser,
                    pending_job.query.browser_intent,
                    elapsed_ms
                ),
            );
            Some(Arc::new(LyricTrack {
                track_revision: pending_job.track_revision,
                track_key: pending_job.track_key.clone(),
                source: m.source,
                score: m.score,
                lines: Arc::from(m.lines),
                duration_secs: m.duration_secs,
                align: None,
            }))
        } else if let Some(ref ctx) = browser_ctx {
            let fallback_lines = page_lyrics_to_lines(&ctx.page_lyrics);
            if fallback_lines.len() >= 2 {
                from_bridge_fallback = true;
                logger::info(
                    "LYRICS",
                    &format!(
                        "Using Bridge page lyrics fallback for '{}' ({} lines, {}ms)",
                        pending_job.query.clean_title,
                        fallback_lines.len(),
                        elapsed_ms
                    ),
                );
                let align_state = build_initial_align_state(&pending_job, ctx);
                if let Ok(mut st) = align_state.lock() {
                    st.tier1_locked = true;
                    st.offset_source = Some(OffsetSource::Bridge);
                }
                Some(Arc::new(LyricTrack {
                    track_revision: pending_job.track_revision,
                    track_key: pending_job.track_key.clone(),
                    source: LyricSource::Bridge,
                    score: 60,
                    lines: Arc::from(fallback_lines),
                    duration_secs: ctx.bridge_duration_secs.or(Some(pending_job.query.duration_secs)),
                    align: Some(align_state),
                }))
            } else {
                None
            }
        } else {
            None
        };

        if result_arc.is_none() {
            let alts_suffix = if pending_job.query.alt_pairs.is_empty() {
                String::new()
            } else {
                format!(", alts={}", pending_job.query.alt_pairs.len())
            };
            logger::info(
                "LYRICS",
                &format!(
                    "No synced lyrics for '{}' - '{}' (mode={:?}, browser={}{}, {}ms)",
                    pending_job.query.clean_title,
                    pending_job.query.clean_artist,
                    pending_job.mode,
                    pending_job.query.is_browser,
                    alts_suffix,
                    elapsed_ms
                ),
            );
        }

        if is_job_stale(&pending_job, &generation) {
            continue;
        }

        if let Some(ref arc) = result_arc {
            if !from_bridge_fallback {
                if let Ok(mut cache) = shared_cache.lock() {
                    cache.retain(|(k, _)| k != &cache_key);
                    if cache.len() >= CACHE_CAPACITY {
                        cache.pop_back();
                    }
                    cache.push_front((cache_key.clone(), Arc::clone(arc)));
                }
                if let Ok(mut neg) = shared_neg_cache.lock() {
                    negative_cache_remove(&mut neg, &cache_key);
                }
            }
        } else if !(is_browser && pending_job.art_aspect_bucket == 0) {
            // 浏览器封面尚未解码（aspect_bucket==0）时落败不写 45s 负缓存，避免 16:9 封面到位后第 2 轮被锁死
            if let Ok(mut neg) = shared_neg_cache.lock() {
                negative_cache_insert(&mut neg, cache_key, Instant::now());
            }
        }

        // 先立即上屏已抓到的歌词，再于后台执行 UIA 探针与四级对齐
        if commit_if_current(&current, &generation, pending_job.generation, result_arc.clone()) {
            post_lyrics_updated(&notify_hwnd);
        }

        if is_browser && !from_bridge_fallback {
            if let Some(base_track) = result_arc {
                if !is_job_stale(&pending_job, &generation) {
                    let ctx = browser_ctx
                        .take()
                        .unwrap_or_else(|| collect_browser_align_context(&pending_job, true));
                    let align_state = build_initial_align_state(&pending_job, &ctx);
                    let track = attach_align_state(base_track, Some(Arc::clone(&align_state)));
                    if commit_if_current(&current, &generation, pending_job.generation, Some(Arc::clone(&track))) {
                        post_lyrics_updated(&notify_hwnd);
                    }
                    run_browser_background_align(&pending_job, &track, &ctx, &align_state, &generation, &notify_hwnd);
                }
            }
        }
    }
}

struct BrowserAlignContext {
    youtube_video_id: Option<String>,
    media_uid: Option<String>,
    bridge_tab_id: Option<u64>,
    bridge_duration_secs: Option<f64>,
    page_lyrics: Vec<(f64, String)>,
    page_lyrics_version: u64,
}

fn collect_browser_align_context(job: &FetchJob, allow_uia: bool) -> BrowserAlignContext {
    let mut youtube_video_id = None;
    let mut media_uid = None;
    let mut bridge_tab_id = None;
    let mut bridge_duration_secs = None;
    let mut page_lyrics = Vec::new();
    let mut page_lyrics_version = 0u64;

    // 校验 Bridge 快照同时兼容 raw_title 与 clean_title（防止单字歌名失配）
    if let Some(snap) = latest_matching_bridge_snapshot(
        BRIDGE_CONNECTED_TTL,
        &job.raw_title,
        &job.query.clean_title,
        &job.raw_artist,
        job.query.duration_secs,
    ) {
        if snap.duration.is_finite() && snap.duration > 5.0 {
            bridge_duration_secs = Some(snap.duration);
        }
        bridge_tab_id = snap.tab_id;
        youtube_video_id = snap.youtube_video_id().map(str::to_string);
        media_uid = snap.media_uid;
        page_lyrics = snap.page_lyrics;
        page_lyrics_version = snap.page_lyrics_version;
    }

    // 扩展已连接或已拿到 media_uid 时跳过 UIA，避免触发 Chromium 无障碍树引发卡顿或崩溃
    if media_uid.is_none()
        && youtube_video_id.is_none()
        && allow_uia
        && job.browser_uia_probe
        && !is_browser_bridge_connected()
        && !job.cancel.load(Ordering::Relaxed)
    {
        let probe_title = if job.query.clean_title.is_empty() { &job.raw_title } else { &job.query.clean_title };
        if let Some(ctx) = probe_active_browser_url(&job.app_id, probe_title) {
            logger::info("LYRICS", &format!("UIA browser probe matched domain={} video_id={:?} bvid={:?}", ctx.domain, ctx.youtube_video_id, ctx.bilibili_bvid));
            youtube_video_id = ctx.youtube_video_id;
            if media_uid.is_none() {
                media_uid = youtube_video_id.clone().or(ctx.bilibili_bvid);
            }
        }
    }
    BrowserAlignContext {
        youtube_video_id,
        media_uid,
        bridge_tab_id,
        bridge_duration_secs,
        page_lyrics,
        page_lyrics_version,
    }
}

fn build_initial_align_state(job: &FetchJob, ctx: &BrowserAlignContext) -> Arc<Mutex<TrackAlignState>> {
    let track_offset_key = make_track_offset_key(&job.track_key, job.query.duration_secs);
    let mut state = TrackAlignState::new(track_offset_key.clone(), ctx.youtube_video_id.clone(), ctx.media_uid.clone());
    state.active_bridge_tab_id = ctx.bridge_tab_id;
    state.last_page_lyrics_ver = ctx.page_lyrics_version;
    let mem_key = ctx.media_uid.as_deref().or(ctx.youtube_video_id.as_deref());
    if let Some((saved_offset, source)) = lookup_saved_offset(mem_key, &track_offset_key) {
        // 手动记忆存储总偏移，应用时扣去当前全局偏移以免双重叠加
        let auto_offset = if source == OffsetSource::Manual { saved_offset - job.user_offset_secs } else { saved_offset };
        state.auto_offset_secs = auto_offset;
        state.target_offset_secs = auto_offset;
        state.offset_source = Some(source);
        if source == OffsetSource::Vad {
            state.saved_vad_offset_secs = Some(auto_offset);
        }
        state.tier1_locked = !matches!(source, OffsetSource::Vad);
    }
    Arc::new(Mutex::new(state))
}

fn attach_align_state(track: Arc<LyricTrack>, align: Option<Arc<Mutex<TrackAlignState>>>) -> Arc<LyricTrack> {
    if align.is_none() {
        return track;
    }
    Arc::new(LyricTrack {
        track_revision: track.track_revision,
        track_key: track.track_key.clone(),
        source: track.source,
        score: track.score,
        lines: Arc::clone(&track.lines),
        duration_secs: track.duration_secs,
        align,
    })
}

fn lock_tier1_offset(
    align_state: &Arc<Mutex<TrackAlignState>>,
    offset_secs: f64,
    source: OffsetSource,
    notify_hwnd: &Arc<Mutex<isize>>,
    log_msg: &str,
) -> bool {
    if let Ok(mut st) = align_state.lock() {
        st.auto_offset_secs = offset_secs;
        st.target_offset_secs = offset_secs;
        st.saved_vad_offset_secs = None;
        st.offset_source = Some(source);
        st.tier1_locked = true;
        st.vad_eligible = false;
        st.vad_aligner = None;
        let mem_key = st.media_uid.as_deref().or(st.video_id.as_deref());
        save_offset_record(mem_key, &st.track_offset_key, offset_secs, source);
    }
    crate::audio::set_vocal_capture_enabled(false);
    logger::info("LYRICS", log_msg);
    post_lyrics_updated(notify_hwnd);
    true
}

fn apply_sponsorblock_lock(
    align_state: &Arc<Mutex<TrackAlignState>>,
    segments: Vec<SkipSegment>,
    notify_hwnd: &Arc<Mutex<isize>>,
    vid: &str,
) -> bool {
    let seg_count = segments.len();
    if let Ok(mut st) = align_state.lock() {
        // 命中 SponsorBlock 时必须同步清零历史 VAD 偏移并覆写来源，避免双重叠加
        st.skip_segments = segments;
        st.auto_offset_secs = 0.0;
        st.target_offset_secs = 0.0;
        st.saved_vad_offset_secs = None;
        st.offset_source = Some(OffsetSource::SponsorBlock);
        st.tier1_locked = true;
        st.vad_eligible = false;
        st.vad_aligner = None;
    }
    crate::audio::set_vocal_capture_enabled(false);
    logger::info("LYRICS", &format!("Applied SponsorBlock music_offtopic for {vid}: {seg_count} segments"));
    post_lyrics_updated(notify_hwnd);
    true
}

struct Tier1ThreadSlot;

impl Tier1ThreadSlot {
    fn try_acquire() -> Option<Self> {
        let mut cur = INFLIGHT_TIER1_THREADS.load(Ordering::Acquire);
        loop {
            if cur >= MAX_INFLIGHT_TIER1_THREADS {
                return None;
            }
            match INFLIGHT_TIER1_THREADS.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Self),
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for Tier1ThreadSlot {
    fn drop(&mut self) {
        INFLIGHT_TIER1_THREADS.fetch_sub(1, Ordering::AcqRel);
    }
}

fn run_browser_background_align(
    job: &FetchJob,
    track: &LyricTrack,
    ctx: &BrowserAlignContext,
    align_state: &Arc<Mutex<TrackAlignState>>,
    generation: &AtomicU64,
    notify_hwnd: &Arc<Mutex<isize>>,
) {
    if is_job_stale(job, generation) {
        return;
    }
    let mut tier1_locked = align_state.lock().is_ok_and(|st| st.tier1_locked);

    // 1. 优先用 Bridge 页内歌词做零网络延迟本地 RANSAC 对齐
    if !tier1_locked && ctx.page_lyrics.len() >= 3 {
        if let Some(est) = align_lyrics_with_cc_ransac(&track.lines, &ctx.page_lyrics) {
            if is_job_stale(job, generation) { return; }
            tier1_locked = lock_tier1_offset(
                align_state, est.offset_secs, OffsetSource::Bridge, notify_hwnd,
                &format!("Aligned via Bridge page lyrics: offset={:+.2}s (inliers={}, conf={:.2})", est.offset_secs, est.inliers, est.confidence),
            );
        }
    }

    let browser_dur = ctx.bridge_duration_secs.or_else(|| (job.query.duration_secs > 5.0).then_some(job.query.duration_secs));
    let cand_dur = track.duration_secs.filter(|d| *d > 5.0);
    let dur_diff = matches!((browser_dur, cand_dur), (Some(b), Some(c)) if (b - c).abs() > VAD_DURATION_DIFF_THRESHOLD_SECS);
    // 纳入 MusicVideo 意图，覆盖 4:3 老 MV 或缺少封面/时长但标题明示 Official MV 的场景
    let vad_candidate = job.browser_auto_align
        && (job.query.is_widescreen_video_art()
            || job.query.browser_intent == BrowserTrackIntent::MusicVideo
            || (dur_diff && !job.query.is_square_album_art()));

    // 2. 需要 VAD 且尚无 Tier 1 锁定时提早开启缓冲，避免等待网络期间丢失前奏/起唱人声
    if vad_candidate && !tier1_locked && !has_fresh_bridge_tab_vocal_frames(ctx.bridge_tab_id) {
        crate::audio::clear_vocal_frames();
        crate::audio::set_vocal_capture_enabled(true);
    }

    // 3. SponsorBlock 与 YouTube CC 并行查询（受原子并发封顶 <= 4，防止弱网连切堆叠线程与 WinHTTP Session）
    if !tier1_locked {
        if let Some(ref vid) = ctx.youtube_video_id {
            enum Tier1Msg {
                SponsorBlock(Vec<SkipSegment>),
                Cc(Vec<(f64, String)>),
            }
            let script = detect_lyric_script(&track.lines);
            let sb_cancel = Arc::new(AtomicBool::new(false));
            let cc_cancel = Arc::new(AtomicBool::new(false));
            let (tx, rx) = mpsc::channel::<Tier1Msg>();
            let mut pending = 0usize;

            if let Some(slot) = Tier1ThreadSlot::try_acquire() {
                let (v, c, t) = (vid.clone(), Arc::clone(&sb_cancel), tx.clone());
                if thread::Builder::new()
                    .name("wac-lrc-sb".into())
                    .stack_size(256 * 1024)
                    .spawn(move || {
                        let _slot = slot;
                        let _ = t.send(Tier1Msg::SponsorBlock(fetch_sponsorblock_music_offtopic(&v, &c)));
                    })
                    .is_ok()
                {
                    pending += 1;
                }
            }
            if let Some(slot) = Tier1ThreadSlot::try_acquire() {
                let (v, c, t) = (vid.clone(), Arc::clone(&cc_cancel), tx);
                if thread::Builder::new()
                    .name("wac-lrc-cc".into())
                    .stack_size(256 * 1024)
                    .spawn(move || {
                        let _slot = slot;
                        let _ = t.send(Tier1Msg::Cc(fetch_youtube_cc_cues(&v, script, &c)));
                    })
                    .is_ok()
                {
                    pending += 1;
                }
            }

            let mut cc_cues: Option<Vec<(f64, String)>> = None;
            let deadline = Instant::now() + Duration::from_millis(4000);
            while pending > 0 {
                if is_job_stale(job, generation) {
                    sb_cancel.store(true, Ordering::Relaxed);
                    cc_cancel.store(true, Ordering::Relaxed);
                    crate::audio::set_vocal_capture_enabled(false);
                    return;
                }
                let remain = deadline.saturating_duration_since(Instant::now());
                if remain.is_zero() {
                    sb_cancel.store(true, Ordering::Relaxed);
                    cc_cancel.store(true, Ordering::Relaxed);
                    break;
                }
                match rx.recv_timeout(remain.min(Duration::from_millis(40))) {
                    Ok(Tier1Msg::SponsorBlock(segs)) => {
                        pending -= 1;
                        if !segs.is_empty() && !is_job_stale(job, generation) {
                            cc_cancel.store(true, Ordering::Relaxed);
                            tier1_locked = apply_sponsorblock_lock(align_state, segs, notify_hwnd, vid);
                            break;
                        }
                    }
                    Ok(Tier1Msg::Cc(cues)) => {
                        pending -= 1;
                        if !cues.is_empty() {
                            cc_cues = Some(cues);
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            if !tier1_locked && !is_job_stale(job, generation) {
                if let Some(cc) = cc_cues {
                    if let Some(est) = align_lyrics_with_cc_ransac(&track.lines, &cc) {
                        tier1_locked = lock_tier1_offset(
                            align_state, est.offset_secs, OffsetSource::CcRansac, notify_hwnd,
                            &format!("Aligned via YouTube CC RANSAC for {vid}: offset={:+.2}s (inliers={}, conf={:.2})", est.offset_secs, est.inliers, est.confidence),
                        );
                    }
                }
            }
        }
    }

    if is_job_stale(job, generation) {
        crate::audio::set_vocal_capture_enabled(false);
        return;
    }

    // 4. 若命中 Tier 1 或第 2 轮确认非 VAD 候选，同步清空 vad_eligible/vad_aligner 防止下帧被重新唤醒
    if vad_candidate && !tier1_locked {
        let aligner = VadAligner::new(&track.lines, browser_dur, cand_dur);
        if let Ok(mut st) = align_state.lock() {
            st.vad_aligner = Some(aligner);
            st.vad_eligible = true;
            st.last_vad_tick = None;
        }
        if !has_fresh_bridge_tab_vocal_frames(ctx.bridge_tab_id) {
            crate::audio::set_vocal_capture_enabled(true);
        }
    } else {
        if let Ok(mut st) = align_state.lock() {
            st.vad_eligible = false;
            st.vad_aligner = None;
        }
        crate::audio::set_vocal_capture_enabled(false);
    }
}

fn fetch_auto_concurrent(
    query: &Arc<TrackQuery>,
    want_wbw: bool,
    parent_cancel: &Arc<AtomicBool>,
    wbw_circuits: &WbwCircuits,
) -> Option<SourceMatch> {
    let start = Instant::now();
    let hard_deadline = start + HARD_TIMEOUT;
    let primary_deadline = (start + AUTO_PRIMARY_TIMEOUT).min(hard_deadline);

    let primary_results = fetch_sources_batch(
        &[LyricSource::QqMusic, LyricSource::Netease, LyricSource::LrcLib],
        query,
        want_wbw,
        parent_cancel,
        AUTO_FAST_WINDOW,
        primary_deadline,
        wbw_circuits,
    );
    if !primary_results.is_empty() {
        return pick_best_auto_match_with_wbw(primary_results, want_wbw);
    }

    if parent_cancel.load(Ordering::Relaxed)
        || Instant::now() + Duration::from_millis(300) >= hard_deadline
    {
        return None;
    }

    let fallback_results = fetch_sources_batch(
        &[LyricSource::Kugou, LyricSource::Kuwo],
        query,
        want_wbw,
        parent_cancel,
        AUTO_FALLBACK_FAST_WINDOW,
        hard_deadline,
        wbw_circuits,
    );
    pick_best_auto_match(fallback_results)
}

struct InFlightSlotGuard;

impl InFlightSlotGuard {
    fn try_acquire() -> Option<Self> {
        let mut cur = INFLIGHT_SOURCE_THREADS.load(Ordering::Acquire);
        loop {
            if cur >= MAX_INFLIGHT_SOURCE_THREADS {
                return None;
            }
            match INFLIGHT_SOURCE_THREADS.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Self),
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for InFlightSlotGuard {
    fn drop(&mut self) {
        INFLIGHT_SOURCE_THREADS.fetch_sub(1, Ordering::AcqRel);
    }
}

fn fetch_sources_batch(
    sources: &[LyricSource],
    query: &Arc<TrackQuery>,
    want_wbw: bool,
    parent_cancel: &Arc<AtomicBool>,
    fast_window: Duration,
    stage_deadline: Instant,
    wbw_circuits: &WbwCircuits,
) -> Vec<SourceMatch> {
    let start = Instant::now();
    if start >= stage_deadline || parent_cancel.load(Ordering::Relaxed) || sources.is_empty() {
        return Vec::new();
    }
    let fast_deadline = (start + fast_window).min(stage_deadline);
    let batch_cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<Option<SourceMatch>>();

    let mut spawned = 0usize;
    for &source in sources {
        let Some(slot) = InFlightSlotGuard::try_acquire() else {
            logger::info(
                "LYRICS",
                &format!(
                    "Skipped {:?} fetch: global in-flight source thread cap ({}) reached",
                    source, MAX_INFLIGHT_SOURCE_THREADS
                ),
            );
            continue;
        };
        let q = Arc::clone(query);
        let tx_c = tx.clone();
        let p_cancel = Arc::clone(parent_cancel);
        let b_cancel = Arc::clone(&batch_cancel);
        // 逐字熔断按音源隔离：仅该音源熔断时降级为请求非逐字，其他音源不受影响
        let source_want_wbw = want_wbw && !wbw_circuits.is_source_open(source);
        let spawn_res = thread::Builder::new()
            .name("wacisland-lrc-src".into())
            .stack_size(1024 * 1024)
            .spawn(move || {
                logger::ensure_thread_stack_guarantee();
                let _slot = slot;
                set_current_thread_low_memory_priority();
                let res = if p_cancel.load(Ordering::Relaxed) || b_cancel.load(Ordering::Relaxed) {
                    None
                } else {
                    fetch_from_source(source, &q, source_want_wbw, &b_cancel, stage_deadline)
                };
                let _ = tx_c.send(res);
            });
        if spawn_res.is_ok() {
            spawned += 1;
        }
    }
    drop(tx);

    if spawned == 0 {
        return Vec::new();
    }

    let mut completed = 0usize;
    let mut results: Vec<SourceMatch> = Vec::with_capacity(spawned);

    while completed < spawned {
        if parent_cancel.load(Ordering::Relaxed) {
            batch_cancel.store(true, Ordering::Relaxed);
            return Vec::new();
        }
        let now = Instant::now();
        let active_deadline = if results.is_empty() {
            stage_deadline
        } else {
            fast_deadline
        };
        if now >= active_deadline {
            break;
        }
        let wait = active_deadline
            .saturating_duration_since(now)
            .min(Duration::from_millis(40));
        match rx.recv_timeout(wait) {
            Ok(Some(m)) => {
                completed += 1;
                results.push(m);
            }
            Ok(None) => {
                completed += 1;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    batch_cancel.store(true, Ordering::Relaxed);
    results
}

/// Auto 模式选源：请求逐字时仅在高置信且分差受控（兼容 smartbox 缺时长/专辑）下优先逐字结果
fn pick_best_auto_match_with_wbw(results: Vec<SourceMatch>, want_wbw: bool) -> Option<SourceMatch> {
    if !want_wbw {
        return pick_best_auto_match(results);
    }
    let (wbw, plain): (Vec<_>, Vec<_>) =
        results.into_iter().partition(|m| has_word_by_word_data(&m.lines));
    match (pick_best_auto_match(wbw), pick_best_auto_match(plain)) {
        (Some(w), Some(p))
            if w.score >= WBW_PREFERRED_MIN_SCORE
                && p.score.saturating_sub(w.score) <= WBW_PREFERRED_MAX_SCORE_GAP =>
        {
            Some(w)
        }
        (Some(w), Some(p)) => pick_best_auto_match(vec![w, p]),
        (Some(w), None) => Some(w),
        (None, p) => p,
    }
}

pub fn pick_best_auto_match(results: Vec<SourceMatch>) -> Option<SourceMatch> {
    if results.is_empty() {
        return None;
    }
    let consensus_items: Vec<(&str, &str, Option<f64>)> = results
        .iter()
        .map(|m| (m.matched_title.as_str(), m.matched_artist.as_str(), m.duration_secs))
        .collect();
    let bonuses = cross_source_consensus_bonuses(&consensus_items);
    results
        .into_iter()
        .zip(bonuses)
        .max_by(|(a, ba), (b, bb)| {
            let sa = a.score + auto_source_priority_bonus(a.source) + *ba;
            let sb = b.score + auto_source_priority_bonus(b.source) + *bb;
            sa.cmp(&sb)
                .then_with(|| source_tiebreak_rank(a.source).cmp(&source_tiebreak_rank(b.source)))
        })
        .map(|(m, _)| m)
}

#[derive(Debug, Clone)]
struct SessionTimelineState {
    app_id: String,
    track_key: String,
    norm_title: String,
    norm_title_segs: Vec<String>,
    using_real_timeline: bool,
    mono_pos_secs: f64,
    mono_valid: bool,
    virtual_pos_secs: f64,
    virtual_duration_secs: f64,
    was_playing: bool,
    seek_settle_until: Option<Instant>,
    pending_user_seek: bool,
    snap_after_settle: bool,
    last_bridge_seek_seq: Option<(Option<u64>, u64)>,
    last_seen_at: Instant,
}

impl SessionTimelineState {
    fn new(app_id: String, track_key: String, raw_title: &str, raw_artist: &str, using_real_timeline: bool, is_playing: bool, now: Instant) -> Self {
        Self {
            app_id,
            track_key,
            norm_title: normalize_bridge_match_title(raw_title),
            norm_title_segs: filter_title_segs_without_artist(raw_title, raw_artist),
            using_real_timeline,
            mono_pos_secs: 0.0,
            mono_valid: false,
            virtual_pos_secs: 0.0,
            virtual_duration_secs: 0.0,
            was_playing: is_playing,
            seek_settle_until: None,
            pending_user_seek: false,
            snap_after_settle: false,
            last_bridge_seek_seq: None,
            last_seen_at: now,
        }
    }

    fn apply_virtual_bounds(&mut self, is_playing: bool) {
        if self.virtual_duration_secs > 10.0 {
            if self.virtual_pos_secs >= self.virtual_duration_secs + 1.0 && is_playing {
                self.virtual_pos_secs = 0.0;
            } else if self.virtual_pos_secs > self.virtual_duration_secs {
                self.virtual_pos_secs = self.virtual_duration_secs;
            }
        }
        if self.virtual_pos_secs < 0.0 {
            self.virtual_pos_secs = 0.0;
        }
    }
}

pub struct LyricTimeline {
    active_app_id: String,
    last_tick_at: Instant,
    sessions: Vec<SessionTimelineState>,
}

impl Default for LyricTimeline {
    fn default() -> Self {
        Self::new()
    }
}

impl LyricTimeline {
    pub fn new() -> Self {
        Self {
            active_app_id: String::new(),
            last_tick_at: Instant::now(),
            sessions: Vec::with_capacity(MAX_TRACKED_SESSIONS),
        }
    }

    pub fn notify_user_seek(&mut self, target_secs: f64) {
        let now = Instant::now();
        let clamped = target_secs.max(0.0);
        if let Some(s) = self
            .sessions
            .iter_mut()
            .find(|s| s.app_id.eq_ignore_ascii_case(&self.active_app_id))
        {
            s.mono_pos_secs = clamped;
            s.mono_valid = true;
            s.virtual_pos_secs = clamped;
            s.seek_settle_until = Some(now + Duration::from_millis(1200));
            s.pending_user_seek = true;
            s.snap_after_settle = true;
        }
        if crate::audio::is_vocal_capture_enabled() {
            crate::audio::clear_vocal_frames();
        }
        clear_bridge_tab_vocal_frames();
        self.last_tick_at = now;
    }

    pub fn advance(&mut self, media: &MediaSnapshot, track: Option<&LyricTrack>) -> f64 {
        self.advance_at(media, track, Instant::now())
    }

    fn advance_at(&mut self, media: &MediaSnapshot, track: Option<&LyricTrack>, now: Instant) -> f64 {
        let dt = now
            .saturating_duration_since(self.last_tick_at)
            .as_secs_f64()
            .clamp(0.0, 3600.0);
        self.last_tick_at = now;

        for entry in &media.available_sessions {
            if media.has_session && entry.source_id.eq_ignore_ascii_case(&media.app_id) {
                continue;
            }
            if let Some(s) = self
                .sessions
                .iter_mut()
                .find(|s| s.app_id.eq_ignore_ascii_case(&entry.source_id))
            {
                s.last_seen_at = now;
                if !s.using_real_timeline {
                    if entry.is_playing && s.was_playing {
                        s.virtual_pos_secs += dt;
                    }
                    s.was_playing = entry.is_playing;
                    s.apply_virtual_bounds(entry.is_playing);
                } else {
                    s.mono_valid = false;
                    s.seek_settle_until = None;
                    s.was_playing = entry.is_playing;
                }
            }
        }

        if !media.has_session && media.available_sessions.is_empty() {
            self.sessions.clear();
            self.active_app_id.clear();
            return 0.0;
        }
        self.sessions.retain(|s| {
            let is_active = media.has_session && s.app_id.eq_ignore_ascii_case(&media.app_id);
            let in_available = media
                .available_sessions
                .iter()
                .any(|e| e.source_id.eq_ignore_ascii_case(&s.app_id));
            is_active
                || in_available
                || now.saturating_duration_since(s.last_seen_at) < SESSION_EVICT_GRACE
        });

        if !media.has_session {
            self.active_app_id.clear();
            return 0.0;
        }

        let switched_session = !self.active_app_id.eq_ignore_ascii_case(&media.app_id);
        if switched_session {
            self.active_app_id.clone_from(&media.app_id);
        }
        let mut just_changed_track = false;
        let idx = if let Some(i) = self
            .sessions
            .iter()
            .position(|s| s.app_id.eq_ignore_ascii_case(&media.app_id))
        {
            i
        } else {
            just_changed_track = true;
            if self.sessions.len() >= MAX_TRACKED_SESSIONS {
                if let Some((oldest_idx, _)) = self
                    .sessions
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, s)| s.last_seen_at)
                {
                    self.sessions.remove(oldest_idx);
                }
            }
            self.sessions.push(SessionTimelineState::new(
                media.app_id.clone(),
                make_track_key(&media.app_id, &media.title, &media.artist),
                &media.title,
                &media.artist,
                media.has_timeline(),
                media.is_playing,
                now,
            ));
            self.sessions.len() - 1
        };

        let s = &mut self.sessions[idx];
        s.last_seen_at = now;

        if !track_key_matches(&s.track_key, media) {
            just_changed_track = true;
            s.track_key = make_track_key(&media.app_id, &media.title, &media.artist);
            s.norm_title = normalize_bridge_match_title(&media.title);
            s.norm_title_segs = filter_title_segs_without_artist(&media.title, &media.artist);
            s.using_real_timeline = media.has_timeline();
            s.mono_valid = false;
            s.seek_settle_until = None;
            s.pending_user_seek = false;
            s.snap_after_settle = false;
            s.last_bridge_seek_seq = None;
            s.virtual_pos_secs = 0.0;
            s.virtual_duration_secs = 0.0;
            s.was_playing = media.is_playing;
        } else if switched_session && media.has_timeline() {
            s.mono_valid = false;
            s.seek_settle_until = None;
            s.pending_user_seek = false;
            s.snap_after_settle = false;
        }

        if let Some(dur) = track.and_then(|t| t.duration_secs) {
            if dur > 10.0 {
                s.virtual_duration_secs = dur;
            }
        }

        let bridge_sample = is_browser_app(&media.app_id)
            .then(|| {
                latest_matching_bridge_timeline(
                    BRIDGE_TIMELINE_MAX_AGE,
                    &media.title,
                    &s.norm_title,
                    &s.norm_title_segs,
                    media.duration_secs,
                )
            })
            .flatten();
        let mut bridge_did_seek = false;
        let bridge_pos = bridge_sample.as_ref().map(|bs| {
            // last_bridge_seek_seq 绑定 tab_id；切歌/切标签页先立基线，避免误判假 seek
            match s.last_bridge_seek_seq {
                Some((prev_tab, prev_seq)) if prev_tab == bs.tab_id => {
                    if bs.seeking || (bs.seek_seq > 0 && bs.seek_seq != prev_seq) {
                        bridge_did_seek = true;
                    }
                }
                _ => {
                    if bs.seeking {
                        bridge_did_seek = true;
                    }
                }
            }
            s.last_bridge_seek_seq = Some((bs.tab_id, bs.seek_seq));
            let b_rate = bs.playback_rate.clamp(0.25, 4.0);
            let extra = if bs.paused || bs.seeking || bs.buffering {
                0.0
            } else {
                now.saturating_duration_since(bs.received_at).as_secs_f64().clamp(0.0, 4.0) * b_rate
            };
            let pos = (bs.current_time + extra).max(0.0);
            if bs.duration > 1.0 { pos.min(bs.duration) } else { pos }
        });

        let eff_rate = bridge_sample
            .as_ref()
            .map_or(media.playback_rate, |bs| bs.playback_rate)
            .clamp(0.25, 4.0);
        let user_did_seek = std::mem::take(&mut s.pending_user_seek);
        let is_buffering = bridge_sample.as_ref().is_some_and(|bs| bs.buffering);
        let resolved_pos = if let Some(bpos) = bridge_pos {
            s.using_real_timeline = true;
            if bridge_did_seek {
                // 网页端手动拖动进度条时立即跳至新位置，防止单调保护或旧 SMTC 缓存将其拉回
                s.mono_pos_secs = bpos;
                s.mono_valid = true;
                s.seek_settle_until = None;
                s.snap_after_settle = false;
            } else if s.seek_settle_until.is_some_and(|until| now < until) {
                if media.is_playing && !is_buffering {
                    let max_dur = if media.duration_secs > 1.0 { media.duration_secs } else { f64::MAX };
                    s.mono_pos_secs = (s.mono_pos_secs + dt.min(1.0) * eff_rate).clamp(0.0, max_dur);
                }
            } else {
                s.seek_settle_until = None;
                let force_snap = std::mem::take(&mut s.snap_after_settle);
                if force_snap || !s.mono_valid || bpos >= s.mono_pos_secs || (s.mono_pos_secs - bpos) > 0.35 {
                    s.mono_pos_secs = bpos;
                    s.mono_valid = true;
                }
            }
            s.was_playing = media.is_playing;
            s.mono_pos_secs
        } else if media.has_timeline() {
            s.using_real_timeline = true;
            if s.seek_settle_until.is_some_and(|until| now < until) {
                if media.is_playing {
                    let max_dur = if media.duration_secs > 1.0 { media.duration_secs } else { f64::MAX };
                    s.mono_pos_secs = (s.mono_pos_secs + dt.min(1.0) * eff_rate).clamp(0.0, max_dur);
                }
            } else {
                s.seek_settle_until = None;
                let force_snap = std::mem::take(&mut s.snap_after_settle);
                let raw = media.live_position_secs();
                if force_snap || !s.mono_valid || raw >= s.mono_pos_secs || (s.mono_pos_secs - raw) > 1.0 {
                    s.mono_pos_secs = raw;
                    s.mono_valid = true;
                }
            }
            s.was_playing = media.is_playing;
            s.mono_pos_secs
        } else {
            s.using_real_timeline = false;
            if !just_changed_track && media.is_playing && s.was_playing {
                s.virtual_pos_secs += dt * eff_rate;
            }
            s.was_playing = media.is_playing;
            s.apply_virtual_bounds(media.is_playing);
            s.virtual_pos_secs
        };

        if let Some(t) = track {
            advance_track_alignment(
                t,
                media,
                resolved_pos,
                media.is_playing && !is_buffering,
                dt,
                now,
                bridge_did_seek || user_did_seek,
                eff_rate,
                bridge_sample.as_ref(),
            );
        }
        resolved_pos
    }
}

fn advance_track_alignment(
    track: &LyricTrack,
    media: &MediaSnapshot,
    media_pos_secs: f64,
    is_playing: bool,
    dt: f64,
    now: Instant,
    explicit_seek: bool,
    playback_rate: f64,
    bridge_sample: Option<&BridgeTimelineSample>,
) {
    // 灵动岛可见帧刷新消费端心跳（不论 vad_eligible），保护 Tier 1 等待期预热并在隐藏后自动休眠 WASAPI
    crate::audio::touch_vocal_consumer();
    let Some(Ok(mut st)) = track.align.as_ref().map(|a| a.try_lock()) else {
        return;
    };
    // bridge_sample 转为 None 时立即清掉过期 tab_id，避免跨分页残留
    st.active_bridge_tab_id = bridge_sample.and_then(|bs| bs.tab_id);
    // 延迟消费 SPA 后续加载的页内歌词（仅版本号变化时查一次，零每帧开销）
    if let Some(bs) = bridge_sample {
        if !st.tier1_locked && bs.page_lyrics_version > 0 && bs.page_lyrics_version != st.last_page_lyrics_ver {
            st.last_page_lyrics_ver = bs.page_lyrics_version;
            if let Some(snap) = latest_matching_bridge_snapshot(
                BRIDGE_TIMELINE_MAX_AGE,
                &media.title,
                &media.title,
                &media.artist,
                media.duration_secs,
            ) {
                if snap.page_lyrics.len() >= 3 {
                    if let Some(est) = align_lyrics_with_cc_ransac(&track.lines, &snap.page_lyrics) {
                        st.auto_offset_secs = est.offset_secs;
                        st.target_offset_secs = est.offset_secs;
                        st.saved_vad_offset_secs = None;
                        st.offset_source = Some(OffsetSource::Bridge);
                        st.tier1_locked = true;
                        st.vad_eligible = false;
                        st.vad_aligner = None;
                        crate::audio::set_vocal_capture_enabled(false);
                        let mem_key = st.media_uid.as_deref().or(st.video_id.as_deref());
                        save_offset_record(mem_key, &st.track_offset_key, est.offset_secs, OffsetSource::Bridge);
                        logger::info("LYRICS", &format!("Aligned via delayed Bridge page lyrics: offset={:+.2}s (inliers={})", est.offset_secs, est.inliers));
                    }
                }
            }
        }
    }
    let diff = st.target_offset_secs - st.auto_offset_secs;
    if diff.abs() > 0.005 {
        // 移除 0.05 夹紧，保证 144Hz 等高刷屏下保持设计速率 2.5s/s
        let max_step = (dt * AUTO_OFFSET_SLEW_RATE_PER_SEC).max(0.005);
        st.auto_offset_secs = if diff.abs() <= max_step { st.target_offset_secs } else { st.auto_offset_secs + diff.signum() * max_step };
    }

    // 侦测手动拖动进度条（显式 seek 或播放位置突跳 > 1.8s）：立即清空过期音频帧与未锁定粗偏
    let jumped = st.last_media_pos.is_some_and(|(prev_pos, prev_at)| {
        let elapsed = now.saturating_duration_since(prev_at).as_secs_f64();
        if elapsed < 4.0 {
            let expected = prev_pos + if is_playing { elapsed * playback_rate } else { 0.0 };
            (media_pos_secs - expected).abs() > 1.8
        } else {
            false
        }
    });
    st.last_media_pos = Some((media_pos_secs, now));
    if explicit_seek || jumped {
        crate::audio::clear_vocal_frames();
        clear_bridge_tab_vocal_frames();
        if let Some(ref mut vad) = st.vad_aligner {
            vad.on_seek();
        }
        if st.vad_eligible && !st.tier1_locked && st.offset_source == Some(OffsetSource::Vad) {
            if let Some(saved) = st.saved_vad_offset_secs {
                st.target_offset_secs = saved;
            } else {
                st.target_offset_secs = 0.0;
                st.offset_source = None;
            }
        }
        return;
    }

    // 暂停或网页缓冲时切断音频连续段，避免将等待静音算成曲内空拍导致整条观测波形错位
    if !is_playing {
        if st.was_actively_playing {
            st.was_actively_playing = false;
            crate::audio::clear_vocal_frames();
            clear_bridge_tab_vocal_frames();
            if let Some(ref mut vad) = st.vad_aligner {
                vad.on_interrupt();
            }
        }
        return;
    }
    st.was_actively_playing = true;

    if !st.vad_eligible || st.tier1_locked {
        return;
    }
    // 累计有效播放时间，超 95s 硬上限即强制 GiveUp 退出（解决纯配乐/静音视频早退永不退出）
    if st.vad_aligner.as_mut().is_some_and(|v| v.record_active_play(dt)) {
        if let Some(saved) = st.saved_vad_offset_secs {
            st.target_offset_secs = saved;
            st.offset_source = Some(OffsetSource::Vad);
        } else if st.offset_source == Some(OffsetSource::Vad) && !st.tier1_locked {
            st.target_offset_secs = 0.0;
            st.offset_source = None;
        }
        st.vad_eligible = false;
        st.vad_aligner = None;
        crate::audio::set_vocal_capture_enabled(false);
        return;
    }
    if st.last_vad_tick.is_some_and(|t| now.saturating_duration_since(t) < VAD_POLL_INTERVAL) {
        return;
    }
    st.last_vad_tick = Some(now);
    // 单标签页纯净音频按 tab_id 绑定读取；降级回 None 时重开系统 WASAPI 采集避免 VAD 永久空转
    let (frames, from_tab_audio) = match snapshot_bridge_tab_vocal_frames(st.active_bridge_tab_id) {
        Some(tab_frames) => {
            crate::audio::set_vocal_capture_enabled(false);
            (tab_frames, true)
        }
        None => {
            if !crate::audio::is_vocal_capture_enabled() {
                crate::audio::set_vocal_capture_enabled(true);
            }
            (crate::audio::snapshot_vocal_frames(), false)
        }
    };
    if frames.is_empty() {
        return;
    }
    let vad_media_pos = if from_tab_audio {
        bridge_sample
            .filter(|bs| bs.captured_at_ms > 0 && !bs.paused && !bs.seeking && !bs.buffering)
            .and_then(|bs| {
                let latest_ms = frames.last()?.timestamp_ms;
                let delta_secs = (latest_ms as f64 - bs.captured_at_ms as f64) / 1000.0;
                (delta_secs.is_finite() && delta_secs.abs() <= 10.0).then(|| {
                    (bs.current_time + delta_secs * bs.playback_rate.clamp(0.25, 4.0)).max(0.0)
                })
            })
            .unwrap_or(media_pos_secs)
    } else {
        // 扣除 WASAPI 100ms 发射窗平均中心延迟（50ms）
        (media_pos_secs - 0.05).max(0.0)
    };
    let Some(ref mut vad) = st.vad_aligner else {
        st.vad_eligible = false;
        crate::audio::set_vocal_capture_enabled(false);
        return;
    };
    let src_tag = if from_tab_audio { "TabAudio VAD" } else { "WASAPI VAD" };
    match vad.update_with_rate(vad_media_pos, playback_rate, &frames) {
        AlignResult::Tentative(offset) => {
            let (z, win) = (vad.last_z_score(), vad.search_window_secs());
            st.target_offset_secs = offset;
            st.offset_source = Some(OffsetSource::Vad);
            logger::info("LYRICS", &format!("Tentative {src_tag}: offset={:+.2}s (z={:.2}, window={:.1}..{:.1}s)", offset, z, win.0, win.1));
        }
        AlignResult::Locked(offset) => {
            let (z, win) = (vad.last_z_score(), vad.search_window_secs());
            st.target_offset_secs = offset;
            st.saved_vad_offset_secs = Some(offset);
            st.offset_source = Some(OffsetSource::Vad);
            st.vad_eligible = false;
            st.vad_aligner = None;
            crate::audio::set_vocal_capture_enabled(false);
            logger::info("LYRICS", &format!("Aligned via {src_tag}: offset={:+.2}s (z={:.2}, window={:.1}..{:.1}s)", offset, z, win.0, win.1));
            let mem_key = st.media_uid.as_deref().or(st.video_id.as_deref());
            save_offset_record(mem_key, &st.track_offset_key, offset, OffsetSource::Vad);
        }
        AlignResult::GiveUp => {
            // 仅回退本轮未锁定的 Tentative，不覆写已落盘的历史 VAD 记忆
            if let Some(saved) = st.saved_vad_offset_secs {
                st.target_offset_secs = saved;
                st.offset_source = Some(OffsetSource::Vad);
            } else if st.offset_source == Some(OffsetSource::Vad) && !st.tier1_locked {
                st.target_offset_secs = 0.0;
                st.offset_source = None;
            }
            st.vad_eligible = false;
            st.vad_aligner = None;
            crate::audio::set_vocal_capture_enabled(false);
        }
        AlignResult::Pending => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::scoring::build_track_query;

    fn line(time_secs: f64, text: &str) -> LyricLine {
        LyricLine {
            time_secs,
            text: text.into(),
            explicit_interlude_after: false,
            words: Vec::new(),
            translation: None,
        }
    }

    fn sample_track(source: LyricSource, score: i32) -> SourceMatch {
        SourceMatch {
            source,
            score,
            lines: vec![line(1.0, "line 1"), line(5.0, "line 2")],
            duration_secs: Some(200.0),
            matched_title: "Song".into(),
            matched_artist: "Artist".into(),
        }
    }

    #[test]
    fn auto_mode_prefers_qq_on_tie_and_higher_score_otherwise() {
        let picked = pick_best_auto_match(vec![
            sample_track(LyricSource::LrcLib, 85),
            sample_track(LyricSource::Netease, 85),
            sample_track(LyricSource::QqMusic, 85),
        ])
        .unwrap();
        assert_eq!(picked.source, LyricSource::QqMusic);

        let picked2 = pick_best_auto_match(vec![
            sample_track(LyricSource::QqMusic, 70),
            sample_track(LyricSource::Netease, 82),
            sample_track(LyricSource::LrcLib, 75),
        ])
        .unwrap();
        assert_eq!(picked2.source, LyricSource::Netease);
    }

    #[test]
    fn monotonic_timeline_suppresses_small_jitter_and_allows_seek_back() {
        let mut tl = LyricTimeline::new();
        let mut snap = MediaSnapshot {
            has_session: true,
            is_playing: false,
            title: "Test".into(),
            artist: "Singer".into(),
            position_secs: 30.0,
            duration_secs: 200.0,
            track_revision: 1,
            captured_at: Instant::now(),
            ..MediaSnapshot::default()
        };
        assert!((tl.advance(&snap, None) - 30.0).abs() < 0.01);

        snap.position_secs = 29.7;
        assert!((tl.advance(&snap, None) - 30.0).abs() < 0.01);

        snap.position_secs = 25.0;
        assert!((tl.advance(&snap, None) - 25.0).abs() < 0.01);
    }

    #[test]
    fn virtual_timeline_advances_when_playing_and_freezes_when_paused() {
        let mut tl = LyricTimeline::new();
        let mut snap = MediaSnapshot {
            has_session: true,
            is_playing: true,
            title: "Netease Song".into(),
            artist: "Singer".into(),
            position_secs: 0.0,
            duration_secs: 0.0, // No SMTC timeline
            track_revision: 1,
            captured_at: Instant::now(),
            ..MediaSnapshot::default()
        };
        let p0 = tl.advance(&snap, None);
        assert_eq!(p0, 0.0);

        tl.last_tick_at -= Duration::from_millis(500);
        let p1 = tl.advance(&snap, None);
        assert!(p1 >= 0.49 && p1 <= 0.6);

        snap.is_playing = false;
        tl.last_tick_at -= Duration::from_millis(500);
        let p2 = tl.advance(&snap, None);
        assert!((p2 - p1).abs() < 0.001);
    }

    #[test]
    fn binary_search_respects_delay_offset() {
        let track = LyricTrack {
            track_revision: 1,
            track_key: make_track_key("qqmusic.exe", "Song", "Artist"),
            source: LyricSource::QqMusic,
            score: 90,
            lines: vec![line(10.0, "A"), line(20.0, "B"), line(30.0, "C")].into(),
            duration_secs: Some(200.0),
            align: None,
        };
        assert_eq!(track.line_index_at(9.5), None);
        assert_eq!(track.line_index_at(10.0), Some(0));
        assert_eq!(track.line_index_at(19.9 + 0.2), Some(1));
        assert_eq!(track.line_index_at(35.0), Some(2));
    }

    #[test]
    fn holds_current_line_and_triggers_ktv_countdown_on_intro_and_interlude() {
        let track = LyricTrack {
            track_revision: 1,
            track_key: make_track_key("qqmusic.exe", "晴天", "周杰伦"),
            source: LyricSource::QqMusic,
            score: 100,
            lines: vec![
                line(0.0, "晴天 - 周杰伦"),
                line(28.0, "故事的小黄花"),
                line(33.0, "从出生那年就飘着"),
                line(50.0, "刮风这天我试过握着你手"),
            ]
            .into(),
            duration_secs: Some(269.0),
            align: None,
        };
        assert_eq!(track.display_cue_at(10.0, true), LyricDisplayCue::Line { text: "晴天 - 周杰伦", karaoke_scan: None, secondary: None, secondary_is_translation: false });
        assert!(matches!(track.display_cue_at(25.5, true), LyricDisplayCue::Countdown { remaining_secs } if (remaining_secs - 2.5).abs() < 0.01));
        assert_eq!(track.display_cue_at(28.0, true), LyricDisplayCue::Line { text: "故事的小黄花", karaoke_scan: None, secondary: None, secondary_is_translation: false });
        assert_eq!(track.display_cue_at(32.9, true), LyricDisplayCue::Line { text: "故事的小黄花", karaoke_scan: None, secondary: None, secondary_is_translation: false });
        assert_eq!(track.display_cue_at(45.0, true), LyricDisplayCue::Line { text: "从出生那年就飘着", karaoke_scan: None, secondary: None, secondary_is_translation: false });
        assert!(matches!(track.display_cue_at(48.0, true), LyricDisplayCue::Countdown { remaining_secs } if (remaining_secs - 2.0).abs() < 0.01));
        assert_eq!(track.display_cue_at(50.0, true), LyricDisplayCue::Line { text: "刮风这天我试过握着你手", karaoke_scan: None, secondary: None, secondary_is_translation: false });
        assert_eq!(track.display_cue_at(268.8, true), LyricDisplayCue::None);
    }

    #[test]
    fn display_cue_with_offset_handles_negative_and_positive_end_of_song() {
        let track = LyricTrack {
            track_revision: 1,
            track_key: make_track_key("qqmusic.exe", "Test", "Artist"),
            source: LyricSource::QqMusic,
            score: 100,
            lines: vec![line(0.0, "起唱第一句"), line(180.0, "最後一句歌詞")].into(),
            duration_secs: Some(200.0),
            align: None,
        };

        assert_eq!(track.display_cue_at_with_offset(1.0, -2.0, true), LyricDisplayCue::None);
        assert_eq!(
            track.display_cue_at_with_offset(2.1, -2.0, true),
            LyricDisplayCue::Line { text: "起唱第一句", karaoke_scan: None, secondary: None, secondary_is_translation: false }
        );

        assert_eq!(
            track.display_cue_at_with_offset(194.0, 8.0, true),
            LyricDisplayCue::Line { text: "最後一句歌詞", karaoke_scan: None, secondary: None, secondary_is_translation: false }
        );
        assert_eq!(track.display_cue_at_with_offset(199.7, 8.0, true), LyricDisplayCue::None);
    }

    #[test]
    fn cache_key_uses_simplified_normalization_and_negative_cache_enforces_ttl_and_cap() {
        let q_trad = build_track_query("晴天", "周杰倫", "葉惠美", 269.0);
        let q_simp = build_track_query("晴天", "周杰伦", "叶惠美", 269.0);
        let k1 = CacheKey::from_request(LyricSourceMode::Auto, LyricSource::QqMusic, false, &q_trad);
        let k2 = CacheKey::from_request(LyricSourceMode::Auto, LyricSource::Kuwo, false, &q_simp);
        assert_eq!(k1, k2);

        let t0 = Instant::now();
        let mut neg: VecDeque<(CacheKey, Instant)> = VecDeque::new();
        negative_cache_insert(&mut neg, k1.clone(), t0);
        assert!(negative_cache_contains(&mut neg, &k1, t0 + Duration::from_secs(30)));
        assert!(!negative_cache_contains(&mut neg, &k1, t0 + Duration::from_secs(46)));

        for i in 0..(NEGATIVE_CACHE_CAPACITY + 3) {
            let key = CacheKey {
                mode: LyricSourceMode::Auto,
                manual_source: LyricSource::QqMusic,
                want_wbw: false,
                title: format!("song{i}"),
                artist: "artist".into(),
                duration_bucket: 100,
            };
            negative_cache_insert(&mut neg, key, t0);
        }
        assert_eq!(neg.len(), NEGATIVE_CACHE_CAPACITY);
    }

    #[test]
    fn inflight_slot_guard_tracks_and_releases_slots() {
        let before = INFLIGHT_SOURCE_THREADS.load(Ordering::Acquire);
        {
            let guard = InFlightSlotGuard::try_acquire().expect("should acquire slot");
            assert_eq!(INFLIGHT_SOURCE_THREADS.load(Ordering::Acquire), before + 1);
            drop(guard);
        }
        assert_eq!(INFLIGHT_SOURCE_THREADS.load(Ordering::Acquire), before);
    }

    #[test]
    fn multi_session_keeps_background_virtual_timeline_alive_and_evicts_closed() {
        use crate::smtc::SmtcSessionEntry;

        let t0 = Instant::now();
        let mut tl = LyricTimeline::new();
        tl.last_tick_at = t0;

        let netease_entry = |playing: bool| SmtcSessionEntry {
            source_id: "cloudmusic.exe".into(),
            display_name: "网易云音乐".into(),
            is_playing: playing,
        };
        let edge_entry = |playing: bool| SmtcSessionEntry {
            source_id: "msedge.exe".into(),
            display_name: "Edge".into(),
            is_playing: playing,
        };

        let netease_snap = |playing: bool, rev: u64, title: &str, sessions: Vec<SmtcSessionEntry>| MediaSnapshot {
            has_session: true,
            is_playing: playing,
            app_id: "cloudmusic.exe".into(),
            title: title.into(),
            artist: "Singer".into(),
            duration_secs: 0.0,
            track_revision: rev,
            available_sessions: sessions,
            captured_at: t0,
            ..MediaSnapshot::default()
        };

        let s1 = netease_snap(true, 1, "Song A", vec![netease_entry(true), edge_entry(false)]);
        assert_eq!(tl.advance_at(&s1, None, t0), 0.0);

        let t1 = t0 + Duration::from_secs(10);
        assert!((tl.advance_at(&s1, None, t1) - 10.0).abs() < 0.01);

        let edge_snap = |netease_playing: bool| MediaSnapshot {
            has_session: true,
            is_playing: true,
            app_id: "msedge.exe".into(),
            title: "Video".into(),
            artist: "".into(),
            position_secs: 5.0,
            duration_secs: 300.0,
            track_revision: 2,
            available_sessions: vec![edge_entry(true), netease_entry(netease_playing)],
            captured_at: t1,
            ..MediaSnapshot::default()
        };
        let t2 = t1 + Duration::from_secs(15);
        let _ = tl.advance_at(&edge_snap(true), None, t2);

        let t3 = t2 + Duration::from_secs(60);
        let _ = tl.advance_at(&edge_snap(false), None, t3);

        let s_back = netease_snap(false, 3, "Song A", vec![netease_entry(false), edge_entry(true)]);
        let pos_back = tl.advance_at(&s_back, None, t3);
        assert!((pos_back - 25.0).abs() < 0.05, "expected ~25.0s, got {pos_back}");

        let s_next = netease_snap(true, 4, "Song B", vec![netease_entry(true)]);
        assert_eq!(tl.advance_at(&s_next, None, t3 + Duration::from_millis(50)), 0.0);

        let empty = MediaSnapshot::default();
        assert_eq!(tl.advance_at(&empty, None, t3 + Duration::from_secs(5)), 0.0);
        assert!(tl.sessions.is_empty());
    }

    fn wbw_lines() -> Vec<LyricLine> {
        use crate::lyrics::lrc::LyricWord;
        [(1.0, "故事的小黄花"), (5.0, "从出生那年就飘着"), (9.0, "童年的荡秋千")]
            .into_iter()
            .map(|(t, text)| LyricLine {
                time_secs: t,
                text: text.into(),
                explicit_interlude_after: false,
                words: vec![
                    LyricWord { start_secs: t, end_secs: t + 0.2, utf16_start: 0, utf16_end: 1 },
                    LyricWord { start_secs: t + 0.2, end_secs: t + 0.4, utf16_start: 1, utf16_end: text.encode_utf16().count() },
                ],
                translation: None,
            })
            .collect()
    }

    #[test]
    fn wbw_cache_key_evict_and_lookup_policies() {
        let q = build_track_query("晴天", "周杰伦", "叶惠美", 269.0);
        for src in [LyricSource::Kugou, LyricSource::Kuwo, LyricSource::LrcLib] {
            let on = CacheKey::from_request(LyricSourceMode::Manual, src, true, &q);
            assert_eq!(on, CacheKey::from_request(LyricSourceMode::Manual, src, false, &q));
            assert!(!on.want_wbw);
        }
        assert!(CacheKey::from_request(LyricSourceMode::Manual, LyricSource::QqMusic, true, &q).want_wbw);
        assert!(CacheKey::from_request(LyricSourceMode::Manual, LyricSource::Netease, true, &q).want_wbw);
        assert!(CacheKey::from_request(LyricSourceMode::Auto, LyricSource::Kugou, true, &q).want_wbw);

        let key_on = CacheKey::from_request(LyricSourceMode::Auto, LyricSource::QqMusic, true, &q);
        let key_off = CacheKey::from_request(LyricSourceMode::Auto, LyricSource::QqMusic, false, &q);
        let mk_track = |lines: Vec<LyricLine>| Arc::new(LyricTrack {
            track_revision: 1, track_key: "k".into(), source: LyricSource::QqMusic,
            score: 90, lines: lines.into(), duration_secs: Some(269.0), align: None,
        });

        // 关逐字时无论逐字键下是逐字还是纯 LRC 均可直接复用（零闪屏不重抓）
        for lines in [wbw_lines(), vec![line(1.0, "a"), line(5.0, "b")]] {
            let cache: SharedLyricCache = Arc::new(Mutex::new(VecDeque::from([(key_on.clone(), mk_track(lines))])));
            assert_eq!(lookup_cached_track(&cache, &key_off, 2, "k").unwrap().track_revision, 2);
            assert!(lookup_cached_track(&cache, &key_on, 3, "k").is_some());
        }

        // 重开逐字驱逐逐字键下的无逐字条目与逐字负缓存，保留非逐字负缓存
        let cache: SharedLyricCache = Arc::new(Mutex::new(VecDeque::from([
            (key_on.clone(), mk_track(vec![line(1.0, "a"), line(5.0, "b")])),
        ])));
        let neg: SharedNegativeCache = Arc::new(Mutex::new(VecDeque::new()));
        negative_cache_insert(&mut neg.lock().unwrap(), key_on.clone(), Instant::now());
        negative_cache_insert(&mut neg.lock().unwrap(), key_off.clone(), Instant::now());
        evict_wbw_caches(&cache, &neg);
        assert!(cache.lock().unwrap().is_empty());
        let g = neg.lock().unwrap();
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].0, key_off);
    }

    #[test]
    fn wbw_toggle_and_source_isolated_circuit() {
        let state = AtomicU8::new(0);
        assert!(!wbw_toggle_just_enabled(&state, true));
        assert!(!wbw_toggle_just_enabled(&state, false));
        assert!(wbw_toggle_just_enabled(&state, true));
        assert!(!wbw_toggle_just_enabled(&state, true));

        // 音源隔离：QQ 熔断不连坐网易云，兜底源不计入，单次成功清零
        let circuits = WbwCircuits::new();
        for _ in 0..WBW_CIRCUIT_BREAKER_THRESHOLD {
            circuits.record(LyricSource::QqMusic, false);
        }
        assert!(circuits.is_source_open(LyricSource::QqMusic));
        assert!(!circuits.is_source_open(LyricSource::Netease));
        assert!(!circuits.is_source_open(LyricSource::Kugou));
        for _ in 0..(WBW_CIRCUIT_BREAKER_THRESHOLD - 1) {
            circuits.record(LyricSource::Netease, false);
        }
        circuits.record(LyricSource::Netease, true);
        circuits.record(LyricSource::Netease, false);
        assert!(!circuits.is_source_open(LyricSource::Netease));
        assert!(circuits.reset_all());
        assert!(!circuits.reset_all());

        // 无会话停播期间「关 → 开」也应重置熔断
        let ctrl = LyricController::start();
        for _ in 0..WBW_CIRCUIT_BREAKER_THRESHOLD {
            ctrl.wbw_circuits.record(LyricSource::QqMusic, false);
        }
        let media = MediaSnapshot::default();
        let mut cfg = AppConfig::default();
        (cfg.lyrics_enabled, cfg.word_by_word_lyrics) = (true, true);
        ctrl.sync_media(&media, &cfg);
        assert!(ctrl.wbw_circuits.is_source_open(LyricSource::QqMusic));
        cfg.word_by_word_lyrics = false;
        ctrl.sync_media(&media, &cfg);
        cfg.word_by_word_lyrics = true;
        ctrl.sync_media(&media, &cfg);
        assert!(!ctrl.wbw_circuits.is_source_open(LyricSource::QqMusic));
    }

    #[test]
    fn auto_pick_prefers_wbw_with_score_guard() {
        let plain = sample_track(LyricSource::Netease, 117);
        let mut qq_wbw = sample_track(LyricSource::QqMusic, 77);
        qq_wbw.lines = wbw_lines();
        let mut bad_wbw = sample_track(LyricSource::QqMusic, 35);
        bad_wbw.lines = wbw_lines();

        // 正常 smartbox 缺字段分差（117 - 77 = 40 <= 45 且 77 >= 68）优先选逐字
        assert_eq!(pick_best_auto_match_with_wbw(vec![plain.clone(), qq_wbw.clone()], true).unwrap().source, LyricSource::QqMusic);
        // 低分翻唱/错歌（35 < 68）不得反杀高分原版纯 LRC
        assert_eq!(pick_best_auto_match_with_wbw(vec![plain.clone(), bad_wbw], true).unwrap().source, LyricSource::Netease);
        // 未请求逐字仍按纯分数选
        assert_eq!(pick_best_auto_match_with_wbw(vec![plain, qq_wbw], false).unwrap().source, LyricSource::Netease);
    }

    #[test]
    fn cross_source_consensus_breaks_outlier_and_align_applies_skips_and_offset() {
        let outlier = SourceMatch {
            source: LyricSource::QqMusic,
            score: 88,
            lines: vec![line(1.0, "wrong")],
            duration_secs: Some(240.0),
            matched_title: "Wrong Remix".into(),
            matched_artist: "DJ".into(),
        };
        let consensus_a = SourceMatch {
            source: LyricSource::Netease,
            score: 82,
            lines: vec![line(1.0, "right")],
            duration_secs: Some(210.0),
            matched_title: "晴天".into(),
            matched_artist: "周杰伦".into(),
        };
        let consensus_b = SourceMatch {
            source: LyricSource::LrcLib,
            score: 80,
            lines: vec![line(1.0, "right")],
            duration_secs: Some(211.0),
            matched_title: "晴天".into(),
            matched_artist: "周杰伦".into(),
        };
        let winner = pick_best_auto_match(vec![outlier, consensus_a, consensus_b]).unwrap();
        assert_eq!(winner.matched_title, "晴天");

        // SponsorBlock 跳过前 15 秒非音乐片头 + 自动偏移叠加
        let mut st = TrackAlignState::new("trk:test".into(), Some("dQw4w9WgXcQ".into()), Some("dQw4w9WgXcQ".into()));
        st.skip_segments = vec![SkipSegment { start: 0.0, end: 15.0 }];
        st.auto_offset_secs = 1.0;
        st.target_offset_secs = 1.0;
        let track = LyricTrack {
            track_revision: 1,
            track_key: make_track_key("msedge.exe", "Test", "Artist"),
            source: LyricSource::Netease,
            score: 90,
            lines: vec![line(10.0, "第一句"), line(20.0, "第二句")].into(),
            duration_secs: Some(200.0),
            align: Some(Arc::new(Mutex::new(st))),
        };
        // raw=24.0 -> 扣去 15s 片头 = 9.0 -> 加 auto_offset 1.0 = 10.0 -> 命中第一句
        assert_eq!(
            track.display_cue_at(24.0, false),
            LyricDisplayCue::Line {
                text: "第一句",
                karaoke_scan: None,
                secondary: None,
                secondary_is_translation: false,
            }
        );

        let lines = page_lyrics_to_lines(&[(5.0, "B".into()), (1.0, "A".into()), (1.0, "A".into())]);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "A");

        // 校验 Bridge 快照曲目匹配边界：拒绝广告、时差 > 6s 及不相关标题，防止跨标签页污染
        let snap = BrowserBridgeSnapshot {
            received_at: Instant::now(),
            tab_id: Some(1),
            pinned: false,
            seeking: false,
            buffering: false,
            seek_seq: 0,
            has_tab_audio: false,
            captured_at_ms: 0,
            url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into(),
            media_uid: Some("dQw4w9WgXcQ".into()),
            domain: "www.youtube.com".into(),
            title: "晴天 - 周杰伦 Official MV".into(),
            norm_title: normalize_bridge_match_title("晴天 - 周杰伦 Official MV"),
            norm_title_segs: split_normalized_title_segs("晴天 - 周杰伦 Official MV"),
            current_time: 12.0,
            duration: 270.0,
            playback_rate: 1.0,
            paused: false,
            is_ad: false,
            page_lyrics: Vec::new(),
            page_lyrics_version: 0,
        };
        assert!(bridge_snapshot_matches_track(&snap, "晴天", 268.0));
        assert!(bridge_snapshot_matches_track(&snap, "周杰倫 - 晴天", 268.0));
        // 含相同通用后缀 (Official MV) 但不同歌手/歌名绝不可串时间轴
        assert!(!bridge_snapshot_matches_track(&snap, "林俊杰 - 江南 (Official MV)", 268.0));
        assert!(!bridge_snapshot_matches_track(&snap, "晴天", 250.0));
        assert!(!bridge_snapshot_matches_track(&snap, "夜曲", 270.0));
        assert!(!bridge_snapshot_matches_track(&snap, "A", 270.0));
        assert!(!bridge_snapshot_matches_track(&snap, "...", 270.0));
        assert!(!bridge_snapshot_matches_track(&snap, "-", 270.0));
        let mut sym_snap = snap.clone();
        sym_snap.title = "...".into();
        sym_snap.norm_title = normalize_bridge_match_title(&sym_snap.title);
        sym_snap.norm_title_segs = split_normalized_title_segs(&sym_snap.title);
        assert!(!bridge_snapshot_matches_track(&sym_snap, "晴天 - 周杰伦...", 270.0));
        assert!(bridge_snapshot_matches_track(&sym_snap, "...", 270.0));
        sym_snap.title = "-".into();
        sym_snap.norm_title = normalize_bridge_match_title(&sym_snap.title);
        sym_snap.norm_title_segs = split_normalized_title_segs(&sym_snap.title);
        assert!(!bridge_snapshot_matches_track(&sym_snap, "晴天 - 周杰伦", 270.0));
        let mut trad_snap = snap.clone();
        trad_snap.title = "周杰倫 Jay Chou【聽媽媽的話】Official MV".into();
        trad_snap.norm_title = normalize_bridge_match_title(&trad_snap.title);
        trad_snap.norm_title_segs = split_normalized_title_segs(&trad_snap.title);
        assert!(bridge_snapshot_matches_track(&trad_snap, "听妈妈的话", 270.0));
        let mut ad_snap = snap;
        ad_snap.is_ad = true;
        assert!(!bridge_snapshot_matches_track(&ad_snap, "晴天", 270.0));

        // 校验 allow_ad=true 时非 pinned 广告分页可正确触发匹配，而无关分页不误触发
        let ad_norm = normalize_bridge_match_title("晴天");
        let ad_segs = split_normalized_title_segs("晴天");
        assert!(bridge_snapshot_matches_track_score(&ad_snap, "晴天", &ad_norm, &ad_segs, 270.0, true) > 0);
        assert_eq!(bridge_snapshot_matches_track_score(&ad_snap, "晴天", &ad_norm, &ad_segs, 270.0, false), 0);
        let other_norm = normalize_bridge_match_title("夜曲");
        let other_segs = split_normalized_title_segs("夜曲");
        assert_eq!(bridge_snapshot_matches_track_score(&ad_snap, "夜曲", &other_norm, &other_segs, 270.0, true), 0);

        // 验证 SponsorBlock 命中会清零历史 VAD 偏移，杜绝双重叠加
        let mut hist_st = TrackAlignState::new("trk:sb".into(), Some("dQw4w9WgXcQ".into()), Some("dQw4w9WgXcQ".into()));
        hist_st.auto_offset_secs = -12.0;
        hist_st.target_offset_secs = -12.0;
        hist_st.saved_vad_offset_secs = Some(-12.0);
        hist_st.offset_source = Some(OffsetSource::Vad);
        let hist_arc = Arc::new(Mutex::new(hist_st));
        let dummy_hwnd = Arc::new(Mutex::new(0isize));
        assert!(apply_sponsorblock_lock(&hist_arc, vec![SkipSegment { start: 0.0, end: 12.0 }], &dummy_hwnd, "dQw4w9WgXcQ"));
        let g = hist_arc.lock().unwrap();
        assert_eq!(g.auto_offset_secs, 0.0);
        assert_eq!(g.target_offset_secs, 0.0);
        assert_eq!(g.offset_source, Some(OffsetSource::SponsorBlock));
        assert!(g.saved_vad_offset_secs.is_none());
        assert!(g.tier1_locked);
        drop(g);

        // 验证 GiveUp 保留历史已落盘 VAD 偏移，不洗回 0.0
        let mut vad_st = TrackAlignState::new("trk:hist".into(), None, None);
        vad_st.saved_vad_offset_secs = Some(-8.5);
        vad_st.target_offset_secs = -3.0;
        vad_st.offset_source = Some(OffsetSource::Vad);
        if let Some(saved) = vad_st.saved_vad_offset_secs {
            vad_st.target_offset_secs = saved;
            vad_st.offset_source = Some(OffsetSource::Vad);
        }
        assert_eq!(vad_st.target_offset_secs, -8.5);
        assert_eq!(vad_st.offset_source, Some(OffsetSource::Vad));
    }

    #[test]
    fn browser_short_ad_shield_preserves_previous_lyric_track() {
        let ctrl = LyricController::start();
        let track = Arc::new(LyricTrack {
            track_revision: 10,
            track_key: make_track_key("msedge.exe", "晴天", "周杰伦"),
            source: LyricSource::QqMusic,
            score: 95,
            lines: vec![line(1.0, "故事的小黄花")].into(),
            duration_secs: Some(269.0),
            align: None,
        });
        *ctrl.current.lock().unwrap() = Some(Arc::clone(&track));

        let ad_media = MediaSnapshot {
            has_session: true,
            is_playing: true,
            app_id: "msedge.exe".into(),
            title: "YouTube".into(),
            artist: String::new(),
            duration_secs: 15.0,
            track_revision: 11,
            captured_at: Instant::now(),
            ..MediaSnapshot::default()
        };
        assert!(ad_media.is_likely_browser_ad());
        let cfg = AppConfig::default();
        ctrl.sync_media(&ad_media, &cfg);
        assert!(ctrl.current_track().is_some(), "20 秒内短广告应保留上一首歌词");
    }

    #[test]
    fn browser_art_aspect_bucket_retriggers_on_thumbnail_ready() {
        assert_eq!(browser_art_aspect_bucket(false, 16.0 / 9.0), 0);
        assert_eq!(browser_art_aspect_bucket(true, 0.0), 0);
        assert_eq!(browser_art_aspect_bucket(true, 1.0), 1);
        assert_eq!(browser_art_aspect_bucket(true, 16.0 / 9.0), 2);
        assert_eq!(browser_art_aspect_bucket(true, 1.2), 3);

        let ctrl = LyricController::start();
        let mut cfg = AppConfig::default();
        cfg.lyrics_enabled = true;
        // 使用 Instrumental 标题避免触发真实联网抓词，但仍可验证 generation 推进
        let mut media = MediaSnapshot {
            has_session: true,
            is_playing: true,
            app_id: "msedge.exe".into(),
            title: "Song (Instrumental)".into(),
            artist: "Channel".into(),
            duration_secs: 200.0,
            track_revision: 42,
            art_aspect_ratio: 0.0,
            captured_at: Instant::now(),
            ..MediaSnapshot::default()
        };
        ctrl.sync_media(&media, &cfg);
        let gen1 = ctrl.generation.load(Ordering::SeqCst);

        // 同 track_revision 下缩略图宽高比仍为 0.0 时应命中去重早退
        ctrl.sync_media(&media, &cfg);
        assert_eq!(ctrl.generation.load(Ordering::SeqCst), gen1);

        // 缩略图解码完成变为 16:9 后必须重新触发评估，不再被 last_sig 吞掉
        media.art_aspect_ratio = 16.0 / 9.0;
        ctrl.sync_media(&media, &cfg);
        assert_eq!(ctrl.generation.load(Ordering::SeqCst), gen1 + 1);
    }

    #[test]
    fn vad_capture_resumes_after_pause_and_locks_on_manual_offset() {
        let ctrl = LyricController::start();
        let mut cfg = AppConfig::default();
        cfg.lyrics_enabled = true;
        cfg.browser_lyrics_auto_align = true;

        let mut media = MediaSnapshot {
            has_session: true,
            is_playing: true,
            app_id: "msedge.exe".into(),
            title: "Song (Instrumental)".into(),
            artist: "Channel".into(),
            duration_secs: 210.0,
            track_revision: 77,
            art_aspect_ratio: 16.0 / 9.0,
            captured_at: Instant::now(),
            ..MediaSnapshot::default()
        };
        // 先建立 last_sig 与初始 manual_offset 基线
        ctrl.sync_media(&media, &cfg);

        // 挂载处于 VAD 进行中的曲目
        let mut st = TrackAlignState::new("trk:vad-test".into(), None, None);
        st.vad_eligible = true;
        st.vad_aligner = Some(VadAligner::new(&[line(10.0, "第一句"), line(20.0, "第二句")], Some(210.0), Some(200.0)));
        let align = Arc::new(Mutex::new(st));
        let track = Arc::new(LyricTrack {
            track_revision: 77,
            track_key: make_track_key("msedge.exe", "Song (Instrumental)", "Channel"),
            source: LyricSource::Netease,
            score: 90,
            lines: vec![line(10.0, "第一句"), line(20.0, "第二句")].into(),
            duration_secs: Some(200.0),
            align: Some(Arc::clone(&align)),
        });
        *ctrl.current.lock().unwrap() = Some(track);
        crate::audio::set_vocal_capture_enabled(true);

        // 暂停应立即关闭采集
        media.is_playing = false;
        ctrl.sync_media(&media, &cfg);
        assert!(!crate::audio::is_vocal_capture_enabled());

        // 恢复播放（同 track_revision / 同 sig）应自动恢复 VAD 采集
        media.is_playing = true;
        ctrl.sync_media(&media, &cfg);
        assert!(crate::audio::is_vocal_capture_enabled());

        // 用户手动调整偏移后必须立即锁定并关闭 VAD，防止后续覆写手动结果
        cfg.lyrics_offset_secs = 0.6;
        ctrl.sync_media(&media, &cfg);
        assert!(!crate::audio::is_vocal_capture_enabled());
        let guard = align.lock().unwrap();
        assert!(guard.tier1_locked);
        assert!(!guard.vad_eligible);
        assert!(guard.vad_aligner.is_none());
        assert_eq!(guard.offset_source, Some(OffsetSource::Manual));
        drop(guard);

        // 灵动岛拖动进度条后 settle 结束应直接贴齐真实播放位置（允许 <=1.0s 小幅回退），且显式 seek 回退未锁定粗偏
        let mut tl = LyricTimeline::new();
        let t0 = Instant::now();
        let mut smtc = MediaSnapshot {
            has_session: true,
            is_playing: true,
            app_id: "chrome.exe".into(),
            title: "Seek Test".into(),
            artist: "Artist".into(),
            position_secs: 20.0,
            duration_secs: 240.0,
            captured_at: t0,
            ..MediaSnapshot::default()
        };
        let mut seek_st = TrackAlignState::new("trk:seek-revert".into(), None, None);
        seek_st.vad_eligible = true;
        seek_st.target_offset_secs = 11.2;
        seek_st.offset_source = Some(OffsetSource::Vad);
        let seek_align = Arc::new(Mutex::new(seek_st));
        let seek_track = LyricTrack {
            track_revision: 1,
            track_key: make_track_key("chrome.exe", "Seek Test", "Artist"),
            source: LyricSource::LrcLib,
            score: 85,
            lines: vec![line(10.0, "第一句"), line(20.0, "第二句")].into(),
            duration_secs: Some(240.0),
            align: Some(Arc::clone(&seek_align)),
        };
        let _ = tl.advance_at(&smtc, Some(&seek_track), t0);
        tl.notify_user_seek(120.0);
        // 首次推进消费 pending_user_seek，立即回退未锁定的 Tentative 粗偏
        let p_during = tl.advance_at(&smtc, Some(&seek_track), t0 + Duration::from_millis(200));
        assert!(p_during >= 120.0);
        assert!((seek_align.lock().unwrap().target_offset_secs).abs() < 1e-6);
        // settle 1.2s 过后实际视频因缓冲/关键帧对齐仅到 120.4s（比外推 121.2s 慢 0.8s），须直接贴齐而非被单调保护卡住
        smtc.position_secs = 120.4;
        smtc.captured_at = t0 + Duration::from_millis(1400);
        let p_after = tl.advance_at(&smtc, Some(&seek_track), t0 + Duration::from_millis(1400));
        assert!((p_after - 120.4).abs() < 0.05, "expected snap to 120.4, got {p_after}");
    }

    #[test]
    #[ignore = "live network check against QQ Music, NetEase, and LRCLIB"]
    fn live_three_sources_and_auto_latency_under_1s() {
        let cancel = Arc::new(AtomicBool::new(false));

        let q_all = Arc::new(build_track_query("十年", "陈奕迅", "黑白灰", 205.0));
        for src in [LyricSource::QqMusic, LyricSource::Netease, LyricSource::LrcLib] {
            let t0 = Instant::now();
            let res = fetch_from_source(src, &q_all, true, &cancel, t0 + HARD_TIMEOUT);
            let ms = t0.elapsed().as_millis();
            let matched = res.unwrap_or_else(|| panic!("{src:?} returned no synced lyrics ({ms}ms)"));
            eprintln!(
                "[LIVE] {:8} -> score={} lines={} dur={:?} elapsed={}ms matched='{} - {}' first='{}'",
                matched.source.label_zh(),
                matched.score,
                matched.lines.len(),
                matched.duration_secs,
                ms,
                matched.matched_title,
                matched.matched_artist,
                matched.lines[0].text
            );
            assert!(matched.lines.len() >= 10, "{src:?} too few lines");
            assert!(ms < 3000, "{src:?} exceeded 3s timeout: {ms}ms");
        }

        let t0 = Instant::now();
        let circuits = WbwCircuits::new();
        let auto = fetch_auto_concurrent(&q_all, true, &cancel, &circuits).expect("auto concurrent match");
        let auto_ms = t0.elapsed().as_millis();
        eprintln!(
            "[LIVE] AUTO(十年) -> winner={} score={} lines={} elapsed={}ms",
            auto.source.label_zh(),
            auto.score,
            auto.lines.len(),
            auto_ms
        );
        assert_eq!(auto.source, LyricSource::QqMusic, "QQ should win by default on equal studio match");
        assert!(auto_ms <= 1050, "Auto concurrent fetch took too long: {auto_ms}ms");

        let q_jay = Arc::new(build_track_query("晴天", "周杰伦", "叶惠美", 269.0));
        let t1 = Instant::now();
        let auto_jay = fetch_auto_concurrent(&q_jay, true, &cancel, &circuits).expect("auto jay match");
        let jay_ms = t1.elapsed().as_millis();
        eprintln!(
            "[LIVE] AUTO(晴天) -> winner={} score={} lines={} elapsed={}ms",
            auto_jay.source.label_zh(),
            auto_jay.score,
            auto_jay.lines.len(),
            jay_ms
        );
        assert_eq!(auto_jay.source, LyricSource::QqMusic);
        assert!(jay_ms <= 1050, "Auto concurrent Jay Chou fetch took too long: {jay_ms}ms");
    }
}
