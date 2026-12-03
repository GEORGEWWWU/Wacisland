use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BEZIER_SEGMENT, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW,
    D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext5, ID2D1Factory, ID2D1PathGeometry, ID2D1SolidColorBrush, ID2D1StrokeStyle,
    D2D1_CAP_STYLE_ROUND, D2D1_ELLIPSE, D2D1_LINE_JOIN_ROUND, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES,
};

use crate::gfx::rgba;
use crate::xiaoyu::expression::{AccentVfx, Expression};
use crate::xiaoyu::motion::XiaoyuFrame;
use crate::xiaoyu::rig::{
    Affine2D, EYE_HALF_H, EYE_HALF_W, EYE_REST_X, EYE_REST_Y, HAND_RADIUS_X, HAND_RADIUS_Y,
};

/// Lazily-initialized, zero-per-frame-allocation Direct2D 1.3 vector renderer for Xiaoyu Assistant.
/// All path geometries and stroke styles are created once and reused across frames.
struct CachedXiaoyuGeos {
    body: ID2D1PathGeometry,
    sparkle: ID2D1PathGeometry,
    heart: ID2D1PathGeometry,
    drop: ID2D1PathGeometry,
    smile_small: ID2D1PathGeometry,
    smile_wide: ID2D1PathGeometry,
    frown: ID2D1PathGeometry,
    arc_happy_eye: ID2D1PathGeometry,
    arc_sleepy_eye: ID2D1PathGeometry,
    anger_vein: ID2D1PathGeometry,
    question_mark: ID2D1PathGeometry,
    stroke_round: ID2D1StrokeStyle,
}

pub struct XiaoyuRenderer {
    geos: Option<CachedXiaoyuGeos>,
}

impl XiaoyuRenderer {
    pub fn new() -> Self {
        Self { geos: None }
    }

    /// Releases cached GPU path geometries when Xiaoyu is unused or GPU recovers.
    pub fn clear(&mut self) {
        self.geos = None;
    }

    fn ensure_geos(&mut self, dc: &ID2D1DeviceContext5) -> Option<&CachedXiaoyuGeos> {
        if self.geos.is_none() {
            self.geos = build_cached_geos(dc).ok();
        }
        self.geos.as_ref()
    }

    /// Renders all 3 skeletal nodes (`LeftHand`, `RightHand`, `Body`), dynamic facial expression,
    /// and external accent VFX in GPU vector quality with zero per-frame allocations.
    pub fn draw(
        &mut self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        frame: &XiaoyuFrame<'_>,
        is_dark: bool,
        alpha: f32,
    ) {
        if !frame.visible || alpha <= 0.01 {
            return;
        }
        let Some(geos) = self.ensure_geos(dc) else {
            return;
        };

        let body_fill = rgba(0.99, 0.99, 1.0, alpha);
        let light_outline = rgba(0.16, 0.17, 0.22, 0.34 * alpha);
        let feature_dark = if is_dark {
            rgba(0.075, 0.075, 0.095, 0.98 * alpha)
        } else {
            rgba(0.095, 0.095, 0.125, 0.98 * alpha)
        };
        let specular_white = rgba(1.0, 1.0, 1.0, 0.96 * alpha);
        let blush_pink = rgba(1.0, 0.56, 0.66, 0.52 * alpha);

        unsafe {
            let mut prev = Matrix3x2::default();
            dc.GetTransform(&mut prev);

            // --- Node 1 & Node 2: Floating Left & Right Hands ---
            let hand_ellipse = D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: 0.0, y: 0.0 },
                radiusX: HAND_RADIUS_X,
                radiusY: HAND_RADIUS_Y,
            };
            for hand_tf in [frame.rig.left_hand, frame.rig.right_hand] {
                let m = to_d2d(hand_tf) * prev;
                dc.SetTransform(&m);
                brush.SetColor(&body_fill);
                dc.FillEllipse(&hand_ellipse, brush);
                if !is_dark {
                    brush.SetColor(&light_outline);
                    dc.DrawEllipse(&hand_ellipse, brush, 0.085, Some(&geos.stroke_round));
                }
            }

            // --- Node 0: Body Silhouette + Locked Facial Expression ---
            let body_m = to_d2d(frame.rig.body) * prev;
            dc.SetTransform(&body_m);
            brush.SetColor(&body_fill);
            dc.FillGeometry(&geos.body, brush, None);
            if !is_dark {
                brush.SetColor(&light_outline);
                dc.DrawGeometry(&geos.body, brush, 0.085, Some(&geos.stroke_round));
            }

            draw_face(
                dc,
                brush,
                geos,
                frame.expression,
                frame.eye_openness,
                frame.rig.gaze,
                feature_dark,
                specular_white,
                blush_pink,
                body_fill,
            );

            // Restore base transform for external accent VFX (never distorts Xiaoyu's silhouette)
            dc.SetTransform(&prev);
            draw_accent_vfx(dc, brush, geos, frame, is_dark, alpha, &prev);
            dc.SetTransform(&prev);
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_face(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    geos: &CachedXiaoyuGeos,
    expr: Expression,
    eye_openness: f32,
    gaze: (f32, f32),
    feature_dark: D2D1_COLOR_F,
    specular_white: D2D1_COLOR_F,
    blush_pink: D2D1_COLOR_F,
    body_fill: D2D1_COLOR_F,
) {
    // Subtle pseudo-3D gaze offset inside the body dome
    let gx = gaze.0 * 0.145;
    let gy = gaze.1 * 0.095;
    let lx = -EYE_REST_X + gx;
    let rx = EYE_REST_X + gx;
    let ey = EYE_REST_Y + gy;
    let open = eye_openness.clamp(0.08, 1.0);

    // Optional soft rosy cheek blushes
    if expr.has_cheek_blush() {
        let blush_a = if matches!(expr, Expression::Shy | Expression::Love) {
            0.66
        } else {
            0.44
        };
        brush.SetColor(&rgba(
            blush_pink.r,
            blush_pink.g,
            blush_pink.b,
            blush_pink.a * (blush_a / 0.52),
        ));
        for bx in [lx - 0.20, rx + 0.20] {
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: bx, y: ey + 0.30 },
                    radiusX: 0.135,
                    radiusY: 0.075,
                },
                brush,
            );
        }
    }

    brush.SetColor(&feature_dark);

    match expr {
        Expression::Neutral => {
            // Exact prototype vertical capsule eyes (no mouth)
            draw_pill_eye(dc, brush, lx, ey, EYE_HALF_W, EYE_HALF_H * open);
            draw_pill_eye(dc, brush, rx, ey, EYE_HALF_W, EYE_HALF_H * open);
        }
        Expression::Happy => {
            // Ref #2: cute friendly pill eyes + tiny curved smile
            draw_pill_eye(dc, brush, lx, ey - 0.02, 0.125, 0.215 * open);
            draw_pill_eye(dc, brush, rx, ey - 0.02, 0.125, 0.215 * open);
            draw_geom_at(dc, brush, &geos.smile_small, &geos.stroke_round, gx, ey + 0.28, 1.0, 0.095);
        }
        Expression::BigSmile => {
            // Ref #3: lively eyes + wide beaming happy smile
            draw_pill_eye(dc, brush, lx, ey - 0.05, 0.125, 0.210 * open);
            draw_pill_eye(dc, brush, rx, ey - 0.05, 0.125, 0.210 * open);
            draw_geom_at(dc, brush, &geos.smile_wide, &geos.stroke_round, gx, ey + 0.25, 1.0, 0.10);
        }
        Expression::Smug => {
            // Ref #1 & #4: half-lidded flat-top relaxed/smug eyes + tiny smile
            for ex in [lx, rx] {
                let h = 0.215 * open;
                draw_pill_eye(dc, brush, ex, ey + 0.03, 0.138, h);
                // Crisp flat eyelid top bar masks top of pill cleanly (uses body_fill)
                if open > 0.28 {
                    brush.SetColor(&body_fill);
                    dc.FillRectangle(
                        &D2D_RECT_F {
                            left: ex - 0.16,
                            top: ey + 0.03 - h - 0.04,
                            right: ex + 0.16,
                            bottom: ey + 0.03 - h * 0.28,
                        },
                        brush,
                    );
                    brush.SetColor(&feature_dark);
                    // Crisp top eyelid crease line
                    dc.DrawLine(
                        D2D_POINT_2F { x: ex - 0.155, y: ey + 0.03 - h * 0.28 },
                        D2D_POINT_2F { x: ex + 0.155, y: ey + 0.03 - h * 0.28 },
                        brush,
                        0.065,
                        Some(&geos.stroke_round),
                    );
                }
            }
            draw_geom_at(dc, brush, &geos.smile_small, &geos.stroke_round, gx, ey + 0.30, 0.92, 0.09);
        }
        Expression::Sparkle => {
            // Ref #6: big glossy gleaming eyes with crisp white inner highlight ring + tiny smile
            for ex in [lx, rx] {
                let ry = 0.235 * open;
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: ex, y: ey },
                        radiusX: 0.175,
                        radiusY: ry,
                    },
                    brush,
                );
                if open > 0.42 {
                    brush.SetColor(&specular_white);
                    // Main upper-left catchlight dot
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: ex - 0.055, y: ey - 0.065 * open },
                            radiusX: 0.058,
                            radiusY: 0.062 * open,
                        },
                        brush,
                    );
                    // Secondary tiny lower-right twinkle dot
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: ex + 0.058, y: ey + 0.065 * open },
                            radiusX: 0.026,
                            radiusY: 0.028 * open,
                        },
                        brush,
                    );
                    brush.SetColor(&feature_dark);
                }
            }
            draw_geom_at(dc, brush, &geos.smile_small, &geos.stroke_round, gx, ey + 0.31, 0.92, 0.09);
        }
        Expression::Angry => {
            // Narrowed stern eyes + crisp inward-slanted eyebrows + small frown
            for ex in [lx, rx] {
                draw_pill_eye(dc, brush, ex, ey + 0.04, 0.125, 0.175 * open);
            }
            // Left brow slopes down-right; right brow slopes down-left
            dc.DrawLine(
                D2D_POINT_2F { x: lx - 0.16, y: ey - 0.22 },
                D2D_POINT_2F { x: lx + 0.15, y: ey - 0.10 },
                brush,
                0.09,
                Some(&geos.stroke_round),
            );
            dc.DrawLine(
                D2D_POINT_2F { x: rx + 0.16, y: ey - 0.22 },
                D2D_POINT_2F { x: rx - 0.15, y: ey - 0.10 },
                brush,
                0.09,
                Some(&geos.stroke_round),
            );
            draw_geom_at(dc, brush, &geos.frown, &geos.stroke_round, gx, ey + 0.33, 0.95, 0.09);
        }
        Expression::Sad => {
            // Ref #5: droopy downcast half-lidded eyes + small inverted frown arc
            for (idx, ex) in [lx, rx].iter().enumerate() {
                let h = 0.20 * open;
                draw_pill_eye(dc, brush, *ex, ey + 0.05, 0.132, h);
                if open > 0.30 {
                    brush.SetColor(&body_fill);
                    dc.FillRectangle(
                        &D2D_RECT_F {
                            left: ex - 0.16,
                            top: ey + 0.05 - h - 0.04,
                            right: ex + 0.16,
                            bottom: ey + 0.05 - h * 0.22,
                        },
                        brush,
                    );
                    brush.SetColor(&feature_dark);
                    // Gently drooping outer brows
                    let (y0, y1) = if idx == 0 {
                        (ey - 0.04, ey - 0.12)
                    } else {
                        (ey - 0.12, ey - 0.04)
                    };
                    dc.DrawLine(
                        D2D_POINT_2F { x: ex - 0.145, y: y0 },
                        D2D_POINT_2F { x: ex + 0.145, y: y1 },
                        brush,
                        0.07,
                        Some(&geos.stroke_round),
                    );
                }
            }
            draw_geom_at(dc, brush, &geos.frown, &geos.stroke_round, gx, ey + 0.34, 1.0, 0.09);
        }
        Expression::Speechless => {
            // Deadpan flat horizontal bar eyes + tiny flat straight mouth
            for ex in [lx, rx] {
                dc.DrawLine(
                    D2D_POINT_2F { x: ex - 0.14, y: ey + 0.01 },
                    D2D_POINT_2F { x: ex + 0.14, y: ey + 0.01 },
                    brush,
                    0.095,
                    Some(&geos.stroke_round),
                );
            }
            dc.DrawLine(
                D2D_POINT_2F { x: gx - 0.11, y: ey + 0.31 },
                D2D_POINT_2F { x: gx + 0.11, y: ey + 0.31 },
                brush,
                0.085,
                Some(&geos.stroke_round),
            );
        }
        Expression::Surprised => {
            // Tall wide O-eyes + tiny surprised `o` mouth
            for ex in [lx, rx] {
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: ex, y: ey - 0.03 },
                        radiusX: 0.148,
                        radiusY: 0.245,
                    },
                    brush,
                );
            }
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: gx, y: ey + 0.32 },
                    radiusX: 0.085,
                    radiusY: 0.105,
                },
                brush,
            );
        }
        Expression::Sleepy => {
            // Gently closed drooping curved eyelids (`︶ ︶`) + tiny peaceful dot
            draw_geom_at(dc, brush, &geos.arc_sleepy_eye, &geos.stroke_round, lx, ey + 0.04, 1.0, 0.095);
            draw_geom_at(dc, brush, &geos.arc_sleepy_eye, &geos.stroke_round, rx, ey + 0.04, 1.0, 0.095);
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: gx, y: ey + 0.32 },
                    radiusX: 0.052,
                    radiusY: 0.046,
                },
                brush,
            );
        }
        Expression::Shy => {
            // Soft squinted eyes glancing aside + tiny cute smile
            draw_pill_eye(dc, brush, lx, ey + 0.01, 0.115, 0.175 * open);
            draw_pill_eye(dc, brush, rx, ey + 0.01, 0.115, 0.175 * open);
            draw_geom_at(dc, brush, &geos.smile_small, &geos.stroke_round, gx, ey + 0.29, 0.85, 0.085);
        }
        Expression::Curious => {
            // Asymmetric curious eyes (right eye wider + raised brow) + tiny curious `o`
            draw_pill_eye(dc, brush, lx, ey + 0.02, 0.118, 0.205 * open);
            draw_pill_eye(dc, brush, rx, ey - 0.03, 0.142, 0.265 * open);
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: gx + 0.03, y: ey + 0.32 },
                    radiusX: 0.055,
                    radiusY: 0.062,
                },
                brush,
            );
        }
        Expression::Love => {
            // Beaming happy crescent eyes (`◠ ◠`) + cute smile
            draw_geom_at(dc, brush, &geos.arc_happy_eye, &geos.stroke_round, lx, ey + 0.04, 1.0, 0.10);
            draw_geom_at(dc, brush, &geos.arc_happy_eye, &geos.stroke_round, rx, ey + 0.04, 1.0, 0.10);
            draw_geom_at(dc, brush, &geos.smile_small, &geos.stroke_round, gx, ey + 0.29, 1.0, 0.095);
        }
        Expression::Playful => {
            // Energetic `> <` squeezed playful eyes + wide grin
            // Left eye `>`
            dc.DrawLine(
                D2D_POINT_2F { x: lx - 0.12, y: ey - 0.12 },
                D2D_POINT_2F { x: lx + 0.11, y: ey },
                brush,
                0.095,
                Some(&geos.stroke_round),
            );
            dc.DrawLine(
                D2D_POINT_2F { x: lx + 0.11, y: ey },
                D2D_POINT_2F { x: lx - 0.12, y: ey + 0.12 },
                brush,
                0.095,
                Some(&geos.stroke_round),
            );
            // Right eye `<`
            dc.DrawLine(
                D2D_POINT_2F { x: rx + 0.12, y: ey - 0.12 },
                D2D_POINT_2F { x: rx - 0.11, y: ey },
                brush,
                0.095,
                Some(&geos.stroke_round),
            );
            dc.DrawLine(
                D2D_POINT_2F { x: rx - 0.11, y: ey },
                D2D_POINT_2F { x: rx + 0.12, y: ey + 0.12 },
                brush,
                0.095,
                Some(&geos.stroke_round),
            );
            draw_geom_at(dc, brush, &geos.smile_wide, &geos.stroke_round, gx, ey + 0.25, 0.92, 0.095);
        }
    }
}

#[inline]
unsafe fn draw_pill_eye(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    cx: f32,
    cy: f32,
    hw: f32,
    hh: f32,
) {
    let hh = hh.max(0.036);
    let r = hw.min(hh);
    dc.FillRoundedRectangle(
        &D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: cx - hw,
                top: cy - hh,
                right: cx + hw,
                bottom: cy + hh,
            },
            radiusX: r,
            radiusY: r,
        },
        brush,
    );
}

#[inline]
unsafe fn draw_geom_at(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    geo: &ID2D1PathGeometry,
    stroke: &ID2D1StrokeStyle,
    tx: f32,
    ty: f32,
    scale: f32,
    stroke_w: f32,
) {
    let mut cur = Matrix3x2::default();
    dc.GetTransform(&mut cur);
    let local = Matrix3x2 {
        M11: scale,
        M12: 0.0,
        M21: 0.0,
        M22: scale,
        M31: tx,
        M32: ty,
    };
    dc.SetTransform(&(local * cur));
    dc.DrawGeometry(geo, brush, stroke_w / scale.max(0.1), Some(stroke));
    dc.SetTransform(&cur);
}

/// Draws expressive external accent props (anger vein, raindrops, sparkles, sweat drop, `!`, `?`, `Zzz`, hearts)
/// cleanly around Xiaoyu's head without touching or modifying the core body/hands.
unsafe fn draw_accent_vfx(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    geos: &CachedXiaoyuGeos,
    frame: &XiaoyuFrame<'_>,
    is_dark: bool,
    alpha: f32,
    base_tf: &Matrix3x2,
) {
    let vfx = frame.expression.accent_vfx();
    if vfx == AccentVfx::None || frame.vfx_pop <= 0.01 {
        return;
    }

    let u = frame.rig.unit_dip;
    let t = frame.vfx_time;
    let pop = frame.vfx_pop;
    let (rx, ry) = frame.rig.fx_top_right;
    let (cx, cy) = frame.rig.body_center;

    match vfx {
        AccentVfx::None => {}
        AccentVfx::AngerVein => {
            // Pulsing classic coral-red anime anger vein mark at upper-right of Xiaoyu's head
            let pulse = 1.0 + (t * 8.5).sin() * 0.14;
            let s = u * 0.34 * pop * pulse;
            let m = to_d2d(Affine2D::srt(s, s, 0.18, rx, ry)) * (*base_tf);
            dc.SetTransform(&m);
            brush.SetColor(&rgba(1.0, 0.34, 0.40, 0.96 * alpha));
            dc.DrawGeometry(&geos.anger_vein, brush, 0.28, Some(&geos.stroke_round));
        }
        AccentVfx::Raindrops => {
            // 3 staggered translucent sky-blue raindrops falling from above inside the island!
            let drop_color = if is_dark {
                rgba(0.46, 0.78, 1.0, 0.85 * alpha)
            } else {
                rgba(0.18, 0.56, 0.92, 0.82 * alpha)
            };
            let specs: [(f32, f32, f32); 3] = [(-1.25, 0.0, 0.22), (0.05, 0.36, 0.20), (1.20, 0.68, 0.22)];
            for (x_off, phase_off, sz) in specs {
                let p = (t * 0.88 + phase_off).fract();
                let fade = (p * 4.5).min(1.0) * ((1.0 - p) * 3.2).min(1.0);
                if fade <= 0.02 {
                    continue;
                }
                let dx = cx + x_off * u;
                let dy = cy + (-1.55 + p * 2.55) * u;
                let s = u * sz * pop;
                let m = to_d2d(Affine2D::srt(s, s, 0.0, dx, dy)) * (*base_tf);
                dc.SetTransform(&m);
                brush.SetColor(&rgba(drop_color.r, drop_color.g, drop_color.b, drop_color.a * fade));
                dc.FillGeometry(&geos.drop, brush, None);
            }
        }
        AccentVfx::Sparkles => {
            // Twinkling golden-white 4-point sparkles around upper-right & upper-left
            let gold = if is_dark {
                rgba(1.0, 0.91, 0.56, 0.95 * alpha)
            } else {
                rgba(0.92, 0.66, 0.14, 0.95 * alpha)
            };
            let stars: [(f32, f32, f32, f32); 2] = [
                (rx + u * 0.04, ry - u * 0.02, 0.30, 0.0),
                (cx - u * 1.18, cy - u * 0.72, 0.21, 1.7),
            ];
            for (sx, sy, sz, phase) in stars {
                let tw = 0.68 + 0.32 * (t * 6.0 + phase).sin();
                let s = u * sz * pop * tw;
                let rot = (t * 1.4 + phase).sin() * 0.28;
                let m = to_d2d(Affine2D::srt(s, s, rot, sx, sy)) * (*base_tf);
                dc.SetTransform(&m);
                brush.SetColor(&rgba(gold.r, gold.g, gold.b, gold.a * tw));
                dc.FillGeometry(&geos.sparkle, brush, None);
            }
        }
        AccentVfx::SweatDrop => {
            // Translucent cyan sweat drop sliding gently downward near upper-right temple
            let p = (t * 0.52).fract();
            let slide = p * u * 0.42;
            let fade = (p * 5.0).min(1.0) * ((1.0 - p) * 3.0).min(1.0);
            let s = u * 0.28 * pop;
            let m = to_d2d(Affine2D::srt(s, s, 0.08, rx, ry + slide)) * (*base_tf);
            dc.SetTransform(&m);
            let sweat = if is_dark {
                rgba(0.52, 0.86, 1.0, 0.92 * alpha * fade)
            } else {
                rgba(0.20, 0.62, 0.95, 0.90 * alpha * fade)
            };
            brush.SetColor(&sweat);
            dc.FillGeometry(&geos.drop, brush, None);
            // Tiny crisp specular dot inside the sweat drop
            brush.SetColor(&rgba(1.0, 1.0, 1.0, 0.80 * alpha * fade));
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: -0.22, y: 0.20 },
                    radiusX: 0.16,
                    radiusY: 0.20,
                },
                brush,
            );
        }
        AccentVfx::Exclamation => {
            // Crisp popping `!` at upper-right
            let bob = (t * 9.0).sin() * u * 0.05;
            let s = u * 0.36 * pop;
            let m = to_d2d(Affine2D::srt(s, s, 0.16, rx, ry + bob)) * (*base_tf);
            dc.SetTransform(&m);
            let col = if is_dark {
                rgba(1.0, 0.82, 0.36, 0.96 * alpha)
            } else {
                rgba(0.90, 0.46, 0.10, 0.96 * alpha)
            };
            brush.SetColor(&col);
            dc.DrawLine(
                D2D_POINT_2F { x: 0.0, y: -0.82 },
                D2D_POINT_2F { x: 0.0, y: 0.18 },
                brush,
                0.34,
                Some(&geos.stroke_round),
            );
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: 0.0, y: 0.72 },
                    radiusX: 0.20,
                    radiusY: 0.20,
                },
                brush,
            );
        }
        AccentVfx::QuestionMark => {
            // Curious bobbing `?` at upper-right
            let bob = (t * 4.2).sin() * u * 0.08;
            let s = u * 0.36 * pop;
            let m = to_d2d(Affine2D::srt(s, s, 0.14, rx, ry + bob)) * (*base_tf);
            dc.SetTransform(&m);
            let col = if is_dark {
                rgba(0.62, 0.86, 1.0, 0.95 * alpha)
            } else {
                rgba(0.16, 0.50, 0.86, 0.95 * alpha)
            };
            brush.SetColor(&col);
            dc.DrawGeometry(&geos.question_mark, brush, 0.28, Some(&geos.stroke_round));
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: 0.0, y: 0.76 },
                    radiusX: 0.17,
                    radiusY: 0.17,
                },
                brush,
            );
        }
        AccentVfx::SleepyZzz => {
            // Two staggered tiny vector `Z` marks drifting gently upward-right
            let col = if is_dark {
                rgba(0.76, 0.86, 1.0, 0.90 * alpha)
            } else {
                rgba(0.28, 0.46, 0.78, 0.88 * alpha)
            };
            for (idx, phase_off) in [0.0_f32, 0.50].iter().enumerate() {
                let p = (t * 0.42 + phase_off).fract();
                let fade = (p * 4.0).min(1.0) * ((1.0 - p) * 2.5).min(1.0);
                if fade <= 0.02 {
                    continue;
                }
                let zx = rx + p * u * 0.45 + (p * 6.28).sin() * u * 0.08;
                let zy = ry + u * 0.15 - p * u * 0.85;
                let sz = u * (if idx == 0 { 0.24 } else { 0.18 }) * (0.75 + 0.35 * p) * pop;
                let m = to_d2d(Affine2D::srt(sz, sz, 0.08, zx, zy)) * (*base_tf);
                dc.SetTransform(&m);
                brush.SetColor(&rgba(col.r, col.g, col.b, col.a * fade));
                dc.DrawLine(
                    D2D_POINT_2F { x: -0.65, y: -0.65 },
                    D2D_POINT_2F { x: 0.65, y: -0.65 },
                    brush,
                    0.26,
                    Some(&geos.stroke_round),
                );
                dc.DrawLine(
                    D2D_POINT_2F { x: 0.65, y: -0.65 },
                    D2D_POINT_2F { x: -0.65, y: 0.65 },
                    brush,
                    0.26,
                    Some(&geos.stroke_round),
                );
                dc.DrawLine(
                    D2D_POINT_2F { x: -0.65, y: 0.65 },
                    D2D_POINT_2F { x: 0.65, y: 0.65 },
                    brush,
                    0.26,
                    Some(&geos.stroke_round),
                );
            }
        }
        AccentVfx::FloatingHearts => {
            // Soft coral-pink floating mini hearts rising gently beside head
            let pink = rgba(1.0, 0.48, 0.64, 0.94 * alpha);
            let count = if frame.expression == Expression::Love { 2 } else { 1 };
            for i in 0..count {
                let phase_off = if i == 0 { 0.0 } else { 0.52 };
                let p = (t * 0.56 + phase_off).fract();
                let fade = (p * 4.5).min(1.0) * ((1.0 - p) * 2.8).min(1.0);
                if fade <= 0.02 {
                    continue;
                }
                let hx = if i == 0 {
                    rx + (p * 6.28).sin() * u * 0.10
                } else {
                    cx - u * 1.15 - (p * 6.28).sin() * u * 0.10
                };
                let hy = ry + u * 0.15 - p * u * 0.78;
                let s = u * (if i == 0 { 0.25 } else { 0.20 }) * pop;
                let m = to_d2d(Affine2D::srt(s, s, (p * 6.28).cos() * 0.16, hx, hy)) * (*base_tf);
                dc.SetTransform(&m);
                brush.SetColor(&rgba(pink.r, pink.g, pink.b, pink.a * fade));
                dc.FillGeometry(&geos.heart, brush, None);
            }
        }
    }
}

#[inline]
fn to_d2d(a: Affine2D) -> Matrix3x2 {
    Matrix3x2 {
        M11: a.m11,
        M12: a.m12,
        M21: a.m21,
        M22: a.m22,
        M31: a.dx,
        M32: a.dy,
    }
}

fn build_cached_geos(dc: &ID2D1DeviceContext5) -> windows::core::Result<CachedXiaoyuGeos> {
    unsafe {
        let factory: ID2D1Factory = dc.GetFactory()?;

        // 1. Xiaoyu body silhouette (exact smooth cubic Bezier dome with gentle concave bottom arch)
        let body = factory.CreatePathGeometry()?;
        {
            let sink = body.Open()?;
            sink.BeginFigure(D2D_POINT_2F { x: 0.0, y: -1.00 }, D2D1_FIGURE_BEGIN_FILLED);
            // Right dome -> cheek -> right bottom lobe -> concave bottom center
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: 0.56, y: -1.00 },
                point2: D2D_POINT_2F { x: 0.96, y: -0.62 },
                point3: D2D_POINT_2F { x: 1.02, y: -0.12 },
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: 1.07, y: 0.34 },
                point2: D2D_POINT_2F { x: 1.04, y: 0.82 },
                point3: D2D_POINT_2F { x: 0.78, y: 0.97 },
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: 0.64, y: 1.03 },
                point2: D2D_POINT_2F { x: 0.44, y: 0.98 },
                point3: D2D_POINT_2F { x: 0.24, y: 0.935 },
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: 0.12, y: 0.912 },
                point2: D2D_POINT_2F { x: 0.06, y: 0.908 },
                point3: D2D_POINT_2F { x: 0.0, y: 0.908 },
            });
            // Mirror left side symmetrically back to top peak
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: -0.06, y: 0.908 },
                point2: D2D_POINT_2F { x: -0.12, y: 0.912 },
                point3: D2D_POINT_2F { x: -0.24, y: 0.935 },
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: -0.44, y: 0.98 },
                point2: D2D_POINT_2F { x: -0.64, y: 1.03 },
                point3: D2D_POINT_2F { x: -0.78, y: 0.97 },
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: -1.04, y: 0.82 },
                point2: D2D_POINT_2F { x: -1.07, y: 0.34 },
                point3: D2D_POINT_2F { x: -1.02, y: -0.12 },
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: -0.96, y: -0.62 },
                point2: D2D_POINT_2F { x: -0.56, y: -1.00 },
                point3: D2D_POINT_2F { x: 0.0, y: -1.00 },
            });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
        }

        // 2. 4-point sparkle star (`✦`)
        let sparkle = factory.CreatePathGeometry()?;
        {
            let sink = sparkle.Open()?;
            sink.BeginFigure(D2D_POINT_2F { x: 0.0, y: -1.0 }, D2D1_FIGURE_BEGIN_FILLED);
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: 0.14, y: -0.26 },
                point2: D2D_POINT_2F { x: 0.26, y: -0.14 },
                point3: D2D_POINT_2F { x: 1.0, y: 0.0 },
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: 0.26, y: 0.14 },
                point2: D2D_POINT_2F { x: 0.14, y: 0.26 },
                point3: D2D_POINT_2F { x: 0.0, y: 1.0 },
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: -0.14, y: 0.26 },
                point2: D2D_POINT_2F { x: -0.26, y: 0.14 },
                point3: D2D_POINT_2F { x: -1.0, y: 0.0 },
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: -0.26, y: -0.14 },
                point2: D2D_POINT_2F { x: -0.14, y: -0.26 },
                point3: D2D_POINT_2F { x: 0.0, y: -1.0 },
            });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
        }

        // 3. Cute mini heart (`♥`)
        let heart = factory.CreatePathGeometry()?;
        {
            let sink = heart.Open()?;
            sink.BeginFigure(D2D_POINT_2F { x: 0.0, y: 0.85 }, D2D1_FIGURE_BEGIN_FILLED);
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: -0.95, y: 0.28 },
                point2: D2D_POINT_2F { x: -1.08, y: -0.68 },
                point3: D2D_POINT_2F { x: -0.45, y: -0.82 },
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: -0.12, y: -0.88 },
                point2: D2D_POINT_2F { x: 0.0, y: -0.58 },
                point3: D2D_POINT_2F { x: 0.0, y: -0.42 },
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: 0.0, y: -0.58 },
                point2: D2D_POINT_2F { x: 0.12, y: -0.88 },
                point3: D2D_POINT_2F { x: 0.45, y: -0.82 },
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: 1.08, y: -0.68 },
                point2: D2D_POINT_2F { x: 0.95, y: 0.28 },
                point3: D2D_POINT_2F { x: 0.0, y: 0.85 },
            });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
        }

        // 4. Sleek raindrop / sweat drop (`💧`)
        let drop = factory.CreatePathGeometry()?;
        {
            let sink = drop.Open()?;
            sink.BeginFigure(D2D_POINT_2F { x: 0.0, y: -0.95 }, D2D1_FIGURE_BEGIN_FILLED);
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: 0.42, y: -0.35 },
                point2: D2D_POINT_2F { x: 0.72, y: 0.15 },
                point3: D2D_POINT_2F { x: 0.65, y: 0.52 },
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: 0.56, y: 0.92 },
                point2: D2D_POINT_2F { x: -0.56, y: 0.92 },
                point3: D2D_POINT_2F { x: -0.65, y: 0.52 },
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: -0.72, y: 0.15 },
                point2: D2D_POINT_2F { x: -0.42, y: -0.35 },
                point3: D2D_POINT_2F { x: 0.0, y: -0.95 },
            });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
        }

        // 5. Tiny curved smile (`◡`, Ref #1, #2, #4, #6)
        let smile_small = build_open_curve(&factory, (-0.125, -0.02), (-0.05, 0.09), (0.05, 0.09), (0.125, -0.02))?;

        // 6. Wide beaming smile (Ref #3)
        let smile_wide = build_open_curve(&factory, (-0.34, -0.04), (-0.16, 0.19), (0.16, 0.19), (0.34, -0.04))?;

        // 7. Cute sad / grumpy frown (`∩`, Ref #5)
        let frown = build_open_curve(&factory, (-0.125, 0.05), (-0.05, -0.06), (0.05, -0.06), (0.125, 0.05))?;

        // 8. Happy crescent eye (`◠`)
        let arc_happy_eye = build_open_curve(&factory, (-0.15, 0.04), (-0.07, -0.14), (0.07, -0.14), (0.15, 0.04))?;

        // 9. Sleepy curved eye (`︶`)
        let arc_sleepy_eye = build_open_curve(&factory, (-0.145, -0.04), (-0.06, 0.11), (0.06, 0.11), (0.145, -0.04))?;

        // 10. Classic anime anger vein (`💢` - 4 crisp inward-curved corner marks)
        let anger_vein = factory.CreatePathGeometry()?;
        {
            let sink = anger_vein.Open()?;
            let corners: [((f32, f32), (f32, f32), (f32, f32)); 4] = [
                ((-0.82, -0.22), (-0.22, -0.22), (-0.22, -0.82)),
                ((0.22, -0.82), (0.22, -0.22), (0.82, -0.22)),
                ((0.82, 0.22), (0.22, 0.22), (0.22, 0.82)),
                ((-0.22, 0.82), (-0.22, 0.22), (-0.82, 0.22)),
            ];
            for (p0, ctrl, p1) in corners {
                sink.BeginFigure(D2D_POINT_2F { x: p0.0, y: p0.1 }, D2D1_FIGURE_BEGIN_HOLLOW);
                sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                    point1: D2D_POINT_2F { x: ctrl.0, y: ctrl.1 },
                    point2: D2D_POINT_2F { x: ctrl.0, y: ctrl.1 },
                    point3: D2D_POINT_2F { x: p1.0, y: p1.1 },
                });
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
            }
            sink.Close()?;
        }

        // 11. Question mark hook (`?`)
        let question_mark = factory.CreatePathGeometry()?;
        {
            let sink = question_mark.Open()?;
            sink.BeginFigure(D2D_POINT_2F { x: -0.45, y: -0.48 }, D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: -0.45, y: -1.00 },
                point2: D2D_POINT_2F { x: 0.52, y: -1.00 },
                point3: D2D_POINT_2F { x: 0.50, y: -0.44 },
            });
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: D2D_POINT_2F { x: 0.48, y: -0.06 },
                point2: D2D_POINT_2F { x: 0.0, y: -0.04 },
                point3: D2D_POINT_2F { x: 0.0, y: 0.30 },
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close()?;
        }

        // 12. Shared round cap/join stroke style
        let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            dashCap: D2D1_CAP_STYLE_ROUND,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            miterLimit: 4.0,
            ..Default::default()
        };
        let stroke_round = factory.CreateStrokeStyle(&stroke_props, None)?;

        Ok(CachedXiaoyuGeos {
            body,
            sparkle,
            heart,
            drop,
            smile_small,
            smile_wide,
            frown,
            arc_happy_eye,
            arc_sleepy_eye,
            anger_vein,
            question_mark,
            stroke_round,
        })
    }
}

unsafe fn build_open_curve(
    factory: &ID2D1Factory,
    p0: (f32, f32),
    c1: (f32, f32),
    c2: (f32, f32),
    p1: (f32, f32),
) -> windows::core::Result<ID2D1PathGeometry> {
    let geo = factory.CreatePathGeometry()?;
    let sink = geo.Open()?;
    sink.BeginFigure(D2D_POINT_2F { x: p0.0, y: p0.1 }, D2D1_FIGURE_BEGIN_HOLLOW);
    sink.AddBezier(&D2D1_BEZIER_SEGMENT {
        point1: D2D_POINT_2F { x: c1.0, y: c1.1 },
        point2: D2D_POINT_2F { x: c2.0, y: c2.1 },
        point3: D2D_POINT_2F { x: p1.0, y: p1.1 },
    });
    sink.EndFigure(D2D1_FIGURE_END_OPEN);
    sink.Close()?;
    Ok(geo)
}
