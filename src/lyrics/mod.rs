pub mod http;
pub mod lrc;
pub mod scoring;
pub mod sources;

use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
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
    auto_source_priority_bonus, build_track_query_for_app, is_browser_non_song_duration,
    is_eligible_for_lyrics_with_duration, source_tiebreak_rank, TrackQuery,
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

pub const COUNTDOWN_WINDOW_SECS: f64 = 3.2;
const INTRO_MIN_LEAD_SECS: f64 = 3.5;
const INTERLUDE_MIN_GAP_SECS: f64 = 10.5;

const WBW_CIRCUIT_BREAKER_THRESHOLD: u32 = 5;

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
    pub lines: Vec<LyricLine>,
    pub duration_secs: Option<f64>,
}

impl LyricTrack {
    pub fn line_index_at(&self, effective_secs: f64) -> Option<usize> {
        if self.lines.is_empty() || effective_secs < self.lines[0].time_secs {
            return None;
        }
        let idx = self
            .lines
            .partition_point(|l| l.time_secs <= effective_secs);
        idx.checked_sub(1)
    }

    #[allow(dead_code)]
    pub fn display_cue_at(&self, effective_secs: f64, allow_wbw: bool) -> LyricDisplayCue<'_> {
        self.display_cue_at_with_options(effective_secs, 0.0, allow_wbw, false)
    }

    #[allow(dead_code)]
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
        let effective_secs = raw_pos_secs + offset;

        let first_vocal_idx = self
            .lines
            .iter()
            .position(|l| !is_credit_line(&l.text))
            .unwrap_or(0);
        let cur_idx = self.line_index_at(effective_secs);

        if cur_idx.is_none_or(|i| i < first_vocal_idx) {
            let vocal_time = self.lines[first_vocal_idx].time_secs;
            let rem = vocal_time - effective_secs;
            if vocal_time >= INTRO_MIN_LEAD_SECS && rem > 0.0 && rem <= COUNTDOWN_WINDOW_SECS {
                return LyricDisplayCue::Countdown {
                    remaining_secs: rem as f32,
                };
            }
            return cur_idx
                .map(|i| {
                    let (secondary, secondary_is_translation) =
                        self.resolve_secondary(i, allow_dual);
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
                })
                .unwrap_or(LyricDisplayCue::None);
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
            title: query.cache_title_key().to_string(),
            artist: query.cache_artist_key().to_string(),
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

pub struct LyricController {
    current: Arc<Mutex<Option<Arc<LyricTrack>>>>,
    cache: SharedLyricCache,
    neg_cache: SharedNegativeCache,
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
        let neg_cache: SharedNegativeCache =
            Arc::new(Mutex::new(VecDeque::with_capacity(NEGATIVE_CACHE_CAPACITY)));
        let generation = Arc::new(AtomicU64::new(0));
        let wbw_failures = Arc::new(AtomicU32::new(0));
        let wbw_circuit_open = Arc::new(AtomicBool::new(false));
        let notify_hwnd = Arc::new(Mutex::new(0isize));
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerMsg>();

        let cur_clone = Arc::clone(&current);
        let cache_clone = Arc::clone(&cache);
        let neg_clone = Arc::clone(&neg_cache);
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
                    neg_clone,
                    gen_clone,
                    fail_clone,
                    open_clone,
                    hwnd_clone,
                );
            });

        Self {
            current,
            cache,
            neg_cache,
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
        if cfg.word_by_word_lyrics
            && self.is_wbw_auto_disabled()
            && self.last_sig.lock().is_ok_and(|g| {
                g.as_ref().is_some_and(|prev| !prev.want_wbw && prev.track_key == track_key)
            })
        {
            self.reset_wbw_circuit();
        }
        let want_wbw = cfg.word_by_word_lyrics && !self.is_wbw_auto_disabled();
        let browser_duration_blocked =
            is_browser_non_song_duration(&media.app_id, media.duration_secs);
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

        if !is_eligible_for_lyrics_with_duration(
            &media.app_id,
            &media.title,
            &media.artist,
            media.duration_secs,
        ) {
            return;
        }

        let query = build_track_query_for_app(
            &media.app_id,
            &media.title,
            &media.artist,
            &media.album,
            media.duration_secs,
        );
        if query.clean_title.is_empty() {
            return;
        }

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

        if let Ok(mut neg) = self.neg_cache.lock() {
            if negative_cache_contains(&mut neg, &cache_key, Instant::now()) {
                return;
            }
        }

        let _ = self.cmd_tx.send(WorkerMsg::Fetch(Box::new(FetchJob {
            generation: next_gen,
            track_revision: media.track_revision,
            track_key,
            query,
            mode: cfg.lyrics_source_mode,
            manual_source: cfg.lyrics_manual_source,
            want_wbw,
            cancel,
        })));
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
    shared_neg_cache: SharedNegativeCache,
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

        if let Ok(mut neg) = shared_neg_cache.lock() {
            if negative_cache_contains(&mut neg, &cache_key, Instant::now()) {
                continue;
            }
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
        if fetched.is_none()
            && !pending_job.query.is_browser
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

        let wbw_capable_mode = pending_job.mode == LyricSourceMode::Auto
            || matches!(
                pending_job.manual_source,
                LyricSource::QqMusic | LyricSource::Netease
            );
        if pending_job.want_wbw
            && wbw_capable_mode
            && (!pending_job.query.is_browser || fetched.is_some())
        {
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
                    "Matched '{}' - '{}' => '{}' - '{}' via {} (score={}, lines={}, browser={}, {}ms)",
                    pending_job.query.clean_title,
                    pending_job.query.clean_artist,
                    m.matched_title,
                    m.matched_artist,
                    m.source.label_zh(),
                    m.score,
                    m.lines.len(),
                    pending_job.query.is_browser,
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

        if let Some(ref arc) = result_arc {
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
        } else if let Ok(mut neg) = shared_neg_cache.lock() {
            negative_cache_insert(&mut neg, cache_key, Instant::now());
        }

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

pub fn fetch_auto_concurrent(
    query: &TrackQuery,
    want_wbw: bool,
    parent_cancel: &Arc<AtomicBool>,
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
    );
    if !primary_results.is_empty() {
        return pick_best_auto_match(primary_results);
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
    query: &TrackQuery,
    want_wbw: bool,
    parent_cancel: &Arc<AtomicBool>,
    fast_window: Duration,
    stage_deadline: Instant,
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
        let q = query.clone();
        let tx_c = tx.clone();
        let p_cancel = Arc::clone(parent_cancel);
        let b_cancel = Arc::clone(&batch_cancel);
        let spawn_res = thread::Builder::new()
            .name("wacisland-lrc-src".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let _slot = slot;
                let combined_cancel = CombinedCancel {
                    parent: &p_cancel,
                    batch: &b_cancel,
                };
                let res = if combined_cancel.is_cancelled() {
                    None
                } else {
                    fetch_from_source(source, &q, want_wbw, &b_cancel, stage_deadline)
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

#[derive(Debug, Clone)]
struct SessionTimelineState {
    app_id: String,
    track_key: String,
    using_real_timeline: bool,
    mono_pos_secs: f64,
    mono_valid: bool,
    virtual_pos_secs: f64,
    virtual_duration_secs: f64,
    was_playing: bool,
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
        }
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
            s.mono_valid = false;
            s.seek_settle_until = None;
        }

        if let Some(dur) = track.and_then(|t| t.duration_secs) {
            if dur > 10.0 {
                s.virtual_duration_secs = dur;
            }
        }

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
    use crate::lyrics::scoring::build_track_query;

    fn sample_track(source: LyricSource, score: i32) -> SourceMatch {
        SourceMatch {
            source,
            score,
            lines: vec![
                LyricLine { time_secs: 1.0, text: "line 1".into(), explicit_interlude_after: false, words: Vec::new(), translation: None },
                LyricLine { time_secs: 5.0, text: "line 2".into(), explicit_interlude_after: false, words: Vec::new(), translation: None },
            ],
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
            lines: vec![
                LyricLine { time_secs: 10.0, text: "A".into(), explicit_interlude_after: false, words: Vec::new(), translation: None },
                LyricLine { time_secs: 20.0, text: "B".into(), explicit_interlude_after: false, words: Vec::new(), translation: None },
                LyricLine { time_secs: 30.0, text: "C".into(), explicit_interlude_after: false, words: Vec::new(), translation: None },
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
                LyricLine { time_secs: 0.0, text: "晴天 - 周杰伦".into(), explicit_interlude_after: false, words: Vec::new(), translation: None },
                LyricLine { time_secs: 28.0, text: "故事的小黄花".into(), explicit_interlude_after: false, words: Vec::new(), translation: None },
                LyricLine { time_secs: 33.0, text: "从出生那年就飘着".into(), explicit_interlude_after: false, words: Vec::new(), translation: None },
                LyricLine { time_secs: 50.0, text: "刮风这天我试过握着你手".into(), explicit_interlude_after: false, words: Vec::new(), translation: None },
            ],
            duration_secs: Some(269.0),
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
            lines: vec![
                LyricLine { time_secs: 0.0, text: "起唱第一句".into(), explicit_interlude_after: false, words: Vec::new(), translation: None },
                LyricLine { time_secs: 180.0, text: "最後一句歌詞".into(), explicit_interlude_after: false, words: Vec::new(), translation: None },
            ],
            duration_secs: Some(200.0),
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

    #[test]
    #[ignore = "live network check against QQ Music, NetEase, and LRCLIB"]
    fn live_three_sources_and_auto_latency_under_1s() {
        let cancel = Arc::new(AtomicBool::new(false));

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
