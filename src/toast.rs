use std::f32::consts::PI;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Media::Audio::{
    waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutUnprepareHeader, waveOutWrite,
    CALLBACK_NULL, HWAVEOUT, WAVEFORMATEX, WAVEHDR, WAVE_MAPPER,
};
use windows::Win32::Media::Multimedia::mciSendStringW;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadInformation, ThreadMemoryPriority, MEMORY_PRIORITY_BELOW_NORMAL,
    MEMORY_PRIORITY_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, TreeScope_Subtree, UIA_ControlTypePropertyId,
    UIA_TextControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetWindowTextW, IsWindowVisible, PostMessageW, WM_APP,
};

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

fn is_toast_window_title(title: &str) -> bool {
    let t = title.trim();
    t.eq_ignore_ascii_case("New notification")
        || t.eq_ignore_ascii_case("Notification")
        || t == "新通知"
        || t == "通知"
}

fn find_visible_toast_hwnd() -> Option<HWND> {
    unsafe {
        let mut prev = HWND::default();
        loop {
            let Ok(hwnd) = FindWindowExW(
                HWND::default(),
                prev,
                windows::core::w!("Windows.UI.Core.CoreWindow"),
                None,
            ) else {
                break;
            };
            if hwnd.is_invalid() {
                break;
            }
            if IsWindowVisible(hwnd).as_bool() {
                let mut buf = [0u16; 128];
                let len = GetWindowTextW(hwnd, &mut buf) as usize;
                if len > 0 {
                    let title = String::from_utf16_lossy(&buf[..len]);
                    if is_toast_window_title(&title) {
                        return Some(hwnd);
                    }
                }
            }
            prev = hwnd;
        }
    }
    None
}

/// Parses a Windows 10/11 Toast UIA tree and strictly separates:
/// - `app_name` (from `HeaderTitleText` / `AppNameText` / `VerbButton`)
/// - `title` (from `TitleText`)
/// - `body` (from `MessageText`)
fn extract_toast_from_hwnd(automation: &IUIAutomation, hwnd: HWND) -> Option<(String, String, String)> {
    unsafe {
        let root: IUIAutomationElement = automation.ElementFromHandle(hwnd).ok()?;
        let cond = automation
            .CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &windows::core::VARIANT::from(UIA_TextControlTypeId.0),
            )
            .ok()?;
        let elements = root.FindAll(TreeScope_Subtree, &cond).ok()?;
        let count = elements.Length().unwrap_or(0).min(24);

        let mut app_name = String::new();
        let mut title = String::new();
        let mut body_parts: Vec<String> = Vec::new();
        let mut fallback_texts: Vec<String> = Vec::new();

        for i in 0..count {
            let Ok(el) = elements.GetElement(i) else {
                continue;
            };
            let name = el.CurrentName().map(|b| b.to_string()).unwrap_or_default();
            let text = name.trim();
            if text.is_empty() {
                continue;
            }
            let auto_id = el
                .CurrentAutomationId()
                .map(|b| b.to_string())
                .unwrap_or_default();

            match auto_id.as_str() {
                "HeaderTitleText" | "AppNameText" | "AttributionText" => {
                    if app_name.is_empty() {
                        app_name = text.to_string();
                    }
                }
                "TitleText" => {
                    if title.is_empty() {
                        title = text.to_string();
                    }
                }
                "MessageText" => {
                    body_parts.push(text.to_string());
                }
                _ => {
                    if !is_toast_window_title(text) {
                        fallback_texts.push(text.to_string());
                    }
                }
            }
        }

        // Strict fallback mapping when Windows uses localized/custom toast templates:
        // [0] = app_name (if missing), next = title, remainder = body
        let mut fb = fallback_texts.into_iter();
        if app_name.is_empty() {
            if let Some(first) = fb.next() {
                app_name = first;
            }
        }
        if title.is_empty() {
            if let Some(next) = fb.next() {
                title = next;
            }
        }
        if body_parts.is_empty() {
            for rest in fb {
                body_parts.push(rest);
            }
        }

        let body = body_parts.join(" ");
        if title.is_empty() && body.is_empty() {
            return None;
        }
        if app_name.is_empty() {
            app_name = "系统通知".to_string();
        }
        if title.is_empty() {
            title = app_name.clone();
        }
        Some((app_name, title, body))
    }
}

fn toast_worker_loop(
    latest: Arc<Mutex<Option<ToastNotification>>>,
    enabled: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    notify_hwnd: Arc<Mutex<isize>>,
) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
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

    let automation: Option<IUIAutomation> = unsafe {
        CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()
    };
    if automation.is_none() {
        logger::warn("TOAST", "Failed to initialize UIAutomation for Toast listener");
    }

    let next_id = AtomicU64::new(1);
    let mut last_signature = String::new();
    let mut last_seen_at = Instant::now() - Duration::from_secs(10);

    while !stop.load(Ordering::Relaxed) {
        if !enabled.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(800));
            continue;
        }

        if let (Some(ref uia), Some(hwnd)) = (&automation, find_visible_toast_hwnd()) {
            if let Some((app_name, title, body)) = extract_toast_from_hwnd(uia, hwnd) {
                let sig = format!("{}\x1f{}\x1f{}", app_name, title, body);
                let now = Instant::now();
                if sig != last_signature || now.duration_since(last_seen_at) > Duration::from_secs(5) {
                    last_signature = sig;
                    last_seen_at = now;
                    let notif = ToastNotification {
                        id: next_id.fetch_add(1, Ordering::Relaxed),
                        app_name,
                        title,
                        body,
                        time_label: current_hhmm(),
                        received_at: now,
                    };
                    logger::info(
                        "TOAST",
                        &format!("[{}] {} — {}", notif.app_name, notif.title, notif.body),
                    );
                    if let Ok(mut guard) = latest.lock() {
                        *guard = Some(notif);
                    }
                    post_toast_notify(&notify_hwnd);
                }
            }
        }

        thread::sleep(Duration::from_millis(250));
    }

    unsafe {
        CoUninitialize();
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
        ToastSound::Telegram => 280,
        ToastSound::Crisp => 180,
        ToastSound::Gentle => 260,
        ToastSound::Mute => return Vec::new(),
    };
    let total_samples = SAMPLE_RATE * duration_ms / 1000;
    let mut out = Vec::with_capacity(total_samples);

    for i in 0..total_samples {
        let t = i as f32 / SAMPLE_RATE as f32;
        let sample = match sound {
            // Telegram-inspired crisp two-tone harmonic chime (E5 -> A5)
            ToastSound::Telegram => {
                let n1 = if t < 0.14 {
                    let env = (t / 0.008).min(1.0) * (-t * 22.0).exp();
                    (2.0 * PI * 659.25 * t).sin() * 0.72 * env
                        + (2.0 * PI * 1318.5 * t).sin() * 0.22 * env
                } else {
                    0.0
                };
                let n2 = if t >= 0.085 {
                    let t2 = t - 0.085;
                    let env = (t2 / 0.007).min(1.0) * (-t2 * 16.0).exp();
                    (2.0 * PI * 880.0 * t2).sin() * 0.78 * env
                        + (2.0 * PI * 1760.0 * t2).sin() * 0.20 * env
                } else {
                    0.0
                };
                n1 + n2
            }
            // Single crystal ping (B5)
            ToastSound::Crisp => {
                let env = (t / 0.005).min(1.0) * (-t * 24.0).exp();
                ((2.0 * PI * 987.77 * t).sin() * 0.75 + (2.0 * PI * 1975.53 * t).sin() * 0.25) * env
            }
            // Soft low-register chime (D5 -> F#5)
            ToastSound::Gentle => {
                let env = (t / 0.015).min(1.0) * (-t * 14.0).exp();
                let f = if t < 0.10 { 587.33 } else { 739.99 };
                (2.0 * PI * f * t).sin() * env
            }
            ToastSound::Mute => 0.0,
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
            wFormatTag: 1, // WAVE_FORMAT_PCM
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
