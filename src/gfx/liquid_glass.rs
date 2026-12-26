
use std::ffi::c_void;
use std::mem::size_of;
use std::time::{Duration, Instant};

use windows::core::{Interface, Result};
use windows::Win32::Foundation::{LUID, RECT};
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11BlendState, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader,
    ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BLEND_DESC, D3D11_BOX, D3D11_BUFFER_DESC, D3D11_COLOR_WRITE_ENABLE_ALL,
    D3D11_COMPARISON_NEVER, D3D11_CULL_NONE, D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_LINEAR,
    D3D11_RASTERIZER_DESC, D3D11_RENDER_TARGET_BLEND_DESC, D3D11_SAMPLER_DESC,
    D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIOutput1, IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource,
    IDXGISwapChain1, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT,
};

use crate::config::{
    AppConfig, LIQUID_GLASS_BG_OPACITY_MAX, LIQUID_GLASS_BG_OPACITY_MIN, LIQUID_GLASS_MAGNIFY_MAX,
    LIQUID_GLASS_MAGNIFY_MIN, LIQUID_GLASS_REFRACTION_MAX, LIQUID_GLASS_REFRACTION_MIN,
    LIQUID_GLASS_SPECULAR_MAX, LIQUID_GLASS_SPECULAR_MIN,
};
use crate::gfx::GpuContext;
use crate::island::renderer::Rect;
use crate::logger;

const VS_BYTECODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/liquid_glass_vs.cso"));
const PS_BYTECODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/liquid_glass_ps.cso"));

const DDA_RETRY_BACKOFF: Duration = Duration::from_millis(500);
const DDA_NO_OUTPUT_BACKOFFS: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_secs(2),
    Duration::from_secs(5),
];

fn adapter_miss_backoff(step: u32) -> Duration {
    let idx = (step as usize).min(DDA_NO_OUTPUT_BACKOFFS.len() - 1);
    DDA_NO_OUTPUT_BACKOFFS[idx]
}

const SDR_WHITE_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

const CAPTURE_REACH_DIP: f32 = 48.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiquidGlassStyle {
    pub is_dark: bool,
    pub bg_overlay_alpha: f32,
    pub specular_strength: f32,
    pub refraction_strength: f32,
    pub magnify_scale: f32,
}

impl LiquidGlassStyle {
    pub fn from_config(cfg: &AppConfig) -> Self {
        Self {
            is_dark: cfg.is_dark_effective(),
            bg_overlay_alpha: if cfg.liquid_glass_bg_enabled {
                cfg.liquid_glass_bg_opacity
                    .clamp(LIQUID_GLASS_BG_OPACITY_MIN, LIQUID_GLASS_BG_OPACITY_MAX)
            } else {
                0.0
            },
            specular_strength: if cfg.liquid_glass_specular_enabled {
                cfg.liquid_glass_specular_strength
                    .clamp(LIQUID_GLASS_SPECULAR_MIN, LIQUID_GLASS_SPECULAR_MAX)
            } else {
                0.0
            },
            refraction_strength: if cfg.liquid_glass_refraction_enabled {
                cfg.liquid_glass_refraction_strength
                    .clamp(LIQUID_GLASS_REFRACTION_MIN, LIQUID_GLASS_REFRACTION_MAX)
            } else {
                0.0
            },
            magnify_scale: if cfg.liquid_glass_magnify_enabled {
                cfg.liquid_glass_magnify_scale
                    .clamp(LIQUID_GLASS_MAGNIFY_MIN, LIQUID_GLASS_MAGNIFY_MAX)
            } else {
                1.0
            },
        }
    }

    #[cfg(test)]
    fn default_for_theme(is_dark: bool) -> Self {
        use crate::config::{
            LIQUID_GLASS_BG_OPACITY_DEFAULT, LIQUID_GLASS_MAGNIFY_DEFAULT,
            LIQUID_GLASS_REFRACTION_DEFAULT, LIQUID_GLASS_SPECULAR_DEFAULT,
        };
        Self {
            is_dark,
            bg_overlay_alpha: LIQUID_GLASS_BG_OPACITY_DEFAULT,
            specular_strength: LIQUID_GLASS_SPECULAR_DEFAULT,
            refraction_strength: LIQUID_GLASS_REFRACTION_DEFAULT,
            magnify_scale: LIQUID_GLASS_MAGNIFY_DEFAULT,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
struct GlassConstants {
    viewport: [f32; 4],
    pill_rect: [f32; 4],
    shape_params: [f32; 4],
    optics: [f32; 4],
    lighting: [f32; 4],
    light_offset: [f32; 4],
    bg_metrics: [f32; 4],
    aux_rect: [f32; 4],
    aux_params: [f32; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackdropUpdate {
    Updated,
    Unchanged,
    Unavailable,
}

struct GlassPipeline {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cbuffer: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    rasterizer: ID3D11RasterizerState,
    blend: ID3D11BlendState,
    last_cb: Option<GlassConstants>,
}

impl GlassPipeline {
    fn new(device: &ID3D11Device) -> Result<Self> {
        unsafe {
            let vs_bc = crate::gfx::decode_shader_bytecode(VS_BYTECODE)?;
            let mut vs: Option<ID3D11VertexShader> = None;
            device.CreateVertexShader(&vs_bc, None, Some(&mut vs))?;
            let vs = vs.unwrap();

            let ps_bc = crate::gfx::decode_shader_bytecode(PS_BYTECODE)?;
            let mut ps: Option<ID3D11PixelShader> = None;
            device.CreatePixelShader(&ps_bc, None, Some(&mut ps))?;
            let ps = ps.unwrap();

            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: size_of::<GlassConstants>() as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            let mut cbuffer: Option<ID3D11Buffer> = None;
            device.CreateBuffer(&cb_desc, None, Some(&mut cbuffer))?;
            let cbuffer = cbuffer.unwrap();

            let samp_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut sampler: Option<ID3D11SamplerState> = None;
            device.CreateSamplerState(&samp_desc, Some(&mut sampler))?;
            let sampler = sampler.unwrap();

            let rast_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                ScissorEnable: true.into(),
                DepthClipEnable: false.into(),
                ..Default::default()
            };
            let mut rasterizer: Option<ID3D11RasterizerState> = None;
            device.CreateRasterizerState(&rast_desc, Some(&mut rasterizer))?;
            let rasterizer = rasterizer.unwrap();

            let mut blend_desc = D3D11_BLEND_DESC::default();
            blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: false.into(),
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
                ..Default::default()
            };
            let mut blend: Option<ID3D11BlendState> = None;
            device.CreateBlendState(&blend_desc, Some(&mut blend))?;
            let blend = blend.unwrap();

            Ok(Self {
                vs,
                ps,
                cbuffer,
                sampler,
                rasterizer,
                blend,
                last_cb: None,
            })
        }
    }
}

struct SdrWhiteState {
    display_target: Option<(LUID, u32)>,
    sdr_white_scale: f32,
    sdr_white_checked_at: Option<Instant>,
}

impl SdrWhiteState {
    fn new() -> Self {
        Self {
            display_target: None,
            sdr_white_scale: 1.0,
            sdr_white_checked_at: None,
        }
    }

    fn refresh(&mut self, device_name: &[u16; 32]) -> bool {
        self.refresh_with(
            Instant::now(),
            || find_display_target_for_gdi_name(device_name),
            query_sdr_white_scale,
        )
    }

    fn refresh_with<F, Q>(
        &mut self,
        now: Instant,
        find_target: F,
        query_scale: Q,
    ) -> bool
    where
        F: FnOnce() -> Option<(LUID, u32)>,
        Q: FnOnce(LUID, u32) -> Option<f32>,
    {
        if let Some(t) = self.sdr_white_checked_at {
            if now.saturating_duration_since(t) < SDR_WHITE_REFRESH_INTERVAL {
                return false;
            }
        }
        self.sdr_white_checked_at = Some(now);
        if self.display_target.is_none() {
            self.display_target = find_target();
        }
        let Some((adapter_id, target_id)) = self.display_target else {
            return false;
        };
        let Some(new_scale) = query_scale(adapter_id, target_id) else {
            self.display_target = None;
            return false;
        };
        let changed = (new_scale - self.sdr_white_scale).abs() > 1e-4;
        self.sdr_white_scale = new_scale;
        changed
    }
}

struct OutputDuplicator {
    duplication: IDXGIOutputDuplication,
    desktop_rect: RECT,
    has_desktop_frame: bool,
    device_name: [u16; 32],
    sdr_white: SdrWhiteState,
}

impl OutputDuplicator {
    fn refresh_sdr_white(&mut self) -> bool {
        self.sdr_white.refresh(&self.device_name)
    }
}

struct FrameGuard<'a>(&'a IDXGIOutputDuplication);

impl Drop for FrameGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.ReleaseFrame();
        }
    }
}

pub struct LiquidGlassEngine {
    d3d_ctx: Option<ID3D11DeviceContext>,
    pipeline: Option<GlassPipeline>,
    backbuffer_rtv: Option<ID3D11RenderTargetView>,
    duplicator: Option<OutputDuplicator>,
    retry_after: Option<Instant>,
    no_output_backoff_step: u32,
    src_box_retried: bool,
    logged_unavailable: bool,
    bg_tex: Option<ID3D11Texture2D>,
    bg_srv: Option<ID3D11ShaderResourceView>,
    bg_tex_size: (u32, u32),
    bg_format: DXGI_FORMAT,
    bg_sdr_white_scale: f32,
    bg_origin: (i32, i32),
    bg_valid_size: (u32, u32),
    has_valid_bg: bool,
    last_capture_rect: Option<RECT>,
    dirty_buf: Vec<RECT>,
    move_buf: Vec<DXGI_OUTDUPL_MOVE_RECT>,
}

impl LiquidGlassEngine {
    pub fn new() -> Self {
        Self {
            d3d_ctx: None,
            pipeline: None,
            backbuffer_rtv: None,
            duplicator: None,
            retry_after: None,
            no_output_backoff_step: 0,
            src_box_retried: false,
            logged_unavailable: false,
            bg_tex: None,
            bg_srv: None,
            bg_tex_size: (0, 0),
            bg_format: DXGI_FORMAT_B8G8R8A8_UNORM,
            bg_sdr_white_scale: 1.0,
            bg_origin: (0, 0),
            bg_valid_size: (0, 0),
            has_valid_bg: false,
            last_capture_rect: None,
            dirty_buf: Vec::new(),
            move_buf: Vec::new(),
        }
    }

    pub fn is_active(&self) -> bool {
        self.pipeline.is_some()
            || self.duplicator.is_some()
            || self.bg_tex.is_some()
            || self.backbuffer_rtv.is_some()
    }

    pub fn release_swap_chain_target(&mut self) {
        self.backbuffer_rtv = None;
    }

    fn clear_duplicator_state(&mut self, release_bg: bool) -> bool {
        let mut released = self.duplicator.take().is_some();
        self.has_valid_bg = false;
        self.last_capture_rect = None;
        self.bg_sdr_white_scale = 1.0;
        if release_bg {
            if self.bg_srv.take().is_some() {
                released = true;
            }
            if self.bg_tex.take().is_some() {
                released = true;
            }
            self.bg_tex_size = (0, 0);
            self.bg_valid_size = (0, 0);
            self.bg_format = DXGI_FORMAT_B8G8R8A8_UNORM;
        }
        released
    }

    pub fn release_resources(&mut self) {
        self.backbuffer_rtv = None;
        self.clear_duplicator_state(true);
        self.pipeline = None;
        self.d3d_ctx = None;
        self.retry_after = None;
        self.no_output_backoff_step = 0;
        self.src_box_retried = false;
        self.logged_unavailable = false;
        self.dirty_buf.clear();
        self.dirty_buf.shrink_to_fit();
        self.move_buf.clear();
        self.move_buf.shrink_to_fit();
    }

    fn ensure_context(&mut self, gpu: &GpuContext) -> Option<ID3D11DeviceContext> {
        if self.d3d_ctx.is_none() {
            self.d3d_ctx = unsafe { gpu.d3d_device.GetImmediateContext().ok() };
        }
        self.d3d_ctx.clone()
    }

    fn ensure_pipeline(&mut self, gpu: &GpuContext) -> bool {
        if self.pipeline.is_none() {
            match GlassPipeline::new(&gpu.d3d_device) {
                Ok(p) => self.pipeline = Some(p),
                Err(err) => {
                    logger::error("GFX", &format!("Liquid glass shader init failed: {err}"));
                    return false;
                }
            }
        }
        true
    }

    fn ensure_backbuffer_rtv(
        &mut self,
        gpu: &GpuContext,
        swap_chain: &IDXGISwapChain1,
    ) -> Option<ID3D11RenderTargetView> {
        if self.backbuffer_rtv.is_none() {
            unsafe {
                let tex: ID3D11Texture2D = swap_chain.GetBuffer(0).ok()?;
                let mut rtv: Option<ID3D11RenderTargetView> = None;
                gpu.d3d_device
                    .CreateRenderTargetView(&tex, None, Some(&mut rtv))
                    .ok()?;
                self.backbuffer_rtv = rtv;
            }
        }
        self.backbuffer_rtv.clone()
    }

    pub fn invalidate_backdrop(&mut self) {
        self.has_valid_bg = false;
        self.last_capture_rect = None;
    }

    pub fn reset_retry_backoff(&mut self) {
        self.retry_after = None;
        self.no_output_backoff_step = 0;
        self.src_box_retried = false;
        self.logged_unavailable = false;
    }

    fn clear_duplicator_and_trim(&mut self, gpu: &GpuContext) {
        if self.clear_duplicator_state(true) {
            gpu.trim_gpu_memory();
        }
    }

    fn warn_unavailable_once(&mut self, msg: impl FnOnce() -> String) {
        if !self.logged_unavailable {
            logger::warn("GFX", &msg());
            self.logged_unavailable = true;
        }
    }

    pub fn reset_duplicator(&mut self, gpu: &GpuContext) {
        // 切换显示器/显示拓扑时一并释放背景纹理，避免异质副卡场景下 4K HDR 显存残留
        self.clear_duplicator_and_trim(gpu);
        self.reset_retry_backoff();
    }

    fn record_src_box_oob(&mut self, now: Instant) -> bool {
        if !self.src_box_retried {
            self.src_box_retried = true;
            self.retry_after = None;
            false
        } else {
            self.retry_after = Some(now + DDA_RETRY_BACKOFF);
            true
        }
    }

    pub fn poll_desktop_backdrop(
        &mut self,
        gpu: &GpuContext,
        win_rect: RECT,
        dpi: f32,
        pill_dip: Rect,
        refraction_strength: f32,
    ) -> BackdropUpdate {
        if win_rect.right <= win_rect.left || win_rect.bottom <= win_rect.top {
            return BackdropUpdate::Unavailable;
        }
        let scale = (dpi / 96.0).max(1.0);
        let pill_screen = if pill_dip.w > 1.0 && pill_dip.h > 1.0 {
            RECT {
                left: win_rect.left + (pill_dip.x * scale).floor() as i32,
                top: win_rect.top + (pill_dip.y * scale).floor() as i32,
                right: win_rect.left + ((pill_dip.x + pill_dip.w) * scale).ceil() as i32,
                bottom: win_rect.top + ((pill_dip.y + pill_dip.h) * scale).ceil() as i32,
            }
        } else {
            win_rect
        };
        let reach_px = (capture_reach_dip(refraction_strength) * scale).ceil() as i32;
        self.sync_backdrop_for_rect(gpu, pill_screen, reach_px)
    }

    fn sync_backdrop_for_rect(
        &mut self,
        gpu: &GpuContext,
        win_rect: RECT,
        reach_px: i32,
    ) -> BackdropUpdate {
        let center_x = (win_rect.left + win_rect.right) / 2;
        let center_y = (win_rect.top + win_rect.bottom) / 2;

        let was_attached = self.duplicator.is_some();
        if !self.ensure_duplicator(gpu, center_x, center_y) {
            return BackdropUpdate::Unavailable;
        }
        let just_attached = !was_attached && self.duplicator.is_some();

        let Some(ctx) = self.ensure_context(gpu) else {
            return BackdropUpdate::Unavailable;
        };
        let Some(mut dup) = self.duplicator.take() else {
            return BackdropUpdate::Unavailable;
        };

        let mut sdr_white_changed = false;
        if self.has_valid_bg && self.bg_format == DXGI_FORMAT_R16G16B16A16_FLOAT {
            if dup.refresh_sdr_white() {
                self.bg_sdr_white_scale = dup.sdr_white.sdr_white_scale;
                sdr_white_changed = true;
            }
        }
        let unchanged = if sdr_white_changed {
            BackdropUpdate::Updated
        } else {
            BackdropUpdate::Unchanged
        };

        let out_rect = dup.desktop_rect;
        let cap_rect = clamp_capture_rect(win_rect, reach_px, out_rect);
        if cap_rect.right <= cap_rect.left || cap_rect.bottom <= cap_rect.top {
            self.duplicator = Some(dup);
            return BackdropUpdate::Unavailable;
        }
        let local_cap = RECT {
            left: cap_rect.left - out_rect.left,
            top: cap_rect.top - out_rect.top,
            right: cap_rect.right - out_rect.left,
            bottom: cap_rect.bottom - out_rect.top,
        };

        let (result, keep_dup) =
            self.poll_duplicator_frames(gpu, &ctx, &mut dup, cap_rect, local_cap, just_attached, unchanged);
        if keep_dup {
            self.duplicator = Some(dup);
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn poll_duplicator_frames(
        &mut self,
        gpu: &GpuContext,
        ctx: &ID3D11DeviceContext,
        dup: &mut OutputDuplicator,
        cap_rect: RECT,
        local_cap: RECT,
        just_attached: bool,
        unchanged: BackdropUpdate,
    ) -> (BackdropUpdate, bool) {
        let max_attempts = if !dup.has_desktop_frame { 3 } else { 1 };
        for attempt in 0..max_attempts {
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            let timeout_ms = if just_attached && !dup.has_desktop_frame {
                if attempt == 0 { 16 } else { 4 }
            } else {
                0
            };
            let acquire_hr = unsafe {
                dup.duplication
                    .AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource)
            };

            match acquire_hr {
                Ok(()) => {
                    let guard = FrameGuard(&dup.duplication);
                    if frame_info.LastPresentTime != 0 {
                        dup.has_desktop_frame = true;
                    }
                    if !frame_has_valid_desktop_image(
                        dup.has_desktop_frame,
                        frame_info.LastPresentTime,
                    ) {
                        continue;
                    }
                    let rect_changed = self.last_capture_rect != Some(cap_rect);
                    let must_copy = !self.has_valid_bg
                        || rect_changed
                        || frame_touches_rect(
                            &dup.duplication,
                            &frame_info,
                            local_cap,
                            &mut self.dirty_buf,
                            &mut self.move_buf,
                        );
                    if !must_copy {
                        return (unchanged, true);
                    }
                    let Some(desktop_tex) = resource.and_then(|r| r.cast::<ID3D11Texture2D>().ok())
                    else {
                        return (unchanged, true);
                    };
                    let mut src_desc = D3D11_TEXTURE2D_DESC::default();
                    unsafe {
                        desktop_tex.GetDesc(&mut src_desc);
                    }
                    let Some(src_box) =
                        src_box_within_surface(local_cap, src_desc.Width, src_desc.Height)
                    else {
                        drop(guard);
                        // 越界首次允许立即重连 1 次（常见于分辨率瞬态变化），连续失败再释放背景并退避
                        let should_release_bg = self.record_src_box_oob(Instant::now());
                        if self.clear_duplicator_state(should_release_bg) && should_release_bg {
                            gpu.trim_gpu_memory();
                        }
                        return (BackdropUpdate::Unavailable, false);
                    };
                    let valid_w = (cap_rect.right - cap_rect.left) as u32;
                    let valid_h = (cap_rect.bottom - cap_rect.top) as u32;
                    let Some(bg_tex) = self.ensure_bg_texture(gpu, valid_w, valid_h, src_desc.Format) else {
                        self.has_valid_bg = false;
                        self.last_capture_rect = None;
                        self.bg_valid_size = (0, 0);
                        return (BackdropUpdate::Unavailable, true);
                    };
                    unsafe {
                        ctx.CopySubresourceRegion(
                            bg_tex,
                            0,
                            0,
                            0,
                            0,
                            &desktop_tex,
                            0,
                            Some(&src_box),
                        );
                    }
                    drop(guard);
                    if src_desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                        dup.refresh_sdr_white();
                        self.bg_sdr_white_scale = dup.sdr_white.sdr_white_scale;
                    } else {
                        dup.sdr_white = SdrWhiteState::new();
                        self.bg_sdr_white_scale = 1.0;
                    }
                    self.bg_origin = (cap_rect.left, cap_rect.top);
                    self.bg_valid_size = (valid_w, valid_h);
                    self.has_valid_bg = true;
                    self.last_capture_rect = Some(cap_rect);
                    self.src_box_retried = false;
                    return (BackdropUpdate::Updated, true);
                }
                Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    if self.shrink_bg_in_place(gpu, ctx, cap_rect) {
                        return (BackdropUpdate::Updated, true);
                    }
                    return (unchanged, true);
                }
                Err(err) => {
                    self.warn_unavailable_once(|| format!("Liquid glass AcquireNextFrame failed: {err}"));
                    self.retry_after = Some(Instant::now() + DDA_RETRY_BACKOFF);
                    return (BackdropUpdate::Unavailable, false);
                }
            }
        }
        (unchanged, true)
    }

    fn ensure_duplicator(&mut self, gpu: &GpuContext, center_x: i32, center_y: i32) -> bool {
        if let Some(dup) = &self.duplicator {
            if point_in_rect(center_x, center_y, dup.desktop_rect) {
                return true;
            }
            self.clear_duplicator_and_trim(gpu);
            self.reset_retry_backoff();
        }
        if let Some(retry_at) = self.retry_after {
            if Instant::now() < retry_at {
                return false;
            }
        }

        let Ok(dxgi_device) = gpu.d3d_device.cast::<IDXGIDevice>() else {
            return false;
        };
        let Ok(adapter) = (unsafe { dxgi_device.GetAdapter() }) else {
            return false;
        };

        let mut chosen: Option<(u32, IDXGIOutput1, RECT, [u16; 32])> = None;
        let mut idx = 0u32;
        while let Ok(output) = unsafe { adapter.EnumOutputs(idx) } {
            if let Ok(desc) = unsafe { output.GetDesc() } {
                if desc.AttachedToDesktop.as_bool() {
                    if let Ok(out1) = output.cast::<IDXGIOutput1>() {
                        let rect = desc.DesktopCoordinates;
                        if point_in_rect(center_x, center_y, rect) {
                            chosen = Some((idx, out1, rect, desc.DeviceName));
                            break;
                        }
                    }
                }
            }
            idx += 1;
        }

        let Some((output_index, output1, desktop_rect, device_name)) = chosen else {
            self.clear_duplicator_and_trim(gpu);
            self.warn_unavailable_once(|| {
                "Liquid glass DXGI output not found on D3D adapter; using translucent fallback".to_string()
            });
            let wait = adapter_miss_backoff(self.no_output_backoff_step);
            self.no_output_backoff_step = self.no_output_backoff_step.saturating_add(1).min(2);
            self.retry_after = Some(Instant::now() + wait);
            return false;
        };

        const SUPPORTED_FORMATS: [DXGI_FORMAT; 2] = [
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_B8G8R8A8_UNORM,
        ];
        let dup_res = output1
            .cast::<IDXGIOutput5>()
            .and_then(|out5| unsafe {
                out5.DuplicateOutput1(&gpu.d3d_device, 0, &SUPPORTED_FORMATS)
            })
            .or_else(|_| unsafe { output1.DuplicateOutput(&gpu.d3d_device) });

        match dup_res {
            Ok(duplication) => {
                logger::info(
                    "GFX",
                    &format!(
                        "Liquid glass DXGI output duplication attached (output={}, rect={}x{} @ {},{})",
                        output_index,
                        desktop_rect.right - desktop_rect.left,
                        desktop_rect.bottom - desktop_rect.top,
                        desktop_rect.left,
                        desktop_rect.top
                    ),
                );
                self.duplicator = Some(OutputDuplicator {
                    duplication,
                    desktop_rect,
                    has_desktop_frame: false,
                    device_name,
                    sdr_white: SdrWhiteState::new(),
                });
                self.retry_after = None;
                self.no_output_backoff_step = 0;
                self.logged_unavailable = false;
                true
            }
            Err(err) => {
                self.clear_duplicator_and_trim(gpu);
                self.warn_unavailable_once(|| {
                    format!("Liquid glass DuplicateOutput failed ({err}); using translucent fallback")
                });
                self.retry_after = Some(Instant::now() + DDA_RETRY_BACKOFF);
                false
            }
        }
    }

    fn ensure_bg_texture(
        &mut self,
        gpu: &GpuContext,
        min_w: u32,
        min_h: u32,
        format: DXGI_FORMAT,
    ) -> Option<&ID3D11Texture2D> {
        let target_w = bucket_align(min_w.max(1), 128);
        let target_h = bucket_align(min_h.max(1), 64);
        let (cur_w, cur_h) = self.bg_tex_size;
        let fits = self.bg_tex.is_some()
            && self.bg_format == format
            && bg_texture_fits(cur_w, cur_h, min_w, min_h, target_w, target_h);
        if fits {
            return self.bg_tex.as_ref();
        }

        let desc = D3D11_TEXTURE2D_DESC {
            Width: target_w,
            Height: target_h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        unsafe {
            let mut tex: Option<ID3D11Texture2D> = None;
            if gpu
                .d3d_device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .is_err()
            {
                return None;
            }
            let tex = tex?;
            let mut srv: Option<ID3D11ShaderResourceView> = None;
            if gpu
                .d3d_device
                .CreateShaderResourceView(&tex, None, Some(&mut srv))
                .is_err()
            {
                return None;
            }
            self.bg_tex = Some(tex);
            self.bg_srv = srv;
            self.bg_tex_size = (target_w, target_h);
            self.bg_format = format;
            self.bg_tex.as_ref()
        }
    }

    /// 桌面静止无新帧时，若采集框已大幅收缩且完全落在既有 bg_tex 内，原地裁切缩容以立即回收 VRAM。
    fn shrink_bg_in_place(
        &mut self,
        gpu: &GpuContext,
        ctx: &ID3D11DeviceContext,
        cap_rect: RECT,
    ) -> bool {
        if !self.has_valid_bg {
            return false;
        }
        let valid_w = (cap_rect.right - cap_rect.left).max(0) as u32;
        let valid_h = (cap_rect.bottom - cap_rect.top).max(0) as u32;
        if valid_w == 0 || valid_h == 0 {
            return false;
        }
        let target_w = bucket_align(valid_w, 128);
        let target_h = bucket_align(valid_h, 64);
        let (cur_w, cur_h) = self.bg_tex_size;
        if target_w > cur_w
            || target_h > cur_h
            || bg_texture_fits(cur_w, cur_h, valid_w, valid_h, target_w, target_h)
        {
            return false;
        }
        let dx = i64::from(cap_rect.left) - i64::from(self.bg_origin.0);
        let dy = i64::from(cap_rect.top) - i64::from(self.bg_origin.1);
        if dx < 0
            || dy < 0
            || dx + i64::from(valid_w) > i64::from(self.bg_valid_size.0)
            || dy + i64::from(valid_h) > i64::from(self.bg_valid_size.1)
        {
            return false;
        }
        let Some(old_tex) = self.bg_tex.as_ref() else {
            return false;
        };
        let desc = D3D11_TEXTURE2D_DESC {
            Width: target_w,
            Height: target_h,
            MipLevels: 1,
            ArraySize: 1,
            Format: self.bg_format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        unsafe {
            let mut new_tex: Option<ID3D11Texture2D> = None;
            if gpu
                .d3d_device
                .CreateTexture2D(&desc, None, Some(&mut new_tex))
                .is_err()
            {
                return false;
            }
            let Some(new_tex) = new_tex else {
                return false;
            };
            let mut new_srv: Option<ID3D11ShaderResourceView> = None;
            if gpu
                .d3d_device
                .CreateShaderResourceView(&new_tex, None, Some(&mut new_srv))
                .is_err()
            {
                return false;
            }
            let src_box = D3D11_BOX {
                left: dx as u32,
                top: dy as u32,
                front: 0,
                right: dx as u32 + valid_w,
                bottom: dy as u32 + valid_h,
                back: 1,
            };
            ctx.CopySubresourceRegion(&new_tex, 0, 0, 0, 0, old_tex, 0, Some(&src_box));
            self.bg_tex = Some(new_tex);
            self.bg_srv = new_srv;
            self.bg_tex_size = (target_w, target_h);
            self.bg_origin = (cap_rect.left, cap_rect.top);
            self.bg_valid_size = (valid_w, valid_h);
            self.last_capture_rect = Some(cap_rect);
            true
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_to_swap_chain(
        &mut self,
        gpu: &GpuContext,
        swap_chain: &IDXGISwapChain1,
        win_origin: (i32, i32),
        canvas_w_px: u32,
        canvas_h_px: u32,
        dpi: f32,
        pill_dip: Rect,
        corner_r_dip: f32,
        attached: Option<(Rect, f32, f32, f32)>,
        style: LiquidGlassStyle,
    ) -> bool {
        if canvas_w_px == 0 || canvas_h_px == 0 {
            return false;
        }
        let Some(rtv) = self.ensure_backbuffer_rtv(gpu, swap_chain) else {
            return false;
        };
        self.render_to_rtv(
            gpu,
            &rtv,
            win_origin,
            canvas_w_px,
            canvas_h_px,
            dpi,
            pill_dip,
            corner_r_dip,
            attached,
            style,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_to_rtv(
        &mut self,
        gpu: &GpuContext,
        rtv: &ID3D11RenderTargetView,
        win_origin: (i32, i32),
        canvas_w_px: u32,
        canvas_h_px: u32,
        dpi: f32,
        pill_dip: Rect,
        corner_r_dip: f32,
        attached: Option<(Rect, f32, f32, f32)>,
        style: LiquidGlassStyle,
    ) -> bool {
        if !self.ensure_pipeline(gpu) {
            return false;
        }
        let Some(ctx) = self.ensure_context(gpu) else {
            return false;
        };
        let Some(pipe) = self.pipeline.as_mut() else {
            return false;
        };

        let scale = (dpi / 96.0).max(1.0);
        let pill_x = pill_dip.x * scale;
        let pill_y = pill_dip.y * scale;
        let pill_w = (pill_dip.w * scale).max(2.0);
        let pill_h = (pill_dip.h * scale).max(2.0);
        let half_w = pill_w * 0.5;
        let half_h = pill_h * 0.5;
        let corner_r = (corner_r_dip * scale).min(half_w).min(half_h).max(0.0);
        let depth_px = (26.0 * scale).min(half_w.min(half_h)).max(1.0);

        let has_bg = self.has_valid_bg && self.bg_srv.is_some() && self.bg_tex_size.0 > 0;
        let (inv_bg_w, inv_bg_h) = if has_bg {
            (
                1.0 / (self.bg_tex_size.0 as f32),
                1.0 / (self.bg_tex_size.1 as f32),
            )
        } else {
            (1.0, 1.0)
        };
        let canvas_to_bg_x = (win_origin.0 - self.bg_origin.0) as f32;
        let canvas_to_bg_y = (win_origin.1 - self.bg_origin.1) as f32;

        let refract_s = style.refraction_strength.clamp(0.0, 1.0);
        let spec_s = style.specular_strength.clamp(0.0, 1.0);
        let bg_alpha = style.bg_overlay_alpha.clamp(0.0, 1.0);
        let magnify = style
            .magnify_scale
            .clamp(LIQUID_GLASS_MAGNIFY_MIN, LIQUID_GLASS_MAGNIFY_MAX);

        let hdr_inv_sdr_white = if has_bg && self.bg_format == DXGI_FORMAT_R16G16B16A16_FLOAT {
            1.0 / self.bg_sdr_white_scale.max(0.5)
        } else {
            0.0
        };

        let (aux_rect, aux_params, union_left, union_top, union_right, union_bottom) =
            if let Some((aux_dip, aux_r_dip, bridge_k_dip, aux_corner_n)) = attached {
                let ax = aux_dip.x * scale;
                let ay = aux_dip.y * scale;
                let aw = (aux_dip.w * scale).max(2.0);
                let ah = (aux_dip.h * scale).max(2.0);
                let ahw = aw * 0.5;
                let ahh = ah * 0.5;
                let ar = (aux_r_dip * scale).min(ahw).min(ahh).max(0.0);
                let bk = (bridge_k_dip * scale).max(0.0);
                let pad = (bk * 0.35).ceil();
                (
                    [ax + ahw, ay + ahh, ahw, ahh],
                    [ar, aux_corner_n.clamp(2.0, 4.0), bk, 1.0],
                    pill_x.min(ax) - pad,
                    pill_y.min(ay) - pad,
                    (pill_x + pill_w).max(ax + aw) + pad,
                    (pill_y + pill_h).max(ay + ah) + pad,
                )
            } else {
                (
                    [0.0; 4],
                    [0.0; 4],
                    pill_x,
                    pill_y,
                    pill_x + pill_w,
                    pill_y + pill_h,
                )
            };

        let constants = GlassConstants {
            viewport: [
                canvas_w_px as f32,
                canvas_h_px as f32,
                1.0 / (canvas_w_px as f32),
                1.0 / (canvas_h_px as f32),
            ],
            pill_rect: [pill_x + half_w, pill_y + half_h, half_w, half_h],
            shape_params: [corner_r, depth_px, scale, 2.0],
            optics: [
                refract_s * 1.45,
                refract_s * 0.28,
                if has_bg { 1.0 } else { 0.0 },
                if style.is_dark { 1.0 } else { 0.0 },
            ],
            lighting: [bg_alpha, spec_s, spec_s * 0.20, spec_s * 0.22],
            light_offset: [magnify, hdr_inv_sdr_white, canvas_to_bg_x, canvas_to_bg_y],
            bg_metrics: [
                inv_bg_w,
                inv_bg_h,
                self.bg_valid_size.0.max(1) as f32,
                self.bg_valid_size.1.max(1) as f32,
            ],
            aux_rect,
            aux_params,
        };

        let sc_left = (union_left.floor() as i32 - 2).clamp(0, canvas_w_px as i32);
        let sc_top = (union_top.floor() as i32 - 2).clamp(0, canvas_h_px as i32);
        let sc_right = (union_right.ceil() as i32 + 2).clamp(sc_left, canvas_w_px as i32);
        let sc_bottom = (union_bottom.ceil() as i32 + 2).clamp(sc_top, canvas_h_px as i32);

        unsafe {
            ctx.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 0.0]);
            if sc_right <= sc_left || sc_bottom <= sc_top {
                return true;
            }

            if pipe.last_cb != Some(constants) {
                ctx.UpdateSubresource(
                    &pipe.cbuffer,
                    0,
                    None,
                    (&constants as *const GlassConstants).cast::<c_void>(),
                    0,
                    0,
                );
                pipe.last_cb = Some(constants);
            }

            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: canvas_w_px as f32,
                Height: canvas_h_px as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let scissor = RECT {
                left: sc_left,
                top: sc_top,
                right: sc_right,
                bottom: sc_bottom,
            };

            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            ctx.OMSetBlendState(&pipe.blend, None, u32::MAX);
            ctx.RSSetState(&pipe.rasterizer);
            ctx.RSSetViewports(Some(&[vp]));
            ctx.RSSetScissorRects(Some(&[scissor]));
            ctx.IASetInputLayout(None);
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&pipe.vs, None);
            ctx.PSSetShader(&pipe.ps, None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(pipe.cbuffer.clone())]));
            if has_bg {
                ctx.PSSetShaderResources(0, Some(&[self.bg_srv.clone()]));
            } else {
                ctx.PSSetShaderResources(0, Some(&[None]));
            }
            ctx.PSSetSamplers(0, Some(&[Some(pipe.sampler.clone())]));
            ctx.Draw(3, 0);

            ctx.PSSetShaderResources(0, Some(&[None]));
            ctx.OMSetRenderTargets(None, None);
        }
        true
    }

    #[cfg(test)]
    fn set_test_backdrop_raw(
        &mut self,
        gpu: &GpuContext,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
        pitch: u32,
        data: *const c_void,
        sdr_white_scale: f32,
    ) {
        use windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA { pSysMem: data, SysMemPitch: pitch, SysMemSlicePitch: 0 };
        unsafe {
            let mut tex: Option<ID3D11Texture2D> = None;
            gpu.d3d_device.CreateTexture2D(&desc, Some(&init), Some(&mut tex)).unwrap();
            let tex = tex.unwrap();
            let mut srv: Option<ID3D11ShaderResourceView> = None;
            gpu.d3d_device.CreateShaderResourceView(&tex, None, Some(&mut srv)).unwrap();
            self.bg_tex = Some(tex);
            self.bg_srv = srv;
            self.bg_tex_size = (width, height);
            self.bg_format = format;
            self.bg_sdr_white_scale = sdr_white_scale;
            self.bg_origin = (0, 0);
            self.bg_valid_size = (width, height);
            self.has_valid_bg = true;
        }
    }

    #[cfg(test)]
    fn set_test_backdrop_bgra(&mut self, gpu: &GpuContext, width: u32, height: u32, bgra: &[u8]) {
        assert_eq!(bgra.len(), (width * height * 4) as usize);
        self.set_test_backdrop_raw(gpu, width, height, DXGI_FORMAT_B8G8R8A8_UNORM, width * 4, bgra.as_ptr().cast(), 1.0);
    }

    #[cfg(test)]
    fn set_test_backdrop_hdr_f16(
        &mut self,
        gpu: &GpuContext,
        width: u32,
        height: u32,
        rgba_f16: &[u16],
        sdr_white_scale: f32,
    ) {
        assert_eq!(rgba_f16.len(), (width * height * 4) as usize);
        self.set_test_backdrop_raw(gpu, width, height, DXGI_FORMAT_R16G16B16A16_FLOAT, width * 8, rgba_f16.as_ptr().cast(), sdr_white_scale);
    }
}

const QDC_ONLY_ACTIVE_PATHS: u32 = 2;
const DISPLAYCONFIG_GET_SOURCE_NAME: i32 = 1;
const DISPLAYCONFIG_GET_SDR_WHITE_LEVEL: i32 = 11;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

#[repr(C)]
#[derive(Clone, Copy)]
struct DisplayConfigPathSourceInfo { adapter_id: LUID, id: u32, _pad: [u32; 2] }

#[repr(C)]
#[derive(Clone, Copy)]
struct DisplayConfigPathTargetInfo { adapter_id: LUID, id: u32, _pad: [u32; 9] }

#[repr(C)]
#[derive(Clone, Copy)]
struct DisplayConfigPathInfo { source: DisplayConfigPathSourceInfo, target: DisplayConfigPathTargetInfo, _flags: u32 }

#[repr(C, align(8))]
#[derive(Clone, Copy)]
struct DisplayConfigModeInfo([u64; 8]);

#[repr(C)]
#[derive(Clone, Copy)]
struct DisplayConfigDeviceInfoHeader { info_type: i32, size: u32, adapter_id: LUID, id: u32 }

#[repr(C)]
#[derive(Clone, Copy)]
struct DisplayConfigSourceDeviceName { header: DisplayConfigDeviceInfoHeader, view_gdi_device_name: [u16; 32] }

#[repr(C)]
#[derive(Clone, Copy)]
struct DisplayConfigSdrWhiteLevel { header: DisplayConfigDeviceInfoHeader, sdr_white_level: u32 }

#[link(name = "user32")]
extern "system" {
    fn GetDisplayConfigBufferSizes(flags: u32, num_paths: *mut u32, num_modes: *mut u32) -> u32;
    fn QueryDisplayConfig(
        flags: u32,
        num_paths: *mut u32,
        paths: *mut DisplayConfigPathInfo,
        num_modes: *mut u32,
        modes: *mut DisplayConfigModeInfo,
        topology_id: *mut c_void,
    ) -> u32;
    fn DisplayConfigGetDeviceInfo(packet: *mut DisplayConfigDeviceInfoHeader) -> i32;
}

fn utf16_z_slice(buf: &[u16]) -> &[u16] {
    &buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]
}

fn find_display_target_for_gdi_name(device_name: &[u16; 32]) -> Option<(LUID, u32)> {
    let target_name = utf16_z_slice(device_name);
    if target_name.is_empty() {
        return None;
    }
    let (mut paths, mut modes) = (Vec::new(), Vec::new());
    for _ in 0..3 {
        let (mut np, mut nm) = (0u32, 0u32);
        if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) } != 0 || np == 0 {
            return None;
        }
        paths.resize(np as usize, unsafe { std::mem::zeroed() });
        modes.resize(nm as usize, DisplayConfigModeInfo([0; 8]));
        let status = unsafe {
            QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), std::ptr::null_mut())
        };
        if status == 0 {
            paths.truncate(np as usize);
            break;
        }
        if status != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }
        paths.clear();
    }
    for path in &paths {
        let mut src = DisplayConfigSourceDeviceName {
            header: DisplayConfigDeviceInfoHeader {
                info_type: DISPLAYCONFIG_GET_SOURCE_NAME,
                size: size_of::<DisplayConfigSourceDeviceName>() as u32,
                adapter_id: path.source.adapter_id,
                id: path.source.id,
            },
            view_gdi_device_name: [0u16; 32],
        };
        if unsafe { DisplayConfigGetDeviceInfo(&mut src.header) } == 0
            && utf16_z_slice(&src.view_gdi_device_name) == target_name
        {
            return Some((path.target.adapter_id, path.target.id));
        }
    }
    None
}

fn query_sdr_white_scale(adapter_id: LUID, target_id: u32) -> Option<f32> {
    let mut white = DisplayConfigSdrWhiteLevel {
        header: DisplayConfigDeviceInfoHeader {
            info_type: DISPLAYCONFIG_GET_SDR_WHITE_LEVEL,
            size: size_of::<DisplayConfigSdrWhiteLevel>() as u32,
            adapter_id,
            id: target_id,
        },
        sdr_white_level: 0,
    };
    if unsafe { DisplayConfigGetDeviceInfo(&mut white.header) } == 0 && white.sdr_white_level >= 500 {
        Some((white.sdr_white_level as f32 / 1000.0).clamp(0.5, 20.0))
    } else {
        None
    }
}

fn bucket_align(v: u32, align: u32) -> u32 {
    let rem = v % align;
    if rem == 0 { v } else { v + (align - rem) }
}

fn capture_reach_dip(refraction_strength: f32) -> f32 {
    4.0 + (CAPTURE_REACH_DIP - 4.0) * refraction_strength.clamp(0.0, 1.0)
}

fn bg_texture_fits(
    cur_w: u32,
    cur_h: u32,
    min_w: u32,
    min_h: u32,
    target_w: u32,
    target_h: u32,
) -> bool {
    let cur_area = (cur_w as u64).saturating_mul(cur_h as u64);
    let target_area = (target_w as u64).saturating_mul(target_h as u64);
    cur_w >= min_w
        && cur_h >= min_h
        && cur_w <= target_w.saturating_mul(2)
        && cur_h <= target_h.saturating_mul(2)
        && cur_area <= target_area.saturating_mul(2)
}

fn src_box_within_surface(local_cap: RECT, surface_w: u32, surface_h: u32) -> Option<D3D11_BOX> {
    if local_cap.left < 0
        || local_cap.top < 0
        || local_cap.right <= local_cap.left
        || local_cap.bottom <= local_cap.top
    {
        return None;
    }
    let left = local_cap.left as u32;
    let top = local_cap.top as u32;
    let right = local_cap.right as u32;
    let bottom = local_cap.bottom as u32;
    if right > surface_w || bottom > surface_h {
        return None;
    }
    Some(D3D11_BOX {
        left,
        top,
        front: 0,
        right,
        bottom,
        back: 1,
    })
}

fn point_in_rect(x: i32, y: i32, r: RECT) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn rects_intersect(a: RECT, b: RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

fn clamp_capture_rect(win_rect: RECT, reach_px: i32, out_rect: RECT) -> RECT {
    RECT {
        left: (win_rect.left - reach_px).clamp(out_rect.left, out_rect.right),
        top: (win_rect.top - reach_px).clamp(out_rect.top, out_rect.bottom),
        right: (win_rect.right + reach_px).clamp(out_rect.left, out_rect.right),
        bottom: (win_rect.bottom + reach_px).clamp(out_rect.top, out_rect.bottom),
    }
}

fn frame_has_valid_desktop_image(duplicator_has_frame: bool, last_present_time: i64) -> bool {
    duplicator_has_frame || last_present_time != 0
}

fn frame_touches_rect(
    duplication: &IDXGIOutputDuplication,
    frame_info: &DXGI_OUTDUPL_FRAME_INFO,
    local_cap: RECT,
    dirty_buf: &mut Vec<RECT>,
    move_buf: &mut Vec<DXGI_OUTDUPL_MOVE_RECT>,
) -> bool {
    if frame_info.LastPresentTime == 0 {
        return false;
    }
    if frame_info.TotalMetadataBufferSize == 0 {
        return true;
    }

    unsafe {
        let move_cap = (frame_info.TotalMetadataBufferSize as usize)
            / size_of::<DXGI_OUTDUPL_MOVE_RECT>().max(1);
        if move_cap > 0 {
            if move_buf.len() < move_cap {
                move_buf.resize(move_cap, DXGI_OUTDUPL_MOVE_RECT::default());
            }
            let mut required = 0u32;
            let buf_bytes = (move_buf.len() * size_of::<DXGI_OUTDUPL_MOVE_RECT>()) as u32;
            if duplication
                .GetFrameMoveRects(buf_bytes, move_buf.as_mut_ptr(), &mut required)
                .is_ok()
            {
                let count = (required as usize) / size_of::<DXGI_OUTDUPL_MOVE_RECT>();
                for mv in &move_buf[..count.min(move_buf.len())] {
                    let dst = mv.DestinationRect;
                    if rects_intersect(dst, local_cap) {
                        return true;
                    }
                    let src = RECT {
                        left: mv.SourcePoint.x,
                        top: mv.SourcePoint.y,
                        right: mv.SourcePoint.x + (dst.right - dst.left),
                        bottom: mv.SourcePoint.y + (dst.bottom - dst.top),
                    };
                    if rects_intersect(src, local_cap) {
                        return true;
                    }
                }
            }
        }

        let dirty_cap = (frame_info.TotalMetadataBufferSize as usize) / size_of::<RECT>().max(1);
        if dirty_cap > 0 {
            if dirty_buf.len() < dirty_cap {
                dirty_buf.resize(dirty_cap, RECT::default());
            }
            let mut required = 0u32;
            let buf_bytes = (dirty_buf.len() * size_of::<RECT>()) as u32;
            if duplication
                .GetFrameDirtyRects(buf_bytes, dirty_buf.as_mut_ptr(), &mut required)
                .is_ok()
            {
                let count = (required as usize) / size_of::<RECT>();
                if count == 0 {
                    return false;
                }
                for &dirty in &dirty_buf[..count.min(dirty_buf.len())] {
                    if rects_intersect(dirty, local_cap) {
                        return true;
                    }
                }
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::get_process_memory_mb;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE,
        D3D11_MAP_READ, D3D11_USAGE_STAGING,
    };

    #[test]
    fn capture_rect_clamps_to_output_including_negative_monitor_origins() {
        let out = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let win = RECT {
            left: -1200,
            top: 0,
            right: -520,
            bottom: 224,
        };
        let cap = clamp_capture_rect(win, 36, out);
        assert_eq!(cap.left, -1236);
        assert_eq!(cap.top, 0);
        assert_eq!(cap.right, -484);
        assert_eq!(cap.bottom, 260);

        assert!(rects_intersect(
            RECT { left: 10, top: 10, right: 50, bottom: 50 },
            RECT { left: 40, top: 40, right: 90, bottom: 90 }
        ));
        assert!(!rects_intersect(
            RECT { left: 10, top: 10, right: 40, bottom: 40 },
            RECT { left: 40, top: 40, right: 90, bottom: 90 }
        ));
    }

    #[test]
    fn liquid_glass_shader_refracts_bevel_and_lights_specular_rim() {
        let gpu = GpuContext::new().expect("gpu");
        let w = 320u32;
        let h = 120u32;
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let stripe = ((x / 16) + (y / 16)) % 2 == 0;
                if stripe {
                    bgra[idx] = 230; // B
                    bgra[idx + 1] = 170; // G
                    bgra[idx + 2] = 60; // R
                    bgra[idx + 3] = 255;
                } else {
                    bgra[idx] = 45;
                    bgra[idx + 1] = 95;
                    bgra[idx + 2] = 220;
                    bgra[idx + 3] = 255;
                }
            }
        }

        let mut engine = LiquidGlassEngine::new();
        engine.set_test_backdrop_bgra(&gpu, w, h, &bgra);

        let (rt_tex, rtv, stage_tex) = create_test_rt(&gpu, w, h);
        let pill = Rect { x: 60.0, y: 20.0, w: 200.0, h: 80.0 };
        let ctx = unsafe { gpu.d3d_device.GetImmediateContext().unwrap() };
        let readback = |engine: &mut LiquidGlassEngine, style: LiquidGlassStyle| -> Vec<u8> {
            assert!(engine.render_to_rtv(&gpu, &rtv, (0, 0), w, h, 96.0, pill, 24.0, None, style));
            readback_bgra(&ctx, &rt_tex, &stage_tex, w, h)
        };
        let px_of = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
            let i = ((y * w + x) * 4) as usize;
            [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
        };
        let lum_of = |c: [u8; 4]| -> u32 { (c[0] as u32) + (c[1] as u32) + (c[2] as u32) };

        let dark_default = readback(&mut engine, LiquidGlassStyle::default_for_theme(true));
        let dark_no_bg = readback(
            &mut engine,
            LiquidGlassStyle { bg_overlay_alpha: 0.0, ..LiquidGlassStyle::default_for_theme(true) },
        );
        let dark_no_spec = readback(
            &mut engine,
            LiquidGlassStyle { specular_strength: 0.0, ..LiquidGlassStyle::default_for_theme(true) },
        );

        assert_eq!(px_of(&dark_default, 10, 10), [0, 0, 0, 0]);
        assert_eq!(px_of(&dark_default, 55, 60), [0, 0, 0, 0]);
        assert_eq!(px_of(&dark_default, 160, 60)[3], 255);

        assert!(
            lum_of(px_of(&dark_default, 160, 60)) < lum_of(px_of(&dark_no_bg, 160, 60)),
            "dark overlay must darken interior: default={:?} vs no_bg={:?}",
            px_of(&dark_default, 160, 60),
            px_of(&dark_no_bg, 160, 60),
        );

        let top_delta = lum_of(px_of(&dark_default, 160, 20))
            .saturating_sub(lum_of(px_of(&dark_no_spec, 160, 20)));
        let bot_delta = lum_of(px_of(&dark_default, 160, 99))
            .saturating_sub(lum_of(px_of(&dark_no_spec, 160, 99)));
        assert!(
            top_delta > bot_delta && bot_delta > 0,
            "expected top_delta ({top_delta}) > bot_delta ({bot_delta}) > 0",
        );

        assert_eq!(
            px_of(&dark_default, 61, 60),
            px_of(&dark_no_spec, 61, 60),
            "left edge must not receive specular border highlight",
        );
        assert_eq!(
            px_of(&dark_default, 258, 60),
            px_of(&dark_no_spec, 258, 60),
            "right edge must not receive specular border highlight",
        );

        let no_refract = readback(
            &mut engine,
            LiquidGlassStyle { refraction_strength: 0.0, ..LiquidGlassStyle::default_for_theme(true) },
        );
        let displaced_pixels = (61..76u32)
            .filter(|&x| px_of(&dark_default, x, 60) != px_of(&no_refract, x, 60))
            .count();
        assert!(
            displaced_pixels > 0,
            "inner bevel refraction must displace background sampling across the bevel",
        );

        let no_magnify = readback(
            &mut engine,
            LiquidGlassStyle { magnify_scale: 1.0, ..LiquidGlassStyle::default_for_theme(true) },
        );
        assert_ne!(
            px_of(&dark_default, 126, 60),
            px_of(&no_magnify, 126, 60),
            "1.12x magnifier must zoom interior background pixels toward pill center",
        );

        engine.release_resources();
        assert!(!engine.is_active());
    }

    fn create_test_rt(gpu: &GpuContext, w: u32, h: u32) -> (ID3D11Texture2D, ID3D11RenderTargetView, ID3D11Texture2D) {
        let rt_desc = D3D11_TEXTURE2D_DESC {
            Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32, ..Default::default()
        };
        let stage_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..rt_desc
        };
        unsafe {
            let (mut rt, mut rtv, mut st) = (None, None, None);
            gpu.d3d_device.CreateTexture2D(&rt_desc, None, Some(&mut rt)).unwrap();
            let rt = rt.unwrap();
            gpu.d3d_device.CreateRenderTargetView(&rt, None, Some(&mut rtv)).unwrap();
            gpu.d3d_device.CreateTexture2D(&stage_desc, None, Some(&mut st)).unwrap();
            (rt, rtv.unwrap(), st.unwrap())
        }
    }

    fn readback_bgra(ctx: &ID3D11DeviceContext, rt: &ID3D11Texture2D, stage: &ID3D11Texture2D, w: u32, h: u32) -> Vec<u8> {
        unsafe {
            ctx.CopyResource(stage, rt);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(stage, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).unwrap();
            let mut out = vec![0u8; (w * h * 4) as usize];
            let src = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), (mapped.RowPitch * h) as usize);
            for y in 0..h as usize {
                let row = &src[y * mapped.RowPitch as usize..y * mapped.RowPitch as usize + (w as usize) * 4];
                out[y * (w as usize) * 4..(y + 1) * (w as usize) * 4].copy_from_slice(row);
            }
            ctx.Unmap(stage, 0);
            out
        }
    }

    fn f32_to_f16(v: f32) -> u16 {
        let bits = v.to_bits();
        let (sign, exp, frac) = (((bits >> 16) & 0x8000) as u16, ((bits >> 23) & 0xff) as i32, bits & 0x007f_ffff);
        if exp == 0xff { return sign | 0x7c00 | if frac != 0 { 0x0200 } else { 0 }; }
        let exp16 = exp - 127 + 15;
        if exp16 >= 31 { return sign | 0x7c00; }
        if exp16 <= 0 {
            return if exp16 < -10 { sign } else { sign | (((frac | 0x0080_0000) >> (14 - exp16)) as u16) };
        }
        sign | ((exp16 as u16) << 10) | ((frac >> 13) as u16)
    }

    #[test]
    fn display_config_structs_match_win32_abi() {
        assert_eq!(size_of::<DisplayConfigPathSourceInfo>(), 20);
        assert_eq!(size_of::<DisplayConfigPathTargetInfo>(), 48);
        assert_eq!(size_of::<DisplayConfigPathInfo>(), 72);
        assert_eq!(size_of::<DisplayConfigModeInfo>(), 64);
        assert_eq!(size_of::<DisplayConfigDeviceInfoHeader>(), 20);
        assert_eq!(size_of::<DisplayConfigSourceDeviceName>(), 84);
        assert_eq!(size_of::<DisplayConfigSdrWhiteLevel>(), 24);
    }

    #[test]
    fn liquid_glass_hdr_scrgb_backdrop_normalizes_by_sdr_white_without_overexposure() {
        let gpu = GpuContext::new().expect("gpu");
        let (w, h, sdr_white_scale) = (320u32, 120u32, 3.0f32);
        let mut rgba_f16 = vec![0u16; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let (r, g, b) = if x < 120 {
                    let v = 0.214_041_14 * sdr_white_scale; // SDR sRGB 0.5
                    (v, v, v)
                } else if x < 200 {
                    (sdr_white_scale, sdr_white_scale, sdr_white_scale) // SDR 白
                } else {
                    (3.0 * sdr_white_scale, 1.5 * sdr_white_scale, 0.3 * sdr_white_scale) // HDR 高光
                };
                rgba_f16[idx..idx + 4].copy_from_slice(&[f32_to_f16(r), f32_to_f16(g), f32_to_f16(b), f32_to_f16(1.0)]);
            }
        }
        let mut engine = LiquidGlassEngine::new();
        engine.set_test_backdrop_hdr_f16(&gpu, w, h, &rgba_f16, sdr_white_scale);
        let (rt_tex, rtv, stage_tex) = create_test_rt(&gpu, w, h);
        let pill = Rect { x: 60.0, y: 20.0, w: 200.0, h: 80.0 };
        let style = LiquidGlassStyle { is_dark: true, bg_overlay_alpha: 0.0, specular_strength: 0.0, refraction_strength: 0.0, magnify_scale: 1.0 };
        assert!(engine.render_to_rtv(&gpu, &rtv, (0, 0), w, h, 96.0, pill, 24.0, None, style));
        let ctx = unsafe { gpu.d3d_device.GetImmediateContext().unwrap() };
        let out = readback_bgra(&ctx, &rt_tex, &stage_tex, w, h);
        let px = |x: u32, y: u32| -> [u8; 4] {
            let i = ((y * w + x) * 4) as usize;
            [out[i], out[i + 1], out[i + 2], out[i + 3]]
        };
        let mid_gray = px(90, 60);
        assert_eq!(mid_gray[3], 255);
        assert!(mid_gray[..3].iter().all(|&c| (125..=131).contains(&c)), "mid_gray={mid_gray:?}");
        assert_eq!(px(160, 60), [255, 255, 255, 255]);
        let [b, g, r, a] = px(225, 60);
        assert!(a == 255 && r >= 250 && (180..=196).contains(&g) && (80..=105).contains(&b) && r > g && g > b, "hdr_orange={:?}", [b, g, r, a]);
        engine.release_resources();
    }

    #[test]
    fn liquid_glass_bridge_connects_main_and_attached_pills() {
        let gpu = GpuContext::new().expect("gpu");
        let (w, h) = (360u32, 160u32);
        let bgra = vec![160u8; (w * h * 4) as usize];
        let mut engine = LiquidGlassEngine::new();
        engine.set_test_backdrop_bgra(&gpu, w, h, &bgra);
        let (rt_tex, rtv, stage_tex) = create_test_rt(&gpu, w, h);
        let main = Rect { x: 80.0, y: 12.0, w: 200.0, h: 34.0 };
        let aux = Rect { x: 40.0, y: 52.0, w: 280.0, h: 54.0 };
        let bridge_k = crate::island::bridge::BRIDGE_K_DIP;
        let style = LiquidGlassStyle::default_for_theme(true);
        assert!(engine.render_to_rtv(&gpu, &rtv, (0, 0), w, h, 96.0, main, 17.0, Some((aux, 27.0, bridge_k, 2.0)), style));
        let ctx = unsafe { gpu.d3d_device.GetImmediateContext().unwrap() };
        let out = readback_bgra(&ctx, &rt_tex, &stage_tex, w, h);
        let alpha = |x: u32, y: u32| out[((y * w + x) * 4 + 3) as usize];
        assert_eq!(alpha(180, 29), 255); // 主胶囊内
        assert_eq!(alpha(180, 49), 255); // 液桥中点连通
        assert_eq!(alpha(180, 79), 255); // 附着胶囊内
        assert_eq!(alpha(10, 49), 0); // 外部透明
        // 全图校验：GPU 液态玻璃中所有可见像素（含液桥外扩肩部）必须完全被 CPU BridgeShape 覆盖，绝不削肩。
        let shape = crate::island::bridge::BridgeShape {
            main,
            main_r: 17.0,
            aux,
            aux_r: 27.0,
            bridge_k,
            aux_corner_n: 2.0,
        };
        for y in 0..h {
            let span = shape.span_at_y(y as f32, y as f32 + 1.0, 0.5);
            for x in 0..w {
                if alpha(x, y) >= 128 {
                    let (sx0, sx1) = span.unwrap_or_else(|| panic!("row {y} missing span at visible pixel ({x},{y})"));
                    assert!(
                        (x as f32 + 0.5) >= sx0.floor() && (x as f32 + 0.5) <= sx1.ceil(),
                        "GPU pixel ({x},{y}) clipped outside CPU span [{sx0}, {sx1}]"
                    );
                }
            }
        }
        // 校验展开态超椭圆圆角 (n=3.6) 正常渲染：解析外包络 HRGN 不削角，且同源 CPU BridgeShape::contains 零穿透。
        let exp_aux = Rect { x: 40.0, y: 52.0, w: 280.0, h: 92.0 };
        assert!(engine.render_to_rtv(&gpu, &rtv, (0, 0), w, h, 96.0, main, 17.0, Some((exp_aux, 28.0, bridge_k, 3.6)), style));
        let out_sq = readback_bgra(&ctx, &rt_tex, &stage_tex, w, h);
        let r_scale = ((1.0 - 2.0_f32.powf(-1.0 / 3.6)) / (1.0 - 2.0_f32.powf(-0.5))).clamp(0.5, 1.0);
        let sq_shape = crate::island::bridge::BridgeShape {
            main,
            main_r: 17.0,
            aux: exp_aux,
            aux_r: 28.0 * r_scale,
            bridge_k,
            aux_corner_n: 2.0,
        };
        let exact_sq_shape = crate::island::bridge::BridgeShape {
            main,
            main_r: 17.0,
            aux: exp_aux,
            aux_r: 28.0,
            bridge_k,
            aux_corner_n: 3.6,
        };
        for y in 0..h {
            let span = sq_shape.span_at_y(y as f32, y as f32 + 1.0, 0.5);
            for x in 0..w {
                if out_sq[((y * w + x) * 4 + 3) as usize] >= 128 {
                    let (sx0, sx1) = span.unwrap_or_else(|| panic!("squircle row {y} missing span at ({x},{y})"));
                    assert!(
                        (x as f32 + 0.5) >= sx0.floor() && (x as f32 + 0.5) <= sx1.ceil(),
                        "squircle GPU pixel ({x},{y}) clipped outside envelope [{sx0}, {sx1}]"
                    );
                    assert!(
                        exact_sq_shape.contains(x as f32 + 0.5, y as f32 + 0.5, 0.0),
                        "squircle GPU pixel ({x},{y}) missed by CPU BridgeShape::contains"
                    );
                }
            }
        }
        engine.release_resources();
    }

    #[test]
    fn shrink_bg_in_place_reclaims_oversized_texture_without_new_desktop_frame() {
        let gpu = GpuContext::new().expect("gpu");
        let ctx = unsafe { gpu.d3d_device.GetImmediateContext().unwrap() };
        let mut engine = LiquidGlassEngine::new();
        let (big_w, big_h) = (1536u32, 640u32);
        let mut bgra = vec![0u8; (big_w * big_h * 4) as usize];
        // 在子区域 (200, 100) 放入标记色，校验原地裁切像素偏移准确。
        let mark_off = ((100 * big_w + 200) * 4) as usize;
        bgra[mark_off..mark_off + 4].copy_from_slice(&[33, 144, 211, 255]);
        engine.set_test_backdrop_bgra(&gpu, big_w, big_h, &bgra);
        engine.bg_origin = (100, 50);
        engine.bg_valid_size = (big_w, big_h);
        let small_rect = RECT {
            left: 300,
            top: 150,
            right: 300 + 640,
            bottom: 150 + 160,
        };
        assert!(engine.shrink_bg_in_place(&gpu, &ctx, small_rect));
        assert_eq!(engine.bg_tex_size, (640, 192));
        assert_eq!(engine.bg_origin, (300, 150));
        assert_eq!(engine.bg_valid_size, (640, 160));
        // 再次以同一小框调用不应重复重建。
        assert!(!engine.shrink_bg_in_place(&gpu, &ctx, small_rect));
        let (_, _, stage) = create_test_rt(&gpu, 640, 192);
        let px = readback_bgra(&ctx, engine.bg_tex.as_ref().unwrap(), &stage, 640, 192);
        assert_eq!(&px[0..4], &[33, 144, 211, 255]);
        engine.release_resources();
    }

    fn run_glass_frames_bench(
        engine: &mut LiquidGlassEngine,
        gpu: &GpuContext,
        ctx: &ID3D11DeviceContext,
        rtv: &ID3D11RenderTargetView,
        w: u32,
        h: u32,
        sample_mem: bool,
    ) -> (f64, f64, f64, (f32, f32), (f32, f32)) {
        let mut us = Vec::with_capacity(1800);
        let (mut snap_300, mut snap_900) = ((0.0f32, 0.0f32), (0.0f32, 0.0f32));
        for frame in 0..1800u32 {
            let t = (frame as f32 * 0.02).sin() * 0.5 + 0.5;
            let (pw, ph) = (196.0 + t * 130.0, 28.0 + t * 114.0);
            let pill = Rect { x: (680.0 - pw) * 0.5, y: 10.0, w: pw, h: ph };
            let t0 = Instant::now();
            assert!(engine.render_to_rtv(
                gpu,
                rtv,
                (0, 0),
                w,
                h,
                96.0,
                pill,
                14.0 + t * 18.0,
                None,
                LiquidGlassStyle::default_for_theme(frame % 2 == 0),
            ));
            unsafe { ctx.Flush() };
            us.push(t0.elapsed().as_secs_f64() * 1e6);
            if sample_mem {
                if frame == 299 {
                    snap_300 = get_process_memory_mb();
                } else if frame == 899 {
                    snap_900 = get_process_memory_mb();
                }
            }
        }
        us.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let avg = us.iter().sum::<f64>() / us.len() as f64;
        (avg, us[us.len() / 2], us[(us.len() * 95) / 100], snap_300, snap_900)
    }

    #[test]
    #[ignore = "GPU hardware memory and frame-time benchmark"]
    fn benchmark_liquid_glass_gpu_memory_and_frame_time() {
        use crate::gfx::rgba;
        use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
        use windows::Win32::Graphics::Direct2D::{
            D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ROUNDED_RECT,
            D2D1_TEXT_ANTIALIAS_MODE_DEFAULT,
        };

        let gpu = GpuContext::new().expect("gpu");
        let dc = gpu.create_device_context(96.0).expect("dc");
        let w = 680u32;
        let h = 224u32;
        let d2d_target = gpu.create_offscreen_bitmap(&dc, w, h, 96.0).expect("d2d target");
        let brush = unsafe {
            dc.SetTarget(&d2d_target);
            dc.CreateSolidColorBrush(&rgba(0.055, 0.055, 0.065, 1.0), None)
                .unwrap()
        };
        let ctx = unsafe { gpu.d3d_device.GetImmediateContext().unwrap() };

        for i in 0..600u32 {
            unsafe {
                dc.BeginDraw();
                dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_DEFAULT);
                dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: 240.0,
                            top: 10.0,
                            right: 440.0,
                            bottom: 38.0,
                        },
                        radiusX: 14.0,
                        radiusY: 14.0,
                    },
                    &brush,
                );
                let _ = dc.EndDraw(None, None);
                if i % 4 == 3 {
                    ctx.Flush();
                }
            }
        }
        unsafe { ctx.Flush() };

        let (rt_tex, rtv, _stage_tex) = create_test_rt(&gpu, w, h);
        let desktop_tex = unsafe {
            let mut dt_desc = D3D11_TEXTURE2D_DESC::default();
            rt_tex.GetDesc(&mut dt_desc);
            let mut dt: Option<ID3D11Texture2D> = None;
            gpu.d3d_device.CreateTexture2D(&dt_desc, None, Some(&mut dt)).unwrap();
            dt.unwrap()
        };
        unsafe { ctx.Flush() };

        let (ws0, priv0) = get_process_memory_mb();
        let mut engine = LiquidGlassEngine::new();
        let m_bg = {
            assert!(engine.ensure_bg_texture(&gpu, 384, 128, DXGI_FORMAT_B8G8R8A8_UNORM).is_some());
            let src_box = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: 384,
                bottom: 128,
                back: 1,
            };
            unsafe {
                ctx.CopySubresourceRegion(
                    engine.bg_tex.as_ref().unwrap(),
                    0,
                    0,
                    0,
                    0,
                    &desktop_tex,
                    0,
                    Some(&src_box),
                );
            }
            engine.bg_origin = (0, 0);
            engine.bg_valid_size = (384, 128);
            engine.has_valid_bg = true;
            get_process_memory_mb()
        };
        let _keep_rt = &rt_tex;
        let m_pipe = {
            assert!(engine.ensure_pipeline(&gpu));
            get_process_memory_mb()
        };
        let m_first = {
            let pill = Rect { x: 240.0, y: 10.0, w: 200.0, h: 28.0 };
            assert!(engine.render_to_rtv(
                &gpu,
                &rtv,
                (0, 0),
                w,
                h,
                96.0,
                pill,
                14.0,
                None,
                LiquidGlassStyle::default_for_theme(false),
            ));
            unsafe { ctx.Flush() };
            get_process_memory_mb()
        };
        eprintln!(
            "LIQUID_GLASS_STEPS base=({:.2},{:.2}) after_bg=({:+.2},{:+.2}) after_pipe=({:+.2},{:+.2}) after_1st_draw=({:+.2},{:+.2})",
            ws0, priv0,
            m_bg.0 - ws0, m_bg.1 - priv0,
            m_pipe.0 - ws0, m_pipe.1 - priv0,
            m_first.0 - ws0, m_first.1 - priv0,
        );

        let (avg, p50, p95, snap_300, snap_900) =
            run_glass_frames_bench(&mut engine, &gpu, &ctx, &rtv, w, h, true);
        let (ws_end, priv_end) = get_process_memory_mb();
        engine.release_resources();
        gpu.trim_gpu_memory();
        let (ws_rel, priv_rel) = get_process_memory_mb();

        eprintln!(
            "LIQUID_GLASS_BENCH gpu={} ws_delta={:+.3}MB priv_delta={:+.3}MB after_rel=({:+.3}MB,{:+.3}MB) drift_priv={:+.3}MB avg={:.1}us p50={:.1}us p95={:.1}us",
            gpu.gpu_name,
            ws_end - ws0,
            priv_end - priv0,
            ws_rel - ws0,
            priv_rel - priv0,
            priv_end - snap_300.1,
            avg,
            p50,
            p95,
        );
        eprintln!(
            "LIQUID_GLASS_SNAPS base=({:.2},{:.2}) f300=({:.2},{:.2}) f900=({:.2},{:.2}) f1800=({:.2},{:.2})",
            ws0, priv0, snap_300.0, snap_300.1, snap_900.0, snap_900.1, ws_end, priv_end
        );
        assert!(priv_end - priv0 < 3.0, "memory delta exceeded 3 MB red line");
        assert!((priv_end - snap_900.1).abs() < 0.25, "memory leak detected");
    }

    #[test]
    #[ignore = "HDR vs SDR liquid glass frame-time benchmark"]
    fn benchmark_liquid_glass_hdr_vs_sdr_frame_time() {
        let gpu = GpuContext::new().expect("gpu");
        let (w, h) = (680u32, 224u32);
        let (_rt_tex, rtv, _stage_tex) = create_test_rt(&gpu, w, h);
        let ctx = unsafe { gpu.d3d_device.GetImmediateContext().unwrap() };

        let mut engine = LiquidGlassEngine::new();
        let sdr_buf = vec![128u8; (384 * 128 * 4) as usize];
        engine.set_test_backdrop_bgra(&gpu, 384, 128, &sdr_buf);
        let _ = run_glass_frames_bench(&mut engine, &gpu, &ctx, &rtv, w, h, false); // warmup
        let (s_avg, s_p50, s_p95, _, _) =
            run_glass_frames_bench(&mut engine, &gpu, &ctx, &rtv, w, h, false);

        let (m0_ws, m0_priv) = get_process_memory_mb();
        let hdr_buf = vec![f32_to_f16(1.5); (384 * 128 * 4) as usize];
        engine.set_test_backdrop_hdr_f16(&gpu, 384, 128, &hdr_buf, 3.0);
        let (h_avg, h_p50, h_p95, _, _) =
            run_glass_frames_bench(&mut engine, &gpu, &ctx, &rtv, w, h, false);
        let (m1_ws, m1_priv) = get_process_memory_mb();
        engine.release_resources();
        eprintln!(
            "LIQUID_GLASS_SDR_VS_HDR gpu={} sdr=(avg={:.1}us p50={:.1}us p95={:.1}us) hdr=(avg={:.1}us p50={:.1}us p95={:.1}us) hdr_mem_delta=({:+.3}MB WS, {:+.3}MB Priv)",
            gpu.gpu_name, s_avg, s_p50, s_p95, h_avg, h_p50, h_p95, m1_ws - m0_ws, m1_priv - m0_priv,
        );
    }

    #[test]
    #[ignore = "Live DXGI Desktop Duplication hardware check"]
    fn benchmark_liquid_glass_dda_live_capture() {
        use windows::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let gpu = GpuContext::new().expect("gpu");
        let (ws0, priv0) = get_process_memory_mb();
        let mut engine = LiquidGlassEngine::new();
        let win_rect = RECT {
            left: 620,
            top: 0,
            right: 1300,
            bottom: 224,
        };
        let mut updated = 0u32;
        for _ in 0..10 {
            if engine.sync_backdrop_for_rect(&gpu, win_rect, 36) == BackdropUpdate::Updated {
                updated += 1;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        let (ws1, priv1) = get_process_memory_mb();
        let bg_size = engine.bg_tex_size;
        let bg_fmt = engine.bg_format;
        let sdr_white_nits = engine.bg_sdr_white_scale * 80.0;
        let has_bg = engine.has_valid_bg;
        let dup_attached = engine.duplicator.is_some();
        engine.release_resources();
        gpu.trim_gpu_memory();
        let (ws2, priv2) = get_process_memory_mb();
        eprintln!(
            "LIQUID_GLASS_DDA gpu={} dup_attached={} updated={} has_bg={} bg_tex={:?} bg_fmt={:?} sdr_white={:.0}nits active_delta=({:+.3}MB WS, {:+.3}MB Priv) after_release=({:+.3}MB WS, {:+.3}MB Priv)",
            gpu.gpu_name,
            dup_attached,
            updated,
            has_bg,
            bg_size,
            bg_fmt,
            sdr_white_nits,
            ws1 - ws0,
            priv1 - priv0,
            ws2 - ws0,
            priv2 - priv0,
        );
    }

    #[test]
    fn dda_rejects_unpopulated_initial_zero_present_time_frame() {
        assert!(!frame_has_valid_desktop_image(false, 0));
        assert!(frame_has_valid_desktop_image(false, 123_456));
        assert!(frame_has_valid_desktop_image(true, 0));
        assert!(frame_has_valid_desktop_image(true, 999_999));
    }

    #[test]
    fn sdr_white_refresh_retries_after_initial_failure_and_resets_stale_target() {
        let mut st = SdrWhiteState::new();
        let t0 = Instant::now();
        let target = (LUID { LowPart: 7, HighPart: 0 }, 42);

        // 首次探測目標失敗，應維持預設 1.0 並於 2 秒內節流
        assert!(!st.refresh_with(t0, || None, |_, _| Some(3.0)));
        assert!(st.display_target.is_none());
        assert_eq!(st.sdr_white_scale, 1.0);

        let mut called_within_cooldown = false;
        assert!(!st.refresh_with(
            t0 + Duration::from_millis(500),
            || {
                called_within_cooldown = true;
                Some(target)
            },
            |_, _| Some(3.0),
        ));
        assert!(!called_within_cooldown);

        // 超過 2 秒後重試解析目標並成功更新 SDR 白點比例
        let t1 = t0 + SDR_WHITE_REFRESH_INTERVAL + Duration::from_millis(1);
        assert!(st.refresh_with(t1, || Some(target), |_, _| Some(3.0)));
        assert_eq!(st.display_target, Some(target));
        assert!((st.sdr_white_scale - 3.0).abs() < 1e-6);

        // 當目標失效（query 回 None）時必須清空 display_target 以便下次重查
        let t2 = t1 + SDR_WHITE_REFRESH_INTERVAL + Duration::from_millis(1);
        assert!(!st.refresh_with(t2, || unreachable!("should use cached target first"), |_, _| None));
        assert!(st.display_target.is_none());

        // 下一次冷卻到期應重新呼叫 find_target 並恢復新比例
        let t3 = t2 + SDR_WHITE_REFRESH_INTERVAL + Duration::from_millis(1);
        let new_target = (LUID { LowPart: 9, HighPart: 0 }, 99);
        assert!(st.refresh_with(t3, || Some(new_target), |_, _| Some(2.5)));
        assert_eq!(st.display_target, Some(new_target));
        assert!((st.sdr_white_scale - 2.5).abs() < 1e-6);
    }

    #[test]
    fn src_box_within_surface_rejects_out_of_bounds_after_resolution_shrink() {
        let valid = src_box_within_surface(
            RECT { left: 100, top: 20, right: 500, bottom: 220 },
            1920,
            1080,
        )
        .expect("within bounds");
        assert_eq!((valid.left, valid.top, valid.right, valid.bottom), (100, 20, 500, 220));

        // 模擬解析度縮小後舊 desktop_rect 算出越界區域
        assert!(src_box_within_surface(
            RECT { left: 100, top: 20, right: 1600, bottom: 220 },
            1280,
            720,
        )
        .is_none());
        assert!(src_box_within_surface(
            RECT { left: -4, top: 0, right: 100, bottom: 100 },
            1920,
            1080,
        )
        .is_none());
        assert!(src_box_within_surface(
            RECT { left: 100, top: 100, right: 100, bottom: 200 },
            1920,
            1080,
        )
        .is_none());
    }

    #[test]
    fn capture_reach_dip_scales_with_refraction_strength() {
        assert_eq!(capture_reach_dip(0.0), 4.0);
        assert_eq!(capture_reach_dip(-0.5), 4.0);
        assert!((capture_reach_dip(0.5) - 26.0).abs() < 1e-5);
        assert!((capture_reach_dip(1.0) - 48.0).abs() < 1e-5);
        assert!((capture_reach_dip(2.0) - 48.0).abs() < 1e-5);
    }

    #[test]
    fn bg_texture_fits_shrinks_when_total_area_exceeds_2x() {
        // 4K 200% DPI 展開態 1536x640 收起回 896x384：單維未超 2x，但總面積超 2x 必須縮容
        assert!(!bg_texture_fits(1536, 640, 820, 340, 896, 384));
        // 面積在 2x 內且容納 min 尺寸則重用避免抖動
        assert!(bg_texture_fits(896, 384, 700, 300, 768, 320));
        // 容納不下新尺寸必須擴容
        assert!(!bg_texture_fits(768, 320, 800, 320, 896, 320));
    }

    #[test]
    fn duplicator_backoff_and_bg_release_behave_as_expected() {
        assert_eq!(adapter_miss_backoff(0), Duration::from_millis(500));
        assert_eq!(adapter_miss_backoff(1), Duration::from_secs(2));
        assert_eq!(adapter_miss_backoff(2), Duration::from_secs(5));
        assert_eq!(adapter_miss_backoff(99), Duration::from_secs(5));

        let mut engine = LiquidGlassEngine::new();
        let now = Instant::now();
        // 首次越界允许立即重连，不设退避且不释放背景纹理
        assert!(!engine.record_src_box_oob(now));
        assert!(engine.retry_after.is_none());
        // 连续第二次越界才进入退避并触发释放背景纹理
        assert!(engine.record_src_box_oob(now));
        assert_eq!(engine.retry_after, Some(now + DDA_RETRY_BACKOFF));

        // 模拟存在背景纹理状态时，clear_duplicator_state(true) 必须清空尺寸/格式/有效标记
        engine.bg_tex_size = (1536, 640);
        engine.bg_valid_size = (1536, 640);
        engine.bg_format = DXGI_FORMAT_R16G16B16A16_FLOAT;
        engine.bg_sdr_white_scale = 3.0;
        engine.has_valid_bg = true;
        engine.last_capture_rect = Some(RECT { left: 0, top: 0, right: 1536, bottom: 640 });
        engine.clear_duplicator_state(true);
        assert_eq!(engine.bg_tex_size, (0, 0));
        assert_eq!(engine.bg_valid_size, (0, 0));
        assert_eq!(engine.bg_format, DXGI_FORMAT_B8G8R8A8_UNORM);
        assert_eq!(engine.bg_sdr_white_scale, 1.0);
        assert!(!engine.has_valid_bg);
        assert!(engine.last_capture_rect.is_none());
    }
}
