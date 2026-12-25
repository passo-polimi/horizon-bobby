//! Pure-Rust optimization policies for Sodium Extra + Dynamic FPS.
//!
//! Zero external crate dependencies so every optimization rule, particle classifier,
//! fog formula, Dynamic FPS resolver, shadow filter, and preset is 100% unit-testable.

/// Particle category bitflags (12 clean categories covering all vanilla 26.4.1 particle types).
pub mod pcat {
    pub const RAIN: u32 = 1 << 0;
    pub const PORTAL: u32 = 1 << 1;
    pub const SMOKE: u32 = 1 << 2;
    pub const WATER: u32 = 1 << 3;
    pub const BLOCK_DEBRIS: u32 = 1 << 4;
    pub const EXPLOSION: u32 = 1 << 5;
    pub const FIRE_LAVA: u32 = 1 << 6;
    pub const POTION_MOB: u32 = 1 << 7;
    pub const AMBIENT_BIOME: u32 = 1 << 8;
    pub const SCULK_MAGIC: u32 = 1 << 9;
    pub const FIREWORK: u32 = 1 << 10;
    pub const OTHER: u32 = 1 << 11;

    pub const ALL: u32 = 0x0FFF;

    /// Balanced default for iGPU + SMP: keeps gameplay-important particles while
    /// muting heavy rain splash & passive ambient biome spam by default.
    pub const DEFAULT_OPTIMIZED: u32 = ALL & !(RAIN | AMBIENT_BIOME);

    /// Minimal combat/utility preset: keeps explosions, potions/crits, fire/lava, sculk/totem.
    pub const MINIMAL: u32 = EXPLOSION | FIRE_LAVA | POTION_MOB | SCULK_MAGIC;

    /// Look up category flag by short user-friendly name (used by `/sox particles <cat>`).
    pub fn from_name(name: &str) -> Option<(u32, &'static str)> {
        match name.to_ascii_lowercase().as_str() {
            "rain" | "splash" => Some((RAIN, "rain")),
            "portal" | "enchant" => Some((PORTAL, "portal")),
            "smoke" | "campfire" => Some((SMOKE, "smoke")),
            "water" | "bubble" | "drip" => Some((WATER, "water")),
            "blocks" | "block" | "debris" | "break" => Some((BLOCK_DEBRIS, "blocks")),
            "explosions" | "explosion" | "gust" => Some((EXPLOSION, "explosions")),
            "fire" | "lava" | "flame" => Some((FIRE_LAVA, "fire")),
            "potions" | "potion" | "mob" | "combat" => Some((POTION_MOB, "potions")),
            "ambient" | "biome" | "leaves" | "spores" => Some((AMBIENT_BIOME, "ambient")),
            "sculk" | "magic" | "warden" => Some((SCULK_MAGIC, "sculk")),
            "fireworks" | "firework" => Some((FIREWORK, "fireworks")),
            "other" => Some((OTHER, "other")),
            _ => None,
        }
    }

    pub fn format_disabled(mask: u32) -> String {
        let names = [
            (RAIN, "rain"),
            (PORTAL, "portal"),
            (SMOKE, "smoke"),
            (WATER, "water"),
            (BLOCK_DEBRIS, "blocks"),
            (EXPLOSION, "explosions"),
            (FIRE_LAVA, "fire"),
            (POTION_MOB, "potions"),
            (AMBIENT_BIOME, "ambient"),
            (SCULK_MAGIC, "sculk"),
            (FIREWORK, "fireworks"),
            (OTHER, "other"),
        ];
        let off: Vec<&str> = names
            .iter()
            .filter_map(|&(bit, label)| ((mask & bit) == 0).then_some(label))
            .collect();
        if off.is_empty() {
            "none (all on)".to_owned()
        } else if off.len() == names.len() {
            "all off".to_owned()
        } else {
            off.join(", ")
        }
    }
}

/// Classifies a Horizon 26.4.1 `ParticleType::name()` into its O(1) category bit.
#[inline]
pub fn classify_particle(name: &str) -> u32 {
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    match bare {
        "rain" | "splash" | "snowflake" => pcat::RAIN,

        "portal" | "reverse_portal" | "enchant" | "nautilus" | "vault_connection" => pcat::PORTAL,

        "smoke"
        | "large_smoke"
        | "white_smoke"
        | "campfire_cosy_smoke"
        | "campfire_signal_smoke"
        | "cloud"
        | "poof"
        | "sneeze"
        | "dust_plume"
        | "noxious_gas"
        | "noxious_gas_cloud" => pcat::SMOKE,

        "bubble"
        | "bubble_pop"
        | "bubble_column_up"
        | "current_down"
        | "underwater"
        | "dolphin"
        | "fishing"
        | "sulfur_bubbles"
        | "geyser"
        | "geyser_base"
        | "geyser_poof"
        | "geyser_plume"
        | "dripping_water"
        | "falling_water"
        | "dripping_dripstone_water"
        | "falling_dripstone_water" => pcat::WATER,

        "block"
        | "block_crumble"
        | "dust_pillar"
        | "falling_dust"
        | "item"
        | "item_slime"
        | "item_snowball"
        | "item_cobweb"
        | "sulfur_cube_goo"
        | "egg_crack"
        | "wax_on"
        | "wax_off"
        | "scrape"
        | "electric_spark"
        | "composter"
        | "block_marker" => pcat::BLOCK_DEBRIS,

        "explosion"
        | "explosion_emitter"
        | "gust"
        | "small_gust"
        | "gust_emitter_large"
        | "gust_emitter_small"
        | "flash"
        | "sonic_boom" => pcat::EXPLOSION,

        "flame"
        | "soul_fire_flame"
        | "copper_fire_flame"
        | "small_flame"
        | "lava"
        | "dripping_lava"
        | "falling_lava"
        | "landing_lava"
        | "dripping_dripstone_lava"
        | "falling_dripstone_lava" => pcat::FIRE_LAVA,

        "effect"
        | "instant_effect"
        | "entity_effect"
        | "witch"
        | "infested"
        | "heart"
        | "angry_villager"
        | "happy_villager"
        | "note"
        | "crit"
        | "enchanted_hit"
        | "damage_indicator"
        | "sweep_attack"
        | "spit"
        | "squid_ink"
        | "glow_squid_ink"
        | "glow"
        | "pause_mob_growth"
        | "reset_mob_growth"
        | "trial_omen"
        | "raid_omen"
        | "ominous_spawning"
        | "trial_spawner_detection"
        | "trial_spawner_detection_ominous"
        | "elder_guardian" => pcat::POTION_MOB,

        "ash"
        | "white_ash"
        | "crimson_spore"
        | "warped_spore"
        | "cherry_leaves"
        | "pale_oak_leaves"
        | "tinted_leaves"
        | "red_poplar_leaves"
        | "orange_poplar_leaves"
        | "yellow_poplar_leaves"
        | "falling_spore_blossom"
        | "spore_blossom_air"
        | "falling_nectar"
        | "mycelium"
        | "firefly"
        | "freezing"
        | "dripping_honey"
        | "falling_honey"
        | "landing_honey"
        | "dripping_obsidian_tear"
        | "falling_obsidian_tear"
        | "landing_obsidian_tear" => pcat::AMBIENT_BIOME,

        "soul"
        | "sculk_soul"
        | "sculk_charge"
        | "sculk_charge_pop"
        | "shriek"
        | "vibration"
        | "dragon_breath"
        | "end_rod"
        | "dust"
        | "dust_color_transition"
        | "trail"
        | "totem_of_undying" => pcat::SCULK_MAGIC,

        "firework" => pcat::FIREWORK,

        _ => pcat::OTHER,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum DimensionKind {
    Overworld = 0,
    Nether = 1,
    End = 2,
    Other = 3,
}

impl DimensionKind {
    pub fn from_id(id: &str) -> Self {
        match id {
            "minecraft:overworld" => Self::Overworld,
            "minecraft:the_nether" => Self::Nether,
            "minecraft:the_end" => Self::End,
            _ => Self::Other,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Overworld,
            1 => Self::Nether,
            2 => Self::End,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FogMedium {
    Atmospheric,
    Water,
    Lava,
    PowderSnow,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FogDistances {
    pub environmental_start: f32,
    pub environmental_end: f32,
    pub render_distance_start: f32,
    pub render_distance_end: f32,
    pub sky_end: f32,
    pub cloud_end: f32,
}

/// Complete configuration snapshot for Sodium Extra + Dynamic FPS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfigSnapshot {
    pub enabled: bool,

    // --- Dynamic FPS ---
    pub dynamic_fps: bool,
    /// Target FPS when window is unfocused (0 = off / keep vanilla limit).
    pub unfocused_fps: i32,
    /// Target FPS when minimized (-1 = off / keep vanilla, 0 = skip render, 1..=60 = FPS cap).
    pub minimized_fps: i32,

    // --- Particles ---
    pub particles_enabled: bool,
    pub particle_mask: u32,
    /// Max live particle count (0 = unlimited).
    pub particle_cap: usize,
    /// Max particle spawn distance in blocks (0 = vanilla 32 blocks).
    pub particle_distance: u32,

    // --- Granular Fog ---
    pub fog_terrain: bool,
    pub fog_nether: bool,
    pub fog_water: bool,
    pub fog_lava: bool,
    pub fog_powder_snow: bool,
    /// Distance multiplier in tenths (10 = 1.0x, 20 = 2.0x, ..., 80 = 8.0x).
    pub fog_scale_tenths: u32,

    // --- GPU Overdraw & Visual Details ---
    pub menu_blur: bool,
    pub render_weather: bool,
    pub render_stars: bool,
    pub overlay_vignette: bool,
    pub overlay_portal: bool,
    pub overlay_powder_snow: bool,
    pub overlay_pumpkin: bool,
    pub overlay_fire: bool,
    pub overlay_underwater: bool,
    pub overlay_block: bool,

    // --- Toasts ---
    pub toast_recipes: bool,
    pub toast_tutorials: bool,
    pub toast_advancements: bool,
    pub toast_system: bool,

    // --- SMP Entity & Shadow Culling ---
    pub entity_shadows: bool,
    /// Max distance in blocks for entity shadows (0 = unlimited).
    pub shadow_distance: u32,
    /// Max simultaneous entity shadow casters around camera (0 = unlimited).
    pub shadow_cap: usize,
    /// Max distance in blocks for items/maps rendered inside item frames (0 = unlimited).
    pub item_frame_distance: u32,
    pub render_nametags: bool,

    // --- Telemetry HUD ---
    pub hud_overlay: bool,
}

impl Default for ConfigSnapshot {
    /// Balanced out-of-the-box defaults tailored for Intel Iris Xe @ 1440p + Voxy DH + SMP:
    /// zero visual regressions on gameplay, instant inventory (no menu blur), crisp Voxy DH
    /// horizon (terrain fog off, water/nether/lava fog preserved), Dynamic FPS 15/0,
    /// smart particle & shadow distance caps.
    fn default() -> Self {
        Self {
            enabled: true,

            dynamic_fps: true,
            unfocused_fps: 15,
            minimized_fps: 0, // Skip GPU render when minimized (keeps 10 Hz server ticks)

            particles_enabled: true,
            particle_mask: pcat::DEFAULT_OPTIMIZED,
            particle_cap: 1500,
            particle_distance: 24,

            fog_terrain: false, // Clean Voxy DH 256-chunk horizons!
            fog_nether: true,
            fog_water: true,
            fog_lava: true,
            fog_powder_snow: true,
            fog_scale_tenths: 15, // 1.5x smoother environmental fog

            menu_blur: false, // Skips 6-pass 2560x1440 Gaussian blur on Intel Iris Xe
            render_weather: true,
            render_stars: true,
            overlay_vignette: false,
            overlay_portal: true,
            overlay_powder_snow: true,
            overlay_pumpkin: true,
            overlay_fire: true,
            overlay_underwater: true,
            overlay_block: true,

            toast_recipes: false,
            toast_tutorials: false,
            toast_advancements: true,
            toast_system: true,

            entity_shadows: true,
            shadow_distance: 28,
            shadow_cap: 64,
            item_frame_distance: 32,
            render_nametags: true,

            hud_overlay: false,
        }
    }
}

/// Evaluates whether a particle spawn should be allowed (called on hot `ParticleEngine::add_with`).
#[inline]
pub fn should_allow_particle(
    name: &str,
    d2: f64,
    active_count: usize,
    override_limiter: bool,
    always_show: bool,
    cfg: &ConfigSnapshot,
) -> bool {
    if !cfg.enabled {
        return true;
    }
    if !cfg.particles_enabled {
        return false;
    }
    let cat = classify_particle(name);
    if (cfg.particle_mask & cat) == 0 {
        return false;
    }
    if cfg.particle_cap > 0 && active_count >= cfg.particle_cap && !override_limiter {
        return false;
    }
    if cfg.particle_distance > 0 && !override_limiter && !always_show {
        let max_d2 = f64::from(cfg.particle_distance) * f64::from(cfg.particle_distance);
        if d2 > max_d2 {
            return false;
        }
    }
    true
}

/// Resolves Dynamic FPS target limit. Returns `Some(new_limit)` when throttling should override
/// Horizon's current `limit`, or `None` to leave Horizon's limit untouched.
#[inline]
pub fn resolve_dynamic_fps(
    focused: bool,
    minimized: bool,
    current_limit: i32,
    cfg: &ConfigSnapshot,
) -> Option<i32> {
    if !cfg.enabled || !cfg.dynamic_fps {
        return None;
    }
    if minimized {
        if cfg.minimized_fps < 0 {
            return None;
        }
        return Some(cfg.minimized_fps.clamp(0, 260));
    }
    if !focused && cfg.unfocused_fps > 0 {
        let target = cfg.unfocused_fps.clamp(1, 260);
        // Never raise FPS above the user's configured max_fps while unfocused.
        let effective = if current_limit > 0 {
            target.min(current_limit)
        } else {
            target
        };
        return Some(effective);
    }
    None
}

/// Applies granular per-medium fog toggles & distance multiplier safely (preserving Horizon's
/// strict `end > start` and finite validation checks).
pub fn apply_fog_policy(
    medium: FogMedium,
    dim: DimensionKind,
    fog: &mut FogDistances,
    cfg: &ConfigSnapshot,
) {
    if !cfg.enabled {
        return;
    }
    let keep = match medium {
        FogMedium::Atmospheric => match dim {
            DimensionKind::Nether => cfg.fog_nether,
            _ => cfg.fog_terrain,
        },
        FogMedium::Water => cfg.fog_water,
        FogMedium::Lava => cfg.fog_lava,
        FogMedium::PowderSnow => cfg.fog_powder_snow,
    };
    if !keep {
        fog.environmental_start = 1e9;
        fog.environmental_end = 2e9;
        fog.render_distance_start = 1e9;
        fog.render_distance_end = 2e9;
        fog.sky_end = fog.sky_end.max(1e9);
        fog.cloud_end = fog.cloud_end.max(1e9);
        return;
    }
    let scale = (cfg.fog_scale_tenths.clamp(5, 80) as f32) / 10.0;
    if (scale - 1.0).abs() > 0.01 {
        let scale_pair = |start: &mut f32, end: &mut f32| {
            // Do not overflow already-cleared (1e9..2e9) fog ranges.
            if *end < 1e7 {
                let s = (*start * scale).max(0.0);
                let e = (*end * scale).max(s + 1.0);
                if s.is_finite() && e.is_finite() {
                    *start = s;
                    *end = e;
                }
            }
        };
        scale_pair(&mut fog.environmental_start, &mut fog.environmental_end);
        scale_pair(&mut fog.render_distance_start, &mut fog.render_distance_end);
        if fog.sky_end < 1e7 {
            let s = (fog.sky_end * scale).max(0.0);
            if s.is_finite() {
                fog.sky_end = s;
            }
        }
        if fog.cloud_end < 1e7 {
            let c = (fog.cloud_end * scale).max(0.0);
            if c.is_finite() {
                fog.cloud_end = c;
            }
        }
    }
}

/// Checks whether an item/map inside an item frame at `pos` should render given camera position.
#[inline]
pub fn allow_item_in_frame(pos: [i32; 3], camera: [f64; 3], cfg: &ConfigSnapshot) -> bool {
    if !cfg.enabled || cfg.item_frame_distance == 0 {
        return true;
    }
    let dx = (f64::from(pos[0]) + 0.5) - camera[0];
    let dy = (f64::from(pos[1]) + 0.5) - camera[1];
    let dz = (f64::from(pos[2]) + 0.5) - camera[2];
    let max_d2 = f64::from(cfg.item_frame_distance) * f64::from(cfg.item_frame_distance);
    (dx * dx + dy * dy + dz * dz) <= max_d2
}

/// Distance-culls and caps entity shadow casters around `camera`.
/// Returns `(kept_casters, culled_count)`.
pub fn filter_shadow_casters_raw(
    camera: [f64; 3],
    mut casters: Vec<([f64; 3], f32, f32)>,
    cfg: &ConfigSnapshot,
) -> (Vec<([f64; 3], f32, f32)>, usize) {
    if !cfg.enabled {
        return (casters, 0);
    }
    let initial = casters.len();
    if !cfg.entity_shadows {
        return (Vec::new(), initial);
    }
    if cfg.shadow_distance > 0 {
        let max_d2 = f64::from(cfg.shadow_distance) * f64::from(cfg.shadow_distance);
        casters.retain(|&(pos, _, _)| {
            let dx = pos[0] - camera[0];
            let dy = pos[1] - camera[1];
            let dz = pos[2] - camera[2];
            (dx * dx + dy * dy + dz * dz) <= max_d2
        });
    }
    if cfg.shadow_cap > 0 && casters.len() > cfg.shadow_cap {
        let dist2 = |pos: [f64; 3]| -> f64 {
            let dx = pos[0] - camera[0];
            let dy = pos[1] - camera[1];
            let dz = pos[2] - camera[2];
            dx * dx + dy * dy + dz * dz
        };
        let cap = cfg.shadow_cap;
        casters.select_nth_unstable_by(cap, |a, b| {
            dist2(a.0)
                .partial_cmp(&dist2(b.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        casters.truncate(cap);
    }
    let culled = initial.saturating_sub(casters.len());
    (casters, culled)
}

/// One-click performance presets coordinating Sodium Extra AND Horizon 26.4.1's native engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptimizerPreset {
    /// Tuned for integrated GPUs (Intel Iris Xe / AMD Radeon iGPU @ 1080p-1440p) + Voxy DH.
    Igpu,
    /// Tuned for heavy SMP bases, villager trading halls, storage rooms & mob farms.
    Smp,
    /// Maximum possible FPS (aggressive culling, minimal particles, shadows off, weather off).
    MaxFps,
    /// High visual fidelity while keeping Dynamic FPS, clean Voxy DH horizon & zero toast spam.
    Quality,
    /// Restores vanilla visual behavior while keeping Dynamic FPS & Horizon safe defaults.
    Vanilla,
}

impl OptimizerPreset {
    pub fn from_name(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "igpu" | "iris" | "balanced" | "laptop" => Some(Self::Igpu),
            "smp" | "server" | "base" => Some(Self::Smp),
            "maxfps" | "max" | "potato" | "ultra_fps" => Some(Self::MaxFps),
            "quality" | "fancy" => Some(Self::Quality),
            "vanilla" | "reset" | "default" => Some(Self::Vanilla),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Igpu => "igpu",
            Self::Smp => "smp",
            Self::MaxFps => "maxfps",
            Self::Quality => "quality",
            Self::Vanilla => "vanilla",
        }
    }

    /// Returns `(sodium_extra_config, horizon_graphics_kv_pairs)`.
    /// Never overwrites `lodDistance` so Voxy DH remains undisturbed.
    pub fn build(self) -> (ConfigSnapshot, &'static [(&'static str, &'static str)]) {
        match self {
            Self::Igpu => (
                ConfigSnapshot {
                    enabled: true,
                    dynamic_fps: true,
                    unfocused_fps: 15,
                    minimized_fps: 0,
                    particles_enabled: true,
                    particle_mask: pcat::DEFAULT_OPTIMIZED & !pcat::SMOKE,
                    particle_cap: 1000,
                    particle_distance: 20,
                    fog_terrain: false,
                    fog_nether: true,
                    fog_water: true,
                    fog_lava: true,
                    fog_powder_snow: true,
                    fog_scale_tenths: 15,
                    menu_blur: false,
                    render_weather: true,
                    render_stars: true,
                    overlay_vignette: false,
                    overlay_portal: true,
                    overlay_powder_snow: true,
                    overlay_pumpkin: true,
                    overlay_fire: true,
                    overlay_underwater: true,
                    overlay_block: true,
                    toast_recipes: false,
                    toast_tutorials: false,
                    toast_advancements: true,
                    toast_system: true,
                    entity_shadows: true,
                    shadow_distance: 24,
                    shadow_cap: 48,
                    item_frame_distance: 28,
                    render_nametags: true,
                    hud_overlay: false,
                },
                &[
                    ("entityCulling", "async"),
                    ("particleCulling", "async"),
                    ("leafCulling", "hollow"),
                    ("simpleDistantChunks", "12"),
                    ("opaqueIce", "false"),
                    ("fog", "true"),
                    ("batchTranslucent", "true"),
                ],
            ),
            Self::Smp => (
                ConfigSnapshot {
                    enabled: true,
                    dynamic_fps: true,
                    unfocused_fps: 15,
                    minimized_fps: 0,
                    particles_enabled: true,
                    particle_mask: pcat::ALL & !(pcat::RAIN | pcat::AMBIENT_BIOME | pcat::PORTAL | pcat::WATER),
                    particle_cap: 800,
                    particle_distance: 18,
                    fog_terrain: false,
                    fog_nether: true,
                    fog_water: true,
                    fog_lava: true,
                    fog_powder_snow: true,
                    fog_scale_tenths: 20,
                    menu_blur: false,
                    render_weather: true,
                    render_stars: true,
                    overlay_vignette: false,
                    overlay_portal: false,
                    overlay_powder_snow: true,
                    overlay_pumpkin: true,
                    overlay_fire: true,
                    overlay_underwater: true,
                    overlay_block: true,
                    toast_recipes: false,
                    toast_tutorials: false,
                    toast_advancements: true,
                    toast_system: true,
                    entity_shadows: true,
                    shadow_distance: 20,
                    shadow_cap: 32,
                    item_frame_distance: 20,
                    render_nametags: true,
                    hud_overlay: false,
                },
                &[
                    ("entityCulling", "async"),
                    ("particleCulling", "async"),
                    ("leafCulling", "hollow"),
                    ("simpleDistantChunks", "10"),
                    ("fog", "true"),
                    ("batchTranslucent", "true"),
                ],
            ),
            Self::MaxFps => (
                ConfigSnapshot {
                    enabled: true,
                    dynamic_fps: true,
                    unfocused_fps: 10,
                    minimized_fps: 0,
                    particles_enabled: true,
                    particle_mask: pcat::MINIMAL,
                    particle_cap: 300,
                    particle_distance: 14,
                    fog_terrain: false,
                    fog_nether: false,
                    fog_water: true,
                    fog_lava: true,
                    fog_powder_snow: true,
                    fog_scale_tenths: 20,
                    menu_blur: false,
                    render_weather: false,
                    render_stars: false,
                    overlay_vignette: false,
                    overlay_portal: false,
                    overlay_powder_snow: false,
                    overlay_pumpkin: false,
                    overlay_fire: true,
                    overlay_underwater: false,
                    overlay_block: true,
                    toast_recipes: false,
                    toast_tutorials: false,
                    toast_advancements: true,
                    toast_system: true,
                    entity_shadows: false,
                    shadow_distance: 0,
                    shadow_cap: 0,
                    item_frame_distance: 16,
                    render_nametags: true,
                    hud_overlay: false,
                },
                &[
                    ("entityCulling", "async"),
                    ("particleCulling", "async"),
                    ("leafCulling", "solid"),
                    ("simpleDistantChunks", "8"),
                    ("opaqueIce", "true"),
                    ("fog", "true"),
                    ("batchTranslucent", "true"),
                ],
            ),
            Self::Quality => (
                ConfigSnapshot {
                    enabled: true,
                    dynamic_fps: true,
                    unfocused_fps: 20,
                    minimized_fps: 0,
                    particles_enabled: true,
                    particle_mask: pcat::ALL,
                    particle_cap: 4000,
                    particle_distance: 32,
                    fog_terrain: false,
                    fog_nether: true,
                    fog_water: true,
                    fog_lava: true,
                    fog_powder_snow: true,
                    fog_scale_tenths: 15,
                    menu_blur: true,
                    render_weather: true,
                    render_stars: true,
                    overlay_vignette: true,
                    overlay_portal: true,
                    overlay_powder_snow: true,
                    overlay_pumpkin: true,
                    overlay_fire: true,
                    overlay_underwater: true,
                    overlay_block: true,
                    toast_recipes: false,
                    toast_tutorials: false,
                    toast_advancements: true,
                    toast_system: true,
                    entity_shadows: true,
                    shadow_distance: 48,
                    shadow_cap: 128,
                    item_frame_distance: 48,
                    render_nametags: true,
                    hud_overlay: false,
                },
                &[
                    ("entityCulling", "async"),
                    ("particleCulling", "async"),
                    ("leafCulling", "off"),
                    ("simpleDistantChunks", "0"),
                    ("opaqueIce", "false"),
                    ("fog", "true"),
                    ("batchTranslucent", "true"),
                ],
            ),
            Self::Vanilla => (
                ConfigSnapshot {
                    enabled: true,
                    dynamic_fps: true,
                    unfocused_fps: 15,
                    minimized_fps: 0,
                    particles_enabled: true,
                    particle_mask: pcat::ALL,
                    particle_cap: 0,
                    particle_distance: 0,
                    fog_terrain: true,
                    fog_nether: true,
                    fog_water: true,
                    fog_lava: true,
                    fog_powder_snow: true,
                    fog_scale_tenths: 10,
                    menu_blur: true,
                    render_weather: true,
                    render_stars: true,
                    overlay_vignette: true,
                    overlay_portal: true,
                    overlay_powder_snow: true,
                    overlay_pumpkin: true,
                    overlay_fire: true,
                    overlay_underwater: true,
                    overlay_block: true,
                    toast_recipes: true,
                    toast_tutorials: true,
                    toast_advancements: true,
                    toast_system: true,
                    entity_shadows: true,
                    shadow_distance: 0,
                    shadow_cap: 0,
                    item_frame_distance: 0,
                    render_nametags: true,
                    hud_overlay: false,
                },
                &[
                    ("entityCulling", "sync"),
                    ("particleCulling", "off"),
                    ("leafCulling", "off"),
                    ("simpleDistantChunks", "0"),
                    ("opaqueIce", "false"),
                    ("fog", "true"),
                ],
            ),
        }
    }
}

/// Zero-allocation 120-frame sliding ring buffer computing live FPS and 1% Low FPS.
pub struct FrameMetrics {
    samples_us: [u32; 120],
    cursor: usize,
    filled: usize,
}

impl Default for FrameMetrics {
    fn default() -> Self {
        Self {
            samples_us: [0; 120],
            cursor: 0,
            filled: 0,
        }
    }
}

impl FrameMetrics {
    pub fn record_us(&mut self, us: u32) {
        let clamped = us.clamp(100, 2_000_000);
        self.samples_us[self.cursor] = clamped;
        self.cursor = (self.cursor + 1) % self.samples_us.len();
        if self.filled < self.samples_us.len() {
            self.filled += 1;
        }
    }

    /// Returns `(avg_fps, low_1pct_fps, avg_ms)`.
    pub fn summary(&self) -> (u32, u32, f32) {
        if self.filled == 0 {
            return (0, 0, 0.0);
        }
        let mut sorted = [0u32; 120];
        sorted[..self.filled].copy_from_slice(&self.samples_us[..self.filled]);
        let slice = &mut sorted[..self.filled];
        slice.sort_unstable();

        let sum: u64 = slice.iter().map(|&v| u64::from(v)).sum();
        let avg_us = (sum as f64) / (self.filled as f64);
        let avg_fps = (1_000_000.0 / avg_us).round() as u32;
        let avg_ms = (avg_us / 1000.0) as f32;

        // 1% low = 99th percentile worst frame time.
        let p99_idx = ((self.filled * 99) / 100).min(self.filled - 1);
        let p99_us = f64::from(slice[p99_idx].max(1));
        let low_1pct_fps = (1_000_000.0 / p99_us).round() as u32;

        (avg_fps, low_1pct_fps, avg_ms)
    }
}
