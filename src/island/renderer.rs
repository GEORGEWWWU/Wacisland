use std::time::Instant;
use windows::core::HSTRING;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BORDER_MODE_SOFT, D2D1_COMPOSITE_MODE_SOURCE_OVER, D2D1_GRADIENT_STOP, D2D_POINT_2F,
    D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap1, ID2D1DeviceContext5, ID2D1Effect, ID2D1LinearGradientBrush,
    ID2D1RadialGradientBrush, ID2D1RenderTarget, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2, D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED,
    D2D1_GAUSSIANBLUR_PROP_BORDER_MODE, D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION,
    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES, D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
};
use windows::Win32::System::SystemInformation::GetLocalTime;

use crate::audio::SPECTRUM_BANDS;
use crate::config::{AppConfig, GlassMaterial, IdleContent};
use crate::gfx::svg::{IconKind, SvgIconCache};
use crate::gfx::{rgba, GpuContext};
use crate::physics::{clamp01, lerp, smoothstep};
use crate::smtc::MediaSnapshot;

pub const MIN_CANVAS_W_DIP: f32 = 500.0;
pub const CANVAS_H_DIP: f32 = 224.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitTarget {
    None,
    PillBody,
    BtnPrev,
    BtnPlayPause,
    BtnNext,
    BtnSettings,
    ProgressBar,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }

    pub fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.x,
            top: self.y,
            right: self.x + self.w,
            bottom: self.y + self.h,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct IslandLayout {
    pub pill: Rect,
    pub corner_radius: f32,
    pub btn_prev: Rect,
    pub btn_play: Rect,
    pub btn_next: Rect,
    pub btn_settings: Rect,
    pub progress_hit: Rect,
    pub progress_bar: Rect,
}

pub struct IslandRenderer {
    fmt_compact_title: IDWriteTextFormat,
    fmt_idle_time: IDWriteTextFormat,
    fmt_idle_sub: IDWriteTextFormat,
    fmt_exp_title: IDWriteTextFormat,
    fmt_exp_artist: IDWriteTextFormat,
    fmt_badge: IDWriteTextFormat,
    fmt_time_left: IDWriteTextFormat,
    fmt_time_right: IDWriteTextFormat,

    dpi: f32,
    canvas_w_dip: f32,
    blur_effect: ID2D1Effect,
    offscreen_compact: Option<ID2D1Bitmap1>,
    offscreen_expanded: Option<ID2D1Bitmap1>,
    blur_last_used_at: Instant,
    solid_brush: ID2D1SolidColorBrush,
    cached_clip_key: (i32, i32, i32, i32, i32),
    cached_clip_geo: Option<windows::Win32::Graphics::Direct2D::ID2D1RoundedRectangleGeometry>,
    cached_art_clip_key: (i32, i32, i32, i32, i32),
    cached_art_clip_geo: Option<windows::Win32::Graphics::Direct2D::ID2D1RoundedRectangleGeometry>,
    svg: SvgIconCache,

    album_art: Option<ID2D1Bitmap1>,
    album_art_rev: u64,
    accent_rgb: [f32; 3],
    target_accent_rgb: [f32; 3],
    cached_title_text: String,
    cached_title_width: f32,

    started_at: Instant,
    pub layout: IslandLayout,
}

impl IslandRenderer {
    pub fn new(gpu: &GpuContext, dc: &ID2D1DeviceContext5, dpi: f32) -> windows::core::Result<Self> {
        let font = "Microsoft YaHei UI";
        let text_font = crate::gfx::windows_version().ui_text_font();
        let fmt_compact_title = gpu.create_text_format(
            font,
            11.5,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_idle_time = gpu.create_text_format(
            font,
            11.6,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_idle_sub = gpu.create_text_format(
            font,
            11.2,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_exp_title = gpu.create_text_format(
            font,
            13.8,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_exp_artist = gpu.create_text_format(
            font,
            11.4,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_badge = gpu.create_text_format(
            font,
            10.0,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_time_left = gpu.create_text_format(
            text_font,
            10.2,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_time_right = gpu.create_text_format(
            text_font,
            10.2,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;

        let blur_effect = gpu.create_gaussian_blur_effect(dc)?;
        let solid_brush = unsafe { dc.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 1.0), None)? };

        Ok(Self {
            fmt_compact_title,
            fmt_idle_time,
            fmt_idle_sub,
            fmt_exp_title,
            fmt_exp_artist,
            fmt_badge,
            fmt_time_left,
            fmt_time_right,
            dpi,
            canvas_w_dip: MIN_CANVAS_W_DIP,
            blur_effect,
            offscreen_compact: None,
            offscreen_expanded: None,
            blur_last_used_at: Instant::now(),
            solid_brush,
            cached_clip_key: (-1, -1, -1, -1, -1),
            cached_clip_geo: None,
            cached_art_clip_key: (-1, -1, -1, -1, -1),
            cached_art_clip_geo: None,
            svg: SvgIconCache::new(),
            album_art: None,
            album_art_rev: 0,
            accent_rgb: [0.32, 0.72, 1.0],
            target_accent_rgb: [0.32, 0.72, 1.0],
            cached_title_text: String::new(),
            cached_title_width: 0.0,
            started_at: Instant::now(),
            layout: IslandLayout::default(),
        })
    }

    pub fn set_canvas_size(&mut self, dpi: f32, canvas_w_dip: f32) {
        self.dpi = dpi;
        self.canvas_w_dip = canvas_w_dip;
        self.offscreen_compact = None;
        self.offscreen_expanded = None;
    }

    /// Measures the exact horizontal width (in DIPs) of a compact media title using DirectWrite,
    /// cached by string content so there is zero per-frame layout allocation.
    pub fn measure_compact_title_width(&mut self, gpu: &GpuContext, title: &str) -> f32 {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return 0.0;
        }
        if self.cached_title_text == trimmed {
            return self.cached_title_width;
        }
        let w = unsafe {
            let wide: Vec<u16> = trimmed.encode_utf16().collect();
            if let Ok(layout) = gpu.dwrite_factory.CreateTextLayout(
                &wide,
                &self.fmt_compact_title,
                10000.0,
                28.0,
            ) {
                let mut metrics =
                    windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
                if layout.GetMetrics(&mut metrics).is_ok() {
                    metrics.widthIncludingTrailingWhitespace.ceil()
                } else {
                    (trimmed.chars().count() as f32) * 11.0
                }
            } else {
                (trimmed.chars().count() as f32) * 11.0
            }
        };
        self.cached_title_text.clear();
        self.cached_title_text.push_str(trimmed);
        self.cached_title_width = w;
        w
    }

    pub fn sync_album_art(
        &mut self,
        gpu: &GpuContext,
        dc: &ID2D1DeviceContext5,
        media: &MediaSnapshot,
    ) {
        if !media.has_session {
            self.album_art = None;
            self.album_art_rev = 0;
            self.target_accent_rgb = [0.32, 0.72, 1.0];
            return;
        }
        if media.art_revision != self.album_art_rev {
            self.album_art_rev = media.art_revision;
            if let Some(ref bytes) = media.art_bytes {
                if let Ok((bmp, accent)) = gpu.decode_album_art(dc, bytes) {
                    self.album_art = Some(bmp);
                    self.target_accent_rgb = accent;
                    return;
                }
            }
            self.album_art = None;
            self.target_accent_rgb = [0.36, 0.72, 1.0];
        }
    }

    pub fn hit_test(&self, x: f32, y: f32, morph_t: f32) -> HitTarget {
        if !self.layout.pill.contains(x, y) {
            return HitTarget::None;
        }
        if morph_t > 0.65 {
            if self.layout.btn_settings.contains(x, y) {
                return HitTarget::BtnSettings;
            }
            if self.layout.btn_play.contains(x, y) {
                return HitTarget::BtnPlayPause;
            }
            if self.layout.btn_prev.contains(x, y) {
                return HitTarget::BtnPrev;
            }
            if self.layout.btn_next.contains(x, y) {
                return HitTarget::BtnNext;
            }
            if self.layout.progress_hit.contains(x, y) {
                return HitTarget::ProgressBar;
            }
        }
        HitTarget::PillBody
    }

    /// Releases temporary offscreen Gaussian blur GPU surfaces once morphing settles.
    pub fn release_transient_blur_surfaces(&mut self) {
        if self.offscreen_compact.is_some() || self.offscreen_expanded.is_some() {
            unsafe {
                self.blur_effect.SetInput(0, None, true);
            }
            self.offscreen_compact = None;
            self.offscreen_expanded = None;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        gpu: &GpuContext,
        dc: &ID2D1DeviceContext5,
        main_target: &ID2D1Bitmap1,
        cfg: &AppConfig,
        media: &MediaSnapshot,
        spectrum_levels: [f32; SPECTRUM_BANDS],
        pill_w: f32,
        pill_h: f32,
        corner_r: f32,
        morph_t: f32,
        track_blur_pulse: f32,
        hover_target: HitTarget,
        pressed_target: HitTarget,
        seek_preview: Option<f32>,
        dt: f32,
    ) {
        // Smoothly interpolate accent color
        let target_acc = if cfg.accent_from_cover && media.has_session {
            self.target_accent_rgb
        } else {
            [0.34, 0.74, 1.0]
        };
        let blend_k = (dt * 6.5).clamp(0.02, 0.35);
        for i in 0..3 {
            self.accent_rgb[i] = lerp(self.accent_rgb[i], target_acc[i], blend_k);
        }

        let pill_x = (self.canvas_w_dip - pill_w) * 0.5;
        let pill_y = cfg.top_offset.max(4.0);
        let pill = Rect {
            x: pill_x,
            y: pill_y,
            w: pill_w,
            h: pill_h,
        };
        self.layout.pill = pill;
        self.layout.corner_radius = corner_r;

        // Compute interactive hit rects for expanded state (iOS compact-proportioned card)
        if media.has_session {
            self.layout.btn_settings = Rect {
                x: pill.x + pill.w - 36.0,
                y: pill.y + 12.0,
                w: 24.0,
                h: 24.0,
            };
            self.layout.progress_bar = Rect {
                x: pill.x + 16.0,
                y: pill.y + 79.0,
                w: (pill.w - 32.0).max(40.0),
                h: 4.0,
            };
            self.layout.progress_hit = Rect {
                x: pill.x + 12.0,
                y: pill.y + 70.0,
                w: (pill.w - 24.0).max(40.0),
                h: 22.0,
            };
            let cx = pill.x + pill.w * 0.5;
            let cy = pill.y + pill.h - 26.0;
            self.layout.btn_play = Rect {
                x: cx - 19.0,
                y: cy - 19.0,
                w: 38.0,
                h: 38.0,
            };
            self.layout.btn_prev = Rect {
                x: cx - 64.0,
                y: cy - 16.0,
                w: 32.0,
                h: 32.0,
            };
            self.layout.btn_next = Rect {
                x: cx + 32.0,
                y: cy - 16.0,
                w: 32.0,
                h: 32.0,
            };
        } else {
            // Compact icon-only settings button on right of idle expanded card
            self.layout.btn_settings = Rect {
                x: pill.x + pill.w - 40.0,
                y: pill.y + pill.h * 0.5 - 14.0,
                w: 28.0,
                h: 28.0,
            };
            self.layout.btn_play = Rect::default();
            self.layout.btn_prev = Rect::default();
            self.layout.btn_next = Rect::default();
            self.layout.progress_hit = Rect::default();
            self.layout.progress_bar = Rect::default();
        }

        let elapsed = self.started_at.elapsed().as_secs_f32();

        let compact_alpha = 1.0 - smoothstep(0.04, 0.46, morph_t);
        let expanded_alpha = smoothstep(0.32, 0.88, morph_t);

        let compact_blur = if cfg.transition_blur && !cfg.performance_mode {
            (morph_t * 11.0).clamp(0.0, 9.0)
        } else {
            0.0
        };
        let expanded_blur = if cfg.transition_blur && !cfg.performance_mode {
            ((1.0 - morph_t) * 12.0 + track_blur_pulse * 6.5).clamp(0.0, 12.0)
        } else {
            0.0
        };

        unsafe {
            let scale = self.dpi / 96.0;
            let ow = (self.canvas_w_dip * scale).ceil() as u32;
            let oh = (CANVAS_H_DIP * scale).ceil() as u32;

            // Pre-render blurred layers lazily ONLY during active morph / track-switch transitions
            let use_compact_blur = compact_alpha > 0.01 && compact_blur > 0.35;
            if use_compact_blur {
                if self.offscreen_compact.is_none() {
                    self.offscreen_compact = gpu.create_offscreen_bitmap(dc, ow, oh, self.dpi).ok();
                }
                if let Some(target_bmp) = self.offscreen_compact.clone() {
                    dc.SetTarget(&target_bmp);
                    dc.BeginDraw();
                    dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                    dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
                    self.draw_compact_content(dc, cfg, media, spectrum_levels, pill, elapsed, 1.0);
                    let _ = dc.EndDraw(None, None);
                }
            }

            let use_expanded_blur = expanded_alpha > 0.01 && expanded_blur > 0.35;
            if use_expanded_blur {
                if self.offscreen_expanded.is_none() {
                    self.offscreen_expanded = gpu.create_offscreen_bitmap(dc, ow, oh, self.dpi).ok();
                }
                if let Some(target_bmp) = self.offscreen_expanded.clone() {
                    dc.SetTarget(&target_bmp);
                    dc.BeginDraw();
                    dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                    dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
                    self.draw_expanded_content(
                        dc,
                        cfg,
                        media,
                        spectrum_levels,
                        pill,
                        1.0,
                        hover_target,
                        pressed_target,
                        seek_preview,
                    );
                    let _ = dc.EndDraw(None, None);
                }
            }

            // Main SwapChain Pass
            dc.SetTarget(main_target);
            dc.BeginDraw();
            dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));

            // 1. Draw Clean Frameless Pill Surface (NO shadow, NO border!)
            self.draw_pill_shell(dc, cfg, pill, corner_r, media.has_session);

            // 2. Clip inner content strictly to the morphing rounded pill (cached geometry!)
            let clip_key = (
                (pill.x * 4.0) as i32,
                (pill.y * 4.0) as i32,
                (pill.w * 4.0) as i32,
                (pill.h * 4.0) as i32,
                (corner_r * 4.0) as i32,
            );
            if clip_key != self.cached_clip_key || self.cached_clip_geo.is_none() {
                self.cached_clip_geo = build_rounded_rect_geometry(dc, pill, corner_r).ok();
                self.cached_clip_key = clip_key;
            }
            let mut pushed_layer = false;
            let mut layer_mask: Option<
                std::mem::ManuallyDrop<Option<windows::Win32::Graphics::Direct2D::ID2D1Geometry>>,
            > = None;
            if let Some(ref geo) = self.cached_clip_geo {
                let params = D2D1_LAYER_PARAMETERS1 {
                    contentBounds: pill.d2d(),
                    geometricMask: std::mem::ManuallyDrop::new(Some(geo.clone().into())),
                    maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                    maskTransform: identity_matrix(),
                    opacity: 1.0,
                    opacityBrush: std::mem::ManuallyDrop::new(None),
                    layerOptions: D2D1_LAYER_OPTIONS1_NONE,
                };
                dc.PushLayer(&params, None);
                layer_mask = Some(params.geometricMask);
                pushed_layer = true;
            }

            // 3. Draw Compact & Expanded content with GPU Gaussian Blur morph transition!
            if compact_alpha > 0.01 {
                if use_compact_blur {
                    if let Some(ref bmp) = self.offscreen_compact {
                        self.composite_blurred_bitmap(dc, bmp, compact_blur, compact_alpha);
                    }
                } else {
                    self.draw_compact_content(
                        dc,
                        cfg,
                        media,
                        spectrum_levels,
                        pill,
                        elapsed,
                        compact_alpha,
                    );
                }
            }

            if expanded_alpha > 0.01 {
                if use_expanded_blur {
                    if let Some(ref bmp) = self.offscreen_expanded {
                        self.composite_blurred_bitmap(dc, bmp, expanded_blur, expanded_alpha);
                    }
                } else {
                    self.draw_expanded_content(
                        dc,
                        cfg,
                        media,
                        spectrum_levels,
                        pill,
                        expanded_alpha,
                        hover_target,
                        pressed_target,
                        seek_preview,
                    );
                }
            }

            if pushed_layer {
                dc.PopLayer();
            }
            if let Some(mut mask) = layer_mask {
                std::mem::ManuallyDrop::drop(&mut mask);
            }

            let _ = dc.EndDraw(None, None);

            if use_compact_blur || use_expanded_blur {
                self.blur_last_used_at = Instant::now();
            } else if self.blur_last_used_at.elapsed().as_secs() >= 15 {
                // Keep transient blur targets warm for 15s to prevent GPU alloc hitch on repeated hover
                self.release_transient_blur_surfaces();
            }
        }
    }

    /// Composites a pre-rendered offscreen GPU bitmap through `CLSID_D2D1GaussianBlur`.
    fn composite_blurred_bitmap(
        &self,
        dc: &ID2D1DeviceContext5,
        source: &ID2D1Bitmap1,
        sigma: f32,
        opacity: f32,
    ) {
        unsafe {
            self.blur_effect.SetInput(0, source, true);
            let _ = set_effect_f32(
                &self.blur_effect,
                D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                sigma,
            );
            let _ = set_effect_u32(
                &self.blur_effect,
                D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0 as u32,
                D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED.0 as u32,
            );
            let _ = set_effect_u32(
                &self.blur_effect,
                D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32,
                D2D1_BORDER_MODE_SOFT.0 as u32,
            );

            if let Ok(output) = self.blur_effect.GetOutput() {
                let use_op_layer = opacity < 0.99;
                if use_op_layer {
                    let params = D2D1_LAYER_PARAMETERS1 {
                        contentBounds: self.layout.pill.d2d(),
                        geometricMask: std::mem::ManuallyDrop::new(None),
                        maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                        maskTransform: identity_matrix(),
                        opacity: clamp01(opacity),
                        opacityBrush: std::mem::ManuallyDrop::new(None),
                        layerOptions: D2D1_LAYER_OPTIONS1_NONE,
                    };
                    dc.PushLayer(&params, None);
                }
                dc.DrawImage(
                    &output,
                    None,
                    None,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    D2D1_COMPOSITE_MODE_SOURCE_OVER,
                );
                if use_op_layer {
                    dc.PopLayer();
                }
            }
        }
    }

    /// Clean borderless, shadowless pill surface matching shared Dark/Light theme.
    fn draw_pill_shell(
        &self,
        dc: &ID2D1DeviceContext5,
        cfg: &AppConfig,
        pill: Rect,
        r: f32,
        has_media: bool,
    ) {
        let is_dark = cfg.is_dark_effective();
        unsafe {
            let rr = D2D1_ROUNDED_RECT {
                rect: pill.d2d(),
                radiusX: r,
                radiusY: r,
            };

            match cfg.material {
                GlassMaterial::Solid => {
                    if is_dark {
                        self.solid_brush.SetColor(&rgba(0.055, 0.055, 0.065, 0.99));
                    } else {
                        self.solid_brush.SetColor(&rgba(0.955, 0.955, 0.965, 0.99));
                    }
                    dc.FillRoundedRectangle(&rr, &self.solid_brush);
                }
                GlassMaterial::Acrylic => {
                    let base_a = (cfg.glass_opacity * 0.80).clamp(0.30, 0.90);
                    if is_dark {
                        self.solid_brush
                            .SetColor(&rgba(0.065, 0.065, 0.078, base_a));
                    } else {
                        self.solid_brush
                            .SetColor(&rgba(0.955, 0.960, 0.970, base_a));
                    }
                    dc.FillRoundedRectangle(&rr, &self.solid_brush);
                }
            }

            // Optional subtle album cover ambient glow inside the pill
            if has_media && cfg.accent_from_cover && !cfg.performance_mode {
                let [ar, ag, ab] = self.accent_rgb;
                let glow_alpha = if is_dark {
                    match cfg.material {
                        GlassMaterial::Acrylic => 0.16,
                        GlassMaterial::Solid => 0.13,
                    }
                } else {
                    0.12
                };
                let stops = [
                    D2D1_GRADIENT_STOP {
                        position: 0.0,
                        color: rgba(ar, ag, ab, glow_alpha),
                    },
                    D2D1_GRADIENT_STOP {
                        position: 1.0,
                        color: rgba(ar, ag, ab, 0.0),
                    },
                ];
                if let Ok(rad) = make_radial_brush(
                    dc,
                    pill.x + 48.0,
                    pill.y + pill.h * 0.45,
                    pill.w * 0.50,
                    pill.h * 0.90,
                    &stops,
                ) {
                    dc.FillRoundedRectangle(&rr, &rad);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_compact_content(
        &mut self,
        dc: &ID2D1DeviceContext5,
        cfg: &AppConfig,
        media: &MediaSnapshot,
        spectrum_levels: [f32; SPECTRUM_BANDS],
        pill: Rect,
        elapsed: f32,
        alpha: f32,
    ) {
        let cy = pill.y + pill.h * 0.5;
        let is_dark = cfg.is_dark_effective();
        let fg_primary = if is_dark {
            rgba(0.96, 0.96, 0.97, 0.95 * alpha)
        } else {
            rgba(0.09, 0.09, 0.11, 0.95 * alpha)
        };

        if !media.has_session {
            // Idle Pill: either pure minimalist blank iOS pill, or compact "X月X日 00:00" clock
            if cfg.idle_content == IdleContent::Blank {
                return;
            }
            let _ = elapsed;
            let (compact_dt, _) = current_local_time_strings(cfg.use_24h_time);
            unsafe {
                self.solid_brush.SetColor(&fg_primary);
                let tr = D2D_RECT_F {
                    left: pill.x + 8.0,
                    top: pill.y,
                    right: pill.x + pill.w - 8.0,
                    bottom: pill.y + pill.h,
                };
                draw_text(dc, &compact_dt, &self.fmt_idle_time, tr, &self.solid_brush);
            }
            return;
        }

        // --- Active Media Compact Pill (refined 28dp iOS proportion) ---
        let art_size = 18.0;
        let art_rect = Rect {
            x: pill.x + 6.0,
            y: cy - art_size * 0.5,
            w: art_size,
            h: art_size,
        };
        self.draw_album_art(dc, art_rect, 5.0, alpha, !media.is_playing, is_dark);

        let right_reserved = if cfg.show_visualizer { 32.0 } else { 8.0 };
        if cfg.show_visualizer {
            self.draw_visualizer(
                dc,
                pill.x + pill.w - 27.0,
                cy,
                19.0,
                12.0,
                media.is_playing,
                spectrum_levels,
                alpha,
                is_dark,
            );
        }

        if cfg.show_compact_title && pill.w > 76.0 {
            let text_left = art_rect.x + art_rect.w + 7.0;
            let text_right = (pill.x + pill.w - right_reserved).max(text_left + 12.0);
            unsafe {
                self.solid_brush.SetColor(&fg_primary);
                let rect = D2D_RECT_F {
                    left: text_left,
                    top: pill.y,
                    right: text_right,
                    bottom: pill.y + pill.h,
                };
                draw_text(dc, &media.title, &self.fmt_compact_title, rect, &self.solid_brush);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_expanded_content(
        &mut self,
        dc: &ID2D1DeviceContext5,
        cfg: &AppConfig,
        media: &MediaSnapshot,
        spectrum_levels: [f32; SPECTRUM_BANDS],
        pill: Rect,
        alpha: f32,
        hover: HitTarget,
        pressed: HitTarget,
        seek_preview: Option<f32>,
    ) {
        let is_dark = cfg.is_dark_effective();
        let fg_primary = if is_dark {
            rgba(0.97, 0.97, 0.98, 0.97 * alpha)
        } else {
            rgba(0.09, 0.09, 0.11, 0.97 * alpha)
        };
        let fg_secondary = if is_dark {
            rgba(0.76, 0.78, 0.84, 0.76 * alpha)
        } else {
            rgba(0.34, 0.36, 0.42, 0.82 * alpha)
        };
        let icon_hex = if is_dark { 0xF4F4F5 } else { 0x18181B };

        if !media.has_session {
            // --- Expanded Idle Quick Card (compact 264x66 with icon-only settings button) ---
            let (time_str, date_str) = current_local_time_strings(cfg.use_24h_time);
            unsafe {
                self.solid_brush.SetColor(&fg_primary);
                let r1 = D2D_RECT_F {
                    left: pill.x + 18.0,
                    top: pill.y + 13.0,
                    right: pill.x + pill.w - 48.0,
                    bottom: pill.y + 34.0,
                };
                draw_text(dc, &time_str, &self.fmt_exp_title, r1, &self.solid_brush);

                self.solid_brush.SetColor(&fg_secondary);
                let r2 = D2D_RECT_F {
                    left: pill.x + 18.0,
                    top: pill.y + 35.0,
                    right: pill.x + pill.w - 48.0,
                    bottom: pill.y + 53.0,
                };
                draw_text(
                    dc,
                    &format!("{} · 等待媒体播放", date_str),
                    &self.fmt_idle_sub,
                    r2,
                    &self.solid_brush,
                );

                // Icon-only circular settings button on right
                let sb = self.layout.btn_settings;
                let bg_a = match (
                    hover == HitTarget::BtnSettings,
                    pressed == HitTarget::BtnSettings,
                ) {
                    (_, true) => 0.22,
                    (true, false) => 0.14,
                    _ => 0.07,
                };
                let btn_bg = if is_dark {
                    rgba(1.0, 1.0, 1.0, bg_a * alpha)
                } else {
                    rgba(0.0, 0.0, 0.0, bg_a * alpha)
                };
                self.solid_brush.SetColor(&btn_bg);
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F {
                            x: sb.x + sb.w * 0.5,
                            y: sb.y + sb.h * 0.5,
                        },
                        radiusX: 14.0,
                        radiusY: 14.0,
                    },
                    &self.solid_brush,
                );
            }
            let sb = self.layout.btn_settings;
            self.svg.draw(
                dc,
                IconKind::Settings,
                sb.x + sb.w * 0.5,
                sb.y + sb.h * 0.5,
                14.5,
                icon_hex,
                if hover == HitTarget::BtnSettings {
                    0.98 * alpha
                } else {
                    0.76 * alpha
                },
            );
            return;
        }

        // --- Active Media Expanded Card (iOS 2.3:1 proportion: 326 x 142) ---
        let [ar, ag, ab] = self.accent_rgb;

        // 1. 50x50 Album Cover with subtle halo
        let art_rect = Rect {
            x: pill.x + 16.0,
            y: pill.y + 15.0,
            w: 50.0,
            h: 50.0,
        };
        unsafe {
            self.solid_brush.SetColor(&rgba(ar, ag, ab, 0.20 * alpha));
            let hrect = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: art_rect.x - 2.0,
                    top: art_rect.y + 2.0,
                    right: art_rect.x + art_rect.w + 2.0,
                    bottom: art_rect.y + art_rect.h + 4.0,
                },
                radiusX: 12.0,
                radiusY: 12.0,
            };
            dc.FillRoundedRectangle(&hrect, &self.solid_brush);
        }
        self.draw_album_art(dc, art_rect, 10.0, alpha, false, is_dark);

        // 2. Track Title + Artist + Compact Source App Badge
        let text_x = art_rect.x + art_rect.w + 12.0;
        let text_right = pill.x + pill.w - 44.0;
        unsafe {
            self.solid_brush.SetColor(&fg_primary);
            draw_text(
                dc,
                &media.title,
                &self.fmt_exp_title,
                D2D_RECT_F {
                    left: text_x,
                    top: pill.y + 14.0,
                    right: text_right,
                    bottom: pill.y + 34.0,
                },
                &self.solid_brush,
            );
            self.solid_brush.SetColor(&fg_secondary);
            draw_text(
                dc,
                &media.artist,
                &self.fmt_exp_artist,
                D2D_RECT_F {
                    left: text_x,
                    top: pill.y + 34.0,
                    right: text_right,
                    bottom: pill.y + 50.0,
                },
                &self.solid_brush,
            );

            let badge_w = ((media.source_app.chars().count() as f32) * 9.5 + 18.0).clamp(48.0, 108.0);
            let badge_r = Rect {
                x: text_x,
                y: pill.y + 51.0,
                w: badge_w,
                h: 15.0,
            };
            self.solid_brush.SetColor(&rgba(ar, ag, ab, if is_dark { 0.20 * alpha } else { 0.16 * alpha }));
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: badge_r.d2d(),
                    radiusX: 7.5,
                    radiusY: 7.5,
                },
                &self.solid_brush,
            );
            self.solid_brush.SetColor(&fg_primary);
            draw_text(dc, &media.source_app, &self.fmt_badge, badge_r.d2d(), &self.solid_brush);
        }

        // 3. Top-Right: Settings Gear Button & Mini Visualizer
        let sb = self.layout.btn_settings;
        unsafe {
            let gear_bg = match (
                hover == HitTarget::BtnSettings,
                pressed == HitTarget::BtnSettings,
            ) {
                (_, true) => 0.22,
                (true, false) => 0.14,
                _ => 0.06,
            };
            let bg_c = if is_dark {
                rgba(1.0, 1.0, 1.0, gear_bg * alpha)
            } else {
                rgba(0.0, 0.0, 0.0, gear_bg * alpha)
            };
            self.solid_brush.SetColor(&bg_c);
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: sb.x + sb.w * 0.5,
                        y: sb.y + sb.h * 0.5,
                    },
                    radiusX: 12.0,
                    radiusY: 12.0,
                },
                &self.solid_brush,
            );
        }
        self.svg.draw(
            dc,
            IconKind::Settings,
            sb.x + sb.w * 0.5,
            sb.y + sb.h * 0.5,
            13.5,
            icon_hex,
            if hover == HitTarget::BtnSettings {
                0.98 * alpha
            } else {
                0.68 * alpha
            },
        );

        if cfg.show_visualizer {
            self.draw_visualizer(
                dc,
                pill.x + pill.w - 36.0,
                pill.y + 56.0,
                22.0,
                14.0,
                media.is_playing,
                spectrum_levels,
                alpha,
                is_dark,
            );
        }

        // 4. Interactive Timeline Progress Bar + Timestamps
        let pb = self.layout.progress_bar;
        let is_prog_hover = hover == HitTarget::ProgressBar || seek_preview.is_some();
        let bar_h = if is_prog_hover { 5.5 } else { 3.8 };
        let bar_y = pb.y + (pb.h - bar_h) * 0.5;
        let ratio = seek_preview.unwrap_or_else(|| media.progress_ratio());
        let fill_w = (pb.w * ratio).clamp(0.0, pb.w);

        unsafe {
            let track_c = if is_dark {
                rgba(1.0, 1.0, 1.0, 0.16 * alpha)
            } else {
                rgba(0.0, 0.0, 0.0, 0.12 * alpha)
            };
            self.solid_brush.SetColor(&track_c);
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: pb.x,
                        top: bar_y,
                        right: pb.x + pb.w,
                        bottom: bar_y + bar_h,
                    },
                    radiusX: bar_h * 0.5,
                    radiusY: bar_h * 0.5,
                },
                &self.solid_brush,
            );

            if fill_w > 1.0 {
                let fill_c = if cfg.accent_from_cover {
                    rgba(ar, ag, ab, 0.95 * alpha)
                } else {
                    fg_primary
                };
                self.solid_brush.SetColor(&fill_c);
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: pb.x,
                            top: bar_y,
                            right: pb.x + fill_w,
                            bottom: bar_y + bar_h,
                        },
                        radiusX: bar_h * 0.5,
                        radiusY: bar_h * 0.5,
                    },
                    &self.solid_brush,
                );
            }

            if is_prog_hover && media.duration_secs > 0.5 {
                let kx = pb.x + fill_w;
                let ky = bar_y + bar_h * 0.5;
                self.solid_brush.SetColor(&fg_primary);
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: kx, y: ky },
                        radiusX: 4.8,
                        radiusY: 4.8,
                    },
                    &self.solid_brush,
                );
            }

            let cur_secs = if let Some(sr) = seek_preview {
                (sr as f64) * media.duration_secs
            } else {
                media.live_position_secs()
            };
            let left_s = format_mmss(cur_secs);
            let right_s = if media.duration_secs > 0.5 {
                format_mmss(media.duration_secs)
            } else {
                "--:--".to_string()
            };
            self.solid_brush.SetColor(&fg_secondary);
            draw_text(
                dc,
                &left_s,
                &self.fmt_time_left,
                D2D_RECT_F {
                    left: pb.x,
                    top: pb.y + 6.0,
                    right: pb.x + 56.0,
                    bottom: pb.y + 20.0,
                },
                &self.solid_brush,
            );
            draw_text(
                dc,
                &right_s,
                &self.fmt_time_right,
                D2D_RECT_F {
                    left: pb.x + pb.w - 56.0,
                    top: pb.y + 6.0,
                    right: pb.x + pb.w,
                    bottom: pb.y + 20.0,
                },
                &self.solid_brush,
            );
        }

        // 5. Transport Buttons: Previous | Play/Pause | Next
        self.draw_transport_button(
            dc,
            self.layout.btn_prev,
            IconKind::SkipPrev,
            17.0,
            false,
            hover == HitTarget::BtnPrev,
            pressed == HitTarget::BtnPrev,
            alpha,
            is_dark,
        );
        self.draw_transport_button(
            dc,
            self.layout.btn_play,
            if media.is_playing {
                IconKind::Pause
            } else {
                IconKind::Play
            },
            18.5,
            true,
            hover == HitTarget::BtnPlayPause,
            pressed == HitTarget::BtnPlayPause,
            alpha,
            is_dark,
        );
        self.draw_transport_button(
            dc,
            self.layout.btn_next,
            IconKind::SkipNext,
            17.0,
            false,
            hover == HitTarget::BtnNext,
            pressed == HitTarget::BtnNext,
            alpha,
            is_dark,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_transport_button(
        &mut self,
        dc: &ID2D1DeviceContext5,
        rect: Rect,
        icon: IconKind,
        icon_size: f32,
        primary: bool,
        hovered: bool,
        pressed: bool,
        alpha: f32,
        is_dark: bool,
    ) {
        let cx = rect.x + rect.w * 0.5;
        let cy = rect.y + rect.h * 0.5;
        let scale = if pressed {
            0.91
        } else if hovered {
            1.05
        } else {
            1.0
        };
        let rad = rect.w * 0.5 * scale;

        unsafe {
            if primary {
                let bg_a = if pressed {
                    0.88
                } else if hovered {
                    1.0
                } else {
                    0.94
                };
                let fill_c = if is_dark {
                    rgba(0.96, 0.96, 0.97, bg_a * alpha)
                } else {
                    rgba(0.095, 0.095, 0.105, bg_a * alpha)
                };
                self.solid_brush.SetColor(&fill_c);
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: cx, y: cy },
                        radiusX: rad,
                        radiusY: rad,
                    },
                    &self.solid_brush,
                );
                self.svg.draw(
                    dc,
                    icon,
                    cx,
                    cy,
                    icon_size * scale,
                    if is_dark { 0x141417 } else { 0xFFFFFF },
                    0.96 * alpha,
                );
            } else {
                let bg_a = if pressed {
                    0.20
                } else if hovered {
                    0.12
                } else {
                    0.0
                };
                if bg_a > 0.01 {
                    let fill_c = if is_dark {
                        rgba(1.0, 1.0, 1.0, bg_a * alpha)
                    } else {
                        rgba(0.0, 0.0, 0.0, bg_a * alpha)
                    };
                    self.solid_brush.SetColor(&fill_c);
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx, y: cy },
                            radiusX: rad,
                            radiusY: rad,
                        },
                        &self.solid_brush,
                    );
                }
                self.svg.draw(
                    dc,
                    icon,
                    cx,
                    cy,
                    icon_size * scale,
                    if is_dark { 0xF4F4F5 } else { 0x18181B },
                    if hovered { 1.0 * alpha } else { 0.86 * alpha },
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_album_art(
        &mut self,
        dc: &ID2D1DeviceContext5,
        rect: Rect,
        radius: f32,
        alpha: f32,
        dimmed: bool,
        is_dark: bool,
    ) {
        let [ar, ag, ab] = self.accent_rgb;
        unsafe {
            let rr = D2D1_ROUNDED_RECT {
                rect: rect.d2d(),
                radiusX: radius,
                radiusY: radius,
            };

            if let Some(ref bmp) = self.album_art {
                let art_key = (
                    (rect.x * 4.0) as i32,
                    (rect.y * 4.0) as i32,
                    (rect.w * 4.0) as i32,
                    (rect.h * 4.0) as i32,
                    (radius * 4.0) as i32,
                );
                if art_key != self.cached_art_clip_key || self.cached_art_clip_geo.is_none() {
                    self.cached_art_clip_geo = build_rounded_rect_geometry(dc, rect, radius).ok();
                    self.cached_art_clip_key = art_key;
                }
                if let Some(ref geo) = self.cached_art_clip_geo {
                    let mut params = D2D1_LAYER_PARAMETERS1 {
                        contentBounds: rect.d2d(),
                        geometricMask: std::mem::ManuallyDrop::new(Some(geo.clone().into())),
                        maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                        maskTransform: identity_matrix(),
                        opacity: if dimmed { 0.65 * alpha } else { alpha },
                        opacityBrush: std::mem::ManuallyDrop::new(None),
                        layerOptions: D2D1_LAYER_OPTIONS1_NONE,
                    };
                    dc.PushLayer(&params, None);
                    dc.DrawBitmap(
                        bmp,
                        Some(&rect.d2d()),
                        1.0,
                        D2D1_INTERPOLATION_MODE_LINEAR,
                        None,
                        None,
                    );
                    dc.PopLayer();
                    std::mem::ManuallyDrop::drop(&mut params.geometricMask);
                }
            } else {
                // Stylish fallback gradient cover with SVG music icon
                let stops = [
                    D2D1_GRADIENT_STOP {
                        position: 0.0,
                        color: rgba(ar, ag, ab, 0.88 * alpha),
                    },
                    D2D1_GRADIENT_STOP {
                        position: 1.0,
                        color: rgba(ar * 0.45, ag * 0.38, (ab * 0.95).min(1.0), 0.92 * alpha),
                    },
                ];
                if let Ok(br) = make_linear_brush(
                    dc,
                    rect.x,
                    rect.y,
                    rect.x + rect.w,
                    rect.y + rect.h,
                    &stops,
                ) {
                    dc.FillRoundedRectangle(&rr, &br);
                }
                self.svg.draw(
                    dc,
                    IconKind::Music,
                    rect.x + rect.w * 0.5,
                    rect.y + rect.h * 0.5,
                    rect.w * 0.48,
                    0xFFFFFF,
                    0.92 * alpha,
                );
            }

            // Subtle border around album art
            self.solid_brush.SetColor(&if is_dark {
                rgba(1.0, 1.0, 1.0, 0.22 * alpha)
            } else {
                rgba(0.0, 0.0, 0.0, 0.14 * alpha)
            });
            dc.DrawRoundedRectangle(&rr, &self.solid_brush, 0.8, None);
        }
    }

    /// Draws 5 real-time WASAPI FFT sampled frequency bars (left = lowest bass, right = highest treble).
    #[allow(clippy::too_many_arguments)]
    fn draw_visualizer(
        &self,
        dc: &ID2D1DeviceContext5,
        x: f32,
        cy: f32,
        width: f32,
        max_h: f32,
        is_playing: bool,
        levels: [f32; SPECTRUM_BANDS],
        alpha: f32,
        is_dark: bool,
    ) {
        let [ar, ag, ab] = self.accent_rgb;
        let bar_count = SPECTRUM_BANDS;
        let bar_w = 2.2;
        let gap = (width - bar_w * (bar_count as f32)) / ((bar_count - 1) as f32);

        unsafe {
            for (i, &lvl) in levels.iter().enumerate() {
                let h = if is_playing {
                    (2.4 + lvl.clamp(0.0, 1.0) * (max_h - 2.4)).clamp(2.4, max_h)
                } else {
                    2.4
                };
                let bx = x + (i as f32) * (bar_w + gap);
                let mix = (i as f32) / ((bar_count - 1) as f32);
                let (r, g, b) = if is_dark {
                    (
                        lerp(ar, (ar + 0.25).min(1.0), mix),
                        lerp(ag, (ag + 0.10).min(1.0), mix),
                        lerp(ab, 1.0, mix * 0.5),
                    )
                } else {
                    (ar * 0.78, ag * 0.78, ab * 0.78)
                };
                self.solid_brush.SetColor(&rgba(
                    r,
                    g,
                    b,
                    if is_playing { 0.96 * alpha } else { 0.45 * alpha },
                ));
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: bx,
                            top: cy - h * 0.5,
                            right: bx + bar_w,
                            bottom: cy + h * 0.5,
                        },
                        radiusX: bar_w * 0.5,
                        radiusY: bar_w * 0.5,
                    },
                    &self.solid_brush,
                );
            }
        }
    }
}

fn format_mmss(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let m = total / 60;
    let s = total % 60;
    format!("{:02}:{:02}", m, s)
}

fn current_local_time_strings(use_24h: bool) -> (String, String) {
    let st = unsafe { GetLocalTime() };
    let compact = if use_24h {
        format!("{}月{}日 {:02}:{:02}", st.wMonth, st.wDay, st.wHour, st.wMinute)
    } else {
        let h12 = match st.wHour % 12 {
            0 => 12,
            h => h,
        };
        let meridiem = if st.wHour < 12 { "AM" } else { "PM" };
        format!(
            "{}月{}日 {:02}:{:02} {}",
            st.wMonth, st.wDay, h12, st.wMinute, meridiem
        )
    };
    let week = match st.wDayOfWeek {
        0 => "周日",
        1 => "周一",
        2 => "周二",
        3 => "周三",
        4 => "周四",
        5 => "周五",
        _ => "周六",
    };
    let date = format!("{}月{}日 {}", st.wMonth, st.wDay, week);
    (compact, date)
}

fn draw_text(
    dc: &ID2D1DeviceContext5,
    text: &str,
    fmt: &IDWriteTextFormat,
    rect: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
) {
    let wide = HSTRING::from(text);
    unsafe {
        let rt: &ID2D1RenderTarget = dc;
        rt.DrawText(
            wide.as_wide(),
            fmt,
            &rect,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

fn build_rounded_rect_geometry(
    dc: &ID2D1DeviceContext5,
    rect: Rect,
    r: f32,
) -> windows::core::Result<windows::Win32::Graphics::Direct2D::ID2D1RoundedRectangleGeometry> {
    unsafe {
        let factory = dc.GetFactory()?;
        let rr = D2D1_ROUNDED_RECT {
            rect: rect.d2d(),
            radiusX: r,
            radiusY: r,
        };
        factory.CreateRoundedRectangleGeometry(&rr)
    }
}

fn make_linear_brush(
    dc: &ID2D1DeviceContext5,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    stops: &[D2D1_GRADIENT_STOP],
) -> windows::core::Result<ID2D1LinearGradientBrush> {
    unsafe {
        let rt: &ID2D1RenderTarget = dc;
        let coll = rt.CreateGradientStopCollection(stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: D2D_POINT_2F { x: x0, y: y0 },
            endPoint: D2D_POINT_2F { x: x1, y: y1 },
        };
        dc.CreateLinearGradientBrush(&props, None, &coll)
    }
}

fn make_radial_brush(
    dc: &ID2D1DeviceContext5,
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    stops: &[D2D1_GRADIENT_STOP],
) -> windows::core::Result<ID2D1RadialGradientBrush> {
    unsafe {
        let rt: &ID2D1RenderTarget = dc;
        let coll = rt.CreateGradientStopCollection(stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
        let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
            center: D2D_POINT_2F { x: cx, y: cy },
            gradientOriginOffset: D2D_POINT_2F { x: 0.0, y: 0.0 },
            radiusX: rx.max(1.0),
            radiusY: ry.max(1.0),
        };
        dc.CreateRadialGradientBrush(&props, None, &coll)
    }
}

fn identity_matrix() -> Matrix3x2 {
    Matrix3x2::identity()
}

unsafe fn set_effect_f32(effect: &ID2D1Effect, prop: u32, val: f32) -> windows::core::Result<()> {
    effect.SetValue(
        prop,
        windows::Win32::Graphics::Direct2D::D2D1_PROPERTY_TYPE_FLOAT,
        &val.to_le_bytes(),
    )
}

unsafe fn set_effect_u32(effect: &ID2D1Effect, prop: u32, val: u32) -> windows::core::Result<()> {
    effect.SetValue(
        prop,
        windows::Win32::Graphics::Direct2D::D2D1_PROPERTY_TYPE_UINT32,
        &val.to_le_bytes(),
    )
}
