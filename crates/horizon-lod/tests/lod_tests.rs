use horizon_lod::config::QualityPreset;
use horizon_lod::data::{downsample_2x2, DetailLevel, LodChunkData, LodDataColumn, LodDataPoint};
use horizon_lod::mesher::mesh_chunk_columns;
use horizon_lod::quadtree::{LodQuadtree, QuadNodeState};
use horizon_lod::storage::{deserialize_chunk, serialize_chunk};
use rustc_hash::FxHashSet;

#[test]
fn test_lod_packing_and_downsampling() {
    let p1 = LodDataPoint::new(60, 70, [100, 150, 200, 255], 15, 0, 0);
    let p2 = LodDataPoint::new(62, 72, [120, 160, 210, 255], 14, 2, 0);
    let p3 = LodDataPoint::new(60, 70, [110, 155, 205, 255], 15, 1, 0);
    let p4 = LodDataPoint::new(58, 68, [90, 145, 195, 255], 12, 4, 0);

    let mut col1 = LodDataColumn::default();
    col1.push_span(p1);
    let mut col2 = LodDataColumn::default();
    col2.push_span(p2);
    let mut col3 = LodDataColumn::default();
    col3.push_span(p3);
    let mut col4 = LodDataColumn::default();
    col4.push_span(p4);

    let downsampled = downsample_2x2([&col1, &col2, &col3, &col4]);
    assert_eq!(downsampled.span_count, 1);
    let s = &downsampled.spans[0];

    // Average y_min: (60 + 62 + 60 + 58) / 4 = 60
    assert_eq!(s.y_min, 60);
    // Average y_max: (70 + 72 + 70 + 68) / 4 = 70
    assert_eq!(s.y_max, 70);
    // Max light
    assert_eq!(s.sky_light(), 15);
    assert_eq!(s.block_light(), 4);
    // Color averages
    assert_eq!(s.color_rgba[0], ((100u32 + 120 + 110 + 90) / 4) as u8);
}

#[test]
fn test_region_disk_persistence() {
    let mut chunk = LodChunkData::new(5, -12, DetailLevel::L0);
    let point = LodDataPoint::new(64, 80, [50, 120, 40, 255], 15, 8, 2);
    chunk.column_mut(0, 0).push_span(point);
    chunk.column_mut(15, 15).push_span(point);

    let bytes = serialize_chunk(&chunk);
    let restored = deserialize_chunk(&bytes).expect("De-serialization must succeed");

    assert_eq!(restored.chunk_x, chunk.chunk_x);
    assert_eq!(restored.chunk_z, chunk.chunk_z);
    assert_eq!(restored.level, chunk.level);
    assert_eq!(restored.columns.len(), chunk.columns.len());
    assert_eq!(restored.column(0, 0), chunk.column(0, 0));
    assert_eq!(restored.column(15, 15), chunk.column(15, 15));
}

#[test]
fn test_quadtree_level_selection_and_culling() {
    let qt = LodQuadtree::new(0, 0, 256, 12, QualityPreset::Medium.quality_multiplier());
    let mut vanilla_set = FxHashSet::default();
    vanilla_set.insert((2, 3));

    // Vanilla chunk must be masked
    assert_eq!(
        qt.evaluate_chunk(2, 3, &vanilla_set),
        QuadNodeState::HiddenByVanilla
    );

    // Close chunk (not vanilla) should evaluate to L0
    assert_eq!(
        qt.evaluate_chunk(10, 0, &vanilla_set),
        QuadNodeState::Active(DetailLevel::L0)
    );

    // Very far chunk beyond max radius
    assert_eq!(
        qt.evaluate_chunk(300, 300, &vanilla_set),
        QuadNodeState::OutsideRange
    );
}

#[test]
fn test_greedy_mesher_skirt_culling() {
    let mut chunk = LodChunkData::new(0, 0, DetailLevel::L0);
    let point = LodDataPoint::new(60, 64, [100, 100, 100, 255], 15, 0, 0);

    // Uniform flat height across all 16x16 columns
    for gz in 0..16 {
        for gx in 0..16 {
            chunk.column_mut(gx, gz).push_span(point);
        }
    }

    let mesh = mesh_chunk_columns(&chunk);
    // Since all heights and attributes are identical, greedy meshing merges all columns into 1 top quad
    // and height differences are 0 so 0 internal wall skirts are generated!
    assert_eq!(mesh.quad_count(), 1);
}

#[test]
fn test_frustum_culling() {
    use glam::{Mat4, Vec3};
    use horizon_lod::culling::{LodAabb, LodFrustum};

    // Camera at (0, 10, 0) looking forward towards -Z
    let view = Mat4::look_at_rh(Vec3::new(0.0, 10.0, 0.0), Vec3::new(0.0, 10.0, -100.0), Vec3::Y);
    let proj = Mat4::perspective_rh(std::f32::consts::FRAC_PI_2, 1.0, 0.1, 1000.0);
    let frustum = LodFrustum::from_view_proj(proj * view);

    // Box in front of the camera (z: -50 to -34)
    let front_box = LodAabb::from_chunk(0, -3, 0.0, 20.0, 16.0);
    assert!(frustum.intersects_aabb(&front_box));

    // Box behind the camera (z: +50 to +66)
    let back_box = LodAabb::from_chunk(0, 3, 0.0, 20.0, 16.0);
    assert!(!frustum.intersects_aabb(&back_box));
}

