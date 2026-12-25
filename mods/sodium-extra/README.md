# Sodium Extra + Dynamic FPS (`v0.1.0`) for Horizon 26.4.1 (`nightly-2026-12-24-ee172b7`)

Fine-grained performance, culling, and visual optimization suite built specifically for Horizon's **Rust/wgpu** engine (Package Format v6 / API 0.2) — engineered to complement Horizon's built-in optimizations and work seamlessly alongside **Voxy DH**.

## Why Sodium Extra + Dynamic FPS on Horizon 26.4.1?
Horizon 26.4.1 already implements core Sodium, EntityCulling, Enhanced Block Entities, Cull Leaves, and Particle Culling natively in Rust/wgpu. **Sodium Extra + Dynamic FPS** fills the real remaining performance and UX gaps on **integrated GPUs (Intel Iris Xe @ 1440p)** and **SMP servers**:

1. **Per-Category Particle Culling, Distance Cap & Hard Active Limit** (`ParticleEngine::add_with` HEAD mixin — zero heap allocation before spawn):
   - Independently toggle 12 particle categories (`rain`, `portal`, `smoke`, `water`, `blocks`, `explosions`, `fire`, `potions`, `ambient`, `sculk`, `fireworks`, `other`).
   - Enforce a custom spawn distance (default 24 blocks vs vanilla 32) and hard max active cap (default 1500).
2. **Granular Per-Medium Fog + Voxy DH Synergy** (`render_fog` native hook):
   - Turn **Overworld/End terrain fog OFF** for razor-sharp 256-chunk Voxy DH horizons while keeping **Underwater**, **Lava**, **Powder Snow**, and **Nether** fog enabled independently, plus a `0.5x–8.0x` fog distance multiplier.
3. **Dynamic FPS (Unfocused & Minimized Throttling)** (`framerate_limit` native hook):
   - Full framerate while focused; drops automatically to **15 FPS** when Alt-Tabbed and **0 FPS (Skip Render)** when minimized while preserving 10 Hz server ticks & keepalives.
4. **GPU Overdraw & Detail Controls** (`menu_background`, `render_weather`, `render_stars`, `camera_overlay_pre`, `extract_block_screen_effect`, `toast_add`):
   - Disable the expensive fullscreen 6-pass **Menu Blur** when opening Inventory/Chests/Pause.
   - Toggle Rain & Snow, Stars, Vignette, Portal swirl, Powder Snow frost, Pumpkin blur, First-Person Fire/Underwater/Block overlays, and Recipe/Tutorial toast spam.
5. **SMP Base & Farm Culling** (`entity_shadow_casters` RETURN mixin + `render_item_in_frame` + `render_name_tag`):
   - Distance-culls and caps nearest-N **Entity Shadows** (default 28 blocks, max 64 casters).
   - Distance-culls items & maps inside **Item Frames** (default 32 blocks — huge win in SMP storage halls).
6. **One-Click Horizon Native Optimizer Presets & Compact HUD** (`/sox`):
   - `/sox preset <igpu|smp|maxfps|quality|vanilla>` tunes both Sodium Extra AND Horizon's native flags (`entityCulling=async`, `particleCulling=async`, `leafCulling=hollow`, `simpleDistantChunks`, `fog=true`, `batchTranslucent=true`) without touching `lodDistance` (preserving Voxy DH).
   - Optional compact FPS / 1% Low / GPU ms / Culled overlay (`/sox hud on`, off by default).

## Commands (`/sox` or `/sodiumextra`)
- `/sox status` — live FPS, 1% Low FPS, CPU/GPU ms, culled counts, active Horizon flags
- `/sox preset <igpu|smp|maxfps|quality|vanilla>` — one-click profile (auto-saves `horizon-graphics.txt`)
- `/sox particles <all|minimal|off|cap <N>|dist <N>|rain|portal|smoke|water|blocks|explosions|fire|potions|ambient|sculk|fireworks> [on|off]`
- `/sox fog <terrain|nether|water|lava|snow|scale <0.5..8.0>> [on|off]`
- `/sox dfps <on|off|unfocused <N>|minimized <-1|0|1..60>>`
- `/sox blur <on|off>` · `/sox weather <on|off>` · `/sox stars <on|off>` · `/sox nametags <on|off>`
- `/sox shadows <on|off|16|24|32|48>` · `/sox frames <unlimited|16|24|32|48>` · `/sox hud <on|off>`
