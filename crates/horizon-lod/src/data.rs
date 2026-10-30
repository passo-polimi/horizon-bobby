//! Compact vertical columnar LOD representation (2.5D RLE spans) and downsampling.

pub const MAX_SPANS_PER_COLUMN: usize = 4;
pub const CHUNK_BLOCK_WIDTH: usize = 16;

pub mod flags {
    pub const WATER: u8 = 1 << 0;
    pub const FOLIAGE: u8 = 1 << 1;
    pub const EMISSIVE: u8 = 1 << 2;
    pub const SNOW: u8 = 1 << 3;
}

/// A compact vertical span in the world (e.g. from y_min to y_max).
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct LodDataPoint {
    pub y_min: i16,
    pub y_max: i16,
    pub color_rgba: [u8; 4],
    /// Upper 4 bits: sky_light (0..15), lower 4 bits: block_light (0..15).
    pub light_packed: u8,
    /// Material flags bitmask (water, foliage, emissive, snow).
    pub material_flags: u8,
    pub _pad: [u8; 2],
}

impl Default for LodDataPoint {
    fn default() -> Self {
        Self {
            y_min: 0,
            y_max: 0,
            color_rgba: [0, 0, 0, 0],
            light_packed: 0,
            material_flags: 0,
            _pad: [0, 0],
        }
    }
}

impl LodDataPoint {
    pub fn new(
        y_min: i16,
        y_max: i16,
        color_rgba: [u8; 4],
        sky_light: u8,
        block_light: u8,
        flags: u8,
    ) -> Self {
        let light = ((sky_light & 0x0F) << 4) | (block_light & 0x0F);
        Self {
            y_min,
            y_max,
            color_rgba,
            light_packed: light,
            material_flags: flags,
            _pad: [0, 0],
        }
    }

    #[inline]
    pub fn sky_light(&self) -> u8 {
        (self.light_packed >> 4) & 0x0F
    }

    #[inline]
    pub fn block_light(&self) -> u8 {
        self.light_packed & 0x0F
    }

    #[inline]
    pub fn is_water(&self) -> bool {
        (self.material_flags & flags::WATER) != 0
    }
}

/// A vertical column composed of up to MAX_SPANS_PER_COLUMN spans.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LodDataColumn {
    pub spans: [LodDataPoint; MAX_SPANS_PER_COLUMN],
    pub span_count: u8,
}

impl Default for LodDataColumn {
    fn default() -> Self {
        Self {
            spans: [LodDataPoint::default(); MAX_SPANS_PER_COLUMN],
            span_count: 0,
        }
    }
}

impl LodDataColumn {
    pub fn active_spans(&self) -> &[LodDataPoint] {
        &self.spans[..self.span_count as usize]
    }

    pub fn push_span(&mut self, span: LodDataPoint) -> bool {
        if (self.span_count as usize) < MAX_SPANS_PER_COLUMN {
            self.spans[self.span_count as usize] = span;
            self.span_count += 1;
            true
        } else {
            false
        }
    }
}

/// Resolution level for LOD chunk representation:
/// L = 0: 16x16 columns (1x1 block per column)
/// L = 1: 8x8 columns (2x2 blocks per column)
/// L = 2: 4x4 columns (4x4 blocks per column)
/// L = 3: 2x2 columns (8x8 blocks per column)
/// L = 4: 1x1 column (16x16 blocks per column)
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DetailLevel {
    L0 = 0,
    L1 = 1,
    L2 = 2,
    L3 = 3,
    L4 = 4,
}

impl DetailLevel {
    pub fn grid_size(self) -> usize {
        match self {
            Self::L0 => 16,
            Self::L1 => 8,
            Self::L2 => 4,
            Self::L3 => 2,
            Self::L4 => 1,
        }
    }

    pub fn block_step(self) -> usize {
        match self {
            Self::L0 => 1,
            Self::L1 => 2,
            Self::L2 => 4,
            Self::L3 => 8,
            Self::L4 => 16,
        }
    }
}

/// LOD chunk data at a specific DetailLevel.
#[derive(Clone, Debug)]
pub struct LodChunkData {
    pub chunk_x: i32,
    pub chunk_z: i32,
    pub level: DetailLevel,
    pub columns: Vec<LodDataColumn>,
}

impl LodChunkData {
    pub fn new(chunk_x: i32, chunk_z: i32, level: DetailLevel) -> Self {
        let size = level.grid_size();
        let total = size * size;
        Self {
            chunk_x,
            chunk_z,
            level,
            columns: vec![LodDataColumn::default(); total],
        }
    }

    pub fn column(&self, gx: usize, gz: usize) -> &LodDataColumn {
        let size = self.level.grid_size();
        &self.columns[gz * size + gx]
    }

    pub fn column_mut(&mut self, gx: usize, gz: usize) -> &mut LodDataColumn {
        let size = self.level.grid_size();
        &mut self.columns[gz * size + gx]
    }
}

/// Pure downsampling function taking 4 adjacent 2x2 child columns and generating a coarser column.
pub fn downsample_2x2(children: [&LodDataColumn; 4]) -> LodDataColumn {
    let mut result = LodDataColumn::default();

    // Determine the max span count among children
    let max_spans = children
        .iter()
        .map(|c| c.span_count as usize)
        .max()
        .unwrap_or(0);

    for s_idx in 0..max_spans.min(MAX_SPANS_PER_COLUMN) {
        let mut count = 0u32;
        let mut sum_ymin = 0i32;
        let mut sum_ymax = 0i32;
        let mut sum_r = 0u32;
        let mut sum_g = 0u32;
        let mut sum_b = 0u32;
        let mut sum_a = 0u32;
        let mut max_sky = 0u8;
        let mut max_block = 0u8;
        let mut combined_flags = 0u8;

        for c in children.iter() {
            if s_idx < c.span_count as usize {
                let sp = &c.spans[s_idx];
                sum_ymin += sp.y_min as i32;
                sum_ymax += sp.y_max as i32;
                sum_r += sp.color_rgba[0] as u32;
                sum_g += sp.color_rgba[1] as u32;
                sum_b += sp.color_rgba[2] as u32;
                sum_a += sp.color_rgba[3] as u32;
                max_sky = max_sky.max(sp.sky_light());
                max_block = max_block.max(sp.block_light());
                combined_flags |= sp.material_flags;
                count += 1;
            }
        }

        if count > 0 {
            let avg_ymin = (sum_ymin / count as i32) as i16;
            let avg_ymax = (sum_ymax / count as i32) as i16;
            let avg_color = [
                (sum_r / count) as u8,
                (sum_g / count) as u8,
                (sum_b / count) as u8,
                (sum_a / count) as u8,
            ];

            let point = LodDataPoint::new(
                avg_ymin,
                avg_ymax,
                avg_color,
                max_sky,
                max_block,
                combined_flags,
            );
            result.push_span(point);
        }
    }

    result
}

