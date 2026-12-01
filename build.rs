use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=assets/wacisland.svg");

    let ico_path = Path::new("assets/wacisland.ico");
    if let Some(parent) = ico_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    generate_ico(ico_path).expect("failed to generate assets/wacisland.ico");

    embed_resource::compile("app.rc", embed_resource::NONE)
        .manifest_optional()
        .expect("failed to compile Windows resources");
}

fn generate_ico(path: &Path) -> std::io::Result<()> {
    let sizes: &[u32] = &[16, 24, 32, 48, 64, 128, 256];
    let mut png_blobs: Vec<(u32, Vec<u8>)> = Vec::with_capacity(sizes.len());

    for &size in sizes {
        let rgba = render_icon_rgba(size);
        let mut buf = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut buf, size, size);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().expect("png header");
            writer.write_image_data(&rgba).expect("png data");
        }
        png_blobs.push((size, buf));
    }

    let mut file = File::create(path)?;
    // ICONDIR header: reserved(2), type=1(2), count(2)
    file.write_all(&0u16.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?;
    file.write_all(&(png_blobs.len() as u16).to_le_bytes())?;

    let mut offset: u32 = 6 + (png_blobs.len() as u32) * 16;
    for &(size, ref blob) in &png_blobs {
        let dim: u8 = if size >= 256 { 0 } else { size as u8 };
        file.write_all(&[dim, dim, 0, 0])?; // w, h, color_count, reserved
        file.write_all(&1u16.to_le_bytes())?; // planes
        file.write_all(&32u16.to_le_bytes())?; // bpp
        file.write_all(&(blob.len() as u32).to_le_bytes())?;
        file.write_all(&offset.to_le_bytes())?;
        offset += blob.len() as u32;
    }

    for (_, blob) in &png_blobs {
        file.write_all(blob)?;
    }
    Ok(())
}

#[inline]
fn clamp01(x: f32) -> f32 {
    x.clamp(0.0, 1.0)
}

#[inline]
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = clamp01((x - e0) / (e1 - e0));
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn sd_rounded_box(px: f32, py: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let dx = (px - cx).abs() - (hw - r);
    let dy = (py - cy).abs() - (hh - r);
    let out = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
    let inn = dx.max(dy).min(0.0);
    out + inn - r
}

#[inline]
fn blend(dst: [f32; 4], src: [f32; 4]) -> [f32; 4] {
    let sa = src[3];
    let da = dst[3];
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 1e-6 {
        return [0.0; 4];
    }
    let inv = 1.0 - sa;
    [
        (src[0] * sa + dst[0] * da * inv) / out_a,
        (src[1] * sa + dst[1] * da * inv) / out_a,
        (src[2] * sa + dst[2] * da * inv) / out_a,
        out_a,
    ]
}

fn sample_icon(u: f32, v: f32, px_size: f32) -> [f32; 4] {
    let x = u * 256.0;
    let y = v * 256.0;
    let aa = (256.0 / px_size).max(1.0);

    // Outer squircle background
    let d_bg = sd_rounded_box(x, y, 128.0, 128.0, 114.0, 114.0, 54.0);
    let bg_mask = 1.0 - smoothstep(-aa * 0.7, aa * 0.7, d_bg);
    if bg_mask <= 0.001 {
        return [0.0; 4];
    }

    let diag = clamp01((u + v) * 0.5);
    let mut r = 0.043 + 0.032 * (1.0 - (diag - 0.5).abs() * 2.0);
    let mut g = 0.063 + 0.048 * (1.0 - (diag - 0.5).abs() * 2.0);
    let mut b = 0.125 + 0.085 * (1.0 - (diag - 0.5).abs() * 2.0);

    // Soft cyan-indigo top-left ambient nebula
    let d1 = ((u - 0.28).powi(2) + (v - 0.24).powi(2)).sqrt();
    let n1 = (1.0 - smoothstep(0.0, 0.68, d1)).powf(1.6) * 0.52;
    r += 0.22 * n1;
    g += 0.74 * n1;
    b += 0.97 * n1;

    // Soft violet bottom-right nebula
    let d2 = ((u - 0.76).powi(2) + (v - 0.74).powi(2)).sqrt();
    let n2 = (1.0 - smoothstep(0.0, 0.62, d2)).powf(1.6) * 0.45;
    r += 0.66 * n2;
    g += 0.33 * n2;
    b += 0.97 * n2;

    let mut col = [clamp01(r), clamp01(g), clamp01(b), bg_mask];

    // Outer glass rim highlight
    let rim_w = 3.2;
    let d_rim = (d_bg + 2.0).abs() - rim_w * 0.5;
    let rim_mask = (1.0 - smoothstep(-aa * 0.6, aa * 0.6, d_rim)) * bg_mask;
    if rim_mask > 0.001 {
        let top_left = clamp01(1.15 - (u + v) * 0.72);
        let bot_right = clamp01((u + v) * 0.72 - 0.55);
        let rim_a = (0.14 + 0.46 * top_left + 0.28 * bot_right) * rim_mask;
        let rr = 0.78 + 0.22 * top_left;
        let rg = 0.85 + 0.15 * top_left - 0.25 * bot_right;
        let rb = 1.0;
        col = blend(col, [rr, rg, rb, rim_a]);
    }

    // Center Floating Liquid Glass Island Pill
    let d_pill = sd_rounded_box(x, y, 128.0, 128.0, 90.0, 40.0, 40.0);

    // Subtle dark outer drop shadow beneath pill
    let d_shadow = sd_rounded_box(x, y - 5.0, 128.0, 128.0, 92.0, 42.0, 42.0);
    let shadow_a = (1.0 - smoothstep(-4.0, 16.0, d_shadow)) * 0.48 * bg_mask;
    col = blend(col, [0.0, 0.0, 0.02, shadow_a]);

    let pill_mask = 1.0 - smoothstep(-aa * 0.7, aa * 0.7, d_pill);
    if pill_mask > 0.001 {
        let pv = clamp01((y - 88.0) / 80.0);
        let pr = 0.03 + 0.08 * (1.0 - pv);
        let pg = 0.045 + 0.10 * (1.0 - pv);
        let pb = 0.09 + 0.14 * (1.0 - pv);
        col = blend(col, [pr, pg, pb, 0.94 * pill_mask]);

        // Top inner specular meniscus
        let d_sheen = sd_rounded_box(x, y, 128.0, 96.0, 52.0, 1.5, 1.5);
        let sheen_a = (1.0 - smoothstep(-aa, aa * 1.4, d_sheen)) * 0.34 * pill_mask;
        col = blend(col, [1.0, 1.0, 1.0, sheen_a]);
    }

    // Pill liquid glass rim
    let d_pill_rim = (d_pill + 1.4).abs() - 1.7;
    let pill_rim_mask = 1.0 - smoothstep(-aa * 0.6, aa * 0.6, d_pill_rim);
    if pill_rim_mask > 0.001 {
        let tl = clamp01(1.1 - ((x - 38.0) / 180.0 + (y - 88.0) / 80.0) * 0.55);
        let alpha = (0.28 + 0.56 * tl) * pill_rim_mask;
        col = blend(col, [0.82 + 0.18 * tl, 0.91 + 0.09 * tl, 1.0, alpha]);
    }

    // Left vibrant album orb
    let d_orb = ((x - 80.0).powi(2) + (y - 128.0).powi(2)).sqrt() - 22.0;
    let orb_mask = 1.0 - smoothstep(-aa * 0.7, aa * 0.7, d_orb);
    if orb_mask > 0.001 {
        let t = clamp01(((x - 58.0) + (y - 106.0)) / 88.0);
        let or = 0.22 + 0.71 * t;
        let og = 0.74 - 0.44 * t;
        let ob = 0.97 - 0.37 * t;
        col = blend(col, [or, og, ob, orb_mask]);

        // Specular highlight dot inside orb
        let d_hi = ((x - 73.0).powi(2) + (y - 121.0).powi(2)).sqrt() - 7.5;
        let hi_a = (1.0 - smoothstep(-2.0, 4.0, d_hi)) * 0.40 * orb_mask;
        col = blend(col, [1.0, 1.0, 1.0, hi_a]);
    }

    // 4 Audio Spectrum Bars on the right
    let bars: &[(f32, f32, [f32; 3])] = &[
        (134.5, 11.0, [0.22, 0.74, 0.97]),
        (149.5, 22.0, [0.51, 0.55, 0.97]),
        (164.5, 16.5, [0.75, 0.52, 0.99]),
        (179.5, 9.0, [0.96, 0.45, 0.71]),
    ];
    for &(bx, half_h, rgb) in bars {
        let d_bar = sd_rounded_box(x, y, bx, 128.0, 4.8, half_h, 4.8);
        let bar_mask = 1.0 - smoothstep(-aa * 0.7, aa * 0.7, d_bar);
        if bar_mask > 0.001 {
            col = blend(col, [rgb[0], rgb[1], rgb[2], bar_mask]);
        }
    }

    col
}

fn render_icon_rgba(size: u32) -> Vec<u8> {
    let mut out = vec![0u8; (size * size * 4) as usize];
    let samples = if size <= 48 { 4 } else { 2 };
    let inv_s = 1.0 / (samples as f32);
    let inv_n = 1.0 / ((samples * samples) as f32);

    for py in 0..size {
        for px in 0..size {
            let mut acc = [0.0f32; 4];
            for sy in 0..samples {
                for sx in 0..samples {
                    let u = (px as f32 + (sx as f32 + 0.5) * inv_s) / (size as f32);
                    let v = (py as f32 + (sy as f32 + 0.5) * inv_s) / (size as f32);
                    let c = sample_icon(u, v, size as f32);
                    // Premultiplied accumulation for clean alpha AA
                    acc[0] += c[0] * c[3];
                    acc[1] += c[1] * c[3];
                    acc[2] += c[2] * c[3];
                    acc[3] += c[3];
                }
            }
            let a = acc[3] * inv_n;
            let (r, g, b) = if a > 1e-6 {
                (acc[0] * inv_n / a, acc[1] * inv_n / a, acc[2] * inv_n / a)
            } else {
                (0.0, 0.0, 0.0)
            };
            let idx = ((py * size + px) * 4) as usize;
            out[idx] = (clamp01(r) * 255.0).round() as u8;
            out[idx + 1] = (clamp01(g) * 255.0).round() as u8;
            out[idx + 2] = (clamp01(b) * 255.0).round() as u8;
            out[idx + 3] = (clamp01(a) * 255.0).round() as u8;
        }
    }
    out
}
