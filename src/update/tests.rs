use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;

use super::*;

fn metadata(tag: &str, draft: bool, prerelease: bool) -> serde_json::Value {
    json!({
        "tag_name": tag,
        "published_at": "2026-12-02T10:40:01Z",
        "draft": draft,
        "prerelease": prerelease,
        "body": "Ignored release notes",
        "assets": [{
            "name": ASSET_NAME,
            "state": "uploaded",
            "size": 1024,
            "digest": format!("sha256:{}", "ab".repeat(32)),
            "browser_download_url": "https://unused.invalid/other.exe"
        }]
    })
}

#[test]
fn considers_only_newer_stable_releases_with_a_verified_x64_asset() {
    let current = Version::stable([0, 2, 0]);
    let read =
        |data: serde_json::Value| compare_release(&serde_json::to_vec(&data).unwrap(), &current);
    for (tag, draft, prerelease) in [
        ("v0.1.0", false, false),
        ("v0.2.0", false, false),
        ("v0.3.0", true, false),
        ("v0.3.0-beta.1", false, true),
    ] {
        assert!(read(metadata(tag, draft, prerelease)).unwrap().is_none());
    }
    let release = read(metadata("v0.10.0", false, false)).unwrap().unwrap();
    assert_eq!(release.version, Version::stable([0, 10, 0]));
    assert_eq!(release.version.display_str(), "0.10.0");
    assert_eq!(release.sha256, [0xab; 32]);
    for date in ["2026-12-02T10:40:01Z", "2026-12-31T23:59:59Z"] {
        assert!(published_local(date).unwrap().starts_with("发布于 "));
    }
    assert!(published_local("2026-13-02T10:40:01Z").is_none());
    assert!(read(metadata("v0.3.0/asset", false, false)).is_err());
    let mut draft_asset = metadata("v0.3.0", false, false);
    draft_asset["assets"][0]["name"] = json!("Wacisland-Windows-arm64.exe");
    assert!(read(draft_asset).is_err());
    let mut unhashed = metadata("v0.3.0", false, false);
    unhashed["assets"][0]["digest"] = json!(null);
    assert!(read(unhashed).is_err());

    // 预发布版本（如 1.0.2-beta.1）不会回退到旧正式版，但可升级至同号正式版
    assert!(parse_app_version(VERSION).is_some());
    assert_eq!(
        parse_app_version("1.0.2-beta.1"),
        Some(Version {
            core: [1, 0, 2],
            prerelease: Some("beta.1".into()),
        })
    );
    assert_eq!(parse_app_version("1.0.2"), Some(Version::stable([1, 0, 2])));
    assert!(parse_app_version("1.0.2-").is_none());
    assert!(parse_app_version("1.0.2-beta..1").is_none());
    assert!(parse_app_version("1.0.2-beta/1").is_none());
    let beta_current = parse_app_version("1.0.2-beta.1").unwrap();
    assert!(compare_release(
        &serde_json::to_vec(&metadata("v1.0.1", false, false)).unwrap(),
        &beta_current
    )
    .unwrap()
    .is_none());
    let stable_upgrade = compare_release(
        &serde_json::to_vec(&metadata("v1.0.2", false, false)).unwrap(),
        &beta_current,
    )
    .unwrap()
    .unwrap();
    assert_eq!(stable_upgrade.version, Version::stable([1, 0, 2]));
}

#[test]
fn beta_channel_picks_highest_semver_and_supports_prerelease_upgrades() {
    let releases = serde_json::to_vec(&json!([
        metadata("v1.0.4-beta.10", true, true),
        metadata("v1.0.4-beta.2", false, true),
        metadata("v1.0.4-beta.1", false, true),
        metadata("v1.0.3", false, false),
    ]))
    .unwrap();

    // 正式版通道忽略 beta 预发布，不会提示升级
    let cur_103 = parse_app_version("1.0.3").unwrap();
    assert!(compare_releases(&releases, &cur_103, UpdateChannel::Stable)
        .unwrap()
        .is_none());

    // Beta 通道从 1.0.3 或 1.0.4-beta.1 升级时均选中最高的非草稿 1.0.4-beta.2
    let pick_from_103 = compare_releases(&releases, &cur_103, UpdateChannel::Beta)
        .unwrap()
        .unwrap();
    assert_eq!(pick_from_103.tag, "v1.0.4-beta.2");
    assert_eq!(pick_from_103.version.display_str(), "1.0.4-beta.2");

    let cur_beta1 = parse_app_version("1.0.4-beta.1").unwrap();
    let pick_from_b1 = compare_releases(&releases, &cur_beta1, UpdateChannel::Beta)
        .unwrap()
        .unwrap();
    assert_eq!(pick_from_b1.tag, "v1.0.4-beta.2");

    // 已经是 1.0.4-beta.2 时不再提示重复升级
    let cur_beta2 = parse_app_version("1.0.4-beta.2").unwrap();
    assert!(compare_releases(&releases, &cur_beta2, UpdateChannel::Beta)
        .unwrap()
        .is_none());

    // 同号正式版与更大编号预发布版的 SemVer 排序验证
    assert!(parse_app_version("1.0.4-beta.2").unwrap() < parse_app_version("1.0.4-beta.10").unwrap());
    assert!(parse_app_version("1.0.4-beta.10").unwrap() < parse_app_version("1.0.4-rc.1").unwrap());
    assert!(parse_app_version("1.0.4-rc.1").unwrap() < parse_app_version("1.0.4").unwrap());
}

#[test]
fn verifies_executable_architecture_size_and_hash() {
    let mut data = vec![0; 1024];
    data[..2].copy_from_slice(b"MZ");
    data[0x3c] = 0x70;
    data[0x70..0x76].copy_from_slice(b"PE\0\0\x64\x86");
    data[0x86] = 0x02;
    data[0x88..0x8a].copy_from_slice(&[0x0b, 0x02]);
    let mut release = compare_release(
        &serde_json::to_vec(&metadata("v0.3.0", false, false)).unwrap(),
        &Version::stable([0, 2, 0]),
    )
    .unwrap()
    .unwrap();
    unsafe {
        BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, &data, &mut release.sha256)
            .ok()
            .unwrap();
    }
    assert!(verify_asset(&release, &data).is_ok());
    assert!(verify_asset(&release, &data[..data.len() - 1]).is_err());
    data[0x74] = 0x4c;
    data[0x75] = 0x01;
    assert!(verify_asset(&release, &data)
        .unwrap_err()
        .to_string()
        .contains("SHA-256"));
    unsafe {
        BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, &data, &mut release.sha256)
            .ok()
            .unwrap();
    }
    assert!(verify_asset(&release, &data)
        .unwrap_err()
        .to_string()
        .contains("x64"));
}

#[test]
fn aborts_an_inflight_winhttp_read_without_waiting_for_the_server() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (chunk_sent, sent) = std::sync::mpsc::channel();
    let (stop, stopped) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut input = BufReader::new(&stream);
        let mut header = String::new();
        while input.read_line(&mut header).unwrap() != 0 && header != "\r\n" {
            header.clear();
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 32768\r\nConnection: close\r\n\r\nabc")
            .unwrap();
        chunk_sent.send(()).unwrap();
        let _ = stopped.recv_timeout(Duration::from_secs(10));
    });
    let cancelled = Arc::new(AtomicBool::new(false));
    let request_cancel = cancelled.clone();
    let request = std::thread::spawn(move || {
        http::Request {
            host: "127.0.0.1",
            path: "/",
            headers: &[],
            limit: 32768,
            timeout: Duration::from_secs(10),
            test_port: Some(port),
        }
        .get(&request_cancel, |_| {})
    });
    sent.recv_timeout(Duration::from_secs(5)).unwrap();
    let started = Instant::now();
    cancelled.store(true, Ordering::Relaxed);
    assert!(matches!(request.join().unwrap(), Err(Error::Cancelled)));
    assert!(started.elapsed() < Duration::from_secs(2));
    stop.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn startup_check_defaults_to_on_and_respects_saved_opt_out() {
    let mut cfg: crate::config::AppConfig =
        serde_json::from_str(r#"{"top_offset":18.0,"future_setting":{"data":[1,2,3]}}"#).unwrap();
    assert!(cfg.auto_check_updates);
    assert_eq!(cfg.update_channel, UpdateChannel::Stable);
    cfg.auto_check_updates = false;
    cfg.update_channel = UpdateChannel::Beta;
    let stored = serde_json::to_value(cfg).unwrap();
    assert_eq!(stored["top_offset"], json!(18.0));
    assert_eq!(stored["auto_check_updates"], json!(false));
    assert_eq!(stored["update_channel"], json!("Beta"));
    let restored = serde_json::from_value::<crate::config::AppConfig>(stored.clone()).unwrap();
    assert!(!restored.auto_check_updates);
    assert_eq!(restored.update_channel, UpdateChannel::Beta);
    assert_eq!(stored["future_setting"]["data"], json!([1, 2, 3]));
}

#[test]
#[ignore = "requires access to the public GitHub Release"]
fn verifies_the_public_github_asset_over_winhttp() {
    let cancel = AtomicBool::new(false);
    let _ = latest(&cancel, UpdateChannel::Stable).unwrap();
    let (status, metadata) = http::Request {
        host: "api.github.com",
        path: &format!("/repos/{REPO}/releases/latest"),
        headers: &[],
        limit: 1024 * 1024,
        timeout: Duration::from_secs(30),
        test_port: None,
    }
    .get(&cancel, |_| {})
    .unwrap();
    assert_eq!(status, 200);
    let release = compare_release(&metadata, &Version::stable([0, 0, 0])).unwrap().unwrap();
    let (status, data) = http::Request {
        host: "github.com",
        path: &format!("/{REPO}/releases/download/{}/{ASSET_NAME}", release.tag),
        headers: &[],
        limit: release.size as usize,
        timeout: Duration::from_secs(60),
        test_port: None,
    }
    .get(&cancel, |_| {})
    .unwrap();
    assert_eq!(status, 200);
    verify_asset(&release, &data).unwrap();
}
