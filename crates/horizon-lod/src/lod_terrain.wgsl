// Native Level-of-Detail (LOD) Terrain Shader for Horizon Client
// Distant Horizons Clone - client-side extreme distance terrain rendering.

struct LodUniforms {
    view_proj: mat4x4<f32>,
    // xyz: camera world position, w: sun_brightness (0.0 to 1.0)
    camera_pos: vec4<f32>,
    // rgb: sky / fog color, w: max LOD render distance in blocks
    fog_color: vec4<f32>,
    // x: vanilla render distance in blocks, y: fade margin in blocks (e.g. 8.0), z: dither enabled, w: time
    params: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> uniforms: LodUniforms;

struct VertexInput {
    @location(0) pos: vec3<f32>,
    @location(1) color_rgba: vec4<f32>,
    @location(2) light_and_norm: u32,
};

struct VertexOutput {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) color_rgba: vec4<f32>,
    @location(2) lit_color: vec3<f32>,
};

@vertex
fn vs_main(in: VertexInput) -> VertexOutput {
    var out: VertexOutput;
    out.world_pos = in.pos;
    out.color_rgba = in.color_rgba;

    // Unpack lighting and normal
    let sky = f32(in.light_and_norm & 0xFFu);
    let block = f32((in.light_and_norm >> 8u) & 0xFFu);
    let norm_id = (in.light_and_norm >> 16u) & 0xFFu;

    // Directional shading multiplier based on face normal
    var face_shade = 1.0;
    if norm_id == 0u {
        face_shade = 1.00; // Top (+Y)
    } else if norm_id == 1u {
        face_shade = 0.50; // Bottom (-Y)
    } else if norm_id == 2u || norm_id == 3u {
        face_shade = 0.80; // North/South (+Z/-Z)
    } else {
        face_shade = 0.60; // East/West (+X/-X)
    }

    // Dynamic sun/sky lighting
    let sun_brightness = uniforms.camera_pos.w;
    let sky_light_norm = (sky / 15.0) * sun_brightness;
    let ambient = max(0.06, sky_light_norm);

    // Warm torch/block light curve
    let block_light_norm = block / 15.0;
    let torch_color = vec3<f32>(
        block_light_norm,
        block_light_norm * 0.82,
        block_light_norm * 0.55
    );

    let total_light = clamp(vec3<f32>(ambient) + torch_color, vec3<f32>(0.0), vec3<f32>(1.0));
    out.lit_color = in.color_rgba.rgb * total_light * face_shade;

    out.clip_pos = uniforms.view_proj * vec4<f32>(in.pos, 1.0);
    return out;
}

// 4x4 Bayer Matrix for order-independent screen-door dithering
fn bayer_4x4(coord: vec2<u32>) -> f32 {
    let x = coord.x % 4u;
    let y = coord.y % 4u;
    let index = y * 4u + x;
    
    // Normalized Bayer values 0..15 scaled to (0.0..1.0)
    let bayer = array<f32, 16>(
         0.0 / 16.0,  8.0 / 16.0,  2.0 / 16.0, 10.0 / 16.0,
        12.0 / 16.0,  4.0 / 16.0, 14.0 / 16.0,  6.0 / 16.0,
         3.0 / 16.0, 11.0 / 16.0,  1.0 / 16.0,  9.0 / 16.0,
        15.0 / 16.0,  7.0 / 16.0, 13.0 / 16.0,  5.0 / 16.0
    );
    return bayer[index];
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    // 1. Distance from camera
    let d_cam = length(in.world_pos.xz - uniforms.camera_pos.xz);
    let r_vanilla = uniforms.params.x;
    let fade_margin = uniforms.params.y;

    // 2. Soft Dither / Fade Seam between Vanilla active boundary and LOD
    if d_cam < (r_vanilla - fade_margin) {
        discard;
    }

    if d_cam < r_vanilla && uniforms.params.z > 0.5 {
        let t = clamp((d_cam - (r_vanilla - fade_margin)) / fade_margin, 0.0, 1.0);
        let screen_coord = vec2<u32>(in.clip_pos.xy);
        let threshold = bayer_4x4(screen_coord);
        if t < threshold {
            discard;
        }
    }

    // 3. Distance & Atmospheric Horizon Fog (over the outer 15% of max radius)
    let max_radius = uniforms.fog_color.w;
    let fog_start = max_radius * 0.85;
    var final_rgb = in.lit_color;

    if d_cam > fog_start {
        let fog_factor = clamp((d_cam - fog_start) / max(1.0, max_radius - fog_start), 0.0, 1.0);
        // Exponential smooth curve
        let fog_exp = fog_factor * fog_factor;
        final_rgb = mix(final_rgb, uniforms.fog_color.rgb, fog_exp);
    }

    return vec4<f32>(final_rgb, in.color_rgba.a);
}

