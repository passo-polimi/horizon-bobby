//! Disk persistence and region caching for LOD chunks using LZ4 compression (.hlod files).

use crate::data::{DetailLevel, LodChunkData, LodDataColumn, LodDataPoint, MAX_SPANS_PER_COLUMN};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

pub const REGION_CHUNKS_PER_AXIS: i32 = 32;
pub const REGION_TOTAL_CHUNKS: usize = (REGION_CHUNKS_PER_AXIS * REGION_CHUNKS_PER_AXIS) as usize;
const MAGIC: &[u8; 4] = b"HLOD";
const VERSION: u32 = 1;

/// Computes the disk cache directory for a multiplayer or singleplayer server world:
/// `<cache_root>/<sanitized_server>/<dimension_name>_<hashed_seed_hex>/`
pub fn compute_cache_dir(
    cache_root: &Path,
    server_address: &str,
    dimension_name: &str,
    hashed_seed: u64,
) -> PathBuf {
    let sanitized_server = server_address
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '.' || c == '-' { c } else { '_' })
        .collect::<String>();
    let dim_folder = format!("{}_{:016x}", dimension_name.replace(':', "_"), hashed_seed);
    cache_root.join(sanitized_server).join(dim_folder)
}

/// Serializes a LodChunkData into raw bytes.
pub fn serialize_chunk(chunk: &LodChunkData) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&chunk.chunk_x.to_le_bytes());
    bytes.extend_from_slice(&chunk.chunk_z.to_le_bytes());
    bytes.push(chunk.level as u8);

    let col_count = chunk.columns.len() as u32;
    bytes.extend_from_slice(&col_count.to_le_bytes());

    for col in &chunk.columns {
        bytes.push(col.span_count);
        for s in col.active_spans() {
            bytes.extend_from_slice(bytemuck::bytes_of(s));
        }
    }

    lz4_flex::compress_prepend_size(&bytes)
}

/// Deserializes a LodChunkData from compressed bytes.
pub fn deserialize_chunk(compressed_bytes: &[u8]) -> Result<LodChunkData, String> {
    let uncompressed = lz4_flex::decompress_size_prepended(compressed_bytes)
        .map_err(|e| format!("LZ4 decompression error: {:?}", e))?;

    if uncompressed.len() < 13 {
        return Err("Payload too small for header".into());
    }

    let chunk_x = i32::from_le_bytes(uncompressed[0..4].try_into().unwrap());
    let chunk_z = i32::from_le_bytes(uncompressed[4..8].try_into().unwrap());
    let level = match uncompressed[8] {
        0 => DetailLevel::L0,
        1 => DetailLevel::L1,
        2 => DetailLevel::L2,
        3 => DetailLevel::L3,
        _ => DetailLevel::L4,
    };

    let col_count = u32::from_le_bytes(uncompressed[9..13].try_into().unwrap()) as usize;
    let mut columns = Vec::with_capacity(col_count);

    let mut offset = 13;
    let span_size = std::mem::size_of::<LodDataPoint>();

    for _ in 0..col_count {
        if offset >= uncompressed.len() {
            break;
        }
        let span_count = uncompressed[offset];
        offset += 1;

        let mut col = LodDataColumn::default();
        for _ in 0..span_count.min(MAX_SPANS_PER_COLUMN as u8) {
            if offset + span_size <= uncompressed.len() {
                let mut span = LodDataPoint::default();
                bytemuck::bytes_of_mut(&mut span).copy_from_slice(&uncompressed[offset..offset + span_size]);
                col.push_span(span);
                offset += span_size;
            }
        }
        columns.push(col);
    }

    Ok(LodChunkData {
        chunk_x,
        chunk_z,
        level,
        columns,
    })
}

/// Region file (`r.<rx>.<rz>.hlod`) managing 32x32 chunks.
pub struct RegionFile {
    path: PathBuf,
}

impl RegionFile {
    pub fn open(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn region_coords(chunk_x: i32, chunk_z: i32) -> (i32, i32) {
        (chunk_x.div_euclid(REGION_CHUNKS_PER_AXIS), chunk_z.div_euclid(REGION_CHUNKS_PER_AXIS))
    }

    pub fn save_chunk(&self, chunk: &LodChunkData) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }

        let compressed = serialize_chunk(chunk);
        let mut file = File::create(&self.path)?;
        file.write_all(MAGIC)?;
        file.write_all(&VERSION.to_le_bytes())?;
        file.write_all(&(compressed.len() as u32).to_le_bytes())?;
        file.write_all(&compressed)?;
        Ok(())
    }

    pub fn read_chunk(&self) -> io::Result<LodChunkData> {
        let mut file = File::open(&self.path)?;
        let mut magic = [0u8; 4];
        file.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Invalid magic header"));
        }

        let mut ver = [0u8; 4];
        file.read_exact(&mut ver)?;

        let mut len_bytes = [0u8; 4];
        file.read_exact(&mut len_bytes)?;
        let len = u32::from_le_bytes(len_bytes) as usize;

        let mut buffer = vec![0u8; len];
        file.read_exact(&mut buffer)?;

        deserialize_chunk(&buffer).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

