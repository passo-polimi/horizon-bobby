//! Hierarchical Z-Buffer (Hi-Z) Depth Pyramid and Occlusion Culling.

use glam::{Mat4, Vec3, Vec4};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VoxyAabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl VoxyAabb {
    pub fn new(min: Vec3, max: Vec3) -> Self {
        Self { min, max }
    }

    pub fn corners(&self) -> [Vec3; 8] {
        [
            Vec3::new(self.min.x, self.min.y, self.min.z),
            Vec3::new(self.max.x, self.min.y, self.min.z),
            Vec3::new(self.min.x, self.max.y, self.min.z),
            Vec3::new(self.max.x, self.max.y, self.min.z),
            Vec3::new(self.min.x, self.min.y, self.max.z),
            Vec3::new(self.max.x, self.min.y, self.max.z),
            Vec3::new(self.min.x, self.max.y, self.max.z),
            Vec3::new(self.max.x, self.max.y, self.max.z),
        ]
    }
}

/// Software / CPU test representation of a Hierarchical Z-Buffer pyramid level.
pub struct HizLevel {
    pub width: u32,
    pub height: u32,
    pub depth: Vec<f32>,
}

impl HizLevel {
    pub fn new(width: u32, height: u32, initial_depth: f32) -> Self {
        let size = (width * height) as usize;
        Self {
            width,
            height,
            depth: vec![initial_depth; size],
        }
    }

    #[inline]
    pub fn sample(&self, u: f32, v: f32) -> f32 {
        let x = ((u * self.width as f32) as u32).min(self.width.saturating_sub(1));
        let y = ((v * self.height as f32) as u32).min(self.height.saturating_sub(1));
        self.depth[(y * self.width + x) as usize]
    }
}

pub struct HizPyramid {
    pub levels: Vec<HizLevel>,
}

impl HizPyramid {
    pub fn new(base_width: u32, base_height: u32) -> Self {
        let mut levels = Vec::new();
        let mut w = base_width;
        let mut h = base_height;

        while w > 0 || h > 0 {
            w = w.max(1);
            h = h.max(1);
            // In Reverse-Z, 0.0 is the farthest distance (infinite/sky) and 1.0 is the nearest.
            levels.push(HizLevel::new(w, h, 0.0));
            if w == 1 && h == 1 {
                break;
            }
            w /= 2;
            h /= 2;
        }

        Self { levels }
    }

    /// Evaluates if an AABB is completely occluded by the Hi-Z depth pyramid (Reverse-Z convention: near=1, far=0).
    pub fn is_aabb_occluded(&self, aabb: &VoxyAabb, view_proj: Mat4) -> bool {
        let corners = aabb.corners();
        let mut min_u = 1.0f32;
        let mut max_u = 0.0f32;
        let mut min_v = 1.0f32;
        let mut max_v = 0.0f32;
        let mut max_z = 0.0f32; // In Reverse-Z, higher Z means nearer to the camera

        let mut all_outside = true;

        for corner in &corners {
            let clip = view_proj * Vec4::new(corner.x, corner.y, corner.z, 1.0);
            if clip.w <= 0.0 {
                continue;
            }

            all_outside = false;
            let ndc = clip.truncate() / clip.w;
            let u = ndc.x * 0.5 + 0.5;
            let v = ndc.y * 0.5 + 0.5;
            let z = ndc.z; // In Reverse-Z: 1.0 is near plane, 0.0 is far plane

            min_u = min_u.min(u);
            max_u = max_u.max(u);
            min_v = min_v.min(v);
            max_v = max_v.max(v);
            max_z = max_z.max(z);
        }

        if all_outside {
            return true;
        }

        // Clamp to screen bounds
        let width_pixels = (max_u - min_u).max(0.0) * self.levels[0].width as f32;
        let height_pixels = (max_v - min_v).max(0.0) * self.levels[0].height as f32;
        let max_dim = width_pixels.max(height_pixels).max(1.0);

        let mip = (max_dim.log2().ceil() as usize).min(self.levels.len().saturating_sub(1));
        let level = &self.levels[mip];

        let center_u = (min_u + max_u) * 0.5;
        let center_v = (min_v + max_v) * 0.5;
        let occluder_depth = level.sample(center_u, center_v);

        // In Reverse-Z: if the nearest point of the AABB (max_z) has a Z smaller than the stored occluder depth,
        // it is strictly BEHIND the occluder, hence occluded!
        max_z < occluder_depth
    }
}

