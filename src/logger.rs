use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, HMODULE};
use windows::Win32::Storage::FileSystem::WriteFile;
use windows::Win32::System::Diagnostics::Debug::{
    SetUnhandledExceptionFilter, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
};
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{GetCurrentThreadId, SetThreadStackGuarantee};

static LOG_FILE: OnceLock<Mutex<File>> = OnceLock::new();
static LOG_RAW_HANDLE: AtomicIsize = AtomicIsize::new(0);
static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
static LAST_CLEANUP_SECS: AtomicU64 = AtomicU64::new(0);

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const LOG_RETENTION_SECS: u64 = 3 * 24 * 3600;
const CLEANUP_CHECK_INTERVAL_SECS: u64 = 6 * 3600;
const THREAD_STACK_GUARANTEE_BYTES: u32 = 32 * 1024;
const EXCEPTION_ACCESS_VIOLATION_CODE: u32 = 0xC000_0005;

/// 为当前线程预留 32 KB 栈溢出保护页，确保 STATUS_STACK_OVERFLOW 时 SEH 过滤器有足够栈空间落盘
pub fn ensure_thread_stack_guarantee() {
    let mut bytes = THREAD_STACK_GUARANTEE_BYTES;
    unsafe {
        let _ = SetThreadStackGuarantee(&mut bytes);
    }
}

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
        let raw = file.as_raw_handle() as isize;
        if LOG_FILE.set(Mutex::new(file)).is_ok() {
            LOG_RAW_HANDLE.store(raw, Ordering::Release);
        }
    }

    ensure_thread_stack_guarantee();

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

struct StackBuf<const N: usize> {
    data: [u8; N],
    len: usize,
}

impl<const N: usize> StackBuf<N> {
    const fn new() -> Self {
        Self {
            data: [0; N],
            len: 0,
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        let avail = N.saturating_sub(self.len);
        let n = bytes.len().min(avail);
        if n > 0 {
            self.data[self.len..self.len + n].copy_from_slice(&bytes[..n]);
            self.len += n;
        }
    }

    fn push_dec(&mut self, mut v: u32, min_digits: usize) {
        let mut tmp = [b'0'; 10];
        let mut i = tmp.len();
        loop {
            i -= 1;
            tmp[i] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        let start = i.min(tmp.len().saturating_sub(min_digits));
        self.push_bytes(&tmp[start..]);
    }

    fn push_hex(&mut self, mut v: u64, min_digits: usize) {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        let mut tmp = [b'0'; 16];
        let mut i = tmp.len();
        loop {
            i -= 1;
            tmp[i] = HEX[(v & 0xF) as usize];
            v >>= 4;
            if v == 0 {
                break;
            }
        }
        let start = i.min(tmp.len().saturating_sub(min_digits));
        self.push_bytes(&tmp[start..]);
    }

    fn push_utf16_basename(&mut self, units: &[u16]) {
        let start = units
            .iter()
            .rposition(|&u| u == b'\\' as u16 || u == b'/' as u16)
            .map_or(0, |idx| idx + 1);
        let mut utf8 = [0u8; 4];
        for ch in std::char::decode_utf16(units[start..].iter().copied()) {
            let c = ch.unwrap_or('?');
            self.push_bytes(c.encode_utf8(&mut utf8).as_bytes());
        }
    }

    fn as_slice(&self) -> &[u8] {
        &self.data[..self.len]
    }
}

#[allow(clippy::too_many_arguments)]
fn format_seh_crash_line(
    buf: &mut StackBuf<512>,
    stamp: (u16, u16, u16, u16, u16, u16, u16),
    tid: u32,
    rec: Option<(u32, usize, Option<(usize, usize)>)>,
    module: Option<(&[u16], usize)>,
) {
    let (year, month, day, hour, minute, second, ms) = stamp;
    buf.push_bytes(b"[");
    buf.push_dec(u32::from(year), 4);
    buf.push_bytes(b"-");
    buf.push_dec(u32::from(month), 2);
    buf.push_bytes(b"-");
    buf.push_dec(u32::from(day), 2);
    buf.push_bytes(b" ");
    buf.push_dec(u32::from(hour), 2);
    buf.push_bytes(b":");
    buf.push_dec(u32::from(minute), 2);
    buf.push_bytes(b":");
    buf.push_dec(u32::from(second), 2);
    buf.push_bytes(b".");
    buf.push_dec(u32::from(ms), 3);
    buf.push_bytes(b"] [FATAL] [SEH_CRASH] tid=");
    buf.push_dec(tid, 1);
    if let Some((code, addr, av_info)) = rec {
        buf.push_bytes(b" code=0x");
        buf.push_hex(u64::from(code), 8);
        buf.push_bytes(b" addr=0x");
        buf.push_hex(addr as u64, 16);
        if let Some((mod_units, rva)) = module {
            buf.push_bytes(b" module='");
            buf.push_utf16_basename(mod_units);
            buf.push_bytes(b"'+0x");
            buf.push_hex(rva as u64, 1);
        }
        if let Some((access_kind, fault_addr)) = av_info {
            buf.push_bytes(match access_kind {
                0 => b" access=R fault=0x",
                1 => b" access=W fault=0x",
                8 => b" access=DEP fault=0x",
                _ => b" access=? fault=0x",
            });
            buf.push_hex(fault_addr as u64, 16);
        }
    } else {
        buf.push_bytes(b" Unhandled Windows exception (null record)");
    }
    buf.push_bytes(b"\r\n");
}

/// 崩溃路径严禁堆分配与阻塞 Mutex，直接通过预存追加句柄 WriteFile 落盘
unsafe extern "system" fn seh_exception_filter(info: *const EXCEPTION_POINTERS) -> i32 {
    let raw = LOG_RAW_HANDLE.load(Ordering::Acquire);
    if raw == 0 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let st = GetLocalTime();
    let tid = GetCurrentThreadId();
    let mut mod_buf = [0u16; 260];
    let mut mod_info: Option<(&[u16], usize)> = None;
    let rec_info = if !info.is_null() && !(*info).ExceptionRecord.is_null() {
        let rec = &*(*info).ExceptionRecord;
        let code = rec.ExceptionCode.0 as u32;
        let addr = rec.ExceptionAddress as usize;
        let mut hmod = HMODULE::default();
        if GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(addr as *const u16),
            &mut hmod,
        )
        .is_ok()
            && !hmod.0.is_null()
        {
            let n = (GetModuleFileNameW(hmod, &mut mod_buf) as usize).min(mod_buf.len());
            if n > 0 {
                mod_info = Some((&mod_buf[..n], addr.saturating_sub(hmod.0 as usize)));
            }
        }
        let av_info = (code == EXCEPTION_ACCESS_VIOLATION_CODE && rec.NumberParameters >= 2)
            .then_some((rec.ExceptionInformation[0], rec.ExceptionInformation[1]));
        Some((code, addr, av_info))
    } else {
        None
    };

    let mut buf = StackBuf::<512>::new();
    format_seh_crash_line(
        &mut buf,
        (
            st.wYear,
            st.wMonth,
            st.wDay,
            st.wHour,
            st.wMinute,
            st.wSecond,
            st.wMilliseconds,
        ),
        tid,
        rec_info,
        mod_info,
    );
    let mut written = 0u32;
    let _ = WriteFile(
        HANDLE(raw as *mut _),
        Some(buf.as_slice()),
        Some(&mut written),
        None,
    );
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

#[cfg(test)]
mod tests {
    use super::{format_seh_crash_line, StackBuf, EXCEPTION_ACCESS_VIOLATION_CODE};

    #[test]
    fn seh_line_formatter_is_heap_free_and_truncates_safely() {
        let mut buf = StackBuf::<512>::new();
        let mod_path: Vec<u16> = r"C:\Windows\System32\AudioSes.dll".encode_utf16().collect();
        format_seh_crash_line(
            &mut buf,
            (2026, 12, 27, 9, 5, 3, 42),
            1234,
            Some((EXCEPTION_ACCESS_VIOLATION_CODE, 0x7FF8_0010_1234, Some((1, 0x0000_0000_0000_0018)))),
            Some((&mod_path, 0x1234)),
        );
        let text = std::str::from_utf8(buf.as_slice()).unwrap();
        assert_eq!(
            text,
            "[2026-12-27 09:05:03.042] [FATAL] [SEH_CRASH] tid=1234 code=0xC0000005 addr=0x00007FF800101234 module='AudioSes.dll'+0x1234 access=W fault=0x0000000000000018\r\n"
        );

        let mut overflow = StackBuf::<512>::new();
        let long_mod: Vec<u16> = "a".repeat(800).encode_utf16().collect();
        format_seh_crash_line(
            &mut overflow,
            (2026, 12, 27, 20, 0, 0, 0),
            99,
            Some((0xC000_00FD, 0x1000, None)),
            Some((&long_mod, 0x20)),
        );
        assert_eq!(overflow.as_slice().len(), 512);
    }
}
