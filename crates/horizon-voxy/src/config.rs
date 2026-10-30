//! Configuration settings for the horizon-voxy 3D voxel LOD subsystem.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoxyQuality {
    Performance,
    Balanced,
    Quality,
    Ultra,
}

impl VoxyQuality {
    pub fn lod_distance_step(self) -> f32 {
        match self {
            Self::Performance => 16.0,
            Self::Balanced => 32.0,
            Self::Quality => 64.0,
            Self::Ultra => 128.0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct VoxyConfig {
    pub enabled: bool,
    /// Maximum 3D voxel render distance in chunks (e.g. 128, 256, 512).
    pub max_distance_chunks: u32,
    pub quality: VoxyQuality,
    /// Number of asynchronous worker threads for 3D voxelization and octree downsampling.
    pub worker_threads: usize,
    /// Enable GPU-Driven Hi-Z Occlusion Culling.
    pub hiz_culling: bool,
    /// Enable smooth 3D Ambient Occlusion.
    pub ambient_occlusion: bool,
}

impl Default for VoxyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_distance_chunks: 128,
            quality: VoxyQuality::Balanced,
            worker_threads: 4,
            hiz_culling: true,
            ambient_occlusion: true,
        }
    }
}

