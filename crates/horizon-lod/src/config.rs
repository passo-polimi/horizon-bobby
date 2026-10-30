//! Configuration options for horizon-lod.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QualityPreset {
    Low,
    Medium,
    High,
    Extreme,
}

impl QualityPreset {
    pub fn quality_multiplier(self) -> f32 {
        match self {
            Self::Low => 8.0,
            Self::Medium => 16.0,
            Self::High => 32.0,
            Self::Extreme => 64.0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct LodConfig {
    pub enabled: bool,
    /// Maximum LOD render distance in chunks (e.g. 128, 256, 512).
    pub lod_render_distance_chunks: u32,
    /// Quality preset determining LOD detail distance steps.
    pub quality_preset: QualityPreset,
    /// Number of background worker threads dedicated to LOD extraction & meshing.
    pub worker_threads: usize,
    /// Distance in blocks around vanilla active chunks where LOD starts rendering.
    pub transition_fade_margin: f32,
}

impl Default for LodConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            lod_render_distance_chunks: 128,
            quality_preset: QualityPreset::Medium,
            worker_threads: 4,
            transition_fade_margin: 8.0,
        }
    }
}

