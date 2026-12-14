use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::PCWSTR;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::Diagnostics::Debug::{
    SetUnhandledExceptionFilter, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
};
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::System::SystemInformation::GetLocalTime;

static LOG_FILE: OnceLock<Mutex<File>> = OnceLock::new();
static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
static LAST_CLEANUP_SECS: AtomicU64 = AtomicU64::new(0);

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const LOG_RETENTION_SECS: u64 = 3 * 24 * 3600;
const CLEANUP_CHECK_INTERVAL_SECS: u64 = 6 * 3600;

pub fn log_path() -> PathBuf {
    if let Some(p) = LOG_PATH.get() {
        return p.clone();
    }
    if let Ok(mut exe) = std::env::current_exe() {
        exe.pop();
        let dir = exe.join("logs");
        let _ = fs::create_dir_all(&dir);
        return dir.join("wacisland.log");
    }
    PathBuf::from("wacisland.log")
}

pub fn init() {
    let path = log_path();
    let _ = LOG_PATH.set(path.clone());

    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() >= MAX_LOG_BYTES {
            let st = unsafe { GetLocalTime() };
            let stamp = format!(
                "wacisland-{:04}{:02}{:02}-{:02}{:02}{:02}.log",
                st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
            );
            let rotated = path
                .parent()
                .map(|d| d.join(&stamp))
                .unwrap_or_else(|| path.with_extension("log.1"));
            let _ = fs::remove_file(&rotated);
            let _ = fs::rename(&path, &rotated);
        }
    }

    cleanup_expired_logs(&path);
    LAST_CLEANUP_SECS.store(unix_now_secs(), Ordering::Relaxed);

    if let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = LOG_FILE.set(Mutex::new(file));
    }

    std::panic::set_hook(Box::new(|info| {
        let thread_name = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_string()
        };
        write_line(
            "FATAL",
            "PANIC",
            &format!("thread='{}' at {} :: {}", thread_name, loc, payload),
        );
    }));

    unsafe {
        SetUnhandledExceptionFilter(Some(seh_exception_filter));
    }

    info(
        "BOOT",
        &format!("========== Wacisland v{} starting ==========", env!("CARGO_PKG_VERSION")),
    );
}

unsafe extern "system" fn seh_exception_filter(info: *const EXCEPTION_POINTERS) -> i32 {
    if !info.is_null() {
        let rec = (*info).ExceptionRecord;
        if !rec.is_null() {
            let code = (*rec).ExceptionCode.0 as u32;
            let addr = (*rec).ExceptionAddress as usize;
            let mut hmod = HMODULE::default();
            let mod_info = if GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                PCWSTR(addr as *const u16),
                &mut hmod,
            )
            .is_ok()
                && !hmod.0.is_null()
            {
                let mut buf = [0u16; 260];
                let n = GetModuleFileNameW(hmod, &mut buf) as usize;
                let path = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
                let name = path.rsplit(['\\', '/']).next().unwrap_or(&path);
                let rva = addr.saturating_sub(hmod.0 as usize);
                format!(" module='{}'+0x{:X}", name, rva)
            } else {
                String::new()
            };
            write_line(
                "FATAL",
                "SEH_CRASH",
                &format!(
                    "Unhandled Windows exception code=0x{:08X} addr=0x{:016X}{}",
                    code, addr, mod_info
                ),
            );
        } else {
            write_line("FATAL", "SEH_CRASH", "Unhandled Windows exception (null record)");
        }
    }
    EXCEPTION_CONTINUE_SEARCH
}

fn timestamp_now() -> String {
    let st = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    )
}

fn write_line(level: &str, module: &str, msg: &str) {
    let now_s = unix_now_secs();
    let prev = LAST_CLEANUP_SECS.load(Ordering::Relaxed);
    if now_s.saturating_sub(prev) >= CLEANUP_CHECK_INTERVAL_SECS
        && LAST_CLEANUP_SECS
            .compare_exchange(prev, now_s, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    {
        if let Some(p) = LOG_PATH.get() {
            cleanup_expired_logs(p);
        }
    }
    let line = format!("[{}] [{}] [{}] {}\r\n", timestamp_now(), level, module, msg);
    if let Some(lock) = LOG_FILE.get() {
        if let Ok(mut f) = lock.lock() {
            let _ = f.write_all(line.as_bytes());
            let _ = f.flush();
        }
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn is_wacisland_log_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".log")
        || lower.contains(".log.")
        || (lower.starts_with("wacisland") && lower.contains("log"))
}

fn cleanup_expired_logs(active_path: &Path) {
    let now = SystemTime::now();
    let max_age = Duration::from_secs(LOG_RETENTION_SECS);
    let mut dirs = Vec::new();
    if let Some(log_dir) = active_path.parent() {
        dirs.push(log_dir.to_path_buf());
        if let Some(exe_dir) = log_dir.parent() {
            dirs.push(exe_dir.to_path_buf());
        }
    }
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p == active_path || !p.is_file() {
                continue;
            }
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !is_wacisland_log_filename(name) {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                if let Ok(modified) = meta.modified() {
                    if now.duration_since(modified).unwrap_or_default() >= max_age {
                        let _ = fs::remove_file(&p);
                    }
                }
            }
        }
    }
}

pub fn info(module: &str, msg: &str) {
    write_line("INFO", module, msg);
}

pub fn warn(module: &str, msg: &str) {
    write_line("WARN", module, msg);
}

pub fn error(module: &str, msg: &str) {
    write_line("ERROR", module, msg);
}
