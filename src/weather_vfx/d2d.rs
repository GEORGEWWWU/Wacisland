//! 全部 8 種天氣的 Direct2D 雙層向量動態引擎（零堆配置）：
//! 1. `draw_weather_background_vfx`：位於文字與數據背後的景深大氣層（太陽、繁星流星、雲層、霧帶、雙層斜雨、樹狀閃電、三層飄雪）。
//! 2. `draw_weather_foreground_vfx`：位於文字與分隔線之後的 UI 邊緣物理互動層（雨滴撞擊拋物線水花與積水珠鏈、頂緣／分隔線立體積雪枕與雪塵、暖金掃光、冷銀月光邊、冷凝微霧珠）。

use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_POINT_2F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext5, ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ELLIPSE,
};

use crate::island::renderer::Rect;
use crate::weather::{WeatherExpandedStyle, WeatherIcon};

use super::{hash12_cpu, storm_flash_pulse};

#[inline]
fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

/// 卡片內的真實水平互動邊界（卡片頂緣屋簷、內部玻璃分隔線、底緣／次橫線）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct UiLedge {
    pub x1: f32,
    pub x2: f32,
    pub y: f32,
    pub rain_slots: usize,
    pub draw_incoming_rain: bool,
    pub is_top_rim: bool,
}

/// 針對三種天氣展開版型（`Atmosphere`、`Hourly`、`Detailed`）精準提取水平碰撞邊界。
pub(crate) fn collect_ui_ledges(style: WeatherExpandedStyle, pill: Rect) -> ([UiLedge; 3], usize) {
    let pad_x = 14.0;
    let inner_w = (pill.w - pad_x * 2.0).max(160.0);
    let top_rim = UiLedge {
        x1: pill.x + 26.0,
        x2: pill.x + pill.w - 26.0,
        y: pill.y + 1.3,
        rain_slots: 12,
        draw_incoming_rain: false,
        is_top_rim: true,
    };

    match style {
        WeatherExpandedStyle::Atmosphere => (
            [
                top_rim,
                UiLedge {
                    x1: pill.x + pad_x,
                    x2: pill.x + pill.w - pad_x,
                    y: pill.y + 72.0,
                    rain_slots: 10,
                    draw_incoming_rain: true,
                    is_top_rim: false,
                },
                UiLedge {
                    x1: pill.x + 28.0,
                    x2: pill.x + pill.w - 28.0,
                    y: pill.y + pill.h - 2.0,
                    rain_slots: 7,
                    draw_incoming_rain: true,
                    is_top_rim: false,
                },
            ],
            3,
        ),
        WeatherExpandedStyle::Hourly => (
            [
                top_rim,
                UiLedge {
                    x1: pill.x + pad_x,
                    x2: pill.x + pill.w - pad_x,
                    y: pill.y + 44.5,
                    rain_slots: 11,
                    draw_incoming_rain: true,
                    is_top_rim: false,
                },
                UiLedge {
                    x1: pill.x + 28.0,
                    x2: pill.x + pill.w - 28.0,
                    y: pill.y + pill.h - 2.0,
                    rain_slots: 6,
                    draw_incoming_rain: true,
                    is_top_rim: false,
                },
            ],
            3,
        ),
        WeatherExpandedStyle::Detailed => {
            let left_w = (inner_w * 0.36).clamp(92.0, 128.0);
            let grid_x = pill.x + pad_x + left_w + 18.0;
            (
                [
                    top_rim,
                    UiLedge {
                        x1: pill.x + pad_x,
                        x2: pill.x + pill.w - pad_x,
                        y: pill.y + 41.0,
                        rain_slots: 10,
                        draw_incoming_rain: true,
                        is_top_rim: false,
                    },
                    UiLedge {
                        x1: grid_x,
                        x2: pill.x + pill.w - pad_x,
                        y: pill.y + 87.0,
                        rain_slots: 6,
                        draw_incoming_rain: true,
                        is_top_rim: false,
                    },
                ],
                3,
            )
        }
    }
}

// ============================================================================
// 第一層：背景大氣動態層（繪於背景漸層之後、文字之前）
// ============================================================================

#[allow(clippy::too_many_arguments)]
pub fn draw_weather_background_vfx(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    stroke: Option<&ID2D1StrokeStyle>,
    icon: WeatherIcon,
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    if alpha <= 0.005 {
        return;
    }
    unsafe {
        match icon {
            WeatherIcon::ClearDay => draw_bg_clear_day(dc, brush, stroke, pill, is_dark, alpha, t),
            WeatherIcon::ClearNight => {
                draw_bg_clear_night(dc, brush, stroke, pill, is_dark, alpha, t)
            }
            WeatherIcon::PartlyCloudy => {
                draw_bg_clouds(dc, brush, stroke, pill, is_dark, alpha, t, false)
            }
            WeatherIcon::Cloudy => draw_bg_clouds(dc, brush, stroke, pill, is_dark, alpha, t, true),
            WeatherIcon::Fog => draw_bg_fog(dc, brush, stroke, pill, is_dark, alpha, t),
            WeatherIcon::Rain => draw_bg_rain(dc, brush, stroke, pill, is_dark, alpha, t, false),
            WeatherIcon::Storm => draw_bg_rain(dc, brush, stroke, pill, is_dark, alpha, t, true),
            WeatherIcon::Snow => draw_bg_snow(dc, brush, stroke, pill, is_dark, alpha, t),
        }
    }
}

/// 晴天（日間）：右上角高曝純白太陽核心 ＋ 柔霧冰白日冕 ＋ 極薄高空捲雲襯底
/// （彩虹色散日暈環、細絲捲雲與對角鏡頭光斑由 HLSL 螢幕空間光學層精準接手）
unsafe fn draw_bg_clear_day(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    _stroke: Option<&ID2D1StrokeStyle>,
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    // 與 weather_vfx.hlsl 中 sun_uv = (0.84, 0.17) 完全同心對齊
    let cx = pill.x + pill.w * 0.84;
    let cy = pill.y + pill.h * 0.17;
    let pulse = 1.0 + 0.04 * (t * 1.1).sin();

    // 1. 廣域晴空冰白日冕到純白高曝核心（去除卡通橘黃與刺線）
    let halos: [(f32, f32, [f32; 3]); 4] = [
        (58.0 * pulse, if is_dark { 0.09 } else { 0.12 }, [0.78, 0.90, 1.0]),
        (34.0 * pulse, if is_dark { 0.16 } else { 0.20 }, [0.92, 0.97, 1.0]),
        (19.0 * pulse, if is_dark { 0.30 } else { 0.36 }, [1.0, 0.99, 0.97]),
        (10.5 * pulse, if is_dark { 0.62 } else { 0.72 }, [1.0, 1.0, 0.99]),
    ];
    for (r, a, rgb) in halos {
        brush.SetColor(&rgba(rgb[0], rgb[1], rgb[2], a * alpha));
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: r,
                radiusY: r,
            },
            brush,
        );
    }

    // 2. 極薄背景高空捲雲紗帶（緩慢向右飄移，與 Shader 細絲捲雲形成景深層次）
    let wisp_rgb = [0.90_f32, 0.96, 1.0];
    for i in 0..3 {
        let fi = i as f32;
        let drift = (t * (0.012 + fi * 0.004) + fi * 0.33).fract();
        let wx = pill.x - 40.0 + drift * (pill.w + 80.0);
        let wy = pill.y + pill.h * (0.18 + fi * 0.16) + (t * 0.35 + fi * 2.1).sin() * 3.0;
        let rx = pill.w * (0.24 + fi * 0.04);
        let ry = 8.0 + fi * 2.5;
        let wisp_a = (if is_dark { 0.045 } else { 0.065 }) * alpha;
        brush.SetColor(&rgba(wisp_rgb[0], wisp_rgb[1], wisp_rgb[2], wisp_a));
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: wx, y: wy },
                radiusX: rx,
                radiusY: ry,
            },
            brush,
        );
    }
}

/// 晴夜：柔月光暈 ＋ 三色溫閃爍星群（含十字星芒）＋ 偶發對角劃過拖尾流星
/// 晴夜：HyperOS 3 實拍柔亮冷月光盤 ＋ 多星等真實色溫閃爍星群 ＋ 雙軌道極細流星
/// （斜向銀河星塵帶、遠星微塵與淡銀藍 22° 月暈環由 HLSL 螢幕空間光學層精準接手）
unsafe fn draw_bg_clear_night(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    stroke: Option<&ID2D1StrokeStyle>,
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    // 與 weather_vfx.hlsl 中 moon_uv = (0.84, 0.19) 完全同心對齊
    let cx = pill.x + pill.w * 0.84;
    let cy = pill.y + pill.h * 0.19;
    let pulse = 1.0 + 0.04 * (t * 0.8).sin();

    // 1. 四層由外到內漸亮的柔和冷月光暈（淘汰硬切幾何彎月，呈現實拍柔和月盤）
    let halos: [(f32, f32, [f32; 3]); 4] = [
        (44.0 * pulse, if is_dark { 0.08 } else { 0.11 }, [0.46, 0.68, 1.0]),
        (24.0 * pulse, if is_dark { 0.15 } else { 0.18 }, [0.68, 0.84, 1.0]),
        (12.5 * pulse, if is_dark { 0.28 } else { 0.32 }, [0.86, 0.93, 1.0]),
        (6.4 * pulse, if is_dark { 0.72 } else { 0.78 }, [0.96, 0.98, 1.0]),
    ];
    for (r, a, rgb) in halos {
        brush.SetColor(&rgba(rgb[0], rgb[1], rgb[2], a * alpha));
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: r,
                radiusY: r,
            },
            brush,
        );
    }

    // 2. 28 顆分星等真實色溫閃爍繁星（主亮星附極細柔和十字星芒）
    let star_palettes: [[f32; 3]; 3] = [
        [0.80, 0.90, 1.0], // 藍白星
        [1.0, 0.99, 0.95], // 純白星
        [1.0, 0.91, 0.74], // 淡暖星
    ];
    for i in 0..28 {
        let s = i as f32;
        let h1 = hash12_cpu(s * 3.17, 7.13);
        let h2 = hash12_cpu(s * 6.41, 29.9);
        let h3 = hash12_cpu(s * 9.73, 61.3);
        let sx = pill.x + 16.0 + (0.12 + h1 * 0.84) * (pill.w - 32.0);
        let sy = pill.y + 7.0 + h2 * (pill.h * 0.78);
        let tw = 0.24 + 0.76 * (0.5 + 0.5 * (t * (1.2 + h3 * 2.4) + h1 * 12.0).sin());
        let rgb = star_palettes[i % 3];
        let is_major = i % 6 == 0;
        let base_a = (if is_dark { 0.68 } else { 0.50 }) * tw * (if is_major { 1.0 } else { 0.72 }) * alpha;
        let r = if is_major { 1.15 + h3 * 0.55 } else { 0.55 + h3 * 0.65 };

        if is_major {
            // 主亮星柔和星暈
            brush.SetColor(&rgba(rgb[0], rgb[1], rgb[2], base_a * 0.24));
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: sx, y: sy },
                    radiusX: r * 2.8,
                    radiusY: r * 2.8,
                },
                brush,
            );
        }

        brush.SetColor(&rgba(rgb[0], rgb[1], rgb[2], base_a));
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: sx, y: sy },
                radiusX: r,
                radiusY: r,
            },
            brush,
        );

        if is_major && tw > 0.55 {
            let arm = 2.4 + tw * 2.4;
            brush.SetColor(&rgba(rgb[0], rgb[1], rgb[2], base_a * 0.42));
            dc.DrawLine(
                D2D_POINT_2F { x: sx - arm, y: sy },
                D2D_POINT_2F { x: sx + arm, y: sy },
                brush,
                0.65,
                stroke,
            );
            dc.DrawLine(
                D2D_POINT_2F { x: sx, y: sy - arm },
                D2D_POINT_2F { x: sx, y: sy + arm },
                brush,
                0.65,
                stroke,
            );
        }
    }

    // 3. 雙軌道極細自然拖尾流星（自右上斜向左下劃過）
    for slot in 0..2 {
        let period = if slot == 0 { 5.2_f32 } else { 8.1_f32 };
        let offset = if slot == 0 { 1.1_f32 } else { 4.4_f32 };
        let cyc = ((t + offset) / period).floor();
        let ph = ((t + offset) / period).rem_euclid(1.0);
        let active_dur = 0.13_f32;
        if ph >= active_dur {
            continue;
        }
        let u = ph / active_dur;
        let env = (u * std::f32::consts::PI).sin().clamp(0.0, 1.0);
        let r1 = hash12_cpu(cyc + slot as f32 * 13.0, 41.7);
        let r2 = hash12_cpu(cyc + slot as f32 * 29.0, 88.3);

        let start_x = pill.x + pill.w * (0.56 + r1 * 0.34);
        let start_y = pill.y + 8.0 + r2 * (pill.h * 0.32);
        let dx = -78.0 - r2 * 38.0;
        let dy = 32.0 + r1 * 22.0;

        let head_x = start_x + dx * u;
        let head_y = start_y + dy * u;
        let tail_u = (u - 0.36).max(0.0);
        let tail_x = start_x + dx * tail_u;
        let tail_y = start_y + dy * tail_u;

        for seg in 0..3 {
            let f0 = seg as f32 / 3.0;
            let f1 = (seg + 1) as f32 / 3.0;
            let p0 = D2D_POINT_2F {
                x: tail_x + (head_x - tail_x) * f0,
                y: tail_y + (head_y - tail_y) * f0,
            };
            let p1 = D2D_POINT_2F {
                x: tail_x + (head_x - tail_x) * f1,
                y: tail_y + (head_y - tail_y) * f1,
            };
            let seg_a = env * (0.12 + 0.24 * f1) * alpha;
            brush.SetColor(&rgba(0.84, 0.93, 1.0, seg_a));
            dc.DrawLine(p0, p1, brush, 0.55 + f1 * 0.65, stroke);
        }

        brush.SetColor(&rgba(1.0, 0.99, 0.97, env * 0.86 * alpha));
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F {
                    x: head_x,
                    y: head_y,
                },
                radiusX: 1.35,
                radiusY: 1.35,
            },
            brush,
        );
    }
}

/// 多雲 / 陰天：汰換卡通橢圓雲團，改以大氣柔光底襯與 HLSL 3D 體積雲海無縫銜接
unsafe fn draw_bg_clouds(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    _stroke: Option<&ID2D1StrokeStyle>,
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
    overcast: bool,
) {
    if !overcast {
        // 多雲：與 weather_vfx.hlsl 中 sun_uv = (0.84, 0.16) 完全同心的藏雲柔白日光暈
        let sx = pill.x + pill.w * 0.84;
        let sy = pill.y + pill.h * 0.16;
        let pulse = 1.0 + 0.05 * (t * 0.95).sin();
        let halos: [(f32, f32, [f32; 3]); 3] = [
            (48.0 * pulse, if is_dark { 0.08 } else { 0.12 }, [0.88, 0.94, 1.0]),
            (25.0 * pulse, if is_dark { 0.15 } else { 0.20 }, [1.0, 0.97, 0.90]),
            (11.0 * pulse, if is_dark { 0.28 } else { 0.34 }, [1.0, 0.99, 0.95]),
        ];
        for (r, a, rgb) in halos {
            brush.SetColor(&rgba(rgb[0], rgb[1], rgb[2], a * alpha));
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: sx, y: sy },
                    radiusX: r,
                    radiusY: r,
                },
                brush,
            );
        }
    } else {
        // 陰天：極柔低飽和壓頂大氣底襯（立體層積雲紋理全交由 HLSL 3D 體積雲呈現）
        let ov_rgb = if is_dark {
            [0.48_f32, 0.56, 0.66]
        } else {
            [0.34_f32, 0.42, 0.52]
        };
        for i in 0..2 {
            let fi = i as f32;
            let shift = (t * (0.18 + fi * 0.06) + fi * 2.4).sin() * 24.0;
            let cx = pill.x + pill.w * (0.34 + fi * 0.36) + shift;
            let cy = pill.y + pill.h * (0.18 + fi * 0.12);
            brush.SetColor(&rgba(
                ov_rgb[0],
                ov_rgb[1],
                ov_rgb[2],
                (if is_dark { 0.06 } else { 0.05 }) * alpha,
            ));
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: pill.w * 0.34,
                    radiusY: pill.h * 0.28,
                },
                brush,
            );
        }
    }
}

/// 霧 / 霾：極柔和超寬漂移霧雲底襯 ＋ 輕盈氣溶膠微光點（搭配 HLSL 毛玻璃與絲綢濃霧）
unsafe fn draw_bg_fog(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    _stroke: Option<&ID2D1StrokeStyle>,
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    let fog_rgb = if is_dark {
        [0.78_f32, 0.84, 0.91]
    } else {
        [0.38_f32, 0.46, 0.56]
    };

    // 4 層超寬無硬邊橫移柔霧雲團
    for i in 0..4 {
        let fi = i as f32;
        let dir = if i % 2 == 0 { 1.0 } else { -1.0 };
        let shift = (t * (0.26 + fi * 0.06) * dir + fi * 1.5).sin() * 26.0;
        let cx = pill.x + pill.w * (0.28 + fi * 0.15) + shift;
        let cy = pill.y + pill.h * (0.24 + fi * 0.20);
        let mist_a = (if is_dark { 0.055 } else { 0.048 }) * alpha;
        brush.SetColor(&rgba(fog_rgb[0], fog_rgb[1], fog_rgb[2], mist_a));
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: pill.w * (0.30 + (fi * 1.3).sin().abs() * 0.08),
                radiusY: 16.0 + fi * 3.5,
            },
            brush,
        );
    }

    // 12 顆極淡懸浮微霧粒子
    for i in 0..12 {
        let s = i as f32;
        let h1 = hash12_cpu(s * 2.13, 19.7);
        let h2 = hash12_cpu(s * 4.71, 53.3);
        let px = pill.x + ((h1 * pill.w + t * (4.5 + h2 * 5.0)).rem_euclid(pill.w));
        let py = pill.y + 10.0 + h2 * (pill.h - 20.0) + (t * 0.55 + s).sin() * 2.5;
        let r = 1.0 + h1 * 1.4;
        brush.SetColor(&rgba(
            fog_rgb[0],
            fog_rgb[1],
            fog_rgb[2],
            (if is_dark { 0.12 } else { 0.09 }) * alpha,
        ));
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: px, y: py },
                radiusX: r,
                radiusY: r,
            },
            brush,
        );
    }
}

/// 雨天 / 雷雨：雙層景深斜向落雨幕 ＋（雷雨時）同相位雲際爆閃與分叉樹狀折線閃電
unsafe fn draw_bg_rain(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    stroke: Option<&ID2D1StrokeStyle>,
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
    is_storm: bool,
) {
    let slope = if is_storm { 0.21 } else { 0.16 };

    // 遠景細雨幕
    let far_col = if is_dark {
        rgba(0.76, 0.86, 0.96, 0.16 * alpha)
    } else {
        rgba(0.18, 0.34, 0.52, 0.14 * alpha)
    };
    brush.SetColor(&far_col);
    let far_count = if is_storm { 24 } else { 18 };
    for i in 0..far_count {
        let s = i as f32;
        let h1 = ((s * 12.9898 + 4.1414).sin() * 43758.5453).fract().abs();
        let h2 = ((s * 78.233 + 1.618).sin() * 24634.6345).fract().abs();
        let speed = 1.25 + h2 * 0.55 + if is_storm { 0.32 } else { 0.0 };
        let prog = (t * speed + h1).fract();
        let start_x = pill.x + 8.0 + h1 * (pill.w - 16.0);
        let travel_y = pill.h + 18.0;
        let ry = pill.y - 12.0 + prog * travel_y;
        let rx = start_x - prog * travel_y * slope;
        let len = 10.0 + h2 * 7.5;
        dc.DrawLine(
            D2D_POINT_2F { x: rx, y: ry },
            D2D_POINT_2F {
                x: rx - len * slope,
                y: ry + len,
            },
            brush,
            0.85,
            stroke,
        );
    }

    // 中景較亮快雨絲
    let mid_col = if is_dark {
        rgba(0.84, 0.92, 1.0, 0.28 * alpha)
    } else {
        rgba(0.14, 0.40, 0.64, 0.24 * alpha)
    };
    brush.SetColor(&mid_col);
    let mid_count = if is_storm { 16 } else { 10 };
    for i in 0..mid_count {
        let s = (i + 37) as f32;
        let h1 = ((s * 39.346 + 11.135).sin() * 43758.5453).fract().abs();
        let h2 = ((s * 93.989 + 6.734).sin() * 24634.6345).fract().abs();
        let speed = 1.75 + h2 * 0.65 + if is_storm { 0.38 } else { 0.0 };
        let prog = (t * speed + h1).fract();
        let start_x = pill.x + 12.0 + h1 * (pill.w - 24.0);
        let travel_y = pill.h + 22.0;
        let ry = pill.y - 14.0 + prog * travel_y;
        let rx = start_x - prog * travel_y * slope;
        let len = 13.5 + h2 * 8.5;
        dc.DrawLine(
            D2D_POINT_2F { x: rx, y: ry },
            D2D_POINT_2F {
                x: rx - len * slope,
                y: ry + len,
            },
            brush,
            1.05,
            stroke,
        );
    }

    // 雷雨：與 HLSL storm_bolt_x_norm(t) 100% 同位置同相位的雙重爆閃雲光 ＋ 主幹分叉折線閃電
    if is_storm {
        let flash = storm_flash_pulse(t);
        if flash > 0.03 {
            let cyc = (t / 5.4).floor();
            let bolt_x_norm = 0.58 + hash12_cpu(cyc, 7.1) * 0.28;
            let bx = pill.x + pill.w * bolt_x_norm;
            let by = pill.y + 6.0;

            // 雲際外爆閃光暈
            brush.SetColor(&rgba(0.84, 0.91, 1.0, flash * 0.24 * alpha));
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: bx - 4.0,
                        y: by + 20.0,
                    },
                    radiusX: 64.0,
                    radiusY: 32.0,
                },
                brush,
            );

            if flash > 0.22 {
                let main_pts = [
                    D2D_POINT_2F { x: bx, y: by },
                    D2D_POINT_2F {
                        x: bx - 7.0,
                        y: by + 13.0,
                    },
                    D2D_POINT_2F {
                        x: bx - 1.5,
                        y: by + 16.0,
                    },
                    D2D_POINT_2F {
                        x: bx - 10.5,
                        y: by + 33.0,
                    },
                    D2D_POINT_2F {
                        x: bx - 5.5,
                        y: by + 36.0,
                    },
                    D2D_POINT_2F {
                        x: bx - 14.0,
                        y: by + 54.0,
                    },
                ];
                let branch_a = [
                    main_pts[1],
                    D2D_POINT_2F {
                        x: bx - 16.0,
                        y: by + 22.0,
                    },
                    D2D_POINT_2F {
                        x: bx - 21.0,
                        y: by + 31.0,
                    },
                ];
                let branch_b = [
                    main_pts[3],
                    D2D_POINT_2F {
                        x: bx + 1.0,
                        y: by + 44.0,
                    },
                ];

                // 電弧外光暈層
                brush.SetColor(&rgba(0.70, 0.86, 1.0, flash * 0.36 * alpha));
                for seg in main_pts.windows(2) {
                    dc.DrawLine(seg[0], seg[1], brush, 3.8, stroke);
                }
                for seg in branch_a.windows(2) {
                    dc.DrawLine(seg[0], seg[1], brush, 2.2, stroke);
                }

                // 電弧熾白核心層
                brush.SetColor(&rgba(1.0, 0.99, 0.90, flash * 0.85 * alpha));
                for seg in main_pts.windows(2) {
                    dc.DrawLine(seg[0], seg[1], brush, 1.35, stroke);
                }
                for seg in branch_a.windows(2) {
                    dc.DrawLine(seg[0], seg[1], brush, 0.85, stroke);
                }
                dc.DrawLine(branch_b[0], branch_b[1], brush, 0.75, stroke);
            }
        }
    }
}

/// 下雪：HyperOS 3 多景深柔焦飄雪（遠景細雪粉 ＋ 中景微風雙層柔暈立體雪片；近景大號失焦雪花由 HLSL 負責）
unsafe fn draw_bg_snow(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    _stroke: Option<&ID2D1StrokeStyle>,
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    let snow_rgb = if is_dark {
        [0.90_f32, 0.96, 1.0]
    } else {
        [0.24_f32, 0.52, 0.80]
    };

    // 1. 遠景細密雪粉（24 顆慢飄）
    brush.SetColor(&rgba(
        snow_rgb[0],
        snow_rgb[1],
        snow_rgb[2],
        (if is_dark { 0.30 } else { 0.24 }) * alpha,
    ));
    for i in 0..24 {
        let s = i as f32;
        let h1 = hash12_cpu(s * 1.93, 13.7);
        let h2 = hash12_cpu(s * 5.21, 41.3);
        let prog = (t * (0.12 + h2 * 0.08) + h1).fract();
        let sway = (t * 0.95 + s * 1.9).sin() * 5.5 - prog * 6.0;
        let sx = pill.x + 12.0 + h1 * (pill.w - 24.0) + sway;
        let sy = pill.y + 4.0 + prog * (pill.h - 10.0);
        if sx < pill.x + 4.0 || sx > pill.x + pill.w - 4.0 {
            continue;
        }
        let r = 0.70 + h2 * 0.50;
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: sx, y: sy },
                radiusX: r,
                radiusY: r,
            },
            brush,
        );
    }

    // 2. 中景微風柔邊雪片（18 顆：外層柔暈＋內層亮白核，汰換生硬直線六角星）
    for i in 0..18 {
        let s = (i + 30) as f32;
        let h1 = hash12_cpu(s * 2.71, 23.1);
        let h2 = hash12_cpu(s * 7.39, 67.7);
        let prog = (t * (0.22 + h2 * 0.11) + h1).fract();
        let wind_x = -prog * 16.0 + (t * (1.35 + h2 * 0.85) + s * 2.3).sin() * 8.0;
        let sx = pill.x + 18.0 + h1 * (pill.w - 26.0) + wind_x;
        let sy = pill.y + 4.0 + prog * (pill.h - 10.0);
        if sx < pill.x + 6.0 || sx > pill.x + pill.w - 6.0 {
            continue;
        }
        let r = 1.35 + h2 * 0.95;
        let base_a = (if is_dark { 0.56 } else { 0.42 }) * alpha;

        // 外層柔焦羽化暈
        brush.SetColor(&rgba(snow_rgb[0], snow_rgb[1], snow_rgb[2], base_a * 0.30));
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: sx, y: sy },
                radiusX: r * 1.95,
                radiusY: r * 1.95,
            },
            brush,
        );

        // 內層晶瑩雪核
        brush.SetColor(&rgba(snow_rgb[0], snow_rgb[1], snow_rgb[2], base_a));
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: sx, y: sy },
                radiusX: r * 0.88,
                radiusY: r * 0.88,
            },
            brush,
        );
    }
}

// ============================================================================
// 第二層：前景 UI 邊緣物理碰撞與光影互動層（繪於文字與分隔線之後）
// ============================================================================

#[allow(clippy::too_many_arguments)]
pub fn draw_weather_foreground_vfx(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    stroke: Option<&ID2D1StrokeStyle>,
    icon: WeatherIcon,
    style: WeatherExpandedStyle,
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    if alpha <= 0.005 {
        return;
    }
    let (ledges, ledge_count) = collect_ui_ledges(style, pill);
    let active_ledges = &ledges[..ledge_count];
    unsafe {
        match icon {
            WeatherIcon::Rain | WeatherIcon::Storm => draw_fg_rain_collision(
                dc,
                brush,
                stroke,
                active_ledges,
                pill,
                is_dark,
                alpha,
                t,
                icon == WeatherIcon::Storm,
            ),
            WeatherIcon::Snow => {
                draw_fg_snow_ledges(dc, brush, active_ledges, pill, is_dark, alpha, t)
            }
            WeatherIcon::ClearDay => {
                draw_fg_sunlit_ledges(dc, brush, stroke, active_ledges, is_dark, alpha, t)
            }
            WeatherIcon::ClearNight => {
                draw_fg_moonlit_ledges(dc, brush, stroke, active_ledges, is_dark, alpha, t)
            }
            WeatherIcon::PartlyCloudy | WeatherIcon::Cloudy => draw_fg_cloud_breeze(
                dc,
                brush,
                stroke,
                active_ledges,
                is_dark,
                alpha,
                t,
                icon == WeatherIcon::Cloudy,
            ),
            WeatherIcon::Fog => draw_fg_fog_condensation(dc, brush, active_ledges, is_dark, alpha, t),
        }
    }
}

/// 雨 / 雷雨前景：完整保留 HyperOS 風格 UI 邊緣重力拋物線飛濺水花 ＋ 積水反光珠鏈
#[allow(clippy::too_many_arguments)]
unsafe fn draw_fg_rain_collision(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    stroke: Option<&ID2D1StrokeStyle>,
    ledges: &[UiLedge],
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
    is_storm: bool,
) {
    let bright_rgb = if is_dark {
        [0.92_f32, 0.96, 1.0]
    } else {
        [0.14_f32, 0.42, 0.68]
    };
    let speed_boost = if is_storm { 1.24 } else { 1.0 };
    let slope = if is_storm { 0.21 } else { 0.16 };

    for (li, l) in ledges.iter().enumerate() {
        let span_x = (l.x2 - l.x1).max(20.0);
        let slots = if is_storm {
            l.rain_slots + 3
        } else {
            l.rain_slots
        };

        // 1. 邊緣呼吸微積水珠鏈
        let bead_count = ((span_x / 18.0) as usize).clamp(5, 18);
        for bi in 0..bead_count {
            let seed = (li * 53 + bi * 17 + 7) as f32;
            let r1 = ((seed * 12.9898).sin() * 43758.5453).fract().abs();
            let r2 = ((seed * 78.233).sin() * 24634.6345).fract().abs();
            if r1 < 0.26 {
                continue;
            }
            let bx = l.x1 + ((bi as f32 + 0.15 + r1 * 0.7) / bead_count as f32) * span_x;
            let pulse = 0.45 + 0.55 * (0.5 + 0.5 * (t * (1.2 + r2 * 1.4) + r1 * 6.28).sin());
            let rx = 0.95 + r2 * 0.85;
            let ry = rx * 0.68;
            let bead_a = (0.20 + 0.30 * pulse) * alpha;
            brush.SetColor(&rgba(bright_rgb[0], bright_rgb[1], bright_rgb[2], bead_a));
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: bx,
                        y: l.y - ry * 0.4,
                    },
                    radiusX: rx,
                    radiusY: ry,
                },
                brush,
            );
        }

        // 2. 雨滴撞擊截斷 ＋ 重力拋物線飛濺水花
        for si in 0..slots {
            let seed = (li * 101 + si * 29 + 3) as f32;
            let h1 = ((seed * 19.19 + 2.71).sin() * 43758.5453).fract().abs();
            let h2 = ((seed * 47.37 + 8.13).sin() * 24634.6345).fract().abs();
            let h3 = ((seed * 83.71 + 5.29).sin() * 19191.3131).fract().abs();

            let cycle_dur = (0.62 + h2 * 0.46) / speed_boost;
            let cycle_idx = ((t / cycle_dur) + h1 * 10.0).floor();
            let phase = ((t / cycle_dur) + h1 * 10.0).fract();

            let hit_hash = ((cycle_idx * 127.1 + seed * 311.7).sin() * 43758.5453)
                .fract()
                .abs();
            let hx = l.x1 + 6.0 + hit_hash * (span_x - 12.0).max(4.0);

            let impact_t = 0.34_f32;
            if l.draw_incoming_rain && phase < impact_t {
                let p = phase / impact_t;
                let fall_h = (l.y - pill.y).clamp(16.0, 48.0);
                let tip_y = l.y - (1.0 - p) * fall_h;
                let tip_x = hx + (l.y - tip_y) * slope;
                let tail_len = 8.5 + h3 * 5.0;
                let tail_y = (tip_y - tail_len).max(pill.y + 1.0);
                let tail_x = tip_x + (tip_y - tail_y) * slope;
                if tip_y > tail_y + 1.0 {
                    let drop_a = (0.18 + 0.24 * p) * alpha;
                    brush.SetColor(&rgba(bright_rgb[0], bright_rgb[1], bright_rgb[2], drop_a));
                    dc.DrawLine(
                        D2D_POINT_2F {
                            x: tail_x,
                            y: tail_y,
                        },
                        D2D_POINT_2F { x: tip_x, y: tip_y },
                        brush,
                        0.95,
                        stroke,
                    );
                }
            }

            let splash_span = 0.42_f32;
            if phase >= impact_t && phase < impact_t + splash_span {
                let u = (phase - impact_t) / splash_span;
                let fade = (1.0 - u) * (1.0 - u);

                if u < 0.45 {
                    let core_u = u / 0.45;
                    let core_a = (1.0 - core_u) * 0.62 * alpha;
                    brush.SetColor(&rgba(bright_rgb[0], bright_rgb[1], bright_rgb[2], core_a));
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F {
                                x: hx,
                                y: l.y - 0.6,
                            },
                            radiusX: 1.1 + core_u * 2.8,
                            radiusY: 0.65 + core_u * 0.5,
                        },
                        brush,
                    );
                }

                let outward_dir = if l.is_top_rim { 0.45 } else { -1.0 };
                let gravity = 28.0_f32;
                let drop_specs: [(f32, f32, f32); 4] = [
                    (-6.8 - h2 * 3.8, 10.5 + h3 * 4.5, 1.05),
                    (6.4 + h3 * 3.8, 10.2 + h2 * 4.2, 1.0),
                    (-2.6 - h1 * 2.5, 13.5 + h2 * 4.0, 0.80),
                    (2.8 + h2 * 2.4, 12.0 + h1 * 3.5, 0.78),
                ];
                let num_drops = if h3 > 0.45 { 4 } else { 3 };
                for &(vx, vy, rad) in drop_specs.iter().take(num_drops) {
                    let dx = vx * u;
                    let dy = if l.is_top_rim {
                        (vy * outward_dir * u + 0.25 * gravity * u * u).max(0.4)
                    } else {
                        -vy * u + 0.5 * gravity * u * u
                    };
                    let px = hx + dx;
                    let py = l.y + dy;
                    if py < pill.y + 0.8 || py > pill.y + pill.h - 1.0 {
                        continue;
                    }
                    let p_a = fade * 0.72 * alpha;
                    brush.SetColor(&rgba(bright_rgb[0], bright_rgb[1], bright_rgb[2], p_a));
                    let r = (rad * (0.55 + 0.45 * (1.0 - u))).max(0.45);
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: px, y: py },
                            radiusX: r,
                            radiusY: r,
                        },
                        brush,
                    );

                    if u < 0.52 && rad > 0.9 {
                        let u_prev = (u - 0.10).max(0.0);
                        let px0 = hx + vx * u_prev;
                        let py0 = l.y
                            + if l.is_top_rim {
                                (vy * outward_dir * u_prev + 0.25 * gravity * u_prev * u_prev)
                                    .max(0.4)
                            } else {
                                -vy * u_prev + 0.5 * gravity * u_prev * u_prev
                            };
                        brush.SetColor(&rgba(
                            bright_rgb[0],
                            bright_rgb[1],
                            bright_rgb[2],
                            p_a * 0.55,
                        ));
                        dc.DrawLine(
                            D2D_POINT_2F { x: px0, y: py0 },
                            D2D_POINT_2F { x: px, y: py },
                            brush,
                            0.75,
                            stroke,
                        );
                    }
                }
            }
        }
    }
}

/// 雪天前景：UI 頂緣與內部分隔線立體積雪枕 ＋ 落雪觸碰分隔線瞬間化開微雪塵
unsafe fn draw_fg_snow_ledges(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    ledges: &[UiLedge],
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    let cap_hi = if is_dark {
        [0.95_f32, 0.98, 1.0]
    } else {
        [0.96_f32, 0.99, 1.0]
    };
    let cap_sh = if is_dark {
        [0.54_f32, 0.76, 0.96]
    } else {
        [0.34_f32, 0.60, 0.86]
    };

    for (li, l) in ledges.iter().enumerate() {
        let span_x = (l.x2 - l.x1).max(20.0);
        // 1. 起伏柔和的積雪小丘鏈（頂緣與分隔線覆蓋薄雪，絕不遮擋字體）
        let mound_count = ((span_x / 22.0) as usize).clamp(4, 14);
        for mi in 0..mound_count {
            let s = (li * 41 + mi * 13 + 5) as f32;
            let r1 = hash12_cpu(s, 17.3);
            let r2 = hash12_cpu(s + 9.1, 61.7);
            if r1 < 0.24 {
                continue;
            }
            let mx = l.x1 + ((mi as f32 + 0.18 + r1 * 0.64) / mound_count as f32) * span_x;
            let breathe = 0.88 + 0.12 * (t * 0.45 + r2 * 6.28).sin();
            let rx = (4.5 + r2 * 6.5) * breathe;
            let ry = if l.is_top_rim {
                1.3 + r1 * 1.1
            } else {
                1.1 + r1 * 0.9
            };
            let my = if l.is_top_rim {
                l.y + ry * 0.35
            } else {
                l.y - ry * 0.35
            };

            // 淺藍冷影底層
            brush.SetColor(&rgba(
                cap_sh[0],
                cap_sh[1],
                cap_sh[2],
                (if is_dark { 0.30 } else { 0.26 }) * alpha,
            ));
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: mx,
                        y: my + 0.45,
                    },
                    radiusX: rx * 1.05,
                    radiusY: ry,
                },
                brush,
            );
            // 純白雪頂高光
            brush.SetColor(&rgba(
                cap_hi[0],
                cap_hi[1],
                cap_hi[2],
                (if is_dark { 0.64 } else { 0.72 }) * alpha,
            ));
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: mx, y: my },
                    radiusX: rx * 0.86,
                    radiusY: ry * 0.78,
                },
                brush,
            );
        }

        // 2. 雪花觸碰分隔線瞬間柔和散開的微雪塵（Snow Puff）
        let puff_slots = 5;
        for si in 0..puff_slots {
            let s = (li * 73 + si * 23 + 11) as f32;
            let h1 = hash12_cpu(s, 33.1);
            let h2 = hash12_cpu(s + 5.7, 71.9);
            let cycle_dur = 1.65 + h2 * 1.1;
            let cyc = ((t / cycle_dur) + h1 * 8.0).floor();
            let ph = ((t / cycle_dur) + h1 * 8.0).fract();
            if ph > 0.38 {
                continue;
            }
            let u = ph / 0.38;
            let fade = (1.0 - u) * (1.0 - u);
            let hx = l.x1 + 10.0 + hash12_cpu(cyc + s, 91.7) * (span_x - 20.0).max(4.0);
            let dir_y = if l.is_top_rim { 1.0 } else { -1.0 };

            for k in 0..3 {
                let spread = (k as f32 - 1.0) * (4.2 + h1 * 3.0);
                let px = hx + spread * u;
                let py = l.y + dir_y * (2.5 + (1.0 - (k as f32 - 1.0).abs() * 0.35) * 4.0) * u;
                if py < pill.y + 1.0 || py > pill.y + pill.h - 1.0 {
                    continue;
                }
                let r = (1.05 - u * 0.55).max(0.45);
                brush.SetColor(&rgba(cap_hi[0], cap_hi[1], cap_hi[2], fade * 0.55 * alpha));
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: px, y: py },
                        radiusX: r,
                        radiusY: r,
                    },
                    brush,
                );
            }
        }
    }
}

/// 晴天前景：頂緣與內部分隔線上滑過的清透日光冰白掃光線（Sunlit Edge Glint）
unsafe fn draw_fg_sunlit_ledges(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    stroke: Option<&ID2D1StrokeStyle>,
    ledges: &[UiLedge],
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    for (li, l) in ledges.iter().take(2).enumerate() {
        let span_x = (l.x2 - l.x1).max(20.0);
        let prog = (t * (0.12 + li as f32 * 0.03) + li as f32 * 0.42).fract();
        let cx = l.x1 + prog * span_x;
        let half_len = (span_x * 0.16).clamp(22.0, 48.0);
        let x0 = (cx - half_len).max(l.x1);
        let x1 = (cx + half_len).min(l.x2);
        if x1 <= x0 + 4.0 {
            continue;
        }
        let env = (prog * std::f32::consts::PI).sin().clamp(0.0, 1.0);
        let g_a = env * (if is_dark { 0.28 } else { 0.24 }) * alpha;
        brush.SetColor(&rgba(0.90, 0.96, 1.0, g_a));
        dc.DrawLine(
            D2D_POINT_2F { x: x0, y: l.y },
            D2D_POINT_2F { x: x1, y: l.y },
            brush,
            if l.is_top_rim { 1.2 } else { 0.9 },
            stroke,
        );
        // 中心日光純白鏡面高光點
        brush.SetColor(&rgba(1.0, 1.0, 1.0, g_a * 1.2));
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: l.y },
                radiusX: 2.2,
                radiusY: 0.85,
            },
            brush,
        );
    }
}

/// 晴夜前景：冷銀月光邊緣反光 ＋ 偶發閃爍前景微星塵
unsafe fn draw_fg_moonlit_ledges(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    stroke: Option<&ID2D1StrokeStyle>,
    ledges: &[UiLedge],
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    for (li, l) in ledges.iter().take(2).enumerate() {
        let span_x = (l.x2 - l.x1).max(20.0);
        let pulse = 0.55 + 0.45 * (t * 0.85 + li as f32 * 1.7).sin();
        let x0 = l.x1 + span_x * 0.52;
        let x1 = l.x2 - 4.0;
        if x1 > x0 {
            brush.SetColor(&rgba(
                0.76,
                0.88,
                1.0,
                pulse * (if is_dark { 0.24 } else { 0.18 }) * alpha,
            ));
            dc.DrawLine(
                D2D_POINT_2F { x: x0, y: l.y },
                D2D_POINT_2F { x: x1, y: l.y },
                brush,
                0.9,
                stroke,
            );
        }
    }
}

/// 多雲 / 陰天前景：偶爾輕拂分隔線的極柔半透明微風流線
unsafe fn draw_fg_cloud_breeze(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    stroke: Option<&ID2D1StrokeStyle>,
    ledges: &[UiLedge],
    is_dark: bool,
    alpha: f32,
    t: f32,
    overcast: bool,
) {
    let rgb = if is_dark {
        if overcast {
            [0.72_f32, 0.78, 0.86]
        } else {
            [0.88_f32, 0.94, 1.0]
        }
    } else {
        [0.24_f32, 0.34, 0.48]
    };

    for (li, l) in ledges.iter().take(2).enumerate() {
        let span_x = (l.x2 - l.x1).max(20.0);
        let prog = (t * (0.16 + li as f32 * 0.05) + li as f32 * 0.37).fract();
        let env = (prog * std::f32::consts::PI).sin().clamp(0.0, 1.0);
        let cx = l.x2 - prog * span_x;
        let x0 = (cx - 24.0).max(l.x1);
        let x1 = (cx + 24.0).min(l.x2);
        if x1 > x0 + 4.0 {
            brush.SetColor(&rgba(
                rgb[0],
                rgb[1],
                rgb[2],
                env * (if is_dark { 0.20 } else { 0.15 }) * alpha,
            ));
            dc.DrawLine(
                D2D_POINT_2F { x: x0, y: l.y - 0.5 },
                D2D_POINT_2F { x: x1, y: l.y - 0.5 },
                brush,
                0.9,
                stroke,
            );
        }
    }
}

/// 霧 / 霾前景：頂緣與分隔線上的極淡冷凝霧珠
unsafe fn draw_fg_fog_condensation(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    ledges: &[UiLedge],
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    let rgb = if is_dark {
        [0.82_f32, 0.88, 0.94]
    } else {
        [0.32_f32, 0.40, 0.50]
    };
    for (li, l) in ledges.iter().take(2).enumerate() {
        let span_x = (l.x2 - l.x1).max(20.0);
        let count = ((span_x / 26.0) as usize).clamp(4, 12);
        for bi in 0..count {
            let s = (li * 37 + bi * 19 + 3) as f32;
            let r1 = hash12_cpu(s, 27.1);
            let r2 = hash12_cpu(s + 4.3, 63.7);
            if r1 < 0.35 {
                continue;
            }
            let bx = l.x1 + ((bi as f32 + 0.2 + r1 * 0.6) / count as f32) * span_x;
            let breath = 0.40 + 0.60 * (0.5 + 0.5 * (t * (0.65 + r2 * 0.6) + r1 * 6.28).sin());
            let r = 0.80 + r2 * 0.65;
            brush.SetColor(&rgba(
                rgb[0],
                rgb[1],
                rgb[2],
                breath * (if is_dark { 0.22 } else { 0.16 }) * alpha,
            ));
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: bx,
                        y: l.y - r * 0.35,
                    },
                    radiusX: r * 1.1,
                    radiusY: r * 0.72,
                },
                brush,
            );
        }
    }
}
