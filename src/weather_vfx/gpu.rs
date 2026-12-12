//! 共用 Direct3D 11 全 8 天氣螢幕空間後處理管線。
//! 複用 `GpuContext::d3d_device`，8 天氣共用單張 64px 對齊 `BGRA8` 拷貝紋理，收合即釋放顯存歸零。

use std::ffi::c_void;
use std::mem::size_of;

use windows::core::Result;
use windows::Win32::Foundation::RECT;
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
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain1;

use crate::gfx::GpuContext;
use crate::island::renderer::Rect;
use crate::logger;
use crate::weather::WeatherIcon;

const VS_BYTECODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/weather_vfx_vs.cso"));
const PS_BYTECODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/weather_vfx_ps.cso"));

#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct WeatherVfxConstants {
    pub viewport: [f32; 4],
    pub pill_rect: [f32; 4],
    pub copy_rect: [f32; 4],
    pub copy_bounds: [f32; 4],
    pub anim_params: [f32; 4],
    pub extra_params: [f32; 4],
}

#[inline]
fn create_out<T>(f: impl FnOnce(&mut Option<T>) -> Result<()>) -> Result<T> {
    let mut out = None;
    f(&mut out)?;
    Ok(out.unwrap())
}

struct WeatherVfxPipeline {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cbuffer: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    rasterizer: ID3D11RasterizerState,
    blend: ID3D11BlendState,
}

impl WeatherVfxPipeline {
    fn new(dev: &ID3D11Device) -> Result<Self> {
        unsafe {
            let vs = create_out(|o| dev.CreateVertexShader(VS_BYTECODE, None, Some(o)))?;
            let ps = create_out(|o| dev.CreatePixelShader(PS_BYTECODE, None, Some(o)))?;
            let cbuffer = create_out(|o| {
                dev.CreateBuffer(
                    &D3D11_BUFFER_DESC {
                        ByteWidth: size_of::<WeatherVfxConstants>() as u32,
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                        ..Default::default()
                    },
                    None,
                    Some(o),
                )
            })?;
            let sampler = create_out(|o| {
                dev.CreateSamplerState(
                    &D3D11_SAMPLER_DESC {
                        Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                        ComparisonFunc: D3D11_COMPARISON_NEVER,
                        MaxLOD: f32::MAX,
                        ..Default::default()
                    },
                    Some(o),
                )
            })?;
            let rasterizer = create_out(|o| {
                dev.CreateRasterizerState(
                    &D3D11_RASTERIZER_DESC {
                        FillMode: D3D11_FILL_SOLID,
                        CullMode: D3D11_CULL_NONE,
                        ScissorEnable: true.into(),
                        DepthClipEnable: false.into(),
                        ..Default::default()
                    },
                    Some(o),
                )
            })?;
            let mut blend_desc = D3D11_BLEND_DESC::default();
            blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: false.into(),
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
                ..Default::default()
            };
            let blend = create_out(|o| dev.CreateBlendState(&blend_desc, Some(o)))?;
            Ok(Self {
                vs,
                ps,
                cbuffer,
                sampler,
                rasterizer,
                blend,
            })
        }
    }
}

/// 延遲初始化的 8 天氣統一螢幕空間後處理引擎。
pub struct WeatherVfxEngine {
    d3d_ctx: Option<ID3D11DeviceContext>,
    pipeline: Option<WeatherVfxPipeline>,
    backbuffer_rtv: Option<ID3D11RenderTargetView>,
    copy_tex: Option<ID3D11Texture2D>,
    copy_srv: Option<ID3D11ShaderResourceView>,
    copy_tex_size: (u32, u32),
    moon_phase_cache: Option<(f32, f32)>,
}

impl WeatherVfxEngine {
    pub fn new() -> Self {
        Self {
            d3d_ctx: None,
            pipeline: None,
            backbuffer_rtv: None,
            copy_tex: None,
            copy_srv: None,
            copy_tex_size: (0, 0),
            moon_phase_cache: None,
        }
    }

    pub fn is_active(&self) -> bool {
        self.pipeline.is_some() || self.copy_tex.is_some() || self.backbuffer_rtv.is_some()
    }

    /// 僅釋放 SwapChain BackBuffer RTV（必須於 `SwapChain::ResizeBuffers` 前呼叫）。
    pub fn release_swap_chain_target(&mut self) {
        self.backbuffer_rtv = None;
    }

    /// 釋放全部天氣後處理 GPU 資源（未展開天氣卡片時顯存歸零）。
    pub fn release_resources(&mut self) {
        self.backbuffer_rtv = None;
        self.copy_srv = None;
        self.copy_tex = None;
        self.copy_tex_size = (0, 0);
        self.pipeline = None;
        self.d3d_ctx = None;
    }

    fn cached_moon_phase(&mut self, anim_time: f32) -> f32 {
        if let Some((last_t, phase)) = self.moon_phase_cache {
            if (anim_time - last_t).abs() < 60.0 {
                return phase;
            }
        }
        let phase = super::current_moon_phase();
        self.moon_phase_cache = Some((anim_time, phase));
        phase
    }

    fn ensure_copy_texture(&mut self, gpu: &GpuContext, min_w: u32, min_h: u32) -> bool {
        let tw = bucket_align(min_w.max(1), 64);
        let th = bucket_align(min_h.max(1), 64);
        let (cw, ch) = self.copy_tex_size;
        if self.copy_tex.is_some()
            && cw >= min_w
            && ch >= min_h
            && cw <= tw.saturating_mul(2)
            && ch <= th.saturating_mul(2)
        {
            return true;
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: tw,
            Height: th,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let Ok(tex) = (unsafe { create_out(|o| gpu.d3d_device.CreateTexture2D(&desc, None, Some(o))) }) else {
            return false;
        };
        let Ok(srv) = (unsafe { create_out(|o| gpu.d3d_device.CreateShaderResourceView(&tex, None, Some(o))) }) else {
            return false;
        };
        self.copy_tex = Some(tex);
        self.copy_srv = Some(srv);
        self.copy_tex_size = (tw, th);
        true
    }

    /// 對展開天氣卡片套用螢幕空間後處理（呼叫前需 `dc.SetTarget(None)`，呼叫後還原）。
    #[allow(clippy::too_many_arguments)]
    pub fn apply_to_swap_chain(
        &mut self,
        gpu: &GpuContext,
        swap_chain: &IDXGISwapChain1,
        canvas_w_px: u32,
        canvas_h_px: u32,
        dpi: f32,
        pill_dip: Rect,
        corner_r_dip: f32,
        anim_time: f32,
        intensity: f32,
        is_dark: bool,
        icon: WeatherIcon,
        is_day: bool,
    ) -> bool {
        if canvas_w_px == 0 || canvas_h_px == 0 || intensity <= 0.01 || pill_dip.w < 120.0 || pill_dip.h < 60.0 {
            return false;
        }

        let scale = (dpi / 96.0).max(0.5);
        let (pill_x, pill_y) = (pill_dip.x * scale, pill_dip.y * scale);
        let pill_w = (pill_dip.w * scale).max(2.0);
        let pill_h = (pill_dip.h * scale).max(2.0);
        let corner_r = (corner_r_dip * scale).min(pill_w * 0.5).min(pill_h * 0.5).max(0.0);

        let sc_left = (pill_x.floor() as i32 - 2).clamp(0, canvas_w_px as i32);
        let sc_top = (pill_y.floor() as i32 - 2).clamp(0, canvas_h_px as i32);
        let sc_right = ((pill_x + pill_w).ceil() as i32 + 2).clamp(sc_left, canvas_w_px as i32);
        let sc_bottom = ((pill_y + pill_h).ceil() as i32 + 2).clamp(sc_top, canvas_h_px as i32);
        if sc_right <= sc_left || sc_bottom <= sc_top {
            return false;
        }
        let (copy_w, copy_h) = ((sc_right - sc_left) as u32, (sc_bottom - sc_top) as u32);

        if self.pipeline.is_none() {
            match WeatherVfxPipeline::new(&gpu.d3d_device) {
                Ok(p) => self.pipeline = Some(p),
                Err(err) => {
                    logger::error("GFX", &format!("Weather VFX shader init failed: {err}"));
                    return false;
                }
            }
        }
        if !self.ensure_copy_texture(gpu, copy_w, copy_h) {
            return false;
        }
        if self.d3d_ctx.is_none() {
            self.d3d_ctx = unsafe { gpu.d3d_device.GetImmediateContext().ok() };
        }
        let Some(ctx) = self.d3d_ctx.clone() else {
            return false;
        };
        let Ok(backbuffer_tex) = (unsafe { swap_chain.GetBuffer::<ID3D11Texture2D>(0) }) else {
            return false;
        };
        if self.backbuffer_rtv.is_none() {
            let Ok(rtv) = (unsafe {
                create_out(|o| gpu.d3d_device.CreateRenderTargetView(&backbuffer_tex, None, Some(o)))
            }) else {
                return false;
            };
            self.backbuffer_rtv = Some(rtv);
        }

        let needs_moon = icon == WeatherIcon::ClearNight
            || (icon == WeatherIcon::PartlyCloudy && !is_day);
        let moon_phase = if needs_moon {
            self.cached_moon_phase(anim_time)
        } else {
            0.0
        };

        let (Some(rtv), Some(copy_tex), Some(copy_srv), Some(pipe)) = (
            self.backbuffer_rtv.as_ref(),
            self.copy_tex.as_ref(),
            self.copy_srv.as_ref(),
            self.pipeline.as_ref(),
        ) else {
            return false;
        };

        let constants = WeatherVfxConstants {
            viewport: [
                canvas_w_px as f32,
                canvas_h_px as f32,
                1.0 / canvas_w_px as f32,
                1.0 / canvas_h_px as f32,
            ],
            pill_rect: [pill_x, pill_y, pill_w, pill_h],
            copy_rect: [
                sc_left as f32,
                sc_top as f32,
                1.0 / self.copy_tex_size.0.max(1) as f32,
                1.0 / self.copy_tex_size.1.max(1) as f32,
            ],
            copy_bounds: [copy_w as f32, copy_h as f32, corner_r, scale],
            anim_params: [
                anim_time,
                intensity.clamp(0.0, 1.0),
                if is_dark { 1.0 } else { 0.0 },
                super::weather_icon_to_mode(icon),
            ],
            extra_params: [moon_phase, if is_day { 1.0 } else { 0.0 }, 0.0, 0.0],
        };
        let src_box = D3D11_BOX {
            left: sc_left as u32,
            top: sc_top as u32,
            front: 0,
            right: sc_right as u32,
            bottom: sc_bottom as u32,
            back: 1,
        };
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

        unsafe {
            ctx.CopySubresourceRegion(copy_tex, 0, 0, 0, 0, &backbuffer_tex, 0, Some(&src_box));
            ctx.UpdateSubresource(
                &pipe.cbuffer,
                0,
                None,
                (&constants as *const WeatherVfxConstants).cast::<c_void>(),
                0,
                0,
            );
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
            ctx.PSSetShaderResources(0, Some(&[Some(copy_srv.clone())]));
            ctx.PSSetSamplers(0, Some(&[Some(pipe.sampler.clone())]));
            ctx.Draw(3, 0);
            ctx.PSSetShaderResources(0, Some(&[None]));
            ctx.OMSetRenderTargets(None, None);
        }
        true
    }
}

#[inline]
fn bucket_align(value: u32, step: u32) -> u32 {
    value.div_ceil(step) * step
}
