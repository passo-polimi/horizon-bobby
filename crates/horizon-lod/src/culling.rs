//! Frustum Culling and Bounding Box (AABB) intersection tests for LOD chunk nodes.

use glam::{Mat4, Vec3, Vec4};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LodAabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl LodAabb {
    pub fn from_chunk(chunk_x: i32, chunk_z: i32, y_min: f32, y_max: f32, block_size: f32) -> Self {
        let x0 = (chunk_x * 16) as f32;
        let z0 = (chunk_z * 16) as f32;
        Self {
            min: Vec3::new(x0, y_min, z0),
            max: Vec3::new(x0 + block_size, y_max, z0 + block_size),
        }
    }
}

#[derive(Clone, Debug)]
pub struct LodFrustum {
    pub planes: [Vec4; 6],
}

impl LodFrustum {
    /// Extracts 6 normalized frustum planes from a view-projection matrix.
    pub fn from_view_proj(m: Mat4) -> Self {
        let r = |i| m.row(i);
        let planes = [
            r(3) + r(0),
            r(3) - r(0),
            r(3) + r(1),
            r(3) - r(1),
            r(2),
            r(3) - r(2),
        ];
        Self {
            planes: planes.map(|p| {
                let len = p.truncate().length();
                if len > 0.0 { p / len } else { p }
            }),
        }
    }

    /// Fast AABB vs 6 planes frustum test.
    pub fn intersects_aabb(&self, aabb: &LodAabb) -> bool {
        !self.planes.iter().any(|p| {
            let v = Vec3::new(
                if p.x >= 0.0 { aabb.max.x } else { aabb.min.x },
                if p.y >= 0.0 { aabb.max.y } else { aabb.min.y },
                if p.z >= 0.0 { aabb.max.z } else { aabb.min.z },
            );
            p.truncate().dot(v) + p.w < 0.0
        })
    }
}
