//! Dynamic spatial quadtree centered on the player with active vanilla chunk masking.

use crate::data::DetailLevel;
use rustc_hash::FxHashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuadNodeState {
    Active(DetailLevel),
    HiddenByVanilla,
    OutsideRange,
}

#[derive(Clone, Debug)]
pub struct LodQuadtree {
    pub center_x: i32,
    pub center_z: i32,
    pub max_radius_chunks: i32,
    pub vanilla_distance_chunks: i32,
    pub quality_distance: f32,
}

impl LodQuadtree {
    pub fn new(
        center_x: i32,
        center_z: i32,
        max_radius_chunks: i32,
        vanilla_distance_chunks: i32,
        quality_distance: f32,
    ) -> Self {
        Self {
            center_x,
            center_z,
            max_radius_chunks,
            vanilla_distance_chunks,
            quality_distance: quality_distance.max(1.0),
        }
    }

    /// Evaluates the LOD state and DetailLevel for a chunk coordinate (cx, cz).
    pub fn evaluate_chunk(
        &self,
        cx: i32,
        cz: i32,
        vanilla_active_chunks: &FxHashSet<(i32, i32)>,
    ) -> QuadNodeState {
        if vanilla_active_chunks.contains(&(cx, cz)) {
            return QuadNodeState::HiddenByVanilla;
        }

        let dx = (cx - self.center_x) as f32;
        let dz = (cz - self.center_z) as f32;
        let dist = (dx * dx + dz * dz).sqrt();

        if dist > self.max_radius_chunks as f32 {
            return QuadNodeState::OutsideRange;
        }

        let eff_dist = dist.max(self.vanilla_distance_chunks as f32);
        let ratio = eff_dist / self.quality_distance;
        let level_idx = if ratio <= 1.0 {
            0
        } else {
            (ratio.log2().floor() as i32).clamp(0, 4)
        };

        let level = match level_idx {
            0 => DetailLevel::L0,
            1 => DetailLevel::L1,
            2 => DetailLevel::L2,
            3 => DetailLevel::L3,
            _ => DetailLevel::L4,
        };

        QuadNodeState::Active(level)
    }
}

