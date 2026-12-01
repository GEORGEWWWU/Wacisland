use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use windows::Win32::System::Diagnostics::Debug::{
    SetUnhandledExceptionFilter, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
};
use windows::Win32::System::SystemInformation::GetLocalTime;

static LOG_FILE: OnceLock<Mutex<File>> = OnceLock::new();
static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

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

/// Initializes portable file logging + Rust panic hook + Win32 SEH unhandled crash filter.
pub fn init() {
    let path = log_path();
    let _ = LOG_PATH.set(path.clone());

    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() >= MAX_LOG_BYTES {
            let rotated = path.with_extension("log.1");
            let _ = fs::remove_file(&rotated);
            let _ = fs::rename(&path, &rotated);
        }
    }

    if let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = LOG_FILE.set(Mutex::new(file));
    }

    // Install Rust panic hook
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

    // Install Win32 native SEH crash handler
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
            write_line(
                "FATAL",
                "SEH_CRASH",
                &format!(
                    "Unhandled Windows exception code=0x{:08X} addr=0x{:016X}",
                    code, addr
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
    let line = format!("[{}] [{}] [{}] {}\r\n", timestamp_now(), level, module, msg);
    if let Some(lock) = LOG_FILE.get() {
        if let Ok(mut f) = lock.lock() {
            let _ = f.write_all(line.as_bytes());
            let _ = f.flush();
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
