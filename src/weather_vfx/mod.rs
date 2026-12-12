//! 獨立天氣特效模組（`src/weather_vfx`）：
//! 整合 Direct2D 背景／前景邊緣互動與 D3D11 HLSL 螢幕空間光影與折射後處理。

pub mod d2d;
pub mod gpu;

use crate::weather::WeatherIcon;

/// 依即時天氣與圖示種類解析特效晝夜狀態（`ClearDay` 恆為白天、`ClearNight` 恆為夜間，其餘跟隨 `live_is_day`）。
#[inline]
pub fn resolve_weather_is_day(live_is_day: bool, icon: WeatherIcon) -> bool {
    match icon {
        WeatherIcon::ClearDay => true,
        WeatherIcon::ClearNight => false,
        _ => live_is_day,
    }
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
    fn weather_vfx_maps_all_eight_icons_and_resolves_day_night() {
        assert!(!resolve_weather_is_day(false, WeatherIcon::PartlyCloudy));
        assert!(resolve_weather_is_day(true, WeatherIcon::PartlyCloudy));
        assert!(resolve_weather_is_day(false, WeatherIcon::ClearDay));
        assert!(!resolve_weather_is_day(true, WeatherIcon::ClearNight));

        let icons = [
            (WeatherIcon::ClearDay, 0.0),
            (WeatherIcon::ClearNight, 1.0),
            (WeatherIcon::PartlyCloudy, 2.0),
            (WeatherIcon::Cloudy, 3.0),
            (WeatherIcon::Fog, 4.0),
            (WeatherIcon::Rain, 5.0),
            (WeatherIcon::Storm, 6.0),
            (WeatherIcon::Snow, 7.0),
        ];
        for (icon, expected_mode) in icons {
            assert_eq!(weather_icon_to_mode(icon), expected_mode);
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
