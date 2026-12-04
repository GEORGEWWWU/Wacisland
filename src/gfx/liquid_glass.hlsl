// Wacisland Liquid Glass D3D11 Shader (SM 5.0)
//
// Optical SDF, squircle bevel slope, Snell refraction, dispersion, and specular rim
// lighting are ported from liquid-rust 0.2.6 (https://github.com/al1h3n/liquid-rust),
// Copyright (c) 2026 al1h3n, dual-licensed under MIT OR Apache-2.0.
//
// Streamlined for Wacisland's ultra-low-memory D3D11 + Direct2D composition pipeline:
// - Single pass directly into the SwapChain back buffer (zero intermediate render target)
// - Zero blur pyramid (reads cropped B8G8R8A8_UNORM desktop texture directly in sRGB space)
// - Crisp inner-edge Snell refraction + subtle chromatic dispersion + light clear glass tone
//   + dual-sided vibrant specular highlight & inner rim light.

cbuffer GlassParams : register(b0) {
    float4 viewport;      // (canvas_w_px, canvas_h_px, 1/canvas_w_px, 1/canvas_h_px)
    float4 pill_rect;     // (center_x_px, center_y_px, half_w_px, half_h_px)
    float4 shape_params;  // (corner_r_px, depth_px, scale_pt, corner_exponent)
    float4 optics;        // (refraction, dispersion, has_backdrop, is_dark)
    float4 lighting;      // (splay, specular, rim, hairline)
    float4 light_offset;  // (to_light.x, to_light.y, canvas_to_bg_x_px, canvas_to_bg_y_px)
    float4 bg_metrics;    // (1/bg_tex_w, 1/bg_tex_h, bg_valid_w_px, bg_valid_h_px)
};

Texture2D<float4> bg_tex : register(t0);
SamplerState bg_samp : register(s0);

static const float ETA = 1.5;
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

float3 set_lum(float3 c, float l) {
    float3 x = c + (l - blend_lum(c));
    float lx = blend_lum(x);
    float lo = min(min(x.r, x.g), x.b);
    float hi = max(max(x.r, x.g), x.b);
    if (lo < 0.0) {
        x = lx + (x - lx) * lx / max(lx - lo, 1e-5);
    }
    if (hi > 1.0) {
        x = lx + (x - lx) * (1.0 - lx) / max(hi - lx, 1e-5);
    }
    return x;
}

float3 tone(float3 c, float4 a, float4 b) {
    float3 x = min(c + a.x, float3(1.0, 1.0, 1.0));
    x = lerp(x, set_lum(x, a.y), a.z);
    x = lerp(x, float3(1.0, 1.0, 1.0), a.w);
    x = lerp(x, min(x, float3(b.x, b.x, b.x)), b.y);
    return x;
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

float inner_shadow_rrect(
    float2 rel,
    float2 half_sz,
    float r,
    float n,
    float soft,
    float2 offset,
    float grow,
    float sigma
) {
    float hole = sdg_rrect(rel - offset, half_sz, r, n, soft).x - grow;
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
        ? lerp(float3(0.24, 0.27, 0.32), float3(0.18, 0.20, 0.25), vy)
        : lerp(float3(0.95, 0.97, 1.00), float3(0.86, 0.90, 0.95), vy);
}

// ---------------------------------------------------------------- fragment

float4 fs_glass(float4 pos : SV_Position) : SV_Target {
    float2 p = pos.xy;
    float2 rel = p - pill_rect.xy;
    float2 half_sz = pill_rect.zw;
    float r = shape_params.x;
    float depth = max(shape_params.y, 1.0);
    float pt = max(shape_params.z, 0.5);
    float corner_n = shape_params.w;
    float soft = depth * 0.35;

    float3 dg = sdg_rrect(rel, half_sz, r, corner_n, soft);
    float glen = max(length(dg.yz), 1e-3);
    float d = dg.x / glen;
    float2 n = dg.yz / glen;
    float cov = coverage(d);
    if (cov <= 0.0001) {
        return float4(0.0, 0.0, 0.0, 0.0);
    }

    float refraction = optics.x;
    float dispersion = optics.y;
    float has_backdrop = optics.z;
    float is_dark = optics.w;

    // 1. Inner-edge bevel Snell refraction (+ subtle chromatic dispersion).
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
                sample_bg(p - n * off_r, is_dark).r,
                sample_bg(p - n * off_g, is_dark).g,
                sample_bg(p - n * off_b, is_dark).b
            );
        } else {
            col = sample_bg(p - n * off_g, is_dark);
        }
    } else {
        col = sample_bg(p, is_dark);
    }

    // 2. Light translucent crystal glass base tone (already in sRGB-encoded B8G8R8A8_UNORM space).
    float3 g = col;
    if (is_dark > 0.5) {
        // Luminous clear glass tuned so white foreground text remains crisp while keeping
        // a bright, airy translucent glass look (not heavy dark acrylic).
        g = tone(g, float4(0.06, 0.78, 0.08, 0.11), float4(0.56, 0.14, 0.0, 0.0));
    } else {
        // Crystal-clear light glass wash for light theme dark text.
        g = tone(g, float4(0.05, 0.96, 0.22, 0.20), float4(1.0, 0.0, 0.0, 0.0));
    }

    // 3. Specular highlight: crisp luminous line just inside the edge, strongest facing the
    //    key light and secondary on the opposite side, picking up vivid backdrop colour.
    float2 to_light = light_offset.xy;
    float facing = dot(n, to_light);
    float splay = lighting.x;
    float lit = splay + (1.0 - splay) * pow(max(facing, 0.0), 2.0);
    float back = splay + (0.45 - splay) * pow(max(-facing, 0.0), 2.0);
    float dir = (facing > 0.0) ? lit : back;
    float line_w = exp(d / (0.35 * pt * (1.0 + splay)));
    float lum_g = blend_lum(g);
    float3 vivid = float3(lum_g, lum_g, lum_g) + (g - float3(lum_g, lum_g, lum_g)) * 2.2;
    float3 highlight = saturate(vivid * 1.45 + float3(0.24, 0.26, 0.30));
    g = lerp(g, highlight, saturate(line_w * dir * lighting.y * 2.5));

    // 4. Dual-sided inner bevel rim & crisp 1.25pt inner hairline (liquid-rust kit).
    if (-d < 45.0 * pt) {
        float o = min(KIT_OFFSET * pt, min(half_sz.x, half_sz.y) * 1.6);
        float2 away = -to_light * o;
        if (lighting.z > 0.0) {
            float rim_sigma = 4.5 * pt;
            float rims = inner_shadow_rrect(rel, half_sz, r, corner_n, soft, away, o, rim_sigma)
                       + inner_shadow_rrect(rel, half_sz, r, corner_n, soft, -away, o, rim_sigma);
            g += lighting.z * rims;
        }
        if (lighting.w > 0.0) {
            float2 h = -to_light * 1.25 * pt;
            float lines = inner_shadow_rrect(rel, half_sz, r, corner_n, soft, h, 0.0, 0.22 * pt)
                        + inner_shadow_rrect(rel, half_sz, r, corner_n, soft, -h, 0.0, 0.22 * pt);
            g += lighting.w * lines;
        }
    }

    float out_a = cov * (has_backdrop > 0.5 ? 1.0 : 0.54);
    float3 out_rgb = saturate(g);
    return float4(out_rgb * out_a, out_a);
}
