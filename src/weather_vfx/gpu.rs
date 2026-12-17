//! 共用 Direct3D 11 全 9 場景螢幕空間後處理管線（單張 64px 對齊拷貝紋理，收合即釋放顯存歸零）。

use std::ffi::c_void;
use std::mem::size_of;
use windows::core::Result;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain1;
use crate::gfx::GpuContext;
use crate::island::renderer::Rect;
use crate::logger;
use super::{gpu_palette, CelestialState, WeatherScene, WeatherSurfaceState};

const VS_BYTECODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/weather_vfx_vs.cso"));
const PS_BYTECODES: [&[u8]; 7] = [
    include_bytes!(concat!(env!("OUT_DIR"), "/weather_vfx_ps_clear.cso")),
    include_bytes!(concat!(env!("OUT_DIR"), "/weather_vfx_ps_clouds.cso")),
    include_bytes!(concat!(env!("OUT_DIR"), "/weather_vfx_ps_windy.cso")),
    include_bytes!(concat!(env!("OUT_DIR"), "/weather_vfx_ps_rain.cso")),
    include_bytes!(concat!(env!("OUT_DIR"), "/weather_vfx_ps_hail.cso")),
    include_bytes!(concat!(env!("OUT_DIR"), "/weather_vfx_ps_snow.cso")),
    include_bytes!(concat!(env!("OUT_DIR"), "/weather_vfx_ps_atmos.cso")),
];

#[inline]
fn ps_group(sc: WeatherScene) -> usize {
    match sc {
        WeatherScene::ClearDay | WeatherScene::ClearNight => 0,
        WeatherScene::PartlyCloudyDay | WeatherScene::PartlyCloudyNight | WeatherScene::Cloudy => 1,
        WeatherScene::Windy => 2,
        WeatherScene::Rain | WeatherScene::Storm | WeatherScene::HeavyRain | WeatherScene::Sleet => 3,
        WeatherScene::Hail => 4,
        WeatherScene::Snow | WeatherScene::Blizzard => 5,
        WeatherScene::Fog | WeatherScene::Haze | WeatherScene::Sandstorm => 6,
    }
}

/// 208 bytes（13 × float4，16-byte 對齊），含已插值色盤、真實天體弧線與全天氣地表物理狀態。
#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct WeatherVfxConstants {
    pub pill_rect: [f32; 4], pub copy_rect: [f32; 4], pub copy_bounds: [f32; 4],
    pub anim_params: [f32; 4], pub extra_params: [f32; 4], pub sky_top: [f32; 4], pub sky_bot: [f32; 4],
    pub cloud_lo: [f32; 4], pub cloud_hi: [f32; 4], pub accent_col: [f32; 4], pub cloud_cfg: [f32; 4],
    pub celestial: [f32; 4], pub surface: [f32; 4],
}

#[inline] fn create_out<T>(f: impl FnOnce(&mut Option<T>) -> Result<()>) -> Result<T> { let mut out = None; f(&mut out)?; Ok(out.unwrap()) }
struct WeatherVfxPipeline {
    vs: ID3D11VertexShader, ps: Option<(usize, ID3D11PixelShader)>, cbuffer: ID3D11Buffer,
    sampler: ID3D11SamplerState, rasterizer: ID3D11RasterizerState, blend: ID3D11BlendState,
}
impl WeatherVfxPipeline {
    fn new(dev: &ID3D11Device) -> Result<Self> {
        unsafe {
            let cb_d = D3D11_BUFFER_DESC { ByteWidth: size_of::<WeatherVfxConstants>() as u32, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
            let sm_d = D3D11_SAMPLER_DESC { Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR, AddressU: D3D11_TEXTURE_ADDRESS_CLAMP, AddressV: D3D11_TEXTURE_ADDRESS_CLAMP, AddressW: D3D11_TEXTURE_ADDRESS_CLAMP, ComparisonFunc: D3D11_COMPARISON_NEVER, MaxLOD: f32::MAX, ..Default::default() };
            let rs_d = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, ScissorEnable: true.into(), DepthClipEnable: false.into(), ..Default::default() };
            let mut bl_d = D3D11_BLEND_DESC::default();
            bl_d.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC { BlendEnable: false.into(), RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8, ..Default::default() };
            let vs_bc = crate::gfx::decode_shader_bytecode(VS_BYTECODE)?;
            Ok(Self {
                vs: create_out(|o| dev.CreateVertexShader(&vs_bc, None, Some(o)))?,
                ps: None,
                cbuffer: create_out(|o| dev.CreateBuffer(&cb_d, None, Some(o)))?,
                sampler: create_out(|o| dev.CreateSamplerState(&sm_d, Some(o)))?,
                rasterizer: create_out(|o| dev.CreateRasterizerState(&rs_d, Some(o)))?,
                blend: create_out(|o| dev.CreateBlendState(&bl_d, Some(o)))?,
            })
        }
    }
    /// 僅保留當前活躍族群的 1 支微型 Pixel Shader，切換時即刻釋放舊著色器（不在動畫中點同步 Trim 避免卡頓）。
    fn ensure_ps(&mut self, gpu: &GpuContext, grp: usize) -> Result<()> {
        if self.ps.as_ref().is_some_and(|(g, _)| *g == grp) { return Ok(()); }
        self.ps = None;
        let ps_bc = crate::gfx::decode_shader_bytecode(PS_BYTECODES[grp])?;
        let ps = unsafe { create_out(|o| gpu.d3d_device.CreatePixelShader(&ps_bc, None, Some(o)))? };
        self.ps = Some((grp, ps));
        Ok(())
    }
}

/// 延遲初始化的全 16 場景統一螢幕空間後處理引擎。
pub struct WeatherVfxEngine {
    d3d_ctx: Option<ID3D11DeviceContext>, pipeline: Option<WeatherVfxPipeline>,
    backbuffer_rtv: Option<ID3D11RenderTargetView>, copy_tex: Option<ID3D11Texture2D>,
    copy_srv: Option<ID3D11ShaderResourceView>, copy_tex_size: (u32, u32),
    moon_phase_cache: Option<(f32, f32)>,
    celestial_cache: Option<(f32, f32, f32, Option<i32>, CelestialState)>,
}

impl WeatherVfxEngine {
    pub fn new() -> Self {
        Self { d3d_ctx: None, pipeline: None, backbuffer_rtv: None, copy_tex: None, copy_srv: None, copy_tex_size: (0, 0), moon_phase_cache: None, celestial_cache: None }
    }
    pub fn is_active(&self) -> bool { self.pipeline.is_some() || self.copy_tex.is_some() || self.backbuffer_rtv.is_some() }
    pub fn release_swap_chain_target(&mut self) { self.backbuffer_rtv = None; }
    pub fn release_resources(&mut self) {
        self.backbuffer_rtv = None; self.copy_srv = None; self.copy_tex = None;
        self.copy_tex_size = (0, 0); self.pipeline = None; self.d3d_ctx = None;
    }

    fn cached_moon_phase(&mut self, anim_time: f32) -> f32 {
        if let Some((lt, ph)) = self.moon_phase_cache { if (anim_time - lt).abs() < 60.0 { return ph; } }
        let ph = super::current_moon_phase();
        self.moon_phase_cache = Some((anim_time, ph));
        ph
    }
    fn cached_celestial(&mut self, anim_time: f32, sr: f32, ss: f32, tz: Option<i32>, moon: f32) -> CelestialState {
        if let Some((lt, csr, css, ctz, st)) = self.celestial_cache {
            if (anim_time - lt).abs() < 10.0 && (csr - sr).abs() < 0.5 && (css - ss).abs() < 0.5 && ctz == tz {
                return st;
            }
        }
        let st = CelestialState::compute(super::current_local_mins(tz), sr, ss, moon);
        self.celestial_cache = Some((anim_time, sr, ss, tz, st));
        st
    }
    fn ensure_copy_texture(&mut self, gpu: &GpuContext, min_w: u32, min_h: u32) -> bool {
        let (tw, th) = (min_w.max(1).div_ceil(64) * 64, min_h.max(1).div_ceil(64) * 64);
        let (cw, ch) = self.copy_tex_size;
        if self.copy_tex.is_some() && cw >= min_w && ch >= min_h && cw <= tw * 2 && ch <= th * 2 { return true; }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: tw, Height: th, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, ..Default::default()
        };
        let Ok(tex) = (unsafe { create_out(|o| gpu.d3d_device.CreateTexture2D(&desc, None, Some(o))) }) else { return false; };
        let Ok(srv) = (unsafe { create_out(|o| gpu.d3d_device.CreateShaderResourceView(&tex, None, Some(o))) }) else { return false; };
        self.copy_tex = Some(tex); self.copy_srv = Some(srv); self.copy_tex_size = (tw, th);
        true
    }

    /// 對展開天氣卡片套用螢幕空間後處理（呼叫前需 `dc.SetTarget(None)`，呼叫後還原）。
    #[allow(clippy::too_many_arguments)]
    pub fn apply_to_swap_chain(
        &mut self, gpu: &GpuContext, swap_chain: &IDXGISwapChain1,
        canvas_w: u32, canvas_h: u32, dpi: f32, pill_dip: Rect, corner_r_dip: f32,
        anim_time: f32, intensity: f32, is_dark: bool,
        from: WeatherScene, to: WeatherScene, blend: f32,
        surface: WeatherSurfaceState,
        sunrise_mins: f32, sunset_mins: f32, utc_offset_secs: Option<i32>,
    ) -> bool {
        if canvas_w == 0 || canvas_h == 0 || intensity <= 0.01 || pill_dip.w < 120.0 || pill_dip.h < 60.0 { return false; }
        let scale = (dpi / 96.0).max(0.5);
        let (px, py, pw, ph) = (pill_dip.x * scale, pill_dip.y * scale, (pill_dip.w * scale).max(2.0), (pill_dip.h * scale).max(2.0));
        let sc = RECT {
            left: (px.floor() as i32 - 2).clamp(0, canvas_w as i32), top: (py.floor() as i32 - 2).clamp(0, canvas_h as i32),
            right: ((px + pw).ceil() as i32 + 2).clamp(0, canvas_w as i32), bottom: ((py + ph).ceil() as i32 + 2).clamp(0, canvas_h as i32),
        };
        if sc.right <= sc.left || sc.bottom <= sc.top { return false; }
        let (copy_w, copy_h) = ((sc.right - sc.left) as u32, (sc.bottom - sc.top) as u32);

        if self.pipeline.is_none() {
            match WeatherVfxPipeline::new(&gpu.d3d_device) {
                Ok(p) => self.pipeline = Some(p),
                Err(e) => { logger::error("GFX", &format!("Weather VFX shader init failed: {e}")); return false; }
            }
        }
        if !self.ensure_copy_texture(gpu, copy_w, copy_h) { return false; }
        if self.d3d_ctx.is_none() { self.d3d_ctx = unsafe { gpu.d3d_device.GetImmediateContext().ok() }; }
        let (Some(ctx), Ok(bb)) = (self.d3d_ctx.clone(), unsafe { swap_chain.GetBuffer::<ID3D11Texture2D>(0) }) else { return false; };
        if self.backbuffer_rtv.is_none() {
            let Ok(rtv) = (unsafe { create_out(|o| gpu.d3d_device.CreateRenderTargetView(&bb, None, Some(o))) }) else { return false; };
            self.backbuffer_rtv = Some(rtv);
        }

        let (active, fade_mod) = if from == to { (to, 1.0) } else if blend < 0.5 { (from, 1.0 - blend * 2.0) } else { (to, (blend - 0.5) * 2.0) };
        let pal = gpu_palette(active, is_dark);
        let moon = self.cached_moon_phase(anim_time);
        let cel = self.cached_celestial(anim_time, sunrise_mins, sunset_mins, utc_offset_secs, moon).for_scene(active);
        let (intensity_flag, sub_mode) = match active {
            WeatherScene::Storm => (1.0, 1.0),
            WeatherScene::HeavyRain => (1.0, 0.0),
            WeatherScene::Sleet => (0.0, 2.0),
            WeatherScene::Haze => (0.0, 1.0),
            WeatherScene::Sandstorm => (0.0, 2.0),
            WeatherScene::Blizzard => (1.0, 0.0),
            _ => (0.0, 0.0),
        };
        let grp = ps_group(active);
        let from_grp = ps_group(from);
        let handoff = |orig_grp: usize| if from != to && blend >= 0.5 && from_grp == orig_grp { fade_mod.clamp(0.0, 1.0) } else { 1.0 };
        let (Some(rtv), Some(copy_tex), Some(copy_srv), Some(pipe)) = (self.backbuffer_rtv.as_ref(), self.copy_tex.as_ref(), self.copy_srv.as_ref(), self.pipeline.as_mut()) else { return false; };
        if pipe.ensure_ps(gpu, grp).is_err() { return false; }
        let Some((_, ps)) = pipe.ps.as_ref() else { return false; };

        let c = WeatherVfxConstants {
            pill_rect: [px, py, pw, ph],
            copy_rect: [sc.left as f32, sc.top as f32, 1.0 / self.copy_tex_size.0.max(1) as f32, 1.0 / self.copy_tex_size.1.max(1) as f32],
            copy_bounds: [copy_w as f32, copy_h as f32, (corner_r_dip * scale).min(pw * 0.5).min(ph * 0.5).max(0.0), scale],
            anim_params: [anim_time, intensity.clamp(0.0, 1.0), if is_dark { 1.0 } else { 0.0 }, active as u32 as f32],
            extra_params: [if active.needs_moon() { moon } else { 0.0 }, fade_mod.clamp(0.0, 1.0), intensity_flag, sub_mode],
            sky_top: pal.sky_top, sky_bot: pal.sky_bot, cloud_lo: pal.cloud_lo, cloud_hi: pal.cloud_hi, accent_col: pal.accent, cloud_cfg: pal.cloud_cfg,
            celestial: cel,
            surface: [surface.wetness, surface.snow_cover * handoff(5), surface.mist_linger * handoff(6), surface.dust_cover * handoff(6)],
        };
        let src_box = D3D11_BOX { left: sc.left as u32, top: sc.top as u32, front: 0, right: sc.right as u32, bottom: sc.bottom as u32, back: 1 };
        let vp = D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: canvas_w as f32, Height: canvas_h as f32, MinDepth: 0.0, MaxDepth: 1.0 };

        unsafe {
            ctx.CopySubresourceRegion(copy_tex, 0, 0, 0, 0, &bb, 0, Some(&src_box));
            ctx.UpdateSubresource(&pipe.cbuffer, 0, None, (&c as *const WeatherVfxConstants).cast::<c_void>(), 0, 0);
            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            ctx.OMSetBlendState(&pipe.blend, None, u32::MAX);
            ctx.RSSetState(&pipe.rasterizer); ctx.RSSetViewports(Some(&[vp])); ctx.RSSetScissorRects(Some(&[sc]));
            ctx.IASetInputLayout(None); ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&pipe.vs, None); ctx.PSSetShader(ps, None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(pipe.cbuffer.clone())]));
            ctx.PSSetShaderResources(0, Some(&[Some(copy_srv.clone())]));
            ctx.PSSetSamplers(0, Some(&[Some(pipe.sampler.clone())]));
            ctx.Draw(3, 0);
            ctx.PSSetShaderResources(0, Some(&[None])); ctx.OMSetRenderTargets(None, None);
        }
        true
    }
}
