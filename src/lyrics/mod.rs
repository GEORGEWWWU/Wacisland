pub mod http;
pub mod lrc;
pub mod scoring;
pub mod sources;

use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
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
use crate::lyrics::lrc::{has_word_by_word_data, is_credit_line, LyricLine};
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

/// Consecutive word-by-word fetch misses before auto-disabling WBW until next restart.
const WBW_CIRCUIT_BREAKER_THRESHOLD: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LyricDisplayCue<'a> {
    None,
    Line {
        text: &'a str,
        /// Optional Karaoke scan cursor `(utf16_start, utf16_end, frac_in_word)` when word-by-word data exists.
        karaoke_scan: Option<(usize, usize, f32)>,
    },
    /// KTV-style 3-dot countdown before intro or interlude vocal entry.
    Countdown { remaining_secs: f32 },
}

/// Maximum number of concurrent SMTC sessions tracked for multi-session timeline keep-alive.
const MAX_TRACKED_SESSIONS: usize = 8;
/// Grace window before evicting a vanished SMTC session (absorbs transient WinRT hiccups).
const SESSION_EVICT_GRACE: Duration = Duration::from_secs(3);

/// Canonical per-session track identity key used to prevent cross-track / cross-session residue.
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
    /// - Computes crisp per-word Karaoke scan progress when `allow_wbw` is true and word timings exist.
    pub fn display_cue_at(&self, effective_secs: f64, allow_wbw: bool) -> LyricDisplayCue<'_> {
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
                .map(|i| LyricDisplayCue::Line {
                    text: self.lines[i].text.as_str(),
                    karaoke_scan: if allow_wbw {
                        self.lines[i].karaoke_scan_at(effective_secs)
                    } else {
                        None
                    },
                })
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

        // End-of-song residue guard: once playback reaches the end of the track past the final
        // lyric line, clear the finished song's last line instead of leaving it stuck on screen.
        if i + 1 == self.lines.len() {
            if let Some(dur) = self.duration_secs {
                if dur > 10.0
                    && effective_secs >= (dur - 0.35).max(0.0)
                    && effective_secs >= self.lines[i].time_secs + 4.0
                {
                    return LyricDisplayCue::None;
                }
            }
        }

        // Hold current line cleanly until the next line starts
        LyricDisplayCue::Line {
            text: self.lines[i].text.as_str(),
            karaoke_scan: if allow_wbw {
                self.lines[i].karaoke_scan_at(effective_secs)
            } else {
                None
            },
        }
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
        Self {
            mode,
            manual_source: if mode == LyricSourceMode::Auto {
                LyricSource::QqMusic
            } else {
                manual_source
            },
            want_wbw,
            title: query.clean_title.to_lowercase(),
            artist: query.clean_artist.to_lowercase(),
            duration_bucket: (query.duration_secs / 2.0).round().max(0.0) as u32,
        }
    }
}

struct FetchJob {
    generation: u64,
    track_revision: u64,
    track_key: String,
    query: TrackQuery,
    mode: LyricSourceMode,
    manual_source: LyricSource,
    want_wbw: bool,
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
    track_key: String,
    mode: LyricSourceMode,
    manual_source: LyricSource,
    want_wbw: bool,
}

type SharedLyricCache = Arc<Mutex<VecDeque<(CacheKey, Arc<LyricTrack>)>>>;

pub struct LyricController {
    current: Arc<Mutex<Option<Arc<LyricTrack>>>>,
    cache: SharedLyricCache,
    generation: Arc<AtomicU64>,
    wbw_failures: Arc<AtomicU32>,
    wbw_circuit_open: Arc<AtomicBool>,
    active_cancel: Mutex<Arc<AtomicBool>>,
    last_sig: Mutex<Option<RequestSignature>>,
    cmd_tx: Sender<WorkerMsg>,
    notify_hwnd: Arc<Mutex<isize>>,
}

impl LyricController {
    pub fn start() -> Self {
        let current = Arc::new(Mutex::new(None));
        let cache: SharedLyricCache = Arc::new(Mutex::new(VecDeque::with_capacity(CACHE_CAPACITY)));
        let generation = Arc::new(AtomicU64::new(0));
        let wbw_failures = Arc::new(AtomicU32::new(0));
        let wbw_circuit_open = Arc::new(AtomicBool::new(false));
        let notify_hwnd = Arc::new(Mutex::new(0isize));
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerMsg>();

        let cur_clone = Arc::clone(&current);
        let cache_clone = Arc::clone(&cache);
        let gen_clone = Arc::clone(&generation);
        let fail_clone = Arc::clone(&wbw_failures);
        let open_clone = Arc::clone(&wbw_circuit_open);
        let hwnd_clone = Arc::clone(&notify_hwnd);

        let _ = thread::Builder::new()
            .name("wacisland-lyrics".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                lyrics_worker_loop(
                    cmd_rx,
                    cur_clone,
                    cache_clone,
                    gen_clone,
                    fail_clone,
                    open_clone,
                    hwnd_clone,
                );
            });

        Self {
            current,
            cache,
            generation,
            wbw_failures,
            wbw_circuit_open,
            active_cancel: Mutex::new(Arc::new(AtomicBool::new(false))),
            last_sig: Mutex::new(None),
            cmd_tx,
            notify_hwnd,
        }
    }

    pub fn is_wbw_auto_disabled(&self) -> bool {
        self.wbw_circuit_open.load(Ordering::Relaxed)
    }

    /// Resets the runtime word-by-word circuit breaker (e.g. when user manually toggles the switch).
    pub fn reset_wbw_circuit(&self) {
        self.wbw_failures.store(0, Ordering::Relaxed);
        self.wbw_circuit_open.store(false, Ordering::Relaxed);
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
        let _ = self.cmd_tx.send(WorkerMsg::Clear);
    }

    /// Synchronizes lyric fetching with the latest SMTC snapshot and user config.
    /// Serves cached tracks synchronously in 0ms (zero flash on multi-session switch-back),
    /// and atomically clears stale lyrics on cache miss or ineligible tracks.
    pub fn sync_media(&self, media: &MediaSnapshot, cfg: &AppConfig) {
        if !cfg.lyrics_enabled || !media.has_session {
            let had_any = self.last_sig.lock().is_ok_and(|g| g.is_some())
                || self.current.lock().is_ok_and(|g| g.is_some());
            if had_any {
                self.clear();
            }
            return;
        }

        let track_key = make_track_key(&media.app_id, &media.title, &media.artist);
        // If the user explicitly toggled word-by-word OFF and then back ON, reset the runtime breaker
        if cfg.word_by_word_lyrics
            && self.is_wbw_auto_disabled()
            && self.last_sig.lock().is_ok_and(|g| {
                g.as_ref().is_some_and(|prev| !prev.want_wbw && prev.track_key == track_key)
            })
        {
            self.reset_wbw_circuit();
        }
        let want_wbw = cfg.word_by_word_lyrics && !self.is_wbw_auto_disabled();
        let sig = RequestSignature {
            track_revision: media.track_revision,
            track_key: track_key.clone(),
            mode: cfg.lyrics_source_mode,
            manual_source: cfg.lyrics_manual_source,
            want_wbw,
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

        // Cancel any previous in-flight fetch; bump generation under `current` lock so a
        // finishing background worker can NEVER race past us and write stale lyrics!
        let next_gen = if let Ok(mut cur) = self.current.lock() {
            let g = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
            *cur = None;
            g
        } else {
            self.generation.fetch_add(1, Ordering::SeqCst) + 1
        };
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut active) = self.active_cancel.lock() {
            active.store(true, Ordering::Relaxed);
            *active = Arc::clone(&cancel);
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

        // 0ms synchronous LRU cache lookup: instant keep-alive when switching back to a
        // previously fetched session (eliminates 60ms blank flash & unnecessary worker hops).
        let cache_key = CacheKey::from_request(
            cfg.lyrics_source_mode,
            cfg.lyrics_manual_source,
            want_wbw,
            &query,
        );
        if let Ok(mut cache) = self.cache.lock() {
            if let Some(pos) = cache.iter().position(|(k, _)| k == &cache_key) {
                if let Some((_, cached)) = cache.remove(pos) {
                    let retagged = Arc::new(LyricTrack {
                        track_revision: media.track_revision,
                        track_key: track_key.clone(),
                        source: cached.source,
                        score: cached.score,
                        lines: cached.lines.clone(),
                        duration_secs: cached.duration_secs,
                    });
                    cache.push_front((cache_key, cached));
                    if let Ok(mut cur) = self.current.lock() {
                        if self.generation.load(Ordering::SeqCst) == next_gen {
                            *cur = Some(retagged);
                        }
                    }
                    return;
                }
            }
        }

        let _ = self.cmd_tx.send(WorkerMsg::Fetch(FetchJob {
            generation: next_gen,
            track_revision: media.track_revision,
            track_key,
            query,
            mode: cfg.lyrics_source_mode,
            manual_source: cfg.lyrics_manual_source,
            want_wbw,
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
    shared_cache: SharedLyricCache,
    generation: Arc<AtomicU64>,
    wbw_failures: Arc<AtomicU32>,
    wbw_circuit_open: Arc<AtomicBool>,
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
            pending_job.want_wbw,
            &pending_job.query,
        );

        // Cache hit (zero network latency!)
        let cached_hit = if let Ok(mut cache) = shared_cache.lock() {
            if let Some(pos) = cache.iter().position(|(k, _)| k == &cache_key) {
                cache.remove(pos).map(|(_, cached)| {
                    let retagged = Arc::new(LyricTrack {
                        track_revision: pending_job.track_revision,
                        track_key: pending_job.track_key.clone(),
                        source: cached.source,
                        score: cached.score,
                        lines: cached.lines.clone(),
                        duration_secs: cached.duration_secs,
                    });
                    cache.push_front((cache_key.clone(), cached));
                    retagged
                })
            } else {
                None
            }
        } else {
            None
        };
        if let Some(retagged) = cached_hit {
            let committed = if let Ok(mut cur) = current.lock() {
                if generation.load(Ordering::SeqCst) == pending_job.generation {
                    *cur = Some(retagged);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if committed {
                post_lyrics_updated(&notify_hwnd);
            }
            continue;
        }

        let t0 = Instant::now();
        let mut fetched = match pending_job.mode {
            LyricSourceMode::Auto => fetch_auto_concurrent(
                &pending_job.query,
                pending_job.want_wbw,
                &pending_job.cancel,
            ),
            LyricSourceMode::Manual => fetch_from_source(
                pending_job.manual_source,
                &pending_job.query,
                pending_job.want_wbw,
                &pending_job.cancel,
                t0 + HARD_TIMEOUT,
            ),
        };
        // One-time lightweight retry after 750ms if transient network/rate-limit rejection occurred.
        // Polls `cancel` / `generation` without consuming `rx` so incoming track changes are never dropped.
        if fetched.is_none()
            && !pending_job.cancel.load(Ordering::Relaxed)
            && generation.load(Ordering::SeqCst) == pending_job.generation
        {
            let retry_at = Instant::now() + Duration::from_millis(750);
            while Instant::now() < retry_at {
                if pending_job.cancel.load(Ordering::Relaxed)
                    || generation.load(Ordering::SeqCst) != pending_job.generation
                {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            if !pending_job.cancel.load(Ordering::Relaxed)
                && generation.load(Ordering::SeqCst) == pending_job.generation
            {
                let t_retry = Instant::now();
                fetched = match pending_job.mode {
                    LyricSourceMode::Auto => fetch_auto_concurrent(
                        &pending_job.query,
                        pending_job.want_wbw,
                        &pending_job.cancel,
                    ),
                    LyricSourceMode::Manual => fetch_from_source(
                        pending_job.manual_source,
                        &pending_job.query,
                        pending_job.want_wbw,
                        &pending_job.cancel,
                        t_retry + HARD_TIMEOUT,
                    ),
                };
            }
        }
        let elapsed_ms = t0.elapsed().as_millis();

        if pending_job.cancel.load(Ordering::Relaxed)
            || generation.load(Ordering::SeqCst) != pending_job.generation
        {
            continue;
        }

        // Update runtime word-by-word stability circuit breaker (only on WBW-capable sources)
        let wbw_capable_mode = pending_job.mode == LyricSourceMode::Auto
            || matches!(
                pending_job.manual_source,
                LyricSource::QqMusic | LyricSource::Netease
            );
        if pending_job.want_wbw && wbw_capable_mode {
            let got_wbw = fetched
                .as_ref()
                .is_some_and(|m| has_word_by_word_data(&m.lines));
            if got_wbw {
                wbw_failures.store(0, Ordering::Relaxed);
            } else {
                let count = wbw_failures.fetch_add(1, Ordering::Relaxed) + 1;
                if count >= WBW_CIRCUIT_BREAKER_THRESHOLD {
                    if !wbw_circuit_open.swap(true, Ordering::Relaxed) {
                        logger::warn(
                            "LYRICS",
                            "Word-by-word lyrics unavailable for 5 consecutive tracks; auto-disabled until next restart",
                        );
                    }
                }
            }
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
                track_key: pending_job.track_key.clone(),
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
        if let Some(ref arc) = result_arc {
            if let Ok(mut cache) = shared_cache.lock() {
                cache.retain(|(k, _)| k != &cache_key);
                if cache.len() >= CACHE_CAPACITY {
                    cache.pop_back();
                }
                cache.push_front((cache_key, Arc::clone(arc)));
            }
        }

        // Check generation INSIDE `current.lock()` so a stale worker can NEVER overwrite a newer track!
        let committed = if let Ok(mut cur) = current.lock() {
            if generation.load(Ordering::SeqCst) == pending_job.generation {
                *cur = result_arc;
                true
            } else {
                false
            }
        } else {
            false
        };
        if committed {
            post_lyrics_updated(&notify_hwnd);
        }
    }
}

/// Concurrently queries QQ Music, NetEase, and LRCLIB, scores all returning matches,
/// prioritizes QQ Music on ties/near-ties, decides within <=900ms if >=1 source returned,
/// and enforces a strict <=2.8s hard timeout.
pub fn fetch_auto_concurrent(
    query: &TrackQuery,
    want_wbw: bool,
    parent_cancel: &Arc<AtomicBool>,
) -> Option<SourceMatch> {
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
                    fetch_from_source(source, &q, want_wbw, &b_cancel, hard_deadline)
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
// Multi-Session Unified Timeline Engine: Real SMTC Timeline + Virtual Keep-Alive
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct SessionTimelineState {
    app_id: String,
    track_key: String,
    using_real_timeline: bool,
    /// Monotonic smoothed position for real SMTC timelines (prevents backwards jitter).
    mono_pos_secs: f64,
    mono_valid: bool,
    /// Virtual stopwatch state for players without SMTC timeline (NetEase, KuGou, etc.).
    virtual_pos_secs: f64,
    virtual_duration_secs: f64,
    was_playing: bool,
    /// Post-seek settle window so stale SMTC polls right after user drag don't snap back.
    seek_settle_until: Option<Instant>,
    last_seen_at: Instant,
}

impl SessionTimelineState {
    fn new(app_id: String, track_key: String, using_real_timeline: bool, is_playing: bool, now: Instant) -> Self {
        Self {
            app_id,
            track_key,
            using_real_timeline,
            mono_pos_secs: 0.0,
            mono_valid: false,
            virtual_pos_secs: 0.0,
            virtual_duration_secs: 0.0,
            was_playing: is_playing,
            seek_settle_until: None,
            last_seen_at: now,
        }
    }

    fn apply_virtual_bounds(&mut self, is_playing: bool) {
        if self.virtual_duration_secs > 10.0 {
            if self.virtual_pos_secs >= self.virtual_duration_secs + 1.0 && is_playing {
                // Single-track repeat wraparound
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
    /// Per-session timeline states kept alive across multi-session switches (bounded to 8).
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

    /// Called immediately when the user drags the expanded progress bar in Wacisland.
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
        }
        self.last_tick_at = now;
    }

    /// Advances the active session AND all background sessions in `media.available_sessions`,
    /// returning the active session's current playback position in seconds.
    pub fn advance(&mut self, media: &MediaSnapshot, track: Option<&LyricTrack>) -> f64 {
        self.advance_at(media, track, Instant::now())
    }

    fn advance_at(&mut self, media: &MediaSnapshot, track: Option<&LyricTrack>, now: Instant) -> f64 {
        let dt = now
            .saturating_duration_since(self.last_tick_at)
            .as_secs_f64()
            .clamp(0.0, 3600.0);
        self.last_tick_at = now;

        // 1) Multi-session keep-alive: keep background virtual sessions ticking if playing,
        //    frozen if paused, and invalidate background real-timeline monotonic clamps so
        //    switching back syncs immediately to fresh SMTC position.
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

        // 2) Evict closed sessions (zero stale residue when a player is closed & reopened).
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

        // 3) Active session lookup / switch detection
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
            s.using_real_timeline = media.has_timeline();
            s.mono_valid = false;
            s.seek_settle_until = None;
            s.virtual_pos_secs = 0.0;
            s.virtual_duration_secs = 0.0;
            s.was_playing = media.is_playing;
        } else if switched_session && media.has_timeline() {
            // Re-entering a real-timeline session: accept fresh SMTC position immediately
            s.mono_valid = false;
            s.seek_settle_until = None;
        }

        if let Some(dur) = track.and_then(|t| t.duration_secs) {
            if dur > 10.0 {
                s.virtual_duration_secs = dur;
            }
        }

        // Case 1: SMTC provides a real timeline (millisecond-accurate + seek-aware)
        if media.has_timeline() {
            s.using_real_timeline = true;
            if let Some(until) = s.seek_settle_until {
                if now < until {
                    if media.is_playing {
                        s.mono_pos_secs =
                            (s.mono_pos_secs + dt.min(1.0)).clamp(0.0, media.duration_secs);
                    }
                    s.was_playing = media.is_playing;
                    return s.mono_pos_secs;
                }
                s.seek_settle_until = None;
            }

            let raw = media.live_position_secs();
            if !s.mono_valid || raw >= s.mono_pos_secs || (s.mono_pos_secs - raw) > 1.0 {
                s.mono_pos_secs = raw;
                s.mono_valid = true;
            }
            s.was_playing = media.is_playing;
            return s.mono_pos_secs;
        }

        // Case 2: SMTC does NOT provide a timeline (NetEase Cloud Music, KuGou, etc.)
        s.using_real_timeline = false;
        if !just_changed_track && media.is_playing && s.was_playing {
            s.virtual_pos_secs += dt;
        }
        s.was_playing = media.is_playing;
        s.apply_virtual_bounds(media.is_playing);
        s.virtual_pos_secs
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
                LyricLine { time_secs: 1.0, text: "line 1".into(), explicit_interlude_after: false, words: Vec::new() },
                LyricLine { time_secs: 5.0, text: "line 2".into(), explicit_interlude_after: false, words: Vec::new() },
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
            track_key: make_track_key("qqmusic.exe", "Song", "Artist"),
            source: LyricSource::QqMusic,
            score: 90,
            lines: vec![
                LyricLine { time_secs: 10.0, text: "A".into(), explicit_interlude_after: false, words: Vec::new() },
                LyricLine { time_secs: 20.0, text: "B".into(), explicit_interlude_after: false, words: Vec::new() },
                LyricLine { time_secs: 30.0, text: "C".into(), explicit_interlude_after: false, words: Vec::new() },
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
            track_key: make_track_key("qqmusic.exe", "晴天", "周杰伦"),
            source: LyricSource::QqMusic,
            score: 100,
            lines: vec![
                LyricLine { time_secs: 0.0, text: "晴天 - 周杰伦".into(), explicit_interlude_after: false, words: Vec::new() },
                LyricLine { time_secs: 28.0, text: "故事的小黄花".into(), explicit_interlude_after: false, words: Vec::new() },
                LyricLine { time_secs: 33.0, text: "从出生那年就飘着".into(), explicit_interlude_after: false, words: Vec::new() },
                LyricLine { time_secs: 50.0, text: "刮风这天我试过握着你手".into(), explicit_interlude_after: false, words: Vec::new() },
            ],
            duration_secs: Some(269.0),
        };
        // Early intro shows credit line; final 3.2s triggers KTV countdown
        assert_eq!(track.display_cue_at(10.0, true), LyricDisplayCue::Line { text: "晴天 - 周杰伦", karaoke_scan: None });
        assert!(matches!(track.display_cue_at(25.5, true), LyricDisplayCue::Countdown { remaining_secs } if (remaining_secs - 2.5).abs() < 0.01));
        // Normal singing gap (5s < 10.5s): holds current line all the way until next line arrives
        assert_eq!(track.display_cue_at(28.0, true), LyricDisplayCue::Line { text: "故事的小黄花", karaoke_scan: None });
        assert_eq!(track.display_cue_at(32.9, true), LyricDisplayCue::Line { text: "故事的小黄花", karaoke_scan: None });
        // Interlude gap (17s >= 10.5s): holds last sung line until 3.2s before chorus, then countdown
        assert_eq!(track.display_cue_at(45.0, true), LyricDisplayCue::Line { text: "从出生那年就飘着", karaoke_scan: None });
        assert!(matches!(track.display_cue_at(48.0, true), LyricDisplayCue::Countdown { remaining_secs } if (remaining_secs - 2.0).abs() < 0.01));
        assert_eq!(track.display_cue_at(50.0, true), LyricDisplayCue::Line { text: "刮风这天我试过握着你手", karaoke_scan: None });
        // End-of-song outro residue guard: clears final lyric once track reaches end
        assert_eq!(track.display_cue_at(268.8, true), LyricDisplayCue::None);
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

        // 1) NetEase (no SMTC timeline) starts playing Song A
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

        // Advance 10s on NetEase -> 10.0s
        let t1 = t0 + Duration::from_secs(10);
        assert!((tl.advance_at(&s1, None, t1) - 10.0).abs() < 0.01);

        // 2) Switch to Edge for 15s while NetEase KEEPS PLAYING in background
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

        // 3) NetEase pauses in background for 60s (far beyond old 30s timeout!)
        let t3 = t2 + Duration::from_secs(60);
        let _ = tl.advance_at(&edge_snap(false), None, t3);

        // 4) Switch BACK to NetEase (same Song A): position MUST be preserved at ~25.0s (10 + 15), NOT 0!
        let s_back = netease_snap(false, 3, "Song A", vec![netease_entry(false), edge_entry(true)]);
        let pos_back = tl.advance_at(&s_back, None, t3);
        assert!((pos_back - 25.0).abs() < 0.05, "expected ~25.0s, got {pos_back}");

        // 5) Track changes on NetEase to Song B -> immediately resets to 0.0 (zero residue!)
        let s_next = netease_snap(true, 4, "Song B", vec![netease_entry(true)]);
        assert_eq!(tl.advance_at(&s_next, None, t3 + Duration::from_millis(50)), 0.0);

        // 6) All sessions close -> internal session table evicted completely
        let empty = MediaSnapshot::default();
        assert_eq!(tl.advance_at(&empty, None, t3 + Duration::from_secs(5)), 0.0);
        assert!(tl.sessions.is_empty());
    }

    #[test]
    #[ignore = "live network check against QQ Music, NetEase, and LRCLIB"]
    fn live_three_sources_and_auto_latency_under_1s() {
        let cancel = Arc::new(AtomicBool::new(false));

        // Track 1: present across all 3 platforms (QQ Music, NetEase, LRCLIB)
        let q_all = build_track_query("十年", "陈奕迅", "黑白灰", 205.0);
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

        // Auto concurrent mode on Track 1 (all 3 sources in parallel, fast decision <= 1000ms)
        let t0 = Instant::now();
        let auto = fetch_auto_concurrent(&q_all, true, &cancel).expect("auto concurrent match");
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
        let auto_jay = fetch_auto_concurrent(&q_jay, true, &cancel).expect("auto jay match");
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
