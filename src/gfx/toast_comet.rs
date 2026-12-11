//! Native Direct3D 11 SM 5.0 Toast Outer Comet / Meteor Streaming Border renderer.
//!
//! Renders strictly OUTSIDE the Toast / Dynamic Island pill silhouette using an exact
//! rounded-rectangle SDF + exact 1D clockwise perimeter arc-length shader, directly onto
//! the existing composition SwapChain back buffer with premultiplied alpha blending.

use std::ffi::c_void;
use std::mem::size_of;

use windows::core::Interface;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11BlendState, ID3D11Buffer, ID3D11DeviceContext, ID3D11PixelShader,
    ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11Texture2D, ID3D11VertexShader,
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE,
    D3D11_BLEND_OP_ADD, D3D11_BUFFER_DESC, D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_CULL_NONE,
    D3D11_FILL_SOLID, D3D11_RASTERIZER_DESC, D3D11_RENDER_TARGET_BLEND_DESC, D3D11_USAGE_DEFAULT,
    D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain1;

use crate::gfx::GpuContext;
use crate::island::renderer::Rect;

const VS_BYTECODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/toast_comet_vs.cso"));
const PS_BYTECODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/toast_comet_ps.cso"));

/// Outer visual margin (DIP) beyond the pill edge covered by the comet orbit and halo.
pub const COMET_OUTER_MARGIN_DIP: f32 = 22.0;

#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
struct CometConstants {
    viewport: [f32; 4],
    pill_rect: [f32; 4],
    shape_params: [f32; 4],
    comet_params: [f32; 4],
    head_pos: [f32; 4],
}

struct CometPipeline {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cbuffer: ID3D11Buffer,
    rasterizer: ID3D11RasterizerState,
    blend: ID3D11BlendState,
    last_cb: Option<CometConstants>,
}

pub struct ToastCometRenderer {
    d3d_ctx: Option<ID3D11DeviceContext>,
    pipeline: Option<CometPipeline>,
    backbuffer_rtv: Option<ID3D11RenderTargetView>,
    rtv_swap_chain_ptr: usize,
    pipeline_failed: bool,
}

impl ToastCometRenderer {
    pub fn new() -> Self {
        Self {
            d3d_ctx: None,
            pipeline: None,
            backbuffer_rtv: None,
            rtv_swap_chain_ptr: 0,
            pipeline_failed: false,
        }
    }

    pub fn release_swap_chain_target(&mut self) {
        self.backbuffer_rtv = None;
        self.rtv_swap_chain_ptr = 0;
    }

    fn ensure_context(&mut self, gpu: &GpuContext) -> Option<ID3D11DeviceContext> {
        if self.d3d_ctx.is_none() {
            self.d3d_ctx = unsafe { gpu.d3d_device.GetImmediateContext().ok() };
        }
        self.d3d_ctx.clone()
    }

    fn ensure_pipeline(&mut self, gpu: &GpuContext) -> bool {
        if self.pipeline.is_some() {
            return true;
        }
        if self.pipeline_failed {
            return false;
        }
        let dev = &gpu.d3d_device;
        unsafe {
            let mut vs: Option<ID3D11VertexShader> = None;
            let mut ps: Option<ID3D11PixelShader> = None;
            if dev
                .CreateVertexShader(VS_BYTECODE, None, Some(&mut vs))
                .is_err()
                || dev
                    .CreatePixelShader(PS_BYTECODE, None, Some(&mut ps))
                    .is_err()
            {
                self.pipeline_failed = true;
                return false;
            }
            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: size_of::<CometConstants>() as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            let mut cbuffer: Option<ID3D11Buffer> = None;
            if dev
                .CreateBuffer(&cb_desc, None, Some(&mut cbuffer))
                .is_err()
            {
                self.pipeline_failed = true;
                return false;
            }
            let rast_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                ScissorEnable: true.into(),
                DepthClipEnable: true.into(),
                ..Default::default()
            };
            let mut rasterizer: Option<ID3D11RasterizerState> = None;
            if dev
                .CreateRasterizerState(&rast_desc, Some(&mut rasterizer))
                .is_err()
            {
                self.pipeline_failed = true;
                return false;
            }
            // Premultiplied alpha SOURCE_OVER blending on top of existing SwapChain pixels.
            let mut blend_desc = D3D11_BLEND_DESC::default();
            blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let mut blend: Option<ID3D11BlendState> = None;
            if dev.CreateBlendState(&blend_desc, Some(&mut blend)).is_err() {
                self.pipeline_failed = true;
                return false;
            }
            self.pipeline = Some(CometPipeline {
                vs: vs.unwrap(),
                ps: ps.unwrap(),
                cbuffer: cbuffer.unwrap(),
                rasterizer: rasterizer.unwrap(),
                blend: blend.unwrap(),
                last_cb: None,
            });
            true
        }
    }

    fn ensure_backbuffer_rtv(
        &mut self,
        gpu: &GpuContext,
        swap_chain: &IDXGISwapChain1,
    ) -> Option<ID3D11RenderTargetView> {
        let ptr = swap_chain.as_raw() as usize;
        if self.backbuffer_rtv.is_some() && self.rtv_swap_chain_ptr == ptr {
            return self.backbuffer_rtv.clone();
        }
        unsafe {
            let back: ID3D11Texture2D = swap_chain.GetBuffer(0).ok()?;
            let mut rtv: Option<ID3D11RenderTargetView> = None;
            gpu.d3d_device
                .CreateRenderTargetView(&back, None, Some(&mut rtv))
                .ok()?;
            self.backbuffer_rtv = rtv;
            self.rtv_swap_chain_ptr = ptr;
            self.backbuffer_rtv.clone()
        }
    }

    /// Blends the outer Toast comet border directly onto the SwapChain back buffer
    /// AFTER Direct2D finishes `EndDraw()`.
    #[allow(clippy::too_many_arguments)]
    pub fn render_to_swap_chain(
        &mut self,
        gpu: &GpuContext,
        swap_chain: &IDXGISwapChain1,
        canvas_w_px: u32,
        canvas_h_px: u32,
        dpi: f32,
        pill_dip: Rect,
        corner_r_dip: f32,
        progress: f32,
        is_dark: bool,
        elapsed_s: f32,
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
            canvas_w_px,
            canvas_h_px,
            dpi,
            pill_dip,
            corner_r_dip,
            progress,
            is_dark,
            elapsed_s,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_to_rtv(
        &mut self,
        gpu: &GpuContext,
        rtv: &ID3D11RenderTargetView,
        canvas_w_px: u32,
        canvas_h_px: u32,
        dpi: f32,
        pill_dip: Rect,
        corner_r_dip: f32,
        progress: f32,
        is_dark: bool,
        elapsed_s: f32,
    ) -> bool {
        let t = progress.clamp(0.0, 1.0);
        let fade_in = smoothstep(0.0, 0.07, t);
        let fade_out = 1.0 - smoothstep(0.88, 1.0, t);
        let env = fade_in * fade_out;
        if env <= 0.002 || pill_dip.w < 24.0 || pill_dip.h < 16.0 {
            return false;
        }
        if !self.ensure_pipeline(gpu) {
            return false;
        }
        let Some(ctx) = self.ensure_context(gpu) else {
            return false;
        };
        let Some(pipe) = self.pipeline.as_mut() else {
            return false;
        };

        let scale = (dpi / 96.0).max(0.5);
        let pill_x = pill_dip.x * scale;
        let pill_y = pill_dip.y * scale;
        let pill_w = (pill_dip.w * scale).max(2.0);
        let pill_h = (pill_dip.h * scale).max(2.0);
        let half_w = pill_w * 0.5;
        let half_h = pill_h * 0.5;
        let corner_r = (corner_r_dip * scale).min(half_w).min(half_h).max(0.0);

        // Orbit strictly OUTSIDE the pill boundary with a clean 1.9dp gap
        let gap_px = 1.9 * scale;
        let (head_u, speed_norm) = cubic_bezier_single_hump(t);
        let tail_frac = 0.34 * smoothstep(0.0, 0.14, t) * (1.0 + 0.18 * speed_norm);
        let (hx_rel, hy_rel) = sample_rrect_rel_cw(half_w + gap_px, half_h + gap_px, corner_r + gap_px, head_u);

        let constants = CometConstants {
            viewport: [
                canvas_w_px as f32,
                canvas_h_px as f32,
                1.0 / (canvas_w_px as f32),
                1.0 / (canvas_h_px as f32),
            ],
            pill_rect: [pill_x + half_w, pill_y + half_h, half_w, half_h],
            shape_params: [corner_r, scale, gap_px, env],
            comet_params: [head_u, tail_frac, speed_norm, if is_dark { 1.0 } else { 0.0 }],
            head_pos: [hx_rel, hy_rel, t, elapsed_s],
        };

        let margin_px = (COMET_OUTER_MARGIN_DIP * scale).ceil() as i32;
        let sc_left = (pill_x.floor() as i32 - margin_px).clamp(0, canvas_w_px as i32);
        let sc_top = (pill_y.floor() as i32 - margin_px).clamp(0, canvas_h_px as i32);
        let sc_right = ((pill_x + pill_w).ceil() as i32 + margin_px).clamp(sc_left, canvas_w_px as i32);
        let sc_bottom = ((pill_y + pill_h).ceil() as i32 + margin_px).clamp(sc_top, canvas_h_px as i32);
        if sc_right <= sc_left || sc_bottom <= sc_top {
            return false;
        }

        unsafe {
            if pipe.last_cb != Some(constants) {
                ctx.UpdateSubresource(
                    &pipe.cbuffer,
                    0,
                    None,
                    (&constants as *const CometConstants).cast::<c_void>(),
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
            ctx.Draw(3, 0);
            ctx.OMSetRenderTargets(None, None);
            true
        }
    }
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Evaluates a single-hump speed cubic-bezier `cubic-bezier(0.65, 0.0, 0.35, 1.0)`:
/// returns `(position_0_to_1, normalized_speed_0_to_1)` where speed eases in from 0,
/// reaches a single peak at `t = 0.5`, and eases out smoothly back to 0.
pub fn cubic_bezier_single_hump(t: f32) -> (f32, f32) {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.0 {
        return (0.0, 0.0);
    }
    if t >= 1.0 {
        return (1.0, 0.0);
    }
    const X1: f32 = 0.65;
    const X2: f32 = 0.35;
    let mut u = t;
    for _ in 0..6 {
        let inv = 1.0 - u;
        let x = 3.0 * inv * inv * u * X1 + 3.0 * inv * u * u * X2 + u * u * u;
        let dx = 3.0 * inv * inv * X1
            + 6.0 * inv * u * (X2 - X1)
            + 3.0 * u * u * (1.0 - X2);
        if dx.abs() < 1e-5 {
            break;
        }
        u = (u - (x - t) / dx).clamp(0.0, 1.0);
    }
    let inv = 1.0 - u;
    let y = 3.0 * inv * u * u + u * u * u;
    let dx = (3.0 * inv * inv * X1
        + 6.0 * inv * u * (X2 - X1)
        + 3.0 * u * u * (1.0 - X2))
        .max(1e-4);
    let dy = 6.0 * inv * u;
    let speed_norm = (dy / dx / 2.4).clamp(0.0, 1.0);
    (y.clamp(0.0, 1.0), speed_norm)
}

/// Samples a center-relative point along a rounded rectangle clockwise starting at top-center `(0, -half_h)`.
pub fn sample_rrect_rel_cw(half_w: f32, half_h: f32, radius: f32, frac: f32) -> (f32, f32) {
    let r = radius.min(half_w).min(half_h).max(0.0);
    let hx = (half_w - r).max(0.0);
    let hy = (half_h - r).max(0.0);
    let arc = std::f32::consts::FRAC_PI_2 * r;
    let perim = (4.0 * hx + 4.0 * hy + 4.0 * arc).max(1e-3);
    let mut d = frac.rem_euclid(1.0) * perim;

    if d <= hx {
        return (d, -half_h);
    }
    d -= hx;

    if d <= arc && r > 0.0 {
        let ang = -std::f32::consts::FRAC_PI_2 + (d / r);
        return (hx + r * ang.cos(), -hy + r * ang.sin());
    }
    d -= arc;

    if d <= 2.0 * hy {
        return (half_w, -hy + d);
    }
    d -= 2.0 * hy;

    if d <= arc && r > 0.0 {
        let ang = d / r;
        return (hx + r * ang.cos(), hy + r * ang.sin());
    }
    d -= arc;

    if d <= 2.0 * hx {
        return (hx - d, half_h);
    }
    d -= 2.0 * hx;

    if d <= arc && r > 0.0 {
        let ang = std::f32::consts::FRAC_PI_2 + (d / r);
        return (-hx + r * ang.cos(), hy + r * ang.sin());
    }
    d -= arc;

    if d <= 2.0 * hy {
        return (-half_w, hy - d);
    }
    d -= 2.0 * hy;

    if d <= arc && r > 0.0 {
        let ang = std::f32::consts::PI + (d / r);
        return (-hx + r * ang.cos(), -hy + r * ang.sin());
    }
    d -= arc;

    ((-hx + d).min(0.0), -half_h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE,
        D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

    #[test]
    fn comet_bezier_is_single_hump_and_starts_top_center_clockwise() {
        let (p0, v0) = cubic_bezier_single_hump(0.0);
        let (p_mid, v_mid) = cubic_bezier_single_hump(0.5);
        let (p1, v1) = cubic_bezier_single_hump(1.0);
        assert!(p0.abs() < 1e-4);
        assert!((p_mid - 0.5).abs() < 1e-3);
        assert!((p1 - 1.0).abs() < 1e-4);
        assert!(v_mid > v0 + 0.5 && v_mid > v1 + 0.5);
        let (_, v_q1) = cubic_bezier_single_hump(0.25);
        let (_, v_q3) = cubic_bezier_single_hump(0.75);
        assert!(v_mid > v_q1 && v_mid > v_q3);

        let start = sample_rrect_rel_cw(100.0, 20.0, 18.0, 0.0);
        assert!(start.0.abs() < 0.1 && (start.1 + 20.0).abs() < 0.1);
        let step1 = sample_rrect_rel_cw(100.0, 20.0, 18.0, 0.05);
        assert!(step1.0 > start.0);
        let half = sample_rrect_rel_cw(100.0, 20.0, 18.0, 0.5);
        assert!(half.0.abs() < 0.5 && (half.1 - 20.0).abs() < 0.5);
    }

    #[test]
    fn toast_comet_shader_renders_strictly_outside_pill_with_tapered_tail() {
        let gpu = GpuContext::new().expect("gpu");
        let w = 400u32;
        let h = 140u32;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let mut rt_tex: Option<ID3D11Texture2D> = None;
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        let mut staging: Option<ID3D11Texture2D> = None;
        unsafe {
            gpu.d3d_device.CreateTexture2D(&desc, None, Some(&mut rt_tex)).unwrap();
            let rt_tex = rt_tex.unwrap();
            gpu.d3d_device.CreateRenderTargetView(&rt_tex, None, Some(&mut rtv)).unwrap();
            let rtv = rtv.unwrap();
            let ctx = gpu.d3d_device.GetImmediateContext().unwrap();
            ctx.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 0.0]);

            let mut comet = ToastCometRenderer::new();
            let pill = Rect { x: 60.0, y: 40.0, w: 280.0, h: 54.0 };
            assert!(comet.render_to_rtv(&gpu, &rtv, w, h, 96.0, pill, 27.0, 0.45, true, 2.2));

            let mut st_desc = desc;
            st_desc.Usage = D3D11_USAGE_STAGING;
            st_desc.BindFlags = 0;
            st_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            gpu.d3d_device.CreateTexture2D(&st_desc, None, Some(&mut staging)).unwrap();
            let staging = staging.unwrap();
            ctx.CopyResource(&staging, &rt_tex);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).unwrap();
            let pitch = mapped.RowPitch as usize;
            let bytes = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * h as usize);
            let px = |x: u32, y: u32| -> [u8; 4] {
                let off = y as usize * pitch + x as usize * 4;
                [bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]
            };

            // 1. Deep inside the Toast pill MUST be 100% transparent (alpha == 0)
            let center_px = px(200, 67);
            assert_eq!(center_px[3], 0, "interior of Toast pill must remain untouched");
            let near_inner_edge = px(200, 44);
            assert_eq!(near_inner_edge[3], 0, "inner rim of Toast pill must remain untouched");

            // 2. At the comet head strictly outside the pill, alpha & luminance MUST be bright!
            let (head_u, _) = cubic_bezier_single_hump(0.45);
            let (hx, hy) = sample_rrect_rel_cw(140.0 + 1.9, 27.0 + 1.9, 27.0 + 1.9, head_u);
            let head_px = px((200.0 + hx).round() as u32, (67.0 + hy).round() as u32);
            assert!(head_px[3] > 210, "comet head outside pill should be bright, got {:?}", head_px);

            // 3. Behind the head (mid-tail) should be visible but dimmer than head
            let (tx, ty) = sample_rrect_rel_cw(140.0 + 1.9, 27.0 + 1.9, 27.0 + 1.9, head_u - 0.14);
            let tail_px = px((200.0 + tx).round() as u32, (67.0 + ty).round() as u32);
            assert!(tail_px[3] > 30 && tail_px[3] < head_px[3], "tail should glow and taper, got {:?} vs head {:?}", tail_px, head_px);

            ctx.Unmap(&staging, 0);
        }
    }
}
