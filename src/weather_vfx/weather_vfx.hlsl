// Wacisland Unified HyperOS 3 8-Weather Post-Process Shader (HLSL SM 5.0)
// 0=ClearDay 1=ClearNight 2=PartlyCloudy 3=Cloudy 4=Fog 5=Rain 6=Storm 7=Snow
// 嚴守 DirectComposition Premultiplied Alpha；[branch] 單天氣分派；共享域扭曲與前向差分大幅降低 GPU ALU。

cbuffer WeatherVfxParams : register(b0) {
    float4 viewport;      // (canvas_w_px, canvas_h_px, 1/canvas_w_px, 1/canvas_h_px)
    float4 pill_rect;     // (pill_x_px, pill_y_px, pill_w_px, pill_h_px)
    float4 copy_rect;     // (copy_x_px, copy_y_px, 1/copy_tex_w, 1/copy_tex_h)
    float4 copy_bounds;   // (copy_valid_w_px, copy_valid_h_px, corner_r_px, dpi_scale)
    float4 anim_params;   // (time_sec, intensity, is_dark, weather_mode 0..7)
    float4 extra_params;  // (moon_phase 0..1, is_day 0/1, reserved...)
};

Texture2D<float4> src_tex : register(t0);
SamplerState src_samp : register(s0);

struct VfxCtx {
    float3 rgb;
    float out_a;
    float2 base_uv;
    float2 dip_pos;
    float2 pill_sz;
    float2 uv_n;
    float aspect;
    float d_in;        // 距膠囊邊緣內縮距離（DIP，>=0）
    float dpi_scale;
    float fade;        // intensity * edge_fade
    float is_dark;
    float bg_protect;  // 文字保護遮罩（背景 ~1、高對比文字 ~0）
    float t;
};

float4 vs_weather(uint vi : SV_VertexID) : SV_Position {
    float2 uv = float2((vi << 1) & 2, vi & 2);
    return float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
}

// ============================================================================
// 共用數學、輕量雜訊、共享域扭曲體積雲與 Premultiplied Alpha 混色工具
// ============================================================================

static const float2x2 FBM_ROT = float2x2(0.80, -0.60, 0.60, 0.80);

float sq(float x) { return x * x; }

float hash12(float2 p) {
    float3 p3 = frac(float3(p.xyx) * 0.1031);
    p3 += dot(p3, p3.yzx + 33.33);
    return frac((p3.x + p3.y) * p3.z);
}

float2 hash22(float2 p) {
    float3 p3 = frac(float3(p.xyx) * float3(0.1031, 0.1030, 0.0973));
    p3 += dot(p3, p3.yzx + 33.33);
    return frac((p3.xx + p3.yz) * p3.zy);
}

float value_noise(float2 p) {
    float2 i = floor(p);
    float2 f = frac(p);
    float2 u = f * f * (3.0 - 2.0 * f);
    float a = hash12(i);
    float b = hash12(i + float2(1.0, 0.0));
    float c = hash12(i + float2(0.0, 1.0));
    float d = hash12(i + float2(1.0, 1.0));
    return lerp(lerp(a, b, u.x), lerp(c, d, u.x), u.y);
}

float fbm2(float2 p) {
    float v = 0.64 * value_noise(p);
    p = mul(FBM_ROT, p) * 2.03 + float2(17.1, 31.7);
    return v + 0.36 * value_noise(p);
}

float fbm3(float2 p) {
    float v = 0.0, a = 0.52;
    [unroll]
    for (int i = 0; i < 3; i++) {
        v += a * value_noise(p);
        p = mul(FBM_ROT, p) * 2.03 + float2(17.1, 31.7);
        a *= 0.50;
    }
    return v;
}

float sd_rrect(float2 p, float2 half_sz, float r) {
    float2 q = abs(p) - (half_sz - float2(r, r));
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

// 與 d2d.rs 同相位的雷雨雙重爆閃脈衝與閃電 X 座標
float storm_flash_pulse(float t) {
    float ph = frac(t / 5.4);
    float p1 = exp(-sq((ph - 0.12) / 0.016));
    float p2 = exp(-sq((ph - 0.165) / 0.024)) * 0.62;
    float amp = 0.68 + 0.32 * hash12(float2(floor(t / 5.4), 19.3));
    return saturate((p1 + p2) * amp);
}

float storm_bolt_x_norm(float t) {
    return 0.58 + hash12(float2(floor(t / 5.4), 7.1)) * 0.28;
}

float3 add_premul_screen(float3 base_pm, float3 add_lin, float out_a) {
    float3 inv = max(float3(out_a, out_a, out_a) - base_pm, 0.0);
    return clamp(base_pm + add_lin * (0.42 * out_a + 0.58 * inv), 0.0, out_a);
}

float3 lerp_premul_tint(float3 base_pm, float3 tint_lin, float amt, float out_a) {
    return clamp(lerp(base_pm, tint_lin * out_a, saturate(amt)), 0.0, out_a);
}

float dither8(float2 dip_pos, float t) {
    return (hash12(dip_pos + frac(t) * 17.3) - 0.5) * (1.2 / 255.0);
}

float2 clamp_copy_uv(float2 uv) {
    float2 uv_min = float2(0.5, 0.5) * copy_rect.zw;
    float2 uv_max = (copy_bounds.xy - float2(0.5, 0.5)) * copy_rect.zw;
    return clamp(uv, uv_min, uv_max);
}

// 輕量 3D 體積雲採樣（5 octaves 取代舊版 10 octaves）；回傳值域 [0, 1]
float sample_cloud(float2 p, float t, float speed, float cov) {
    float2 drift = float2(-t * speed, sin(t * 0.07) * 0.06);
    float w = fbm2(p * 0.68 + drift * 0.48);
    float d = fbm3(p + drift + float2(w * 0.68, (w - 0.5) * 0.42));
    return smoothstep(cov, cov + 0.44, d);
}

// 共享域扭曲的體積雲＋光照對（8 octaves 同時算出雲密度與光照偏移密度，取代舊版 20–30 octaves）
float2 sample_cloud_lit(float2 p, float t, float speed, float cov, float2 light_off) {
    float2 drift = float2(-t * speed, sin(t * 0.07) * 0.06);
    float w = fbm2(p * 0.68 + drift * 0.48);
    float2 warped = p + drift + float2(w * 0.68, (w - 0.5) * 0.42);
    float d0 = smoothstep(cov, cov + 0.44, fbm3(warped));
    float d1 = smoothstep(cov, cov + 0.44, fbm3(warped + light_off));
    return float2(d0, d1);
}

// 攝影級連續物理太陽 PSF：過曝柔焦日核 ＋ 洛倫茲內日冕 ＋ 米氏散射 ＋ 外緣微柔衍射星芒 ＋ Filmic 軟肩
float3 eval_optical_sun(float2 delta, float dist, float angle, float t, float cloud_trans, float warm_shift) {
    float pulse = 0.96 + 0.04 * sin(t * 0.92);
    float2 dir = delta / max(dist, 1e-4);
    float forward = 0.38 + 0.62 * smoothstep(-0.35, 0.72, dot(dir, normalize(float2(-0.78, 0.62))));

    float core = (smoothstep(0.082, 0.016, dist) * 0.62 + exp(-sq(dist / 0.068)) * 1.25) * cloud_trans;
    float corona = (
        0.56 / (1.0 + pow(dist / 0.108, 2.35))
        + 0.28 / (1.0 + pow(dist / 0.245, 2.10))
    ) * (0.40 + 0.60 * cloud_trans) * pulse;
    float mie = (exp(-dist * 1.95) * 0.38 + exp(-dist * 0.85) * 0.18) * (0.50 + 0.50 * cloud_trans);

    float ray_mask = smoothstep(0.060, 0.22, dist) * exp(-dist * 2.20) * forward;
    float spoke6 = pow(abs(cos((angle - 0.30) * 3.0)), 10.0);
    float spoke12 = pow(abs(cos((angle + 0.18) * 6.0)), 16.0);
    float starburst = (spoke6 * 0.65 + spoke12 * 0.35) * ray_mask * (0.88 + 0.12 * sin(t * 0.72 + angle * 2.0)) * cloud_trans * 0.36;

    float3 col_corona = lerp(float3(1.00, 0.965, 0.885), float3(1.00, 0.935, 0.810), warm_shift);
    float3 col_mie = lerp(float3(0.84, 0.92, 1.00), float3(0.95, 0.92, 0.87), warm_shift * 0.50);
    float3 raw = float3(1.00, 0.996, 0.985) * core + col_corona * (corona + starburst) + col_mie * mie;
    return raw / (1.0 + raw * 0.34);
}

// ============================================================================
// 模式 5 & 6：雨天 / 雷雨 — 立體積雨雲 ＋ 單調蛇行玻璃水滴與 RGB 色散折射
// ============================================================================

float sliding_drop_layer(float2 dip_pos, float t, float2 cell, float spd, float scale, float cut, float seed) {
    float col_r = hash12(float2(floor(dip_pos.x / cell.x) + seed, seed * 1.7 + 3.1));
    float c_spd = spd * (0.78 + 0.44 * col_r);
    float2 shifted = float2(dip_pos.x, dip_pos.y - (t * c_spd + col_r * 2.3) * cell.y);
    float2 id = floor(shifted / cell);
    float2 gv = frac(shifted / cell) - 0.5;
    float2 rnd = hash22(id + float2(seed * 13.7, seed * 7.3));
    if (rnd.x < cut) return 0.0;

    // 嚴格單調向下停頓-加速（導數恆 >= +0.114 > 0，絕不回彈）與固定絕對 Y 蛇行軌道
    float wt = (t * c_spd + rnd.y) * 6.2831853;
    float drop_y = -0.105 * sin(wt) - 0.018 * sin(2.0 * wt);
    float warg = dip_pos.y * 0.085 + rnd.x * 19.0;
    float drop_x = (rnd.x - 0.5) * 0.34 + (sin(warg) * 0.65 + sin(warg * 2.3 + rnd.y * 6.28) * 0.35) * 0.11;

    float2 d = (gv - float2(drop_x, drop_y)) * cell;
    float r_main = (2.7 + 1.65 * rnd.y) * scale;
    float2 td = float2(d.x * (1.0 + saturate(-d.y / (r_main * 2.2)) * 0.48), d.y * 0.80);
    float main_drop = pow(smoothstep(1.0, 0.12, length(td) / r_main), 0.72);

    float trail_len = cell.y * (0.48 + 0.18 * rnd.y);
    float ty = -d.y;
    float trail = 0.0;
    if (ty > 0.0 && ty < trail_len) {
        float u = ty / trail_len;
        float w_tr = max(r_main * 0.42 * (1.0 - u * 0.82), 0.35);
        float ribbon = smoothstep(1.0, 0.0, abs(d.x) / w_tr) * pow(1.0 - u, 1.55) * 0.46;
        float step_s = 7.5 * scale;
        float sub_y = (frac(ty / step_s + rnd.x * 5.0) - 0.5) * step_s;
        float sub_bead = smoothstep(1.0, 0.15, length(float2(d.x, sub_y)) / (r_main * 0.28)) * pow(1.0 - u, 0.9) * 0.55;
        trail = max(ribbon, sub_bead);
    }
    return max(main_drop, trail);
}

float static_bead_layer(float2 dip_pos, float t, float cell_sz, float cut, float seed) {
    float2 id = floor(dip_pos / cell_sz);
    float2 gv = frac(dip_pos / cell_sz) - 0.5;
    float2 rnd = hash22(id + float2(seed * 19.3, seed * 31.7));
    if (rnd.x < cut) return 0.0;
    float2 d = (gv - (rnd - 0.5) * 0.52) * cell_sz;
    d.y *= 0.88;
    float r = (1.15 + 1.35 * rnd.y) * (0.86 + 0.14 * sin(t * (0.55 + rnd.y * 0.7) + rnd.x * 18.0));
    return smoothstep(1.0, 0.12, length(d) / r) * 0.62;
}

float sample_rain_height(float2 dip_pos, float2 pill_sz, float t, float storm) {
    float spd = storm > 0.5 ? 1.28 : 1.0;
    float h_a = sliding_drop_layer(dip_pos, t, float2(34.0, 118.0), 0.30 * spd, 1.00, storm > 0.5 ? 0.32 : 0.42, 1.0);
    float h_b = sliding_drop_layer(dip_pos + float2(17.0, 52.0), t, float2(26.0, 92.0), 0.22 * spd, 0.74, storm > 0.5 ? 0.36 : 0.48, 5.0);
    float h_s1 = static_bead_layer(dip_pos, t, 22.0, storm > 0.5 ? 0.46 : 0.54, 11.0);
    float h_s2 = static_bead_layer(dip_pos + float2(9.5, 11.0), t, 14.0, 0.68, 23.0);

    float h_top = 0.0;
    if (dip_pos.y <= 16.0 && dip_pos.x >= 16.0 && dip_pos.x <= pill_sz.x - 16.0) {
        float sid = floor(dip_pos.x / 18.0);
        float r1 = hash12(float2(sid, 41.3));
        if (r1 >= 0.35) {
            float r2 = hash12(float2(sid, 97.1));
            float sag = 0.5 + 0.5 * sin(t * (0.7 + r1 * 0.8) + sid * 2.1);
            float2 d = dip_pos - float2((sid + 0.25 + 0.5 * r2) * 18.0, 2.6 + r2 * 2.2 + sag * 2.4);
            d.y *= 0.78;
            h_top = smoothstep(1.0, 0.12, length(d) / (1.8 + r1 * 1.45)) * 0.88;
        }
    }
    return max(max(h_a, h_b * 0.86), max(max(h_s1, h_s2 * 0.72), h_top));
}

float4 eval_rain_or_storm(VfxCtx c, float storm) {
    float3 col = c.rgb;
    float flash = storm > 0.5 ? storm_flash_pulse(c.t) : 0.0;

    // 1. 立體雨／雷暴雲（共享域扭曲一次算出密度與方向浮雕）
    float2 cp = float2(c.uv_n.x * c.aspect * 1.35, c.uv_n.y * 1.55) + float2(2.7, 1.1);
    float2 cl = sample_cloud_lit(cp, c.t, storm > 0.5 ? 0.095 : 0.062, 0.28, float2(0.06, -0.10));
    float c_relief = saturate((cl.x - cl.y) * 2.1 + 0.42);
    float cloud_mask = smoothstep(0.92, 0.04, c.uv_n.y) * cl.x * c.bg_protect * c.fade;
    float3 r_lo = storm > 0.5
        ? (c.is_dark > 0.5 ? float3(0.08, 0.11, 0.19) : float3(0.22, 0.27, 0.38))
        : (c.is_dark > 0.5 ? float3(0.11, 0.17, 0.26) : float3(0.28, 0.37, 0.48));
    float3 r_hi = storm > 0.5
        ? (c.is_dark > 0.5 ? float3(0.26, 0.31, 0.46) : float3(0.44, 0.49, 0.62))
        : (c.is_dark > 0.5 ? float3(0.32, 0.42, 0.56) : float3(0.52, 0.62, 0.74));
    col = lerp_premul_tint(col, lerp(r_lo, r_hi, c_relief), cloud_mask * (storm > 0.5 ? 0.34 : 0.24), c.out_a);

    // 2. 雷雨同相位雲內爆閃（Sheet Lightning）
    if (flash > 0.01) {
        float d_bolt = length((c.uv_n - float2(storm_bolt_x_norm(c.t), 0.16)) * float2(c.aspect, 1.15));
        float sss = exp(-d_bolt * 1.45) * (0.38 + 0.85 * cl.x * (0.45 + 0.55 * c_relief));
        float glow = flash * (sss * 0.44 + exp(-d_bolt * 2.4) * 0.24 + exp(-c.d_in * 0.20) * 0.16) * c.fade;
        col = add_premul_screen(col, (c.is_dark > 0.5 ? float3(0.76, 0.87, 1.0) : float3(0.88, 0.94, 1.0)) * glow, c.out_a);
    }

    // 3. 水滴高度場與前向差分梯度（3-tap 取代舊版 5-tap，節省 40% 水滴高度評估）
    float h_c = sample_rain_height(c.dip_pos, c.pill_sz, c.t, storm);
    if (h_c <= 0.004) {
        float wet_rim = exp(-c.d_in * 0.55) * smoothstep(0.30, 0.0, c.uv_n.y) * 0.09 * c.fade;
        return float4(add_premul_screen(col, float3(0.78, 0.90, 1.0) * wet_rim, c.out_a), c.out_a);
    }

    float eps = 0.55;
    float h_r = sample_rain_height(c.dip_pos + float2(eps, 0.0), c.pill_sz, c.t, storm);
    float h_d = sample_rain_height(c.dip_pos + float2(0.0, eps), c.pill_sz, c.t, storm);
    float2 grad = float2(h_r - h_c, h_d - h_c) / eps;

    float mask = smoothstep(0.01, 0.22, h_c) * c.fade;
    float2 off_px = -grad * ((9.2 + storm * 1.8) * c.fade * c.dpi_scale);
    float max_off = 14.0 * c.dpi_scale;
    float off_len = length(off_px);
    if (off_len > max_off) off_px *= (max_off / off_len);

    float4 s_r = src_tex.SampleLevel(src_samp, clamp_copy_uv(c.base_uv + off_px * 1.08 * copy_rect.zw), 0.0);
    float4 s_g = src_tex.SampleLevel(src_samp, clamp_copy_uv(c.base_uv + off_px * copy_rect.zw), 0.0);
    float4 s_b = src_tex.SampleLevel(src_samp, clamp_copy_uv(c.base_uv + off_px * 0.92 * copy_rect.zw), 0.0);
    col = lerp(col, float3(s_r.r, s_g.g, s_b.b), mask * smoothstep(0.15, 0.65, min(s_g.a, c.out_a)));

    float3 N = normalize(float3(-grad.x * 2.1, -grad.y * 2.1, 1.0));
    float ndl_top = saturate(dot(N, normalize(float3(-0.46, -0.74, 0.49))));
    float spec_sharp = pow(ndl_top, 26.0);
    float spec_soft = pow(ndl_top, 6.0) * 0.16;
    float caustic = pow(saturate(dot(N, normalize(float3(0.24, 0.78, 0.58)))), 10.0) * 0.22;

    float rim_dark = smoothstep(0.55, 0.06, h_c) * saturate(grad.y * 0.9 + 0.35);
    col *= 1.0 - rim_dark * (c.is_dark > 0.5 ? 0.24 : 0.18) * mask;

    float flash_spec = flash * (spec_sharp * 0.85 + spec_soft * 0.95);
    float light_boost = (c.is_dark > 0.5 ? 0.56 : 0.46) * (spec_sharp + spec_soft) + caustic * 0.36;
    float3 hl = (float3(0.95, 0.98, 1.0) * light_boost + float3(0.84, 0.93, 1.0) * flash_spec) * mask * c.out_a;
    return float4(clamp(col + hl, 0.0, c.out_a), c.out_a);
}

// ============================================================================
// 模式 7：下雪 — 冬日淡雲 ＋ 共享域扭曲冰晶窗霜微折射 ＋ 雙景深失焦大雪花 Bokeh
// ============================================================================

float sample_frost_at(float2 dip_pos, float2 warp, float t) {
    float n_macro = fbm3(dip_pos * 0.225 + warp * 1.75);
    float n_micro = value_noise(dip_pos * 0.62 + warp * 2.5 + float2(0.0, t * 0.03));
    float ridge = pow(saturate(1.0 - abs(n_macro * 2.0 - 1.0)), 1.9);
    return saturate(ridge * 0.74 + n_micro * 0.34);
}

float eval_bokeh_snow_layer(float2 dip_pos, float t, float2 cell, float fall_spd, float wind, float r_min, float r_span, float cut, float seed) {
    float sway = sin(t * 0.46 + dip_pos.y * 0.016 + seed) * 12.0;
    float2 shifted = dip_pos - float2(sway - t * wind, t * fall_spd);
    float2 id = floor(shifted / cell);
    float2 gv = frac(shifted / cell) - 0.5;
    float2 rnd = hash22(id + float2(seed * 17.3, seed * 41.9));
    if (rnd.x < cut) return 0.0;
    float dist = length((gv - (rnd - 0.5) * 0.50) * cell) / (r_min + rnd.y * r_span);
    float shimmer = 0.68 + 0.32 * sin(t * (1.2 + rnd.y) + rnd.x * 14.0);
    return (smoothstep(1.0, 0.18, dist) * 0.46 + exp(-dist * dist * 2.6) * 0.42) * shimmer;
}

float4 eval_snow(VfxCtx c) {
    float3 col = c.rgb;

    // 1. 冬日高空淡雲
    float winter_cloud = sample_cloud(float2(c.uv_n.x * c.aspect * 1.15, c.uv_n.y * 1.55) + float2(4.2, 0.8), c.t, 0.036, 0.34);
    float upper = smoothstep(1.05, 0.08, c.uv_n.y) * c.bg_protect * c.fade;
    float3 w_sky = c.is_dark > 0.5 ? float3(0.36, 0.54, 0.74) : float3(0.68, 0.82, 0.96);
    col = lerp_premul_tint(col, w_sky, (0.12 + winter_cloud * 0.16) * upper, c.out_a);

    // 2. 四周細緻冰晶窗霜（共享一次 2-octave 域扭曲求中心＋梯度，降耗 67%）
    float frost_depth = 13.0 + saturate(length((c.uv_n - 0.5) * float2(1.45, 1.65)) - 0.46) * 16.0;
    float edge_band = smoothstep(frost_depth, 0.0, c.d_in);
    if (edge_band > 0.005) {
        float2 p1 = c.dip_pos * 0.145;
        float2 warp = float2(fbm2(p1 + float2(2.3, 7.1)), fbm2(p1 + float2(11.7, 4.9)));
        float c_val = sample_frost_at(c.dip_pos, warp, c.t);
        float frost_mask = smoothstep(0.28, 0.82, edge_band + (c_val - 0.48) * 0.62) * edge_band * c.fade;
        if (frost_mask > 0.004) {
            float eps = 0.65;
            float2 grad = float2(
                sample_frost_at(c.dip_pos + float2(eps, 0.0), warp, c.t) - c_val,
                sample_frost_at(c.dip_pos + float2(0.0, eps), warp, c.t) - c_val
            ) / eps;
            float4 refr = src_tex.SampleLevel(src_samp, clamp_copy_uv(c.base_uv + grad * (5.0 * c.dpi_scale * frost_mask) * copy_rect.zw), 0.0);
            col = lerp(col, refr.rgb, frost_mask * 0.70 * smoothstep(0.15, 0.65, min(refr.a, c.out_a)));
            col = lerp_premul_tint(col, c.is_dark > 0.5 ? float3(0.80, 0.92, 1.0) : float3(0.90, 0.96, 1.0), frost_mask * (c.is_dark > 0.5 ? 0.28 : 0.22), c.out_a);

            float sp_r = hash12(floor(c.dip_pos * 0.45) + float2(5.1, 19.7));
            float sparkle = step(0.86, sp_r) * pow(0.5 + 0.5 * sin(c.t * 2.4 + sp_r * 40.0), 6.0);
            col = add_premul_screen(col, float3(0.92, 0.98, 1.0) * ((pow(saturate(c_val), 3.0) * 0.22 + sparkle * 0.50) * frost_mask), c.out_a);
        }
    }

    // 3. 雙景深失焦大雪花 Bokeh ＋ 頂緣冰光邊
    float bokeh = (
        eval_bokeh_snow_layer(c.dip_pos, c.t, float2(58.0, 52.0), 20.0, 7.5, 2.2, 2.1, 0.52, 2.0) * 0.62
        + eval_bokeh_snow_layer(c.dip_pos, c.t, float2(104.0, 88.0), 30.0, 12.0, 5.2, 4.6, 0.62, 9.0) * 0.85
    ) * c.fade;
    if (bokeh > 0.003) {
        col = add_premul_screen(col, (c.is_dark > 0.5 ? float3(0.90, 0.96, 1.0) * 0.24 : float3(0.97, 0.99, 1.0) * 0.18) * bokeh, c.out_a);
    }

    float top_frost = exp(-max(c.dip_pos.y, 0.0) * 0.30) * smoothstep(18.0, 52.0, c.dip_pos.x) * smoothstep(18.0, 52.0, c.pill_sz.x - c.dip_pos.x);
    col = add_premul_screen(col, float3(0.86, 0.95, 1.0) * (top_frost * (c.is_dark > 0.5 ? 0.14 : 0.10) * c.fade), c.out_a);
    return float4(col, c.out_a);
}

// ============================================================================
// 模式 0：晴天（日間）— 晴空藍捲雲 ＋ 物理光學太陽 ＋ 彩虹 22° 日暈環 ＋ 對角光斑
// ============================================================================

float4 eval_clear_day(VfxCtx c) {
    float3 col = c.rgb;
    float2 sun_uv = float2(0.76, 0.09);
    float2 delta = (c.uv_n - sun_uv) * float2(c.aspect, 1.0);
    float dist = length(delta);
    float angle = atan2(delta.y, delta.x);
    float2 dir = delta / max(dist, 1e-4);

    // 1. 晴空藍底蘊與微斜拉絲高空捲雲（fbm2 域扭曲省 25% 雜訊成本）
    float2 cp = float2(c.uv_n.x * c.aspect * 0.974 - c.uv_n.y * 0.225, c.uv_n.x * c.aspect * 0.225 + c.uv_n.y * 0.974);
    float warp = fbm2(cp * float2(0.95, 2.35) + float2(-c.t * 0.018, 0.0));
    float c1 = fbm3(cp * float2(1.08, 5.20) + float2(-c.t * 0.024, warp * 0.72));
    float c2 = fbm2(cp * float2(0.60, 2.95) + float2(-c.t * 0.038 + 4.7, warp * 0.45 + 1.9));
    float cirrus = smoothstep(0.40, 0.78, c1 * 0.56 + c2 * 0.44) * (0.28 + 0.72 * smoothstep(1.08, 0.10, c.uv_n.y));

    float3 sky_tint = lerp(float3(0.22, 0.50, 0.92), float3(0.46, 0.72, 0.99), c.uv_n.y);
    col = lerp_premul_tint(col, sky_tint, (c.is_dark > 0.5 ? 0.19 : 0.13) * c.bg_protect * c.fade, c.out_a);
    float3 cirrus_col = lerp(float3(0.78, 0.89, 1.0), float3(1.00, 0.99, 0.97), 0.38 + 0.62 * exp(-dist * 1.40));
    col = add_premul_screen(col, cirrus_col * (cirrus * (c.is_dark > 0.5 ? 0.26 : 0.20) * c.bg_protect * c.fade), c.out_a);

    // 2. 物理光學太陽 ＋ 彩虹色散 22° 日暈環
    float3 solar = eval_optical_sun(delta, dist, angle, c.t, 1.0, 0.15);
    float halo_r = clamp(c.aspect * 0.33, 0.56, 0.80);
    float arc_mod = (0.40 + 0.60 * smoothstep(-0.35, 0.72, dot(dir, normalize(float2(-0.78, 0.62)))))
        * (0.88 + 0.12 * sin(angle * 3.0 - c.t * 0.22)) * (0.95 + 0.05 * sin(c.t * 0.80));
    float3 rainbow = (
        float3(1.00, 0.58, 0.50) * exp(-sq((dist - (halo_r - 0.044)) / 0.058)) * 0.56 +
        float3(0.92, 0.99, 0.76) * exp(-sq((dist -  halo_r         ) / 0.066)) * 0.44 +
        float3(0.48, 0.78, 1.00) * exp(-sq((dist - (halo_r + 0.048)) / 0.070)) * 0.58 +
        float3(0.76, 0.56, 1.00) * exp(-sq((dist - (halo_r + 0.088)) / 0.066)) * 0.44 +
        float3(0.94, 0.97, 1.00) * exp(-sq((dist - (halo_r - 0.004)) / 0.120)) * 0.24
    ) * arc_mod;

    // 3. 對角光學失焦光斑串與頂緣日光反光
    float2 f_axis = float2(0.42, 0.58) - sun_uv;
    float d_f1 = length((c.uv_n - (sun_uv + f_axis * (0.46 + 0.018 * sin(c.t * 0.42)))) * float2(c.aspect, 1.0));
    float d_f2 = length((c.uv_n - (sun_uv + f_axis * (0.90 + 0.022 * cos(c.t * 0.34)))) * float2(c.aspect, 1.0));
    float d_f3 = length((c.uv_n - (sun_uv + f_axis * (1.32 + 0.016 * sin(c.t * 0.50)))) * float2(c.aspect, 1.0));
    float3 flares =
        float3(0.94, 0.98, 1.00) * (exp(-sq(d_f1 / 0.165)) * 0.26) +
        float3(0.86, 0.94, 1.00) * (exp(-pow(d_f2 / 0.160, 2.6)) * 0.15 + exp(-sq((d_f2 - 0.160) / 0.026)) * 0.08) +
        float3(0.76, 0.90, 1.00) * (exp(-pow(d_f3 / 0.095, 2.4)) * 0.10) +
        float3(0.82, 0.72, 1.00) * (exp(-sq((d_f3 - 0.092) / 0.024)) * 0.06);

    float glint_x = exp(-sq((c.uv_n.x - (frac(c.t * 0.11) * 1.6 - 0.3)) * 4.2));
    float rim_glint = exp(-c.d_in * 0.48) * smoothstep(0.40, 0.0, c.uv_n.y) * (0.10 + 0.20 * glint_x);

    float strength = (c.is_dark > 0.5 ? 0.82 : 0.66) * c.fade * lerp(0.34, 1.0, c.bg_protect);
    float3 add_light = (solar + rainbow * 0.54 + flares) * strength + float3(0.92, 0.97, 1.00) * (rim_glint * c.fade * 0.40);
    return float4(add_premul_screen(col, max(add_light + dither8(c.dip_pos, c.t), 0.0), c.out_a), c.out_a);
}

// ============================================================================
// 模式 1：晴朗（夜間）— 午夜星河帶 ＋ 遠星微塵 ＋ 真實 3D 球面月相與克制冷銀薄暈
// ============================================================================

// 共用真實 3D 球面月相（陰晴圓缺＋雙層月海＋暗面地球照＋克制冷銀薄暈），供晴夜與夜間多雲共用
float3 eval_lunar_disc(
    VfxCtx c, inout float3 col, float2 moon_uv, float moon_r,
    float moon_phase, float occlude_trans, out float halo_scale, out float d_moon, out float2 m_delta
) {
    m_delta = (c.uv_n - moon_uv) * float2(c.aspect, 1.0);
    d_moon = length(m_delta);
    float2 m_local = m_delta / moon_r;
    float r_norm = length(m_local);

    float phi = moon_phase * 6.2831853;
    float illum = 0.5 - 0.5 * cos(phi);
    float3 sun_dir = normalize(float3(sin(phi), 0.18, -cos(phi)));
    float disk_aa = smoothstep(1.035, 0.935, r_norm);

    float3 moon_body = float3(0.0, 0.0, 0.0);
    if (disk_aa > 0.001) {
        float nz = sqrt(max(1.0 - dot(m_local, m_local), 0.0));
        float3 n_sph = float3(m_local.x, -m_local.y, nz);
        float ndotl = dot(n_sph, sun_dir);
        float lit = smoothstep(-0.08, 0.20, ndotl);
        float diffuse = (0.72 + 0.28 * saturate(ndotl)) * pow(max(nz, 0.001), 0.26);

        float maria = saturate(smoothstep(0.28, 0.72, fbm2(n_sph.xy * 2.8 + float2(1.4, -0.7))) * 0.80 + fbm2(n_sph.xy * 7.6 + float2(5.2, 3.1)) * 0.20);
        float3 albedo = lerp(float3(0.50, 0.58, 0.74), float3(0.84, 0.90, 0.98), maria);

        col = lerp_premul_tint(col, float3(0.04, 0.06, 0.13), disk_aa * (1.0 - lit * 0.92) * c.bg_protect * c.fade * 0.68 * occlude_trans, c.out_a);

        float new_rim = pow(1.0 - nz, 2.2) * smoothstep(-0.22, 0.30, n_sph.x * 0.7 + n_sph.y * 0.7) * (1.0 - smoothstep(0.02, 0.12, illum));
        float3 earthshine = float3(0.18, 0.26, 0.42) * (0.14 + 0.12 * maria) * (0.45 + 0.55 * (1.0 - nz)) * (1.0 - lit * 0.85);
        moon_body = (albedo * (lit * diffuse * 0.54) + earthshine + float3(0.58, 0.70, 0.90) * (new_rim * 0.28)) * disk_aa * occlude_trans;
    }

    float pulse = 0.96 + 0.04 * sin(c.t * 0.7);
    halo_scale = 0.26 + 0.74 * illum;
    float moon_glow = exp(-max(d_moon - moon_r * 0.78, 0.0) * 7.2) * 0.17 * halo_scale * pulse * (0.45 + 0.55 * occlude_trans);
    float moon_mist = exp(-d_moon * 2.5) * 0.055 * halo_scale * (0.50 + 0.50 * occlude_trans);
    return moon_body + float3(0.64, 0.78, 0.98) * moon_glow + float3(0.46, 0.64, 0.94) * moon_mist;
}

float4 eval_clear_night(VfxCtx c, float moon_phase) {
    float3 col = c.rgb;
    float3 night_sky = lerp(float3(0.06, 0.11, 0.25), float3(0.03, 0.05, 0.12), c.uv_n.y);
    col = lerp_premul_tint(col, night_sky, (c.is_dark > 0.5 ? 0.22 : 0.14) * c.bg_protect * c.fade, c.out_a);

    // 1. 斜向微光銀河星塵帶
    float2 mw = float2(c.uv_n.x * c.aspect * 0.88 + c.uv_n.y * 0.47, -c.uv_n.x * c.aspect * 0.47 + c.uv_n.y * 0.88);
    float band_env = exp(-sq((mw.y - (0.34 - c.aspect * 0.14)) / 0.34));
    float dust = fbm3(mw * float2(1.35, 2.60) + float2(-c.t * 0.008, 1.7));
    float rift = smoothstep(0.44, 0.68, fbm2(mw * float2(1.9, 4.2) + float2(7.3, 2.1)));
    float mw_amt = band_env * smoothstep(0.30, 0.78, dust) * (1.0 - rift * 0.42) * (c.is_dark > 0.5 ? 0.22 : 0.14) * c.bg_protect * c.fade;
    col = add_premul_screen(col, lerp(float3(0.32, 0.48, 0.88), float3(0.62, 0.68, 0.98), smoothstep(0.35, 0.75, dust)) * mw_amt, c.out_a);

    // 2. GPU 遠景微星塵
    float2 s_cell = floor(c.dip_pos * 0.28);
    float2 sr = hash22(s_cell + float2(13.1, 47.7));
    if (sr.x > 0.86) {
        float sd = length((frac(c.dip_pos * 0.28) - 0.5) - (sr - 0.5) * 0.55);
        float tw = 0.35 + 0.65 * (0.5 + 0.5 * sin(c.t * (1.2 + sr.y * 2.4) + sr.x * 31.0));
        float dot_v = smoothstep(0.24, 0.02, sd) * tw * (0.45 + 0.55 * band_env) * smoothstep(0.95, 0.08, c.uv_n.y);
        float3 s_col = sr.y > 0.65 ? float3(0.84, 0.92, 1.0) : float3(1.0, 0.96, 0.88);
        col = add_premul_screen(col, s_col * (dot_v * (c.is_dark > 0.5 ? 0.42 : 0.26) * c.bg_protect * c.fade), c.out_a);
    }

    // 3. 右上角真實 3D 球面月相與克制冷銀月暈
    float halo_scale, d_moon;
    float2 m_delta;
    float3 lunar_core = eval_lunar_disc(c, col, float2(0.74, 0.21), 0.086, moon_phase, 1.0, halo_scale, d_moon, m_delta);

    float pulse = 0.96 + 0.04 * sin(c.t * 0.7);
    float lunar_r = clamp(c.aspect * 0.26, 0.42, 0.62);
    float lunar_arc = 0.45 + 0.55 * smoothstep(-0.25, 0.75, dot(m_delta / max(d_moon, 1e-4), normalize(float2(-0.72, 0.69))));
    float3 lunar_halo = (
        float3(0.68, 0.80, 0.98) * exp(-sq((d_moon - (lunar_r - 0.018)) / 0.040)) * 0.22 +
        float3(0.50, 0.66, 0.96) * exp(-sq((d_moon - (lunar_r + 0.020)) / 0.052)) * 0.14
    ) * lunar_arc * halo_scale * pulse;

    float rim = exp(-c.d_in * 0.48) * smoothstep(0.58, 0.0, c.uv_n.y * 0.8 + (1.0 - c.uv_n.x) * 0.35);
    float strength = (c.is_dark > 0.5 ? 0.82 : 0.62) * c.fade * lerp(0.32, 1.0, c.bg_protect);
    float3 add_light = (lunar_core + lunar_halo * 0.34) * strength + float3(0.64, 0.78, 0.96) * (rim * 0.11 * halo_scale * c.fade);

    return float4(add_premul_screen(col, max(add_light + dither8(c.dip_pos, c.t), 0.0), c.out_a), c.out_a);
}

// ============================================================================
// 模式 2 & 3：多雲（日／夜自適應） / 陰天 — 3D 體積雲海、日間太陽與夜間穿雲冷月
// ============================================================================

float4 eval_clouds(VfxCtx c, bool overcast, float moon_phase, bool is_day) {
    float3 col = c.rgb;
    float2 cloud_p = float2(c.uv_n.x * c.aspect * 1.38, c.uv_n.y * 1.62);

    if (!overcast && is_day) {
        float2 sun_uv = float2(0.76, 0.10);
        float2 sun_delta = (c.uv_n - sun_uv) * float2(c.aspect, 1.0);
        float d_sun = length(sun_delta);
        float2 sun_dir = normalize(float2(0.76, -0.65));

        col = lerp_premul_tint(col, lerp(float3(0.20, 0.46, 0.84), float3(0.38, 0.60, 0.88), c.uv_n.y), (c.is_dark > 0.5 ? 0.16 : 0.11) * c.bg_protect * c.fade, c.out_a);

        // 遠雲（5 octaves）＋ 近雲與光照對（8 octaves）取代舊版 40 octaves
        float c_far = sample_cloud(cloud_p * 0.82 + float2(3.1, 1.4), c.t, 0.048, 0.36);
        float2 cn = sample_cloud_lit(cloud_p * 1.32 + float2(11.7, 4.9), c.t, 0.088, 0.42, sun_dir * 0.14);
        float c_near = cn.x;
        float direct_light = saturate((cn.x - cn.y) * 3.2 + 0.36);

        float sky_mask = smoothstep(1.06, 0.08, c.uv_n.y) * c.fade;
        col = lerp_premul_tint(col, c.is_dark > 0.5 ? float3(0.68, 0.78, 0.92) : float3(0.86, 0.91, 0.98), c_far * 0.55 * sky_mask * (c.is_dark > 0.5 ? 0.20 : 0.16) * c.bg_protect, c.out_a);

        float3 cloud_hi = c.is_dark > 0.5 ? float3(0.95, 0.98, 1.00) : float3(0.99, 1.00, 1.00);
        float3 cloud_lo = c.is_dark > 0.5 ? float3(0.32, 0.42, 0.58) : float3(0.56, 0.65, 0.78);
        float3 near_col = lerp(cloud_lo, cloud_hi, saturate(direct_light * 0.78 + smoothstep(0.85, 0.05, c.uv_n.y) * 0.22));
        col = lerp_premul_tint(col, near_col, c_near * 0.82 * sky_mask * (c.is_dark > 0.5 ? 0.32 : 0.24) * c.bg_protect, c.out_a);

        // 雲層透光率 ＋ 共用物理太陽 ＋ 3-tap 輕量徑向雲隙光（降耗 >70%）
        float2 cloud_drift = float2(-c.t * 0.088, sin(c.t * 0.07) * 0.06);
        float2 sun_cp = float2(sun_uv.x * c.aspect * 1.38, sun_uv.y * 1.62) * 1.32 + float2(11.7, 4.9);
        float c_at_sun = smoothstep(0.42, 0.86, fbm2(sun_cp + cloud_drift));
        float cloud_trans = clamp(exp(-(c_near * 0.92 + c_at_sun * 0.42) * 1.45), 0.26, 1.0);
        float3 solar = eval_optical_sun(sun_delta, d_sun, atan2(sun_delta.y, sun_delta.x), c.t, cloud_trans, 0.58);

        float god_ray = 0.0;
        float2 to_sun = sun_uv - c.uv_n;
        float ray_env = smoothstep(0.08, 0.28, d_sun)
            * smoothstep(-0.28, 0.65, dot(sun_delta / max(d_sun, 1e-4), normalize(float2(-0.76, 0.65))))
            * exp(-d_sun * 1.18);
        if (ray_env > 0.01) {
            [unroll]
            for (int s = 1; s <= 3; s++) {
                float k = (float)s * 0.27;
                float2 sp = c.uv_n + to_sun * k;
                float occl = fbm2(float2(sp.x * c.aspect * 1.38, sp.y * 1.62) * 1.32 + float2(11.7, 4.9) + cloud_drift);
                god_ray += smoothstep(0.68, 0.36, occl) * (1.0 - k * 0.40);
            }
            god_ray = (god_ray * 0.333) * ray_env * (0.42 + 0.58 * (1.0 - c_near * 0.65));
        }

        float silver = exp(-d_sun * 1.60) * pow(saturate(direct_light), 1.50) * c_near * (1.0 - c_near * 0.35);
        float3 sun_comp = (solar * 0.72 + float3(1.00, 0.96, 0.87) * (silver * 0.52 + god_ray * 0.34)) * sky_mask * lerp(0.32, 1.0, c.bg_protect);
        float3 fg_veil = cloud_hi * (c_near * 0.050 * sky_mask);
        col = add_premul_screen(col, max((sun_comp + fg_veil) * (c.is_dark > 0.5 ? 1.0 : 0.78) + dither8(c.dip_pos, c.t), 0.0), c.out_a);
    } else if (!overcast) {
        // 夜間多雲：深藍夜空 ＋ 雲隙微星 ＋ 暗夜立體雲海 ＋ 受雲遮擋的真實 3D 冷月
        float2 moon_uv = float2(0.74, 0.20);
        float2 moon_dir = normalize(float2(0.74, -0.66));
        float sky_mask = smoothstep(1.06, 0.08, c.uv_n.y) * c.fade;

        col = lerp_premul_tint(col, lerp(float3(0.06, 0.11, 0.24), float3(0.03, 0.06, 0.14), c.uv_n.y), (c.is_dark > 0.5 ? 0.22 : 0.14) * c.bg_protect * c.fade, c.out_a);

        float c_far = sample_cloud(cloud_p * 0.82 + float2(3.1, 1.4), c.t, 0.040, 0.34);
        float2 cn = sample_cloud_lit(cloud_p * 1.30 + float2(11.7, 4.9), c.t, 0.072, 0.38, moon_dir * 0.14);
        float c_near = cn.x;
        float direct_light = saturate((cn.x - cn.y) * 2.8 + 0.30);

        // 透過雲縫若隱若現的遠景微星
        float star_vis = saturate(1.0 - (c_far * 0.55 + c_near * 0.85));
        if (star_vis > 0.18) {
            float2 s_cell = floor(c.dip_pos * 0.28);
            float2 sr = hash22(s_cell + float2(13.1, 47.7));
            if (sr.x > 0.88) {
                float sd = length((frac(c.dip_pos * 0.28) - 0.5) - (sr - 0.5) * 0.55);
                float tw = 0.40 + 0.60 * (0.5 + 0.5 * sin(c.t * (1.1 + sr.y * 2.2) + sr.x * 31.0));
                float dot_v = smoothstep(0.22, 0.02, sd) * tw * star_vis * sky_mask;
                col = add_premul_screen(col, float3(0.84, 0.91, 1.0) * (dot_v * (c.is_dark > 0.5 ? 0.30 : 0.18) * c.bg_protect), c.out_a);
            }
        }

        // 右上角真實 3D 球面月相（依近雲覆蓋度自然柔化遮擋）
        float moon_trans = clamp(exp(-c_near * 1.35), 0.28, 1.0);
        float halo_scale, d_moon;
        float2 m_delta;
        float3 lunar_core = eval_lunar_disc(c, col, moon_uv, 0.082, moon_phase, moon_trans, halo_scale, d_moon, m_delta);

        // 暗夜立體雲層（冷銀藍受光面 ＋ 深藍夜影背光面）
        col = lerp_premul_tint(col, c.is_dark > 0.5 ? float3(0.16, 0.22, 0.34) : float3(0.36, 0.43, 0.56), c_far * 0.55 * sky_mask * (c.is_dark > 0.5 ? 0.24 : 0.18) * c.bg_protect, c.out_a);
        float3 n_hi = c.is_dark > 0.5 ? float3(0.46, 0.56, 0.72) : float3(0.64, 0.72, 0.84);
        float3 n_lo = c.is_dark > 0.5 ? float3(0.11, 0.16, 0.26) : float3(0.28, 0.35, 0.48);
        float3 near_col = lerp(n_lo, n_hi, saturate(direct_light * 0.72 + smoothstep(0.85, 0.05, c.uv_n.y) * 0.18));
        col = lerp_premul_tint(col, near_col, c_near * 0.80 * sky_mask * (c.is_dark > 0.5 ? 0.34 : 0.25) * c.bg_protect, c.out_a);

        // 柔和冷月銀邊（無刺眼日間太陽光柱）
        float silver = exp(-d_moon * 1.75) * pow(saturate(direct_light), 1.45) * c_near * (1.0 - c_near * 0.35) * halo_scale;
        float strength = (c.is_dark > 0.5 ? 0.80 : 0.62) * sky_mask * lerp(0.32, 1.0, c.bg_protect);
        float3 night_comp = (lunar_core + float3(0.68, 0.80, 0.98) * (silver * 0.30)) * strength;
        col = add_premul_screen(col, max(night_comp + dither8(c.dip_pos, c.t), 0.0), c.out_a);
    } else {
        col = lerp_premul_tint(col, lerp(float3(0.18, 0.24, 0.33), float3(0.25, 0.31, 0.40), c.uv_n.y), (c.is_dark > 0.5 ? 0.18 : 0.12) * c.bg_protect * c.fade, c.out_a);

        float c_far = sample_cloud(cloud_p * 0.78 + float2(2.4, 0.9), c.t, 0.036, 0.24);
        float2 cm = sample_cloud_lit(cloud_p * 1.24 + float2(9.8, 3.6), c.t, 0.062, 0.28, float2(0.05, -0.13));
        float billow = saturate((cm.x - cm.y) * 2.4 + 0.40);
        float sky_mask = smoothstep(1.10, 0.04, c.uv_n.y) * c.fade;

        float3 ov_lo = c.is_dark > 0.5 ? float3(0.14, 0.18, 0.25) : float3(0.38, 0.44, 0.52);
        float3 ov_hi = c.is_dark > 0.5 ? float3(0.54, 0.61, 0.70) : float3(0.72, 0.78, 0.85);
        col = lerp_premul_tint(col, lerp(ov_lo, ov_hi, billow * 0.84), saturate(c_far * 0.54 + cm.x * 0.78) * sky_mask * (c.is_dark > 0.5 ? 0.36 : 0.26) * c.bg_protect, c.out_a);

        float seam = smoothstep(0.56, 0.92, billow) * cm.x * sky_mask;
        float sky_break = saturate(1.0 - cm.x * 0.75) * exp(-length((c.uv_n - float2(0.68, 0.18)) * float2(c.aspect, 1.4)) * 1.35) * sky_mask;
        col = add_premul_screen(col, float3(0.76, 0.83, 0.91) * ((seam * 0.16 + sky_break * 0.12) * (c.is_dark > 0.5 ? 1.0 : 0.72)), c.out_a);
    }
    return float4(col, c.out_a);
}

// ============================================================================
// 模式 4：霧 / 霾 — 四周毛玻璃柔焦 ＋ 三層域扭曲絲綢流霧 ＋ 極細懸浮微塵（零大圓圈）
// ============================================================================

float4 eval_fog(VfxCtx c) {
    float3 col = c.rgb;
    float blur_mask = saturate(smoothstep(30.0, 0.0, c.d_in) * 0.78 + smoothstep(0.54, 1.0, c.uv_n.y) * 0.36) * c.fade;
    if (blur_mask > 0.02) {
        float2 step_uv = float2(1.9, 1.9) * c.dpi_scale * copy_rect.zw;
        float4 s1 = src_tex.SampleLevel(src_samp, clamp_copy_uv(c.base_uv + float2(step_uv.x, 0.0)), 0.0);
        float4 s2 = src_tex.SampleLevel(src_samp, clamp_copy_uv(c.base_uv - float2(step_uv.x, 0.0)), 0.0);
        float4 s3 = src_tex.SampleLevel(src_samp, clamp_copy_uv(c.base_uv + float2(0.0, step_uv.y)), 0.0);
        float4 s4 = src_tex.SampleLevel(src_samp, clamp_copy_uv(c.base_uv - float2(0.0, step_uv.y)), 0.0);
        float3 blurred = (col * 2.0 + s1.rgb + s2.rgb + s3.rgb + s4.rgb) / 6.0;
        col = lerp(col, blurred, blur_mask * 0.58 * smoothstep(0.25, 0.75, min(min(s1.a, s2.a), min(s3.a, s4.a))));
    }

    // 2-octave 域扭曲驅動三層絲綢濃霧流帶（15 → 10 octaves，零硬圓輪廓）
    float2 fp = float2(c.uv_n.x * c.aspect * 1.02, c.uv_n.y * 1.75);
    float2 w1 = float2(fbm2(fp * 0.92 + float2(-c.t * 0.046, 1.2)), fbm2(fp * 0.92 + float2(c.t * 0.032, 5.8)));
    float fog_far = fbm2(fp * 0.78 + w1 * 0.75 + float2(-c.t * 0.034, 0.4));
    float fog_mid = fbm3(fp * 1.18 + w1 * 0.92 + float2(-c.t * 0.068, 2.1));
    float fog_low = fbm2(fp * float2(0.95, 2.25) - w1 * 0.55 + float2(c.t * 0.044, 4.3));

    float low_band = smoothstep(0.22, 0.98, c.uv_n.y) * smoothstep(0.26, 0.78, fog_low);
    float fog_den = saturate(smoothstep(0.22, 0.82, fog_far * 0.45 + fog_mid * 0.55) * 0.82 + low_band * 0.42);

    float3 fog_cool = c.is_dark > 0.5 ? float3(0.68, 0.75, 0.83) : float3(0.86, 0.90, 0.94);
    float3 fog_warm = c.is_dark > 0.5 ? float3(0.79, 0.82, 0.85) : float3(0.93, 0.94, 0.95);
    float3 fog_col = lerp(fog_cool, fog_warm, smoothstep(0.28, 0.76, fog_mid));
    col = lerp_premul_tint(col, fog_col, fog_den * (c.is_dark > 0.5 ? 0.40 : 0.30) * c.bg_protect * c.fade, c.out_a);

    // 極細微懸浮塵點（r = 1.1..2.1 DIP）
    float motes = 0.0;
    float2 m_cell = float2(58.0, 44.0);
    float2 m_sh = c.dip_pos - float2(c.t * 7.5, sin(c.t * 0.32 + c.dip_pos.x * 0.014) * 4.5);
    float2 m_rnd = hash22(floor(m_sh / m_cell) + float2(71.3, 19.9));
    if (m_rnd.x >= 0.62) {
        float dist = length(((frac(m_sh / m_cell) - 0.5) - (m_rnd - 0.5) * 0.54) * m_cell) / (1.1 + m_rnd.y);
        motes = exp(-dist * dist * 2.8) * smoothstep(1.0, 0.15, dist) * (0.40 + 0.60 * sin(c.t * (0.65 + m_rnd.y) + m_rnd.x * 16.0));
    }

    float center_clear = 1.0 - 0.52 * exp(-length((c.uv_n - float2(0.42, 0.46)) * float2(1.4, 1.9)));
    float fg_veil = (fog_den * 0.11 + low_band * 0.06) * center_clear * c.fade;
    float diffuse_haze = exp(-length((c.uv_n - float2(0.70, 0.14)) * float2(c.aspect * 0.65, 1.15)) * 1.10);
    float3 add_light =
        fog_col * (fg_veil + blur_mask * (c.is_dark > 0.5 ? 0.09 : 0.07))
        + fog_warm * (diffuse_haze * (c.is_dark > 0.5 ? 0.14 : 0.09) * c.bg_protect * c.fade)
        + float3(0.90, 0.94, 0.98) * (motes * (c.is_dark > 0.5 ? 0.09 : 0.06) * c.fade);
    return float4(add_premul_screen(col, max(add_light + dither8(c.dip_pos, c.t), 0.0), c.out_a), c.out_a);
}

// ============================================================================
// Pixel Shader 主入口：統一建構 VfxCtx 並以 [branch] 單一路徑分派
// ============================================================================

float4 ps_weather(float4 pos : SV_Position) : SV_Target {
    float2 base_uv = (pos.xy - copy_rect.xy) * copy_rect.zw;
    float4 base_col = src_tex.SampleLevel(src_samp, base_uv, 0.0);

    float intensity = saturate(anim_params.y);
    if (intensity <= 0.001 || base_col.a <= 0.001) return base_col;

    float2 pill_half = pill_rect.zw * 0.5;
    float d_pill = sd_rrect(pos.xy - (pill_rect.xy + pill_half), pill_half, copy_bounds.z);
    if (d_pill > 0.5) return base_col;

    float dpi_scale = max(copy_bounds.w, 0.5);
    float edge_fade = saturate(-d_pill / (3.2 * dpi_scale));
    if (edge_fade <= 0.001) return base_col;

    float is_dark = anim_params.z;
    float lum = dot(base_col.rgb / max(base_col.a, 1e-4), float3(0.299, 0.587, 0.114));

    VfxCtx c;
    c.rgb = base_col.rgb;
    c.out_a = base_col.a;
    c.base_uv = base_uv;
    c.dip_pos = (pos.xy - pill_rect.xy) / dpi_scale;
    c.pill_sz = max(pill_rect.zw / dpi_scale, float2(1.0, 1.0));
    c.uv_n = c.dip_pos / c.pill_sz;
    c.aspect = c.pill_sz.x / c.pill_sz.y;
    c.d_in = max(-d_pill / dpi_scale, 0.0);
    c.dpi_scale = dpi_scale;
    c.fade = intensity * edge_fade;
    c.is_dark = is_dark;
    c.bg_protect = is_dark > 0.5 ? smoothstep(0.66, 0.28, lum) : smoothstep(0.20, 0.56, lum);
    c.t = anim_params.x;

    int mode = (int)(anim_params.w + 0.5);
    [branch]
    if (mode == 5 || mode == 6) return eval_rain_or_storm(c, mode == 6 ? 1.0 : 0.0);
    else if (mode == 7) return eval_snow(c);
    else if (mode == 0) return eval_clear_day(c);
    else if (mode == 1) return eval_clear_night(c, extra_params.x);
    else if (mode == 2 || mode == 3) return eval_clouds(c, mode == 3, extra_params.x, extra_params.y > 0.5);
    else if (mode == 4) return eval_fog(c);
    return base_col;
}
