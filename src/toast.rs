use std::f32::consts::PI;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Media::Audio::{
    waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutUnprepareHeader, waveOutWrite,
    CALLBACK_NULL, HWAVEOUT, WAVEFORMATEX, WAVEHDR, WAVE_MAPPER,
};
use windows::Win32::Media::Multimedia::mciSendStringW;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadInformation, ThreadMemoryPriority, MEMORY_PRIORITY_BELOW_NORMAL,
    MEMORY_PRIORITY_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::config::ToastSound;
use crate::logger;

pub const WM_APP_TOAST_RECEIVED: u32 = WM_APP + 21;

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct ToastNotification {
    pub id: u64,
    pub app_name: String,
    pub title: String,
    pub body: String,
    pub time_label: String,
    pub received_at: Instant,
}

pub struct ToastController {
    latest: Arc<Mutex<Option<ToastNotification>>>,
    enabled: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    notify_hwnd: Arc<Mutex<isize>>,
}

impl ToastController {
    pub fn start(enabled: bool) -> Self {
        let latest = Arc::new(Mutex::new(None));
        let enabled_flag = Arc::new(AtomicBool::new(enabled));
        let stop = Arc::new(AtomicBool::new(false));
        let notify_hwnd = Arc::new(Mutex::new(0isize));

        let l_clone = Arc::clone(&latest);
        let e_clone = Arc::clone(&enabled_flag);
        let s_clone = Arc::clone(&stop);
        let h_clone = Arc::clone(&notify_hwnd);

        let _ = thread::Builder::new()
            .name("wacisland-toast".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                toast_worker_loop(l_clone, e_clone, s_clone, h_clone);
            });

        Self {
            latest,
            enabled: enabled_flag,
            stop,
            notify_hwnd,
        }
    }

    pub fn set_notify_hwnd(&self, hwnd: HWND) {
        if let Ok(mut guard) = self.notify_hwnd.lock() {
            *guard = hwnd.0 as isize;
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn take_latest(&self) -> Option<ToastNotification> {
        self.latest.lock().ok().and_then(|mut g| g.take())
    }
}

impl Drop for ToastController {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn current_hhmm() -> String {
    unsafe {
        let st = GetLocalTime();
        format!("{:02}:{:02}", st.wHour, st.wMinute)
    }
}

fn post_toast_notify(notify_hwnd: &Arc<Mutex<isize>>) {
    if let Ok(raw) = notify_hwnd.lock() {
        let ptr = *raw;
        if ptr != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(ptr as *mut _),
                    WM_APP_TOAST_RECEIVED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
}

// Dynamic loader for Windows' built-in System32\winsqlite3.dll (0 KB binary overhead)
type Sqlite3OpenV2 = unsafe extern "C" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
type Sqlite3Close = unsafe extern "C" fn(*mut c_void) -> c_int;
type Sqlite3PrepareV2 = unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut *mut c_void, *mut *const c_char) -> c_int;
type Sqlite3Step = unsafe extern "C" fn(*mut c_void) -> c_int;
type Sqlite3Finalize = unsafe extern "C" fn(*mut c_void) -> c_int;
type Sqlite3ColumnInt64 = unsafe extern "C" fn(*mut c_void, c_int) -> i64;
type Sqlite3ColumnText = unsafe extern "C" fn(*mut c_void, c_int) -> *const u8;
type Sqlite3ColumnBytes = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type Sqlite3BusyTimeout = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_OPEN_READONLY: c_int = 0x0000_0001;

struct WinSqlite {
    open_v2: Sqlite3OpenV2,
    close: Sqlite3Close,
    prepare_v2: Sqlite3PrepareV2,
    step: Sqlite3Step,
    finalize: Sqlite3Finalize,
    column_int64: Sqlite3ColumnInt64,
    column_text: Sqlite3ColumnText,
    column_bytes: Sqlite3ColumnBytes,
    busy_timeout: Sqlite3BusyTimeout,
}

impl WinSqlite {
    fn load() -> Option<Self> {
        unsafe {
            let hmod = LoadLibraryW(windows::core::w!("winsqlite3.dll")).ok()?;
            let open_v2: Sqlite3OpenV2 = std::mem::transmute(GetProcAddress(hmod, windows::core::s!("sqlite3_open_v2"))?);
            let close: Sqlite3Close = std::mem::transmute(GetProcAddress(hmod, windows::core::s!("sqlite3_close"))?);
            let prepare_v2: Sqlite3PrepareV2 = std::mem::transmute(GetProcAddress(hmod, windows::core::s!("sqlite3_prepare_v2"))?);
            let step: Sqlite3Step = std::mem::transmute(GetProcAddress(hmod, windows::core::s!("sqlite3_step"))?);
            let finalize: Sqlite3Finalize = std::mem::transmute(GetProcAddress(hmod, windows::core::s!("sqlite3_finalize"))?);
            let column_int64: Sqlite3ColumnInt64 = std::mem::transmute(GetProcAddress(hmod, windows::core::s!("sqlite3_column_int64"))?);
            let column_text: Sqlite3ColumnText = std::mem::transmute(GetProcAddress(hmod, windows::core::s!("sqlite3_column_text"))?);
            let column_bytes: Sqlite3ColumnBytes = std::mem::transmute(GetProcAddress(hmod, windows::core::s!("sqlite3_column_bytes"))?);
            let busy_timeout: Sqlite3BusyTimeout = std::mem::transmute(GetProcAddress(hmod, windows::core::s!("sqlite3_busy_timeout"))?);
            Some(Self {
                open_v2,
                close,
                prepare_v2,
                step,
                finalize,
                column_int64,
                column_text,
                column_bytes,
                busy_timeout,
            })
        }
    }

    fn query_max_id(&self, db_path: &Path) -> Option<i64> {
        let path_c = CString::new(db_path.to_string_lossy().as_bytes()).ok()?;
        let sql_c = CString::new("SELECT COALESCE(MAX(Id), 0) FROM Notification WHERE Type = 'toast'").ok()?;
        unsafe {
            let mut db: *mut c_void = std::ptr::null_mut();
            if (self.open_v2)(path_c.as_ptr(), &mut db, SQLITE_OPEN_READONLY, std::ptr::null()) != SQLITE_OK || db.is_null() {
                if !db.is_null() { (self.close)(db); }
                return None;
            }
            (self.busy_timeout)(db, 150);
            let mut stmt: *mut c_void = std::ptr::null_mut();
            let mut max_id = None;
            if (self.prepare_v2)(db, sql_c.as_ptr(), -1, &mut stmt, std::ptr::null_mut()) == SQLITE_OK && !stmt.is_null() {
                if (self.step)(stmt) == SQLITE_ROW {
                    max_id = Some((self.column_int64)(stmt, 0));
                }
                (self.finalize)(stmt);
            }
            (self.close)(db);
            max_id
        }
    }

    fn query_new_toasts(&self, db_path: &Path, after_id: i64) -> Vec<(i64, String, String)> {
        let mut results = Vec::new();
        let Ok(path_c) = CString::new(db_path.to_string_lossy().as_bytes()) else {
            return results;
        };
        let sql = format!(
            "SELECT n.Id, COALESCE(h.PrimaryId, ''), COALESCE(CAST(n.Payload AS TEXT), '') \
             FROM Notification n \
             LEFT JOIN NotificationHandler h ON n.HandlerId = h.RecordId \
             WHERE n.Type = 'toast' AND n.Id > {} \
             ORDER BY n.Id ASC LIMIT 8",
            after_id
        );
        let Ok(sql_c) = CString::new(sql) else {
            return results;
        };
        unsafe {
            let mut db: *mut c_void = std::ptr::null_mut();
            if (self.open_v2)(path_c.as_ptr(), &mut db, SQLITE_OPEN_READONLY, std::ptr::null()) != SQLITE_OK || db.is_null() {
                if !db.is_null() { (self.close)(db); }
                return results;
            }
            (self.busy_timeout)(db, 150);
            let mut stmt: *mut c_void = std::ptr::null_mut();
            if (self.prepare_v2)(db, sql_c.as_ptr(), -1, &mut stmt, std::ptr::null_mut()) == SQLITE_OK && !stmt.is_null() {
                while (self.step)(stmt) == SQLITE_ROW {
                    let id = (self.column_int64)(stmt, 0);
                    let primary_id = self.col_string(stmt, 1);
                    let payload = self.col_string(stmt, 2);
                    results.push((id, primary_id, payload));
                }
                (self.finalize)(stmt);
            }
            (self.close)(db);
        }
        results
    }

    unsafe fn col_string(&self, stmt: *mut c_void, col: c_int) -> String {
        let ptr = (self.column_text)(stmt, col);
        if ptr.is_null() {
            return String::new();
        }
        let len = (self.column_bytes)(stmt, col);
        if len > 0 {
            let slice = std::slice::from_raw_parts(ptr, len as usize);
            String::from_utf8_lossy(slice).into_owned()
        } else {
            CStr::from_ptr(ptr as *const c_char).to_string_lossy().into_owned()
        }
    }
}

fn wpndatabase_path() -> Option<PathBuf> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")?;
    let p = PathBuf::from(local_app_data)
        .join("Microsoft")
        .join("Windows")
        .join("Notifications")
        .join("wpndatabase.db");
    p.exists().then_some(p)
}

fn file_stamp(path: &Path) -> (u64, Option<SystemTime>) {
    std::fs::metadata(path)
        .map(|m| (m.len(), m.modified().ok()))
        .unwrap_or((0, None))
}

fn unescape_xml(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

/// Extracts `<text ...>...</text>` elements in order from Windows Toast XML payload.
fn parse_toast_xml_texts(xml: &str) -> (String, String) {
    let mut texts: Vec<String> = Vec::new();
    let mut rest = xml;
    while let Some(start_tag) = rest.find("<text") {
        rest = &rest[start_tag + 5..];
        let Some(tag_end) = rest.find('>') else { break };
        if tag_end > 0 && rest.as_bytes()[tag_end - 1] == b'/' {
            rest = &rest[tag_end + 1..];
            continue;
        }
        rest = &rest[tag_end + 1..];
        let Some(close_tag) = rest.find("</text>") else { break };
        let inner = unescape_xml(rest[..close_tag].trim());
        if !inner.is_empty() {
            texts.push(inner);
        }
        rest = &rest[close_tag + 7..];
    }
    let mut it = texts.into_iter();
    let title = it.next().unwrap_or_default();
    let body = it.collect::<Vec<_>>().join(" ");
    (title, body)
}

/// Resolves Windows NotificationHandler PrimaryId (AUMID / package name / exe path) into a clean display name.
fn friendly_app_name(primary_id: &str) -> String {
    let raw = primary_id.trim();
    if raw.is_empty() {
        return "系统通知".to_string();
    }
    let lower = raw.to_ascii_lowercase();
    if lower.contains("wechat") || lower.contains("weixin") {
        return "微信".to_string();
    }
    if lower.contains("tencent.qq") || lower.ends_with("\\qq.exe") || lower == "qq" {
        return "QQ".to_string();
    }
    if lower.contains("telegram") {
        return "Telegram".to_string();
    }
    if lower.contains("sechealthui") {
        return "Windows 安全中心".to_string();
    }
    if lower.contains("microsoft.windows.shell") || lower.contains("explorer") {
        return "Windows".to_string();
    }
    if lower.contains("msedge") {
        return "Edge".to_string();
    }
    if lower.contains("chrome") {
        return "Chrome".to_string();
    }
    if lower.contains("discord") {
        return "Discord".to_string();
    }
    if lower.contains("cloudmusic") {
        return "网易云音乐".to_string();
    }
    // Extract clean basename from exe path or AUMID
    let tail = raw.rsplit(['\\', '/', '!']).next().unwrap_or(raw);
    let cleaned = tail
        .strip_suffix(".exe")
        .or_else(|| tail.strip_suffix(".EXE"))
        .unwrap_or(tail);
    let seg = cleaned.split('_').next().unwrap_or(cleaned);
    let short = seg.rsplit('.').next().unwrap_or(seg).trim();
    if short.is_empty() {
        "系统通知".to_string()
    } else {
        short.to_string()
    }
}

fn toast_worker_loop(
    latest: Arc<Mutex<Option<ToastNotification>>>,
    enabled: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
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

    let Some(sqlite) = WinSqlite::load() else {
        logger::warn("TOAST", "winsqlite3.dll unavailable; Toast listener disabled");
        return;
    };
    let Some(db_path) = wpndatabase_path() else {
        logger::warn("TOAST", "wpndatabase.db not found; Toast listener disabled");
        return;
    };
    let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));

    let mut last_id = sqlite.query_max_id(&db_path).unwrap_or(0);
    let mut last_db_stamp = file_stamp(&db_path);
    let mut last_wal_stamp = file_stamp(&wal_path);
    logger::info("TOAST", &format!("wpndatabase.db listener active (baseline Id={})", last_id));

    while !stop.load(Ordering::Relaxed) {
        if !enabled.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(800));
            continue;
        }

        let cur_db = file_stamp(&db_path);
        let cur_wal = file_stamp(&wal_path);
        if cur_db != last_db_stamp || cur_wal != last_wal_stamp {
            last_db_stamp = cur_db;
            last_wal_stamp = cur_wal;

            let rows = sqlite.query_new_toasts(&db_path, last_id);
            for (id, primary_id, payload) in rows {
                if id > last_id {
                    last_id = id;
                }
                let (mut title, body) = parse_toast_xml_texts(&payload);
                if title.is_empty() && body.is_empty() {
                    continue;
                }
                let app_name = friendly_app_name(&primary_id);
                if title.is_empty() {
                    title = app_name.clone();
                }
                let notif = ToastNotification {
                    id: id as u64,
                    app_name,
                    title,
                    body,
                    time_label: current_hhmm(),
                    received_at: Instant::now(),
                };
                logger::info(
                    "TOAST",
                    &format!("Id={} [{}] {} — {}", id, notif.app_name, notif.title, notif.body),
                );
                if let Ok(mut guard) = latest.lock() {
                    *guard = Some(notif);
                }
                post_toast_notify(&notify_hwnd);
            }
        }

        thread::sleep(Duration::from_millis(350));
    }
}

const TELEGRAM_MP3: &[u8] = include_bytes!("../assets/telegram_msg_incoming.mp3");

/// Plays the selected notification sound (official Telegram Desktop MP3 or built-in PCM) in a detached thread.
pub fn play_toast_sound(sound: ToastSound, volume_percent: u32) {
    if sound == ToastSound::Mute || volume_percent == 0 {
        return;
    }
    let vol = volume_percent.clamp(0, 100);
    let _ = thread::Builder::new()
        .name("wacisland-chime".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            if sound == ToastSound::Telegram {
                if play_embedded_telegram_mp3(vol) {
                    return;
                }
            }
            let gain = (vol as f32 / 100.0) * 0.42;
            let pcm = synthesize_chime_pcm(sound, gain);
            play_pcm_44100_mono(&pcm);
        });
}

fn play_embedded_telegram_mp3(volume_percent: u32) -> bool {
    let path = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("logs").join("telegram_notify.mp3")));
    let Some(mp3_path) = path else {
        return false;
    };
    if let Some(parent) = mp3_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let need_write = std::fs::metadata(&mp3_path)
        .map(|m| m.len() != TELEGRAM_MP3.len() as u64)
        .unwrap_or(true);
    if need_write && std::fs::write(&mp3_path, TELEGRAM_MP3).is_err() {
        return false;
    }

    let path_str = mp3_path.to_string_lossy();
    let mci_vol = volume_percent.clamp(0, 100) * 10;
    let alias = "wac_tg_notify";
    unsafe {
        let close_cmd = windows::core::HSTRING::from(format!("close {}", alias));
        let _ = mciSendStringW(&close_cmd, None, HWND::default());

        let open_cmd = windows::core::HSTRING::from(format!(
            "open \"{}\" type mpegvideo alias {}",
            path_str, alias
        ));
        if mciSendStringW(&open_cmd, None, HWND::default()) != 0 {
            return false;
        }
        let vol_cmd = windows::core::HSTRING::from(format!(
            "setaudio {} volume to {}",
            alias, mci_vol
        ));
        let _ = mciSendStringW(&vol_cmd, None, HWND::default());

        let play_cmd = windows::core::HSTRING::from(format!("play {} wait", alias));
        let ok = mciSendStringW(&play_cmd, None, HWND::default()) == 0;
        let _ = mciSendStringW(&close_cmd, None, HWND::default());
        ok
    }
}

fn synthesize_chime_pcm(sound: ToastSound, gain: f32) -> Vec<i16> {
    const SAMPLE_RATE: usize = 44100;
    let duration_ms: usize = match sound {
        ToastSound::Crisp => 180,
        ToastSound::Gentle => 260,
        ToastSound::Telegram | ToastSound::Mute => return Vec::new(),
    };
    let total_samples = SAMPLE_RATE * duration_ms / 1000;
    let mut out = Vec::with_capacity(total_samples);

    for i in 0..total_samples {
        let t = i as f32 / SAMPLE_RATE as f32;
        let sample = match sound {
            ToastSound::Crisp => {
                let env = (t / 0.005).min(1.0) * (-t * 24.0).exp();
                ((2.0 * PI * 987.77 * t).sin() * 0.75 + (2.0 * PI * 1975.53 * t).sin() * 0.25) * env
            }
            ToastSound::Gentle => {
                let env = (t / 0.015).min(1.0) * (-t * 14.0).exp();
                let f = if t < 0.10 { 587.33 } else { 739.99 };
                (2.0 * PI * f * t).sin() * env
            }
            ToastSound::Telegram | ToastSound::Mute => 0.0,
        };
        let v = (sample * gain).clamp(-1.0, 1.0);
        out.push((v * i16::MAX as f32) as i16);
    }
    out
}

fn play_pcm_44100_mono(samples: &[i16]) {
    if samples.is_empty() {
        return;
    }
    unsafe {
        let fmt = WAVEFORMATEX {
            wFormatTag: 1,
            nChannels: 1,
            nSamplesPerSec: 44100,
            nAvgBytesPerSec: 44100 * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut hwo = HWAVEOUT::default();
        if waveOutOpen(Some(&mut hwo), WAVE_MAPPER, &fmt, 0, 0, CALLBACK_NULL) != 0 {
            return;
        }
        let mut hdr = WAVEHDR {
            lpData: windows::core::PSTR(samples.as_ptr() as *mut u8),
            dwBufferLength: (samples.len() * 2) as u32,
            ..Default::default()
        };
        if waveOutPrepareHeader(hwo, &mut hdr, std::mem::size_of::<WAVEHDR>() as u32) == 0 {
            if waveOutWrite(hwo, &mut hdr, std::mem::size_of::<WAVEHDR>() as u32) == 0 {
                let ms = (samples.len() as u64 * 1000 / 44100) + 40;
                thread::sleep(Duration::from_millis(ms));
            }
            let _ = waveOutUnprepareHeader(hwo, &mut hdr, std::mem::size_of::<WAVEHDR>() as u32);
        }
        let _ = waveOutClose(hwo);
    }
}
