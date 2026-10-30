//! horizon-lod: Native Level-of-Detail (LOD) subsystem for Horizon Client.
//! Client-side multiplayer-safe terrain rendering at extreme distances (Distant Horizons clone).

pub mod config;
pub mod culling;
pub mod data;
pub mod extractor;
pub mod mesher;
pub mod quadtree;
pub mod storage;
pub mod worker;

pub use config::LodConfig;
pub use culling::{LodAabb, LodFrustum};
pub use data::{DetailLevel, LodChunkData, LodDataColumn, LodDataPoint};
pub use extractor::BlockColorRegistry;
pub use mesher::{LodMeshBuffers, LodVertex};
pub use quadtree::{LodQuadtree, QuadNodeState};
pub use storage::RegionFile;
pub use worker::LodWorkerPool;

/// The dedicated WGSL shader for rendering LOD terrain.
pub const LOD_TERRAIN_WGSL: &str = include_str!("lod_terrain.wgsl");

use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::Arc;

/// Master manager for the LOD subsystem.
pub struct LodManager {
    pub config: LodConfig,
    pub registry: BlockColorRegistry,
    pub quadtree: LodQuadtree,
    pub worker_pool: LodWorkerPool,
    pub loaded_lods: FxHashMap<(i32, i32), Arc<LodChunkData>>,
    pub vanilla_active_chunks: FxHashSet<(i32, i32)>,
}

impl LodManager {
    pub fn new(config: LodConfig) -> Self {
        let threads = config.worker_threads.max(1);
        let worker_pool = LodWorkerPool::new(threads);
        let quadtree = LodQuadtree::new(
            0,
            0,
            config.lod_render_distance_chunks as i32,
            12,
            config.quality_preset.quality_multiplier(),
        );

        Self {
            config,
            registry: BlockColorRegistry::new(),
            quadtree,
            worker_pool,
            loaded_lods: FxHashMap::default(),
            vanilla_active_chunks: FxHashSet::default(),
        }
    }

    /// Update player position for quadtree evaluation.
    pub fn update_player_pos(&mut self, chunk_x: i32, chunk_z: i32) {
        self.quadtree.center_x = chunk_x;
        self.quadtree.center_z = chunk_z;
    }

    /// Mark a vanilla chunk as loaded/rendered by vanilla renderer.
    pub fn on_vanilla_chunk_loaded(&mut self, chunk_x: i32, chunk_z: i32) {
        self.vanilla_active_chunks.insert((chunk_x, chunk_z));
    }

    /// Mark a vanilla chunk as unloaded by vanilla renderer (e.g. server ForgetLevelChunk).
    pub fn on_vanilla_chunk_unloaded(&mut self, chunk_x: i32, chunk_z: i32) {
        self.vanilla_active_chunks.remove(&(chunk_x, chunk_z));
    }
}

