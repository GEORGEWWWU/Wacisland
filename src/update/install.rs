use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use windows::core::{w, HSTRING, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};
use windows::Win32::System::Com::CoCreateGuid;
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, OpenMutexW, OpenProcess, QueryFullProcessImageNameW,
    SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_SETFOREGROUND};

use super::{check_cancel, Error, Result};

const GUARD: windows::core::PCWSTR = w!("Local\\Wacisland_Updating_v1");
const STAGE_PREFIX: &str = ".wacisland-update-";
const APPLIER: &str = "apply.exe";
const DOWNLOAD: &str = "download.exe";
const BACKUP: &str = "previous.exe";
const IO_RETRY: Duration = Duration::from_millis(100);

struct Handle(HANDLE);

// Kernel event handles may be used and closed on any thread in this process.
unsafe impl Send for Handle {}

impl Handle {
    fn event(token: &str, name: &str) -> Result<Self> {
        let name = event_name(token, name);
        unsafe {
            let handle = Self(CreateEventW(None, true, false, &name)?);
            if GetLastError() == ERROR_ALREADY_EXISTS {
                return Err(Error::Message("无法创建更新会话。"));
            }
            Ok(handle)
        }
    }

    fn open_event(token: &str, name: &str) -> Result<Self> {
        let name = event_name(token, name);
        unsafe {
            Ok(Self(OpenEventW(
                SYNCHRONIZATION_SYNCHRONIZE | EVENT_MODIFY_STATE,
                false,
                &name,
            )?))
        }
    }

    fn signal(&self) -> Result<()> {
        unsafe {
            SetEvent(self.0)?;
        }
        Ok(())
    }

    fn wait(&self, millis: u32) -> bool {
        unsafe { WaitForSingleObject(self.0, millis) == WAIT_OBJECT_0 }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn event_name(token: &str, name: &str) -> HSTRING {
    HSTRING::from(format!("Local\\Wacisland_Update_{token}_{name}"))
}

fn valid_token(token: &str) -> bool {
    token.len() == 32 && token.bytes().all(|c| c.is_ascii_hexdigit())
}

pub(super) struct Prepared {
    directory: PathBuf,
    helper: Option<Child>,
    commit: Handle,
    committed: bool,
}

impl Prepared {
    pub fn commit(mut self) -> Result<()> {
        self.commit.signal()?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        if !self.committed {
            if let Some(helper) = &mut self.helper {
                let _ = helper.kill();
                let _ = helper.wait();
            }
            let _ = fs::remove_file(self.directory.join(DOWNLOAD));
            let _ = fs::remove_file(self.directory.join(BACKUP));
            let _ = fs::remove_file(self.directory.join(APPLIER));
            let _ = fs::remove_dir(&self.directory);
        }
    }
}

pub(super) fn prepare(data: &[u8], version: &str, cancel: &AtomicBool) -> Result<Prepared> {
    check_cancel(cancel)?;
    let installed = std::env::current_exe()?;
    let token = format!("{:032x}", unsafe { CoCreateGuid()? }.to_u128());
    let armed = Handle::event(&token, "armed")?;
    let commit = Handle::event(&token, "commit")?;
    let directory = installed.with_file_name(format!("{STAGE_PREFIX}{token}"));
    fs::create_dir(&directory)?;
    let mut prepared = Prepared {
        directory,
        helper: None,
        commit,
        committed: false,
    };
    let mut staged = File::create(prepared.directory.join(DOWNLOAD))?;
    for block in data.chunks(128 * 1024) {
        check_cancel(cancel)?;
        staged.write_all(block)?;
    }
    staged.sync_all()?;
    drop(staged);
    fs::copy(&installed, prepared.directory.join(BACKUP))?;
    File::options()
        .write(true)
        .open(prepared.directory.join(BACKUP))?
        .sync_all()?;
    let helper = prepared.directory.join(APPLIER);
    fs::copy(&installed, &helper)?;
    check_cancel(cancel)?;
    prepared.helper = Some(
        Command::new(helper)
            .arg("--apply-update")
            .arg(std::process::id().to_string())
            .arg(version)
            .spawn()?,
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        check_cancel(cancel)?;
        if armed.wait(50) {
            return Ok(prepared);
        }
        if prepared.helper.as_mut().unwrap().try_wait()?.is_some() || Instant::now() >= deadline {
            return Err(Error::Message("无法启动更新程序，当前版本可继续使用。"));
        }
    }
}

pub(super) fn busy() -> bool {
    unsafe {
        OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, GUARD)
            .map(Handle)
            .is_ok()
    }
}

pub(super) fn acknowledge_start(token: &str) {
    if valid_token(token) {
        if let Ok(event) = Handle::open_event(token, "ready") {
            let _ = event.signal();
        }
    }
}

pub(super) fn cleanup_later(token: &str) {
    if !valid_token(token) {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        let stage = exe.with_file_name(format!("{STAGE_PREFIX}{token}"));
        let _ = std::thread::Builder::new()
            .name("update-cleanup".into())
            .spawn(move || {
                for _ in 0..100 {
                    if stage.join(BACKUP).exists() {
                        std::thread::sleep(IO_RETRY);
                        continue;
                    }
                    let _ = fs::remove_file(stage.join(DOWNLOAD));
                    let _ = fs::remove_file(stage.join(APPLIER));
                    if !stage.join(APPLIER).exists() {
                        let _ = fs::remove_dir(&stage);
                        break;
                    }
                    std::thread::sleep(IO_RETRY);
                }
            });
    }
}

fn process_image(process: &Handle) -> Result<PathBuf> {
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            process.0,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut len,
        )?;
    }
    Ok(OsString::from_wide(&path[..len as usize]).into())
}

pub(super) fn apply(parent_pid: u32, version: &str) -> Result<()> {
    let exe = std::env::current_exe()?;
    let stage = exe.parent().ok_or(Error::Message("更新工作目录无效。"))?;
    let token = stage
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(STAGE_PREFIX))
        .filter(|token| valid_token(token))
        .filter(|_| exe.file_name().is_some_and(|name| name == APPLIER))
        .ok_or(Error::Message("更新会话无效。"))?;
    let parent = Handle(unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            parent_pid,
        )?
    });
    let installed = process_image(&parent)?;
    if stage.parent().map(fs::canonicalize).transpose()?
        != installed.parent().map(fs::canonicalize).transpose()?
    {
        return Err(Error::Message("更新目标路径无效。"));
    }

    let armed = Handle::open_event(token, "armed")?;
    let commit = Handle::open_event(token, "commit")?;
    let ready = Handle::event(token, "ready")?;
    let guard = Handle(unsafe { CreateMutexW(None, false, GUARD)? });
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return Err(Error::Message("另一项更新正在安装。"));
    }
    armed.signal()?;
    if !commit.wait(20_000) {
        return Err(Error::Cancelled);
    }
    if !parent.wait(30_000) {
        let _ = fs::remove_file(stage.join(DOWNLOAD));
        let _ = fs::remove_file(stage.join(BACKUP));
        drop(guard);
        show_failure("Wacisland 未能及时退出，更新已取消。");
        return Ok(());
    }

    let backup = stage.join(BACKUP);
    let download = stage.join(DOWNLOAD);
    let result = match replace(&download, &installed) {
        Ok(()) => match start_and_confirm(&installed, token, version, &ready) {
            Ok(()) => {
                let _ = fs::remove_file(&backup);
                return Ok(());
            }
            Err(error) => {
                if let Err(restore) = replace(&backup, &installed) {
                    drop(guard);
                    show_failure(&format!(
                        "新版启动失败，Windows 暂时无法恢复旧版。\n{restore}\n旧版备份位于 {}",
                        backup.display(),
                    ));
                    return Ok(());
                }
                error
            }
        },
        Err(error) => {
            let _ = fs::remove_file(&backup);
            error.into()
        }
    };
    let old = Command::new(&installed)
        .arg("--update-rollback")
        .arg(token)
        .arg(format!("更新失败，已恢复原版本。\n{result}"))
        .spawn();
    drop(guard);
    if let Err(restart) = old {
        show_failure(&format!(
            "更新失败，旧版已保留。请手动打开 Wacisland。\n{result}\n{restart}"
        ));
    }
    Ok(())
}

fn replace(from: &Path, to: &Path) -> io::Result<()> {
    let from = HSTRING::from(from.as_os_str());
    let to = HSTRING::from(to.as_os_str());
    for attempt in 0..30 {
        let result = unsafe {
            MoveFileExW(
                &from,
                &to,
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        match result {
            Ok(()) => return Ok(()),
            Err(error)
                if matches!(error.code().0 as u32, 0x80070005 | 0x80070020 | 0x80070021)
                    && attempt < 29 =>
            {
                std::thread::sleep(IO_RETRY);
            }
            Err(error) => {
                return Err(io::Error::from_raw_os_error(
                    (error.code().0 & 0xffff) as i32,
                ))
            }
        }
    }
    unreachable!()
}

fn start_and_confirm(installed: &Path, token: &str, version: &str, ready: &Handle) -> Result<()> {
    let mut candidate = Command::new(installed)
        .arg("--update-ready")
        .arg(token)
        .arg(version)
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut ready_since = None::<Instant>;
    let result = loop {
        match candidate.try_wait() {
            Ok(Some(_)) => break Err(Error::Message("新版未能正常启动。")),
            Err(error) => break Err(error.into()),
            Ok(None) => {}
        }
        if ready.wait(100) {
            let since = ready_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= Duration::from_millis(750) {
                return Ok(());
            }
            std::thread::sleep(IO_RETRY);
        }
        if Instant::now() >= deadline {
            break Err(Error::Message("新版启动超时。"));
        }
    };
    let _ = candidate.kill();
    let _ = candidate.wait();
    result
}

pub(super) fn show_failure(text: &str) {
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            w!("Wacisland 更新"),
            MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}
