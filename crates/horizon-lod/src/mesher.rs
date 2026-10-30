//! 2.5D Columnar Greedy Mesher with Skirt / Wall Culling and Compact LodVertex format.

use crate::data::{LodChunkData, LodDataPoint};

pub mod normal {
    pub const TOP: u8 = 0;    // +Y
    pub const BOTTOM: u8 = 1; // -Y
    pub const NORTH: u8 = 2;  // -Z
    pub const SOUTH: u8 = 3;  // +Z
    pub const WEST: u8 = 4;   // -X
    pub const EAST: u8 = 5;   // +X
}

/// Compact 20-byte GPU vertex.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct LodVertex {
    pub pos: [f32; 3],
    pub color_rgba: [u8; 4],
    /// Byte 0: skylight, Byte 1: blocklight, Byte 2: normal_id, Byte 3: flags
    pub light_and_norm: u32,
}

impl LodVertex {
    pub fn new(pos: [f32; 3], color_rgba: [u8; 4], normal_id: u8, sky: u8, block: u8, flags: u8) -> Self {
        let light_and_norm = (sky as u32)
            | ((block as u32) << 8)
            | ((normal_id as u32) << 16)
            | ((flags as u32) << 24);
        Self {
            pos,
            color_rgba,
            light_and_norm,
        }
    }
}

#[derive(Default, Clone, Debug)]
pub struct LodMeshBuffers {
    pub vertices: Vec<LodVertex>,
    pub indices: Vec<u32>,
}

impl LodMeshBuffers {
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    pub fn quad_count(&self) -> usize {
        self.indices.len() / 6
    }

    pub fn push_quad(&mut self, v0: LodVertex, v1: LodVertex, v2: LodVertex, v3: LodVertex) {
        let base = self.vertices.len() as u32;
        self.vertices.push(v0);
        self.vertices.push(v1);
        self.vertices.push(v2);
        self.vertices.push(v3);

        self.indices.push(base);
        self.indices.push(base + 1);
        self.indices.push(base + 2);
        self.indices.push(base);
        self.indices.push(base + 2);
        self.indices.push(base + 3);
    }
}

fn spans_match(a: Option<&LodDataPoint>, b: Option<&LodDataPoint>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(s1), Some(s2)) => {
            s1.y_max == s2.y_max
                && s1.y_min == s2.y_min
                && s1.color_rgba == s2.color_rgba
                && s1.light_packed == s2.light_packed
                && s1.material_flags == s2.material_flags
        }
        _ => false,
    }
}

/// Greedy meshes a single LodChunkData generating merged top faces and culled side skirts.
pub fn mesh_chunk_columns(chunk: &LodChunkData) -> LodMeshBuffers {
    let mut buffers = LodMeshBuffers::default();
    let grid_size = chunk.level.grid_size();
    let step = chunk.level.block_step() as f32;
    let base_x = (chunk.chunk_x * 16) as f32;
    let base_z = (chunk.chunk_z * 16) as f32;

    // 1. 2D Greedy Meshing of top (+Y) quads
    let mut visited = vec![false; grid_size * grid_size];

    for gz in 0..grid_size {
        for gx in 0..grid_size {
            let idx = gz * grid_size + gx;
            if visited[idx] {
                continue;
            }

            let span_opt = chunk.column(gx, gz).active_spans().first().copied();
            let span = match span_opt {
                Some(s) => s,
                None => {
                    visited[idx] = true;
                    continue;
                }
            };

            // Expand width along X
            let mut w = 1;
            while gx + w < grid_size {
                let next_idx = gz * grid_size + (gx + w);
                if visited[next_idx] {
                    break;
                }
                let next_span = chunk.column(gx + w, gz).active_spans().first();
                if spans_match(Some(&span), next_span) {
                    w += 1;
                } else {
                    break;
                }
            }

            // Expand height along Z
            let mut h = 1;
            'row_loop: while gz + h < grid_size {
                for dx in 0..w {
                    let check_idx = (gz + h) * grid_size + (gx + dx);
                    if visited[check_idx] {
                        break 'row_loop;
                    }
                    let check_span = chunk.column(gx + dx, gz + h).active_spans().first();
                    if !spans_match(Some(&span), check_span) {
                        break 'row_loop;
                    }
                }
                h += 1;
            }

            // Mark merged region as visited
            for dz in 0..h {
                for dx in 0..w {
                    visited[(gz + dz) * grid_size + (gx + dx)] = true;
                }
            }

            // Emit merged top quad
            let x0 = base_x + gx as f32 * step;
            let x1 = base_x + (gx + w) as f32 * step;
            let z0 = base_z + gz as f32 * step;
            let z1 = base_z + (gz + h) as f32 * step;
            let y = span.y_max as f32;

            let v0 = LodVertex::new([x0, y, z0], span.color_rgba, normal::TOP, span.sky_light(), span.block_light(), span.material_flags);
            let v1 = LodVertex::new([x0, y, z1], span.color_rgba, normal::TOP, span.sky_light(), span.block_light(), span.material_flags);
            let v2 = LodVertex::new([x1, y, z1], span.color_rgba, normal::TOP, span.sky_light(), span.block_light(), span.material_flags);
            let v3 = LodVertex::new([x1, y, z0], span.color_rgba, normal::TOP, span.sky_light(), span.block_light(), span.material_flags);
            buffers.push_quad(v0, v1, v2, v3);
        }
    }

    // 2. Internal Wall Skirt Culling: generate side faces only for exposed height differences between adjacent cells
    for gz in 0..grid_size {
        for gx in 0..grid_size {
            let col = chunk.column(gx, gz);
            for span in col.active_spans() {
                let x1 = base_x + (gx + 1) as f32 * step;
                let z1 = base_z + (gz + 1) as f32 * step;
                let x0 = base_x + gx as f32 * step;
                let z0 = base_z + gz as f32 * step;

                // East (+X) neighbor check (internal to chunk)
                if gx + 1 < grid_size {
                    let neighbor_y = chunk.column(gx + 1, gz).active_spans().first().map(|s| s.y_max).unwrap_or(span.y_min);
                    if span.y_max > neighbor_y {
                        let y_bottom = neighbor_y.max(span.y_min) as f32;
                        let y_top = span.y_max as f32;
                        let w0 = LodVertex::new([x1, y_bottom, z0], span.color_rgba, normal::EAST, span.sky_light(), span.block_light(), span.material_flags);
                        let w1 = LodVertex::new([x1, y_bottom, z1], span.color_rgba, normal::EAST, span.sky_light(), span.block_light(), span.material_flags);
                        let w2 = LodVertex::new([x1, y_top, z1], span.color_rgba, normal::EAST, span.sky_light(), span.block_light(), span.material_flags);
                        let w3 = LodVertex::new([x1, y_top, z0], span.color_rgba, normal::EAST, span.sky_light(), span.block_light(), span.material_flags);
                        buffers.push_quad(w0, w1, w2, w3);
                    }
                }

                // South (+Z) neighbor check (internal to chunk)
                if gz + 1 < grid_size {
                    let neighbor_yz = chunk.column(gx, gz + 1).active_spans().first().map(|s| s.y_max).unwrap_or(span.y_min);
                    if span.y_max > neighbor_yz {
                        let y_bottom = neighbor_yz.max(span.y_min) as f32;
                        let y_top = span.y_max as f32;
                        let s0 = LodVertex::new([x1, y_bottom, z1], span.color_rgba, normal::SOUTH, span.sky_light(), span.block_light(), span.material_flags);
                        let s1 = LodVertex::new([x0, y_bottom, z1], span.color_rgba, normal::SOUTH, span.sky_light(), span.block_light(), span.material_flags);
                        let s2 = LodVertex::new([x0, y_top, z1], span.color_rgba, normal::SOUTH, span.sky_light(), span.block_light(), span.material_flags);
                        let s3 = LodVertex::new([x1, y_top, z1], span.color_rgba, normal::SOUTH, span.sky_light(), span.block_light(), span.material_flags);
                        buffers.push_quad(s0, s1, s2, s3);
                    }
                }
            }
        }
    }

    buffers
}
