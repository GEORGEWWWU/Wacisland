// Wacisland 雙層 GPU 天氣渲染管線 Shader (HLSL SM 5.0)
// 1 VS (vs_weather) ＋ 5 零拷貝背景 PS (ps_bg_clear/clouds/windy/precip/atmos) ＋ 1 按需前景折射 PS (ps_fg_refract)
// 場景：0晴日 1晴夜 2日多雲 3夜多雲 4陰天 5白霧 6雨 7雷雨 8雪 9霾 10沙塵 11暴雨 12凍雨 13冰雹 14暴雪 15大風

cbuffer WeatherVfxParams : register(b0) {
    float4 pill_rect, copy_rect, copy_bounds;
    float4 anim_params;   // (folded_time, card_intensity, is_dark, active_scene 0..15)
    float4 extra_params;  // (moon_phase, fade_mod, intensity_blend, glow_scale)
    float4 cloud_lo, cloud_hi, accent_col, cloud_cfg;
    float4 celestial;     // (cx, cy, visibility, warm_tint)
    float4 surface;       // (wetness, snow_cover, mist_linger, dust_cover)
    float4 backdrop_top, backdrop_bot; // 平滑天空底幕上下 RGBA
    float4 env_params;    // (wind_vec, temp_c, thunder_amt, sun_cloud_cover)
    float4 bridge_main;   // (main_cx_px, main_cy_px, main_hw_px, main_hh_px)
    float4 bridge_params; // (main_r_px, bridge_k_px, aux_corner_n, seam_dir: 0/+1顶缝/-1底缝)
};

Texture2D<float4> src_tex : register(t0);
SamplerState src_samp : register(s0);

struct BgCtx { float2 dip_pos, pill_sz, uv_n; float aspect, d_in, dpi_scale, edge_aa, card_fade, surf_fade, fade, t; };
static const float2x2 FBM_ROT = float2x2(0.80, -0.60, 0.60, 0.80);

float4 vs_weather(uint vi : SV_VertexID) : SV_Position {
    float2 uv = float2((vi << 1) & 2, vi & 2);
    return float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
}

// 共用數學、雜訊、空間網格、Premultiplied Alpha 與體積雲工具
float sq(float x) { return x * x; }
float safe_pow(float x, float e) { return x > 1e-6 ? pow(abs(x), e) : 0.0; }
float hash12(float2 p) { float3 q = frac(float3(p.xyx) * 0.1031); q += dot(q, q.yzx + 33.33); return frac((q.x + q.y) * q.z); }
float2 hash22(float2 p) { float3 q = frac(float3(p.xyx) * float3(0.1031, 0.1030, 0.0973)); q += dot(q, q.yzx + 33.33); return frac((q.xx + q.yz) * q.zy); }
float vnoise(float2 p) {
    float2 i = floor(p), f = frac(p), u = f * f * (3.0 - 2.0 * f);
    return lerp(lerp(hash12(i), hash12(i + float2(1, 0)), u.x), lerp(hash12(i + float2(0, 1)), hash12(i + float2(1, 1)), u.x), u.y);
}
float fbm2(float2 p) { return 0.64 * vnoise(p) + 0.36 * vnoise(mul(FBM_ROT, p) * 2.03 + float2(17.1, 31.7)); }
float fbm3(float2 p) {
    float v = 0.0, a = 0.52;
    [unroll] for (int i = 0; i < 3; i++) { v += a * vnoise(p); p = mul(FBM_ROT, p) * 2.03 + float2(17.1, 31.7); a *= 0.5; }
    return v;
}
float3 sdg_rrect_n(float2 p, float2 hs, float r, float n) {
    float2 sg = float2(p.x >= 0.0 ? 1.0 : -1.0, p.y >= 0.0 ? 1.0 : -1.0);
    float2 w = abs(p) - (hs - float2(r, r));
    float g = max(w.x, w.y);
    if (g > 0.0) {
        float2 q = max(w, float2(1e-7, 1e-7));
        if (n <= 2.001) {
            float l = length(q);
            return float3(l - r, sg * q / l);
        }
        float l = pow(pow(q.x, n) + pow(q.y, n), 1.0 / n);
        float2 grad = pow(q / l, float2(n - 1.0, n - 1.0));
        float gl = max(length(grad), 1e-4);
        return float3((l - r) / gl, sg * grad / gl);
    }
    return (w.x >= w.y) ? float3(g - r, sg.x, 0.0) : float3(g - r, 0.0, sg.y);
}
float3 smin_grad(float3 a, float3 b, float k) {
    if (k <= 0.001) return (a.x < b.x) ? a : b;
    float h = max(k - abs(a.x - b.x), 0.0) / k;
    float s = 0.25 * h * h * k;
    float w = 0.5 * h;
    return (a.x < b.x) ? float3(a.x - s, lerp(a.yz, b.yz, w)) : float3(b.x - s, lerp(b.yz, a.yz, w));
}
float sd_weather_shape(float2 pos_px) {
    float2 hs = pill_rect.zw * 0.5;
    float3 dg_aux = sdg_rrect_n(pos_px - (pill_rect.xy + hs), hs, copy_bounds.z, max(bridge_params.z, 2.0));
    if (abs(bridge_params.w) <= 0.5) return dg_aux.x;
    float3 dg_main = sdg_rrect_n(pos_px - bridge_main.xy, bridge_main.zw, bridge_params.x, 2.0);
    float3 dg = smin_grad(dg_main, dg_aux, bridge_params.y);
    // 与 liquid_glass.hlsl 同源梯度归一化，消除液桥斜肩处 AA 偏暗露缝。
    return dg.x / max(length(dg.yz), 0.25);
}
float bg_seam_fade(float2 dip_pos, float2 pill_sz, float ds) {
    float sd = bridge_params.w;
    if (abs(sd) <= 0.5) return 1.0;
    float up_bleed = min(max(bridge_main.w * 2.0 / ds, 20.0) * 0.55, 16.0);
    float dy = (sd > 0.0) ? dip_pos.y : (pill_sz.y - dip_pos.y);
    float dx_out = max(max(-dip_pos.x, dip_pos.x - pill_sz.x), 0.0);
    // 纵向跨越主条与卡片交界柔和漫射，横向于液桥肩部平滑归零，消除中缝硬切。
    return smoothstep(-up_bleed, 28.0, dy) * smoothstep(34.0, 0.0, dx_out);
}
float storm_pulse(float t) {
    float ph = frac(t / 5.4);
    return saturate((exp(-sq((ph - 0.12) / 0.016)) + exp(-sq((ph - 0.165) / 0.024)) * 0.62) * (0.68 + 0.32 * hash12(float2(floor(t / 5.4), 19.3))));
}
float dither8(float2 p, float t) { return (hash12(p + frac(t) * 17.3) - 0.5) * (1.2 / 255.0); }
float2 clamp_uv(float2 uv) { return clamp(uv, 0.5 * copy_rect.zw, (copy_bounds.xy - 0.5) * copy_rect.zw); }
float wind_vel() { return abs(env_params.x) > 0.05 ? clamp(env_params.x, -1.85, 1.85) : -1.0; }
float3 add_pm(float3 b, float3 a, float oa) { return clamp(b + a * (0.42 * oa + 0.58 * max(oa - b, 0.0)), 0.0, oa); }
float3 tint_pm(float3 b, float3 tc, float amt, float oa) { return clamp(lerp(b, tc * oa, saturate(amt)), 0.0, oa); }
void layer_over(inout float4 acc, float3 rgb, float a) { a = saturate(a); acc.rgb = saturate(rgb) * a + acc.rgb * (1.0 - a); acc.a = a + acc.a * (1.0 - a); }
void layer_add(inout float4 acc, float3 emit) { float3 n = saturate(acc.rgb + max(emit, 0.0) * (1.0 - acc.rgb * 0.48)); acc.rgb = n; acc.a = max(acc.a, max(n.r, max(n.g, n.b))); }
float2 cell_delta(float2 p, float2 cell, float jit, float2 seed, out float2 rnd) { rnd = hash22(floor(p / cell) + seed); return (frac(p / cell) - 0.5 - (rnd - 0.5) * jit) * cell; }
float2 cloud_warp(float2 p, float t, float spd) { float2 dr = float2(-t * spd, sin(t * 0.07) * 0.06); float w = fbm2(p * 0.68 + dr * 0.48); return p + dr + float2(w * 0.68, (w - 0.5) * 0.42); }
float sample_cloud(float2 p, float t, float spd, float cov) { return smoothstep(cov, cov + 0.44, fbm3(cloud_warp(p, t, spd))); }
float2 sample_cloud_lit(float2 p, float t, float spd, float cov, float2 loff) { float2 wp = cloud_warp(p, t, spd); return float2(smoothstep(cov, cov + 0.44, fbm3(wp)), smoothstep(cov, cov + 0.44, fbm3(wp + loff))); }

// 背景層初始化、天空底幕、地表殘留疊加與 Premultiplied Alpha 嚴格封裝 (0 <= rgb <= a <= 1)
bool init_bg_ctx(float4 pos, out BgCtx c) {
    c = (BgCtx)0; float ci = saturate(anim_params.y); if (ci <= 0.001) return false;
    float dp = sd_weather_shape(pos.xy);
    if (dp > 0.5) return false;
    float ds = max(copy_bounds.w, 0.5);
    float aa = (abs(bridge_params.w) > 0.5) ? saturate(0.5 - dp) : smoothstep(0.5, -0.75, dp);
    if (aa <= 0.001) return false;
    c.dip_pos = (pos.xy - pill_rect.xy) / ds; c.pill_sz = max(pill_rect.zw / ds, 1.0); c.uv_n = c.dip_pos / c.pill_sz;
    float sf = bg_seam_fade(c.dip_pos, c.pill_sz, ds);
    if (sf <= 0.001) return false;
    c.aspect = c.pill_sz.x / c.pill_sz.y; c.d_in = max(-dp / ds, 0.0); c.dpi_scale = ds; c.edge_aa = aa;
    c.card_fade = ci * sf; c.surf_fade = c.card_fade * saturate(-dp / (2.2 * ds)); c.fade = c.surf_fade * saturate(extra_params.y); c.t = anim_params.x;
    return true;
}
float4 init_sky_layer(BgCtx c, float3 w_top, float3 w_bot, float tk, float bk) {
    float y_t = saturate(c.uv_n.y);
    float3 sky = lerp(lerp(backdrop_top.rgb, w_top, saturate(tk)), lerp(backdrop_bot.rgb, w_bot, saturate(bk)), y_t);
    float a = saturate(lerp(backdrop_top.a, backdrop_bot.a, y_t)) * c.card_fade;
    return float4(sky * a, a);
}
float4 finalize_bg(float4 acc, BgCtx c, bool skip_atmos) {
    [branch] if (surface.x > 0.015 && bridge_params.w >= -0.5) {
        float wet = saturate(surface.x), p_span = smoothstep(0.5 * (1.0 - wet), 0.5 * (1.0 - wet) + 0.18, 0.5 - abs(c.uv_n.x - 0.5));
        float bf = exp(-max(c.pill_sz.y - c.dip_pos.y, 0.0) * 0.28) * p_span * wet * c.surf_fade;
        if (bf > 0.002) { layer_over(acc, float3(0.42, 0.64, 0.88), bf * 0.22); layer_add(acc, float3(0.84, 0.93, 1.0) * (bf * (0.78 + 0.22 * sin(c.dip_pos.x * 0.14 - c.t * 1.1)) * 0.20)); }
    }
    [branch] if (surface.y > 0.015 && bridge_params.w >= -0.5) {
        float bs = exp(-max(c.pill_sz.y - c.dip_pos.y, 0.0) * 0.34) * saturate(surface.y) * c.surf_fade * 0.14;
        if (bs > 0.002) layer_add(acc, float3(0.86, 0.95, 1.0) * bs);
    }
    if (!skip_atmos) {
        float wv = wind_vel();
        [branch] if (surface.z > 0.02) layer_over(acc, float3(0.82, 0.88, 0.94), smoothstep(0.42, 1.0, c.uv_n.y) * (0.55 + 0.45 * vnoise(float2(c.uv_n.x * c.aspect * 1.4 - c.t * 0.05 * wv, c.uv_n.y * 2.2))) * saturate(surface.z) * c.surf_fade * 0.20);
        [branch] if (surface.w > 0.02) layer_over(acc, float3(0.80, 0.60, 0.34), smoothstep(0.52, 1.0, c.uv_n.y) * saturate(surface.w) * c.surf_fade * 0.22);
    }
    if (acc.a > 0.002) acc.rgb = clamp(acc.rgb + dither8(c.dip_pos, c.t) * acc.a, 0.0, acc.a);
    float oa = saturate(acc.a) * c.edge_aa;
    return float4(clamp(acc.rgb * c.edge_aa, 0.0, oa), oa);
}

// 天體與星空模組（太陽 PSF、真實 3D 球面月相、閃爍繁星）
float3 eval_sun(float2 dl, float d, float ang, float t, float tr, float warm, float2 fwd_dir) {
    float fwd = 0.38 + 0.62 * smoothstep(-0.35, 0.72, dot(dl / max(d, 1e-4), fwd_dir));
    float core = (smoothstep(0.082, 0.016, d) * 0.62 + exp(-sq(d / 0.068)) * 1.25) * tr;
    float cor = (0.56 / (1.0 + safe_pow(d / 0.108, 2.35)) + 0.28 / (1.0 + safe_pow(d / 0.245, 2.10))) * (0.40 + 0.60 * tr) * (0.96 + 0.04 * sin(t * 0.92));
    float mie = (exp(-d * 1.95) * 0.38 + exp(-d * 0.85) * 0.18) * (0.50 + 0.50 * tr);
    float sp = (safe_pow(abs(cos((ang - 0.30) * 3.0)), 10.0) * 0.65 + safe_pow(abs(cos((ang + 0.18) * 6.0)), 16.0) * 0.35)
        * smoothstep(0.060, 0.22, d) * exp(-d * 2.20) * fwd * (0.88 + 0.12 * sin(t * 0.72 + ang * 2.0)) * tr * 0.36;
    float3 raw = lerp(float3(1.0, 0.996, 0.985), float3(1.0, 0.94, 0.82), warm * 0.55) * core + lerp(float3(1.0, 0.965, 0.885), float3(1.0, 0.74, 0.44), warm) * (cor + sp) + lerp(float3(0.84, 0.92, 1.0), float3(1.0, 0.78, 0.56), warm * 0.72) * mie;
    return raw / (1.0 + raw * 0.34);
}
float3 eval_moon_bg(BgCtx c, inout float4 acc, float2 muv, float mr, float phase, float tr, out float hsc, out float dm, out float2 md) {
    md = (c.uv_n - muv) * float2(c.aspect, 1.0); dm = length(md);
    float2 ml = md / mr; float phi = phase * 6.2831853, illum = 0.5 - 0.5 * cos(phi), daa = smoothstep(1.035, 0.935, length(ml));
    float3 body = 0.0;
    if (daa > 0.001) {
        float nz = sqrt(max(1.0 - dot(ml, ml), 0.0)); float3 ns = float3(ml.x, -ml.y, nz);
        float ndl = dot(ns, normalize(float3(sin(phi), 0.18, -cos(phi)))), lit = smoothstep(-0.08, 0.20, ndl);
        float maria = saturate(smoothstep(0.28, 0.72, fbm2(ns.xy * 2.8 + float2(1.4, -0.7))) * 0.80 + fbm2(ns.xy * 7.6 + float2(5.2, 3.1)) * 0.20);
        layer_over(acc, float3(0.04, 0.06, 0.13), daa * (1.0 - lit * 0.92) * c.fade * 0.58 * tr);
        float nrim = safe_pow(saturate(1.0 - nz), 2.2) * smoothstep(-0.22, 0.30, ns.x * 0.7 + ns.y * 0.7) * (1.0 - smoothstep(0.02, 0.12, illum));
        float3 es = float3(0.18, 0.26, 0.42) * (0.14 + 0.12 * maria) * (0.45 + 0.55 * (1.0 - nz)) * (1.0 - lit * 0.85);
        body = (lerp(float3(0.50, 0.58, 0.74), float3(0.84, 0.90, 0.98), maria) * (lit * (0.72 + 0.28 * saturate(ndl)) * safe_pow(max(nz, 0.001), 0.26) * 0.54) + es + float3(0.58, 0.70, 0.90) * (nrim * 0.28)) * daa * tr;
    }
    hsc = 0.26 + 0.74 * illum;
    return body + float3(0.64, 0.78, 0.98) * (exp(-max(dm - mr * 0.78, 0.0) * 7.2) * 0.17 * hsc * (0.96 + 0.04 * sin(c.t * 0.7)) * (0.45 + 0.55 * tr)) + float3(0.46, 0.64, 0.94) * (exp(-dm * 2.5) * 0.055 * hsc * (0.50 + 0.50 * tr));
}
float3 eval_stars_bg(BgCtx c, float vis, float cut, float st) {
    if (vis <= 0.10) return 0.0;
    float2 sr; float2 d = cell_delta(c.dip_pos * 0.28, float2(1, 1), 0.55, float2(13.1, 47.7), sr);
    if (sr.x <= cut) return 0.0;
    return (sr.y > 0.65 ? float3(0.84, 0.92, 1.0) : float3(1.0, 0.96, 0.88)) * (smoothstep(0.24, 0.02, length(d)) * (0.38 + 0.62 * (0.5 + 0.5 * sin(c.t * (1.15 + sr.y * 2.3) + sr.x * 31.0))) * vis * st * c.fade);
}

// 背景 PS #1：晴日 (0) / 晴夜 (1)（彩虹環、光斑、銀河帶與月暈皆採距離早退省 ALU）
float4 ps_bg_clear(float4 pos : SV_Position) : SV_Target {
    BgCtx c; if (!init_bg_ctx(pos, c)) return float4(0.0, 0.0, 0.0, 0.0);
    int sc = (int)(anim_params.w + 0.5); float wd = (sc == 0) ? saturate(celestial.w) : 0.0;
    float4 acc = init_sky_layer(c, float3(0.86, 0.52, 0.32), float3(1.00, 0.72, 0.44), wd * 0.38, wd * 0.48);
    if (c.fade > 0.001) {
        if (sc == 0) {
            float2 su = celestial.xy, dl = (c.uv_n - su) * float2(c.aspect, 1.0), cp = float2(c.uv_n.x * c.aspect * 0.974 - c.uv_n.y * 0.225, c.uv_n.x * c.aspect * 0.225 + c.uv_n.y * 0.974);
            float dist = length(dl), ang = atan2(dl.y, dl.x), wp = fbm2(cp * float2(0.95, 2.35) + float2(-c.t * 0.018, 0.0));
            float cir = smoothstep(0.40, 0.78, fbm3(cp * float2(1.08, 5.20) + float2(-c.t * 0.024, wp * 0.72)) * 0.56 + fbm2(cp * float2(0.60, 2.95) + float2(-c.t * 0.038 + 4.7, wp * 0.45 + 1.9)) * 0.44) * (0.28 + 0.72 * smoothstep(1.08, 0.10, c.uv_n.y));
            layer_add(acc, lerp(accent_col.rgb, lerp(float3(1.0, 0.99, 0.97), float3(1.0, 0.84, 0.64), wd * 0.75), 0.38 + 0.62 * exp(-dist * 1.40)) * (cir * accent_col.a * c.fade));
            float2 fdir = normalize(float2(0.50, 0.58) - su), fa = float2(0.50, 0.56) - su;
            float3 sun_c = eval_sun(dl, dist, ang, c.t, 1.0, lerp(0.14, 0.90, wd), fdir), rb = 0.0, fl = 0.0;
            float hr = clamp(c.aspect * 0.33, 0.56, 0.80);
            [branch] if (abs(dist - (hr + 0.02)) < 0.28) {
                float am = (0.40 + 0.60 * smoothstep(-0.35, 0.72, dot(dl / max(dist, 1e-4), fdir))) * (0.88 + 0.12 * sin(ang * 3.0 - c.t * 0.22)) * (0.95 + 0.05 * sin(c.t * 0.80));
                rb = (float3(1.0, 0.58, 0.50) * exp(-sq((dist - (hr - 0.044)) / 0.058)) * 0.56 + float3(0.92, 0.99, 0.76) * exp(-sq((dist - hr) / 0.066)) * 0.44 + float3(0.48, 0.78, 1.00) * exp(-sq((dist - (hr + 0.048)) / 0.070)) * 0.58 + float3(0.76, 0.56, 1.00) * exp(-sq((dist - (hr + 0.088)) / 0.066)) * 0.44 + float3(0.94, 0.97, 1.00) * exp(-sq((dist - (hr - 0.004)) / 0.120)) * 0.24) * am;
            }
            float d1 = length((c.uv_n - (su + fa * (0.46 + 0.018 * sin(c.t * 0.42)))) * float2(c.aspect, 1.0)), d2 = length((c.uv_n - (su + fa * (0.90 + 0.022 * cos(c.t * 0.34)))) * float2(c.aspect, 1.0)), d3 = length((c.uv_n - (su + fa * (1.32 + 0.016 * sin(c.t * 0.50)))) * float2(c.aspect, 1.0));
            if (d1 < 0.42) fl += float3(0.94, 0.98, 1.0) * (exp(-sq(d1 / 0.165)) * 0.26);
            if (d2 < 0.42) fl += float3(0.86, 0.94, 1.0) * (exp(-safe_pow(d2 / 0.160, 2.6)) * 0.15 + exp(-sq((d2 - 0.160) / 0.026)) * 0.08);
            if (d3 < 0.26) fl += float3(0.76, 0.90, 1.0) * (exp(-safe_pow(d3 / 0.095, 2.4)) * 0.10) + float3(0.82, 0.72, 1.0) * (exp(-sq((d3 - 0.092) / 0.024)) * 0.06);
            float rg = exp(-c.d_in * 0.48) * smoothstep(0.40, 0.0, c.uv_n.y) * (0.10 + 0.20 * exp(-sq((c.uv_n.x - (frac(c.t * 0.11) * 1.6 - 0.3)) * 4.2)));
            layer_add(acc, (sun_c + rb * 0.54 + fl) * (extra_params.w * saturate(celestial.z) * c.fade) + float3(0.92, 0.97, 1.0) * (rg * c.fade * 0.38));
        } else {
            float2 mw = float2(c.uv_n.x * c.aspect * 0.88 + c.uv_n.y * 0.47, -c.uv_n.x * c.aspect * 0.47 + c.uv_n.y * 0.88);
            float be = exp(-sq((mw.y - (0.34 - c.aspect * 0.14)) / 0.34));
            [branch] if (be > 0.02) {
                float dust = fbm3(mw * float2(1.35, 2.60) + float2(-c.t * 0.008, 1.7));
                layer_add(acc, lerp(accent_col.rgb, float3(0.62, 0.68, 0.98), smoothstep(0.35, 0.75, dust)) * (be * smoothstep(0.30, 0.78, dust) * (1.0 - smoothstep(0.44, 0.68, fbm2(mw * float2(1.9, 4.2) + float2(7.3, 2.1))) * 0.42) * cloud_lo.a * c.fade));
            }
            layer_add(acc, eval_stars_bg(c, (0.45 + 0.55 * be) * smoothstep(0.95, 0.08, c.uv_n.y), 0.86, accent_col.a));
            float mv = saturate(celestial.z), hs = 0.25, dm = 1.0; float2 muv = celestial.xy, md = 0.0; float3 moon_glow = 0.0;
            [branch] if (mv > 0.01) {
                float3 moon = eval_moon_bg(c, acc, muv, 0.086, extra_params.x, mv, hs, dm, md), halo = 0.0;
                float lr = clamp(c.aspect * 0.26, 0.42, 0.62);
                [branch] if (abs(dm - lr) < 0.18) {
                    float la = (0.45 + 0.55 * smoothstep(-0.25, 0.75, dot(md / max(dm, 1e-4), normalize(float2(0.50, 0.62) - muv)))) * hs * (0.96 + 0.04 * sin(c.t * 0.7));
                    halo = (float3(0.68, 0.80, 0.98) * exp(-sq((dm - (lr - 0.018)) / 0.040)) * 0.22 + float3(0.50, 0.66, 0.96) * exp(-sq((dm - (lr + 0.020)) / 0.052)) * 0.14) * la;
                }
                moon_glow = (moon + halo * 0.34) * mv;
            }
            layer_add(acc, moon_glow * (extra_params.w * c.fade) + float3(0.64, 0.78, 0.96) * (exp(-c.d_in * 0.48) * smoothstep(0.62, 0.0, length(c.uv_n - muv) * 0.85) * 0.11 * hs * mv * c.fade));
        }
    }
    return finalize_bg(acc, c, false);
}

// 背景 PS #2：日多雲 (2) / 夜多雲 (3) / 陰天 (4)（直接讀取 CPU 預計算太陽雲遮蔽 env_params.w）
float4 ps_bg_clouds(float4 pos : SV_Position) : SV_Target {
    BgCtx c; if (!init_bg_ctx(pos, c)) return float4(0.0, 0.0, 0.0, 0.0);
    int sc = (int)(anim_params.w + 0.5); float warm = (sc == 2) ? saturate(celestial.w) : 0.0;
    float4 acc = init_sky_layer(c, float3(0.80, 0.50, 0.34), float3(0.98, 0.72, 0.48), warm * 0.32, warm * 0.40);
    if (c.fade > 0.001) {
        float2 cp = float2(c.uv_n.x * c.aspect * 1.38, c.uv_n.y * 1.62), ldir = normalize(celestial.xy - float2(0.50, 0.60));
        float2 loff = (sc == 4) ? float2(ldir.x * 0.07, -0.12) : normalize(float2(ldir.x, min(ldir.y, -0.25))) * 0.14;
        float sm = smoothstep(sc == 4 ? 1.10 : 1.06, sc == 4 ? 0.04 : 0.08, c.uv_n.y) * c.fade;
        float cf = sample_cloud(cp * (sc == 4 ? 0.78 : 0.82) + float2(3.1, 1.4), c.t, cloud_cfg.x, cloud_cfg.z);
        float2 cn = sample_cloud_lit(cp * (sc == 4 ? 1.24 : 1.32) + float2(11.7, 4.9), c.t, cloud_cfg.y, cloud_cfg.w, loff);
        float lit = saturate((cn.x - cn.y) * (sc == 2 ? 3.2 : (sc == 3 ? 2.8 : 2.4)) + (sc == 3 ? 0.30 : 0.38));
        if (sc == 4) {
            layer_over(acc, lerp(cloud_lo.rgb, cloud_hi.rgb, lit * 0.84), saturate(cf * cloud_lo.a + cn.x * 0.78) * sm * cloud_hi.a);
            float sb = saturate(1.0 - cn.x * 0.75) * exp(-length((c.uv_n - float2(celestial.x, min(celestial.y, 0.32))) * float2(c.aspect, 1.4)) * 1.35);
            layer_add(acc, accent_col.rgb * ((smoothstep(0.56, 0.92, lit) * cn.x * accent_col.a + sb * 0.12 * saturate(celestial.z + 0.35)) * sm * extra_params.w));
        } else if (sc == 3) {
            layer_add(acc, eval_stars_bg(c, saturate(1.0 - (cf * 0.55 + cn.x * 0.85)) * smoothstep(1.06, 0.08, c.uv_n.y), 0.88, accent_col.a));
            float mv = saturate(celestial.z), hs = 0.0, dm = 2.0; float2 md = 0.0; float3 moon = 0.0;
            [branch] if (mv > 0.01) moon = eval_moon_bg(c, acc, celestial.xy, 0.082, extra_params.x, clamp(exp(-cn.x * 1.35), 0.28, 1.0) * mv, hs, dm, md);
            layer_over(acc, accent_col.rgb, cf * 0.55 * sm * cloud_lo.a);
            layer_over(acc, lerp(cloud_lo.rgb, cloud_hi.rgb, saturate(lit * 0.72 + smoothstep(0.85, 0.05, c.uv_n.y) * 0.18)), cn.x * 0.80 * sm * cloud_hi.a);
            layer_add(acc, (moon + float3(0.68, 0.80, 0.98) * ((mv > 0.01 ? exp(-dm * 1.75) * safe_pow(lit, 1.45) * cn.x * (1.0 - cn.x * 0.35) * hs * mv : 0.0) * 0.30)) * (extra_params.w * sm));
        } else {
            float3 chi = lerp(cloud_hi.rgb, float3(1.0, 0.88, 0.74), warm * 0.55);
            layer_over(acc, accent_col.rgb, cf * accent_col.a * sm * cloud_lo.a);
            layer_over(acc, lerp(cloud_lo.rgb, chi, saturate(lit * 0.78 + smoothstep(0.85, 0.05, c.uv_n.y) * 0.22)), cn.x * 0.82 * sm * cloud_hi.a);
            float2 su = celestial.xy, sd = (c.uv_n - su) * float2(c.aspect, 1.0), dr = float2(-c.t * cloud_cfg.y, sin(c.t * 0.07) * 0.06), fdir = normalize(float2(0.50, 0.60) - su);
            float ds = length(sd), cs = saturate(env_params.w), gr = 0.0, re = smoothstep(0.08, 0.28, ds) * smoothstep(-0.28, 0.65, dot(sd / max(ds, 1e-4), fdir)) * exp(-ds * 1.18);
            [branch] if (re > 0.01) {
                [unroll] for (int s = 1; s <= 3; s++) { float k = (float)s * 0.27; float2 sp = c.uv_n + (su - c.uv_n) * k; gr += smoothstep(0.68, 0.36, fbm2(float2(sp.x * c.aspect * 1.38, sp.y * 1.62) * 1.32 + float2(11.7, 4.9) + dr)) * (1.0 - k * 0.40); }
                gr = (gr * 0.333) * re * (0.42 + 0.58 * (1.0 - cn.x * 0.65));
            }
            float silv = exp(-ds * 1.60) * safe_pow(lit, 1.50) * cn.x * (1.0 - cn.x * 0.35);
            layer_add(acc, ((eval_sun(sd, ds, atan2(sd.y, sd.x), c.t, clamp(exp(-(cn.x * 0.92 + cs * 0.42) * 1.45), 0.26, 1.0), lerp(0.45, 0.94, warm), fdir) * 0.72 + lerp(float3(1.0, 0.96, 0.87), float3(1.0, 0.82, 0.58), warm * 0.70) * (silv * 0.52 + gr * 0.34)) * saturate(celestial.z) * sm + chi * (cn.x * 0.048 * sm)) * extra_params.w);
        }
    }
    return finalize_bg(acc, c, false);
}

// 背景 PS #3：大風／颱風 (15)（風向連動厚雲、平行風壓波＋微弱透雲天體高光）
float4 ps_bg_windy(float4 pos : SV_Position) : SV_Target {
    BgCtx c; if (!init_bg_ctx(pos, c)) return float4(0.0, 0.0, 0.0, 0.0);
    float4 acc = init_sky_layer(c, 0.0, 0.0, 0.0, 0.0);
    if (c.fade > 0.001) {
        float wv = wind_vel(), ws = (wv >= 0.0) ? 1.0 : -1.0;
        float2 cp = float2(c.uv_n.x * c.aspect * 0.52, c.uv_n.y * 2.75);
        float cf = sample_cloud(cp + float2(2.4, 0.9), c.t, cloud_cfg.x * wv, cloud_cfg.z);
        float2 cn = sample_cloud_lit(cp * float2(1.08, 1.25) + float2(8.6, 3.2), c.t, cloud_cfg.y * wv, cloud_cfg.w, float2(-0.16 * ws, -0.06));
        layer_over(acc, lerp(cloud_lo.rgb, cloud_hi.rgb, saturate((cn.x - cn.y) * 2.4 + 0.36)), saturate(cf * 0.56 + cn.x * 0.78) * smoothstep(1.02, 0.02, c.uv_n.y) * cloud_hi.a * c.fade);
        float cv = saturate(celestial.z);
        [branch] if (cv > 0.01) {
            float cd = length((c.uv_n - celestial.xy) * float2(c.aspect, 1.0)), gap = saturate(1.0 - cn.x * 0.68) * saturate(1.0 - cf * 0.35);
            layer_add(acc, lerp(float3(0.68, 0.80, 0.98), float3(1.0, 0.90, 0.72), saturate(celestial.w)) * ((exp(-cd * 2.4) * 0.26 + exp(-cd * 1.05) * 0.12) * gap * cv * extra_params.w * c.fade));
        }
        float sy = c.uv_n.y + (c.uv_n.x - 0.5) * (0.16 * ws), gust = fbm2(float2(c.uv_n.x * c.aspect * 0.85 - c.t * 0.72 * wv, sy * 4.2));
        float w1 = exp(-sq((sy - 0.24) / 0.085)) * smoothstep(0.28, 0.76, gust), w3 = exp(-sq((sy - 0.82) / 0.090)) * smoothstep(0.32, 0.80, gust) * 0.65;
        float w2 = exp(-sq((sy - 0.54) / 0.095)) * smoothstep(0.24, 0.78, fbm2(float2(c.uv_n.x * c.aspect * 0.95 - c.t * 0.92 * wv + 5.1, sy * 3.6)));
        float mist = smoothstep(0.34, 0.84, fbm2(float2(c.uv_n.x * c.aspect * 1.15 - c.t * 1.15 * wv, c.uv_n.y * 5.8))) * 0.18;
        float rim = exp(-c.d_in * 0.38) * (0.16 + 0.18 * ((ws < 0.0) ? smoothstep(0.35, 1.0, c.uv_n.x) : smoothstep(0.65, 0.0, c.uv_n.x)));
        layer_add(acc, accent_col.rgb * ((w1 * 0.34 + w2 * 0.30 + w3 * 0.22 + mist + rim) * accent_col.a * c.fade));
    }
    return finalize_bg(acc, c, false);
}

// 背景 PS #4：降水族群（雨6/雷雨7/雪8/暴雨11/凍雨12/冰雹13/暴雪14；風向連動＋雲內爆閃＋背景雪花 Bokeh）
float bokeh_snow(float2 p, float t, float2 cell, float spd, float wind, float rm, float rs, float cut, float sd) {
    float2 rnd; float2 d = cell_delta(p - float2(sin(t * 0.46 + p.y * 0.016 + sd) * 12.0 + t * wind, t * spd), cell, 0.50, float2(sd * 17.3, sd * 41.9), rnd);
    if (rnd.x < cut) return 0.0;
    float r = length(d) / (rm + rnd.y * rs);
    return (smoothstep(1.0, 0.18, r) * 0.46 + exp(-r * r * 2.6) * 0.42) * (0.68 + 0.32 * sin(t * (1.2 + rnd.y) + rnd.x * 14.0));
}
float4 ps_bg_precip(float4 pos : SV_Position) : SV_Target {
    BgCtx c; if (!init_bg_ctx(pos, c)) return float4(0.0, 0.0, 0.0, 0.0);
    float4 acc = init_sky_layer(c, 0.0, 0.0, 0.0, 0.0); int sc = (int)(anim_params.w + 0.5);
    if (c.fade > 0.001) {
        float wv = wind_vel();
        if (sc == 8 || sc == 14) {
            float bl = saturate(extra_params.z);
            float wc = sample_cloud(float2(c.uv_n.x * c.aspect * (1.15 - bl * 0.28), c.uv_n.y * (1.55 + bl * 0.35)) + float2(4.2, 0.8), c.t, cloud_cfg.x * wv, cloud_cfg.z);
            layer_over(acc, cloud_lo.rgb, (cloud_lo.a + wc * (0.14 + bl * 0.12)) * smoothstep(1.05, 0.08, c.uv_n.y) * c.fade);
            float bk = (bokeh_snow(c.dip_pos, c.t, float2(58, 52), 20.0 + bl * 16.0, (7.5 + bl * 28.0) * wv, 2.1 + bl * 0.3, 1.8, 0.52 - bl * 0.12, 2.0) * 0.62
                + bokeh_snow(c.dip_pos, c.t, float2(104, 88), 30.0 + bl * 24.0, (12.0 + bl * 42.0) * wv, 4.2 + bl * 0.6, 3.2, 0.64 - bl * 0.10, 9.0) * 0.72) * c.fade;
            if (bk > 0.003) layer_add(acc, cloud_hi.rgb * (cloud_hi.a * bk));
            if (bridge_params.w <= 0.5) {
                layer_add(acc, accent_col.rgb * (exp(-max(c.dip_pos.y, 0.0) * 0.32) * smoothstep(18.0, 52.0, c.dip_pos.x) * smoothstep(18.0, 52.0, c.pill_sz.x - c.dip_pos.x) * accent_col.a * c.fade));
            }
        } else {
            float2 cl = sample_cloud_lit(float2(c.uv_n.x * c.aspect * 1.35, c.uv_n.y * 1.55) + float2(2.7, 1.1), c.t, cloud_cfg.y * wv, cloud_cfg.w, float2(0.06, -0.10));
            float rel = saturate((cl.x - cl.y) * 2.1 + 0.42), fl = (env_params.z > 0.01) ? storm_pulse(c.t) * saturate(env_params.z) : 0.0;
            layer_over(acc, lerp(cloud_lo.rgb, cloud_hi.rgb, rel), smoothstep(0.92, 0.04, c.uv_n.y) * cl.x * c.fade * cloud_lo.a);
            [branch] if (fl > 0.01) {
                float db = length((c.uv_n - float2(0.58 + hash12(float2(floor(c.t / 5.4), 7.1)) * 0.28, 0.16)) * float2(c.aspect, 1.15));
                layer_add(acc, accent_col.rgb * (fl * (exp(-db * 1.45) * (0.38 + 0.85 * cl.x * (0.45 + 0.55 * rel)) * 0.44 + exp(-db * 2.4) * 0.24 + exp(-c.d_in * 0.20) * 0.16) * c.fade));
            }
            if (sc == 13) {
                float rim = exp(-c.d_in * 0.34) * (0.22 + 0.16 * smoothstep(0.45, 0.0, c.uv_n.y));
                float2 hr; float2 hd = cell_delta(c.dip_pos, float2(24, 20), 0.58, float2(37.1, 83.7), hr);
                float glint = hr.x > 0.62 ? smoothstep(1.0, 0.08, length(hd) / (1.5 + hr.y * 1.4)) * (0.55 + 0.45 * sin(c.t * (3.6 + hr.y * 2.5) + hr.x * 20.0)) : 0.0;
                layer_add(acc, accent_col.rgb * ((rim * 0.58 + glint * 0.40) * c.fade));
            } else { layer_add(acc, float3(0.78, 0.90, 1.0) * (exp(-c.d_in * 0.55) * smoothstep(0.30, 0.0, c.uv_n.y) * 0.09 * c.fade)); }
        }
    }
    return finalize_bg(acc, c, false);
}

// 背景 PS #5：白霧 (5) / 霧霾 (9) / 沙塵暴 (10)（精簡 FBM 省 ~35% ALU＋風向連動風沙）
float4 ps_bg_atmos(float4 pos : SV_Position) : SV_Target {
    BgCtx c; if (!init_bg_ctx(pos, c)) return float4(0.0, 0.0, 0.0, 0.0);
    float4 acc = init_sky_layer(c, 0.0, 0.0, 0.0, 0.0);
    if (c.fade > 0.001) {
        int sc = (int)(anim_params.w + 0.5); bool is_sand = (sc == 10), is_haze = (sc == 9);
        float wv = wind_vel(), ws = (wv >= 0.0) ? 1.0 : -1.0, spd = (is_sand ? 3.8 : (is_haze ? 0.65 : 1.0)) * wv;
        float2 fp = float2(c.uv_n.x * c.aspect * (is_sand ? 0.68 : 1.02), c.uv_n.y * (is_sand ? 2.45 : 1.75));
        float2 w1 = float2(vnoise(fp * 0.92 + float2(-c.t * 0.046 * spd, 1.2)), vnoise(fp * 0.92 + float2(c.t * 0.032 * spd, 5.8)));
        float fm = fbm3(fp * 1.08 + w1 * 0.85 + float2(-c.t * 0.062 * spd, 2.1)), lb = 0.0;
        [branch] if (c.uv_n.y > 0.20) lb = smoothstep(is_haze ? 0.24 : 0.22, 0.98, c.uv_n.y) * smoothstep(0.26, 0.78, fbm2(fp * float2(0.95, 2.20) - w1 * 0.50 + float2(-c.t * 0.044 * spd, 4.3)));
        float fd = saturate(smoothstep(0.22, 0.82, fm * 0.82 + w1.x * 0.24) * 0.82 + lb * (is_haze ? 0.38 : 0.42));
        float3 fc = lerp(cloud_lo.rgb, cloud_hi.rgb, smoothstep(0.28, 0.76, fm));
        layer_over(acc, fc, fd * cloud_lo.a * c.fade);
        float2 mr; float2 md = cell_delta(c.dip_pos - float2(c.t * (is_sand ? 56.0 : 7.5) * wv, sin(c.t * (is_sand ? 1.6 : 0.32) + c.dip_pos.x * 0.014) * 4.5), is_sand ? float2(34, 24) : float2(54, 40), 0.54, float2(71.3, 19.9), mr);
        float mrad = 1.1 + mr.y, motes = mr.x >= (is_sand ? 0.44 : (is_haze ? 0.46 : 0.62)) ? exp(-sq(length(md) / mrad) * 2.8) * smoothstep(1.0, 0.15, length(md) / mrad) * (0.40 + 0.60 * sin(c.t * (0.65 + mr.y) + mr.x * 16.0)) : 0.0;
        float cc = 1.0 - 0.52 * exp(-length((c.uv_n - float2(0.42, 0.46)) * float2(1.4, 1.9))), dh = exp(-length((c.uv_n - float2(0.70, 0.14)) * float2(c.aspect * 0.65, 1.15)) * (is_haze ? 1.45 : 1.10));
        float sg = is_sand ? max((hash12(floor(c.dip_pos * 1.2) + float2(floor(c.t * 24.0) * 3.7, 11.1)) - 0.5) * 0.055, 0.0) : 0.0;
        float sy_s = c.uv_n.y + (c.uv_n.x - 0.5) * (0.14 * ws), sw = is_sand ? (exp(-sq((sy_s - 0.36) / 0.095)) + exp(-sq((sy_s - 0.68) / 0.10)) * 0.75) * smoothstep(0.28, 0.78, fm) * 0.24 : 0.0;
        float bm_g = saturate(smoothstep(30.0, 0.0, c.d_in) * 0.78 + smoothstep(0.54, 1.0, c.uv_n.y) * 0.36) * c.fade;
        layer_add(acc, fc * (((fd * 0.10 + lb * 0.05) * cc * c.fade + bm_g * extra_params.w) * (is_haze ? lerp(1.0, 0.45, smoothstep(0.68, 0.96, c.uv_n.y)) : 1.0)) + cloud_hi.rgb * ((dh * cloud_hi.a + sw) * c.fade) + accent_col.rgb * ((motes + sg) * accent_col.a * c.fade));
    }
    return finalize_bg(acc, c, true);
}

// 前景折射專職 PS：滑落水滴 RGB 色散 / 殘留水珠蒸發 / 氣溫連動冰霜 / 邊緣 4-tap 霧氣柔焦
float sliding_drop(float2 p, float t, float2 cell, float spd, float sc, float cut, float sd) {
    float cr = hash12(float2(floor(p.x / cell.x) + sd, sd * 1.7 + 3.1)), cs = spd * (0.78 + 0.44 * cr);
    float2 sh = float2(p.x, p.y - (t * cs + cr * 2.3) * cell.y), rnd = hash22(floor(sh / cell) + float2(sd * 13.7, sd * 7.3));
    if (rnd.x < cut) return 0.0;
    float wt = (t * cs + rnd.y) * 6.2831853, wa = p.y * 0.085 + rnd.x * 19.0, rm = (2.7 + 1.65 * rnd.y) * sc;
    float2 d = (frac(sh / cell) - 0.5 - float2((rnd.x - 0.5) * 0.34 + (sin(wa) * 0.65 + sin(wa * 2.3 + rnd.y * 6.28) * 0.35) * 0.11, -0.105 * sin(wt) - 0.018 * sin(2.0 * wt))) * cell;
    float md = safe_pow(smoothstep(1.0, 0.12, length(float2(d.x * (1.0 + saturate(-d.y / (rm * 2.2)) * 0.48), d.y * 0.80)) / rm), 0.72);
    float tl = cell.y * (0.48 + 0.18 * rnd.y), ty = -d.y, tr = 0.0;
    if (ty > 0.0 && ty < tl) {
        float u = ty / tl, ss = 7.5 * sc;
        tr = max(smoothstep(1.0, 0.0, abs(d.x) / max(rm * 0.42 * (1.0 - u * 0.82), 0.35)) * safe_pow(saturate(1.0 - u), 1.55) * 0.46,
                 smoothstep(1.0, 0.15, length(float2(d.x, (frac(ty / ss + rnd.x * 5.0) - 0.5) * ss)) / (rm * 0.28)) * safe_pow(saturate(1.0 - u), 0.9) * 0.55);
    }
    return max(md, tr);
}
float bead_layer(float2 p, float t, float cs, float cut, float soft_w, float scale_a, float sd) {
    float2 rnd; float2 d = cell_delta(p, float2(cs, cs), 0.52, float2(sd * 19.3, sd * 31.7), rnd);
    float life = (soft_w > 0.0 ? smoothstep(cut, cut + soft_w, rnd.x) : step(cut, rnd.x)) * scale_a;
    if (life <= 0.005) return 0.0;
    float rad = (1.15 + 1.35 * rnd.y) * (soft_w > 0.0 ? (0.45 + 0.55 * life) : 1.0) * (0.86 + 0.14 * sin(t * (0.55 + rnd.y * 0.7) + rnd.x * 18.0));
    return smoothstep(1.0, 0.12, length(float2(d.x, d.y * 0.88)) / max(rad, 0.35)) * 0.62 * life;
}
float rain_h(float2 p, float2 sz, float t, float st) {
    float spd = lerp(1.0, 1.28, st);
    float h = max(max(sliding_drop(p, t, float2(34, 118), 0.30 * spd, 1.0, lerp(0.42, 0.32, st), 1.0), sliding_drop(p + float2(17, 52), t, float2(26, 92), 0.22 * spd, 0.74, lerp(0.48, 0.36, st), 5.0) * 0.86),
                  max(bead_layer(p, t, 22.0, lerp(0.54, 0.46, st), 0.0, 1.0, 11.0), bead_layer(p + float2(9.5, 11), t, 14.0, 0.68, 0.0, 1.0, 23.0) * 0.72));
    if (bridge_params.w <= 0.5 && p.y <= 16.0 && p.x >= 16.0 && p.x <= sz.x - 16.0) {
        float sid = floor(p.x / 18.0), r1 = hash12(float2(sid, 41.3));
        if (r1 >= 0.35) {
            float r2 = hash12(float2(sid, 97.1));
            float2 d = p - float2((sid + 0.25 + 0.5 * r2) * 18.0, 2.6 + r2 * 2.2 + (0.5 + 0.5 * sin(t * (0.7 + r1 * 0.8) + sid * 2.1)) * 2.4);
            h = max(h, smoothstep(1.0, 0.12, length(float2(d.x, d.y * 0.78)) / (1.8 + r1 * 1.45)) * 0.88);
        }
    }
    return h;
}
float frost_at(float2 p, float2 w, float t, float cp) { return saturate(safe_pow(saturate(1.0 - abs(fbm2(p * 0.225 + w * 1.75) * 2.0 - 1.0)), cp) * 0.74 + vnoise(p * 0.62 + w * 2.5 + float2(0.0, t * 0.03)) * 0.34); }

float4 ps_fg_refract(float4 pos : SV_Position) : SV_Target {
    float2 base_uv = (pos.xy - copy_rect.xy) * copy_rect.zw; float4 bc = src_tex.SampleLevel(src_samp, base_uv, 0);
    float card_inten = saturate(anim_params.y); if (card_inten <= 0.001) return bc;
    float dp = sd_weather_shape(pos.xy), ds = max(copy_bounds.w, 0.5), ef = saturate(-dp / (3.2 * ds));
    float2 dip_pos = (pos.xy - pill_rect.xy) / ds, pill_sz = max(pill_rect.zw / ds, 1.0), uv_n = dip_pos / pill_sz;
    // 前景折射于接缝内侧柔和淡入，保护主横幅文字不被水滴/冰霜扭曲，同时消除顶缘硬切。
    float fg_seam = (abs(bridge_params.w) > 0.5)
        ? smoothstep(2.0, 24.0, (bridge_params.w > 0.0) ? dip_pos.y : (pill_sz.y - dip_pos.y))
        : 1.0;
    bool inside = (bc.a > 0.001 && dp <= 0.5 && ef > 0.001 && fg_seam > 0.001), is_dark = anim_params.z > 0.5;
    float d_in = max(-dp / ds, 0.0), surf_fade = card_inten * ef * fg_seam, fade_mod = saturate(extra_params.y), fade = surf_fade * fade_mod, t = anim_params.x, st = saturate(extra_params.z);
    int sc = (int)(anim_params.w + 0.5);
    bool is_rain_sc = (sc == 6 || sc == 7 || sc == 11 || sc == 12), is_sleet_sc = (sc == 12), is_snow_sc = (sc == 8 || sc == 14), is_atmos_sc = (sc == 5 || sc == 9 || sc == 10);

    // 均勻分支先行計算水滴高度與硬體偏導，避免非均勻流控梯度警告 (X4121)
    float hc = 0.0; float2 rg = 0.0;
    if (is_rain_sc && extra_params.y > 0.002) { hc = inside ? rain_h(dip_pos, pill_sz, t, st) * ((is_sleet_sc ? 0.72 : 1.0) * lerp(0.42, 1.0, saturate(surface.x))) : 0.0; rg = float2(ddx(hc), ddy(hc)) * ds; }
    if (!inside) return bc;

    float3 col = bc.rgb; float out_a = bc.a, base_lum = dot(bc.rgb / max(out_a, 1e-4), float3(0.299, 0.587, 0.114));
    float cur_safe = is_dark ? smoothstep(0.42, 0.22, base_lum) : smoothstep(0.20, 0.56, base_lum);

    // 1. 霧／霾／沙塵邊緣 4-tap 柔焦
    if (is_atmos_sc && fade > 0.002) {
        float bm = saturate(smoothstep(28.0, 0.0, d_in) * 0.78 + smoothstep(0.58, 1.0, uv_n.y) * 0.30) * fade * lerp(0.18, 1.0, cur_safe);
        [branch] if (bm > 0.02) {
            float2 step_uv = (sc == 10 ? 2.2 : 1.9) * ds * copy_rect.zw;
            float4 s1 = src_tex.SampleLevel(src_samp, clamp_uv(base_uv + float2(step_uv.x, 0.0)), 0), s2 = src_tex.SampleLevel(src_samp, clamp_uv(base_uv - float2(step_uv.x, 0.0)), 0);
            float4 s3 = src_tex.SampleLevel(src_samp, clamp_uv(base_uv + float2(0.0, step_uv.y)), 0), s4 = src_tex.SampleLevel(src_samp, clamp_uv(base_uv - float2(0.0, step_uv.y)), 0);
            col = lerp(col, (col * 2.0 + s1.rgb + s2.rgb + s3.rgb + s4.rgb) / 6.0, bm * 0.56 * smoothstep(0.25, 0.75, min(min(s1.a, s2.a), min(s3.a, s4.a))));
        }
    }
    // 2. 雪／暴雪／凍雨／雪後殘霜：氣溫連動冰晶窗霜折射
    if (is_snow_sc || is_sleet_sc || surface.y > 0.015) {
        float cold_k = saturate((6.0 - env_params.y) / 16.0), bl = is_snow_sc ? st : 0.0, sn = saturate(surface.y);
        float frost_amt = is_snow_sc ? max(fade, sn * surf_fade) : (is_sleet_sc ? max(fade * 0.62, sn * surf_fade) : sn * surf_fade);
        float grow = is_snow_sc ? lerp(0.32, 1.0, sn) : (is_sleet_sc ? lerp(0.45, 0.80, sn) : sn);
        float wb = (is_sleet_sc && !is_snow_sc) ? 8.2 : (11.5 + bl * 2.5), wc = (is_sleet_sc && !is_snow_sc) ? 7.5 : (12.5 + bl * 2.5);
        float eb = smoothstep((wb + saturate(length((uv_n - 0.5) * float2(1.45, 1.65)) - 0.50) * wc) * grow * lerp(0.68, 1.24, cold_k), 0.0, d_in) * lerp(1.0, is_sleet_sc ? 0.35 : 0.38, (is_sleet_sc ? 1.0 : max(bl, 0.35)) * smoothstep(0.68, 0.94, uv_n.y)) * grow;
        [branch] if (eb > 0.005 && frost_amt > 0.002) {
            float2 p1 = dip_pos * 0.145, wp = float2(vnoise(p1 + float2(2.3, 7.1)), vnoise(p1 + float2(11.7, 4.9)));
            float cv = frost_at(dip_pos, wp, t, lerp(1.45, 2.35, cold_k)), fm = smoothstep(0.28 - bl * 0.05 - cold_k * 0.04, 0.82, eb + (cv - 0.48) * 0.60) * eb * frost_amt * lerp(0.28, 1.0, cur_safe);
            if (fm > 0.004) {
                float2 fp = dip_pos * 0.62 + wp * 2.5 + float2(0.0, t * 0.03); float n0 = vnoise(fp);
                float2 fg = float2(vnoise(fp + float2(0.4, 0.0)) - n0, vnoise(fp + float2(0.0, 0.4)) - n0) * 1.4;
                float4 rf = src_tex.SampleLevel(src_samp, clamp_uv(base_uv + fg * ((lerp(3.2, 5.8, cold_k) + bl * 1.4) * ds * fm) * copy_rect.zw), 0);
                col = tint_pm(lerp(col, rf.rgb, fm * 0.68 * smoothstep(0.15, 0.65, min(rf.a, out_a))), is_dark ? float3(0.80, 0.92, 1.0) : float3(0.90, 0.96, 1.0), fm * (is_dark ? 0.28 : 0.22), out_a);
                float sr = hash12(floor(dip_pos * 0.45) + float2(5.1, 19.7)), spk = safe_pow(saturate(cv), 2.4 + cold_k * 0.8) * (0.18 + 0.08 * cold_k) + step(0.86 - bl * 0.05 - cold_k * 0.03, sr) * safe_pow(saturate(0.5 + 0.5 * sin(t * 2.4 + sr * 40.0)), 6.0) * 0.44;
                col = add_pm(col, float3(0.92, 0.98, 1.0) * (spk * fm), out_a);
            }
        }
    }
    // 3. 滑落水滴 RGB 色散折射（深淺色雙重護字＋閃電反光；亮字區跳過 3-tap 採樣）
    if (is_rain_sc && hc > 0.004 && fade > 0.002) {
        float m = smoothstep(0.01, 0.22, hc) * fade, drop_safe = 0.0;
        [branch] if (cur_safe > 0.01) {
            float2 off = -rg * ((is_sleet_sc ? 7.2 : (9.2 + st * 2.2)) * fade * ds * cur_safe);
            float ol = length(off), mo = 15.0 * ds; if (ol > mo) off *= mo / ol;
            float4 sr = src_tex.SampleLevel(src_samp, clamp_uv(base_uv + off * 1.08 * copy_rect.zw), 0), sg = src_tex.SampleLevel(src_samp, clamp_uv(base_uv + off * copy_rect.zw), 0), sb = src_tex.SampleLevel(src_samp, clamp_uv(base_uv + off * 0.92 * copy_rect.zw), 0);
            float sg_lum = dot(sg.rgb / max(sg.a, 1e-4), float3(0.299, 0.587, 0.114));
            drop_safe = is_dark ? min(cur_safe, smoothstep(0.44, 0.22, sg_lum)) : min(cur_safe, smoothstep(0.20, 0.56, sg_lum));
            col = lerp(col, float3(sr.r, sg.g, sb.b), m * drop_safe * smoothstep(0.15, 0.65, min(sg.a, out_a)));
            col *= 1.0 - smoothstep(0.55, 0.06, hc) * saturate(rg.y * 0.9 + 0.35) * accent_col.a * m * drop_safe;
        }
        float3 N = normalize(float3(-rg.x * 2.1, -rg.y * 2.1, 1.0));
        float ndl = saturate(dot(N, normalize(float3(-0.46, -0.74, 0.49)))), sps = safe_pow(ndl, 26.0), spf = safe_pow(ndl, 6.0) * 0.16, ca = safe_pow(saturate(dot(N, normalize(float3(0.24, 0.78, 0.58)))), 10.0) * 0.22;
        float fl = (env_params.z > 0.01) ? storm_pulse(t) * saturate(env_params.z) : 0.0;
        col = clamp(col + (float3(0.95, 0.98, 1.0) * (cloud_hi.a * (sps + spf) + ca * 0.36) + float3(0.84, 0.93, 1.0) * (fl * (sps * 0.85 + spf * 0.95))) * m * lerp(0.12, 1.0, drop_safe) * out_a, 0.0, out_a);
    }
    // 4. 雨後殘留水珠平滑蒸發
    float res_w = is_rain_sc ? (surf_fade * saturate(1.0 - fade_mod)) : surf_fade;
    [branch] if (surface.x > 0.015 && res_w > 0.002) {
        float wet = saturate(surface.x), edge_w = smoothstep(0.32, 0.92, uv_n.y) * 0.72 + exp(-d_in * 0.12) * 0.65;
        if (edge_w > 0.02) {
            float b = max(bead_layer(dip_pos, t * 0.6, 24.0, lerp(0.88, 0.50, wet), 0.16, saturate(wet * 1.4), 11.0), bead_layer(dip_pos + float2(9.5, 11.0), t * 0.5, 16.0, lerp(0.92, 0.64, wet), 0.16, saturate(wet * 1.4), 23.0) * 0.70);
            if (b > 0.015) col = add_pm(col, float3(0.92, 0.97, 1.0) * (smoothstep(0.04, 0.52, b) * saturate(edge_w) * res_w * lerp(0.24, 1.0, cur_safe) * 0.28), out_a);
        }
    }
    return float4(clamp(col, 0.0, out_a), out_a);
}
