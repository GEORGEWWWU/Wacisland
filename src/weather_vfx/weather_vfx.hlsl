// Wacisland Unified HyperOS 3 8-Weather Post-Process Shader (HLSL SM 5.0)
//
// 獨立原始碼外掛模組（src/weather_vfx）：對標 HyperOS 3 實時 3D 氣象引擎，
// 為全部 8 種天氣提供全光學實拍質感與「背景－文字－前景」空間穿透層次：
//   0 = ClearDay     ：通透晴空藍、斜向絲狀高空捲雲、右上高曝純白日盤、彩虹色散大日暈環與對角鏡頭光斑
//   1 = ClearNight   ：深邃午夜星河微光帶、遠星微塵、右上冷月銀輝與淡銀藍 22° 月暈環
//   2 = PartlyCloudy ：晴空藍 3D 立體積雲海（方向光照＋次表面銀邊散射）與動態丁達爾雲隙光束
//   3 = Cloudy       ：低飽和青灰藍 3D 厚重翻湧層積陰雲（立體雲底明暗結構）與微弱銀灰天光裂縫
//   4 = Fog          ：四周毛玻璃景深柔焦、雙層域名扭曲絲綢濃霧波帶與失焦懸浮氣溶膠微粒
//   5 = Rain         ：深藍灰陰雨立體厚雲 ＋ 嚴格單調下滑蛇行水滴、漸消水痕、微珠與即時光學折射色散
//   6 = Storm        ：暗青紫立體雷暴積雨雲 ＋ 閃電同相位雲層內部次表面爆閃照亮 ＋ 暴雨強化水珠折射
//   7 = Snow         ：清冽冬空淡雲 ＋ 四周冰晶窗霜法線微折射、閃耀冰晶與雙景深鏡頭失焦大雪花 Bokeh
//
// 嚴格設計準則：
// - 全程遵守 DirectComposition Premultiplied Alpha（所有疊加色均受 out_a 約束，絕無邊緣溢色）。
// - 採 [branch] 依常數 weather_mode 分派，GPU 波前 100% 一致僅執行當前單一天氣分支。
// - 透過 calc_bg_protect 保護前景高對比文字銳度：底色與立體雲霧鋪陳於文字背後，光學散射自然透射於前景。

cbuffer WeatherVfxParams : register(b0) {
    float4 viewport;      // (canvas_w_px, canvas_h_px, 1/canvas_w_px, 1/canvas_h_px)
    float4 pill_rect;     // (pill_x_px, pill_y_px, pill_w_px, pill_h_px)
    float4 copy_rect;     // (copy_x_px, copy_y_px, 1/copy_tex_w, 1/copy_tex_h)
    float4 copy_bounds;   // (copy_valid_w_px, copy_valid_h_px, corner_r_px, dpi_scale)
    float4 anim_params;   // (time_sec, intensity, is_dark, weather_mode 0..7)
    float4 extra_params;  // (moon_phase 0..1, reserved, reserved, reserved)
};

Texture2D<float4> src_tex : register(t0);
SamplerState src_samp : register(s0);

float4 vs_weather(uint vi : SV_VertexID) : SV_Position {
    float2 uv = float2((vi << 1) & 2, vi & 2);
    return float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
}

// ============================================================================
// 共用數學、雜訊、體積雲與文字空間保護工具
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
    float p1 = exp(-pow((ph - 0.12) / 0.016, 2.0));
    float p2 = exp(-pow((ph - 0.165) / 0.024, 2.0)) * 0.62;
    float cyc = floor(t / period);
    float amp = 0.68 + 0.32 * hash12(float2(cyc, 19.3));
    return saturate((p1 + p2) * amp);
}

// 與 d2d.rs 同步的閃電劈落點歸一化 X 座標（0.56..0.88）
float storm_bolt_x_norm(float t) {
    float cyc = floor(t / 5.4);
    float h = hash12(float2(cyc, 7.1));
    return 0.58 + h * 0.28;
}

// HyperOS 3 空間穿透文字保護遮罩：背景暗區（深色模式）或亮底（淺色模式）回傳 ~1，文字高對比筆畫回傳 ~0
float calc_bg_protect(float3 base_pm, float out_a, float is_dark) {
    float3 unpm = base_pm / max(out_a, 1e-4);
    float lum = dot(unpm, float3(0.299, 0.587, 0.114));
    return is_dark > 0.5
        ? smoothstep(0.66, 0.28, lum)
        : smoothstep(0.20, 0.56, lum);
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

// 共用 3D 立體體積雲採樣器（多雲、陰天、雨雲、雷暴雲、冬雲共用）
float sample_volumetric_cloud(float2 p, float t, float speed, float coverage) {
    float2 drift = float2(-t * speed, sin(t * 0.07) * 0.06);
    float w1 = fbm3(p * 0.62 + drift * 0.50);
    float w2 = fbm3(p * 1.15 - drift * 0.35 + float2(5.2, 8.7));
    float density = fbm4(p + drift + float2(w1 * 0.68, (w2 - 0.5) * 0.42));
    return smoothstep(coverage, coverage + 0.44, density);
}

// ============================================================================
// 模式 5 & 6：雨天 / 雷雨 — 立體陰雨雷暴雲 ＋ 玻璃單調下滑蛇行水滴與光學折射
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
    float2 td = d_dip;
    td.x *= (1.0 + saturate(-td.y / (r_main * 2.2)) * 0.48);
    td.y *= 0.80;
    float dist_main = length(td) / r_main;
    float main_drop = smoothstep(1.0, 0.12, dist_main);
    main_drop = pow(main_drop, 0.72);

    // 2. 漸消長水痕拖尾（僅位於主滴上方）
    float trail_len = cell_size.y * (0.48 + 0.18 * rnd.y);
    float ty = -d_dip.y;
    float trail_mask = 0.0;
    if (ty > 0.0 && ty < trail_len) {
        float u = ty / trail_len;
        float w_trail = r_main * (0.42 * (1.0 - u * 0.82));
        float dx_norm = abs(d_dip.x) / max(w_trail, 0.35);
        float ribbon = smoothstep(1.0, 0.0, dx_norm) * pow(1.0 - u, 1.55) * 0.46;

        // 拖尾殘留微珠
        float sub_y = frac(ty / (7.5 * drop_scale) + rnd.x * 5.0) - 0.5;
        float sub_d = length(float2(d_dip.x, sub_y * 7.5 * drop_scale)) / (r_main * 0.28);
        float sub_bead = smoothstep(1.0, 0.15, sub_d) * pow(1.0 - u, 0.9) * 0.55;

        trail_mask = max(ribbon, sub_bead);
    }

    return max(main_drop, trail_mask);
}

float static_bead_layer(float2 dip_pos, float t, float cell_sz, float density_cut, float seed) {
    float2 id = floor(dip_pos / cell_sz);
    float2 gv = frac(dip_pos / cell_sz) - 0.5;
    float2 rnd = hash22(id + float2(seed * 19.3, seed * 31.7));
    if (rnd.x < density_cut) {
        return 0.0;
    }
    float2 offset = (rnd - 0.5) * 0.52;
    float2 d = (gv - offset) * cell_sz;
    float pulse = 0.86 + 0.14 * sin(t * (0.55 + rnd.y * 0.7) + rnd.x * 18.0);
    float r = (1.15 + 1.35 * rnd.y) * pulse;
    d.y *= 0.88;
    float dist = length(d) / r;
    return smoothstep(1.0, 0.12, dist) * 0.62;
}

float top_rim_beads(float2 dip_pos, float2 pill_sz_dip, float t) {
    if (dip_pos.y > 16.0 || dip_pos.x < 16.0 || dip_pos.x > pill_sz_dip.x - 16.0) {
        return 0.0;
    }
    float slot_w = 18.0;
    float sid = floor(dip_pos.x / slot_w);
    float r1 = hash12(float2(sid, 41.3));
    float r2 = hash12(float2(sid, 97.1));
    if (r1 < 0.35) {
        return 0.0;
    }
    float bx = (sid + 0.25 + 0.5 * r2) * slot_w;
    float sag = 0.5 + 0.5 * sin(t * (0.7 + r1 * 0.8) + sid * 2.1);
    float by = 2.6 + r2 * 2.2 + sag * 2.4;
    float r = 1.8 + r1 * 1.45;
    float2 d = dip_pos - float2(bx, by);
    d.y *= 0.78;
    return smoothstep(1.0, 0.12, length(d) / r) * 0.88;
}

float sample_rain_height(float2 dip_pos, float2 pill_sz_dip, float t, float storm_boost) {
    float cut_a = storm_boost > 0.5 ? 0.32 : 0.42;
    float cut_b = storm_boost > 0.5 ? 0.36 : 0.48;
    float spd = storm_boost > 0.5 ? 1.28 : 1.0;

    float h_a = sliding_drop_layer(dip_pos, t, float2(34.0, 118.0), 0.30 * spd, 1.00, cut_a, 1.0);
    float h_b = sliding_drop_layer(
        dip_pos + float2(17.0, 52.0),
        t,
        float2(26.0, 92.0),
        0.22 * spd,
        0.74,
        cut_b,
        5.0
    );
    float h_s1 = static_bead_layer(dip_pos, t, 22.0, storm_boost > 0.5 ? 0.46 : 0.54, 11.0);
    float h_s2 = static_bead_layer(dip_pos + float2(9.5, 11.0), t, 14.0, 0.68, 23.0);
    float h_top = top_rim_beads(dip_pos, pill_sz_dip, t);

    return max(max(h_a, h_b * 0.86), max(max(h_s1, h_s2 * 0.72), h_top));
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
    float2 uv_n = dip_pos / max(pill_sz_dip, float2(1.0, 1.0));
    float aspect = pill_sz_dip.x / max(pill_sz_dip.y, 1.0);
    float bg_protect = calc_bg_protect(base_col.rgb, out_a, is_dark);
    float flash = storm_boost > 0.5 ? storm_flash_pulse(t) : 0.0;

    float3 col_rgb = base_col.rgb;

    // 1. HyperOS 3 陰雨／雷暴立體積雨雲底層（鋪陳於文字背後，隨閃電由內而外點亮）
    float2 cp = float2(uv_n.x * aspect * 1.35, uv_n.y * 1.55);
    float spd_c = storm_boost > 0.5 ? 0.095 : 0.062;
    float c_base = sample_volumetric_cloud(cp + float2(2.7, 1.1), t, spd_c, 0.28);
    float c_up = sample_volumetric_cloud(cp + float2(2.7, 1.1) + float2(0.06, -0.10), t, spd_c, 0.28);
    float c_relief = saturate((c_base - c_up) * 2.1 + 0.42);
    float cloud_mask = smoothstep(0.92, 0.04, uv_n.y) * c_base * bg_protect * intensity * edge_fade;

    float3 rcloud_lo = storm_boost > 0.5
        ? (is_dark > 0.5 ? float3(0.08, 0.11, 0.19) : float3(0.22, 0.27, 0.38))
        : (is_dark > 0.5 ? float3(0.11, 0.17, 0.26) : float3(0.28, 0.37, 0.48));
    float3 rcloud_hi = storm_boost > 0.5
        ? (is_dark > 0.5 ? float3(0.26, 0.31, 0.46) : float3(0.44, 0.49, 0.62))
        : (is_dark > 0.5 ? float3(0.32, 0.42, 0.56) : float3(0.52, 0.62, 0.74));
    float3 rcloud_col = lerp(rcloud_lo, rcloud_hi, c_relief);
    col_rgb = lerp_premul_tint(col_rgb, rcloud_col, cloud_mask * (storm_boost > 0.5 ? 0.34 : 0.24), out_a);

    // 2. 雷雨爆閃：精準從劈落點由內而外照亮立體雷暴雲層次表面（Sheet Lightning）與玻璃邊緣
    if (flash > 0.01) {
        float2 bolt_uv = float2(storm_bolt_x_norm(t), 0.16);
        float d_bolt = length((uv_n - bolt_uv) * float2(aspect, 1.15));
        float cloud_sss = exp(-d_bolt * 1.45) * (0.38 + 0.85 * c_base * (0.45 + 0.55 * c_relief));
        float sky_rad = exp(-d_bolt * 2.4);
        float rim_flash = exp(-max(-d_pill_dip, 0.0) * 0.20);
        float flash_glow = flash * (cloud_sss * 0.44 + sky_rad * 0.24 + rim_flash * 0.16) * intensity * edge_fade;
        float3 bolt_tint = is_dark > 0.5 ? float3(0.76, 0.87, 1.0) : float3(0.88, 0.94, 1.0);
        col_rgb = add_premul_screen(col_rgb, bolt_tint * flash_glow, out_a);
    }

    // 3. 玻璃水珠高度場與即時光學折射（100% 保留單調停頓-加速蛇行水滴手感）
    float h_c = sample_rain_height(dip_pos, pill_sz_dip, t, storm_boost);
    if (h_c <= 0.004) {
        // 卡片最頂緣極細微的濕潤玻璃反光水膜
        float wet_rim = exp(-max(-d_pill_dip, 0.0) * 0.55) * smoothstep(0.30, 0.0, uv_n.y) * 0.09 * intensity * edge_fade;
        col_rgb = add_premul_screen(col_rgb, float3(0.78, 0.90, 1.0) * wet_rim, out_a);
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

    float flash_spec = flash * (spec_sharp * 0.85 + spec_soft * 0.95);
    float light_boost = (is_dark > 0.5 ? 0.56 : 0.46) * (spec_sharp + spec_soft) + caustic * 0.36;
    float3 highlight = (float3(0.95, 0.98, 1.0) * light_boost + float3(0.84, 0.93, 1.0) * flash_spec) * mask * out_a;
    col_rgb = clamp(col_rgb + highlight, 0.0, out_a);

    return float4(col_rgb, out_a);
}

// ============================================================================
// 模式 7：下雪 — HyperOS 3 冬日淡雲 ＋ 細緻窗霜折射 ＋ 雙景深鏡頭失焦大雪花 Bokeh
// ============================================================================

float sample_frost_crystal(float2 dip_pos, float t) {
    float2 p1 = dip_pos * 0.145;
    float2 warp = float2(
        fbm3(p1 + float2(2.3, 7.1)),
        fbm3(p1 + float2(11.7, 4.9))
    );
    float n_macro = fbm3(p1 * 1.55 + warp * 1.75);
    float n_micro = value_noise(dip_pos * 0.62 + warp * 2.5 + float2(0.0, t * 0.03));
    float ridge = 1.0 - abs(n_macro * 2.0 - 1.0);
    ridge = pow(saturate(ridge), 1.9);
    return saturate(ridge * 0.74 + n_micro * 0.34);
}

float eval_bokeh_snow_layer(
    float2 dip_pos,
    float t,
    float2 cell,
    float fall_speed,
    float wind_drift,
    float r_min,
    float r_span,
    float density_cut,
    float seed
) {
    float sway = sin(t * 0.46 + dip_pos.y * 0.016 + seed) * 12.0;
    float2 shifted = dip_pos - float2(sway - t * wind_drift, t * fall_speed);
    float2 id = floor(shifted / cell);
    float2 gv = frac(shifted / cell) - 0.5;
    float2 rnd = hash22(id + float2(seed * 17.3, seed * 41.9));
    if (rnd.x < density_cut) {
        return 0.0;
    }
    float2 offset = (rnd - 0.5) * 0.50;
    float2 d = (gv - offset) * cell;
    float r = r_min + rnd.y * r_span;
    float dist = length(d) / r;
    // 真實鏡頭失焦柔和光圈（無生硬邊框）
    float disc = smoothstep(1.0, 0.18, dist);
    float soft_core = exp(-dist * dist * 2.6);
    float shimmer = 0.68 + 0.32 * sin(t * (1.2 + rnd.y) + rnd.x * 14.0);
    return (disc * 0.46 + soft_core * 0.42) * shimmer;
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
    float2 uv_n = dip_pos / max(pill_sz_dip, float2(1.0, 1.0));
    float aspect = pill_sz_dip.x / max(pill_sz_dip.y, 1.0);
    float bg_protect = calc_bg_protect(base_col.rgb, out_a, is_dark);

    float3 col_rgb = base_col.rgb;

    // 1. 清冽冬日高空淡雲與冷藍銀空氣感（鋪陳於文字背後）
    float2 wcp = float2(uv_n.x * aspect * 1.15, uv_n.y * 1.55);
    float winter_cloud = sample_volumetric_cloud(wcp + float2(4.2, 0.8), t, 0.036, 0.34);
    float upper_winter = smoothstep(1.05, 0.08, uv_n.y) * bg_protect * intensity * edge_fade;
    float3 winter_sky = is_dark > 0.5 ? float3(0.36, 0.54, 0.74) : float3(0.68, 0.82, 0.96);
    col_rgb = lerp_premul_tint(col_rgb, winter_sky, (0.12 + winter_cloud * 0.16) * upper_winter, out_a);

    // 2. 卡片四周細緻冰晶窗霜（Window Frost）法線微折射 ＋ 冰花閃耀
    float corner_bias = saturate(length((uv_n - 0.5) * float2(1.45, 1.65)) - 0.46) * 16.0;
    float frost_depth = 13.0 + corner_bias;
    float edge_band = smoothstep(frost_depth, 0.0, dist_in);

    if (edge_band > 0.005) {
        float c_val = sample_frost_crystal(dip_pos, t);
        float frost_mask = smoothstep(0.28, 0.82, edge_band + (c_val - 0.48) * 0.62) * edge_band;
        frost_mask *= intensity * edge_fade;

        if (frost_mask > 0.004) {
            float eps = 0.65;
            float cr = sample_frost_crystal(dip_pos + float2(eps, 0.0), t);
            float cd = sample_frost_crystal(dip_pos + float2(0.0, eps), t);
            float2 grad = float2(cr - c_val, cd - c_val) / eps;

            float2 off_px = grad * (5.0 * dpi_scale * frost_mask);
            float2 uv_min = float2(0.5, 0.5) * copy_rect.zw;
            float2 uv_max = (copy_bounds.xy - float2(0.5, 0.5)) * copy_rect.zw;
            float2 uv_s = clamp(base_uv + off_px * copy_rect.zw, uv_min, uv_max);
            float4 refr = src_tex.SampleLevel(src_samp, uv_s, 0.0);
            float valid = smoothstep(0.15, 0.65, min(refr.a, out_a));
            col_rgb = lerp(col_rgb, refr.rgb, frost_mask * 0.70 * valid);

            float3 frost_tint = is_dark > 0.5 ? float3(0.80, 0.92, 1.0) : float3(0.90, 0.96, 1.0);
            col_rgb = lerp_premul_tint(col_rgb, frost_tint, frost_mask * (is_dark > 0.5 ? 0.28 : 0.22), out_a);

            float2 sp_id = floor(dip_pos * 0.45);
            float sp_r = hash12(sp_id + float2(5.1, 19.7));
            float sparkle = step(0.86, sp_r) * pow(0.5 + 0.5 * sin(t * 2.4 + sp_r * 40.0), 6.0);
            float crystal_spec = (pow(saturate(c_val), 3.0) * 0.22 + sparkle * 0.50) * frost_mask;
            col_rgb = add_premul_screen(col_rgb, float3(0.92, 0.98, 1.0) * crystal_spec, out_a);
        }
    }

    // 3. 雙景深 HyperOS 3 鏡頭失焦雪花（中近景柔白雪片 ＋ 貼近鏡頭大號虛化散景）
    float bokeh_mid = eval_bokeh_snow_layer(dip_pos, t, float2(58.0, 52.0), 20.0, 7.5, 2.2, 2.1, 0.52, 2.0);
    float bokeh_near = eval_bokeh_snow_layer(dip_pos, t, float2(104.0, 88.0), 30.0, 12.0, 5.2, 4.6, 0.62, 9.0);
    float bokeh = (bokeh_mid * 0.62 + bokeh_near * 0.85) * intensity * edge_fade;
    if (bokeh > 0.003) {
        float3 b_tint = is_dark > 0.5 ? float3(0.90, 0.96, 1.0) : float3(0.97, 0.99, 1.0);
        float b_str = is_dark > 0.5 ? 0.24 : 0.18;
        col_rgb = add_premul_screen(col_rgb, b_tint * (bokeh * b_str), out_a);
    }

    // 頂緣柔和冷銀冰光邊
    float top_frost = exp(-max(dip_pos.y, 0.0) * 0.30) * smoothstep(18.0, 52.0, dip_pos.x)
        * smoothstep(18.0, 52.0, pill_sz_dip.x - dip_pos.x);
    col_rgb = add_premul_screen(
        col_rgb,
        float3(0.86, 0.95, 1.0) * (top_frost * (is_dark > 0.5 ? 0.14 : 0.10) * intensity * edge_fade),
        out_a
    );

    return float4(col_rgb, out_a);
}

// ============================================================================
// 模式 0：晴天（日間）— HyperOS 3 晴空藍絲狀捲雲 ＋ 白熾太陽 ＋ 彩虹大日暈環 ＋ 對角光斑
// ============================================================================

// 攝影級連續物理太陽點擴散函式（Solar PSF）：
// 過曝柔焦日核 ＋ 洛倫茲連續內日冕 ＋ 廣域米氏大氣前向散射 ＋ 僅位於核心之外的微柔衍射星芒
// 全程光滑連續衰減＋軟肩壓縮，絕無硬邊同心圓或圓心切線。
float3 eval_optical_sun(
    float2 delta,
    float dist,
    float angle,
    float t,
    float cloud_trans,
    float warm_shift
) {
    float pulse = 0.96 + 0.04 * sin(t * 0.92);
    float2 dir = delta / max(dist, 1e-4);
    float2 to_subject = normalize(float2(-0.78, 0.62));
    float forward_bias = 0.38 + 0.62 * smoothstep(-0.35, 0.72, dot(dir, to_subject));

    // 1. 過曝柔焦太陽本體（高斯內核＋大氣羽化光球，中心自然亮白絕不發灰）
    float photosphere = smoothstep(0.082, 0.016, dist) * 0.62;
    float hot_core = exp(-pow(dist / 0.068, 2.0)) * 1.25;
    float core = (photosphere + hot_core) * cloud_trans;

    // 2. 洛倫茲連續內日冕（Lorentzian Halation：物理長尾漸層，徹底消除洋蔥圈階層）
    float corona_in = 1.0 / (1.0 + pow(dist / 0.108, 2.35));
    float corona_mid = 1.0 / (1.0 + pow(dist / 0.245, 2.10));
    float corona = (corona_in * 0.56 + corona_mid * 0.28) * (0.40 + 0.60 * cloud_trans) * pulse;

    // 3. 廣域米氏前向散射（Mie Atmospheric Wash）
    float mie = (exp(-dist * 1.95) * 0.38 + exp(-dist * 0.85) * 0.18) * (0.50 + 0.50 * cloud_trans);

    // 4. 外緣攝影衍射柔芒（核心內部平滑歸零，不旋轉、僅隨大氣微幅呼吸）
    float ray_inner_mask = smoothstep(0.060, 0.22, dist);
    float spoke6 = pow(abs(cos((angle - 0.30) * 3.0)), 10.0);
    float spoke12 = pow(abs(cos((angle + 0.18) * 6.0)), 16.0);
    float breath = 0.88 + 0.12 * sin(t * 0.72 + angle * 2.0);
    float starburst = (spoke6 * 0.65 + spoke12 * 0.35)
        * ray_inner_mask * exp(-dist * 2.20) * forward_bias * breath * cloud_trans * 0.36;

    // 5. 真實光譜色溫過渡：純白過曝核 → 溫潤暖白日冕 → 清透天光散射
    float3 col_core = float3(1.00, 0.996, 0.985);
    float3 col_corona = lerp(float3(1.00, 0.965, 0.885), float3(1.00, 0.935, 0.810), warm_shift);
    float3 col_mie = lerp(float3(0.84, 0.92, 1.00), float3(0.95, 0.92, 0.87), warm_shift * 0.50);

    float3 raw = col_core * core + col_corona * (corona + starburst) + col_mie * mie;
    // Filmic 軟肩動態壓縮：避免高曝中心遭 clamp 硬截斷產生死白平頂邊緣
    return raw / (1.0 + raw * 0.34);
}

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
    float bg_protect = calc_bg_protect(base_col.rgb, out_a, is_dark);

    float3 col_rgb = base_col.rgb;

    // 太陽位於右上偏高天際（避開最右角齒輪與右側數據文字，光芒由高空斜灑而下）
    float2 sun_uv = float2(0.76, 0.09);
    float2 delta = (uv_n - sun_uv) * float2(aspect, 1.0);
    float dist = length(delta);
    float angle = atan2(delta.y, delta.x);
    float2 dir_from_sun = delta / max(dist, 1e-4);

    // 1. 晴空藍大氣底蘊 ＋ 雙層微斜向拉絲高空捲雲（Cirrus Wisps）
    float2 cirrus_p = float2(
        uv_n.x * aspect * 0.974 - uv_n.y * 0.225,
        uv_n.x * aspect * 0.225 + uv_n.y * 0.974
    );
    float warp = fbm3(cirrus_p * float2(0.95, 2.35) + float2(-t * 0.018, 0.0));
    float c1 = fbm3(cirrus_p * float2(1.08, 5.20) + float2(-t * 0.024, warp * 0.72));
    float c2 = fbm3(cirrus_p * float2(0.60, 2.95) + float2(-t * 0.038 + 4.7, warp * 0.45 + 1.9));
    float cirrus_raw = smoothstep(0.40, 0.78, c1 * 0.56 + c2 * 0.44);
    float sky_vert = smoothstep(1.08, 0.10, uv_n.y);
    float cirrus = cirrus_raw * (0.28 + 0.72 * sky_vert);

    float3 sky_tint = lerp(float3(0.22, 0.50, 0.92), float3(0.46, 0.72, 0.99), uv_n.y);
    float sky_mix = (is_dark > 0.5 ? 0.19 : 0.13) * bg_protect * intensity * edge_fade;
    col_rgb = lerp_premul_tint(col_rgb, sky_tint, sky_mix, out_a);

    float sun_lit_cloud = exp(-dist * 1.40);
    float3 cirrus_col = lerp(float3(0.78, 0.89, 1.0), float3(1.00, 0.99, 0.97), 0.38 + 0.62 * sun_lit_cloud);
    float cirrus_amt = cirrus * (is_dark > 0.5 ? 0.26 : 0.20) * bg_protect * intensity * edge_fade;
    col_rgb = add_premul_screen(col_rgb, cirrus_col * cirrus_amt, out_a);

    // 2. 攝影級物理太陽核心、洛倫茲日冕與外緣柔芒（100% 連續漸層，零硬邊）
    float3 solar_light = eval_optical_sun(delta, dist, angle, t, 1.0, 0.15);

    // 3. 標誌性大彩虹色散日暈環（HyperOS 3 Chromatic 22° Solar Halo）
    float halo_r = clamp(aspect * 0.33, 0.56, 0.80);
    float2 to_subject = normalize(float2(-0.78, 0.62));
    float arc_bias = 0.40 + 0.60 * smoothstep(-0.35, 0.72, dot(dir_from_sun, to_subject));
    float arc_breath = (0.88 + 0.12 * sin(angle * 3.0 - t * 0.22)) * (0.95 + 0.05 * sin(t * 0.80));
    float arc_mod = arc_bias * arc_breath;

    float band_r = exp(-pow((dist - (halo_r - 0.044)) / 0.058, 2.0));
    float band_g = exp(-pow((dist -  halo_r         ) / 0.066, 2.0));
    float band_b = exp(-pow((dist - (halo_r + 0.048)) / 0.070, 2.0));
    float band_v = exp(-pow((dist - (halo_r + 0.088)) / 0.066, 2.0));
    float band_w = exp(-pow((dist - (halo_r - 0.004)) / 0.120, 2.0)) * 0.24;

    float3 rainbow_halo = (
        float3(1.00, 0.58, 0.50) * band_r * 0.56 +
        float3(0.92, 0.99, 0.76) * band_g * 0.44 +
        float3(0.48, 0.78, 1.00) * band_b * 0.58 +
        float3(0.76, 0.56, 1.00) * band_v * 0.44 +
        float3(0.94, 0.97, 1.00) * band_w
    ) * arc_mod;

    // 4. 對角光學鏡頭光斑串（極柔失焦 Bokeh Flares，無硬圈）
    float2 flare_axis = float2(0.42, 0.58) - sun_uv;
    float2 f1_pos = sun_uv + flare_axis * (0.46 + 0.018 * sin(t * 0.42));
    float2 f2_pos = sun_uv + flare_axis * (0.90 + 0.022 * cos(t * 0.34));
    float2 f3_pos = sun_uv + flare_axis * (1.32 + 0.016 * sin(t * 0.50));

    float d_f1 = length((uv_n - f1_pos) * float2(aspect, 1.0));
    float d_f2 = length((uv_n - f2_pos) * float2(aspect, 1.0));
    float d_f3 = length((uv_n - f3_pos) * float2(aspect, 1.0));

    float flare1 = exp(-pow(d_f1 / 0.165, 2.0)) * 0.26;
    float r_f2 = 0.160;
    float flare2_disk = exp(-pow(d_f2 / r_f2, 2.6)) * 0.15;
    float flare2_ring = exp(-pow((d_f2 - r_f2) / 0.026, 2.0)) * 0.08;
    float flare3_disk = exp(-pow(d_f3 / 0.095, 2.4)) * 0.10;
    float flare3_rim  = exp(-pow((d_f3 - 0.092) / 0.024, 2.0)) * 0.06;

    // 5. 頂緣清透日光冰白反光
    float sweep_x = frac(t * 0.11) * 1.6 - 0.3;
    float glint_x = exp(-pow((uv_n.x - sweep_x) * 4.2, 2.0));
    float top_rim = exp(-max(-d_pill_dip, 0.0) * 0.48) * smoothstep(0.40, 0.0, uv_n.y);
    float rim_glint = top_rim * (0.10 + 0.20 * glint_x);

    // 保護高對比前景文字，背景區完整呈現清透陽光
    float text_safe = lerp(0.34, 1.0, bg_protect);
    float strength = (is_dark > 0.5 ? 0.82 : 0.66) * intensity * edge_fade * text_safe;
    float3 add_light = (
        solar_light
        + rainbow_halo * 0.54
        + float3(0.94, 0.98, 1.00) * flare1
        + float3(0.86, 0.94, 1.00) * (flare2_disk + flare2_ring)
        + float3(0.76, 0.90, 1.00) * flare3_disk
        + float3(0.82, 0.72, 1.00) * flare3_rim
    ) * strength
    + float3(0.92, 0.97, 1.00) * (rim_glint * intensity * edge_fade * 0.40);

    // 微弱螢幕空間抖動消除 8-bit 漸層色帶
    float dither = (hash12(dip_pos + frac(t) * 13.7) - 0.5) * (1.2 / 255.0);
    col_rgb = add_premul_screen(col_rgb, max(add_light + dither, 0.0), out_a);
    return float4(col_rgb, out_a);
}

// ============================================================================
// 模式 1：晴朗（夜間）— HyperOS 3 午夜星河微光帶 ＋ 遠星微塵 ＋ 冷月與淡銀藍月暈環
// ============================================================================

float4 eval_clear_night(
    float4 base_col,
    float2 dip_pos,
    float2 pill_sz_dip,
    float d_pill_dip,
    float intensity,
    float edge_fade,
    float is_dark,
    float t,
    float moon_phase
) {
    float out_a = base_col.a;
    float2 uv_n = dip_pos / max(pill_sz_dip, float2(1.0, 1.0));
    float aspect = pill_sz_dip.x / max(pill_sz_dip.y, 1.0);
    float bg_protect = calc_bg_protect(base_col.rgb, out_a, is_dark);

    float3 col_rgb = base_col.rgb;

    // 1. 深邃午夜靛藍夜空底蘊（克制高級感，不發黑也不發亮紫）
    float3 night_sky = lerp(float3(0.06, 0.11, 0.25), float3(0.03, 0.05, 0.12), uv_n.y);
    col_rgb = lerp_premul_tint(col_rgb, night_sky, (is_dark > 0.5 ? 0.22 : 0.14) * bg_protect * intensity * edge_fade, out_a);

    // 2. 斜向橫貫天際的微光銀河星塵帶（Milky Way Band）
    float2 mw_rot = float2(
        uv_n.x * aspect * 0.88 + uv_n.y * 0.47,
        -uv_n.x * aspect * 0.47 + uv_n.y * 0.88
    );
    float band_dist = abs(mw_rot.y - (0.34 - aspect * 0.14));
    float band_env = exp(-pow(band_dist / 0.34, 2.0));
    float dust_cloud = fbm4(mw_rot * float2(1.35, 2.60) + float2(-t * 0.008, 1.7));
    float dark_rift = smoothstep(0.44, 0.68, fbm3(mw_rot * float2(1.9, 4.2) + float2(7.3, 2.1)));
    float milky_way = band_env * smoothstep(0.30, 0.78, dust_cloud) * (1.0 - dark_rift * 0.42);
    float3 mw_col = lerp(float3(0.32, 0.48, 0.88), float3(0.62, 0.68, 0.98), smoothstep(0.35, 0.75, dust_cloud));
    col_rgb = add_premul_screen(
        col_rgb,
        mw_col * (milky_way * (is_dark > 0.5 ? 0.22 : 0.14) * bg_protect * intensity * edge_fade),
        out_a
    );

    // 3. GPU 精細遠景微星塵（營造真實夜空深邃密度，極輕不雜亂）
    float2 star_cell = floor(dip_pos * 0.28);
    float2 star_gv = frac(dip_pos * 0.28) - 0.5;
    float2 sr = hash22(star_cell + float2(13.1, 47.7));
    if (sr.x > 0.86) {
        float2 soff = (sr - 0.5) * 0.55;
        float sd = length(star_gv - soff);
        float tw = 0.35 + 0.65 * (0.5 + 0.5 * sin(t * (1.2 + sr.y * 2.4) + sr.x * 31.0));
        float star_dot = smoothstep(0.24, 0.02, sd) * tw * (0.45 + 0.55 * band_env) * smoothstep(0.95, 0.08, uv_n.y);
        float3 s_col = sr.y > 0.65 ? float3(0.84, 0.92, 1.0) : float3(1.0, 0.96, 0.88);
        col_rgb = add_premul_screen(
            col_rgb,
            s_col * (star_dot * (is_dark > 0.5 ? 0.42 : 0.26) * bg_protect * intensity * edge_fade),
            out_a
        );
    }

    // 4. 右上角真實 3D 球面月相（依今日農曆陰晴圓缺渲染，低亮度冷銀＋清晰月海＋暗面地球照，徹底區隔太陽）
    float2 moon_uv = float2(0.74, 0.21);
    float2 m_delta = (uv_n - moon_uv) * float2(aspect, 1.0);
    float d_moon = length(m_delta);
    float moon_r = 0.086;
    float2 m_local = m_delta / moon_r;
    float r_norm = length(m_local);

    // 真實月相光向：phase=0 新月、0.25 上弦（右亮）、0.5 滿月、0.75 下弦（左亮）
    float phi = moon_phase * 6.2831853;
    float illum = 0.5 - 0.5 * cos(phi);
    float3 sun_dir = normalize(float3(sin(phi), 0.18, -cos(phi)));

    float disk_aa = smoothstep(1.035, 0.935, r_norm);
    float text_safe = lerp(0.32, 1.0, bg_protect);

    float3 moon_body = float3(0.0, 0.0, 0.0);
    if (disk_aa > 0.001) {
        float nz = sqrt(max(1.0 - dot(m_local, m_local), 0.0));
        float3 n_sph = float3(m_local.x, -m_local.y, nz);
        float ndotl = dot(n_sph, sun_dir);

        // 柔和明暗交界線（Terminator）與粗糙球面邊緣壓暗（Limb Darkening）
        float lit_mask = smoothstep(-0.08, 0.20, ndotl);
        float diffuse = (0.72 + 0.28 * saturate(ndotl)) * pow(max(nz, 0.001), 0.26);

        // 雙尺度月海暗斑與微細環形山質地（使滿月與凸月亦保有鮮明月球紋理）
        float maria_low = fbm3(n_sph.xy * 2.8 + float2(1.4, -0.7));
        float crater_hi = fbm3(n_sph.xy * 7.6 + float2(5.2, 3.1));
        float maria_tone = saturate(smoothstep(0.28, 0.72, maria_low) * 0.80 + crater_hi * 0.20);
        float3 lit_albedo = lerp(float3(0.50, 0.58, 0.74), float3(0.84, 0.90, 0.98), maria_tone);

        // 實體暗面輕度遮蔽背後星塵與銀河，保留微弱冷靛地球照（Earthshine）與纖細暗輪廓
        float dark_occlude = disk_aa * (1.0 - lit_mask * 0.92) * bg_protect * intensity * edge_fade;
        col_rgb = lerp_premul_tint(col_rgb, float3(0.04, 0.06, 0.13), dark_occlude * 0.68, out_a);

        // 農曆初一極新月保底極細微光輪廓，避免完全隱身
        float new_moon_rim = pow(1.0 - nz, 2.2) * smoothstep(-0.22, 0.30, n_sph.x * 0.7 + n_sph.y * 0.7) * (1.0 - smoothstep(0.02, 0.12, illum));
        float3 earthshine = float3(0.18, 0.26, 0.42) * (0.14 + 0.12 * maria_tone) * (0.45 + 0.55 * (1.0 - nz)) * (1.0 - lit_mask * 0.85);
        float3 lit_surface = lit_albedo * (lit_mask * diffuse * 0.54);
        moon_body = (lit_surface + earthshine + float3(0.58, 0.70, 0.90) * (new_moon_rim * 0.28)) * disk_aa;
    }

    // 克制低亮度貼身冷藍銀微暈（隨月相盈虧縮放，絕不過曝像太陽）
    float pulse = 0.96 + 0.04 * sin(t * 0.7);
    float halo_scale = 0.26 + 0.74 * illum;
    float d_edge = max(d_moon - moon_r * 0.78, 0.0);
    float moon_glow = exp(-d_edge * 7.2) * 0.17 * halo_scale * pulse;
    float moon_mist = exp(-d_moon * 2.5) * 0.055 * halo_scale;

    // 淡銀藍 22° 月暈環：輕薄詩意，主要於弦月至滿月浮現
    float lunar_r = clamp(aspect * 0.26, 0.42, 0.62);
    float lunar_ring_in = exp(-pow((d_moon - (lunar_r - 0.018)) / 0.040, 2.0));
    float lunar_ring_out = exp(-pow((d_moon - (lunar_r + 0.020)) / 0.052, 2.0));
    float lunar_arc = 0.45 + 0.55 * smoothstep(-0.25, 0.75, dot(m_delta / max(d_moon, 1e-4), normalize(float2(-0.72, 0.69))));
    float3 lunar_halo = (
        float3(0.68, 0.80, 0.98) * lunar_ring_in * 0.22 +
        float3(0.50, 0.66, 0.96) * lunar_ring_out * 0.14
    ) * lunar_arc * halo_scale * pulse;

    // 5. 頂部與右上極輕冷銀月光輪廓邊
    float rim = exp(-max(-d_pill_dip, 0.0) * 0.48) * smoothstep(0.58, 0.0, uv_n.y * 0.8 + (1.0 - uv_n.x) * 0.35);

    float strength = (is_dark > 0.5 ? 0.82 : 0.62) * intensity * edge_fade * text_safe;
    float3 add_light = (
        moon_body
        + float3(0.64, 0.78, 0.98) * moon_glow
        + float3(0.46, 0.64, 0.94) * moon_mist
        + lunar_halo * 0.34
    ) * strength
    + float3(0.64, 0.78, 0.96) * (rim * 0.11 * halo_scale * intensity * edge_fade);

    // 8-bit 抗色帶微抖動
    float dither = (hash12(dip_pos + frac(t) * 19.3) - 0.5) * (1.2 / 255.0);
    col_rgb = add_premul_screen(col_rgb, max(add_light + dither, 0.0), out_a);
    return float4(col_rgb, out_a);
}

// ============================================================================
// 模式 2 & 3：多雲 / 陰天 — HyperOS 3 3D 立體體積雲海、次表面銀邊與雲隙丁達爾光
// ============================================================================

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
    float bg_protect = calc_bg_protect(base_col.rgb, out_a, is_dark);

    float2 cloud_p = float2(uv_n.x * aspect * 1.38, uv_n.y * 1.62);
    float2 sun_uv = float2(0.76, 0.10);
    float2 sun_delta = (uv_n - sun_uv) * float2(aspect, 1.0);
    float d_sun = length(sun_delta);
    float2 sun_dir = normalize(float2(0.76, -0.65));

    float3 col_rgb = base_col.rgb;

    if (!overcast) {
        // --- 多雲：HyperOS 3 晴藍天空 ＋ 3D 積雲遮蔽物理太陽 ＋ 4-tap 真實雲隙丁達爾光 ---
        float3 sky_blue = lerp(float3(0.20, 0.46, 0.84), float3(0.38, 0.60, 0.88), uv_n.y);
        col_rgb = lerp_premul_tint(col_rgb, sky_blue, (is_dark > 0.5 ? 0.16 : 0.11) * bg_protect * intensity * edge_fade, out_a);

        float c_far = sample_volumetric_cloud(cloud_p * 0.82 + float2(3.1, 1.4), t, 0.048, 0.36);
        float c_near = sample_volumetric_cloud(cloud_p * 1.32 + float2(11.7, 4.9), t, 0.088, 0.42);
        // 雙步長方向光照：同時取得雲頂受光與深部立體陰影
        float c_lit_a = sample_volumetric_cloud(cloud_p * 1.32 + float2(11.7, 4.9) + sun_dir * 0.09, t, 0.088, 0.42);
        float c_lit_b = sample_volumetric_cloud(cloud_p * 1.32 + float2(11.7, 4.9) + sun_dir * 0.22, t, 0.088, 0.42);
        float direct_light = saturate((c_near - c_lit_a) * 2.5 + (c_near - c_lit_b) * 1.1 + 0.36);
        float height_grad = smoothstep(0.85, 0.05, uv_n.y);

        float sky_mask = smoothstep(1.06, 0.08, uv_n.y) * intensity * edge_fade;
        float far_amt = c_far * 0.55 * sky_mask;
        float near_amt = c_near * 0.82 * sky_mask;

        // 遠層柔白藍高雲
        float3 far_col = is_dark > 0.5 ? float3(0.68, 0.78, 0.92) : float3(0.86, 0.91, 0.98);
        col_rgb = lerp_premul_tint(col_rgb, far_col, far_amt * (is_dark > 0.5 ? 0.20 : 0.16) * bg_protect, out_a);

        // 近層立體蓬鬆積雲（受光面純白亮麗、背光雲腹柔藍灰、雲底立體影）
        float3 cloud_hi = is_dark > 0.5 ? float3(0.95, 0.98, 1.00) : float3(0.99, 1.00, 1.00);
        float3 cloud_lo = is_dark > 0.5 ? float3(0.32, 0.42, 0.58) : float3(0.56, 0.65, 0.78);
        float3 near_col = lerp(cloud_lo, cloud_hi, saturate(direct_light * 0.78 + height_grad * 0.22));
        col_rgb = lerp_premul_tint(col_rgb, near_col, near_amt * (is_dark > 0.5 ? 0.32 : 0.24) * bg_protect, out_a);

        // 雲層物理透光率：雲薄處太陽自然露臉過曝，厚雲飄過時柔和半遮蔽並激發金銀亮邊
        float2 sun_cp = float2(sun_uv.x * aspect * 1.38, sun_uv.y * 1.62);
        float c_at_sun = sample_volumetric_cloud(sun_cp * 1.32 + float2(11.7, 4.9), t, 0.088, 0.42);
        float cloud_trans = clamp(exp(-(c_near * 0.92 + c_at_sun * 0.42) * 1.45), 0.26, 1.0);
        float angle = atan2(sun_delta.y, sun_delta.x);
        float3 solar_light = eval_optical_sun(sun_delta, d_sun, angle, t, cloud_trans, 0.58);

        // 4-tap 螢幕空間徑向體積雲隙光（真・丁達爾光束隨雲隙飄移開合，徹底取代假風車射線）
        float god_ray = 0.0;
        float2 to_sun_uv = sun_uv - uv_n;
        float ray_inner = smoothstep(0.08, 0.28, d_sun);
        float dir_mask = smoothstep(-0.28, 0.65, dot(sun_delta / max(d_sun, 1e-4), normalize(float2(-0.76, 0.65))));
        float2 cloud_drift = float2(-t * 0.088, sin(t * 0.07) * 0.06);
        [unroll]
        for (int s = 1; s <= 4; s++) {
            float k = (float)s * 0.21;
            float2 sp_uv = uv_n + to_sun_uv * k;
            float2 sp_cp = float2(sp_uv.x * aspect * 1.38, sp_uv.y * 1.62) * 1.32 + float2(11.7, 4.9);
            float occl = fbm3(sp_cp + cloud_drift);
            god_ray += smoothstep(0.68, 0.36, occl) * (1.0 - k * 0.42);
        }
        god_ray = (god_ray * 0.25) * ray_inner * dir_mask * exp(-d_sun * 1.18) * (0.42 + 0.58 * (1.0 - c_near * 0.65));

        // 雲緣次表面銀金亮邊（Silver Lining）
        float silver_edge = exp(-d_sun * 1.60) * pow(saturate(direct_light), 1.50) * c_near * (1.0 - c_near * 0.35);

        float text_safe = lerp(0.32, 1.0, bg_protect);
        float3 sun_composite = (
            solar_light * 0.72
            + float3(1.00, 0.96, 0.87) * (silver_edge * 0.52 + god_ray * 0.34)
        ) * sky_mask * text_safe;
        // 極輕薄的前景空間穿透雲紗（不遮擋文字，卻讓文字宛如置身雲層之中）
        float3 fg_veil = cloud_hi * (c_near * 0.050 * sky_mask);
        float dither = (hash12(dip_pos + frac(t) * 17.3) - 0.5) * (1.2 / 255.0);
        col_rgb = add_premul_screen(col_rgb, max((sun_composite + fg_veil) * (is_dark > 0.5 ? 1.0 : 0.78) + dither, 0.0), out_a);
    } else {
        // --- 陰天：HyperOS 3 低飽和青灰藍 3D 厚重層積陰雲（立體翻湧感） ---
        float3 ov_sky = lerp(float3(0.18, 0.24, 0.33), float3(0.25, 0.31, 0.40), uv_n.y);
        col_rgb = lerp_premul_tint(col_rgb, ov_sky, (is_dark > 0.5 ? 0.18 : 0.12) * bg_protect * intensity * edge_fade, out_a);

        float c_far = sample_volumetric_cloud(cloud_p * 0.78 + float2(2.4, 0.9), t, 0.036, 0.24);
        float c_mid = sample_volumetric_cloud(cloud_p * 1.24 + float2(9.8, 3.6), t, 0.062, 0.28);
        float c_mid_up = sample_volumetric_cloud(cloud_p * 1.24 + float2(9.8, 3.6) + float2(0.05, -0.13), t, 0.062, 0.28);
        float c_billow = saturate((c_mid - c_mid_up) * 2.4 + 0.40);

        float sky_mask = smoothstep(1.10, 0.04, uv_n.y) * intensity * edge_fade;
        float ov_density = saturate(c_far * 0.54 + c_mid * 0.78) * sky_mask;

        float3 ov_lo = is_dark > 0.5 ? float3(0.14, 0.18, 0.25) : float3(0.38, 0.44, 0.52);
        float3 ov_hi = is_dark > 0.5 ? float3(0.54, 0.61, 0.70) : float3(0.72, 0.78, 0.85);
        float3 ov_col = lerp(ov_lo, ov_hi, c_billow * 0.84);
        col_rgb = lerp_premul_tint(col_rgb, ov_col, ov_density * (is_dark > 0.5 ? 0.36 : 0.26) * bg_protect, out_a);

        // 層積雲縫隙透出的柔和冷銀灰天光（高級克制不髒暗）
        float seam = smoothstep(0.56, 0.92, c_billow) * c_mid * sky_mask;
        float sky_break = saturate(1.0 - c_mid * 0.75) * exp(-length((uv_n - float2(0.68, 0.18)) * float2(aspect, 1.4)) * 1.35) * sky_mask;
        col_rgb = add_premul_screen(
            col_rgb,
            float3(0.76, 0.83, 0.91) * ((seam * 0.16 + sky_break * 0.12) * (is_dark > 0.5 ? 1.0 : 0.72)),
            out_a
        );
    }

    return float4(col_rgb, out_a);
}

// ============================================================================
// 模式 4：霧 / 霾 — HyperOS 3 高斯朦朧流霧、四周毛玻璃柔焦與失焦懸浮氣溶膠微粒
// ============================================================================

// 極細微大氣懸浮微塵（半徑 1.1..2.1 DIP，絕不形成明顯圓球圈）
float eval_fog_motes(float2 dip_pos, float t) {
    float2 cell = float2(58.0, 44.0);
    float2 shifted = dip_pos - float2(t * 7.5, sin(t * 0.32 + dip_pos.x * 0.014) * 4.5);
    float2 id = floor(shifted / cell);
    float2 gv = frac(shifted / cell) - 0.5;
    float2 rnd = hash22(id + float2(71.3, 19.9));
    if (rnd.x < 0.62) {
        return 0.0;
    }
    float2 off = (rnd - 0.5) * 0.54;
    float2 d = (gv - off) * cell;
    float r = 1.1 + rnd.y * 1.0;
    float dist = length(d) / r;
    float glow = exp(-dist * dist * 2.8) * smoothstep(1.0, 0.15, dist);
    return glow * (0.40 + 0.60 * sin(t * (0.65 + rnd.y) + rnd.x * 16.0));
}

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
    float bg_protect = calc_bg_protect(base_col.rgb, out_a, is_dark);

    // 1. 四周與底部真實毛玻璃景深柔焦（平滑過渡，中央閱讀區 100% 清晰銳利）
    float edge_mist = smoothstep(30.0, 0.0, dist_in) * 0.78 + smoothstep(0.54, 1.0, uv_n.y) * 0.36;
    float blur_mask = saturate(edge_mist) * intensity * edge_fade;

    float3 col_rgb = base_col.rgb;
    if (blur_mask > 0.02) {
        float2 step_uv = float2(1.9 * dpi_scale, 1.9 * dpi_scale) * copy_rect.zw;
        float2 uv_min = float2(0.5, 0.5) * copy_rect.zw;
        float2 uv_max = (copy_bounds.xy - float2(0.5, 0.5)) * copy_rect.zw;

        float4 s1 = src_tex.SampleLevel(src_samp, clamp(base_uv + float2(step_uv.x, 0.0), uv_min, uv_max), 0.0);
        float4 s2 = src_tex.SampleLevel(src_samp, clamp(base_uv - float2(step_uv.x, 0.0), uv_min, uv_max), 0.0);
        float4 s3 = src_tex.SampleLevel(src_samp, clamp(base_uv + float2(0.0, step_uv.y), uv_min, uv_max), 0.0);
        float4 s4 = src_tex.SampleLevel(src_samp, clamp(base_uv - float2(0.0, step_uv.y), uv_min, uv_max), 0.0);
        float3 blurred = (base_col.rgb * 2.0 + s1.rgb + s2.rgb + s3.rgb + s4.rgb) / 6.0;
        float valid = smoothstep(0.25, 0.75, min(min(s1.a, s2.a), min(s3.a, s4.a)));
        col_rgb = lerp(col_rgb, blurred, blur_mask * 0.58 * valid);
    }

    // 2. 三層連續域名扭曲（Domain Warping）絲綢濃霧流帶（完全無任何幾何圓形輪廓）
    float2 fp = float2(uv_n.x * aspect * 1.02, uv_n.y * 1.75);
    float2 w1 = float2(
        fbm3(fp * 0.92 + float2(-t * 0.046, 1.2)),
        fbm3(fp * 0.92 + float2(t * 0.032, 5.8))
    );
    float fog_far = fbm3(fp * 0.78 + w1 * 0.75 + float2(-t * 0.034, 0.4));
    float fog_mid = fbm3(fp * 1.18 + w1 * 0.92 + float2(-t * 0.068, 2.1));
    float fog_low = fbm3(fp * float2(0.95, 2.25) - w1 * 0.55 + float2(t * 0.044, 4.3));

    // 低空與四周略厚、中央自然透氣的真實霧霾濃度分佈
    float low_band = smoothstep(0.22, 0.98, uv_n.y) * smoothstep(0.26, 0.78, fog_low);
    float fog_density = saturate(
        smoothstep(0.22, 0.82, fog_far * 0.45 + fog_mid * 0.55) * 0.82 + low_band * 0.42
    );

    float3 fog_cool = is_dark > 0.5 ? float3(0.68, 0.75, 0.83) : float3(0.86, 0.90, 0.94);
    float3 fog_warm = is_dark > 0.5 ? float3(0.79, 0.82, 0.85) : float3(0.93, 0.94, 0.95);
    float3 fog_col = lerp(fog_cool, fog_warm, smoothstep(0.28, 0.76, fog_mid));

    // 朦朧漫射天光（左上柔和散射，不出現圓形輪廓）
    float diffuse_haze = exp(-length((uv_n - float2(0.70, 0.14)) * float2(aspect * 0.65, 1.15)) * 1.10);

    // 底層絲綢濃霧鋪陳於文字背後
    float bg_mist = fog_density * (is_dark > 0.5 ? 0.40 : 0.30) * bg_protect * intensity * edge_fade;
    col_rgb = lerp_premul_tint(col_rgb, fog_col, bg_mist, out_a);

    // 輕柔前景流霧薄紗、漫射霾光與極細微懸浮塵點
    float center_clear = 1.0 - 0.52 * exp(-length((uv_n - float2(0.42, 0.46)) * float2(1.4, 1.9)));
    float fg_veil = (fog_density * 0.11 + low_band * 0.06) * center_clear * intensity * edge_fade;
    float motes = eval_fog_motes(dip_pos, t) * (is_dark > 0.5 ? 0.09 : 0.06) * intensity * edge_fade;
    float3 haze_glow = fog_warm * (diffuse_haze * (is_dark > 0.5 ? 0.14 : 0.09) * bg_protect * intensity * edge_fade);
    float dither = (hash12(dip_pos + frac(t) * 19.1) - 0.5) * (1.2 / 255.0);
    col_rgb = add_premul_screen(
        col_rgb,
        max(
            fog_col * (fg_veil + blur_mask * (is_dark > 0.5 ? 0.09 : 0.07))
                + haze_glow
                + float3(0.90, 0.94, 0.98) * motes
                + dither,
            0.0
        ),
        out_a
    );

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
            t,
            extra_params.x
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
