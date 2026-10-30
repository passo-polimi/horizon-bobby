use glam::{Mat4, Vec3};
use horizon_voxy::ao::{pack_face_ao, unpack_face_ao, vertex_ao};
use horizon_voxy::hiz::{HizPyramid, VoxyAabb};
use horizon_voxy::octree::downsample_octant;
use horizon_voxy::storage::{deserialize_brick, serialize_brick};
use horizon_voxy::voxel::{flags, PackedVoxel, VoxelBrick};

#[test]
fn test_packed_voxel_packing() {
    let voxel = PackedVoxel::new(1234, 15, 8, 3, flags::SOLID | flags::FOLIAGE);
    assert_eq!(voxel.block_state_id(), 1234);
    assert_eq!(voxel.sky_light(), 15);
    assert_eq!(voxel.block_light(), 8);
    assert_eq!(voxel.ambient_occlusion(), 3);
    assert!(voxel.is_solid());
    assert_eq!(voxel.flags(), flags::SOLID | flags::FOLIAGE);
}

#[test]
fn test_octree_3d_aggregation() {
    let mut children = [PackedVoxel::AIR; 8];
    // Fill 3 children with stone and torch light
    children[0] = PackedVoxel::new(3, 10, 14, 2, flags::SOLID);
    children[1] = PackedVoxel::new(3, 12, 5, 3, flags::SOLID);
    children[2] = PackedVoxel::new(3, 8, 0, 1, flags::SOLID);

    let downsampled = downsample_octant(&children);
    assert_eq!(downsampled.block_state_id(), 3);
    assert_eq!(downsampled.sky_light(), 12); // Max sky light
    assert_eq!(downsampled.block_light(), 14); // Max block light
    assert_eq!(downsampled.ambient_occlusion(), 2); // Average AO: (2 + 3 + 1) / 3 = 2
    assert!(downsampled.is_solid());
}

#[test]
fn test_ambient_occlusion_calculation() {
    // Both sides solid -> deep crease
    assert_eq!(vertex_ao(true, true, false), 0);
    assert_eq!(vertex_ao(true, true, true), 0);

    // No neighbors solid -> unoccluded
    assert_eq!(vertex_ao(false, false, false), 3);

    // One neighbor solid -> mild shade
    assert_eq!(vertex_ao(true, false, false), 2);
    assert_eq!(vertex_ao(false, false, true), 2);

    // Packing and unpacking test
    let packed = pack_face_ao(0, 1, 2, 3);
    let unpacked = unpack_face_ao(packed);
    assert_eq!(unpacked, [0, 1, 2, 3]);
}

#[test]
fn test_voxy_disk_persistence() {
    // 1. Uniform brick test
    let uniform = VoxelBrick::Uniform(PackedVoxel::new(1, 15, 0, 3, flags::SOLID));
    let bytes_u = serialize_brick(&uniform);
    let restored_u = deserialize_brick(&bytes_u).expect("Deserialization failed");
    assert_eq!(restored_u, uniform);

    // 2. Dense brick test
    let mut dense = VoxelBrick::default();
    dense.set(0, 0, 0, PackedVoxel::new(10, 15, 4, 3, flags::SOLID));
    dense.set(7, 7, 7, PackedVoxel::new(20, 0, 12, 1, flags::EMISSIVE));

    let bytes_d = serialize_brick(&dense);
    let restored_d = deserialize_brick(&bytes_d).expect("Deserialization failed");
    assert_eq!(restored_d.get(0, 0, 0), dense.get(0, 0, 0));
    assert_eq!(restored_d.get(7, 7, 7), dense.get(7, 7, 7));
    assert_eq!(restored_d.get(3, 3, 3), PackedVoxel::AIR);
}

#[test]
fn test_hiz_culling_logic() {
    // Setup 64x64 Hi-Z buffer pyramid
    let mut pyramid = HizPyramid::new(64, 64);

    // In Reverse-Z, depth goes from 1.0 (near, ~0.1m) to 0.0 (far, ~1000m).
    // Write an occluding mountain wall with depth 0.05 (distance ~20 blocks) across the screen
    for d in &mut pyramid.levels[0].depth {
        *d = 0.05;
    }
    // Propagate down to mip levels
    for level in &mut pyramid.levels[1..] {
        for d in &mut level.depth {
            *d = 0.05;
        }
    }

    // Camera at origin looking down -Z
    let view = Mat4::look_at_rh(Vec3::new(0.0, 0.0, 0.0), Vec3::new(0.0, 0.0, -100.0), Vec3::Y);
    let proj = Mat4::perspective_rh(std::f32::consts::FRAC_PI_2, 1.0, 1000.0, 0.1);
    let view_proj = proj * view;

    // AABB behind the mountain at distance 70..80 (depth ~0.001 < 0.05)
    let occluded_box = VoxyAabb::new(Vec3::new(-5.0, -5.0, -80.0), Vec3::new(5.0, 5.0, -70.0));
    assert!(pyramid.is_aabb_occluded(&occluded_box, view_proj));

    // AABB in front of the mountain at distance 0.5..1.0 (depth ~0.1..0.2 > 0.05)
    let visible_box = VoxyAabb::new(Vec3::new(-5.0, -5.0, -1.0), Vec3::new(5.0, 5.0, -0.5));
    assert!(!pyramid.is_aabb_occluded(&visible_box, view_proj));
}
