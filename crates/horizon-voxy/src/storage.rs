//! Region-based disk persistence (.voxy) using LZ4 compression.

use crate::voxel::{PackedVoxel, VoxelBrick, BRICK_VOXEL_COUNT};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const VOXY_MAGIC: &[u8; 4] = b"VOXY";
const VOXY_VERSION: u32 = 1;

/// Computes the disk storage cache directory for a multiplayer or singleplayer server:
/// `<cache_root>/<sanitized_server>/<dimension_name>_<hashed_seed_hex>/`
pub fn compute_voxy_cache_dir(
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
    cache_root.join("voxy_cache").join(sanitized_server).join(dim_folder)
}

/// Serializes a VoxelBrick into compressed bytes.
pub fn serialize_brick(brick: &VoxelBrick) -> Vec<u8> {
    let mut raw = Vec::new();
    match brick {
        VoxelBrick::Uniform(v) => {
            raw.push(0u8); // Uniform tag
            raw.extend_from_slice(&v.0.to_le_bytes());
        }
        VoxelBrick::Dense(data) => {
            raw.push(1u8); // Dense tag
            for v in data.iter() {
                raw.extend_from_slice(&v.0.to_le_bytes());
            }
        }
    }
    lz4_flex::compress_prepend_size(&raw)
}

/// Deserializes a VoxelBrick from compressed bytes.
pub fn deserialize_brick(compressed: &[u8]) -> Result<VoxelBrick, String> {
    let uncompressed = lz4_flex::decompress_size_prepended(compressed)
        .map_err(|e| format!("LZ4 decompression error: {:?}", e))?;

    if uncompressed.is_empty() {
        return Err("Empty payload".into());
    }

    match uncompressed[0] {
        0 => {
            if uncompressed.len() < 5 {
                return Err("Payload too small for Uniform brick".into());
            }
            let raw_voxel = u32::from_le_bytes(uncompressed[1..5].try_into().unwrap());
            Ok(VoxelBrick::Uniform(PackedVoxel(raw_voxel)))
        }
        1 => {
            let expected_len = 1 + BRICK_VOXEL_COUNT * 4;
            if uncompressed.len() < expected_len {
                return Err(format!("Payload too small for Dense brick: expected {}, got {}", expected_len, uncompressed.len()));
            }
            let mut data = Box::new([PackedVoxel::AIR; BRICK_VOXEL_COUNT]);
            let mut offset = 1;
            for i in 0..BRICK_VOXEL_COUNT {
                let raw_val = u32::from_le_bytes(uncompressed[offset..offset + 4].try_into().unwrap());
                data[i] = PackedVoxel(raw_val);
                offset += 4;
            }
            Ok(VoxelBrick::Dense(data))
        }
        other => Err(format!("Unknown brick type tag: {}", other)),
    }
}

/// Region file managing 3D voxel bricks on disk.
pub struct VoxyRegionFile {
    path: PathBuf,
}

impl VoxyRegionFile {
    pub fn open(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn save_brick(&self, brick: &VoxelBrick) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }

        let compressed = serialize_brick(brick);
        let mut file = File::create(&self.path)?;
        file.write_all(VOXY_MAGIC)?;
        file.write_all(&VOXY_VERSION.to_le_bytes())?;
        file.write_all(&(compressed.len() as u32).to_le_bytes())?;
        file.write_all(&compressed)?;
        Ok(())
    }

    pub fn read_brick(&self) -> io::Result<VoxelBrick> {
        let mut file = File::open(&self.path)?;
        let mut magic = [0u8; 4];
        file.read_exact(&mut magic)?;
        if &magic != VOXY_MAGIC {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Invalid VOXY magic header"));
        }

        let mut ver = [0u8; 4];
        file.read_exact(&mut ver)?;

        let mut len_bytes = [0u8; 4];
        file.read_exact(&mut len_bytes)?;
        let len = u32::from_le_bytes(len_bytes) as usize;

        let mut buffer = vec![0u8; len];
        file.read_exact(&mut buffer)?;

        deserialize_brick(&buffer).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

