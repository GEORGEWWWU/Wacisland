//! Direct3D 11 雙層天氣渲染管線（零拷貝背景大氣層＋按需前景折射層，5 支背景 PS ＋ 1 支前景折射 PS）。

use std::{ffi::c_void, mem::size_of};
use windows::core::Result;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::{Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, Direct3D11::*};
use windows::Win32::Graphics::Dxgi::{Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC}, IDXGISwapChain1};
use crate::{gfx::GpuContext, island::renderer::Rect, logger};
use super::{
    blended_sky_backdrop, eval_sun_cloud_cover_cpu, fold_anim_time, needs_refraction_postpass,
    ps_group, resolve_gpu_palette, CelestialState, WeatherEnv, WeatherScene, WeatherSeam,
    WeatherSurfaceState,
};

const VS_BYTECODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/weather_vfx_vs.cso"));
const BG_PS_BYTECODES: [&[u8]; 5] = [
    include_bytes!(concat!(env!("OUT_DIR"), "/weather_vfx_ps_bg_clear.cso")),
    include_bytes!(concat!(env!("OUT_DIR"), "/weather_vfx_ps_bg_clouds.cso")),
    include_bytes!(concat!(env!("OUT_DIR"), "/weather_vfx_ps_bg_windy.cso")),
    include_bytes!(concat!(env!("OUT_DIR"), "/weather_vfx_ps_bg_precip.cso")),
    include_bytes!(concat!(env!("OUT_DIR"), "/weather_vfx_ps_bg_atmos.cso")),
];
const FG_REFRACT_PS_BYTECODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/weather_vfx_ps_fg_refract.cso"));

#[inline] const fn bg_ps_index(ps_grp: usize) -> usize { match ps_grp { 0 => 0, 1 => 1, 2 => 2, 3 | 4 | 5 => 3, _ => 4 } }
#[inline] fn create_out<T>(f: impl FnOnce(&mut Option<T>) -> Result<()>) -> Result<T> { let mut out = None; f(&mut out)?; Ok(out.unwrap()) }

/// 256 bytes（16 × float4，16-byte 對齊），含雙層常數、天空底幕、色盤、天體弧線、地表狀態與連體液橋參數。
#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct WeatherVfxConstants {
    pub pill_rect: [f32; 4], pub copy_rect: [f32; 4], pub copy_bounds: [f32; 4],
    pub anim_params: [f32; 4], pub extra_params: [f32; 4],
    pub cloud_lo: [f32; 4], pub cloud_hi: [f32; 4], pub accent_col: [f32; 4], pub cloud_cfg: [f32; 4],
    pub celestial: [f32; 4], pub surface: [f32; 4],
    pub backdrop_top: [f32; 4], pub backdrop_bot: [f32; 4], pub env_params: [f32; 4],
    pub bridge_main: [f32; 4], pub bridge_params: [f32; 4],
}
const _: () = assert!(size_of::<WeatherVfxConstants>() == 256);

struct WeatherVfxPipeline {
    vs: ID3D11VertexShader, bg_ps: Option<(usize, ID3D11PixelShader)>, fg_ps: Option<ID3D11PixelShader>,
    cbuffer: ID3D11Buffer, sampler: ID3D11SamplerState, rasterizer: ID3D11RasterizerState,
    bg_blend: ID3D11BlendState, fg_blend: ID3D11BlendState,
}
impl WeatherVfxPipeline {
    fn new(dev: &ID3D11Device) -> Result<Self> {
        unsafe {
            let cb_d = D3D11_BUFFER_DESC { ByteWidth: size_of::<WeatherVfxConstants>() as u32, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
            let sm_d = D3D11_SAMPLER_DESC { Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR, AddressU: D3D11_TEXTURE_ADDRESS_CLAMP, AddressV: D3D11_TEXTURE_ADDRESS_CLAMP, AddressW: D3D11_TEXTURE_ADDRESS_CLAMP, ComparisonFunc: D3D11_COMPARISON_NEVER, MaxLOD: f32::MAX, ..Default::default() };
            let rs_d = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, ScissorEnable: true.into(), DepthClipEnable: false.into(), ..Default::default() };
            let (mut bg_bl, mut fg_bl) = (D3D11_BLEND_DESC::default(), D3D11_BLEND_DESC::default());
            bg_bl.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(), SrcBlend: D3D11_BLEND_ONE, DestBlend: D3D11_BLEND_INV_SRC_ALPHA, BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE, DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA, BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            fg_bl.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC { BlendEnable: false.into(), RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8, ..Default::default() };
            let vs_bc = crate::gfx::decode_shader_bytecode(VS_BYTECODE)?;
            Ok(Self {
                vs: create_out(|o| dev.CreateVertexShader(&vs_bc, None, Some(o)))?, bg_ps: None, fg_ps: None,
                cbuffer: create_out(|o| dev.CreateBuffer(&cb_d, None, Some(o)))?,
                sampler: create_out(|o| dev.CreateSamplerState(&sm_d, Some(o)))?,
                rasterizer: create_out(|o| dev.CreateRasterizerState(&rs_d, Some(o)))?,
                bg_blend: create_out(|o| dev.CreateBlendState(&bg_bl, Some(o)))?,
                fg_blend: create_out(|o| dev.CreateBlendState(&fg_bl, Some(o)))?,
            })
        }
    }
    fn ensure_bg_ps(&mut self, gpu: &GpuContext, idx: usize) -> Result<()> {
        if self.bg_ps.as_ref().is_some_and(|(g, _)| *g == idx) { return Ok(()); }
        self.bg_ps = None;
        let bc = crate::gfx::decode_shader_bytecode(BG_PS_BYTECODES[idx])?;
        self.bg_ps = Some((idx, unsafe { create_out(|o| gpu.d3d_device.CreatePixelShader(&bc, None, Some(o)))? }));
        Ok(())
    }
    fn ensure_fg_ps(&mut self, gpu: &GpuContext) -> Result<()> {
        if self.fg_ps.is_some() { return Ok(()); }
        let bc = crate::gfx::decode_shader_bytecode(FG_REFRACT_PS_BYTECODE)?;
        self.fg_ps = Some(unsafe { create_out(|o| gpu.d3d_device.CreatePixelShader(&bc, None, Some(o)))? });
        Ok(())
    }
    #[allow(clippy::too_many_arguments)]
    fn draw_pass(&self, ctx: &ID3D11DeviceContext, rtv: &ID3D11RenderTargetView, blend: &ID3D11BlendState, ps: &ID3D11PixelShader, c: &WeatherVfxConstants, w: u32, h: u32, sc: RECT, srv: Option<&ID3D11ShaderResourceView>) {
        let vp = D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: w as f32, Height: h as f32, MinDepth: 0.0, MaxDepth: 1.0 };
        unsafe {
            ctx.UpdateSubresource(&self.cbuffer, 0, None, (c as *const WeatherVfxConstants).cast::<c_void>(), 0, 0);
            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None); ctx.OMSetBlendState(blend, None, u32::MAX);
            ctx.RSSetState(&self.rasterizer); ctx.RSSetViewports(Some(&[vp])); ctx.RSSetScissorRects(Some(&[sc]));
            ctx.IASetInputLayout(None); ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&self.vs, None); ctx.PSSetShader(ps, None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.cbuffer.clone())]));
            if let Some(s) = srv { ctx.PSSetShaderResources(0, Some(&[Some(s.clone())])); ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())])); }
            else { ctx.PSSetShaderResources(0, Some(&[None])); }
            ctx.Draw(3, 0);
            if srv.is_some() { ctx.PSSetShaderResources(0, Some(&[None])); }
            ctx.OMSetRenderTargets(None, None);
        }
    }
}

/// 连体液态桥接几何参数，供天气 GPU 管线精确贴合外框并在接缝处柔和羽化。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WeatherBridge {
    pub main_dip: Rect,
    pub main_r_dip: f32,
    pub bridge_k_dip: f32,
    pub aux_corner_n: f32,
    pub seam: WeatherSeam,
}

/// 天气 GPU 渲染通道共用参数，消除多处 18 参数签名重复。
#[derive(Clone, Copy)]
pub struct WeatherPassParams {
    pub canvas_w: u32,
    pub canvas_h: u32,
    pub dpi: f32,
    pub pill_dip: Rect,
    pub corner_r_dip: f32,
    pub bridge: Option<WeatherBridge>,
    pub anim_time: f32,
    pub intensity: f32,
    pub is_dark: bool,
    pub from: WeatherScene,
    pub to: WeatherScene,
    pub blend: f32,
    pub surface: WeatherSurfaceState,
    pub env: WeatherEnv,
    pub sunrise_mins: f32,
    pub sunset_mins: f32,
    pub utc_offset_secs: Option<i32>,
}

/// 延遲初始化之雙層 GPU 天氣渲染引擎（背景零拷貝大氣合成＋前景按需玻璃折射）。
pub struct WeatherVfxEngine {
    d3d_ctx: Option<ID3D11DeviceContext>, pipeline: Option<WeatherVfxPipeline>,
    backbuffer_rtv: Option<ID3D11RenderTargetView>, copy_tex: Option<ID3D11Texture2D>,
    copy_srv: Option<ID3D11ShaderResourceView>, copy_tex_size: (u32, u32),
    moon_phase_cache: Option<(f32, f32)>, celestial_cache: Option<(f32, f32, f32, Option<i32>, CelestialState)>,
    frame_cb_cache: Option<(f32, WeatherScene, WeatherScene, f32, WeatherVfxConstants)>,
}

impl WeatherVfxEngine {
    pub fn new() -> Self {
        Self { d3d_ctx: None, pipeline: None, backbuffer_rtv: None, copy_tex: None, copy_srv: None, copy_tex_size: (0, 0), moon_phase_cache: None, celestial_cache: None, frame_cb_cache: None }
    }
    pub fn is_active(&self) -> bool { self.pipeline.is_some() || self.copy_tex.is_some() || self.backbuffer_rtv.is_some() }
    pub fn has_transient_targets(&self) -> bool { self.copy_tex.is_some() || self.backbuffer_rtv.is_some() }
    pub fn release_swap_chain_target(&mut self) { self.backbuffer_rtv = None; self.frame_cb_cache = None; }
    pub fn release_refraction_copy(&mut self) -> bool {
        let had = self.copy_tex.is_some() || self.copy_srv.is_some();
        self.copy_srv = None; self.copy_tex = None; self.copy_tex_size = (0, 0);
        had
    }
    /// 僅釋放瞬態顯存紋理與 RTV，保留輕量管線與裝置上下文以消除重複展開重建首幀頓挫。
    pub fn release_transient_targets(&mut self) { self.backbuffer_rtv = None; self.frame_cb_cache = None; self.release_refraction_copy(); }
    /// 全量釋放含管線在內之所有 GPU 資源（供視窗隱藏或裝置遺失重建用）。
    pub fn release_resources(&mut self) { self.release_transient_targets(); self.pipeline = None; self.d3d_ctx = None; }

    fn cached_moon_phase(&mut self, t: f32) -> f32 {
        if let Some((lt, ph)) = self.moon_phase_cache { if (t - lt).abs() < 60.0 { return ph; } }
        let ph = super::current_moon_phase(); self.moon_phase_cache = Some((t, ph)); ph
    }
    fn cached_celestial(&mut self, t: f32, sr: f32, ss: f32, tz: Option<i32>, moon: f32) -> CelestialState {
        if let Some((lt, csr, css, ctz, st)) = self.celestial_cache {
            if (t - lt).abs() < 10.0 && (csr - sr).abs() < 0.5 && (css - ss).abs() < 0.5 && ctz == tz { return st; }
        }
        let st = CelestialState::compute(super::current_local_mins(tz), sr, ss, moon);
        self.celestial_cache = Some((t, sr, ss, tz, st)); st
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
        self.copy_tex = Some(tex); self.copy_srv = Some(srv); self.copy_tex_size = (tw, th); true
    }

    fn render_pass(&mut self, gpu: &GpuContext, swap_chain: &IDXGISwapChain1, fg: bool, p: &WeatherPassParams) -> bool {
        if p.intensity <= 0.01 || p.canvas_w == 0 || p.canvas_h == 0 || p.pill_dip.w < 120.0 || p.pill_dip.h < 60.0 || (fg && !needs_refraction_postpass(p.from, p.to, p.blend, p.surface)) {
            if fg { self.release_refraction_copy(); }
            return false;
        }
        let scale = (p.dpi / 96.0).max(0.5);
        let (px, py, pw, ph) = (p.pill_dip.x * scale, p.pill_dip.y * scale, (p.pill_dip.w * scale).max(2.0), (p.pill_dip.h * scale).max(2.0));
        let (sc_dip_l, sc_dip_t, sc_dip_r, sc_dip_b, bridge_main, bridge_params) =
            if let Some(b) = p.bridge.filter(|b| b.seam != WeatherSeam::None) {
                let mhw = (b.main_dip.w * scale * 0.5).max(1.0);
                let mhh = (b.main_dip.h * scale * 0.5).max(1.0);
                let mr = (b.main_r_dip * scale).min(mhw).min(mhh).max(0.0);
                let bk = (b.bridge_k_dip * scale).max(0.0);
                let bm = [b.main_dip.x * scale + mhw, b.main_dip.y * scale + mhh, mhw, mhh];
                let bp = [mr, bk, b.aux_corner_n.clamp(2.0, 4.0), b.seam.sign()];
                let ul = b.main_dip.x.min(p.pill_dip.x) - b.bridge_k_dip * 0.4;
                let ur = (b.main_dip.x + b.main_dip.w).max(p.pill_dip.x + p.pill_dip.w) + b.bridge_k_dip * 0.4;
                if fg {
                    // 前景折射仅在卡片内侧渐入，只微扩液桥肩部宽度以防裁边。
                    let pad_x = (b.bridge_k_dip * 0.45).max(4.0);
                    (
                        (p.pill_dip.x - pad_x).max(ul),
                        p.pill_dip.y,
                        (p.pill_dip.x + p.pill_dip.w + pad_x).min(ur),
                        p.pill_dip.y + p.pill_dip.h,
                        bm,
                        bp,
                    )
                } else {
                    let up_bleed = (b.main_dip.h * 0.55).min(16.0) + 2.0;
                    let (yt, yb) = match b.seam {
                        WeatherSeam::Top => ((p.pill_dip.y - up_bleed).max(b.main_dip.y), p.pill_dip.y + p.pill_dip.h),
                        WeatherSeam::Bottom => (p.pill_dip.y, (p.pill_dip.y + p.pill_dip.h + up_bleed).min(b.main_dip.y + b.main_dip.h)),
                        WeatherSeam::None => (p.pill_dip.y, p.pill_dip.y + p.pill_dip.h),
                    };
                    (
                        (p.pill_dip.x - 36.0).max(ul),
                        yt,
                        (p.pill_dip.x + p.pill_dip.w + 36.0).min(ur),
                        yb,
                        bm,
                        bp,
                    )
                }
            } else {
                (p.pill_dip.x, p.pill_dip.y, p.pill_dip.x + p.pill_dip.w, p.pill_dip.y + p.pill_dip.h, [0.0; 4], [0.0, 0.0, 2.0, 0.0])
            };
        let sc = RECT {
            left: ((sc_dip_l * scale).floor() as i32 - 2).clamp(0, p.canvas_w as i32),
            top: ((sc_dip_t * scale).floor() as i32 - 2).clamp(0, p.canvas_h as i32),
            right: ((sc_dip_r * scale).ceil() as i32 + 2).clamp(0, p.canvas_w as i32),
            bottom: ((sc_dip_b * scale).ceil() as i32 + 2).clamp(0, p.canvas_h as i32),
        };
        if sc.right <= sc.left || sc.bottom <= sc.top { if fg { self.release_refraction_copy(); } return false; }

        if self.pipeline.is_none() {
            match WeatherVfxPipeline::new(&gpu.d3d_device) {
                Ok(pipe) => self.pipeline = Some(pipe),
                Err(e) => { logger::error("GFX", &format!("Weather VFX shader init failed: {e}")); return false; }
            }
        }
        if self.d3d_ctx.is_none() { self.d3d_ctx = unsafe { gpu.d3d_device.GetImmediateContext().ok() }; }
        let Some(ctx) = self.d3d_ctx.clone() else { return false; };
        let bb = if fg || self.backbuffer_rtv.is_none() {
            let Ok(b) = (unsafe { swap_chain.GetBuffer::<ID3D11Texture2D>(0) }) else { return false; };
            if self.backbuffer_rtv.is_none() {
                let Ok(rtv) = (unsafe { create_out(|o| gpu.d3d_device.CreateRenderTargetView(&b, None, Some(o))) }) else { return false; };
                self.backbuffer_rtv = Some(rtv);
            }
            Some(b)
        } else { None };
        let copy_rect = if fg {
            if !self.ensure_copy_texture(gpu, (sc.right - sc.left) as u32, (sc.bottom - sc.top) as u32) { return false; }
            [sc.left as f32, sc.top as f32, 1.0 / self.copy_tex_size.0.max(1) as f32, 1.0 / self.copy_tex_size.1.max(1) as f32]
        } else { [0.0; 4] };

        let pill_rect = [px, py, pw, ph];
        let copy_bounds = [(sc.right - sc.left) as f32, (sc.bottom - sc.top) as f32, (p.corner_r_dip * scale).min(pw * 0.5).min(ph * 0.5).max(0.0), scale];
        // 背景 pass 先清空旧缓存，仅在提交成功后再写入，避免失败早退残留过期常量
        if !fg { self.frame_cb_cache = None; }
        let (c, ps_grp) = self.frame_cb_cache
            .filter(|&(ct, cf, cto, cb, cached)| {
                fg && ct == p.anim_time && cf == p.from && cto == p.to && cb == p.blend
                    && cached.pill_rect == pill_rect
                    && cached.bridge_main == bridge_main
                    && cached.bridge_params == bridge_params
            })
            .map(|(_, _, _, _, mut cached)| {
                cached.copy_rect = copy_rect;
                cached.copy_bounds = copy_bounds;
                (cached, 0)
            })
            .unwrap_or_else(|| self.build_constants(pill_rect, copy_rect, copy_bounds, bridge_main, bridge_params, p));

        let (Some(rtv), Some(pipe)) = (self.backbuffer_rtv.as_ref(), self.pipeline.as_mut()) else { return false; };
        if fg {
            let (Some(bb), Some(copy_tex), Some(copy_srv)) = (bb.as_ref(), self.copy_tex.as_ref(), self.copy_srv.as_ref()) else { return false; };
            if pipe.ensure_fg_ps(gpu).is_err() { return false; }
            let Some(ps) = pipe.fg_ps.as_ref() else { return false; };
            let src_box = D3D11_BOX { left: sc.left as u32, top: sc.top as u32, front: 0, right: sc.right as u32, bottom: sc.bottom as u32, back: 1 };
            unsafe { ctx.CopySubresourceRegion(copy_tex, 0, 0, 0, 0, bb, 0, Some(&src_box)); }
            pipe.draw_pass(&ctx, rtv, &pipe.fg_blend, ps, &c, p.canvas_w, p.canvas_h, sc, Some(copy_srv));
        } else {
            if pipe.ensure_bg_ps(gpu, bg_ps_index(ps_grp)).is_err() { return false; }
            let Some((_, ps)) = pipe.bg_ps.as_ref() else { return false; };
            pipe.draw_pass(&ctx, rtv, &pipe.bg_blend, ps, &c, p.canvas_w, p.canvas_h, sc, None);
            self.frame_cb_cache = Some((p.anim_time, p.from, p.to, p.blend, c));
        }
        true
    }

    fn build_constants(&mut self, pill_rect: [f32; 4], copy_rect: [f32; 4], copy_bounds: [f32; 4], bridge_main: [f32; 4], bridge_params: [f32; 4], p: &WeatherPassParams) -> (WeatherVfxConstants, usize) {
        let t = fold_anim_time(p.anim_time);
        let moon = self.cached_moon_phase(t);
        let cel_st = self.cached_celestial(t, p.sunrise_mins, p.sunset_mins, p.utc_offset_secs, moon);
        let (active, fade_mod, inten_b, pal) = resolve_gpu_palette(p.from, p.to, p.blend, p.is_dark, p.env.is_day, cel_st.sun_warm);
        let bd = blended_sky_backdrop(p.from, p.to, p.blend, p.is_dark, p.env.is_day, cel_st.sun_warm);
        let (cel, ps_grp, from_grp) = (cel_st.for_scene(active), ps_group(active), ps_group(p.from));
        let handoff = |g: usize| if p.from != p.to && p.blend >= 0.5 && from_grp == g { fade_mod.clamp(0.0, 1.0) } else { 1.0 };
        let sun_cov = if active == WeatherScene::PartlyCloudyDay { eval_sun_cloud_cover_cpu(cel, (pill_rect[2] / pill_rect[3]).max(0.25), t, pal.cloud_cfg[1]) } else { 0.0 };
        let (from_th, to_th) = (if p.from == WeatherScene::Storm { 1.0 } else { 0.0 }, if p.to == WeatherScene::Storm || p.env.has_thunder { 1.0 } else { 0.0 });
        let thunder = if p.from == p.to { to_th } else if from_grp == 3 && ps_group(p.to) == 3 { from_th + (to_th - from_th) * p.blend.clamp(0.0, 1.0) } else if active == p.to { to_th } else { from_th };
        (WeatherVfxConstants {
            pill_rect, copy_rect, copy_bounds,
            anim_params: [t, p.intensity.clamp(0.0, 1.0), if p.is_dark { 1.0 } else { 0.0 }, active as u32 as f32],
            extra_params: [if active.needs_moon() { moon } else { 0.0 }, fade_mod.clamp(0.0, 1.0), inten_b.clamp(0.0, 1.0), pal.glow_scale],
            cloud_lo: pal.cloud_lo, cloud_hi: pal.cloud_hi, accent_col: pal.accent, cloud_cfg: pal.cloud_cfg, celestial: cel,
            surface: [p.surface.wetness(), p.surface.snow_cover(), p.surface.mist_linger() * handoff(6), p.surface.dust_cover() * handoff(6)],
            backdrop_top: [bd.top[0], bd.top[1], bd.top[2], bd.top_a], backdrop_bot: [bd.bot[0], bd.bot[1], bd.bot[2], bd.bot_a],
            env_params: [p.env.wind_vec, p.env.temp_c, thunder, sun_cov],
            bridge_main, bridge_params,
        }, ps_grp)
    }

    /// 零拷贝背景 GPU 渲染层（底壳绘制后、D2D 文字前执行，Premultiplied Source-Over 合成）。
    pub fn render_background_to_swap_chain(&mut self, gpu: &GpuContext, swap_chain: &IDXGISwapChain1, params: &WeatherPassParams) -> bool {
        self.render_pass(gpu, swap_chain, false, params)
    }
    /// 按需前景折射 GPU 渲染层（D2D 文字后执行；非折射场景即刻释放拷贝纹理确保显存归零）。
    pub fn render_foreground_refraction_to_swap_chain(&mut self, gpu: &GpuContext, swap_chain: &IDXGISwapChain1, params: &WeatherPassParams) -> bool {
        self.render_pass(gpu, swap_chain, true, params)
    }
}
