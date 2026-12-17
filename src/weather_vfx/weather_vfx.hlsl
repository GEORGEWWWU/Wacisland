// Wacisland 資料驅動 HyperOS 3 全 16 場景後處理 Shader (HLSL SM 5.0)
// 場景：0=晴日 1=晴夜 2=日多雲 3=夜多雲 4=陰天 5=白霧 6=雨天 7=雷雨 8=下雪
//       9=霧霾 10=沙塵暴 11=暴雨 12=凍雨 13=冰雹 14=暴雪 15=大風
// 色盤與明暗權重由 Rust CBuffer 統一插值注入；嚴守 DirectComposition Premultiplied Alpha。

cbuffer WeatherVfxParams : register(b0) {
    float4 pill_rect, copy_rect, copy_bounds;
    float4 anim_params;   // (time_sec, intensity, is_dark, scene_id 0..15)
    float4 extra_params;  // (moon_phase, blend_fade, intensity_flag, sub_mode)
    float4 sky_top, sky_bot, cloud_lo, cloud_hi, accent_col, cloud_cfg;
    float4 celestial;     // (cx, cy, visibility, warm_tint)
    float4 surface;       // (wetness, snow_cover, mist_linger, dust_cover)
};

Texture2D<float4> src_tex : register(t0);
SamplerState src_samp : register(s0);

struct VfxCtx {
    float3 rgb; float out_a; float2 base_uv, dip_pos, pill_sz, uv_n;
    float aspect, d_in, dpi_scale, fade, surf_fade, bg_protect, t;
};

static const float2x2 FBM_ROT = float2x2(0.80, -0.60, 0.60, 0.80);

float4 vs_weather(uint vi : SV_VertexID) : SV_Position {
    float2 uv = float2((vi << 1) & 2, vi & 2);
    return float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
}

// 共用數學、雜訊、空間網格粒子、體積雲與 Premultiplied Alpha 工具
float sq(float x) { return x * x; }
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

float sd_rrect(float2 p, float2 hs, float r) { float2 q = abs(p) - (hs - r); return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r; }
float storm_pulse(float t) {
    float ph = frac(t / 5.4);
    return saturate((exp(-sq((ph - 0.12) / 0.016)) + exp(-sq((ph - 0.165) / 0.024)) * 0.62) * (0.68 + 0.32 * hash12(float2(floor(t / 5.4), 19.3))));
}
float3 add_pm(float3 b, float3 a, float oa) { return clamp(b + a * (0.42 * oa + 0.58 * max(oa - b, 0.0)), 0.0, oa); }
float3 tint_pm(float3 b, float3 tc, float amt, float oa) { return clamp(lerp(b, tc * oa, saturate(amt)), 0.0, oa); }
float dither8(float2 p, float t) { return (hash12(p + frac(t) * 17.3) - 0.5) * (1.2 / 255.0); }
float2 clamp_uv(float2 uv) { return clamp(uv, 0.5 * copy_rect.zw, (copy_bounds.xy - 0.5) * copy_rect.zw); }

// 統一空間網格隨機點位移查詢（供微星塵、靜態水珠、雪花 Bokeh、霧微塵共用）
float2 cell_delta(float2 p, float2 cell, float jit, float2 seed, out float2 rnd) {
    rnd = hash22(floor(p / cell) + seed);
    return (frac(p / cell) - 0.5 - (rnd - 0.5) * jit) * cell;
}

float sample_cloud(float2 p, float t, float spd, float cov) {
    float2 dr = float2(-t * spd, sin(t * 0.07) * 0.06);
    float w = fbm2(p * 0.68 + dr * 0.48);
    return smoothstep(cov, cov + 0.44, fbm3(p + dr + float2(w * 0.68, (w - 0.5) * 0.42)));
}
float2 sample_cloud_lit(float2 p, float t, float spd, float cov, float2 loff) {
    float2 dr = float2(-t * spd, sin(t * 0.07) * 0.06);
    float w = fbm2(p * 0.68 + dr * 0.48);
    float2 wp = p + dr + float2(w * 0.68, (w - 0.5) * 0.42);
    return float2(smoothstep(cov, cov + 0.44, fbm3(wp)), smoothstep(cov, cov + 0.44, fbm3(wp + loff)));
}

// 攝影級連續物理太陽 PSF（晴天／日間多雲共用，支援真實弧線方向與晨昏色溫）
float3 eval_sun(float2 dl, float d, float ang, float t, float tr, float warm, float2 fwd_dir) {
    float fwd = 0.38 + 0.62 * smoothstep(-0.35, 0.72, dot(dl / max(d, 1e-4), fwd_dir));
    float core = (smoothstep(0.082, 0.016, d) * 0.62 + exp(-sq(d / 0.068)) * 1.25) * tr;
    float cor = (0.56 / (1.0 + pow(d / 0.108, 2.35)) + 0.28 / (1.0 + pow(d / 0.245, 2.10))) * (0.40 + 0.60 * tr) * (0.96 + 0.04 * sin(t * 0.92));
    float mie = (exp(-d * 1.95) * 0.38 + exp(-d * 0.85) * 0.18) * (0.50 + 0.50 * tr);
    float sp = (pow(abs(cos((ang - 0.30) * 3.0)), 10.0) * 0.65 + pow(abs(cos((ang + 0.18) * 6.0)), 16.0) * 0.35)
        * smoothstep(0.060, 0.22, d) * exp(-d * 2.20) * fwd * (0.88 + 0.12 * sin(t * 0.72 + ang * 2.0)) * tr * 0.36;
    float3 raw = lerp(float3(1.0, 0.996, 0.985), float3(1.0, 0.94, 0.82), warm * 0.55) * core
        + lerp(float3(1.0, 0.965, 0.885), float3(1.0, 0.74, 0.44), warm) * (cor + sp)
        + lerp(float3(0.84, 0.92, 1.0), float3(1.0, 0.78, 0.56), warm * 0.72) * mie;
    return raw / (1.0 + raw * 0.34);
}

// 真實天文 3D 球面月相（陰晴圓缺＋雙層月海＋地球照＋冷銀薄暈，晴夜／夜間多雲共用）
float3 eval_moon(VfxCtx c, inout float3 col, float2 muv, float mr, float phase, float tr, out float hsc, out float dm, out float2 md) {
    md = (c.uv_n - muv) * float2(c.aspect, 1.0); dm = length(md);
    float2 ml = md / mr; float phi = phase * 6.2831853, illum = 0.5 - 0.5 * cos(phi), daa = smoothstep(1.035, 0.935, length(ml));
    float3 body = 0.0;
    if (daa > 0.001) {
        float nz = sqrt(max(1.0 - dot(ml, ml), 0.0));
        float3 ns = float3(ml.x, -ml.y, nz);
        float ndl = dot(ns, normalize(float3(sin(phi), 0.18, -cos(phi)))), lit = smoothstep(-0.08, 0.20, ndl);
        float maria = saturate(smoothstep(0.28, 0.72, fbm2(ns.xy * 2.8 + float2(1.4, -0.7))) * 0.80 + fbm2(ns.xy * 7.6 + float2(5.2, 3.1)) * 0.20);
        col = tint_pm(col, float3(0.04, 0.06, 0.13), daa * (1.0 - lit * 0.92) * c.bg_protect * c.fade * 0.68 * tr, c.out_a);
        float nrim = pow(1.0 - nz, 2.2) * smoothstep(-0.22, 0.30, ns.x * 0.7 + ns.y * 0.7) * (1.0 - smoothstep(0.02, 0.12, illum));
        float3 es = float3(0.18, 0.26, 0.42) * (0.14 + 0.12 * maria) * (0.45 + 0.55 * (1.0 - nz)) * (1.0 - lit * 0.85);
        body = (lerp(float3(0.50, 0.58, 0.74), float3(0.84, 0.90, 0.98), maria) * (lit * (0.72 + 0.28 * saturate(ndl)) * pow(max(nz, 0.001), 0.26) * 0.54)
            + es + float3(0.58, 0.70, 0.90) * (nrim * 0.28)) * daa * tr;
    }
    hsc = 0.26 + 0.74 * illum;
    return body + float3(0.64, 0.78, 0.98) * (exp(-max(dm - mr * 0.78, 0.0) * 7.2) * 0.17 * hsc * (0.96 + 0.04 * sin(c.t * 0.7)) * (0.45 + 0.55 * tr))
        + float3(0.46, 0.64, 0.94) * (exp(-dm * 2.5) * 0.055 * hsc * (0.50 + 0.50 * tr));
}

float3 eval_stars(VfxCtx c, float vis, float cut, float st) {
    if (vis <= 0.10) return 0.0;
    float2 sr; float2 d = cell_delta(c.dip_pos * 0.28, float2(1, 1), 0.55, float2(13.1, 47.7), sr);
    if (sr.x <= cut) return 0.0;
    float tw = 0.38 + 0.62 * (0.5 + 0.5 * sin(c.t * (1.15 + sr.y * 2.3) + sr.x * 31.0));
    return (sr.y > 0.65 ? float3(0.84, 0.92, 1.0) : float3(1.0, 0.96, 0.88)) * (smoothstep(0.24, 0.02, length(d)) * tw * vis * st * c.bg_protect * c.fade);
}

// 雨天 / 雷雨（6 & 7）：積雨雲 ＋ 雲內爆閃 ＋ 單調蛇行玻璃水滴與 RGB 色散折射
float sliding_drop(float2 p, float t, float2 cell, float spd, float sc, float cut, float sd) {
    float cr = hash12(float2(floor(p.x / cell.x) + sd, sd * 1.7 + 3.1)), cs = spd * (0.78 + 0.44 * cr);
    float2 sh = float2(p.x, p.y - (t * cs + cr * 2.3) * cell.y);
    float2 rnd = hash22(floor(sh / cell) + float2(sd * 13.7, sd * 7.3));
    if (rnd.x < cut) return 0.0;
    float wt = (t * cs + rnd.y) * 6.2831853, wa = p.y * 0.085 + rnd.x * 19.0;
    float2 d = (frac(sh / cell) - 0.5 - float2((rnd.x - 0.5) * 0.34 + (sin(wa) * 0.65 + sin(wa * 2.3 + rnd.y * 6.28) * 0.35) * 0.11, -0.105 * sin(wt) - 0.018 * sin(2.0 * wt))) * cell;
    float rm = (2.7 + 1.65 * rnd.y) * sc;
    float md = pow(smoothstep(1.0, 0.12, length(float2(d.x * (1.0 + saturate(-d.y / (rm * 2.2)) * 0.48), d.y * 0.80)) / rm), 0.72);
    float tl = cell.y * (0.48 + 0.18 * rnd.y), ty = -d.y, tr = 0.0;
    if (ty > 0.0 && ty < tl) {
        float u = ty / tl, ss = 7.5 * sc;
        tr = max(smoothstep(1.0, 0.0, abs(d.x) / max(rm * 0.42 * (1.0 - u * 0.82), 0.35)) * pow(saturate(1.0 - u), 1.55) * 0.46,
                 smoothstep(1.0, 0.15, length(float2(d.x, (frac(ty / ss + rnd.x * 5.0) - 0.5) * ss)) / (rm * 0.28)) * pow(saturate(1.0 - u), 0.9) * 0.55);
    }
    return max(md, tr);
}

float static_bead(float2 p, float t, float cs, float cut, float sd) {
    float2 rnd; float2 d = cell_delta(p, float2(cs, cs), 0.52, float2(sd * 19.3, sd * 31.7), rnd);
    if (rnd.x < cut) return 0.0;
    return smoothstep(1.0, 0.12, length(float2(d.x, d.y * 0.88)) / ((1.15 + 1.35 * rnd.y) * (0.86 + 0.14 * sin(t * (0.55 + rnd.y * 0.7) + rnd.x * 18.0)))) * 0.62;
}

float residual_bead(float2 p, float t, float cs, float cut_dry, float cut_wet, float wet, float sd) {
    float2 rnd; float2 d = cell_delta(p, float2(cs, cs), 0.52, float2(sd * 19.3, sd * 31.7), rnd);
    float thr = lerp(cut_dry, cut_wet, wet);
    float life = smoothstep(thr, thr + 0.16, rnd.x) * saturate(wet * 1.4);
    if (life <= 0.005) return 0.0;
    float rad = (1.15 + 1.35 * rnd.y) * (0.45 + 0.55 * life) * (0.86 + 0.14 * sin(t * (0.55 + rnd.y * 0.7) + rnd.x * 18.0));
    return smoothstep(1.0, 0.12, length(float2(d.x, d.y * 0.88)) / max(rad, 0.35)) * 0.62 * life;
}

float rain_h(float2 p, float2 sz, float t, float st) {
    float spd = st > 0.5 ? 1.28 : 1.0;
    float h = max(max(sliding_drop(p, t, float2(34, 118), 0.30 * spd, 1.0, st > 0.5 ? 0.32 : 0.42, 1.0),
                      sliding_drop(p + float2(17, 52), t, float2(26, 92), 0.22 * spd, 0.74, st > 0.5 ? 0.36 : 0.48, 5.0) * 0.86),
                  max(static_bead(p, t, 22.0, st > 0.5 ? 0.46 : 0.54, 11.0), static_bead(p + float2(9.5, 11), t, 14.0, 0.68, 23.0) * 0.72));
    if (p.y <= 16.0 && p.x >= 16.0 && p.x <= sz.x - 16.0) {
        float sid = floor(p.x / 18.0), r1 = hash12(float2(sid, 41.3));
        if (r1 >= 0.35) {
            float r2 = hash12(float2(sid, 97.1));
            float2 d = p - float2((sid + 0.25 + 0.5 * r2) * 18.0, 2.6 + r2 * 2.2 + (0.5 + 0.5 * sin(t * (0.7 + r1 * 0.8) + sid * 2.1)) * 2.4);
            h = max(h, smoothstep(1.0, 0.12, length(float2(d.x, d.y * 0.78)) / (1.8 + r1 * 1.45)) * 0.88);
        }
    }
    return h;
}

// 冰雹（13）：獨立極簡強對流雲光 ＋ 硬質邊緣寒光 ＋ 密集細碎冰晶反光點
float4 eval_hail(VfxCtx c) {
    float2 cl = sample_cloud_lit(float2(c.uv_n.x * c.aspect * 1.35, c.uv_n.y * 1.55) + float2(2.7, 1.1), c.t, cloud_cfg.y, cloud_cfg.w, float2(0.06, -0.10));
    float rel = saturate((cl.x - cl.y) * 2.1 + 0.42);
    float3 col = tint_pm(c.rgb, lerp(cloud_lo.rgb, cloud_hi.rgb, rel), smoothstep(0.92, 0.04, c.uv_n.y) * cl.x * c.bg_protect * c.fade * cloud_lo.a, c.out_a);
    float rim = exp(-c.d_in * 0.34) * (0.22 + 0.16 * smoothstep(0.45, 0.0, c.uv_n.y));
    float2 hr; float2 hd = cell_delta(c.dip_pos, float2(24, 20), 0.58, float2(37.1, 83.7), hr);
    float glint = hr.x > 0.62 ? smoothstep(1.0, 0.08, length(hd) / (1.5 + hr.y * 1.4)) * (0.55 + 0.45 * sin(c.t * (3.6 + hr.y * 2.5) + hr.x * 20.0)) : 0.0;
    return float4(add_pm(col, accent_col.rgb * ((rim * 0.58 + glint * 0.40 * c.bg_protect) * c.fade), c.out_a), c.out_a);
}

// 雨天(6) / 雷雨(7) / 暴雨(11) / 凍雨(12)：單次 rain_h ＋ 硬體 ddx/ddy 偏導（省 67% 算力與 3x 著色器體積）
float4 eval_rain_storm(VfxCtx c, float st, float sub_mode) {
    float3 col = c.rgb; float fl = (sub_mode > 0.5 && sub_mode < 1.5) ? storm_pulse(c.t) : 0.0;
    bool is_sleet = sub_mode > 1.5;
    float2 cl = sample_cloud_lit(float2(c.uv_n.x * c.aspect * 1.35, c.uv_n.y * 1.55) + float2(2.7, 1.1), c.t, cloud_cfg.y, cloud_cfg.w, float2(0.06, -0.10));
    float rel = saturate((cl.x - cl.y) * 2.1 + 0.42);
    col = tint_pm(col, lerp(cloud_lo.rgb, cloud_hi.rgb, rel), smoothstep(0.92, 0.04, c.uv_n.y) * cl.x * c.bg_protect * c.fade * cloud_lo.a, c.out_a);
    if (fl > 0.01) {
        float db = length((c.uv_n - float2(0.58 + hash12(float2(floor(c.t / 5.4), 7.1)) * 0.28, 0.16)) * float2(c.aspect, 1.15));
        col = add_pm(col, accent_col.rgb * (fl * (exp(-db * 1.45) * (0.38 + 0.85 * cl.x * (0.45 + 0.55 * rel)) * 0.44 + exp(-db * 2.4) * 0.24 + exp(-c.d_in * 0.20) * 0.16) * c.fade), c.out_a);
    }
    if (is_sleet) {
        float bot_keep = lerp(1.0, 0.35, smoothstep(0.68, 0.94, c.uv_n.y));
        float eb = smoothstep(8.2 + saturate(length((c.uv_n - 0.5) * float2(1.45, 1.65)) - 0.52) * 7.5, 0.0, c.d_in) * bot_keep;
        if (eb > 0.01) {
            float cv = fbm2(c.dip_pos * 0.22 + float2(2.3, 7.1));
            float fm = smoothstep(0.30, 0.85, eb + (cv - 0.50) * 0.42) * eb * c.fade * c.bg_protect;
            col = tint_pm(col, cloud_lo.rgb, fm * cloud_lo.a, c.out_a);
            col = add_pm(col, float3(0.88, 0.96, 1.0) * (pow(saturate(cv), 2.6) * 0.18 * fm), c.out_a);
        }
    }
    float hs = (is_sleet ? 0.72 : 1.0) * lerp(0.42, 1.0, saturate(surface.x));
    float hc = rain_h(c.dip_pos, c.pill_sz, c.t, st) * hs;
    float2 g = float2(ddx(hc), ddy(hc)) * c.dpi_scale;
    if (hc <= 0.004) return float4(add_pm(col, float3(0.78, 0.90, 1.0) * (exp(-c.d_in * 0.55) * smoothstep(0.30, 0.0, c.uv_n.y) * 0.09 * c.fade), c.out_a), c.out_a);
    float m = smoothstep(0.01, 0.22, hc) * c.fade;
    float base_lum = dot(c.rgb / max(c.out_a, 1e-4), float3(0.299, 0.587, 0.114));
    float cur_safe = anim_params.z > 0.5 ? smoothstep(0.42, 0.22, base_lum) : c.bg_protect;
    float2 off = -g * ((is_sleet ? 7.2 : (9.2 + st * 2.2)) * c.fade * c.dpi_scale * cur_safe);
    float ol = length(off), mo = 15.0 * c.dpi_scale; if (ol > mo) off *= mo / ol;
    float4 sr = src_tex.SampleLevel(src_samp, clamp_uv(c.base_uv + off * 1.08 * copy_rect.zw), 0);
    float4 sg = src_tex.SampleLevel(src_samp, clamp_uv(c.base_uv + off * copy_rect.zw), 0);
    float4 sb = src_tex.SampleLevel(src_samp, clamp_uv(c.base_uv + off * 0.92 * copy_rect.zw), 0);
    float sg_lum = dot(sg.rgb / max(sg.a, 1e-4), float3(0.299, 0.587, 0.114));
    float drop_safe = anim_params.z > 0.5 ? min(cur_safe, smoothstep(0.44, 0.22, sg_lum)) : c.bg_protect;
    col = lerp(col, float3(sr.r, sg.g, sb.b), m * drop_safe * smoothstep(0.15, 0.65, min(sg.a, c.out_a)));
    float3 N = normalize(float3(-g.x * 2.1, -g.y * 2.1, 1.0));
    float ndl = saturate(dot(N, normalize(float3(-0.46, -0.74, 0.49)))), sps = pow(ndl, 26.0), spf = pow(ndl, 6.0) * 0.16;
    float ca = pow(saturate(dot(N, normalize(float3(0.24, 0.78, 0.58)))), 10.0) * 0.22;
    col *= 1.0 - smoothstep(0.55, 0.06, hc) * saturate(g.y * 0.9 + 0.35) * accent_col.a * m * drop_safe;
    float3 hl = (float3(0.95, 0.98, 1.0) * (cloud_hi.a * (sps + spf) + ca * 0.36) + float3(0.84, 0.93, 1.0) * (fl * (sps * 0.85 + spf * 0.95))) * m * lerp(0.12, 1.0, drop_safe) * c.out_a;
    return float4(clamp(col + hl, 0.0, c.out_a), c.out_a);
}

// 下雪（8）與暴雪（14）：冬日雲霧 ＋ 輕量冰晶窗霜折射 ＋ 雙景深失焦雪花 Bokeh
float frost_at(float2 p, float2 w, float t) {
    return saturate(pow(saturate(1.0 - abs(fbm2(p * 0.225 + w * 1.75) * 2.0 - 1.0)), 1.9) * 0.74 + vnoise(p * 0.62 + w * 2.5 + float2(0, t * 0.03)) * 0.34);
}
float bokeh_snow(float2 p, float t, float2 cell, float spd, float wind, float rm, float rs, float cut, float sd) {
    float2 rnd; float2 d = cell_delta(p - float2(sin(t * 0.46 + p.y * 0.016 + sd) * 12.0 - t * wind, t * spd), cell, 0.50, float2(sd * 17.3, sd * 41.9), rnd);
    if (rnd.x < cut) return 0.0;
    float r = length(d) / (rm + rnd.y * rs);
    return (smoothstep(1.0, 0.18, r) * 0.46 + exp(-r * r * 2.6) * 0.42) * (0.68 + 0.32 * sin(t * (1.2 + rnd.y) + rnd.x * 14.0));
}

float4 eval_snow(VfxCtx c, float blizz) {
    float wc = sample_cloud(float2(c.uv_n.x * c.aspect * (1.15 - blizz * 0.28), c.uv_n.y * (1.55 + blizz * 0.35)) + float2(4.2, 0.8), c.t, cloud_cfg.x, cloud_cfg.z);
    float3 col = tint_pm(c.rgb, sky_top.rgb, (sky_top.a + wc * (0.14 + blizz * 0.12)) * smoothstep(1.05, 0.08, c.uv_n.y) * c.bg_protect * c.fade, c.out_a);
    float text_safe = lerp(1.0, 0.38, blizz * smoothstep(0.68, 0.94, c.uv_n.y));
    float snow_grow = lerp(0.32, 1.0, saturate(surface.y));
    float eb = smoothstep(((12.0 + blizz * 2.5) + saturate(length((c.uv_n - 0.5) * float2(1.45, 1.65)) - 0.50) * (13.0 + blizz * 2.5)) * snow_grow, 0.0, c.d_in) * text_safe * snow_grow;
    if (eb > 0.005) {
        float2 p1 = c.dip_pos * 0.145, wp = float2(vnoise(p1 + float2(2.3, 7.1)), vnoise(p1 + float2(11.7, 4.9)));
        float cv = frost_at(c.dip_pos, wp, c.t), fm = smoothstep(0.28 - blizz * 0.05, 0.82, eb + (cv - 0.48) * 0.60) * eb * c.fade * lerp(0.32, 1.0, c.bg_protect);
        if (fm > 0.004) {
            float2 fp = c.dip_pos * 0.62 + wp * 2.5 + float2(0, c.t * 0.03);
            float n0 = vnoise(fp);
            float2 g = float2(vnoise(fp + float2(0.4, 0)) - n0, vnoise(fp + float2(0, 0.4)) - n0) * 1.4;
            float4 rf = src_tex.SampleLevel(src_samp, clamp_uv(c.base_uv + g * ((4.6 + blizz * 1.4) * c.dpi_scale * fm) * copy_rect.zw), 0);
            col = tint_pm(lerp(col, rf.rgb, fm * 0.68 * smoothstep(0.15, 0.65, min(rf.a, c.out_a))), cloud_lo.rgb, fm * cloud_lo.a, c.out_a);
            float sr = hash12(floor(c.dip_pos * 0.45) + float2(5.1, 19.7));
            col = add_pm(col, float3(0.92, 0.98, 1.0) * ((pow(saturate(cv), 3.0) * 0.20 + step(0.86 - blizz * 0.05, sr) * pow(0.5 + 0.5 * sin(c.t * 2.4 + sr * 40.0), 6.0) * 0.44) * fm), c.out_a);
        }
    }
    float snow_lum = dot(c.rgb / max(c.out_a, 1e-4), float3(0.299, 0.587, 0.114));
    float snow_safe = anim_params.z > 0.5 ? smoothstep(0.44, 0.22, snow_lum) : c.bg_protect;
    float bk = (bokeh_snow(c.dip_pos, c.t, float2(58, 52), 20.0 + blizz * 16.0, 7.5 + blizz * 28.0, 2.1 + blizz * 0.3, 1.8, 0.52 - blizz * 0.12, 2.0) * 0.62
        + bokeh_snow(c.dip_pos, c.t, float2(104, 88), 30.0 + blizz * 24.0, 12.0 + blizz * 42.0, 4.2 + blizz * 0.6, 3.2, 0.64 - blizz * 0.10, 9.0) * 0.72) * c.fade * lerp(0.14, 1.0, snow_safe);
    if (bk > 0.003) col = add_pm(col, cloud_hi.rgb * (cloud_hi.a * bk), c.out_a);
    float tf = exp(-max(c.dip_pos.y, 0.0) * 0.32) * smoothstep(18, 52, c.dip_pos.x) * smoothstep(18, 52, c.pill_sz.x - c.dip_pos.x);
    return float4(add_pm(col, accent_col.rgb * (tf * accent_col.a * c.fade * lerp(0.35, 1.0, c.bg_protect)), c.out_a), c.out_a);
}

// 大風／強風／颱風（15）：壓低疾走厚雲 ＋ 長幅平行柔光風壓波 ＋ 橫吹低空水霧層
float4 eval_windy(VfxCtx c) {
    float3 col = tint_pm(c.rgb, lerp(sky_top.rgb, sky_bot.rgb, c.uv_n.y), sky_top.a * c.bg_protect * c.fade, c.out_a);
    // 壓低厚雲牆：大幅水平動態拉伸，高速自右向左奔湧
    float2 cp = float2(c.uv_n.x * c.aspect * 0.52, c.uv_n.y * 2.75);
    float cf = sample_cloud(cp + float2(2.4, 0.9), c.t, cloud_cfg.x, cloud_cfg.z);
    float2 cn = sample_cloud_lit(cp * float2(1.08, 1.25) + float2(8.6, 3.2), c.t, cloud_cfg.y, cloud_cfg.w, float2(0.16, -0.06));
    float lit = saturate((cn.x - cn.y) * 2.4 + 0.36);
    col = tint_pm(col, lerp(cloud_lo.rgb, cloud_hi.rgb, lit), saturate(cf * 0.56 + cn.x * 0.78) * smoothstep(1.02, 0.02, c.uv_n.y) * cloud_hi.a * c.bg_protect * c.fade, c.out_a);
    // 長幅平行風壓波（微斜 10° 橫掃大氣霧帶，柔和寬幅，絕非彎曲線條）
    float sy = c.uv_n.y - (c.uv_n.x - 0.5) * 0.16;
    float gust = fbm2(float2(c.uv_n.x * c.aspect * 0.85 + c.t * 0.72, sy * 4.2));
    float w1 = exp(-sq((sy - 0.24) / 0.085)) * smoothstep(0.28, 0.76, gust);
    float w2 = exp(-sq((sy - 0.54) / 0.095)) * smoothstep(0.24, 0.78, fbm2(float2(c.uv_n.x * c.aspect * 0.95 + c.t * 0.92 + 5.1, sy * 3.6)));
    float w3 = exp(-sq((sy - 0.82) / 0.090)) * smoothstep(0.32, 0.80, gust) * 0.65;
    float mist = smoothstep(0.34, 0.84, fbm2(float2(c.uv_n.x * c.aspect * 1.15 + c.t * 1.15, c.uv_n.y * 5.8))) * 0.18;
    // 迎風面（右側＋頂緣）冷青風壓邊緣光暈
    float rim = exp(-c.d_in * 0.38) * (0.16 + 0.18 * smoothstep(0.35, 1.0, c.uv_n.x));
    float wave = (w1 * 0.34 + w2 * 0.30 + w3 * 0.22 + mist) * lerp(0.22, 1.0, c.bg_protect);
    return float4(add_pm(col, accent_col.rgb * ((wave + rim) * accent_col.a * c.fade) + dither8(c.dip_pos, c.t), c.out_a), c.out_a);
}

// 晴日（0）/ 晴夜（1）/ 多雲日夜＆陰天（2..4）/ 霧霾（5）
float4 eval_clear_day(VfxCtx c) {
    float warm = saturate(celestial.w);
    float3 st_col = lerp(sky_top.rgb, float3(0.86, 0.52, 0.32), warm * 0.42);
    float3 sb_col = lerp(sky_bot.rgb, float3(1.00, 0.72, 0.44), warm * 0.54);
    float3 col = tint_pm(c.rgb, lerp(st_col, sb_col, c.uv_n.y), sky_top.a * c.bg_protect * c.fade, c.out_a);
    float2 su = celestial.xy, dl = (c.uv_n - su) * float2(c.aspect, 1.0), cp = float2(c.uv_n.x * c.aspect * 0.974 - c.uv_n.y * 0.225, c.uv_n.x * c.aspect * 0.225 + c.uv_n.y * 0.974);
    float dist = length(dl), ang = atan2(dl.y, dl.x), wp = fbm2(cp * float2(0.95, 2.35) + float2(-c.t * 0.018, 0));
    float cir = smoothstep(0.40, 0.78, fbm3(cp * float2(1.08, 5.20) + float2(-c.t * 0.024, wp * 0.72)) * 0.56 + fbm2(cp * float2(0.60, 2.95) + float2(-c.t * 0.038 + 4.7, wp * 0.45 + 1.9)) * 0.44) * (0.28 + 0.72 * smoothstep(1.08, 0.10, c.uv_n.y));
    float3 cir_col = lerp(accent_col.rgb, lerp(float3(1.0, 0.99, 0.97), float3(1.0, 0.84, 0.64), warm * 0.75), 0.38 + 0.62 * exp(-dist * 1.40));
    col = add_pm(col, cir_col * (cir * accent_col.a * c.bg_protect * c.fade), c.out_a);
    float2 fdir = normalize(float2(0.50, 0.58) - su);
    float hr = clamp(c.aspect * 0.33, 0.56, 0.80);
    float am = (0.40 + 0.60 * smoothstep(-0.35, 0.72, dot(dl / max(dist, 1e-4), fdir))) * (0.88 + 0.12 * sin(ang * 3.0 - c.t * 0.22)) * (0.95 + 0.05 * sin(c.t * 0.80));
    float3 rb = (float3(1.0,0.58,0.50)*exp(-sq((dist-(hr-0.044))/0.058))*0.56 + float3(0.92,0.99,0.76)*exp(-sq((dist-hr)/0.066))*0.44 + float3(0.48,0.78,1.0)*exp(-sq((dist-(hr+0.048))/0.070))*0.58 + float3(0.76,0.56,1.0)*exp(-sq((dist-(hr+0.088))/0.066))*0.44 + float3(0.94,0.97,1.0)*exp(-sq((dist-(hr-0.004))/0.120))*0.24) * am;
    float2 fa = float2(0.50, 0.56) - su;
    float d1 = length((c.uv_n - (su + fa * (0.46 + 0.018 * sin(c.t * 0.42)))) * float2(c.aspect, 1)), d2 = length((c.uv_n - (su + fa * (0.90 + 0.022 * cos(c.t * 0.34)))) * float2(c.aspect, 1)), d3 = length((c.uv_n - (su + fa * (1.32 + 0.016 * sin(c.t * 0.50)))) * float2(c.aspect, 1));
    float3 fl = float3(0.94,0.98,1.0)*(exp(-sq(d1/0.165))*0.26) + float3(0.86,0.94,1.0)*(exp(-pow(d2/0.160,2.6))*0.15 + exp(-sq((d2-0.160)/0.026))*0.08) + float3(0.76,0.90,1.0)*(exp(-pow(d3/0.095,2.4))*0.10) + float3(0.82,0.72,1.0)*(exp(-sq((d3-0.092)/0.024))*0.06);
    float rg = exp(-c.d_in * 0.48) * smoothstep(0.40, 0.0, c.uv_n.y) * (0.10 + 0.20 * exp(-sq((c.uv_n.x - (frac(c.t * 0.11) * 1.6 - 0.3)) * 4.2)));
    float sv = saturate(celestial.z);
    return float4(add_pm(col, max((eval_sun(dl, dist, ang, c.t, 1.0, lerp(0.14, 0.90, warm), fdir) + rb * 0.54 + fl) * (sky_bot.a * sv * c.fade * lerp(0.34, 1.0, c.bg_protect)) + float3(0.92, 0.97, 1.0) * (rg * c.fade * 0.40) + dither8(c.dip_pos, c.t), 0.0), c.out_a), c.out_a);
}

float4 eval_clear_night(VfxCtx c, float mphase) {
    float3 col = tint_pm(c.rgb, lerp(sky_top.rgb, sky_bot.rgb, c.uv_n.y), sky_top.a * c.bg_protect * c.fade, c.out_a);
    float2 mw = float2(c.uv_n.x * c.aspect * 0.88 + c.uv_n.y * 0.47, -c.uv_n.x * c.aspect * 0.47 + c.uv_n.y * 0.88);
    float be = exp(-sq((mw.y - (0.34 - c.aspect * 0.14)) / 0.34)), dust = fbm3(mw * float2(1.35, 2.60) + float2(-c.t * 0.008, 1.7));
    col = add_pm(col, lerp(accent_col.rgb, float3(0.62, 0.68, 0.98), smoothstep(0.35, 0.75, dust)) * (be * smoothstep(0.30, 0.78, dust) * (1.0 - smoothstep(0.44, 0.68, fbm2(mw * float2(1.9, 4.2) + float2(7.3, 2.1))) * 0.42) * cloud_lo.a * c.bg_protect * c.fade), c.out_a);
    col = add_pm(col, eval_stars(c, (0.45 + 0.55 * be) * smoothstep(0.95, 0.08, c.uv_n.y), 0.86, accent_col.a), c.out_a);
    float mv = saturate(celestial.z), hs = 0.25, dm = 1.0; float2 muv = celestial.xy, md = 0.0;
    float3 moon_glow = 0.0;
    [branch] if (mv > 0.01) {
        float3 moon = eval_moon(c, col, muv, 0.086, mphase, mv, hs, dm, md);
        float2 mdir = normalize(float2(0.50, 0.62) - muv);
        float lr = clamp(c.aspect * 0.26, 0.42, 0.62), la = (0.45 + 0.55 * smoothstep(-0.25, 0.75, dot(md / max(dm, 1e-4), mdir))) * hs * (0.96 + 0.04 * sin(c.t * 0.7));
        float3 halo = (float3(0.68, 0.80, 0.98) * exp(-sq((dm - (lr - 0.018)) / 0.040)) * 0.22 + float3(0.50, 0.66, 0.96) * exp(-sq((dm - (lr + 0.020)) / 0.052)) * 0.14) * la;
        moon_glow = (moon + halo * 0.34) * mv;
    }
    float rim = exp(-c.d_in * 0.48) * smoothstep(0.62, 0.0, length(c.uv_n - muv) * 0.85);
    return float4(add_pm(col, max(moon_glow * (sky_bot.a * c.fade * lerp(0.32, 1.0, c.bg_protect)) + float3(0.64, 0.78, 0.96) * (rim * 0.11 * hs * mv * c.fade) + dither8(c.dip_pos, c.t), 0.0), c.out_a), c.out_a);
}

float4 eval_clouds(VfxCtx c, int sc, float mphase) {
    float warm = (sc == 2) ? saturate(celestial.w) : 0.0;
    float3 st_col = lerp(sky_top.rgb, float3(0.80, 0.50, 0.34), warm * 0.38);
    float3 sb_col = lerp(sky_bot.rgb, float3(0.98, 0.72, 0.48), warm * 0.46);
    float3 col = tint_pm(c.rgb, lerp(st_col, sb_col, c.uv_n.y), sky_top.a * c.bg_protect * c.fade, c.out_a);
    float2 cp = float2(c.uv_n.x * c.aspect * 1.38, c.uv_n.y * 1.62);
    float sm = smoothstep(sc == 4 ? 1.10 : 1.06, sc == 4 ? 0.04 : 0.08, c.uv_n.y) * c.fade;
    float cf = sample_cloud(cp * (sc == 4 ? 0.78 : 0.82) + float2(3.1, 1.4), c.t, cloud_cfg.x, cloud_cfg.z);
    float2 ldir = normalize(celestial.xy - float2(0.50, 0.60));
    float2 loff = (sc == 4) ? float2(ldir.x * 0.07, -0.12) : normalize(float2(ldir.x, min(ldir.y, -0.25))) * 0.14;
    float2 cn = sample_cloud_lit(cp * (sc == 4 ? 1.24 : 1.32) + float2(11.7, 4.9), c.t, cloud_cfg.y, cloud_cfg.w, loff);
    float lit = saturate((cn.x - cn.y) * (sc == 2 ? 3.2 : (sc == 3 ? 2.8 : 2.4)) + (sc == 3 ? 0.30 : 0.38));
    if (sc == 4) {
        col = tint_pm(col, lerp(cloud_lo.rgb, cloud_hi.rgb, lit * 0.84), saturate(cf * cloud_lo.a + cn.x * 0.78) * sm * cloud_hi.a * c.bg_protect, c.out_a);
        float sb = saturate(1.0 - cn.x * 0.75) * exp(-length((c.uv_n - float2(celestial.x, min(celestial.y, 0.32))) * float2(c.aspect, 1.4)) * 1.35);
        return float4(add_pm(col, accent_col.rgb * ((smoothstep(0.56, 0.92, lit) * cn.x * accent_col.a + sb * 0.12 * saturate(celestial.z + 0.35)) * sm * sky_bot.a), c.out_a), c.out_a);
    }
    if (sc == 3) {
        col = add_pm(col, eval_stars(c, saturate(1.0 - (cf * 0.55 + cn.x * 0.85)) * smoothstep(1.06, 0.08, c.uv_n.y), 0.88, accent_col.a), c.out_a);
        float mv = saturate(celestial.z), hs = 0.0, dm = 2.0; float2 md = 0.0; float3 moon = 0.0;
        [branch] if (mv > 0.01) {
            moon = eval_moon(c, col, celestial.xy, 0.082, mphase, clamp(exp(-cn.x * 1.35), 0.28, 1.0) * mv, hs, dm, md);
        }
        col = tint_pm(tint_pm(col, accent_col.rgb, cf * 0.55 * sm * cloud_lo.a * c.bg_protect, c.out_a), lerp(cloud_lo.rgb, cloud_hi.rgb, saturate(lit * 0.72 + smoothstep(0.85, 0.05, c.uv_n.y) * 0.18)), cn.x * 0.80 * sm * cloud_hi.a * c.bg_protect, c.out_a);
        float silv = mv > 0.01 ? exp(-dm * 1.75) * pow(lit, 1.45) * cn.x * (1.0 - cn.x * 0.35) * hs * mv : 0.0;
        return float4(add_pm(col, max((moon + float3(0.68, 0.80, 0.98) * (silv * 0.30)) * (sky_bot.a * sm * lerp(0.32, 1.0, c.bg_protect)) + dither8(c.dip_pos, c.t), 0.0), c.out_a), c.out_a);
    }
    float3 chi_col = lerp(cloud_hi.rgb, float3(1.0, 0.88, 0.74), warm * 0.55);
    col = tint_pm(tint_pm(col, accent_col.rgb, cf * accent_col.a * sm * cloud_lo.a * c.bg_protect, c.out_a), lerp(cloud_lo.rgb, chi_col, saturate(lit * 0.78 + smoothstep(0.85, 0.05, c.uv_n.y) * 0.22)), cn.x * 0.82 * sm * cloud_hi.a * c.bg_protect, c.out_a);
    float2 su = celestial.xy, sd = (c.uv_n - su) * float2(c.aspect, 1.0), dr = float2(-c.t * cloud_cfg.y, sin(c.t * 0.07) * 0.06);
    float2 fdir = normalize(float2(0.50, 0.60) - su);
    float ds = length(sd), cs = smoothstep(0.42, 0.86, fbm2(float2(su.x * c.aspect * 1.38, su.y * 1.62) * 1.32 + float2(11.7, 4.9) + dr));
    float gr = 0.0, re = smoothstep(0.08, 0.28, ds) * smoothstep(-0.28, 0.65, dot(sd / max(ds, 1e-4), fdir)) * exp(-ds * 1.18);
    if (re > 0.01) {
        [unroll] for (int s = 1; s <= 3; s++) { float k = (float)s * 0.27; float2 sp = c.uv_n + (su - c.uv_n) * k; gr += smoothstep(0.68, 0.36, fbm2(float2(sp.x * c.aspect * 1.38, sp.y * 1.62) * 1.32 + float2(11.7, 4.9) + dr)) * (1.0 - k * 0.40); }
        gr = (gr * 0.333) * re * (0.42 + 0.58 * (1.0 - cn.x * 0.65));
    }
    float silv = exp(-ds * 1.60) * pow(lit, 1.50) * cn.x * (1.0 - cn.x * 0.35);
    float sv = saturate(celestial.z);
    float3 comp = (eval_sun(sd, ds, atan2(sd.y, sd.x), c.t, clamp(exp(-(cn.x * 0.92 + cs * 0.42) * 1.45), 0.26, 1.0), lerp(0.45, 0.94, warm), fdir) * 0.72 + lerp(float3(1.0, 0.96, 0.87), float3(1.0, 0.82, 0.58), warm * 0.70) * (silv * 0.52 + gr * 0.34)) * sv * sm * lerp(0.32, 1.0, c.bg_protect) + chi_col * (cn.x * 0.050 * sm);
    return float4(add_pm(col, max(comp * sky_bot.a + dither8(c.dip_pos, c.t), 0.0), c.out_a), c.out_a);
}

// 白霧（5）/ 霧霾（9, mode=1）/ 沙塵暴（10, mode=2）
float4 eval_fog(VfxCtx c, float mode) {
    bool is_sand = mode > 1.5; bool is_haze = mode > 0.5 && !is_sand;
    float3 col = c.rgb; float bm = saturate(smoothstep(30.0, 0.0, c.d_in) * 0.78 + smoothstep(0.54, 1.0, c.uv_n.y) * 0.36) * c.fade;
    if (bm > 0.02) {
        float2 st = (is_sand ? 2.2 : 1.9) * c.dpi_scale * copy_rect.zw;
        float4 s1 = src_tex.SampleLevel(src_samp, clamp_uv(c.base_uv + float2(st.x, 0)), 0), s2 = src_tex.SampleLevel(src_samp, clamp_uv(c.base_uv - float2(st.x, 0)), 0);
        float4 s3 = src_tex.SampleLevel(src_samp, clamp_uv(c.base_uv + float2(0, st.y)), 0), s4 = src_tex.SampleLevel(src_samp, clamp_uv(c.base_uv - float2(0, st.y)), 0);
        col = lerp(col, (col * 2.0 + s1.rgb + s2.rgb + s3.rgb + s4.rgb) / 6.0, bm * 0.58 * smoothstep(0.25, 0.75, min(min(s1.a, s2.a), min(s3.a, s4.a))));
    }
    float spd = is_sand ? 4.4 : (is_haze ? 0.65 : 1.0);
    float2 fp = float2(c.uv_n.x * c.aspect * (is_sand ? 0.68 : 1.02), c.uv_n.y * (is_sand ? 2.45 : 1.75));
    float2 w1 = float2(fbm2(fp * 0.92 + float2(-c.t * 0.046 * spd, 1.2)), fbm2(fp * 0.92 + float2(c.t * 0.032 * spd, 5.8)));
    float ff = fbm2(fp * 0.78 + w1 * 0.75 + float2(-c.t * 0.034 * spd, 0.4)), fm = fbm3(fp * 1.18 + w1 * 0.92 + float2(-c.t * 0.068 * spd, 2.1));
    float lb = smoothstep(is_haze ? 0.24 : 0.22, 0.98, c.uv_n.y) * smoothstep(0.26, 0.78, fbm2(fp * float2(0.95, 2.25) - w1 * 0.55 + float2(c.t * 0.044 * spd, 4.3)));
    float fd = saturate(smoothstep(0.22, 0.82, ff * 0.45 + fm * 0.55) * 0.82 + lb * (is_haze ? 0.38 : 0.42));
    float3 fc = lerp(cloud_lo.rgb, cloud_hi.rgb, smoothstep(0.28, 0.76, fm));
    col = tint_pm(col, fc, fd * cloud_lo.a * c.bg_protect * c.fade, c.out_a);
    float2 mr; float2 md = cell_delta(c.dip_pos - float2(c.t * (is_sand ? 62.0 : 7.5), sin(c.t * (is_sand ? 1.6 : 0.32) + c.dip_pos.x * 0.014) * 4.5), is_sand ? float2(34, 24) : float2(54, 40), 0.54, float2(71.3, 19.9), mr);
    float mcut = is_sand ? 0.44 : (is_haze ? 0.46 : 0.62);
    float motes = mr.x >= mcut ? exp(-sq(length(md) / (1.1 + mr.y)) * 2.8) * smoothstep(1.0, 0.15, length(md) / (1.1 + mr.y)) * (0.40 + 0.60 * sin(c.t * (0.65 + mr.y) + mr.x * 16.0)) : 0.0;
    float cc = 1.0 - 0.52 * exp(-length((c.uv_n - float2(0.42, 0.46)) * float2(1.4, 1.9)));
    float dh = exp(-length((c.uv_n - float2(0.70, 0.14)) * float2(c.aspect * 0.65, 1.15)) * (is_haze ? 1.45 : 1.10));
    float sand_grain = is_sand ? (hash12(floor(c.dip_pos * 1.2) + float2(floor(c.t * 24.0) * 3.7, 11.1)) - 0.5) * 0.055 * c.fade : 0.0;
    float sand_wave = is_sand ? (exp(-sq((c.uv_n.y - (c.uv_n.x - 0.5) * 0.14 - 0.36) / 0.095)) + exp(-sq((c.uv_n.y - (c.uv_n.x - 0.5) * 0.14 - 0.68) / 0.10)) * 0.75) * smoothstep(0.28, 0.78, fm) * 0.24 * lerp(0.25, 1.0, c.bg_protect) : 0.0;
    float haze_bot = is_haze ? lerp(1.0, 0.45, smoothstep(0.68, 0.96, c.uv_n.y)) : 1.0;
    return float4(add_pm(col, max(fc * (((fd * 0.10 + lb * 0.05) * cc * c.fade + bm * sky_bot.a) * haze_bot) + cloud_hi.rgb * ((dh * cloud_hi.a * c.bg_protect + sand_wave) * c.fade) + accent_col.rgb * ((motes + max(sand_grain, 0.0)) * accent_col.a * c.fade) + dither8(c.dip_pos, c.t), 0.0), c.out_a), c.out_a);
}

bool init_ctx(float4 pos, out float4 bc, out VfxCtx c) {
    float2 buv = (pos.xy - copy_rect.xy) * copy_rect.zw;
    bc = src_tex.SampleLevel(src_samp, buv, 0);
    c = (VfxCtx)0;
    float card_inten = saturate(anim_params.y);
    if (card_inten <= 0.001 || bc.a <= 0.001) return false;
    float2 hs = pill_rect.zw * 0.5; float dp = sd_rrect(pos.xy - (pill_rect.xy + hs), hs, copy_bounds.z);
    if (dp > 0.5) return false;
    float ds = max(copy_bounds.w, 0.5), ef = saturate(-dp / (3.2 * ds));
    if (ef <= 0.001) return false;
    float lum = dot(bc.rgb / max(bc.a, 1e-4), float3(0.299, 0.587, 0.114));
    c.rgb = bc.rgb; c.out_a = bc.a; c.base_uv = buv; c.dip_pos = (pos.xy - pill_rect.xy) / ds;
    c.pill_sz = max(pill_rect.zw / ds, 1.0); c.uv_n = c.dip_pos / c.pill_sz;
    c.aspect = c.pill_sz.x / c.pill_sz.y; c.d_in = max(-dp / ds, 0.0);
    c.dpi_scale = ds; c.surf_fade = card_inten * ef; c.fade = c.surf_fade * saturate(extra_params.y); c.t = anim_params.x;
    c.bg_protect = anim_params.z > 0.5 ? smoothstep(0.66, 0.28, lum) : smoothstep(0.20, 0.56, lum);
    return true;
}

// 全 16 場景統一物理地表過渡疊加（獨立 surf_fade 連續渲染不隨轉場熄滅 ＋ 殘留水珠錯峰平滑蒸發）
float4 apply_surface_overlay(VfxCtx c, float4 res, bool skip_rain, bool skip_snow, bool skip_atmos) {
    float3 col = res.rgb;
    [branch] if (surface.x > 0.015) {
        float wet = saturate(surface.x);
        float p_span = smoothstep(0.5 * (1.0 - wet), 0.5 * (1.0 - wet) + 0.18, 0.5 - abs(c.uv_n.x - 0.5));
        float bot_film = exp(-max(c.pill_sz.y - c.dip_pos.y, 0.0) * 0.28) * p_span * wet * c.surf_fade;
        if (bot_film > 0.002) {
            float sh = 0.78 + 0.22 * sin(c.dip_pos.x * 0.14 - c.t * 1.1);
            col = tint_pm(col, float3(0.46, 0.68, 0.90), bot_film * 0.24 * c.bg_protect, c.out_a);
            col = add_pm(col, float3(0.86, 0.94, 1.0) * (bot_film * sh * 0.22 * lerp(0.35, 1.0, c.bg_protect)), c.out_a);
        }
        if (!skip_rain && c.fade > 0.002) {
            float edge_w = smoothstep(0.32, 0.92, c.uv_n.y) * 0.72 + exp(-c.d_in * 0.12) * 0.65;
            if (edge_w > 0.02) {
                float b = max(residual_bead(c.dip_pos, c.t * 0.6, 24.0, 0.88, 0.50, wet, 11.0),
                              residual_bead(c.dip_pos + float2(9.5, 11.0), c.t * 0.5, 16.0, 0.92, 0.64, wet, 23.0) * 0.70);
                if (b > 0.015) {
                    float bm = smoothstep(0.04, 0.52, b) * saturate(edge_w) * c.fade * lerp(0.28, 1.0, c.bg_protect);
                    col = add_pm(col, float3(0.90, 0.96, 1.0) * (bm * 0.26), c.out_a);
                }
            }
        }
    }
    if (!skip_snow) {
        [branch] if (surface.y > 0.015) {
            float sn = saturate(surface.y);
            float eb = smoothstep(10.0 * sn + 1.5, 0.0, c.d_in) * sn * c.surf_fade * lerp(0.32, 1.0, c.bg_protect);
            if (eb > 0.005) {
                float cv = vnoise(c.dip_pos * 0.32 + float2(3.1, 7.4));
                float fm = smoothstep(0.32, 0.85, eb + (cv - 0.5) * 0.45) * eb;
                col = tint_pm(col, float3(0.86, 0.94, 1.0), fm * 0.28, c.out_a);
                col = add_pm(col, float3(0.94, 0.98, 1.0) * (fm * cv * cv * 0.20), c.out_a);
            }
        }
    }
    if (!skip_atmos) {
        [branch] if (surface.z > 0.02) {
            float ms = saturate(surface.z);
            float mf = smoothstep(0.42, 1.0, c.uv_n.y) * (0.55 + 0.45 * vnoise(float2(c.uv_n.x * c.aspect * 1.4 - c.t * 0.05, c.uv_n.y * 2.2))) * ms * c.surf_fade * c.bg_protect;
            col = tint_pm(col, float3(0.84, 0.90, 0.95), mf * 0.22, c.out_a);
        }
        [branch] if (surface.w > 0.02) {
            float df = smoothstep(0.52, 1.0, c.uv_n.y) * saturate(surface.w) * c.surf_fade * c.bg_protect;
            col = tint_pm(col, float3(0.82, 0.62, 0.36), df * 0.24, c.out_a);
        }
    }
    return float4(col, res.a);
}

float4 ps_clear(float4 pos : SV_Position) : SV_Target {
    float4 bc; VfxCtx c; if (!init_ctx(pos, bc, c)) return bc;
    float4 r = c.fade > 0.001 ? (((int)(anim_params.w + 0.5) == 0) ? eval_clear_day(c) : eval_clear_night(c, extra_params.x)) : bc;
    return apply_surface_overlay(c, r, false, false, false);
}

float4 ps_clouds(float4 pos : SV_Position) : SV_Target {
    float4 bc; VfxCtx c; if (!init_ctx(pos, bc, c)) return bc;
    float4 r = c.fade > 0.001 ? eval_clouds(c, (int)(anim_params.w + 0.5), extra_params.x) : bc;
    return apply_surface_overlay(c, r, false, false, false);
}

float4 ps_windy(float4 pos : SV_Position) : SV_Target {
    float4 bc; VfxCtx c; if (!init_ctx(pos, bc, c)) return bc;
    float4 r = c.fade > 0.001 ? eval_windy(c) : bc;
    return apply_surface_overlay(c, r, false, false, false);
}

float4 ps_rain(float4 pos : SV_Position) : SV_Target {
    float4 bc; VfxCtx c; if (!init_ctx(pos, bc, c)) return bc;
    float4 r = c.fade > 0.001 ? eval_rain_storm(c, extra_params.z, extra_params.w) : bc;
    return apply_surface_overlay(c, r, true, false, false);
}

float4 ps_hail(float4 pos : SV_Position) : SV_Target {
    float4 bc; VfxCtx c; if (!init_ctx(pos, bc, c)) return bc;
    float4 r = c.fade > 0.001 ? eval_hail(c) : bc;
    return apply_surface_overlay(c, r, false, false, false);
}

float4 ps_snow(float4 pos : SV_Position) : SV_Target {
    float4 bc; VfxCtx c; if (!init_ctx(pos, bc, c)) return bc;
    float4 r = c.fade > 0.001 ? eval_snow(c, extra_params.z) : bc;
    return apply_surface_overlay(c, r, false, true, false);
}

float4 ps_atmos(float4 pos : SV_Position) : SV_Target {
    float4 bc; VfxCtx c; if (!init_ctx(pos, bc, c)) return bc;
    float4 r = c.fade > 0.001 ? eval_fog(c, extra_params.w) : bc;
    return apply_surface_overlay(c, r, false, false, true);
}
