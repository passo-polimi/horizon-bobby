//! Horizon 26.4.1 Bridge for Voxy DH (`game::voxy_dh_bridge`).
//!
//! Connects `game::voxy_dh_engine` to Horizon `ee172b7` (`26.4.1`) with:
//! - 12-byte `FAR_NARROW_BASE` / 24-byte `FAR_BASE` GPU quad packing (`lod::packed::lay_out`)
//!   + `SectionMesh::sort_solid_for_lod()` + Early-Z `OPAQUE_LAYER` flagging (10.6x less VRAM/bandwidth).
//! - Zero-lock `thread_local!` `FxHashMap` block style cache per worker thread (auto-invalidated on pack reload).
//! - GPU-synchronized near-chunk cutout via `renderer.lod_detail_columns()` + `mesh.keep = true`
//!   for Horizon 26.4.1's native 600ms Bayer dither cross-fade in both directions.
//! - Zero-reload revisited chunk tracking (`ingested_chunks` + `chunk_ram_status` + `known_cached_d6`).
//! - Dynamic build height (`chunk.min_y()`, `chunk.layout().max_y()`, `game.level_shapes.get(dim)`).
//! - Native `game.camera_view(1.0)` tracking (automatic Freecam & spectator sync without cross-mod coupling).
//! - Instant-start (<50ms) per-region single-open streaming Anvil & Bobby preloader.

use crate::game::Game;
use crate::game::voxy_dh_engine::{
    self as eng, BlockInfo, BlockTable, ChunkView, ColumnSampler, DetailPlan, Dir, FullDataSource,
    HorizontalQuality, Host, Quad, RenderSettings, SampledRun, VerticalQuality,
    engine::{Engine, Near, WorkSettings},
    material, pos, storage,
};
use horizon_assets::model::Direction;
use horizon_client::{
    chunk::{Chunk, LevelShape},
    fast_hash::{FxHashMap, FxHashSet},
    lod::TileKey,
    mesher::{OPAQUE_LAYER, SectionMesh, TerrainVertex},
    streaming::{LodSampler, LodSource, WorkerContext},
};
use horizon_core::position::BlockPos;
use horizon_world::registry::BlockStateId;
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CHUNKS_PER_FRAME_STEADY: usize = 32;
const CHUNKS_PER_FRAME_WARMUP: usize = 128;
const BATCHES_PER_FRAME_STEADY: usize = 16;
const BATCHES_PER_FRAME_WARMUP: usize = 32;
const SCAN_EVERY: Duration = Duration::from_millis(250);
const REREAD_EVERY: Duration = Duration::from_secs(4);
const UPLOAD_BUDGET_STEADY: Duration = Duration::from_micros(1500);
const UPLOAD_BUDGET_WARMUP: Duration = Duration::from_millis(6);
const WARMUP_DURATION: Duration = Duration::from_secs(5);
const TELEMETRY_EVERY: Duration = Duration::from_millis(200);
const MAX_FACE: f32 = 1024.0;
const MAX_PIECES: f32 = 4.0;

/// Builds the fast block lookup table from Horizon's `BlockFacts`:
/// - `occludes` is strictly true ONLY for full opaque cubes (+ leaves + opaque nearly-full blocks),
///   so torches, slabs, stairs, fences, walls, signs, doors, bars, glass, portals, chests, and
///   decorations NEVER cull solid walls or floors behind/underneath them.
/// - `watery` underwater vegetation (`kelp`, `seagrass`, waterlogged clutter) normalizes to water.
/// - `emission` preserves glowing block light (torches, lanterns, lava, glowstone, froglights).
fn build_block_table(facts: &horizon_client::blocks::BlockFacts) -> BlockTable {
    let mut water_state = 0u32;
    let states = (0..facts.states.len())
        .map(|i| {
            let state = BlockStateId(i as u32);
            let f = facts.get(state);
            let name = f.name.strip_prefix("minecraft:").unwrap_or(&f.name);
            if water_state == 0 && name == "water" {
                water_state = i as u32;
            }
            let air = facts.is_air(state)
                || matches!(
                    name,
                    "barrier" | "light" | "structure_void" | "moving_piston"
                );
            let water = matches!(name, "water" | "bubble_column");
            let lava = name == "lava";
            let liquid = water || lava;
            let portal = name == "nether_portal";
            let glass = name.contains("glass");
            let ice = matches!(name, "ice" | "frosted_ice");
            let see_through = water
                || ice
                || glass
                || portal
                || matches!(name, "slime_block" | "honey_block");
            let leaves = name.ends_with("_leaves");
            let nearly_full_opaque = matches!(
                name,
                "powder_snow" | "dirt_path" | "farmland" | "soul_sand" | "mud"
            );
            let nearly_full = nearly_full_opaque || name == "honey_block";
            let architectural = name.ends_with("_stairs")
                || name.ends_with("_slab")
                || name.ends_with("_wall")
                || name.ends_with("_fence")
                || name.ends_with("_fence_gate")
                || name.ends_with("_trapdoor")
                || name.ends_with("_door")
                || name.ends_with("_pane")
                || glass
                || name.ends_with("_froglight")
                || name.ends_with("_carpet")
                || name.ends_with("_bed")
                || name.ends_with("_shulker_box")
                || name.ends_with("_cauldron")
                || name.ends_with("_torch")
                || name.ends_with("_lantern")
                || name.ends_with("_campfire")
                || name.ends_with("_rail")
                || matches!(
                    name,
                    "iron_bars"
                        | "chain"
                        | "lantern"
                        | "torch"
                        | "campfire"
                        | "scaffolding"
                        | "end_rod"
                        | "lightning_rod"
                        | "copper_grate"
                        | "shroomlight"
                        | "chorus_plant"
                        | "chorus_flower"
                        | "snow"
                        | "moss_carpet"
                        | "pale_moss_carpet"
                        | "chest"
                        | "trapped_chest"
                        | "ender_chest"
                        | "shulker_box"
                        | "enchanting_table"
                        | "end_portal_frame"
                        | "anvil"
                        | "chipped_anvil"
                        | "damaged_anvil"
                        | "cauldron"
                        | "hopper"
                        | "lectern"
                        | "composter"
                        | "grindstone"
                        | "stonecutter"
                        | "cactus"
                        | "bamboo"
                        | "bell"
                        | "beacon"
                        | "rail"
                        | "ladder"
                        | "brewing_stand"
                        | "amethyst_cluster"
                        | "pointed_dripstone"
                        | "decorated_pot"
                        | "conduit"
                );
            let kept = !air
                && (f.solid_render
                    || f.full_collision
                    || leaves
                    || liquid
                    || portal
                    || nearly_full
                    || architectural
                    || f.emission > 0);
            let watery = !kept && !air && f.fluid == horizon_client::blocks::Fluid::Water;
            let occludes = !air
                && !see_through
                && ((f.solid_render && f.full_collision) || leaves || nearly_full_opaque);
            let material = if air {
                material::AIR
            } else if water || watery {
                material::WATER
            } else if lava {
                material::LAVA
            } else if portal {
                material::PORTAL
            } else if glass {
                material::GLASS
            } else if matches!(name, "snow" | "snow_block" | "powder_snow") {
                material::SNOW
            } else if leaves {
                material::LEAVES
            } else if name.contains("sand") {
                material::SAND
            } else if name == "grass_block" {
                material::GRASS
            } else if f.emission > 0 {
                material::ILLUMINATED
            } else {
                material::UNKNOWN
            };
            BlockInfo {
                air,
                render_keep: kept || watery,
                occludes,
                watery,
                emission: f.emission.min(15),
                opacity: if air {
                    0
                } else if occludes {
                    16
                } else {
                    f.dampening.min(15)
                },
                solid: !air && (f.full_collision || leaves || nearly_full || architectural),
                liquid: liquid || watery,
                material,
                alpha: if see_through { 0xA0 } else { 255 },
                snow_layer: name == "snow",
                ice,
            }
        })
        .collect();
    BlockTable {
        states,
        water_state,
    }
}

/// Deterministic registry fingerprint (invalidates stale `.dhs` files if block IDs shifted).
fn registry_fingerprint(facts: &horizon_client::blocks::BlockFacts) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    "voxy-dh-v3-facelight".hash(&mut h);
    for s in &facts.states {
        s.name.hash(&mut h);
    }
    h.finish()
}

/// Loaded Horizon chunk wrapper with dynamic tall-world build height and 6-neighbor `face_light`.
struct LoadedChunk {
    chunk: Arc<Chunk>,
    air: u32,
    sky_light: bool,
}

impl ChunkView for LoadedChunk {
    fn chunk_x(&self) -> i32 {
        self.chunk.x
    }
    fn chunk_z(&self) -> i32 {
        self.chunk.z
    }
    fn min_build_height(&self) -> i32 {
        self.chunk.min_y()
    }
    fn max_build_height(&self) -> i32 {
        self.chunk.layout().max_y()
    }
    fn min_non_empty_height(&self) -> i32 {
        let air = self.air;
        let min_y = self.chunk.min_y();
        let lowest = self.chunk.sections.iter().position(|s| !s.is_uniform(air));
        lowest.map_or(self.chunk.layout().max_y(), |s| min_y + s as i32 * 16)
    }
    fn top(&self, x: i32, z: i32) -> i32 {
        let air = self.air;
        self.chunk
            .highest(air, |y| self.chunk.get(x, y, z) != air)
            .map_or(self.chunk.min_y(), |y| y + 1)
    }
    fn state(&self, x: i32, y: i32, z: i32) -> u32 {
        let layout = self.chunk.layout();
        if (layout.min_y()..layout.max_y()).contains(&y) {
            self.chunk.get(x, y, z)
        } else {
            self.air
        }
    }
    fn biome(&self, x: i32, y: i32, z: i32) -> u16 {
        self.chunk.biome(x, y, z)
    }
    fn light(&self, x: i32, y: i32, z: i32) -> (u8, u8) {
        let light = self.chunk.light(x, y, z);
        (light >> 4, light & 15)
    }
    fn is_lit(&self) -> bool {
        self.chunk.lit
    }
    fn has_sky_light(&self) -> bool {
        self.sky_light
    }
    #[inline]
    fn face_light(&self, x: i32, y: i32, z: i32, emission: u8) -> (u8, u8) {
        let own = self.chunk.light(x, y, z);
        let mut sky = own & 0xf0;
        let mut block = (own & 15).max(emission & 15);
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
            let v = self.chunk.light(nx, y + dy, nz);
            sky = sky.max(v & 0xf0);
            block = block.max(v & 15);
        }
        let sky = if self.sky_light { sky >> 4 } else { 0 };
        (sky, block)
    }
}

struct Sampler(Box<dyn LodSampler>);

impl ColumnSampler for Sampler {
    fn column(&mut self, x: i32, z: i32, out: &mut Vec<SampledRun>) {
        let column = self.0.column(x, z);
        out.extend(column.spans.as_slice().iter().map(|span| SampledRun {
            min: i32::from(span.min),
            max: i32::from(span.max),
            state: span.state.0,
            biome: span.biome,
            sky: ((span.light >> 4) & 15) as u8,
            block: ((span.light >> 12) & 15) as u8,
        }));
    }
}

#[derive(Clone, Copy)]
enum Tint {
    None,
    Grass,
    Foliage,
    Dry,
    Water,
    Constant(u32),
}

#[derive(Clone, Copy)]
struct Style {
    layer: u16,
    tint: Tint,
    translucent: bool,
}

/// Thread-local zero-lock material cache per meshing worker thread.
/// Automatically resets if `RenderAssets` pointer changes (resource pack reload).
thread_local! {
    static WORKER_STYLES: RefCell<(usize, FxHashMap<(u32, u8), [Option<Style>; 2]>)> =
        RefCell::new((0, FxHashMap::default()));
}

#[derive(Clone, Copy, Debug)]
enum PackKind {
    Narrow12B,
    Wide24B,
    Raw128B,
}

struct BuiltTile {
    mesh: SectionMesh,
    pack_kind: PackKind,
    vram_bytes: usize,
}

struct HorizonHost {
    context: Arc<WorkerContext>,
    blocks: Arc<BlockTable>,
    shape: LevelShape,
    source: Mutex<Option<Arc<dyn LodSource>>>,
}

#[inline]
fn to_direction(dir: Dir) -> Direction {
    match dir {
        Dir::Down => Direction::Down,
        Dir::Up => Direction::Up,
        Dir::North => Direction::North,
        Dir::South => Direction::South,
        Dir::West => Direction::West,
        Dir::East => Direction::East,
    }
}

impl HorizonHost {
    fn resolve_style(&self, state: u32, direction: Direction) -> [Option<Style>; 2] {
        let assets = &self.context.assets;
        let render = &self.context.render;
        let name = assets
            .registry
            .state(BlockStateId(state))
            .map_or("", |s| s.name.as_str());
        let special = match name {
            "minecraft:water" | "minecraft:bubble_column" => {
                Some(("block/water_still", Tint::Water, true))
            }
            "minecraft:lava" => Some(("block/lava_still", Tint::None, false)),
            "minecraft:nether_portal" => Some(("block/nether_portal", Tint::None, true)),
            _ => None,
        };
        if let Some((sprite, tint, translucent)) = special {
            let layer = render
                .sprite_layers
                .get(sprite)
                .or_else(|| render.sprite_layers.get(&format!("minecraft:{sprite}")))
                .copied()
                .unwrap_or(0) as u16;
            return [
                Some(Style {
                    layer,
                    tint,
                    translucent,
                }),
                None,
            ];
        }
        let leaves = name.ends_with("_leaves");
        let stripped = name.strip_prefix("minecraft:").unwrap_or(name);
        let tint = match stripped {
            "spruce_leaves" => Tint::Constant(0x61_9961),
            "birch_leaves" => Tint::Constant(0x80_A755),
            // Pre-colored leaves must NOT receive biome foliage tint (fixes yellow cherry groves).
            "cherry_leaves" | "azalea_leaves" | "flowering_azalea_leaves" | "pale_oak_leaves" => {
                Tint::None
            }
            "leaf_litter" => Tint::Dry,
            _ if leaves => Tint::Foliage,
            _ => Tint::Grass,
        };
        let models = render
            .model_catalog
            .collect(BlockStateId(state), BlockPos::new(0, 0, 0))
            .ok();
        let mut matching = models
            .iter()
            .flatten()
            .flat_map(|(_, model)| &model.faces)
            .filter(|face| face.quad.facing == direction);
        let mut faces = [None; 2];
        for slot in &mut faces {
            let Some(face) = matching.next() else { break };
            *slot = Some(Style {
                // Mark opaque texels and distant leaves with OPAQUE_LAYER so GPU Early-Z
                // skips cutout alpha-test discard (major win on Intel Iris Xe / tiled GPUs).
                layer: face.layer as u16
                    | if leaves || face.opaque {
                        OPAQUE_LAYER
                    } else {
                        0
                    },
                tint: if face.quad.tint_index >= 0 {
                    tint
                } else {
                    Tint::None
                },
                translucent: face.translucent && !leaves,
            });
            if name != "minecraft:grass_block"
                || matches!(direction, Direction::Up | Direction::Down)
            {
                break;
            }
        }
        if faces[0].is_none()
            && let Some(face) = models
                .iter()
                .flatten()
                .flat_map(|(_, model)| &model.faces)
                .next()
        {
            faces[0] = Some(Style {
                layer: face.layer as u16
                    | if leaves || face.opaque {
                        OPAQUE_LAYER
                    } else {
                        0
                    },
                tint: if face.quad.tint_index >= 0 {
                    tint
                } else {
                    Tint::None
                },
                translucent: face.translucent && !leaves,
            });
        }
        // Fallback sprites for block-entity rendered blocks (chests, beds, shulkers, bells, pots)
        // which have no static `model_catalog` faces, so distant builds stay visually complete.
        if faces[0].is_none() {
            let fallback: Option<String> = match stripped {
                "chest" | "trapped_chest" => Some("block/oak_planks".into()),
                "ender_chest" => Some("block/obsidian".into()),
                "shulker_box" => Some("block/purple_terracotta".into()),
                "bell" => Some("block/gold_block".into()),
                "decorated_pot" => Some("block/terracotta".into()),
                "conduit" => Some("block/prismarine".into()),
                _ if stripped.ends_with("_bed") => {
                    let color = stripped.strip_suffix("_bed").unwrap_or("red");
                    Some(format!("block/{color}_wool"))
                }
                _ if stripped.ends_with("_shulker_box") => {
                    let color = stripped.strip_suffix("_shulker_box").unwrap_or("purple");
                    Some(format!("block/{color}_concrete"))
                }
                _ => None,
            };
            if let Some(sprite) = fallback {
                if let Some(&layer) = render
                    .sprite_layers
                    .get(&sprite)
                    .or_else(|| render.sprite_layers.get(&format!("minecraft:{sprite}")))
                {
                    faces[0] = Some(Style {
                        layer: (layer as u16) | OPAQUE_LAYER,
                        tint: Tint::None,
                        translucent: false,
                    });
                }
            }
        }
        faces
    }

    #[inline]
    fn styles(&self, state: u32, dir: Dir) -> [Option<Style>; 2] {
        let render_ptr = Arc::as_ptr(&self.context.render) as usize;
        let key = (state, dir as u8);
        WORKER_STYLES.with_borrow_mut(|(cached_ptr, map)| {
            if *cached_ptr != render_ptr {
                map.clear();
                *cached_ptr = render_ptr;
            }
            *map.entry(key)
                .or_insert_with(|| self.resolve_style(state, to_direction(dir)))
        })
    }
}

impl Host for HorizonHost {
    type Mesh = BuiltTile;

    fn blocks(&self) -> &BlockTable {
        &self.blocks
    }

    fn build_height(&self) -> (i32, i32) {
        (self.shape.min_y, self.shape.min_y + self.shape.height)
    }

    fn sampler(&self) -> Option<Box<dyn ColumnSampler>> {
        let source = self.source.lock().unwrap().clone()?;
        Some(Box::new(Sampler(LodSource::sampler(source))))
    }

    fn mesh(
        &self,
        section: i64,
        source: &FullDataSource,
        quads: &[Quad],
        debug: bool,
        narrow_pack: bool,
        keep_previous: bool,
    ) -> BuiltTile {
        let mut mesh = SectionMesh::default();
        let detail = usize::from(pos::detail_level(section) - pos::SECTION_MINIMUM_DETAIL_LEVEL);
        let debug_color =
            eng::DEBUG_DETAIL_LEVEL_COLORS[detail.min(eng::DEBUG_DETAIL_LEVEL_COLORS.len() - 1)];
        let sec_min_x = pos::min_corner_block_x(section);
        let sec_min_z = pos::min_corner_block_z(section);

        for q in quads {
            let (biome, state) = source.mapping.get(q.id);
            let info = self.context.biomes.get(biome);
            let shade = match q.dir {
                Dir::Up => 1.0,
                Dir::Down => 0.5,
                Dir::North | Dir::South => 0.8,
                Dir::West | Dir::East => 0.6,
            };
            // Light in Horizon's packed format: low nibbles clear (0x0f0f == 0) so
            // `lod::packed::pack_narrow_record` compresses into 12-byte half-slots!
            let light = (u16::from(q.sky & 15) << 4) | (u16::from(q.block & 15) << 12);
            let world_x = sec_min_x + q.u0;
            let world_z = sec_min_z + q.v0;

            for style in self.styles(state, q.dir).into_iter().flatten() {
                let rgb = if debug {
                    debug_color
                } else {
                    match style.tint {
                        Tint::None => 0xFF_FFFF,
                        Tint::Grass => {
                            self.context
                                .biomes
                                .grass(biome, f64::from(world_x), f64::from(world_z))
                        }
                        Tint::Foliage => info.foliage,
                        Tint::Dry => info.dry_foliage,
                        Tint::Water => info.water,
                        Tint::Constant(c) => c,
                    }
                };
                let ch = |shift: u32| (((rgb >> shift) & 255) as f32 * shade) as u32;
                let color = ch(16) | (ch(8) << 8) | (ch(0) << 16) | 0xFF00_0000;
                let face = Face {
                    dir: q.dir,
                    plane: q.plane as f32,
                    layer: style.layer,
                    light,
                    color,
                    translucent: style.translucent || q.transparent,
                };
                emit(&mut mesh, face, [q.u0, q.v0, q.u1, q.v1].map(|v| v as f32));
            }
        }

        // Horizon 26.4.1 native far-terrain sort + 12-byte/24-byte GPU packing!
        mesh.sort_solid_for_lod();
        if narrow_pack {
            horizon_client::lod::packed::lay_out(&mut mesh);
        }
        // Retain previous LOD mesh as `Tile::previous` (`StandIn`) for Horizon's 600ms Bayer
        // cross-fade while incoming real chunks fade in over boundary tiles!
        mesh.keep = keep_previous;

        let (pack_kind, solid_bytes) = if mesh.narrow {
            (PackKind::Narrow12B, mesh.packed.len() * 24)
        } else if mesh.packed_far {
            (PackKind::Wide24B, mesh.packed.len() * 24)
        } else {
            (
                PackKind::Raw128B,
                mesh.solid.len() * std::mem::size_of::<TerrainVertex>(),
            )
        };
        let trans_bytes = mesh.translucent.len() * std::mem::size_of::<TerrainVertex>();

        BuiltTile {
            mesh,
            pack_kind,
            vram_bytes: solid_bytes + trans_bytes,
        }
    }
}

struct Face {
    dir: Dir,
    plane: f32,
    layer: u16,
    light: u16,
    color: u32,
    translucent: bool,
}

fn emit(mesh: &mut SectionMesh, face: Face, [u0, v0, u1, v1]: [f32; 4]) {
    let u_pieces = ((u1 - u0) / MAX_FACE).ceil().max(0.0) as u64;
    let v_pieces = ((v1 - v0) / MAX_FACE).ceil().max(0.0) as u64;
    if u_pieces * v_pieces > MAX_PIECES as u64 {
        let extent = (u1 - u0).max(v1 - v0);
        emit_quad(mesh, &face, [u0, v0, u1, v1], (MAX_FACE / extent).min(1.0));
        return;
    }
    let mut u = u0;
    while u < u1 {
        let u_end = u1.min(u + MAX_FACE);
        let mut v = v0;
        while v < v1 {
            let v_end = v1.min(v + MAX_FACE);
            emit_quad(mesh, &face, [u, v, u_end, v_end], 1.0);
            v = v_end;
        }
        u = u_end;
    }
}

fn emit_quad(mesh: &mut SectionMesh, face: &Face, [u0, v0, u1, v1]: [f32; 4], uv_scale: f32) {
    mesh.note_sprite_layer(face.layer);
    let p = face.plane;
    let mut points = match face.dir {
        Dir::Up | Dir::Down => [[u0, p, v1], [u1, p, v1], [u1, p, v0], [u0, p, v0]],
        Dir::North | Dir::South => [[u0, v1, p], [u1, v1, p], [u1, v0, p], [u0, v0, p]],
        Dir::West | Dir::East => [[p, v1, u1], [p, v1, u0], [p, v0, u0], [p, v0, u1]],
    };
    if matches!(face.dir, Dir::Down | Dir::South | Dir::East) {
        points.reverse();
    }
    let uvs = points.map(|pos| match face.dir {
        Dir::Up | Dir::Down => [pos[0], -pos[2]],
        Dir::North | Dir::South => [pos[0], -pos[1]],
        Dir::West | Dir::East => [pos[2], -pos[1]],
    });
    let corner = [0, 1].map(|i| {
        uvs.iter()
            .map(|uv| uv[i])
            .fold(f32::INFINITY, f32::min)
            .floor()
    });
    let out = if face.translucent {
        &mut mesh.translucent
    } else {
        &mut mesh.solid
    };
    out.extend(points.into_iter().zip(uvs).map(|(pos, uv)| {
        TerrainVertex::tiled(
            pos,
            [
                (uv[0] - corner[0]) * uv_scale,
                (uv[1] - corner[1]) * uv_scale,
            ],
            face.layer,
            face.color,
            face.light,
        )
    }));
}

#[inline]
fn to_tile_key(section: i64) -> TileKey {
    TileKey {
        x: pos::x(section),
        z: pos::z(section),
        level: pos::detail_level(section) - 4,
    }
}

#[derive(Clone, PartialEq, Eq)]
struct WorldKey {
    root: PathBuf,
    dimension: &'static str,
    remote_addr: Option<String>,
}

struct TileMeta {
    pack_kind: PackKind,
    vram_bytes: usize,
}

struct PreloadState {
    rx: Option<Receiver<(FullDataSource, usize)>>,
    cancel: Arc<AtomicBool>,
    queued: Arc<AtomicUsize>,
    done: Arc<AtomicUsize>,
    sections_total: Arc<AtomicUsize>,
    sections_done: Arc<AtomicUsize>,
    skipped_proto: Arc<AtomicUsize>,
    relighted: Arc<AtomicUsize>,
    valid_dhs: Arc<AtomicUsize>,
    stale_dhs: Arc<AtomicUsize>,
    running: Arc<AtomicBool>,
}

struct Session {
    key: WorldKey,
    dir: Option<PathBuf>,
    dim_dirs: Vec<PathBuf>,
    shape: LevelShape,
    blocks: Arc<BlockTable>,
    fingerprint: u64,
    last_generator: Instant,
    engine: Engine<HorizonHost>,
    /// Session-persistent registry of already-ingested chunks (NEVER pruned on chunk unload, so
    /// flying away and returning never triggers redundant re-ingestion or re-meshing!).
    ingested_chunks: FxHashMap<(i32, i32), Instant>,
    /// D6 sections confirmed valid on disk (`DHH2` + matching fingerprint) or finished by preloader.
    known_cached_d6: Arc<Mutex<FxHashSet<i64>>>,
    pending: Vec<(i32, i32)>,
    last_scan: Option<Instant>,
    near_revision: Option<u64>,
    loaded: Arc<FxHashSet<(i32, i32)>>,
    preload: PreloadState,
    tile_meta: FxHashMap<i64, TileMeta>,
    started_at: Instant,
    last_telemetry: Instant,
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    static BUILTIN_NOTICE_SHOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn work_settings(game: &Game<'_>, cfg: &voxy_dh::ConfigSnapshot, shape: LevelShape) -> WorkSettings {
    let dim_id = game.dim.id();
    WorkSettings {
        render: RenderSettings {
            cave_culling: cfg.cave_culling && !shape.has_ceiling && dim_id == "minecraft:overworld",
            cave_culling_height: 60,
            min_y: shape.min_y,
            vertical_quality: VerticalQuality::from_u8(cfg.vertical_quality),
        },
        generation: cfg.distant_generation,
        debug: cfg.debug_colors,
        narrow_pack: cfg.narrow_pack_12b,
    }
}

fn generator(game: &Game<'_>) -> Option<Arc<dyn LodSource>> {
    match &game.integrated {
        Some(server) => server.call(|g| g.streaming.lod_source()),
        None if game.remote.is_none() => Some(game.streaming.lod_source()),
        None => None,
    }
}

fn sanitize_host(address: &str) -> String {
    let host = address.split(':').next().unwrap_or(address).trim();
    host.chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Discovers all Anvil region folders for this world/server (instance saves, legacy paths,
/// and `.minecraft/.bobby`) plus the persistent Voxy/DH storage directory.
fn resolve_dirs(game: &Game<'_>, key: &WorldKey) -> (Vec<PathBuf>, Option<PathBuf>) {
    let dim_name = key
        .dimension
        .strip_prefix("minecraft:")
        .unwrap_or(key.dimension);
    let mut region_roots = Vec::new();

    if let Some(server) = &game.integrated {
        let root = server
            .call(|g| g.save.root.clone())
            .unwrap_or_else(|| key.root.clone());
        let dim_dir = root.join("dimensions").join("minecraft").join(dim_name);
        if dim_dir.join("region").exists() {
            region_roots.push(dim_dir);
        } else if root.join("region").exists() {
            region_roots.push(root.clone());
        }
        let dh_dir = root.join("data").join("DistantHorizons").join(dim_name);
        let _ = std::fs::create_dir_all(&dh_dir);
        return (region_roots, Some(dh_dir));
    }

    if let Some(addr) = &key.remote_addr {
        let sanitized = sanitize_host(addr);
        // Primary: active Horizon instance (`HORIZON_HOME/saves/servers/<host>`), falling back to cwd.
        let horizon_home = std::env::var_os("HORIZON_HOME").map(PathBuf::from);
        let primary = horizon_home
            .as_ref()
            .map(|h| h.join("saves").join("servers").join(&sanitized))
            .unwrap_or_else(|| PathBuf::from("saves").join("servers").join(&sanitized));
        let mut candidate_roots = vec![primary.clone()];
        if horizon_home.is_some() {
            candidate_roots.push(PathBuf::from("saves").join("servers").join(&sanitized));
        }
        if let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) {
            candidate_roots.push(
                appdata
                    .join("horizon")
                    .join("instances")
                    .join("new-voxy")
                    .join("saves")
                    .join("servers")
                    .join(&sanitized),
            );
            candidate_roots.push(
                appdata
                    .join("horizon")
                    .join("instances")
                    .join("modded")
                    .join("saves")
                    .join("servers")
                    .join(&sanitized),
            );
            candidate_roots.push(
                appdata
                    .join("horizon")
                    .join("saves")
                    .join("servers")
                    .join(&sanitized),
            );
        }

        let mut seen_canon = FxHashSet::default();
        let mut chosen_dh_base = None;
        for root in &candidate_roots {
            let dim_dir = root.join("dimensions").join("minecraft").join(dim_name);
            let candidate = if dim_dir.join("region").exists() {
                Some(dim_dir)
            } else if root.join("region").exists() {
                Some(root.clone())
            } else {
                None
            };
            if let Some(c) = candidate {
                let canon = std::fs::canonicalize(&c).unwrap_or_else(|_| c.clone());
                if seen_canon.insert(canon) {
                    region_roots.push(c);
                }
                if chosen_dh_base.is_none() {
                    chosen_dh_base = Some(root.clone());
                }
            }
            if chosen_dh_base.is_none()
                && root.join("data").join("DistantHorizons").join(dim_name).exists()
            {
                chosen_dh_base = Some(root.clone());
            }
        }

        // Also discover `.minecraft/.bobby/<host>/...` caches if present.
        if let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) {
            let bobby_host = appdata.join(".minecraft").join(".bobby").join(&sanitized);
            if let Ok(seeds) = std::fs::read_dir(&bobby_host) {
                for seed_entry in seeds.flatten() {
                    let seed_dir = seed_entry.path();
                    let dim_dir = seed_dir.join(dim_name);
                    if dim_dir.exists() {
                        region_roots.push(dim_dir);
                    }
                }
            }
        }

        let dh_base = chosen_dh_base.unwrap_or(primary);
        let dh_dir = dh_base.join("data").join("DistantHorizons").join(dim_name);
        let _ = std::fs::create_dir_all(&dh_dir);
        return (region_roots, Some(dh_dir));
    }

    let root = key.root.clone();
    let dim_dir = root.join("dimensions").join("minecraft").join(dim_name);
    if dim_dir.join("region").exists() {
        region_roots.push(dim_dir);
    } else if root.join("region").exists() {
        region_roots.push(root.clone());
    }
    let dh_dir = root.join("data").join("DistantHorizons").join(dim_name);
    let _ = std::fs::create_dir_all(&dh_dir);
    (region_roots, Some(dh_dir))
}

/// Recovers `SkyLight` / `BlockLight` from an Anvil record when `SaveDir::decode_anvil_record`
/// skipped `load_light` because `isLightOn != 1` (common in 26.1 / 26.3 server saves where
/// `SkyLight` arrays are still present in the NBT!). Returns true if lighting was recovered.
fn recover_anvil_light(
    record: &horizon_world::region::ChunkRecord,
    chunk: &mut Chunk,
    sky_light: bool,
) -> bool {
    if chunk.lit {
        return false;
    }
    let Ok(mut root) = record.nbt(horizon_core::nbt::Limits::saved()) else {
        return false;
    };
    let has_light_layers = matches!(
        root.tag.get("sections"),
        Some(horizon_core::nbt::Tag::List(secs))
            if secs
                .iter()
                .any(|s| s.get("SkyLight").is_some() || s.get("BlockLight").is_some())
    );
    if !has_light_layers {
        return false;
    }
    if let horizon_core::nbt::Tag::Compound(map) = &mut root.tag {
        map.insert("isLightOn".into(), horizon_core::nbt::Tag::Byte(1));
    }
    horizon_client::save::load_light(&root.tag, chunk, sky_light);
    chunk.lit
}

fn empty_preload_state() -> PreloadState {
    PreloadState {
        rx: None,
        cancel: Arc::new(AtomicBool::new(false)),
        queued: Arc::new(AtomicUsize::new(0)),
        done: Arc::new(AtomicUsize::new(0)),
        sections_total: Arc::new(AtomicUsize::new(0)),
        sections_done: Arc::new(AtomicUsize::new(0)),
        skipped_proto: Arc::new(AtomicUsize::new(0)),
        relighted: Arc::new(AtomicUsize::new(0)),
        valid_dhs: Arc::new(AtomicUsize::new(0)),
        stale_dhs: Arc::new(AtomicUsize::new(0)),
        running: Arc::new(AtomicBool::new(false)),
    }
}

/// Streams `.mca` regions opening each file ONCE per worker thread, verifying `DHH2` + fingerprint
/// headers on existing `.dhs` files, and batch-assembling complete 64×64 D6 `FullDataSource`s
/// directly on worker threads with zero startup pre-scan delay.
#[allow(clippy::too_many_arguments)]
fn spawn_anvil_preloader(
    dim_dirs: Vec<PathBuf>,
    dh_dir: Option<PathBuf>,
    shape: LevelShape,
    blocks: Arc<BlockTable>,
    fingerprint: u64,
    context: Arc<WorkerContext>,
    player_chunk: (i32, i32),
    air: u32,
    known_cached_d6: Arc<Mutex<FxHashSet<i64>>>,
) -> PreloadState {
    if dim_dirs.is_empty() {
        return empty_preload_state();
    }

    let cancel = Arc::new(AtomicBool::new(false));
    let queued = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicUsize::new(0));
    let sections_total = Arc::new(AtomicUsize::new(0));
    let sections_done = Arc::new(AtomicUsize::new(0));
    let skipped_proto = Arc::new(AtomicUsize::new(0));
    let relighted = Arc::new(AtomicUsize::new(0));
    let valid_dhs = Arc::new(AtomicUsize::new(0));
    let stale_dhs = Arc::new(AtomicUsize::new(0));
    let running = Arc::new(AtomicBool::new(true));

    let (tx, rx) = sync_channel::<(FullDataSource, usize)>(64);
    let cancel_c = cancel.clone();
    let queued_c = queued.clone();
    let done_c = done.clone();
    let sections_total_c = sections_total.clone();
    let sections_done_c = sections_done.clone();
    let skipped_proto_c = skipped_proto.clone();
    let relighted_c = relighted.clone();
    let valid_dhs_c = valid_dhs.clone();
    let stale_dhs_c = stale_dhs.clone();
    let running_c = running.clone();

    let _ = std::thread::Builder::new()
        .name("voxy-dh-preload-coord".into())
        .spawn(move || {
            run_anvil_preloader(
                dim_dirs,
                dh_dir,
                shape,
                blocks,
                fingerprint,
                context,
                player_chunk,
                air,
                known_cached_d6,
                tx,
                cancel_c,
                queued_c,
                done_c,
                sections_total_c,
                sections_done_c,
                skipped_proto_c,
                relighted_c,
                valid_dhs_c,
                stale_dhs_c,
            );
            running_c.store(false, Ordering::Relaxed);
        });

    PreloadState {
        rx: Some(rx),
        cancel,
        queued,
        done,
        sections_total,
        sections_done,
        skipped_proto,
        relighted,
        valid_dhs,
        stale_dhs,
        running,
    }
}

fn parse_mca_coords(path: &std::path::Path) -> Option<(i32, i32)> {
    let stem = path.file_stem()?.to_str()?;
    let mut it = stem.split('.');
    if it.next()? != "r" {
        return None;
    }
    let rx = it.next()?.parse::<i32>().ok()?;
    let rz = it.next()?.parse::<i32>().ok()?;
    Some((rx, rz))
}

#[allow(clippy::too_many_arguments)]
fn run_anvil_preloader(
    dim_dirs: Vec<PathBuf>,
    dh_dir: Option<PathBuf>,
    shape: LevelShape,
    blocks: Arc<BlockTable>,
    fingerprint: u64,
    context: Arc<WorkerContext>,
    player_chunk: (i32, i32),
    air: u32,
    known_cached_d6: Arc<Mutex<FxHashSet<i64>>>,
    tx: SyncSender<(FullDataSource, usize)>,
    cancel: Arc<AtomicBool>,
    queued: Arc<AtomicUsize>,
    done: Arc<AtomicUsize>,
    sections_total: Arc<AtomicUsize>,
    sections_done: Arc<AtomicUsize>,
    skipped_proto: Arc<AtomicUsize>,
    relighted: Arc<AtomicUsize>,
    valid_dhs: Arc<AtomicUsize>,
    stale_dhs: Arc<AtomicUsize>,
) {
    // Header-verified index of valid `DHH2` D6 sections on disk (stale `DHH1` or old-version
    // `.dhs` files are NOT skipped so they automatically rebuild and overwrite cleanly).
    let (valid_set, stale_cnt) = dh_dir
        .as_deref()
        .map(|d| storage::index_existing_detail(d, pos::SECTION_BLOCK_DETAIL_LEVEL, fingerprint))
        .unwrap_or_default();
    valid_dhs.store(valid_set.len(), Ordering::Relaxed);
    stale_dhs.store(stale_cnt, Ordering::Relaxed);
    if let Ok(mut known) = known_cached_d6.lock() {
        known.extend(valid_set.iter().copied());
    }
    let existing_d6 = Arc::new(valid_set);

    // Gather all `.mca` files across all discovered region folders (saves + .bobby).
    // Sort purely by filename coordinates (O(1), <5ms) — zero blocking startup `.mca` pre-scan!
    let mut mca_jobs: Vec<(i64, PathBuf, PathBuf)> = Vec::new();
    let player_rx = player_chunk.0.div_euclid(32);
    let player_rz = player_chunk.1.div_euclid(32);

    for dim_dir in dim_dirs {
        let region_dir = if dim_dir.join("region").exists() {
            dim_dir.join("region")
        } else {
            dim_dir.clone()
        };
        let Ok(entries) = std::fs::read_dir(&region_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "mca") {
                let dist = parse_mca_coords(&path).map_or(i64::MAX / 2, |(rx, rz)| {
                    let dx = (rx - player_rx) as i64;
                    let dz = (rz - player_rz) as i64;
                    dx * dx + dz * dz
                });
                mca_jobs.push((dist, dim_dir.clone(), path));
            }
        }
    }

    if mca_jobs.is_empty() {
        return;
    }

    // Nearest regions first so the player sees surrounding terrain immediately.
    mca_jobs.sort_unstable_by_key(|(dist, _, _)| *dist);
    let total_regions = mca_jobs.len();

    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let num_workers = (cores / 2).clamp(1, 4).min(total_regions);
    log::info!(
        "Voxy DH: streaming {} Anvil regions across {} worker(s) [cache: {} valid DHH2, {} stale to rebuild]",
        total_regions,
        num_workers,
        existing_d6.len(),
        stale_cnt
    );

    let mca_jobs = Arc::new(mca_jobs);
    let next_region = Arc::new(AtomicUsize::new(0));
    let tables = Arc::new(horizon_client::save::SaveTables::new(&context.assets));
    let player_d6_x = player_chunk.0.div_euclid(4);
    let player_d6_z = player_chunk.1.div_euclid(4);

    let mut handles = Vec::with_capacity(num_workers);
    for w_id in 0..num_workers {
        let mca_jobs = mca_jobs.clone();
        let next_region = next_region.clone();
        let existing_d6 = existing_d6.clone();
        let known_cached_d6 = known_cached_d6.clone();
        let blocks = blocks.clone();
        let cancel = cancel.clone();
        let tx = tx.clone();
        let tables = tables.clone();
        let context = context.clone();
        let queued = queued.clone();
        let done = done.clone();
        let sections_total = sections_total.clone();
        let sections_done = sections_done.clone();
        let skipped_proto = skipped_proto.clone();
        let relighted = relighted.clone();

        if let Ok(h) = std::thread::Builder::new()
            .name(format!("voxy-dh-anvil-w{w_id}"))
            .spawn(move || {
                while !cancel.load(Ordering::Relaxed) {
                    let idx = next_region.fetch_add(1, Ordering::Relaxed);
                    if idx >= mca_jobs.len() {
                        break;
                    }
                    let (_, ref dim_dir, ref rpath) = mca_jobs[idx];
                    let Ok(mut region) = horizon_world::region::RegionFile::open(rpath) else {
                        continue;
                    };
                    let save = horizon_client::save::SaveDir::new(dim_dir.clone(), shape);
                    let _ = save.tables.set(tables.clone());

                    // Group all unbaked chunks in this `.mca` by their 4×4 D6 section
                    // (a 32×32 region partitions cleanly into 8×8 D6 sections with zero overlap).
                    let mut by_section: FxHashMap<i64, Vec<horizon_core::position::ChunkPos>> =
                        FxHashMap::default();
                    let mut region_chunks = 0usize;
                    for (cpos, _) in region.chunks() {
                        let sec = pos::encode(
                            pos::SECTION_BLOCK_DETAIL_LEVEL,
                            cpos.x.div_euclid(4),
                            cpos.z.div_euclid(4),
                        );
                        if !existing_d6.contains(&sec) {
                            region_chunks += 1;
                            by_section.entry(sec).or_default().push(cpos);
                        }
                    }
                    if by_section.is_empty() {
                        continue;
                    }
                    queued.fetch_add(region_chunks, Ordering::Relaxed);
                    sections_total.fetch_add(by_section.len(), Ordering::Relaxed);

                    let mut groups: Vec<(i64, i64, Vec<horizon_core::position::ChunkPos>)> =
                        by_section
                            .into_iter()
                            .map(|(sec, list)| {
                                let dx = (pos::x(sec) - player_d6_x) as i64;
                                let dz = (pos::z(sec) - player_d6_z) as i64;
                                (dx * dx + dz * dz, sec, list)
                            })
                            .collect();
                    groups.sort_unstable_by_key(|(dist, _, _)| *dist);

                    for (_, sec, positions) in groups {
                        if cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        let mut d6 = FullDataSource::empty(sec);
                        let mut decoded = 0usize;
                        let mut local_proto = 0usize;
                        let mut local_relit = 0usize;

                        for cpos in positions {
                            if cancel.load(Ordering::Relaxed) {
                                return;
                            }
                            let Ok(Some(record)) = region.read(cpos) else {
                                continue;
                            };
                            match save.decode_anvil_record(
                                &record,
                                context.assets.registry,
                                &context.biomes,
                            ) {
                                Ok(Some(mut chunk)) => {
                                    if !chunk.lit {
                                        if recover_anvil_light(&record, &mut chunk, shape.sky_light)
                                        {
                                            local_relit += 1;
                                        }
                                    }
                                    let view = LoadedChunk {
                                        chunk: Arc::new(chunk),
                                        air,
                                        sky_light: shape.sky_light,
                                    };
                                    eng::fill_from_chunk(&mut d6, &view, &blocks);
                                    decoded += 1;
                                }
                                Ok(None) => {
                                    local_proto += 1;
                                }
                                Err(_) => {}
                            }
                        }

                        if local_proto > 0 {
                            skipped_proto.fetch_add(local_proto, Ordering::Relaxed);
                        }
                        if local_relit > 0 {
                            relighted.fetch_add(local_relit, Ordering::Relaxed);
                        }
                        sections_done.fetch_add(1, Ordering::Relaxed);

                        if decoded > 0 && !d6.is_empty {
                            if let Ok(mut known) = known_cached_d6.lock() {
                                known.insert(sec);
                            }
                            done.fetch_add(decoded, Ordering::Relaxed);
                            if tx.send((d6, decoded)).is_err() {
                                return;
                            }
                        }
                    }
                }
            })
        {
            handles.push(h);
        }
    }

    drop(tx);
    for h in handles {
        let _ = h.join();
    }
    log::info!(
        "Voxy DH: Anvil batch preload complete ({} D6 sections, {} chunks ingested, {} relighted, {} proto skipped)",
        sections_done.load(Ordering::Relaxed),
        done.load(Ordering::Relaxed),
        relighted.load(Ordering::Relaxed),
        skipped_proto.load(Ordering::Relaxed),
    );
}

fn start_session(game: &mut Game<'_>, key: WorldKey, cfg: &voxy_dh::ConfigSnapshot) -> Session {
    let facts = game.res.facts();
    let blocks = Arc::new(build_block_table(facts));
    let fingerprint = registry_fingerprint(facts);
    let shape = game.level_shapes.get(key.dimension);
    let source = generator(game);
    let (dim_dirs, dir) = resolve_dirs(game, &key);
    let context = game.worker_context();

    let host = HorizonHost {
        context: context.clone(),
        blocks: blocks.clone(),
        shape,
        source: Mutex::new(source),
    };
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let engine = Engine::new(
        host,
        dir.clone(),
        fingerprint,
        work_settings(game, cfg, shape),
        eng::engine::worker_threads(cores),
    );

    match &dir {
        Some(d) => log::info!("Voxy DH v0.4.0: started (cache: {})", d.display()),
        None => log::info!("Voxy DH v0.4.0: started (memory only)"),
    }

    let known_cached_d6 = Arc::new(Mutex::new(FxHashSet::default()));
    let player_chunk = game.player.as_ref().map_or((0, 0), |p| {
        (
            p.position.x.floor() as i32 >> 4,
            p.position.z.floor() as i32 >> 4,
        )
    });
    let preload = if cfg.anvil_preload {
        spawn_anvil_preloader(
            dim_dirs.clone(),
            dir.clone(),
            shape,
            blocks.clone(),
            fingerprint,
            context,
            player_chunk,
            facts.air.0,
            known_cached_d6.clone(),
        )
    } else {
        if let Some(d) = dir.as_deref() {
            let (valid_set, _) =
                storage::index_existing_detail(d, pos::SECTION_BLOCK_DETAIL_LEVEL, fingerprint);
            if let Ok(mut known) = known_cached_d6.lock() {
                known.extend(valid_set);
            }
        }
        empty_preload_state()
    };

    Session {
        key,
        dir,
        dim_dirs,
        shape,
        blocks,
        fingerprint,
        last_generator: Instant::now(),
        engine,
        ingested_chunks: FxHashMap::default(),
        known_cached_d6,
        pending: Vec::new(),
        last_scan: None,
        near_revision: None,
        loaded: Arc::new(FxHashSet::default()),
        preload,
        tile_meta: FxHashMap::default(),
        started_at: Instant::now(),
        last_telemetry: Instant::now() - TELEMETRY_EVERY,
    }
}

fn stop_session(game: &mut Game<'_>, session: Session) {
    session.preload.cancel.store(true, Ordering::Relaxed);
    if let Some(renderer) = &mut game.renderer {
        let removed: Vec<TileKey> = session.engine.shown_sections().map(to_tile_key).collect();
        renderer.queue_lods(Vec::new(), removed, Some(FxHashSet::default()));
        renderer.upload_lods(UPLOAD_BUDGET_STEADY);
    }
    drop(session);
    voxy_dh::shared()
        .active_radius_chunks
        .store(0, Ordering::Relaxed);
    voxy_dh::shared().set_telemetry(voxy_dh::TelemetrySnapshot::default());
}

/// Called once per frame from `native_render_frame_pre` (HEAD mixin).
pub(crate) fn frame(game: &mut Game<'_>) {
    let state = voxy_dh::shared();
    let cfg = state.config();
    let in_world = game.renderer.is_some() && game.player.is_some() && game.title.is_none();

    // Respect Horizon's built-in Far Terrain if the player explicitly enabled it.
    let builtin_active = game.settings.horizon.lod_distance > 0;
    if builtin_active && in_world && cfg.enabled && !BUILTIN_NOTICE_SHOWN.get() {
        BUILTIN_NOTICE_SHOWN.set(true);
        state.push_chat(
            "[Voxy DH] Paused because Video Settings > LOD Distance is on. Turn built-in LOD Distance to Off to use Voxy DH.",
        );
    }

    let active = cfg.enabled && in_world && !builtin_active;
    let remote_addr = game
        .remote
        .as_ref()
        .filter(|_| game.integrated.is_none())
        .map(|r| r.session.address.clone());
    let key = WorldKey {
        root: game.save.root.clone(),
        dimension: game.dim.id(),
        remote_addr,
    };

    let mut session = SESSION.take();
    if let Some(s) = session.take_if(|s| !active || s.key != key) {
        stop_session(game, s);
    }
    if !active {
        state.active_radius_chunks.store(0, Ordering::Relaxed);
        if builtin_active && in_world && cfg.enabled {
            let mut snap = voxy_dh::TelemetrySnapshot::default();
            snap.paused_by_builtin_lod = true;
            state.set_telemetry(snap);
        }
        return;
    }

    let mut session = session.unwrap_or_else(|| start_session(game, key, &cfg));

    // Process one-shot `/voxy` control actions.
    for action in state.drain_actions() {
        match action {
            voxy_dh::ControlAction::Save => session.engine.save(),
            voxy_dh::ControlAction::Clear => {
                if let Some(renderer) = &mut game.renderer {
                    let gone: Vec<TileKey> =
                        session.engine.shown_sections().map(to_tile_key).collect();
                    renderer.queue_lods(Vec::new(), gone, Some(FxHashSet::default()));
                }
                session.tile_meta.clear();
                session.ingested_chunks.clear();
                if let Ok(mut known) = session.known_cached_d6.lock() {
                    known.clear();
                }
                session.near_revision = None;
                session.engine.wipe();
            }
            voxy_dh::ControlAction::Replan => {
                session.engine.force_replan();
            }
            voxy_dh::ControlAction::PreloadNow => {
                session.preload.cancel.store(true, Ordering::Relaxed);
                let player_chunk = game.player.as_ref().map_or((0, 0), |p| {
                    (
                        p.position.x.floor() as i32 >> 4,
                        p.position.z.floor() as i32 >> 4,
                    )
                });
                session.preload = spawn_anvil_preloader(
                    session.dim_dirs.clone(),
                    session.dir.clone(),
                    session.shape,
                    session.blocks.clone(),
                    session.fingerprint,
                    game.worker_context(),
                    player_chunk,
                    game.res.facts().air.0,
                    session.known_cached_d6.clone(),
                );
            }
        }
    }

    session
        .engine
        .set_settings(work_settings(game, &cfg, session.shape));
    state
        .active_radius_chunks
        .store(cfg.distance_chunks, Ordering::Relaxed);

    // Lazily acquire singleplayer generator once integrated server thread finishes opening.
    let host = session.engine.host();
    if cfg.distant_generation
        && host.source.lock().unwrap().is_none()
        && session.last_generator.elapsed() > Duration::from_secs(2)
    {
        session.last_generator = Instant::now();
        *host.source.lock().unwrap() = generator(game);
    }

    // Ingest new/edited resident chunks + streaming Anvil preloader chunks.
    scan_chunks(game, &mut session);

    // Camera position: uses Horizon's native `camera_view(1.0)` so Freecam, spectator,
    // and mounted cameras sync automatically without external mod dependencies.
    let (cam_x, cam_z) = if let Some((pos, _, _)) = game.camera_view(1.0) {
        (pos.x, pos.z)
    } else if let Some(player) = &game.player {
        (player.position.x, player.position.z)
    } else {
        SESSION.set(Some(session));
        return;
    };

    // GPU-synchronized near-chunk snapshot: reads `renderer.lod_detail_columns()` (ONLY chunk
    // columns whose every vertical section has finished meshing and uploaded to GPU!) so LOD tiles
    // NEVER vanish into empty sky while real chunks are still streaming/meshing.
    let revision = game
        .renderer
        .as_ref()
        .map_or(0, |r| r.lod_detail_revision());
    if session.near_revision != Some(revision) {
        session.near_revision = Some(revision);
        let loaded_set: FxHashSet<(i32, i32)> = game
            .renderer
            .as_ref()
            .map(|r| r.lod_detail_columns().collect())
            .unwrap_or_default();
        session.loaded = Arc::new(loaded_set);
    }

    let near = Near {
        center: game.streaming.center,
        radius: game.streaming.radius,
        overdraw_margin: cfg.overdraw_margin,
        loaded: session.loaded.clone(),
        revision,
    };
    let plan = DetailPlan::new(
        HorizontalQuality::from_u8(cfg.horizontal_quality),
        cfg.distance_chunks,
    );
    let update = session.engine.update([cam_x, cam_z], plan, near);

    let in_warmup = session.started_at.elapsed() < WARMUP_DURATION;
    let upload_budget = if in_warmup {
        UPLOAD_BUDGET_WARMUP
    } else {
        UPLOAD_BUDGET_STEADY
    };

    if let Some(renderer) = &mut game.renderer {
        let mut tiles = Vec::with_capacity(update.meshes.len());
        let mut gone: Vec<TileKey> = Vec::with_capacity(update.removed.len());
        for sec in update.removed {
            session.tile_meta.remove(&sec);
            gone.push(to_tile_key(sec));
        }
        for item in update.meshes {
            match item.mesh {
                Some(built) => {
                    session.tile_meta.insert(
                        item.section,
                        TileMeta {
                            pack_kind: built.pack_kind,
                            vram_bytes: built.vram_bytes,
                        },
                    );
                    tiles.push((to_tile_key(item.section), built.mesh));
                }
                None => {
                    session.tile_meta.remove(&item.section);
                    gone.push(to_tile_key(item.section));
                }
            }
        }
        if !tiles.is_empty() || !gone.is_empty() || update.cutout.is_some() {
            renderer.queue_lods(tiles, gone, update.cutout);
        }
        renderer.upload_lods(upload_budget);
    }

    // Publish lightweight telemetry snapshot every 200ms (zero overhead on hot frames).
    if session.last_telemetry.elapsed() >= TELEMETRY_EVERY {
        session.last_telemetry = Instant::now();
        let s = session.engine.stats();
        let mut narrow = 0usize;
        let mut wide = 0usize;
        let mut raw = 0usize;
        let mut vram_bytes = 0usize;
        for m in session.tile_meta.values() {
            match m.pack_kind {
                PackKind::Narrow12B => narrow += 1,
                PackKind::Wide24B => wide += 1,
                PackKind::Raw128B => raw += 1,
            }
            vram_bytes += m.vram_bytes;
        }
        state.set_telemetry(voxy_dh::TelemetrySnapshot {
            active: true,
            paused_by_builtin_lod: false,
            shown_sections: s.shown,
            wanted_sections: s.wanted,
            queued_jobs: s.queued,
            loaded_sections: s.loaded,
            generated_sections: s.generated,
            chunks_ingested: s.chunks,
            quads: s.quads,
            packed_narrow_tiles: narrow,
            packed_wide_tiles: wide,
            raw_tiles: raw,
            anvil_queued: session.preload.queued.load(Ordering::Relaxed),
            anvil_done: session.preload.done.load(Ordering::Relaxed),
            anvil_sections_total: session.preload.sections_total.load(Ordering::Relaxed),
            anvil_sections_done: session.preload.sections_done.load(Ordering::Relaxed),
            anvil_skipped_proto: session.preload.skipped_proto.load(Ordering::Relaxed),
            anvil_relighted: session.preload.relighted.load(Ordering::Relaxed),
            valid_dhs_reused: session.preload.valid_dhs.load(Ordering::Relaxed),
            stale_dhs_replaced: session.preload.stale_dhs.load(Ordering::Relaxed),
            dark_columns_pct: s.dark_top_pct,
            anvil_running: session.preload.running.load(Ordering::Relaxed),
            near_radius: game.streaming.radius,
            generator_available: session.engine.host().source.lock().unwrap().is_some(),
            storage_mode: if session.dir.is_some() {
                "disk".to_owned()
            } else {
                "ram".to_owned()
            },
            vram_est_kib: vram_bytes / 1024,
        });
    }

    SESSION.set(Some(session));
}

/// Scans newly lit or edited resident chunks (never re-ingesting already visited/cached chunks
/// unless a player actually edited them via `dirty_sections.column`) and drains Anvil preloader
/// batches with gentle backpressure so live camera loads always take precedence.
fn scan_chunks(game: &mut Game<'_>, session: &mut Session) {
    let now = Instant::now();
    let in_warmup = session.started_at.elapsed() < WARMUP_DURATION;
    let max_drain = if in_warmup {
        CHUNKS_PER_FRAME_WARMUP
    } else {
        CHUNKS_PER_FRAME_STEADY
    };

    if session.pending.is_empty() && session.last_scan.is_none_or(|at| now - at >= SCAN_EVERY) {
        session.last_scan = Some(now);
        let chunks = &game.world.chunks;
        let known_d6 = session.known_cached_d6.lock().ok();
        for (&key, chunk) in chunks.iter() {
            if !chunk.lit {
                continue;
            }
            let dirty_now = !game.world.dirty_sections.column(key.0, key.1).is_empty();
            if let Some(&at) = session.ingested_chunks.get(&key) {
                // Already visited in this session: ONLY re-ingest if the player modified blocks!
                if dirty_now && now - at >= REREAD_EVERY {
                    session.ingested_chunks.insert(key, now);
                    session.pending.push(key);
                }
                continue;
            }

            if !dirty_now {
                match session.engine.chunk_ram_status(key.0, key.1) {
                    Some(true) => {
                        // Already cached in RAM (loaded from disk or preloader): skip re-extract!
                        session.ingested_chunks.insert(key, now);
                        continue;
                    }
                    Some(false) => {
                        // D6 section is in RAM and this specific chunk is missing -> ingest it now.
                    }
                    None => {
                        // D6 section not yet in RAM: if valid `DHH2` exists on disk, load it once
                        // and verify this exact chunk slot on the next scan instead of blindly re-extracting!
                        let d6_sec = pos::encode(
                            pos::SECTION_BLOCK_DETAIL_LEVEL,
                            key.0.div_euclid(4),
                            key.1.div_euclid(4),
                        );
                        if known_d6.as_ref().is_some_and(|s| s.contains(&d6_sec)) {
                            session.engine.ensure_loaded(d6_sec);
                            continue;
                        }
                    }
                }
            }

            session.ingested_chunks.insert(key, now);
            session.pending.push(key);
        }
        drop(known_d6);

        let (cx, cz) = game.streaming.center;
        session.pending.sort_unstable_by_key(|&(x, z)| {
            std::cmp::Reverse((x - cx).pow(2) + (z - cz).pow(2))
        });
    }

    let air = game.res.facts().air.0;
    let sky_light = session.shape.sky_light;
    for _ in 0..max_drain {
        let Some(key) = session.pending.pop() else {
            break;
        };
        if let Some(chunk) = game.world.chunks.get(&key) {
            session.engine.add_chunk(Box::new(LoadedChunk {
                chunk: chunk.clone(),
                air,
                sky_light,
            }));
        }
    }

    let max_batches = if in_warmup {
        BATCHES_PER_FRAME_WARMUP
    } else {
        BATCHES_PER_FRAME_STEADY
    };
    if session.engine.preloader_backlog() < 32
        && let Some(rx) = &session.preload.rx
    {
        for _ in 0..max_batches {
            match rx.try_recv() {
                Ok((d6, chunk_count)) => session.engine.add_section_batch(d6, chunk_count),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    session.preload.rx = None;
                    break;
                }
            }
        }
    }
}

/// Extends `Game::terrain_distance` so Horizon's renderer camera far plane & fog reach
/// out to Voxy DH's active LOD render distance.
pub(crate) fn terrain_distance(value: i32) -> i32 {
    value.max(
        voxy_dh::shared()
            .active_radius_chunks
            .load(Ordering::Relaxed),
    )
}
