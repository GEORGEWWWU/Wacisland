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
    pub playback_rate: f64,
    pub art_aspect_ratio: f32,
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
            playback_rate: 1.0,
            art_aspect_ratio: 0.0,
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
        let elapsed = if self.is_playing {
            self.captured_at.elapsed().as_secs_f64()
        } else {
            0.0
        };
        extrapolate_position_secs(self.position_secs, self.duration_secs, elapsed, self.playback_rate)
    }

    pub fn progress_ratio(&self) -> f32 {
        if !self.has_timeline() {
            return 0.0;
        }
        (self.live_position_secs() / self.duration_secs).clamp(0.0, 1.0) as f32
    }

    /// 判断当前快照是否疑似浏览器插播广告（用于保护上一首歌词状态不被冲掉）
    pub fn is_likely_browser_ad(&self) -> bool {
        if !self.has_session || !crate::lyrics::scoring::is_browser_app(&self.app_id) {
            return false;
        }
        if !self.duration_secs.is_finite() || self.duration_secs <= 1.0 || self.duration_secs >= 35.0 {
            return false;
        }
        let cleaned_artist = crate::lyrics::scoring::clean_artist(&self.artist);
        let no_valid_artist = cleaned_artist.is_empty()
            || is_browser_ad_placeholder_artist(&cleaned_artist);
        no_valid_artist || is_browser_ad_title(&self.title)
    }
}

/// 清洗并钳位播放倍速到 [0.25, 4.0]，异常值回退 1.0
fn sanitize_playback_rate(raw: Option<f64>) -> f64 {
    match raw {
        Some(v) if v.is_finite() && v > 0.0 => v.clamp(0.25, 4.0),
        _ => 1.0,
    }
}

fn read_playback_rate(info: &GlobalSystemMediaTransportControlsSessionPlaybackInfo) -> f64 {
    let raw = info.PlaybackRate().ok().and_then(|r| r.Value().ok());
    sanitize_playback_rate(raw)
}

fn extrapolate_position_secs(pos_secs: f64, duration_secs: f64, delta_secs: f64, playback_rate: f64) -> f64 {
    let rate = sanitize_playback_rate(Some(playback_rate));
    let delta = if delta_secs.is_finite() && delta_secs > 0.0 {
        delta_secs * rate
    } else {
        0.0
    };
    (pos_secs + delta).clamp(0.0, duration_secs)
}

fn is_browser_ad_placeholder_artist(artist: &str) -> bool {
    let lower = crate::lyrics::scoring::to_simplified_chinese(artist.trim()).to_lowercase();
    matches!(
        lower.as_str(),
        "youtube" | "youtube ads" | "google ads" | "广告" | "商业广告" | "推广" | "赞助" | "ad" | "ads" | "sponsored"
    )
}

fn is_browser_ad_title(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() || trimmed == "正在播放" {
        return true;
    }
    let simp = crate::lyrics::scoring::to_simplified_chinese(trimmed).to_lowercase();
    if matches!(
        simp.as_str(),
        "youtube" | "youtube music" | "bilibili" | "哔哩哔哩" | "video will play after ad"
    ) {
        return true;
    }
    if ["广告", "商业广告", "推广", "贴片", "赞助"]
        .iter()
        .any(|k| simp.contains(k))
    {
        return true;
    }
    ["ad", "ads", "advertisement", "sponsored", "preroll", "pre-roll"]
        .iter()
        .any(|w| crate::lyrics::scoring::contains_ascii_word_ignore_case(&simp, w))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MediaCommand {
    TogglePlayPause,
    Next,
    Previous,
    SeekSeconds(f64),
    Refresh,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionSelection {
    auto_select: bool,
    manual_source_ids: Vec<String>,
    override_source_id: String,
    generation: u64,
}

impl Default for SessionSelection {
    fn default() -> Self {
        Self {
            auto_select: true,
            manual_source_ids: Vec::new(),
            override_source_id: String::new(),
            generation: 0,
        }
    }
}

/// 保证当前线程的 COM/WinRT 物件全部释放后再调用 CoUninitialize
struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init_mta() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self {
            should_uninit: hr.is_ok(),
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// 连续多少次轮询处于空标题暂停或属性读取失败才清除手动覆盖会话
const OVERRIDE_CLEAR_GRACE_POLLS: u32 = 3;

pub struct SmtcController {
    state: Arc<Mutex<Arc<MediaSnapshot>>>,
    selection: Arc<Mutex<SessionSelection>>,
    cmd_tx: Sender<MediaCommand>,
    stop: Arc<AtomicBool>,
    notify_hwnd: Arc<Mutex<isize>>,
}

impl SmtcController {
    pub fn start(auto_select: bool, manual_source_ids: Vec<String>) -> Self {
        let state = Arc::new(Mutex::new(Arc::new(MediaSnapshot::default())));
        let selection = Arc::new(Mutex::new(SessionSelection {
            auto_select,
            manual_source_ids,
            override_source_id: String::new(),
            generation: 0,
        }));
        let (cmd_tx, cmd_rx) = mpsc::channel::<MediaCommand>();
        let stop = Arc::new(AtomicBool::new(false));
        let notify_hwnd = Arc::new(Mutex::new(0isize));

        let s_clone = Arc::clone(&state);
        let sel_clone = Arc::clone(&selection);
        let stop_clone = Arc::clone(&stop);
        let hwnd_clone = Arc::clone(&notify_hwnd);

        let _ = thread::Builder::new()
            .name("wacisland-smtc".into())
            .stack_size(1024 * 1024)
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
            if guard.auto_select != auto
                || guard.manual_source_ids != manual_source_ids
                || !guard.override_source_id.is_empty()
            {
                guard.auto_select = auto;
                guard.manual_source_ids = manual_source_ids;
                guard.override_source_id.clear();
                guard.generation = guard.generation.wrapping_add(1);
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
            guard.override_source_id = entry.source_id.clone();
            guard.generation = guard.generation.wrapping_add(1);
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
    selection: &Mutex<SessionSelection>,
    override_source_id: &str,
) -> bool {
    if let Ok(mut guard) = selection.lock() {
        if guard.override_source_id.eq_ignore_ascii_case(override_source_id) {
            guard.override_source_id.clear();
            guard.generation = guard.generation.wrapping_add(1);
            return true;
        }
    }
    false
}

/// 合并队列中连续重复的 SeekSeconds（仅留最后一笔）并移除多余的 Refresh
fn coalesce_media_commands(
    first: MediaCommand,
    rest: impl IntoIterator<Item = MediaCommand>,
) -> Vec<MediaCommand> {
    let mut out = Vec::new();
    for cmd in std::iter::once(first).chain(rest) {
        match cmd {
            // 循环处理完命令后会立即执行一次 poll_smtc，因此多余的 Refresh 可直接折叠
            MediaCommand::Refresh => {}
            MediaCommand::SeekSeconds(_) => {
                if matches!(out.last(), Some(MediaCommand::SeekSeconds(_))) {
                    *out.last_mut().unwrap() = cmd;
                } else {
                    out.push(cmd);
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// 判断 execute_command 返回 Ok(false) 后是否应保留缓存会话（true）或视作已失效并触发回退（false）
fn classify_command_false(
    playback_info_ok: bool,
    is_closed: bool,
    _cmd_supported: Option<bool>,
    probe_valid: bool,
) -> bool {
    playback_info_ok && !is_closed && probe_valid
}

/// 判断覆盖会话失败时是否应清除 override（消失立即清；仍在列表则需连续失败达到宽限次数）
fn should_clear_override_with_grace(
    override_present: bool,
    fail_streak: u32,
) -> bool {
    !override_present || fail_streak >= OVERRIDE_CLEAR_GRACE_POLLS
}

struct ProbedSession {
    title: String,
    artist: String,
    album: String,
    thumb_ref: Option<windows::Storage::Streams::IRandomAccessStreamReference>,
}

fn probe_candidate_properties(
    cand: &CandidateSession,
    log_state: &mut SmtcLogState,
) -> CandidateProbe<ProbedSession> {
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
}

fn is_session_healthy_after_false(
    session: &GlobalSystemMediaTransportControlsSession,
    cmd: MediaCommand,
) -> bool {
    let Ok(info) = session.GetPlaybackInfo() else {
        return false;
    };
    let Ok(status) = info.PlaybackStatus() else {
        return false;
    };
    let is_closed = status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Closed;
    let is_playing = status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
    let cmd_supported = info.Controls().ok().and_then(|controls| match cmd {
        MediaCommand::TogglePlayPause => controls
            .IsPlayPauseToggleEnabled()
            .ok()
            .or_else(|| controls.IsPlayEnabled().ok())
            .or_else(|| controls.IsPauseEnabled().ok()),
        MediaCommand::Next => controls.IsNextEnabled().ok(),
        MediaCommand::Previous => controls.IsPreviousEnabled().ok(),
        MediaCommand::SeekSeconds(_) => controls.IsPlaybackPositionEnabled().ok(),
        MediaCommand::Refresh => Some(true),
    });
    // 直播等健康会话不支援 Next/Seek 时仍应保留缓存，提前返回省去一次 TryGetMediaPropertiesAsync IPC
    if !matches!(cmd, MediaCommand::TogglePlayPause)
        && cmd_supported == Some(false)
        && !is_closed
    {
        return true;
    }
    let probe_valid = match session.TryGetMediaPropertiesAsync().and_then(|op| op.get()) {
        Ok(props) => {
            let title = props.Title().map(|s| s.to_string()).unwrap_or_default();
            !is_empty_paused_session(&title, is_playing)
        }
        Err(_) => false,
    };
    classify_command_false(true, is_closed, cmd_supported, probe_valid)
}

struct SmtcWorkerState {
    state: Arc<Mutex<Arc<MediaSnapshot>>>,
    selection: Arc<Mutex<SessionSelection>>,
    notify_hwnd: Arc<Mutex<isize>>,
    manager: Option<GlobalSystemMediaTransportControlsSessionManager>,
    active_session: Option<GlobalSystemMediaTransportControlsSession>,
    active_sel_gen: u64,
    consecutive_session_errs: u32,
    last_track_key: String,
    last_active_app_id: String,
    cover: CoverState,
    track_rev: u64,
    log_state: SmtcLogState,
    override_fail_streak: u32,
    override_fail_source: String,
}

impl SmtcWorkerState {
    fn new(
        state: Arc<Mutex<Arc<MediaSnapshot>>>,
        selection: Arc<Mutex<SessionSelection>>,
        notify_hwnd: Arc<Mutex<isize>>,
    ) -> Self {
        Self {
            state,
            selection,
            notify_hwnd,
            manager: None,
            active_session: None,
            active_sel_gen: u64::MAX,
            consecutive_session_errs: 0,
            last_track_key: String::new(),
            last_active_app_id: String::new(),
            cover: CoverState::new(),
            track_rev: 0,
            log_state: SmtcLogState::default(),
            override_fail_streak: 0,
            override_fail_source: String::new(),
        }
    }

    fn current_selection(&self) -> SessionSelection {
        self.selection
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn ensure_manager(&mut self) {
        if self.manager.is_some() {
            return;
        }
        match GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
            .and_then(|op| op.get())
        {
            Ok(mgr) => {
                logger::info("SMTC", "SessionManager acquired");
                self.log_state.last_mgr_err = None;
                self.manager = Some(mgr);
            }
            Err(err) => {
                let msg = format!("{err}");
                if self.log_state.last_mgr_err.as_deref() != Some(msg.as_str()) {
                    logger::warn("SMTC", &format!("SessionManager::RequestAsync failed: {msg}"));
                    self.log_state.last_mgr_err = Some(msg);
                }
            }
        }
    }

    fn reset_override_grace(&mut self) {
        self.override_fail_streak = 0;
        self.override_fail_source.clear();
    }

    fn record_override_failure(&mut self, override_source_id: &str, override_present: bool) -> bool {
        if override_source_id.is_empty() {
            self.reset_override_grace();
            return false;
        }
        if !override_present {
            self.reset_override_grace();
            return true;
        }
        if self.override_fail_source.eq_ignore_ascii_case(override_source_id) {
            self.override_fail_streak = self.override_fail_streak.saturating_add(1);
        } else {
            self.override_fail_source = override_source_id.to_owned();
            self.override_fail_streak = 1;
        }
        if should_clear_override_with_grace(true, self.override_fail_streak) {
            self.reset_override_grace();
            true
        } else {
            false
        }
    }

    fn handle_command(&mut self, cmd: MediaCommand) {
        let mut reset_mgr = false;
        let cur_sel_gen = self.selection.lock().map(|g| g.generation).unwrap_or(0);
        if self.active_sel_gen != cur_sel_gen {
            self.active_session = None;
        }
        let mut handled = false;
        if let Some(ref cached) = self.active_session {
            match execute_command(cached, cmd) {
                Ok(true) => handled = true,
                Ok(false) => {
                    if is_session_healthy_after_false(cached, cmd) {
                        handled = true;
                    } else {
                        self.active_session = None;
                    }
                }
                Err(_) => {
                    self.active_session = None;
                }
            }
        }
        if !handled {
            // 退避期收到按键时立即尝试重建 SessionManager，避免吞掉用户按键
            self.ensure_manager();
            if let Some(ref mgr) = self.manager {
                let sel = self.current_selection();
                let picked = pick_session_and_list(
                    mgr,
                    sel.auto_select,
                    &sel.manual_source_ids,
                    &sel.override_source_id,
                    &self.last_active_app_id,
                );
                if picked.sessions_err.is_some() {
                    reset_mgr = true;
                } else {
                    let (selected, _, _) =
                        select_first_valid_candidate(&picked.candidates, |cand| {
                            probe_candidate_properties(cand, &mut self.log_state)
                        });
                    if let Some((idx, _)) = selected {
                        let target = &picked.candidates[idx].session;
                        if matches!(execute_command(target, cmd), Ok(true)) {
                            self.active_session = Some(target.clone());
                            self.active_sel_gen = sel.generation;
                        }
                    }
                }
            }
        }
        if reset_mgr {
            logger::warn("SMTC", "Dropping disconnected SessionManager after command failure");
            self.manager = None;
            self.active_session = None;
        }
    }

    fn clear_active_snapshot(&mut self, available_sessions: Vec<SmtcSessionEntry>) {
        let empty = MediaSnapshot {
            available_sessions,
            ..MediaSnapshot::default()
        };
        publish_media(&self.state, &self.notify_hwnd, empty);
        self.last_track_key.clear();
        self.cover = CoverState::new();
    }

    fn poll_once(&mut self) {
        self.ensure_manager();

        let sel = self.current_selection();
        let reset_mgr = self.manager.is_some() && self.poll_smtc(&sel);
        let session_err_this_poll = self.manager.is_none() || reset_mgr;
        if reset_mgr {
            logger::warn("SMTC", "Dropping disconnected SessionManager; will reacquire on next poll");
            self.manager = None;
            self.active_session = None;
        }
        if session_err_this_poll {
            self.active_session = None;
            self.consecutive_session_errs = self.consecutive_session_errs.saturating_add(1);
            if self.consecutive_session_errs >= 3
                && self
                    .state
                    .lock()
                    .is_ok_and(|s| s.has_session || !s.available_sessions.is_empty())
            {
                logger::warn(
                    "SMTC",
                    "Clearing stale media snapshot after 3 consecutive SMTC session errors",
                );
                self.log_state
                    .log_session_cleared(0, sel.auto_select, "sessions_error");
                self.clear_active_snapshot(Vec::new());
            }
        }
    }
}

fn smtc_worker_loop(
    state: Arc<Mutex<Arc<MediaSnapshot>>>,
    selection: Arc<Mutex<SessionSelection>>,
    cmd_rx: Receiver<MediaCommand>,
    stop: Arc<AtomicBool>,
    notify_hwnd: Arc<Mutex<isize>>,
) {
    logger::ensure_thread_stack_guarantee();
    // _com_guard 必须声明在 worker（含全部 WinRT/COM 句柄）之前，确保逆序 drop 时最后才 CoUninitialize
    let _com_guard = ComGuard::init_mta();
    unsafe {
        let priority = MEMORY_PRIORITY_INFORMATION { MemoryPriority: MEMORY_PRIORITY_BELOW_NORMAL };
        let _ = SetThreadInformation(
            GetCurrentThread(), ThreadMemoryPriority, (&priority as *const MEMORY_PRIORITY_INFORMATION).cast(),
            std::mem::size_of_val(&priority) as u32,
        );
    }

    let mut worker = SmtcWorkerState::new(state, selection, notify_hwnd);
    let mut last_poll = Instant::now() - Duration::from_secs(10);

    while !stop.load(Ordering::Relaxed) {
        let poll_interval = if worker.consecutive_session_errs > 0 {
            Duration::from_secs(3)
        } else if worker.cover.is_waiting_for_new_art() {
            Duration::from_millis(350)
        } else {
            let (playing, has_sess) = worker.state.lock().map(|s| (s.is_playing, s.has_session)).unwrap_or((false, false));
            Duration::from_millis(if playing { 650 } else if has_sess { 1200 } else { 3000 })
        };

        let wait_time = poll_interval.saturating_sub(last_poll.elapsed());

        match cmd_rx.recv_timeout(wait_time) {
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Ok(first_cmd) => {
                let cmds = coalesce_media_commands(first_cmd, cmd_rx.try_iter());
                if !cmds.is_empty() {
                    for cmd in cmds {
                        worker.handle_command(cmd);
                    }
                    thread::sleep(Duration::from_millis(90));
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        if stop.load(Ordering::Relaxed) {
            break;
        }

        worker.poll_once();
        // 在阻塞 WinRT IPC 结束后更新时间戳，避免单次卡顿引发零间隔连打
        last_poll = Instant::now();
    }
}

fn is_dedicated_music_player(aumid: &str) -> bool {
    const PLAYERS: &[&str] = &[
        "cloudmusic", "qqmusic", "kugou", "kuwo", "spotify", "applemusic", "foobar", "musicbee", "potplayer",
        "lx-music", "yesplaymusic", "saltplayer", "aimp", "itunes", "tidal", "groove", "zune", "soda", "qishui", "汽水",
    ];
    let lower = aumid.to_ascii_lowercase();
    PLAYERS.iter().any(|k| lower.contains(k))
}

#[inline]
fn session_state_rank(is_playing: bool, is_paused: bool) -> i32 {
    if is_playing { 2 } else { i32::from(is_paused) }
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
    aspect_ratio: f32,
    previous: Option<(u64, String, String)>,
    revision: u64,
    track_changed_at: Instant,
    retry_at: Instant,
}

impl CoverState {
    fn new() -> Self {
        let now = Instant::now();
        Self { art: None, aspect_ratio: 0.0, previous: None, revision: 0, track_changed_at: now, retry_at: now }
    }

    fn begin_track(&mut self) {
        self.art = None;
        self.aspect_ratio = 0.0;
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
                    let aspect_ratio = probe_image_aspect_ratio_or_wic(bytes);
                    let decoded = AlbumArt::decode(bytes);
                    if eco_enabled {
                        set_artwork_eco_qos(false);
                    }
                    Some((fingerprint, aspect_ratio, decoded))
                } else {
                    None
                }
            })
        }) else {
            return;
        };
        if let Some((fingerprint, aspect_ratio, Ok(art))) = decoded_res {
            self.art = Some(Arc::new(art));
            self.aspect_ratio = aspect_ratio;
            self.revision = self.revision.wrapping_add(1);
            self.previous = Some((fingerprint, app_id.to_owned(), album.to_owned()));
        }
    }
}

/// 从常见图片文件头零分配解析原始宽高比 w/h（未知或异常返回 None）
fn probe_image_aspect_ratio(bytes: &[u8]) -> Option<f32> {
    let (w, h) = if bytes.len() >= 24 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        (
            u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
            u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]),
        )
    } else if bytes.len() >= 10 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        (
            u16::from_le_bytes([bytes[6], bytes[7]]) as u32,
            u16::from_le_bytes([bytes[8], bytes[9]]) as u32,
        )
    } else if bytes.len() >= 26 && &bytes[..2] == b"BM" {
        let bw = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]).unsigned_abs();
        let bh = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).unsigned_abs();
        (bw, bh)
    } else if bytes.len() >= 30 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        probe_webp_dimensions(bytes)?
    } else if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        probe_jpeg_dimensions(bytes)?
    } else {
        return None;
    };
    aspect_ratio_from_dims(w, h)
}

fn aspect_ratio_from_dims(w: u32, h: u32) -> Option<f32> {
    if w == 0 || h == 0 {
        return None;
    }
    let ratio = w as f32 / h as f32;
    if ratio.is_finite() && (0.1..=10.0).contains(&ratio) {
        Some(ratio)
    } else {
        None
    }
}

fn probe_webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    match &bytes[12..16] {
        b"VP8 " if bytes.len() >= 30 && bytes[23..26] == [0x9d, 0x01, 0x2a] => {
            let w = (u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF) as u32;
            let h = (u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF) as u32;
            Some((w, h))
        }
        b"VP8L" if bytes.len() >= 25 && bytes[20] == 0x2f => {
            let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            Some((w, h))
        }
        b"VP8X" if bytes.len() >= 30 => {
            let w = (bytes[24] as u32 | ((bytes[25] as u32) << 8) | ((bytes[26] as u32) << 16)) + 1;
            let h = (bytes[27] as u32 | ((bytes[28] as u32) << 8) | ((bytes[29] as u32) << 16)) + 1;
            Some((w, h))
        }
        _ => None,
    }
}

fn probe_jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2usize;
    while i + 1 < bytes.len() {
        while i < bytes.len() && bytes[i] != 0xFF {
            i += 1;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if matches!(marker, 0x01 | 0xD0..=0xD8) {
            continue;
        }
        if i + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            break;
        }
        let is_sof = matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF);
        if is_sof && seg_len >= 7 {
            let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
            let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            return Some((w, h));
        }
        i += seg_len;
    }
    None
}

/// 优先走轻量头解析，未识别格式再通过 WIC 仅读取帧尺寸（不解码像素）
fn probe_image_aspect_ratio_or_wic(bytes: &[u8]) -> f32 {
    if let Some(r) = probe_image_aspect_ratio(bytes) {
        return r;
    }
    wic_probe_aspect_ratio(bytes).unwrap_or(0.0)
}

fn wic_probe_aspect_ratio(bytes: &[u8]) -> Option<f32> {
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, IWICImagingFactory, WICDecodeMetadataCacheOnDemand,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::SHCreateMemStream;

    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = SHCreateMemStream(Some(bytes))?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        aspect_ratio_from_dims(w, h)
    }
}

impl SmtcWorkerState {
    /// 执行一次 SMTC 轮询；返回 true 表示 SessionManager 已断开需重建
    fn poll_smtc(&mut self, sel: &SessionSelection) -> bool {
        let Some(ref mgr) = self.manager else {
            return true;
        };
        let auto_select = sel.auto_select;
        let manual_source_ids = &sel.manual_source_ids;
        let override_source_id = sel.override_source_id.as_str();

        let picked = pick_session_and_list(
            mgr,
            auto_select,
            manual_source_ids,
            override_source_id,
            &self.last_active_app_id,
        );
        let available_sessions = picked.available_sessions;
        if let Some(err) = picked.sessions_err {
            if self.log_state.last_get_sessions_err.as_deref() != Some(err.as_str()) {
                logger::warn("SMTC", &format!("GetSessions() failed: {err}"));
                self.log_state.last_get_sessions_err = Some(err);
            }
            return true;
        }
        self.log_state.last_get_sessions_err = None;
        self.log_state.log_sessions_if_changed(&available_sessions, auto_select);

        let override_present = !override_source_id.is_empty()
            && picked.candidates.iter().any(|c| c.is_override);

        let (selected, saw_empty_paused, saw_props_error) =
            select_first_valid_candidate(&picked.candidates, |cand| {
                probe_candidate_properties(cand, &mut self.log_state)
            });

        let Some((selected_idx, probed)) = selected else {
            let clear_override = self.record_override_failure(override_source_id, override_present);
            let reason = if saw_empty_paused { "empty_title_paused" }
                else if saw_props_error { "props_error" }
                else if available_sessions.is_empty() { "no_sessions" }
                else if !auto_select { "manual_unmatched" }
                else { "none_selected" };
            if clear_override {
                logger::info(
                    "SMTC",
                    &format!("Cleared stale session override ({override_source_id}, reason={reason})"),
                );
                clear_override_if_matching(&self.selection, override_source_id);
            }
            self.log_state
                .log_session_cleared(available_sessions.len(), auto_select, reason);
            self.clear_active_snapshot(available_sessions);
            self.consecutive_session_errs = 0;
            self.active_session = None;
            self.active_sel_gen = sel.generation;
            return false;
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
        let playback_rate = cand
            .playback_info
            .as_ref()
            .map(read_playback_rate)
            .or_else(|| session.GetPlaybackInfo().ok().map(|info| read_playback_rate(&info)))
            .unwrap_or(1.0);

        if !override_source_id.is_empty() && !cand.is_override {
            if self.record_override_failure(override_source_id, override_present) {
                logger::info(
                    "SMTC",
                    &format!(
                        "Cleared stale session override ({override_source_id}) -> fell back to {source_app}",
                    ),
                );
                clear_override_if_matching(&self.selection, override_source_id);
            }
        } else {
            self.reset_override_grace();
        }

        self.log_state.last_props_err = None;
        self.log_state.had_active_session = true;

        let ProbedSession {
            title,
            artist,
            album,
            thumb_ref,
        } = probed;

        if is_playing {
            self.last_active_app_id = app_id.clone();
        }

        let (position_secs, duration_secs) = read_timeline(session, is_playing, playback_rate);
        let track_key = format!("{app_id}\0{title}\0{artist}");
        let track_changed = track_key != self.last_track_key
            || (!album.is_empty()
                && self.state.lock().is_ok_and(|previous| {
                    !previous.album.is_empty() && previous.album != album
                }));
        if track_changed {
            logger::info("SMTC", &format!("Track -> '{title}' - '{artist}' [{source_app}]"));
            self.last_track_key = track_key;
            self.track_rev = self.track_rev.wrapping_add(1);
            self.cover.begin_track();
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
            playback_rate,
            art_aspect_ratio: self.cover.aspect_ratio,
            can_seek,
            captured_at: Instant::now(),
            track_revision: self.track_rev,
            art_revision: self.cover.revision,
            art: self.cover.art.clone(),
            available_sessions,
        };
        if track_changed {
            publish_media(&self.state, &self.notify_hwnd, snapshot.clone());
        }
        self.cover.fetch(thumb_ref, &snapshot.app_id, &snapshot.album);
        snapshot.art_aspect_ratio = self.cover.aspect_ratio;
        snapshot.art_revision = self.cover.revision;
        snapshot.art = self.cover.art.clone();
        publish_media(&self.state, &self.notify_hwnd, snapshot);
        self.consecutive_session_errs = 0;
        self.active_session = Some(session.clone());
        self.active_sel_gen = sel.generation;
        false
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
        || (current.playback_rate - next.playback_rate).abs() > 0.01
        || (current.art_aspect_ratio - next.art_aspect_ratio).abs() > 0.01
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
    playback_rate: f64,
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
    let pos_secs = pos.Duration.saturating_sub(start.Duration) as f64 / 10_000_000.0;
    let mut delta_secs = 0.0;

    if is_playing {
        if let Ok(last_upd) = tl.LastUpdatedTime() {
            if last_upd.UniversalTime > 0 {
                let now_ft = current_filetime_100ns();
                let delta_ticks = now_ft - last_upd.UniversalTime;
                if delta_ticks > 0 && delta_ticks < 3_600_000_000_000 {
                    delta_secs = (delta_ticks as f64) / 10_000_000.0;
                }
            }
        }
    }
    (
        extrapolate_position_secs(pos_secs, duration_secs, delta_secs, playback_rate),
        duration_secs,
    )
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
    let cap = filled.Capacity().ok()? as usize;
    let len = (filled.Length().ok()? as usize).min(cap);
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
    const MAP: &[(&[&str], &str)] = &[
        (&["cloudmusic", "netease", "163"], "网易云音乐"), (&["qqmusic"], "QQ 音乐"), (&["kugou"], "酷狗音乐"),
        (&["kuwo"], "酷我音乐"), (&["soda", "qishui", "汽水"], "汽水音乐"), (&["spotify"], "Spotify"),
        (&["applemusic", "itunes"], "Apple Music"), (&["yesplay"], "YesPlayMusic"), (&["lx-music"], "LX Music"),
        (&["foobar"], "foobar2000"), (&["potplayer"], "PotPlayer"), (&["msedge"], "Edge"),
        (&["chrome"], "Chrome"), (&["firefox"], "Firefox"), (&["bilibili"], "哔哩哔哩"),
    ];
    let lower = aumid.to_lowercase();
    if let Some(&(_, name)) = MAP.iter().find(|&&(keys, _)| keys.iter().any(|k| lower.contains(k))) {
        return name.into();
    }
    let base = aumid.rsplit(['\\', '/', '!']).next().unwrap_or(aumid).trim_end_matches(".exe").trim_end_matches(".EXE");
    if base.is_empty() { "系统媒体".into() } else { base.to_string() }
}

#[cfg(test)]
mod manual_score_tests {
    use std::sync::Mutex;

    use super::{
        classify_command_false, clear_override_if_matching, coalesce_media_commands,
        is_empty_paused_session, manual_session_score, select_first_valid_candidate,
        session_state_rank, should_clear_override_with_grace, CandidateProbe, MediaCommand,
        SessionSelection, OVERRIDE_CLEAR_GRACE_POLLS,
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

        for (cands, expected_title, expected_playing, exp_empty, exp_err) in [
            (
                [
                    ("msedge.exe", true, CandidateProbe::EmptyPaused),
                    ("bilimusic-desktop.exe", false, CandidateProbe::Valid("旅行的意义")),
                ],
                "旅行的意义",
                false,
                true,
                false,
            ),
            (
                [
                    ("msedge.exe", true, CandidateProbe::PropsError),
                    ("bilimusic-desktop.exe", false, CandidateProbe::Valid("清明雨上")),
                ],
                "清明雨上",
                false,
                false,
                true,
            ),
            (
                [
                    ("msedge.exe", true, CandidateProbe::EmptyPaused),
                    ("msedge.exe", true, CandidateProbe::Valid("BiliMusic")),
                ],
                "BiliMusic",
                true,
                true,
                false,
            ),
        ] {
            let (sel, saw_empty, saw_err) = select_first_valid_candidate(&cands, |c| c.2);
            assert_eq!(sel, Some((1, expected_title)));
            assert_eq!(cands[sel.unwrap().0].1, expected_playing);
            assert_eq!((saw_empty, saw_err), (exp_empty, exp_err));
        }
    }

    #[test]
    fn clear_override_only_clears_matching_source_id() {
        let sel = Mutex::new(SessionSelection {
            auto_select: true,
            manual_source_ids: Vec::new(),
            override_source_id: "new-player.exe".to_string(),
            generation: 1,
        });
        assert!(!clear_override_if_matching(&sel, "stale-player.exe"));
        assert_eq!(sel.lock().unwrap().override_source_id, "new-player.exe");
        assert_eq!(sel.lock().unwrap().generation, 1);

        assert!(clear_override_if_matching(&sel, "NEW-PLAYER.EXE"));
        assert!(sel.lock().unwrap().override_source_id.is_empty());
        assert_eq!(sel.lock().unwrap().generation, 2);
    }

    #[test]
    fn coalesce_folds_consecutive_seeks_and_refreshes_only() {
        let out = coalesce_media_commands(
            MediaCommand::Refresh,
            [
                MediaCommand::Refresh,
                MediaCommand::SeekSeconds(10.0),
                MediaCommand::SeekSeconds(25.0),
                MediaCommand::TogglePlayPause,
                MediaCommand::SeekSeconds(40.0),
                MediaCommand::Refresh,
                MediaCommand::SeekSeconds(55.0),
            ],
        );
        assert_eq!(
            out,
            vec![
                MediaCommand::SeekSeconds(25.0),
                MediaCommand::TogglePlayPause,
                MediaCommand::SeekSeconds(55.0),
            ]
        );
        assert!(coalesce_media_commands(MediaCommand::Refresh, [MediaCommand::Refresh]).is_empty());
    }

    #[test]
    fn override_grace_clears_immediately_when_absent_and_after_streak_when_present() {
        assert!(should_clear_override_with_grace(false, 0));
        assert!(!should_clear_override_with_grace(true, 1));
        assert!(!should_clear_override_with_grace(true, OVERRIDE_CLEAR_GRACE_POLLS - 1));
        assert!(should_clear_override_with_grace(true, OVERRIDE_CLEAR_GRACE_POLLS));
    }

    #[test]
    fn command_false_distinguishes_dead_session_from_healthy_session() {
        assert!(!classify_command_false(false, false, Some(true), true));
        assert!(!classify_command_false(true, true, Some(true), true));
        assert!(!classify_command_false(true, false, Some(true), false));
        assert!(classify_command_false(true, false, Some(true), true));
        assert!(classify_command_false(true, false, Some(false), true));
    }

    #[test]
    fn playback_rate_sanitizes_clamps_and_scales_live_position() {
        use std::time::{Duration, Instant};
        use super::{extrapolate_position_secs, sanitize_playback_rate, MediaSnapshot};

        assert_eq!(sanitize_playback_rate(None), 1.0);
        assert_eq!(sanitize_playback_rate(Some(0.0)), 1.0);
        assert_eq!(sanitize_playback_rate(Some(-1.5)), 1.0);
        assert_eq!(sanitize_playback_rate(Some(f64::NAN)), 1.0);
        assert_eq!(sanitize_playback_rate(Some(f64::INFINITY)), 1.0);
        assert_eq!(sanitize_playback_rate(Some(0.1)), 0.25);
        assert_eq!(sanitize_playback_rate(Some(8.0)), 4.0);
        assert_eq!(sanitize_playback_rate(Some(1.25)), 1.25);

        assert!((extrapolate_position_secs(10.0, 200.0, 4.0, 1.5) - 16.0).abs() < 1e-6);
        assert!((extrapolate_position_secs(10.0, 200.0, 4.0, 0.5) - 12.0).abs() < 1e-6);
        assert_eq!(extrapolate_position_secs(198.0, 200.0, 4.0, 2.0), 200.0);

        let snap = MediaSnapshot {
            has_session: true,
            is_playing: true,
            position_secs: 20.0,
            duration_secs: 200.0,
            playback_rate: 2.0,
            captured_at: Instant::now() - Duration::from_secs(2),
            ..MediaSnapshot::default()
        };
        let live = snap.live_position_secs();
        assert!((23.8..=25.0).contains(&live), "expected ~24.0s at 2x, got {live}");

        let paused = MediaSnapshot {
            is_playing: false,
            ..snap
        };
        assert_eq!(paused.live_position_secs(), 20.0);
    }

    #[test]
    fn probes_aspect_ratio_from_image_headers_without_extra_pixels() {
        use super::probe_image_aspect_ratio;

        // PNG 1280x720 (16:9)
        let mut png = vec![0u8; 24];
        png[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        png[16..20].copy_from_slice(&1280u32.to_be_bytes());
        png[20..24].copy_from_slice(&720u32.to_be_bytes());
        let r_png = probe_image_aspect_ratio(&png).unwrap();
        assert!((r_png - 16.0 / 9.0).abs() < 0.01);

        // JPEG SOF0 500x500 (1:1)
        let jpeg = [
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00,
            0xFF, 0xC0, 0x00, 0x0B, 0x08,
            0x01, 0xF4, // h=500
            0x01, 0xF4, // w=500
            0x03, 0x01, 0x11, 0x00,
        ];
        let r_jpg = probe_image_aspect_ratio(&jpeg).unwrap();
        assert!((r_jpg - 1.0).abs() < 0.01);

        // WebP VP8X 1920x1080 (16:9)
        let mut webp = vec![0u8; 30];
        webp[..4].copy_from_slice(b"RIFF");
        webp[8..12].copy_from_slice(b"WEBP");
        webp[12..16].copy_from_slice(b"VP8X");
        let w_m1 = 1919u32;
        let h_m1 = 1079u32;
        webp[24..27].copy_from_slice(&w_m1.to_le_bytes()[..3]);
        webp[27..30].copy_from_slice(&h_m1.to_le_bytes()[..3]);
        let r_webp = probe_image_aspect_ratio(&webp).unwrap();
        assert!((r_webp - 16.0 / 9.0).abs() < 0.01);

        // 无效或截断数据安全返回 None
        assert_eq!(probe_image_aspect_ratio(&[]), None);
        assert_eq!(probe_image_aspect_ratio(&[0xFF, 0xD8, 0xFF, 0xC0]), None);
    }

    #[test]
    fn detects_likely_browser_ads_without_false_positives() {
        use super::MediaSnapshot;

        let make = |app_id: &str, title: &str, artist: &str, dur: f64| MediaSnapshot {
            has_session: true,
            app_id: app_id.into(),
            title: title.into(),
            artist: artist.into(),
            duration_secs: dur,
            ..MediaSnapshot::default()
        };

        assert!(make("chrome.exe", "某品牌推广", "", 15.0).is_likely_browser_ad());
        assert!(make("msedge.exe", "YouTube", "YouTube", 20.0).is_likely_browser_ad());
        assert!(make("chrome.exe", "Ad · 限时优惠", "BrandOfficial", 15.0).is_likely_browser_ad());
        assert!(make("firefox.exe", "商业广告", "某商家", 30.0).is_likely_browser_ad());

        // 正常歌曲时长、专用音乐播放器、以及有明确歌手且非广告标题的短曲不误杀
        assert!(!make("chrome.exe", "晴天", "", 269.0).is_likely_browser_ad());
        assert!(!make("cloudmusic.exe", "Interlude", "", 20.0).is_likely_browser_ad());
        assert!(!make("chrome.exe", "Shadow", "周杰伦", 25.0).is_likely_browser_ad());
        assert!(!make("chrome.exe", "Radio", "Lana Del Rey", 28.0).is_likely_browser_ad());
    }
}
