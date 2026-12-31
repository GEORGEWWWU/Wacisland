use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::AppConfig;
use crate::logger;
use crate::lyrics::http::{http_get, url_encode, USER_AGENT};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WeatherProvider {
    OpenMeteo,
    QWeather,
    OpenWeatherMap,
}

impl WeatherProvider {
    pub const ALL: [Self; 3] = [Self::OpenMeteo, Self::QWeather, Self::OpenWeatherMap];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::OpenMeteo => "Open-Meteo 免费",
            Self::QWeather => "和风天气",
            Self::OpenWeatherMap => "OpenWeatherMap",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WeatherPrimaryLayout {
    IconTemp,
    CityTemp,
    IconCityTemp,
    CondTemp,
    IconCondTemp,
    CityCond,
    CityCondTemp,
}

impl WeatherPrimaryLayout {
    pub const ALL: [Self; 7] = [
        Self::IconTemp,
        Self::CityTemp,
        Self::IconCityTemp,
        Self::CondTemp,
        Self::IconCondTemp,
        Self::CityCond,
        Self::CityCondTemp,
    ];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::IconTemp => "图标 + 温度",
            Self::CityTemp => "城市 + 温度",
            Self::IconCityTemp => "图标 + 城市 + 温度",
            Self::CondTemp => "天气 + 温度",
            Self::IconCondTemp => "图标 + 天气 + 温度",
            Self::CityCond => "城市 + 天气",
            Self::CityCondTemp => "城市 + 天气 + 温度",
        }
    }

    pub fn shows_icon(self) -> bool {
        matches!(self, Self::IconTemp | Self::IconCityTemp | Self::IconCondTemp)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WeatherExtraMetric {
    None,
    Humidity,
    WindSpeed,
    FeelsLike,
    HumidityAndWind,
}

impl WeatherExtraMetric {
    pub const ALL: [Self; 5] = [
        Self::None,
        Self::Humidity,
        Self::WindSpeed,
        Self::FeelsLike,
        Self::HumidityAndWind,
    ];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::None => "无附加数据",
            Self::Humidity => "附加湿度",
            Self::WindSpeed => "附加风速",
            Self::FeelsLike => "附加体感温度",
            Self::HumidityAndWind => "湿度 + 风速",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WeatherIcon {
    #[default]
    ClearDay,
    ClearNight,
    PartlyCloudy,
    Cloudy,
    Fog,
    Rain,
    Storm,
    Snow,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WeatherCityCandidate {
    pub name: String,
    pub subtitle: String,
    pub lat: f64,
    pub lon: f64,
    pub location_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WeatherExpandedStyle {
    Atmosphere,
    Hourly,
    Detailed,
}

impl WeatherExpandedStyle {
    pub const ALL: [Self; 3] = [Self::Atmosphere, Self::Hourly, Self::Detailed];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Atmosphere => "逐时天气卡",
            Self::Hourly => "多日趋势卡",
            Self::Detailed => "实况宫格卡",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HourlyForecast {
    pub hour_label: String,
    pub temp_c: f32,
    pub icon: WeatherIcon,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DailyForecast {
    pub day_label: String,
    pub temp_max_c: f32,
    pub temp_min_c: f32,
    pub icon: WeatherIcon,
}

#[derive(Debug, Clone)]
pub struct WeatherData {
    pub valid: bool,
    pub fetched_at: Option<Instant>,
    pub city: String,
    pub condition: String,
    pub icon: WeatherIcon,
    pub is_day: bool,
    pub temp_c: f32,
    pub feels_like_c: f32,
    pub humidity: u8,
    pub wind_kmh: f32,
    pub wind_dir: String,
    pub wind_dir_deg: Option<f32>, // 風向角度 0..360°（供物理風向量使用）
    pub temp_max_c: Option<f32>,
    pub temp_min_c: Option<f32>,
    pub pressure_hpa: Option<f32>,
    pub visibility_km: Option<f32>,
    pub hourly: Vec<HourlyForecast>,
    pub daily: Vec<DailyForecast>,
    pub status_note: String,
    pub needs_key: bool,
    pub sunrise_mins: Option<f32>,
    pub sunset_mins: Option<f32>,
    pub utc_offset_secs: Option<i32>,
    pub prev_hour_scene: Option<crate::weather_vfx::WeatherScene>,
}

impl Default for WeatherData {
    fn default() -> Self {
        Self {
            valid: false,
            fetched_at: None,
            city: String::new(),
            condition: String::new(),
            icon: WeatherIcon::ClearDay,
            is_day: true,
            temp_c: 0.0,
            feels_like_c: 0.0,
            humidity: 0,
            wind_kmh: 0.0,
            wind_dir: String::new(),
            wind_dir_deg: None,
            temp_max_c: None,
            temp_min_c: None,
            pressure_hpa: None,
            visibility_km: None,
            hourly: Vec::new(),
            daily: Vec::new(),
            status_note: "等待获取天气…".to_string(),
            needs_key: false,
            sunrise_mins: None,
            sunset_mins: None,
            utc_offset_secs: None,
            prev_hour_scene: None,
        }
    }
}

impl WeatherData {
    pub fn format_island_text(
        &self,
        primary: WeatherPrimaryLayout,
        extra: WeatherExtraMetric,
    ) -> String {
        if self.needs_key {
            return "需填Key".to_string();
        }
        if !self.valid {
            return "--°".to_string();
        }
        let temp = format!("{:.0}°", self.temp_c.round());
        let city = if self.city.is_empty() {
            "本地"
        } else {
            self.city.as_str()
        };
        let cond = if self.condition.is_empty() {
            "晴"
        } else {
            self.condition.as_str()
        };

        let cond = crate::i18n::tr(cond);
        let mut out = match primary {
            WeatherPrimaryLayout::IconTemp => temp,
            WeatherPrimaryLayout::CityTemp => format!("{} {}", city, temp),
            WeatherPrimaryLayout::IconCityTemp => format!("{} {}", city, temp),
            WeatherPrimaryLayout::CondTemp => format!("{} {}", cond, temp),
            WeatherPrimaryLayout::IconCondTemp => format!("{} {}", cond, temp),
            WeatherPrimaryLayout::CityCond => format!("{} {}", city, cond),
            WeatherPrimaryLayout::CityCondTemp => format!("{} {} {}", city, cond, temp),
        };

        match extra {
            WeatherExtraMetric::None => {}
            WeatherExtraMetric::Humidity => {
                out.push_str(&format!(" · {}%", self.humidity));
            }
            WeatherExtraMetric::WindSpeed => {
                out.push_str(&format!(" · {:.0}km/h", self.wind_kmh.round()));
            }
            WeatherExtraMetric::FeelsLike => {
                if crate::i18n::is_english() {
                    out.push_str(&format!(" · Feels {:.0}°", self.feels_like_c.round()));
                } else {
                    out.push_str(&format!(" · 体感{:.0}°", self.feels_like_c.round()));
                }
            }
            WeatherExtraMetric::HumidityAndWind => {
                out.push_str(&format!(
                    " · {}% {:.0}km/h",
                    self.humidity,
                    self.wind_kmh.round()
                ));
            }
        }
        out
    }
}

struct WeatherShared {
    data: WeatherData,
    revision: u64,
    in_flight: bool,
    last_fetched_at: Option<Instant>,
    last_failed_at: Option<Instant>,
    /// 记录 prev_hour_scene 实际切换的时刻，避免 30 分钟定期刷新无限续命旧场景
    prev_scene_recorded_at: Option<Instant>,
}

pub struct WeatherService {
    shared: Arc<Mutex<WeatherShared>>,
    last_config_sig: u64,
    last_seen_revision: u64,
}

impl WeatherService {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(Mutex::new(WeatherShared {
                data: WeatherData::default(),
                revision: 0,
                in_flight: false,
                last_fetched_at: None,
                last_failed_at: None,
                prev_scene_recorded_at: None,
            })),
            last_config_sig: 0,
            last_seen_revision: 0,
        }
    }

    pub fn snapshot(&self) -> WeatherData {
        self.shared
            .lock()
            .map(|g| g.data.clone())
            .unwrap_or_default()
    }

    pub fn poll(&mut self, cfg: &AppConfig) -> bool {
        if !cfg.weather_widget_enabled {
            return false;
        }
        let sig = weather_config_sig(cfg);
        let config_changed = self.last_config_sig != sig;

        if !provider_has_required_credentials(cfg) {
            self.last_config_sig = sig;
            if config_changed {
                clear_ip_geo_cache();
            }
            if let Ok(mut guard) = self.shared.lock() {
                // 切换配置/缺少凭据时同步重置刷新时间，避免补 Key 或切城市后受旧冷却窗口
                // 与 ok_due 30 分钟周期拖累而长时间停留在旧城市/占位数据
                guard.last_fetched_at = None;
                guard.last_failed_at = None;
                if !guard.data.needs_key || config_changed {
                    guard.data = WeatherData {
                        valid: false,
                        needs_key: true,
                        status_note: format!(
                            "请在下方填写 {} 的 API Key 后启用",
                            cfg.weather_provider.label_zh()
                        ),
                        ..Default::default()
                    };
                    guard.revision = guard.revision.wrapping_add(1);
                }
            }
        } else {
            let should_fetch = if let Ok(mut guard) = self.shared.lock() {
                // in_flight 期间不消费配置签名，等本轮请求结束后下一轮 poll 仍能感知配置变化并补刷
                if guard.in_flight {
                    false
                } else {
                    self.last_config_sig = sig;
                    if config_changed {
                        clear_ip_geo_cache();
                        guard.last_fetched_at = None;
                        guard.last_failed_at = None;
                    }
                    let now = Instant::now();
                    let ok_due = guard.last_fetched_at.is_none_or(|t| {
                        now.saturating_duration_since(t) >= Duration::from_secs(1800)
                    });
                    let failed_recently = guard
                        .last_failed_at
                        .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(300));
                    if config_changed || (ok_due && !failed_recently) {
                        guard.in_flight = true;
                        true
                    } else {
                        false
                    }
                }
            } else {
                false
            };

            if should_fetch {
                let shared = Arc::clone(&self.shared);
                let cfg_clone = cfg.clone();
                let spawn_res = std::thread::Builder::new()
                    .name("wacisland-weather".into())
                    .stack_size(1024 * 1024)
                    .spawn(move || {
                    crate::logger::ensure_thread_stack_guarantee();
                    let result = fetch_weather_blocking(&cfg_clone);
                    if let Err(ref msg) = result {
                        logger::warn("WEATHER", &format!("Fetch failed: {}", msg));
                    }
                    if let Ok(mut guard) = shared.lock() {
                        guard.in_flight = false;
                        match result {
                            Ok(mut data) => {
                                let now = Instant::now();
                                data.fetched_at = Some(now);
                                let mut recorded_at = guard.prev_scene_recorded_at;
                                apply_prev_hour_scene(&guard.data, &mut data, &mut recorded_at, now);
                                guard.prev_scene_recorded_at = recorded_at;
                                guard.data = data;
                                guard.last_fetched_at = Some(now);
                                guard.last_failed_at = None;
                                guard.revision = guard.revision.wrapping_add(1);
                            }
                            Err(msg) => {
                                guard.data.status_note = msg;
                                guard.data.needs_key = false;
                                guard.last_failed_at = Some(Instant::now());
                                guard.revision = guard.revision.wrapping_add(1);
                            }
                        }
                    }
                });
                if let Err(err) = spawn_res {
                    logger::warn(
                        "WEATHER",
                        &format!("Failed to spawn weather fetch thread: {}", err),
                    );
                    if let Ok(mut guard) = self.shared.lock() {
                        guard.in_flight = false;
                        guard.last_failed_at = Some(Instant::now());
                    }
                }
            }
        }

        let cur_rev = self.shared.lock().map(|g| g.revision).unwrap_or(0);
        if cur_rev != self.last_seen_revision {
            self.last_seen_revision = cur_rev;
            true
        } else {
            false
        }
    }
}

fn apply_prev_hour_scene(
    prev_data: &WeatherData,
    new_data: &mut WeatherData,
    prev_recorded_at: &mut Option<Instant>,
    now: Instant,
) {
    let sc = crate::weather_vfx::WeatherScene::from_data;
    if new_data.prev_hour_scene.is_some() {
        *prev_recorded_at = Some(now);
        return;
    }
    if prev_data.valid && prev_data.city == new_data.city {
        let old_sc = sc(prev_data);
        if old_sc != sc(new_data) {
            new_data.prev_hour_scene = Some(old_sc);
            *prev_recorded_at = Some(now);
        } else if prev_recorded_at
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(2700))
        {
            new_data.prev_hour_scene = prev_data.prev_hour_scene;
        } else {
            *prev_recorded_at = None;
        }
    } else {
        *prev_recorded_at = None;
    }
}

pub fn provider_has_required_credentials(cfg: &AppConfig) -> bool {
    match cfg.weather_provider {
        WeatherProvider::OpenMeteo => true,
        WeatherProvider::QWeather => !cfg.weather_qweather_key.trim().is_empty(),
        WeatherProvider::OpenWeatherMap => !cfg.weather_owm_key.trim().is_empty(),
    }
}

fn weather_config_sig(cfg: &AppConfig) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mix = |h: &mut u64, b: &[u8]| {
        for &byte in b {
            *h ^= byte as u64;
            *h = h.wrapping_mul(0x100000001b3);
        }
        *h ^= 0xff;
        *h = h.wrapping_mul(0x100000001b3);
    };
    mix(&mut h, &[cfg.weather_provider as u8, cfg.weather_auto_location as u8]);
    mix(&mut h, cfg.weather_city_name.as_bytes());
    mix(&mut h, &cfg.weather_city_lat.to_bits().to_ne_bytes());
    mix(&mut h, &cfg.weather_city_lon.to_bits().to_ne_bytes());
    mix(&mut h, cfg.weather_city_id.as_bytes());
    mix(&mut h, cfg.weather_qweather_host.as_bytes());
    mix(&mut h, cfg.weather_qweather_key.as_bytes());
    mix(&mut h, cfg.weather_owm_key.as_bytes());
    h
}

pub struct CitySearchResult {
    pub query: String,
    pub candidates: Vec<WeatherCityCandidate>,
    pub error: Option<String>,
}

pub fn spawn_city_search(
    query: String,
    cfg: AppConfig,
    slot: Arc<Mutex<Option<CitySearchResult>>>,
) {
    let _ = std::thread::Builder::new()
        .name("wacisland-city".into())
        .stack_size(1024 * 1024)
        .spawn(move || {
        crate::logger::ensure_thread_stack_guarantee();
        let trimmed = query.trim().to_string();
        let res = if trimmed.is_empty() {
            CitySearchResult {
                query: trimmed,
                candidates: Vec::new(),
                error: Some("请输入城市名称".to_string()),
            }
        } else {
            match search_cities_blocking(&trimmed, &cfg) {
                Ok(list) => CitySearchResult {
                    query: trimmed,
                    candidates: list,
                    error: None,
                },
                Err(err) => CitySearchResult {
                    query: trimmed,
                    candidates: Vec::new(),
                    error: Some(err),
                },
            }
        };
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(res);
        }
    });
}

fn fetch_weather_blocking(cfg: &AppConfig) -> Result<WeatherData, String> {
    let cancel = AtomicBool::new(false);

    let (city, lat, lon, loc_id) = if !cfg.weather_auto_location
        && !cfg.weather_city_name.trim().is_empty()
        && is_valid_geo_coords(cfg.weather_city_lat, cfg.weather_city_lon)
    {
        (
            cfg.weather_city_name.trim().to_string(),
            cfg.weather_city_lat,
            cfg.weather_city_lon,
            cfg.weather_city_id.trim().to_string(),
        )
    } else {
        // 4 个 IP 源 × 单源 2.2s 上限，定位阶段总预算 12s，为最慢情况下第 4 源之后的地理编码留出余量
        let loc_deadline = Instant::now() + Duration::from_secs(12);
        if let Some((city, lat, lon)) = cached_ip_geo(Instant::now()) {
            (city, lat, lon, String::new())
        } else {
            let cache_gen = ip_geo_generation();
            let (ip_city, ip_lat, ip_lon) = detect_location_by_ip(&cancel, loc_deadline)
                .ok_or_else(|| "出口 IP 定位失败，请检查网络或手动指定城市".to_string())?;
            store_ip_geo(&ip_city, ip_lat, ip_lon, cache_gen);
            (ip_city, ip_lat, ip_lon, String::new())
        }
    };
    let deadline = Instant::now() + Duration::from_secs(8);

    match cfg.weather_provider {
        WeatherProvider::OpenMeteo => fetch_open_meteo(&city, lat, lon, &cancel, deadline),
        WeatherProvider::QWeather => {
            let host = normalize_host(&cfg.weather_qweather_host, "devapi.qweather.com");
            let key = cfg.weather_qweather_key.trim();
            if key.is_empty() {
                return Err("请先填写和风天气 API Key".to_string());
            }
            fetch_qweather(&city, lat, lon, &loc_id, &host, key, &cancel, deadline)
        }
        WeatherProvider::OpenWeatherMap => {
            let key = cfg.weather_owm_key.trim();
            if key.is_empty() {
                return Err("请先填写 OpenWeatherMap API Key".to_string());
            }
            fetch_openweathermap(&city, lat, lon, key, &cancel, deadline)
        }
    }
}

fn search_cities_blocking(
    query: &str,
    cfg: &AppConfig,
) -> Result<Vec<WeatherCityCandidate>, String> {
    let cancel = AtomicBool::new(false);
    let deadline = Instant::now() + Duration::from_secs(7);

    match cfg.weather_provider {
        WeatherProvider::QWeather if !cfg.weather_qweather_key.trim().is_empty() => {
            let host = normalize_host(&cfg.weather_qweather_host, "devapi.qweather.com");
            if let Ok(list) = search_qweather_cities(
                query,
                &host,
                cfg.weather_qweather_key.trim(),
                &cancel,
                deadline,
            ) {
                if !list.is_empty() {
                    return Ok(list);
                }
            }
        }
        WeatherProvider::OpenWeatherMap if !cfg.weather_owm_key.trim().is_empty() => {
            if let Ok(list) = search_owm_cities(query, cfg.weather_owm_key.trim(), &cancel, deadline)
            {
                if !list.is_empty() {
                    return Ok(list);
                }
            }
        }
        _ => {}
    }

    match search_nominatim_cities(query, &cancel, deadline) {
        Ok(list) if !list.is_empty() => Ok(list),
        _ => search_open_meteo_cities(query, &cancel, deadline),
    }
}

fn normalize_host(raw: &str, default_host: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return default_host.to_string();
    }
    let s = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(s);
    s.split('/').next().unwrap_or(default_host).trim().to_string()
}

/// 自动 IP 定位结果内存缓存 TTL：uapis.cn 匿名额度有限（按出口 IP 每月 1500 积分），
/// 30 分钟刷新一次天气时没必要每次都重新打 IP 定位与 Nominatim 地理编码
const IP_GEO_CACHE_TTL: Duration = Duration::from_secs(3 * 3600);
const IP_SOURCE_CAP: Duration = Duration::from_millis(2200);
const LOCALIZE_STEP_CAP: Duration = Duration::from_secs(2);

#[derive(Default)]
struct IpGeoStore {
    generation: u64,
    entry: Option<(String, f64, f64, Instant)>,
}

impl IpGeoStore {
    fn get(&self, now: Instant) -> Option<(String, f64, f64)> {
        let (city, lat, lon, ts) = self.entry.as_ref()?;
        if now.saturating_duration_since(*ts) < IP_GEO_CACHE_TTL {
            Some((city.clone(), *lat, *lon))
        } else {
            None
        }
    }

    /// 仅当缓存代际未变化时写入：配置切换清空缓存后，旧的在途请求结果不会再回写旧位置
    fn store(&mut self, city: &str, lat: f64, lon: f64, expected_generation: u64) -> bool {
        if self.generation != expected_generation {
            return false;
        }
        self.entry = Some((city.to_string(), lat, lon, Instant::now()));
        true
    }

    fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.entry = None;
    }
}

static IP_GEO_CACHE: OnceLock<Mutex<IpGeoStore>> = OnceLock::new();

fn ip_geo_cache() -> &'static Mutex<IpGeoStore> {
    IP_GEO_CACHE.get_or_init(|| Mutex::new(IpGeoStore::default()))
}

fn cached_ip_geo(now: Instant) -> Option<(String, f64, f64)> {
    ip_geo_cache().lock().ok()?.get(now)
}

fn ip_geo_generation() -> u64 {
    ip_geo_cache().lock().map(|g| g.generation).unwrap_or(0)
}

fn store_ip_geo(city: &str, lat: f64, lon: f64, expected_generation: u64) {
    if let Ok(mut guard) = ip_geo_cache().lock() {
        guard.store(city, lat, lon, expected_generation);
    }
}

fn clear_ip_geo_cache() {
    if let Ok(mut guard) = ip_geo_cache().lock() {
        guard.clear();
    }
}

fn is_valid_geo_coords(lat: f64, lon: f64) -> bool {
    lat.is_finite()
        && lon.is_finite()
        && (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
        && !(lat.abs() < 1e-6 && lon.abs() < 1e-6)
}

fn contains_cjk(s: &str) -> bool {
    s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

fn is_latin_word(token: &str) -> bool {
    token.chars().any(|c| c.is_ascii_alphabetic())
        && token
            .chars()
            .all(|c| c.is_ascii_alphabetic() || matches!(c, '-' | '\'' | '.' | ','))
}

fn strip_token_prefix<'a>(tokens: &[&'a str], phrases: &[&str]) -> Vec<&'a str> {
    for phrase in phrases {
        let words: Vec<&str> = phrase.split(' ').collect();
        if tokens.len() >= words.len()
            && tokens[..words.len()]
                .iter()
                .zip(words.iter())
                .all(|(t, w)| t.eq_ignore_ascii_case(w))
        {
            return tokens[words.len()..].to_vec();
        }
    }
    tokens.to_vec()
}

fn parse_latin_region_city(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "china" | "cn" | "local" | "private" | "lan" | "unknown" | "unknown city"
    ) {
        return "本地".to_string();
    }
    let tokens: Vec<&str> = s.split_whitespace().collect();
    if tokens.is_empty() {
        return "本地".to_string();
    }
    if tokens.len() == 1 {
        return tokens[0].to_string();
    }
    const COUNTRIES: &[&str] = &[
        "united states of america",
        "united arab emirates",
        "united states",
        "united kingdom",
        "south korea",
        "north korea",
        "new zealand",
        "south africa",
        "saudi arabia",
        "czech republic",
        "china",
        "usa",
        "us",
        "uk",
        "japan",
        "canada",
        "australia",
        "germany",
        "france",
        "italy",
        "spain",
        "russia",
        "india",
        "brazil",
        "singapore",
        "malaysia",
        "thailand",
        "vietnam",
        "indonesia",
        "philippines",
        "netherlands",
        "switzerland",
        "sweden",
        "norway",
        "denmark",
        "finland",
        "poland",
        "mexico",
        "turkey",
    ];
    // 常见州/省前缀（美国 50 州全称），避免 "United States California Los Angeles" 整串透传
    const STATES: &[&str] = &[
        "new hampshire",
        "new jersey",
        "new mexico",
        "new york",
        "north carolina",
        "north dakota",
        "rhode island",
        "south carolina",
        "south dakota",
        "west virginia",
        "alabama",
        "alaska",
        "arizona",
        "arkansas",
        "california",
        "colorado",
        "connecticut",
        "delaware",
        "florida",
        "georgia",
        "hawaii",
        "idaho",
        "illinois",
        "indiana",
        "iowa",
        "kansas",
        "kentucky",
        "louisiana",
        "maine",
        "maryland",
        "massachusetts",
        "michigan",
        "minnesota",
        "mississippi",
        "missouri",
        "montana",
        "nebraska",
        "nevada",
        "ohio",
        "oklahoma",
        "oregon",
        "pennsylvania",
        "tennessee",
        "texas",
        "utah",
        "vermont",
        "virginia",
        "washington",
        "wisconsin",
        "wyoming",
    ];
    let mut rest = strip_token_prefix(&tokens, COUNTRIES);
    if rest.is_empty() {
        return "本地".to_string();
    }
    let after_state = strip_token_prefix(&rest, STATES);
    if !after_state.is_empty() {
        rest = after_state;
    }
    rest.join(" ")
}

/// 解析 uapis.cn 的 `region` 字段（形如「国家+省级+城市」）。
/// - `中国广西南宁市` 这类无空格连续中文串：剥离国家与省级前缀（省名按简称+后缀剥离），得到 `南宁市`
/// - `中国 广东 中山市` 全中文空格分隔：取最后一段
/// - 中英混杂 `美国 加州 Los Angeles`：取尾部连续的拉丁词，得到 `Los Angeles`
/// - 英文 `United States California Los Angeles`：剥离国家/州前缀，得到 `Los Angeles`
/// - 中文内网/占位（`内网IP` / `局域网` / `保留地址`）与纯国家占位回退 `本地`
fn parse_uapis_region_city(region: &str) -> String {
    let s = region.trim();
    if s.is_empty() {
        return "本地".to_string();
    }
    for marker in ["内网", "局域网", "保留地址", "私有", "未知", "本机"] {
        if s.contains(marker) {
            return "本地".to_string();
        }
    }
    let has_cjk = contains_cjk(s);
    if !has_cjk {
        return parse_latin_region_city(s);
    }

    let tokens: Vec<&str> = s.split_whitespace().collect();
    if tokens.len() > 1 {
        let latin_tail_start = tokens
            .iter()
            .rposition(|t| !is_latin_word(t))
            .map_or(0, |idx| idx + 1);
        if latin_tail_start < tokens.len() {
            let tail = tokens[latin_tail_start..].join(" ");
            let parsed = parse_latin_region_city(&tail);
            if parsed != "本地" {
                return parsed;
            }
        }
    }

    let mut name = tokens.last().copied().unwrap_or(s);
    for prefix in ["中华人民共和国", "中国"] {
        if let Some(rest) = name.strip_prefix(prefix) {
            name = rest.trim();
            break;
        }
    }
    const PROVINCES: &[&str] = &[
        "黑龙江", "内蒙古", "北京", "天津", "上海", "重庆", "河北", "山西", "辽宁", "吉林",
        "江苏", "浙江", "安徽", "福建", "江西", "山东", "河南", "湖北", "湖南", "广东",
        "海南", "四川", "贵州", "云南", "陕西", "甘肃", "青海", "台湾", "广西", "西藏",
        "宁夏", "新疆", "香港", "澳门",
    ];
    const PROVINCE_SUFFIXES: &[&str] = &[
        "维吾尔自治区",
        "壮族自治区",
        "回族自治区",
        "特别行政区",
        "自治区",
        "省",
        "市",
    ];
    for prov in PROVINCES {
        if let Some(rest) = name.strip_prefix(prov) {
            let rest = rest.trim();
            for suffix in PROVINCE_SUFFIXES {
                if let Some(after) = rest.strip_prefix(suffix) {
                    let after = after.trim();
                    if after.is_empty() {
                        return (*prov).to_string();
                    }
                    return after.to_string();
                }
            }
            if rest.is_empty() {
                return (*prov).to_string();
            }
            return rest.to_string();
        }
    }
    if name.is_empty() {
        "本地".to_string()
    } else {
        name.to_string()
    }
}

fn value_lat_lon(v: &Value) -> Option<(f64, f64)> {
    let lat = v.get("latitude").and_then(Value::as_f64)?;
    let lon = v.get("longitude").and_then(Value::as_f64)?;
    is_valid_geo_coords(lat, lon).then_some((lat, lon))
}

fn json_city_field(v: &Value) -> String {
    v.get("city")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("本地")
        .to_string()
}

fn parse_uapis_geo(v: &Value) -> Option<(String, f64, f64)> {
    let (lat, lon) = value_lat_lon(v)?;
    let region = v.get("region").and_then(Value::as_str).unwrap_or("");
    let city = parse_uapis_region_city(region);
    // 只给了国家/内网占位（退化为「本地」）时不采用该源，继续降级尝试后续源
    if city == "本地" {
        return None;
    }
    Some((city, lat, lon))
}

fn parse_ipwho_geo(v: &Value) -> Option<(String, f64, f64)> {
    if !v.get("success").and_then(Value::as_bool).unwrap_or(true) {
        return None;
    }
    let (lat, lon) = value_lat_lon(v)?;
    Some((json_city_field(v), lat, lon))
}

fn parse_ipinfo_geo(v: &Value) -> Option<(String, f64, f64)> {
    let loc = v.get("loc").and_then(Value::as_str)?;
    let mut parts = loc.split(',');
    let lat = parts.next()?.trim().parse::<f64>().ok()?;
    let lon = parts.next()?.trim().parse::<f64>().ok()?;
    if !is_valid_geo_coords(lat, lon) {
        return None;
    }
    Some((json_city_field(v), lat, lon))
}

fn parse_ip_sb_geo(v: &Value) -> Option<(String, f64, f64)> {
    let (lat, lon) = value_lat_lon(v)?;
    Some((json_city_field(v), lat, lon))
}

fn detect_location_by_ip(cancel: &AtomicBool, deadline: Instant) -> Option<(String, f64, f64)> {
    let headers = format!("User-Agent: {USER_AGENT}\r\nAccept: application/json\r\n");
    let cap = || deadline.min(Instant::now() + IP_SOURCE_CAP);
    let sources: [(&str, &str, fn(&Value) -> Option<(String, f64, f64)>); 4] = [
        ("uapis.cn", "/api/v1/network/myip", parse_uapis_geo),
        ("ipwho.is", "/", parse_ipwho_geo),
        ("ipinfo.io", "/json", parse_ipinfo_geo),
        ("api.ip.sb", "/geoip", parse_ip_sb_geo),
    ];
    for (host, path, parse) in sources {
        let Some((200, body)) = http_get(host, path, &headers, cancel, cap()) else {
            continue;
        };
        let Ok(v) = serde_json::from_slice::<Value>(&body) else {
            continue;
        };
        let Some((raw_city, lat, lon)) = parse(&v) else {
            continue;
        };
        let city = localize_city_name_zh(&raw_city, cancel, deadline).unwrap_or(raw_city);
        logger::info(
            "WEATHER",
            &format!("IP geo ({}): {} ({:.2}, {:.2})", host, city, lat, lon),
        );
        return Some((city, lat, lon));
    }
    None
}

fn localize_city_name_zh(raw: &str, cancel: &AtomicBool, deadline: Instant) -> Option<String> {
    if raw.trim().is_empty() || raw.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) {
        return Some(raw.trim().to_string());
    }
    // 两次地理编码各自限制在独立的 2 秒预算内，避免单个慢源耗尽定位预算、饿死后续请求
    let nomi_deadline = deadline.min(Instant::now() + LOCALIZE_STEP_CAP);
    if let Ok(list) = search_nominatim_cities(raw, cancel, nomi_deadline) {
        if let Some(first) = list.into_iter().next() {
            return Some(first.name);
        }
    }
    let om_deadline = deadline.min(Instant::now() + LOCALIZE_STEP_CAP);
    let list = search_open_meteo_cities(raw, cancel, om_deadline).ok()?;
    list.into_iter().next().map(|c| c.name)
}

fn search_nominatim_cities(
    query: &str,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<Vec<WeatherCityCandidate>, String> {
    let path = format!(
        "/search?q={}&format=json&addressdetails=1&limit=8&accept-language=zh-CN",
        url_encode(query)
    );
    let headers = concat!(
        "User-Agent: Wacisland/",
        env!("CARGO_PKG_VERSION"),
        " (Windows)\r\nAccept: application/json\r\nAccept-Language: zh-CN,zh;q=0.9\r\n"
    );
    let (status, body) = http_get(
        "nominatim.openstreetmap.org",
        &path,
        headers,
        cancel,
        deadline,
    )
    .ok_or_else(|| "城市检索请求超时或网络不可达".to_string())?;
    if status != 200 {
        return Err(format!("城市检索失败（HTTP {}）", status));
    }
    parse_nominatim_candidates(&body)
}

fn parse_nominatim_candidates(body: &[u8]) -> Result<Vec<WeatherCityCandidate>, String> {
    let v: Value = serde_json::from_slice(body).map_err(|_| "城市数据解析失败".to_string())?;
    let Some(arr) = v.as_array() else {
        return Ok(Vec::new());
    };

    let mut ranked: Vec<(u8, WeatherCityCandidate)> = Vec::new();
    for item in arr {
        let lat = item
            .get("lat")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<f64>().ok())
            .or_else(|| item.get("lat").and_then(Value::as_f64));
        let lon = item
            .get("lon")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<f64>().ok())
            .or_else(|| item.get("lon").and_then(Value::as_f64));
        let (Some(lat), Some(lon)) = (lat, lon) else {
            continue;
        };

        let name = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                item.get("display_name")
                    .and_then(Value::as_str)
                    .and_then(|s| s.split(',').next())
                    .map(str::trim)
            })
            .unwrap_or("");
        if name.is_empty() {
            continue;
        }

        let mut parts: Vec<&str> = Vec::new();
        if let Some(addr) = item.get("address").and_then(Value::as_object) {
            for key in [
                "county",
                "city_district",
                "city",
                "municipality",
                "state",
                "province",
                "region",
                "country",
            ] {
                if let Some(val) = addr.get(key).and_then(Value::as_str).map(str::trim) {
                    if !val.is_empty()
                        && val != name
                        && !val.chars().all(|c| c.is_ascii_digit())
                        && !parts.contains(&val)
                    {
                        parts.push(val);
                    }
                }
            }
        }
        let subtitle = if parts.is_empty() {
            format!("{:.2}, {:.2}", lat, lon)
        } else {
            parts.join(" · ")
        };

        if ranked
            .iter()
            .any(|(_, c)| c.name == name && c.subtitle == subtitle)
        {
            continue;
        }

        let addr_type = item.get("addresstype").and_then(Value::as_str).unwrap_or("");
        let rank = match addr_type {
            "city" | "municipality" | "state" | "province" => 0,
            "county" | "city_district" | "district" => 1,
            "town" | "suburb" | "borough" => 2,
            "village" | "hamlet" => 3,
            _ => 4,
        };
        ranked.push((
            rank,
            WeatherCityCandidate {
                name: name.to_string(),
                subtitle,
                lat,
                lon,
                location_id: String::new(),
            },
        ));
    }

    ranked.sort_by_key(|(rank, _)| *rank);
    Ok(ranked.into_iter().take(5).map(|(_, c)| c).collect())
}

fn search_open_meteo_cities(
    query: &str,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<Vec<WeatherCityCandidate>, String> {
    let path = format!(
        "/v1/search?name={}&count=6&language=zh&format=json",
        url_encode(query)
    );
    let headers = format!("User-Agent: {USER_AGENT}\r\nAccept: application/json\r\n");
    let (status, body) = http_get(
        "geocoding-api.open-meteo.com",
        &path,
        &headers,
        cancel,
        deadline,
    )
    .ok_or_else(|| "城市检索请求超时或网络不可达".to_string())?;
    if status != 200 {
        return Err(format!("城市检索失败（HTTP {}）", status));
    }
    let v: Value = serde_json::from_slice(&body).map_err(|_| "城市数据解析失败".to_string())?;
    let mut out = Vec::new();
    if let Some(arr) = v.get("results").and_then(Value::as_array) {
        for item in arr.iter().take(5) {
            let Some(name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            let Some(lat) = item.get("latitude").and_then(Value::as_f64) else {
                continue;
            };
            let Some(lon) = item.get("longitude").and_then(Value::as_f64) else {
                continue;
            };
            let admin1 = item.get("admin1").and_then(Value::as_str).unwrap_or("");
            let country = item.get("country").and_then(Value::as_str).unwrap_or("");
            let subtitle = match (admin1.is_empty(), country.is_empty()) {
                (false, false) if admin1 != name => format!("{} · {}", admin1, country),
                (_, false) => country.to_string(),
                (false, true) => admin1.to_string(),
                (true, true) => format!("{:.2}, {:.2}", lat, lon),
            };
            out.push(WeatherCityCandidate {
                name: name.to_string(),
                subtitle,
                lat,
                lon,
                location_id: String::new(),
            });
        }
    }
    Ok(out)
}

fn search_qweather_cities(
    query: &str,
    host: &str,
    key: &str,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<Vec<WeatherCityCandidate>, String> {
    let path = format!("/geo/v2/city/lookup?location={}&number=5", url_encode(query));
    let headers =
        format!("User-Agent: {USER_AGENT}\r\nX-QW-Api-Key: {key}\r\nAccept: application/json\r\n");
    let (status, body) = http_get(host, &path, &headers, cancel, deadline)
        .ok_or_else(|| "和风城市检索超时".to_string())?;
    if status != 200 {
        return Err(format!("和风城市检索失败（HTTP {}）", status));
    }
    let v: Value =
        serde_json::from_slice(&body).map_err(|_| "和风城市数据解析失败".to_string())?;
    let mut out = Vec::new();
    if let Some(arr) = v.get("location").and_then(Value::as_array) {
        for item in arr.iter().take(5) {
            let Some(name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            let lat = item
                .get("lat")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0);
            let lon = item
                .get("lon")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0);
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let adm1 = item.get("adm1").and_then(Value::as_str).unwrap_or("");
            let country = item.get("country").and_then(Value::as_str).unwrap_or("");
            let subtitle = if !adm1.is_empty() && adm1 != name {
                format!("{} · {}", adm1, country)
            } else {
                country.to_string()
            };
            out.push(WeatherCityCandidate {
                name: name.to_string(),
                subtitle,
                lat,
                lon,
                location_id: id,
            });
        }
    }
    Ok(out)
}

fn search_owm_cities(
    query: &str,
    key: &str,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<Vec<WeatherCityCandidate>, String> {
    let path = format!(
        "/geo/1.0/direct?q={}&limit=5&appid={}",
        url_encode(query),
        url_encode(key)
    );
    let headers = format!("User-Agent: {USER_AGENT}\r\nAccept: application/json\r\n");
    let (status, body) = http_get("api.openweathermap.org", &path, &headers, cancel, deadline)
        .ok_or_else(|| "OpenWeatherMap 城市检索超时".to_string())?;
    if status != 200 {
        return Err(format!("OpenWeatherMap 城市检索失败（HTTP {}）", status));
    }
    let v: Value = serde_json::from_slice(&body).map_err(|_| "城市数据解析失败".to_string())?;
    let mut out = Vec::new();
    if let Some(arr) = v.as_array() {
        for item in arr.iter().take(5) {
            let name = item
                .get("local_names")
                .and_then(|ln| ln.get("zh"))
                .and_then(Value::as_str)
                .or_else(|| item.get("name").and_then(Value::as_str))
                .unwrap_or("");
            if name.is_empty() {
                continue;
            }
            let Some(lat) = item.get("lat").and_then(Value::as_f64) else {
                continue;
            };
            let Some(lon) = item.get("lon").and_then(Value::as_f64) else {
                continue;
            };
            let state = item.get("state").and_then(Value::as_str).unwrap_or("");
            let country = item.get("country").and_then(Value::as_str).unwrap_or("");
            let subtitle = if !state.is_empty() {
                format!("{} · {}", state, country)
            } else {
                country.to_string()
            };
            out.push(WeatherCityCandidate {
                name: name.to_string(),
                subtitle,
                lat,
                lon,
                location_id: String::new(),
            });
        }
    }
    Ok(out)
}

fn fetch_open_meteo(
    city: &str,
    lat: f64,
    lon: f64,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<WeatherData, String> {
    let path = format!(
        "/v1/forecast?latitude={:.4}&longitude={:.4}&current=temperature_2m,relative_humidity_2m,apparent_temperature,is_day,weather_code,wind_speed_10m,wind_direction_10m,surface_pressure&hourly=temperature_2m,weather_code,is_day,wind_speed_10m&daily=weather_code,temperature_2m_max,temperature_2m_min,sunrise,sunset&past_hours=2&forecast_days=5&timezone=auto",
        lat, lon
    );
    let headers = format!("User-Agent: {USER_AGENT}\r\nAccept: application/json\r\n");
    let (status, body) = http_get("api.open-meteo.com", &path, &headers, cancel, deadline)
        .ok_or_else(|| "Open-Meteo 请求超时".to_string())?;
    if status != 200 {
        return Err(format!("Open-Meteo 返回 HTTP {}", status));
    }
    let v: Value =
        serde_json::from_slice(&body).map_err(|_| "Open-Meteo JSON 解析失败".to_string())?;
    let cur = v
        .get("current")
        .ok_or_else(|| "Open-Meteo 缺少 current 字段".to_string())?;
    let temp = cur
        .get("temperature_2m")
        .and_then(Value::as_f64)
        .unwrap_or(0.0) as f32;
    let feels = cur
        .get("apparent_temperature")
        .and_then(Value::as_f64)
        .unwrap_or(temp as f64) as f32;
    let humidity = cur
        .get("relative_humidity_2m")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .clamp(0.0, 100.0) as u8;
    let wind = cur
        .get("wind_speed_10m")
        .and_then(Value::as_f64)
        .unwrap_or(0.0) as f32;
    let wind_dir_deg = parse_wind_deg(cur.get("wind_direction_10m"), false);
    let wind_dir = wind_dir_deg.map(|d| degrees_to_wind_dir_zh(d).to_string()).unwrap_or_default();
    let pressure_hpa = cur
        .get("surface_pressure")
        .and_then(Value::as_f64)
        .map(|p| p as f32);
    let code = cur.get("weather_code").and_then(Value::as_u64).unwrap_or(0) as u32;
    let is_day = cur.get("is_day").and_then(Value::as_u64).unwrap_or(1) != 0;
    let (cond, icon) = wmo_code_to_zh_and_icon(code, is_day);

    let temp_max_c = v
        .get("daily")
        .and_then(|d| d.get("temperature_2m_max"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_f64)
        .map(|x| x as f32);
    let temp_min_c = v
        .get("daily")
        .and_then(|d| d.get("temperature_2m_min"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_f64)
        .map(|x| x as f32);

    let utc_offset_secs = v.get("utc_offset_seconds").and_then(Value::as_i64).map(|x| x as i32);
    let dm = |k: &str| v.get("daily")?.get(k)?.as_array()?.first()?.as_str().and_then(parse_iso_local_mins);
    let (mut raw_sr, mut raw_ss) = (dm("sunrise"), dm("sunset"));
    if let (Some(a), Some(b)) = (raw_sr, raw_ss) {
        if (a - b).abs() < 0.5 {
            raw_sr = None;
            raw_ss = None;
        }
    }
    let (sunrise_mins, sunset_mins) = resolve_sun_times(lat, lon, utc_offset_secs, raw_sr, raw_ss);

    let cur_time = cur.get("time").and_then(Value::as_str).unwrap_or("");
    let cur_scene = crate::weather_vfx::WeatherScene::from_weather_data(icon, cond, is_day, wind);
    let (hourly, resolved_prev_scene) = parse_open_meteo_hourly(&v, cur_time, cur_scene);

    let mut daily = Vec::with_capacity(5);
    if let Some(d_obj) = v.get("daily") {
        if let (Some(dates), Some(maxs), Some(mins), Some(codes)) = (
            d_obj.get("time").and_then(Value::as_array),
            d_obj.get("temperature_2m_max").and_then(Value::as_array),
            d_obj.get("temperature_2m_min").and_then(Value::as_array),
            d_obj.get("weather_code").and_then(Value::as_array),
        ) {
            let n = dates.len().min(maxs.len()).min(mins.len()).min(codes.len()).min(5);
            for i in 0..n {
                let Some(ds) = dates[i].as_str() else { continue };
                let (Some(hi), Some(lo)) = (maxs[i].as_f64(), mins[i].as_f64()) else { continue };
                let dc = codes[i].as_u64().unwrap_or(0) as u32;
                let (_, d_icon) = wmo_code_to_zh_and_icon(dc, true);
                let day_label = match i {
                    0 => "今天".to_string(),
                    1 => "明天".to_string(),
                    _ => weekday_label_from_ymd(ds),
                };
                daily.push(DailyForecast {
                    day_label,
                    temp_max_c: hi as f32,
                    temp_min_c: lo as f32,
                    icon: d_icon,
                });
            }
        }
    }

    logger::info(
        "WEATHER",
        &format!(
            "Open-Meteo updated: {} {} {:.0}°C (hum={}%, hourly={}, daily={})",
            city,
            cond,
            temp,
            humidity,
            hourly.len(),
            daily.len()
        ),
    );
    Ok(WeatherData {
        valid: true,
        city: city.to_string(),
        condition: cond.to_string(),
        icon,
        is_day,
        temp_c: temp,
        feels_like_c: feels,
        humidity,
        wind_kmh: wind,
        wind_dir,
        wind_dir_deg,
        temp_max_c,
        temp_min_c,
        pressure_hpa,
        hourly,
        daily,
        status_note: format_updated_status_note(city, cond, temp),
        sunrise_mins,
        sunset_mins,
        utc_offset_secs,
        prev_hour_scene: resolved_prev_scene,
        ..Default::default()
    })
}

#[allow(clippy::too_many_arguments)]
fn fetch_qweather(
    city: &str,
    lat: f64,
    lon: f64,
    loc_id: &str,
    host: &str,
    key: &str,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<WeatherData, String> {
    let loc_param = if !loc_id.is_empty() {
        url_encode(loc_id)
    } else {
        format!("{:.2},{:.2}", lon, lat)
    };
    let path = format!("/v7/weather/now?location={}", loc_param);
    let headers = format!(
        "User-Agent: {USER_AGENT}\r\nX-QW-Api-Key: {key}\r\nAccept: application/json\r\n"
    );
    let (status, body) = http_get(host, &path, &headers, cancel, deadline)
        .ok_or_else(|| "和风天气请求超时，请检查 API Host 与网络".to_string())?;
    if status != 200 {
        return Err(format!("和风天气返回 HTTP {}，请核对 Host/Key", status));
    }
    let v: Value =
        serde_json::from_slice(&body).map_err(|_| "和风天气 JSON 解析失败".to_string())?;
    let api_code = v.get("code").and_then(Value::as_str).unwrap_or("");
    if api_code != "200" {
        return Err(format!("和风天气鉴权或参数异常（code={}）", api_code));
    }
    let now = v
        .get("now")
        .ok_or_else(|| "和风天气缺少 now 字段".to_string())?;
    let temp = now
        .get("temp")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<f32>().ok())
        .unwrap_or(0.0);
    let feels = now
        .get("feelsLike")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<f32>().ok())
        .unwrap_or(temp);
    let humidity = now
        .get("humidity")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<u8>().ok())
        .unwrap_or(0);
    let wind = now
        .get("windSpeed")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<f32>().ok())
        .unwrap_or(0.0);
    let text = now.get("text").and_then(Value::as_str).unwrap_or("晴");
    let wind_dir = now.get("windDir").and_then(Value::as_str).unwrap_or("").to_string();
    let wind_dir_deg = parse_wind_deg(now.get("wind360"), true);
    let pressure_hpa = now
        .get("pressure")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<f32>().ok());
    let visibility_km = now
        .get("vis")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<f32>().ok());
    let is_day = match now.get("icon").and_then(Value::as_str) {
        Some(code) if matches!(code, "150" | "151" | "152" | "153" | "350" | "351" | "456" | "457") => false,
        Some(_) => true,
        None => local_is_day_fallback(),
    };
    let icon = zh_condition_to_icon(text, is_day);

    // 優先自和風 obsTime / updateTime 解析真實時區偏移，失敗才退回經度估算
    let utc_offset_secs = [now.get("obsTime"), v.get("updateTime")].into_iter().flatten()
        .filter_map(Value::as_str).find_map(parse_iso_tz_offset_secs)
        .or_else(|| Some(lon_to_tz_secs(lon)));
    let (sunrise_mins, sunset_mins) = resolve_sun_times(lat, lon, utc_offset_secs, None, None);

    Ok(WeatherData {
        valid: true,
        city: city.to_string(),
        condition: text.to_string(),
        icon,
        is_day,
        temp_c: temp,
        feels_like_c: feels,
        humidity,
        wind_kmh: wind,
        wind_dir,
        wind_dir_deg,
        pressure_hpa,
        visibility_km,
        status_note: format_updated_status_note(city, text, temp),
        sunrise_mins,
        sunset_mins,
        utc_offset_secs,
        ..Default::default()
    })
}

fn fetch_openweathermap(
    city: &str,
    lat: f64,
    lon: f64,
    key: &str,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<WeatherData, String> {
    let path = format!(
        "/data/2.5/weather?lat={:.4}&lon={:.4}&appid={}&units=metric&lang=zh_cn",
        lat,
        lon,
        url_encode(key)
    );
    let headers = format!("User-Agent: {USER_AGENT}\r\nAccept: application/json\r\n");
    let (status, body) = http_get("api.openweathermap.org", &path, &headers, cancel, deadline)
        .ok_or_else(|| "OpenWeatherMap 请求超时".to_string())?;
    if status != 200 {
        return Err(format!("OpenWeatherMap 返回 HTTP {}，请核对 Key", status));
    }
    let v: Value =
        serde_json::from_slice(&body).map_err(|_| "OpenWeatherMap JSON 解析失败".to_string())?;
    let main = v
        .get("main")
        .ok_or_else(|| "OpenWeatherMap 缺少 main 字段".to_string())?;
    let temp = main.get("temp").and_then(Value::as_f64).unwrap_or(0.0) as f32;
    let feels = main
        .get("feels_like")
        .and_then(Value::as_f64)
        .unwrap_or(temp as f64) as f32;
    let humidity = main
        .get("humidity")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(100) as u8;
    let wind = (v
        .get("wind")
        .and_then(|w| w.get("speed"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        * 3.6) as f32;
    let wind_dir_deg = parse_wind_deg(v.get("wind").and_then(|w| w.get("deg")), false);
    let wind_dir = wind_dir_deg.map(|d| degrees_to_wind_dir_zh(d).to_string()).unwrap_or_default();
    let temp_max_c = main.get("temp_max").and_then(Value::as_f64).map(|x| x as f32);
    let temp_min_c = main.get("temp_min").and_then(Value::as_f64).map(|x| x as f32);
    let pressure_hpa = main.get("pressure").and_then(Value::as_f64).map(|x| x as f32);
    let visibility_km = v
        .get("visibility")
        .and_then(Value::as_f64)
        .map(|m| (m / 1000.0) as f32);
    let cond = v
        .get("weather")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|w| w.get("description"))
        .and_then(Value::as_str)
        .unwrap_or("晴");
    let owm_icon = v
        .get("weather")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|w| w.get("icon"))
        .and_then(Value::as_str);
    let is_day = match owm_icon {
        Some(code) if code.ends_with('n') => false,
        Some(code) if code.ends_with('d') => true,
        _ => local_is_day_fallback(),
    };
    let icon = zh_condition_to_icon(cond, is_day);

    let tz_sun = v.get("timezone").and_then(Value::as_i64).map(|x| x as i32)
        .unwrap_or_else(|| lon_to_tz_secs(lon));
    let utc_offset_secs = Some(tz_sun);
    let sm = |k: &str| v.get("sys")?.get(k)?.as_i64().filter(|&u| u > 0).map(|u| unix_to_local_mins(u, tz_sun));
    let (sunrise_mins, sunset_mins) = resolve_sun_times(lat, lon, utc_offset_secs, sm("sunrise"), sm("sunset"));

    Ok(WeatherData {
        valid: true,
        city: city.to_string(),
        condition: cond.to_string(),
        icon,
        is_day,
        temp_c: temp,
        feels_like_c: feels,
        humidity,
        wind_kmh: wind,
        wind_dir,
        wind_dir_deg,
        temp_max_c,
        temp_min_c,
        pressure_hpa,
        visibility_km,
        status_note: format_updated_status_note(city, cond, temp),
        sunrise_mins,
        sunset_mins,
        utc_offset_secs,
        ..Default::default()
    })
}

fn format_updated_status_note(city: &str, cond: &str, temp_c: f32) -> String {
    if crate::i18n::is_english() {
        format!("Updated · {} {} {:.0}°C", city, crate::i18n::tr(cond), temp_c.round())
    } else {
        format!("已更新 · {} {} {:.0}°C", city, cond, temp_c.round())
    }
}

fn weekday_label_from_ymd(ymd: &str) -> String {
    let mut parts = ymd.split('-');
    let (Some(y), Some(m), Some(d)) = (
        parts.next().and_then(|s| s.parse::<i32>().ok()),
        parts.next().and_then(|s| s.parse::<i32>().ok()),
        parts.next().and_then(|s| s.parse::<i32>().ok()),
    ) else {
        return ymd.to_string();
    };
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let mut yy = y;
    if m < 3 {
        yy -= 1;
    }
    let idx = ((yy + yy / 4 - yy / 100 + yy / 400 + T[(m - 1).clamp(0, 11) as usize] + d) % 7 + 7)
        % 7;
    const LABELS: [&str; 7] = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"];
    LABELS[idx as usize].to_string()
}

fn degrees_to_wind_dir_zh(deg: f32) -> &'static str {
    let d = deg.rem_euclid(360.0);
    match ((d + 22.5) / 45.0) as u32 % 8 {
        0 => "北风",
        1 => "东北风",
        2 => "东风",
        3 => "东南风",
        4 => "南风",
        5 => "西南风",
        6 => "西风",
        _ => "西北风",
    }
}

pub fn wmo_code_to_zh_and_icon(code: u32, is_day: bool) -> (&'static str, WeatherIcon) {
    match code {
        0 => (
            "晴",
            if is_day {
                WeatherIcon::ClearDay
            } else {
                WeatherIcon::ClearNight
            },
        ),
        1 | 2 => ("多云", WeatherIcon::PartlyCloudy),
        3 => ("阴", WeatherIcon::Cloudy),
        45 | 48 => ("雾", WeatherIcon::Fog),
        51 | 53 | 55 => ("毛毛雨", WeatherIcon::Rain),
        56 | 57 => ("冻雨", WeatherIcon::Rain),
        61 | 80 => ("小雨", WeatherIcon::Rain),
        63 | 81 => ("中雨", WeatherIcon::Rain),
        65 | 82 => ("大雨", WeatherIcon::Rain),
        66 | 67 => ("冻雨", WeatherIcon::Rain),
        71 | 77 | 85 => ("小雪", WeatherIcon::Snow),
        73 => ("中雪", WeatherIcon::Snow),
        75 | 86 => ("大雪", WeatherIcon::Snow),
        95 => ("雷阵雨", WeatherIcon::Storm),
        96 | 99 => ("雷阵雨夹冰雹", WeatherIcon::Storm),
        _ => ("多云", WeatherIcon::PartlyCloudy),
    }
}

fn local_is_day_fallback() -> bool {
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    (6..18).contains(&st.wHour)
}

fn zh_condition_to_icon(text: &str, is_day: bool) -> WeatherIcon {
    if text.contains('雷') {
        WeatherIcon::Storm
    } else if text.contains('雪') || text.contains('雹') {
        WeatherIcon::Snow
    } else if text.contains('雨') {
        WeatherIcon::Rain
    } else if text.contains('雾') || text.contains('霾') || text.contains('沙') || text.contains('尘') {
        WeatherIcon::Fog
    } else if text.contains('阴') || crate::weather_vfx::is_windy_condition(text) {
        WeatherIcon::Cloudy
    } else if text.contains('云') {
        WeatherIcon::PartlyCloudy
    } else if is_day {
        WeatherIcon::ClearDay
    } else {
        WeatherIcon::ClearNight
    }
}

fn parse_wind_deg(val: Option<&Value>, bounded: bool) -> Option<f32> {
    let d = val.and_then(|v| v.as_f64().map(|x| x as f32).or_else(|| v.as_str()?.trim().parse::<f32>().ok()))?;
    (d.is_finite() && (!bounded || (0.0..=360.0).contains(&d))).then(|| d.rem_euclid(360.0))
}

/// 解析 Open-Meteo `hourly`：產出未來 5 筆逐時預報並以各小時真實風速推算前一時段天氣場景。
fn parse_open_meteo_hourly(v: &Value, cur_time: &str, cur_scene: crate::weather_vfx::WeatherScene) -> (Vec<HourlyForecast>, Option<crate::weather_vfx::WeatherScene>) {
    let (mut prev1, mut prev2, mut hourly) = (None, None, Vec::with_capacity(5));
    if let Some(h) = v.get("hourly") {
        if let (Some(ts_a), Some(tp_a), Some(cd_a)) = (h.get("time").and_then(Value::as_array), h.get("temperature_2m").and_then(Value::as_array), h.get("weather_code").and_then(Value::as_array)) {
            let (dy_a, wd_a) = (h.get("is_day").and_then(Value::as_array), h.get("wind_speed_10m").and_then(Value::as_array));
            for i in 0..ts_a.len().min(tp_a.len()).min(cd_a.len()) {
                let Some(ts) = ts_a[i].as_str() else { continue };
                let Some(code) = cd_a[i].as_u64() else { continue };
                let hd = dy_a.and_then(|a| a.get(i)).and_then(Value::as_u64).unwrap_or(1) != 0;
                let (hc, hi) = wmo_code_to_zh_and_icon(code as u32, hd);
                if !cur_time.is_empty() && ts < cur_time {
                    let hw = wd_a.and_then(|a| a.get(i)).and_then(Value::as_f64).filter(|x| x.is_finite()).map(|x| x as f32).unwrap_or(0.0);
                    prev2 = prev1;
                    prev1 = Some(crate::weather_vfx::WeatherScene::from_weather_data(hi, hc, hd, hw));
                    continue;
                }
                if !cur_time.is_empty() && ts <= cur_time { continue; }
                let Some(ht) = tp_a[i].as_f64() else { continue };
                let hour_label = ts.split('T').nth(1).and_then(|t| t.split(':').next()).map(|hh| format!("{hh}:00")).unwrap_or_else(|| ts.to_string());
                hourly.push(HourlyForecast { hour_label, temp_c: ht as f32, icon: hi });
                if hourly.len() >= 5 { break; }
            }
        }
    }
    (hourly, prev1.filter(|&s| s != cur_scene).or_else(|| prev2.filter(|&s| s != cur_scene)))
}

fn parse_iso_local_mins(iso: &str) -> Option<f32> {
    let mut p = iso.split('T').nth(1)?.split(':');
    let hh = p.next()?.parse::<u32>().ok()?;
    let mm = p.next()?.get(..2).unwrap_or("0").parse::<u32>().ok()?;
    (hh < 24 && mm < 60).then_some((hh * 60 + mm) as f32)
}

/// 解析 ISO-8601 時間尾端時區偏移（如 `+08:00`、`+05:30`、`-04:00`、`Z`、`+0900`）為秒數。
fn parse_iso_tz_offset_secs(iso: &str) -> Option<i32> {
    let tp = iso.split(['T', 't']).nth(1)?.trim();
    if tp.ends_with(['Z', 'z']) { return Some(0); }
    let idx = tp.rfind(['+', '-'])?;
    let rest = &tp[idx + 1..];
    if !rest.is_ascii() { return None; }
    let (hs, ms) = rest.split_once(':').or_else(|| match rest.len() { 4 => Some((&rest[..2], &rest[2..4])), 2 => Some((rest, "00")), _ => None })?;
    if hs.is_empty() || hs.len() > 2 || ms.len() != 2 { return None; }
    let (hh, mm): (i32, i32) = (hs.parse().ok()?, ms.parse().ok()?);
    let total = hh * 3600 + mm * 60;
    (hh <= 14 && mm < 60 && total <= 14 * 3600).then_some(if tp.as_bytes()[idx] == b'-' { -total } else { total })
}

#[inline] fn lon_to_tz_secs(lon: f64) -> i32 { (lon / 15.0).round() as i32 * 3600 }
#[inline] fn unix_to_local_mins(unix_secs: i64, tz_offset_secs: i32) -> f32 { ((unix_secs + tz_offset_secs as i64).rem_euclid(86_400) as f32) / 60.0 }

fn resolve_sun_times(lat: f64, lon: f64, tz: Option<i32>, sr: Option<f32>, ss: Option<f32>) -> (Option<f32>, Option<f32>) {
    if sr.is_some() && ss.is_some() { return (sr, ss); }
    let (esr, ess) = estimate_sun_times_mins(lat, lon, tz);
    (sr.or(Some(esr)), ss.or(Some(ess)))
}

/// 由 Unix 天數（1970-01-01 = 0）以純整數演算法推算該公曆日之年積日（1..=366）。
fn doy_from_unix_days(days: i64) -> u16 {
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let (y, dm) = (yoe + era * 400, doe - (365 * yoe + yoe / 4 - yoe / 100));
    if dm >= 306 { (dm - 305) as u16 } else { (dm + 60 + i64::from(y % 4 == 0 && (y % 100 != 0 || y % 400 == 0))) as u16 }
}

fn estimate_sun_times_mins_at(lat_deg: f64, lon_deg: f64, utc_offset_secs: Option<i32>, unix_secs: i64) -> (f32, f32) {
    if lat_deg.abs() < 1e-4 && lon_deg.abs() < 1e-4 { return (360.0, 1080.0); }
    let tz_secs = utc_offset_secs.unwrap_or_else(|| lon_to_tz_secs(lon_deg));
    let doy = doy_from_unix_days((unix_secs + tz_secs as i64).div_euclid(86_400)) as f64;
    let g = (2.0 * std::f64::consts::PI / 365.0) * (doy - 1.0);
    let eq = 229.18 * (0.000075 + 0.001868 * g.cos() - 0.032077 * g.sin() - 0.014615 * (2.0 * g).cos() - 0.040849 * (2.0 * g).sin());
    let decl = 0.006918 - 0.399912 * g.cos() + 0.070257 * g.sin() - 0.006758 * (2.0 * g).cos() + 0.000907 * (2.0 * g).sin() - 0.002697 * (3.0 * g).cos() + 0.00148 * (3.0 * g).sin();
    let lat = lat_deg.clamp(-89.0, 89.0).to_radians();
    let cos_ha = (90.833_f64.to_radians().cos() / (lat.cos() * decl.cos())) - lat.tan() * decl.tan();
    if cos_ha <= -1.0 { return (0.0, 1440.0); }
    if cos_ha >= 1.0 { return (720.0, 720.0); }
    let (ha, noon) = (cos_ha.acos().to_degrees(), 720.0 - 4.0 * lon_deg - eq + tz_secs as f64 / 60.0);
    ((noon - 4.0 * ha).rem_euclid(1440.0) as f32, (noon + 4.0 * ha).rem_euclid(1440.0) as f32)
}

/// 依經緯度與目標城市當地年積日以 NOAA 簡化公式估算日出／日落當地分鐘數（零外部依賴）。
pub fn estimate_sun_times_mins(lat_deg: f64, lon_deg: f64, utc_offset_secs: Option<i32>) -> (f32, f32) {
    let unix_secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    estimate_sun_times_mins_at(lat_deg, lon_deg, utc_offset_secs, unix_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_weather_combinations_cleanly() {
        let data = WeatherData {
            valid: true,
            fetched_at: None,
            city: "上海".to_string(),
            condition: "晴".to_string(),
            icon: WeatherIcon::ClearDay,
            temp_c: 23.4,
            feels_like_c: 25.0,
            humidity: 58,
            wind_kmh: 12.2,
            ..Default::default()
        };
        assert_eq!(data.wind_dir_deg, None);
        assert_eq!(
            data.format_island_text(WeatherPrimaryLayout::IconTemp, WeatherExtraMetric::None),
            "23°"
        );
        assert_eq!(
            data.format_island_text(WeatherPrimaryLayout::CityTemp, WeatherExtraMetric::Humidity),
            "上海 23° · 58%"
        );
        assert_eq!(
            data.format_island_text(
                WeatherPrimaryLayout::CityCondTemp,
                WeatherExtraMetric::HumidityAndWind
            ),
            "上海 晴 23° · 58% 12km/h"
        );
    }

    #[test]
    fn maps_wmo_codes_to_chinese_conditions_and_icons() {
        assert_eq!(wmo_code_to_zh_and_icon(0, true), ("晴", WeatherIcon::ClearDay));
        assert_eq!(wmo_code_to_zh_and_icon(0, false), ("晴", WeatherIcon::ClearNight));
        assert_eq!(wmo_code_to_zh_and_icon(63, true), ("中雨", WeatherIcon::Rain));
        assert_eq!(wmo_code_to_zh_and_icon(95, true), ("雷阵雨", WeatherIcon::Storm));
        assert_eq!(wmo_code_to_zh_and_icon(96, true), ("雷阵雨夹冰雹", WeatherIcon::Storm));
        assert_eq!(zh_condition_to_icon("浮尘", true), WeatherIcon::Fog);
        assert_eq!(zh_condition_to_icon("大风", true), WeatherIcon::Cloudy);
        assert_eq!(zh_condition_to_icon("台风", true), WeatherIcon::Cloudy);
        assert_eq!(zh_condition_to_icon("晴间多云 微风", true), WeatherIcon::PartlyCloudy);
        assert_eq!(zh_condition_to_icon("微风", true), WeatherIcon::ClearDay);
    }

    #[test]
    fn parses_uapis_region_city_names() {
        assert_eq!(parse_uapis_region_city("中国广西南宁市"), "南宁市");
        assert_eq!(parse_uapis_region_city("中国广东省深圳市"), "深圳市");
        assert_eq!(parse_uapis_region_city("中国北京市"), "北京");
        assert_eq!(parse_uapis_region_city("中国 广东 中山"), "中山");
        assert_eq!(parse_uapis_region_city("中国新疆维吾尔自治区乌鲁木齐市"), "乌鲁木齐市");
        assert_eq!(parse_uapis_region_city("广西壮族自治区南宁市"), "南宁市");
        assert_eq!(parse_uapis_region_city("Los Angeles"), "Los Angeles");
        assert_eq!(parse_uapis_region_city("New York"), "New York");
        assert_eq!(parse_uapis_region_city("中国"), "本地");
        assert_eq!(parse_uapis_region_city("China"), "本地");
        assert_eq!(parse_uapis_region_city(""), "本地");
        assert_eq!(parse_uapis_region_city("内网IP"), "本地");
        assert_eq!(parse_uapis_region_city("局域网"), "本地");
        assert_eq!(parse_uapis_region_city("保留地址"), "本地");
        assert_eq!(parse_uapis_region_city("美国 加州 Los Angeles"), "Los Angeles");
        assert_eq!(
            parse_uapis_region_city("United States California Los Angeles"),
            "Los Angeles"
        );
    }

    #[test]
    fn validates_geo_coords() {
        assert!(is_valid_geo_coords(22.51, 113.42));
        assert!(!is_valid_geo_coords(0.0, 0.0));
        assert!(!is_valid_geo_coords(f64::NAN, 113.42));
        assert!(!is_valid_geo_coords(22.51, f64::INFINITY));
        assert!(!is_valid_geo_coords(91.0, 10.0));
        assert!(!is_valid_geo_coords(22.51, 181.0));
    }

    #[test]
    fn ip_geo_store_rejects_stale_generation_writes() {
        let mut store = IpGeoStore::default();
        let gen = store.generation;
        assert!(store.store("深圳", 22.5, 114.0, gen));
        assert_eq!(
            store.get(Instant::now()).map(|(c, _, _)| c),
            Some("深圳".to_string())
        );
        store.clear();
        assert!(store.get(Instant::now()).is_none());
        assert!(!store.store("旧位置", 1.0, 2.0, gen));
        assert!(store.get(Instant::now()).is_none());
        let new_gen = store.generation;
        assert!(store.store("新位置", 3.0, 4.0, new_gen));
        assert_eq!(
            store.get(Instant::now()).map(|(c, _, _)| c),
            Some("新位置".to_string())
        );
    }

    #[test]
    fn poll_needs_key_branch_clears_refresh_timers() {
        let mut svc = WeatherService::new();
        {
            let mut guard = svc.shared.lock().unwrap();
            guard.last_fetched_at = Some(Instant::now());
            guard.last_failed_at = Some(Instant::now());
        }
        let mut cfg = AppConfig::default();
        cfg.weather_widget_enabled = true;
        cfg.weather_provider = WeatherProvider::QWeather;
        cfg.weather_qweather_key.clear();
        svc.poll(&cfg);
        let guard = svc.shared.lock().unwrap();
        assert!(guard.last_fetched_at.is_none());
        assert!(guard.last_failed_at.is_none());
        assert!(guard.data.needs_key);
        assert_eq!(svc.last_config_sig, weather_config_sig(&cfg));
    }

    #[test]
    fn poll_defers_config_sig_update_while_in_flight() {
        let mut svc = WeatherService::new();
        svc.shared.lock().unwrap().in_flight = true;
        let mut cfg = AppConfig::default();
        cfg.weather_widget_enabled = true;
        cfg.weather_provider = WeatherProvider::OpenMeteo;
        svc.poll(&cfg);
        assert_eq!(svc.last_config_sig, 0);
        assert!(svc.shared.lock().unwrap().in_flight);
    }

    #[test]
    fn parses_nominatim_china_city_county_town_with_dedup_and_ranking() {
        let sample = r#"[
            {"name":"海口镇","lat":"30.48","lon":"116.95","addresstype":"town","address":{"town":"海口镇","city":"安庆市","state":"安徽省","country":"中国"}},
            {"name":"海口市","lat":"20.0462","lon":"110.1957","addresstype":"city","address":{"city":"海口市","state":"海南省","country":"中国"}},
            {"name":"海口市","lat":"20.0462","lon":"110.1957","addresstype":"city","address":{"city":"海口市","state":"海南省","country":"中国"}}
        ]"#;
        let list = parse_nominatim_candidates(sample.as_bytes()).expect("parse nominatim");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "海口市");
        assert_eq!(list[0].subtitle, "海南省 · 中国");
        assert_eq!(list[1].name, "海口镇");
    }

    #[test]
    fn parses_sun_tz_doy_and_open_meteo_hourly_wind() {
        assert_eq!(parse_iso_local_mins("2026-12-17T06:34"), Some(394.0));
        assert_eq!(parse_iso_local_mins("2026-12-17T17:12"), Some(1032.0));
        assert_eq!(parse_iso_local_mins("2026-12-17T24:00"), None);
        assert_eq!(parse_iso_local_mins("2026-12-17T12:60"), None);
        assert_eq!(parse_iso_local_mins("2026-12-17TNaN:00"), None);
        assert!((unix_to_local_mins(1734388440, 8 * 3600) - 394.0).abs() < 1.0);
        let (sr, ss) = estimate_sun_times_mins(24.80, 120.97, Some(8 * 3600));
        assert!((290.0..440.0).contains(&sr) && (1010.0..1160.0).contains(&ss) && ss > sr + 540.0);
        for (s, exp) in [
            ("2026-12-17T14:35+08:00", Some(8 * 3600)), ("2026-12-17T14:35+05:30", Some(5 * 3600 + 1800)),
            ("2026-12-17T02:35-04:00", Some(-4 * 3600)), ("2026-12-17T06:35:10Z", Some(0)),
            ("2026-12-17T14:35+0900", Some(9 * 3600)), ("2026-12-17T14:35", None), ("2026-12-17T14:35+25:00", None),
        ] { assert_eq!(parse_iso_tz_offset_secs(s), exp); }
        for (d, exp) in [(0, 1), (59, 60), (364, 365), (19_782, 60), (19_783, 61), (20_088, 366)] { assert_eq!(doy_from_unix_days(d), exp); }
        let utc_ts: i64 = 20_532 * 86_400 + 22 * 3600;
        assert_eq!(doy_from_unix_days((utc_ts + 12 * 3600).div_euclid(86_400)), doy_from_unix_days((utc_ts - 10 * 3600).div_euclid(86_400)) + 1);
        let ((sr0, _), (sr3, _)) = (estimate_sun_times_mins_at(50.0, 0.0, Some(0), utc_ts), estimate_sun_times_mins_at(50.0, 0.0, Some(3 * 3600), utc_ts));
        assert!(((sr3 - 180.0) - sr0).abs() > 0.5);

        let v1: Value = serde_json::from_str(r#"{"hourly":{"time":["2026-12-17T08:00","2026-12-17T09:00","2026-12-17T10:00","2026-12-17T11:00"],"temperature_2m":[18.0,19.0,20.0,21.0],"weather_code":[0,0,0,1],"is_day":[1,1,1,1],"wind_speed_10m":[44.0,6.5,48.0,20.0]}}"#).unwrap();
        let (h1, p1) = parse_open_meteo_hourly(&v1, "2026-12-17T10:00", crate::weather_vfx::WeatherScene::Windy);
        assert_eq!(p1, Some(crate::weather_vfx::WeatherScene::ClearDay));
        assert_eq!((h1.len(), h1[0].hour_label.as_str()), (1, "11:00"));
        let v2: Value = serde_json::from_str(r#"{"hourly":{"time":["2026-12-17T09:00","2026-12-17T10:00"],"temperature_2m":[19.0,20.0],"weather_code":[0,0],"is_day":[1,1],"wind_speed_10m":[42.0,8.0]}}"#).unwrap();
        assert_eq!(parse_open_meteo_hourly(&v2, "2026-12-17T10:00", crate::weather_vfx::WeatherScene::ClearDay).1, Some(crate::weather_vfx::WeatherScene::Windy));
        let v_null: Value = serde_json::from_str(r#"{"hourly":{"time":["2026-12-17T08:00","2026-12-17T09:00","2026-12-17T10:00"],"temperature_2m":[18.0,19.0,20.0],"weather_code":[61,null,61],"is_day":[1,1,1],"wind_speed_10m":[10.0,10.0,10.0]}}"#).unwrap();
        assert_eq!(parse_open_meteo_hourly(&v_null, "2026-12-17T10:00", crate::weather_vfx::WeatherScene::Rain).1, None);
        // 极地夏至／冬至估算日出日落（78°N）
        assert_eq!(estimate_sun_times_mins_at(78.0, 15.0, Some(3600), 20_260 * 86_400), (0.0, 1440.0));
        assert_eq!(estimate_sun_times_mins_at(78.0, 15.0, Some(3600), 20_443 * 86_400), (720.0, 720.0));
    }

    #[test]
    fn prev_hour_scene_expires_instead_of_refreshing_forever() {
        let t0 = Instant::now();
        let mut recorded_at = None;
        let mk = |icon, cond: &str| WeatherData {
            valid: true, city: "上海".into(), icon, condition: cond.into(), is_day: true, ..Default::default()
        };
        let rain = mk(WeatherIcon::Rain, "小雨");
        let mut sunny1 = mk(WeatherIcon::ClearDay, "晴");
        apply_prev_hour_scene(&rain, &mut sunny1, &mut recorded_at, t0);
        assert_eq!(sunny1.prev_hour_scene, Some(crate::weather_vfx::WeatherScene::Rain));
        assert_eq!(recorded_at, Some(t0));

        // 30 分钟后场景未变：仍在 45 分钟窗口内保留，但不得刷新 recorded_at
        let t1 = t0 + Duration::from_secs(1800);
        let mut sunny2 = sunny1.clone();
        sunny2.prev_hour_scene = None;
        apply_prev_hour_scene(&sunny1, &mut sunny2, &mut recorded_at, t1);
        assert_eq!(sunny2.prev_hour_scene, Some(crate::weather_vfx::WeatherScene::Rain));
        assert_eq!(recorded_at, Some(t0));

        // 再过 30 分钟（累计 60 分钟 >= 45 分钟）：旧场景必须过期归零
        let t2 = t0 + Duration::from_secs(3600);
        let mut sunny3 = sunny2.clone();
        sunny3.prev_hour_scene = None;
        apply_prev_hour_scene(&sunny2, &mut sunny3, &mut recorded_at, t2);
        assert_eq!(sunny3.prev_hour_scene, None);
        assert_eq!(recorded_at, None);
    }
}
