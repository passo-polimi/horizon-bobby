//! Compact 32-bit PackedVoxel and 8x8x8 VoxelBrick structures.

pub const BRICK_SIZE: usize = 8;
pub const BRICK_VOXEL_COUNT: usize = BRICK_SIZE * BRICK_SIZE * BRICK_SIZE; // 512 voxels

pub mod flags {
    pub const SOLID: u8 = 1 << 0;
    pub const TRANSPARENT: u8 = 1 << 1;
    pub const FOLIAGE: u8 = 1 << 2;
    pub const EMISSIVE: u8 = 1 << 3;
}

/// Compact 32-bit voxel representation.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct PackedVoxel(pub u32);

impl PackedVoxel {
    pub const AIR: Self = Self(0);

    pub fn new(
        block_state_id: u16,
        sky_light: u8,
        block_light: u8,
        ao: u8,
        material_flags: u8,
    ) -> Self {
        let val = (block_state_id as u32)
            | (((sky_light & 0x0F) as u32) << 16)
            | (((block_light & 0x0F) as u32) << 20)
            | (((ao & 0x0F) as u32) << 24)
            | (((material_flags & 0x0F) as u32) << 28);
        Self(val)
    }

    #[inline]
    pub fn block_state_id(self) -> u16 {
        (self.0 & 0xFFFF) as u16
    }

    #[inline]
    pub fn sky_light(self) -> u8 {
        ((self.0 >> 16) & 0x0F) as u8
    }

    #[inline]
    pub fn block_light(self) -> u8 {
        ((self.0 >> 20) & 0x0F) as u8
    }

    #[inline]
    pub fn ambient_occlusion(self) -> u8 {
        ((self.0 >> 24) & 0x0F) as u8
    }

    #[inline]
    pub fn flags(self) -> u8 {
        ((self.0 >> 28) & 0x0F) as u8
    }

    #[inline]
    pub fn is_air(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub fn is_solid(self) -> bool {
        (self.flags() & flags::SOLID) != 0
    }
}

/// An 8x8x8 voxel cube (512 voxels).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoxelBrick {
    /// Completely uniform brick (e.g. all Air or all deep stone).
    Uniform(PackedVoxel),
    /// Heterogeneous brick with 512 individual voxels.
    Dense(Box<[PackedVoxel; BRICK_VOXEL_COUNT]>),
}

impl Default for VoxelBrick {
    fn default() -> Self {
        Self::Uniform(PackedVoxel::AIR)
    }
}

impl VoxelBrick {
    #[inline]
    pub fn index(x: usize, y: usize, z: usize) -> usize {
        debug_assert!(x < BRICK_SIZE && y < BRICK_SIZE && z < BRICK_SIZE);
        (y * BRICK_SIZE + z) * BRICK_SIZE + x
    }

    pub fn get(&self, x: usize, y: usize, z: usize) -> PackedVoxel {
        match self {
            Self::Uniform(v) => *v,
            Self::Dense(data) => data[Self::index(x, y, z)],
        }
    }

    pub fn set(&mut self, x: usize, y: usize, z: usize, voxel: PackedVoxel) {
        match self {
            Self::Uniform(v) => {
                if *v == voxel {
                    return;
                }
                let mut data = Box::new([*v; BRICK_VOXEL_COUNT]);
                data[Self::index(x, y, z)] = voxel;
                *self = Self::Dense(data);
            }
            Self::Dense(data) => {
                data[Self::index(x, y, z)] = voxel;
            }
        }
    }

    /// Attempts to compact a Dense brick into a Uniform brick if all voxels are identical.
    pub fn try_compact(&mut self) {
        if let Self::Dense(data) = self {
            let first = data[0];
            if data.iter().all(|&v| v == first) {
                *self = Self::Uniform(first);
            }
        }
    }
}

