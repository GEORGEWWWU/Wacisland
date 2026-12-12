// Wacisland Unified 8-Weather Post-Process Shader (HLSL SM 5.0)
//
// 獨立原始碼外掛模組（src/weather_vfx）：為全部 8 種天氣提供螢幕空間光影、材質與光學折射：
//   0 = ClearDay     ：清澈晴空藍絲狀高空捲雲、右上高曝純白太陽、彩虹色散大日暈環與對角鏡頭光斑
//   1 = ClearNight   ：深空極光星雲微流、冷月銀輝暈染與月光輪廓邊
//   2 = PartlyCloudy ：雙層視差 FBM 體積流動雲（具方向受光／背光立體層次）與雲隙暖金透光
//   3 = Cloudy       ：厚重層積鉛灰立體陰雲、緩慢壓頂氣流與微弱天光縫隙
//   4 = Fog          ：雙層域名扭曲濃霧波帶與卡片四周玻璃冷凝柔焦微霧
//   5 = Rain         ：HyperOS 風格雙層嚴格單調下滑蛇行水滴、拖尾水痕、附著微珠與即時光學折射色散
//   6 = Storm        ：暴雨加速加濃版水珠折射，並與 D2D 雷雨折線閃電同相位觸發冷白電光過曝高光
//   7 = Snow         ：卡片四周冰晶結霜（Window Frost）法線微折射、閃耀冰晶微粒與近景散景大雪花
//
// 嚴格設計準則：
// - 全程遵守 DirectComposition Premultiplied Alpha（所有疊加色均受 out_a 約束，絕無邊緣溢色）。
// - 採 [branch] 依常數 weather_mode 分派，GPU 波前 100% 一致僅執行當前單一天氣分支。
// - 核心文字閱讀區維持高對比與清晰度，邊緣過渡以膠囊 SDF 精準保護。

cbuffer WeatherVfxParams : register(b0) {
    float4 viewport;      // (canvas_w_px, canvas_h_px, 1/canvas_w_px, 1/canvas_h_px)
    float4 pill_rect;     // (pill_x_px, pill_y_px, pill_w_px, pill_h_px)
    float4 copy_rect;     // (copy_x_px, copy_y_px, 1/copy_tex_w, 1/copy_tex_h)
    float4 copy_bounds;   // (copy_valid_w_px, copy_valid_h_px, corner_r_px, dpi_scale)
    float4 anim_params;   // (time_sec, intensity, is_dark, weather_mode 0..7)
};

Texture2D<float4> src_tex : register(t0);
SamplerState src_samp : register(s0);

float4 vs_weather(uint vi : SV_VertexID) : SV_Position {
    float2 uv = float2((vi << 1) & 2, vi & 2);
    return float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
}

// ============================================================================
// 共用數學、雜訊與膠囊保護工具
// ============================================================================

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

// 旋轉矩陣消除 FBM 軸向方格感
static const float2x2 FBM_ROT = float2x2(0.80, -0.60, 0.60, 0.80);

float fbm3(float2 p) {
    float v = 0.0;
    float a = 0.52;
    [unroll]
    for (int i = 0; i < 3; i++) {
        v += a * value_noise(p);
        p = mul(FBM_ROT, p) * 2.03 + float2(17.1, 31.7);
        a *= 0.50;
    }
    return v;
}

float fbm4(float2 p) {
    float v = 0.0;
    float a = 0.50;
    [unroll]
    for (int i = 0; i < 4; i++) {
        v += a * value_noise(p);
        p = mul(FBM_ROT, p) * 2.02 + float2(13.7, 29.3);
        a *= 0.50;
    }
    return v;
}

// 圓角膠囊有號距離場（負值代表膠囊內部）
float sd_rrect(float2 p, float2 half_sz, float r) {
    float2 q = abs(p) - (half_sz - float2(r, r));
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

// 與 d2d.rs 完全同相位的雷雨雙重爆閃脈衝（回傳 [0, 1]）
float storm_flash_pulse(float t) {
    float period = 5.4;
    float ph = frac(t / period);
    // 主閃（短促銳利）+ 0.16s 後的次閃（餘光）
    float p1 = exp(-pow((ph - 0.12) / 0.016, 2.0));
    float p2 = exp(-pow((ph - 0.165) / 0.024, 2.0)) * 0.62;
    // 每隔一個週期略降強度，呈現自然非機械感
    float cyc = floor(t / period);
    float amp = 0.68 + 0.32 * hash12(float2(cyc, 19.3));
    return saturate((p1 + p2) * amp);
}

// 預乘 Alpha 柔和 Screen 疊加（維持文字清晰度且絕不越界）
float3 add_premul_screen(float3 base_pm, float3 add_linear, float out_a) {
    float3 inv = max(float3(out_a, out_a, out_a) - base_pm, 0.0);
    float3 blended = base_pm + add_linear * (0.42 * out_a + 0.58 * inv);
    return clamp(blended, 0.0, out_a);
}

// 預乘 Alpha 柔和霧層混色
float3 lerp_premul_tint(float3 base_pm, float3 tint_linear, float amount, float out_a) {
    float3 target = tint_linear * out_a;
    return clamp(lerp(base_pm, target, saturate(amount)), 0.0, out_a);
}

// ============================================================================
// 模式 5 & 6：雨天 / 雷雨 — 玻璃附著水珠、單調下滑水痕與即時光學折射
// ============================================================================

float sliding_drop_layer(
    float2 dip_pos,
    float t,
    float2 cell_size,
    float speed,
    float drop_scale,
    float density_cut,
    float seed_offset
) {
    float col_idx = floor(dip_pos.x / cell_size.x);
    float col_rand = hash12(float2(col_idx + seed_offset, seed_offset * 1.7 + 3.1));

    float col_speed = speed * (0.78 + 0.44 * col_rand);
    float y_shift = t * col_speed * cell_size.y + col_rand * cell_size.y * 2.3;
    float2 shifted = float2(dip_pos.x, dip_pos.y - y_shift);

    float2 id = floor(shifted / cell_size);
    float2 gv = frac(shifted / cell_size) - 0.5;

    float2 rnd = hash22(id + float2(seed_offset * 13.7, seed_offset * 7.3));
    if (rnd.x < density_cut) {
        return 0.0;
    }

    // 嚴格單調向下的停頓-加速曲線（導數恆 >= +0.114 > 0，絕不往上回彈）
    float w_t = t * col_speed * 6.2831853 + rnd.y * 6.2831853;
    float drop_y_norm = -0.105 * sin(w_t) - 0.018 * sin(2.0 * w_t);

    // 綁定卡片絕對 Y 的自然蛇行軌道（主水滴與拖尾共軌）
    float w_arg = dip_pos.y * 0.085 + rnd.x * 19.0;
    float wiggle = (sin(w_arg) * 0.65 + sin(w_arg * 2.3 + rnd.y * 6.28) * 0.35) * 0.11;
    float drop_x_norm = (rnd.x - 0.5) * 0.34 + wiggle;

    float2 d_dip = (gv - float2(drop_x_norm, drop_y_norm)) * cell_size;

    // 1. 重力下垂淚滴主體
    float r_main = (2.7 + 1.65 * rnd.y) * drop_scale;
    float2 tear = d_dip;
    float upper_pinch = 1.0 + saturate(-tear.y / (r_main * 1.8)) * 0.38;
    tear.x *= upper_pinch;
    tear.y *= 0.78;
    float dist_main = length(tear) / max(r_main, 0.5);
    float h_main = sqrt(saturate(1.0 - dist_main * dist_main)) * smoothstep(1.02, 0.80, dist_main);

    // 2. 漸消滑落長水痕
    float above = (drop_y_norm - gv.y) * cell_size.y;
    float trail_len = cell_size.y * 0.54;
    float cell_top_fade = smoothstep(-0.49, -0.34, gv.y);
    float h_trail = 0.0;
    if (above > 0.0 && above < trail_len) {
        float fade = pow(saturate(1.0 - above / trail_len), 1.25) * cell_top_fade;
        float trail_w = r_main * (0.44 * fade + 0.14);
        float t_norm = abs(d_dip.x) / max(trail_w, 0.35);
        h_trail = sqrt(saturate(1.0 - t_norm * t_norm)) * fade * 0.58;
        h_trail *= smoothstep(0.0, r_main * 0.65, above);
    }

    // 3. 軌跡殘留微水珠
    float h_beads = 0.0;
    if (above > r_main * 1.1 && above < trail_len * 0.92) {
        float bead_step = 9.0 * drop_scale;
        float bead_id = floor(above / bead_step);
        float bead_local_y = frac(above / bead_step) - 0.5;
        float b_rnd = hash12(float2(id.x + bead_id * 3.7, id.y + seed_offset * 11.3));
        if (b_rnd > 0.30) {
            float fade_b = saturate(1.0 - above / trail_len) * cell_top_fade;
            float r_bead = (0.90 + 0.78 * b_rnd) * drop_scale * (0.45 + 0.55 * fade_b);
            float2 bd = float2(d_dip.x + (b_rnd - 0.5) * 1.1, bead_local_y * bead_step);
            bd.y *= 0.88;
            float db = length(bd) / max(r_bead, 0.35);
            h_beads = sqrt(saturate(1.0 - db * db)) * fade_b * 0.78;
        }
    }

    return max(h_main, max(h_trail, h_beads));
}

float static_beads_layer(float2 dip_pos, float t, float cell_sz, float seed_offset) {
    float2 id = floor(dip_pos / cell_sz);
    float2 gv = frac(dip_pos / cell_sz) - 0.5;

    float2 rnd = hash22(id + float2(seed_offset * 17.3, seed_offset * 5.9));
    float rnd3 = hash12(id + float2(seed_offset * 3.1, 41.7));
    if (rnd3 < 0.52) {
        return 0.0;
    }

    float life = frac(t * (0.08 + 0.07 * rnd3) + rnd.x * 5.7);
    float env = smoothstep(0.0, 0.14, life) * smoothstep(1.0, 0.78, life);
    if (env <= 0.001) {
        return 0.0;
    }

    float2 center = (rnd - 0.5) * 0.56;
    float2 d_dip = (gv - center) * cell_sz;
    float r = (1.15 + 1.35 * rnd3) * (0.65 + 0.35 * env);
    d_dip.x *= 1.0 + saturate(-d_dip.y / (r * 1.9)) * 0.18;
    d_dip.y *= 0.88;

    float dist = length(d_dip) / max(r, 0.4);
    return sqrt(saturate(1.0 - dist * dist)) * smoothstep(1.02, 0.80, dist) * env * 0.78;
}

float top_rim_beads(float2 dip_pos, float2 pill_sz_dip, float t) {
    if (dip_pos.y > 10.5 || dip_pos.x < 20.0 || dip_pos.x > pill_sz_dip.x - 20.0) {
        return 0.0;
    }
    float cell_x = 13.5;
    float id = floor(dip_pos.x / cell_x);
    float gx = frac(dip_pos.x / cell_x) - 0.5;
    float r1 = hash12(float2(id, 73.1));
    float r2 = hash12(float2(id + 19.3, 12.7));
    if (r1 < 0.36) {
        return 0.0;
    }
    float life = frac(t * (0.16 + 0.12 * r2) + r1 * 4.1);
    float env = smoothstep(0.0, 0.15, life) * smoothstep(1.0, 0.72, life);

    float cx = (r1 - 0.5) * 0.58 * cell_x;
    float cy = 2.6 + r2 * 3.0;
    float rx = (1.15 + 1.05 * r2) * (0.7 + 0.3 * env);
    float ry = rx * 0.78;
    float2 d = float2((gx * cell_x - cx) / max(rx, 0.35), (dip_pos.y - cy) / max(ry, 0.35));
    float dist = length(d);
    return sqrt(saturate(1.0 - dist * dist)) * env * 0.72;
}

float sample_rain_height(float2 dip_pos, float2 pill_sz_dip, float t, float storm_boost) {
    float h1 = sliding_drop_layer(
        dip_pos,
        t,
        float2(32.0, 134.0),
        0.25 + storm_boost * 0.07,
        1.08,
        0.34 - storm_boost * 0.08,
        1.0
    );
    float h2 = sliding_drop_layer(
        dip_pos + float2(15.5, 42.0),
        t + 17.3,
        float2(22.0, 104.0),
        0.33 + storm_boost * 0.09,
        0.74,
        0.46 - storm_boost * 0.08,
        2.0
    );
    float h3 = static_beads_layer(dip_pos, t, 17.5, 3.0);
    float h4 = static_beads_layer(dip_pos + float2(7.3, 11.1), t + 9.2, 12.0, 4.0) * 0.72;
    float h_rim = top_rim_beads(dip_pos, pill_sz_dip, t);
    return max(max(h1, h2 * 0.88), max(max(h3, h4), h_rim));
}

float4 eval_rain_or_storm(
    float4 base_col,
    float2 base_uv,
    float2 dip_pos,
    float2 pill_sz_dip,
    float d_pill_dip,
    float dpi_scale,
    float intensity,
    float edge_fade,
    float is_dark,
    float t,
    float storm_boost
) {
    float out_a = base_col.a;
    float flash = storm_boost > 0.5 ? storm_flash_pulse(t) : 0.0;

    float h_c = sample_rain_height(dip_pos, pill_sz_dip, t, storm_boost);
    float3 col_rgb = base_col.rgb;

    // 雷雨爆閃瞬間：整片玻璃邊緣與右上方天際同步映出柔和冷藍電光反射
    if (flash > 0.01) {
        float2 uv_n = dip_pos / max(pill_sz_dip, float2(1.0, 1.0));
        float sky_rad = exp(-length((uv_n - float2(0.80, 0.16)) * float2(1.3, 1.8)) * 2.2);
        float rim_flash = exp(-max(-d_pill_dip, 0.0) * 0.18);
        float flash_glow = flash * (sky_rad * 0.18 + rim_flash * 0.14) * intensity * edge_fade;
        float3 bolt_tint = is_dark > 0.5 ? float3(0.76, 0.88, 1.0) : float3(0.88, 0.94, 1.0);
        col_rgb = add_premul_screen(col_rgb, bolt_tint * flash_glow, out_a);
    }

    // 非水珠區域直接保留清晰原貌（僅帶極淡雷雨反光）
    if (h_c <= 0.004) {
        return float4(col_rgb, out_a);
    }

    float eps = 0.42;
    float h_r = sample_rain_height(dip_pos + float2(eps, 0.0), pill_sz_dip, t, storm_boost);
    float h_l = sample_rain_height(dip_pos - float2(eps, 0.0), pill_sz_dip, t, storm_boost);
    float h_d = sample_rain_height(dip_pos + float2(0.0, eps), pill_sz_dip, t, storm_boost);
    float h_u = sample_rain_height(dip_pos - float2(0.0, eps), pill_sz_dip, t, storm_boost);
    float2 grad = float2(h_r - h_l, h_d - h_u) / (2.0 * eps);

    float mask = smoothstep(0.01, 0.22, h_c) * intensity * edge_fade;
    float refract_dip = (9.2 + storm_boost * 1.8) * intensity * edge_fade;
    float2 offset_px = -grad * (refract_dip * dpi_scale);

    float max_off_px = 14.0 * dpi_scale;
    float off_len = length(offset_px);
    if (off_len > max_off_px) {
        offset_px *= (max_off_px / off_len);
    }

    float2 uv_min = float2(0.5, 0.5) * copy_rect.zw;
    float2 uv_max = (copy_bounds.xy - float2(0.5, 0.5)) * copy_rect.zw;

    float2 uv_r = clamp(base_uv + offset_px * 1.08 * copy_rect.zw, uv_min, uv_max);
    float2 uv_g = clamp(base_uv + offset_px * 1.00 * copy_rect.zw, uv_min, uv_max);
    float2 uv_b = clamp(base_uv + offset_px * 0.92 * copy_rect.zw, uv_min, uv_max);

    float4 s_r = src_tex.SampleLevel(src_samp, uv_r, 0.0);
    float4 s_g = src_tex.SampleLevel(src_samp, uv_g, 0.0);
    float4 s_b = src_tex.SampleLevel(src_samp, uv_b, 0.0);

    float3 refracted_rgb = float3(s_r.r, s_g.g, s_b.b);
    float sample_valid = smoothstep(0.15, 0.65, min(s_g.a, out_a));
    col_rgb = lerp(col_rgb, refracted_rgb, mask * sample_valid);

    float3 N = normalize(float3(-grad.x * 2.1, -grad.y * 2.1, 1.0));
    float3 L_top = normalize(float3(-0.46, -0.74, 0.49));
    float spec_sharp = pow(saturate(dot(N, L_top)), 26.0);
    float spec_soft = pow(saturate(dot(N, L_top)), 6.0) * 0.16;

    float3 L_bot = normalize(float3(0.24, 0.78, 0.58));
    float caustic = pow(saturate(dot(N, L_bot)), 10.0) * 0.22;

    float rim_factor = smoothstep(0.55, 0.06, h_c) * saturate(grad.y * 0.9 + 0.35);
    float dark_mul = 1.0 - rim_factor * (is_dark > 0.5 ? 0.24 : 0.18) * mask;
    col_rgb *= dark_mul;

    // 雷雨閃電時水珠表面高光同步激增冷白反光
    float flash_spec = flash * (spec_sharp * 0.75 + spec_soft * 0.85);
    float light_boost = (is_dark > 0.5 ? 0.56 : 0.46) * (spec_sharp + spec_soft) + caustic * 0.36;
    float3 highlight = (float3(0.95, 0.98, 1.0) * light_boost + float3(0.84, 0.93, 1.0) * flash_spec) * mask * out_a;
    col_rgb = clamp(col_rgb + highlight, 0.0, out_a);

    return float4(col_rgb, out_a);
}

// ============================================================================
// 模式 7：下雪 — 四週冰晶霜紋（Window Frost）折射 ＋ 閃耀冰晶 ＋ 淺景深散景雪花
// ============================================================================

float sample_frost_crystal(float2 dip_pos, float t) {
    // 雙尺度多方向結晶雜訊，營造真實窗霜分枝紋理
    float2 p1 = dip_pos * 0.135;
    float2 warp = float2(
        fbm3(p1 + float2(2.3, 7.1)),
        fbm3(p1 + float2(11.7, 4.9))
    );
    float n_macro = fbm3(p1 * 1.45 + warp * 1.65);
    float n_micro = value_noise(dip_pos * 0.58 + warp * 2.4 + float2(0.0, t * 0.04));
    // 尖銳結晶脊線（類似冰花脈絡）
    float ridge = 1.0 - abs(n_macro * 2.0 - 1.0);
    ridge = pow(saturate(ridge), 1.8);
    return saturate(ridge * 0.72 + n_micro * 0.36);
}

float eval_bokeh_snow(float2 dip_pos, float t) {
    // 少量大型失焦近景散景雪花，呈現柔和相機淺景深
    float2 cell = float2(88.0, 74.0);
    float2 shifted = dip_pos - float2(sin(t * 0.42 + dip_pos.y * 0.015) * 14.0, t * 22.0);
    float2 id = floor(shifted / cell);
    float2 gv = frac(shifted / cell) - 0.5;
    float2 rnd = hash22(id + float2(31.7, 59.3));
    if (rnd.x < 0.54) {
        return 0.0;
    }
    float2 offset = (rnd - 0.5) * 0.48;
    float2 d = (gv - offset) * cell;
    float r = 4.2 + rnd.y * 3.8;
    float dist = length(d) / r;
    // 柔和光環散景圈
    float disc = smoothstep(1.0, 0.25, dist);
    float ring = smoothstep(1.0, 0.72, dist) * smoothstep(0.45, 0.78, dist) * 0.28;
    return (disc * 0.55 + ring) * (0.55 + 0.45 * sin(t * 1.4 + rnd.x * 12.0));
}

float4 eval_snow(
    float4 base_col,
    float2 base_uv,
    float2 dip_pos,
    float2 pill_sz_dip,
    float d_pill_dip,
    float dpi_scale,
    float intensity,
    float edge_fade,
    float is_dark,
    float t
) {
    float out_a = base_col.a;
    float dist_in = max(-d_pill_dip, 0.0);

    // 結霜帶：僅覆蓋卡片四週邊緣（深度約 18-30 DIP，角落略寬），中央文字區保持 100% 通透
    float2 uv_n = dip_pos / max(pill_sz_dip, float2(1.0, 1.0));
    float corner_bias = saturate(length((uv_n - 0.5) * float2(1.45, 1.65)) - 0.48) * 15.0;
    float frost_depth = 14.0 + corner_bias;
    float edge_band = smoothstep(frost_depth, 0.0, dist_in);

    float3 col_rgb = base_col.rgb;

    if (edge_band > 0.005) {
        float c_val = sample_frost_crystal(dip_pos, t);
        // 邊緣不規則結霜侵蝕輪廓（像真實窗戶結霜往內長出鋸齒冰枝）
        float frost_mask = smoothstep(0.28, 0.82, edge_band + (c_val - 0.48) * 0.62) * edge_band;
        frost_mask *= intensity * edge_fade;

        if (frost_mask > 0.004) {
            // 冰晶法線梯度微折射（碎裂磨砂感，絕不破壞中心字體）
            float eps = 0.65;
            float cr = sample_frost_crystal(dip_pos + float2(eps, 0.0), t);
            float cd = sample_frost_crystal(dip_pos + float2(0.0, eps), t);
            float2 grad = float2(cr - c_val, cd - c_val) / eps;

            float2 off_px = grad * (5.2 * dpi_scale * frost_mask);
            float2 uv_min = float2(0.5, 0.5) * copy_rect.zw;
            float2 uv_max = (copy_bounds.xy - float2(0.5, 0.5)) * copy_rect.zw;
            float2 uv_s = clamp(base_uv + off_px * copy_rect.zw, uv_min, uv_max);
            float4 refr = src_tex.SampleLevel(src_samp, uv_s, 0.0);
            float valid = smoothstep(0.15, 0.65, min(refr.a, out_a));
            col_rgb = lerp(col_rgb, refr.rgb, frost_mask * 0.72 * valid);

            // 冰藍霜霧覆色
            float3 frost_tint = is_dark > 0.5 ? float3(0.76, 0.90, 1.0) : float3(0.88, 0.95, 1.0);
            col_rgb = lerp_premul_tint(col_rgb, frost_tint, frost_mask * (is_dark > 0.5 ? 0.30 : 0.24), out_a);

            // 緩慢閃耀的冰晶高光微粒（Sparkle）
            float2 sp_id = floor(dip_pos * 0.45);
            float sp_r = hash12(sp_id + float2(5.1, 19.7));
            float sparkle = step(0.86, sp_r) * pow(0.5 + 0.5 * sin(t * 2.6 + sp_r * 40.0), 6.0);
            float crystal_spec = (pow(saturate(c_val), 3.0) * 0.22 + sparkle * 0.48) * frost_mask;
            col_rgb = add_premul_screen(col_rgb, float3(0.90, 0.97, 1.0) * crystal_spec, out_a);
        }
    }

    // 前景淺景深散景雪花（極柔低不透明度，不擋文字）
    float bokeh = eval_bokeh_snow(dip_pos, t) * intensity * edge_fade;
    if (bokeh > 0.003) {
        float3 b_tint = is_dark > 0.5 ? float3(0.86, 0.94, 1.0) : float3(0.95, 0.98, 1.0);
        float b_str = is_dark > 0.5 ? 0.17 : 0.14;
        col_rgb = add_premul_screen(col_rgb, b_tint * (bokeh * b_str), out_a);
    }

    // 卡片頂緣柔和冷藍月霜邊
    float top_frost = exp(-max(dip_pos.y, 0.0) * 0.28) * smoothstep(20.0, 56.0, dip_pos.x)
        * smoothstep(20.0, 56.0, pill_sz_dip.x - dip_pos.x);
    col_rgb = add_premul_screen(
        col_rgb,
        float3(0.82, 0.94, 1.0) * (top_frost * (is_dark > 0.5 ? 0.14 : 0.10) * intensity * edge_fade),
        out_a
    );

    return float4(col_rgb, out_a);
}

// ============================================================================
// 模式 0：晴天（日間）— 晴空藍絲狀高空捲雲 ＋ 白熾太陽 ＋ 彩虹色散大日暈環 ＋ 對角光學光斑
// ============================================================================

float4 eval_clear_day(
    float4 base_col,
    float2 dip_pos,
    float2 pill_sz_dip,
    float d_pill_dip,
    float intensity,
    float edge_fade,
    float is_dark,
    float t
) {
    float out_a = base_col.a;
    float2 uv_n = dip_pos / max(pill_sz_dip, float2(1.0, 1.0));
    float aspect = pill_sz_dip.x / max(pill_sz_dip.y, 1.0);

    // 保護前景文字對比：高對比文字區降低底色／捲雲混合權重，維持數字與字體銳利清晰
    float3 base_unpm = base_col.rgb / max(out_a, 1e-4);
    float base_lum = dot(base_unpm, float3(0.299, 0.587, 0.114));
    float bg_protect = is_dark > 0.5
        ? smoothstep(0.68, 0.30, base_lum)
        : smoothstep(0.22, 0.56, base_lum);

    float3 col_rgb = base_col.rgb;

    // 太陽主光心位於卡片右上方（與 D2D 背景層同心）
    float2 sun_uv = float2(0.84, 0.17);
    float2 delta = (uv_n - sun_uv) * float2(aspect, 1.0);
    float dist = length(delta);
    float angle = atan2(delta.y, delta.x);
    float2 dir_from_sun = delta / max(dist, 1e-4);

    // 1. 晴空藍大氣底蘊 ＋ 微微斜向飄拂的絲狀高空捲雲（Cirrus Wisps）
    float2 cirrus_p = float2(
        uv_n.x * aspect * 0.974 - uv_n.y * 0.225,
        uv_n.x * aspect * 0.225 + uv_n.y * 0.974
    );
    float warp = fbm3(cirrus_p * float2(0.95, 2.35) + float2(-t * 0.018, 0.0));
    float c1 = fbm3(cirrus_p * float2(1.05, 5.10) + float2(-t * 0.024, warp * 0.72));
    float c2 = fbm3(cirrus_p * float2(0.62, 3.05) + float2(-t * 0.038 + 4.7, warp * 0.45 + 1.9));
    float cirrus_raw = smoothstep(0.41, 0.79, c1 * 0.58 + c2 * 0.42);
    float sky_vert = smoothstep(1.08, 0.12, uv_n.y);
    float cirrus = cirrus_raw * (0.28 + 0.72 * sky_vert);

    // 輕柔融入晴空天藍氛圍（純淨藍天不偏黃昏橘）
    float3 sky_tint = lerp(float3(0.24, 0.50, 0.90), float3(0.46, 0.70, 0.98), uv_n.y);
    float sky_mix = (is_dark > 0.5 ? 0.16 : 0.11) * bg_protect * intensity * edge_fade;
    col_rgb = lerp_premul_tint(col_rgb, sky_tint, sky_mix, out_a);

    // 絲狀高空捲雲（靠近太陽處被陽光透亮成純白）
    float sun_lit_cloud = exp(-dist * 1.45);
    float3 cirrus_col = lerp(float3(0.76, 0.87, 0.99), float3(0.98, 0.99, 1.0), 0.35 + 0.65 * sun_lit_cloud);
    float cirrus_amt = cirrus * (is_dark > 0.5 ? 0.24 : 0.18) * bg_protect * intensity * edge_fade;
    col_rgb = add_premul_screen(col_rgb, cirrus_col * cirrus_amt, out_a);

    // 2. 右上角高曝純白太陽核心與廣域日光擴散
    float pulse = 0.94 + 0.06 * sin(t * 1.1);
    float sun_core = exp(-dist * 13.5) * 1.10;
    float sun_bloom = exp(-dist * 3.6) * 0.64 * pulse;
    float sun_wash = exp(-dist * 1.35) * 0.28;

    // 3. 標誌性大彩虹色散日暈環（HyperOS Chromatic 22° Solar Halo）
    // 依卡片寬高比自適應半徑，優雅橫跨卡片中上方至中左側
    float halo_r = clamp(aspect * 0.34, 0.58, 0.84);
    float2 to_subject = normalize(float2(-0.78, 0.62));
    float arc_bias = 0.44 + 0.56 * smoothstep(-0.35, 0.72, dot(dir_from_sun, to_subject));
    float arc_breath = (0.86 + 0.14 * sin(angle * 3.0 - t * 0.24)) * (0.94 + 0.06 * sin(t * 0.85));
    float arc_mod = arc_bias * arc_breath;

    // 寬柔四頻帶色散：內暖粉橘 → 中柔金青白 → 外清透天藍 → 極外薰衣草淡紫
    float band_r = exp(-pow((dist - (halo_r - 0.044)) / 0.056, 2.0));
    float band_g = exp(-pow((dist -  halo_r         ) / 0.064, 2.0));
    float band_b = exp(-pow((dist - (halo_r + 0.048)) / 0.068, 2.0));
    float band_v = exp(-pow((dist - (halo_r + 0.088)) / 0.064, 2.0));
    float band_w = exp(-pow((dist - (halo_r - 0.004)) / 0.115, 2.0)) * 0.26;

    float3 rainbow_halo = (
        float3(1.00, 0.58, 0.50) * band_r * 0.58 +
        float3(0.92, 0.99, 0.76) * band_g * 0.46 +
        float3(0.48, 0.78, 1.00) * band_b * 0.60 +
        float3(0.76, 0.56, 1.00) * band_v * 0.46 +
        float3(0.94, 0.97, 1.00) * band_w
    ) * arc_mod;

    // 4. 柔和斜向白藍太陽光薄紗（Soft Diagonal Sunbeams）
    float ray1 = 0.5 + 0.5 * sin(angle * 5.0 + t * 0.18 + 0.6);
    float ray2 = 0.5 + 0.5 * sin(angle * 9.0 - t * 0.14 + 2.3);
    float rays = pow(saturate(ray1 * 0.58 + ray2 * 0.42), 1.85);
    float soft_beams = rays * arc_bias * exp(-dist * 1.20) * 0.24;

    // 5. 沿太陽→畫面中心對角軸分佈的光學鏡頭光斑串（Optical Lens Flare Ghosts）
    float2 flare_axis = float2(0.45, 0.56) - sun_uv;
    float2 f1_pos = sun_uv + flare_axis * (0.44 + 0.022 * sin(t * 0.46));
    float2 f2_pos = sun_uv + flare_axis * (0.88 + 0.028 * cos(t * 0.36));
    float2 f3_pos = sun_uv + flare_axis * (1.30 + 0.020 * sin(t * 0.54));

    float d_f1 = length((uv_n - f1_pos) * float2(aspect, 1.0));
    float d_f2 = length((uv_n - f2_pos) * float2(aspect, 1.0));
    float d_f3 = length((uv_n - f3_pos) * float2(aspect, 1.0));

    // 光斑 1：大彩虹環內側的柔亮純白冰藍光團
    float flare1 = exp(-pow(d_f1 / 0.155, 2.0)) * 0.34;
    // 光斑 2：畫面中偏下的標誌性大號半透明圓形柔邊光斑（Bokeh Disk）
    float r_f2 = 0.165;
    float flare2_disk = smoothstep(r_f2 + 0.028, r_f2 - 0.028, d_f2) * 0.20;
    float flare2_ring = exp(-pow((d_f2 - r_f2) / 0.017, 2.0)) * 0.11;
    // 光斑 3：偏左下遠端的輕柔淡青紫小光斑
    float flare3_disk = smoothstep(0.105, 0.025, d_f3) * 0.12;
    float flare3_rim  = exp(-pow((d_f3 - 0.095) / 0.018, 2.0)) * 0.09;

    // 6. 頂緣極輕清透日光冰白反光（Daylight Top Rim）
    float sweep_x = frac(t * 0.11) * 1.6 - 0.3;
    float glint_x = exp(-pow((uv_n.x - sweep_x) * 4.2, 2.0));
    float top_rim = exp(-max(-d_pill_dip, 0.0) * 0.48) * smoothstep(0.40, 0.0, uv_n.y);
    float rim_glint = top_rim * (0.10 + 0.22 * glint_x);

    float strength = (is_dark > 0.5 ? 0.52 : 0.44) * intensity * edge_fade;
    float3 add_light = (
        float3(1.00, 1.00, 0.99) * sun_core
        + float3(1.00, 0.99, 0.96) * sun_bloom
        + float3(0.84, 0.93, 1.00) * (sun_wash + soft_beams)
        + rainbow_halo * 0.68
        + float3(0.94, 0.98, 1.00) * flare1
        + float3(0.86, 0.94, 1.00) * (flare2_disk + flare2_ring)
        + float3(0.76, 0.90, 1.00) * flare3_disk
        + float3(0.82, 0.72, 1.00) * flare3_rim
    ) * strength
    + float3(0.92, 0.97, 1.00) * (rim_glint * intensity * edge_fade * 0.45);

    col_rgb = add_premul_screen(col_rgb, add_light, out_a);
    return float4(col_rgb, out_a);
}

// ============================================================================
// 模式 1：晴朗（夜間）— 深空微星雲流光 ＋ 冷月銀輝暈染 ＋ 銀色月光邊
// ============================================================================

float4 eval_clear_night(
    float4 base_col,
    float2 dip_pos,
    float2 pill_sz_dip,
    float d_pill_dip,
    float intensity,
    float edge_fade,
    float is_dark,
    float t
) {
    float out_a = base_col.a;
    float2 uv_n = dip_pos / max(pill_sz_dip, float2(1.0, 1.0));
    float aspect = pill_sz_dip.x / max(pill_sz_dip.y, 1.0);

    // 1. 右上冷月柔光暈
    float2 moon_uv = float2(0.84, 0.20);
    float d_moon = length((uv_n - moon_uv) * float2(aspect, 1.0));
    float moon_halo = exp(-d_moon * 2.2) * (0.88 + 0.12 * sin(t * 0.9));
    float moon_outer = exp(-d_moon * 0.95) * 0.32;

    // 2. 低頻流動深空極光／微星雲絲帶（偏上半部，柔和夢幻）
    float2 neb_p = float2(uv_n.x * 2.4 - t * 0.035, uv_n.y * 1.9 + sin(uv_n.x * 3.2 + t * 0.16) * 0.24);
    float neb1 = fbm3(neb_p);
    float neb2 = fbm3(neb_p * 1.7 + float2(4.2, -t * 0.025));
    float ribbon = smoothstep(0.42, 0.78, neb1 * 0.65 + neb2 * 0.35);
    float upper_band = smoothstep(0.95, 0.10, uv_n.y);
    float aurora = ribbon * upper_band;

    // 3. 頂部與右側邊緣冷銀月光輪廓輝光
    float rim = exp(-max(-d_pill_dip, 0.0) * 0.42) * smoothstep(0.65, 0.0, uv_n.y * 0.8 + (1.0 - uv_n.x) * 0.35);

    float strength = (is_dark > 0.5 ? 0.34 : 0.22) * intensity * edge_fade;
    float3 moon_rgb = float3(0.66, 0.82, 1.0);
    float3 neb_a = float3(0.32, 0.54, 0.96);
    float3 neb_b = float3(0.48, 0.36, 0.88);
    float3 neb_col = lerp(neb_a, neb_b, smoothstep(0.3, 0.7, neb2));

    float3 add_light = moon_rgb * (moon_halo * 0.52 + moon_outer * 0.38) * strength
        + neb_col * (aurora * 0.38) * strength
        + float3(0.76, 0.88, 1.0) * (rim * 0.24 * intensity * edge_fade);

    float3 col_rgb = add_premul_screen(base_col.rgb, add_light, out_a);
    return float4(col_rgb, out_a);
}

// ============================================================================
// 模式 2 & 3：多雲 / 陰天 — 雙層視差 FBM 體積流動雲（含方向受光立體層次）
// ============================================================================

float sample_volumetric_cloud(float2 p, float t, float speed, float coverage) {
    float2 drift = float2(-t * speed, sin(t * 0.08) * 0.08);
    float warp = fbm3(p * 0.65 + drift * 0.55);
    float density = fbm4(p + drift + float2(warp * 0.65, -warp * 0.35));
    return smoothstep(coverage, coverage + 0.46, density);
}

float4 eval_clouds(
    float4 base_col,
    float2 dip_pos,
    float2 pill_sz_dip,
    float intensity,
    float edge_fade,
    float is_dark,
    float t,
    bool overcast
) {
    float out_a = base_col.a;
    float2 uv_n = dip_pos / max(pill_sz_dip, float2(1.0, 1.0));
    float aspect = pill_sz_dip.x / max(pill_sz_dip.y, 1.0);
    float2 cloud_p = float2(uv_n.x * aspect * 1.45, uv_n.y * 1.65);

    // 太陽／天光方向（右上方）
    float2 sun_dir = normalize(float2(0.78, -0.62));
    float cov_far = overcast ? 0.30 : 0.40;
    float cov_near = overcast ? 0.35 : 0.46;

    // 雙層視差體積雲
    float c_far = sample_volumetric_cloud(cloud_p * 0.85 + float2(3.1, 1.4), t, overcast ? 0.045 : 0.060, cov_far);
    float c_near = sample_volumetric_cloud(cloud_p * 1.35 + float2(11.7, 5.2), t, overcast ? 0.075 : 0.105, cov_near);

    // 方向導數估算雲朵受光亮緣（亮面朝右上方、雲底略帶立體暗影）
    float c_near_sun = sample_volumetric_cloud(
        cloud_p * 1.35 + float2(11.7, 5.2) + sun_dir * 0.11,
        t,
        overcast ? 0.075 : 0.105,
        cov_near
    );
    float lit_edge = saturate((c_near - c_near_sun) * 2.4 + 0.35);

    // 上半部雲體最清晰、下半部柔和淡出，確保下方預報資訊清澈易讀
    float sky_mask = smoothstep(1.08, 0.12, uv_n.y) * intensity * edge_fade;
    float cloud_total = saturate(c_far * 0.58 + c_near * 0.72) * sky_mask;

    float3 col_rgb = base_col.rgb;

    if (!overcast) {
        // 多雲：雲朵受光白亮面 + 雲底微藍灰影 + 雲隙暖金陽光透出（Silver Lining）
        float3 cloud_hi = is_dark > 0.5 ? float3(0.92, 0.96, 1.0) : float3(0.98, 0.99, 1.0);
        float3 cloud_lo = is_dark > 0.5 ? float3(0.36, 0.46, 0.62) : float3(0.58, 0.66, 0.78);
        float3 cloud_col = lerp(cloud_lo, cloud_hi, lit_edge);

        col_rgb = lerp_premul_tint(col_rgb, cloud_col, cloud_total * (is_dark > 0.5 ? 0.24 : 0.20), out_a);

        // 雲隙暖金陽光穿透
        float2 sun_uv = float2(0.84, 0.16);
        float d_sun = length((uv_n - sun_uv) * float2(aspect, 1.0));
        float gap = saturate(1.0 - c_near * 0.85);
        float silver_lining = exp(-d_sun * 1.75) * (gap * 0.55 + lit_edge * c_near * 0.65) * sky_mask;
        col_rgb = add_premul_screen(
            col_rgb,
            float3(1.0, 0.87, 0.58) * (silver_lining * (is_dark > 0.5 ? 0.34 : 0.26)),
            out_a
        );
    } else {
        // 陰天：厚重層積鉛灰藍雲層 + 低飽和微弱銀灰天光縫隙
        float3 ov_hi = is_dark > 0.5 ? float3(0.56, 0.64, 0.74) : float3(0.70, 0.76, 0.84);
        float3 ov_lo = is_dark > 0.5 ? float3(0.18, 0.23, 0.31) : float3(0.42, 0.48, 0.58);
        float3 cloud_col = lerp(ov_lo, ov_hi, lit_edge * 0.75);

        col_rgb = lerp_premul_tint(col_rgb, cloud_col, cloud_total * (is_dark > 0.5 ? 0.28 : 0.22), out_a);

        // 微弱銀灰高空天光透縫
        float seam = smoothstep(0.55, 0.92, lit_edge) * c_near * sky_mask;
        col_rgb = add_premul_screen(
            col_rgb,
            float3(0.76, 0.82, 0.90) * (seam * (is_dark > 0.5 ? 0.14 : 0.10)),
            out_a
        );
    }

    return float4(col_rgb, out_a);
}

// ============================================================================
// 模式 4：霧 / 霾 — 雙層域名扭曲濃霧波帶 ＋ 四周玻璃冷凝柔焦微霧
// ============================================================================

float4 eval_fog(
    float4 base_col,
    float2 base_uv,
    float2 dip_pos,
    float2 pill_sz_dip,
    float d_pill_dip,
    float dpi_scale,
    float intensity,
    float edge_fade,
    float is_dark,
    float t
) {
    float out_a = base_col.a;
    float2 uv_n = dip_pos / max(pill_sz_dip, float2(1.0, 1.0));
    float aspect = pill_sz_dip.x / max(pill_sz_dip.y, 1.0);
    float dist_in = max(-d_pill_dip, 0.0);

    // 1. 四周與底部玻璃冷凝微霧柔焦（5-tap 輕量十字柔焦，中心文字區 100% 銳利）
    float edge_mist = smoothstep(26.0, 0.0, dist_in) * 0.78 + smoothstep(0.52, 1.0, uv_n.y) * 0.35;
    float blur_mask = saturate(edge_mist) * intensity * edge_fade;

    float3 col_rgb = base_col.rgb;
    if (blur_mask > 0.02) {
        float2 step_uv = float2(1.65 * dpi_scale, 1.65 * dpi_scale) * copy_rect.zw;
        float2 uv_min = float2(0.5, 0.5) * copy_rect.zw;
        float2 uv_max = (copy_bounds.xy - float2(0.5, 0.5)) * copy_rect.zw;

        float4 s1 = src_tex.SampleLevel(src_samp, clamp(base_uv + float2(step_uv.x, 0.0), uv_min, uv_max), 0.0);
        float4 s2 = src_tex.SampleLevel(src_samp, clamp(base_uv - float2(step_uv.x, 0.0), uv_min, uv_max), 0.0);
        float4 s3 = src_tex.SampleLevel(src_samp, clamp(base_uv + float2(0.0, step_uv.y), uv_min, uv_max), 0.0);
        float4 s4 = src_tex.SampleLevel(src_samp, clamp(base_uv - float2(0.0, step_uv.y), uv_min, uv_max), 0.0);
        float3 blurred = (base_col.rgb * 2.0 + s1.rgb + s2.rgb + s3.rgb + s4.rgb) / 6.0;
        float valid = smoothstep(0.25, 0.75, min(min(s1.a, s2.a), min(s3.a, s4.a)));
        col_rgb = lerp(col_rgb, blurred, blur_mask * 0.52 * valid);
    }

    // 2. 雙層域名扭曲（Domain Warping）絲綢濃霧波帶
    float2 fp = float2(uv_n.x * aspect * 1.15, uv_n.y * 1.9);
    float2 w1 = float2(
        fbm3(fp + float2(-t * 0.065, 1.2)),
        fbm3(fp + float2(t * 0.042, 5.8))
    );
    float fog_a = fbm3(fp * 1.1 + w1 * 0.85 + float2(-t * 0.085, 0.0));
    float fog_b = fbm3(fp * 1.7 - w1 * 0.55 + float2(t * 0.055, 3.7));
    float fog_density = smoothstep(0.26, 0.82, fog_a * 0.62 + fog_b * 0.38);

    // 霧氣在四周與中下半部更飽滿，卡片中央留出柔和閱讀窗
    float center_clear = 1.0 - 0.42 * exp(-length((uv_n - float2(0.45, 0.45)) * float2(1.4, 1.9)));
    float mist_amt = fog_density * center_clear * (is_dark > 0.5 ? 0.30 : 0.25) * intensity * edge_fade;

    float3 fog_tint = is_dark > 0.5 ? float3(0.74, 0.80, 0.88) : float3(0.90, 0.93, 0.97);
    col_rgb = lerp_premul_tint(col_rgb, fog_tint, mist_amt, out_a);
    col_rgb = add_premul_screen(col_rgb, fog_tint * (blur_mask * (is_dark > 0.5 ? 0.11 : 0.09)), out_a);

    return float4(col_rgb, out_a);
}

// ============================================================================
// Pixel Shader 主入口：依 weather_mode 單一路徑分派
// ============================================================================

float4 ps_weather(float4 pos : SV_Position) : SV_Target {
    float2 local_copy_px = pos.xy - copy_rect.xy;
    float2 base_uv = local_copy_px * copy_rect.zw;
    float4 base_col = src_tex.SampleLevel(src_samp, base_uv, 0.0);

    float intensity = saturate(anim_params.y);
    if (intensity <= 0.001 || base_col.a <= 0.001) {
        return base_col;
    }

    float2 pill_center = pill_rect.xy + pill_rect.zw * 0.5;
    float2 pill_half = pill_rect.zw * 0.5;
    float d_pill = sd_rrect(pos.xy - pill_center, pill_half, copy_bounds.z);
    if (d_pill > 0.5) {
        return base_col;
    }

    float dpi_scale = max(copy_bounds.w, 0.5);
    float edge_fade = saturate(-d_pill / (3.2 * dpi_scale));
    if (edge_fade <= 0.001) {
        return base_col;
    }

    float2 dip_pos = (pos.xy - pill_rect.xy) / dpi_scale;
    float2 pill_sz_dip = pill_rect.zw / dpi_scale;
    float d_pill_dip = d_pill / dpi_scale;
    float t = anim_params.x;
    float is_dark = anim_params.z;
    int mode = (int)(anim_params.w + 0.5);

    [branch]
    if (mode == 5 || mode == 6) {
        return eval_rain_or_storm(
            base_col,
            base_uv,
            dip_pos,
            pill_sz_dip,
            d_pill_dip,
            dpi_scale,
            intensity,
            edge_fade,
            is_dark,
            t,
            mode == 6 ? 1.0 : 0.0
        );
    } else if (mode == 7) {
        return eval_snow(
            base_col,
            base_uv,
            dip_pos,
            pill_sz_dip,
            d_pill_dip,
            dpi_scale,
            intensity,
            edge_fade,
            is_dark,
            t
        );
    } else if (mode == 0) {
        return eval_clear_day(
            base_col,
            dip_pos,
            pill_sz_dip,
            d_pill_dip,
            intensity,
            edge_fade,
            is_dark,
            t
        );
    } else if (mode == 1) {
        return eval_clear_night(
            base_col,
            dip_pos,
            pill_sz_dip,
            d_pill_dip,
            intensity,
            edge_fade,
            is_dark,
            t
        );
    } else if (mode == 2 || mode == 3) {
        return eval_clouds(
            base_col,
            dip_pos,
            pill_sz_dip,
            intensity,
            edge_fade,
            is_dark,
            t,
            mode == 3
        );
    } else if (mode == 4) {
        return eval_fog(
            base_col,
            base_uv,
            dip_pos,
            pill_sz_dip,
            d_pill_dip,
            dpi_scale,
            intensity,
            edge_fade,
            is_dark,
            t
        );
    }

    return base_col;
}
