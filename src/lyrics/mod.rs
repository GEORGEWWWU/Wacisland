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

/// Auto-mode fast decision budget (< 1.0s) when >= 1 source already returned synced lyrics.
const AUTO_FAST_WINDOW: Duration = Duration::from_millis(900);
/// 階段 1（QQ / 網易雲 / LRCLIB）最高等待時間，超時仍無結果才切入酷狗／酷我補救。
const AUTO_PRIMARY_TIMEOUT: Duration = Duration::from_millis(2400);
/// 階段 2（酷狗 / 酷我）快速收斂視窗。
const AUTO_FALLBACK_FAST_WINDOW: Duration = Duration::from_millis(450);
/// Strict hard timeout (<= 4.5s) so slow/blocked sources never stall matching.
const HARD_TIMEOUT: Duration = Duration::from_millis(4500);
/// Coalesces rapid skip-next clicks without noticeable delay.
const SKIP_DEBOUNCE: Duration = Duration::from_millis(60);
/// Bounded in-memory LRU cache capacity (keeps RAM footprint minimal).
const CACHE_CAPACITY: usize = 16;
/// 短期負快取容量與 TTL（避免未命中／非歌曲影片切換分頁後反覆重打 5 源）。
const NEGATIVE_CACHE_CAPACITY: usize = 32;
const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(45);
/// 全域同時在飛的歌詞來源查詢執行緒上限，避免快切歌／卡網路堆積孤兒執行緒。
const MAX_INFLIGHT_SOURCE_THREADS: usize = 12;
static INFLIGHT_SOURCE_THREADS: AtomicUsize = AtomicUsize::new(0);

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
        /// Optional second line (translation if available, else next vocal line when dual-line is enabled).
        secondary: Option<&'a str>,
        /// True if `secondary` is a translation of `text`, false if it is the upcoming next lyric line.
        secondary_is_translation: bool,
    },
    /// KTV-style 3-dot countdown before intro or interlude vocal entry.
    Countdown { remaining_secs: f32 },
}

/// 展開媒體頁右側互動歌詞區顯示用的相鄰三句視窗（上一句／當前句／下一句）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LyricWindow<'a> {
    pub prev: Option<&'a str>,
    pub current: Option<&'a str>,
    pub next: Option<&'a str>,
}

/// Maximum number of concurrent SMTC sessions tracked for multi-session timeline keep-alive.
const MAX_TRACKED_SESSIONS: usize = 8;
/// Grace window before evicting a vanished SMTC session (absorbs transient WinRT hiccups).
const SESSION_EVICT_GRACE: Duration = Duration::from_secs(3);
/// 手動歌詞偏移快取上限（依曲目 track_key 的 LRU，避免跨視窗／跨工作階段切換遺失）。
const MAX_MANUAL_OFFSETS: usize = 32;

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

    /// 依真實播放時間 `raw_pos_secs` 與偏移 `offset_secs` 解析靈動島應顯示的歌詞狀態：
    /// - 歌詞行定位與 KTV 倒數以 `effective_secs = raw_pos_secs + offset_secs` 計算；
    /// - 片尾殘留清空防護以未加偏移的真實時間 `raw_pos_secs` 判斷；
    /// - 開啟 `allow_dual` 時，第二行優先顯示譯文，無譯文則回退顯示下一句正歌歌詞；若兩者皆無則回傳 `None`（靈動島平滑退回原高度）。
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

        // End-of-song residue guard: 使用未加偏移的真實播放時間 raw_pos_secs 判斷是否到達曲尾，
        // 避免設定大正 lyrics_offset_secs 時在曲末前提前清空最後一句。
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
        // Hold current line cleanly until the next line starts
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

    /// 找出第一句正歌歌詞索引（略過空行與片頭詞曲資訊行），若皆無則退回第一個非空行。
    fn first_vocal_index(&self) -> Option<usize> {
        self.lines
            .iter()
            .position(|l| {
                let t = l.text.trim();
                !t.is_empty() && !is_credit_line(t)
            })
            .or_else(|| self.lines.iter().position(|l| !l.text.trim().is_empty()))
    }

    /// 找出目前索引前的上一句有效正歌歌詞索引（略過空行與片頭詞曲資訊行）。
    fn prev_lyric_index(&self, cur_idx: Option<usize>) -> Option<usize> {
        let i = cur_idx?;
        if i == 0 {
            return None;
        }
        (0..i).rev().find(|&idx| {
            let t = self.lines[idx].text.trim();
            !t.is_empty() && !is_credit_line(t)
        })
    }

    /// 找出目前索引後的下一句有效歌詞索引；若處於前奏或詞曲資訊行則優先直接進第一句正歌。
    fn next_lyric_index(&self, cur_idx: Option<usize>) -> Option<usize> {
        let Some(i) = cur_idx else {
            return self.first_vocal_index();
        };
        if is_credit_line(self.lines[i].text.trim()) {
            return ((i + 1)..self.lines.len())
                .find(|&idx| {
                    let t = self.lines[idx].text.trim();
                    !t.is_empty() && !is_credit_line(t)
                })
                .or_else(|| {
                    ((i + 1)..self.lines.len())
                        .find(|&idx| !self.lines[idx].text.trim().is_empty())
                });
        }
        ((i + 1)..self.lines.len()).find(|&idx| !self.lines[idx].text.trim().is_empty())
    }

    /// 取得展開媒體頁右側互動歌詞區要顯示的上一句／當前句／下一句。
    pub fn lyric_window_at(&self, raw_pos_secs: f64, total_offset_secs: f64) -> LyricWindow<'_> {
        if self.lines.is_empty() || !raw_pos_secs.is_finite() {
            return LyricWindow::default();
        }
        let offset = if total_offset_secs.is_finite() {
            total_offset_secs
        } else {
            0.0
        };
        let effective_secs = raw_pos_secs + offset;
        let cur_idx = self.line_index_at(effective_secs);
        let prev = self
            .prev_lyric_index(cur_idx)
            .map(|i| self.lines[i].text.trim())
            .filter(|s| !s.is_empty());
        let current = cur_idx
            .map(|i| self.lines[i].text.trim())
            .filter(|s| !s.is_empty());
        let next = self
            .next_lyric_index(cur_idx)
            .map(|i| self.lines[i].text.trim())
            .filter(|s| !s.is_empty());
        LyricWindow {
            prev,
            current,
            next,
        }
    }

    /// 計算單獨按句快轉（`dir > 0`）或回退（`dir < 0`）後應對齊的目標有效歌詞時間（秒）。
    pub fn step_target_time_secs(
        &self,
        raw_pos_secs: f64,
        total_offset_secs: f64,
        dir: i32,
    ) -> Option<f64> {
        if self.lines.is_empty() || !raw_pos_secs.is_finite() || dir == 0 {
            return None;
        }
        let offset = if total_offset_secs.is_finite() {
            total_offset_secs
        } else {
            0.0
        };
        let effective_secs = raw_pos_secs + offset;
        let cur_idx = self.line_index_at(effective_secs);
        let target_idx = if dir > 0 {
            self.next_lyric_index(cur_idx)?
        } else if let Some(prev) = self.prev_lyric_index(cur_idx) {
            prev
        } else if let Some(i) = cur_idx {
            // 若已在第一句且已唱過開頭超過 0.35s，允許點「上一句」將第一句重新對齊回開頭
            if effective_secs > self.lines[i].time_secs + 0.35 {
                i
            } else {
                return None;
            }
        } else {
            return None;
        };

        let base = self.lines[target_idx].time_secs;
        let lead = self
            .lines
            .get(target_idx + 1)
            .map(|next| ((next.time_secs - base) * 0.25).clamp(0.001, 0.02))
            .unwrap_or(0.02);
        Some(base + lead)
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
        let browser_duration_blocked =
            is_browser_non_song_duration(&media.app_id, media.duration_secs);
        let sig = RequestSignature {
            track_revision: media.track_revision,
            track_key: track_key.clone(),
            mode: cfg.lyrics_source_mode,
            // Auto 模式下歸一化 manual_source，避免更動未生效的手動來源設定觸發重查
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

        // 短期負快取命中：45 秒內避免對同一支未命中影片切換分頁時反覆重打 5 源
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

        // 短期負快取複查，避免 debounce 視窗內重入造成重複查詢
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
        // One-time lightweight retry after 750ms for dedicated music players if transient network/rate-limit rejection occurred.
        // 瀏覽器來源已走完 4.5s 兩階段 5 源，略過 750ms 二次全重試以避免對非歌曲影片重複發起請求。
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

        // Update runtime word-by-word stability circuit breaker (only on WBW-capable sources;
        // 瀏覽器未命中非歌曲影片時不計入熔斷失敗，避免連看影片誤把逐字歌詞熔斷關閉)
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
            logger::info(
                "LYRICS",
                &format!(
                    "No synced lyrics for '{}' - '{}' (mode={:?}, browser={}, {}ms)",
                    pending_job.query.clean_title,
                    pending_job.query.clean_artist,
                    pending_job.mode,
                    pending_job.query.is_browser,
                    elapsed_ms
                ),
            );
        }

        // 寫入正快取或短期負快取（被取消的查詢已在上方早退，不會污染負快取）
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

/// 兩階段自動並發搜尋：
/// 1) 優先並發查詢 QQ 音樂、網易雲、LRCLIB（<=900ms 快速決策，最長等 2.4s）；
/// 2) 若階段 1 全部未命中，在剩餘時間內自動並發補查酷狗音樂與酷我音樂（總硬超時 <=4.5s）。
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
    /// 依 `(app_id, title, artist)` 快取最近曲目的手動歌詞偏移（秒），跨視窗切換與短暫工作階段移除後仍可保留。
    manual_offsets: Vec<(String, f64)>,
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
            manual_offsets: Vec::new(),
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

    fn set_manual_offset(&mut self, media: &MediaSnapshot, offset_secs: f64) {
        if !media.has_session {
            return;
        }
        if !offset_secs.is_finite() || offset_secs.abs() < 0.05 {
            self.remove_manual_offset(media);
            return;
        }
        if let Some(i) = self
            .manual_offsets
            .iter()
            .position(|(k, _)| track_key_matches(k, media))
        {
            self.manual_offsets[i].1 = offset_secs;
            self.manual_offsets[i..].rotate_left(1);
            return;
        }
        if self.manual_offsets.len() >= MAX_MANUAL_OFFSETS {
            self.manual_offsets.remove(0);
        }
        self.manual_offsets.push((
            make_track_key(&media.app_id, &media.title, &media.artist),
            offset_secs,
        ));
    }

    fn remove_manual_offset(&mut self, media: &MediaSnapshot) -> bool {
        if let Some(i) = self
            .manual_offsets
            .iter()
            .position(|(k, _)| track_key_matches(k, media))
        {
            let (_, prev) = self.manual_offsets.remove(i);
            return prev.abs() >= 0.01;
        }
        false
    }

    /// 取得目前媒體工作階段與曲目對應的單曲手動歌詞偏移（秒）。
    pub fn manual_offset_secs(&self, media: &MediaSnapshot) -> f64 {
        if !media.has_session {
            return 0.0;
        }
        self.manual_offsets
            .iter()
            .rev()
            .find(|(k, _)| track_key_matches(k, media))
            .map_or(0.0, |(_, off)| *off)
    }

    /// 單獨將歌詞快轉下一句（`dir > 0`）或回退上一句（`dir < 0`），不改動音訊播放進度。
    pub fn step_lyric_line(
        &mut self,
        media: &MediaSnapshot,
        track: &LyricTrack,
        dir: i32,
        cfg_offset_secs: f64,
    ) -> Option<f64> {
        if !media.has_session || dir == 0 {
            return None;
        }
        let raw_pos_secs = self.advance(media, Some(track));
        let cur_manual = self.manual_offset_secs(media);
        let cfg_off = if cfg_offset_secs.is_finite() {
            cfg_offset_secs
        } else {
            0.0
        };
        let target_eff = track.step_target_time_secs(raw_pos_secs, cfg_off + cur_manual, dir)?;
        let raw_manual = target_eff - raw_pos_secs - cfg_off;
        let next_manual = if raw_manual.abs() < 0.05 {
            0.0
        } else {
            raw_manual
        };
        self.set_manual_offset(media, next_manual);
        Some(next_manual)
    }

    /// 將目前曲目的單曲手動歌詞偏移歸零；若有實際變更回傳 `true`。
    pub fn reset_manual_offset(&mut self, media: &MediaSnapshot) -> bool {
        if !media.has_session {
            return false;
        }
        self.remove_manual_offset(media)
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
        // Early intro shows credit line; final 3.2s triggers KTV countdown
        assert_eq!(track.display_cue_at(10.0, true), LyricDisplayCue::Line { text: "晴天 - 周杰伦", karaoke_scan: None, secondary: None, secondary_is_translation: false });
        assert!(matches!(track.display_cue_at(25.5, true), LyricDisplayCue::Countdown { remaining_secs } if (remaining_secs - 2.5).abs() < 0.01));
        // Normal singing gap (5s < 10.5s): holds current line all the way until next line arrives
        assert_eq!(track.display_cue_at(28.0, true), LyricDisplayCue::Line { text: "故事的小黄花", karaoke_scan: None, secondary: None, secondary_is_translation: false });
        assert_eq!(track.display_cue_at(32.9, true), LyricDisplayCue::Line { text: "故事的小黄花", karaoke_scan: None, secondary: None, secondary_is_translation: false });
        // Interlude gap (17s >= 10.5s): holds last sung line until 3.2s before chorus, then countdown
        assert_eq!(track.display_cue_at(45.0, true), LyricDisplayCue::Line { text: "从出生那年就飘着", karaoke_scan: None, secondary: None, secondary_is_translation: false });
        assert!(matches!(track.display_cue_at(48.0, true), LyricDisplayCue::Countdown { remaining_secs } if (remaining_secs - 2.0).abs() < 0.01));
        assert_eq!(track.display_cue_at(50.0, true), LyricDisplayCue::Line { text: "刮风这天我试过握着你手", karaoke_scan: None, secondary: None, secondary_is_translation: false });
        // End-of-song outro residue guard: clears final lyric once track reaches end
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

        // 負偏移 -2.0s：真實時間 1.0s 時不應壓底為 0.0 提前露出 [00:00.00]
        assert_eq!(track.display_cue_at_with_offset(1.0, -2.0, true), LyricDisplayCue::None);
        assert_eq!(
            track.display_cue_at_with_offset(2.1, -2.0, true),
            LyricDisplayCue::Line { text: "起唱第一句", karaoke_scan: None, secondary: None, secondary_is_translation: false }
        );

        // 大正偏移 +8.0s：真實時間 194.0s（距曲尾仍有 6 秒）時不可因 effective=202.0 提前清空最後一句
        assert_eq!(
            track.display_cue_at_with_offset(194.0, 8.0, true),
            LyricDisplayCue::Line { text: "最後一句歌詞", karaoke_scan: None, secondary: None, secondary_is_translation: false }
        );
        // 真實時間達曲尾（>= 199.65s）才清空最後一句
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

        // 容量上限 32 筆，寫入第 33 筆時自動淘汰最舊項目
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

    #[test]
    fn lyric_window_and_step_skips_credit_and_advances_cleanly() {
        let track = LyricTrack {
            track_revision: 1,
            track_key: "chrome\0周旋\0".into(),
            source: LyricSource::Netease,
            score: 100,
            duration_secs: Some(210.0),
            lines: vec![
                LyricLine {
                    time_secs: 1.0,
                    text: "作词 : 某人".into(),
                    explicit_interlude_after: false,
                    words: Vec::new(),
                    translation: None,
                },
                LyricLine {
                    time_secs: 10.0,
                    text: "第一句主歌".into(),
                    explicit_interlude_after: false,
                    words: Vec::new(),
                    translation: None,
                },
                LyricLine {
                    time_secs: 20.0,
                    text: "第二句主歌".into(),
                    explicit_interlude_after: false,
                    words: Vec::new(),
                    translation: None,
                },
                LyricLine {
                    time_secs: 30.0,
                    text: "最后一句".into(),
                    explicit_interlude_after: false,
                    words: Vec::new(),
                    translation: None,
                },
            ],
        };

        // 前奏尚未進詞：next 應直接略過詞曲資訊行指向第一句主歌
        let intro_win = track.lyric_window_at(0.2, 0.0);
        assert_eq!(intro_win.prev, None);
        assert_eq!(intro_win.current, None);
        assert_eq!(intro_win.next, Some("第一句主歌"));
        let step_intro = track.step_target_time_secs(0.2, 0.0, 1).unwrap();
        assert!((step_intro - 10.02).abs() < 0.001);

        // 停在詞曲資訊行時，點下一句也應直接進第一句主歌
        let credit_win = track.lyric_window_at(2.0, 0.0);
        assert_eq!(credit_win.current, Some("作词 : 某人"));
        assert_eq!(credit_win.next, Some("第一句主歌"));

        // 第一句主歌唱到中段（15.0s）時，點上一句應允許對齊回第一句開頭（10.02s）
        let first_back = track.step_target_time_secs(15.0, 0.0, -1).unwrap();
        assert!((first_back - 10.02).abs() < 0.001);

        // 第二句主歌時，上一句與下一句應分別對應第一句與最後一句
        let mid_win = track.lyric_window_at(22.0, 0.0);
        assert_eq!(mid_win.prev, Some("第一句主歌"));
        assert_eq!(mid_win.current, Some("第二句主歌"));
        assert_eq!(mid_win.next, Some("最后一句"));
        let mid_next = track.step_target_time_secs(22.0, 0.0, 1).unwrap();
        assert!((mid_next - 30.02).abs() < 0.001);

        // 最後一句時再點下一句回傳 None
        assert_eq!(track.step_target_time_secs(32.0, 0.0, 1), None);
    }

    #[test]
    fn manual_offset_persists_per_session_and_resets_on_track_change() {
        let mut tl = LyricTimeline::new();
        let track = LyricTrack {
            track_revision: 1,
            track_key: make_track_key("chrome.exe", "周旋", "折原露露"),
            source: LyricSource::Netease,
            score: 100,
            duration_secs: Some(210.0),
            lines: vec![
                LyricLine {
                    time_secs: 10.0,
                    text: "第一句".into(),
                    explicit_interlude_after: false,
                    words: Vec::new(),
                    translation: None,
                },
                LyricLine {
                    time_secs: 20.0,
                    text: "第二句".into(),
                    explicit_interlude_after: false,
                    words: Vec::new(),
                    translation: None,
                },
                LyricLine {
                    time_secs: 30.0,
                    text: "第三句".into(),
                    explicit_interlude_after: false,
                    words: Vec::new(),
                    translation: None,
                },
            ],
        };

        let snap_chrome = MediaSnapshot {
            has_session: true,
            is_playing: false,
            app_id: "chrome.exe".into(),
            title: "周旋".into(),
            artist: "折原露露".into(),
            position_secs: 12.0,
            duration_secs: 210.0,
            track_revision: 1,
            captured_at: Instant::now(),
            available_sessions: vec![
                crate::smtc::SmtcSessionEntry {
                    source_id: "chrome.exe".into(),
                    display_name: "Chrome".into(),
                    is_playing: false,
                },
                crate::smtc::SmtcSessionEntry {
                    source_id: "spotify.exe".into(),
                    display_name: "Spotify".into(),
                    is_playing: false,
                },
            ],
            ..MediaSnapshot::default()
        };

        // 初始偏移為 0，點一下「下一句」應把 12.0s 對應到第二句 20.02s（偏移 +8.02s）
        assert_eq!(tl.manual_offset_secs(&snap_chrome), 0.0);
        let off = tl.step_lyric_line(&snap_chrome, &track, 1, 0.0).unwrap();
        assert!((off - 8.02).abs() < 0.02);
        assert!((tl.manual_offset_secs(&snap_chrome) - off).abs() < 0.001);

        // 切換到另一個工作階段（Spotify）後，另一首歌偏移為 0，再切回 Chrome 偏移仍保留
        let snap_spotify = MediaSnapshot {
            has_session: true,
            is_playing: false,
            app_id: "spotify.exe".into(),
            title: "晴天".into(),
            artist: "周杰伦".into(),
            position_secs: 5.0,
            duration_secs: 200.0,
            track_revision: 2,
            captured_at: Instant::now(),
            available_sessions: snap_chrome.available_sessions.clone(),
            ..MediaSnapshot::default()
        };
        let _ = tl.advance(&snap_spotify, None);
        assert_eq!(tl.manual_offset_secs(&snap_spotify), 0.0);
        assert!((tl.manual_offset_secs(&snap_chrome) - off).abs() < 0.001);

        // 同瀏覽器（相同 app_id）切到另一個分頁／視窗播別的歌，不串台；切回原曲後偏移仍保留
        let mut snap_chrome_other_tab = snap_chrome.clone();
        snap_chrome_other_tab.title = "另一首歌".into();
        snap_chrome_other_tab.track_revision = 3;
        let _ = tl.advance(&snap_chrome_other_tab, None);
        assert_eq!(tl.manual_offset_secs(&snap_chrome_other_tab), 0.0);
        let _ = tl.advance(&snap_chrome, Some(&track));
        assert!((tl.manual_offset_secs(&snap_chrome) - off).abs() < 0.001);

        // 切到別的播放器且原工作階段從 available_sessions 消失超過 SESSION_EVICT_GRACE（甚至全空清空 sessions）
        let t0 = Instant::now();
        let mut snap_spotify_only = snap_spotify.clone();
        snap_spotify_only.available_sessions = vec![crate::smtc::SmtcSessionEntry {
            source_id: "spotify.exe".into(),
            display_name: "Spotify".into(),
            is_playing: true,
        }];
        let _ = tl.advance_at(&snap_spotify_only, None, t0 + Duration::from_secs(10));
        let empty_snap = MediaSnapshot::default();
        let _ = tl.advance_at(&empty_snap, None, t0 + Duration::from_secs(12));
        // 切回原本 Chrome 曲目，手動偏移仍完整保留
        let _ = tl.advance_at(&snap_chrome, Some(&track), t0 + Duration::from_secs(15));
        assert!((tl.manual_offset_secs(&snap_chrome) - off).abs() < 0.001);

        // 手動歸零後，切走再切回來仍維持 0.0
        assert!(tl.reset_manual_offset(&snap_chrome));
        assert_eq!(tl.manual_offset_secs(&snap_chrome), 0.0);
        assert!(!tl.reset_manual_offset(&snap_chrome));
        let _ = tl.advance(&snap_spotify, None);
        let _ = tl.advance(&snap_chrome, Some(&track));
        assert_eq!(tl.manual_offset_secs(&snap_chrome), 0.0);

        // LRU 上限保護：連續為超過 MAX_MANUAL_OFFSETS 首不同曲目設定偏移，最早一首被淘汰，最新曲目保留
        let mut snaps: Vec<MediaSnapshot> = Vec::new();
        for i in 0..=MAX_MANUAL_OFFSETS {
            let mut s = snap_chrome.clone();
            s.title = format!("Track {i}");
            s.track_revision = 100 + i as u64;
            let _ = tl.step_lyric_line(&s, &track, 1, 0.0).unwrap();
            snaps.push(s);
        }
        assert!(tl.manual_offsets.len() <= MAX_MANUAL_OFFSETS);
        assert_eq!(tl.manual_offset_secs(&snaps[0]), 0.0);
        assert!(tl.manual_offset_secs(snaps.last().unwrap()).abs() > 1.0);
    }
}
