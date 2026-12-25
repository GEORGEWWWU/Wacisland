//! 獨立天氣特效模組（`src/weather_vfx`）：16 場景資料驅動色盤、物理環境與單調 `dt` 過渡核心。

pub mod d2d;
pub mod gpu;
use crate::weather::{WeatherData, WeatherIcon};

/// 動畫時間回繞週期（秒），避免長時間運行造成 `f32` 三角與雜訊精度劣化。
pub const TIME_WRAP_SECS: f32 = 3600.0;
#[inline] pub fn fold_anim_time(t: f32) -> f32 { if t.is_finite() { t.rem_euclid(TIME_WRAP_SECS) } else { 0.0 } }

/// 附着展开卡片与主横幅的接缝方位（用于连体液桥无缝过渡，避免中缝硬切）。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum WeatherSeam {
    #[default]
    None,
    /// 主横幅在上方，接缝位于天气卡片顶缘。
    Top,
    /// 主横幅在下方（底部停靠），接缝位于天气卡片底缘。
    Bottom,
}

impl WeatherSeam {
    #[inline]
    pub const fn sign(self) -> f32 {
        match self {
            Self::None => 0.0,
            Self::Top => 1.0,
            Self::Bottom => -1.0,
        }
    }
}

/// 全 16 種天氣視覺場景（原 9 場景＋霧霾／沙塵／暴雨／凍雨／冰雹／暴雪／大風 7 種細分場景）。
#[repr(usize)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WeatherScene {
    ClearDay = 0, ClearNight = 1, PartlyCloudyDay = 2, PartlyCloudyNight = 3,
    Cloudy = 4, Fog = 5, Rain = 6, Storm = 7, Snow = 8,
    Haze = 9, Sandstorm = 10, HeavyRain = 11, Sleet = 12,
    Hail = 13, Blizzard = 14, Windy = 15,
}

impl WeatherScene {
    pub const COUNT: usize = 16;
    #[inline] pub fn from_weather(icon: WeatherIcon, live_is_day: bool) -> Self {
        match (icon, resolve_weather_is_day(live_is_day, icon)) {
            (WeatherIcon::ClearDay, _) => Self::ClearDay, (WeatherIcon::ClearNight, _) => Self::ClearNight,
            (WeatherIcon::PartlyCloudy, true) => Self::PartlyCloudyDay, (WeatherIcon::PartlyCloudy, false) => Self::PartlyCloudyNight,
            (WeatherIcon::Cloudy, _) => Self::Cloudy, (WeatherIcon::Fog, _) => Self::Fog, (WeatherIcon::Rain, _) => Self::Rain, (WeatherIcon::Storm, _) => Self::Storm, (WeatherIcon::Snow, _) => Self::Snow,
        }
    }
    /// 結合圖示、完整氣象描述文字與風速分流全部 16 種天氣場景。
    pub fn from_weather_data(icon: WeatherIcon, c: &str, live_is_day: bool, wind_kmh: f32) -> Self {
        let has = |zh: &[&str], en: &[&str]| zh.iter().any(|k| c.contains(k)) || en.iter().any(|k| has_ascii_ci(c, k));
        if c.contains('雹') || has_ascii_ci(c, "hail") { return Self::Hail; }
        if has(&["冻雨", "凍雨", "雨夹雪", "雨夾雪", "冰粒"], &["sleet", "freezing rain"]) { return Self::Sleet; }
        if has(&["沙", "尘", "塵"], &["sand", "dust"]) { return Self::Sandstorm; }
        if c.contains('霾') || has_ascii_ci(c, "haze") || has_ascii_ci(c, "smog") { return Self::Haze; }
        if has(&["大雪", "暴雪", "风雪", "風雪", "吹雪"], &["blizzard", "heavy snow"]) { return Self::Blizzard; }
        if has(&["大雨", "暴雨", "强阵雨", "強陣雨", "倾盆"], &["heavy rain", "downpour"]) { return Self::HeavyRain; }
        if is_windy_condition(c) || (matches!(icon, WeatherIcon::ClearDay | WeatherIcon::ClearNight | WeatherIcon::PartlyCloudy | WeatherIcon::Cloudy) && wind_kmh >= 38.0) {
            return Self::Windy;
        }
        Self::from_weather(icon, live_is_day)
    }
    #[inline] pub fn from_data(w: &WeatherData) -> Self { Self::from_weather_data(w.icon, &w.condition, w.is_day, w.wind_kmh) }
    #[inline] pub const fn needs_moon(self) -> bool { matches!(self, Self::ClearNight | Self::PartlyCloudyNight) }
    #[inline] pub const fn is_precipitating_rain(self) -> bool { ps_group(self) == 3 }
    #[inline] pub const fn is_precipitating_snow(self) -> bool { ps_group(self) == 5 }
}

fn has_ascii_ci(haystack: &str, needle: &str) -> bool {
    let (h, n) = (haystack.as_bytes(), needle.as_bytes());
    !n.is_empty() && h.len() >= n.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}
pub(crate) fn is_windy_condition(c: &str) -> bool {
    ["台风", "颱風", "飓风", "颶風", "龙卷", "龍捲", "大风", "大風", "强风", "強風",
     "烈风", "烈風", "狂风", "狂風", "暴风", "暴風", "风暴", "風暴", "疾风", "疾風", "劲风", "勁風"]
        .iter().any(|k| c.contains(k))
        || ["typhoon", "hurricane", "gale", "windy", "squall"].iter().any(|k| has_ascii_ci(c, k))
}
#[inline] pub const fn ps_group(sc: WeatherScene) -> usize { [0, 0, 1, 1, 1, 6, 3, 3, 5, 6, 6, 3, 3, 4, 5, 2][sc as usize] }

/// 供 GPU 与 D2D 共用之实时气象物理环境快照（零堆分配）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WeatherEnv { pub is_day: bool, pub wind_vec: f32, pub temp_c: f32, pub has_thunder: bool }
impl Default for WeatherEnv { fn default() -> Self { Self { is_day: true, wind_vec: -0.844, temp_c: 18.0, has_thunder: false } } }
impl WeatherEnv {
    pub fn from_weather(w: &WeatherData) -> Self {
        let (is_day, wind_kmh, temp_c) = (resolve_weather_is_day(w.is_day, w.icon), if w.wind_kmh.is_finite() { w.wind_kmh.max(0.0) } else { 0.0 }, if w.temp_c.is_finite() { w.temp_c } else { 18.0 });
        // 風向 0..180°（北/東/東南）吹向左(-1)，180..360°（南/西/西北）吹向右(+1)；缺值回退解析中文風向
        let dir = if let Some(deg) = w.wind_dir_deg.filter(|d| d.is_finite()) { if deg.rem_euclid(360.0) < 180.0 { -1.0 } else { 1.0 } }
            else if w.wind_dir.contains('东') || w.wind_dir.contains('東') || has_ascii_ci(&w.wind_dir, "east") { -1.0 }
            else if w.wind_dir.contains('西') || w.wind_dir.contains('南') || has_ascii_ci(&w.wind_dir, "west") || has_ascii_ci(&w.wind_dir, "south") { 1.0 } else { -1.0 };
        let amp = (0.45 + (wind_kmh / 18.0).powf(0.82) * 0.55).clamp(0.45, 1.80);
        Self { is_day, wind_vec: dir * amp, temp_c, has_thunder: w.icon == WeatherIcon::Storm || w.condition.contains('雷') || has_ascii_ci(&w.condition, "thunder") }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)] pub struct SkyStop { pub top: [f32; 3], pub bot: [f32; 3], pub top_a: f32, pub bot_a: f32 }
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpuPalette {
    pub cloud_lo: [f32; 4], pub cloud_hi: [f32; 4], pub accent: [f32; 4], pub cloud_cfg: [f32; 4],
    pub glow_scale: f32,
}
const fn sk(top: [f32; 3], bot: [f32; 3], top_a: f32, bot_a: f32) -> SkyStop { SkyStop { top, bot, top_a, bot_a } }
const fn gp(glow_scale: f32, cloud_lo: [f32; 4], cloud_hi: [f32; 4], accent: [f32; 4], cloud_cfg: [f32; 4]) -> GpuPalette {
    GpuPalette { cloud_lo, cloud_hi, accent, cloud_cfg, glow_scale }
}

/// 16 場景背景天空漸層：`[0] = 淺色`, `[1] = 深色`。
const SKY_BACKDROPS: [[SkyStop; 2]; WeatherScene::COUNT] = [
    [sk([0.26,0.58,0.96],[0.54,0.78,0.99],0.28,0.18), sk([0.20,0.48,0.90],[0.40,0.66,0.96],0.38,0.24)], // 0 ClearDay
    [sk([0.18,0.26,0.52],[0.34,0.42,0.68],0.22,0.10), sk([0.08,0.14,0.34],[0.04,0.07,0.18],0.36,0.18)], // 1 ClearNight
    [sk([0.30,0.56,0.88],[0.56,0.72,0.90],0.22,0.12), sk([0.20,0.44,0.78],[0.34,0.52,0.76],0.30,0.16)], // 2 PartlyCloudyDay
    [sk([0.20,0.27,0.46],[0.34,0.41,0.58],0.22,0.11), sk([0.09,0.14,0.28],[0.05,0.08,0.17],0.34,0.18)], // 3 PartlyCloudyNight
    [sk([0.42,0.50,0.60],[0.58,0.65,0.74],0.20,0.10), sk([0.20,0.27,0.37],[0.13,0.18,0.26],0.30,0.16)], // 4 Cloudy
    [sk([0.56,0.63,0.70],[0.72,0.77,0.83],0.22,0.12), sk([0.34,0.41,0.50],[0.22,0.27,0.34],0.30,0.18)], // 5 Fog
    [sk([0.24,0.40,0.58],[0.40,0.52,0.66],0.20,0.10), sk([0.11,0.24,0.42],[0.06,0.13,0.24],0.32,0.16)], // 6 Rain
    [sk([0.20,0.28,0.46],[0.34,0.40,0.56],0.24,0.12), sk([0.10,0.15,0.30],[0.05,0.08,0.18],0.38,0.20)], // 7 Storm
    [sk([0.50,0.72,0.92],[0.74,0.86,0.97],0.22,0.12), sk([0.30,0.50,0.72],[0.18,0.30,0.46],0.30,0.16)], // 8 Snow
    [sk([0.62,0.56,0.44],[0.74,0.66,0.50],0.26,0.16), sk([0.42,0.36,0.26],[0.30,0.25,0.18],0.36,0.24)], // 9 Haze
    [sk([0.78,0.54,0.28],[0.64,0.40,0.18],0.30,0.18), sk([0.58,0.35,0.15],[0.38,0.22,0.09],0.42,0.28)], // 10 Sandstorm
    [sk([0.16,0.30,0.48],[0.28,0.40,0.54],0.26,0.14), sk([0.07,0.16,0.32],[0.03,0.08,0.18],0.40,0.22)], // 11 HeavyRain
    [sk([0.34,0.50,0.66],[0.54,0.66,0.78],0.24,0.14), sk([0.16,0.30,0.46],[0.11,0.20,0.33],0.36,0.22)], // 12 Sleet
    [sk([0.24,0.32,0.48],[0.40,0.46,0.60],0.26,0.14), sk([0.12,0.18,0.32],[0.07,0.11,0.22],0.40,0.22)], // 13 Hail
    [sk([0.44,0.66,0.88],[0.68,0.82,0.95],0.28,0.16), sk([0.24,0.44,0.68],[0.14,0.26,0.44],0.38,0.24)], // 14 Blizzard
    [sk([0.24,0.42,0.56],[0.42,0.56,0.66],0.26,0.14), sk([0.10,0.22,0.34],[0.06,0.13,0.22],0.40,0.22)], // 15 Windy
];

/// 16 場景 GPU 著色參數：`[0] = 淺色`, `[1] = 深色`（雪／暴雪以 `cloud_lo` 存天幕覆蓋色，`glow_scale` 存入 `extra_params.w`）。
const GPU_PALETTES: [[GpuPalette; 2]; WeatherScene::COUNT] = [
    [gp(0.66,[0.0;4],[0.0;4],[0.78,0.89,1.00,0.20],[0.0;4]),
     gp(0.82,[0.0;4],[0.0;4],[0.78,0.89,1.00,0.26],[0.0;4])],
    [gp(0.62,[0.0,0.0,0.0,0.14],[0.0;4],[0.32,0.48,0.88,0.26],[0.0;4]),
     gp(0.82,[0.0,0.0,0.0,0.22],[0.0;4],[0.32,0.48,0.88,0.42],[0.0;4])],
    [gp(0.78,[0.56,0.65,0.78,0.16],[0.99,1.00,1.00,0.24],[0.86,0.91,0.98,0.55],[0.048,0.088,0.36,0.42]),
     gp(1.00,[0.32,0.42,0.58,0.20],[0.95,0.98,1.00,0.32],[0.68,0.78,0.92,0.55],[0.048,0.088,0.36,0.42])],
    [gp(0.62,[0.28,0.35,0.48,0.18],[0.64,0.72,0.84,0.25],[0.36,0.43,0.56,0.18],[0.040,0.072,0.34,0.38]),
     gp(0.80,[0.11,0.16,0.26,0.24],[0.46,0.56,0.72,0.34],[0.16,0.22,0.34,0.30],[0.040,0.072,0.34,0.38])],
    [gp(0.72,[0.38,0.44,0.52,0.54],[0.72,0.78,0.85,0.26],[0.76,0.83,0.91,0.16],[0.036,0.062,0.24,0.28]),
     gp(1.00,[0.14,0.18,0.25,0.54],[0.54,0.61,0.70,0.36],[0.76,0.83,0.91,0.16],[0.036,0.062,0.24,0.28])],
    [gp(0.07,[0.86,0.90,0.94,0.30],[0.93,0.94,0.95,0.09],[0.90,0.94,0.98,0.06],[0.0;4]),
     gp(0.09,[0.68,0.75,0.83,0.40],[0.79,0.82,0.85,0.14],[0.90,0.94,0.98,0.09],[0.0;4])],
    [gp(0.0,[0.28,0.37,0.48,0.24],[0.52,0.62,0.74,0.46],[0.88,0.94,1.00,0.18],[0.0,0.062,0.0,0.28]),
     gp(0.0,[0.11,0.17,0.26,0.24],[0.32,0.42,0.56,0.56],[0.76,0.87,1.00,0.24],[0.0,0.062,0.0,0.28])],
    [gp(0.0,[0.22,0.27,0.38,0.34],[0.44,0.49,0.62,0.46],[0.88,0.94,1.00,0.18],[0.0,0.095,0.0,0.28]),
     gp(0.0,[0.08,0.11,0.19,0.34],[0.26,0.31,0.46,0.56],[0.76,0.87,1.00,0.24],[0.0,0.095,0.0,0.28])],
    [gp(0.0,[0.68,0.82,0.96,0.12],[0.97,0.99,1.00,0.18],[0.86,0.95,1.00,0.10],[0.036,0.0,0.34,0.0]),
     gp(0.0,[0.36,0.54,0.74,0.12],[0.90,0.96,1.00,0.24],[0.86,0.95,1.00,0.14],[0.036,0.0,0.34,0.0])],
    [gp(0.07,[0.74,0.67,0.50,0.28],[0.94,0.79,0.52,0.14],[0.96,0.85,0.60,0.13],[0.0;4]),
     gp(0.09,[0.52,0.45,0.31,0.38],[0.86,0.68,0.40,0.18],[0.94,0.82,0.54,0.16],[0.0;4])],
    [gp(0.11,[0.82,0.55,0.26,0.40],[0.96,0.72,0.38,0.22],[1.00,0.82,0.50,0.18],[0.0;4]),
     gp(0.13,[0.64,0.38,0.16,0.48],[0.90,0.60,0.26,0.26],[0.98,0.76,0.42,0.22],[0.0;4])],
    [gp(0.0,[0.18,0.27,0.40,0.36],[0.40,0.52,0.66,0.54],[0.86,0.94,1.00,0.22],[0.0,0.098,0.0,0.22]),
     gp(0.0,[0.07,0.13,0.22,0.38],[0.24,0.36,0.52,0.62],[0.74,0.86,1.00,0.28],[0.0,0.098,0.0,0.22])],
    [gp(0.0,[0.76,0.87,0.96,0.20],[0.88,0.95,1.00,0.44],[0.84,0.94,1.00,0.16],[0.048,0.078,0.30,0.26]),
     gp(0.0,[0.64,0.78,0.92,0.24],[0.76,0.88,1.00,0.50],[0.76,0.90,1.00,0.20],[0.048,0.078,0.30,0.26])],
    [gp(0.0,[0.26,0.34,0.48,0.34],[0.66,0.78,0.94,0.56],[0.92,0.97,1.00,0.24],[0.0,0.105,0.0,0.24]),
     gp(0.0,[0.11,0.16,0.28,0.38],[0.48,0.62,0.82,0.64],[0.88,0.95,1.00,0.28],[0.0,0.105,0.0,0.24])],
    [gp(0.0,[0.58,0.76,0.94,0.14],[0.98,1.00,1.00,0.18],[0.88,0.96,1.00,0.12],[0.078,0.0,0.26,0.0]),
     gp(0.0,[0.28,0.48,0.72,0.15],[0.90,0.96,1.00,0.21],[0.86,0.95,1.00,0.14],[0.078,0.0,0.26,0.0])],
    [gp(0.82,[0.34,0.48,0.58,0.34],[0.78,0.89,0.95,0.36],[0.80,0.93,0.98,0.28],[0.22,0.36,0.26,0.30]),
     gp(0.98,[0.12,0.22,0.32,0.38],[0.52,0.68,0.80,0.44],[0.68,0.88,0.96,0.34],[0.22,0.36,0.26,0.30])],
];

/// 16 場景物理地表目標與消散倍率（校準於 15 秒內演完）。
#[derive(Clone, Copy)]
struct SurfaceSpec { targets: [f32; 6], wet_in: f32, dry_mul: f32, melt_mul: f32, wash_mul: f32 }
const fn ss(wet: f32, snow: f32, ice: f32, dust: f32, mist: f32, wind: f32, wet_in: f32, dry_mul: f32, melt_mul: f32, wash_mul: f32) -> SurfaceSpec {
    SurfaceSpec { targets: [wet, snow, ice, dust, mist, wind], wet_in, dry_mul, melt_mul, wash_mul }
}
const SURFACE_SPECS: [SurfaceSpec; WeatherScene::COUNT] = [
    ss(0.00, 0.00, 0.00, 0.00, 0.00, 0.00, 0.06, 1.45, 1.38, 0.85), // 0 ClearDay
    ss(0.00, 0.00, 0.00, 0.00, 0.04, 0.00, 0.06, 0.92, 0.88, 0.78), // 1 ClearNight
    ss(0.00, 0.00, 0.00, 0.00, 0.00, 0.10, 0.06, 1.22, 1.18, 0.85), // 2 PartlyCloudyDay
    ss(0.00, 0.00, 0.00, 0.00, 0.05, 0.08, 0.06, 0.90, 0.86, 0.78), // 3 PartlyCloudyNight
    ss(0.00, 0.00, 0.00, 0.00, 0.10, 0.12, 0.06, 0.96, 0.95, 0.82), // 4 Cloudy
    ss(0.26, 0.00, 0.00, 0.00, 1.00, 0.00, 0.05, 0.55, 0.82, 0.65), // 5 Fog
    ss(0.82, 0.00, 0.00, 0.00, 0.34, 0.25, 0.072, 0.35, 1.85, 2.50), // 6 Rain
    ss(0.96, 0.00, 0.00, 0.00, 0.44, 0.70, 0.095, 0.35, 2.00, 3.00), // 7 Storm
    ss(0.08, 0.82, 0.12, 0.00, 0.24, 0.20, 0.04, 0.45, 0.22, 1.30), // 8 Snow
    ss(0.00, 0.00, 0.00, 0.58, 0.68, 0.06, 0.06, 0.92, 0.88, 0.60), // 9 Haze
    ss(0.00, 0.00, 0.00, 1.00, 0.52, 0.92, 0.06, 1.75, 1.25, 0.40), // 10 Sandstorm
    ss(1.00, 0.00, 0.00, 0.00, 0.50, 0.58, 0.110, 0.35, 2.15, 3.20), // 11 HeavyRain
    ss(0.68, 0.36, 0.74, 0.00, 0.32, 0.35, 0.068, 0.45, 0.50, 1.90), // 12 Sleet
    ss(0.52, 0.12, 0.94, 0.00, 0.28, 0.58, 0.068, 0.55, 0.65, 2.20), // 13 Hail
    ss(0.06, 1.00, 0.28, 0.00, 0.52, 0.88, 0.04, 0.40, 0.18, 1.60), // 14 Blizzard
    ss(0.00, 0.00, 0.00, 0.12, 0.00, 1.00, 0.06, 1.68, 1.15, 1.50), // 15 Windy
];

#[inline] fn approach(cur: f32, target: f32, up: f32, down: f32, dt: f32) -> f32 {
    if target > cur { (cur + up * dt).min(target) } else if cur > target { (cur - down * dt).max(target) } else { cur }
}

/// 物理地表與懸浮殘留快照（全標量陣列 Copy，零堆配置，供 D2D 與 HLSL 鎖步共享）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WeatherSurfaceState { pub vals: [f32; 6], pub melt_drip: f32, pub evap_shimmer: f32 }

impl WeatherSurfaceState {
    pub const WET: usize = 0; pub const SNOW: usize = 1; pub const ICE: usize = 2;
    pub const DUST: usize = 3; pub const MIST: usize = 4; pub const WIND: usize = 5;
    pub const ZERO: Self = Self { vals: [0.0; 6], melt_drip: 0.0, evap_shimmer: 0.0 };
    #[inline] pub const fn wetness(self) -> f32 { self.vals[Self::WET] }
    #[inline] pub const fn snow_cover(self) -> f32 { self.vals[Self::SNOW] }
    #[inline] pub const fn ice_cover(self) -> f32 { self.vals[Self::ICE] }
    #[inline] pub const fn dust_cover(self) -> f32 { self.vals[Self::DUST] }
    #[inline] pub const fn mist_linger(self) -> f32 { self.vals[Self::MIST] }
    #[inline] pub const fn wind_energy(self) -> f32 { self.vals[Self::WIND] }

    fn seeded(target: WeatherScene, prev_hour: Option<WeatherScene>) -> Self {
        const PM: [f32; 6] = [0.86, 0.85, 0.84, 0.84, 0.80, 0.78];
        const CP: [f32; 6] = [0.16, 0.15, 0.16, 0.16, 0.22, 0.25];
        const CA: [f32; 6] = [0.15, 0.15, 0.16, 0.16, 0.22, 0.28];
        let (cur, mut vals) = (SURFACE_SPECS[target as usize].targets, [0.0; 6]);
        if let Some(prev) = prev_hour.filter(|&p| p != target) {
            let ps = SURFACE_SPECS[prev as usize].targets;
            for i in 0..6 { vals[i] = (ps[i] * PM[i]).max(cur[i] * CP[i]); }
        } else { for i in 0..6 { vals[i] = cur[i] * CA[i]; } }
        Self { vals, melt_drip: 0.0, evap_shimmer: 0.0 }
    }
    fn merge_max(&mut self, o: Self) { for i in 0..6 { self.vals[i] = self.vals[i].max(o.vals[i]); } }
    #[inline] pub fn is_settled_for(self, target: WeatherScene) -> bool {
        let t = SURFACE_SPECS[target as usize].targets;
        (0..6).all(|i| (self.vals[i] - t[i]).abs() < 1e-4) && self.melt_drip < 1e-3 && self.evap_shimmer < 1e-3
    }
    pub fn step(&mut self, target: WeatherScene, dt: f32, temp_c: f32) {
        let dt = if dt.is_finite() { dt.clamp(0.0, 0.25) } else { 0.0 };
        if dt <= 1e-5 || self.is_settled_for(target) { return; }
        let sp = SURFACE_SPECS[target as usize];
        let (t, tm, wb) = (sp.targets, ((temp_c + 4.0) / 14.0).clamp(0.55, 1.75), 1.0 + self.vals[Self::WIND] * 0.50);
        let (ps, pi) = (self.vals[Self::SNOW], self.vals[Self::ICE]);
        self.vals[Self::SNOW] = approach(ps, t[Self::SNOW], 0.072, 0.095 * sp.melt_mul * tm, dt);
        self.vals[Self::ICE] = approach(pi, t[Self::ICE], 0.078, 0.105 * sp.melt_mul * tm, dt);
        let melted = (ps - self.vals[Self::SNOW]).max(0.0) * 0.62 + (pi - self.vals[Self::ICE]).max(0.0) * 0.50;
        if melted > 0.0 { self.vals[Self::WET] = (self.vals[Self::WET] + melted).min(0.82); }
        let drip_t = if melted > 1e-4 { ((self.vals[Self::SNOW] + self.vals[Self::ICE] * 0.7) * 1.4).clamp(0.20, 1.0) } else { 0.0 };
        self.melt_drip += (drip_t - self.melt_drip) * (dt * 3.8).min(1.0);
        let pw = self.vals[Self::WET];
        self.vals[Self::WET] = approach(pw, t[Self::WET], sp.wet_in, 0.068 * sp.dry_mul * wb, dt);
        let evap_t = if pw > self.vals[Self::WET] + 1e-5 && matches!(target, WeatherScene::ClearDay | WeatherScene::PartlyCloudyDay) { self.vals[Self::WET].min(0.85) } else { 0.0 };
        self.evap_shimmer += (evap_t - self.evap_shimmer) * (dt * 3.0).min(1.0);
        self.vals[Self::DUST] = approach(self.vals[Self::DUST], t[Self::DUST], 0.072, 0.082 * sp.wash_mul * wb, dt);
        self.vals[Self::MIST] = approach(self.vals[Self::MIST], t[Self::MIST], 0.078, 0.085 * sp.dry_mul * wb, dt);
        self.vals[Self::WIND] = approach(self.vals[Self::WIND], t[Self::WIND], 0.16, 0.11, dt);
    }
    #[inline] pub fn has_residual_effects(self) -> bool { self.vals[..5].iter().any(|&v| v > 0.01) }
}

/// 太陽與月亮依真實日出／日落與月相計算之卡片歸一化座標與晨昏色溫。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CelestialState {
    pub sun_x: f32, pub sun_y: f32, pub sun_vis: f32, pub sun_warm: f32,
    pub moon_x: f32, pub moon_y: f32, pub moon_vis: f32,
}
/// 统一计算日／月天体弧线位置、仰角、可见度与地平线下沉量，避免跨 1440->0 跳变。
fn eval_celestial_arc(now: f32, rise: f32, duration: f32) -> (f32, f32, f32, f32) {
    let mut elapsed = (now - rise).rem_euclid(1440.0);
    if elapsed > duration + (1440.0 - duration) * 0.5 {
        elapsed -= 1440.0;
    }
    let (u, tw) = (elapsed / duration, 24.0 / duration);
    let u_c = u.clamp(0.0, 1.0);
    let elev = (u_c * std::f32::consts::PI).sin().max(0.0);
    let vis = smoothstep(-tw, 0.04, u) * (1.0 - smoothstep(0.96, 1.0 + tw, u));
    let sink = if u < 0.0 {
        (-u / tw).min(1.0) * 0.14
    } else if u > 1.0 {
        ((u - 1.0) / tw).min(1.0) * 0.14
    } else {
        0.0
    };
    (u_c, elev, vis, sink)
}

impl CelestialState {
    pub fn compute(now_mins: f32, sunrise_mins: f32, sunset_mins: f32, moon_phase: f32) -> Self {
        let now = now_mins.rem_euclid(1440.0);
        let (sr_raw, ss_raw) = (sunrise_mins.clamp(0.0, 1440.0), sunset_mins.clamp(0.0, 1440.0));
        // 仅在 ss >= sr 且差值小于 1 分钟时判为极夜，避免近极昼跨午夜（sr > ss）被误判
        let is_polar_night = ss_raw >= sr_raw && ss_raw - sr_raw < 1.0;
        let is_polar_day = !is_polar_night
            && (ss_raw - sr_raw >= 1439.0 || (sr_raw > ss_raw && sr_raw - ss_raw < 1.0));
        let (sr, day_len, u_sc, elev_s, sun_vis, sink_s) = if is_polar_night {
            (720.0_f32, 0.0_f32, 0.5_f32, 0.0_f32, 0.0_f32, 0.14_f32)
        } else if is_polar_day {
            let u = (now / 1440.0).clamp(0.0, 1.0);
            let elev = 0.22 + 0.78 * (0.5 - 0.5 * (u * std::f32::consts::TAU).cos());
            (0.0_f32, 1440.0_f32, u, elev, 1.0_f32, 0.0_f32)
        } else {
            let sr = sr_raw.rem_euclid(1440.0);
            let raw_len = if ss_raw < sr { ss_raw + 1440.0 - sr } else { ss_raw - sr };
            let day_len = raw_len.clamp(60.0, 1439.0);
            let (u_sc, elev_s, sun_vis, sink_s) = eval_celestial_arc(now, sr, day_len);
            (sr, day_len, u_sc, elev_s, sun_vis, sink_s)
        };
        let mp = moon_phase.rem_euclid(1.0);
        let moonrise = (sr + mp * 1440.0).rem_euclid(1440.0);
        let moon_dur = lerp(day_len, 1440.0 - day_len, 0.5 - 0.5 * (mp * std::f32::consts::TAU).cos()).clamp(480.0, 960.0);
        let (u_moon, elev_m, moon_vis, sink_m) = eval_celestial_arc(now, moonrise, moon_dur);
        Self {
            sun_x: lerp(0.14, 0.86, u_sc),
            sun_y: lerp(0.54, 0.09, elev_s.powf(0.80)) + sink_s,
            sun_vis,
            sun_warm: (1.0 - elev_s.powf(0.65)).clamp(0.08, 0.96),
            moon_x: lerp(0.16, 0.84, u_moon),
            moon_y: lerp(0.54, 0.14, elev_m.powf(0.82)) + sink_m,
            moon_vis,
        }
    }
    pub fn for_scene(self, sc: WeatherScene) -> [f32; 4] {
        match sc {
            WeatherScene::ClearDay | WeatherScene::PartlyCloudyDay => [self.sun_x, self.sun_y, self.sun_vis.max(0.22), self.sun_warm],
            WeatherScene::ClearNight | WeatherScene::PartlyCloudyNight => [self.moon_x, self.moon_y, self.moon_vis, 0.0],
            WeatherScene::Windy if self.sun_vis > 0.05 => [self.sun_x, self.sun_y, self.sun_vis * 0.45, self.sun_warm],
            WeatherScene::Windy => [self.moon_x, self.moon_y, self.moon_vis * 0.45, 0.0],
            _ => [self.sun_x, self.sun_y, self.sun_vis, self.sun_warm],
        }
    }
}

#[inline] fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 { let t = ((x - e0) / (e1 - e0).max(1e-5)).clamp(0.0, 1.0); t * t * (3.0 - 2.0 * t) }
pub fn current_local_mins(utc_offset_secs: Option<i32>) -> f32 {
    if let Some(off) = utc_offset_secs {
        if let Ok(d) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            return ((d.as_secs_f64() + off as f64).rem_euclid(86_400.0) / 60.0) as f32;
        }
    }
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    st.wHour as f32 * 60.0 + st.wMinute as f32 + st.wSecond as f32 / 60.0
}

/// 統一平滑過渡器（單調 `dt` 推進大氣 2.2s 插值＋15 秒物理地表演出，免疫長時精度劣化與回繞）。
#[derive(Clone, Copy)]
pub struct WeatherTransition {
    from: WeatherScene, to: WeatherScene, elapsed: f32, blend: f32,
    init: bool, last_prev_hint: Option<WeatherScene>, surface: WeatherSurfaceState,
}
impl Default for WeatherTransition { fn default() -> Self { Self::new() } }
impl WeatherTransition {
    pub const DURATION: f32 = 2.2;
    pub const fn new() -> Self { Self { from: WeatherScene::ClearDay, to: WeatherScene::ClearDay, elapsed: 0.0, blend: 1.0, init: false, last_prev_hint: None, surface: WeatherSurfaceState::ZERO } }
    #[inline] pub fn reset_for_expand(&mut self) { self.init = false; }
    #[inline] pub fn active_state(&self) -> Option<(WeatherScene, WeatherScene, f32, WeatherSurfaceState)> { self.init.then_some((self.from, self.to, self.blend, self.surface)) }
    #[cfg(test)] #[inline] pub fn current_state(&self) -> (WeatherScene, WeatherScene, f32, WeatherSurfaceState) { (self.from, self.to, self.blend, self.surface) }
    pub fn update_with_dt(&mut self, target: WeatherScene, dt: f32, prev_hour: Option<WeatherScene>, temp_c: f32) -> (WeatherScene, WeatherScene, f32, WeatherSurfaceState) {
        let dt = if dt.is_finite() { dt.clamp(0.0, 0.25) } else { 0.0 };
        if !self.init {
            let from_sc = prev_hour.filter(|&p| p != target).unwrap_or(target);
            *self = Self { from: from_sc, to: target, elapsed: 0.0, blend: if from_sc != target { 0.0 } else { 1.0 }, init: true, last_prev_hint: prev_hour, surface: WeatherSurfaceState::seeded(target, prev_hour) };
            return (self.from, self.to, self.blend, self.surface);
        }
        if target != self.to {
            self.from = if self.blend >= 0.5 { self.to } else { self.from };
            self.to = target; self.elapsed = 0.0; self.blend = 0.0; self.last_prev_hint = prev_hour;
        } else {
            if prev_hour != self.last_prev_hint {
                self.last_prev_hint = prev_hour;
                if let Some(prev) = prev_hour.filter(|&p| p != target) { self.surface.merge_max(WeatherSurfaceState::seeded(target, Some(prev))); }
            }
            if self.from != self.to {
                self.elapsed += dt;
                let u = (self.elapsed / Self::DURATION).clamp(0.0, 1.0);
                self.blend = u * u * (3.0 - 2.0 * u);
                if u >= 1.0 { self.from = self.to; self.blend = 1.0; }
            }
        }
        self.surface.step(target, dt, temp_c);
        (self.from, self.to, self.blend, self.surface)
    }
    /// 強動態降水／風沙場景或過渡未收斂時回傳 `true`；晴／多雲／陰／霧／霾穩態回傳 `false`。
    pub fn needs_high_fps(&self, active: WeatherScene) -> bool {
        matches!(ps_group(active), 2..=5) || active == WeatherScene::Sandstorm
            || (self.init && (self.from != self.to || self.to != active || !self.surface.is_settled_for(active)))
    }
}

#[inline] fn lerp(a: f32, b: f32, t: f32) -> f32 { a + (b - a) * t }
#[inline] fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] { [lerp(a[0], b[0], t), lerp(a[1], b[1], t), lerp(a[2], b[2], t)] }
#[inline] fn lerp4(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] { [lerp(a[0], b[0], t), lerp(a[1], b[1], t), lerp(a[2], b[2], t), lerp(a[3], b[3], t)] }
#[inline] const fn is_non_clear_scene(sc: WeatherScene) -> bool { !matches!(sc, WeatherScene::ClearDay | WeatherScene::ClearNight | WeatherScene::PartlyCloudyDay | WeatherScene::PartlyCloudyNight) }
#[inline] const fn scene_intensity_level(sc: WeatherScene) -> f32 { if matches!(sc, WeatherScene::Storm | WeatherScene::HeavyRain | WeatherScene::Blizzard) { 1.0 } else { 0.0 } }
#[inline] const fn is_continuous_gpu_transition(from: WeatherScene, to: WeatherScene) -> bool { (from as usize == to as usize) || (ps_group(from) == ps_group(to) && matches!(ps_group(from), 3 | 5)) }

#[inline] fn tint_rgb(rgb: [f32; 3], is_day: bool, sun_warm: f32, n_mul: [f32; 3], n_mix: f32, w_tgt: [f32; 3], w_amt: f32) -> [f32; 3] {
    let m = if !is_day {
        let c = [rgb[0] * n_mul[0], rgb[1] * n_mul[1], rgb[2] * n_mul[2]];
        if n_mix > 0.0 { lerp3(c, [0.05, 0.09, 0.20], n_mix) } else { c }
    } else {
        let w = ((sun_warm - 0.25) / 0.75).clamp(0.0, 1.0);
        if w <= 1e-4 { rgb } else { lerp3(rgb, w_tgt, w * w_amt) }
    };
    [m[0].clamp(0.0, 1.0), m[1].clamp(0.0, 1.0), m[2].clamp(0.0, 1.0)]
}
#[inline] fn tinted_sky_stop(sc: WeatherScene, is_dark: bool, is_day: bool, sun_warm: f32) -> SkyStop {
    let b = SKY_BACKDROPS[sc as usize][usize::from(is_dark)];
    if !is_non_clear_scene(sc) { return b; }
    SkyStop { top: tint_rgb(b.top, is_day, sun_warm, [0.56, 0.64, 0.80], 0.14, [0.96, 0.64, 0.38], 0.26), bot: tint_rgb(b.bot, is_day, sun_warm, [0.56, 0.64, 0.80], 0.14, [0.96, 0.64, 0.38], 0.26), top_a: b.top_a, bot_a: b.bot_a }
}
/// 雙場景天空背景漸層（12 種非晴天場景依 `is_day` 夜間降亮偏冷藍、依 `sun_warm` 晨昏微調色溫）。
pub fn blended_sky_backdrop(from: WeatherScene, to: WeatherScene, blend: f32, is_dark: bool, is_day: bool, sun_warm: f32) -> SkyStop {
    let (b, t) = (tinted_sky_stop(to, is_dark, is_day, sun_warm), blend.clamp(0.0, 1.0));
    if from == to || t >= 0.999 { return b; }
    let a = tinted_sky_stop(from, is_dark, is_day, sun_warm);
    SkyStop { top: lerp3(a.top, b.top, t), bot: lerp3(a.bot, b.bot, t), top_a: lerp(a.top_a, b.top_a, t), bot_a: lerp(a.bot_a, b.bot_a, t) }
}
#[inline] fn tint_gpu_rgba(c: [f32; 4], is_day: bool, sun_warm: f32, is_accent: bool, w_tgt: [f32; 3], w_amt: f32) -> [f32; 4] {
    if c[0] + c[1] + c[2] <= 1e-4 { return c; }
    let r = tint_rgb([c[0], c[1], c[2]], is_day, sun_warm, if is_accent { [0.76, 0.84, 0.96] } else { [0.58, 0.68, 0.86] }, 0.0, w_tgt, w_amt);
    [r[0], r[1], r[2], c[3]]
}
#[inline] fn tinted_gpu_palette(sc: WeatherScene, is_dark: bool, is_day: bool, sun_warm: f32) -> GpuPalette {
    let p = GPU_PALETTES[sc as usize][usize::from(is_dark)];
    if !is_non_clear_scene(sc) { return p; }
    GpuPalette {
        cloud_lo: tint_gpu_rgba(p.cloud_lo, is_day, sun_warm, false, [1.00, 0.78, 0.56], 0.22),
        cloud_hi: tint_gpu_rgba(p.cloud_hi, is_day, sun_warm, false, [1.00, 0.78, 0.56], 0.22),
        accent: tint_gpu_rgba(p.accent, is_day, sun_warm, true, [1.00, 0.84, 0.62], 0.18),
        cloud_cfg: p.cloud_cfg,
        glow_scale: p.glow_scale,
    }
}
/// 解析雙層 GPU 色盤：雨族 3／雪族 5 同幾何連續插值（`fade_mod=1.0`，`cloud_cfg` 鎖定 `to`），其餘採中點 0.5 對稱淡化。
pub fn resolve_gpu_palette(from: WeatherScene, to: WeatherScene, blend: f32, is_dark: bool, is_day: bool, sun_warm: f32) -> (WeatherScene, f32, f32, GpuPalette) {
    let b = blend.clamp(0.0, 1.0);
    if from == to { return (to, 1.0, scene_intensity_level(to), tinted_gpu_palette(to, is_dark, is_day, sun_warm)); }
    if is_continuous_gpu_transition(from, to) {
        let (pa, pb) = (tinted_gpu_palette(from, is_dark, is_day, sun_warm), tinted_gpu_palette(to, is_dark, is_day, sun_warm));
        let pal = GpuPalette { cloud_lo: lerp4(pa.cloud_lo, pb.cloud_lo, b), cloud_hi: lerp4(pa.cloud_hi, pb.cloud_hi, b), accent: lerp4(pa.accent, pb.accent, b), cloud_cfg: pb.cloud_cfg, glow_scale: lerp(pa.glow_scale, pb.glow_scale, b) };
        return (to, 1.0, lerp(scene_intensity_level(from), scene_intensity_level(to), b), pal);
    }
    let (active, fade_mod) = if b < 0.5 { (from, (1.0 - b * 2.0).clamp(0.0, 1.0)) } else { (to, ((b - 0.5) * 2.0).clamp(0.0, 1.0)) };
    (active, fade_mod, scene_intensity_level(active), tinted_gpu_palette(active, is_dark, is_day, sun_warm))
}
/// 僅雨／雪／霧霾沙塵活躍或非冰雹場景存在殘留濕／雪時啟用前景折射；晴／多雲／陰／大風／冰雹穩態零拷貝。
pub fn needs_refraction_postpass(from: WeatherScene, to: WeatherScene, blend: f32, surface: WeatherSurfaceState) -> bool {
    let active = if is_continuous_gpu_transition(from, to) || blend >= 0.5 { to } else { from };
    let g = ps_group(active);
    matches!(g, 3 | 5 | 6) || (g != 4 && (surface.wetness() > 0.015 || surface.snow_cover() > 0.015))
}
/// 以與 HLSL `FBM_ROT`/`fbm2`/`dr` 一致的 2D value-noise 在 CPU 預計算太陽中心雲遮蔽係數（`0..=1`）。
pub fn eval_sun_cloud_cover_cpu(cel: [f32; 4], aspect: f32, t: f32, cloud_spd: f32) -> f32 {
    let (t, asp, spd) = (fold_anim_time(t), if aspect.is_finite() { aspect.max(0.1) } else { 1.0 }, if cloud_spd.is_finite() { cloud_spd } else { 0.0 });
    let (px, py) = (cel[0] * asp * 1.38 * 1.32 + 11.7 - t * spd, cel[1] * 1.62 * 1.32 + 4.9 + (t * 0.07).sin() * 0.06);
    smoothstep(0.42, 0.86, 0.64 * vnoise_cpu(px, py) + 0.36 * vnoise_cpu((0.80 * px - 0.60 * py) * 2.03 + 17.1, (0.60 * px + 0.80 * py) * 2.03 + 31.7))
}
#[inline] fn vnoise_cpu(px: f32, py: f32) -> f32 {
    let (ix, iy) = (px.floor(), py.floor());
    let (fx, fy) = (px - ix, py - iy);
    let (ux, uy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    lerp(lerp(hash12_cpu(ix, iy), hash12_cpu(ix + 1.0, iy), ux), lerp(hash12_cpu(ix, iy + 1.0), hash12_cpu(ix + 1.0, iy + 1.0), ux), uy)
}
#[inline] fn resolve_weather_is_day(live_is_day: bool, icon: WeatherIcon) -> bool { match icon { WeatherIcon::ClearDay => true, WeatherIcon::ClearNight => false, _ => live_is_day } }
#[inline] pub fn storm_flash_pulse(t: f32) -> f32 {
    let t = fold_anim_time(t);
    let ph = (t / 5.4).rem_euclid(1.0);
    let p = (-((ph - 0.12) / 0.016).powi(2)).exp() + (-((ph - 0.165) / 0.024).powi(2)).exp() * 0.62;
    (p * (0.68 + 0.32 * hash12_cpu((t / 5.4).floor(), 19.3))).clamp(0.0, 1.0)
}
#[inline] pub(crate) fn hash12_cpu(x: f32, y: f32) -> f32 {
    let (mut px, mut py) = ((x * 0.1031).rem_euclid(1.0), (y * 0.1031).rem_euclid(1.0));
    let mut pz = px;
    let d = px * (py + 33.33) + py * (pz + 33.33) + pz * (px + 33.33);
    px += d; py += d; pz += d;
    ((px + py) * pz).rem_euclid(1.0)
}
#[inline] pub(crate) fn moon_phase_from_unix_secs(unix_secs: f64) -> f32 { ((unix_secs - 947_182_440.0) / (29.530_588_67 * 86_400.0)).rem_euclid(1.0) as f32 }
#[inline] pub(crate) fn current_moon_phase() -> f32 {
    moon_phase_from_unix_secs(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(947_182_440.0 + 6.0 * 86_400.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::island::renderer::Rect;
    use crate::weather::WeatherExpandedStyle;

    const ALL_SCENES: [WeatherScene; WeatherScene::COUNT] = [
        WeatherScene::ClearDay, WeatherScene::ClearNight, WeatherScene::PartlyCloudyDay, WeatherScene::PartlyCloudyNight,
        WeatherScene::Cloudy, WeatherScene::Fog, WeatherScene::Rain, WeatherScene::Storm, WeatherScene::Snow,
        WeatherScene::Haze, WeatherScene::Sandstorm, WeatherScene::HeavyRain, WeatherScene::Sleet,
        WeatherScene::Hail, WeatherScene::Blizzard, WeatherScene::Windy,
    ];

    #[test]
    fn weather_vfx_scenes_transition_cbuffer_and_ledges() {
        for (ic, d, exp) in [(WeatherIcon::PartlyCloudy, true, WeatherScene::PartlyCloudyDay), (WeatherIcon::PartlyCloudy, false, WeatherScene::PartlyCloudyNight), (WeatherIcon::ClearDay, false, WeatherScene::ClearDay), (WeatherIcon::ClearNight, true, WeatherScene::ClearNight)] {
            assert_eq!(WeatherScene::from_weather(ic, d), exp);
        }
        for (ic, cond, day, w, exp) in [
            (WeatherIcon::Fog, "中度霾", true, 8.0, WeatherScene::Haze), (WeatherIcon::Fog, "沙尘暴", true, 30.0, WeatherScene::Sandstorm),
            (WeatherIcon::Rain, "暴雨", true, 22.0, WeatherScene::HeavyRain), (WeatherIcon::Rain, "冻雨", false, 12.0, WeatherScene::Sleet),
            (WeatherIcon::Storm, "雷阵雨夹冰雹", true, 28.0, WeatherScene::Hail), (WeatherIcon::Snow, "暴雪", true, 34.0, WeatherScene::Blizzard),
            (WeatherIcon::Cloudy, "台风", true, 68.0, WeatherScene::Windy), (WeatherIcon::ClearDay, "晴", true, 42.0, WeatherScene::Windy),
        ] { assert_eq!(WeatherScene::from_weather_data(ic, cond, day, w), exp); }

        let mut tr = WeatherTransition::new();
        assert_eq!(tr.update_with_dt(WeatherScene::ClearDay, 0.016, None, 18.0).2, 1.0);
        assert_eq!(tr.update_with_dt(WeatherScene::Rain, 0.016, None, 18.0).2, 0.0);
        for _ in 0..11 { tr.update_with_dt(WeatherScene::Rain, 0.1, None, 18.0); }
        assert!((tr.current_state().2 - 0.5).abs() < 0.05);
        for _ in 0..13 { tr.update_with_dt(WeatherScene::Rain, 0.1, None, 18.0); }
        let (fe, toe, be, _) = tr.current_state();
        assert_eq!((fe, toe, be), (WeatherScene::Rain, WeatherScene::Rain, 1.0));
        let cb_sz = std::mem::size_of::<gpu::WeatherVfxConstants>();
        assert!(cb_sz == 256 && cb_sz % 16 == 0 && (moon_phase_from_unix_secs(947_182_440.0 + 29.530_588_67 * 43_200.0) - 0.50).abs() < 1e-4 && (0.0..1.0).contains(&current_moon_phase()));
        assert_eq!((WeatherSeam::None.sign(), WeatherSeam::Top.sign(), WeatherSeam::Bottom.sign()), (0.0, 1.0, -1.0));
        let pill = Rect { x: 100.0, y: 12.0, w: 360.0, h: 140.0 };
        for style in WeatherExpandedStyle::ALL { for l in d2d::collect_ui_ledges(style, pill) { assert!(l.x1 >= pill.x && l.x2 <= pill.x + pill.w && l.x2 > l.x1 && l.y >= pill.y && l.y <= pill.y + pill.h); } }
        assert!((0..540).map(|i| storm_flash_pulse(i as f32 * 0.01)).fold(0.0_f32, f32::max) > 0.65 && (fold_anim_time(3605.5) - 5.5).abs() < 1e-4 && (fold_anim_time(-1.0) - (TIME_WRAP_SECS - 1.0)).abs() < 1e-4 && fold_anim_time(f32::NAN) == 0.0);
        let cov = eval_sun_cloud_cover_cpu([0.5, 0.2, 1.0, 0.2], 2.5, 12.3, 0.088);
        assert!(cov.is_finite() && (0.0..=1.0).contains(&cov) && (cov - eval_sun_cloud_cover_cpu([0.5, 0.2, 1.0, 0.2], 2.5, 12.3 + TIME_WRAP_SECS, 0.088)).abs() < 1e-5);
        let (dawn, noon, dusk, night) = (CelestialState::compute(390.0, 360.0, 1080.0, 0.5), CelestialState::compute(720.0, 360.0, 1080.0, 0.5), CelestialState::compute(1050.0, 360.0, 1080.0, 0.5), CelestialState::compute(0.0, 360.0, 1080.0, 0.5));
        let (wd, wn) = (noon.for_scene(WeatherScene::Windy), night.for_scene(WeatherScene::Windy));
        assert!(dawn.sun_x < noon.sun_x && noon.sun_x < dusk.sun_x && noon.sun_y < dawn.sun_y && noon.sun_y < dusk.sun_y && dawn.sun_warm > noon.sun_warm + 0.25 && dusk.sun_warm > noon.sun_warm + 0.25 && night.moon_vis > 0.8 && night.moon_y < 0.22);
        assert!((wd[2] - noon.sun_vis * 0.45).abs() < 1e-5 && wd[0] == noon.sun_x && (wn[2] - night.moon_vis * 0.45).abs() < 1e-5 && wn[0] == night.moon_x && wn[3] == 0.0);
        // 极夜／极昼／近极昼跨午夜／跨午夜日落与月出连续性测试
        for (now, sr, ss, exp_vis) in [
            (720.0, 720.0, 720.0, 0.0),
            (0.0, 0.0, 1440.0, 1.0),
            (720.0, 0.0, 1440.0, 1.0),
            (720.0, 5.0, 4.5, 1.0),
            (90.0, 175.0, 5.0, 0.0),
        ] {
            assert_eq!(CelestialState::compute(now, sr, ss, 0.5).sun_vis, exp_vis);
        }
        assert!(CelestialState::compute(720.0, 0.0, 1440.0, 0.5).sun_y < CelestialState::compute(0.0, 0.0, 1440.0, 0.5).sun_y);
        assert!(CelestialState::compute(720.0, 175.0, 5.0, 0.5).sun_vis > 0.99);
        assert!(CelestialState::compute(0.0, 175.0, 5.0, 0.5).sun_vis > 0.2);
        // 月出跨 1440 -> 0（moonrise = 1080.0）时可见度应连续平滑无跳变
        let (m_before, m_after) = (CelestialState::compute(1079.9, 360.0, 1080.0, 0.5), CelestialState::compute(1080.1, 360.0, 1080.0, 0.5));
        assert!((m_before.moon_vis - m_after.moon_vis).abs() < 0.02);
        let env_e = WeatherEnv::from_weather(&WeatherData { icon: WeatherIcon::Rain, condition: "中雨".into(), is_day: true, wind_kmh: 18.0, wind_dir: "东风".into(), wind_dir_deg: Some(90.0), temp_c: 20.0, ..Default::default() });
        let env_w = WeatherEnv::from_weather(&WeatherData { icon: WeatherIcon::Storm, condition: "雷阵雨夹冰雹".into(), is_day: false, wind_kmh: 48.0, wind_dir: "西南风".into(), wind_dir_deg: Some(225.0), temp_c: 12.0, ..Default::default() });
        let env_fb = WeatherEnv::from_weather(&WeatherData { icon: WeatherIcon::Cloudy, condition: "Thunderstorm".into(), is_day: true, wind_kmh: 0.0, wind_dir: "西北风".into(), wind_dir_deg: None, temp_c: 15.0, ..Default::default() });
        assert!((env_e.wind_vec + 1.0).abs() < 1e-3 && !env_e.has_thunder && env_w.wind_vec > 1.3 && env_w.wind_vec <= 1.80 && env_w.has_thunder && !env_w.is_day && (env_fb.wind_vec - 0.45).abs() < 1e-3 && env_fb.has_thunder);
        for (a, b) in [(WeatherScene::Rain, WeatherScene::HeavyRain), (WeatherScene::Snow, WeatherScene::Blizzard)] {
            let (act, fade, inten, pal) = resolve_gpu_palette(a, b, 0.5, true, true, 0.15);
            assert!(act == b && fade == 1.0 && (inten - 0.5).abs() < 1e-5 && pal.cloud_cfg == GPU_PALETTES[b as usize][1].cloud_cfg);
        }
        for (a, b) in [(WeatherScene::ClearDay, WeatherScene::Rain), (WeatherScene::ClearDay, WeatherScene::ClearNight), (WeatherScene::PartlyCloudyDay, WeatherScene::Cloudy), (WeatherScene::Fog, WeatherScene::Sandstorm)] {
            let ((a1, f1, _, _), (a2, f2, _, _)) = (resolve_gpu_palette(a, b, 0.25, true, true, 0.15), resolve_gpu_palette(a, b, 0.75, true, true, 0.15));
            assert!(a1 == a && a2 == b && (f1 - 0.5).abs() < 1e-5 && (f2 - 0.5).abs() < 1e-5);
        }
        let (rd, rn, rk) = (blended_sky_backdrop(WeatherScene::Rain, WeatherScene::Rain, 1.0, true, true, 0.15), blended_sky_backdrop(WeatherScene::Rain, WeatherScene::Rain, 1.0, true, false, 0.15), blended_sky_backdrop(WeatherScene::Rain, WeatherScene::Rain, 1.0, true, true, 0.90));
        assert!(rn.top[0] < rd.top[0] && rn.top[2] / rn.top[0] > rd.top[2] / rd.top[0] && rk.top[0] > rd.top[0] && resolve_gpu_palette(WeatherScene::Snow, WeatherScene::Snow, 1.0, true, false, 0.15).3.cloud_hi[0] < resolve_gpu_palette(WeatherScene::Snow, WeatherScene::Snow, 1.0, true, true, 0.15).3.cloud_hi[0]);
        for (sc, g) in [(WeatherScene::ClearDay, 0), (WeatherScene::Cloudy, 1), (WeatherScene::Windy, 2), (WeatherScene::Sleet, 3), (WeatherScene::Hail, 4), (WeatherScene::Blizzard, 5), (WeatherScene::Sandstorm, 6)] { assert_eq!(ps_group(sc), g); }
        for steady in [WeatherScene::ClearDay, WeatherScene::ClearNight, WeatherScene::PartlyCloudyDay, WeatherScene::PartlyCloudyNight, WeatherScene::Cloudy, WeatherScene::Windy, WeatherScene::Hail] {
            let mut s = WeatherSurfaceState::seeded(steady, None);
            for _ in 0..180 { s.step(steady, 0.1, 18.0); }
            assert!(s.is_settled_for(steady) && !needs_refraction_postpass(steady, steady, 1.0, s));
        }
        for refr in [WeatherScene::Rain, WeatherScene::Storm, WeatherScene::HeavyRain, WeatherScene::Sleet, WeatherScene::Snow, WeatherScene::Blizzard, WeatherScene::Fog, WeatherScene::Haze, WeatherScene::Sandstorm] {
            assert!(needs_refraction_postpass(refr, refr, 1.0, WeatherSurfaceState::ZERO));
        }
        let mut wet_s = WeatherSurfaceState::ZERO; wet_s.vals[WeatherSurfaceState::WET] = 0.05;
        assert!(needs_refraction_postpass(WeatherScene::Rain, WeatherScene::ClearDay, 0.25, WeatherSurfaceState::ZERO) && !needs_refraction_postpass(WeatherScene::Rain, WeatherScene::ClearDay, 0.75, WeatherSurfaceState::ZERO) && needs_refraction_postpass(WeatherScene::ClearDay, WeatherScene::ClearDay, 1.0, wet_s));
        let mut tr_exp = WeatherTransition::new();
        assert!(tr_exp.active_state().is_none());
        let s0 = tr_exp.update_with_dt(WeatherScene::ClearDay, 0.016, Some(WeatherScene::Rain), 20.0).3;
        assert!(tr_exp.active_state().is_some() && s0.wetness() > 0.65 && tr_exp.needs_high_fps(WeatherScene::ClearDay));
        for _ in 0..160 { tr_exp.update_with_dt(WeatherScene::ClearDay, 0.1, Some(WeatherScene::Rain), 20.0); }
        assert!(tr_exp.current_state().3.wetness() < 0.05 && !tr_exp.needs_high_fps(WeatherScene::ClearDay) && tr_exp.needs_high_fps(WeatherScene::Rain) && tr_exp.needs_high_fps(WeatherScene::Windy) && tr_exp.needs_high_fps(WeatherScene::Sandstorm));
        tr_exp.reset_for_expand();
        assert!(tr_exp.active_state().is_none());
        let (f_re, to_re, b_re, s_re) = tr_exp.update_with_dt(WeatherScene::ClearDay, 0.016, Some(WeatherScene::Rain), 20.0);
        assert!(f_re == WeatherScene::Rain && to_re == WeatherScene::ClearDay && b_re == 0.0 && s_re.wetness() > 0.65 && resolve_gpu_palette(WeatherScene::Cloudy, WeatherScene::Cloudy, 1.0, true, true, 0.15).3.cloud_cfg == GPU_PALETTES[WeatherScene::Cloudy as usize][1].cloud_cfg);

        let (mut s_rain, mut s_snow, mut s_hail, mut s_sand) = (WeatherSurfaceState::seeded(WeatherScene::Rain, None), WeatherSurfaceState::seeded(WeatherScene::ClearDay, Some(WeatherScene::Snow)), WeatherSurfaceState::seeded(WeatherScene::ClearDay, Some(WeatherScene::Hail)), WeatherSurfaceState::seeded(WeatherScene::Rain, Some(WeatherScene::Sandstorm)));
        let (i_sn, i_wt) = (s_snow.snow_cover(), s_snow.wetness());
        for _ in 0..35 { s_snow.step(WeatherScene::ClearDay, 0.1, 16.0); }
        assert!(s_snow.snow_cover() < i_sn && s_snow.wetness() > i_wt);
        for _ in 0..115 { s_snow.step(WeatherScene::ClearDay, 0.1, 16.0); }
        for _ in 0..140 { s_rain.step(WeatherScene::Rain, 0.1, 20.0); }
        for _ in 0..150 { s_hail.step(WeatherScene::ClearDay, 0.1, 18.0); }
        for _ in 0..60 { s_sand.step(WeatherScene::Rain, 0.1, 18.0); }
        assert!(s_rain.wetness() > 0.80 && s_snow.snow_cover() < 0.02 && s_snow.wetness() < 0.08 && s_hail.ice_cover() < 0.02 && s_hail.wetness() < 0.08 && s_sand.dust_cover() < 0.05 && s_sand.wetness() > 0.45);
        let (mut s_wd, mut s_cd) = (WeatherSurfaceState::seeded(WeatherScene::Windy, Some(WeatherScene::HeavyRain)), WeatherSurfaceState::seeded(WeatherScene::Cloudy, Some(WeatherScene::HeavyRain)));
        for _ in 0..50 { s_wd.step(WeatherScene::Windy, 0.1, 18.0); s_cd.step(WeatherScene::Cloudy, 0.1, 18.0); }
        assert!(s_wd.wetness() < s_cd.wetness());
        let mut st = WeatherSurfaceState::ZERO;
        for sc in ALL_SCENES {
            for _ in 0..10 { st.step(sc, 0.1, 15.0); }
            for v in [st.wetness(), st.snow_cover(), st.ice_cover(), st.dust_cover(), st.mist_linger(), st.wind_energy(), st.melt_drip, st.evap_shimmer] { assert!(v.is_finite() && (0.0..=1.0).contains(&v)); }
        }
    }
}
