//! Multi-Draw Indirect command structures and compact 64-bit voxel face descriptors.

/// GPU draw indirect buffer arguments matching wgpu / Vulkan / Metal specifications.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct DrawIndirectArgs {
    pub vertex_count: u32,
    pub instance_count: u32,
    pub first_vertex: u32,
    pub first_instance: u32,
}

/// Compact 64-bit face descriptor.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct PackedVoxelFace {
    /// Byte 0: local x (0..15), Byte 1: local y (0..15), Byte 2: local z (0..15), Byte 3: scale L (0..4)
    pub pos_and_scale: u32,
    /// Byte 0: normal_id (0..5), Byte 1: sky & block light (4+4 bits), Byte 2: face AO (4 vertices x 2 bits), Byte 3: flags
    pub attributes: u32,
}

impl PackedVoxelFace {
    pub fn new(
        x: u8,
        y: u8,
        z: u8,
        scale: u8,
        normal_id: u8,
        sky_light: u8,
        block_light: u8,
        face_ao: u8,
        flags: u8,
    ) -> Self {
        let pos_and_scale = (x as u32)
            | ((y as u32) << 8)
            | ((z as u32) << 16)
            | ((scale as u32) << 24);

        let light = ((sky_light & 0x0F) << 4) | (block_light & 0x0F);
        let attributes = (normal_id as u32)
            | ((light as u32) << 8)
            | ((face_ao as u32) << 16)
            | ((flags as u32) << 24);

        Self {
            pos_and_scale,
            attributes,
        }
    }

    #[inline]
    pub fn normal_id(&self) -> u8 {
        (self.attributes & 0xFF) as u8
    }

    #[inline]
    pub fn sky_light(&self) -> u8 {
        ((self.attributes >> 12) & 0x0F) as u8
    }

    #[inline]
    pub fn block_light(&self) -> u8 {
        ((self.attributes >> 8) & 0x0F) as u8
    }

    #[inline]
    pub fn face_ao(&self) -> u8 {
        ((self.attributes >> 16) & 0xFF) as u8
    }
}

