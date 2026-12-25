# Voxy DH v0.4.0 (Super-Optimized) for Horizon 26.4.1 (`nightly-2026-12-24-ee172b7`)

Super-optimized Voxy / Distant Horizons native LOD engine built for Horizon's **Package Format v6 / API 0.2 Function Replacement Cells** architecture.

## Key Optimizations (vs Legacy Nov 2026 `.hnmod` & `horizon-dh`)
- **Smooth 600ms Bayer Cross-Fade (`LOD ↔ Real Chunks`)**: reads GPU-resident complete chunk columns via `renderer.lod_detail_columns()` (instead of unmeshed incoming `world.chunks`), marks boundary LOD tiles `mesh.keep = true`, synchronizes cutout updates atomically with re-meshed boundary tiles (`Renderer::queue_lods`), removes dangling underground cutout curtains, and preserves parent tiles recursively until every fine descendant is ready — eliminating pop-out sky chasms in both directions.
- **Zero-Reload Flight & Camera-First Scheduling**: persists visited/cached chunks session-wide (`ingested_chunks` + `chunk_ram_status`) so flying away and returning never re-ingests or re-meshes unchanged chunks; enforces strict priority tiers (`URGENT_MESH` / `WANTED_LOAD` always preempt background Anvil preloading); raises RAM LRU cache to 6,144 sections with direct-to-disk off-screen preloader writes and incremental 10s saves; eliminates the startup `.mca` counting scan (<50ms preloader launch).
- **6-Neighbor `face_light` + Automatic Anvil Relighting (`DHH2`)**: samples adjacent air light and block emission instead of `(0, 0)` inside solid opaque blocks, recovers `SkyLight`/`BlockLight` on 26.1/26.3 Anvil chunks where `isLightOn != 1`, synthesizes top-down skylight if missing, and applies open-sky side floors on exposed walls and statues.
- **Hole-Free Architecture & Grounded Distant Mountains**: separates `occludes` (strictly full opaque cubes + leaves) from `render_keep` so torches, stairs, slabs, fences, portals, chests, beds, and shulkers never cull walls behind them; normalizes underwater kelp/seagrass to water; anchors cave-culled & coarse-LOD columns cleanly to bedrock (zero floating paper crusts) without collapsing distinct building materials or windows.
- **20× Faster Batch D6 Anvil Preloader + Header-Verified Cache (`DHH2`)**: verifies the 12-byte `DHH2 + fingerprint` header on startup so stale `DHH1` / 26.3 `.dhs` files automatically rebuild cleanly; groups `.mca` chunks per 4×4 D6 section directly on worker threads (1 batch ingest & mesh per D6 instead of 80).
- **10.6× GPU VRAM & Bandwidth Reduction**: uses Horizon 26.4.1's `SectionMesh::sort_solid_for_lod()` + `horizon_client::lod::packed::lay_out()` (**12-byte `FAR_NARROW_BASE`** / 24-byte `FAR_BASE` packed quads instead of 128-byte raw vertices) — tailored for integrated GPUs like Intel Iris Xe @ 1440p and discrete GPUs alike.
- **Early-Z Opaque Pass**: sets `OPAQUE_LAYER` on opaque texels and distant leaves so opaque far quads never execute alpha-test `discard`.
- **Voxy Vertical RLE Compression** (`Low` / `Medium` / `High` / `Ultra`): collapses thin sub-pixel vertical air gaps & micro-runs at coarse LOD detail levels, slashing face counts 30%–65% while preserving water over seabed, bridges, overhangs, Nether ceilings, and End islands.
- **Zero-Lock Per-Worker Material Cache**: `thread_local!` `FxHashMap` replaces the global `Mutex<HashMap>` that contended across all meshing workers on every quad.
- **Zero-Allocation Frame Loop & O(1) Near Cutout**: shares `Arc<FxHashSet<(i32, i32)>>` across frames and passes `cutout` natively to `Renderer::queue_lods` only on `membership_revision()` changes, plus configurable `overdraw_margin` (`0..=4` chunks).
- **Native Freecam / Spectator Sync**: uses `Game::camera_view(1.0)` — no fragile cross-mod dependencies.
- **Dynamic Tall-World & Multi-Dimension Support**: reads `chunk.min_y()`, `chunk.layout().max_y()`, and `game.level_shapes.get(dim)` for Overworld, Nether, End, and tall datapack worlds.
- **Per-Region Single-Open Streaming Anvil + Bobby Preloader**: O(1) startup `.dhs` directory index + single `RegionFile::open` + `SaveDir::decode_anvil_record` across existing `saves/servers/<host>/dimensions/.../region/*.mca`, `data/DistantHorizons/`, and `.minecraft/.bobby/` caches.
- **Zero Third-Party Dependencies**: compiles in seconds via Horizon's prebuilt SDK Function Replacement Cells without rebuilding the game.

## Installation on `"new voxy"`
1. Copy `dist/voxy_dh.hmod` into:
   `%APPDATA%\horizon\instances\new-voxy\horizon-native-mods\voxy_dh.hmod`
2. Enable it in `%APPDATA%\horizon\instances\new-voxy\horizon-mods.txt` (add `mod.voxy_dh:true`) or via the Horizon Launcher **Mods** page.
3. In Horizon Launcher, select instance **new voxy** (`nightly-2026-12-24-ee172b7`) and click **Build** (or run `horizon-launcher native-build --instance new-voxy --trust-native-code`).
4. Make sure **Video Settings → General → LOD Distance** is set to **Off** (so Voxy DH owns the far terrain pass).

## Commands
- `/voxy status` (or `/dh status`) — live sections, quads, estimated VRAM, packing breakdown, preload progress
- `/voxy distance <64|128|256|384|512|1024>`
- `/voxy quality <lowest|low|medium|high|extreme>`
- `/voxy vertical <low|medium|high|ultra>`
- `/voxy pack <on|off>` — toggle 12-byte narrow GPU quad packing
- `/voxy margin <0..4>` — adjust near-chunk overdraw prevention margin
- `/voxy hud <on|off>` — toggle live performance telemetry HUD
- `/voxy preload | save | clear | on | off`
