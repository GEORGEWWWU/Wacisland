use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, Sender},
    Arc, Mutex,
};
use std::thread;
use std::time::{Duration, Instant};

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Storage::Streams::{Buffer, InputStreamOptions};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::logger;

pub const WM_APP_SMTC_UPDATED: u32 = 0x8000 + 101;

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
    /// Monotonically increasing version when track identity changes (triggers blur transition!)
    pub track_revision: u64,
    /// Monotonically increasing version when thumbnail bytes change (triggers GPU WIC upload!)
    pub art_revision: u64,
    pub art_bytes: Option<Arc<Vec<u8>>>,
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
            art_bytes: None,
        }
    }
}

impl MediaSnapshot {
    pub fn artist_or_album(&self) -> &str {
        let artist = self.artist.trim();
        if artist.is_empty() { self.album.trim() } else { artist }
    }

    pub fn artist_or_source(&self) -> &str {
        if !self.artist.trim().is_empty() {
            &self.artist
        } else if !self.album.trim().is_empty() {
            &self.album
        } else {
            &self.source_app
        }
    }

    pub fn has_timeline(&self) -> bool {
        self.has_session && self.duration_secs > 0.0
    }

    /// Smoothly interpolated playback position in seconds.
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
    state: Arc<Mutex<MediaSnapshot>>,
    cmd_tx: Sender<MediaCommand>,
    stop: Arc<AtomicBool>,
    notify_hwnd: Arc<Mutex<isize>>,
}

impl SmtcController {
    pub fn start() -> Self {
        let state = Arc::new(Mutex::new(MediaSnapshot::default()));
        let (cmd_tx, cmd_rx) = mpsc::channel::<MediaCommand>();
        let stop = Arc::new(AtomicBool::new(false));
        let notify_hwnd = Arc::new(Mutex::new(0isize));

        let s_clone = Arc::clone(&state);
        let stop_clone = Arc::clone(&stop);
        let hwnd_clone = Arc::clone(&notify_hwnd);

        let _ = thread::Builder::new()
            .name("wacisland-smtc".into())
            .stack_size(512 * 1024) // Slim 512KB stack for ultra-low memory
            .spawn(move || {
                smtc_worker_loop(s_clone, cmd_rx, stop_clone, hwnd_clone);
            });

        Self {
            state,
            cmd_tx,
            stop,
            notify_hwnd,
        }
    }

    pub fn set_notify_hwnd(&self, hwnd: HWND) {
        if let Ok(mut guard) = self.notify_hwnd.lock() {
            *guard = hwnd.0 as isize;
        }
    }

    pub fn snapshot(&self) -> MediaSnapshot {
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

fn smtc_worker_loop(
    state: Arc<Mutex<MediaSnapshot>>,
    cmd_rx: Receiver<MediaCommand>,
    stop: Arc<AtomicBool>,
    notify_hwnd: Arc<Mutex<isize>>,
) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    let mut manager: Option<GlobalSystemMediaTransportControlsSessionManager> = None;
    let mut last_track_key = String::new();
    let mut art_retries: u8 = 0;
    let mut cached_art: Option<Arc<Vec<u8>>> = None;
    let mut track_rev: u64 = 0;
    let mut art_rev: u64 = 0;
    let mut last_poll = Instant::now() - Duration::from_secs(10);

    while !stop.load(Ordering::Relaxed) {
        if manager.is_none() {
            if let Ok(op) = GlobalSystemMediaTransportControlsSessionManager::RequestAsync() {
                if let Ok(mgr) = op.get() {
                    manager = Some(mgr);
                }
            }
        }

        // Wait for either an explicit user command or next lightweight poll interval
        let poll_interval = {
            let playing = state.lock().map(|s| s.is_playing).unwrap_or(false);
            let has_sess = state.lock().map(|s| s.has_session).unwrap_or(false);
            if art_retries > 0 {
                Duration::from_millis(350)
            } else if playing {
                Duration::from_millis(650)
            } else if has_sess {
                Duration::from_millis(1200)
            } else {
                Duration::from_millis(1500)
            }
        };

        let wait_time = poll_interval.saturating_sub(last_poll.elapsed());
        let force_refresh;

        match cmd_rx.recv_timeout(wait_time) {
            Ok(cmd) => {
                if let Some(ref mgr) = manager {
                    if let Some(session) = pick_best_session(mgr) {
                        execute_command(&session, cmd);
                    }
                }
                // Give media player ~90ms to apply state before re-reading
                thread::sleep(Duration::from_millis(90));
                force_refresh = true;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                force_refresh = true;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        if stop.load(Ordering::Relaxed) {
            break;
        }

        if force_refresh {
            last_poll = Instant::now();
            if let Some(ref mgr) = manager {
                let changed = poll_smtc(
                    mgr,
                    &state,
                    &mut last_track_key,
                    &mut art_retries,
                    &mut cached_art,
                    &mut track_rev,
                    &mut art_rev,
                );
                if changed {
                    post_notify(&notify_hwnd);
                }
            }
        }
    }

    unsafe {
        CoUninitialize();
    }
}

fn pick_best_session(
    mgr: &GlobalSystemMediaTransportControlsSessionManager,
) -> Option<GlobalSystemMediaTransportControlsSession> {
    // 1. Prefer any session that is actively Playing right now
    if let Ok(sessions) = mgr.GetSessions() {
        let count = sessions.Size().unwrap_or(0);
        let mut fallback_paused = None;
        for i in 0..count {
            if let Ok(s) = sessions.GetAt(i) {
                if let Ok(info) = s.GetPlaybackInfo() {
                    if let Ok(status) = info.PlaybackStatus() {
                        if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing
                        {
                            return Some(s);
                        }
                        if fallback_paused.is_none()
                            && status
                                == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused
                        {
                            fallback_paused = Some(s);
                        }
                    }
                }
            }
        }
        // 2. Otherwise prefer OS current session
        if let Ok(curr) = mgr.GetCurrentSession() {
            return Some(curr);
        }
        // 3. Otherwise paused session
        if fallback_paused.is_some() {
            return fallback_paused;
        }
    }
    mgr.GetCurrentSession().ok()
}

fn execute_command(session: &GlobalSystemMediaTransportControlsSession, cmd: MediaCommand) {
    match cmd {
        MediaCommand::TogglePlayPause => {
            if let Ok(op) = session.TryTogglePlayPauseAsync() {
                let _ = op.get();
            }
        }
        MediaCommand::Next => {
            if let Ok(op) = session.TrySkipNextAsync() {
                let _ = op.get();
            }
        }
        MediaCommand::Previous => {
            if let Ok(op) = session.TrySkipPreviousAsync() {
                let _ = op.get();
            }
        }
        MediaCommand::SeekSeconds(secs) => {
            let ticks = (secs.max(0.0) * 10_000_000.0) as i64;
            if let Ok(op) = session.TryChangePlaybackPositionAsync(ticks) {
                let _ = op.get();
            }
        }
        MediaCommand::Refresh => {}
    }
}

fn poll_smtc(
    mgr: &GlobalSystemMediaTransportControlsSessionManager,
    state: &Arc<Mutex<MediaSnapshot>>,
    last_track_key: &mut String,
    art_retries: &mut u8,
    cached_art: &mut Option<Arc<Vec<u8>>>,
    track_rev: &mut u64,
    art_rev: &mut u64,
) -> bool {
    let Some(session) = pick_best_session(mgr) else {
        let mut guard = match state.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        if guard.has_session {
            *guard = MediaSnapshot::default();
            last_track_key.clear();
            *cached_art = None;
            *art_retries = 0;
            return true;
        }
        return false;
    };

    let app_id = session
        .SourceAppUserModelId()
        .map(|s| s.to_string())
        .unwrap_or_default();
    let source_app = friendly_app_name(&app_id);

    let is_playing = session
        .GetPlaybackInfo()
        .ok()
        .and_then(|info| info.PlaybackStatus().ok())
        .map(|st| st == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)
        .unwrap_or(false);

    let can_seek = session
        .GetPlaybackInfo()
        .ok()
        .and_then(|info| info.Controls().ok())
        .and_then(|c| c.IsPlaybackPositionEnabled().ok())
        .unwrap_or(false);

    let (title, artist, album, thumb_ref) = match session.TryGetMediaPropertiesAsync() {
        Ok(op) => match op.get() {
            Ok(props) => (
                props.Title().map(|s| s.to_string()).unwrap_or_default(),
                props.Artist().map(|s| s.to_string()).unwrap_or_default(),
                props.AlbumTitle().map(|s| s.to_string()).unwrap_or_default(),
                props.Thumbnail().ok(),
            ),
            Err(_) => (String::new(), String::new(), String::new(), None),
        },
        Err(_) => (String::new(), String::new(), String::new(), None),
    };

    // If title is empty and not playing, treat as inactive session
    if title.trim().is_empty() && !is_playing {
        let mut guard = match state.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        if guard.has_session {
            *guard = MediaSnapshot::default();
            last_track_key.clear();
            *cached_art = None;
            *art_retries = 0;
            return true;
        }
        return false;
    }

    let (position_secs, duration_secs) = read_timeline(&session, is_playing);
    let track_key = format!("{}|{}|{}", app_id, title, artist);
    let track_changed = track_key != *last_track_key;

    if track_changed {
        logger::info(
            "SMTC",
            &format!("Track -> '{}' - '{}' [{}]", title, artist, source_app),
        );
        *last_track_key = track_key;
        *track_rev += 1;
        *art_retries = 4;
        *cached_art = None;
    }

    // Fetch album art if track changed or we are retrying delayed cover load (common in NetEase Cloud Music)
    if track_changed || (*art_retries > 0 && cached_art.is_none()) {
        if let Some(tref) = thumb_ref {
            if let Some(bytes) = read_thumbnail_bytes(&tref) {
                if !bytes.is_empty() {
                    *cached_art = Some(Arc::new(bytes));
                    *art_rev += 1;
                    *art_retries = 0;
                } else if *art_retries > 0 {
                    *art_retries -= 1;
                }
            } else if *art_retries > 0 {
                *art_retries -= 1;
            }
        } else if *art_retries > 0 {
            *art_retries -= 1;
        }
    }

    let mut guard = match state.lock() {
        Ok(g) => g,
        Err(_) => return false,
    };

    let changed = !guard.has_session
        || guard.is_playing != is_playing
        || guard.app_id != app_id
        || guard.can_seek != can_seek
        || guard.title != title
        || guard.artist != artist
        || guard.album != album
        || guard.art_revision != *art_rev
        || guard.duration_secs != duration_secs
        || (guard.live_position_secs() - position_secs).abs() > 1.3;

    guard.has_session = true;
    guard.is_playing = is_playing;
    guard.title = if title.trim().is_empty() {
        "正在播放".to_string()
    } else {
        title
    };
    guard.artist = artist;
    guard.album = album;
    guard.source_app = source_app;
    guard.app_id = app_id;
    guard.position_secs = position_secs;
    guard.duration_secs = duration_secs;
    guard.can_seek = can_seek;
    guard.captured_at = Instant::now();
    guard.track_revision = *track_rev;
    guard.art_revision = *art_rev;
    guard.art_bytes = cached_art.clone();

    changed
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

    // Account for time elapsed since player last pushed LastUpdatedTime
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

fn read_thumbnail_bytes(
    thumb: &windows::Storage::Streams::IRandomAccessStreamReference,
) -> Option<Vec<u8>> {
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
    let reader = windows::Storage::Streams::DataReader::FromBuffer(&filled).ok()?;
    let mut bytes = vec![0u8; len];
    reader.ReadBytes(&mut bytes).ok()?;
    Some(bytes)
}

fn friendly_app_name(aumid: &str) -> String {
    let lower = aumid.to_lowercase();
    if lower.contains("cloudmusic") || lower.contains("netease") || lower.contains("163") {
        "网易云音乐".into()
    } else if lower.contains("qqmusic") {
        "QQ 音乐".into()
    } else if lower.contains("kugou") {
        "酷狗音乐".into()
    } else if lower.contains("kuwo") {
        "酷我音乐".into()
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
        // Fallback: strip .exe / package hash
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
