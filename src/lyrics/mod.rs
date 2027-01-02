mod browser_identify;
pub mod http;
pub mod lrc;
pub mod qrc;
pub mod scoring;
pub mod sources;

use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering},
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
use crate::lyrics::browser_identify::{
    build_title_only_fallback, looks_like_compilation_title, resolve_layer1, resolve_layer2_itunes,
    verify_reverse_match, BrowserIdentifyCache, BrowserTrackContext, FALLBACK_TRIGGER_SCORE,
};
use crate::lyrics::lrc::{has_word_by_word_data, is_credit_line, LyricLine};
use crate::lyrics::scoring::{
    auto_source_priority_bonus, build_track_query_inner, is_browser_app,
    is_eligible_for_lyrics_inner, is_non_song_duration, source_tiebreak_rank, TrackQuery,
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
const WBW_PREFERRED_MIN_SCORE: i32 = 68;
const WBW_PREFERRED_MAX_SCORE_GAP: i32 = 45;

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
        let effective_secs = raw_pos_secs + offset;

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
                    LyricSource::Kugou | LyricSource::Kuwo | LyricSource::LrcLib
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
    track_key: String,
    cache_key: CacheKey,
    query: Arc<TrackQuery>,
    browser_ctx: Option<Box<BrowserTrackContext>>,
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
    // B站多P合集切P时SMTC主标题与UP主可能不变，仅时长变化，需纳入签名重触发抓取
    browser_duration_bucket: u32,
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

fn run_fetch_with_query(
    query: &Arc<TrackQuery>,
    job: &FetchJob,
    wbw_circuits: &WbwCircuits,
) -> Option<SourceMatch> {
    match job.mode {
        LyricSourceMode::Auto => {
            fetch_auto_concurrent(query, job.want_wbw, &job.cancel, wbw_circuits)
        }
        LyricSourceMode::Manual => fetch_from_source(
            job.manual_source,
            query,
            job.want_wbw && !wbw_circuits.is_source_open(job.manual_source),
            &job.cancel,
            Instant::now() + HARD_TIMEOUT,
        ),
    }
}

fn run_fetch_once(job: &FetchJob, wbw_circuits: &WbwCircuits) -> Option<SourceMatch> {
    run_fetch_with_query(&job.query, job, wbw_circuits)
}

/// 仅在浏览器来源执行 Fast Path 本地优先 + 双层歌名识别与严格增分覆盖，不改动原生音乐播放器逻辑。
fn run_browser_fetch_pipeline(
    job: &FetchJob,
    bctx: &BrowserTrackContext,
    id_cache: &mut BrowserIdentifyCache,
    wbw_circuits: &WbwCircuits,
    generation: &AtomicU64,
) -> (Option<SourceMatch>, bool) {
    let mut seen: Vec<(String, String, u32)> = Vec::with_capacity(4);
    let make_seen_key = |q: &TrackQuery| {
        (
            q.primary_cache.norm_title.clone(),
            q.primary_cache.norm_artist.clone(),
            (q.duration_secs / 5.0).round().max(0.0) as u32,
        )
    };
    let try_query = |seen: &mut Vec<(String, String, u32)>,
                     is_browser: bool,
                     t: &str,
                     a: &str,
                     alb: &str,
                     dur: f64|
     -> Option<SourceMatch> {
        if is_job_stale(job, generation) {
            return None;
        }
        let q = Arc::new(build_track_query_inner(is_browser, t, a, alb, dur));
        if q.clean_title.is_empty() {
            return None;
        }
        let sk = make_seen_key(&q);
        if seen.contains(&sk) {
            return None;
        }
        seen.push(sk);
        run_fetch_with_query(&q, job, wbw_circuits)
    };

    let pipeline_deadline = Instant::now() + Duration::from_secs(9);
    let (mut fetched, mut skip_cache, mut is_multipart) = (None::<SourceMatch>, false, false);
    let has_reliable_meta = !looks_like_compilation_title(&bctx.raw_title)
        && ((!job.query.clean_artist.is_empty() && !job.query.artist_is_channel)
            || !bctx.raw_album.trim().is_empty());

    // Fast Path：元信息可靠且非合集/串烧时优先直查，高分命中即结束（零 UIA、零额外 HTTP）
    if has_reliable_meta && !is_job_stale(job, generation) {
        seen.push(make_seen_key(&job.query));
        fetched = run_fetch_once(job, wbw_circuits);
        if fetched.as_ref().is_some_and(|m| m.score >= FALLBACK_TRIGGER_SCORE) {
            return (fetched, false);
        }
    }

    // 第一层：零扩展 UIA URL → YouTube 流式官方卡片/说明栏 或 B站多P/简介
    if !is_job_stale(job, generation) {
        let (l1_track, l1_multipart) = resolve_layer1(bctx, id_cache, &job.cancel);
        if l1_multipart {
            is_multipart = true;
        }
        if let Some(r) = l1_track {
            if let Some(m) = try_query(
                &mut seen,
                !r.use_strict_duration,
                &r.title,
                &r.artist,
                &r.album,
                r.duration_secs,
            ) {
                if fetched.as_ref().is_none_or(|old| m.score > old.score) {
                    logger::info(
                        "LYRICS",
                        &format!(
                            "Browser L1 ({}) '{}' - '{}' (score={})",
                            r.source_tag, r.title, r.artist, m.score
                        ),
                    );
                    skip_cache = r.skip_cache;
                    fetched = Some(m);
                }
            }
        }
    }

    // 未跑过 Fast Path 且仍未达高分时，补跑一次原 SMTC 查询（严格增分才覆盖）
    if !has_reliable_meta
        && !is_job_stale(job, generation)
        && fetched.as_ref().is_none_or(|m| m.score < FALLBACK_TRIGGER_SCORE)
    {
        let sk = make_seen_key(&job.query);
        if !seen.contains(&sk) {
            seen.push(sk);
            if let Some(m) = run_fetch_once(job, wbw_circuits) {
                if fetched.as_ref().is_none_or(|old| m.score > old.score) {
                    fetched = Some(m);
                    skip_cache = is_multipart;
                }
            }
        }
    }

    // 第二层：仅在未命中或低分(<85)且总预算未耗尽时走免费 iTunes 反向标准化（严格增分才覆盖）
    if !is_job_stale(job, generation)
        && Instant::now() < pipeline_deadline
        && fetched.as_ref().is_none_or(|m| m.score < FALLBACK_TRIGGER_SCORE)
    {
        if let Some(r) = resolve_layer2_itunes(bctx, id_cache, &job.cancel) {
            if let Some(m) = try_query(
                &mut seen,
                !r.use_strict_duration,
                &r.title,
                &r.artist,
                "",
                r.duration_secs,
            ) {
                if fetched.as_ref().is_none_or(|old| m.score > old.score) {
                    logger::info(
                        "LYRICS",
                        &format!(
                            "Browser L2 ({}) '{}' - '{}' (score={})",
                            r.source_tag, r.title, r.artist, m.score
                        ),
                    );
                    fetched = Some(m);
                    // 多P合集即便被 L2 提升也保持跳过共享缓存，避免串词
                    skip_cache = is_multipart;
                }
            }
        }
    }

    // 收敛的离线本地兜底：仅在非频道歌手可能阻挡切分/匹配且总预算未耗尽时触发，交由 seen 去重与反向核验把关
    if fetched.is_none()
        && !is_job_stale(job, generation)
        && Instant::now() < pipeline_deadline
        && !job.query.clean_artist.is_empty()
        && !job.query.artist_is_channel
    {
        if let Some(fb) = build_title_only_fallback(&bctx.raw_title) {
            if let Some(m) = try_query(&mut seen, true, &fb, "", "", bctx.duration_secs) {
                if verify_reverse_match(bctx, &m.matched_title, &m.matched_artist, m.duration_secs) {
                    logger::info(
                        "LYRICS",
                        &format!(
                            "Browser L2 (离线反向) '{}' - '{}' (score={})",
                            m.matched_title, m.matched_artist, m.score
                        ),
                    );
                    fetched = Some(m);
                }
            }
        }
    }

    (fetched, skip_cache || is_multipart)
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
        // 开关边缘检测置于早退之前，确保停播/无会话期间切换逐字同样重置熔断并清理缓存
        if wbw_toggle_just_enabled(&self.last_wbw_enabled, cfg.word_by_word_lyrics) {
            let had_state = self.wbw_circuits.reset_all();
            evict_wbw_caches(&self.cache, &self.neg_cache);
            if had_state {
                logger::info("LYRICS", "Word-by-word lyrics re-enabled; wbw circuit reset");
            }
        }
        if !cfg.lyrics_enabled || !media.has_session {
            let had_any = self.last_sig.lock().is_ok_and(|g| g.is_some())
                || self.current.lock().is_ok_and(|g| g.is_some());
            if had_any {
                self.clear();
            }
            return;
        }

        let track_key = make_track_key(&media.app_id, &media.title, &media.artist);
        // 各音源逐字熔断在抓取阶段按源单独生效（见 run_fetch_once / fetch_sources_batch），
        // 这里保留用户的逐字开关意图，用于缓存键与熔断统计
        let want_wbw = cfg.word_by_word_lyrics;
        let is_browser = is_browser_app(&media.app_id);
        let browser_duration_blocked = is_browser && is_non_song_duration(media.duration_secs);
        let browser_duration_bucket =
            if is_browser && media.duration_secs.is_finite() && media.duration_secs > 10.0 {
                (media.duration_secs / 2.0).round().max(0.0) as u32
            } else {
                0
            };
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
            browser_duration_bucket,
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

        if !is_eligible_for_lyrics_inner(
            &media.app_id,
            is_browser,
            &media.title,
            &media.artist,
            media.duration_secs,
        ) {
            return;
        }

        let query = Arc::new(build_track_query_inner(
            is_browser,
            &media.title,
            &media.artist,
            &media.album,
            media.duration_secs,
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

        let browser_ctx = is_browser.then(|| {
            Box::new(BrowserTrackContext {
                app_id: media.app_id.clone(),
                raw_title: media.title.clone(),
                raw_artist: media.artist.clone(),
                raw_album: media.album.clone(),
                duration_secs: media.duration_secs,
            })
        });

        let _ = self.cmd_tx.send(WorkerMsg::Fetch(Box::new(FetchJob {
            generation: next_gen,
            track_revision: media.track_revision,
            track_key,
            cache_key,
            query,
            browser_ctx,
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
    let mut browser_id_cache = BrowserIdentifyCache::default();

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

        if let Some(retagged) = lookup_cached_track(
            &shared_cache,
            &cache_key,
            pending_job.track_revision,
            &pending_job.track_key,
        ) {
            if commit_if_current(&current, &generation, pending_job.generation, Some(retagged)) {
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
        let (mut fetched, skip_shared_cache) = if let Some(ref bctx) = pending_job.browser_ctx {
            run_browser_fetch_pipeline(
                &pending_job,
                bctx,
                &mut browser_id_cache,
                &wbw_circuits,
                &generation,
            )
        } else {
            (run_fetch_once(&pending_job, &wbw_circuits), false)
        };
        if fetched.is_none()
            && !pending_job.query.is_browser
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

        // 缓存键与写入键保持一致（不再按结果是否有逐字改写写入键）：
        // 无逐字结果的驱逐统一由「关 → 开」开关边缘触发（见 sync_media）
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
                lines: Arc::from(m.lines),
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

        if is_job_stale(&pending_job, &generation) {
            continue;
        }

        if let Some(ref arc) = result_arc {
            if !skip_shared_cache {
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
        } else if !skip_shared_cache {
            if let Ok(mut neg) = shared_neg_cache.lock() {
                negative_cache_insert(&mut neg, cache_key, Instant::now());
            }
        }

        if commit_if_current(&current, &generation, pending_job.generation, result_arc) {
            post_lyrics_updated(&notify_hwnd);
        }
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
            score: 90, lines: lines.into(), duration_secs: Some(269.0),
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
