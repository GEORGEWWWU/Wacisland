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

/// 統一平滑過渡器（0.45 秒 smoothstep 插值，取代冗餘狀態機）。
#[derive(Clone, Copy)]
pub struct WeatherTransition { from: WeatherScene, to: WeatherScene, start_t: f32, blend: f32, init: bool }

impl WeatherTransition {
    pub const DURATION: f32 = 0.45;
    pub const fn new() -> Self {
        Self { from: WeatherScene::ClearDay, to: WeatherScene::ClearDay, start_t: 0.0, blend: 1.0, init: false }
    }
    pub fn update(&mut self, target: WeatherScene, t: f32) -> (WeatherScene, WeatherScene, f32) {
        if !self.init { *self = Self { from: target, to: target, start_t: t, blend: 1.0, init: true }; return (target, target, 1.0); }
        if target != self.to {
            self.from = if self.blend >= 0.5 { self.to } else { self.from };
            self.to = target; self.start_t = t; self.blend = 0.0;
        }
        if self.from != self.to {
            let u = ((t - self.start_t) / Self::DURATION).clamp(0.0, 1.0);
            self.blend = u * u * (3.0 - 2.0 * u);
            if u >= 1.0 { self.from = self.to; self.blend = 1.0; }
        }
        (self.from, self.to, self.blend)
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
        assert_eq!(tr.update(WeatherScene::Rain, 2.0), (WeatherScene::Rain, WeatherScene::Rain, 1.0));
        assert_eq!(std::mem::size_of::<gpu::WeatherVfxConstants>(), 176);
        assert!((moon_phase_from_unix_secs(947_182_440.0 + 29.530_588_67 * 43_200.0) - 0.50).abs() < 1e-4);
        assert!((0.0..1.0).contains(&current_moon_phase()));
        let pill = Rect { x: 100.0, y: 12.0, w: 360.0, h: 140.0 };
        for style in WeatherExpandedStyle::ALL {
            for l in d2d::collect_ui_ledges(style, pill) {
                assert!(l.x1 >= pill.x && l.x2 <= pill.x + pill.w && l.x2 > l.x1 && l.y >= pill.y && l.y <= pill.y + pill.h);
            }
        }
        assert!((0..540).map(|i| storm_flash_pulse(i as f32 * 0.01)).fold(0.0_f32, f32::max) > 0.65);
    }
}
