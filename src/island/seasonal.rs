//! Seasonal winter decor ("Miniature Snow Kingdom") for the Dynamic Island shell.
//!
//! Rendered strictly between the glass/solid base material and the tint overlay (and
//! always beneath foreground content) so the user's overlay opacity naturally modulates
//! visibility while text, lyrics, and widgets remain crisp.
//!
//! Engineering constraints:
//! - Pure Flat WacDesign 2.0 geometry (no blurry neon or heavy offscreen surfaces).
//! - Zero heap allocations and zero COM allocations per steady frame: fixed-size inline
//!   particle pool (~2.4 KB) + batched `ID2D1PathGeometry` cache keyed by pill rect.
//! - Single reused `ID2D1SolidColorBrush`.

use std::f32::consts::TAU;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext5, ID2D1Factory, ID2D1GeometrySink, ID2D1PathGeometry, ID2D1SolidColorBrush,
    D2D1_ELLIPSE, D2D1_ROUNDED_RECT,
};

use crate::gfx::rgba;
use crate::island::Rect;

const MAX_FLAKES: usize = 84;
const FAR_END: usize = 34;
const MID_END: usize = 64;
const SNOW_SAMPLES: usize = 28;
const SETTLE_DURATION: f32 = 0.36;

#[derive(Clone, Copy)]
struct Snowflake {
    /// Normalized horizontal coordinate in `[0.0, 1.0]`.
    nx: f32,
    /// Vertical offset in DIP from `pill.y` (can be slightly negative when entering).
    y_dip: f32,
    /// Base radius in DIP.
    radius: f32,
    /// Vertical fall speed in DIP/s.
    vy: f32,
    /// Horizontal sway amplitude in DIP/s.
    sway_amp: f32,
    /// Sway angular frequency (rad/s).
    sway_freq: f32,
    /// Initial phase in `[0, TAU)`.
    phase: f32,
    /// Depth layer: 0 = far, 1 = mid, 2 = near.
    layer: u8,
    /// `> 0.0` while gently melting/settling onto the snowbank contour.
    settle_t: f32,
    /// Crisp 6-point flat star crystal (only for selected near-layer flakes in expanded view).
    crystal: bool,
}

impl Default for Snowflake {
    fn default() -> Self {
        Self {
            nx: 0.5,
            y_dip: 0.0,
            radius: 1.0,
            vy: 18.0,
            sway_amp: 5.0,
            sway_freq: 1.6,
            phase: 0.0,
            layer: 0,
            settle_t: 0.0,
            crystal: false,
        }
    }
}

struct CachedWinterScene {
    key: [u32; 4],
    back: ID2D1PathGeometry,
    mid: ID2D1PathGeometry,
    front: ID2D1PathGeometry,
    back_pines: Option<ID2D1PathGeometry>,
    back_pine_caps: Option<ID2D1PathGeometry>,
    front_pines: Option<ID2D1PathGeometry>,
    front_pine_caps: Option<ID2D1PathGeometry>,
    cabin_roofs: Option<ID2D1PathGeometry>,
    cabin_snow_roofs: Option<ID2D1PathGeometry>,
}

pub struct SeasonalWinter {
    flakes: [Snowflake; MAX_FLAKES],
    time: f32,
    rng: u32,
    initialized: bool,
    last_pill_h: f32,
    cached_scene: Option<CachedWinterScene>,
}

impl SeasonalWinter {
    pub fn new() -> Self {
        Self {
            flakes: [Snowflake::default(); MAX_FLAKES],
            time: 0.0,
            rng: 0x2027_1225,
            initialized: false,
            last_pill_h: 28.0,
            cached_scene: None,
        }
    }

    pub fn release_resources(&mut self) {
        self.cached_scene = None;
    }

    fn next_u32(&mut self) -> u32 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        x
    }

    fn next_f32(&mut self) -> f32 {
        (self.next_u32() >> 8) as f32 * (1.0 / 16_777_216.0)
    }

    fn init_flakes(&mut self, pill_h: f32) {
        let h = pill_h.max(24.0);
        for i in 0..MAX_FLAKES {
            let layer = if i < FAR_END {
                0
            } else if i < MID_END {
                1
            } else {
                2
            };
            let mut f = self.spawn_flake(layer, h, true);
            f.y_dip = self.next_f32() * h;
            self.flakes[i] = f;
        }
        self.last_pill_h = h;
        self.initialized = true;
    }

    fn spawn_flake(&mut self, layer: u8, pill_h: f32, initial: bool) -> Snowflake {
        let nx = self.next_f32();
        let r_rand = self.next_f32();
        let s_rand = self.next_f32();
        let p_rand = self.next_f32();
        let f_rand = self.next_f32();
        let c_rand = self.next_f32();

        let h_boost = 1.0 + ((pill_h - 28.0).clamp(0.0, 180.0) / 180.0) * 0.42;
        let (radius, vy, sway_amp, sway_freq) = match layer {
            0 => (
                0.65 + r_rand * 0.42,
                (9.0 + s_rand * 6.5) * h_boost,
                3.0 + f_rand * 4.5,
                1.1 + f_rand * 0.9,
            ),
            1 => (
                1.05 + r_rand * 0.58,
                (16.0 + s_rand * 10.0) * h_boost,
                5.5 + f_rand * 7.5,
                1.5 + f_rand * 1.1,
            ),
            _ => (
                1.50 + r_rand * 0.80,
                (25.0 + s_rand * 14.0) * h_boost,
                8.0 + f_rand * 10.5,
                1.9 + f_rand * 1.3,
            ),
        };
        let y_dip = if initial {
            0.0
        } else {
            -radius * 2.0 - self.next_f32() * 6.0
        };
        Snowflake {
            nx,
            y_dip,
            radius,
            vy,
            sway_amp,
            sway_freq,
            phase: p_rand * TAU,
            layer,
            settle_t: 0.0,
            crystal: layer == 2 && c_rand < 0.36,
        }
    }

    /// Advance the winter snowfall simulation by `dt` seconds.
    pub fn step(&mut self, dt: f32, pill: Rect) {
        let dt = dt.clamp(0.0, 0.05);
        let pill_w = pill.w.max(40.0);
        let pill_h = pill.h.max(20.0);
        if !self.initialized {
            self.init_flakes(pill_h);
        }

        if (pill_h - self.last_pill_h).abs() > 0.5 && self.last_pill_h > 10.0 {
            let ratio = pill_h / self.last_pill_h;
            for f in &mut self.flakes {
                if f.settle_t <= 0.0 {
                    f.y_dip *= ratio;
                } else {
                    f.settle_t = 0.0;
                    f.y_dip = pill_h - snow_depth_at(f.nx, pill_h, f.layer);
                }
            }
        }
        self.last_pill_h = pill_h;
        self.time = (self.time + dt) % 3600.0;

        let breeze = (self.time * 0.37).sin() * 4.5 + (self.time * 0.13).cos() * 2.5;
        let inv_w = 1.0 / pill_w;

        for i in 0..MAX_FLAKES {
            let mut f = self.flakes[i];
            if f.settle_t > 0.0 {
                f.settle_t += dt;
                if f.settle_t >= SETTLE_DURATION {
                    self.flakes[i] = self.spawn_flake(f.layer, pill_h, false);
                } else {
                    self.flakes[i] = f;
                }
                continue;
            }

            f.y_dip += f.vy * dt;
            let sway_vx = (self.time * f.sway_freq + f.phase).sin() * f.sway_amp
                + breeze * (0.45 + f.layer as f32 * 0.28);
            f.nx = (f.nx + sway_vx * dt * inv_w).rem_euclid(1.0);

            let land_y = pill_h - snow_depth_at(f.nx, pill_h, f.layer) + f.radius * 0.35;
            if f.y_dip >= land_y {
                f.y_dip = land_y;
                f.settle_t = 0.001;
            }
            self.flakes[i] = f;
        }
    }

    /// Render the miniature snow kingdom inside `pill`.
    /// Caller must have clipped `dc` to the pill outline (or rounded rect).
    /// `opacity` modulates overall decor intensity (e.g. for LiquidGlass / Solid layering).
    pub fn draw(
        &mut self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        pill: Rect,
        is_dark: bool,
        opacity: f32,
        animated: bool,
    ) {
        if opacity <= 0.01 || pill.w < 24.0 || pill.h < 14.0 {
            return;
        }
        if !self.initialized {
            self.init_flakes(pill.h);
        }

        let expand_mix = smoothstep(42.0, 126.0, pill.h);
        let active_count = active_flake_count(pill.w, pill.h);
        let pal = WinterPalette::for_theme(is_dark);
        self.ensure_scene(dc, pill, expand_mix);

        unsafe {
            // 1. Far-layer snowflakes (behind the snow hills for atmospheric depth).
            self.draw_flake_layer(dc, brush, pill, 0, active_count, expand_mix, pal, opacity);

            // 3. Back snowbank ridge + distant miniature pine grove (cached single-call geometries).
            if let Some(ref scene) = self.cached_scene {
                brush.SetColor(&scale_alpha(pal.hill_back, opacity));
                dc.FillGeometry(&scene.back, brush, None);

                if let Some(ref pines) = scene.back_pines {
                    brush.SetColor(&scale_alpha(pal.pine_back, opacity * (0.72 + expand_mix * 0.28)));
                    dc.FillGeometry(pines, brush, None);
                }
                if let Some(ref caps) = scene.back_pine_caps {
                    brush.SetColor(&scale_alpha(pal.snow_cap, opacity * (0.70 + expand_mix * 0.30)));
                    dc.FillGeometry(caps, brush, None);
                }
            }

            // 4. Mid-layer snowflakes (between back and front hills).
            self.draw_flake_layer(dc, brush, pill, 1, active_count, expand_mix, pal, opacity);

            // 5. Mid snowbank ridge + closer pines + miniature A-frame village cabins.
            if let Some(ref scene) = self.cached_scene {
                brush.SetColor(&scale_alpha(pal.hill_mid, opacity));
                dc.FillGeometry(&scene.mid, brush, None);

                let vis = smoothstep(0.14, 0.55, expand_mix) * opacity;
                if vis > 0.01 {
                    if let Some(ref pines) = scene.front_pines {
                        brush.SetColor(&scale_alpha(pal.pine_front, vis));
                        dc.FillGeometry(pines, brush, None);
                    }
                    if let Some(ref caps) = scene.front_pine_caps {
                        brush.SetColor(&scale_alpha(pal.snow_cap, vis));
                        dc.FillGeometry(caps, brush, None);
                    }
                    self.draw_cabin_bodies_and_smoke(dc, brush, pill, pal, vis, animated);
                    if let Some(ref roofs) = scene.cabin_roofs {
                        brush.SetColor(&scale_alpha(pal.cabin_roof, vis));
                        dc.FillGeometry(roofs, brush, None);
                    }
                    if let Some(ref sroofs) = scene.cabin_snow_roofs {
                        brush.SetColor(&scale_alpha(pal.snow_cap, vis));
                        dc.FillGeometry(sroofs, brush, None);
                    }
                }

                // 6. Front snowbank ridge (thickest crisp snow floor) + light-mode soft contour rim.
                if !is_dark {
                    brush.SetColor(&scale_alpha(pal.front_rim, opacity));
                    dc.DrawGeometry(&scene.front, brush, 0.9, None);
                }
                brush.SetColor(&scale_alpha(pal.hill_front, opacity));
                dc.FillGeometry(&scene.front, brush, None);
            }

            // 7. Foreground miniature snowman (expanded mode) & subtle crest glints.
            if expand_mix > 0.22 && pill.w >= 250.0 {
                self.draw_snowman(dc, brush, pill, expand_mix, pal, opacity);
            }
            self.draw_crest_glints(dc, brush, pill, expand_mix, pal, opacity, animated);

            // 8. Near-layer crisp snowflakes & delicate 6-spoke flat snow crystals.
            self.draw_flake_layer(dc, brush, pill, 2, active_count, expand_mix, pal, opacity);
        }
    }

    fn ensure_scene(&mut self, dc: &ID2D1DeviceContext5, pill: Rect, expand_mix: f32) {
        let key = [
            (pill.x * 4.0).round() as i32 as u32,
            (pill.y * 4.0).round() as i32 as u32,
            (pill.w * 4.0).round() as i32 as u32,
            (pill.h * 4.0).round() as i32 as u32,
        ];
        if self.cached_scene.as_ref().is_some_and(|c| c.key == key) {
            return;
        }
        let Ok(factory) = (unsafe { dc.GetFactory() }) else {
            return;
        };
        let (Ok(back), Ok(mid), Ok(front)) = (
            build_snowbank_geometry(&factory, pill, 0),
            build_snowbank_geometry(&factory, pill, 1),
            build_snowbank_geometry(&factory, pill, 2),
        ) else {
            return;
        };

        let (back_pines, back_pine_caps) = if pill.w >= 108.0 {
            let specs: &[(f32, f32)] = if expand_mix > 0.25 {
                &[
                    (0.065, 1.05),
                    (0.105, 0.80),
                    (0.205, 0.72),
                    (0.790, 0.76),
                    (0.895, 0.88),
                    (0.935, 1.08),
                ]
            } else if pill.w >= 175.0 {
                &[(0.065, 0.90), (0.105, 0.70), (0.905, 0.75), (0.940, 0.92)]
            } else {
                &[(0.085, 0.82), (0.915, 0.85)]
            };
            let base_h = 4.8 + expand_mix * 11.5;
            build_pines_batch(&factory, pill, 0, specs, base_h, 0.62, 1.4)
        } else {
            (None, None)
        };

        let (front_pines, front_pine_caps, cabin_roofs, cabin_snow_roofs) =
            if expand_mix > 0.14 && pill.w >= 190.0 {
                let fg_specs: &[(f32, f32)] = if pill.w >= 320.0 {
                    &[(0.055, 0.92), (0.195, 0.78), (0.810, 0.74), (0.948, 0.96)]
                } else {
                    &[(0.065, 0.88), (0.935, 0.90)]
                };
                let fg_base_h = 12.5 + (pill.h - 140.0).clamp(0.0, 120.0) * 0.045;
                let (fp, fpc) = build_pines_batch(&factory, pill, 1, fg_specs, fg_base_h, 0.64, 1.5);
                let (cr, csr) = build_cabin_roofs_batch(&factory, pill);
                (fp, fpc, cr, csr)
            } else {
                (None, None, None, None)
            };

        self.cached_scene = Some(CachedWinterScene {
            key,
            back,
            mid,
            front,
            back_pines,
            back_pine_caps,
            front_pines,
            front_pine_caps,
            cabin_roofs,
            cabin_snow_roofs,
        });
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_flake_layer(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        pill: Rect,
        layer: u8,
        active_count: usize,
        expand_mix: f32,
        pal: WinterPalette,
        opacity: f32,
    ) {
        let (start, end) = match layer {
            0 => (0, FAR_END),
            1 => (FAR_END, MID_END),
            _ => (MID_END, MAX_FLAKES),
        };
        let layer_quota = ((end - start) * active_count / MAX_FLAKES).max(4).min(end - start);
        let base_color = match layer {
            0 => pal.flake_far,
            1 => pal.flake_mid,
            _ => pal.flake_near,
        };
        let size_scale = 0.78 + expand_mix * 0.28;

        for i in start..(start + layer_quota) {
            let f = self.flakes[i];
            let settle_fade = if f.settle_t > 0.0 {
                (1.0 - f.settle_t / SETTLE_DURATION).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let enter_fade = smoothstep(-2.0, 4.5, f.y_dip);
            let alpha = base_color.a * settle_fade * enter_fade * opacity;
            if alpha <= 0.015 {
                continue;
            }
            let cx = pill.x + f.nx * pill.w;
            let cy = pill.y + f.y_dip;
            let r = f.radius * size_scale * (0.65 + 0.35 * settle_fade);
            brush.SetColor(&D2D1_COLOR_F {
                r: base_color.r,
                g: base_color.g,
                b: base_color.b,
                a: alpha,
            });
            if f.crystal && expand_mix > 0.35 && r >= 1.55 {
                let arm = r * 1.32;
                let rot = self.time * 0.55 + f.phase;
                for spoke in 0..3 {
                    let ang = rot + spoke as f32 * (TAU / 6.0);
                    let dx = ang.cos() * arm;
                    let dy = ang.sin() * arm;
                    dc.DrawLine(
                        D2D_POINT_2F { x: cx - dx, y: cy - dy },
                        D2D_POINT_2F { x: cx + dx, y: cy + dy },
                        brush,
                        0.75,
                        None,
                    );
                }
            } else {
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: cx, y: cy },
                        radiusX: r,
                        radiusY: r,
                    },
                    brush,
                );
            }
        }
    }

    unsafe fn draw_cabin_bodies_and_smoke(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        pill: Rect,
        pal: WinterPalette,
        opacity: f32,
        animated: bool,
    ) {
        if pill.w < 190.0 {
            return;
        }
        let specs = cabin_specs(pill);
        for &(cx, base_y, scale, phase) in &specs {
            if scale <= 0.0 {
                continue;
            }
            let wall_w = 11.6 * scale;
            let wall_h = 7.4 * scale;
            let roof_h = 6.2 * scale;
            let wall_top = base_y - wall_h;

            // Chimney.
            let chim_x = cx + wall_w * 0.22;
            let chim_y = wall_top - roof_h * 0.68;
            let chim_w = 2.1 * scale;
            let chim_h = 4.2 * scale;
            brush.SetColor(&scale_alpha(pal.cabin_roof, opacity));
            dc.FillRectangle(
                &D2D_RECT_F {
                    left: chim_x,
                    top: chim_y,
                    right: chim_x + chim_w,
                    bottom: chim_y + chim_h,
                },
                brush,
            );

            // Gently rising flat chimney smoke puffs.
            for p in 0..3 {
                let cycle = if animated {
                    ((self.time * 0.34 + phase + p as f32 * 0.333) % 1.0).clamp(0.0, 1.0)
                } else {
                    0.22 + p as f32 * 0.28
                };
                let puff_a = (1.0 - cycle) * smoothstep(0.0, 0.18, cycle) * 0.34 * opacity;
                if puff_a > 0.01 {
                    let px = chim_x
                        + chim_w * 0.5
                        + (cycle * 5.0 + (cycle * 4.5 + phase).sin() * 1.4) * scale;
                    let py = chim_y - (1.4 + cycle * 9.5) * scale;
                    let pr = (1.0 + cycle * 1.35) * scale;
                    brush.SetColor(&D2D1_COLOR_F {
                        r: pal.snow_cap.r,
                        g: pal.snow_cap.g,
                        b: pal.snow_cap.b,
                        a: puff_a,
                    });
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: px, y: py },
                            radiusX: pr,
                            radiusY: pr * 0.85,
                        },
                        brush,
                    );
                }
            }

            // Cabin body.
            brush.SetColor(&scale_alpha(pal.cabin_wall, opacity));
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - wall_w * 0.5,
                        top: wall_top,
                        right: cx + wall_w * 0.5,
                        bottom: base_y,
                    },
                    radiusX: 1.0 * scale,
                    radiusY: 1.0 * scale,
                },
                brush,
            );

            // Warm glowing cottage window.
            let glow_pulse = if animated {
                0.88 + 0.12 * (self.time * 1.15 + phase).sin()
            } else {
                0.94
            };
            let win_w = 3.4 * scale;
            let win_h = 3.2 * scale;
            let win_y = wall_top + 2.0 * scale;
            brush.SetColor(&scale_alpha(pal.cabin_window, opacity * glow_pulse));
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - win_w * 0.5,
                        top: win_y,
                        right: cx + win_w * 0.5,
                        bottom: win_y + win_h,
                    },
                    radiusX: 0.7 * scale,
                    radiusY: 0.7 * scale,
                },
                brush,
            );
        }
    }

    unsafe fn draw_snowman(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        pill: Rect,
        expand_mix: f32,
        pal: WinterPalette,
        opacity: f32,
    ) {
        let vis = smoothstep(0.22, 0.62, expand_mix) * opacity;
        if vis <= 0.01 {
            return;
        }
        let u = 0.235;
        let cx = pill.x + u * pill.w;
        let base_y = pill.y + pill.h - snow_depth_at(u, pill.h, 2) + 1.2;
        let s = (0.88_f32 + (pill.h - 140.0).clamp(0.0, 120.0) * 0.002).clamp(0.85, 1.12);

        let body_r = 3.1 * s;
        let head_r = 2.1 * s;
        let body_cy = base_y - body_r * 0.85;
        let head_cy = body_cy - body_r - head_r * 0.72;

        brush.SetColor(&scale_alpha(pal.snow_cap, vis));
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: body_cy },
                radiusX: body_r,
                radiusY: body_r * 0.94,
            },
            brush,
        );
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: head_cy },
                radiusX: head_r,
                radiusY: head_r,
            },
            brush,
        );

        let scarf_y = head_cy + head_r * 0.72;
        brush.SetColor(&scale_alpha(pal.snowman_scarf, vis));
        dc.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: cx - head_r * 0.95,
                    top: scarf_y - 0.55 * s,
                    right: cx + head_r * 0.95,
                    bottom: scarf_y + 0.65 * s,
                },
                radiusX: 0.5 * s,
                radiusY: 0.5 * s,
            },
            brush,
        );
        dc.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: cx + head_r * 0.35,
                    top: scarf_y + 0.2 * s,
                    right: cx + head_r * 0.95,
                    bottom: scarf_y + 2.3 * s,
                },
                radiusX: 0.4 * s,
                radiusY: 0.4 * s,
            },
            brush,
        );

        brush.SetColor(&scale_alpha(pal.cabin_roof, vis));
        let hat_y = head_cy - head_r * 0.82;
        dc.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: cx - 2.3 * s,
                    top: hat_y - 0.6 * s,
                    right: cx + 2.3 * s,
                    bottom: hat_y + 0.4 * s,
                },
                radiusX: 0.4 * s,
                radiusY: 0.4 * s,
            },
            brush,
        );
        dc.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: cx - 1.45 * s,
                    top: hat_y - 2.6 * s,
                    right: cx + 1.45 * s,
                    bottom: hat_y - 0.3 * s,
                },
                radiusX: 0.4 * s,
                radiusY: 0.4 * s,
            },
            brush,
        );
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_crest_glints(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        pill: Rect,
        expand_mix: f32,
        pal: WinterPalette,
        opacity: f32,
        animated: bool,
    ) {
        const GLINTS: &[(f32, f32)] = &[
            (0.11, 0.0),
            (0.32, 1.4),
            (0.54, 2.7),
            (0.73, 4.1),
            (0.89, 5.2),
        ];
        for &(u, ph) in GLINTS {
            let pulse = if animated {
                let s = (self.time * 1.1 + ph).sin();
                (s * s * s).max(0.0)
            } else {
                0.35
            };
            let a = pulse * 0.62 * opacity;
            if a <= 0.02 {
                continue;
            }
            let x = pill.x + u * pill.w;
            let y = pill.y + pill.h - snow_depth_at(u, pill.h, 2) + 0.8;
            let r = 0.75 + expand_mix * 0.45;
            brush.SetColor(&D2D1_COLOR_F {
                r: pal.snow_cap.r,
                g: pal.snow_cap.g,
                b: pal.snow_cap.b,
                a,
            });
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x, y },
                    radiusX: r,
                    radiusY: r,
                },
                brush,
            );
        }
    }
}

#[derive(Clone, Copy)]
struct WinterPalette {
    hill_back: D2D1_COLOR_F,
    hill_mid: D2D1_COLOR_F,
    hill_front: D2D1_COLOR_F,
    front_rim: D2D1_COLOR_F,
    pine_back: D2D1_COLOR_F,
    pine_front: D2D1_COLOR_F,
    snow_cap: D2D1_COLOR_F,
    cabin_wall: D2D1_COLOR_F,
    cabin_roof: D2D1_COLOR_F,
    cabin_window: D2D1_COLOR_F,
    snowman_scarf: D2D1_COLOR_F,
    flake_far: D2D1_COLOR_F,
    flake_mid: D2D1_COLOR_F,
    flake_near: D2D1_COLOR_F,
}

impl WinterPalette {
    fn for_theme(is_dark: bool) -> Self {
        if is_dark {
            Self {
                hill_back: rgba(0.64, 0.80, 0.96, 0.30),
                hill_mid: rgba(0.82, 0.91, 0.99, 0.50),
                hill_front: rgba(0.95, 0.98, 1.00, 0.78),
                front_rim: rgba(1.00, 1.00, 1.00, 0.0),
                pine_back: rgba(0.42, 0.58, 0.74, 0.56),
                pine_front: rgba(0.28, 0.44, 0.60, 0.76),
                snow_cap: rgba(0.96, 0.98, 1.00, 0.90),
                cabin_wall: rgba(0.22, 0.26, 0.34, 0.86),
                cabin_roof: rgba(0.16, 0.21, 0.29, 0.90),
                cabin_window: rgba(0.99, 0.85, 0.42, 0.94),
                snowman_scarf: rgba(0.98, 0.44, 0.52, 0.92),
                flake_far: rgba(0.86, 0.94, 1.00, 0.38),
                flake_mid: rgba(0.93, 0.97, 1.00, 0.62),
                flake_near: rgba(0.98, 0.99, 1.00, 0.88),
            }
        } else {
            Self {
                hill_back: rgba(0.50, 0.69, 0.88, 0.42),
                hill_mid: rgba(0.68, 0.82, 0.95, 0.64),
                hill_front: rgba(0.94, 0.98, 1.00, 0.90),
                front_rim: rgba(0.46, 0.66, 0.86, 0.44),
                pine_back: rgba(0.34, 0.51, 0.69, 0.60),
                pine_front: rgba(0.22, 0.38, 0.56, 0.78),
                snow_cap: rgba(0.97, 0.99, 1.00, 0.94),
                cabin_wall: rgba(0.30, 0.36, 0.46, 0.84),
                cabin_roof: rgba(0.20, 0.27, 0.37, 0.88),
                cabin_window: rgba(0.96, 0.64, 0.14, 0.94),
                snowman_scarf: rgba(0.88, 0.22, 0.36, 0.92),
                flake_far: rgba(0.44, 0.64, 0.85, 0.42),
                flake_mid: rgba(0.54, 0.73, 0.92, 0.64),
                flake_near: rgba(0.97, 0.99, 1.00, 0.92),
            }
        }
    }
}

fn cabin_specs(pill: Rect) -> [(f32, f32, f32, f32); 2] {
    let base_scale = (0.88_f32 + (pill.h - 140.0).clamp(0.0, 120.0) * 0.0022).clamp(0.85, 1.18);
    let left_u = 0.132;
    let left = (
        pill.x + left_u * pill.w,
        pill.y + pill.h - snow_depth_at(left_u, pill.h, 1) + 1.8,
        base_scale,
        0.0,
    );
    let right = if pill.w >= 260.0 {
        let right_u = 0.868;
        (
            pill.x + right_u * pill.w,
            pill.y + pill.h - snow_depth_at(right_u, pill.h, 1) + 1.8,
            base_scale * 0.90,
            2.1,
        )
    } else {
        (0.0, 0.0, 0.0, 0.0)
    };
    [left, right]
}

/// Height (in DIP from the bottom of `pill`) of each snowbank layer at normalized `u ∈ [0, 1]`.
pub(crate) fn snow_depth_at(u: f32, pill_h: f32, layer: u8) -> f32 {
    let u = u.clamp(0.0, 1.0);
    let expand_mix = smoothstep(42.0, 126.0, pill_h);
    let edge_lift = (2.0 * u - 1.0).powi(2);

    let (compact_base, compact_var, exp_base, exp_var, wave) = match layer {
        0 => {
            let w = 0.54
                + 0.24 * (u * TAU * 1.15 + 0.45).sin()
                + 0.14 * (u * TAU * 2.35 + 1.90).cos()
                + 0.22 * edge_lift;
            (4.4, 3.0, 15.5, 13.5, w)
        }
        1 => {
            let w = 0.48
                + 0.22 * (u * TAU * 1.40 + 2.35).sin()
                + 0.12 * (u * TAU * 2.85 + 0.60).cos()
                + 0.18 * edge_lift;
            (2.8, 2.2, 9.5, 8.8, w)
        }
        _ => {
            let w = 0.44
                + 0.20 * (u * TAU * 1.75 + 4.10).sin()
                + 0.12 * (u * TAU * 3.40 + 1.25).cos()
                + 0.16 * edge_lift;
            (1.6, 1.8, 5.0, 6.0, w)
        }
    };

    let base = compact_base + (exp_base - compact_base) * expand_mix;
    let var = compact_var + (exp_var - compact_var) * expand_mix;
    (base + var * wave.clamp(0.0, 1.25)).min(pill_h * 0.26)
}

fn active_flake_count(pill_w: f32, pill_h: f32) -> usize {
    let area = (pill_w * pill_h).max(2000.0);
    let norm = ((area - 2400.0) / 36_000.0).clamp(0.0, 1.0);
    (28.0 + norm * (MAX_FLAKES as f32 - 28.0)).round() as usize
}

fn build_snowbank_geometry(
    factory: &ID2D1Factory,
    pill: Rect,
    layer: u8,
) -> windows::core::Result<ID2D1PathGeometry> {
    unsafe {
        let geo = factory.CreatePathGeometry()?;
        let sink = geo.Open()?;
        let bottom = pill.y + pill.h + 1.5;
        let first_y = pill.y + pill.h - snow_depth_at(0.0, pill.h, layer);
        sink.BeginFigure(
            D2D_POINT_2F { x: pill.x - 1.0, y: bottom },
            D2D1_FIGURE_BEGIN_FILLED,
        );
        sink.AddLine(D2D_POINT_2F { x: pill.x - 1.0, y: first_y });
        for i in 0..=SNOW_SAMPLES {
            let u = i as f32 / SNOW_SAMPLES as f32;
            let x = pill.x + u * pill.w;
            let y = pill.y + pill.h - snow_depth_at(u, pill.h, layer);
            sink.AddLine(D2D_POINT_2F { x, y });
        }
        sink.AddLine(D2D_POINT_2F { x: pill.x + pill.w + 1.0, y: bottom });
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;
        Ok(geo)
    }
}

fn build_pines_batch(
    factory: &ID2D1Factory,
    pill: Rect,
    layer: u8,
    specs: &[(f32, f32)],
    base_h: f32,
    aspect: f32,
    sink_offset: f32,
) -> (Option<ID2D1PathGeometry>, Option<ID2D1PathGeometry>) {
    unsafe {
        let (Ok(body_geo), Ok(cap_geo)) =
            (factory.CreatePathGeometry(), factory.CreatePathGeometry())
        else {
            return (None, None);
        };
        let (Ok(body_sink), Ok(cap_sink)) = (body_geo.Open(), cap_geo.Open()) else {
            return (None, None);
        };
        for &(u, s) in specs {
            let h = base_h * s;
            let w = h * aspect;
            let cx = pill.x + u * pill.w;
            let base_y = pill.y + pill.h - snow_depth_at(u, pill.h, layer) + sink_offset;
            let top_y = base_y - h;
            add_triangle(
                &body_sink,
                D2D_POINT_2F { x: cx, y: top_y + h * 0.28 },
                D2D_POINT_2F { x: cx - w * 0.50, y: base_y },
                D2D_POINT_2F { x: cx + w * 0.50, y: base_y },
            );
            add_triangle(
                &body_sink,
                D2D_POINT_2F { x: cx, y: top_y },
                D2D_POINT_2F { x: cx - w * 0.38, y: top_y + h * 0.58 },
                D2D_POINT_2F { x: cx + w * 0.38, y: top_y + h * 0.58 },
            );
            add_triangle(
                &cap_sink,
                D2D_POINT_2F { x: cx, y: top_y },
                D2D_POINT_2F { x: cx - w * 0.21, y: top_y + h * 0.30 },
                D2D_POINT_2F { x: cx + w * 0.21, y: top_y + h * 0.30 },
            );
        }
        if body_sink.Close().is_err() || cap_sink.Close().is_err() {
            return (None, None);
        }
        (Some(body_geo), Some(cap_geo))
    }
}

fn build_cabin_roofs_batch(
    factory: &ID2D1Factory,
    pill: Rect,
) -> (Option<ID2D1PathGeometry>, Option<ID2D1PathGeometry>) {
    unsafe {
        let (Ok(roof_geo), Ok(snow_geo)) =
            (factory.CreatePathGeometry(), factory.CreatePathGeometry())
        else {
            return (None, None);
        };
        let (Ok(roof_sink), Ok(snow_sink)) = (roof_geo.Open(), snow_geo.Open()) else {
            return (None, None);
        };
        for &(cx, base_y, scale, _) in &cabin_specs(pill) {
            if scale <= 0.0 {
                continue;
            }
            let wall_w = 11.6 * scale;
            let wall_h = 7.4 * scale;
            let roof_h = 6.2 * scale;
            let wall_top = base_y - wall_h;
            add_triangle(
                &roof_sink,
                D2D_POINT_2F { x: cx, y: wall_top - roof_h },
                D2D_POINT_2F { x: cx - wall_w * 0.66, y: wall_top + 0.9 * scale },
                D2D_POINT_2F { x: cx + wall_w * 0.66, y: wall_top + 0.9 * scale },
            );
            let apex_y = wall_top - roof_h - 0.6 * scale;
            let half_w = wall_w * 0.70;
            let sr_h = roof_h + 0.8 * scale;
            let thickness = 2.2 * scale;
            snow_sink.BeginFigure(D2D_POINT_2F { x: cx, y: apex_y }, D2D1_FIGURE_BEGIN_FILLED);
            snow_sink.AddLine(D2D_POINT_2F { x: cx + half_w, y: apex_y + sr_h });
            snow_sink.AddLine(D2D_POINT_2F {
                x: cx + half_w * 0.88,
                y: apex_y + sr_h + thickness * 0.65,
            });
            snow_sink.AddLine(D2D_POINT_2F { x: cx, y: apex_y + thickness });
            snow_sink.AddLine(D2D_POINT_2F {
                x: cx - half_w * 0.88,
                y: apex_y + sr_h + thickness * 0.65,
            });
            snow_sink.AddLine(D2D_POINT_2F { x: cx - half_w, y: apex_y + sr_h });
            snow_sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        }
        if roof_sink.Close().is_err() || snow_sink.Close().is_err() {
            return (None, None);
        }
        (Some(roof_geo), Some(snow_geo))
    }
}

unsafe fn add_triangle(
    sink: &ID2D1GeometrySink,
    p0: D2D_POINT_2F,
    p1: D2D_POINT_2F,
    p2: D2D_POINT_2F,
) {
    sink.BeginFigure(p0, D2D1_FIGURE_BEGIN_FILLED);
    sink.AddLine(p1);
    sink.AddLine(p2);
    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
}

fn scale_alpha(c: D2D1_COLOR_F, factor: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.r,
        g: c.g,
        b: c.b,
        a: (c.a * factor).clamp(0.0, 1.0),
    }
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snow_depth_stays_bounded_and_layered() {
        for &h in &[26.0_f32, 28.0, 72.0, 142.0, 261.0] {
            for i in 0..=20 {
                let u = i as f32 / 20.0;
                let back = snow_depth_at(u, h, 0);
                let mid = snow_depth_at(u, h, 1);
                let front = snow_depth_at(u, h, 2);
                assert!(back > 0.0 && mid > 0.0 && front > 0.0);
                assert!(back <= h * 0.26 + 0.001);
                assert!(back >= mid - 0.001, "back={back} < mid={mid} at h={h} u={u}");
                assert!(mid >= front - 0.001, "mid={mid} < front={front} at h={h} u={u}");
            }
        }
    }

    #[test]
    fn winter_simulation_stays_finite_across_morphs() {
        let mut winter = SeasonalWinter::new();
        let compact = Rect { x: 100.0, y: 10.0, w: 134.0, h: 26.0 };
        let expanded = Rect { x: 100.0, y: 10.0, w: 326.0, h: 142.0 };
        for i in 0..240 {
            let pill = if i < 120 { compact } else { expanded };
            winter.step(1.0 / 120.0, pill);
        }
        assert!(winter.time.is_finite());
        for f in &winter.flakes {
            assert!(f.nx.is_finite() && (0.0..=1.0).contains(&f.nx));
            assert!(f.y_dip.is_finite());
            assert!(f.radius > 0.0 && f.vy > 0.0);
        }
    }
}
