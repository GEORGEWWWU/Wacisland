// Wacisland Liquid Glass D3D11 Shader (SM 5.0)
//
// Optical SDF, squircle bevel slope, Snell refraction, dispersion, and specular rim
// lighting are ported from liquid-rust 0.2.6 (https://github.com/al1h3n/liquid-rust),
// Copyright (c) 2026 al1h3n, dual-licensed under MIT OR Apache-2.0.
//
// Streamlined for Wacisland's ultra-low-memory D3D11 + Direct2D composition pipeline:
// - Single pass directly into the SwapChain back buffer (zero intermediate render target)
// - Zero blur pyramid (reads cropped B8G8R8A8_UNORM sRGB or HDR R16G16B16A16_FLOAT scRGB desktop texture directly)
// - Crisp inner-edge Snell refraction + subtle chromatic dispersion + light clear glass tone
//   + dual-sided vibrant specular highlight & inner rim light.

cbuffer GlassParams : register(b0) {
    float4 viewport;      // (canvas_w_px, canvas_h_px, 1/canvas_w_px, 1/canvas_h_px)
    float4 pill_rect;     // (center_x_px, center_y_px, half_w_px, half_h_px)
    float4 shape_params;  // (corner_r_px, depth_px, scale_pt, corner_exponent)
    float4 optics;        // (refraction, dispersion, has_backdrop, is_dark)
    float4 lighting;      // (bg_overlay_alpha, specular_strength, rim_strength, hairline_strength)
    float4 light_offset;  // (magnification, hdr_inv_sdr_white, canvas_to_bg_x_px, canvas_to_bg_y_px)
    float4 bg_metrics;    // (1/bg_tex_w, 1/bg_tex_h, bg_valid_w_px, bg_valid_h_px)
    float4 aux_rect;      // (aux_cx_px, aux_cy_px, aux_hw_px, aux_hh_px)
    float4 aux_params;    // (aux_r_px, aux_corner_n, bridge_k_px, has_aux)
};

Texture2D<float4> bg_tex : register(t0);
SamplerState bg_samp : register(s0);

static const float ETA = 1.56;
static const float KIT_OFFSET = 40.0;

float4 vs_glass(uint vi : SV_VertexID) : SV_Position {
    float2 uv = float2((vi << 1) & 2, vi & 2);
    return float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
}

// ---------------------------------------------------------------- distance field (liquid-rust)

float3 sdg_rrect(float2 p, float2 half_sz, float r, float n, float soft) {
    float2 sg = float2(p.x >= 0.0 ? 1.0 : -1.0, p.y >= 0.0 ? 1.0 : -1.0);
    float2 w = abs(p) - (half_sz - float2(r, r));
    float g = max(w.x, w.y);
    if (g > 0.0) {
        float2 q = max(w, float2(1e-7, 1e-7));
        if (n <= 2.001) {
            float l = length(q);
            return float3(l - r, sg * q / l);
        }
        float l = pow(pow(q.x, n) + pow(q.y, n), 1.0 / n);
        float2 grad = pow(q / l, float2(n - 1.0, n - 1.0));
        float gl = length(grad);
        return float3((l - r) / gl, sg * grad / gl);
    }
    float2 e = exp((w - float2(g, g)) / max(soft, 1e-3));
    return float3(g - r, sg * normalize(e));
}

// 解析梯度二次多项式 smooth-min，保证双胶囊与液桥交界处 C1 连续法线。
float3 smin_grad(float3 a, float3 b, float k) {
    if (k <= 0.001) {
        return (a.x < b.x) ? a : b;
    }
    float h = max(k - abs(a.x - b.x), 0.0) / k;
    float s = 0.25 * h * h * k;
    float w = 0.5 * h;
    if (a.x < b.x) {
        return float3(a.x - s, lerp(a.yz, b.yz, w));
    }
    return float3(b.x - s, lerp(b.yz, a.yz, w));
}

// 同步返回 (d1, d2) 供主/附透镜焦点插值复用，避免重复计算 sdg_rrect。
float3 sdg_combined_ex(float2 p, float soft, out float d1, out float d2) {
    float3 dg1 = sdg_rrect(p - pill_rect.xy, pill_rect.zw, shape_params.x, shape_params.w, soft);
    d1 = dg1.x;
    d2 = 1e6;
    if (aux_params.w <= 0.5) {
        return dg1;
    }
    float3 dg2 = sdg_rrect(p - aux_rect.xy, aux_rect.zw, aux_params.x, aux_params.y, soft);
    d2 = dg2.x;
    return smin_grad(dg1, dg2, aux_params.z);
}

float3 sdg_combined(float2 p, float soft) {
    float d1, d2;
    return sdg_combined_ex(p, soft, d1, d2);
}

// ---------------------------------------------------------------- maths helpers (liquid-rust)

float erf_approx(float x) {
    float c = clamp(x, -4.0, 4.0);
    return tanh(c * (1.1283792 + 0.1003 * c * c));
}

float phi(float x, float sigma) {
    return 0.5 + 0.5 * erf_approx(x / (max(sigma, 1e-3) * 1.4142135));
}

float coverage(float d) {
    return saturate(0.5 - d);
}

float blend_lum(float3 c) {
    return dot(c, float3(0.3, 0.59, 0.11));
}

// Squircle bevel h(t) = (1 - (1 - t)^4)^(1/4): Apple's soft flat-to-curve profile.
float bevel_slope(float t) {
    float u = 1.0 - t;
    float u3 = u * u * u;
    return u3 * pow(max(1.0 - u3 * u, 1e-5), -0.75);
}

// Lateral travel (in units of glass thickness) of a vertical ray refracted by a
// surface tilted by atan(slope). Uses atan to avoid asin(>1) NaN at steep edges.
float refract_offset(float slope, float eta) {
    float theta = atan(slope);
    return tan(theta - asin(clamp(sin(theta) / eta, -1.0, 1.0)));
}

float inner_shadow_combined(
    float2 p,
    float soft,
    float2 offset,
    float grow,
    float sigma
) {
    float hole = sdg_combined(p - offset, soft).x - grow;
    return phi(hole, sigma);
}

float3 sample_bg(float2 canvas_px, float is_dark) {
    if (optics.z > 0.5) {
        float2 local_px = canvas_px + light_offset.zw;
        float2 clamped = clamp(local_px, float2(0.5, 0.5), max(bg_metrics.zw - float2(0.5, 0.5), float2(0.5, 0.5)));
        float2 uv = clamped * bg_metrics.xy;
        return bg_tex.SampleLevel(bg_samp, uv, 0.0).rgb;
    }
    // Graceful fallback if desktop duplication is temporarily unavailable.
    float vy = saturate(canvas_px.y * viewport.w);
    return (is_dark > 0.5)
        ? lerp(float3(0.06, 0.065, 0.08), float3(0.035, 0.04, 0.055), vy)
        : lerp(float3(0.95, 0.97, 1.00), float3(0.86, 0.90, 0.95), vy);
}

// ---------------------------------------------------------------- fragment

float4 fs_glass(float4 pos : SV_Position) : SV_Target {
    float2 p = pos.xy;
    float2 rel = p - pill_rect.xy;
    float2 half_sz = pill_rect.zw;
    float depth = max(shape_params.y, 1.0);
    float pt = max(shape_params.z, 0.5);
    float soft = depth * 0.35;

    float d1, d2;
    float3 dg = sdg_combined_ex(p, soft, d1, d2);
    float raw_glen = length(dg.yz);
    // 液桥鞍点处梯度可趋近于 0，对距离归一化设下限避免过渡帧 d 放大与法线闪噪。
    float d = dg.x / max(raw_glen, 0.25);
    float2 n = (raw_glen > 1e-3) ? (dg.yz / raw_glen) : float2(0.0, 1.0);
    float cov = coverage(d);
    if (cov <= 0.0001) {
        return float4(0.0, 0.0, 0.0, 0.0);
    }

    float refraction = optics.x;
    float dispersion = optics.y;
    float has_backdrop = optics.z;
    float is_dark = optics.w;

    // 1. Convex lens magnification + inner-edge bevel Snell refraction (+ subtle dispersion).
    // 附着展开时以联合外框统一质心作为单一透镜焦点，消除主条与卡片交界处的双折射折痕。
    float magnification = max(light_offset.x, 1.0);
    float2 focus_center = pill_rect.xy;
    if (aux_params.w > 0.5) {
        float2 p_min = min(pill_rect.xy - pill_rect.zw, aux_rect.xy - aux_rect.zw);
        float2 p_max = max(pill_rect.xy + pill_rect.zw, aux_rect.xy + aux_rect.zw);
        focus_center = 0.5 * (p_min + p_max);
    }
    float2 base_p = focus_center + (p - focus_center) / magnification;
    float t = saturate(-d / depth);
    float3 col;
    if (t < 1.0 && refraction > 0.0) {
        float slope = bevel_slope(t);
        float reach = refraction * depth;
        float disp = dispersion * 0.25;
        float off_g = reach * refract_offset(slope, ETA);
        if (disp > 0.0) {
            float off_r = reach * refract_offset(slope, ETA - disp);
            float off_b = reach * refract_offset(slope, ETA + disp);
            col = float3(
                sample_bg(base_p - n * off_r, is_dark).r,
                sample_bg(base_p - n * off_g, is_dark).g,
                sample_bg(base_p - n * off_b, is_dark).b
            );
        } else {
            col = sample_bg(base_p - n * off_g, is_dark);
        }
    } else {
        col = sample_bg(base_p, is_dark);
    }

    // HDR scRGB (linear, 1.0 = 80 nits): normalize once after dispersion merge, preserve hue
    // on true HDR highlights (> 1.0), then encode to sRGB for our SDR swap chain.
    if (light_offset.y > 0.0) {
        float3 lin = max(col, 0.0) * light_offset.y;
        lin /= max(max(lin.r, max(lin.g, lin.b)), 1.0);
        float3 lo = lin * 12.92;
        float3 hi = 1.055 * pow(max(lin, 1e-7), 1.0 / 2.4) - 0.055;
        col = saturate(lerp(hi, lo, step(lin, 0.0031308)));
    }

    // 2. Theme-matched ultra-low-opacity background overlay tint (user-adjustable).
    //    Dark theme uses an ultra-sheer dark obsidian overlay; light theme uses pure white.
    float3 g = col;
    float bg_overlay_alpha = saturate(lighting.x);
    if (bg_overlay_alpha > 0.0001) {
        float3 overlay_rgb = (is_dark > 0.5)
            ? float3(0.035, 0.038, 0.048)
            : float3(0.985, 0.990, 1.000);
        g = lerp(g, overlay_rgb, bg_overlay_alpha);
    }

    // 3. Authentic vertical glass specular highlight:
    //    Top edge catches the brightest specular reflection, bottom edge catches a softer
    //    secondary reflection, and left/right edges remain completely free of border glare.
    float spec_strength = max(lighting.y, 0.0);
    if (spec_strength > 0.0001) {
        float top_w = pow(max(-n.y, 0.0), 2.4);
        float bot_w = pow(max(n.y, 0.0), 2.4);
        float dir = top_w + bot_w * 0.42;

        if (dir > 0.0005) {
            float line_w = exp(d / (1.15 * pt));
            float lum_g = blend_lum(g);
            float3 vivid = float3(lum_g, lum_g, lum_g) + (g - float3(lum_g, lum_g, lum_g)) * 1.8;
            float3 highlight = saturate(lerp(vivid * 1.35 + float3(0.32, 0.34, 0.38), float3(1.0, 1.0, 1.0), 0.56));
            g = lerp(g, highlight, saturate(line_w * dir * spec_strength * 1.15));

            // 4. Dual-sided vertical inner bevel rim & crisp 1.25pt inner hairline (top brighter than bottom, zero on left/right).
            if (-d < 45.0 * pt) {
                float min_half = (aux_params.w > 0.5)
                    ? min(min(half_sz.x, half_sz.y), min(aux_rect.z, aux_rect.w))
                    : min(half_sz.x, half_sz.y);
                float o = min(KIT_OFFSET * pt, min_half * 1.6);
                float2 away = float2(0.0, o);
                if (lighting.z > 0.0) {
                    float rim_sigma = 4.2 * pt;
                    float rim_top = inner_shadow_combined(p, soft, away, o, rim_sigma) * top_w;
                    float rim_bot = inner_shadow_combined(p, soft, -away, o, rim_sigma) * bot_w * 0.40;
                    g += lighting.z * (rim_top + rim_bot);
                }
                if (lighting.w > 0.0) {
                    float2 h = float2(0.0, 1.25 * pt);
                    float line_top = inner_shadow_combined(p, soft, h, 0.0, 0.24 * pt) * top_w;
                    float line_bot = inner_shadow_combined(p, soft, -h, 0.0, 0.24 * pt) * bot_w * 0.40;
                    g += lighting.w * (line_top + line_bot);
                }
            }
        }
    }

    float fallback_a = max(0.38, bg_overlay_alpha);
    float out_a = cov * (has_backdrop > 0.5 ? 1.0 : fallback_a);
    float3 out_rgb = saturate(g);
    return float4(out_rgb * out_a, out_a);
}
