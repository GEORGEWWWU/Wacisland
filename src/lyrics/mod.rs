pub mod http;
pub mod lrc;
pub mod scoring;
pub mod sources;

use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::{self, Receiver, RecvTimeoutError, Sender},
    Arc, Mutex,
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
use crate::lyrics::lrc::{is_credit_line, LyricLine};
use crate::lyrics::scoring::{
    auto_source_priority_bonus, build_track_query, is_eligible_for_lyrics, source_tiebreak_rank,
    TrackQuery,
};
use crate::lyrics::sources::{fetch_from_source, SourceMatch};
use crate::smtc::MediaSnapshot;

pub const WM_APP_LYRICS_UPDATED: u32 = 0x8000 + 103;

/// Auto-mode fast decision budget (< 1.0s) when >= 1 source already returned synced lyrics.
const AUTO_FAST_WINDOW: Duration = Duration::from_millis(900);
/// Strict hard timeout (< 3.0s) so slow/blocked sources never stall matching.
const HARD_TIMEOUT: Duration = Duration::from_millis(2800);
/// Coalesces rapid skip-next clicks without noticeable delay.
const SKIP_DEBOUNCE: Duration = Duration::from_millis(60);
/// Bounded in-memory LRU cache capacity (keeps RAM footprint minimal).
const CACHE_CAPACITY: usize = 16;

/// KTV 3-dot countdown duration before intro/interlude vocal entry (3 beats ~ 3.2s).
pub const COUNTDOWN_WINDOW_SECS: f64 = 3.2;
const INTRO_MIN_LEAD_SECS: f64 = 3.5;
const INTERLUDE_MIN_GAP_SECS: f64 = 10.5;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LyricDisplayCue<'a> {
    None,
    Line(&'a str),
    /// KTV-style 3-dot countdown before intro or interlude vocal entry.
    Countdown { remaining_secs: f32 },
}

#[derive(Debug, Clone)]
pub struct LyricTrack {
    pub track_revision: u64,
    pub source: LyricSource,
    pub score: i32,
    pub lines: Vec<LyricLine>,
    pub duration_secs: Option<f64>,
}

impl LyricTrack {
    /// Binary-searches for the active lyric line index at `effective_secs`.
    pub fn line_index_at(&self, effective_secs: f64) -> Option<usize> {
        if self.lines.is_empty() || effective_secs < self.lines[0].time_secs {
            return None;
        }
        let idx = self
            .lines
            .partition_point(|l| l.time_secs <= effective_secs);
        idx.checked_sub(1)
    }

    /// Resolves what the compact island should show at `effective_secs`:
    /// - Holds the current sung line until the next line arrives (never clears/switches early).
    /// - Shows a 3-dot KTV countdown during the final `3.2s` before intro or interlude vocals.
    pub fn display_cue_at(&self, effective_secs: f64) -> LyricDisplayCue<'_> {
        if self.lines.is_empty() {
            return LyricDisplayCue::None;
        }

        let first_vocal_idx = self
            .lines
            .iter()
            .position(|l| !is_credit_line(&l.text))
            .unwrap_or(0);
        let cur_idx = self.line_index_at(effective_secs);

        // Intro countdown before the first vocal line
        if cur_idx.is_none_or(|i| i < first_vocal_idx) {
            let vocal_time = self.lines[first_vocal_idx].time_secs;
            let rem = vocal_time - effective_secs;
            if vocal_time >= INTRO_MIN_LEAD_SECS && rem > 0.0 && rem <= COUNTDOWN_WINDOW_SECS {
                return LyricDisplayCue::Countdown {
                    remaining_secs: rem as f32,
                };
            }
            return cur_idx
                .map(|i| LyricDisplayCue::Line(self.lines[i].text.as_str()))
                .unwrap_or(LyricDisplayCue::None);
        }

        let i = cur_idx.unwrap();
        // Interlude countdown before the next vocal line after a long instrumental break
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

        // Hold current line cleanly until the next line starts
        LyricDisplayCue::Line(self.lines[i].text.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CacheKey {
    mode: LyricSourceMode,
    manual_source: LyricSource,
    title: String,
    artist: String,
    duration_bucket: u32,
}

impl CacheKey {
    fn from_request(mode: LyricSourceMode, manual_source: LyricSource, query: &TrackQuery) -> Self {
        Self {
            mode,
            manual_source: if mode == LyricSourceMode::Auto {
                LyricSource::QqMusic
            } else {
                manual_source
            },
            title: query.clean_title.to_lowercase(),
            artist: query.clean_artist.to_lowercase(),
            duration_bucket: (query.duration_secs / 2.0).round().max(0.0) as u32,
        }
    }
}

struct FetchJob {
    generation: u64,
    track_revision: u64,
    query: TrackQuery,
    mode: LyricSourceMode,
    manual_source: LyricSource,
    cancel: Arc<AtomicBool>,
}

enum WorkerMsg {
    Fetch(FetchJob),
    Clear,
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RequestSignature {
    track_revision: u64,
    mode: LyricSourceMode,
    manual_source: LyricSource,
}

pub struct LyricController {
    current: Arc<Mutex<Option<Arc<LyricTrack>>>>,
    generation: Arc<AtomicU64>,
    active_cancel: Mutex<Arc<AtomicBool>>,
    last_sig: Mutex<Option<RequestSignature>>,
    cmd_tx: Sender<WorkerMsg>,
    notify_hwnd: Arc<Mutex<isize>>,
}

impl LyricController {
    pub fn start() -> Self {
        let current = Arc::new(Mutex::new(None));
        let generation = Arc::new(AtomicU64::new(0));
        let notify_hwnd = Arc::new(Mutex::new(0isize));
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerMsg>();

        let cur_clone = Arc::clone(&current);
        let gen_clone = Arc::clone(&generation);
        let hwnd_clone = Arc::clone(&notify_hwnd);

        let _ = thread::Builder::new()
            .name("wacisland-lyrics".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                lyrics_worker_loop(cmd_rx, cur_clone, gen_clone, hwnd_clone);
            });

        Self {
            current,
            generation,
            active_cancel: Mutex::new(Arc::new(AtomicBool::new(false))),
            last_sig: Mutex::new(None),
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

    /// Cancels in-flight fetches and clears current lyrics (e.g., session ended or lyrics disabled).
    pub fn clear(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut c) = self.active_cancel.lock() {
            c.store(true, Ordering::Relaxed);
            *c = Arc::new(AtomicBool::new(false));
        }
        if let Ok(mut sig) = self.last_sig.lock() {
            *sig = None;
        }
        if let Ok(mut cur) = self.current.lock() {
            *cur = None;
        }
        let _ = self.cmd_tx.send(WorkerMsg::Clear);
    }

    /// Synchronizes lyric fetching with the latest SMTC snapshot and user config.
    /// Triggers a new fetch only when track identity or lyric source settings actually change.
    pub fn sync_media(&self, media: &MediaSnapshot, cfg: &AppConfig) {
        if !cfg.lyrics_enabled || !media.has_session {
            let had_any = self.last_sig.lock().is_ok_and(|g| g.is_some())
                || self.current.lock().is_ok_and(|g| g.is_some());
            if had_any {
                self.clear();
            }
            return;
        }

        let sig = RequestSignature {
            track_revision: media.track_revision,
            mode: cfg.lyrics_source_mode,
            manual_source: cfg.lyrics_manual_source,
        };
        {
            let Ok(mut last) = self.last_sig.lock() else {
                return;
            };
            if last.as_ref() == Some(&sig) {
                return;
            }
            *last = Some(sig);
        }

        // Cancel any previous in-flight fetch & clear stale lyrics immediately on track change!
        let next_gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut active) = self.active_cancel.lock() {
            active.store(true, Ordering::Relaxed);
            *active = Arc::clone(&cancel);
        }
        if let Ok(mut cur) = self.current.lock() {
            *cur = None;
        }

        if !is_eligible_for_lyrics(&media.app_id, &media.title, &media.artist) {
            return;
        }

        let query = build_track_query(
            &media.title,
            &media.artist,
            &media.album,
            media.duration_secs,
        );
        if query.clean_title.is_empty() {
            return;
        }

        let _ = self.cmd_tx.send(WorkerMsg::Fetch(FetchJob {
            generation: next_gen,
            track_revision: media.track_revision,
            query,
            mode: cfg.lyrics_source_mode,
            manual_source: cfg.lyrics_manual_source,
            cancel,
        }));
    }
}

impl Drop for LyricController {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Ok(c) = self.active_cancel.lock() {
            c.store(true, Ordering::Relaxed);
        }
        let _ = self.cmd_tx.send(WorkerMsg::Stop);
    }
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
    generation: Arc<AtomicU64>,
    notify_hwnd: Arc<Mutex<isize>>,
) {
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

    let mut cache: VecDeque<(CacheKey, Option<Arc<LyricTrack>>)> =
        VecDeque::with_capacity(CACHE_CAPACITY);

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

        // Brief debounce to coalesce rapid skip-next clicks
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

        if pending_job.cancel.load(Ordering::Relaxed)
            || generation.load(Ordering::SeqCst) != pending_job.generation
        {
            continue;
        }

        let cache_key = CacheKey::from_request(
            pending_job.mode,
            pending_job.manual_source,
            &pending_job.query,
        );

        // Cache hit (zero network latency!)
        if let Some(pos) = cache.iter().position(|(k, _)| k == &cache_key) {
            if let Some((_, cached)) = cache.remove(pos) {
                let retagged = cached.as_ref().map(|t| {
                    Arc::new(LyricTrack {
                        track_revision: pending_job.track_revision,
                        source: t.source,
                        score: t.score,
                        lines: t.lines.clone(),
                        duration_secs: t.duration_secs,
                    })
                });
                cache.push_front((cache_key, cached));
                if generation.load(Ordering::SeqCst) == pending_job.generation {
                    if let Ok(mut cur) = current.lock() {
                        *cur = retagged;
                    }
                    post_lyrics_updated(&notify_hwnd);
                }
                continue;
            }
        }

        let t0 = Instant::now();
        let fetched = match pending_job.mode {
            LyricSourceMode::Auto => fetch_auto_concurrent(&pending_job.query, &pending_job.cancel),
            LyricSourceMode::Manual => fetch_from_source(
                pending_job.manual_source,
                &pending_job.query,
                &pending_job.cancel,
                t0 + HARD_TIMEOUT,
            ),
        };
        let elapsed_ms = t0.elapsed().as_millis();

        if pending_job.cancel.load(Ordering::Relaxed)
            || generation.load(Ordering::SeqCst) != pending_job.generation
        {
            continue;
        }

        let result_arc = fetched.map(|m| {
            logger::info(
                "LYRICS",
                &format!(
                    "Matched '{}' - '{}' => '{}' - '{}' via {} (score={}, lines={}, {}ms)",
                    pending_job.query.clean_title,
                    pending_job.query.clean_artist,
                    m.matched_title,
                    m.matched_artist,
                    m.source.label_zh(),
                    m.score,
                    m.lines.len(),
                    elapsed_ms
                ),
            );
            Arc::new(LyricTrack {
                track_revision: pending_job.track_revision,
                source: m.source,
                score: m.score,
                lines: m.lines,
                duration_secs: m.duration_secs,
            })
        });

        if result_arc.is_none() {
            logger::info(
                "LYRICS",
                &format!(
                    "No synced lyrics for '{}' - '{}' (mode={:?}, {}ms)",
                    pending_job.query.clean_title,
                    pending_job.query.clean_artist,
                    pending_job.mode,
                    elapsed_ms
                ),
            );
        }

        // Cache successful matches (skip caching pure timeouts/misses so transient failures can recover)
        if result_arc.is_some() {
            if cache.len() >= CACHE_CAPACITY {
                cache.pop_back();
            }
            cache.push_front((cache_key, result_arc.clone()));
        }

        if generation.load(Ordering::SeqCst) == pending_job.generation {
            if let Ok(mut cur) = current.lock() {
                *cur = result_arc;
            }
            post_lyrics_updated(&notify_hwnd);
        }
    }
}

/// Concurrently queries QQ Music, NetEase, and LRCLIB, scores all returning matches,
/// prioritizes QQ Music on ties/near-ties, decides within <=900ms if >=1 source returned,
/// and enforces a strict <=2.8s hard timeout.
pub fn fetch_auto_concurrent(query: &TrackQuery, parent_cancel: &Arc<AtomicBool>) -> Option<SourceMatch> {
    let start = Instant::now();
    let fast_deadline = start + AUTO_FAST_WINDOW;
    let hard_deadline = start + HARD_TIMEOUT;

    let batch_cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<Option<SourceMatch>>();

    for source in [LyricSource::QqMusic, LyricSource::Netease, LyricSource::LrcLib] {
        let q = query.clone();
        let tx_c = tx.clone();
        let p_cancel = Arc::clone(parent_cancel);
        let b_cancel = Arc::clone(&batch_cancel);
        let _ = thread::Builder::new()
            .name("wacisland-lrc-src".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                // Mirror parent cancellation into batch cancellation when checking
                let combined_cancel = CombinedCancel {
                    parent: &p_cancel,
                    batch: &b_cancel,
                };
                let res = if combined_cancel.is_cancelled() {
                    None
                } else {
                    // Use a local AtomicBool bridged via short polling in http_request:
                    // we pass b_cancel directly and the coordinator propagates p_cancel into b_cancel.
                    fetch_from_source(source, &q, &b_cancel, hard_deadline)
                };
                let _ = tx_c.send(res);
            });
    }
    drop(tx);

    let mut completed = 0usize;
    let mut results: Vec<SourceMatch> = Vec::with_capacity(3);

    while completed < 3 {
        if parent_cancel.load(Ordering::Relaxed) {
            batch_cancel.store(true, Ordering::Relaxed);
            return None;
        }
        let now = Instant::now();
        let active_deadline = if results.is_empty() {
            hard_deadline
        } else {
            fast_deadline
        };
        if now >= active_deadline {
            break;
        }
        let wait = active_deadline.saturating_duration_since(now).min(Duration::from_millis(40));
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

    // Immediately abort any slower remaining sources so WinHTTP closes handles & threads exit fast
    batch_cancel.store(true, Ordering::Relaxed);

    pick_best_auto_match(results)
}

struct CombinedCancel<'a> {
    parent: &'a AtomicBool,
    batch: &'a AtomicBool,
}

impl CombinedCancel<'_> {
    fn is_cancelled(&self) -> bool {
        self.parent.load(Ordering::Relaxed) || self.batch.load(Ordering::Relaxed)
    }
}

pub fn pick_best_auto_match(results: Vec<SourceMatch>) -> Option<SourceMatch> {
    results.into_iter().max_by(|a, b| {
        let sa = a.score + auto_source_priority_bonus(a.source);
        let sb = b.score + auto_source_priority_bonus(b.source);
        sa.cmp(&sb)
            .then_with(|| source_tiebreak_rank(a.source).cmp(&source_tiebreak_rank(b.source)))
    })
}

// ---------------------------------------------------------------------------
// Unified Timeline Engine: Real SMTC Timeline + Virtual Stopwatch Timeline
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct RecentSlot {
    track_key: String,
    position_secs: f64,
    saved_at: Instant,
}

pub struct LyricTimeline {
    track_revision: u64,
    track_key: String,
    using_real_timeline: bool,
    /// Monotonic smoothed position for real SMTC timelines (prevents backwards jitter).
    mono_pos_secs: f64,
    mono_valid: bool,
    /// Virtual stopwatch state for players without SMTC timeline (NetEase, KuGou, etc.).
    virtual_pos_secs: f64,
    last_tick_at: Instant,
    was_playing: bool,
    /// Post-seek settle window so stale SMTC polls right after user drag don't snap back.
    seek_settle_until: Option<Instant>,
    /// 4-slot recent track ring buffer so quick session switches preserve virtual position.
    recent_slots: VecDeque<RecentSlot>,
}

impl Default for LyricTimeline {
    fn default() -> Self {
        Self::new()
    }
}

impl LyricTimeline {
    pub fn new() -> Self {
        Self {
            track_revision: 0,
            track_key: String::new(),
            using_real_timeline: false,
            mono_pos_secs: 0.0,
            mono_valid: false,
            virtual_pos_secs: 0.0,
            last_tick_at: Instant::now(),
            was_playing: false,
            seek_settle_until: None,
            recent_slots: VecDeque::with_capacity(4),
        }
    }

    /// Called immediately when the user drags the expanded progress bar in Wacisland.
    pub fn notify_user_seek(&mut self, target_secs: f64) {
        let clamped = target_secs.max(0.0);
        self.mono_pos_secs = clamped;
        self.mono_valid = true;
        self.virtual_pos_secs = clamped;
        self.last_tick_at = Instant::now();
        self.seek_settle_until = Some(Instant::now() + Duration::from_millis(1200));
    }

    /// Advances the timeline and returns the current playback position in seconds.
    pub fn advance(&mut self, media: &MediaSnapshot, track: Option<&LyricTrack>) -> f64 {
        let now = Instant::now();
        let dt = now
            .saturating_duration_since(self.last_tick_at)
            .as_secs_f64()
            .clamp(0.0, 1.0);
        self.last_tick_at = now;

        if !media.has_session {
            self.track_revision = 0;
            self.track_key.clear();
            self.mono_valid = false;
            self.virtual_pos_secs = 0.0;
            self.was_playing = false;
            return 0.0;
        }

        // Track change detection
        let mut just_changed = false;
        if media.track_revision != self.track_revision {
            just_changed = true;
            // Save outgoing virtual slot for possible quick switch-back
            if !self.track_key.is_empty() && !self.using_real_timeline {
                self.save_recent_slot(self.track_key.clone(), self.virtual_pos_secs, now);
            }

            let new_key = format!("{}\0{}\0{}", media.app_id, media.title, media.artist);
            let restored = self.take_fresh_recent_slot(&new_key, now);

            self.track_revision = media.track_revision;
            self.track_key = new_key;
            self.using_real_timeline = media.has_timeline();
            self.mono_valid = false;
            self.seek_settle_until = None;
            self.virtual_pos_secs = restored.unwrap_or(0.0);
            self.was_playing = media.is_playing;
        }

        // Case 1: SMTC provides a real timeline (best case: millisecond-accurate + seek-aware!)
        if media.has_timeline() {
            self.using_real_timeline = true;
            if let Some(until) = self.seek_settle_until {
                if now < until {
                    if media.is_playing {
                        self.mono_pos_secs =
                            (self.mono_pos_secs + dt).clamp(0.0, media.duration_secs);
                    }
                    self.was_playing = media.is_playing;
                    return self.mono_pos_secs;
                }
                self.seek_settle_until = None;
            }

            let raw = media.live_position_secs();
            if !self.mono_valid || raw >= self.mono_pos_secs || (self.mono_pos_secs - raw) > 1.0 {
                // Normal forward progress OR genuine backward seek (> 1.0s)
                self.mono_pos_secs = raw;
                self.mono_valid = true;
            }
            self.was_playing = media.is_playing;
            return self.mono_pos_secs;
        }

        // Case 2: SMTC does NOT provide a timeline (NetEase Cloud Music, KuGou, etc.)
        // Run virtual stopwatch starting from track change, bounded by fetched track/lyric duration.
        self.using_real_timeline = false;
        if !just_changed && media.is_playing && self.was_playing {
            self.virtual_pos_secs += dt;
        }
        self.was_playing = media.is_playing;

        let virtual_duration = track.and_then(|t| t.duration_secs).unwrap_or(0.0);
        if virtual_duration > 10.0 {
            if self.virtual_pos_secs >= virtual_duration + 1.0 && media.is_playing {
                // Single-track repeat wraparound
                self.virtual_pos_secs = 0.0;
            } else if self.virtual_pos_secs > virtual_duration {
                self.virtual_pos_secs = virtual_duration;
            }
        }

        self.virtual_pos_secs.max(0.0)
    }

    fn save_recent_slot(&mut self, track_key: String, position_secs: f64, now: Instant) {
        self.recent_slots.retain(|s| s.track_key != track_key);
        if self.recent_slots.len() >= 4 {
            self.recent_slots.pop_back();
        }
        self.recent_slots.push_front(RecentSlot {
            track_key,
            position_secs,
            saved_at: now,
        });
    }

    fn take_fresh_recent_slot(&mut self, track_key: &str, now: Instant) -> Option<f64> {
        let pos = self.recent_slots.iter().position(|s| {
            s.track_key == track_key && now.saturating_duration_since(s.saved_at) < Duration::from_secs(30)
        })?;
        self.recent_slots.remove(pos).map(|s| s.position_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_track(source: LyricSource, score: i32) -> SourceMatch {
        SourceMatch {
            source,
            score,
            lines: vec![
                LyricLine { time_secs: 1.0, text: "line 1".into(), explicit_interlude_after: false },
                LyricLine { time_secs: 5.0, text: "line 2".into(), explicit_interlude_after: false },
            ],
            duration_secs: Some(200.0),
            matched_title: "Song".into(),
            matched_artist: "Artist".into(),
        }
    }

    #[test]
    fn auto_mode_prefers_qq_on_tie_and_higher_score_otherwise() {
        // Tie -> QQ wins
        let picked = pick_best_auto_match(vec![
            sample_track(LyricSource::LrcLib, 85),
            sample_track(LyricSource::Netease, 85),
            sample_track(LyricSource::QqMusic, 85),
        ])
        .unwrap();
        assert_eq!(picked.source, LyricSource::QqMusic);

        // Clearly better NetEase match (+10 over QQ) -> NetEase wins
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

        // Small 0.3s backwards jitter is suppressed
        snap.position_secs = 29.7;
        assert!((tl.advance(&snap, None) - 30.0).abs() < 0.01);

        // Genuine 5s seek-back is accepted immediately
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

        // Pause freezes position
        snap.is_playing = false;
        tl.last_tick_at -= Duration::from_millis(500);
        let p2 = tl.advance(&snap, None);
        assert!((p2 - p1).abs() < 0.001);
    }

    #[test]
    fn binary_search_respects_delay_offset() {
        let track = LyricTrack {
            track_revision: 1,
            source: LyricSource::QqMusic,
            score: 90,
            lines: vec![
                LyricLine { time_secs: 10.0, text: "A".into(), explicit_interlude_after: false },
                LyricLine { time_secs: 20.0, text: "B".into(), explicit_interlude_after: false },
                LyricLine { time_secs: 30.0, text: "C".into(), explicit_interlude_after: false },
            ],
            duration_secs: Some(200.0),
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
            source: LyricSource::QqMusic,
            score: 100,
            lines: vec![
                LyricLine { time_secs: 0.0, text: "晴天 - 周杰伦".into(), explicit_interlude_after: false },
                LyricLine { time_secs: 28.0, text: "故事的小黄花".into(), explicit_interlude_after: false },
                LyricLine { time_secs: 33.0, text: "从出生那年就飘着".into(), explicit_interlude_after: false },
                LyricLine { time_secs: 50.0, text: "刮风这天我试过握着你手".into(), explicit_interlude_after: false },
            ],
            duration_secs: Some(269.0),
        };
        // Early intro shows credit line; final 3.2s triggers KTV countdown
        assert_eq!(track.display_cue_at(10.0), LyricDisplayCue::Line("晴天 - 周杰伦"));
        assert!(matches!(track.display_cue_at(25.5), LyricDisplayCue::Countdown { remaining_secs } if (remaining_secs - 2.5).abs() < 0.01));
        // Normal singing gap (5s < 10.5s): holds current line all the way until next line arrives
        assert_eq!(track.display_cue_at(28.0), LyricDisplayCue::Line("故事的小黄花"));
        assert_eq!(track.display_cue_at(32.9), LyricDisplayCue::Line("故事的小黄花"));
        // Interlude gap (17s >= 10.5s): holds last sung line until 3.2s before chorus, then countdown
        assert_eq!(track.display_cue_at(45.0), LyricDisplayCue::Line("从出生那年就飘着"));
        assert!(matches!(track.display_cue_at(48.0), LyricDisplayCue::Countdown { remaining_secs } if (remaining_secs - 2.0).abs() < 0.01));
        assert_eq!(track.display_cue_at(50.0), LyricDisplayCue::Line("刮风这天我试过握着你手"));
    }

    #[test]
    #[ignore = "live network check against QQ Music, NetEase, and LRCLIB"]
    fn live_three_sources_and_auto_latency_under_1s() {
        let cancel = Arc::new(AtomicBool::new(false));

        // Track 1: present across all 3 platforms (QQ Music, NetEase, LRCLIB)
        let q_all = build_track_query("十年", "陈奕迅", "黑白灰", 205.0);
        for src in [LyricSource::QqMusic, LyricSource::Netease, LyricSource::LrcLib] {
            let t0 = Instant::now();
            let res = fetch_from_source(src, &q_all, &cancel, t0 + HARD_TIMEOUT);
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

        // Auto concurrent mode on Track 1 (all 3 sources in parallel, fast decision <= 1000ms)
        let t0 = Instant::now();
        let auto = fetch_auto_concurrent(&q_all, &cancel).expect("auto concurrent match");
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

        // Track 2: Jay Chou (NetEase has only covers -> must reject covers; QQ wins fast < 1s)
        let q_jay = build_track_query("晴天", "周杰伦", "叶惠美", 269.0);
        let t1 = Instant::now();
        let auto_jay = fetch_auto_concurrent(&q_jay, &cancel).expect("auto jay match");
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
