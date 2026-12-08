pub mod agent;
pub mod expression;
pub mod motion;
pub mod render;
pub mod rig;

pub use motion::{
    XiaoyuChatWave, XiaoyuController, XiaoyuFrame, XIAOYU_COMPACT_H, XIAOYU_COMPACT_REST_W,
    XIAOYU_EXPANDED_H,
};
pub use render::XiaoyuRenderer;

#[cfg(test)]
mod perf_bench {
    use super::*;
    use crate::xiaoyu::motion::XIAOYU_COMPACT_UNIT_DIP;
    use std::time::Instant;
    use windows::Win32::Graphics::Direct2D::Common::{D2D_POINT_2F, D2D_RECT_F};
    use windows::Win32::Graphics::Direct2D::{
        D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ELLIPSE, D2D1_ROUNDED_RECT,
        D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
    };
    use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
    use windows::Win32::System::Threading::GetCurrentProcess;

    use crate::gfx::{get_process_memory_mb, rgba, GpuContext};
    use crate::xiaoyu::motion::{EnterStyle, ExitStyle};

    #[test]
    #[ignore = "hardware GPU memory and frame-time benchmark for Xiaoyu Assistant"]
    fn benchmark_xiaoyu_gpu_memory_and_frame_time() {
        let gpu = GpuContext::new().expect("GpuContext::new");
        let dc = gpu.create_device_context(96.0).expect("create_device_context");
        let d3d_ctx = unsafe { gpu.d3d_device.GetImmediateContext().expect("d3d ctx") };
        let target = gpu
            .create_offscreen_bitmap(&dc, 680, 224, 96.0)
            .expect("create_offscreen_bitmap");
        let brush = unsafe {
            dc.SetTarget(&target);
            dc.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 1.0), None)
                .expect("CreateSolidColorBrush")
        };

        let log_mem = |tag: &str| {
            let (ws, priv_mb) = get_process_memory_mb();
            println!("{tag:<28} WS={ws:6.2} MB | Priv={priv_mb:6.2} MB");
            (ws, priv_mb)
        };

        println!("=== XIAOYU MEMORY BREAKDOWN ({}) ===", gpu.gpu_name);
        log_mem("0. After GpuContext+DC:");

        // Phase A: 600 baseline pill frames (NO Xiaoyu) with Flush every 4 frames
        for i in 0..600 {
            unsafe {
                dc.BeginDraw();
                dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
                brush.SetColor(&rgba(0.055, 0.055, 0.065, 1.0));
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: 280.0, top: 10.0, right: 400.0, bottom: 38.0 },
                        radiusX: 14.0,
                        radiusY: 14.0,
                    },
                    &brush,
                );
                brush.SetColor(&rgba(0.95, 0.95, 0.96, 1.0));
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: 340.0 + (i % 10) as f32, y: 24.0 },
                        radiusX: 4.0,
                        radiusY: 4.0,
                    },
                    &brush,
                );
                let _ = dc.EndDraw(None, None);
                if i % 4 == 3 {
                    d3d_ctx.Flush();
                }
            }
        }
        let (base_ws, base_priv) = log_mem("1. After 600 baseline pill:");

        // Phase B: Build Xiaoyu meshes + draw 1 frame
        let mut ctrl = XiaoyuController::new(20261204);
        let mut renderer = XiaoyuRenderer::new();
        ctrl.start_enter_with_style(EnterStyle::JumpScare, XIAOYU_COMPACT_REST_W);
        ctrl.tick(1.0 / 60.0, XIAOYU_COMPACT_REST_W, 10, 15, false);
        let f0 = ctrl.frame_for_stage(340.0, 24.0, XIAOYU_COMPACT_UNIT_DIP, 1.0);
        unsafe {
            dc.BeginDraw();
            dc.Clear(Some(&rgba(0.055, 0.055, 0.065, 1.0)));
            renderer.draw(&dc, &brush, &f0, true, 1.0);
            let _ = dc.EndDraw(None, None);
            d3d_ctx.Flush();
        }
        log_mem("2. After 1st Xiaoyu frame:");

        // Phase C: 1800 Xiaoyu frames with realistic pacing Flush
        let mut frame_us = Vec::with_capacity(1800);
        for i in 0..1800 {
            if i == 600 {
                ctrl.start_exit_with_style(ExitStyle::LeapOut { to_right: true });
            } else if i == 660 {
                ctrl.start_enter_with_style(EnterStyle::SneakCrawl, XIAOYU_COMPACT_REST_W);
            } else if i == 1200 {
                ctrl.start_exit_with_style(ExitStyle::SneakOut);
            } else if i == 1260 {
                ctrl.start_enter_with_style(
                    EnterStyle::SlidePeek { from_left: true },
                    XIAOYU_COMPACT_REST_W,
                );
            }
            let t0 = Instant::now();
            ctrl.tick(1.0 / 60.0, XIAOYU_COMPACT_REST_W, ((i / 100) % 24) as u16, 15, false);
            let frame = ctrl.frame_for_stage(340.0, 24.0, XIAOYU_COMPACT_UNIT_DIP, 1.0);
            let is_dark = (i / 300) % 2 == 0;
            unsafe {
                dc.BeginDraw();
                dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                dc.Clear(Some(&rgba(0.055, 0.055, 0.065, 1.0)));
                renderer.draw(&dc, &brush, &frame, is_dark, 1.0);
                let _ = dc.EndDraw(None, None);
                d3d_ctx.Flush();
            }
            frame_us.push(t0.elapsed().as_secs_f64() * 1_000_000.0);
            // Let GPU retire completed command buffers like real 60 FPS VSync pacing
            if i % 30 == 29 {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            if i == 299 {
                log_mem("2b. After  300 Xiaoyu frames:");
            } else if i == 899 {
                log_mem("2c. After  900 Xiaoyu frames:");
            }
        }
        let (end_ws, end_priv) = log_mem("3. After 1800 Xiaoyu frames:");

        renderer.clear();
        gpu.trim_gpu_memory();
        unsafe {
            let _ = EmptyWorkingSet(GetCurrentProcess());
        }
        log_mem("4. After clear+Trim+EWS:");

        frame_us.sort_by(|a, b| a.total_cmp(b));
        let avg_us = frame_us.iter().sum::<f64>() / frame_us.len() as f64;
        let p50_us = frame_us[frame_us.len() / 2];
        let p95_us = frame_us[(frame_us.len() * 95) / 100];
        let delta_ws = end_ws - base_ws;
        let delta_priv = end_priv - base_priv;
        println!("Delta vs baseline pill:      WS={delta_ws:+.3} MB | Priv={delta_priv:+.3} MB");
        println!("Tick+Draw+Flush Latency:     avg={avg_us:.1} us | p50={p50_us:.1} us | p95={p95_us:.1} us");
        assert!(
            delta_ws < 3.0 && delta_priv < 3.0,
            "Xiaoyu memory delta exceeded 3.0 MB redline: WS={delta_ws:+.2} MB, Priv={delta_priv:+.2} MB"
        );
        assert!(avg_us < 500.0, "Frame latency too high: {avg_us:.1} us");
    }
}
