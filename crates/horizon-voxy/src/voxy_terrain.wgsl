// Horizon-Voxy 3D Voxel Terrain Shader (Voxy Clone)
// Features: GPU-Driven Quad Expansion, Smooth Bilinear Ambient Occlusion, Dynamic Sun/Torch Light.

struct VoxyUniforms {
    view_proj: mat4x4<f32>,
    // xyz: camera world position, w: sun_brightness (0.0 to 1.0)
    camera_pos: vec4<f32>,
    // rgb: fog color, w: max render distance in blocks
    fog_color: vec4<f32>,
    // x: vanilla radius in blocks, y: fade margin in blocks, z: chunk base x, w: chunk base z
    params: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> uniforms: VoxyUniforms;

struct VertexInput {
    @builtin(vertex_index) vertex_id: u32,
    @location(0) pos_and_scale: u32,
    @location(1) attributes: u32,
    @location(2) color_rgba: vec4<f32>,
};

struct VertexOutput {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) color_rgba: vec4<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) @interpolate(flat) normal_id: u32,
    @location(4) @interpolate(flat) light_levels: vec2<f32>, // x: sky, y: block
    @location(5) @interpolate(flat) packed_ao: u32,
};

@vertex
fn vs_main(in: VertexInput) -> VertexOutput {
    var out: VertexOutput;

    // Unpack local position & scale
    let lx = f32(in.pos_and_scale & 0xFFu);
    let ly = f32((in.pos_and_scale >> 8u) & 0xFFu);
    let lz = f32((in.pos_and_scale >> 16u) & 0xFFu);
    let scale_exp = (in.pos_and_scale >> 24u) & 0xFFu;
    let voxel_size = f32(1u << scale_exp);

    // Unpack attributes
    let norm_id = in.attributes & 0xFFu;
    let light = (in.attributes >> 8u) & 0xFFu;
    let sky = f32((light >> 4u) & 0x0Fu);
    let block = f32(light & 0x0Fu);
    let face_ao = (in.attributes >> 16u) & 0xFFu;

    out.color_rgba = in.color_rgba;
    out.normal_id = norm_id;
    out.light_levels = vec2<f32>(sky, block);
    out.packed_ao = face_ao;

    // 6 vertices per quad (0, 1, 2, 0, 2, 3)
    let quad_idx = in.vertex_id % 6u;
    var uv = vec2<f32>(0.0, 0.0);
    var corner_offset = vec3<f32>(0.0);

    // Quad UV generation
    if quad_idx == 0u {
        uv = vec2<f32>(0.0, 0.0);
    } else if quad_idx == 1u {
        uv = vec2<f32>(0.0, 1.0);
    } else if quad_idx == 2u {
        uv = vec2<f32>(1.0, 1.0);
    } else if quad_idx == 3u {
        uv = vec2<f32>(0.0, 0.0);
    } else if quad_idx == 4u {
        uv = vec2<f32>(1.0, 1.0);
    } else {
        uv = vec2<f32>(1.0, 0.0);
    }
    out.uv = uv;

    // Normal-specific plane alignment
    if norm_id == 0u { // Top (+Y)
        corner_offset = vec3<f32>(uv.x, 1.0, uv.y) * voxel_size;
    } else if norm_id == 1u { // Bottom (-Y)
        corner_offset = vec3<f32>(uv.x, 0.0, uv.y) * voxel_size;
    } else if norm_id == 2u { // North (-Z)
        corner_offset = vec3<f32>(uv.x, uv.y, 0.0) * voxel_size;
    } else if norm_id == 3u { // South (+Z)
        corner_offset = vec3<f32>(uv.x, uv.y, 1.0) * voxel_size;
    } else if norm_id == 4u { // West (-X)
        corner_offset = vec3<f32>(0.0, uv.y, uv.x) * voxel_size;
    } else { // East (+X)
        corner_offset = vec3<f32>(1.0, uv.y, uv.x) * voxel_size;
    }

    let world_base = vec3<f32>(uniforms.params.z, 0.0, uniforms.params.w);
    let world_pos = world_base + vec3<f32>(lx, ly, lz) + corner_offset;
    out.world_pos = world_pos;
    out.clip_pos = uniforms.view_proj * vec4<f32>(world_pos, 1.0);

    return out;
}

// Bilinear interpolation of the 4 corner Ambient Occlusion values
fn interpolate_ao(uv: vec2<f32>, packed_ao: u32) -> f32 {
    let ao0 = f32(packed_ao & 0x03u);
    let ao1 = f32((packed_ao >> 2u) & 0x03u);
    let ao2 = f32((packed_ao >> 4u) & 0x03u);
    let ao3 = f32((packed_ao >> 6u) & 0x03u);

    // Convert Minecraft 0..3 AO into multiplier (0.4 to 1.0)
    let m0 = 0.4 + ao0 * 0.2;
    let m1 = 0.4 + ao1 * 0.2;
    let m2 = 0.4 + ao2 * 0.2;
    let m3 = 0.4 + ao3 * 0.2;

    let bottom = mix(m0, m3, uv.x);
    let top = mix(m1, m2, uv.x);
    return mix(bottom, top, uv.y);
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let d_cam = length(in.world_pos.xz - uniforms.camera_pos.xz);
    let r_vanilla = uniforms.params.x;

    // Discard active vanilla chunks territory
    if d_cam < r_vanilla {
        discard;
    }

    // Directional shading
    var face_shade = 1.0;
    if in.normal_id == 0u {
        face_shade = 1.00; // Top
    } else if in.normal_id == 1u {
        face_shade = 0.50; // Bottom
    } else if in.normal_id == 2u || in.normal_id == 3u {
        face_shade = 0.80; // North/South
    } else {
        face_shade = 0.60; // East/West
    }

    // Smooth Ambient Occlusion
    let ao_factor = interpolate_ao(in.uv, in.packed_ao);

    // Dynamic light
    let sky = in.light_levels.x;
    let block = in.light_levels.y;
    let sun_brightness = uniforms.camera_pos.w;
    let sky_light_norm = (sky / 15.0) * sun_brightness;
    let ambient = max(0.06, sky_light_norm);

    let block_light_norm = block / 15.0;
    let torch_color = vec3<f32>(
        block_light_norm,
        block_light_norm * 0.82,
        block_light_norm * 0.55
    );

    let total_light = clamp(vec3<f32>(ambient) + torch_color, vec3<f32>(0.0), vec3<f32>(1.0));
    var final_color = in.color_rgba.rgb * total_light * face_shade * ao_factor;

    // Distance Fog
    let max_radius = uniforms.fog_color.w;
    let fog_start = max_radius * 0.85;
    if d_cam > fog_start {
        let t = clamp((d_cam - fog_start) / max(1.0, max_radius - fog_start), 0.0, 1.0);
        let fog_factor = t * t;
        final_color = mix(final_color, uniforms.fog_color.rgb, fog_factor);
    }

    return vec4<f32>(final_color, in.color_rgba.a);
}

