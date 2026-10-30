//! horizon-voxy: Native 3D Sparse Voxel Octree (SVO) LOD subsystem for Horizon Client.
//! True volumetric 3D voxel terrain engine with GPU-Driven Hi-Z Occlusion Culling (Voxy Clone).

pub mod ao;
pub mod config;
pub mod hiz;
pub mod indirect;
pub mod octree;
pub mod storage;
pub mod voxel;

pub use ao::{pack_face_ao, unpack_face_ao, vertex_ao};
pub use config::{VoxyConfig, VoxyQuality};
pub use hiz::{HizPyramid, VoxyAabb};
pub use indirect::{DrawIndirectArgs, PackedVoxelFace};
pub use octree::{downsample_brick, downsample_octant, DetailLevel};
pub use storage::{compute_voxy_cache_dir, VoxyRegionFile};
pub use voxel::{PackedVoxel, VoxelBrick, BRICK_SIZE, BRICK_VOXEL_COUNT};

use rustc_hash::FxHashMap;
use std::sync::Arc;

/// Dedicated WGSL Shader for rendering 3D Voxel geometry.
pub const VOXY_TERRAIN_WGSL: &str = include_str!("voxy_terrain.wgsl");

/// Coordinator for the Voxy 3D Voxel LOD engine.
pub struct VoxyManager {
    pub config: VoxyConfig,
    pub player_chunk_x: i32,
    pub player_chunk_z: i32,
    pub active_bricks: FxHashMap<(i32, i32, i32), Arc<VoxelBrick>>,
}

impl VoxyManager {
    pub fn new(config: VoxyConfig) -> Self {
        Self {
            config,
            player_chunk_x: 0,
            player_chunk_z: 0,
            active_bricks: FxHashMap::default(),
        }
    }

    pub fn update_player_pos(&mut self, chunk_x: i32, chunk_z: i32) {
        self.player_chunk_x = chunk_x;
        self.player_chunk_z = chunk_z;
    }

    pub fn insert_brick(&mut self, bx: i32, by: i32, bz: i32, brick: Arc<VoxelBrick>) {
        self.active_bricks.insert((bx, by, bz), brick);
    }

    pub fn clear(&mut self) {
        self.active_bricks.clear();
    }
}

