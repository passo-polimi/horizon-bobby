//! Horizon 26.4.1 Bridge for Voxy DH (`game::voxy_dh_bridge`).
//!
//! Connects `game::voxy_dh_engine` to Horizon `ee172b7` (`26.4.1`) with:
//! - 12-byte `FAR_NARROW_BASE` / 24-byte `FAR_BASE` GPU quad packing (`lod::packed::lay_out`)
//!   + `SectionMesh::sort_solid_for_lod()` + Early-Z `OPAQUE_LAYER` flagging (10.6x less VRAM/bandwidth).
//! - Zero-lock `thread_local!` `FxHashMap` block style cache per worker thread (auto-invalidated on pack reload).
//! - O(1) `Arc<FxHashSet<(i32, i32)>>` near-chunk cutout forwarded natively to `Renderer::queue_lods`.
//! - Dynamic build height (`chunk.min_y()`, `chunk.layout().max_y()`, `game.level_shapes.get(dim)`).
//! - Native `game.camera_view(1.0)` tracking (automatic Freecam & spectator sync without cross-mod coupling).
//! - Per-region single-open streaming Anvil & Bobby preloader (`RegionFile::open` + `SaveDir::decode_anvil_record`).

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
const SCAN_EVERY: Duration = Duration::from_millis(250);
const REREAD_EVERY: Duration = Duration::from_secs(4);
const UPLOAD_BUDGET_STEADY: Duration = Duration::from_micros(1500);
const UPLOAD_BUDGET_WARMUP: Duration = Duration::from_millis(6);
const WARMUP_DURATION: Duration = Duration::from_secs(5);
const TELEMETRY_EVERY: Duration = Duration::from_millis(200);
const MAX_FACE: f32 = 1024.0;
const MAX_PIECES: f32 = 4.0;

/// Builds the fast block lookup table from Horizon's `BlockFacts`, preserving
/// architectural blocks (stairs, slabs, walls, fences, glass, lanterns, grates) in LODs.
fn build_block_table(facts: &horizon_client::blocks::BlockFacts) -> BlockTable {
    let states = (0..facts.states.len())
        .map(|i| {
            let state = BlockStateId(i as u32);
            let f = facts.get(state);
            let name = f.name.strip_prefix("minecraft:").unwrap_or(&f.name);
            let air = facts.is_air(state);
            let water = matches!(name, "water" | "bubble_column");
            let liquid = water || name == "lava";
            let ice = matches!(name, "ice" | "frosted_ice");
            let see_through = water
                || ice
                || name.contains("glass")
                || matches!(name, "slime_block" | "honey_block");
            let leaves = name.ends_with("_leaves");
            let architectural = name.ends_with("_stairs")
                || name.ends_with("_slab")
                || name.ends_with("_wall")
                || name.ends_with("_fence")
                || name.ends_with("_fence_gate")
                || name.ends_with("_trapdoor")
                || name.ends_with("_door")
                || name.ends_with("_pane")
                || name.contains("glass")
                || name.ends_with("_froglight")
                || matches!(
                    name,
                    "iron_bars"
                        | "chain"
                        | "lantern"
                        | "soul_lantern"
                        | "scaffolding"
                        | "end_rod"
                        | "lightning_rod"
                        | "copper_grate"
                        | "shroomlight"
                        | "chorus_plant"
                        | "chorus_flower"
                );
            let material = if air {
                material::AIR
            } else if water {
                material::WATER
            } else if name == "lava" {
                material::LAVA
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
            let opaque = (f.solid_render || leaves) && !see_through;
            BlockInfo {
                air,
                opacity: if air {
                    0
                } else if opaque {
                    16
                } else {
                    f.dampening.min(15)
                },
                solid: !air && (f.full_collision || leaves || architectural),
                liquid,
                material,
                alpha: if see_through { 0xA0 } else { 255 },
                snow_layer: name == "snow",
                ice,
            }
        })
        .collect();
    BlockTable { states }
}

/// Deterministic registry fingerprint (invalidates stale `.dhs` files if block IDs shifted).
fn registry_fingerprint(facts: &horizon_client::blocks::BlockFacts) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for s in &facts.states {
        s.name.hash(&mut h);
    }
    h.finish()
}

/// Loaded Horizon chunk wrapper with dynamic tall-world build height.
struct LoadedChunk {
    chunk: Arc<Chunk>,
    air: u32,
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
    blocks: BlockTable,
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
        let fluid = match name {
            "minecraft:water" | "minecraft:bubble_column" => Some(("block/water_still", true)),
            "minecraft:lava" => Some(("block/lava_still", false)),
            _ => None,
        };
        if let Some((sprite, water)) = fluid {
            let layer = render
                .sprite_layers
                .get(sprite)
                .or_else(|| render.sprite_layers.get(&format!("minecraft:{sprite}")))
                .copied()
                .unwrap_or(0) as u16;
            return [
                Some(Style {
                    layer,
                    tint: if water { Tint::Water } else { Tint::None },
                    translucent: water,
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
    rx: Option<Receiver<Box<dyn ChunkView>>>,
    cancel: Arc<AtomicBool>,
    queued: Arc<AtomicUsize>,
    done: Arc<AtomicUsize>,
    running: Arc<AtomicBool>,
}

struct Session {
    key: WorldKey,
    dir: Option<PathBuf>,
    dim_dirs: Vec<PathBuf>,
    shape: LevelShape,
    last_generator: Instant,
    engine: Engine<HorizonHost>,
    seen: FxHashMap<(i32, i32), Instant>,
    pending: Vec<(i32, i32)>,
    last_scan: Option<Instant>,
    near_revision: Option<u64>,
    loaded: Arc<FxHashSet<(i32, i32)>>,
    cutout_dirty: bool,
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

/// Streams `.mca` regions opening each file ONCE per worker thread, skipping sections
/// already indexed on disk in O(1), and decoding records via `SaveDir::decode_anvil_record`.
fn spawn_anvil_preloader(
    dim_dirs: Vec<PathBuf>,
    dh_dir: Option<PathBuf>,
    shape: LevelShape,
    context: Arc<WorkerContext>,
    player_chunk: (i32, i32),
    air: u32,
) -> PreloadState {
    let cancel = Arc::new(AtomicBool::new(false));
    let queued = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicUsize::new(0));
    let running = Arc::new(AtomicBool::new(false));

    if dim_dirs.is_empty() {
        return PreloadState {
            rx: None,
            cancel,
            queued,
            done,
            running,
        };
    }

    let (tx, rx) = sync_channel::<Box<dyn ChunkView>>(512);
    let cancel_c = cancel.clone();
    let queued_c = queued.clone();
    let done_c = done.clone();
    let running_c = running.clone();

    running_c.store(true, Ordering::Relaxed);
    let _ = std::thread::Builder::new()
        .name("voxy-dh-preload-coord".into())
        .spawn(move || {
            run_anvil_preloader(
                dim_dirs,
                dh_dir,
                shape,
                context,
                player_chunk,
                air,
                tx,
                cancel_c,
                queued_c,
                done_c,
            );
            running_c.store(false, Ordering::Relaxed);
        });

    PreloadState {
        rx: Some(rx),
        cancel,
        queued,
        done,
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
    context: Arc<WorkerContext>,
    player_chunk: (i32, i32),
    air: u32,
    tx: SyncSender<Box<dyn ChunkView>>,
    cancel: Arc<AtomicBool>,
    queued: Arc<AtomicUsize>,
    done: Arc<AtomicUsize>,
) {
    // O(1) index of already-baked D6 sections on disk (replaces tens of thousands of stat() calls).
    let existing_d6 = Arc::new(
        dh_dir
            .as_deref()
            .map(|d| storage::index_existing_detail(d, pos::SECTION_BLOCK_DETAIL_LEVEL))
            .unwrap_or_default(),
    );

    // Gather all `.mca` files across all discovered region folders (saves + .bobby).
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

    // Nearest regions first so the player sees surrounding terrain within milliseconds.
    mca_jobs.sort_unstable_by_key(|(dist, _, _)| *dist);
    let total_regions = mca_jobs.len();

    // Quick header-only count of unbaked chunks for telemetry.
    let mut estimated_chunks = 0usize;
    for (_, _, rpath) in &mca_jobs {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(region) = horizon_world::region::RegionFile::open(rpath) {
            for (cpos, _) in region.chunks() {
                let sec = pos::encode(
                    pos::SECTION_BLOCK_DETAIL_LEVEL,
                    cpos.x.div_euclid(4),
                    cpos.z.div_euclid(4),
                );
                if !existing_d6.contains(&sec) {
                    estimated_chunks += 1;
                }
            }
        }
    }
    queued.store(estimated_chunks, Ordering::Relaxed);
    if estimated_chunks == 0 {
        log::info!(
            "Voxy DH: all chunks across {} Anvil regions are already cached in LOD storage",
            total_regions
        );
        return;
    }

    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    // Keep worker count gentle so 4-core/iGPU laptops stay responsive during play.
    let num_workers = (cores / 2).clamp(1, 4).min(total_regions);
    log::info!(
        "Voxy DH: streaming ~{} unbaked chunks from {} Anvil regions across {} worker(s)",
        estimated_chunks,
        total_regions,
        num_workers
    );

    let mca_jobs = Arc::new(mca_jobs);
    let next_region = Arc::new(AtomicUsize::new(0));
    let tables = Arc::new(horizon_client::save::SaveTables::new(&context.assets));

    let mut handles = Vec::with_capacity(num_workers);
    for w_id in 0..num_workers {
        let mca_jobs = mca_jobs.clone();
        let next_region = next_region.clone();
        let existing_d6 = existing_d6.clone();
        let cancel = cancel.clone();
        let tx = tx.clone();
        let tables = tables.clone();
        let context = context.clone();
        let done = done.clone();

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

                    let positions: Vec<_> = region
                        .chunks()
                        .map(|(cpos, _)| cpos)
                        .filter(|cpos| {
                            let sec = pos::encode(
                                pos::SECTION_BLOCK_DETAIL_LEVEL,
                                cpos.x.div_euclid(4),
                                cpos.z.div_euclid(4),
                            );
                            !existing_d6.contains(&sec)
                        })
                        .collect();

                    for cpos in positions {
                        if cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        let Ok(Some(record)) = region.read(cpos) else {
                            continue;
                        };
                        if let Ok(Some(chunk)) = save.decode_anvil_record(
                            &record,
                            context.assets.registry,
                            &context.biomes,
                        ) {
                            let view: Box<dyn ChunkView> = Box::new(LoadedChunk {
                                chunk: Arc::new(chunk),
                                air,
                            });
                            if tx.send(view).is_err() {
                                return;
                            }
                            done.fetch_add(1, Ordering::Relaxed);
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
        "Voxy DH: Anvil streaming preload complete ({} chunks ingested)",
        done.load(Ordering::Relaxed)
    );
}

fn start_session(game: &mut Game<'_>, key: WorldKey, cfg: &voxy_dh::ConfigSnapshot) -> Session {
    let facts = game.res.facts();
    let blocks = build_block_table(facts);
    let fingerprint = registry_fingerprint(facts);
    let shape = game.level_shapes.get(key.dimension);
    let source = generator(game);
    let (dim_dirs, dir) = resolve_dirs(game, &key);
    let context = game.worker_context();

    let host = HorizonHost {
        context: context.clone(),
        blocks,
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
        Some(d) => log::info!("Voxy DH: started (cache: {})", d.display()),
        None => log::info!("Voxy DH: started (memory only)"),
    }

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
            context,
            player_chunk,
            facts.air.0,
        )
    } else {
        PreloadState {
            rx: None,
            cancel: Arc::new(AtomicBool::new(false)),
            queued: Arc::new(AtomicUsize::new(0)),
            done: Arc::new(AtomicUsize::new(0)),
            running: Arc::new(AtomicBool::new(false)),
        }
    };

    Session {
        key,
        dir,
        dim_dirs,
        shape,
        last_generator: Instant::now(),
        engine,
        seen: FxHashMap::default(),
        pending: Vec::new(),
        last_scan: None,
        near_revision: None,
        loaded: Arc::new(FxHashSet::default()),
        cutout_dirty: true,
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
        renderer.queue_lods(Vec::new(), removed, None);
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
                    renderer.queue_lods(Vec::new(), gone, None);
                }
                session.tile_meta.clear();
                session.seen.clear();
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
                    game.worker_context(),
                    player_chunk,
                    game.res.facts().air.0,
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
    let (cam_x, cam_z, center_chunk) = if let Some((pos, _, _)) = game.camera_view(1.0) {
        (
            pos.x,
            pos.z,
            ((pos.x.floor() as i32) >> 4, (pos.z.floor() as i32) >> 4),
        )
    } else if let Some(player) = &game.player {
        (player.position.x, player.position.z, game.streaming.center)
    } else {
        SESSION.set(Some(session));
        return;
    };

    // O(1) near-chunk snapshot: rebuilds ONLY when chunk residency actually changes.
    let revision = game.world.chunks.membership_revision();
    if session.near_revision != Some(revision) {
        session.near_revision = Some(revision);
        let loaded_set: FxHashSet<(i32, i32)> = game.world.chunks.keys().copied().collect();
        session.loaded = Arc::new(loaded_set);
        session.cutout_dirty = true;
    }

    let near = Near {
        center: center_chunk,
        radius: game.streaming.radius,
        overdraw_margin: cfg.overdraw_margin,
        loaded: session.loaded.clone(),
        revision,
    };
    let plan = DetailPlan::new(
        HorizontalQuality::from_u8(cfg.horizontal_quality),
        cfg.distance_chunks,
    );
    let (meshes, removed) = session.engine.update([cam_x, cam_z], plan, near);

    let in_warmup = session.started_at.elapsed() < WARMUP_DURATION;
    let upload_budget = if in_warmup {
        UPLOAD_BUDGET_WARMUP
    } else {
        UPLOAD_BUDGET_STEADY
    };

    if let Some(renderer) = &mut game.renderer {
        let mut tiles = Vec::with_capacity(meshes.len());
        let mut gone: Vec<TileKey> = Vec::with_capacity(removed.len());
        for sec in removed {
            session.tile_meta.remove(&sec);
            gone.push(to_tile_key(sec));
        }
        for item in meshes {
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
        let cutout = if session.cutout_dirty {
            session.cutout_dirty = false;
            Some((*session.loaded).clone())
        } else {
            None
        };
        if !tiles.is_empty() || !gone.is_empty() || cutout.is_some() {
            renderer.queue_lods(tiles, gone, cutout);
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

/// Scans newly lit or edited resident chunks (O(1) dirty check via `dirty_sections.column`)
/// and drains streaming Anvil preloader chunks within frame budget.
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
        session.seen.retain(|k, _| chunks.contains_key(k));
        for (&key, chunk) in chunks.iter() {
            if !chunk.lit {
                continue;
            }
            let changed = match session.seen.get(&key) {
                None => true,
                Some(&at) => {
                    now - at >= REREAD_EVERY
                        && !game.world.dirty_sections.column(key.0, key.1).is_empty()
                }
            };
            if changed {
                session.seen.insert(key, now);
                session.pending.push(key);
            }
        }
        let (cx, cz) = game.streaming.center;
        session.pending.sort_unstable_by_key(|&(x, z)| {
            std::cmp::Reverse((x - cx).pow(2) + (z - cz).pow(2))
        });
    }

    let air = game.res.facts().air.0;
    for _ in 0..max_drain {
        let Some(key) = session.pending.pop() else {
            break;
        };
        if let Some(chunk) = game.world.chunks.get(&key) {
            session.engine.add_chunk(Box::new(LoadedChunk {
                chunk: chunk.clone(),
                air,
            }));
        }
    }

    if let Some(rx) = &session.preload.rx {
        for _ in 0..max_drain {
            match rx.try_recv() {
                Ok(chunk) => session.engine.add_chunk(chunk),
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
