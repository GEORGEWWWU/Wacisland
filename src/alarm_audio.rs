//! 闹钟铃声合成、本地音频流式播放与短命子进程文件选择器。
//! 主进程仅保留内置铃声合成、轻量 PCM WAV 流式直出与双缓冲 `waveOut`；本地文件选择
//! （`IFileOpenDialog`）与多格式解码（Media Foundation）均在短命子进程执行，严守 3-5 MB 内存红线且主进程零重型 DLL 加载。

use std::f32::consts::PI;
use std::ffi::c_void;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{atomic::{AtomicU64, AtomicU8, Ordering}, Mutex};
use std::time::{Duration, Instant};
use windows::core::{GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, S_OK, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader,
    waveOutWrite, CALLBACK_EVENT, HWAVEOUT, WAVEFORMATEX, WAVEHDR, WAVE_MAPPER, WHDR_DONE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::{
    CreateEventW, OpenProcess, SetEvent, WaitForSingleObject, CREATE_NO_WINDOW, INFINITE,
    PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::Shell::{
    Common::COMDLG_FILTERSPEC, FileOpenDialog, FileSaveDialog, IFileOpenDialog, IFileSaveDialog,
    FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_OVERWRITEPROMPT,
    FOS_PATHMUSTEXIST, SIGDN_FILESYSPATH,
};

use crate::clock::AlarmRingtone;
use crate::logger;

pub const ALARM_VOLUME_MIN: u32 = 10;
pub const ALARM_VOLUME_MAX: u32 = 100;
pub const ALARM_VOLUME_DEFAULT: u32 = 85;
const SYNTH_SR: u32 = 44_100;
const CHUNK_FRAMES: usize = 4096;
const CLI_PICK_FLAG: &str = "--pick-audio-file";
const CLI_PICK_CONFIG_SAVE_FLAG: &str = "--pick-config-save";
const CLI_PICK_CONFIG_OPEN_FLAG: &str = "--pick-config-open";
const CLI_PLAY_FLAG: &str = "--alarm-play";
const MODE_IDLE: u8 = 0;
const MODE_PREVIEW: u8 = 1;
const MODE_ALARM: u8 = 2;
pub const SUPPORTED_AUDIO_EXTS: &[&str] = &["wav", "mp3", "m4a", "aac", "flac", "wma", "ogg"];

struct ActiveChild { gen: u64, child: Child }

static ACTIVE_GEN: AtomicU64 = AtomicU64::new(1);
static ACTIVE_MODE: AtomicU8 = AtomicU8::new(MODE_IDLE);
static ACTIVE_CHILD: Mutex<Option<ActiveChild>> = Mutex::new(None);
static ACTIVE_PICKER: Mutex<Option<Child>> = Mutex::new(None);

fn reap_child_nonblocking(mut child: Child) {
    let _ = child.kill();
    if matches!(child.try_wait(), Ok(None)) {
        let _ = std::thread::Builder::new()
            .name("wacisland-reap".into())
            .stack_size(64 * 1024)
            .spawn(move || { let _ = child.wait(); });
    }
}

fn clear_active_child() {
    let old = ACTIVE_CHILD.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(ac) = old { reap_child_nonblocking(ac.child); }
}

/// 关闭可能残留的音频文件选择子进程，避免设置页或主程序退出后留下孤儿对话框。
pub fn cancel_audio_picker() {
    let old = ACTIVE_PICKER.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(child) = old { reap_child_nonblocking(child); }
}

fn ready_event_name(pid: u32, gen: u64) -> Vec<u16> {
    format!("Local\\WacislandAlarmReady_{pid}_{gen}\0").encode_utf16().collect()
}

/// 主进程入口处拦截短命子进程模式；命中并处理完毕返回 `true`。
pub fn try_run_cli_helper() -> bool {
    let mut args = std::env::args_os();
    let (_, Some(first)) = (args.next(), args.next()) else { return false };
    let next_i64 = |a: &mut std::env::ArgsOs| a.next().and_then(|s| s.to_str()?.parse::<i64>().ok());
    if first == CLI_PICK_FLAG
        || first == CLI_PICK_CONFIG_SAVE_FLAG
        || first == CLI_PICK_CONFIG_OPEN_FLAG
    {
        let pid = next_i64(&mut args).unwrap_or(0).max(0) as u32;
        let en = args.next().is_some_and(|s| s == "en");
        if pid != 0 {
            let Ok(h) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }) else { return true };
            let raw = h.0 as usize;
            let _ = std::thread::Builder::new().name("wacisland-pick-watch".into()).stack_size(64 * 1024).spawn(move || unsafe {
                let h = HANDLE(raw as *mut c_void);
                let _ = WaitForSingleObject(h, INFINITE);
                let _ = CloseHandle(h);
                std::process::exit(0);
            });
        }
        unsafe {
            let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let picked = if first == CLI_PICK_FLAG {
                show_file_open_dialog(en)
            } else if first == CLI_PICK_CONFIG_SAVE_FLAG {
                show_config_save_dialog(en)
            } else {
                show_config_open_dialog(en)
            };
            if let Some(p) = picked {
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(p.as_bytes()).and_then(|_| out.flush());
            }
            if com_ok { CoUninitialize(); }
        }
        return true;
    }
    if first == CLI_PLAY_FLAG {
        let pid = next_i64(&mut args).unwrap_or(0).max(0) as u32;
        let gen = next_i64(&mut args).unwrap_or(0).max(0) as u64;
        let vol = next_i64(&mut args).unwrap_or(i64::from(ALARM_VOLUME_DEFAULT)).clamp(0, 100) as u32;
        let secs = next_i64(&mut args).unwrap_or(10).clamp(1, 120) as u64;
        let looping = args.next().is_some_and(|s| s == "1");
        let Some(path) = args.next() else { std::process::exit(2) };
        std::process::exit(i32::from(!play_via_media_foundation(Path::new(&path), pid, gen, vol, secs, looping)));
    }
    false
}

pub fn is_supported_audio_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|ext| SUPPORTED_AUDIO_EXTS.iter().any(|a| ext.eq_ignore_ascii_case(a)))
}

pub fn display_custom_audio_name(path: &str) -> Option<String> {
    let t = path.trim();
    (!t.is_empty()).then(|| Path::new(t).file_name().and_then(|n| n.to_str()).filter(|s| !s.is_empty()).unwrap_or(t).to_string())
}

pub fn stop_alarm_sound() {
    ACTIVE_MODE.store(MODE_IDLE, Ordering::Release);
    ACTIVE_GEN.fetch_add(1, Ordering::AcqRel);
    clear_active_child();
}

/// 仅停止试听音频，绝不打断正在响铃的正式闹钟或计时提醒。
pub fn stop_preview_sound() {
    if ACTIVE_MODE.compare_exchange(MODE_PREVIEW, MODE_IDLE, Ordering::AcqRel, Ordering::Acquire).is_ok() {
        ACTIVE_GEN.fetch_add(1, Ordering::AcqRel);
        clear_active_child();
    }
}

pub fn play_alarm_sound(ringtone: AlarmRingtone, custom_path: &str, volume_percent: u32, looping: bool) {
    // 正式闹钟响铃期间禁止试听抢占或覆盖状态，避免提前静音与 UI 状态分裂
    if !looping && ACTIVE_MODE.load(Ordering::Acquire) == MODE_ALARM { return; }
    let vol = volume_percent.clamp(0, 100);
    if vol == 0 {
        if looping { stop_alarm_sound(); } else { stop_preview_sound(); }
        return;
    }
    let mode = if looping { MODE_ALARM } else { MODE_PREVIEW };
    ACTIVE_MODE.store(mode, Ordering::Release);
    let gen = ACTIVE_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    clear_active_child();
    let (max_secs, custom) = (if looping { 60 } else { 10 }, custom_path.trim().to_string());
    let _ = std::thread::Builder::new().name("wacisland-alarm".into()).stack_size(1024 * 1024).spawn(move || {
        logger::ensure_thread_stack_guarantee();
        if ringtone == AlarmRingtone::Custom {
            let p = PathBuf::from(&custom);
            let is_wav = p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("wav"));
            let played = !custom.is_empty() && p.is_file() && (
                (is_wav && play_wav_pcm_stream(&p, vol, max_secs, looping, gen))
                || (ACTIVE_GEN.load(Ordering::Acquire) == gen && play_via_helper(&p, vol, max_secs, looping, gen))
            );
            if !played && ACTIVE_GEN.load(Ordering::Acquire) == gen {
                logger::warn("CLOCK", &format!("Custom alarm audio unavailable '{}', falling back to Morning", custom));
                play_builtin(AlarmRingtone::Morning, vol, max_secs, looping, gen);
            }
        } else {
            play_builtin(ringtone, vol, max_secs, looping, gen);
        }
        if ACTIVE_GEN.load(Ordering::Acquire) == gen {
            let _ = ACTIVE_MODE.compare_exchange(mode, MODE_IDLE, Ordering::AcqRel, Ordering::Acquire);
        }
    });
}

/// 通过短命子进程打开原生 Windows 音频文件选择窗口，零主进程 Shell/XAML 内存污染。
pub fn pick_local_audio_file_blocking(english: bool) -> Result<Option<String>, String> {
    let err_msg = |zh: &str, en: &str| if english { en.to_string() } else { zh.to_string() };
    let exe = std::env::current_exe().map_err(|e| format!("{}: {e}", err_msg("无法定位程序路径", "Cannot locate executable")))?;
    cancel_audio_picker();
    let mut child = Command::new(exe)
        .args([CLI_PICK_FLAG, &std::process::id().to_string(), if english { "en" } else { "zh" }])
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW.0)
        .spawn().map_err(|e| format!("{}: {e}", err_msg("无法启动文件选择窗口", "Cannot open file picker")))?;
    let mut stdout = child.stdout.take();
    let child_id = child.id();
    *ACTIVE_PICKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
    let mut buf = Vec::new();
    if let Some(mut s) = stdout.take() { let _ = s.read_to_end(&mut buf); }
    let exited_ok = {
        let mut g = ACTIVE_PICKER.lock().unwrap_or_else(|e| e.into_inner());
        let mine = g.as_ref().is_some_and(|c| c.id() == child_id);
        if mine { g.take().and_then(|mut c| c.wait().ok()).is_some_and(|s| s.success()) } else { false }
    };
    if !exited_ok { return Ok(None); }
    let path = String::from_utf8_lossy(&buf).trim().to_string();
    if path.is_empty() { return Ok(None); }
    let pb = Path::new(&path);
    if !pb.is_file() { return Err(err_msg("所选音频文件不存在", "Selected audio file not found")); }
    if !is_supported_audio_path(pb) {
        return Err(err_msg(
            "不支持的音频格式（支持 WAV/MP3/M4A/AAC/FLAC/WMA/OGG）",
            "Unsupported audio format (WAV/MP3/M4A/AAC/FLAC/WMA/OGG)",
        ));
    }
    Ok(Some(path))
}

/// 通过短命子进程打开原生 Windows 文件保存/选择窗口导出或导入 `wacisland.json`，零主进程 Shell/XAML 内存污染。
pub fn pick_config_file_blocking(save: bool, english: bool) -> Result<Option<String>, String> {
    let err_msg = |zh: &str, en: &str| if english { en.to_string() } else { zh.to_string() };
    let exe = std::env::current_exe().map_err(|e| format!("{}: {e}", err_msg("无法定位程序路径", "Cannot locate executable")))?;
    cancel_audio_picker();
    let flag = if save { CLI_PICK_CONFIG_SAVE_FLAG } else { CLI_PICK_CONFIG_OPEN_FLAG };
    let mut child = Command::new(exe)
        .args([flag, &std::process::id().to_string(), if english { "en" } else { "zh" }])
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW.0)
        .spawn().map_err(|e| format!("{}: {e}", err_msg("无法启动文件选择窗口", "Cannot open file picker")))?;
    let mut stdout = child.stdout.take();
    let child_id = child.id();
    *ACTIVE_PICKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
    let mut buf = Vec::new();
    if let Some(mut s) = stdout.take() { let _ = s.read_to_end(&mut buf); }
    let exited_ok = {
        let mut g = ACTIVE_PICKER.lock().unwrap_or_else(|e| e.into_inner());
        let mine = g.as_ref().is_some_and(|c| c.id() == child_id);
        if mine { g.take().and_then(|mut c| c.wait().ok()).is_some_and(|s| s.success()) } else { false }
    };
    if !exited_ok { return Ok(None); }
    let path = String::from_utf8_lossy(&buf).trim().to_string();
    if path.is_empty() { return Ok(None); }
    Ok(Some(path))
}

unsafe fn show_config_save_dialog(english: bool) -> Option<String> {
    let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
    let w = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let title = w(if english { "Export Wacisland Configuration" } else { "导出 Wacisland 配置文件" });
    let name = w(if english { "Wacisland Config (*.json)" } else { "Wacisland 配置文件 (*.json)" });
    let spec = w("*.json");
    let def_name = w("wacisland.json");
    let def_ext = w("json");
    let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));
    let _ = dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: PCWSTR(spec.as_ptr()) }]);
    let _ = dialog.SetFileTypeIndex(1);
    let _ = dialog.SetFileName(PCWSTR(def_name.as_ptr()));
    let _ = dialog.SetDefaultExtension(PCWSTR(def_ext.as_ptr()));
    if let Ok(opts) = dialog.GetOptions() {
        let _ = dialog.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR);
    }
    dialog.Show(HWND::default()).ok()?;
    let pwstr: PWSTR = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
    let path = pwstr.to_string().ok();
    CoTaskMemFree(Some(pwstr.0 as *const c_void));
    path
}

unsafe fn show_config_open_dialog(english: bool) -> Option<String> {
    let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
    let w = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let title = w(if english { "Import Wacisland Configuration" } else { "导入 Wacisland 配置文件" });
    let name = w(if english { "Wacisland Config (*.json)" } else { "Wacisland 配置文件 (*.json)" });
    let spec = w("*.json");
    let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));
    let _ = dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: PCWSTR(spec.as_ptr()) }]);
    let _ = dialog.SetFileTypeIndex(1);
    if let Ok(opts) = dialog.GetOptions() {
        let _ = dialog.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR);
    }
    dialog.Show(HWND::default()).ok()?;
    let pwstr: PWSTR = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
    let path = pwstr.to_string().ok();
    CoTaskMemFree(Some(pwstr.0 as *const c_void));
    path
}

unsafe fn show_file_open_dialog(english: bool) -> Option<String> {
    let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
    let w = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let title = w(if english { "Select Custom Alarm Audio" } else { "选择自定义闹钟音频" });
    let name = w(if english { "Audio Files (*.wav;*.mp3;*.m4a;*.aac;*.flac;*.wma;*.ogg)" } else { "音频文件 (*.wav;*.mp3;*.m4a;*.aac;*.flac;*.wma;*.ogg)" });
    let spec = w("*.wav;*.mp3;*.m4a;*.aac;*.flac;*.wma;*.ogg");
    let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));
    let _ = dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: PCWSTR(spec.as_ptr()) }]);
    let _ = dialog.SetFileTypeIndex(1);
    if let Ok(opts) = dialog.GetOptions() {
        let _ = dialog.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR);
    }
    dialog.Show(HWND::default()).ok()?;
    let pwstr: PWSTR = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
    let path = pwstr.to_string().ok();
    CoTaskMemFree(Some(pwstr.0 as *const c_void));
    path
}

fn play_via_helper(path: &Path, vol: u32, max_secs: u64, looping: bool, gen: u64) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let pid = std::process::id();
    let ev_w = ready_event_name(pid, gen);
    let ready_ev = unsafe { CreateEventW(None, true, false, PCWSTR(ev_w.as_ptr())).ok() };
    let Ok(child) = Command::new(exe)
        .args([CLI_PLAY_FLAG, &pid.to_string(), &gen.to_string(), &vol.to_string(), &max_secs.to_string(), if looping { "1" } else { "0" }])
        .arg(path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW.0)
        .spawn() else {
            if let Some(h) = ready_ev { unsafe { let _ = CloseHandle(h); } }
            return false;
        };
    {
        let Ok(mut g) = ACTIVE_CHILD.lock() else {
            reap_child_nonblocking(child);
            if let Some(h) = ready_ev { unsafe { let _ = CloseHandle(h); } }
            return false;
        };
        if ACTIVE_GEN.load(Ordering::Acquire) != gen {
            reap_child_nonblocking(child);
            if let Some(h) = ready_ev { unsafe { let _ = CloseHandle(h); } }
            return true;
        }
        if let Some(old) = g.replace(ActiveChild { gen, child }) { reap_child_nonblocking(old.child); }
    }
    let start_deadline = Instant::now() + Duration::from_millis(3500);
    let deadline = Instant::now() + Duration::from_secs(max_secs + 2);
    let mut ready = false;
    let res = loop {
        if ACTIVE_GEN.load(Ordering::Acquire) != gen { break true; }
        if !ready {
            ready = ready_ev.is_some_and(|h| unsafe { WaitForSingleObject(h, 0) == WAIT_OBJECT_0 });
        }
        let Ok(mut g) = ACTIVE_CHILD.lock() else { break false };
        let done = match g.as_mut() {
            Some(ac) if ac.gen == gen => match ac.child.try_wait() {
                Ok(Some(st)) => { *g = None; Some(st.success()) }
                Ok(None) => None,
                Err(_) => { if let Some(ac) = g.take() { reap_child_nonblocking(ac.child); } Some(false) }
            },
            _ => Some(true),
        };
        drop(g);
        if let Some(ok) = done { break ok; }
        let now = Instant::now();
        if (!ready && now >= start_deadline) || now >= deadline {
            let old = ACTIVE_CHILD.lock().ok().and_then(|mut g| g.as_ref().is_some_and(|ac| ac.gen == gen).then(|| g.take()).flatten());
            if let Some(ac) = old { reap_child_nonblocking(ac.child); }
            if !ready { logger::warn("CLOCK", "Alarm audio helper timed out before first frame, falling back"); }
            break ready;
        }
        std::thread::sleep(Duration::from_millis(40));
    };
    if let Some(h) = ready_ev { unsafe { let _ = CloseHandle(h); } }
    res
}

// ── 轻量主进程 PCM WAV 流式直出（支持 8/16/24/32-bit int 与 32-bit float 及 5.1 下混） ──

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WavPcmInfo { sr: u32, src_ch: u16, bits: u16, is_float: bool, data_off: u64, data_len: u64 }

fn parse_wav_pcm_header(file: &mut File) -> Option<WavPcmInfo> {
    let mut riff = [0u8; 12];
    file.read_exact(&mut riff).ok()?;
    if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" { return None; }
    let file_len = file.metadata().ok()?.len();
    let (mut fmt_info, mut data_info) = (None, None);
    for _ in 0..64 {
        let mut hdr = [0u8; 8];
        if file.read_exact(&mut hdr).is_err() { break; }
        let sz = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;
        let pos = file.stream_position().ok()?;
        let next = pos.checked_add(sz + (sz & 1))?;
        if &hdr[0..4] == b"fmt " && sz >= 16 && sz <= 256 {
            let mut b = vec![0u8; sz as usize];
            file.read_exact(&mut b).ok()?;
            let mut tag = u16::from_le_bytes([b[0], b[1]]);
            if tag == 0xFFFE && b.len() >= 40 { tag = u16::from_le_bytes([b[24], b[25]]); }
            let ch = u16::from_le_bytes([b[2], b[3]]);
            let sr = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
            let bits = u16::from_le_bytes([b[14], b[15]]);
            let ok_fmt = (tag == 1 && matches!(bits, 8 | 16 | 24 | 32)) || (tag == 3 && bits == 32);
            if ok_fmt && (1..=8).contains(&ch) && (8000..=192_000).contains(&sr) {
                fmt_info = Some((sr, ch, bits, tag == 3));
            }
        } else if &hdr[0..4] == b"data" && sz > 0 {
            data_info = Some((pos, sz.min(file_len.saturating_sub(pos))));
        }
        if fmt_info.is_some() && data_info.is_some() { break; }
        if next > file_len || file.seek(SeekFrom::Start(next)).is_err() { break; }
    }
    let ((sr, src_ch, bits, is_float), (data_off, data_len)) = (fmt_info?, data_info?);
    (data_len >= u64::from(src_ch) * u64::from(bits / 8)).then_some(WavPcmInfo { sr, src_ch, bits, is_float, data_off, data_len })
}

#[inline]
fn push_downmixed_samples(dst: &mut Vec<i16>, s: &[f32], src_ch: usize, out_ch: u16, gain: f32) {
    let clamp_i16 = |v: f32| (v * gain * 32767.0).clamp(-32768.0, 32767.0) as i16;
    if out_ch == 1 {
        dst.push(clamp_i16(s[0]));
    } else if src_ch <= 2 {
        dst.push(clamp_i16(s[0]));
        dst.push(clamp_i16(s[src_ch.min(2) - 1]));
    } else {
        // 5.1 / 多声道：将中置（ch2）与环绕（ch4/ch5）下混到左右声道，保留人声与主旋律
        let c = s[2] * 0.707;
        let sl = if src_ch >= 5 { s[4] * 0.5 } else { 0.0 };
        let sr = if src_ch >= 6 { s[5] * 0.5 } else { 0.0 };
        dst.push(clamp_i16((s[0] + c + sl) * 0.72));
        dst.push(clamp_i16((s[1] + c + sr) * 0.72));
    }
}

fn play_wav_pcm_stream(path: &Path, vol: u32, max_secs: u64, looping: bool, gen: u64) -> bool {
    let Ok(mut file) = File::open(path) else { return false };
    let Some(info) = parse_wav_pcm_header(&mut file) else { return false };
    if file.seek(SeekFrom::Start(info.data_off)).is_err() { return false; }
    let (out_ch, bps, gain) = (if info.src_ch == 1 { 1u16 } else { 2u16 }, usize::from(info.bits / 8), vol.clamp(0, 100) as f32 / 100.0);
    let frame_sz = usize::from(info.src_ch) * bps;
    let mut raw = vec![0u8; (CHUNK_FRAMES * frame_sz).min(32_768) / frame_sz * frame_sz];
    let mut rem = info.data_len;
    let mut frame_f32 = [0.0f32; 8];
    stream_to_waveout(info.sr, out_ch, gen, None, Instant::now() + Duration::from_secs(max_secs), || {}, |dst| {
        dst.clear();
        let target = CHUNK_FRAMES * usize::from(out_ch);
        while dst.len() < target {
            if rem < frame_sz as u64 {
                if !looping || file.seek(SeekFrom::Start(info.data_off)).is_err() { break; }
                rem = info.data_len;
            }
            let want_frames = ((target - dst.len()) / usize::from(out_ch)).min(raw.len() / frame_sz).min((rem / frame_sz as u64) as usize);
            if want_frames == 0 { break; }
            let want_bytes = want_frames * frame_sz;
            let Ok(n) = file.read(&mut raw[..want_bytes]) else { break };
            let usable = (n / frame_sz) * frame_sz;
            if usable == 0 { break; }
            rem = rem.saturating_sub(usable as u64);
            for fr in raw[..usable].chunks_exact(frame_sz) {
                for c in 0..usize::from(info.src_ch) {
                    let b = &fr[c * bps..(c + 1) * bps];
                    frame_f32[c] = match (info.is_float, info.bits) {
                        (true, 32) => f32::from_le_bytes([b[0], b[1], b[2], b[3]]).clamp(-1.0, 1.0),
                        (false, 8) => (f32::from(b[0]) - 128.0) / 128.0,
                        (false, 16) => f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0,
                        (false, 24) => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
                        (false, 32) => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
                        _ => 0.0,
                    };
                }
                push_downmixed_samples(dst, &frame_f32, usize::from(info.src_ch), out_ch, gain);
            }
        }
        !dst.is_empty()
    })
}

// ── 内置 7 款表驱动多和声合成铃声（零外部资源、柔限幅高响度） ──

#[inline]
#[allow(clippy::too_many_arguments)]
fn synth_notes(t: f32, max_dt: f32, atk: f32, h1_amp: f32, h2_mul: f32, h2_amp: f32, h3_mul: f32, h3_amp: f32, bright_dec: f32, notes: &[(f32, f32, f32, f32)]) -> f32 {
    notes.iter().map(|&(st, f, a, dec)| {
        let dt = t - st;
        if dt < 0.0 || dt >= max_dt { return 0.0; }
        let (env, br, w) = ((dt / atk).min(1.0) * (-dt * dec).exp(), if bright_dec > 0.0 { (-dt * bright_dec).exp() } else { 1.0 }, 2.0 * PI * f * dt);
        (w.sin() * h1_amp + (h2_mul * w).sin() * (h2_amp * br) + (h3_mul * w).sin() * (h3_amp * br)) * env * a
    }).sum()
}

/// 合成单遍内置铃声 PCM（44.1 kHz 单声道 16-bit）。
pub fn synthesize_ringtone_pcm(ringtone: AlarmRingtone, volume_percent: u32) -> Vec<i16> {
    const MORNING: &[(f32, f32, f32, f32)] = &[
        (0.00, 523.25, 0.72, 4.2), (0.18, 659.25, 0.72, 4.2), (0.36, 783.99, 0.78, 3.8),
        (0.56, 1046.50, 0.88, 3.0), (1.06, 783.99, 0.72, 4.0), (1.24, 1046.50, 0.90, 2.5),
    ];
    const RADAR: &[(f32, f32, f32, f32)] = &[
        (0.00, 1174.66, 0.92, 18.0), (0.13, 1567.98, 0.86, 18.0), (0.26, 1174.66, 0.90, 18.0), (0.39, 1760.00, 0.94, 18.0),
        (0.76, 1174.66, 0.92, 18.0), (0.89, 1567.98, 0.86, 18.0), (1.02, 1174.66, 0.90, 18.0), (1.15, 2349.32, 0.96, 18.0),
    ];
    const CHIMES: &[(f32, f32, f32, f32)] = &[
        (0.00, 587.33, 0.65, 2.6), (0.14, 739.99, 0.68, 2.6), (0.28, 880.00, 0.72, 2.6),
        (0.42, 1108.73, 0.78, 2.6), (0.56, 1318.51, 0.82, 2.6), (0.95, 1174.66, 0.80, 2.6),
    ];
    const HARP: &[(f32, f32, f32, f32)] = &[
        (0.00, 349.23, 0.55, 2.8), (0.11, 440.00, 0.55, 2.8), (0.22, 523.25, 0.55, 2.8), (0.33, 659.25, 0.55, 2.8),
        (0.44, 783.99, 0.55, 2.8), (0.55, 880.00, 0.55, 2.8), (0.68, 1046.50, 0.55, 2.8), (1.05, 659.25, 0.55, 2.8),
    ];
    let gain = (volume_percent.clamp(0, 100) as f32 / 100.0) * 0.92;
    if gain <= 0.001 { return Vec::new(); }
    let dur_ms = match ringtone { AlarmRingtone::Morning | AlarmRingtone::Custom => 2250, AlarmRingtone::Radar => 1900, AlarmRingtone::Chimes => 2350, AlarmRingtone::Classic => 1950, AlarmRingtone::Harp => 2300, AlarmRingtone::Digital => 1650, AlarmRingtone::Gentle => 2150 };
    let total = (SYNTH_SR as usize) * dur_ms / 1000;
    (0..total).map(|i| {
        let t = i as f32 / SYNTH_SR as f32;
        let raw = match ringtone {
            AlarmRingtone::Morning | AlarmRingtone::Custom => synth_notes(t, 1.4, 0.006, 0.68, 2.0, 0.24, 3.0, 0.08, 0.0, MORNING),
            AlarmRingtone::Radar => synth_notes(t, 0.14, 0.004, 0.72, 2.0, 0.28, 3.0, 0.0, 0.0, RADAR),
            AlarmRingtone::Chimes => synth_notes(t, 1.5, 0.004, 0.68, 2.756, 0.22, 2.0, 0.10, 0.0, CHIMES),
            AlarmRingtone::Harp => synth_notes(t, 1.4, 0.008, 0.70, 2.0, 0.25, 3.0, 0.12, 7.5, HARP),
            AlarmRingtone::Classic if (0.00..0.68).contains(&t) || (0.92..1.60).contains(&t) => {
                let loc = if t < 0.80 { t } else { t - 0.92 };
                let gate = (loc / 0.012).min(1.0) * ((0.68 - loc) / 0.025).clamp(0.0, 1.0);
                let strike = 0.45 + 0.55 * (2.0 * PI * 21.0 * loc).sin().abs();
                ((2.0 * PI * 1980.0 * t).sin() * 0.46 + (2.0 * PI * 2640.0 * t).sin() * 0.34 + (2.0 * PI * 3960.0 * t).sin() * 0.20) * strike * gate * 0.95
            }
            AlarmRingtone::Classic => 0.0,
            AlarmRingtone::Digital => (0..4).find_map(|k| {
                let dt = t - k as f32 * 0.16;
                (dt >= 0.0 && dt < 0.095).then(|| {
                    let w = 2.0 * PI * 2217.46 * t;
                    (w.sin() * 0.72 + (3.0 * w).sin() * 0.20 + (5.0 * w).sin() * 0.08) * (dt / 0.003).min(1.0) * ((0.095 - dt) / 0.006).clamp(0.0, 1.0) * 0.90
                })
            }).unwrap_or(0.0),
            AlarmRingtone::Gentle => [(0.00f32, 0.92f32, [440.00f32, 554.37, 659.25]), (0.88, 1.15, [493.88, 659.25, 783.99])].iter().map(|&(st, dur, fs)| {
                let dt = t - st;
                if dt < 0.0 || dt >= dur { return 0.0; }
                let env = (dt / 0.12).min(1.0) * ((dur - dt) / 0.25).clamp(0.0, 1.0) * 0.30;
                fs.iter().map(|&f| (2.0 * PI * f * dt).sin() * env).sum::<f32>()
            }).sum(),
        };
        (((raw * 1.35).tanh() * gain).clamp(-1.0, 1.0) * i16::MAX as f32) as i16
    }).collect()
}

fn play_builtin(ringtone: AlarmRingtone, vol: u32, max_secs: u64, looping: bool, gen: u64) {
    let phrase = synthesize_ringtone_pcm(ringtone, vol);
    if phrase.is_empty() { return; }
    let (mut off, mut gap, loop_gap) = (0usize, 0usize, (SYNTH_SR as usize) * 550 / 1000);
    let _ = stream_to_waveout(SYNTH_SR, 1, gen, None, Instant::now() + Duration::from_secs(max_secs), || {}, |dst| {
        dst.clear();
        while dst.len() < CHUNK_FRAMES {
            if gap > 0 { let take = gap.min(CHUNK_FRAMES - dst.len()); dst.resize(dst.len() + take, 0); gap -= take; }
            else if off >= phrase.len() { if !looping { break; } off = 0; gap = loop_gap; }
            else { let take = (phrase.len() - off).min(CHUNK_FRAMES - dst.len()); dst.extend_from_slice(&phrase[off..off + take]); off += take; }
        }
        !dst.is_empty()
    });
}

// ── 双缓冲 waveOut 流式输出（单/双声道 PCM16，毫秒级停止，缓冲 <= 32 KB） ──

fn stream_to_waveout<R: FnMut(), F: FnMut(&mut Vec<i16>) -> bool>(
    sr: u32, ch: u16, gen: u64, parent: Option<HANDLE>, deadline: Instant, mut on_ready: R, mut fill: F,
) -> bool {
    if sr == 0 || (ch != 1 && ch != 2) { return false; }
    unsafe {
        let Ok(ev) = CreateEventW(None, false, false, None) else { return false };
        let fmt = WAVEFORMATEX { wFormatTag: 1, nChannels: ch, nSamplesPerSec: sr, nAvgBytesPerSec: sr * u32::from(ch * 2), nBlockAlign: ch * 2, wBitsPerSample: 16, cbSize: 0 };
        let mut hwo = HWAVEOUT::default();
        if waveOutOpen(Some(&mut hwo), WAVE_MAPPER, &fmt, ev.0 as usize, 0, CALLBACK_EVENT) != 0 { let _ = CloseHandle(ev); return false; }
        let (hdr_sz, cap) = (std::mem::size_of::<WAVEHDR>() as u32, CHUNK_FRAMES * usize::from(ch));
        let (mut bufs, mut hdrs, mut live) = ([Vec::with_capacity(cap), Vec::with_capacity(cap)], [WAVEHDR::default(); 2], [false; 2]);
        let (mut wrote, mut eof, mut aborted) = (false, false, false);
        let stop = || (gen != 0 && ACTIVE_GEN.load(Ordering::Acquire) != gen) || parent.is_some_and(|h| WaitForSingleObject(h, 0) == WAIT_OBJECT_0) || Instant::now() >= deadline;
        let submit = |h: &mut WAVEHDR, pcm: &[i16]| -> bool {
            *h = WAVEHDR { lpData: windows::core::PSTR(pcm.as_ptr() as *mut u8), dwBufferLength: (pcm.len() * 2) as u32, ..Default::default() };
            waveOutPrepareHeader(hwo, h, hdr_sz) == 0 && (waveOutWrite(hwo, h, hdr_sz) == 0 || { let _ = waveOutUnprepareHeader(hwo, h, hdr_sz); false })
        };
        for s in 0..2 {
            if stop() || !fill(&mut bufs[s]) || bufs[s].is_empty() || !submit(&mut hdrs[s], &bufs[s]) { eof = true; break; }
            if !wrote { wrote = true; on_ready(); }
            live[s] = true;
        }
        while live[0] || live[1] {
            if stop() { aborted = true; break; }
            let _ = WaitForSingleObject(ev, 25);
            for s in 0..2 {
                std::sync::atomic::compiler_fence(Ordering::Acquire);
                if !live[s] || (std::ptr::addr_of!(hdrs[s].dwFlags).read_volatile() & WHDR_DONE) == 0 { continue; }
                let _ = waveOutUnprepareHeader(hwo, &mut hdrs[s], hdr_sz);
                live[s] = false;
                if !eof && !stop() && fill(&mut bufs[s]) && !bufs[s].is_empty() && submit(&mut hdrs[s], &bufs[s]) { live[s] = true; } else { eof = true; }
            }
        }
        if aborted { let _ = waveOutReset(hwo); }
        for s in 0..2 { if live[s] { let _ = waveOutUnprepareHeader(hwo, &mut hdrs[s], hdr_sz); } }
        let _ = waveOutClose(hwo);
        let _ = CloseHandle(ev);
        wrote
    }
}

// ── 短命子进程专用：Windows Media Foundation 流式解码（MP3/M4A/AAC/FLAC/WMA/OGG/压缩WAV） ──

const MF_FIRST_AUDIO: u32 = 0xFFFF_FFFD;
const MF_ERR: u32 = 0x0000_0001;
const MF_EOF: u32 = 0x0000_0002;
const MF_FMT_CHG: u32 = 0x0000_0020;
const MF_MT_MAJOR: GUID = GUID::from_values(0x48eba18e, 0xf8c9, 0x4687, [0xbf, 0x11, 0x0a, 0x74, 0xc9, 0xf9, 0x6a, 0x8f]);
const MF_MT_SUBTYPE: GUID = GUID::from_values(0xf7e34c9a, 0x42e8, 0x4714, [0xb7, 0x4b, 0xcb, 0x29, 0xd7, 0x2c, 0x35, 0xe5]);
const MF_MT_CH: GUID = GUID::from_values(0x37e48bf5, 0x645e, 0x4c5b, [0x89, 0xde, 0xad, 0xa9, 0xe2, 0x9b, 0x69, 0x6a]);
const MF_MT_SR: GUID = GUID::from_values(0x5faeeae7, 0x0290, 0x4c31, [0x9e, 0x8a, 0xc5, 0x34, 0xf6, 0x8d, 0x9d, 0xba]);
const MF_MT_BITS: GUID = GUID::from_values(0xf2deb57f, 0x40fa, 0x4764, [0xaa, 0x33, 0xed, 0x4f, 0x2d, 0x1f, 0xf6, 0x69]);
const MF_AUDIO: GUID = GUID::from_values(0x73647561, 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71]);
const MF_PCM: GUID = GUID::from_values(0x00000001, 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71]);

#[repr(C)]
struct PropVarI64 { vt: u16, r: [u16; 3], val: i64, pad: u64 }
struct ComObj(*mut c_void);
impl ComObj { #[inline] unsafe fn vtbl(&self, idx: usize) -> *const c_void { *(*(self.0 as *const *const *const c_void)).add(idx) } }
impl Drop for ComObj {
    fn drop(&mut self) { if !self.0.is_null() { unsafe { let rel: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(self.vtbl(2)); rel(self.0); } } }
}
macro_rules! com_call {
    ($obj:expr, $idx:expr, fn($($t:ty),*) -> $ret:ty, $($arg:expr),*) => {{
        let f: unsafe extern "system" fn(*mut c_void, $($t),*) -> $ret = std::mem::transmute($obj.vtbl($idx));
        f($obj.0, $($arg),*)
    }};
}

unsafe fn query_reader_pcm16_format(rdr: &ComObj) -> Option<(u32, u16)> {
    let mut out_raw = std::ptr::null_mut();
    if com_call!(rdr, 6, fn(u32, *mut *mut c_void) -> HRESULT, MF_FIRST_AUDIO, &mut out_raw) != S_OK || out_raw.is_null() { return None; }
    let (out_mt, mut sub, mut sr, mut ch, mut bits) = (ComObj(out_raw), GUID::zeroed(), 0u32, 0u32, 0u32);
    if com_call!(out_mt, 10, fn(*const GUID, *mut GUID) -> HRESULT, &MF_MT_SUBTYPE, &mut sub) != S_OK || sub != MF_PCM
        || com_call!(out_mt, 7, fn(*const GUID, *mut u32) -> HRESULT, &MF_MT_BITS, &mut bits) != S_OK || bits != 16
        || com_call!(out_mt, 7, fn(*const GUID, *mut u32) -> HRESULT, &MF_MT_SR, &mut sr) != S_OK
        || com_call!(out_mt, 7, fn(*const GUID, *mut u32) -> HRESULT, &MF_MT_CH, &mut ch) != S_OK
        || !(8000..=192_000).contains(&sr) || ch == 0 || ch > 8 { return None; }
    Some((sr, ch as u16))
}

fn play_via_media_foundation(path: &Path, parent_pid: u32, ready_gen: u64, vol: u32, max_secs: u64, looping: bool) -> bool {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let finish_com = || if com_ok { CoUninitialize(); };
        // 父进程在子进程启动前已退出时直接返回，防止失去孤儿监控后继续播放 60 秒
        let parent_h = if parent_pid != 0 {
            match OpenProcess(PROCESS_SYNCHRONIZE, false, parent_pid) {
                Ok(h) => Some(h),
                Err(_) => { finish_com(); return false; }
            }
        } else { None };
        let (Ok(mfplat), Ok(mfread)) = (LoadLibraryW(windows::core::w!("mfplat.dll")), LoadLibraryW(windows::core::w!("mfreadwrite.dll"))) else {
            if let Some(h) = parent_h { let _ = CloseHandle(h); }
            finish_com();
            return false;
        };
        let (Some(p0), Some(p1), Some(p2), Some(p3)) = (
            GetProcAddress(mfplat, windows::core::s!("MFStartup")), GetProcAddress(mfplat, windows::core::s!("MFShutdown")),
            GetProcAddress(mfplat, windows::core::s!("MFCreateMediaType")), GetProcAddress(mfread, windows::core::s!("MFCreateSourceReaderFromURL")),
        ) else {
            if let Some(h) = parent_h { let _ = CloseHandle(h); }
            finish_com();
            return false;
        };
        let mf_start: unsafe extern "system" fn(u32, u32) -> HRESULT = std::mem::transmute(p0);
        let mf_stop: unsafe extern "system" fn() -> HRESULT = std::mem::transmute(p1);
        let mf_mt: unsafe extern "system" fn(*mut *mut c_void) -> HRESULT = std::mem::transmute(p2);
        let mf_rdr: unsafe extern "system" fn(PCWSTR, *mut c_void, *mut *mut c_void) -> HRESULT = std::mem::transmute(p3);
        if mf_start(0x0002_0070, 0) != S_OK && mf_start(0x0001_0070, 0) != S_OK {
            if let Some(h) = parent_h { let _ = CloseHandle(h); }
            finish_com();
            return false;
        }

        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let open_reader = || -> Option<(ComObj, u32, u16)> {
            let (mut r_raw, mut mt_raw) = (std::ptr::null_mut(), std::ptr::null_mut());
            if mf_rdr(PCWSTR(wide.as_ptr()), std::ptr::null_mut(), &mut r_raw) != S_OK || r_raw.is_null() { return None; }
            let rdr = ComObj(r_raw);
            if mf_mt(&mut mt_raw) != S_OK || mt_raw.is_null() { return None; }
            let req = ComObj(mt_raw);
            if com_call!(req, 24, fn(*const GUID, *const GUID) -> HRESULT, &MF_MT_MAJOR, &MF_AUDIO) != S_OK
                || com_call!(req, 24, fn(*const GUID, *const GUID) -> HRESULT, &MF_MT_SUBTYPE, &MF_PCM) != S_OK
                || com_call!(req, 21, fn(*const GUID, u32) -> HRESULT, &MF_MT_BITS, 16) != S_OK
                || com_call!(rdr, 7, fn(u32, *mut u32, *mut c_void) -> HRESULT, MF_FIRST_AUDIO, std::ptr::null_mut(), req.0) != S_OK { return None; }
            let (sr, ch) = query_reader_pcm16_format(&rdr)?;
            Some((rdr, sr, ch))
        };

        let deadline = Instant::now() + Duration::from_secs(max_secs);
        let ok = if let Some((mut rdr, sr, mut src_ch)) = open_reader() {
            let (out_ch, gain) = (if src_ch == 1 { 1u16 } else { 2u16 }, vol.clamp(0, 100) as f32 / 100.0);
            let (target, mut cur) = (CHUNK_FRAMES * usize::from(out_ch), 0usize);
            let mut pend = Vec::<i16>::with_capacity(target * 2);
            let mut frame_f32 = [0.0f32; 8];
            let signal_ready = || {
                if parent_pid != 0 && ready_gen != 0 {
                    let ev_w = ready_event_name(parent_pid, ready_gen);
                    if let Ok(h) = CreateEventW(None, true, false, PCWSTR(ev_w.as_ptr())) {
                        let _ = SetEvent(h);
                        let _ = CloseHandle(h);
                    }
                }
            };
            stream_to_waveout(sr, out_ch, 0, parent_h, deadline, signal_ready, |dst| {
                dst.clear();
                let (mut eof_streak, mut empty_streak) = (0u32, 0u32);
                while dst.len() < target {
                    if Instant::now() >= deadline || parent_h.is_some_and(|h| WaitForSingleObject(h, 0) == WAIT_OBJECT_0) { break; }
                    if cur < pend.len() {
                        let n = (pend.len() - cur).min(target - dst.len());
                        dst.extend_from_slice(&pend[cur..cur + n]); cur += n;
                        if cur >= pend.len() { pend.clear(); cur = 0; }
                        continue;
                    }
                    let (mut flags, mut s_raw) = (0u32, std::ptr::null_mut());
                    if com_call!(rdr, 9, fn(u32, u32, *mut u32, *mut u32, *mut i64, *mut *mut c_void) -> HRESULT, MF_FIRST_AUDIO, 0, std::ptr::null_mut(), &mut flags, std::ptr::null_mut(), &mut s_raw) != S_OK { break; }
                    // 无论 flags 为何都立即托管 s_raw，避免 EOF 同时返回 sample 时 COM 泄漏
                    let sample_opt = (!s_raw.is_null()).then(|| ComObj(s_raw));
                    if (flags & MF_ERR) != 0 { break; }
                    if (flags & MF_FMT_CHG) != 0 {
                        match query_reader_pcm16_format(&rdr) {
                            Some((nsr, nch)) if nsr == sr => src_ch = nch,
                            _ => break,
                        }
                    }
                    if (flags & MF_EOF) != 0 {
                        eof_streak += 1;
                        if !looping || eof_streak > 2 { break; }
                        let (z, pos0) = (GUID::zeroed(), PropVarI64 { vt: 20, r: [0; 3], val: 0, pad: 0 });
                        if com_call!(rdr, 8, fn(*const GUID, *const PropVarI64) -> HRESULT, &z, &pos0) != S_OK {
                            match open_reader() {
                                Some((nr, nsr, nch)) if nsr == sr => { rdr = nr; src_ch = nch; }
                                _ => break,
                            }
                        }
                        continue;
                    }
                    let Some(sample) = sample_opt else {
                        empty_streak += 1;
                        if empty_streak > 32 { break; }
                        continue;
                    };
                    let mut b_raw = std::ptr::null_mut();
                    if com_call!(sample, 41, fn(*mut *mut c_void) -> HRESULT, &mut b_raw) != S_OK || b_raw.is_null() {
                        empty_streak += 1;
                        if empty_streak > 32 { break; }
                        continue;
                    }
                    let (mbuf, mut ptr, mut len) = (ComObj(b_raw), std::ptr::null(), 0u32);
                    let before = pend.len();
                    if com_call!(mbuf, 3, fn(*mut *const u8, *mut u32, *mut u32) -> HRESULT, &mut ptr, std::ptr::null_mut(), &mut len) == S_OK {
                        let fbytes = usize::from(src_ch) * 2;
                        if !ptr.is_null() && len as usize >= fbytes {
                            for f in std::slice::from_raw_parts(ptr, len as usize).chunks_exact(fbytes) {
                                for c in 0..usize::from(src_ch) {
                                    frame_f32[c] = f32::from(i16::from_le_bytes([f[c * 2], f[c * 2 + 1]])) / 32768.0;
                                }
                                push_downmixed_samples(&mut pend, &frame_f32, usize::from(src_ch), out_ch, gain);
                            }
                        }
                        // Lock 成功时无论长度或指针为何都保证配对 Unlock
                        let _ = com_call!(mbuf, 4, fn() -> HRESULT,);
                    }
                    if pend.len() > before { eof_streak = 0; empty_streak = 0; } else {
                        empty_streak += 1;
                        if empty_streak > 32 { break; }
                    }
                }
                !dst.is_empty()
            })
        } else { false };
        if let Some(h) = parent_h { let _ = CloseHandle(h); }
        let _ = mf_stop();
        finish_com();
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;

    #[test]
    fn builtin_ringtones_wav_parser_downmix_and_ringing_guard() {
        for &rt in AlarmRingtone::ALL.iter().filter(|&&r| r != AlarmRingtone::Custom) {
            let pcm = synthesize_ringtone_pcm(rt, ALARM_VOLUME_DEFAULT);
            let peak = |v: &[i16]| v.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
            assert!(pcm.len() > 60_000 && peak(&pcm) > 12_000, "{rt:?} must be clearly audible");
            assert!(peak(&synthesize_ringtone_pcm(rt, 100)) > peak(&synthesize_ringtone_pcm(rt, 25)) * 2);
        }
        assert!(synthesize_ringtone_pcm(AlarmRingtone::Morning, 0).is_empty());
        assert!(is_supported_audio_path(Path::new("C:/Music/wake.MP3")) && is_supported_audio_path(Path::new("alarm.flac")));
        assert!(!is_supported_audio_path(Path::new("note.txt")));
        assert_eq!(display_custom_audio_name("C:/a/wake.mp3").as_deref(), Some("wake.mp3"));
        assert_eq!(display_custom_audio_name("   "), None);

        // 5.1 下混保留中置声道人声
        let mut dm = Vec::new();
        push_downmixed_samples(&mut dm, &[0.0, 0.0, 0.8, 0.0, 0.0, 0.0, 0.0, 0.0], 6, 2, 1.0);
        assert!(dm.len() == 2 && dm[0] > 10_000 && dm[1] == dm[0]);

        // 轻量 PCM WAV 头部解析（含 24-bit 与非标准块跳过）
        let tmp = std::env::temp_dir().join(format!("wacisland_wav_test_{}.wav", std::process::id()));
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF"); wav.extend_from_slice(&50u32.to_le_bytes()); wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"JUNK"); wav.extend_from_slice(&4u32.to_le_bytes()); wav.extend_from_slice(&[0u8; 4]);
        wav.extend_from_slice(b"fmt "); wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&48_000u32.to_le_bytes()); wav.extend_from_slice(&288_000u32.to_le_bytes());
        wav.extend_from_slice(&6u16.to_le_bytes()); wav.extend_from_slice(&24u16.to_le_bytes());
        wav.extend_from_slice(b"data"); wav.extend_from_slice(&6u32.to_le_bytes()); wav.extend_from_slice(&[0u8; 6]);
        std::fs::write(&tmp, &wav).unwrap();
        let parsed = parse_wav_pcm_header(&mut File::open(&tmp).unwrap());
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(parsed, Some(WavPcmInfo { sr: 48_000, src_ch: 2, bits: 24, is_float: false, data_off: 56, data_len: 6 }));

        // 正式响铃态下试听与 stop_preview_sound 均不可覆盖或中断正式闹钟状态
        ACTIVE_MODE.store(MODE_ALARM, Ordering::Release);
        let gen0 = ACTIVE_GEN.load(Ordering::Acquire);
        play_alarm_sound(AlarmRingtone::Radar, "", 85, false);
        stop_preview_sound();
        assert_eq!(ACTIVE_MODE.load(Ordering::Acquire), MODE_ALARM);
        assert_eq!(ACTIVE_GEN.load(Ordering::Acquire), gen0);
        stop_alarm_sound();
        assert_eq!(ACTIVE_MODE.load(Ordering::Acquire), MODE_IDLE);

        // 严守主进程零重型 DLL 红线
        for dll in [windows::core::w!("mfplat.dll"), windows::core::w!("mfreadwrite.dll"), windows::core::w!("comdlg32.dll")] {
            assert!(unsafe { GetModuleHandleW(dll).is_err() }, "heavy DLL {:?} must not load in main process", dll);
        }
    }
}
