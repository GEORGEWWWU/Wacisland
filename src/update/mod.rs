mod dialog;
mod http;
mod install;
#[cfg(test)]
mod tests;

use std::cmp::Ordering as CmpOrdering;
use std::fmt;
use std::fs;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use serde::Deserialize;
use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};

use crate::config::UpdateChannel;
use crate::logger;

pub use dialog::{check, close, translate_dialog_message};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const ASSET_NAME: &str = "Wacisland-Windows-amd64.exe";
const REPO: &str = "GEORGEWWWU/Wacisland";
const MAX_ASSET_BYTES: usize = 32 * 1024 * 1024;

type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
enum Error {
    Cancelled,
    Message(&'static str),
    Http(u32),
    Io(io::Error),
    Windows(windows::core::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("更新已取消。"),
            Self::Message(text) => f.write_str(text),
            Self::Http(403 | 429) => f.write_str("GitHub 暂时限制了请求，请稍后重试。"),
            Self::Http(status) => write!(f, "GitHub 请求失败（HTTP {status}）。"),
            Self::Io(err) => write!(f, "无法写入更新文件，请检查程序目录权限。\n{err}"),
            Self::Windows(err) => write!(f, "Windows 无法完成更新（{}）。", err.code()),
        }
    }
}

impl From<io::Error> for Error {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<windows::core::Error> for Error {
    fn from(value: windows::core::Error) -> Self {
        Self::Windows(value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Version {
    core: [u32; 3],
    prerelease: Option<String>,
}

impl Version {
    fn stable(core: [u32; 3]) -> Self {
        Self {
            core,
            prerelease: None,
        }
    }

    fn display_str(&self) -> String {
        let [major, minor, patch] = self.core;
        match &self.prerelease {
            Some(pre) => format!("{major}.{minor}.{patch}-{pre}"),
            None => format!("{major}.{minor}.{patch}"),
        }
    }
}

fn cmp_prerelease(a: &str, b: &str) -> CmpOrdering {
    let mut left = a.split('.');
    let mut right = b.split('.');
    loop {
        match (left.next(), right.next()) {
            (None, None) => return CmpOrdering::Equal,
            (None, Some(_)) => return CmpOrdering::Less,
            (Some(_), None) => return CmpOrdering::Greater,
            (Some(l), Some(r)) => {
                let ord = match (l.parse::<u64>(), r.parse::<u64>()) {
                    (Ok(ln), Ok(rn)) => ln.cmp(&rn),
                    (Ok(_), Err(_)) => CmpOrdering::Less,
                    (Err(_), Ok(_)) => CmpOrdering::Greater,
                    (Err(_), Err(_)) => l.cmp(r),
                };
                if ord != CmpOrdering::Equal {
                    return ord;
                }
            }
        }
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        self.core
            .cmp(&other.core)
            .then_with(|| match (&self.prerelease, &other.prerelease) {
                (None, None) => CmpOrdering::Equal,
                (None, Some(_)) => CmpOrdering::Greater,
                (Some(_), None) => CmpOrdering::Less,
                (Some(a), Some(b)) => cmp_prerelease(a, b),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone)]
struct Release {
    tag: String,
    version: Version,
    published: String,
    size: u32,
    sha256: [u8; 32],
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    published_at: Option<String>,
    draft: bool,
    prerelease: bool,
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    size: u32,
    state: String,
    digest: Option<String>,
}

#[derive(Default)]
struct Transfer {
    cancel: AtomicBool,
    downloaded: AtomicU32,
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    Ok(())
}

fn parse_version(tag: &str) -> Option<[u32; 3]> {
    let value = tag.strip_prefix('v').unwrap_or(tag);
    let mut parts = value.split('.');
    let mut version = [0; 3];
    for part in &mut version {
        let raw = parts.next()?;
        if raw.is_empty()
            || !raw.bytes().all(|c| c.is_ascii_digit())
            || (raw.starts_with('0') && raw.len() > 1)
        {
            return None;
        }
        *part = raw.parse().ok()?;
    }
    parts.next().is_none().then_some(version)
}

// 解析版本号（兼容 SemVer 预发布后缀，如 1.0.4-beta.1）
fn parse_app_version(tag: &str) -> Option<Version> {
    let value = tag.strip_prefix('v').unwrap_or(tag);
    match value.split_once('-') {
        Some((core, pre))
            if !pre.is_empty()
                && pre.split('.').all(|seg| {
                    !seg.is_empty() && seg.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                }) =>
        {
            Some(Version {
                core: parse_version(core)?,
                prerelease: Some(pre.to_owned()),
            })
        }
        Some(_) => None,
        None => Some(Version::stable(parse_version(value)?)),
    }
}

fn digest(raw: &str) -> Option<[u8; 32]> {
    let hex = raw.strip_prefix("sha256:")?;
    if hex.len() != 64 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

fn build_release(raw: GitHubRelease, version: Version) -> Result<Release> {
    let published = raw
        .published_at
        .as_deref()
        .and_then(published_local)
        .ok_or(Error::Message("发布时间格式无效。"))?;
    let asset = raw
        .assets
        .iter()
        .find(|asset| asset.name == ASSET_NAME && asset.state == "uploaded")
        .filter(|asset| (1..=MAX_ASSET_BYTES as u32).contains(&asset.size))
        .ok_or(Error::Message("此版本的 Windows x64 安装文件尚不可用。"))?;
    let sha256 = asset
        .digest
        .as_deref()
        .and_then(digest)
        .ok_or(Error::Message("此版本缺少有效的 SHA-256 校验信息。"))?;
    Ok(Release {
        tag: raw.tag_name,
        version,
        published,
        size: asset.size,
        sha256,
    })
}

fn compare_release(body: &[u8], current: &Version) -> Result<Option<Release>> {
    let raw: GitHubRelease = serde_json::from_slice(body)
        .map_err(|_| Error::Message("GitHub 返回了无效的发布信息。"))?;
    if raw.draft || raw.prerelease {
        return Ok(None);
    }
    let version = Version::stable(
        parse_version(&raw.tag_name).ok_or(Error::Message("发布版本号格式无效。"))?,
    );
    if &version <= current {
        return Ok(None);
    }
    Ok(Some(build_release(raw, version)?))
}

fn compare_releases(
    body: &[u8],
    current: &Version,
    channel: UpdateChannel,
) -> Result<Option<Release>> {
    let list: Vec<GitHubRelease> = serde_json::from_slice(body)
        .map_err(|_| Error::Message("GitHub 返回了无效的发布信息。"))?;
    let include_beta = channel == UpdateChannel::Beta;
    let mut best: Option<(Version, GitHubRelease)> = None;
    for raw in list {
        if raw.draft || (!include_beta && raw.prerelease) {
            continue;
        }
        let Some(version) = parse_app_version(&raw.tag_name) else {
            continue;
        };
        if !include_beta && version.prerelease.is_some() {
            continue;
        }
        if &version <= current {
            continue;
        }
        if best.as_ref().is_none_or(|(top, _)| version > *top) {
            best = Some((version, raw));
        }
    }
    match best {
        Some((version, raw)) => Ok(Some(build_release(raw, version)?)),
        None => Ok(None),
    }
}

fn published_local(iso: &str) -> Option<String> {
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::System::Time::SystemTimeToTzSpecificLocalTime;

    let bytes = iso.as_bytes();
    if bytes.len() != 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[19] != b'Z'
    {
        return None;
    }
    let number = |start, end| std::str::from_utf8(&bytes[start..end]).ok()?.parse().ok();
    let utc = SYSTEMTIME {
        wYear: number(0, 4)?,
        wMonth: number(5, 7)?,
        wDay: number(8, 10)?,
        wHour: number(11, 13)?,
        wMinute: number(14, 16)?,
        wSecond: number(17, 19)?,
        ..Default::default()
    };
    let mut local = SYSTEMTIME::default();
    unsafe {
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some(format!(
        "发布于 {:04}-{:02}-{:02} {:02}:{:02}",
        local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute
    ))
}

fn latest(cancel: &AtomicBool, channel: UpdateChannel) -> Result<Option<Release>> {
    let headers: Vec<u16> = "Accept: application/vnd.github+json\r\n"
        .encode_utf16()
        .collect();
    let path = match channel {
        UpdateChannel::Stable => format!("/repos/{REPO}/releases/latest"),
        UpdateChannel::Beta => format!("/repos/{REPO}/releases?per_page=15"),
    };
    let (status, body) = http::Request {
        host: "api.github.com",
        path: &path,
        headers: &headers,
        limit: 1024 * 1024,
        timeout: Duration::from_secs(30),
        #[cfg(test)]
        test_port: None,
    }
    .get(cancel, |_| {})?;
    let current = parse_app_version(VERSION).expect("valid application version");
    match status {
        200 => match channel {
            UpdateChannel::Stable => compare_release(&body, &current),
            UpdateChannel::Beta => compare_releases(&body, &current, channel),
        },
        404 => Ok(None),
        status => Err(Error::Http(status)),
    }
}

fn download(release: &Release, transfer: &Transfer) -> Result<install::Prepared> {
    let (status, data) = http::Request {
        host: "github.com",
        path: &format!("/{REPO}/releases/download/{}/{ASSET_NAME}", release.tag),
        headers: &[],
        limit: release.size as usize,
        timeout: Duration::from_secs(600),
        #[cfg(test)]
        test_port: None,
    }
    .get(&transfer.cancel, |done| {
        transfer.downloaded.store(done, Ordering::Relaxed)
    })?;
    if status != 200 {
        return Err(Error::Http(status));
    }
    check_cancel(&transfer.cancel)?;
    verify_asset(release, &data)?;
    install::prepare(&data, &release.version.display_str(), &transfer.cancel)
}

fn verify_asset(release: &Release, data: &[u8]) -> Result<()> {
    if data.len() != release.size as usize {
        return Err(Error::Message("下载不完整，请重试。"));
    }
    let mut hash = [0u8; 32];
    unsafe {
        BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut hash).ok()?;
    }
    if hash != release.sha256 {
        return Err(Error::Message("更新文件的 SHA-256 校验失败，请重试。"));
    }
    let pe = data
        .get(0x3c..0x40)
        .and_then(|offset| u32::from_le_bytes(offset.try_into().ok()?).try_into().ok())
        .and_then(|offset: usize| data.get(offset..offset.checked_add(26)?));
    let x64_executable = pe.is_some_and(|header| {
        let flags = u16::from_le_bytes([header[22], header[23]]);
        header.starts_with(b"PE\0\0\x64\x86")
            && flags & 0x2002 == 0x0002
            && header[24..26] == [0x0b, 0x02]
    });
    if !data.starts_with(b"MZ") || !x64_executable {
        return Err(Error::Message(
            "更新文件不是有效的 Windows x64 可执行程序。",
        ));
    }
    Ok(())
}

fn ignored_version() -> Option<Version> {
    let path = std::env::current_exe()
        .ok()?
        .with_file_name("wacisland.update-ignore");
    parse_app_version(fs::read_to_string(path).ok()?.trim())
}

fn ignore(release: &Release) -> Result<()> {
    let path = std::env::current_exe()?.with_file_name("wacisland.update-ignore");
    let staged = path.with_extension(format!("update-ignore-{}.tmp", std::process::id()));
    fs::write(&staged, &release.tag)?;
    if let Err(error) = fs::rename(&staged, &path) {
        let _ = fs::remove_file(&staged);
        return Err(error.into());
    }
    Ok(())
}

pub struct Startup {
    ready: Option<String>,
    rollback: Option<String>,
    failure: Option<String>,
}

impl Startup {
    pub fn from_args() -> Option<Self> {
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        let arg = |index: usize| args.get(index).and_then(|arg| arg.to_str());
        if arg(0) == Some("--apply-update") {
            let result = arg(1)
                .and_then(|pid| pid.parse().ok())
                .zip(arg(2))
                .map(|(pid, version)| install::apply(pid, version));
            if !matches!(result, Some(Ok(()))) {
                std::process::exit(1);
            }
            return None;
        }
        let token = arg(1).map(str::to_owned);
        let (ready, rollback) = match arg(0) {
            Some("--update-ready") if arg(2) == Some(VERSION) => (token, None),
            Some("--update-ready") => return None,
            Some("--update-rollback") => (None, token),
            _ if install::busy() => return None,
            _ => (None, None),
        };
        let failure = rollback.as_ref().and_then(|_| arg(2)).map(str::to_owned);
        Some(Self {
            ready,
            rollback,
            failure,
        })
    }

    pub fn started(&self, theme: crate::config::ThemeMode) {
        if let Some(token) = &self.ready {
            install::acknowledge_start(token);
        }
        if let Some(token) = self.ready.as_deref().or(self.rollback.as_deref()) {
            install::cleanup_later(token);
        }
        if let Some(failure) = self.failure.clone() {
            logger::warn("UPDATE", &failure);
            let _ = std::thread::Builder::new()
                .name("update-rollback-notice".into())
                .spawn(move || dialog::show_failure(&failure, theme));
        }
    }

    pub fn recovered(&self) -> bool {
        self.rollback.is_some()
    }

    pub fn validating(&self) -> bool {
        self.ready.is_some()
    }
}
