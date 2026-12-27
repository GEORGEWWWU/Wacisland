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
const EXCEPTION_IN_PAGE_ERROR_CODE: u32 = 0xC000_0006;
const SEH_MODULE_NAME_MAX_BYTES: usize = 128;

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

    fn push_timestamp(&mut self, stamp: (u16, u16, u16, u16, u16, u16, u16)) {
        let (year, month, day, hour, minute, second, ms) = stamp;
        self.push_bytes(b"[");
        self.push_dec(u32::from(year), 4);
        self.push_bytes(b"-");
        self.push_dec(u32::from(month), 2);
        self.push_bytes(b"-");
        self.push_dec(u32::from(day), 2);
        self.push_bytes(b" ");
        self.push_dec(u32::from(hour), 2);
        self.push_bytes(b":");
        self.push_dec(u32::from(minute), 2);
        self.push_bytes(b":");
        self.push_dec(u32::from(second), 2);
        self.push_bytes(b".");
        self.push_dec(u32::from(ms), 3);
        self.push_bytes(b"]");
    }

    fn push_utf16_basename_bounded(&mut self, units: &[u16], max_bytes: usize) {
        // GetModuleFileNameW 截断时会写入结尾 0u16，须先裁切避免日志混入 NUL 字节
        let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
        let trimmed = &units[..end];
        let start = trimmed
            .iter()
            .rposition(|&u| u == b'\\' as u16 || u == b'/' as u16)
            .map_or(0, |idx| idx + 1);
        let limit = self.len.saturating_add(max_bytes).min(N);
        let mut utf8 = [0u8; 4];
        for ch in std::char::decode_utf16(trimmed[start..].iter().copied()) {
            let c = ch.unwrap_or('?');
            let encoded = c.encode_utf8(&mut utf8).as_bytes();
            if self.len + encoded.len() > limit {
                break;
            }
            self.push_bytes(encoded);
        }
    }

    fn as_slice(&self) -> &[u8] {
        &self.data[..self.len]
    }
}

fn format_seh_crash_line(
    buf: &mut StackBuf<512>,
    stamp: (u16, u16, u16, u16, u16, u16, u16),
    tid: u32,
    rec: Option<(u32, usize, Option<(usize, usize)>)>,
) {
    buf.push_timestamp(stamp);
    buf.push_bytes(b" [FATAL] [SEH_CRASH] tid=");
    buf.push_dec(tid, 1);
    if let Some((code, addr, av_info)) = rec {
        buf.push_bytes(b" code=0x");
        buf.push_hex(u64::from(code), 8);
        buf.push_bytes(b" addr=0x");
        buf.push_hex(addr as u64, 16);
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

fn format_seh_module_line(
    buf: &mut StackBuf<512>,
    stamp: (u16, u16, u16, u16, u16, u16, u16),
    tid: u32,
    mod_units: &[u16],
    rva: usize,
) {
    buf.push_timestamp(stamp);
    buf.push_bytes(b" [FATAL] [SEH_MODULE] tid=");
    buf.push_dec(tid, 1);
    buf.push_bytes(b" module='");
    buf.push_utf16_basename_bounded(mod_units, SEH_MODULE_NAME_MAX_BYTES);
    buf.push_bytes(b"'+0x");
    buf.push_hex(rva as u64, 1);
    buf.push_bytes(b"\r\n");
}

/// 拆分到独立栈帧，避免在第一步核心崩盘记录落盘前占用大缓冲或触碰 Loader Lock
#[inline(never)]
unsafe fn write_seh_module_line(
    raw: isize,
    stamp: (u16, u16, u16, u16, u16, u16, u16),
    tid: u32,
    addr: usize,
) {
    let mut hmod = HMODULE::default();
    if GetModuleHandleExW(
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        PCWSTR(addr as *const u16),
        &mut hmod,
    )
    .is_ok()
        && !hmod.0.is_null()
    {
        let mut mod_buf = [0u16; 260];
        let n = (GetModuleFileNameW(hmod, &mut mod_buf) as usize).min(mod_buf.len());
        if n > 0 {
            let mut buf = StackBuf::<512>::new();
            format_seh_module_line(
                &mut buf,
                stamp,
                tid,
                &mod_buf[..n],
                addr.saturating_sub(hmod.0 as usize),
            );
            let mut written = 0u32;
            let _ = WriteFile(
                HANDLE(raw as *mut _),
                Some(buf.as_slice()),
                Some(&mut written),
                None,
            );
        }
    }
}

/// 崩溃路径严禁堆分配与阻塞 Mutex；先保底直写核心记录，再尽力查询模块避免 Loader Lock 死锁丢日志
unsafe extern "system" fn seh_exception_filter(info: *const EXCEPTION_POINTERS) -> i32 {
    let raw = LOG_RAW_HANDLE.load(Ordering::Acquire);
    if raw == 0 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let st = GetLocalTime();
    let stamp = (
        st.wYear,
        st.wMonth,
        st.wDay,
        st.wHour,
        st.wMinute,
        st.wSecond,
        st.wMilliseconds,
    );
    let tid = GetCurrentThreadId();
    let rec_info = if !info.is_null() && !(*info).ExceptionRecord.is_null() {
        let rec = &*(*info).ExceptionRecord;
        let code = rec.ExceptionCode.0 as u32;
        let addr = rec.ExceptionAddress as usize;
        let av_info = ((code == EXCEPTION_ACCESS_VIOLATION_CODE
            || code == EXCEPTION_IN_PAGE_ERROR_CODE)
            && rec.NumberParameters >= 2)
            .then(|| (rec.ExceptionInformation[0], rec.ExceptionInformation[1]));
        Some((code, addr, av_info))
    } else {
        None
    };

    let mut buf = StackBuf::<512>::new();
    format_seh_crash_line(&mut buf, stamp, tid, rec_info);
    let mut written = 0u32;
    let _ = WriteFile(
        HANDLE(raw as *mut _),
        Some(buf.as_slice()),
        Some(&mut written),
        None,
    );

    if let Some((_, addr, _)) = rec_info {
        write_seh_module_line(raw, stamp, tid, addr);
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

#[cfg(test)]
mod tests {
    use super::{
        format_seh_crash_line, format_seh_module_line, StackBuf, EXCEPTION_ACCESS_VIOLATION_CODE,
    };

    #[test]
    fn seh_line_formatter_is_heap_free_and_truncates_safely() {
        let mut crash = StackBuf::<512>::new();
        format_seh_crash_line(
            &mut crash,
            (2026, 12, 27, 9, 5, 3, 42),
            1234,
            Some((
                EXCEPTION_ACCESS_VIOLATION_CODE,
                0x7FF8_0010_1234,
                Some((1, 0x0000_0000_0000_0018)),
            )),
        );
        assert_eq!(
            std::str::from_utf8(crash.as_slice()).unwrap(),
            "[2026-12-27 09:05:03.042] [FATAL] [SEH_CRASH] tid=1234 code=0xC0000005 addr=0x00007FF800101234 access=W fault=0x0000000000000018\r\n"
        );

        let mut mod_line = StackBuf::<512>::new();
        let mut mod_path: Vec<u16> = r"C:\Windows\System32\AudioSes.dll".encode_utf16().collect();
        mod_path.push(0);
        mod_path.push(b'X' as u16);
        format_seh_module_line(
            &mut mod_line,
            (2026, 12, 27, 9, 5, 3, 42),
            1234,
            &mod_path,
            0x1234,
        );
        assert_eq!(
            std::str::from_utf8(mod_line.as_slice()).unwrap(),
            "[2026-12-27 09:05:03.042] [FATAL] [SEH_MODULE] tid=1234 module='AudioSes.dll'+0x1234\r\n"
        );

        let mut cjk_overflow = StackBuf::<512>::new();
        let long_cjk: Vec<u16> = "音频插件模块".repeat(40).encode_utf16().collect();
        format_seh_module_line(
            &mut cjk_overflow,
            (2026, 12, 27, 20, 0, 0, 0),
            99,
            &long_cjk,
            0x20,
        );
        let text = std::str::from_utf8(cjk_overflow.as_slice()).unwrap();
        assert!(!text.contains('\0'));
        assert!(text.ends_with("'+0x20\r\n"));
        assert!(cjk_overflow.as_slice().len() <= 512);
    }
}
