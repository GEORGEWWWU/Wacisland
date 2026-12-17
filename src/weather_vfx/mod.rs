//! 獨立天氣特效模組（`src/weather_vfx`）：16 場景資料驅動設定表＋統一平滑插值（`WeatherTransition`）。

pub mod d2d;
pub mod gpu;
use crate::weather::WeatherIcon;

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

    #[inline]
    pub fn from_weather(icon: WeatherIcon, live_is_day: bool) -> Self {
        match (icon, resolve_weather_is_day(live_is_day, icon)) {
            (WeatherIcon::ClearDay, _) => Self::ClearDay,
            (WeatherIcon::ClearNight, _) => Self::ClearNight,
            (WeatherIcon::PartlyCloudy, true) => Self::PartlyCloudyDay,
            (WeatherIcon::PartlyCloudy, false) => Self::PartlyCloudyNight,
            (WeatherIcon::Cloudy, _) => Self::Cloudy,
            (WeatherIcon::Fog, _) => Self::Fog,
            (WeatherIcon::Rain, _) => Self::Rain,
            (WeatherIcon::Storm, _) => Self::Storm,
            (WeatherIcon::Snow, _) => Self::Snow,
        }
    }

    /// 結合圖示、完整氣象描述文字與風速分流全部 16 種天氣場景。
    pub fn from_weather_data(icon: WeatherIcon, condition: &str, live_is_day: bool, wind_kmh: f32) -> Self {
        let c = condition;
        if c.contains('雹') || has_ascii_ci(c, "hail") {
            return Self::Hail;
        }
        if c.contains("冻雨") || c.contains("凍雨") || c.contains("雨夹雪") || c.contains("雨夾雪")
            || c.contains("冰粒") || has_ascii_ci(c, "sleet") || has_ascii_ci(c, "freezing rain")
        {
            return Self::Sleet;
        }
        if c.contains('沙') || c.contains('尘') || c.contains('塵')
            || has_ascii_ci(c, "sand") || has_ascii_ci(c, "dust")
        {
            return Self::Sandstorm;
        }
        if c.contains('霾') || has_ascii_ci(c, "haze") || has_ascii_ci(c, "smog") {
            return Self::Haze;
        }
        if c.contains("大雪") || c.contains("暴雪") || c.contains("风雪") || c.contains("風雪")
            || c.contains("吹雪") || has_ascii_ci(c, "blizzard") || has_ascii_ci(c, "heavy snow")
        {
            return Self::Blizzard;
        }
        if c.contains("大雨") || c.contains("暴雨") || c.contains("强阵雨") || c.contains("強陣雨")
            || c.contains("倾盆") || has_ascii_ci(c, "heavy rain") || has_ascii_ci(c, "downpour")
        {
            return Self::HeavyRain;
        }
        if is_windy_condition(c)
            || (matches!(icon, WeatherIcon::ClearDay | WeatherIcon::ClearNight | WeatherIcon::PartlyCloudy | WeatherIcon::Cloudy)
                && wind_kmh >= 38.0)
        {
            return Self::Windy;
        }
        Self::from_weather(icon, live_is_day)
    }

    #[inline] pub const fn needs_moon(self) -> bool { matches!(self, Self::ClearNight | Self::PartlyCloudyNight) }
    #[inline] pub const fn is_precipitating_rain(self) -> bool { matches!(self, Self::Rain | Self::Storm | Self::HeavyRain | Self::Sleet) }
    #[inline] pub const fn is_precipitating_snow(self) -> bool { matches!(self, Self::Snow | Self::Blizzard) }
}

fn has_ascii_ci(haystack: &str, needle: &str) -> bool {
    let (h, n) = (haystack.as_bytes(), needle.as_bytes());
    if n.is_empty() || h.len() < n.len() { return false; }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

pub(crate) fn is_windy_condition(c: &str) -> bool {
    ["台风", "颱風", "飓风", "颶風", "龙卷", "龍捲", "大风", "大風", "强风", "強風",
     "烈风", "烈風", "狂风", "狂風", "暴风", "暴風", "风暴", "風暴", "疾风", "疾風", "劲风", "勁風"]
        .iter().any(|k| c.contains(k))
        || ["typhoon", "hurricane", "gale", "windy", "squall"].iter().any(|k| has_ascii_ci(c, k))
}

#[derive(Clone, Copy)] pub struct SkyStop { pub top: [f32; 3], pub bot: [f32; 3], pub top_a: f32, pub bot_a: f32 }
#[derive(Clone, Copy)]
pub struct GpuPalette {
    pub sky_top: [f32; 4], pub sky_bot: [f32; 4], pub cloud_lo: [f32; 4],
    pub cloud_hi: [f32; 4], pub accent: [f32; 4], pub cloud_cfg: [f32; 4],
}
const fn sk(top: [f32; 3], bot: [f32; 3], top_a: f32, bot_a: f32) -> SkyStop { SkyStop { top, bot, top_a, bot_a } }
const fn gp(sky_top: [f32; 4], sky_bot: [f32; 4], cloud_lo: [f32; 4], cloud_hi: [f32; 4], accent: [f32; 4], cloud_cfg: [f32; 4]) -> GpuPalette {
    GpuPalette { sky_top, sky_bot, cloud_lo, cloud_hi, accent, cloud_cfg }
}

/// 16 場景背景天空漸層：`[0] = 淺色`, `[1] = 深色`（`widgets.rs` 直接查表）。
const SKY_BACKDROPS: [[SkyStop; 2]; WeatherScene::COUNT] = [
    [sk([0.26, 0.58, 0.96], [0.54, 0.78, 0.99], 0.28, 0.18), sk([0.20, 0.48, 0.90], [0.40, 0.66, 0.96], 0.38, 0.24)],
    [sk([0.18, 0.26, 0.52], [0.34, 0.42, 0.68], 0.22, 0.10), sk([0.08, 0.14, 0.34], [0.04, 0.07, 0.18], 0.36, 0.18)],
    [sk([0.30, 0.56, 0.88], [0.56, 0.72, 0.90], 0.22, 0.12), sk([0.20, 0.44, 0.78], [0.34, 0.52, 0.76], 0.30, 0.16)],
    [sk([0.20, 0.27, 0.46], [0.34, 0.41, 0.58], 0.22, 0.11), sk([0.09, 0.14, 0.28], [0.05, 0.08, 0.17], 0.34, 0.18)],
    [sk([0.42, 0.50, 0.60], [0.58, 0.65, 0.74], 0.20, 0.10), sk([0.20, 0.27, 0.37], [0.13, 0.18, 0.26], 0.30, 0.16)],
    [sk([0.56, 0.63, 0.70], [0.72, 0.77, 0.83], 0.22, 0.12), sk([0.34, 0.41, 0.50], [0.22, 0.27, 0.34], 0.30, 0.18)],
    [sk([0.24, 0.40, 0.58], [0.40, 0.52, 0.66], 0.20, 0.10), sk([0.11, 0.24, 0.42], [0.06, 0.13, 0.24], 0.32, 0.16)],
    [sk([0.20, 0.28, 0.46], [0.34, 0.40, 0.56], 0.24, 0.12), sk([0.10, 0.15, 0.30], [0.05, 0.08, 0.18], 0.38, 0.20)],
    [sk([0.50, 0.72, 0.92], [0.74, 0.86, 0.97], 0.22, 0.12), sk([0.30, 0.50, 0.72], [0.18, 0.30, 0.46], 0.30, 0.16)],
    // 9: 霧霾（暖灰黃沉降）
    [sk([0.62, 0.56, 0.44], [0.74, 0.66, 0.50], 0.26, 0.16), sk([0.42, 0.36, 0.26], [0.30, 0.25, 0.18], 0.36, 0.24)],
    // 10: 沙塵／沙塵暴（暖琥珀赭黃）
    [sk([0.78, 0.54, 0.28], [0.64, 0.40, 0.18], 0.30, 0.18), sk([0.58, 0.35, 0.15], [0.38, 0.22, 0.09], 0.42, 0.28)],
    // 11: 大雨／暴雨（深鉛藍壓迫）
    [sk([0.16, 0.30, 0.48], [0.28, 0.40, 0.54], 0.26, 0.14), sk([0.07, 0.16, 0.32], [0.03, 0.08, 0.18], 0.40, 0.22)],
    // 12: 凍雨／雨夾雪（冷靛青銀灰）
    [sk([0.34, 0.50, 0.66], [0.54, 0.66, 0.78], 0.24, 0.14), sk([0.16, 0.30, 0.46], [0.11, 0.20, 0.33], 0.36, 0.22)],
    // 13: 冰雹（冷鋼紫灰強對流）
    [sk([0.24, 0.32, 0.48], [0.40, 0.46, 0.60], 0.26, 0.14), sk([0.12, 0.18, 0.32], [0.07, 0.11, 0.22], 0.40, 0.22)],
    // 14: 暴雪／大雪（深冰藍強對比雪幕）
    [sk([0.44, 0.66, 0.88], [0.68, 0.82, 0.95], 0.28, 0.16), sk([0.24, 0.44, 0.68], [0.14, 0.26, 0.44], 0.38, 0.24)],
    // 15: 大風／強風／颱風（深青灰低氣壓暴風前兆）
    [sk([0.24, 0.42, 0.56], [0.42, 0.56, 0.66], 0.26, 0.14), sk([0.10, 0.22, 0.34], [0.06, 0.13, 0.22], 0.40, 0.22)],
];

/// 16 場景 GPU 著色參數：`[0] = 淺色`, `[1] = 深色`。
const GPU_PALETTES: [[GpuPalette; 2]; WeatherScene::COUNT] = [
    [gp([0.22,0.50,0.92,0.13],[0.46,0.72,0.99,0.66],[0.0;4],[0.0;4],[0.78,0.89,1.00,0.20],[0.0;4]),
     gp([0.22,0.50,0.92,0.19],[0.46,0.72,0.99,0.82],[0.0;4],[0.0;4],[0.78,0.89,1.00,0.26],[0.0;4])],
    [gp([0.06,0.11,0.25,0.14],[0.03,0.05,0.12,0.62],[0.0,0.0,0.0,0.14],[0.0;4],[0.32,0.48,0.88,0.26],[0.0;4]),
     gp([0.06,0.11,0.25,0.22],[0.03,0.05,0.12,0.82],[0.0,0.0,0.0,0.22],[0.0;4],[0.32,0.48,0.88,0.42],[0.0;4])],
    [gp([0.20,0.46,0.84,0.11],[0.38,0.60,0.88,0.78],[0.56,0.65,0.78,0.16],[0.99,1.00,1.00,0.24],[0.86,0.91,0.98,0.55],[0.048,0.088,0.36,0.42]),
     gp([0.20,0.46,0.84,0.16],[0.38,0.60,0.88,1.00],[0.32,0.42,0.58,0.20],[0.95,0.98,1.00,0.32],[0.68,0.78,0.92,0.55],[0.048,0.088,0.36,0.42])],
    [gp([0.06,0.11,0.24,0.14],[0.03,0.06,0.14,0.62],[0.28,0.35,0.48,0.18],[0.64,0.72,0.84,0.25],[0.36,0.43,0.56,0.18],[0.040,0.072,0.34,0.38]),
     gp([0.06,0.11,0.24,0.22],[0.03,0.06,0.14,0.80],[0.11,0.16,0.26,0.24],[0.46,0.56,0.72,0.34],[0.16,0.22,0.34,0.30],[0.040,0.072,0.34,0.38])],
    [gp([0.18,0.24,0.33,0.12],[0.25,0.31,0.40,0.72],[0.38,0.44,0.52,0.54],[0.72,0.78,0.85,0.26],[0.76,0.83,0.91,0.16],[0.036,0.062,0.24,0.28]),
     gp([0.18,0.24,0.33,0.18],[0.25,0.31,0.40,1.00],[0.14,0.18,0.25,0.54],[0.54,0.61,0.70,0.36],[0.76,0.83,0.91,0.16],[0.036,0.062,0.24,0.28])],
    [gp([0.0;4],[0.0,0.0,0.0,0.07],[0.86,0.90,0.94,0.30],[0.93,0.94,0.95,0.09],[0.90,0.94,0.98,0.06],[0.0;4]),
     gp([0.0;4],[0.0,0.0,0.0,0.09],[0.68,0.75,0.83,0.40],[0.79,0.82,0.85,0.14],[0.90,0.94,0.98,0.09],[0.0;4])],
    [gp([0.0;4],[0.0;4],[0.28,0.37,0.48,0.24],[0.52,0.62,0.74,0.46],[0.88,0.94,1.00,0.18],[0.0,0.062,0.0,0.28]),
     gp([0.0;4],[0.0;4],[0.11,0.17,0.26,0.24],[0.32,0.42,0.56,0.56],[0.76,0.87,1.00,0.24],[0.0,0.062,0.0,0.28])],
    [gp([0.0;4],[0.0;4],[0.22,0.27,0.38,0.34],[0.44,0.49,0.62,0.46],[0.88,0.94,1.00,0.18],[0.0,0.095,0.0,0.28]),
     gp([0.0;4],[0.0;4],[0.08,0.11,0.19,0.34],[0.26,0.31,0.46,0.56],[0.76,0.87,1.00,0.24],[0.0,0.095,0.0,0.28])],
    [gp([0.68,0.82,0.96,0.12],[0.0;4],[0.90,0.96,1.00,0.22],[0.97,0.99,1.00,0.18],[0.86,0.95,1.00,0.10],[0.036,0.0,0.34,0.0]),
     gp([0.36,0.54,0.74,0.12],[0.0;4],[0.80,0.92,1.00,0.28],[0.90,0.96,1.00,0.24],[0.86,0.95,1.00,0.14],[0.036,0.0,0.34,0.0])],
    // 9: 霧霾（暖灰黃沉降霾幕，克制底部亮度保字）
    [gp([0.0;4],[0.0,0.0,0.0,0.07],[0.74,0.67,0.50,0.28],[0.94,0.79,0.52,0.14],[0.96,0.85,0.60,0.13],[0.0;4]),
     gp([0.0;4],[0.0,0.0,0.0,0.09],[0.52,0.45,0.31,0.38],[0.86,0.68,0.40,0.18],[0.94,0.82,0.54,0.16],[0.0;4])],
    // 10: 沙塵／沙塵暴（暖橘琥珀風沙＋橫向高速細沙）
    [gp([0.0;4],[0.0,0.0,0.0,0.11],[0.82,0.55,0.26,0.40],[0.96,0.72,0.38,0.22],[1.00,0.82,0.50,0.18],[0.0;4]),
     gp([0.0;4],[0.0,0.0,0.0,0.13],[0.64,0.38,0.16,0.48],[0.90,0.60,0.26,0.26],[0.98,0.76,0.42,0.22],[0.0;4])],
    // 11: 大雨／暴雨（深濃積雨雲＋強高密水滴）
    [gp([0.0;4],[0.0;4],[0.18,0.27,0.40,0.36],[0.40,0.52,0.66,0.54],[0.86,0.94,1.00,0.22],[0.0,0.098,0.0,0.22]),
     gp([0.0;4],[0.0;4],[0.07,0.13,0.22,0.38],[0.24,0.36,0.52,0.62],[0.74,0.86,1.00,0.28],[0.0,0.098,0.0,0.22])],
    // 12: 凍雨／雨夾雪（冷雨雲＋克制邊緣薄霜＋半凝水滴）
    [gp([0.52,0.70,0.86,0.12],[0.0;4],[0.76,0.87,0.96,0.20],[0.88,0.95,1.00,0.44],[0.84,0.94,1.00,0.16],[0.048,0.078,0.30,0.26]),
     gp([0.24,0.40,0.58,0.14],[0.0;4],[0.64,0.78,0.92,0.24],[0.76,0.88,1.00,0.50],[0.76,0.90,1.00,0.20],[0.048,0.078,0.30,0.26])],
    // 13: 冰雹（冷鋼強對流雲＋硬質冰面冷白高光）
    [gp([0.0;4],[0.0;4],[0.26,0.34,0.48,0.34],[0.66,0.78,0.94,0.56],[0.92,0.97,1.00,0.24],[0.0,0.105,0.0,0.24]),
     gp([0.0;4],[0.0;4],[0.11,0.16,0.28,0.38],[0.48,0.62,0.82,0.64],[0.88,0.95,1.00,0.28],[0.0,0.105,0.0,0.24])],
    // 14: 暴雪／大雪（收斂厚冰霜保字＋斜風雪花 Bokeh）
    [gp([0.58,0.76,0.94,0.14],[0.0;4],[0.90,0.96,1.00,0.24],[0.98,1.00,1.00,0.18],[0.88,0.96,1.00,0.12],[0.078,0.0,0.26,0.0]),
     gp([0.28,0.48,0.72,0.15],[0.0;4],[0.78,0.90,1.00,0.26],[0.90,0.96,1.00,0.21],[0.86,0.95,1.00,0.14],[0.078,0.0,0.26,0.0])],
    // 15: 大風／強風／颱風（壓低疾走厚雲＋平行風壓波＋橫吹水霧）
    [gp([0.18,0.36,0.50,0.16],[0.36,0.54,0.66,0.82],[0.34,0.48,0.58,0.34],[0.78,0.89,0.95,0.36],[0.80,0.93,0.98,0.28],[0.22,0.36,0.26,0.30]),
     gp([0.08,0.20,0.32,0.22],[0.14,0.28,0.40,0.98],[0.12,0.22,0.32,0.38],[0.52,0.68,0.80,0.44],[0.68,0.88,0.96,0.34],[0.22,0.36,0.26,0.30])],
];

/// 16 場景物理地表目標與消散係數（全資料驅動，覆蓋全部 16×16 天氣轉場）。
#[derive(Clone, Copy)]
struct SurfaceSpec {
    wet: f32, snow: f32, ice: f32, dust: f32, mist: f32, wind: f32,
    wet_in: f32, dry_mul: f32, melt_mul: f32, wash_mul: f32,
}
const fn ss(
    wet: f32, snow: f32, ice: f32, dust: f32, mist: f32, wind: f32,
    wet_in: f32, dry_mul: f32, melt_mul: f32, wash_mul: f32,
) -> SurfaceSpec {
    SurfaceSpec { wet, snow, ice, dust, mist, wind, wet_in, dry_mul, melt_mul, wash_mul }
}

const SURFACE_SPECS: [SurfaceSpec; WeatherScene::COUNT] = [
    // 0: ClearDay（暖陽快乾、快融雪、驅霧）
    ss(0.00, 0.00, 0.00, 0.00, 0.00, 0.00, 0.04, 1.45, 1.35, 0.65),
    // 1: ClearNight（夜晚慢陰乾、慢融雪）
    ss(0.00, 0.00, 0.00, 0.00, 0.04, 0.00, 0.04, 0.72, 0.45, 0.55),
    // 2: PartlyCloudyDay
    ss(0.00, 0.00, 0.00, 0.00, 0.00, 0.10, 0.04, 1.15, 1.05, 0.65),
    // 3: PartlyCloudyNight
    ss(0.00, 0.00, 0.00, 0.00, 0.05, 0.08, 0.04, 0.68, 0.42, 0.55),
    // 4: Cloudy
    ss(0.00, 0.00, 0.00, 0.00, 0.10, 0.12, 0.04, 0.80, 0.75, 0.60),
    // 5: Fog（凝結微露、極慢蒸發）
    ss(0.26, 0.00, 0.00, 0.00, 1.00, 0.00, 0.03, 0.35, 0.55, 0.45),
    // 6: Rain（慢慢積水、加速融雪、沖刷沙塵）
    ss(0.82, 0.00, 0.00, 0.00, 0.34, 0.25, 0.065, 0.20, 1.75, 2.40),
    // 7: Storm（快速積水、強洗淨）
    ss(0.96, 0.00, 0.00, 0.00, 0.44, 0.70, 0.095, 0.20, 1.90, 3.00),
    // 8: Snow（慢慢積雪）
    ss(0.08, 0.82, 0.12, 0.00, 0.24, 0.20, 0.025, 0.30, 0.15, 1.20),
    // 9: Haze（沉降浮霾）
    ss(0.00, 0.00, 0.00, 0.58, 0.68, 0.06, 0.04, 0.75, 0.70, 0.40),
    // 10: Sandstorm（乾熱吸乾＋厚積沙）
    ss(0.00, 0.00, 0.00, 1.00, 0.52, 0.92, 0.04, 1.75, 1.10, 0.25),
    // 11: HeavyRain（暴雨急速積水）
    ss(1.00, 0.00, 0.00, 0.00, 0.50, 0.58, 0.115, 0.20, 2.10, 3.20),
    // 12: Sleet（凍雨雨夾雪：濕＋薄冰＋淺雪）
    ss(0.68, 0.36, 0.74, 0.00, 0.32, 0.35, 0.060, 0.28, 0.35, 1.80),
    // 13: Hail（冰雹：碎冰堆積＋冷濕）
    ss(0.52, 0.12, 0.94, 0.00, 0.28, 0.58, 0.060, 0.35, 0.50, 2.20),
    // 14: Blizzard（暴雪：快積厚雪＋強雪霧）
    ss(0.06, 1.00, 0.28, 0.00, 0.52, 0.88, 0.025, 0.25, 0.10, 1.50),
    // 15: Windy（大風：加速吹乾＋吹散殘霧）
    ss(0.00, 0.00, 0.00, 0.12, 0.00, 1.00, 0.04, 1.65, 0.95, 1.35),
];

/// 物理地表與懸浮殘留快照（全標量 Copy，零堆配置，供 D2D 與 HLSL 共享）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WeatherSurfaceState {
    pub wetness: f32,
    pub snow_cover: f32,
    pub ice_cover: f32,
    pub dust_cover: f32,
    pub mist_linger: f32,
    pub wind_energy: f32,
    pub melt_drip: f32,
    pub evap_shimmer: f32,
}

impl WeatherSurfaceState {
    pub const ZERO: Self = Self {
        wetness: 0.0, snow_cover: 0.0, ice_cover: 0.0, dust_cover: 0.0,
        mist_linger: 0.0, wind_energy: 0.0, melt_drip: 0.0, evap_shimmer: 0.0,
    };

    fn seeded(target: WeatherScene, prev_hour: Option<WeatherScene>) -> Self {
        let cur = SURFACE_SPECS[target as usize];
        if let Some(prev) = prev_hour.filter(|&p| p != target) {
            let ps = SURFACE_SPECS[prev as usize];
            Self {
                wetness: (ps.wet * 0.85).max(cur.wet * 0.30),
                snow_cover: (ps.snow * 0.85).max(cur.snow * 0.25),
                ice_cover: (ps.ice * 0.82).max(cur.ice * 0.25),
                dust_cover: (ps.dust * 0.82).max(cur.dust * 0.25),
                mist_linger: (ps.mist * 0.78).max(cur.mist * 0.35),
                wind_energy: (ps.wind * 0.75).max(cur.wind * 0.35),
                melt_drip: 0.0,
                evap_shimmer: 0.0,
            }
        } else {
            // 首次檢視正在進行中的降水／沙塵／霧氣時，從約三成自然累積至滿態，呈現「慢慢積水／積雪」過程。
            Self {
                wetness: cur.wet * 0.32,
                snow_cover: cur.snow * 0.28,
                ice_cover: cur.ice * 0.30,
                dust_cover: cur.dust * 0.32,
                mist_linger: cur.mist * 0.40,
                wind_energy: cur.wind * 0.45,
                melt_drip: 0.0,
                evap_shimmer: 0.0,
            }
        }
    }

    pub fn step(&mut self, target: WeatherScene, dt: f32, temp_c: f32) {
        let dt = dt.clamp(0.0, 0.25);
        if dt <= 1e-5 { return; }
        let sp = SURFACE_SPECS[target as usize];
        let temp_melt = ((temp_c + 2.0) / 14.0).clamp(0.35, 1.85);
        let wind_boost = 1.0 + self.wind_energy * 0.55;

        // 1. 積雪：降雪中慢慢堆積；非降雪時慢慢融化並轉化為積水
        let prev_snow = self.snow_cover;
        if sp.snow > self.snow_cover {
            self.snow_cover = (self.snow_cover + 0.055 * dt).min(sp.snow);
        } else if self.snow_cover > sp.snow {
            let melt_rate = 0.044 * sp.melt_mul * temp_melt;
            self.snow_cover = (self.snow_cover - melt_rate * dt).max(sp.snow);
        }
        let melted_snow = (prev_snow - self.snow_cover).max(0.0);

        // 2. 碎冰／薄冰：冰雹／凍雨累積，其餘天氣融化轉積水
        let prev_ice = self.ice_cover;
        if sp.ice > self.ice_cover {
            self.ice_cover = (self.ice_cover + 0.068 * dt).min(sp.ice);
        } else if self.ice_cover > sp.ice {
            let melt_rate = 0.056 * sp.melt_mul * temp_melt;
            self.ice_cover = (self.ice_cover - melt_rate * dt).max(sp.ice);
        }
        let melted_ice = (prev_ice - self.ice_cover).max(0.0);

        // 融雪與融冰注入地表積水，驅動垂滴動畫
        let melt_water = melted_snow * 0.90 + melted_ice * 0.70;
        if melt_water > 0.0 {
            self.wetness = (self.wetness + melt_water).min(0.92);
        }
        let drip_target = if (melted_snow + melted_ice) > 1e-4 {
            ((self.snow_cover + self.ice_cover * 0.7) * 1.4).clamp(0.20, 1.0)
        } else {
            0.0
        };
        self.melt_drip += (drip_target - self.melt_drip) * (dt * 3.2).min(1.0);

        // 3. 積水／水膜：雨中慢慢累積；停雨後依日照與風勢慢慢蒸發變乾
        let prev_wet = self.wetness;
        if sp.wet > self.wetness {
            self.wetness = (self.wetness + sp.wet_in * dt).min(sp.wet);
        } else if self.wetness > sp.wet {
            let evap_rate = 0.042 * sp.dry_mul * wind_boost;
            self.wetness = (self.wetness - evap_rate * dt).max(sp.wet);
        }
        let evap_active = prev_wet > self.wetness + 1e-5
            && matches!(target, WeatherScene::ClearDay | WeatherScene::PartlyCloudyDay);
        let evap_target = if evap_active { self.wetness.min(0.85) } else { 0.0 };
        self.evap_shimmer += (evap_target - self.evap_shimmer) * (dt * 2.4).min(1.0);

        // 4. 沙塵／浮霾：沙塵暴與霧霾堆積，晴朗緩散，降雨快速沖刷洗淨
        if sp.dust > self.dust_cover {
            self.dust_cover = (self.dust_cover + 0.060 * dt).min(sp.dust);
        } else if self.dust_cover > sp.dust {
            self.dust_cover = (self.dust_cover - 0.048 * sp.wash_mul * wind_boost * dt).max(sp.dust);
        }

        // 5. 霧靄／雨後水氣：霧與雨中累積，轉晴或大風緩慢散開
        if sp.mist > self.mist_linger {
            self.mist_linger = (self.mist_linger + 0.065 * dt).min(sp.mist);
        } else if self.mist_linger > sp.mist {
            self.mist_linger = (self.mist_linger - 0.052 * sp.dry_mul * wind_boost * dt).max(sp.mist);
        }

        // 6. 風勢慣性：強風漸起漸歇
        if sp.wind > self.wind_energy {
            self.wind_energy = (self.wind_energy + 0.14 * dt).min(sp.wind);
        } else if self.wind_energy > sp.wind {
            self.wind_energy = (self.wind_energy - 0.10 * dt).max(sp.wind);
        }
    }

    #[inline]
    pub fn has_residual_effects(self) -> bool {
        self.wetness > 0.01 || self.snow_cover > 0.01 || self.ice_cover > 0.01
            || self.dust_cover > 0.01 || self.mist_linger > 0.01
    }
}

/// 太陽與月亮依真實日出／日落與月相計算之卡片歸一化座標與晨昏色溫。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CelestialState {
    pub sun_x: f32,
    pub sun_y: f32,
    pub sun_vis: f32,
    pub sun_warm: f32,
    pub moon_x: f32,
    pub moon_y: f32,
    pub moon_vis: f32,
}

impl CelestialState {
    /// 依當地分鐘數（0..1440）、日出／日落分鐘數與真實月相（0..1）計算太陽與月亮弧線位置。
    pub fn compute(now_mins: f32, sunrise_mins: f32, sunset_mins: f32, moon_phase: f32) -> Self {
        let now = now_mins.rem_euclid(1440.0);
        let sr = sunrise_mins.clamp(0.0, 1380.0);
        let ss = sunset_mins.clamp(sr + 60.0, 1440.0);
        let day_len = (ss - sr).max(60.0);

        // 太陽：東(0.14) -> 正午中天(0.50, y=0.09) -> 西(0.86)，含日出前／日落後 24 分鐘晨昏漸變
        let u_sun = (now - sr) / day_len;
        let u_sc = u_sun.clamp(0.0, 1.0);
        let elev_s = (u_sc * std::f32::consts::PI).sin().max(0.0);
        let twilight_margin = 24.0 / day_len;
        let sun_vis = smoothstep(-twilight_margin, 0.04, u_sun)
            * (1.0 - smoothstep(0.96, 1.0 + twilight_margin, u_sun));
        let sink_s = if u_sun < 0.0 { (-u_sun / twilight_margin).min(1.0) * 0.14 }
            else if u_sun > 1.0 { ((u_sun - 1.0) / twilight_margin).min(1.0) * 0.14 }
            else { 0.0 };
        let sun_x = lerp(0.14, 0.86, u_sc);
        let sun_y = lerp(0.54, 0.09, elev_s.powf(0.80)) + sink_s;
        let sun_warm = (1.0 - elev_s.powf(0.65)).clamp(0.08, 0.96);

        // 月亮：結合真實月相推算月出時間（新月隨日出、滿月隨日落、弦月滯後 ±6h）
        let mp = moon_phase.rem_euclid(1.0);
        let moonrise = (sr + mp * 1440.0).rem_euclid(1440.0);
        let full_w = 0.5 - 0.5 * (mp * std::f32::consts::TAU).cos();
        let moon_dur = lerp(day_len, 1440.0 - day_len, full_w).clamp(480.0, 960.0);
        let elapsed_m = (now - moonrise).rem_euclid(1440.0);
        let moon_margin = 24.0;
        let (u_moon, moon_vis, sink_m) = if elapsed_m <= moon_dur + moon_margin {
            let um = elapsed_m / moon_dur;
            let vis = smoothstep(0.0, 0.04, um)
                * (1.0 - smoothstep(0.96, 1.0 + moon_margin / moon_dur, um));
            let sink = if um > 1.0 { ((um - 1.0) / (moon_margin / moon_dur)).min(1.0) * 0.14 } else { 0.0 };
            (um.clamp(0.0, 1.0), vis, sink)
        } else if elapsed_m >= 1440.0 - moon_margin {
            let pre = (1440.0 - elapsed_m) / moon_margin;
            (0.0, (1.0 - pre).clamp(0.0, 1.0) * 0.45, pre * 0.14)
        } else {
            (0.5, 0.0, 0.18)
        };
        let elev_m = (u_moon * std::f32::consts::PI).sin().max(0.0);
        let moon_x = lerp(0.16, 0.84, u_moon);
        let moon_y = lerp(0.54, 0.14, elev_m.powf(0.82)) + sink_m;

        Self { sun_x, sun_y, sun_vis, sun_warm, moon_x, moon_y, moon_vis }
    }

    /// 針對指定天氣場景輸出注入 HLSL `celestial` 的 4 分量參數 `(x, y, vis, warm)`。
    pub fn for_scene(self, sc: WeatherScene) -> [f32; 4] {
        match sc {
            WeatherScene::ClearDay | WeatherScene::PartlyCloudyDay => {
                // 若 API 判定仍為日間但時鐘略超邊界，保底呈現低垂夕陽／朝陽不突兀消失
                [self.sun_x, self.sun_y, self.sun_vis.max(0.22), self.sun_warm]
            }
            WeatherScene::ClearNight | WeatherScene::PartlyCloudyNight => {
                [self.moon_x, self.moon_y, self.moon_vis, 0.0]
            }
            _ => [self.sun_x, self.sun_y, self.sun_vis, self.sun_warm],
        }
    }
}

#[inline]
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0).max(1e-5)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 取得目標城市當地分鐘數（0.0..1440.0）；若無城市時區則回退本機系統時間。
pub fn current_local_mins(utc_offset_secs: Option<i32>) -> f32 {
    if let Some(off) = utc_offset_secs {
        if let Ok(d) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            return ((d.as_secs_f64() + off as f64).rem_euclid(86_400.0) / 60.0) as f32;
        }
    }
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    st.wHour as f32 * 60.0 + st.wMinute as f32 + st.wSecond as f32 / 60.0
}

/// 統一平滑過渡器（大氣 2.6 秒柔和插值 ＋ 全 16 種天氣物理地表狀態機）。
#[derive(Clone, Copy)]
pub struct WeatherTransition {
    from: WeatherScene,
    to: WeatherScene,
    start_t: f32,
    last_t: f32,
    blend: f32,
    init: bool,
    last_prev_hint: Option<WeatherScene>,
    surface: WeatherSurfaceState,
}

impl WeatherTransition {
    pub const DURATION: f32 = 2.6;
    pub const fn new() -> Self {
        Self {
            from: WeatherScene::ClearDay, to: WeatherScene::ClearDay,
            start_t: 0.0, last_t: 0.0, blend: 1.0, init: false,
            last_prev_hint: None, surface: WeatherSurfaceState::ZERO,
        }
    }
    pub fn current_state(&self) -> (WeatherScene, WeatherScene, f32, WeatherSurfaceState) {
        (self.from, self.to, self.blend, self.surface)
    }

    pub fn update_with_context(
        &mut self,
        target: WeatherScene,
        t: f32,
        prev_hour: Option<WeatherScene>,
        temp_c: f32,
    ) -> (WeatherScene, WeatherScene, f32, WeatherSurfaceState) {
        if !self.init {
            let surface = WeatherSurfaceState::seeded(target, prev_hour);
            *self = Self {
                from: target, to: target, start_t: t, last_t: t, blend: 1.0,
                init: true, last_prev_hint: prev_hour, surface,
            };
            return (target, target, 1.0, self.surface);
        }
        if target != self.to {
            self.from = if self.blend >= 0.5 { self.to } else { self.from };
            self.to = target;
            self.start_t = t;
            self.blend = 0.0;
            self.last_prev_hint = prev_hour;
        } else if prev_hour != self.last_prev_hint {
            // 首次網路請求剛回來且帶有上一小時不同天氣時，平滑補種殘留地表狀態
            self.last_prev_hint = prev_hour;
            if let Some(prev) = prev_hour.filter(|&p| p != target) {
                let seeded = WeatherSurfaceState::seeded(target, Some(prev));
                self.surface.wetness = self.surface.wetness.max(seeded.wetness);
                self.surface.snow_cover = self.surface.snow_cover.max(seeded.snow_cover);
                self.surface.ice_cover = self.surface.ice_cover.max(seeded.ice_cover);
                self.surface.dust_cover = self.surface.dust_cover.max(seeded.dust_cover);
                self.surface.mist_linger = self.surface.mist_linger.max(seeded.mist_linger);
                self.surface.wind_energy = self.surface.wind_energy.max(seeded.wind_energy);
            }
        }
        if self.from != self.to {
            let u = ((t - self.start_t) / Self::DURATION).clamp(0.0, 1.0);
            self.blend = u * u * (3.0 - 2.0 * u);
            if u >= 1.0 { self.from = self.to; self.blend = 1.0; }
        }
        let dt = (t - self.last_t).clamp(0.0, 0.25);
        self.last_t = t;
        self.surface.step(target, dt, temp_c);
        (self.from, self.to, self.blend, self.surface)
    }

    #[cfg(test)]
    pub fn update(&mut self, target: WeatherScene, t: f32) -> (WeatherScene, WeatherScene, f32) {
        let (f, to, b, _) = self.update_with_context(target, t, None, 18.0);
        (f, to, b)
    }
}

#[inline] fn lerp(a: f32, b: f32, t: f32) -> f32 { a + (b - a) * t }
#[inline] fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] { [lerp(a[0], b[0], t), lerp(a[1], b[1], t), lerp(a[2], b[2], t)] }
#[inline] fn lerp4(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] { [lerp(a[0], b[0], t), lerp(a[1], b[1], t), lerp(a[2], b[2], t), lerp(a[3], b[3], t)] }

pub fn blended_sky_backdrop(from: WeatherScene, to: WeatherScene, blend: f32, is_dark: bool) -> SkyStop {
    let (a, b) = (SKY_BACKDROPS[from as usize][usize::from(is_dark)], SKY_BACKDROPS[to as usize][usize::from(is_dark)]);
    if from == to || blend >= 0.999 { b } else {
        SkyStop { top: lerp3(a.top, b.top, blend), bot: lerp3(a.bot, b.bot, blend), top_a: lerp(a.top_a, b.top_a, blend), bot_a: lerp(a.bot_a, b.bot_a, blend) }
    }
}

pub fn blended_gpu_palette(from: WeatherScene, to: WeatherScene, blend: f32, is_dark: bool) -> GpuPalette {
    let (a, b) = (GPU_PALETTES[from as usize][usize::from(is_dark)], GPU_PALETTES[to as usize][usize::from(is_dark)]);
    if from == to || blend >= 0.999 { b } else {
        GpuPalette {
            sky_top: lerp4(a.sky_top, b.sky_top, blend), sky_bot: lerp4(a.sky_bot, b.sky_bot, blend),
            cloud_lo: lerp4(a.cloud_lo, b.cloud_lo, blend), cloud_hi: lerp4(a.cloud_hi, b.cloud_hi, blend),
            accent: lerp4(a.accent, b.accent, blend), cloud_cfg: lerp4(a.cloud_cfg, b.cloud_cfg, blend),
        }
    }
}

#[inline] fn resolve_weather_is_day(live_is_day: bool, icon: WeatherIcon) -> bool {
    match icon { WeatherIcon::ClearDay => true, WeatherIcon::ClearNight => false, _ => live_is_day }
}
#[inline] pub fn storm_flash_pulse(t: f32) -> f32 {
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
#[inline] pub(crate) fn moon_phase_from_unix_secs(unix_secs: f64) -> f32 {
    ((unix_secs - 947_182_440.0) / (29.530_588_67 * 86_400.0)).rem_euclid(1.0) as f32
}
#[inline] pub(crate) fn current_moon_phase() -> f32 {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(947_182_440.0 + 6.0 * 86_400.0);
    moon_phase_from_unix_secs(secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::island::renderer::Rect;
    use crate::weather::WeatherExpandedStyle;

    #[test]
    fn weather_vfx_scenes_transition_cbuffer_and_ledges() {
        assert_eq!(WeatherScene::from_weather(WeatherIcon::PartlyCloudy, true), WeatherScene::PartlyCloudyDay);
        assert_eq!(WeatherScene::from_weather(WeatherIcon::PartlyCloudy, false), WeatherScene::PartlyCloudyNight);
        assert_eq!(WeatherScene::from_weather(WeatherIcon::ClearDay, false), WeatherScene::ClearDay);
        assert_eq!(WeatherScene::from_weather(WeatherIcon::ClearNight, true), WeatherScene::ClearNight);
        assert_eq!(WeatherScene::from_weather_data(WeatherIcon::Fog, "中度霾", true, 8.0), WeatherScene::Haze);
        assert_eq!(WeatherScene::from_weather_data(WeatherIcon::Fog, "沙尘暴", true, 30.0), WeatherScene::Sandstorm);
        assert_eq!(WeatherScene::from_weather_data(WeatherIcon::Rain, "暴雨", true, 22.0), WeatherScene::HeavyRain);
        assert_eq!(WeatherScene::from_weather_data(WeatherIcon::Rain, "冻雨", false, 12.0), WeatherScene::Sleet);
        assert_eq!(WeatherScene::from_weather_data(WeatherIcon::Storm, "雷阵雨夹冰雹", true, 28.0), WeatherScene::Hail);
        assert_eq!(WeatherScene::from_weather_data(WeatherIcon::Snow, "暴雪", true, 34.0), WeatherScene::Blizzard);
        assert_eq!(WeatherScene::from_weather_data(WeatherIcon::Cloudy, "台风", true, 68.0), WeatherScene::Windy);
        assert_eq!(WeatherScene::from_weather_data(WeatherIcon::ClearDay, "晴", true, 42.0), WeatherScene::Windy);
        let mut tr = WeatherTransition::new();
        assert_eq!(tr.update(WeatherScene::ClearDay, 1.0), (WeatherScene::ClearDay, WeatherScene::ClearDay, 1.0));
        assert_eq!(tr.update(WeatherScene::Rain, 1.0).2, 0.0);
        assert!((tr.update(WeatherScene::Rain, 1.0 + WeatherTransition::DURATION * 0.5).2 - 0.5).abs() < 0.05);
        assert_eq!(tr.update(WeatherScene::Rain, 1.0 + WeatherTransition::DURATION + 0.2), (WeatherScene::Rain, WeatherScene::Rain, 1.0));
        assert_eq!(std::mem::size_of::<gpu::WeatherVfxConstants>(), 208);
        assert!((moon_phase_from_unix_secs(947_182_440.0 + 29.530_588_67 * 43_200.0) - 0.50).abs() < 1e-4);
        assert!((0.0..1.0).contains(&current_moon_phase()));
        let pill = Rect { x: 100.0, y: 12.0, w: 360.0, h: 140.0 };
        for style in WeatherExpandedStyle::ALL {
            for l in d2d::collect_ui_ledges(style, pill) {
                assert!(l.x1 >= pill.x && l.x2 <= pill.x + pill.w && l.x2 > l.x1 && l.y >= pill.y && l.y <= pill.y + pill.h);
            }
        }
        assert!((0..540).map(|i| storm_flash_pulse(i as f32 * 0.01)).fold(0.0_f32, f32::max) > 0.65);

        // 驗證太陽東升西落與正午高仰角、晨昏暖色溫，以及滿月夜間移動弧線
        let dawn = CelestialState::compute(390.0, 360.0, 1080.0, 0.5);
        let noon = CelestialState::compute(720.0, 360.0, 1080.0, 0.5);
        let dusk = CelestialState::compute(1050.0, 360.0, 1080.0, 0.5);
        assert!(dawn.sun_x < noon.sun_x && noon.sun_x < dusk.sun_x);
        assert!(noon.sun_y < dawn.sun_y && noon.sun_y < dusk.sun_y);
        assert!(dawn.sun_warm > noon.sun_warm + 0.25 && dusk.sun_warm > noon.sun_warm + 0.25);
        let mid_night = CelestialState::compute(0.0, 360.0, 1080.0, 0.5);
        assert!(mid_night.moon_vis > 0.8 && mid_night.moon_y < 0.22);

        // 驗證全天氣物理過渡：雨慢慢積水 -> 轉晴慢慢變乾；雪慢慢融化 -> 轉積水 -> 變乾；沙塵遇雨快速洗淨
        let mut s_rain = WeatherSurfaceState::ZERO;
        for _ in 0..80 { s_rain.step(WeatherScene::Rain, 0.1, 20.0); }
        let wet_after_rain = s_rain.wetness;
        assert!(wet_after_rain > 0.45);
        for _ in 0..120 { s_rain.step(WeatherScene::ClearDay, 0.1, 24.0); }
        assert!(s_rain.wetness < wet_after_rain * 0.35);

        let mut s_snow = WeatherSurfaceState::seeded(WeatherScene::ClearDay, Some(WeatherScene::Snow));
        let init_snow = s_snow.snow_cover;
        let init_wet = s_snow.wetness;
        for _ in 0..50 { s_snow.step(WeatherScene::ClearDay, 0.1, 14.0); }
        assert!(s_snow.snow_cover < init_snow && s_snow.wetness > init_wet);
        for _ in 0..250 { s_snow.step(WeatherScene::ClearDay, 0.1, 18.0); }
        assert!(s_snow.snow_cover < 0.05 && s_snow.wetness < 0.15);

        let mut s_sand = WeatherSurfaceState::seeded(WeatherScene::Rain, Some(WeatherScene::Sandstorm));
        for _ in 0..60 { s_sand.step(WeatherScene::Rain, 0.1, 18.0); }
        assert!(s_sand.dust_cover < 0.20 && s_sand.wetness > 0.35);

        // 驗證冰雹／大霧／大風等其餘全部 16 場景轉場均平滑收斂且數值合法
        let mut s_hail = WeatherSurfaceState::seeded(WeatherScene::ClearDay, Some(WeatherScene::Hail));
        assert!(s_hail.ice_cover > 0.70);
        for _ in 0..220 { s_hail.step(WeatherScene::ClearDay, 0.1, 20.0); }
        assert!(s_hail.ice_cover < 0.08 && s_hail.wetness < 0.25);

        let mut s_wind_dry = WeatherSurfaceState::seeded(WeatherScene::Windy, Some(WeatherScene::HeavyRain));
        let mut s_calm_dry = WeatherSurfaceState::seeded(WeatherScene::Cloudy, Some(WeatherScene::HeavyRain));
        for _ in 0..60 {
            s_wind_dry.step(WeatherScene::Windy, 0.1, 18.0);
            s_calm_dry.step(WeatherScene::Cloudy, 0.1, 18.0);
        }
        assert!(s_wind_dry.wetness < s_calm_dry.wetness, "Windy should dry puddles faster than Cloudy");

        let all_scenes = [
            WeatherScene::ClearDay, WeatherScene::ClearNight, WeatherScene::PartlyCloudyDay,
            WeatherScene::PartlyCloudyNight, WeatherScene::Cloudy, WeatherScene::Fog,
            WeatherScene::Rain, WeatherScene::Storm, WeatherScene::Snow, WeatherScene::Haze,
            WeatherScene::Sandstorm, WeatherScene::HeavyRain, WeatherScene::Sleet,
            WeatherScene::Hail, WeatherScene::Blizzard, WeatherScene::Windy,
        ];
        let mut st = WeatherSurfaceState::ZERO;
        for &sc in &all_scenes {
            for _ in 0..10 { st.step(sc, 0.1, 15.0); }
            for v in [st.wetness, st.snow_cover, st.ice_cover, st.dust_cover, st.mist_linger, st.wind_energy, st.melt_drip, st.evap_shimmer] {
                assert!(v.is_finite() && (0.0..=1.0).contains(&v));
            }
        }
    }
}
