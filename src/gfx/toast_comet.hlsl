// Native Direct3D 11 SM 5.0 Toast Outer Comet / Meteor Streaming Border Shader.
// Renders strictly OUTSIDE the Toast / Dynamic Island pill silhouette using exact
// rounded-rectangle SDF + exact 1D clockwise arc-length parameterization.

cbuffer CometConstants : register(b0) {
    float4 viewport;      // (w_px, h_px, 1/w_px, 1/h_px)
    float4 pill_rect;     // (center_x_px, center_y_px, half_w_px, half_h_px)
    float4 shape_params;  // (corner_r_px, scale, gap_px, env_alpha)
    float4 comet_params;  // (head_u, tail_frac, speed_norm, is_dark)
    float4 head_pos;      // (head_rel_x_px, head_rel_y_px, progress_t, time_s)
};

struct VsOut {
    float4 pos : SV_Position;
};

VsOut vs_comet(uint vid : SV_VertexID) {
    float2 uv = float2((vid << 1) & 2, vid & 2);
    VsOut o;
    o.pos = float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    return o;
}

float sd_rrect(float2 p, float2 b, float r) {
    float2 q = abs(p) - b + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

// Exact clockwise arc-length parameter u in [0, 1) around a rounded rectangle,
// starting at top-center (0, -b.y) and traveling right -> bottom -> left -> top.
float perimeter_cw_u(float2 p, float2 b, float r) {
    float2 inner = max(b - r, 0.0);
    float hx = inner.x;
    float hy = inner.y;
    float arc = 1.57079632679 * r;
    float perim = max(4.0 * hx + 4.0 * hy + 4.0 * arc, 1e-3);
    float s = 0.0;

    if (p.x > hx && p.y < -hy) {
        // Top-right corner
        float2 v = p - float2(hx, -hy);
        float ang = atan2(max(v.x, 0.0), max(-v.y, 1e-6));
        s = hx + ang * r;
    } else if (p.x > hx && p.y > hy) {
        // Bottom-right corner
        float2 v = p - float2(hx, hy);
        float ang = atan2(max(v.y, 0.0), max(v.x, 1e-6));
        s = hx + arc + 2.0 * hy + ang * r;
    } else if (p.x < -hx && p.y > hy) {
        // Bottom-left corner
        float2 v = p - float2(-hx, hy);
        float ang = atan2(max(-v.x, 0.0), max(v.y, 1e-6));
        s = 3.0 * hx + 2.0 * arc + 2.0 * hy + ang * r;
    } else if (p.x < -hx && p.y < -hy) {
        // Top-left corner
        float2 v = p - float2(-hx, -hy);
        float ang = atan2(max(-v.y, 0.0), max(-v.x, 1e-6));
        s = 3.0 * hx + 3.0 * arc + 4.0 * hy + ang * r;
    } else if (p.x >= hx) {
        // Right straight edge
        s = hx + arc + clamp(p.y + hy, 0.0, 2.0 * hy);
    } else if (p.x <= -hx) {
        // Left straight edge
        s = 3.0 * hx + 3.0 * arc + 2.0 * hy + clamp(hy - p.y, 0.0, 2.0 * hy);
    } else if (p.y <= 0.0) {
        // Top straight edge (split at x = 0 for start/end)
        if (p.x >= 0.0) {
            s = clamp(p.x, 0.0, hx);
        } else {
            s = perim - clamp(-p.x, 0.0, hx);
        }
    } else {
        // Bottom straight edge
        s = hx + 2.0 * arc + 2.0 * hy + clamp(hx - p.x, 0.0, 2.0 * hx);
    }

    return frac(s / perim);
}

float4 fs_comet(VsOut input) : SV_Target {
    float2 p = input.pos.xy - pill_rect.xy;
    float2 b = pill_rect.zw;
    float r = shape_params.x;
    float scale = max(shape_params.y, 0.5);
    float gap = shape_params.z;
    float env = shape_params.w;

    if (env <= 0.001) {
        return float4(0.0, 0.0, 0.0, 0.0);
    }

    // Signed distance to the Toast / island pill exterior (>0 is outside pill)
    float d_pill = sd_rrect(p, b, r);

    // Strictly exterior mask: 0.0 inside the Toast popup, smooth 1px AA rise outside!
    float outside_mask = smoothstep(-0.25 * scale, 0.85 * scale, d_pill);
    if (outside_mask <= 0.001) {
        return float4(0.0, 0.0, 0.0, 0.0);
    }

    // Outer orbital ring sits outside the pill at d_pill == gap
    float d_track = d_pill - gap;
    float abs_d = abs(d_track);

    // Exact 1D clockwise arc-length coordinate u in [0, 1)
    float u = perimeter_cw_u(p, b, r);
    float head_u = comet_params.x;
    float tail_frac = max(comet_params.y, 0.004);
    float speed_norm = comet_params.z;
    float is_dark = comet_params.w;

    // Arc distance behind comet head along the clockwise orbit
    float behind = frac(head_u - u);
    // Prevent tail from wrapping backwards past top-center before the comet has traveled far
    float max_trail = min(tail_frac, max(head_u, 0.006));
    float in_tail = step(behind, max_trail);
    // k = 1.0 at head, 0.0 at tail tip
    float k = saturate(1.0 - behind / max(max_trail, 1e-4)) * in_tail;

    // Subtle soft leading edge right in front of the comet head (0.012 perimeter)
    float ahead = frac(u - head_u);
    float lead_k = saturate(1.0 - ahead / 0.014);
    float head_band = max(k, lead_k * lead_k);

    // 1. Tapered luminous meteor core: crisp 1.55dp head tapering smoothly to 0.25dp tip
    float core_hw = lerp(0.25, 1.55, pow(max(k, 0.0001), 0.60)) * scale;
    float core_profile = exp(-pow(abs_d / max(core_hw, 0.45), 2.1));
    float core_val = core_profile * pow(k, 1.05) * 1.15;

    // 2. Tight energetic plasma sheath hugging the comet body
    float sheath_sigma = lerp(1.2, 3.2, pow(k, 0.5)) * scale;
    float sheath_val = exp(-abs_d / sheath_sigma) * pow(k, 1.45) * 0.72;

    // 3. Asymmetric outward cosmic wake bloom (flares softly outward away from the pill!)
    float outward_d = (d_track >= 0.0) ? d_track : (-d_track * 2.4);
    float flare_w = lerp(2.2, 7.6, sin(k * 3.14159265) * 0.65 + k * 0.35) * scale;
    float wake_bloom = exp(-outward_d / flare_w) * pow(k, 1.75) * (0.44 + 0.14 * speed_norm);

    // 4. Subtle starlight shimmer along the ionized tail (alive meteor dust feel)
    float shimmer_wave = 0.5 + 0.5 * sin(u * 140.0 - head_pos.w * 11.0);
    float dust = exp(-outward_d / (3.8 * scale)) * pow(k, 2.0) * (1.0 - k) * shimmer_wave * 0.34;

    // 5. Incandescent comet head nucleus + soft radial coma glow
    float2 to_head = p - head_pos.xy;
    float dist_head = length(to_head);
    float head_core = exp(-pow(dist_head / (2.35 * scale), 1.8)) * 1.25;
    float head_coma = exp(-dist_head / (7.8 * scale)) * 0.58;

    // 6. Whisper-subtle outer orbital ring guide so the loading ring feels cohesive
    float ring_guide = exp(-abs_d / (1.05 * scale)) * (is_dark > 0.5 ? 0.09 : 0.07);

    // Physically-inspired comet color temperature gradient:
    // White-hot nucleus -> luminous starlight cyan -> electric azure -> cosmic indigo-violet
    float3 c_white  = float3(1.00, 1.00, 1.00);
    float3 c_cyan   = (is_dark > 0.5) ? float3(0.56, 0.93, 1.00) : float3(0.18, 0.72, 1.00);
    float3 c_azure  = (is_dark > 0.5) ? float3(0.28, 0.64, 1.00) : float3(0.14, 0.48, 0.96);
    float3 c_violet = (is_dark > 0.5) ? float3(0.52, 0.40, 0.98) : float3(0.38, 0.32, 0.92);

    float3 body_col = lerp(c_violet, c_azure, smoothstep(0.0, 0.45, k));
    body_col = lerp(body_col, c_cyan, smoothstep(0.38, 0.80, k));
    body_col = lerp(body_col, c_white, smoothstep(0.76, 1.0, head_band));

    float3 halo_col = lerp(c_violet, c_cyan, smoothstep(0.15, 0.88, k));
    float3 guide_col = (is_dark > 0.5) ? float3(0.75, 0.88, 1.00) : float3(0.32, 0.56, 0.94);

    // Accumulate HDR radiance
    float3 radiance =
        body_col * core_val +
        halo_col * (sheath_val + wake_bloom + dust) +
        c_white * head_core +
        lerp(c_cyan, c_white, 0.45) * head_coma +
        guide_col * ring_guide;

    // Soft shoulder tone-mapping so core hits pure white without harsh clipping
    float3 rgb = radiance / (1.0 + radiance * 0.32);

    // Derive crisp premultiplied alpha from energy + peak channel
    float energy = core_val * 0.95 + sheath_val * 0.85 + wake_bloom * 0.78 + dust * 0.65
        + head_core * 0.98 + head_coma * 0.72 + ring_guide;
    float alpha = saturate(1.0 - exp(-energy * 1.35)) * outside_mask * env;

    // Output premultiplied BGRA/RGBA for D3D11_BLEND_ONE / D3D11_BLEND_INV_SRC_ALPHA
    return float4(saturate(rgb) * alpha, alpha);
}
