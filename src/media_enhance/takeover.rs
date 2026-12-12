//! Automatic client takeover for the three enhanced players.
//!
//! Netease Cloud Music and Bilibili only open their CDP port when they were started with
//! `--remote-debugging-port=…`.  KuGou additionally needs the `libcef.dll` patch.
//! Like the NPS media plugins, Wacisland restarts a running client once with the debug
//! flag instead of asking the user to launch it by hand.  This is intentionally not
//! configurable: enabling a provider always implies automatic takeover.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use windows::core::PWSTR;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};

use crate::media_enhance::providers::ProviderKind;

const KILL_TIMEOUT: Duration = Duration::from_secs(8);
/// Chromium/Electron variables inherited from an IDE/terminal can hijack the client
/// (Bilibili starts in Node mode and exits immediately when `ELECTRON_RUN_AS_NODE=1`).
const CHILD_ENV_DROP: &[&str] = &[
    "ELECTRON_RUN_AS_NODE",
    "ELECTRON_EXTRA_LAUNCH_ARGS",
    "ELECTRON_ENABLE_LOGGING",
    "ELECTRON_NO_ATTACH_CONSOLE",
    "NODE_OPTIONS",
    "NODE_PATH",
    "NODE_EXTRA_CA_CERTS",
];

fn matches_process(file_name: &str, kind: ProviderKind) -> bool {
    let name = file_name
        .trim()
        .trim_end_matches(".exe")
        .trim_end_matches(".EXE")
        .to_ascii_lowercase();
    match kind {
        ProviderKind::Netease => name.contains("cloudmusic") || name.contains("netease"),
        ProviderKind::Kugou => name.contains("kugou") || name.contains("kgmusic") || name.contains("酷狗"),
        ProviderKind::Bilibili => name.contains("bilibili") || name.contains("哔哩哔哩"),
    }
}

/// Enumerate every process image path, cheapest reasonable way (no WMI, no child process).
fn process_paths() -> Vec<(u32, PathBuf)> {
    let mut pids = [0u32; 4096];
    let mut needed = 0u32;
    let count = unsafe {
        if EnumProcesses(
            pids.as_mut_ptr(),
            std::mem::size_of_val(&pids) as u32,
            &mut needed,
        )
        .is_err()
        {
            return Vec::new();
        }
        (needed as usize / std::mem::size_of::<u32>()).min(pids.len())
    };
    let mut paths = Vec::new();
    for &pid in &pids[..count] {
        if pid == 0 {
            continue;
        }
        let Ok(handle) = (unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
        }) else {
            continue;
        };
        let mut buffer = [0u16; 1024];
        let mut length = buffer.len() as u32;
        let ok = unsafe {
            QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut length)
        }
        .is_ok();
        let _ = unsafe { CloseHandle(handle) };
        if ok && length > 0 {
            let path = PathBuf::from(String::from_utf16_lossy(&buffer[..length as usize]));
            paths.push((pid, path));
        }
    }
    paths
}

/// Path of a running client exe, if any.
pub fn running_exe(kind: ProviderKind) -> Option<PathBuf> {
    process_paths().into_iter().find_map(|(_, path)| {
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
        matches_process(name, kind).then_some(path)
    })
}

pub fn is_running(kind: ProviderKind) -> bool {
    running_exe(kind).is_some()
}

fn filetime_now() -> u64 {
    let ft = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

fn process_creation(pid: u32) -> Option<u64> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    use windows::Win32::Foundation::FILETIME;
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let ok = unsafe {
        windows::Win32::System::Threading::GetProcessTimes(
            handle,
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    }
    .is_ok();
    let _ = unsafe { CloseHandle(handle) };
    if !ok {
        return None;
    }
    Some(((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64)
}

#[derive(Debug, Clone, Copy)]
pub struct RunningInstance {
    /// Process creation time (100ns FILETIME); changes whenever the user reopens the client.
    pub id: u64,
    pub age: Duration,
}

/// One process enumeration for all three clients (used by the takeover check every second
/// so we do not walk the process list three times per tick).
pub fn running_instances() -> [Option<RunningInstance>; 3] {
    let now = filetime_now();
    let mut oldest: [Option<u64>; 3] = [None; 3];
    for (pid, path) in process_paths() {
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
        for kind in ProviderKind::ALL {
            if !matches_process(name, kind) {
                continue;
            }
            let Some(created) = process_creation(pid) else {
                continue;
            };
            let slot = &mut oldest[kind.index()];
            *slot = Some(slot.map_or(created, |current| current.min(created)));
        }
    }
    std::array::from_fn(|index| {
        oldest[index].map(|created| RunningInstance {
            id: created,
            age: if now > created {
                Duration::from_secs((now - created) / 10_000_000)
            } else {
                Duration::ZERO
            },
        })
    })
}

fn process_ids(kind: ProviderKind) -> Vec<u32> {
    process_paths()
        .into_iter()
        .filter(|(_, path)| {
            let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
            matches_process(name, kind)
        })
        .map(|(pid, _)| pid)
        .collect()
}

/// Terminate every instance and wait until they are gone (bounded).
///
/// Electron clients spawn several same-image child processes (renderer/GPU/utility) and
/// may briefly respawn; plain `TerminateProcess` on the top-level list is not always
/// enough. Fall back to `taskkill /F /T` (tree kill, same effect as `Process.Kill(true)`
/// in the NPS plugin) before giving up.
pub fn kill_all(kind: ProviderKind) -> Result<usize, String> {
    let pids = process_ids(kind);
    if pids.is_empty() {
        return Ok(0);
    }
    for pid in &pids {
        if let Ok(handle) = unsafe { OpenProcess(PROCESS_TERMINATE, false, *pid) } {
            let _ = unsafe { TerminateProcess(handle, 1) };
            let _ = unsafe { CloseHandle(handle) };
        }
    }
    let deadline = Instant::now() + KILL_TIMEOUT;
    while Instant::now() < deadline {
        if process_ids(kind).is_empty() {
            return Ok(pids.len());
        }
        std::thread::sleep(Duration::from_millis(150));
    }

    // Tree-kill the survivors (children can outlive the main browser process).
    for pid in process_ids(kind) {
        let _ = Command::new("taskkill.exe")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let fallback_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < fallback_deadline {
        if process_ids(kind).is_empty() {
            return Ok(pids.len());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    let remaining = process_ids(kind);
    if remaining.is_empty() {
        return Ok(pids.len());
    }
    let names: Vec<String> = process_paths()
        .into_iter()
        .filter(|(_, path)| {
            let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
            matches_process(name, kind)
        })
        .filter_map(|(_, path)| path.file_name().map(|name| name.to_string_lossy().to_string()))
        .take(3)
        .collect();
    Err(format!(
        "无法结束{}进程（{} 个仍在运行：{}；可能以管理员身份启动或正在退出），请手动退出客户端后重试",
        kind.label_zh(),
        remaining.len(),
        if names.is_empty() { "未知进程".to_string() } else { names.join(", ") }
    ))
}

fn debug_args(kind: ProviderKind) -> Vec<String> {
    match kind {
        ProviderKind::Netease => vec![
            format!("--remote-debugging-port={}", kind.port()),
            // The timeline anchor comes from DOM/Redux; occluded windows lower the render
            // rate and freeze the progress, so keep them rendering.
            "--disable-backgrounding-occluded-windows".to_string(),
            "--disable-renderer-backgrounding".to_string(),
            "--disable-background-timer-throttling".to_string(),
        ],
        ProviderKind::Bilibili => vec![format!("--remote-debugging-port={}", kind.port())],
        ProviderKind::Kugou => Vec::new(),
    }
}

fn launch_with_debug(kind: ProviderKind, exe: &Path) -> Result<(), String> {
    if kind == ProviderKind::Kugou {
        return Err("酷狗没有调试端口命令行开关，需先修补 libcef.dll".to_string());
    }
    let dir = exe
        .parent()
        .ok_or_else(|| "无法确定客户端所在目录".to_string())?;
    let mut command = Command::new(exe);
    command.args(debug_args(kind)).current_dir(dir);
    for key in CHILD_ENV_DROP {
        command.env_remove(key);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("无法启动{}：{}", kind.label_zh(), err))?;
    Ok(())
}

/// Restart a running client with the CDP port. Returns the exe path that was relaunched.
/// Won't launch a client the user did not start.
pub fn takeover(kind: ProviderKind) -> Result<PathBuf, String> {
    let exe = running_exe(kind)
        .ok_or_else(|| format!("{}未在运行，无法接管", kind.label_zh()))?;
    kill_all(kind)?;
    launch_with_debug(kind, &exe)?;
    Ok(exe)
}

/// Restart an already-patched client (no UAC needed) so it picks up the open port.
pub fn restart(kind: ProviderKind) -> Result<PathBuf, String> {
    let exe = running_exe(kind)
        .ok_or_else(|| format!("{}未在运行，无法重启", kind.label_zh()))?;
    kill_all(kind)?;
    if kind == ProviderKind::Kugou {
        Command::new(&exe)
            .current_dir(exe.parent().unwrap_or(Path::new(".")))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("无法启动酷狗音乐：{err}"))?;
    } else {
        launch_with_debug(kind, &exe)?;
    }
    Ok(exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_name_matching_is_case_insensitive_and_tolerates_cn_names() {
        assert!(matches_process("cloudmusic.exe", ProviderKind::Netease));
        assert!(matches_process("CloudMusic.EXE", ProviderKind::Netease));
        assert!(matches_process("KuGou.exe", ProviderKind::Kugou));
        assert!(matches_process("KGMusic.exe", ProviderKind::Kugou));
        assert!(matches_process("哔哩哔哩.exe", ProviderKind::Bilibili));
        assert!(matches_process("bilibili.exe", ProviderKind::Bilibili));
        assert!(!matches_process("chrome.exe", ProviderKind::Bilibili));
    }

    #[test]
    fn debug_arguments_differ_per_client() {
        assert!(debug_args(ProviderKind::Netease)
            .iter()
            .any(|arg| arg.contains("9222")));
        assert!(debug_args(ProviderKind::Bilibili)
            .iter()
            .any(|arg| arg.contains("9333")));
        assert!(debug_args(ProviderKind::Kugou).is_empty());
    }
}
