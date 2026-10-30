//! 3D Hierarchical Sparse Voxel Octree (SVO) and Volumetric Mipmap Downsampling.

use crate::voxel::{PackedVoxel, VoxelBrick, BRICK_SIZE};

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DetailLevel {
    L0 = 0, // 1x1x1 blocks
    L1 = 1, // 2x2x2 blocks
    L2 = 2, // 4x4x4 blocks
    L3 = 3, // 8x8x8 blocks
    L4 = 4, // 16x16x16 blocks (single macro-voxel)
}

impl DetailLevel {
    pub fn voxel_step(self) -> usize {
        match self {
            Self::L0 => 1,
            Self::L1 => 2,
            Self::L2 => 4,
            Self::L3 => 8,
            Self::L4 => 16,
        }
    }
}

/// Pure 3D downsampling function merging 8 voxels of a 2x2x2 cube into a single coarser voxel.
pub fn downsample_octant(children: &[PackedVoxel; 8]) -> PackedVoxel {
    let mut solid_count = 0usize;
    let mut max_sky = 0u8;
    let mut max_block = 0u8;
    let mut sum_ao = 0u32;
    let mut dominant_state = 0u16;
    let mut combined_flags = 0u8;

    for &v in children {
        if !v.is_air() {
            if solid_count == 0 {
                dominant_state = v.block_state_id();
            }
            solid_count += 1;
            combined_flags |= v.flags();
            sum_ao += v.ambient_occlusion() as u32;
        }
        max_sky = max_sky.max(v.sky_light());
        max_block = max_block.max(v.block_light());
    }

    if solid_count == 0 {
        PackedVoxel::AIR
    } else {
        let avg_ao = (sum_ao / solid_count as u32) as u8;
        PackedVoxel::new(
            dominant_state,
            max_sky,
            max_block,
            avg_ao,
            combined_flags,
        )
    }
}

/// An octree representation of an 8x8x8 brick downsampled to a 4x4x4 brick.
pub fn downsample_brick(brick: &VoxelBrick) -> VoxelBrick {
    match brick {
        VoxelBrick::Uniform(v) => VoxelBrick::Uniform(*v),
        VoxelBrick::Dense(data) => {
            let mut downsampled = Box::new([PackedVoxel::AIR; BRICK_SIZE * BRICK_SIZE * BRICK_SIZE]);
            let half = BRICK_SIZE / 2; // 4
            for dy in 0..half {
                for dz in 0..half {
                    for dx in 0..half {
                        let mut octant = [PackedVoxel::AIR; 8];
                        let mut idx = 0;
                        for oy in 0..2 {
                            for oz in 0..2 {
                                for ox in 0..2 {
                                    let sx = dx * 2 + ox;
                                    let sy = dy * 2 + oy;
                                    let sz = dz * 2 + oz;
                                    octant[idx] = data[VoxelBrick::index(sx, sy, sz)];
                                    idx += 1;
                                }
                            }
                        }
                        let merged = downsample_octant(&octant);
                        downsampled[VoxelBrick::index(dx, dy, dz)] = merged;
                    }
                }
            }
            let mut result = VoxelBrick::Dense(downsampled);
            result.try_compact();
            result
        }
    }
}

