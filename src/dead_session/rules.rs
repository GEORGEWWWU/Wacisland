//! Rule document lifecycle: embedded fallback, local cache, online update.
//!
//! The online endpoint is the same service family used by the NPS plugin
//! (`api.georgewu.top/nps-dsous/...`). The document is fetched through the
//! project's WinHTTP HTTPS client, structurally validated, and then cached as
//! the exact bytes that were received (atomic temp-file + rename), so a failed
//! update can never destroy a previously working cache.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::logger;

use super::{Rules, RulesInfo, RulesSource};

/// Default rule endpoint (same as the NPS plugin client).
pub(crate) const DEFAULT_RULES_URL: &str = "https://api.georgewu.top/nps-dsous/v1/rules";

/// The one supported override: a full `https://host/path` URL.
pub(crate) const RULES_URL_ENV: &str = "NPS_DSOUS_RULES_URL";

/// Hard cap on the accepted document size.
pub(crate) const MAX_RULES_BYTES: usize = 128 * 1024;

/// Request deadline used for the online update.
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);

/// Embedded fallback shipped with the executable.
pub(crate) const BUILTIN_JSON: &str = include_str!("builtin_rules.json");

const LOG_MODULE: &str = "DSS";

/// A structurally validated rule document.
#[derive(Debug)]
pub(crate) struct ParsedRules {
    pub version: String,
    pub app_count: usize,
    pub document: Value,
}

/// Portable cache file next to `wacisland.json`.
pub fn cache_path() -> PathBuf {
    let mut path = crate::config::AppConfig::config_path();
    path.set_file_name("wacisland-dsous.json");
    path
}

fn meta_path(cache: &Path) -> PathBuf {
    let mut name = cache
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(".meta.json");
    cache.with_file_name(name)
}

/// Load cache first, then the embedded fallback; never fails.
pub fn load_initial() -> Rules {
    if let Some(rules) = load_cache_rules() {
        logger::info(
            LOG_MODULE,
            &format!(
                "使用规则缓存 v{}（{} 个 APP）",
                rules.info.version, rules.info.app_count
            ),
        );
        return rules;
    }
    let rules = load_builtin_rules();
    logger::info(
        LOG_MODULE,
        &format!(
            "使用内置兜底规则 v{}（{} 个 APP）",
            rules.info.version, rules.info.app_count
        ),
    );
    rules
}

fn load_cache_rules() -> Option<Rules> {
    let path = cache_path();
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(_) => return None,
    };
    if bytes.len() > MAX_RULES_BYTES {
        logger::warn(
            LOG_MODULE,
            &format!("规则缓存超过 {} KB 上限，忽略", MAX_RULES_BYTES / 1024),
        );
        return None;
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => {
            logger::warn(LOG_MODULE, "规则缓存不是有效的 UTF-8，忽略");
            return None;
        }
    };
    match parse_document(&text, false) {
        Ok(parsed) => {
            let updated_at = read_cache_meta_time(&path)
                .or_else(|| file_modified_local(&path))
                .unwrap_or_else(now_local_string);
            Some(Rules {
                info: RulesInfo {
                    version: parsed.version,
                    source: RulesSource::Cache,
                    app_count: parsed.app_count,
                    updated_at,
                },
                document: parsed.document,
            })
        }
        Err(err) => {
            logger::warn(
                LOG_MODULE,
                &format!("规则缓存校验失败，改用内置规则：{}", err),
            );
            None
        }
    }
}

/// Embedded fallback. It is validated too; on failure a safe empty document is
/// returned instead of panicking.
pub(crate) fn load_builtin_rules() -> Rules {
    match parse_document(BUILTIN_JSON, false) {
        Ok(parsed) => {
            let updated_at = published_at_string(&parsed.document).unwrap_or_else(now_local_string);
            Rules {
                info: RulesInfo {
                    version: parsed.version,
                    source: RulesSource::Builtin,
                    app_count: parsed.app_count,
                    updated_at,
                },
                document: parsed.document,
            }
        }
        Err(err) => {
            logger::error(
                LOG_MODULE,
                &format!("内置规则校验失败，使用安全空规则：{}", err),
            );
            Rules {
                info: RulesInfo {
                    version: String::new(),
                    source: RulesSource::Builtin,
                    app_count: 0,
                    updated_at: now_local_string(),
                },
                document: Value::Object(serde_json::Map::new()),
            }
        }
    }
}

/// Fetch the online rules (same server as NPS), validate, write the local cache.
/// On failure the previous cache is left untouched.
pub fn update_rules() -> Result<Rules, String> {
    let endpoint = resolve_endpoint();
    let (host, path) = split_https_url(&endpoint)?;

    logger::info(LOG_MODULE, &format!("开始拉取在线规则：{}", endpoint));

    let cancel = AtomicBool::new(false);
    let deadline = Instant::now() + FETCH_TIMEOUT;
    let headers = "Accept: application/json\r\n";
    let (status, body) =
        crate::lyrics::http::http_get(&host, &path, headers, &cancel, deadline).ok_or_else(|| {
            "在线规则拉取失败：网络错误或请求超时".to_string()
        })?;
    if status != 200 {
        return Err(format!("在线规则拉取失败：服务器返回 HTTP {}", status));
    }
    if body.len() > MAX_RULES_BYTES {
        return Err(format!(
            "在线规则超过 {} KB 上限",
            MAX_RULES_BYTES / 1024
        ));
    }
    let text = String::from_utf8(body).map_err(|_| "在线规则不是有效的 UTF-8 文本".to_string())?;
    let parsed = parse_document(&text, true)?;

    let fetched_at = now_local_string();
    let clean = text.trim_start_matches('\u{feff}');
    save_cache(clean.as_bytes(), &parsed.version, &endpoint)
        .map_err(|err| format!("在线规则已获取，但写入本地缓存失败：{}", err))?;
    logger::info(
        LOG_MODULE,
        &format!(
            "在线规则更新成功：v{}（{} 个 APP，{} 字节）",
            parsed.version,
            parsed.app_count,
            clean.len()
        ),
    );

    Ok(Rules {
        info: RulesInfo {
            version: parsed.version,
            source: RulesSource::Network,
            app_count: parsed.app_count,
            updated_at: fetched_at,
        },
        document: parsed.document,
    })
}

fn resolve_endpoint() -> String {
    match std::env::var(RULES_URL_ENV) {
        Ok(value) if !value.trim().is_empty() => value.trim().to_string(),
        _ => DEFAULT_RULES_URL.to_string(),
    }
}

fn split_https_url(url: &str) -> Result<(String, String), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| "规则地址必须是 https:// 开头".to_string())?;
    if rest.trim().is_empty() {
        return Err("规则地址缺少主机名".to_string());
    }
    let (host, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    if host.is_empty() {
        return Err("规则地址缺少主机名".to_string());
    }
    Ok((host.to_string(), path.to_string()))
}

fn save_cache(bytes: &[u8], version: &str, endpoint: &str) -> Result<(), String> {
    let path = cache_path();
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            fs::create_dir_all(dir)
                .map_err(|err| format!("创建规则缓存目录失败：{}", err))?;
        }
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, bytes).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        format!("写入规则缓存临时文件失败：{}", err)
    })?;
    fs::rename(&tmp, &path).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        format!("替换规则缓存失败：{}", err)
    })?;

    let meta = serde_json::json!({
        "fetchedAt": now_local_string(),
        "version": version,
        "endpoint": endpoint,
    });
    if let Ok(meta_bytes) = serde_json::to_vec_pretty(&meta) {
        let meta_path = meta_path(&path);
        let meta_tmp = meta_path.with_extension("json.tmp");
        if fs::write(&meta_tmp, meta_bytes).is_err() || fs::rename(&meta_tmp, &meta_path).is_err() {
            let _ = fs::remove_file(&meta_tmp);
            logger::warn(LOG_MODULE, "写入规则缓存元数据失败（不影响规则本身）");
        }
    }
    Ok(())
}

fn read_cache_meta_time(cache: &Path) -> Option<String> {
    let bytes = fs::read(meta_path(cache)).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value
        .get("fetchedAt")
        .and_then(Value::as_str)
        .map(|text| text.to_string())
}

/// Validate a rule document. `minHostVersion` is inventory metadata for the NPS host
/// (2.3.4+) and intentionally not enforced here: Wacisland uses its own version line and
/// the rule format is fact-driven, so a newer rule document stays compatible.
pub(crate) fn parse_document(text: &str, _enforce_host: bool) -> Result<ParsedRules, String> {
    let text = text.trim_start_matches('\u{feff}');
    if text.trim().is_empty() {
        return Err("规则内容为空".to_string());
    }
    if text.len() > MAX_RULES_BYTES {
        return Err(format!("规则内容超过 {} KB 上限", MAX_RULES_BYTES / 1024));
    }
    let document: Value =
        serde_json::from_str(text).map_err(|err| format!("规则 JSON 解析失败：{}", err))?;
    let object = document
        .as_object()
        .ok_or_else(|| "规则根节点必须是 JSON 对象".to_string())?;

    match object.get("schema") {
        None => return Err("规则缺少 schema 字段".to_string()),
        Some(value) => match value.as_f64() {
            Some(schema) if (schema - 1.0).abs() < f64::EPSILON => {}
            Some(_) => return Err("不支持的规则 schema".to_string()),
            None => return Err("规则 schema 必须是数字".to_string()),
        },
    }

    let version = object
        .get("version")
        .and_then(Value::as_str)
        .ok_or_else(|| "规则缺少字符串 version 字段".to_string())?
        .to_string();
    if !is_rule_version(&version) {
        return Err(format!(
            "规则 version 格式无效：{}（应为 YYYY.MM.DD.N）",
            version
        ));
    }

    if let Some(min_host) = object.get("minHostVersion") {
        if !min_host.is_string() {
            return Err("规则 minHostVersion 必须是字符串".to_string());
        }
    }

    let apps = object
        .get("apps")
        .and_then(Value::as_array)
        .ok_or_else(|| "规则 apps 必须是非空数组".to_string())?;
    if apps.is_empty() {
        return Err("规则 apps 必须是非空数组".to_string());
    }
    for (index, app) in apps.iter().enumerate() {
        let app_object = app
            .as_object()
            .ok_or_else(|| format!("规则 apps[{}] 必须是对象", index))?;
        match app_object.get("id").and_then(Value::as_str) {
            Some(id) if !id.trim().is_empty() => {}
            _ => return Err(format!("规则 apps[{}] 缺少非空字符串 id", index)),
        }
        let rules = app_object
            .get("rules")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("规则 apps[{}].rules 必须是非空数组", index))?;
        if rules.is_empty() {
            return Err(format!("规则 apps[{}].rules 必须是非空数组", index));
        }
    }
    let app_count = apps.len();

    Ok(ParsedRules {
        version,
        app_count,
        document,
    })
}

/// `^\d{4}\.\d{2}\.\d{2}\.\d+$`
fn is_rule_version(text: &str) -> bool {
    let mut parts = text.split('.');
    let (Some(year), Some(month), Some(day), Some(build), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return false;
    };
    year.len() == 4
        && month.len() == 2
        && day.len() == 2
        && !build.is_empty()
        && [year, month, day, build]
            .iter()
            .all(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn file_modified_local(path: &Path) -> Option<String> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    let secs = modified.duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(format_unix_plus8(secs))
}

fn now_local_string() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    format_unix_plus8(secs)
}

fn published_at_string(document: &Value) -> Option<String> {
    let published = document.get("publishedAt")?.as_str()?;
    let (date, time) = published.split_once('T')?;
    if date.len() < 10 || time.len() < 5 {
        return None;
    }
    Some(format!("{} {}", &date[..10], &time[..5]))
}

/// SystemTime seconds -> `YYYY-MM-DD HH:MM` in a simplified UTC+08:00 zone.
fn format_unix_plus8(secs: u64) -> String {
    let local = secs as i64 + 8 * 3600;
    let days = local.div_euclid(86_400);
    let seconds_of_day = local.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        year,
        month,
        day,
        seconds_of_day / 3600,
        (seconds_of_day % 3600) / 60
    )
}

/// Howard Hinnant's `civil_from_days` (days since 1970-01-01).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_path_uses_config_directory_and_expected_file_name() {
        let path = cache_path();
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("wacisland-dsous.json")
        );
        assert_eq!(
            path.parent(),
            crate::config::AppConfig::config_path().parent()
        );
    }

    #[test]
    fn builtin_rules_pass_validation_and_match_bilibili() {
        let parsed = parse_document(BUILTIN_JSON, false).expect("内置规则必须通过校验");
        assert_eq!(parsed.version, "2026.12.05.1");
        assert_eq!(parsed.app_count, 1);

        let rules = load_builtin_rules();
        assert_eq!(rules.info.source, RulesSource::Builtin);
        assert_eq!(rules.info.version, "2026.12.05.1");
        assert_eq!(rules.info.app_count, 1);
        assert_eq!(rules.info.updated_at, "2026-12-05 15:00");

        let mut engine = super::super::Engine::new();
        let facts = super::super::Facts {
            app_id: "bilibiliPC".to_string(),
            ext_active: true,
            ..Default::default()
        };
        assert_eq!(
            engine.evaluate(&rules, &facts).as_deref(),
            Some("alive"),
            "内置规则 ext.active=true 应立即判定 alive"
        );
    }

    #[test]
    fn validation_rejects_malformed_documents() {
        // 空内容
        assert!(parse_document("", false).is_err());
        // 非对象根
        assert!(parse_document("[]", false).is_err());
        // schema 非 1
        assert!(parse_document(
            r#"{"schema":2,"version":"2026.01.01.1","apps":[{"id":"a","rules":[{}]}]}"#,
            false
        )
        .is_err());
        // version 格式错误
        assert!(parse_document(
            r#"{"schema":1,"version":"2026.1.1.1","apps":[{"id":"a","rules":[{}]}]}"#,
            false
        )
        .is_err());
        // apps 空数组
        assert!(parse_document(
            r#"{"schema":1,"version":"2026.01.01.1","apps":[]}"#,
            false
        )
        .is_err());
        // app 缺少 rules
        assert!(parse_document(
            r#"{"schema":1,"version":"2026.01.01.1","apps":[{"id":"a","rules":[]}]}"#,
            false
        )
        .is_err());
    }

    #[test]
    fn online_validation_ignores_min_host_version() {
        // The published rules target the NPS host (2.3.4+); Wacisland's own version line
        // is unrelated, so the field must never block an update.
        let document = r#"{"schema":1,"version":"2026.01.01.1","minHostVersion":"99.0.0","apps":[{"id":"a","rules":[{}]}]}"#;
        assert!(parse_document(document, true).is_ok());
        assert!(parse_document(document, false).is_ok());
        // A non-string value is still rejected as malformed metadata.
        assert!(
            parse_document(
                r#"{"schema":1,"version":"2026.01.01.1","minHostVersion":99,"apps":[{"id":"a","rules":[{}]}]}"#,
                false
            )
            .is_err()
        );
    }

    #[test]
    fn https_endpoint_splitting() {
        assert_eq!(
            split_https_url("https://api.georgewu.top/nps-dsous/v1/rules").unwrap(),
            (
                "api.georgewu.top".to_string(),
                "/nps-dsous/v1/rules".to_string()
            )
        );
        assert_eq!(
            split_https_url("https://example.com").unwrap(),
            ("example.com".to_string(), "/".to_string())
        );
        assert!(split_https_url("http://example.com/rules").is_err());
    }

    #[test]
    fn timestamps_are_formatted_in_plus8() {
        // 2026-12-05T15:00:00+08:00 == 2026-12-05T07:00:00Z == 1796454000
        assert_eq!(format_unix_plus8(1_796_454_000), "2026-12-05 15:00");
    }
}
