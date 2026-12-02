use std::time::Instant;
use windows::core::HSTRING;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BORDER_MODE_SOFT, D2D1_COMPOSITE_MODE_SOURCE_OVER, D2D1_GRADIENT_STOP, D2D_POINT_2F,
    D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap1, ID2D1DeviceContext5, ID2D1Effect, ID2D1RadialGradientBrush, ID2D1RenderTarget,
    ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2, D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED,
    D2D1_GAUSSIANBLUR_PROP_BORDER_MODE, D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION,
    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1, D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES,
    D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING,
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
const NEUTRAL_ACCENT: [f32; 3] = [0.34, 0.74, 1.0];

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
        self.w > 0.0
            && self.h > 0.0
            && px >= self.x
            && px <= self.x + self.w
            && py >= self.y
            && py <= self.y + self.h
    }

    pub fn contains_rounded(&self, x: f32, y: f32, radius: f32, padding: f32) -> bool {
        if self.w <= 0.0 || self.h <= 0.0 {
            return false;
        }
        let half_w = self.w * 0.5;
        let half_h = self.h * 0.5;
        let r = radius.min(half_w).min(half_h);
        let dx = ((x - (self.x + half_w)).abs() - (half_w - r)).max(0.0);
        let dy = ((y - (self.y + half_h)).abs() - (half_h - r)).max(0.0);
        dx * dx + dy * dy <= (r + padding).powi(2)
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
    panel_opacity: f32,
}

struct MediaHeader {
    art: Rect,
    title: Rect,
    title_scale: f32,
    visualizer: Rect,
    progress: f32,
}

impl MediaHeader {
    fn new(pill: Rect, compact_width: f32, show_visualizer: bool, has_metadata: bool) -> Self {
        // Keep the compact layout fixed around the spring's final crossing.
        let t = smoothstep(32.0, 142.0, pill.h);
        let inset = (compact_width - pill.w).clamp(0.0, 5.0) * 0.5 * (1.0 - t);
        let art_size = lerp(18.0, 50.0, t);
        let art = Rect {
            x: pill.x + lerp(6.0, 16.0, t) - inset,
            y: pill.y + lerp(pill.h * 0.5 - 9.0, 15.0, t),
            w: art_size,
            h: art_size,
        };
        let title_x = art.x + art.w + lerp(7.0, 12.0, t);
        let title_scale = lerp(1.0, 1.2, t);
        let title_h = 17.0 * title_scale;
        let compact_reserve = if show_visualizer { 32.0 } else { 8.0 };
        let reserve = lerp(compact_reserve, 44.0, t) - inset;
        let compact_lane = compact_width - 31.0 - compact_reserve;
        let title_lane = lerp(compact_lane, pill.w.max(compact_lane), t) * title_scale;
        let title = Rect {
            x: title_x,
            y: art.y + art.h * 0.5 - if has_metadata { 8.0 * t } else { 0.0 } - title_h * 0.5,
            w: (pill.x + pill.w - reserve - title_x).clamp(0.0, title_lane),
            h: title_h,
        };
        let visualizer = Rect {
            x: pill.x + pill.w - lerp(27.0, 36.0, t) + inset,
            y: pill.y + lerp(pill.h * 0.5, 56.0, t),
            w: lerp(19.0, 22.0, t),
            h: 0.0,
        };
        Self {
            art,
            title,
            title_scale,
            visualizer,
            progress: t,
        }
    }

    fn cover_opacity(&self, playing: bool, transition: f32) -> f32 {
        lerp(if playing { 1.0 } else { 0.65 }, 1.0, self.progress) * (1.0 - 0.25 * transition)
    }
}

fn square_crop(width: f32, height: f32) -> D2D_RECT_F {
    let size = width.min(height);
    let left = (width - size) * 0.5;
    let top = (height - size) * 0.5;
    D2D_RECT_F {
        left,
        top,
        right: left + size,
        bottom: top + size,
    }
}

#[cfg(test)]
mod tests {
    use super::{square_crop, MediaHeader, Rect};
    use crate::island::soften_undershoot;
    use crate::physics::Spring;

    #[test]
    fn compact_title_keeps_its_lane_during_rebound() {
        for fps in [30, 60, 120, 144, 280] {
            for bounce in [0.0, 0.34, 0.40] {
                for (compact, visualizer) in [(150.0, true), (126.0, false), (480.0, true)] {
                    let mut width = Spring::new(326.0, 290.0, bounce);
                    let mut height = Spring::new(142.0, 290.0, bounce);
                    width.set_target(compact);
                    height.set_target(28.0);
                    let settled = MediaHeader::new(
                        Rect {
                            x: 0.0,
                            y: 10.0,
                            w: compact,
                            h: 28.0,
                        },
                        compact,
                        visualizer,
                        true,
                    );
                    let dt = 1.0 / fps as f32;
                    for _ in 0..fps {
                        width.update(dt, 0.05);
                        height.update(dt, 0.05);
                        let w = soften_undershoot(width.value, compact.min(326.0), 5.0);
                        let h = soften_undershoot(height.value, 28.0, 3.0);
                        let header = MediaHeader::new(
                            Rect {
                                x: 0.0,
                                y: 10.0,
                                w,
                                h,
                            },
                            compact,
                            visualizer,
                            true,
                        );
                        if height.value <= 28.0 && compact <= 326.0 {
                            assert!((header.title.w - settled.title.w).abs() < 0.001);
                        }
                        assert!(header.art.y >= 10.0);
                        assert!(header.art.y + header.art.h <= 10.0 + h);
                    }
                }
            }
        }
    }

    #[test]
    fn crops_wide_and_tall_art_to_center_without_stretching() {
        let wide = square_crop(150.0, 50.0);
        assert_eq!(
            (wide.left, wide.top, wide.right, wide.bottom),
            (50.0, 0.0, 100.0, 50.0)
        );
        let tall = square_crop(50.0, 150.0);
        assert_eq!(
            (tall.left, tall.top, tall.right, tall.bottom),
            (0.0, 50.0, 50.0, 100.0)
        );
    }

    #[test]
    fn rounded_hit_area_rejects_its_transparent_corners() {
        let pill = Rect {
            x: 22.1,
            y: 10.0,
            w: 150.0,
            h: 28.0,
        };
        assert!(!pill.contains_rounded(22.1, 10.0, 14.0, 0.0));
        assert!(pill.contains_rounded(97.1, 24.0, 14.0, 0.0));
        assert!(!pill.contains_rounded(97.1, 39.0, 14.0, 0.0));
        assert!(pill.contains_rounded(97.1, 39.0, 14.0, 3.0));
    }
}

pub struct IslandRenderer {
    fmt_compact_title: IDWriteTextFormat,
    fmt_idle_time: IDWriteTextFormat,
    fmt_idle_sub: IDWriteTextFormat,
    fmt_exp_title: IDWriteTextFormat,
    fmt_exp_artist: IDWriteTextFormat,
    fmt_time_left: IDWriteTextFormat,
    fmt_time_right: IDWriteTextFormat,
    fmt_timeline_unavailable: IDWriteTextFormat,

    dpi: f32,
    blur_effect: ID2D1Effect,
    cover_blur_effect: ID2D1Effect,
    offscreen_expanded: Option<ID2D1Bitmap1>,
    offscreen_cover: Option<ID2D1Bitmap1>,
    blur_last_used_at: Instant,
    solid_brush: ID2D1SolidColorBrush,
    cached_clip_key: (i32, i32, i32, i32, i32),
    cached_clip_geo: Option<windows::Win32::Graphics::Direct2D::ID2D1RoundedRectangleGeometry>,
    cached_art_clip_key: (i32, i32, i32, i32, i32),
    cached_art_clip_geo: Option<windows::Win32::Graphics::Direct2D::ID2D1RoundedRectangleGeometry>,
    svg: SvgIconCache,

    album_art: Option<ID2D1Bitmap1>,
    album_art_key: Option<(u64, u64)>,
    accent_rgb: [f32; 3],
    target_accent_rgb: [f32; 3],
    cached_title_text: String,
    cached_title_width: f32,

    pub layout: IslandLayout,
}

impl IslandRenderer {
    pub fn new(
        gpu: &GpuContext,
        dc: &ID2D1DeviceContext5,
        dpi: f32,
    ) -> windows::core::Result<Self> {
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
        let fmt_timeline_unavailable = gpu.create_text_format(
            font,
            8.5,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;

        let blur_effect = gpu.create_gaussian_blur_effect(dc)?;
        let cover_blur_effect = gpu.create_gaussian_blur_effect(dc)?;
        let solid_brush = unsafe { dc.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 1.0), None)? };

        Ok(Self {
            fmt_compact_title,
            fmt_idle_time,
            fmt_idle_sub,
            fmt_exp_title,
            fmt_exp_artist,
            fmt_time_left,
            fmt_time_right,
            fmt_timeline_unavailable,
            dpi,
            blur_effect,
            cover_blur_effect,
            offscreen_expanded: None,
            offscreen_cover: None,
            blur_last_used_at: Instant::now(),
            solid_brush,
            cached_clip_key: (-1, -1, -1, -1, -1),
            cached_clip_geo: None,
            cached_art_clip_key: (-1, -1, -1, -1, -1),
            cached_art_clip_geo: None,
            svg: SvgIconCache::new(),
            album_art: None,
            album_art_key: None,
            accent_rgb: NEUTRAL_ACCENT,
            target_accent_rgb: NEUTRAL_ACCENT,
            cached_title_text: String::new(),
            cached_title_width: 0.0,
            layout: IslandLayout::default(),
        })
    }

    pub fn set_canvas_dpi(&mut self, dpi: f32) {
        self.dpi = dpi;
        self.release_transient_blur_surfaces();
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
            if let Ok(layout) =
                gpu.dwrite_factory
                    .CreateTextLayout(&wide, &self.fmt_compact_title, 10000.0, 28.0)
            {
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
    ) -> bool {
        let art_key = media
            .art_bytes
            .as_ref()
            .filter(|_| media.has_session)
            .map(|_| (media.track_revision, media.art_revision));
        if art_key == self.album_art_key {
            return false;
        }
        self.album_art_key = art_key;
        if let Some(bytes) = media.art_bytes.as_ref().filter(|_| art_key.is_some()) {
            if let Ok((bitmap, accent)) = gpu.decode_album_art(dc, bytes) {
                self.album_art = Some(bitmap);
                self.target_accent_rgb = accent;
                return true;
            }
        }
        self.album_art = None;
        self.target_accent_rgb = NEUTRAL_ACCENT;
        false
    }

    pub fn hit_test(&self, x: f32, y: f32) -> HitTarget {
        let layout = &self.layout;
        if !layout
            .pill
            .contains_rounded(x, y, layout.corner_radius, 0.0)
        {
            return HitTarget::None;
        }
        if layout.panel_opacity > 0.01 {
            for (area, target) in [
                (layout.btn_settings, HitTarget::BtnSettings),
                (layout.btn_play, HitTarget::BtnPlayPause),
                (layout.btn_prev, HitTarget::BtnPrev),
                (layout.btn_next, HitTarget::BtnNext),
                (layout.progress_hit, HitTarget::ProgressBar),
            ] {
                if area.contains(x, y) {
                    return if layout.panel_opacity >= 0.65 {
                        target
                    } else {
                        HitTarget::None
                    };
                }
            }
        }
        HitTarget::PillBody
    }

    pub fn release_transient_blur_surfaces(&mut self) {
        if self.offscreen_expanded.is_some() {
            unsafe {
                self.blur_effect.SetInput(0, None, true);
            }
            self.offscreen_expanded = None;
        }
        if self.offscreen_cover.is_some() {
            unsafe {
                self.cover_blur_effect.SetInput(0, None, true);
            }
            self.offscreen_cover = None;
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
        pill: Rect,
        corner_r: f32,
        morph_t: f32,
        compact_width: f32,
        cover_transition: f32,
        allow_blur: bool,
        hover_target: HitTarget,
        pressed_target: HitTarget,
        seek_preview: Option<f32>,
    ) {
        let accent_reveal = if cfg.accent_from_cover && media.has_session {
            1.0 - cover_transition
        } else {
            0.0
        };
        self.accent_rgb = std::array::from_fn(|i| {
            lerp(NEUTRAL_ACCENT[i], self.target_accent_rgb[i], accent_reveal)
        });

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
                y: pill.y + 76.0,
                w: (pill.w - 32.0).max(40.0),
                h: 4.0,
            };
            self.layout.progress_hit = if media.has_timeline() && media.can_seek {
                Rect {
                    x: pill.x + 12.0,
                    y: pill.y + 67.0,
                    w: (pill.w - 24.0).max(40.0),
                    h: 22.0,
                }
            } else {
                Rect::default()
            };
            let cx = pill.x + pill.w * 0.5;
            let cy = pill.y + (pill.h - 21.0).min(116.0);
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

        let panel_opacity = if media.has_session {
            smoothstep(121.0, 141.0, pill.h) * smoothstep(0.54, 0.92, morph_t)
        } else {
            smoothstep(49.0, 65.0, pill.h) * smoothstep(0.42, 0.90, morph_t)
        };
        self.layout.panel_opacity = panel_opacity;
        let interactions_ready = panel_opacity >= 0.65;
        let hover_target = if interactions_ready {
            hover_target
        } else {
            HitTarget::None
        };
        let pressed_target = if interactions_ready {
            pressed_target
        } else {
            HitTarget::None
        };
        let sigma = (1.0 - panel_opacity) * 3.0;
        let mut panel_blurred = false;
        let mut cover_blurred = false;
        let metadata = media.artist_or_album();
        let header = media.has_session.then(|| {
            MediaHeader::new(
                pill,
                compact_width,
                cfg.show_visualizer,
                !metadata.is_empty(),
            )
        });

        unsafe {
            if let Some(ref header) = header {
                if allow_blur && cover_transition > 0.10 && self.album_art.is_some() {
                    if self.offscreen_cover.is_none() {
                        let size = main_target.GetPixelSize();
                        self.offscreen_cover = gpu
                            .create_offscreen_bitmap(dc, size.width, size.height, self.dpi)
                            .ok();
                    }
                    if let Some(bitmap) = self.offscreen_cover.clone() {
                        dc.SetTarget(&bitmap);
                        dc.BeginDraw();
                        dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                        dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
                        self.draw_album_art(
                            dc,
                            header.art,
                            lerp(5.0, 14.0, header.progress),
                            header.cover_opacity(media.is_playing, cover_transition),
                            cfg.is_dark_effective(),
                        );
                        cover_blurred = dc.EndDraw(None, None).is_ok();
                    }
                }
            }
            if allow_blur && panel_opacity > 0.01 && sigma > 0.35 {
                if self.offscreen_expanded.is_none() {
                    let size = main_target.GetPixelSize();
                    // The dimensions come from the bound target, including after a canvas resize.
                    self.offscreen_expanded = gpu
                        .create_offscreen_bitmap(dc, size.width, size.height, self.dpi)
                        .ok();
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
                        pill,
                        1.0,
                        hover_target,
                        pressed_target,
                        seek_preview,
                    );
                    panel_blurred = dc.EndDraw(None, None).is_ok();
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

            if let Some(ref header) = header {
                self.draw_media_header(
                    dc,
                    cfg,
                    media,
                    spectrum_levels,
                    header,
                    metadata,
                    cover_transition,
                    cover_blurred,
                );
            } else {
                let compact_alpha = (1.0 - panel_opacity) * (1.0 - smoothstep(0.38, 0.82, morph_t));
                if compact_alpha > 0.01 && cfg.idle_content == IdleContent::Time {
                    self.draw_idle_clock(dc, cfg, pill, compact_alpha);
                }
            }

            if panel_opacity > 0.01 {
                if panel_blurred {
                    if let Some(ref bitmap) = self.offscreen_expanded {
                        self.composite_blurred_bitmap(
                            dc,
                            &self.blur_effect,
                            bitmap,
                            sigma,
                            panel_opacity,
                        );
                    }
                } else {
                    self.draw_expanded_content(
                        dc,
                        cfg,
                        media,
                        pill,
                        panel_opacity,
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

            if panel_blurred || cover_blurred {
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
        effect: &ID2D1Effect,
        source: &ID2D1Bitmap1,
        sigma: f32,
        opacity: f32,
    ) {
        unsafe {
            effect.SetInput(0, source, true);
            let _ = set_effect_f32(
                effect,
                D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                sigma,
            );
            let _ = set_effect_u32(
                effect,
                D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0 as u32,
                D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED.0 as u32,
            );
            let _ = set_effect_u32(
                effect,
                D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32,
                D2D1_BORDER_MODE_SOFT.0 as u32,
            );

            if let Ok(output) = effect.GetOutput() {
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

    fn draw_idle_clock(&self, dc: &ID2D1DeviceContext5, cfg: &AppConfig, pill: Rect, alpha: f32) {
        let (clock, _) = current_local_time_strings(cfg.use_24h_time);
        let tone = if cfg.is_dark_effective() { 0.96 } else { 0.09 };
        unsafe {
            self.solid_brush
                .SetColor(&rgba(tone, tone, tone, 0.95 * alpha));
        }
        draw_text(
            dc,
            &clock,
            &self.fmt_idle_time,
            D2D_RECT_F {
                left: pill.x + 8.0,
                top: pill.y,
                right: pill.x + pill.w - 8.0,
                bottom: pill.y + pill.h,
            },
            &self.solid_brush,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_media_header(
        &mut self,
        dc: &ID2D1DeviceContext5,
        cfg: &AppConfig,
        media: &MediaSnapshot,
        spectrum_levels: [f32; SPECTRUM_BANDS],
        header: &MediaHeader,
        metadata: &str,
        cover_transition: f32,
        cover_blurred: bool,
    ) {
        let is_dark = cfg.is_dark_effective();
        let t = header.progress;
        if let Some((bitmap, geometry)) = self
            .offscreen_cover
            .as_ref()
            .zip(self.cached_art_clip_geo.as_ref())
            .filter(|_| cover_blurred)
        {
            unsafe {
                let mut clip = album_clip(header.art, geometry, 1.0);
                dc.PushLayer(&clip, None);
                self.composite_blurred_bitmap(
                    dc,
                    &self.cover_blur_effect,
                    bitmap,
                    cover_transition * 2.8,
                    1.0,
                );
                dc.PopLayer();
                std::mem::ManuallyDrop::drop(&mut clip.geometricMask);
            }
        } else {
            self.draw_album_art(
                dc,
                header.art,
                lerp(5.0, 14.0, t),
                header.cover_opacity(media.is_playing, cover_transition),
                is_dark,
            );
        }

        if cfg.show_visualizer {
            self.draw_visualizer(
                dc,
                header.visualizer.x,
                header.visualizer.y,
                header.visualizer.w,
                lerp(12.0, 14.0, t),
                media.is_playing,
                spectrum_levels,
                1.0,
                is_dark,
            );
        }

        let title_opacity = if cfg.show_compact_title {
            1.0
        } else {
            smoothstep(0.18, 0.70, t)
        };
        let tone = if is_dark { 0.97 } else { 0.09 };
        if title_opacity > 0.01 && header.title.w > 0.0 {
            let scale = header.title_scale;
            unsafe {
                self.solid_brush
                    .SetColor(&rgba(tone, tone, tone, 0.97 * title_opacity));
                let transform = Matrix3x2 {
                    M11: scale,
                    M22: scale,
                    M31: header.title.x,
                    M32: header.title.y,
                    ..Matrix3x2::identity()
                };
                dc.SetTransform(&transform);
                draw_text(
                    dc,
                    media.title.trim(),
                    &self.fmt_compact_title,
                    D2D_RECT_F {
                        left: 0.0,
                        top: 0.0,
                        right: header.title.w / scale,
                        bottom: header.title.h / scale,
                    },
                    &self.solid_brush,
                );
                dc.SetTransform(&identity_matrix());
            }
        }

        let artist_alpha = smoothstep(0.48, 0.92, t);
        if artist_alpha > 0.01 && !metadata.is_empty() {
            let color = if is_dark {
                rgba(0.76, 0.78, 0.84, 0.90 * artist_alpha)
            } else {
                rgba(0.34, 0.36, 0.42, 0.94 * artist_alpha)
            };
            unsafe {
                self.solid_brush.SetColor(&color);
            }
            draw_text(
                dc,
                metadata,
                &self.fmt_exp_artist,
                D2D_RECT_F {
                    left: header.title.x,
                    top: header.title.y + header.title.h,
                    right: header.title.x + header.title.w,
                    bottom: header.title.y + header.title.h + 16.0,
                },
                &self.solid_brush,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_expanded_content(
        &mut self,
        dc: &ID2D1DeviceContext5,
        cfg: &AppConfig,
        media: &MediaSnapshot,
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

        let [ar, ag, ab] = self.accent_rgb;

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

        // 4. Interactive Timeline Progress Bar + Timestamps
        let pb = self.layout.progress_bar;
        let has_timeline = media.has_timeline();
        let can_seek = has_timeline && media.can_seek;
        let seek_preview = seek_preview.filter(|_| can_seek);
        let is_prog_hover = can_seek && (hover == HitTarget::ProgressBar || seek_preview.is_some());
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

            if is_prog_hover {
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
            let duration_label;
            let (right_s, right_format) = if has_timeline {
                duration_label = format_mmss(media.duration_secs);
                (duration_label.as_str(), &self.fmt_time_right)
            } else {
                ("未提供歌曲进度", &self.fmt_timeline_unavailable)
            };
            let time_color = if is_dark {
                rgba(0.86, 0.87, 0.90, 0.96 * alpha)
            } else {
                rgba(0.27, 0.29, 0.33, 0.99 * alpha)
            };
            self.solid_brush.SetColor(&time_color);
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
                right_s,
                right_format,
                D2D_RECT_F {
                    left: pb.x + 56.0,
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
            22.0,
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
            28.0,
            hover == HitTarget::BtnPlayPause,
            pressed == HitTarget::BtnPlayPause,
            alpha,
            is_dark,
        );
        self.draw_transport_button(
            dc,
            self.layout.btn_next,
            IconKind::SkipNext,
            22.0,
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
        let rad = (icon_size + 4.0) * 0.5 * scale;

        if hovered || pressed {
            unsafe {
                let bg_a = if pressed { 0.20 } else { 0.12 };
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
        }
        self.svg.draw(
            dc,
            icon,
            cx,
            cy,
            icon_size * scale,
            if is_dark { 0xF4F4F5 } else { 0x18181B },
            0.98 * alpha,
        );
    }

    fn draw_album_art(
        &mut self,
        dc: &ID2D1DeviceContext5,
        rect: Rect,
        radius: f32,
        alpha: f32,
        is_dark: bool,
    ) {
        unsafe {
            let rr = D2D1_ROUNDED_RECT {
                rect: rect.d2d(),
                radiusX: radius,
                radiusY: radius,
            };
            if let Some(ref bmp) = self.album_art {
                let art_key = (
                    (rect.x * 8.0).round() as i32,
                    (rect.y * 8.0).round() as i32,
                    (rect.w * 8.0).round() as i32,
                    (rect.h * 8.0).round() as i32,
                    (radius * 8.0).round() as i32,
                );
                if art_key != self.cached_art_clip_key || self.cached_art_clip_geo.is_none() {
                    self.cached_art_clip_geo = build_rounded_rect_geometry(dc, rect, radius).ok();
                    self.cached_art_clip_key = art_key;
                }
                if let Some(ref geo) = self.cached_art_clip_geo {
                    let mut params = album_clip(rect, geo, alpha);
                    let size = bmp.GetSize();
                    let source = square_crop(size.width, size.height);
                    dc.PushLayer(&params, None);
                    dc.DrawBitmap(
                        bmp,
                        Some(&rect.d2d()),
                        1.0,
                        D2D1_INTERPOLATION_MODE_LINEAR,
                        Some(&source),
                        None,
                    );
                    dc.PopLayer();
                    std::mem::ManuallyDrop::drop(&mut params.geometricMask);
                    return;
                }
            }
            let tone = if is_dark { 1.0 } else { 0.0 };
            self.solid_brush.SetColor(&rgba(tone, tone, tone, 0.07));
            dc.FillRoundedRectangle(&rr, &self.solid_brush);
            self.solid_brush.SetColor(&rgba(tone, tone, tone, 0.12));
            dc.DrawRoundedRectangle(&rr, &self.solid_brush, 0.7, None);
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
                    if is_playing {
                        0.96 * alpha
                    } else {
                        0.45 * alpha
                    },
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
        format!(
            "{}月{}日 {:02}:{:02}",
            st.wMonth, st.wDay, st.wHour, st.wMinute
        )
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

fn album_clip(
    rect: Rect,
    geometry: &windows::Win32::Graphics::Direct2D::ID2D1RoundedRectangleGeometry,
    opacity: f32,
) -> D2D1_LAYER_PARAMETERS1 {
    D2D1_LAYER_PARAMETERS1 {
        contentBounds: rect.d2d(),
        geometricMask: std::mem::ManuallyDrop::new(Some(geometry.clone().into())),
        maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
        maskTransform: identity_matrix(),
        opacity,
        opacityBrush: std::mem::ManuallyDrop::new(None),
        layerOptions: D2D1_LAYER_OPTIONS1_NONE,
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
        let coll =
            rt.CreateGradientStopCollection(stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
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
