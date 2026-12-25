# Voxy DH v0.3.0 — Diagnosi & Piano di Debug / Implementazione

**Data:** 2026-12-25  
**Target:** Horizon `26.4.1` (`nightly-2026-12-24-ee172b7`, `horizon-mixins` `4b21053b`)  
**Baseline:** `voxy_dh 0.2.0` (commit `a0c99e5d`)  
**Ambiente reale diagnosticato:** Intel Iris Xe Graphics (Vulkan iGPU, 2560×1440, 4 worker, 61–66 fps in-game), server remoto `gaergtae.falixsrv.me` (26.1 via ViaVersion, 488 region file `.mca` / 335,172 slot).

---

## 1. Sintomi rilevati (screenshot + `latest.log` + analisi cache su disco)

1. **Chunk attraversati e tenuti in memoria diventano totalmente neri** (es. statua dell'angelo e collina sottostante: solo i singoli blocchi emissivi/torce brillano, mentre tutti i blocchi solidi adiacenti sono a luce `0` anche sotto la luce lunare).
2. **Grandi vuoti rettangolari nei chunk lontani + montagne tagliate a "crosta sospesa"** sul lato destro/sfondo, con cielo/vuoto visibile sotto i fianchi delle colline, e preloader fermo a `18,821` chunk ingeriti su `~316,692` stimati in 3 minuti.
3. **Buchi e feature mancanti nelle strutture** (portale, edifici, tetti del tempio, pareti dietro decorazioni, fondali d'acqua).

---

## 2. Root Cause confermate

### RC-1 — Luce nulla sui chunk attraversati e sui chunk Anvil
- **RC-1A (`voxy_dh_engine.rs:create_from_chunk`)**: `chunk.light(lx, y, lz)` veniva letto *dentro* il blocco opaco invece che nell'aria adiacente. In Minecraft/Horizon i blocchi solidi opachi hanno `(sky=0, block=0)` al proprio interno; la luce risiede nelle celle adiacenti (`y+1`, `x±1`, `z±1`). Su disco `-1_0.dhs` presentava `3,553 / 4,096` (87%) colonne top e `~88%` dei sub-span a `(0, 0)`.
- **RC-1B (`voxy_dh_bridge.rs` + `save.rs:load_light` su `gaergtae.falixsrv.me`)**: il **45.5%** dei chunk `minecraft:full` (100% dei `DataVersion 4790` e 25% dei `4671`) contiene `SkyLight` nell'NBT ma ha `isLightOn != 1`. `SaveDir::decode_anvil_record` salta `load_light` quando `isLightOn != 1`, lasciando l'intero chunk completamente spento (`light = 0`).
- **RC-1C (Cache `.dhs` del 25 dic avvelenata)**: i 1,364 `.dhs` già generati da `v0.2.0` hanno i valori `0, 0` salvati su disco e vanno invalidati automaticamente col bump di versione/fingerprint.

### RC-2 — Vuoti nei chunk lontani, montagne "a crosta" e preloader lento
- **RC-2A (`storage::index_existing_detail`)**: indicizzava solo i nomi file `x_z.dhs` senza verificare i primi 12 byte (`MAGIC + fingerprint`). Nella cache reale esistevano **1,002 `.dhs` del 2026-11-03** (`f30c3a9898705131`, MC 26.3), di cui **778 su 961 (81%) entro ±960 blocchi da `(0,0)`**. Il preloader li saltava credendoli validi, ma `storage::load` li scartava per mismatch di fingerprint → **buchi vuoti sull'81% dell'area attorno alla base**.
- **RC-2B (`build_render_column`: `at_limit` con `break;` + `cave_culling` senza fondazione)**:
  - Su D8+ (`max_layers = 4` in `Medium`), al 5° span il codice eseguiva `break;`, scartando tutto il terreno da `y = -64` fino a ~6 blocchi sotto la vetta → **croste sottili fluttuanti**.
  - `cave_culling` interrompeva la colonna a `y_max <= 60` senza estendere l'ultimo span opaco fino al fondo (`min_y`), aprendo fenditure sotto colline e scogliere che scendono sotto `Y = 60`.
- **RC-2C (Collo di bottiglia del preloader)**: `scan_chunks` drenava solo `32 chunk/frame` sul main thread e ogni singolo chunk scatenava `Arc::make_mut` + `update_from` + `mesh_section` + re-mesh di 4 vicini (**fino a 80 mesh per sezione D6** invece di 1). Inoltre il 38.5% degli slot `.mca` sono proto-chunk non `minecraft:full`.

### RC-3 — Buchi nelle strutture e sparizione dettagli
- **RC-3A (Occlusione errata su blocchi parziali/cutout/block-entity)**: `alpha: if see_through { 0xA0 } else { 255 }` marcava torce, lanterne, cartelli, stendardi, chest, letti, shulker, tappeti, scale, slab, staccionate, muretti, sbarre, botole, porte, fiori, erba, liane e `nether_portal` come **occludenti pieni** (`alpha = 255`), cullando le facce solide dietro/sotto di essi e lasciando buchi dove `model_catalog` non ha facce (block-entity) o dove il cutout scarta i pixel trasparenti.
- **RC-3B (`material::UNKNOWN` collapse in `build_render_column`)**: ~90% dei blocchi da costruzione condividevano `material::UNKNOWN`; con `gap_merge >= 1` a D7+, blocchi diversi e finestre/archi da 1–4 blocchi collassavano in un unico blocco uniforme.
- **RC-3C (Blocchi `nearly_full`, `watery` e `nether_portal`)**: mancavano `dirt_path`, `farmland`, `powder_snow`, `soul_sand`, `mud`, normalizzazione dei blocchi `watery` (`kelp`, `seagrass`, waterlogged) ad acqua e traslucenza di `nether_portal`.
- **RC-3D (`Dir::Down` su overhang + doppio `cutout`)**: `over_void` sopprimeva la faccia inferiore su ali/tetti/ponti; `queue_lods` riceveva `session.loaded` intero senza `overdraw_margin`.

---

## 3. Piano di Implementazione (`voxy_dh 0.3.0`)

### Fase 1 — Pipeline Luce & Cache Pulita (`DHH2`)
1. **`BlockInfo` esteso**: aggiunti `occludes: bool`, `render_keep: bool`, `watery: bool`, `emission: u8` (con `opaque` separato da `translucent` e `non_occluding`).
2. **Estrazione luce 6-vicini (`face_light`) + emissione**:
   - `ChunkView::face_light(x, y, z, emission)` calcola il massimo `(sky, block)` su `(0,0,0)` e i 6 vicini `(±1,0,0), (0,±1,0), (0,0,±1)` (usando `sky = 15` sopra `max_y` e `block = block.max(emission)`).
3. **Recupero luce Anvil su `isLightOn != 1` + sintetizzatore top-down**:
   - Durante il preload Anvil, se un chunk decodificato da `SaveDir::decode_anvil_record` risulta non illuminato (`!chunk.lit` / luce tutta a 0):
     1. Tentare il caricamento diretto di `SkyLight`/`BlockLight` dall'NBT del `ChunkRecord` anche senza `isLightOn == 1` (usando `horizon_client::save::load_light` con flag normalizzato o lettura diretta dei nibble).
     2. Se gli array `SkyLight` mancano davvero, eseguire un pass top-down `synthesize_chunk_light` (`sky = 15` attenuato da `opacity`/`dampening` + `emission` dei blocchi luminosi).
4. **Sky-light floor sulle pareti esposte al meshing**:
   - In `emit_exposed_side`, ogni porzione laterale esposta sopra la cima della colonna adiacente (o su bordo senza vicino) eredita almeno lo `sky_light` della cima della colonna vicina/propria (come `lod/mesh.rs:add_side` di Horizon).
5. **Formato `DHH2` + verifica header in `index_existing_detail`**:
   - Nuova magic `b"DHH2"` (e verifica dei primi 12 byte `MAGIC + fingerprint` in `storage::index_existing_detail`). I file legacy `DHH1` (novembre 26.3 e 25 dic) vengono automaticamente considerati obsoleti, sovrascritti dal preloader e mai caricati con dati corrotti.

### Fase 2 — Geometria, Strutture & Terreno Lontano Solido
1. **`BlockTable` allineata a Horizon 26.4.1**:
   - `occludes = !air && f.solid_render && f.full_collision && !see_through` (solo cubi pieni opachi occludono i vicini; `leaves` occludono solo altre `leaves`).
   - `render_keep`: cubi pieni, `nearly_full` (`powder_snow`, `dirt_path`, `farmland`, `honey_block`, `soul_sand`, `mud`), foglie, fluidi, architettura (scale, slab, muretti, staccionate, cancelletti, porte, botole, vetri, `nether_portal`, `end_portal_frame`, griglie, lanterne, torce, catene, `chorus`, `anvil`, `enchanting_table`, ecc.) e fallback per blocchi con modello valido.
   - Blocchi senza modello renderizzabile (`barrier`, `light`, `structure_void`) o non-occludenti privi di facce in `model_catalog` vengono ignorati come aria così non possono mai creare buchi nei muri retrostanti.
   - `watery` (`f.fluid == Fluid::Water` su blocchi non tenuti come `kelp`/`seagrass`/waterlogged): sostituiti con `water` in `create_from_chunk`.
   - `nether_portal` marcato traslucido (`alpha = 0xA0`, `occludes = false`).
2. **`build_render_column` senza croste fluttuanti**:
   - **Fix `at_limit`**: quando `spans.len() >= max_layers`, **non** interrompere il ciclo con `break;`; continuare a scorrere fino al fondo estendendo `y_min` dell'ultimo span solido fino al vero fondo della colonna (o a `0` se `cave_culling` scatta).
   - **Fix `cave_culling`**: quando si raggiunge `y_max <= cave_rel` dopo una superficie opaca, ancorare l'ultimo span opaco fino a `y_min = 0` (`min_y`) come fondazione solida continua (zero fenditure sotto colline/scogliere, zero geometria di grotte sotterranee).
   - **Fix `gap_merge`**: fondere verticalmente solo span con **identico `id`** (stesso blocco e bioma) e luce compatibile entro `gap <= gap_merge`, oppure blocchi naturali dello stesso materiale noto (`GRASS`/`SAND`/`SNOW`/`LEAVES`) a `gap == 0` — **mai** fondere materiali diversi con `material::UNKNOWN` o chiudere aperture d'aria tra materiali diversi.
3. **`build_quads` non-occludenti + `Dir::Down` + `cutout`**:
   - `RenderSpan` traccia `occludes: bool` separato da `alpha < 255`: un blocco non-occludente (torce, scale, slab, staccionate, lanterne, cartelli, fiori) **non culla mai** la faccia superiore (`Up`), inferiore (`Down`) o laterale (`North/South/West/East`) dei blocchi adiacenti!
   - `Dir::Down` viene soppresso solo se `span.y_min == 0` (bedrock), mantenendo intatte le facce inferiori di ponti, ali e sporgenze.
   - `cutout` verso `Renderer::queue_lods`: filtrato con esattamente lo stesso criterio di `near.covers` (rispettando `overdraw_margin`) per eliminare cuciture/buchi al bordo del render distance vanilla.

### Fase 3 — Preloader Anvil Batch per Sezione D6 (20× più veloce)
1. In `run_anvil_preloader`, ogni worker apre il file `.mca` una volta sola, raggruppa gli slot della regione per sezione D6 (`cx.div_euclid(4), cz.div_euclid(4)`), decodifica tutti i chunk `minecraft:full` di ciascuna D6, applica recupero/sintesi luce e costruisce **1 unico `FullDataSource` D6 completo** direttamente sul worker!
2. Nuovo metodo `Engine::ingest_section_batch(FullDataSource)` (invece di 16× `add_chunk` sul main thread): 1 solo `update_from`, 1 solo `propagate` ai parent D7..D14, 1 solo `mesh_section` se la sezione è in `wanted`.
3. Eliminazione del collo di bottiglia `32 chunk/frame`: il canale invia direttamente `FullDataSource` D6 completi (fino a 16 chunk ciascuno) al motore con backpressure leggera per non saturare RAM/CPU su 4 core.

### Fase 4 — Telemetria & Comandi Debug
- Estensione `/voxy status` e HUD con:
  - file `.dhs` validi vs obsoleti (`DHH1`/vecchio fingerprint) sostituiti;
  - contatori preloader: `sezioni D6`, `chunk ingeriti`, `proto-chunk saltati`, `chunk ri-illuminati`;
  - percentuale di colonne scure (`sky==0 && block==0`) rilevate nelle sezioni attive per verifica oggettiva immediata.

### Fase 5 — Test di Regressione & Verifica Build
1. Unit test in `voxy_dh_engine` (6 esistenti + 5 nuovi test di regressione):
   - `test_face_light_solid_blocks_never_pitch_black`
   - `test_non_occluding_decorations_never_cull_wall_behind`
   - `test_cave_culling_and_max_layers_ground_mountains_no_floating_crust`
   - `test_unknown_building_materials_preserve_windows_and_layers`
   - `test_index_existing_detail_rejects_stale_magic_and_fingerprint`
2. Verifica completa `horizon-launcher.exe native-build` in directory temporanea isolata contro `ee172b7` (`26.4.1`), zero errori, impacchettamento finale `mods/voxy-dh/dist/voxy_dh.hmod` (`0.3.0`).

---

## 4. Evoluzione `v0.4.0` — Transizione Smooth LOD ↔ Chunk & Zero Reload in Movimento

**Data:** 2026-12-25  
**Baseline:** `voxy_dh 0.3.0` (commit `7730bee4`, luce/statua/strutture risolti; `2,984` D6 `DHH2` salvati, `25,265` chunk ri-illuminati).

### Nuovi sintomi rilevati in volo Elytra (`21.09.18.png`, `21.09.26.png`, `latest.log`)
1. **Ricaricamenti continui in movimento**: chunk già visitati si ri-estraggono/ricaricano tornando indietro, il preloader resta in coda per 7.5 min affamando i tile davanti al giocatore, e lo startup del preloader perde 46 s aprendo tutti i 488 `.mca`.
2. **Sparizione netta al passaggio LOD → chunk reali + tendoni neri pendenti al bordo**: muovendosi verso LOD già salvati, i LOD spariscono prima che compaiano i chunk reali, lasciando squarci di cielo e pareti verticali scure alte 130 blocchi lungo il confine.

### Root Cause confermate (`v0.4.0`)
- **RC-4A (Priority inversion & starvation)**: `Job::SectionBatch` (`-800,000`) batteva `Job::Section` (`+dist`) e `Job::Save` (`i64::MAX / 2`), bloccando il caricamento dei tile visibili in movimento e impedendo i salvataggi periodici.
- **RC-4B (`seen.retain` + tempesta di re-mesh)**: `session.seen.retain(|k, _| chunks.contains_key(k))` dimenticava tutti i chunk visitati non appena uscivano dalla render distance; ogni singolo chunk ricevuto ri-meshava tutte le 50–120 sezioni D6/D7 dell'anello anche senza variazioni di maschera.
- **RC-4C (`is_covered_by_ready` non ricorsivo)**: su split veloci `D8 → 16×D6` (saltando `D7`), controllava solo i 4 figli immediati `D7` e rimuoveva il `D8` prima che i `D6` fossero pronti.
- **RC-4D (Cutout su `game.world.chunks` invece di `renderer.lod_detail_columns()`)**: i LOD venivano tagliati prima che Horizon avesse meshato/uploadato in GPU il chunk reale.
- **RC-4E (Cross-fade Bayer 600 ms disabilitato)**: `Some(cutout)` veniva inviato in `queue_lods` prima dei tile ri-meshati e senza `mesh.keep = true`, impedendo sia `Tile::previous` (`StandIn`) in avvicinamento sia `lod_retiring` (`HELD` → fade-out 600 ms) in allontanamento.
- **RC-4F (`adj_col` ritorna `None` su `cutout(x, z)`)**: creava muri sotterranei verticali da 130 blocchi verso `y = -64` lungo tutto il perimetro del cutout.

### Piano di Fix `v0.4.0`
1. **Cross-fade nativo Horizon 600 ms + zero tendoni**:
   - Cutout derivato esclusivamente da `renderer.lod_detail_columns()` (keyed su `renderer.lod_detail_revision()`), filtrato per `in_view_distance` + `overdraw_margin` (default `0`, configurabile `0..=4`).
   - Maschera cutout per-sezione (`u64` / `u16`): ri-mesha **solo** le sezioni D6/D7 la cui copertura cambia realmente, con `mesh.keep = true` sui tile che toccano o confinano con il cutout.
   - Consegna atomica di `Some(cutout)` a `renderer.queue_lods` **solo insieme ai tile aggiornati** (quando le mesh di confine pendenti per quella revisione sono pronte, o al più tardi dopo 150 ms) così `StandIn` e `lod_retiring` lavorano in perfetta sincronia.
   - In `build_quads::adj_col`, restituire `Some(source.column(x, z))` anche per le colonne coperte da `cutout(x, z)` → zero muri verticali sotterranei da 130 blocchi!
2. **Gerarchia priorità + zero reload sui chunk visitati + startup <0.5 s**:
   - Priorità coda: `Mesh/Section` visibili in `wanted` (`-2_000_000 + dist`) > `Chunk` live modificati (`-500_000 + dist`) > `Save` periodico (`-100_000`) > `Propagate` (`+d * 1000`) > `SectionBatch` preloader (`+1_000_000 + dist`).
   - `ingested_chunks: FxHashSet<(i32, i32)>` persistente per tutta la sessione + check `has_chunk_in_d6`: un chunk già visitato non viene mai ri-estratto se torna in render distance, ma solo se `dirty_sections` indica una modifica effettiva.
   - `is_covered_by_ready` completamente ricorsivo su tutto il sotto-albero di `old` in `wanted` + risveglio immediato delle sezioni `blank` che escono dal cutout.
   - `MAX_RAM_SECTIONS = 6144` + scrittura diretta su disco per batch Anvil fuori dal raggio visibile (zero eviction delle aree visitate).
   - Eliminazione dello scan sincrono iniziale dei 488 `.mca`: ordinamento immediato dal nome file `r.x.z.mca` e avvio istantaneo dei worker dai region file più vicini al giocatore.
