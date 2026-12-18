use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, Sender},
    Arc, Mutex,
};
use std::thread;
use std::time::{Duration, Instant};

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackInfo,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Storage::Streams::{Buffer, InputStreamOptions};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadInformation, ThreadMemoryPriority, ThreadPowerThrottling,
    MEMORY_PRIORITY_BELOW_NORMAL, MEMORY_PRIORITY_INFORMATION,
    THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
    THREAD_POWER_THROTTLING_STATE,
};

use crate::logger;
use crate::gfx::album_art::AlbumArt;

pub const WM_APP_SMTC_UPDATED: u32 = 0x8000 + 101;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmtcSessionEntry {
    pub source_id: String,
    pub display_name: String,
    pub is_playing: bool,
}

#[derive(Debug, Clone)]
pub struct MediaSnapshot {
    pub has_session: bool,
    pub is_playing: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub source_app: String,
    pub app_id: String,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub can_seek: bool,
    pub captured_at: Instant,
    pub track_revision: u64,
    pub art_revision: u64,
    pub art: Option<Arc<AlbumArt>>,
    pub available_sessions: Vec<SmtcSessionEntry>,
}

impl Default for MediaSnapshot {
    fn default() -> Self {
        Self {
            has_session: false,
            is_playing: false,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            source_app: String::new(),
            app_id: String::new(),
            position_secs: 0.0,
            duration_secs: 0.0,
            can_seek: false,
            captured_at: Instant::now(),
            track_revision: 0,
            art_revision: 0,
            art: None,
            available_sessions: Vec::new(),
        }
    }
}

impl MediaSnapshot {
    pub fn artist_or_album(&self) -> &str {
        let artist = self.artist.trim();
        if artist.is_empty() { self.album.trim() } else { artist }
    }

    pub fn has_timeline(&self) -> bool {
        self.has_session && self.duration_secs > 0.0
    }

    pub fn live_position_secs(&self) -> f64 {
        if !self.has_timeline() {
            return 0.0;
        }
        let mut pos = self.position_secs;
        if self.is_playing {
            pos += self.captured_at.elapsed().as_secs_f64();
        }
        pos.clamp(0.0, self.duration_secs)
    }

    pub fn progress_ratio(&self) -> f32 {
        if !self.has_timeline() {
            return 0.0;
        }
        (self.live_position_secs() / self.duration_secs).clamp(0.0, 1.0) as f32
    }
}

#[derive(Debug, Clone, Copy)]
pub enum MediaCommand {
    TogglePlayPause,
    Next,
    Previous,
    SeekSeconds(f64),
    Refresh,
}

pub struct SmtcController {
    state: Arc<Mutex<Arc<MediaSnapshot>>>,
    selection: Arc<Mutex<(bool, Vec<String>, String, u64)>>,
    cmd_tx: Sender<MediaCommand>,
    stop: Arc<AtomicBool>,
    notify_hwnd: Arc<Mutex<isize>>,
}

impl SmtcController {
    pub fn start(auto_select: bool, manual_source_ids: Vec<String>) -> Self {
        let state = Arc::new(Mutex::new(Arc::new(MediaSnapshot::default())));
        let selection = Arc::new(Mutex::new((auto_select, manual_source_ids, String::new(), 0u64)));
        let (cmd_tx, cmd_rx) = mpsc::channel::<MediaCommand>();
        let stop = Arc::new(AtomicBool::new(false));
        let notify_hwnd = Arc::new(Mutex::new(0isize));

        let s_clone = Arc::clone(&state);
        let sel_clone = Arc::clone(&selection);
        let stop_clone = Arc::clone(&stop);
        let hwnd_clone = Arc::clone(&notify_hwnd);

        let _ = thread::Builder::new()
            .name("wacisland-smtc".into())
            .stack_size(512 * 1024) // Slim 512KB stack for ultra-low memory
            .spawn(move || {
                smtc_worker_loop(s_clone, sel_clone, cmd_rx, stop_clone, hwnd_clone);
            });

        Self {
            state,
            selection,
            cmd_tx,
            stop,
            notify_hwnd,
        }
    }

    pub fn set_selection(&self, auto: bool, manual_source_ids: Vec<String>) {
        let changed = if let Ok(mut guard) = self.selection.lock() {
            if guard.0 != auto || guard.1 != manual_source_ids || !guard.2.is_empty() {
                let next_gen = guard.3.wrapping_add(1);
                *guard = (auto, manual_source_ids, String::new(), next_gen);
                true
            } else {
                false
            }
        } else {
            false
        };
        if changed {
            let _ = self.cmd_tx.send(MediaCommand::Refresh);
        }
    }

    pub fn select_session(&self, source_id: &str) -> bool {
        if source_id.trim().is_empty() {
            return false;
        }
        let snap = self.snapshot();
        let Some(entry) = snap
            .available_sessions
            .iter()
            .find(|e| e.source_id.eq_ignore_ascii_case(source_id))
        else {
            return false;
        };
        if let Ok(mut guard) = self.selection.lock() {
            guard.2 = entry.source_id.clone();
            guard.3 = guard.3.wrapping_add(1);
        }
        logger::info(
            "SMTC",
            &format!(
                "Island paged to session -> {} ({})",
                entry.display_name, entry.source_id
            ),
        );
        let _ = self.cmd_tx.send(MediaCommand::Refresh);
        true
    }

    pub fn set_notify_hwnd(&self, hwnd: HWND) {
        if let Ok(mut guard) = self.notify_hwnd.lock() {
            *guard = hwnd.0 as isize;
        }
    }

    pub fn snapshot(&self) -> Arc<MediaSnapshot> {
        self.state
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    pub fn send(&self, cmd: MediaCommand) {
        let _ = self.cmd_tx.send(cmd);
    }
}

impl Drop for SmtcController {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.cmd_tx.send(MediaCommand::Refresh);
    }
}

fn post_notify(notify_hwnd: &Arc<Mutex<isize>>) {
    if let Ok(raw) = notify_hwnd.lock() {
        let ptr = *raw;
        if ptr != 0 {
            unsafe {
                let _ = PostMessageW(HWND(ptr as *mut _), WM_APP_SMTC_UPDATED, WPARAM(0), LPARAM(0));
            }
        }
    }
}

#[derive(Default)]
struct SmtcLogState {
    last_mgr_err: Option<String>,
    last_sessions_sig: Option<String>,
    last_get_sessions_err: Option<String>,
    last_props_err: Option<String>,
    had_active_session: bool,
}

impl SmtcLogState {
    fn log_sessions_if_changed(&mut self, entries: &[SmtcSessionEntry], auto_select: bool) {
        let mut sig = String::new();
        for (idx, e) in entries.iter().enumerate() {
            if idx > 0 {
                sig.push_str(", ");
            }
            sig.push_str(&e.display_name);
            sig.push('(');
            sig.push_str(if e.is_playing { "playing" } else { "idle" });
            sig.push(')');
        }
        if sig.is_empty() {
            sig.push_str("(empty)");
        }
        if self.last_sessions_sig.as_deref() != Some(sig.as_str()) {
            logger::info(
                "SMTC",
                &format!(
                    "Sessions changed (count={}, auto={}): {}",
                    entries.len(),
                    auto_select,
                    sig
                ),
            );
            self.last_sessions_sig = Some(sig);
        }
    }

    fn log_session_cleared(&mut self, available_count: usize, auto_select: bool, reason: &str) {
        if self.had_active_session {
            self.had_active_session = false;
            logger::info(
                "SMTC",
                &format!(
                    "Active session cleared (available={}, auto={}, reason={})",
                    available_count, auto_select, reason
                ),
            );
        }
    }
}

fn clear_override_if_matching(
    selection: &Mutex<(bool, Vec<String>, String, u64)>,
    override_source_id: &str,
) -> bool {
    if let Ok(mut guard) = selection.lock() {
        if guard.2.eq_ignore_ascii_case(override_source_id) {
            guard.2.clear();
            return true;
        }
    }
    false
}

fn smtc_worker_loop(
    state: Arc<Mutex<Arc<MediaSnapshot>>>,
    selection: Arc<Mutex<(bool, Vec<String>, String, u64)>>,
    cmd_rx: Receiver<MediaCommand>,
    stop: Arc<AtomicBool>,
    notify_hwnd: Arc<Mutex<isize>>,
) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let priority = MEMORY_PRIORITY_INFORMATION { MemoryPriority: MEMORY_PRIORITY_BELOW_NORMAL };
        let _ = SetThreadInformation(
            GetCurrentThread(), ThreadMemoryPriority, (&priority as *const MEMORY_PRIORITY_INFORMATION).cast(),
            std::mem::size_of_val(&priority) as u32,
        );
    }

    let mut manager: Option<GlobalSystemMediaTransportControlsSessionManager> = None;
    let mut active_session: Option<GlobalSystemMediaTransportControlsSession> = None;
    let mut active_sel_gen: u64 = u64::MAX;
    let mut consecutive_session_errs: u32 = 0;
    let mut last_track_key = String::new();
    let mut last_active_app_id = String::new();
    let mut cover = CoverState::new();
    let mut track_rev: u64 = 0;
    let mut last_poll = Instant::now() - Duration::from_secs(10);
    let mut log_state = SmtcLogState::default();

    while !stop.load(Ordering::Relaxed) {
        let poll_interval = if consecutive_session_errs > 0 {
            Duration::from_secs(3)
        } else if cover.is_waiting_for_new_art() {
            Duration::from_millis(350)
        } else {
            let (playing, has_sess) = state
                .lock()
                .map(|s| (s.is_playing, s.has_session))
                .unwrap_or((false, false));
            if playing {
                Duration::from_millis(650)
            } else if has_sess {
                Duration::from_millis(1200)
            } else {
                Duration::from_millis(3000)
            }
        };

        let wait_time = poll_interval.saturating_sub(last_poll.elapsed());

        match cmd_rx.recv_timeout(wait_time) {
            Ok(MediaCommand::Refresh) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Ok(cmd) => {
                let mut reset_mgr = false;
                let cur_sel_gen = selection.lock().map(|g| g.3).unwrap_or(0);
                if active_sel_gen != cur_sel_gen {
                    active_session = None;
                }
                let mut handled = false;
                if let Some(ref cached) = active_session {
                    match execute_command(cached, cmd) {
                        Ok(true) => handled = true,
                        Ok(false) => {
                            active_session = None;
                            handled = true;
                        }
                        Err(_) => {
                            active_session = None;
                        }
                    }
                }
                if !handled {
                    if let Some(ref mgr) = manager {
                        let (auto_select, manual_source_ids, override_source_id, sel_gen) = selection
                            .lock()
                            .map(|g| g.clone())
                            .unwrap_or((true, Vec::new(), String::new(), 0));
                        let picked = pick_session_and_list(
                            mgr,
                            auto_select,
                            &manual_source_ids,
                            &override_source_id,
                            &last_active_app_id,
                        );
                        if picked.sessions_err.is_some() {
                            reset_mgr = true;
                        } else {
                            let (selected, _, _) =
                                select_first_valid_candidate(&picked.candidates, |cand| {
                                    match cand
                                        .session
                                        .TryGetMediaPropertiesAsync()
                                        .and_then(|op| op.get())
                                    {
                                        Ok(props) => {
                                            let title = props
                                                .Title()
                                                .map(|s| s.to_string())
                                                .unwrap_or_default();
                                            if is_empty_paused_session(&title, cand.is_playing) {
                                                CandidateProbe::EmptyPaused
                                            } else {
                                                CandidateProbe::Valid(())
                                            }
                                        }
                                        Err(_) => CandidateProbe::PropsError,
                                    }
                                });
                            if let Some((idx, ())) = selected {
                                let target = &picked.candidates[idx].session;
                                if matches!(execute_command(target, cmd), Ok(true)) {
                                    active_session = Some(target.clone());
                                    active_sel_gen = sel_gen;
                                }
                            }
                        }
                    }
                }
                if reset_mgr {
                    logger::warn("SMTC", "Dropping disconnected SessionManager after command failure");
                    manager = None;
                    active_session = None;
                }
                thread::sleep(Duration::from_millis(90));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        if stop.load(Ordering::Relaxed) {
            break;
        }

        last_poll = Instant::now();
        if manager.is_none() {
            match GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
                .and_then(|op| op.get())
            {
                Ok(mgr) => {
                    logger::info("SMTC", "SessionManager acquired");
                    log_state.last_mgr_err = None;
                    manager = Some(mgr);
                }
                Err(err) => {
                    let msg = format!("{err}");
                    if log_state.last_mgr_err.as_deref() != Some(msg.as_str()) {
                        logger::warn("SMTC", &format!("SessionManager::RequestAsync failed: {msg}"));
                        log_state.last_mgr_err = Some(msg);
                    }
                }
            }
        }

        let (auto_select, manual_source_ids, override_source_id, sel_gen) = selection
            .lock()
            .map(|g| g.clone())
            .unwrap_or((true, Vec::new(), String::new(), 0));
        let mut reset_mgr = false;
        let mut session_err_this_poll = false;
        if let Some(ref mgr) = manager {
            let outcome = poll_smtc(
                mgr,
                &state,
                &notify_hwnd,
                &mut last_track_key,
                &mut last_active_app_id,
                &mut cover,
                &mut track_rev,
                auto_select,
                &manual_source_ids,
                &override_source_id,
                &mut log_state,
            );
            if outcome.clear_override {
                clear_override_if_matching(&selection, &override_source_id);
            }
            if outcome.reset_manager {
                reset_mgr = true;
                session_err_this_poll = true;
            } else {
                consecutive_session_errs = 0;
                active_session = outcome.active_session;
                active_sel_gen = sel_gen;
            }
        } else {
            session_err_this_poll = true;
        }
        if reset_mgr {
            logger::warn("SMTC", "Dropping disconnected SessionManager; will reacquire on next poll");
            manager = None;
            active_session = None;
        }
        if session_err_this_poll {
            active_session = None;
            consecutive_session_errs = consecutive_session_errs.saturating_add(1);
            if consecutive_session_errs >= 3
                && state
                    .lock()
                    .is_ok_and(|s| s.has_session || !s.available_sessions.is_empty())
            {
                logger::warn(
                    "SMTC",
                    "Clearing stale media snapshot after 3 consecutive SMTC session errors",
                );
                log_state.log_session_cleared(0, auto_select, "sessions_error");
                publish_media(&state, &notify_hwnd, MediaSnapshot::default());
                last_track_key.clear();
                cover = CoverState::new();
            }
        }
    }

    drop(active_session);
    drop(manager);
    unsafe {
        CoUninitialize();
    }
}

fn is_dedicated_music_player(aumid: &str) -> bool {
    let lower = aumid.to_ascii_lowercase();
    [
        "cloudmusic",
        "qqmusic",
        "kugou",
        "kuwo",
        "spotify",
        "applemusic",
        "foobar",
        "musicbee",
        "potplayer",
        "lx-music",
        "yesplaymusic",
        "saltplayer",
        "aimp",
        "itunes",
        "tidal",
        "groove",
        "zune",
        "soda",
        "qishui",
        "汽水",
    ]
    .iter()
    .any(|k| lower.contains(k))
}

#[inline]
fn session_state_rank(is_playing: bool, is_paused: bool) -> i32 {
    if is_playing {
        2
    } else if is_paused {
        1
    } else {
        0
    }
}

#[inline]
fn is_empty_paused_session(title: &str, is_playing: bool) -> bool {
    title.trim().is_empty() && !is_playing
}

fn manual_session_score(order: usize, is_playing: bool, is_paused: bool) -> i32 {
    session_state_rank(is_playing, is_paused) * 1_000_000 - (order as i32)
}

struct CandidateSession {
    session: GlobalSystemMediaTransportControlsSession,
    source_id: String,
    is_playing: bool,
    playback_info: Option<GlobalSystemMediaTransportControlsSessionPlaybackInfo>,
    score: i32,
    is_override: bool,
}

struct PickedSessions {
    candidates: Vec<CandidateSession>,
    available_sessions: Vec<SmtcSessionEntry>,
    sessions_err: Option<String>,
}

struct PollOutcome {
    clear_override: bool,
    reset_manager: bool,
    active_session: Option<GlobalSystemMediaTransportControlsSession>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CandidateProbe<T> {
    Valid(T),
    EmptyPaused,
    PropsError,
}

fn select_first_valid_candidate<C, T>(
    candidates: &[C],
    mut probe: impl FnMut(&C) -> CandidateProbe<T>,
) -> (Option<(usize, T)>, bool, bool) {
    let mut saw_empty_paused = false;
    let mut saw_props_error = false;
    for (idx, cand) in candidates.iter().enumerate() {
        match probe(cand) {
            CandidateProbe::Valid(val) => {
                return (Some((idx, val)), saw_empty_paused, saw_props_error);
            }
            CandidateProbe::EmptyPaused => saw_empty_paused = true,
            CandidateProbe::PropsError => saw_props_error = true,
        }
    }
    (None, saw_empty_paused, saw_props_error)
}

fn pick_session_and_list(
    mgr: &GlobalSystemMediaTransportControlsSessionManager,
    auto_select: bool,
    manual_source_ids: &[String],
    override_source_id: &str,
    last_active_app_id: &str,
) -> PickedSessions {
    let mut entries: Vec<SmtcSessionEntry> = Vec::new();
    let mut candidates: Vec<CandidateSession> = Vec::new();
    let mut sessions_err: Option<String> = None;

    let current_session = mgr.GetCurrentSession().ok();
    let current_id = current_session
        .as_ref()
        .and_then(|s| s.SourceAppUserModelId().ok())
        .map(|s| s.to_string())
        .unwrap_or_default();

    match mgr.GetSessions() {
        Ok(sessions) => {
            let count = sessions.Size().unwrap_or(0);
            for i in 0..count {
                let Ok(s) = sessions.GetAt(i) else { continue };
                let source_id = s
                    .SourceAppUserModelId()
                    .map(|id| id.to_string())
                    .unwrap_or_default();
                if source_id.is_empty() {
                    continue;
                }
                let playback_info = s.GetPlaybackInfo().ok();
                let status = playback_info
                    .as_ref()
                    .and_then(|info| info.PlaybackStatus().ok());
                let is_playing =
                    status == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing);
                let is_paused =
                    status == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused);

                if let Some(e) = entries
                    .iter_mut()
                    .find(|e| e.source_id.eq_ignore_ascii_case(&source_id))
                {
                    e.is_playing |= is_playing;
                } else {
                    entries.push(SmtcSessionEntry {
                        display_name: friendly_app_name(&source_id),
                        source_id: source_id.clone(),
                        is_playing,
                    });
                }

                let is_override = !override_source_id.is_empty()
                    && source_id.eq_ignore_ascii_case(override_source_id);
                let score = if is_override {
                    Some(session_state_rank(is_playing, is_paused))
                } else if !auto_select {
                    manual_source_ids
                        .iter()
                        .position(|id| id.eq_ignore_ascii_case(&source_id))
                        .map(|order| manual_session_score(order, is_playing, is_paused))
                } else {
                    let mut score: i32 = 0;
                    if is_playing {
                        score += 1000;
                        if is_dedicated_music_player(&source_id) {
                            score += 200;
                        }
                    } else if is_paused {
                        score += 200;
                        if is_dedicated_music_player(&source_id) {
                            score += 60;
                        }
                    }
                    if !current_id.is_empty() && source_id.eq_ignore_ascii_case(&current_id) {
                        score += 120;
                    }
                    if !last_active_app_id.is_empty()
                        && source_id.eq_ignore_ascii_case(last_active_app_id)
                    {
                        score += 80;
                    }
                    Some(score)
                };

                if let Some(score) = score {
                    candidates.push(CandidateSession {
                        session: s,
                        source_id,
                        is_playing,
                        playback_info,
                        score,
                        is_override,
                    });
                }
            }
        }
        Err(err) => {
            sessions_err = Some(format!("{err}"));
        }
    }

    entries.sort_by(|a, b| {
        b.is_playing
            .cmp(&a.is_playing)
            .then_with(|| a.display_name.cmp(&b.display_name))
    });

    candidates.sort_by(|a, b| {
        b.is_override
            .cmp(&a.is_override)
            .then_with(|| b.score.cmp(&a.score))
    });

    if auto_select && candidates.is_empty() && sessions_err.is_none() {
        if let Some(cur) = current_session {
            let playback_info = cur.GetPlaybackInfo().ok();
            let is_playing = playback_info
                .as_ref()
                .and_then(|info| info.PlaybackStatus().ok())
                == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing);
            candidates.push(CandidateSession {
                session: cur,
                source_id: current_id,
                is_playing,
                playback_info,
                score: 0,
                is_override: false,
            });
        }
    }

    PickedSessions {
        candidates,
        available_sessions: entries,
        sessions_err,
    }
}

fn execute_command(
    session: &GlobalSystemMediaTransportControlsSession,
    cmd: MediaCommand,
) -> Result<bool, windows::core::Error> {
    match cmd {
        MediaCommand::TogglePlayPause => session.TryTogglePlayPauseAsync()?.get(),
        MediaCommand::Next => session.TrySkipNextAsync()?.get(),
        MediaCommand::Previous => session.TrySkipPreviousAsync()?.get(),
        MediaCommand::SeekSeconds(secs) => {
            let ticks = (secs.max(0.0) * 10_000_000.0) as i64;
            session.TryChangePlaybackPositionAsync(ticks)?.get()
        }
        MediaCommand::Refresh => Ok(true),
    }
}

fn set_artwork_eco_qos(enabled: bool) -> bool {
    let mask = if enabled { THREAD_POWER_THROTTLING_EXECUTION_SPEED } else { 0 };
    let qos = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: mask,
        StateMask: mask,
    };
    unsafe {
        SetThreadInformation(
            GetCurrentThread(), ThreadPowerThrottling, (&qos as *const THREAD_POWER_THROTTLING_STATE).cast(),
            std::mem::size_of_val(&qos) as u32,
        ).is_ok()
    }
}

struct CoverState {
    art: Option<Arc<AlbumArt>>,
    previous: Option<(u64, String, String)>,
    revision: u64,
    track_changed_at: Instant,
    retry_at: Instant,
}

impl CoverState {
    fn new() -> Self {
        let now = Instant::now();
        Self { art: None, previous: None, revision: 0, track_changed_at: now, retry_at: now }
    }

    fn begin_track(&mut self) {
        self.art = None;
        self.track_changed_at = Instant::now();
        self.retry_at = self.track_changed_at;
    }

    fn is_waiting_for_new_art(&self) -> bool {
        self.art.is_none() && self.track_changed_at.elapsed() < Duration::from_secs(3)
    }

    fn accepts_thumbnail(&self, fingerprint: u64, app_id: &str, album: &str) -> bool {
        let Some((prior, prior_app, prior_album)) = &self.previous else {
            return true;
        };
        *prior != fingerprint
            || app_id != prior_app
            || (album == prior_album
                && self.track_changed_at.elapsed() >= Duration::from_millis(1200))
    }

    fn fetch(&mut self, thumb_ref: Option<windows::Storage::Streams::IRandomAccessStreamReference>,
             app_id: &str, album: &str) {
        if self.art.is_some() || Instant::now() < self.retry_at {
            return;
        }
        let interval = if self.is_waiting_for_new_art() { 300 } else { 2000 };
        self.retry_at = Instant::now() + Duration::from_millis(interval);
        let Some(decoded_res) = thumb_ref.as_ref().and_then(|thumb| {
            with_thumbnail_bytes(thumb, |bytes| {
                let mut hash = DefaultHasher::new();
                bytes.hash(&mut hash);
                let fingerprint = hash.finish();
                if self.accepts_thumbnail(fingerprint, app_id, album) {
                    let eco_enabled = set_artwork_eco_qos(true);
                    let decoded = AlbumArt::decode(bytes);
                    if eco_enabled {
                        set_artwork_eco_qos(false);
                    }
                    Some((fingerprint, decoded))
                } else {
                    None
                }
            })
        }) else {
            return;
        };
        if let Some((fingerprint, Ok(art))) = decoded_res {
            self.art = Some(Arc::new(art));
            self.revision = self.revision.wrapping_add(1);
            self.previous = Some((fingerprint, app_id.to_owned(), album.to_owned()));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn poll_smtc(
    mgr: &GlobalSystemMediaTransportControlsSessionManager,
    state: &Arc<Mutex<Arc<MediaSnapshot>>>,
    notify_hwnd: &Arc<Mutex<isize>>,
    last_track_key: &mut String,
    last_active_app_id: &mut String,
    cover: &mut CoverState,
    track_rev: &mut u64,
    auto_select: bool,
    manual_source_ids: &[String],
    override_source_id: &str,
    log_state: &mut SmtcLogState,
) -> PollOutcome {
    let picked = pick_session_and_list(
        mgr,
        auto_select,
        manual_source_ids,
        override_source_id,
        last_active_app_id,
    );
    let available_sessions = picked.available_sessions;
    if let Some(err) = picked.sessions_err {
        if log_state.last_get_sessions_err.as_deref() != Some(err.as_str()) {
            logger::warn("SMTC", &format!("GetSessions() failed: {err}"));
            log_state.last_get_sessions_err = Some(err);
        }
        return PollOutcome {
            clear_override: false,
            reset_manager: true,
            active_session: None,
        };
    }
    log_state.last_get_sessions_err = None;
    log_state.log_sessions_if_changed(&available_sessions, auto_select);

    struct ProbedSession {
        title: String,
        artist: String,
        album: String,
        thumb_ref: Option<windows::Storage::Streams::IRandomAccessStreamReference>,
    }

    let (selected, saw_empty_paused, saw_props_error) =
        select_first_valid_candidate(&picked.candidates, |cand| {
            let (title, artist, album, thumb_ref) = match cand
                .session
                .TryGetMediaPropertiesAsync()
                .and_then(|op| op.get())
            {
                Ok(props) => (
                    props.Title().map(|s| s.to_string()).unwrap_or_default(),
                    props.Artist().map(|s| s.to_string()).unwrap_or_default(),
                    props.AlbumTitle().map(|s| s.to_string()).unwrap_or_default(),
                    props.Thumbnail().ok(),
                ),
                Err(err) => {
                    let source_app = friendly_app_name(&cand.source_id);
                    let msg = format!("{source_app}: {err}");
                    if log_state.last_props_err.as_deref() != Some(msg.as_str()) {
                        logger::warn("SMTC", &format!("TryGetMediaPropertiesAsync failed ({msg})"));
                        log_state.last_props_err = Some(msg);
                    }
                    return CandidateProbe::PropsError;
                }
            };

            if is_empty_paused_session(&title, cand.is_playing) {
                return CandidateProbe::EmptyPaused;
            }

            CandidateProbe::Valid(ProbedSession {
                title,
                artist,
                album,
                thumb_ref,
            })
        });

    let Some((selected_idx, probed)) = selected else {
        let clear_override = !override_source_id.is_empty();
        let reason = if saw_empty_paused {
            "empty_title_paused"
        } else if saw_props_error {
            "props_error"
        } else if available_sessions.is_empty() {
            "no_sessions"
        } else if !auto_select {
            "manual_unmatched"
        } else {
            "none_selected"
        };
        if clear_override {
            logger::info(
                "SMTC",
                &format!("Cleared stale session override ({override_source_id}, reason={reason})"),
            );
        }
        log_state.log_session_cleared(available_sessions.len(), auto_select, reason);
        let empty = MediaSnapshot {
            available_sessions,
            ..MediaSnapshot::default()
        };
        publish_media(state, notify_hwnd, empty);
        last_track_key.clear();
        *cover = CoverState::new();
        return PollOutcome {
            clear_override,
            reset_manager: false,
            active_session: None,
        };
    };

    let cand = &picked.candidates[selected_idx];
    let session = &cand.session;
    let app_id = cand.source_id.clone();
    let source_app = friendly_app_name(&app_id);
    let is_playing = cand.is_playing;
    let can_seek = cand
        .playback_info
        .as_ref()
        .and_then(|info| info.Controls().ok())
        .and_then(|c| c.IsPlaybackPositionEnabled().ok())
        .unwrap_or(false);

    let clear_override = !override_source_id.is_empty() && !cand.is_override;
    if clear_override {
        logger::info(
            "SMTC",
            &format!(
                "Cleared stale session override ({override_source_id}) -> fell back to {source_app}",
            ),
        );
    }

    log_state.last_props_err = None;
    log_state.had_active_session = true;

    let ProbedSession {
        title,
        artist,
        album,
        thumb_ref,
    } = probed;

    if is_playing {
        *last_active_app_id = app_id.clone();
    }

    let (position_secs, duration_secs) = read_timeline(session, is_playing);
    let track_key = format!("{app_id}\0{title}\0{artist}");
    let track_changed = track_key != *last_track_key
        || (!album.is_empty() && state.lock().is_ok_and(|previous| {
            !previous.album.is_empty() && previous.album != album
        }));
    if track_changed {
        logger::info("SMTC", &format!("Track -> '{title}' - '{artist}' [{source_app}]"));
        *last_track_key = track_key;
        *track_rev = track_rev.wrapping_add(1);
        cover.begin_track();
    }

    let mut snapshot = MediaSnapshot {
        has_session: true,
        is_playing,
        title: if title.trim().is_empty() { "正在播放".into() } else { title },
        artist,
        album,
        source_app,
        app_id,
        position_secs,
        duration_secs,
        can_seek,
        captured_at: Instant::now(),
        track_revision: *track_rev,
        art_revision: cover.revision,
        art: cover.art.clone(),
        available_sessions,
    };
    if track_changed {
        publish_media(state, notify_hwnd, snapshot.clone());
    }
    cover.fetch(thumb_ref, &snapshot.app_id, &snapshot.album);
    snapshot.art_revision = cover.revision;
    snapshot.art = cover.art.clone();
    publish_media(state, notify_hwnd, snapshot);
    PollOutcome {
        clear_override,
        reset_manager: false,
        active_session: Some(session.clone()),
    }
}

fn publish_media(
    state: &Mutex<Arc<MediaSnapshot>>,
    notify_hwnd: &Arc<Mutex<isize>>,
    next: MediaSnapshot,
) {
    let Ok(mut current) = state.lock() else { return };
    let changed = current.has_session != next.has_session
        || current.is_playing != next.is_playing
        || current.can_seek != next.can_seek
        || current.album != next.album
        || current.track_revision != next.track_revision
        || current.art_revision != next.art_revision
        || current.duration_secs != next.duration_secs
        || current.available_sessions != next.available_sessions
        || (current.live_position_secs() - next.position_secs).abs() > 0.8;
    *Arc::make_mut(&mut *current) = next;
    drop(current);
    if changed {
        post_notify(notify_hwnd);
    }
}

#[cfg(test)]
mod cover_tests {
    use super::*;

    #[test]
    fn stale_thumbnail_cannot_replace_the_new_track_placeholder() {
        let mut cover = CoverState::new();
        cover.previous = Some((7, "player".into(), "album A".into()));
        cover.begin_track();
        assert!(!cover.accepts_thumbnail(7, "player", "album B"));
        assert!(!cover.accepts_thumbnail(7, "player", "album A"));
        assert!(cover.accepts_thumbnail(8, "player", "album B"));

        cover.track_changed_at -= Duration::from_secs(2);
        assert!(cover.accepts_thumbnail(7, "player", "album A"));
        assert!(!cover.accepts_thumbnail(7, "player", ""));
        assert!(cover.accepts_thumbnail(7, "another player", "album A"));
        assert!(!cover.accepts_thumbnail(7, "player", "album B"));

        cover.previous = Some((9, "cloudmusic.exe".into(), String::new()));
        cover.begin_track();
        assert!(!cover.accepts_thumbnail(9, "cloudmusic.exe", ""));
        cover.track_changed_at -= Duration::from_millis(1300);
        assert!(cover.accepts_thumbnail(9, "cloudmusic.exe", ""));
    }
}

fn read_timeline(
    session: &GlobalSystemMediaTransportControlsSession,
    is_playing: bool,
) -> (f64, f64) {
    let Ok(tl) = session.GetTimelineProperties() else {
        return (0.0, 0.0);
    };
    let (Ok(start), Ok(end), Ok(pos)) = (tl.StartTime(), tl.EndTime(), tl.Position()) else {
        return (0.0, 0.0);
    };
    if end.Duration <= start.Duration {
        return (0.0, 0.0);
    }
    let duration_secs = end.Duration.saturating_sub(start.Duration) as f64 / 10_000_000.0;
    let mut pos_secs = pos.Duration.saturating_sub(start.Duration) as f64 / 10_000_000.0;

    if is_playing {
        if let Ok(last_upd) = tl.LastUpdatedTime() {
            if last_upd.UniversalTime > 0 {
                let now_ft = current_filetime_100ns();
                let delta_ticks = now_ft - last_upd.UniversalTime;
                if delta_ticks > 0 && delta_ticks < 3_600_000_000_000 {
                    pos_secs += (delta_ticks as f64) / 10_000_000.0;
                }
            }
        }
    }
    (pos_secs.clamp(0.0, duration_secs), duration_secs)
}

fn current_filetime_100ns() -> i64 {
    use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    unsafe {
        let ft = GetSystemTimeAsFileTime();
        ((ft.dwHighDateTime as i64) << 32) | (ft.dwLowDateTime as u32 as i64)
    }
}

fn with_thumbnail_bytes<R>(
    thumb: &windows::Storage::Streams::IRandomAccessStreamReference,
    f: impl FnOnce(&[u8]) -> R,
) -> Option<R> {
    use windows::core::Interface;
    use windows::Win32::System::WinRT::IBufferByteAccess;

    let stream = thumb.OpenReadAsync().ok()?.get().ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > 8 * 1024 * 1024 {
        return None;
    }
    let size_u32 = size as u32;
    let buffer = Buffer::Create(size_u32).ok()?;
    let filled = stream
        .ReadAsync(&buffer, size_u32, InputStreamOptions::None)
        .ok()?
        .get()
        .ok()?;
    let len = filled.Length().ok()? as usize;
    if len == 0 {
        return None;
    }
    if let Ok(access) = filled.cast::<IBufferByteAccess>() {
        if let Ok(ptr) = unsafe { access.Buffer() } {
            if !ptr.is_null() {
                let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
                return Some(f(slice));
            }
        }
    }
    let reader = windows::Storage::Streams::DataReader::FromBuffer(&filled).ok()?;
    let mut bytes = vec![0u8; len];
    reader.ReadBytes(&mut bytes).ok()?;
    Some(f(&bytes))
}

pub(crate) fn friendly_app_name(aumid: &str) -> String {
    let lower = aumid.to_lowercase();
    if lower.contains("cloudmusic") || lower.contains("netease") || lower.contains("163") {
        "网易云音乐".into()
    } else if lower.contains("qqmusic") {
        "QQ 音乐".into()
    } else if lower.contains("kugou") {
        "酷狗音乐".into()
    } else if lower.contains("kuwo") {
        "酷我音乐".into()
    } else if lower.contains("soda") || lower.contains("qishui") || lower.contains("汽水") {
        "汽水音乐".into()
    } else if lower.contains("spotify") {
        "Spotify".into()
    } else if lower.contains("applemusic") || lower.contains("itunes") {
        "Apple Music".into()
    } else if lower.contains("yesplay") {
        "YesPlayMusic".into()
    } else if lower.contains("lx-music") {
        "LX Music".into()
    } else if lower.contains("foobar") {
        "foobar2000".into()
    } else if lower.contains("potplayer") {
        "PotPlayer".into()
    } else if lower.contains("msedge") {
        "Edge".into()
    } else if lower.contains("chrome") {
        "Chrome".into()
    } else if lower.contains("firefox") {
        "Firefox".into()
    } else if lower.contains("bilibili") {
        "哔哩哔哩".into()
    } else {
        let base = aumid
            .rsplit(['\\', '/', '!'])
            .next()
            .unwrap_or(aumid)
            .trim_end_matches(".exe")
            .trim_end_matches(".EXE");
        if base.is_empty() {
            "系统媒体".into()
        } else {
            base.to_string()
        }
    }
}

#[cfg(test)]
mod manual_score_tests {
    use std::sync::Mutex;

    use super::{
        clear_override_if_matching, is_empty_paused_session, manual_session_score,
        select_first_valid_candidate, session_state_rank, CandidateProbe,
    };

    #[test]
    fn playback_state_always_beats_order_and_earlier_wins_ties() {
        assert!(manual_session_score(20, true, false) > manual_session_score(0, false, true));
        assert!(manual_session_score(20, false, true) > manual_session_score(0, false, false));
        assert!(manual_session_score(0, true, false) > manual_session_score(1, true, false));
        assert!(manual_session_score(0, false, true) > manual_session_score(1, false, true));
        assert!(manual_session_score(0, false, false) > manual_session_score(1, false, false));
    }

    #[test]
    fn stale_empty_or_unreadable_override_clears_and_falls_back_to_playing_session() {
        assert!(session_state_rank(true, false) > session_state_rank(false, true));
        assert!(session_state_rank(false, true) > session_state_rank(false, false));
        assert!(is_empty_paused_session("   ", false));
        assert!(!is_empty_paused_session("", true));
        assert!(!is_empty_paused_session("旅行的意义", false));

        let cands = [
            ("msedge.exe", true, CandidateProbe::EmptyPaused),
            ("bilimusic-desktop.exe", false, CandidateProbe::Valid("旅行的意义")),
        ];
        let (sel, saw_empty, saw_err) = select_first_valid_candidate(&cands, |c| c.2);
        assert_eq!(sel, Some((1, "旅行的意义")));
        assert!(!cands[sel.unwrap().0].1);
        assert!(saw_empty);
        assert!(!saw_err);

        let cands_err = [
            ("msedge.exe", true, CandidateProbe::PropsError),
            ("bilimusic-desktop.exe", false, CandidateProbe::Valid("清明雨上")),
        ];
        let (sel2, saw_empty2, saw_err2) = select_first_valid_candidate(&cands_err, |c| c.2);
        assert_eq!(sel2, Some((1, "清明雨上")));
        assert!(!cands_err[sel2.unwrap().0].1);
        assert!(!saw_empty2);
        assert!(saw_err2);

        let same_app = [
            ("msedge.exe", true, CandidateProbe::EmptyPaused),
            ("msedge.exe", true, CandidateProbe::Valid("BiliMusic")),
        ];
        let (sel3, _, _) = select_first_valid_candidate(&same_app, |c| c.2);
        assert_eq!(sel3, Some((1, "BiliMusic")));
        assert!(same_app[sel3.unwrap().0].1);
    }

    #[test]
    fn clear_override_only_clears_matching_source_id() {
        let sel = Mutex::new((true, Vec::new(), "new-player.exe".to_string(), 1u64));
        assert!(!clear_override_if_matching(&sel, "stale-player.exe"));
        assert_eq!(sel.lock().unwrap().2, "new-player.exe");
        assert_eq!(sel.lock().unwrap().3, 1);

        assert!(clear_override_if_matching(&sel, "NEW-PLAYER.EXE"));
        assert!(sel.lock().unwrap().2.is_empty());
        assert_eq!(sel.lock().unwrap().3, 1);
    }
}
