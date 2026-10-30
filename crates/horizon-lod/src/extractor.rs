//! Block color registry and LOD data extraction from vanilla chunk data.

use crate::data::{flags, LodChunkData, LodDataColumn, LodDataPoint, DetailLevel};
use rustc_hash::FxHashMap;

#[derive(Clone, Copy, Debug)]
pub struct BlockVisualProps {
    pub color_top: [u8; 4],
    pub color_side: [u8; 4],
    pub light_emission: u8,
    pub flags: u8,
    pub solid: bool,
}

impl Default for BlockVisualProps {
    fn default() -> Self {
        Self {
            color_top: [128, 128, 128, 255],
            color_side: [128, 128, 128, 255],
            light_emission: 0,
            flags: 0,
            solid: true,
        }
    }
}

/// Registry mapping block identifiers to visual properties.
pub struct BlockColorRegistry {
    props: FxHashMap<u32, BlockVisualProps>,
}

impl Default for BlockColorRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl BlockColorRegistry {
    pub fn new() -> Self {
        let mut reg = Self {
            props: FxHashMap::default(),
        };
        reg.register_fallbacks();
        reg
    }

    fn register_fallbacks(&mut self) {
        // Air (state 0)
        self.props.insert(0, BlockVisualProps {
            color_top: [0, 0, 0, 0],
            color_side: [0, 0, 0, 0],
            light_emission: 0,
            flags: 0,
            solid: false,
        });

        // Water
        self.props.insert(1, BlockVisualProps {
            color_top: [44, 98, 219, 180],
            color_side: [44, 98, 219, 180],
            light_emission: 0,
            flags: flags::WATER,
            solid: true,
        });

        // Grass block
        self.props.insert(2, BlockVisualProps {
            color_top: [90, 160, 50, 255],
            color_side: [120, 85, 50, 255],
            light_emission: 0,
            flags: flags::FOLIAGE,
            solid: true,
        });

        // Stone
        self.props.insert(3, BlockVisualProps {
            color_top: [125, 125, 125, 255],
            color_side: [125, 125, 125, 255],
            light_emission: 0,
            flags: 0,
            solid: true,
        });
    }

    pub fn get(&self, block_state_id: u32) -> Option<&BlockVisualProps> {
        self.props.get(&block_state_id)
    }

    pub fn register(&mut self, block_state_id: u32, props: BlockVisualProps) {
        self.props.insert(block_state_id, props);
    }
}

/// Extracts Level 0 (16x16) LOD data from a chunk snapshot.
pub fn extract_chunk_lod_l0(
    chunk_x: i32,
    chunk_z: i32,
    height_map: &[i16; 256],
    top_block_ids: &[u32; 256],
    registry: &BlockColorRegistry,
) -> LodChunkData {
    let mut chunk_data = LodChunkData::new(chunk_x, chunk_z, DetailLevel::L0);

    for z in 0..16 {
        for x in 0..16 {
            let idx = z * 16 + x;
            let y_max = height_map[idx];
            let y_min = y_max.saturating_sub(1);
            let state_id = top_block_ids[idx];

            let default_prop = BlockVisualProps::default();
            let props = registry.get(state_id).unwrap_or(&default_prop);

            let mut col = LodDataColumn::default();
            if props.solid {
                let point = LodDataPoint::new(
                    y_min,
                    y_max,
                    props.color_top,
                    15, // full sky light
                    props.light_emission,
                    props.flags,
                );
                col.push_span(point);
            }

            *chunk_data.column_mut(x, z) = col;
        }
    }

    chunk_data
}

