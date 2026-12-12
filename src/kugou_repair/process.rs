//! KuGou process control: find running instances, terminate them, start the client.
//!
//! This replaces the C# `Process.GetProcesses` based `KugouRuntime` (plugin layer) with
//! direct Win32 calls, because the module is only allowed to depend on `windows`:
//! `EnumProcesses` + `QueryFullProcessImageNameW` for discovery, `TerminateProcess` for
//! stopping, and `std::process::Command` (with `CREATE_NO_WINDOW`) for starting.

use std::collections::BTreeSet;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use windows::core::PWSTR;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, TerminateProcess, CREATE_NO_WINDOW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};

use super::Install;

/// Known executable names (lowercase).  `KuGou.exe` is what the C# locator keys on;
/// `KGMusic.exe` and the Chinese name are accepted because some builds ship those.
const KNOWN_EXE_NAMES: [&str; 3] = ["kugou.exe", "kgmusic.exe", "酷狗音乐.exe"];

/// Upper bound for a full process image path (the Win32 maximum is 32767 UTF-16 units).
const MAX_PROCESS_PATH_CHARS: usize = 32768;

/// How long [`stop_all`] waits between "terminate" and "re-check" rounds.
const STOP_POLL_INTERVAL: Duration = Duration::from_millis(150);

/// How many times the PID buffer grows when the process list outgrows it.
const MAX_ENUMERATION_ROUNDS: usize = 4;

/// Running processes that look like KuGou, as `(pid, image path)`.
///
/// Image paths are what locating and start/stop key on; name matching is a plain
/// case-insensitive substring search for "kugou" / "酷狗", which is what the C#
/// `ProcessName.IndexOf("kugou")` did.
pub(crate) fn kugou_processes() -> Vec<(u32, PathBuf)> {
    let mut result = Vec::new();
    for pid in enumerate_pids() {
        if pid == 0 {
            continue;
        }
        let Some(path) = process_image_path(pid) else {
            continue;
        };
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let name = name.to_lowercase();
        if name.contains("kugou") || name.contains("酷狗") {
            result.push((pid, path));
        }
    }
    result
}

/// PIDs of the KuGou client instances, i.e. `KuGou.exe` / `KGMusic.exe` / `酷狗音乐.exe`.
pub(crate) fn running_pids(install: &Install) -> Vec<u32> {
    let mut pids = BTreeSet::new();
    for (pid, path) in kugou_processes() {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_lowercase)
            .unwrap_or_default();
        if KNOWN_EXE_NAMES.contains(&name.as_str()) || same_path(&path, &install.exe_path) {
            pids.insert(pid);
        }
    }
    pids.into_iter().collect()
}

/// Terminate every instance, polling until they are gone.  Returns how many processes
/// were actually terminated (unique PIDs), or a Chinese error on timeout.
pub(crate) fn stop_all(install: &Install, timeout: Duration) -> Result<usize, String> {
    let deadline = Instant::now() + timeout;
    let mut terminated: BTreeSet<u32> = BTreeSet::new();

    loop {
        let pids = running_pids(install);
        if pids.is_empty() {
            return Ok(terminated.len());
        }

        for &pid in &pids {
            if terminate(pid) {
                terminated.insert(pid);
            }
        }

        // Re-check immediately: if the terminate took effect we should not sleep.
        if running_pids(install).is_empty() {
            return Ok(terminated.len());
        }

        if Instant::now() >= deadline {
            let remaining = running_pids(install);
            return Err(format!(
                "停止酷狗超时（{} 秒）：仍有进程未退出（PID {}），可能以管理员身份运行，或杀掉后又自我重启了。请手动退出酷狗后重试",
                timeout.as_secs(),
                format_pids(&remaining)
            ));
        }

        std::thread::sleep(STOP_POLL_INTERVAL);
    }
}

/// Launch the client from its installation directory in the current user context.
/// Nothing is waited for: KuGou takes its time to boot.
pub(crate) fn start(install: &Install) -> Result<(), String> {
    if !install.exe_path.is_file() {
        return Err(format!(
            "找不到 KuGou.exe：{}（酷狗可能已卸载或正在升级）",
            install.exe_path.display()
        ));
    }

    let mut command = Command::new(&install.exe_path);
    command.current_dir(&install.dir);
    command.creation_flags(CREATE_NO_WINDOW.0);

    command.spawn().map(|_| ()).map_err(|error| {
        format!(
            "启动酷狗失败：{error}（可执行文件：{}）",
            install.exe_path.display()
        )
    })
}

/// Human readable PID list for error messages.
fn format_pids(pids: &[u32]) -> String {
    pids.iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Expand the PID list until it fits; `EnumProcesses` reports truncation only through
/// `needed == capacity`.
fn enumerate_pids() -> Vec<u32> {
    let mut capacity = 1024usize;

    for _ in 0..MAX_ENUMERATION_ROUNDS {
        let mut pids = vec![0u32; capacity];
        let mut needed = 0u32;
        let bytes = (capacity * std::mem::size_of::<u32>()) as u32;

        let result = unsafe { EnumProcesses(pids.as_mut_ptr(), bytes, &mut needed) };
        let count = (needed as usize / std::mem::size_of::<u32>()).min(capacity);

        if result.is_ok() && count < capacity {
            pids.truncate(count);
            return pids;
        }
        if result.is_err() && count < capacity {
            // A real failure (not "buffer too small"): nothing sensible to report.
            return Vec::new();
        }

        capacity *= 2;
    }

    Vec::new()
}

/// Full image path of one process, or `None` when it cannot be opened/queries fail
/// (protected or elevated processes are best-effort skipped, like the C# version).
fn process_image_path(pid: u32) -> Option<PathBuf> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = vec![0u16; MAX_PROCESS_PATH_CHARS];
        let mut length = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(handle);

        result.ok()?;
        if length == 0 || length as usize > buffer.len() {
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(
            &buffer[..length as usize],
        )))
    }
}

/// `TerminateProcess` one PID.  Failure is not fatal: the caller re-checks and the
/// deadline reports the truth.
fn terminate(pid: u32) -> bool {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, pid) else {
            return false;
        };
        let terminated = TerminateProcess(handle, 1).is_ok();
        let _ = CloseHandle(handle);
        terminated
    }
}

/// Case-insensitive path comparison (Windows semantics); both sides are normalised to
/// lowercase strings because the paths here are always valid UTF-16 from Win32.
pub(crate) fn same_path(left: &std::path::Path, right: &std::path::Path) -> bool {
    let left = left.as_os_str().to_string_lossy().to_lowercase();
    let right = right.as_os_str().to_string_lossy().to_lowercase();
    left == right
}
