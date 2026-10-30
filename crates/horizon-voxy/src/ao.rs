//! 3D Ambient Occlusion calculation based on the 26-voxel neighborhood.

/// Evaluates ambient occlusion (0..3) for a single quad corner vertex:
/// 3: Unoccluded (brightest)
/// 2: Light shade
/// 1: Moderate shade
/// 0: Deep corner crease (darkest)
#[inline]
pub fn vertex_ao(side1_solid: bool, side2_solid: bool, corner_solid: bool) -> u8 {
    if side1_solid && side2_solid {
        0
    } else {
        let count = (side1_solid as u8) + (side2_solid as u8) + (corner_solid as u8);
        3 - count
    }
}

/// Packs 4 vertex AO values (each 0..3, 2 bits) into a single 8-bit byte.
#[inline]
pub fn pack_face_ao(v0: u8, v1: u8, v2: u8, v3: u8) -> u8 {
    (v0 & 0x03) | ((v1 & 0x03) << 2) | ((v2 & 0x03) << 4) | ((v3 & 0x03) << 6)
}

/// Unpacks 4 vertex AO values from an 8-bit byte.
#[inline]
pub fn unpack_face_ao(packed: u8) -> [u8; 4] {
    [
        packed & 0x03,
        (packed >> 2) & 0x03,
        (packed >> 4) & 0x03,
        (packed >> 6) & 0x03,
    ]
}

