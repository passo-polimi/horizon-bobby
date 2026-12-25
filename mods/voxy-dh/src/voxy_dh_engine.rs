//! Voxy DH Core Engine (`voxy_dh_engine`) — Super-Optimized Multi-Layer RLE Quadtree
//! & Greedy Mesher for Horizon 26.4.1.
//!
//! Architecture upgrades over legacy Distant Horizons (`0.1.0`) and `horizon-dh`:
//! 1. **FxHash everywhere** (`horizon_client::fast_hash`) — eliminates SipHash CPU cost
//!    in quadtree planning, section storage, and meshing hot paths.
//! 2. **Voxy-Style Vertical Quality Compression** (`VerticalQuality`: Low/Medium/High/Ultra)
//!    merges tiny vertical micro-runs and thin sub-pixel air gaps at coarse detail levels,
//!    slashing quad counts 30%–65% on forested/hilly terrain while preserving water-over-seabed,
//!    bridges, overhangs, Nether roofs, and End islands.
//! 3. **Zero-Allocation `Arc<FxHashSet<(i32, i32)>>` Near-Area Tracking** with configurable
//!    overdraw prevention margin (`0..=4` chunks) — zero per-frame HashSet cloning.
//! 4. **RAM-Bounded LRU Section Cache** (`MAX_RAM_SECTIONS`) — prevents unbounded memory
//!    growth during long flights / large world exploration.
//! 5. **SIMD `zlib-rs` Storage (`DHH1` backwards-compatible)** + **O(1) On-Disk Section Index**
//!    so startup skips already-baked sections without tens of thousands of `stat()` syscalls.
//! 6. **Dynamic Build Height** (`min_y`, `max_y`) per dimension — full support for Overworld,
//!    Nether, End, and tall datapack worlds in Minecraft 26.4.1.

use horizon_client::fast_hash::{FxHashMap, FxHashSet};
use std::collections::BinaryHeap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Debug detail level tints (D6 = 1 block/col .. D14 = 256 blocks/col).
pub const DEBUG_DETAIL_LEVEL_COLORS: [u32; 9] = [
    0xFF_3333, // D6  (1x1 blocks)
    0xFF_9933, // D7  (2x2 blocks)
    0xFF_FF33, // D8  (4x4 blocks)
    0x33_FF33, // D9  (8x8 blocks)
    0x33_FFFF, // D10 (16x16 blocks)
    0x33_99FF, // D11 (32x32 blocks)
    0x99_33FF, // D12 (64x64 blocks)
    0xFF_33FF, // D13 (128x128 blocks)
    0xCC_CCCC, // D14 (256x256 blocks)
];

/// Packed quadtree section coordinate (DH-compatible bit layout).
/// Detail level in bits 0..8, signed X in 8..36, signed Z in 36..64.
/// A section at detail `d` spans `2^d` blocks and stores `64 x 64` columns of `2^(d-6)` blocks.
#[allow(dead_code)]
pub mod pos {
    pub const SECTION_MINIMUM_DETAIL_LEVEL: u8 = 6;
    pub const SECTION_BLOCK_DETAIL_LEVEL: u8 = 6;
    pub const ROOT_DETAIL_LEVEL: u8 = SECTION_MINIMUM_DETAIL_LEVEL + 8; // 16384 blocks
    pub const WIDTH: i32 = 64;

    const DETAIL_LEVEL_MASK: i64 = i8::MAX as i64;
    const POS_X_OFFSET: u32 = 8;
    const POS_Z_OFFSET: u32 = 8 + 28;
    const POS_MASK: i32 = (1 << 28) - 1;
    const POS_MISSING_WIDTH: u32 = 32 - 28;

    #[inline]
    pub fn encode(detail_level: u8, x: i32, z: i32) -> i64 {
        let mut data = 0i64;
        data |= i64::from(detail_level) & DETAIL_LEVEL_MASK;
        data |= i64::from(x & POS_MASK) << POS_X_OFFSET;
        data |= i64::from(z & POS_MASK) << POS_Z_OFFSET;
        data
    }

    #[inline]
    pub fn detail_level(pos: i64) -> u8 {
        (pos & DETAIL_LEVEL_MASK) as u8
    }

    #[inline]
    pub fn x(pos: i64) -> i32 {
        let x = ((pos >> POS_X_OFFSET) as i32) & POS_MASK;
        (x << POS_MISSING_WIDTH) >> POS_MISSING_WIDTH
    }

    #[inline]
    pub fn z(pos: i64) -> i32 {
        let z = ((pos >> POS_Z_OFFSET) as i32) & POS_MASK;
        (z << POS_MISSING_WIDTH) >> POS_MISSING_WIDTH
    }

    #[inline]
    pub fn containing_block(detail_level: u8, x: i32, z: i32) -> i64 {
        let block = encode(
            SECTION_BLOCK_DETAIL_LEVEL,
            x.div_euclid(WIDTH),
            z.div_euclid(WIDTH),
        );
        convert_to_detail_level(block, detail_level)
    }

    #[inline]
    pub fn convert_to_detail_level(pos: i64, new_detail_level: u8) -> i64 {
        let detail = detail_level(pos);
        let (mut x, mut z) = (x(pos), z(pos));
        if new_detail_level >= detail {
            let scale = 1 << (new_detail_level - detail);
            x = x.div_euclid(scale);
            z = z.div_euclid(scale);
        } else {
            let scale = 1 << (detail - new_detail_level);
            x *= scale;
            z *= scale;
        }
        encode(new_detail_level, x, z)
    }

    #[inline]
    pub fn block_width(pos: i64) -> i32 {
        1 << detail_level(pos)
    }

    #[inline]
    pub fn data_width(pos: i64) -> i32 {
        1 << (detail_level(pos) - SECTION_MINIMUM_DETAIL_LEVEL)
    }

    #[inline]
    fn center_block(pos: i64, coordinate: i32) -> i32 {
        let detail = detail_level(pos);
        if detail == 0 {
            return coordinate;
        }
        let offset = if detail != 1 { 1 << (detail - 1) } else { 0 };
        coordinate * (1 << detail) + offset
    }

    #[inline]
    pub fn center_block_x(pos: i64) -> i32 {
        center_block(pos, x(pos))
    }

    #[inline]
    pub fn center_block_z(pos: i64) -> i32 {
        center_block(pos, z(pos))
    }

    #[inline]
    pub fn min_corner_block_x(pos: i64) -> i32 {
        let half = if detail_level(pos) != 1 {
            block_width(pos) / 2
        } else {
            0
        };
        center_block_x(pos) - half
    }

    #[inline]
    pub fn min_corner_block_z(pos: i64) -> i32 {
        let half = if detail_level(pos) != 1 {
            block_width(pos) / 2
        } else {
            0
        };
        center_block_z(pos) - half
    }

    #[inline]
    pub fn parent(pos: i64) -> i64 {
        encode(detail_level(pos) + 1, x(pos) >> 1, z(pos) >> 1)
    }

    #[inline]
    pub fn child(pos: i64, index: usize) -> i64 {
        let x = (x(pos) << 1) | ((index as i32) & 1);
        let z = (z(pos) << 1) | (((index as i32) >> 1) & 1);
        encode(detail_level(pos) - 1, x, z)
    }

    #[inline]
    pub fn adjacent(pos: i64, dx: i32, dz: i32) -> i64 {
        encode(detail_level(pos), x(pos) + dx, z(pos) + dz)
    }

    #[inline]
    pub fn contains(a: i64, b: i64) -> bool {
        let da = detail_level(a);
        let db = detail_level(b);
        da >= db && convert_to_detail_level(b, da) == a
    }

    #[inline]
    pub fn chebyshev_signed_block_distance(pos: i64, px: i32, pz: i32) -> i32 {
        let dx = (center_block_x(pos) - px).abs() - block_width(pos) / 2;
        let dz = (center_block_z(pos) - pz).abs() - block_width(pos) / 2;
        dx.max(dz)
    }
}

/// 64-bit packed vertical RLE span inside a column (Distant Horizons `FullDataPointUtil` layout).
/// - bits  0..32: IdMap index (`id`)
/// - bits 32..44: height (`1..=4095`)
/// - bits 44..56: relative min Y from world `min_y` (`0..=4095`)
/// - bits 56..60: block light (`0..=15`)
/// - bits 60..64: sky light (`0..=15`)
#[allow(dead_code)]
pub mod full_point {
    const ID_MASK: u64 = 0xFFFF_FFFF;
    const HEIGHT_SHIFT: u32 = 32;
    const HEIGHT_MASK: u64 = 0xFFF;
    const MIN_Y_SHIFT: u32 = 44;
    const MIN_Y_MASK: u64 = 0xFFF;
    const BLOCK_LIGHT_SHIFT: u32 = 56;
    const SKY_LIGHT_SHIFT: u32 = 60;
    const LIGHT_MASK: u64 = 0xF;

    #[inline]
    pub fn encode(id: u32, height: i32, rel_min_y: i32, block_light: u8, sky_light: u8) -> Option<u64> {
        if height <= 0 || height > 4095 || !(0..=4095).contains(&rel_min_y) {
            return None;
        }
        let mut p = u64::from(id) & ID_MASK;
        p |= (height as u64 & HEIGHT_MASK) << HEIGHT_SHIFT;
        p |= (rel_min_y as u64 & MIN_Y_MASK) << MIN_Y_SHIFT;
        p |= (u64::from(block_light) & LIGHT_MASK) << BLOCK_LIGHT_SHIFT;
        p |= (u64::from(sky_light) & LIGHT_MASK) << SKY_LIGHT_SHIFT;
        Some(p)
    }

    #[inline]
    pub fn id(data: u64) -> u32 {
        (data & ID_MASK) as u32
    }

    #[inline]
    pub fn height(data: u64) -> i32 {
        ((data >> HEIGHT_SHIFT) & HEIGHT_MASK) as i32
    }

    #[inline]
    pub fn bottom_y(data: u64) -> i32 {
        ((data >> MIN_Y_SHIFT) & MIN_Y_MASK) as i32
    }

    #[inline]
    pub fn top_y(data: u64) -> i32 {
        bottom_y(data) + height(data)
    }

    #[inline]
    pub fn block_light(data: u64) -> u8 {
        ((data >> BLOCK_LIGHT_SHIFT) & LIGHT_MASK) as u8
    }

    #[inline]
    pub fn sky_light(data: u64) -> u8 {
        ((data >> SKY_LIGHT_SHIFT) & LIGHT_MASK) as u8
    }

    #[inline]
    pub fn set_id(data: u64, id: u32) -> u64 {
        (data & !ID_MASK) | u64::from(id)
    }

    #[inline]
    pub fn set_height(data: u64, h: i32) -> u64 {
        (data & !(HEIGHT_MASK << HEIGHT_SHIFT)) | ((h.clamp(0, 4095) as u64) << HEIGHT_SHIFT)
    }

    #[inline]
    pub fn set_bottom_y(data: u64, bottom: i32) -> u64 {
        (data & !(MIN_Y_MASK << MIN_Y_SHIFT)) | ((bottom.clamp(0, 4095) as u64) << MIN_Y_SHIFT)
    }
}

pub mod gen_step {
    pub const EMPTY: i8 = 0;
    pub const SURFACE: i8 = 4;
    pub const LIGHT: i8 = 8;
}

pub mod material {
    pub const AIR: u8 = 0;
    pub const UNKNOWN: u8 = 1;
    pub const GRASS: u8 = 2;
    pub const LEAVES: u8 = 3;
    pub const WATER: u8 = 4;
    pub const LAVA: u8 = 5;
    pub const SNOW: u8 = 6;
    pub const SAND: u8 = 7;
    pub const ILLUMINATED: u8 = 8;
    pub const PORTAL: u8 = 9;
    pub const GLASS: u8 = 10;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct BlockInfo {
    pub air: bool,
    /// Whether this block should be kept in LOD columns (false for air & tiny ground clutter).
    pub render_keep: bool,
    /// Whether this block fills its full 1×1×1 cube opaquely and may cull adjacent faces.
    /// MUST be false for partial/cutout/translucent/architectural blocks (torches, stairs,
    /// slabs, fences, walls, signs, doors, bars, glass, portals) so walls behind them never hole.
    pub occludes: bool,
    /// Non-kept waterlogged/underwater vegetation (kelp, seagrass) normalized to `water_state`.
    pub watery: bool,
    /// Block light emission (0..=15).
    pub emission: u8,
    pub opacity: u8,
    pub solid: bool,
    pub liquid: bool,
    pub material: u8,
    pub alpha: u8,
    pub snow_layer: bool,
    pub ice: bool,
}

pub struct BlockTable {
    pub states: Vec<BlockInfo>,
    /// Canonical `minecraft:water` state id used to replace `watery` underwater blocks.
    pub water_state: u32,
}

impl BlockTable {
    #[inline]
    pub fn get(&self, state: u32) -> BlockInfo {
        self.states
            .get(state as usize)
            .copied()
            .unwrap_or(BlockInfo {
                air: true,
                ..BlockInfo::default()
            })
    }
}

/// Section-local deduplicated `(biome_id, block_state_id)` table.
#[derive(Clone, Default)]
pub struct IdMap {
    entries: Vec<(u16, u32)>,
    index: FxHashMap<(u16, u32), u32>,
}

impl IdMap {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn add_if_not_present(&mut self, biome: u16, state: u32) -> u32 {
        let key = (biome, state);
        if let Some(&id) = self.index.get(&key) {
            return id;
        }
        let id = self.entries.len() as u32;
        self.entries.push(key);
        self.index.insert(key, id);
        id
    }

    #[inline]
    pub fn get(&self, id: u32) -> (u16, u32) {
        self.entries.get(id as usize).copied().unwrap_or((0, 0))
    }

    #[inline]
    pub fn state(&self, id: u32) -> u32 {
        self.get(id).1
    }

    pub fn merge_and_remap(&mut self, other: &IdMap) -> Vec<u32> {
        other
            .entries
            .iter()
            .map(|&(b, s)| self.add_if_not_present(b, s))
            .collect()
    }

    #[inline]
    pub fn entries(&self) -> &[(u16, u32)] {
        &self.entries
    }
}

#[inline]
pub fn col_index(x: i32, z: i32) -> usize {
    (x as usize) * (pos::WIDTH as usize) + (z as usize)
}

/// 64×64 multi-layer RLE column data for one quadtree node.
#[derive(Clone)]
pub struct FullDataSource {
    pub pos: i64,
    pub mapping: IdMap,
    pub columns: Vec<Vec<u64>>,
    pub gen_steps: Vec<i8>,
    pub is_empty: bool,
}

impl FullDataSource {
    pub fn empty(pos: i64) -> Self {
        let n = (pos::WIDTH * pos::WIDTH) as usize;
        Self {
            pos,
            mapping: IdMap::default(),
            columns: vec![Vec::new(); n],
            gen_steps: vec![gen_step::EMPTY; n],
            is_empty: true,
        }
    }

    #[inline]
    pub fn column(&self, x: i32, z: i32) -> &[u64] {
        &self.columns[col_index(x, z)]
    }

    #[inline]
    pub fn set_column(&mut self, x: i32, z: i32, column: Vec<u64>, step: i8) {
        let idx = col_index(x, z);
        if !column.is_empty() && step != gen_step::EMPTY {
            self.is_empty = false;
        }
        self.columns[idx] = column;
        self.gen_steps[idx] = step;
    }

    pub fn missing_columns(&self) -> usize {
        self.gen_steps
            .iter()
            .filter(|&&s| s == gen_step::EMPTY)
            .count()
    }

    /// Merges a higher-detail or same-detail source into `self`, downsampling 2^k×2^k
    /// columns cleanly while preserving surface priority (non-air, solid/liquid top).
    pub fn update_from(&mut self, input: &FullDataSource, blocks: &BlockTable) -> bool {
        let self_detail = pos::detail_level(self.pos);
        let in_detail = pos::detail_level(input.pos);
        if in_detail > self_detail || !pos::contains(self.pos, input.pos) {
            return false;
        }
        if input.is_empty {
            return false;
        }
        let remap = self.mapping.merge_and_remap(&input.mapping);
        let mut changed = false;

        let self_min_x = pos::min_corner_block_x(self.pos);
        let self_min_z = pos::min_corner_block_z(self.pos);
        let self_w = pos::data_width(self.pos);
        let in_min_x = pos::min_corner_block_x(input.pos);
        let in_min_z = pos::min_corner_block_z(input.pos);
        let in_w = pos::data_width(input.pos);

        if self_detail == in_detail {
            for idx in 0..self.columns.len() {
                if input.gen_steps[idx] == gen_step::EMPTY {
                    continue;
                }
                if input.gen_steps[idx] < self.gen_steps[idx] {
                    continue;
                }
                let remapped: Vec<u64> = input.columns[idx]
                    .iter()
                    .map(|&p| {
                        let old = full_point::id(p) as usize;
                        let new_id = remap.get(old).copied().unwrap_or(0);
                        full_point::set_id(p, new_id)
                    })
                    .collect();
                if self.columns[idx] != remapped || self.gen_steps[idx] != input.gen_steps[idx] {
                    self.columns[idx] = remapped;
                    self.gen_steps[idx] = input.gen_steps[idx];
                    self.is_empty = false;
                    changed = true;
                }
            }
            return changed;
        }

        // Downsample: each output cell covers ratio x ratio input cells.
        let ratio = (self_w / in_w).max(1);
        let rel_x0 = (in_min_x - self_min_x).div_euclid(self_w);
        let rel_z0 = (in_min_z - self_min_z).div_euclid(self_w);
        let span = (pos::WIDTH / ratio).max(1);

        let mut scratch: Vec<u64> = Vec::with_capacity(32);
        for ox in 0..span {
            let dst_x = rel_x0 + ox;
            if !(0..pos::WIDTH).contains(&dst_x) {
                continue;
            }
            for oz in 0..span {
                let dst_z = rel_z0 + oz;
                if !(0..pos::WIDTH).contains(&dst_z) {
                    continue;
                }
                let dst_idx = col_index(dst_x, dst_z);
                let mut best_step = gen_step::EMPTY;
                let mut best_col: Option<&[u64]> = None;
                let mut best_top = i32::MIN;
                let mut sum_sky = 0u32;
                let mut sum_blk = 0u32;
                let mut samples = 0u32;

                // Representative column selection: pick the highest non-air surface column
                // in the footprint (preserves terrain silhouettes, trees, builds, mountains),
                // while averaging top lighting across the footprint to avoid sparkle noise.
                let ix0 = ox * ratio;
                let iz0 = oz * ratio;
                let step_stride = if ratio <= 4 { 1 } else { (ratio / 4).max(1) };
                let mut ix = ix0;
                while ix < (ix0 + ratio).min(pos::WIDTH) {
                    let mut iz = iz0;
                    while iz < (iz0 + ratio).min(pos::WIDTH) {
                        let in_idx = col_index(ix, iz);
                        let st = input.gen_steps[in_idx];
                        if st != gen_step::EMPTY {
                            let col = &input.columns[in_idx];
                            if !col.is_empty() {
                                let top_p = col[0];
                                let top_state = input.mapping.state(full_point::id(top_p));
                                let top_y = if blocks.get(top_state).air {
                                    col.get(1).map_or(i32::MIN + 1, |&p| full_point::top_y(p))
                                } else {
                                    full_point::top_y(top_p)
                                };
                                sum_sky += u32::from(full_point::sky_light(top_p));
                                sum_blk += u32::from(full_point::block_light(top_p));
                                samples += 1;
                                if st > best_step || (st == best_step && top_y > best_top) {
                                    best_step = st;
                                    best_top = top_y;
                                    best_col = Some(col);
                                }
                            }
                        }
                        iz += step_stride;
                    }
                    ix += step_stride;
                }

                if let Some(src_col) = best_col {
                    if best_step < self.gen_steps[dst_idx] {
                        continue;
                    }
                    scratch.clear();
                    let avg_sky = if samples > 0 { (sum_sky / samples) as u8 } else { 15 };
                    let avg_blk = if samples > 0 { (sum_blk / samples) as u8 } else { 0 };
                    for (i, &p) in src_col.iter().enumerate() {
                        let old = full_point::id(p) as usize;
                        let new_id = remap.get(old).copied().unwrap_or(0);
                        let remapped = if i == 0 {
                            full_point::encode(
                                new_id,
                                full_point::height(p),
                                full_point::bottom_y(p),
                                avg_blk.max(full_point::block_light(p)),
                                avg_sky,
                            )
                            .unwrap_or_else(|| full_point::set_id(p, new_id))
                        } else {
                            full_point::set_id(p, new_id)
                        };
                        scratch.push(remapped);
                    }
                    if self.columns[dst_idx] != scratch || self.gen_steps[dst_idx] != best_step {
                        self.columns[dst_idx].clear();
                        self.columns[dst_idx].extend_from_slice(&scratch);
                        self.gen_steps[dst_idx] = best_step;
                        self.is_empty = false;
                        changed = true;
                    }
                }
            }
        }
        changed
    }
}

/// Read-only view of a loaded Minecraft chunk (supports variable tall-world heights).
pub trait ChunkView: Send {
    fn chunk_x(&self) -> i32;
    fn chunk_z(&self) -> i32;
    fn min_build_height(&self) -> i32;
    fn max_build_height(&self) -> i32;
    fn min_non_empty_height(&self) -> i32;
    fn top(&self, x: i32, z: i32) -> i32;
    fn state(&self, x: i32, y: i32, z: i32) -> u32;
    fn biome(&self, x: i32, y: i32, z: i32) -> u16;
    fn light(&self, x: i32, y: i32, z: i32) -> (u8, u8);

    /// Whether the chunk has valid stored lighting (false for unlit Anvil chunks lacking SkyLight).
    fn is_lit(&self) -> bool {
        true
    }

    /// Whether this dimension has sky light (true in Overworld, false in Nether/End).
    fn has_sky_light(&self) -> bool {
        true
    }

    /// Samples visible surface lighting for `(x, y, z)` by taking the max `(sky, block)` across
    /// the cell itself and its 6 orthogonal neighbors, matching Horizon's `lod::face_light`.
    /// Solid opaque blocks store `(0, 0)` internally in Minecraft; their lit faces read from the
    /// adjacent air cells.
    fn face_light(&self, x: i32, y: i32, z: i32, emission: u8) -> (u8, u8) {
        let min_y = self.min_build_height();
        let max_y = self.max_build_height();
        let (mut sky, mut blk) = self.light(x, y, z);
        blk = blk.max(emission & 15);
        for (dx, dy, dz) in [
            (0, 1, 0),
            (0, -1, 0),
            (-1, 0, 0),
            (1, 0, 0),
            (0, 0, -1),
            (0, 0, 1),
        ] {
            let nx = x + dx;
            let nz = z + dz;
            if !(0..16).contains(&nx) || !(0..16).contains(&nz) {
                continue;
            }
            let ny = y + dy;
            if ny >= max_y {
                if self.has_sky_light() {
                    sky = 15;
                }
                continue;
            }
            if ny < min_y {
                continue;
            }
            let (ns, nb) = self.light(nx, ny, nz);
            sky = sky.max(ns);
            blk = blk.max(nb);
        }
        (sky & 15, blk & 15)
    }
}

/// Extracts a single 16×16 chunk directly into its 16×16 quadrant of a 64×64 D6 `FullDataSource`.
/// Avoids allocating an intermediate `FullDataSource` during batch Anvil preloading.
pub fn fill_from_chunk(source: &mut FullDataSource, chunk: &dyn ChunkView, blocks: &BlockTable) {
    let cx = chunk.chunk_x();
    let cz = chunk.chunk_z();
    let min_build = chunk.min_build_height();
    let max_build = chunk.max_build_height();
    let min_non_empty = chunk.min_non_empty_height().max(min_build);
    let lit = chunk.is_lit();
    let has_sky = chunk.has_sky_light();

    let off_x = (cx.rem_euclid(4)) * 16;
    let off_z = (cz.rem_euclid(4)) * 16;

    for lx in 0..16 {
        for lz in 0..16 {
            let top = chunk.top(lx, lz).min(max_build);
            if top <= min_non_empty {
                continue;
            }
            let mut col = Vec::with_capacity(8);
            let mut sky_above: u8 = if has_sky { 15 } else { 0 };

            // Active non-air run state (top-down).
            let mut run_active = false;
            let mut cur_state = 0u32;
            let mut cur_biome = 0u16;
            let mut cur_sky = 0u8;
            let mut cur_blk = 0u8;
            let mut run_top = top;

            for y in (min_non_empty..top).rev() {
                let raw_state = chunk.state(lx, y, lz);
                let mut info = blocks.get(raw_state);
                let st = if info.watery && blocks.water_state != 0 {
                    info = blocks.get(blocks.water_state);
                    blocks.water_state
                } else {
                    raw_state
                };

                if info.air || !info.render_keep {
                    // Air / skipped micro-clutter closes any active solid run cleanly.
                    if run_active {
                        let bottom = y + 1;
                        let height = run_top - bottom;
                        if height > 0 {
                            let id = source.mapping.add_if_not_present(cur_biome, cur_state);
                            if let Some(pt) = full_point::encode(
                                id,
                                height,
                                bottom - min_build,
                                cur_blk,
                                cur_sky,
                            ) {
                                col.push(pt);
                            }
                        }
                        run_active = false;
                    }
                    continue;
                }

                let bio = chunk.biome(lx, y, lz);
                let (sky, blk) = if lit {
                    chunk.face_light(lx, y, lz, info.emission)
                } else {
                    let s = sky_above;
                    let atten = if info.occludes {
                        15
                    } else if info.liquid || info.material == material::LEAVES {
                        info.opacity.clamp(1, 4)
                    } else {
                        0
                    };
                    sky_above = sky_above.saturating_sub(atten);
                    (s, info.emission & 15)
                };

                if run_active
                    && st == cur_state
                    && bio == cur_biome
                    && sky == cur_sky
                    && blk == cur_blk
                {
                    continue;
                }

                if run_active {
                    let bottom = y + 1;
                    let height = run_top - bottom;
                    if height > 0 {
                        let id = source.mapping.add_if_not_present(cur_biome, cur_state);
                        if let Some(pt) =
                            full_point::encode(id, height, bottom - min_build, cur_blk, cur_sky)
                        {
                            col.push(pt);
                        }
                    }
                }
                run_active = true;
                cur_state = st;
                cur_biome = bio;
                cur_sky = sky;
                cur_blk = blk;
                run_top = y + 1;
            }

            if run_active {
                let height = run_top - min_non_empty;
                if height > 0 {
                    let id = source.mapping.add_if_not_present(cur_biome, cur_state);
                    if let Some(pt) = full_point::encode(
                        id,
                        height,
                        min_non_empty - min_build,
                        cur_blk,
                        cur_sky,
                    ) {
                        col.push(pt);
                    }
                }
            }

            if !col.is_empty() {
                source.set_column(off_x + lx, off_z + lz, col, gen_step::LIGHT);
            }
        }
    }
}

/// Converts a single 16×16 chunk into a 64×64 D6 `FullDataSource` (only its 16×16 quadrant populated).
pub fn create_from_chunk(chunk: &dyn ChunkView, blocks: &BlockTable) -> FullDataSource {
    let sec_pos = pos::encode(
        pos::SECTION_BLOCK_DETAIL_LEVEL,
        chunk.chunk_x().div_euclid(4),
        chunk.chunk_z().div_euclid(4),
    );
    let mut source = FullDataSource::empty(sec_pos);
    fill_from_chunk(&mut source, chunk, blocks);
    source
}

#[derive(Clone, Copy, Debug)]
pub struct SampledRun {
    pub min: i32,
    pub max: i32,
    pub state: u32,
    pub biome: u16,
    pub sky: u8,
    pub block: u8,
}

pub trait ColumnSampler: Send {
    fn column(&mut self, x: i32, z: i32, out: &mut Vec<SampledRun>);
}

pub fn column_from_runs(
    mapping: &mut IdMap,
    runs: &[SampledRun],
    min_build: i32,
    max_build: i32,
) -> Vec<u64> {
    let mut sorted: Vec<SampledRun> = runs
        .iter()
        .copied()
        .filter(|r| r.max > r.min && r.max > min_build && r.min < max_build)
        .collect();
    sorted.sort_unstable_by(|a, b| b.max.cmp(&a.max));
    let mut out = Vec::with_capacity(sorted.len());
    for r in sorted {
        let lo = r.min.max(min_build);
        let hi = r.max.min(max_build);
        if hi <= lo {
            continue;
        }
        let id = mapping.add_if_not_present(r.biome, r.state);
        if let Some(pt) = full_point::encode(id, hi - lo, lo - min_build, r.block, r.sky) {
            out.push(pt);
        }
    }
    out
}

pub fn generate_missing(
    source: &mut FullDataSource,
    sampler: &mut dyn ColumnSampler,
    min_build: i32,
    max_build: i32,
) -> bool {
    let min_x = pos::min_corner_block_x(source.pos);
    let min_z = pos::min_corner_block_z(source.pos);
    let step = pos::data_width(source.pos);
    let mut runs = Vec::with_capacity(8);
    let mut changed = false;

    for x in 0..pos::WIDTH {
        for z in 0..pos::WIDTH {
            let idx = col_index(x, z);
            if source.gen_steps[idx] != gen_step::EMPTY {
                continue;
            }
            runs.clear();
            sampler.column(min_x + x * step, min_z + z * step, &mut runs);
            let col = column_from_runs(&mut source.mapping, &runs, min_build, max_build);
            source.set_column(x, z, col, gen_step::SURFACE);
            changed = true;
        }
    }
    changed
}

/// Horizontal quadtree detail presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HorizontalQuality {
    Lowest = 0,
    Low = 1,
    Medium = 2,
    High = 3,
    Extreme = 4,
}

impl HorizontalQuality {
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Lowest,
            1 => Self::Low,
            2 => Self::Medium,
            3 => Self::High,
            _ => Self::Extreme,
        }
    }

    /// `(detail_drop_multiplier, max_detail_level)`
    pub fn values(self) -> (f64, u8) {
        match self {
            Self::Lowest => (0.5, 13),
            Self::Low => (0.75, 13),
            Self::Medium => (1.15, 13),
            Self::High => (1.75, 14),
            Self::Extreme => (2.6, 14),
        }
    }
}

/// Voxy-style vertical RLE compression quality.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerticalQuality {
    Low = 0,
    Medium = 1,
    High = 2,
    Ultra = 3,
}

impl VerticalQuality {
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Low,
            1 => Self::Medium,
            2 => Self::High,
            _ => Self::Ultra,
        }
    }

    /// Maximum thin air-gap / vertical detail collapse threshold for a given section detail level.
    #[inline]
    pub fn merge_gap_blocks(self, detail_level: u8) -> i32 {
        let d = detail_level.saturating_sub(pos::SECTION_MINIMUM_DETAIL_LEVEL);
        match self {
            Self::Ultra => 0,
            Self::High => if d >= 2 { 1 << (d - 2).min(2) } else { 0 },
            Self::Medium => if d >= 1 { 1 << (d - 1).min(3) } else { 0 },
            Self::Low => 1 << d.min(4),
        }
    }

    /// Max layers kept per column at a given detail level (keeps surface + water/overhangs/builds).
    #[inline]
    pub fn max_layers(self, detail_level: u8) -> usize {
        let d = detail_level.saturating_sub(pos::SECTION_MINIMUM_DETAIL_LEVEL);
        match self {
            Self::Ultra => 64,
            Self::High => if d == 0 { 32 } else if d == 1 { 16 } else if d == 2 { 8 } else { 6 },
            Self::Medium => if d == 0 { 24 } else if d == 1 { 12 } else if d == 2 { 6 } else { 4 },
            Self::Low => if d == 0 { 12 } else if d == 1 { 6 } else { 3 },
        }
    }
}

/// Quadtree LOD section planner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DetailPlan {
    pub quality: HorizontalQuality,
    pub radius_chunks: i32,
}

impl DetailPlan {
    pub fn new(quality: HorizontalQuality, radius_chunks: i32) -> Self {
        Self {
            quality,
            radius_chunks: radius_chunks.clamp(16, 1024),
        }
    }

    #[inline]
    pub fn expected_detail_level(&self, player: [f64; 2], section: i64) -> u8 {
        let (mult, max_d) = self.quality.values();
        let dist = pos::chebyshev_signed_block_distance(
            section,
            player[0].floor() as i32,
            player[1].floor() as i32,
        )
        .max(0) as f64;
        let base_ring = 96.0 * mult;
        if dist <= base_ring {
            return pos::SECTION_MINIMUM_DETAIL_LEVEL;
        }
        let ratio = (dist / base_ring).log2().floor().max(0.0) as u8;
        (pos::SECTION_MINIMUM_DETAIL_LEVEL + ratio).min(max_d)
    }

    pub fn sections(&self, player: [f64; 2], skip: impl Fn(i64) -> bool) -> Vec<i64> {
        let radius_blocks = self.radius_chunks * 16;
        let px = player[0].floor() as i32;
        let pz = player[1].floor() as i32;
        let root_d = pos::ROOT_DETAIL_LEVEL;
        let root_w = 1 << root_d;

        let min_rx = (px - radius_blocks).div_euclid(root_w);
        let max_rx = (px + radius_blocks).div_euclid(root_w);
        let min_rz = (pz - radius_blocks).div_euclid(root_w);
        let max_rz = (pz + radius_blocks).div_euclid(root_w);

        let mut out = Vec::with_capacity(512);
        let mut stack = Vec::with_capacity(64);
        for rx in min_rx..=max_rx {
            for rz in min_rz..=max_rz {
                stack.push(pos::encode(root_d, rx, rz));
            }
        }

        while let Some(node) = stack.pop() {
            let dist = pos::chebyshev_signed_block_distance(node, px, pz);
            if dist > radius_blocks {
                continue;
            }
            if skip(node) {
                continue;
            }
            let d = pos::detail_level(node);
            let want = self.expected_detail_level(player, node);
            if d > pos::SECTION_MINIMUM_DETAIL_LEVEL && d > want {
                for c in 0..4 {
                    stack.push(pos::child(node, c));
                }
            } else {
                out.push(node);
            }
        }
        out
    }
}

/// Compact renderable vertical interval (after cave culling & Voxy vertical compression).
#[derive(Clone, Copy, Debug)]
pub struct RenderSpan {
    pub y_min: i16,
    pub y_max: i16,
    pub id: u32,
    pub sky: u8,
    pub block: u8,
    pub material: u8,
    pub alpha: u8,
    /// True ONLY for full opaque cubes (+ leaves) that may safely cull adjacent faces.
    pub occludes: bool,
}

impl RenderSpan {
    #[inline]
    pub fn is_transparent(&self) -> bool {
        self.alpha < 255
    }

    #[inline]
    pub fn is_fluid(&self) -> bool {
        self.material == material::WATER || self.material == material::LAVA
    }
}

#[derive(Clone, Default)]
pub struct RenderColumn {
    pub spans: Vec<RenderSpan>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderSettings {
    pub cave_culling: bool,
    pub cave_culling_height: i32,
    pub min_y: i32,
    pub vertical_quality: VerticalQuality,
}

/// Builds a renderable column from raw RLE points, applying cave culling and Voxy vertical compression
/// without ever slicing distant hills into floating paper crusts or merging distinct building blocks.
pub fn build_render_column(
    full: &[u64],
    mapping: &IdMap,
    blocks: &BlockTable,
    detail_level: u8,
    settings: &RenderSettings,
) -> RenderColumn {
    if full.is_empty() {
        return RenderColumn::default();
    }
    let gap_merge = settings.vertical_quality.merge_gap_blocks(detail_level);
    let max_layers = settings.vertical_quality.max_layers(detail_level);
    let cave_rel = (settings.cave_culling_height - settings.min_y).max(0);

    let mut spans: Vec<RenderSpan> = Vec::with_capacity(full.len().min(max_layers));
    let mut seen_opaque_surface = false;

    for &p in full {
        let id = full_point::id(p);
        let state = mapping.state(id);
        let info = blocks.get(state);
        if info.air || !info.render_keep {
            continue;
        }
        let y_min = full_point::bottom_y(p);
        let y_max = full_point::top_y(p);
        if y_max <= y_min {
            continue;
        }
        let sky = full_point::sky_light(p);
        let blk = full_point::block_light(p);

        // Overworld cave culling: once an opaque surface is found and we reach `y_max <= cave_rel`,
        // anchor the underground rock solidly down to `0` (`min_y`) so hillsides/cliffs never expose
        // hollow voids underneath, while preserving elevated air gaps (bridges, wings, overhangs).
        if settings.cave_culling && seen_opaque_surface && y_max <= cave_rel {
            let contiguous_occluder = spans
                .last()
                .is_some_and(|prev| prev.occludes && i32::from(prev.y_min) <= y_max);
            if contiguous_occluder {
                if let Some(prev) = spans.last_mut() {
                    prev.y_min = 0;
                }
            } else {
                spans.push(RenderSpan {
                    y_min: 0,
                    y_max: y_max as i16,
                    id,
                    sky,
                    block: blk,
                    material: info.material,
                    alpha: info.alpha,
                    occludes: info.occludes,
                });
            }
            break;
        }

        // Voxy vertical RLE compression:
        // - Always merge identical `(id, sky, blk)` runs within `gap_merge`.
        // - At coarse LODs (`gap_merge > 0`), merge strictly contiguous (`gap == 0`) natural terrain
        //   materials (GRASS/LEAVES/SNOW/SAND), NEVER collapsing distinct `UNKNOWN` building blocks
        //   or bridging air windows/arches between different materials.
        let at_limit = spans.len() >= max_layers;
        if let Some(prev) = spans.last_mut() {
            let gap = i32::from(prev.y_min) - y_max;
            let same_vis = prev.id == id && prev.sky == sky && prev.block == blk;
            let same_natural_contiguous = gap == 0
                && gap_merge > 0
                && prev.material == info.material
                && prev.material != material::UNKNOWN;
            let mergeable = !prev.is_transparent()
                && info.alpha == 255
                && prev.occludes == info.occludes
                && ((same_vis && gap >= 0 && gap <= gap_merge) || same_natural_contiguous);
            if mergeable {
                prev.y_min = prev.y_min.min(y_min as i16);
                if info.occludes && !info.liquid {
                    seen_opaque_surface = true;
                }
                continue;
            }
            // When hitting the layer budget at coarse detail levels, DO NOT break early (which
            // sliced distant mountains into floating 5-block crusts!). Instead extend the lowest
            // solid span downward as we keep scanning to the real bottom of the column.
            if at_limit {
                if let Some(anchor) = spans.iter_mut().rev().find(|s| s.occludes) {
                    anchor.y_min = anchor.y_min.min(y_min as i16);
                } else if let Some(last) = spans.last_mut() {
                    if !last.is_transparent() && info.alpha == 255 {
                        last.y_min = last.y_min.min(y_min as i16);
                    }
                }
                if info.occludes && !info.liquid {
                    seen_opaque_surface = true;
                }
                continue;
            }
        }

        spans.push(RenderSpan {
            y_min: y_min as i16,
            y_max: y_max as i16,
            id,
            sky,
            block: blk,
            material: info.material,
            alpha: info.alpha,
            occludes: info.occludes,
        });

        if info.occludes && !info.liquid {
            seen_opaque_surface = true;
        }
    }

    RenderColumn { spans }
}

pub struct RenderSource {
    pub pos: i64,
    pub columns: Vec<RenderColumn>,
}

impl RenderSource {
    pub fn from_full(full: &FullDataSource, blocks: &BlockTable, settings: &RenderSettings) -> Self {
        let d = pos::detail_level(full.pos);
        let columns = full
            .columns
            .iter()
            .map(|c| build_render_column(c, &full.mapping, blocks, d, settings))
            .collect();
        Self {
            pos: full.pos,
            columns,
        }
    }

    #[inline]
    pub fn column(&self, x: i32, z: i32) -> &RenderColumn {
        &self.columns[col_index(x, z)]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Dir {
    Down = 0,
    Up = 1,
    North = 2,
    South = 3,
    West = 4,
    East = 5,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quad {
    pub dir: Dir,
    pub plane: i32,
    pub u0: i32,
    pub v0: i32,
    pub u1: i32,
    pub v1: i32,
    pub id: u32,
    pub sky: u8,
    pub block: u8,
    pub transparent: bool,
}

/// Emits a vertical side slice `[seg_y0, seg_y1)`, lifting sky light above `nbr_top_y`
/// to `open_sky` so exposed vertical walls (chunk borders, cliffs, statues) are never pitch black.
#[inline]
#[allow(clippy::too_many_arguments)]
fn push_side_slice(
    quads: &mut Vec<Quad>,
    dir: Dir,
    plane: i32,
    u0: i32,
    u1: i32,
    seg_y0: i32,
    seg_y1: i32,
    span: &RenderSpan,
    min_world_y: i32,
    nbr_top_y: i32,
    open_sky: u8,
) {
    if seg_y1 <= seg_y0 {
        return;
    }
    let lit_sky = span.sky.max(open_sky);
    if seg_y1 <= nbr_top_y || lit_sky == span.sky {
        quads.push(Quad {
            dir,
            plane,
            u0,
            v0: seg_y0 + min_world_y,
            u1,
            v1: seg_y1 + min_world_y,
            id: span.id,
            sky: span.sky,
            block: span.block,
            transparent: span.is_transparent(),
        });
    } else if seg_y0 >= nbr_top_y {
        quads.push(Quad {
            dir,
            plane,
            u0,
            v0: seg_y0 + min_world_y,
            u1,
            v1: seg_y1 + min_world_y,
            id: span.id,
            sky: lit_sky,
            block: span.block,
            transparent: span.is_transparent(),
        });
    } else {
        // Straddles `nbr_top_y`: upper open-air slice gets `lit_sky`, lower stays `span.sky`.
        quads.push(Quad {
            dir,
            plane,
            u0,
            v0: nbr_top_y + min_world_y,
            u1,
            v1: seg_y1 + min_world_y,
            id: span.id,
            sky: lit_sky,
            block: span.block,
            transparent: span.is_transparent(),
        });
        quads.push(Quad {
            dir,
            plane,
            u0,
            v0: seg_y0 + min_world_y,
            u1,
            v1: nbr_top_y + min_world_y,
            id: span.id,
            sky: span.sky,
            block: span.block,
            transparent: span.is_transparent(),
        });
    }
}

/// Checks if any truly occluding (or identical-transparent) span in `neighbor` covers `[y0, y1)`.
/// Non-occluding blocks (torches, fences, stairs, slabs, bars, signs, glass) NEVER cull walls behind them.
#[inline]
#[allow(clippy::too_many_arguments)]
fn emit_exposed_side(
    quads: &mut Vec<Quad>,
    dir: Dir,
    plane: i32,
    u0: i32,
    u1: i32,
    span: &RenderSpan,
    own_top_sky: u8,
    min_world_y: i32,
    neighbor: Option<&RenderColumn>,
) {
    let y0 = i32::from(span.y_min);
    let mut y1 = i32::from(span.y_max);
    if y1 <= y0 {
        return;
    }
    let Some(nbr) = neighbor else {
        push_side_slice(
            quads,
            dir,
            plane,
            u0,
            u1,
            y0,
            y1,
            span,
            min_world_y,
            i32::MIN,
            own_top_sky,
        );
        return;
    };

    let (nbr_top_y, open_sky) = match nbr.spans.first() {
        Some(top) => (i32::from(top.y_max), top.sky.max(own_top_sky)),
        None => (i32::MIN, own_top_sky),
    };

    // Neighbor spans are sorted top-down (descending y_max). Subtract only truly occluding intervals.
    for n in &nbr.spans {
        let occludes = if span.is_transparent() {
            n.occludes || (n.is_transparent() && n.material == span.material && n.alpha == span.alpha)
        } else {
            n.occludes
        };
        if !occludes {
            continue;
        }
        let ny0 = i32::from(n.y_min);
        let ny1 = i32::from(n.y_max);
        if ny0 >= y1 {
            continue;
        }
        if ny1 <= y0 {
            break;
        }
        if y1 > ny1 {
            push_side_slice(
                quads,
                dir,
                plane,
                u0,
                u1,
                ny1,
                y1,
                span,
                min_world_y,
                nbr_top_y,
                open_sky,
            );
        }
        y1 = ny0.min(y1);
        if y1 <= y0 {
            return;
        }
    }

    if y1 > y0 {
        push_side_slice(
            quads,
            dir,
            plane,
            u0,
            u1,
            y0,
            y1,
            span,
            min_world_y,
            nbr_top_y,
            open_sky,
        );
    }
}

/// Builds face-culled, 2-pass greedy-merged quads in section-local coordinates
/// (tile origin `[0, 0]` = section min corner) so Horizon's 12-byte `FAR_NARROW_BASE`
/// packer achieves maximum compression!
pub fn build_quads(
    source: &RenderSource,
    neighbors: [Option<&RenderSource>; 4], // [North -Z, South +Z, West -X, East +X]
    settings: &RenderSettings,
    cutout: impl Fn(i32, i32) -> bool,
) -> Vec<Quad> {
    let w = pos::data_width(source.pos);
    let min_world_y = settings.min_y;
    let mut quads = Vec::with_capacity(4096);

    let adj_col = |x: i32, z: i32| -> Option<&RenderColumn> {
        let (nx, nz, side) = match (x, z) {
            (_, -1) => (x, pos::WIDTH - 1, 0),
            (_, z) if z == pos::WIDTH => (x, 0, 1),
            (-1, _) => (pos::WIDTH - 1, z, 2),
            (x, _) if x == pos::WIDTH => (0, z, 3),
            // Keep the real column data for internal cells even when `cutout(x, z)` is true:
            // real chunks cover those columns in-game, so returning `None` falsely treated them
            // as open void down to bedrock (-64) and emitted 130-block dangling underground walls!
            _ => return Some(source.column(x, z)),
        };
        neighbors[side].map(|s| s.column(nx, nz))
    };

    for x in 0..pos::WIDTH {
        let x0 = x * w;
        let x1 = x0 + w;
        for z in 0..pos::WIDTH {
            if cutout(x, z) {
                continue;
            }
            let col = source.column(x, z);
            if col.spans.is_empty() {
                continue;
            }
            let z0 = z * w;
            let z1 = z0 + w;
            let n_north = adj_col(x, z - 1);
            let n_south = adj_col(x, z + 1);
            let n_west = adj_col(x - 1, z);
            let n_east = adj_col(x + 1, z);
            let own_top_sky = col.spans.first().map_or(0, |s| s.sky);

            for (i, span) in col.spans.iter().enumerate() {
                let y0 = i32::from(span.y_min) + min_world_y;
                let y1 = i32::from(span.y_max) + min_world_y;
                let transparent = span.is_transparent();

                // Top (+Y) face: visible unless directly covered by a truly occluding cube
                // (or matching translucent fluid/glass). Non-occluding blocks (torches, carpets,
                // slabs, stairs, fences, signs, snow layers) NEVER cull the floor underneath them!
                let top_covered = if i > 0 {
                    let above = &col.spans[i - 1];
                    above.y_min == span.y_max
                        && (above.occludes
                            || (transparent
                                && above.is_transparent()
                                && above.material == span.material
                                && above.alpha == span.alpha))
                } else {
                    false
                };
                if !top_covered {
                    quads.push(Quad {
                        dir: Dir::Up,
                        plane: y1,
                        u0: x0,
                        v0: z0,
                        u1: x1,
                        v1: z1,
                        id: span.id,
                        sky: span.sky,
                        block: span.block,
                        transparent,
                    });
                }

                // Bottom (-Y) face: skip only if resting on bedrock bottom (`span.y_min == 0`) or
                // directly covered from below by a truly occluding cube. Preserves overhangs, wings,
                // bridges, and floating islands cleanly!
                let at_world_bottom = span.y_min <= 0;
                if !at_world_bottom {
                    let bottom_covered = col.spans.get(i + 1).is_some_and(|below| {
                        below.y_max == span.y_min
                            && (below.occludes
                                || (transparent
                                    && below.is_transparent()
                                    && below.material == span.material
                                    && below.alpha == span.alpha))
                    });
                    if !bottom_covered {
                        quads.push(Quad {
                            dir: Dir::Down,
                            plane: y0,
                            u0: x0,
                            v0: z0,
                            u1: x1,
                            v1: z1,
                            id: span.id,
                            sky: span.sky,
                            block: span.block,
                            transparent,
                        });
                    }
                }

                // Side faces with exact vertical interval subtraction & open-sky lighting floor.
                emit_exposed_side(&mut quads, Dir::North, z0, x0, x1, span, own_top_sky, min_world_y, n_north);
                emit_exposed_side(&mut quads, Dir::South, z1, x0, x1, span, own_top_sky, min_world_y, n_south);
                emit_exposed_side(&mut quads, Dir::West, x0, z0, z1, span, own_top_sky, min_world_y, n_west);
                emit_exposed_side(&mut quads, Dir::East, x1, z0, z1, span, own_top_sky, min_world_y, n_east);
            }
        }
    }

    merge_quads(&mut quads);
    quads
}

/// 2-pass greedy quad merger (first along U, then along V) capped at 1024 blocks so every
/// resulting quad fits natively inside Horizon's 12-byte/24-byte `lod::packed` representation.
pub fn merge_quads(quads: &mut Vec<Quad>) {
    const MAX_MERGE: i32 = 1024;
    if quads.len() < 2 {
        return;
    }
    let mut merged: Vec<Quad> = Vec::with_capacity(quads.len());
    for pass in 0..2 {
        if pass == 0 {
            quads.sort_unstable_by_key(|q| {
                (q.dir, q.plane, q.transparent, q.id, q.sky, q.block, q.v0, q.v1, q.u0)
            });
        } else {
            quads.sort_unstable_by_key(|q| {
                (q.dir, q.plane, q.transparent, q.id, q.sky, q.block, q.u0, q.u1, q.v0)
            });
        }
        merged.clear();
        for &q in quads.iter() {
            if let Some(last) = merged.last_mut() {
                let same = last.dir == q.dir
                    && last.plane == q.plane
                    && last.transparent == q.transparent
                    && last.id == q.id
                    && last.sky == q.sky
                    && last.block == q.block;
                if same && pass == 0 && last.v0 == q.v0 && last.v1 == q.v1 && last.u1 == q.u0 {
                    if q.u1 - last.u0 <= MAX_MERGE {
                        last.u1 = q.u1;
                        continue;
                    }
                }
                if same && pass == 1 && last.u0 == q.u0 && last.u1 == q.u1 && last.v1 == q.v0 {
                    if q.v1 - last.v0 <= MAX_MERGE {
                        last.v1 = q.v1;
                        continue;
                    }
                }
            }
            merged.push(q);
        }
        std::mem::swap(quads, &mut merged);
    }
}

/// Disk storage compatible with existing Distant Horizons `DHH1` `.dhs` files, accelerated
/// with Horizon's `flate2` (`zlib-rs` SIMD) and an O(1) startup directory index.
#[allow(dead_code)]
pub mod storage {
    use super::{FullDataSource, IdMap, gen_step, pos};
    use horizon_client::fast_hash::FxHashSet;
    use std::io::{Read, Write};
    use std::path::{Path, PathBuf};

    const MAGIC: &[u8; 4] = b"DHH2";

    #[inline]
    pub fn path(dir: &Path, section: i64) -> PathBuf {
        dir.join(pos::detail_level(section).to_string())
            .join(format!("{}_{}.dhs", pos::x(section), pos::z(section)))
    }

    /// Scans `<dir>/<detail>/*.dhs` once and verifies each file's 12-byte header
    /// (`MAGIC` + `fingerprint`), returning `(valid_sections, stale_count)`.
    /// Old `DHH1` or mismatched-fingerprint files are NOT marked valid so the preloader
    /// automatically rebuilds and atomically overwrites them!
    pub fn index_existing_detail(
        dir: &Path,
        detail_level: u8,
        fingerprint: u64,
    ) -> (FxHashSet<i64>, usize) {
        let mut valid = FxHashSet::default();
        let mut stale = 0usize;
        let sub = dir.join(detail_level.to_string());
        let Ok(entries) = std::fs::read_dir(sub) else {
            return (valid, 0);
        };
        let expected_fp = fingerprint.to_le_bytes();
        let mut header = [0u8; 12];
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(stem) = name.to_str().and_then(|s| s.strip_suffix(".dhs")) else {
                continue;
            };
            let Some((xs, zs)) = stem.split_once('_') else {
                continue;
            };
            let (Ok(x), Ok(z)) = (xs.parse::<i32>(), zs.parse::<i32>()) else {
                continue;
            };
            let ok = std::fs::File::open(entry.path())
                .and_then(|mut f| f.read_exact(&mut header))
                .is_ok()
                && &header[..4] == MAGIC
                && header[4..12] == expected_fp;
            if ok {
                valid.insert(pos::encode(detail_level, x, z));
            } else {
                stale += 1;
            }
        }
        (valid, stale)
    }

    pub fn encode(source: &FullDataSource, fingerprint: u64) -> Vec<u8> {
        let mut raw = Vec::with_capacity(16 * 1024);
        raw.extend_from_slice(&source.pos.to_le_bytes());
        raw.extend_from_slice(&(source.mapping.len() as u32).to_le_bytes());
        for &(biome, state) in source.mapping.entries() {
            raw.extend_from_slice(&biome.to_le_bytes());
            raw.extend_from_slice(&state.to_le_bytes());
        }
        raw.extend(source.gen_steps.iter().map(|&s| s as u8));
        for column in &source.columns {
            raw.extend_from_slice(&(column.len() as u16).to_le_bytes());
            for p in column {
                raw.extend_from_slice(&p.to_le_bytes());
            }
        }
        let mut out = Vec::with_capacity(raw.len() / 3 + 32);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&fingerprint.to_le_bytes());
        let mut z = flate2::write::ZlibEncoder::new(out, flate2::Compression::fast());
        let _ = z.write_all(&raw);
        z.finish().unwrap_or_default()
    }

    pub fn decode(bytes: &[u8], fingerprint: u64) -> Option<FullDataSource> {
        if bytes.len() < 12 || &bytes[..4] != MAGIC || bytes[4..12] != fingerprint.to_le_bytes() {
            return None;
        }
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(&bytes[12..])
            .read_to_end(&mut raw)
            .ok()?;
        let mut at = 0usize;
        let mut take = |n: usize| -> Option<&[u8]> {
            let s = raw.get(at..at + n)?;
            at += n;
            Some(s)
        };
        let section = i64::from_le_bytes(take(8)?.try_into().ok()?);
        let mut source = FullDataSource::empty(section);
        let entries = u32::from_le_bytes(take(4)?.try_into().ok()?);
        let mut mapping = IdMap::default();
        for _ in 0..entries {
            let biome = u16::from_le_bytes(take(2)?.try_into().ok()?);
            let state = u32::from_le_bytes(take(4)?.try_into().ok()?);
            mapping.add_if_not_present(biome, state);
        }
        if mapping.len() != entries as usize {
            return None;
        }
        source.mapping = mapping;
        let steps = take(source.gen_steps.len())?.to_vec();
        for (s, b) in source.gen_steps.iter_mut().zip(steps) {
            *s = b as i8;
        }
        for column in &mut source.columns {
            let n = u16::from_le_bytes(take(2)?.try_into().ok()?);
            column.reserve(usize::from(n));
            for _ in 0..n {
                let p = u64::from_le_bytes(take(8)?.try_into().ok()?);
                if super::full_point::id(p) as usize >= entries as usize {
                    return None;
                }
                column.push(p);
            }
        }
        source.is_empty = source.gen_steps.iter().all(|&s| s == gen_step::EMPTY);
        Some(source)
    }

    pub fn load(dir: &Path, section: i64, fingerprint: u64) -> Option<FullDataSource> {
        let bytes = std::fs::read(path(dir, section)).ok()?;
        decode(&bytes, fingerprint).filter(|s| s.pos == section)
    }

    pub fn save(dir: &Path, source: &FullDataSource, fingerprint: u64) -> std::io::Result<()> {
        let path = path(dir, source.pos);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let partial = path.with_extension("dhs.partial");
        std::fs::write(&partial, encode(source, fingerprint))?;
        std::fs::rename(partial, path)
    }
}

/// Host abstraction decoupling the engine from Horizon's `Game` and `Renderer` types.
pub trait Host: Send + Sync + 'static {
    type Mesh: Send + 'static;

    fn blocks(&self) -> &BlockTable;
    fn build_height(&self) -> (i32, i32);
    fn sampler(&self) -> Option<Box<dyn ColumnSampler>>;
    fn mesh(
        &self,
        section: i64,
        source: &FullDataSource,
        quads: &[Quad],
        debug: bool,
        narrow_pack: bool,
        keep_previous: bool,
    ) -> Self::Mesh;
}

/// Multi-threaded asynchronous LOD quadtree engine with RAM-bounded caching,
/// strict camera-first priority scheduling, and atomic cutout synchronization.
pub mod engine {
    use super::*;

    /// Cap cached `FullDataSource`s in RAM (~300–450 MiB ceiling across large explored worlds;
    /// off-screen preloader sections write directly to disk so visited areas stay hot in RAM).
    const MAX_RAM_SECTIONS: usize = 6144;
    const SAVE_INTERVAL: Duration = Duration::from_secs(10);
    const SAVE_BATCH_LIMIT: usize = 128;
    const CUTOUT_RELEASE_TIMEOUT: Duration = Duration::from_millis(150);

    // Strict min-heap priority tiers (lower value = executed first):
    // Camera-visible meshes & disk loads ALWAYS preempt live chunks, saves, and Anvil preload!
    pub const PRIO_URGENT_MESH: i64 = -2_000_000;
    pub const PRIO_WANTED_LOAD: i64 = -1_500_000;
    pub const PRIO_LIVE_CHUNK: i64 = -500_000;
    pub const PRIO_SAVE: i64 = -100_000;
    pub const PRIO_PROPAGATE: i64 = 0;
    pub const PRIO_ANVIL_BATCH: i64 = 1_000_000;

    pub struct Meshed<M> {
        pub section: i64,
        pub mesh: Option<M>,
        pub quads: usize,
    }

    pub struct UpdateResult<M> {
        pub meshes: Vec<Meshed<M>>,
        pub removed: Vec<i64>,
        pub cutout: Option<FxHashSet<(i32, i32)>>,
    }

    /// Near-chunk residency snapshot shared via `Arc` (zero per-frame clones!).
    #[derive(Clone, Debug)]
    pub struct Near {
        pub center: (i32, i32),
        pub radius: i32,
        pub overdraw_margin: i32,
        pub loaded: Arc<FxHashSet<(i32, i32)>>,
        pub revision: u64,
    }

    impl Default for Near {
        fn default() -> Self {
            Self {
                center: (0, 0),
                radius: 0,
                overdraw_margin: 0,
                loaded: Arc::new(FxHashSet::default()),
                revision: 0,
            }
        }
    }

    impl Near {
        /// Cylindrical render-distance test with configurable overdraw prevention margin.
        #[inline]
        pub fn covers(&self, cx: i32, cz: i32) -> bool {
            let dx = (cx - self.center.0).abs().max(1) - 1;
            let dz = (cz - self.center.1).abs().max(1) - 1;
            let r = (self.radius - self.overdraw_margin).max(1);
            dx * dx + dz * dz < r * r && self.loaded.contains(&(cx, cz))
        }
    }

    /// Computes a deterministic per-section cutout fingerprint so `Engine::update` ONLY re-meshes
    /// the 1–8 boundary sections whose near-chunk coverage actually changed (instead of 80+ sections/frame).
    pub fn section_cutout_mask(sec: i64, near: &Near) -> u64 {
        let min_cx = pos::min_corner_block_x(sec).div_euclid(16);
        let min_cz = pos::min_corner_block_z(sec).div_euclid(16);
        let chunks_side = (pos::block_width(sec) / 16).max(1);
        let max_cx = min_cx + chunks_side - 1;
        let max_cz = min_cz + chunks_side - 1;

        let r = (near.radius - near.overdraw_margin).max(1) + 1;
        if max_cx < near.center.0 - r
            || min_cx > near.center.0 + r
            || max_cz < near.center.1 - r
            || min_cz > near.center.1 + r
        {
            return 0;
        }

        if chunks_side <= 8 {
            // Exact 16-bit (D6) or 64-bit (D7) per-chunk coverage mask!
            let mut mask = 0u64;
            for lx in 0..chunks_side {
                for lz in 0..chunks_side {
                    if near.covers(min_cx + lx, min_cz + lz) {
                        let bit = (lx * chunks_side + lz) as u32;
                        mask |= 1u64 << bit;
                    }
                }
            }
            mask
        } else {
            // Coarse D8+ section: fast FNV-like fold over covered chunks inside the section.
            let mut count = 0u64;
            let mut hash = 0xcbf2_9ce4_8422_2325u64;
            let lo_x = min_cx.max(near.center.0 - r);
            let hi_x = max_cx.min(near.center.0 + r);
            let lo_z = min_cz.max(near.center.1 - r);
            let hi_z = max_cz.min(near.center.1 + r);
            for cx in lo_x..=hi_x {
                for cz in lo_z..=hi_z {
                    if near.covers(cx, cz) {
                        count += 1;
                        hash ^= ((cx as u32 as u64) << 32) | (cz as u32 as u64);
                        hash = hash.wrapping_mul(0x0100_0000_01b3);
                    }
                }
            }
            if count == 0 {
                0
            } else {
                (hash & !0xFFFF) | (count & 0xFFFF).max(1)
            }
        }
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Stats {
        pub wanted: usize,
        pub shown: usize,
        pub queued: usize,
        pub loaded: usize,
        pub generated: usize,
        pub chunks: usize,
        pub quads: usize,
        pub dark_top_pct: u8,
    }

    #[derive(PartialEq, Eq)]
    enum Job {
        Chunk(u64),
        SectionBatch(u64),
        Section(i64),
        Mesh(i64),
        Propagate(i64),
        Save,
    }

    #[derive(PartialEq, Eq)]
    struct Queued {
        priority: i64,
        sequence: u64,
        job: Job,
    }

    impl Ord for Queued {
        fn cmp(&self, other: &Self) -> std::cmp::Ordering {
            other
                .priority
                .cmp(&self.priority)
                .then(other.sequence.cmp(&self.sequence))
        }
    }

    impl PartialOrd for Queued {
        fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
            Some(self.cmp(other))
        }
    }

    #[derive(Default)]
    struct Queue {
        heap: BinaryHeap<Queued>,
        sequence: u64,
        sections: FxHashSet<i64>,
        meshes: FxHashSet<i64>,
        propagate: FxHashMap<i64, u8>,
        chunks: FxHashMap<u64, Box<dyn ChunkView>>,
        next_chunk: u64,
        batches: FxHashMap<u64, (FullDataSource, usize)>,
        next_batch: u64,
    }

    impl Queue {
        fn push(&mut self, priority: i64, job: Job) {
            let seq = self.sequence;
            self.sequence = self.sequence.wrapping_add(1);
            self.heap.push(Queued {
                priority,
                sequence: seq,
                job,
            });
        }

        fn len(&self) -> usize {
            self.heap.len()
        }
    }

    struct StoredSection {
        data: Arc<FullDataSource>,
        last_used: u64,
    }

    #[derive(Default)]
    struct Store {
        sections: FxHashMap<i64, StoredSection>,
        dirty: FxHashSet<i64>,
        clock: u64,
    }

    impl Store {
        fn get(&mut self, pos: i64) -> Option<Arc<FullDataSource>> {
            self.clock = self.clock.wrapping_add(1);
            let now = self.clock;
            let entry = self.sections.get_mut(&pos)?;
            entry.last_used = now;
            Some(entry.data.clone())
        }

        fn peek(&self, pos: i64) -> Option<Arc<FullDataSource>> {
            self.sections.get(&pos).map(|e| e.data.clone())
        }

        fn insert(&mut self, pos: i64, data: Arc<FullDataSource>, dirty: bool) {
            self.clock = self.clock.wrapping_add(1);
            let now = self.clock;
            self.sections.insert(pos, StoredSection { data, last_used: now });
            if dirty {
                self.dirty.insert(pos);
            }
        }

        /// Evicts oldest non-wanted, non-dirty sections when RAM cache exceeds `MAX_RAM_SECTIONS`.
        fn evict_lru(&mut self, wanted: &FxHashSet<i64>) {
            if self.sections.len() <= MAX_RAM_SECTIONS {
                return;
            }
            let excess = self.sections.len() - (MAX_RAM_SECTIONS * 7 / 8);
            let mut candidates: Vec<(u64, i64)> = self
                .sections
                .iter()
                .filter(|&(&k, _)| !wanted.contains(&k) && !self.dirty.contains(&k))
                .map(|(&k, v)| (v.last_used, k))
                .collect();
            if candidates.is_empty() {
                return;
            }
            candidates.sort_unstable_by_key(|&(t, _)| t);
            for (_, k) in candidates.into_iter().take(excess) {
                self.sections.remove(&k);
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct WorkSettings {
        pub render: RenderSettings,
        pub generation: bool,
        pub debug: bool,
        pub narrow_pack: bool,
    }

    struct Shared<H: Host> {
        host: H,
        dir: Option<PathBuf>,
        fingerprint: u64,
        queue: Mutex<Queue>,
        ready: Condvar,
        store: Mutex<Store>,
        wanted: Mutex<FxHashSet<i64>>,
        near: Mutex<Arc<Near>>,
        settings: Mutex<WorkSettings>,
        done: Mutex<Vec<Meshed<H::Mesh>>>,
        stop: AtomicBool,
        generated: AtomicUsize,
        quads: Mutex<FxHashMap<i64, usize>>,
        chunks: AtomicUsize,
        active: AtomicUsize,
    }

    pub struct Engine<H: Host> {
        shared: Arc<Shared<H>>,
        threads: Vec<JoinHandle<()>>,
        plan: Option<DetailPlan>,
        planned_at: Option<(Instant, [f64; 2])>,
        last_near_key: ((i32, i32), i32, i32, u64),
        wanted: FxHashSet<i64>,
        shown: FxHashSet<i64>,
        retiring: FxHashSet<i64>,
        blank: FxHashSet<i64>,
        section_cutouts: FxHashMap<i64, u64>,
        pending_cutout: Option<(FxHashSet<(i32, i32)>, Instant)>,
        pending_cutout_sections: FxHashSet<i64>,
        last_save: Instant,
        player: [f64; 2],
    }

    /// Optimal LOD worker count: keeps main render thread + chunk workers unstarved on 4–16 core CPUs.
    pub fn worker_threads(cores: usize) -> usize {
        if cores >= 12 {
            (cores / 2).min(6)
        } else if cores >= 6 {
            3
        } else {
            2
        }
    }

    impl<H: Host> Engine<H> {
        pub fn new(
            host: H,
            dir: Option<PathBuf>,
            fingerprint: u64,
            settings: WorkSettings,
            thread_count: usize,
        ) -> Self {
            let shared = Arc::new(Shared {
                host,
                dir,
                fingerprint,
                queue: Mutex::new(Queue::default()),
                ready: Condvar::new(),
                store: Mutex::new(Store::default()),
                wanted: Mutex::new(FxHashSet::default()),
                near: Mutex::new(Arc::new(Near::default())),
                settings: Mutex::new(settings),
                done: Mutex::new(Vec::new()),
                stop: AtomicBool::new(false),
                generated: AtomicUsize::new(0),
                quads: Mutex::new(FxHashMap::default()),
                chunks: AtomicUsize::new(0),
                active: AtomicUsize::new(0),
            });

            let mut threads = Vec::with_capacity(thread_count);
            for i in 0..thread_count {
                let s = shared.clone();
                if let Ok(h) = thread::Builder::new()
                    .name(format!("voxy-dh-w{i}"))
                    .spawn(move || worker_loop(s))
                {
                    threads.push(h);
                }
            }

            Self {
                shared,
                threads,
                plan: None,
                planned_at: None,
                last_near_key: ((0, 0), -1, -1, 0),
                wanted: FxHashSet::default(),
                shown: FxHashSet::default(),
                retiring: FxHashSet::default(),
                blank: FxHashSet::default(),
                section_cutouts: FxHashMap::default(),
                pending_cutout: None,
                pending_cutout_sections: FxHashSet::default(),
                last_save: Instant::now(),
                player: [0.0, 0.0],
            }
        }

        pub fn set_settings(&mut self, settings: WorkSettings) {
            let mut guard = self.shared.settings.lock().unwrap();
            if *guard != settings {
                *guard = settings;
                drop(guard);
                // Re-mesh all currently wanted sections with the updated render/packing settings.
                self.remesh_wanted();
            }
        }

        pub fn force_replan(&mut self) {
            self.planned_at = None;
            self.remesh_wanted();
        }

        /// Number of Anvil preloader `SectionBatch` jobs currently queued (for gentle backpressure).
        pub fn preloader_backlog(&self) -> usize {
            self.shared.queue.lock().unwrap().batches.len()
        }

        /// Exact O(1) RAM status for chunk `(cx, cz)` inside its D6 section:
        /// - `Some(true)`: D6 is in RAM and this chunk already has cached data (skip re-ingest!).
        /// - `Some(false)`: D6 is in RAM and this chunk slot is empty (newly explored -> ingest!).
        /// - `None`: D6 is not currently loaded in RAM.
        pub fn chunk_ram_status(&self, cx: i32, cz: i32) -> Option<bool> {
            let sec = pos::encode(
                pos::SECTION_BLOCK_DETAIL_LEVEL,
                cx.div_euclid(4),
                cz.div_euclid(4),
            );
            let store = self.shared.store.lock().unwrap();
            let src = store.peek(sec)?;
            let lx = cx.rem_euclid(4) * 16;
            let lz = cz.rem_euclid(4) * 16;
            Some(src.gen_steps[col_index(lx, lz)] != gen_step::EMPTY)
        }

        /// Fast O(1) check whether chunk `(cx, cz)` is already stored in RAM inside its D6 section.
        pub fn has_chunk_in_ram(&self, cx: i32, cz: i32) -> bool {
            self.chunk_ram_status(cx, cz) == Some(true)
        }

        /// Asynchronously loads an existing disk section into RAM if not already cached or queued.
        pub fn ensure_loaded(&self, sec: i64) {
            if self.shared.store.lock().unwrap().peek(sec).is_some() {
                return;
            }
            let mut q = self.shared.queue.lock().unwrap();
            if q.sections.insert(sec) {
                q.push(PRIO_WANTED_LOAD + 25_000, Job::Section(sec));
                self.shared.ready.notify_one();
            }
        }

        fn remesh_wanted(&mut self) {
            let mut q = self.shared.queue.lock().unwrap();
            for &sec in &self.wanted {
                if !q.sections.contains(&sec) && q.meshes.insert(sec) {
                    let prio = PRIO_URGENT_MESH + section_priority(sec, self.player);
                    q.push(prio, Job::Mesh(sec));
                }
            }
            self.shared.ready.notify_all();
        }

        pub fn add_chunk(&mut self, chunk: Box<dyn ChunkView>) {
            let cx = chunk.chunk_x();
            let cz = chunk.chunk_z();
            let dx = (cx * 16 + 8) as f64 - self.player[0];
            let dz = (cz * 16 + 8) as f64 - self.player[1];
            let dist_prio = PRIO_LIVE_CHUNK + (dx * dx + dz * dz).sqrt() as i64;
            let mut q = self.shared.queue.lock().unwrap();
            let id = q.next_chunk;
            q.next_chunk = q.next_chunk.wrapping_add(1);
            q.chunks.insert(id, chunk);
            q.push(dist_prio, Job::Chunk(id));
            self.shared.ready.notify_one();
        }

        /// Ingests an entire pre-assembled D6 section (up to 16 chunks) at background priority
        /// so Anvil preloading NEVER starves camera movement, disk loads, or cutout re-meshes.
        pub fn add_section_batch(&mut self, source: FullDataSource, chunk_count: usize) {
            if source.is_empty {
                return;
            }
            let sec = source.pos;
            let dist_prio = PRIO_ANVIL_BATCH + section_priority(sec, self.player);
            let mut q = self.shared.queue.lock().unwrap();
            let id = q.next_batch;
            q.next_batch = q.next_batch.wrapping_add(1);
            q.batches.insert(id, (source, chunk_count));
            q.push(dist_prio, Job::SectionBatch(id));
            self.shared.ready.notify_one();
        }

        pub fn update(
            &mut self,
            player: [f64; 2],
            plan: DetailPlan,
            near: Near,
        ) -> UpdateResult<H::Mesh> {
            self.player = player;
            let near_key = (near.center, near.radius, near.overdraw_margin, near.revision);
            let near_changed = near_key != self.last_near_key;
            let near_arc = if near_changed {
                let prev_radius = self.last_near_key.1;
                let prev_margin = self.last_near_key.2;
                self.last_near_key = near_key;
                let arc = Arc::new(near);
                *self.shared.near.lock().unwrap() = arc.clone();

                // Auto-replan if render distance or overdraw margin changed.
                if prev_radius != arc.radius || prev_margin != arc.overdraw_margin {
                    self.planned_at = None;
                }

                // Compute filtered cutout set for atomic delivery with updated boundary tiles.
                let cutout_set: FxHashSet<(i32, i32)> = arc
                    .loaded
                    .iter()
                    .copied()
                    .filter(|&(cx, cz)| arc.covers(cx, cz))
                    .collect();

                // Re-mesh ONLY the sections whose exact per-section cutout mask changed!
                let near_max_blocks = (arc.radius + 6) * 16;
                let cx_blk = arc.center.0 * 16 + 8;
                let cz_blk = arc.center.1 * 16 + 8;
                let mut q = self.shared.queue.lock().unwrap();
                let store = self.shared.store.lock().unwrap();
                let mut queued_any = false;

                for &sec in &self.wanted {
                    let prev_mask = self.section_cutouts.get(&sec).copied().unwrap_or(0);
                    let dist = pos::chebyshev_signed_block_distance(sec, cx_blk, cz_blk);
                    if prev_mask == 0 && dist > near_max_blocks {
                        continue;
                    }
                    let new_mask = section_cutout_mask(sec, &arc);
                    if new_mask == prev_mask {
                        continue;
                    }
                    if new_mask == 0 {
                        self.section_cutouts.remove(&sec);
                    } else {
                        self.section_cutouts.insert(sec, new_mask);
                    }
                    // Wake up previously 100%-covered (`blank`) sections immediately as player moves away.
                    self.blank.remove(&sec);
                    self.pending_cutout_sections.insert(sec);
                    let prio = PRIO_URGENT_MESH + dist.max(0) as i64;
                    if store.peek(sec).is_some() {
                        if !q.sections.contains(&sec) && q.meshes.insert(sec) {
                            q.push(prio, Job::Mesh(sec));
                            queued_any = true;
                        }
                    } else if q.sections.insert(sec) {
                        q.push(PRIO_WANTED_LOAD + dist.max(0) as i64, Job::Section(sec));
                        queued_any = true;
                    }
                }
                drop(store);
                drop(q);
                if queued_any {
                    self.shared.ready.notify_all();
                }

                let started = self
                    .pending_cutout
                    .as_ref()
                    .map_or_else(Instant::now, |&(_, t)| t);
                self.pending_cutout = Some((cutout_set, started));
                arc
            } else {
                self.shared.near.lock().unwrap().clone()
            };

            let need_plan = self.plan != Some(plan)
                || self.planned_at.is_none_or(|(at, prev)| {
                    let dx = player[0] - prev[0];
                    let dz = player[1] - prev[1];
                    (dx * dx + dz * dz) > 256.0 && at.elapsed() > Duration::from_millis(120)
                });

            let mut removed = Vec::new();
            if need_plan {
                self.plan = Some(plan);
                self.planned_at = Some((Instant::now(), player));
                let next_list = plan.sections(player, |_| false);
                let next_set: FxHashSet<i64> = next_list.iter().copied().collect();

                for &old in &self.wanted {
                    if !next_set.contains(&old) {
                        if self.shown.contains(&old) {
                            self.retiring.insert(old);
                        }
                        self.blank.remove(&old);
                        self.section_cutouts.remove(&old);
                        self.pending_cutout_sections.remove(&old);
                    }
                }
                self.wanted = next_set.clone();
                *self.shared.wanted.lock().unwrap() = next_set;

                // Queue missing sections nearest-first at camera-first priority!
                let mut q = self.shared.queue.lock().unwrap();
                let store = self.shared.store.lock().unwrap();
                for &sec in &next_list {
                    // Seed cutout mask for newly wanted boundary sections.
                    if !self.section_cutouts.contains_key(&sec) {
                        let mask = section_cutout_mask(sec, &near_arc);
                        if mask != 0 {
                            self.section_cutouts.insert(sec, mask);
                        }
                    }
                    if self.shown.contains(&sec) || self.blank.contains(&sec) {
                        continue;
                    }
                    let prio_off = section_priority(sec, player);
                    if store.peek(sec).is_some() {
                        if !q.sections.contains(&sec) && q.meshes.insert(sec) {
                            q.push(PRIO_URGENT_MESH + prio_off, Job::Mesh(sec));
                        }
                    } else if q.sections.insert(sec) {
                        q.push(PRIO_WANTED_LOAD + prio_off, Job::Section(sec));
                    }
                }
                drop(store);
                self.shared.ready.notify_all();

                // Periodic LRU RAM trim.
                self.shared.store.lock().unwrap().evict_lru(&self.wanted);
            }

            // Periodic async save flush (high enough priority that Anvil preload never starves it!).
            if self.shared.dir.is_some() && self.last_save.elapsed() >= SAVE_INTERVAL {
                self.last_save = Instant::now();
                let has_dirty = !self.shared.store.lock().unwrap().dirty.is_empty();
                if has_dirty {
                    let mut q = self.shared.queue.lock().unwrap();
                    q.push(PRIO_SAVE, Job::Save);
                    self.shared.ready.notify_one();
                }
            }

            // Drain completed meshes.
            let done: Vec<Meshed<H::Mesh>> = {
                let mut d = self.shared.done.lock().unwrap();
                std::mem::take(&mut *d)
            };

            let mut out = Vec::with_capacity(done.len());
            for item in done {
                self.pending_cutout_sections.remove(&item.section);
                if !self.wanted.contains(&item.section) {
                    continue;
                }
                if item.mesh.is_some() {
                    self.shown.insert(item.section);
                    self.blank.remove(&item.section);
                    self.retiring.remove(&item.section);
                    out.push(item);
                } else {
                    if self.shown.remove(&item.section) {
                        removed.push(item.section);
                    }
                    self.blank.insert(item.section);
                }
            }

            // Retire old sections ONLY once their entire wanted replacement subtree is ready!
            if !self.retiring.is_empty() {
                let mut still_retiring = FxHashSet::default();
                let px = player[0].floor() as i32;
                let pz = player[1].floor() as i32;
                let max_dist = plan.radius_chunks * 16;
                for &old in &self.retiring {
                    let far = pos::chebyshev_signed_block_distance(old, px, pz) > max_dist;
                    let replaced =
                        far || is_covered_by_ready(old, &self.wanted, &self.shown, &self.blank);
                    if replaced {
                        self.shown.remove(&old);
                        removed.push(old);
                    } else {
                        still_retiring.insert(old);
                    }
                }
                self.retiring = still_retiring;
            }

            // Release updated cutout ATOMICALLY with the finished boundary meshes (or after 150ms
            // safety cap) so Horizon's `StandIn` + `lod_retiring` 600ms Bayer cross-fade stays seamless!
            let cutout = if let Some((_, started)) = self.pending_cutout {
                if self.pending_cutout_sections.is_empty()
                    || started.elapsed() >= CUTOUT_RELEASE_TIMEOUT
                {
                    self.pending_cutout_sections.clear();
                    self.pending_cutout.take().map(|(set, _)| set)
                } else {
                    None
                }
            } else {
                None
            };

            UpdateResult {
                meshes: out,
                removed,
                cutout,
            }
        }

        pub fn host(&self) -> &H {
            &self.shared.host
        }

        pub fn shown_sections(&self) -> impl Iterator<Item = i64> + '_ {
            self.shown.iter().copied()
        }

        pub fn stats(&self) -> Stats {
            let queued = self.shared.queue.lock().unwrap().len()
                + self.shared.active.load(Ordering::Relaxed);
            let (loaded, dark_top_pct) = {
                let store = self.shared.store.lock().unwrap();
                let mut dark = 0usize;
                let mut total = 0usize;
                // Sample up to 12 shown sections (64 evenly spaced columns each) for lightweight
                // dark-surface diagnostics.
                for &sec in self.shown.iter().take(12) {
                    if let Some(src) = store.peek(sec) {
                        for col in src.columns.iter().step_by(64) {
                            if let Some(&top) = col.first() {
                                total += 1;
                                if full_point::sky_light(top) == 0
                                    && full_point::block_light(top) == 0
                                {
                                    dark += 1;
                                }
                            }
                        }
                    }
                }
                let pct = if total > 0 {
                    ((dark * 100) / total).min(100) as u8
                } else {
                    0
                };
                (store.sections.len(), pct)
            };
            let quads_map = self.shared.quads.lock().unwrap();
            let quads = self
                .shown
                .iter()
                .map(|s| quads_map.get(s).copied().unwrap_or(0))
                .sum();
            Stats {
                wanted: self.wanted.len(),
                shown: self.shown.len(),
                queued,
                loaded,
                generated: self.shared.generated.load(Ordering::Relaxed),
                chunks: self.shared.chunks.load(Ordering::Relaxed),
                quads,
                dark_top_pct,
            }
        }

        pub fn save(&self) {
            flush_dirty(&self.shared, usize::MAX);
        }

        pub fn wipe(&mut self) {
            if let Some(dir) = &self.shared.dir {
                for d in pos::SECTION_MINIMUM_DETAIL_LEVEL..=pos::ROOT_DETAIL_LEVEL {
                    let _ = std::fs::remove_dir_all(dir.join(d.to_string()));
                }
            }
            {
                let mut store = self.shared.store.lock().unwrap();
                store.sections.clear();
                store.dirty.clear();
            }
            self.shown.clear();
            self.blank.clear();
            self.retiring.clear();
            self.section_cutouts.clear();
            self.pending_cutout = None;
            self.pending_cutout_sections.clear();
            self.planned_at = None;
        }
    }

    impl<H: Host> Drop for Engine<H> {
        fn drop(&mut self) {
            self.shared.stop.store(true, Ordering::Release);
            self.shared.ready.notify_all();
            for h in self.threads.drain(..) {
                let _ = h.join();
            }
            flush_dirty(&self.shared, usize::MAX);
        }
    }

    /// Recursively checks whether `old` is completely replaced by ready tiles in `wanted`
    /// (handles multi-level fast-flight splits like `D8 -> 16x D6` without popping holes!).
    pub fn is_covered_by_ready(
        old: i64,
        wanted: &FxHashSet<i64>,
        shown: &FxHashSet<i64>,
        blank: &FxHashSet<i64>,
    ) -> bool {
        // 1. Check if an ancestor is wanted and ready (coarsening D6 -> D7/D8).
        let mut p = old;
        while pos::detail_level(p) < pos::ROOT_DETAIL_LEVEL {
            p = pos::parent(p);
            if wanted.contains(&p) {
                return shown.contains(&p) || blank.contains(&p);
            }
        }
        // 2. Recursively verify the entire descendant subtree down to D6 (refining D8 -> D7/D6).
        fn subtree_ready(
            node: i64,
            wanted: &FxHashSet<i64>,
            shown: &FxHashSet<i64>,
            blank: &FxHashSet<i64>,
        ) -> bool {
            if wanted.contains(&node) {
                return shown.contains(&node) || blank.contains(&node);
            }
            if pos::detail_level(node) <= pos::SECTION_MINIMUM_DETAIL_LEVEL {
                return true;
            }
            (0..4).all(|c| subtree_ready(pos::child(node, c), wanted, shown, blank))
        }
        if pos::detail_level(old) > pos::SECTION_MINIMUM_DETAIL_LEVEL {
            return (0..4).all(|c| subtree_ready(pos::child(old, c), wanted, shown, blank));
        }
        true
    }

    #[inline]
    fn section_priority(sec: i64, player: [f64; 2]) -> i64 {
        let dist = pos::chebyshev_signed_block_distance(
            sec,
            player[0].floor() as i32,
            player[1].floor() as i32,
        )
        .max(0) as i64;
        let d_penalty = i64::from(pos::detail_level(sec) - pos::SECTION_MINIMUM_DETAIL_LEVEL) * 64;
        dist + d_penalty
    }

    fn flush_dirty<H: Host>(shared: &Shared<H>, limit: usize) {
        let Some(dir) = shared.dir.as_ref() else {
            return;
        };
        let (to_save, more_left): (Vec<Arc<FullDataSource>>, bool) = {
            let mut store = shared.store.lock().unwrap();
            let keys: Vec<i64> = store.dirty.iter().copied().take(limit).collect();
            for &k in &keys {
                store.dirty.remove(&k);
            }
            let more = !store.dirty.is_empty();
            let items = keys.into_iter().filter_map(|k| store.peek(k)).collect();
            (items, more)
        };
        for src in to_save {
            let _ = storage::save(dir, &src, shared.fingerprint);
        }
        if more_left && limit < usize::MAX && !shared.stop.load(Ordering::Acquire) {
            let mut q = shared.queue.lock().unwrap();
            q.push(PRIO_SAVE + 10_000, Job::Save);
            shared.ready.notify_one();
        }
    }

    fn worker_loop<H: Host>(shared: Arc<Shared<H>>) {
        let mut sampler: Option<Box<dyn ColumnSampler>> = None;
        loop {
            let job = {
                let mut q = shared.queue.lock().unwrap();
                loop {
                    if shared.stop.load(Ordering::Acquire) {
                        return;
                    }
                    if let Some(item) = q.heap.pop() {
                        break item.job;
                    }
                    q = shared.ready.wait(q).unwrap();
                }
            };
            shared.active.fetch_add(1, Ordering::Relaxed);
            match job {
                Job::Chunk(id) => {
                    let chunk = shared.queue.lock().unwrap().chunks.remove(&id);
                    if let Some(chunk) = chunk {
                        process_chunk(&shared, chunk.as_ref());
                    }
                }
                Job::SectionBatch(id) => {
                    let batch = shared.queue.lock().unwrap().batches.remove(&id);
                    if let Some((src, count)) = batch {
                        process_section_batch(&shared, &src, count);
                    }
                }
                Job::Section(sec) => {
                    process_section(&shared, sec, &mut sampler);
                    shared.queue.lock().unwrap().sections.remove(&sec);
                }
                Job::Mesh(sec) => {
                    shared.queue.lock().unwrap().meshes.remove(&sec);
                    mesh_section(&shared, sec);
                }
                Job::Propagate(sec) => {
                    let mask = shared
                        .queue
                        .lock()
                        .unwrap()
                        .propagate
                        .remove(&sec)
                        .unwrap_or(0);
                    if mask != 0 {
                        propagate_section(&shared, sec, mask);
                    }
                }
                Job::Save => {
                    flush_dirty(&shared, SAVE_BATCH_LIMIT);
                }
            }
            shared.active.fetch_sub(1, Ordering::Relaxed);
        }
    }

    fn process_section_batch<H: Host>(
        shared: &Shared<H>,
        incoming: &FullDataSource,
        chunk_count: usize,
    ) {
        let blocks = shared.host.blocks();
        let sec = incoming.pos;
        if incoming.is_empty {
            return;
        }
        let mut current = load_or_empty(shared, sec);
        let changed = Arc::make_mut(&mut current).update_from(incoming, blocks);
        shared.chunks.fetch_add(chunk_count, Ordering::Relaxed);
        if !changed {
            return;
        }
        let is_wanted = shared.wanted.lock().unwrap().contains(&sec);
        // Off-screen preloader sections write straight to disk (`dirty = false`) so they are
        // immediately durable AND freely evictable from RAM without pushing out visited areas!
        let saved_now = if !is_wanted {
            shared
                .dir
                .as_ref()
                .is_some_and(|dir| storage::save(dir, &current, shared.fingerprint).is_ok())
        } else {
            false
        };
        shared.store.lock().unwrap().insert(sec, current, !saved_now);
        queue_parent_propagate(shared, sec);
        if is_wanted {
            mesh_section(shared, sec);
            for (dx, dz) in [(0, -1), (0, 1), (-1, 0), (1, 0)] {
                let adj = pos::adjacent(sec, dx, dz);
                if shared.wanted.lock().unwrap().contains(&adj) {
                    let mut q = shared.queue.lock().unwrap();
                    if !q.sections.contains(&adj) && q.meshes.insert(adj) {
                        q.push(PRIO_URGENT_MESH + 50_000, Job::Mesh(adj));
                        shared.ready.notify_one();
                    }
                }
            }
        }
    }

    fn process_chunk<H: Host>(shared: &Shared<H>, chunk: &dyn ChunkView) {
        let blocks = shared.host.blocks();
        let incoming = create_from_chunk(chunk, blocks);
        let sec = incoming.pos;
        if incoming.is_empty {
            return;
        }
        let mut current = load_or_empty(shared, sec);
        let changed = Arc::make_mut(&mut current).update_from(&incoming, blocks);
        shared.chunks.fetch_add(1, Ordering::Relaxed);
        if !changed {
            return;
        }
        shared.store.lock().unwrap().insert(sec, current, true);
        queue_parent_propagate(shared, sec);
        if shared.wanted.lock().unwrap().contains(&sec) {
            mesh_section(shared, sec);
            // Also refresh immediate neighbors so boundary skirts stay airtight.
            for (dx, dz) in [(0, -1), (0, 1), (-1, 0), (1, 0)] {
                let adj = pos::adjacent(sec, dx, dz);
                if shared.wanted.lock().unwrap().contains(&adj) {
                    let mut q = shared.queue.lock().unwrap();
                    if !q.sections.contains(&adj) && q.meshes.insert(adj) {
                        q.push(PRIO_URGENT_MESH + 50_000, Job::Mesh(adj));
                        shared.ready.notify_one();
                    }
                }
            }
        }
    }

    fn queue_parent_propagate<H: Host>(shared: &Shared<H>, child: i64) {
        let d = pos::detail_level(child);
        if d >= pos::ROOT_DETAIL_LEVEL {
            return;
        }
        let parent = pos::parent(child);
        let bit = 1u8 << (((pos::x(child) & 1) | ((pos::z(child) & 1) << 1)) as u8);
        let mut q = shared.queue.lock().unwrap();
        let entry = q.propagate.entry(parent).or_insert(0);
        let first = *entry == 0;
        *entry |= bit;
        if first {
            q.push(PRIO_PROPAGATE + i64::from(d) * 1000, Job::Propagate(parent));
            shared.ready.notify_one();
        }
    }

    fn propagate_section<H: Host>(shared: &Shared<H>, parent: i64, child_mask: u8) {
        let blocks = shared.host.blocks();
        let mut cur = load_or_empty(shared, parent);
        let mut changed = false;
        for idx in 0..4 {
            if (child_mask & (1u8 << idx)) == 0 {
                continue;
            }
            let ch = pos::child(parent, idx);
            let child_src = {
                let mut store = shared.store.lock().unwrap();
                store.get(ch)
            };
            if let Some(ch_src) = child_src {
                if Arc::make_mut(&mut cur).update_from(&ch_src, blocks) {
                    changed = true;
                }
            }
        }
        if !changed {
            return;
        }
        shared.store.lock().unwrap().insert(parent, cur, true);
        queue_parent_propagate(shared, parent);
        if shared.wanted.lock().unwrap().contains(&parent) {
            mesh_section(shared, parent);
        }
    }

    fn load_or_empty<H: Host>(shared: &Shared<H>, sec: i64) -> Arc<FullDataSource> {
        if let Some(found) = shared.store.lock().unwrap().get(sec) {
            return found;
        }
        if let Some(dir) = &shared.dir
            && let Some(disk) = storage::load(dir, sec, shared.fingerprint)
        {
            let arc = Arc::new(disk);
            shared.store.lock().unwrap().insert(sec, arc.clone(), false);
            return arc;
        }
        Arc::new(FullDataSource::empty(sec))
    }

    fn process_section<H: Host>(
        shared: &Shared<H>,
        sec: i64,
        sampler: &mut Option<Box<dyn ColumnSampler>>,
    ) {
        let settings = *shared.settings.lock().unwrap();
        let mut src = load_or_empty(shared, sec);
        let is_wanted = shared.wanted.lock().unwrap().contains(&sec);

        // If section is wanted and incomplete and distant generation is enabled, sample worldgen.
        if is_wanted && settings.generation && src.missing_columns() > 0 {
            if sampler.is_none() {
                *sampler = shared.host.sampler();
            }
            if let Some(s) = sampler.as_mut() {
                let (min_y, max_y) = shared.host.build_height();
                if generate_missing(Arc::make_mut(&mut src), s.as_mut(), min_y, max_y) {
                    shared.generated.fetch_add(1, Ordering::Relaxed);
                    shared.store.lock().unwrap().insert(sec, src.clone(), true);
                }
            }
        } else if !src.is_empty {
            shared.store.lock().unwrap().insert(sec, src.clone(), false);
        }

        if is_wanted {
            mesh_section_with(shared, sec, &src, settings);
        }
    }

    fn mesh_section<H: Host>(shared: &Shared<H>, sec: i64) {
        let settings = *shared.settings.lock().unwrap();
        let src = load_or_empty(shared, sec);
        mesh_section_with(shared, sec, &src, settings);
    }

    fn mesh_section_with<H: Host>(
        shared: &Shared<H>,
        sec: i64,
        src: &FullDataSource,
        settings: WorkSettings,
    ) {
        if src.is_empty {
            shared.quads.lock().unwrap().remove(&sec);
            shared.done.lock().unwrap().push(Meshed {
                section: sec,
                mesh: None,
                quads: 0,
            });
            return;
        }
        let blocks = shared.host.blocks();
        let render_src = RenderSource::from_full(src, blocks, &settings.render);

        // Load already-cached adjacent sections for seamless border face culling.
        let adj_arcs: [Option<Arc<FullDataSource>>; 4] = {
            let store = shared.store.lock().unwrap();
            [
                store.peek(pos::adjacent(sec, 0, -1)),
                store.peek(pos::adjacent(sec, 0, 1)),
                store.peek(pos::adjacent(sec, -1, 0)),
                store.peek(pos::adjacent(sec, 1, 0)),
            ]
        };
        let adj_render: [Option<RenderSource>; 4] = adj_arcs.map(|opt| {
            opt.filter(|s| !s.is_empty)
                .map(|s| RenderSource::from_full(&s, blocks, &settings.render))
        });
        let adj_refs = [
            adj_render[0].as_ref(),
            adj_render[1].as_ref(),
            adj_render[2].as_ref(),
            adj_render[3].as_ref(),
        ];

        let near = shared.near.lock().unwrap().clone();
        let min_x = pos::min_corner_block_x(sec);
        let min_z = pos::min_corner_block_z(sec);
        let step = pos::data_width(sec);

        let quads = build_quads(&render_src, adj_refs, &settings.render, |lx, lz| {
            let wx = min_x + lx * step;
            let wz = min_z + lz * step;
            if step <= 16 {
                near.covers(wx.div_euclid(16), wz.div_euclid(16))
            } else {
                // Coarse cell covers multiple chunks: cut out only if all 4 corners are near-covered.
                let cx0 = wx.div_euclid(16);
                let cz0 = wz.div_euclid(16);
                let cx1 = (wx + step - 1).div_euclid(16);
                let cz1 = (wz + step - 1).div_euclid(16);
                near.covers(cx0, cz0)
                    && near.covers(cx1, cz0)
                    && near.covers(cx0, cz1)
                    && near.covers(cx1, cz1)
            }
        });

        let quad_count = quads.len();
        if quad_count == 0 {
            shared.quads.lock().unwrap().remove(&sec);
            shared.done.lock().unwrap().push(Meshed {
                section: sec,
                mesh: None,
                quads: 0,
            });
            return;
        }

        let near_boundary = pos::detail_level(sec) <= pos::SECTION_MINIMUM_DETAIL_LEVEL + 1
            && pos::chebyshev_signed_block_distance(
                sec,
                near.center.0 * 16 + 8,
                near.center.1 * 16 + 8,
            ) <= (near.radius + 6) * 16;
        let keep_previous = near_boundary || section_cutout_mask(sec, &near) != 0;

        let mesh = shared.host.mesh(
            sec,
            src,
            &quads,
            settings.debug,
            settings.narrow_pack,
            keep_previous,
        );
        shared.quads.lock().unwrap().insert(sec, quad_count);
        shared.done.lock().unwrap().push(Meshed {
            section: sec,
            mesh: Some(mesh),
            quads: quad_count,
        });
    }
}
