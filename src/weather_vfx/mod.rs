//! 獨立天氣特效模組（`src/weather_vfx`）：
//! 整合 Direct2D 背景／前景邊緣互動與 D3D11 HLSL 螢幕空間光影與折射後處理。

pub mod d2d;
pub mod gpu;

use serde::{Deserialize, Serialize};

use crate::weather::WeatherIcon;

/// 設定頁「天气特效预览」下拉選項（預設 `Auto` 隨真實天氣自動切換）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WeatherVfxPreview {
    #[default]
    Auto,
    ClearDay,
    ClearNight,
    PartlyCloudy,
    Cloudy,
    Fog,
    Rain,
    Storm,
    Snow,
}

impl WeatherVfxPreview {
    pub const ALL: [Self; 9] = [
        Self::Auto,
        Self::ClearDay,
        Self::ClearNight,
        Self::PartlyCloudy,
        Self::Cloudy,
        Self::Fog,
        Self::Rain,
        Self::Storm,
        Self::Snow,
    ];

    pub const LABELS_ZH: [&'static str; 9] = [
        "跟随实时天气（默认）",
        "预览：晴朗（日间光束）",
        "预览：晴夜（繁星流星）",
        "预览：多云（体积流云）",
        "预览：阴天（层积阴云）",
        "预览：雾霾（流动浓雾）",
        "预览：雨天（玻璃折射）",
        "预览：雷雨（闪电暴雨）",
        "预览：下雪（结霜积雪）",
    ];

    pub fn label_zh(self) -> &'static str {
        Self::LABELS_ZH[self as usize]
    }

    /// 依設定的預覽模式解析最終生效的天氣特效種類。
    #[inline]
    pub fn resolve(self, actual: WeatherIcon) -> WeatherIcon {
        match self {
            Self::Auto => actual,
            Self::ClearDay => WeatherIcon::ClearDay,
            Self::ClearNight => WeatherIcon::ClearNight,
            Self::PartlyCloudy => WeatherIcon::PartlyCloudy,
            Self::Cloudy => WeatherIcon::Cloudy,
            Self::Fog => WeatherIcon::Fog,
            Self::Rain => WeatherIcon::Rain,
            Self::Storm => WeatherIcon::Storm,
            Self::Snow => WeatherIcon::Snow,
        }
    }

    /// 依預覽模式與實時晝夜狀態解析特效是否為白天（`Auto` 夜間多雲跟隨 `live_is_day = false`）。
    #[inline]
    pub fn resolve_is_day(self, live_is_day: bool, resolved_icon: WeatherIcon) -> bool {
        match self {
            Self::Auto => match resolved_icon {
                WeatherIcon::ClearDay => true,
                WeatherIcon::ClearNight => false,
                _ => live_is_day,
            },
            Self::ClearNight => false,
            _ => true,
        }
    }
}

/// 容錯反序列化：遇到舊版設定檔或未知字串時安全回退 `Auto`。
pub fn deserialize_weather_vfx_preview<'de, D>(
    deserializer: D,
) -> std::result::Result<WeatherVfxPreview, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<WeatherVfxPreview>::deserialize(deserializer)
        .ok()
        .flatten()
        .unwrap_or_default())
}

/// 將 `WeatherIcon` 映射至 `weather_vfx.hlsl` 的 `weather_mode`（0.0..=7.0）。
#[inline]
pub fn weather_icon_to_mode(icon: WeatherIcon) -> f32 {
    match icon {
        WeatherIcon::ClearDay => 0.0,
        WeatherIcon::ClearNight => 1.0,
        WeatherIcon::PartlyCloudy => 2.0,
        WeatherIcon::Cloudy => 3.0,
        WeatherIcon::Fog => 4.0,
        WeatherIcon::Rain => 5.0,
        WeatherIcon::Storm => 6.0,
        WeatherIcon::Snow => 7.0,
    }
}

/// 與 `weather_vfx.hlsl::storm_flash_pulse` 完全同相位的雷雨雙重爆閃脈衝（`[0.0, 1.0]`）。
#[inline]
pub fn storm_flash_pulse(t: f32) -> f32 {
    let ph = (t / 5.4).rem_euclid(1.0);
    let p1 = (-((ph - 0.12) / 0.016).powi(2)).exp();
    let p2 = (-((ph - 0.165) / 0.024).powi(2)).exp() * 0.62;
    let amp = 0.68 + 0.32 * hash12_cpu((t / 5.4).floor(), 19.3);
    ((p1 + p2) * amp).clamp(0.0, 1.0)
}

#[inline]
pub(crate) fn hash12_cpu(x: f32, y: f32) -> f32 {
    let mut px = (x * 0.1031).rem_euclid(1.0);
    let mut py = (y * 0.1031).rem_euclid(1.0);
    let mut pz = px;
    let d = px * (py + 33.33) + py * (pz + 33.33) + pz * (px + 33.33);
    px += d;
    py += d;
    pz += d;
    ((px + py) * pz).rem_euclid(1.0)
}

/// 依 Unix 秒數計算真實天文月相（0.0 新月、0.25 上弦、0.5 滿月、0.75 下弦）。
#[inline]
pub(crate) fn moon_phase_from_unix_secs(unix_secs: f64) -> f32 {
    const KNOWN_NEW_MOON_SECS: f64 = 947_182_440.0; // 2000-01-06 18:14:00 UTC
    const SYNODIC_MONTH_SECS: f64 = 29.530_588_67 * 86_400.0;
    ((unix_secs - KNOWN_NEW_MOON_SECS) / SYNODIC_MONTH_SECS).rem_euclid(1.0) as f32
}

/// 取得目前系統時間對應的真實月相（0.0..1.0）。
#[inline]
pub(crate) fn current_moon_phase() -> f32 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(947_182_440.0 + 6.0 * 86_400.0);
    moon_phase_from_unix_secs(secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::island::renderer::Rect;
    use crate::weather::WeatherExpandedStyle;

    #[test]
    fn weather_vfx_preview_covers_all_eight_icons_and_roundtrips() {
        assert_eq!(WeatherVfxPreview::ALL.len(), 9);
        assert_eq!(WeatherVfxPreview::LABELS_ZH.len(), 9);
        assert_eq!(WeatherVfxPreview::Auto.resolve(WeatherIcon::Snow), WeatherIcon::Snow);
        assert!(!WeatherVfxPreview::Auto.resolve_is_day(false, WeatherIcon::PartlyCloudy));
        assert!(WeatherVfxPreview::Auto.resolve_is_day(true, WeatherIcon::PartlyCloudy));
        assert!(WeatherVfxPreview::PartlyCloudy.resolve_is_day(false, WeatherIcon::PartlyCloudy));
        assert!(!WeatherVfxPreview::ClearNight.resolve_is_day(true, WeatherIcon::ClearNight));

        let icons = [
            (WeatherVfxPreview::ClearDay, WeatherIcon::ClearDay, 0.0),
            (WeatherVfxPreview::ClearNight, WeatherIcon::ClearNight, 1.0),
            (WeatherVfxPreview::PartlyCloudy, WeatherIcon::PartlyCloudy, 2.0),
            (WeatherVfxPreview::Cloudy, WeatherIcon::Cloudy, 3.0),
            (WeatherVfxPreview::Fog, WeatherIcon::Fog, 4.0),
            (WeatherVfxPreview::Rain, WeatherIcon::Rain, 5.0),
            (WeatherVfxPreview::Storm, WeatherIcon::Storm, 6.0),
            (WeatherVfxPreview::Snow, WeatherIcon::Snow, 7.0),
        ];
        for (preview, expected_icon, expected_mode) in icons {
            assert_eq!(preview.resolve(WeatherIcon::ClearDay), expected_icon);
            assert_eq!(weather_icon_to_mode(expected_icon), expected_mode);
            assert!(!preview.label_zh().is_empty());
            let json = serde_json::to_string(&preview).unwrap();
            assert_eq!(serde_json::from_str::<WeatherVfxPreview>(&json).unwrap(), preview);
        }
    }

    #[test]
    fn weather_vfx_cbuffer_alignment_and_ledges_stay_within_pill() {
        assert_eq!(std::mem::size_of::<gpu::WeatherVfxConstants>(), 96);
        assert_eq!(std::mem::size_of::<gpu::WeatherVfxConstants>() % 16, 0);

        let synodic = 29.530_588_67 * 86_400.0;
        let base = 947_182_440.0;
        assert!(moon_phase_from_unix_secs(base).abs() < 1e-4);
        assert!((moon_phase_from_unix_secs(base + synodic * 0.25) - 0.25).abs() < 1e-4);
        assert!((moon_phase_from_unix_secs(base + synodic * 0.50) - 0.50).abs() < 1e-4);
        assert!((moon_phase_from_unix_secs(base + synodic * 0.75) - 0.75).abs() < 1e-4);
        assert!((0.0..1.0).contains(&current_moon_phase()));

        let pill = Rect { x: 100.0, y: 12.0, w: 360.0, h: 140.0 };
        for style in WeatherExpandedStyle::ALL {
            let (ledges, count) = d2d::collect_ui_ledges(style, pill);
            assert_eq!(count, 3);
            for l in &ledges[..count] {
                assert!(l.x1 >= pill.x && l.x2 <= pill.x + pill.w && l.x2 > l.x1);
                assert!(l.y >= pill.y && l.y <= pill.y + pill.h);
            }
        }

        let peak = (0..540)
            .map(|i| {
                let v = storm_flash_pulse(i as f32 * 0.01);
                assert!((0.0..=1.0).contains(&v));
                v
            })
            .fold(0.0_f32, f32::max);
        assert!(peak > 0.65);
    }
}
