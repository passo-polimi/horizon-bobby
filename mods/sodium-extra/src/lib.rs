//! Sodium Extra + Dynamic FPS — Native Optimization Mod for Horizon 26.4.1 (API 0.2).
//!
//! Designed specifically for Horizon's Rust/wgpu engine without duplicating built-in Sodium/EBE
//! features, and engineered for zero-conflict synergy with `voxy_dh` (Voxy / Distant Horizons):
//! - Per-category particle culling, custom spawn distance, and hard active cap (`ParticleEngine::add_with`)
//! - Granular per-medium fog toggles & distance multiplier (`render_fog`, keeping Voxy DH horizons crisp)
//! - Dynamic FPS throttling when unfocused / minimized (`framerate_limit`, 0-render skip when minimized)
//! - Fullscreen Menu Blur toggle (`menu_background`) — big iGPU @ 1440p win
//! - Weather, Stars, Camera Overlays (Vignette/Portal/Frost/Pumpkin), Block Overlays (Fire/Water/Block)
//! - SMP base culling: distance-capped Item Frame items (`render_item_in_frame`), Entity Shadows, Nametags
//! - Toast spam suppressor (`toast_add`)
//! - One-click Horizon Native Optimizer Presets (`/sox preset igpu|smp|maxfps|quality|vanilla`)
//! - Optional ultra-compact FPS / 1% Low / GPU ms / Culled performance HUD (`/sox hud on`)

pub mod policy;

use mod_api::{
    BlockScreenEffect, CameraOverlay, CameraOverlayPreEvent, ClientHost, Command, CommandEvent,
    ExtractBlockScreenEffectEvent, Flow, FramerateLimitEvent, GuiRenderPostEvent, Hooks,
    MenuBackgroundEvent, RegisterClientCommandsEvent, Registrar, RegistrationContext,
    RenderFogEvent, RenderFramePreEvent, RenderItemInFrameEvent, RenderNameTagEvent,
    RenderStarsEvent, RenderWeatherEvent, SettingChangedEvent, SettingSpec, Text, ToastAddEvent,
    ToastKind, client::fog::FogType,
};
use policy::{
    ConfigSnapshot, DimensionKind, FogDistances, FogMedium, OptimizerPreset, pcat,
};
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering},
};

pub const MOD_ID: &str = "sodium_extra";
pub const VERSION: &str = "0.1.0";

const UNFOCUSED_CHOICES: [i32; 5] = [0, 5, 10, 15, 30];
const MINIMIZED_CHOICES: [i32; 5] = [-1, 0, 1, 5, 10];
const PARTICLE_CAP_CHOICES: [usize; 6] = [0, 300, 800, 1500, 3000, 6000];
const PARTICLE_DIST_CHOICES: [u32; 5] = [0, 14, 18, 24, 32];
const SHADOW_DIST_CHOICES: [u32; 6] = [0, 16, 20, 24, 28, 48];
const FRAME_DIST_CHOICES: [u32; 6] = [0, 16, 20, 28, 32, 48];
const FOG_SCALE_CHOICES: [u32; 6] = [10, 15, 20, 30, 40, 80];

#[derive(Clone, Debug, Default)]
pub struct TelemetrySnapshot {
    pub in_world: bool,
    pub focused: bool,
    pub avg_fps: u32,
    pub low_1pct_fps: u32,
    pub avg_ms: f32,
    pub gpu_ms: f32,
    pub active_particles: usize,
    pub mobs: usize,
    pub dropped_items: usize,
    pub xp_orbs: usize,
    pub item_frames: usize,
    pub horizon_summary: String,
}

/// Lock-free / lightweight shared state read by `Hooks`, `particle_filter`, and `sodium_extra_bridge`.
pub struct SharedState {
    pub enabled: AtomicBool,

    pub dynamic_fps: AtomicBool,
    pub unfocused_fps: AtomicI32,
    pub minimized_fps: AtomicI32,

    pub particles_enabled: AtomicBool,
    pub particle_mask: AtomicU32,
    pub particle_cap: AtomicUsize,
    pub particle_distance: AtomicU32,

    pub fog_terrain: AtomicBool,
    pub fog_nether: AtomicBool,
    pub fog_water: AtomicBool,
    pub fog_lava: AtomicBool,
    pub fog_powder_snow: AtomicBool,
    pub fog_scale_tenths: AtomicU32,

    pub menu_blur: AtomicBool,
    pub render_weather: AtomicBool,
    pub render_stars: AtomicBool,
    pub overlay_vignette: AtomicBool,
    pub overlay_portal: AtomicBool,
    pub overlay_powder_snow: AtomicBool,
    pub overlay_pumpkin: AtomicBool,
    pub overlay_fire: AtomicBool,
    pub overlay_underwater: AtomicBool,
    pub overlay_block: AtomicBool,

    pub toast_recipes: AtomicBool,
    pub toast_tutorials: AtomicBool,
    pub toast_advancements: AtomicBool,
    pub toast_system: AtomicBool,

    pub entity_shadows: AtomicBool,
    pub shadow_distance: AtomicU32,
    pub shadow_cap: AtomicUsize,
    pub item_frame_distance: AtomicU32,
    pub render_nametags: AtomicBool,

    pub hud_overlay: AtomicBool,

    // Live runtime state synced from bridge/hooks:
    cam_x: AtomicU64,
    cam_y: AtomicU64,
    cam_z: AtomicU64,
    dimension: AtomicU8,
    dfps_active_limit: AtomicI32,

    // Cumulative culling counters:
    pub culled_particles: AtomicU64,
    pub culled_shadows: AtomicU64,
    pub culled_frames: AtomicU64,
    pub culled_toasts: AtomicU64,

    telemetry: Mutex<TelemetrySnapshot>,
    pending_chat: Mutex<Vec<String>>,
    pending_horizon_tuning: Mutex<Vec<(String, String)>>,
}

impl SharedState {
    fn new() -> Self {
        let d = ConfigSnapshot::default();
        Self {
            enabled: AtomicBool::new(d.enabled),
            dynamic_fps: AtomicBool::new(d.dynamic_fps),
            unfocused_fps: AtomicI32::new(d.unfocused_fps),
            minimized_fps: AtomicI32::new(d.minimized_fps),
            particles_enabled: AtomicBool::new(d.particles_enabled),
            particle_mask: AtomicU32::new(d.particle_mask),
            particle_cap: AtomicUsize::new(d.particle_cap),
            particle_distance: AtomicU32::new(d.particle_distance),
            fog_terrain: AtomicBool::new(d.fog_terrain),
            fog_nether: AtomicBool::new(d.fog_nether),
            fog_water: AtomicBool::new(d.fog_water),
            fog_lava: AtomicBool::new(d.fog_lava),
            fog_powder_snow: AtomicBool::new(d.fog_powder_snow),
            fog_scale_tenths: AtomicU32::new(d.fog_scale_tenths),
            menu_blur: AtomicBool::new(d.menu_blur),
            render_weather: AtomicBool::new(d.render_weather),
            render_stars: AtomicBool::new(d.render_stars),
            overlay_vignette: AtomicBool::new(d.overlay_vignette),
            overlay_portal: AtomicBool::new(d.overlay_portal),
            overlay_powder_snow: AtomicBool::new(d.overlay_powder_snow),
            overlay_pumpkin: AtomicBool::new(d.overlay_pumpkin),
            overlay_fire: AtomicBool::new(d.overlay_fire),
            overlay_underwater: AtomicBool::new(d.overlay_underwater),
            overlay_block: AtomicBool::new(d.overlay_block),
            toast_recipes: AtomicBool::new(d.toast_recipes),
            toast_tutorials: AtomicBool::new(d.toast_tutorials),
            toast_advancements: AtomicBool::new(d.toast_advancements),
            toast_system: AtomicBool::new(d.toast_system),
            entity_shadows: AtomicBool::new(d.entity_shadows),
            shadow_distance: AtomicU32::new(d.shadow_distance),
            shadow_cap: AtomicUsize::new(d.shadow_cap),
            item_frame_distance: AtomicU32::new(d.item_frame_distance),
            render_nametags: AtomicBool::new(d.render_nametags),
            hud_overlay: AtomicBool::new(d.hud_overlay),
            cam_x: AtomicU64::new(0.0f64.to_bits()),
            cam_y: AtomicU64::new(64.0f64.to_bits()),
            cam_z: AtomicU64::new(0.0f64.to_bits()),
            dimension: AtomicU8::new(DimensionKind::Overworld as u8),
            dfps_active_limit: AtomicI32::new(-1),
            culled_particles: AtomicU64::new(0),
            culled_shadows: AtomicU64::new(0),
            culled_frames: AtomicU64::new(0),
            culled_toasts: AtomicU64::new(0),
            telemetry: Mutex::new(TelemetrySnapshot::default()),
            pending_chat: Mutex::new(Vec::new()),
            pending_horizon_tuning: Mutex::new(Vec::new()),
        }
    }

    pub fn config(&self) -> ConfigSnapshot {
        ConfigSnapshot {
            enabled: self.enabled.load(Ordering::Relaxed),
            dynamic_fps: self.dynamic_fps.load(Ordering::Relaxed),
            unfocused_fps: self.unfocused_fps.load(Ordering::Relaxed),
            minimized_fps: self.minimized_fps.load(Ordering::Relaxed),
            particles_enabled: self.particles_enabled.load(Ordering::Relaxed),
            particle_mask: self.particle_mask.load(Ordering::Relaxed),
            particle_cap: self.particle_cap.load(Ordering::Relaxed),
            particle_distance: self.particle_distance.load(Ordering::Relaxed),
            fog_terrain: self.fog_terrain.load(Ordering::Relaxed),
            fog_nether: self.fog_nether.load(Ordering::Relaxed),
            fog_water: self.fog_water.load(Ordering::Relaxed),
            fog_lava: self.fog_lava.load(Ordering::Relaxed),
            fog_powder_snow: self.fog_powder_snow.load(Ordering::Relaxed),
            fog_scale_tenths: self.fog_scale_tenths.load(Ordering::Relaxed),
            menu_blur: self.menu_blur.load(Ordering::Relaxed),
            render_weather: self.render_weather.load(Ordering::Relaxed),
            render_stars: self.render_stars.load(Ordering::Relaxed),
            overlay_vignette: self.overlay_vignette.load(Ordering::Relaxed),
            overlay_portal: self.overlay_portal.load(Ordering::Relaxed),
            overlay_powder_snow: self.overlay_powder_snow.load(Ordering::Relaxed),
            overlay_pumpkin: self.overlay_pumpkin.load(Ordering::Relaxed),
            overlay_fire: self.overlay_fire.load(Ordering::Relaxed),
            overlay_underwater: self.overlay_underwater.load(Ordering::Relaxed),
            overlay_block: self.overlay_block.load(Ordering::Relaxed),
            toast_recipes: self.toast_recipes.load(Ordering::Relaxed),
            toast_tutorials: self.toast_tutorials.load(Ordering::Relaxed),
            toast_advancements: self.toast_advancements.load(Ordering::Relaxed),
            toast_system: self.toast_system.load(Ordering::Relaxed),
            entity_shadows: self.entity_shadows.load(Ordering::Relaxed),
            shadow_distance: self.shadow_distance.load(Ordering::Relaxed),
            shadow_cap: self.shadow_cap.load(Ordering::Relaxed),
            item_frame_distance: self.item_frame_distance.load(Ordering::Relaxed),
            render_nametags: self.render_nametags.load(Ordering::Relaxed),
            hud_overlay: self.hud_overlay.load(Ordering::Relaxed),
        }
    }

    pub fn apply_config(&self, c: ConfigSnapshot) {
        self.enabled.store(c.enabled, Ordering::Relaxed);
        self.dynamic_fps.store(c.dynamic_fps, Ordering::Relaxed);
        self.unfocused_fps.store(c.unfocused_fps, Ordering::Relaxed);
        self.minimized_fps.store(c.minimized_fps, Ordering::Relaxed);
        self.particles_enabled
            .store(c.particles_enabled, Ordering::Relaxed);
        self.particle_mask
            .store(c.particle_mask & pcat::ALL, Ordering::Relaxed);
        self.particle_cap.store(c.particle_cap, Ordering::Relaxed);
        self.particle_distance
            .store(c.particle_distance, Ordering::Relaxed);
        self.fog_terrain.store(c.fog_terrain, Ordering::Relaxed);
        self.fog_nether.store(c.fog_nether, Ordering::Relaxed);
        self.fog_water.store(c.fog_water, Ordering::Relaxed);
        self.fog_lava.store(c.fog_lava, Ordering::Relaxed);
        self.fog_powder_snow
            .store(c.fog_powder_snow, Ordering::Relaxed);
        self.fog_scale_tenths
            .store(c.fog_scale_tenths.clamp(5, 80), Ordering::Relaxed);
        self.menu_blur.store(c.menu_blur, Ordering::Relaxed);
        self.render_weather
            .store(c.render_weather, Ordering::Relaxed);
        self.render_stars.store(c.render_stars, Ordering::Relaxed);
        self.overlay_vignette
            .store(c.overlay_vignette, Ordering::Relaxed);
        self.overlay_portal
            .store(c.overlay_portal, Ordering::Relaxed);
        self.overlay_powder_snow
            .store(c.overlay_powder_snow, Ordering::Relaxed);
        self.overlay_pumpkin
            .store(c.overlay_pumpkin, Ordering::Relaxed);
        self.overlay_fire.store(c.overlay_fire, Ordering::Relaxed);
        self.overlay_underwater
            .store(c.overlay_underwater, Ordering::Relaxed);
        self.overlay_block.store(c.overlay_block, Ordering::Relaxed);
        self.toast_recipes.store(c.toast_recipes, Ordering::Relaxed);
        self.toast_tutorials
            .store(c.toast_tutorials, Ordering::Relaxed);
        self.toast_advancements
            .store(c.toast_advancements, Ordering::Relaxed);
        self.toast_system.store(c.toast_system, Ordering::Relaxed);
        self.entity_shadows
            .store(c.entity_shadows, Ordering::Relaxed);
        self.shadow_distance
            .store(c.shadow_distance, Ordering::Relaxed);
        self.shadow_cap.store(c.shadow_cap, Ordering::Relaxed);
        self.item_frame_distance
            .store(c.item_frame_distance, Ordering::Relaxed);
        self.render_nametags
            .store(c.render_nametags, Ordering::Relaxed);
        self.hud_overlay.store(c.hud_overlay, Ordering::Relaxed);
    }

    pub fn set_camera(&self, pos: [f64; 3]) {
        self.cam_x.store(pos[0].to_bits(), Ordering::Relaxed);
        self.cam_y.store(pos[1].to_bits(), Ordering::Relaxed);
        self.cam_z.store(pos[2].to_bits(), Ordering::Relaxed);
    }

    pub fn camera(&self) -> [f64; 3] {
        [
            f64::from_bits(self.cam_x.load(Ordering::Relaxed)),
            f64::from_bits(self.cam_y.load(Ordering::Relaxed)),
            f64::from_bits(self.cam_z.load(Ordering::Relaxed)),
        ]
    }

    pub fn set_dimension(&self, dim: DimensionKind) {
        self.dimension.store(dim as u8, Ordering::Relaxed);
    }

    pub fn dimension(&self) -> DimensionKind {
        DimensionKind::from_u8(self.dimension.load(Ordering::Relaxed))
    }

    pub fn note_culled_shadows(&self, count: u64) {
        self.culled_shadows.fetch_add(count, Ordering::Relaxed);
    }

    pub fn set_telemetry(&self, snap: TelemetrySnapshot) {
        if let Ok(mut t) = self.telemetry.lock() {
            *t = snap;
        }
    }

    pub fn telemetry(&self) -> TelemetrySnapshot {
        self.telemetry
            .lock()
            .map(|t| t.clone())
            .unwrap_or_default()
    }

    pub fn push_chat(&self, msg: impl Into<String>) {
        if let Ok(mut q) = self.pending_chat.lock() {
            q.push(msg.into());
        }
    }

    fn drain_chat(&self) -> Vec<String> {
        self.pending_chat
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default()
    }

    pub fn queue_horizon_tuning(&self, pairs: &[(&str, &str)]) {
        if let Ok(mut q) = self.pending_horizon_tuning.lock() {
            for &(k, v) in pairs {
                q.push((k.to_owned(), v.to_owned()));
            }
        }
    }

    pub fn drain_horizon_tuning(&self) -> Vec<(String, String)> {
        self.pending_horizon_tuning
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default()
    }
}

pub fn shared() -> &'static SharedState {
    static STATE: OnceLock<SharedState> = OnceLock::new();
    STATE.get_or_init(SharedState::new)
}

/// Fast hot-path entry called directly by the `particle_filter` mixin in `ParticleEngine::add_with`.
#[inline]
pub fn allow_particle(
    name: &str,
    d2: f64,
    active_count: usize,
    override_limiter: bool,
    always_show: bool,
) -> bool {
    let s = shared();
    let cfg = s.config();
    let ok = policy::should_allow_particle(
        name,
        d2,
        active_count,
        override_limiter,
        always_show,
        &cfg,
    );
    if !ok {
        s.culled_particles.fetch_add(1, Ordering::Relaxed);
    }
    ok
}

fn sync_from_host(host: &dyn ClientHost) {
    let mut c = shared().config();
    if let Some(v) = host.setting_bool("enabled") {
        c.enabled = v;
    }
    if let Some(v) = host.setting_bool("dynamic_fps") {
        c.dynamic_fps = v;
    }
    if let Some(idx) = host.setting_choice("unfocused_fps") {
        c.unfocused_fps = UNFOCUSED_CHOICES[(idx as usize).min(UNFOCUSED_CHOICES.len() - 1)];
    }
    if let Some(idx) = host.setting_choice("minimized_fps") {
        c.minimized_fps = MINIMIZED_CHOICES[(idx as usize).min(MINIMIZED_CHOICES.len() - 1)];
    }
    if let Some(v) = host.setting_bool("particles_enabled") {
        c.particles_enabled = v;
    }
    if let Some(idx) = host.setting_choice("particle_cap") {
        c.particle_cap = PARTICLE_CAP_CHOICES[(idx as usize).min(PARTICLE_CAP_CHOICES.len() - 1)];
    }
    if let Some(idx) = host.setting_choice("particle_distance") {
        c.particle_distance =
            PARTICLE_DIST_CHOICES[(idx as usize).min(PARTICLE_DIST_CHOICES.len() - 1)];
    }
    let mut apply_pcat = |key: &str, bit: u32| {
        if let Some(v) = host.setting_bool(key) {
            if v {
                c.particle_mask |= bit;
            } else {
                c.particle_mask &= !bit;
            }
        }
    };
    apply_pcat("particles_rain", pcat::RAIN);
    apply_pcat("particles_portal", pcat::PORTAL);
    apply_pcat("particles_smoke", pcat::SMOKE);
    apply_pcat("particles_water", pcat::WATER);
    apply_pcat("particles_blocks", pcat::BLOCK_DEBRIS);
    apply_pcat("particles_explosions", pcat::EXPLOSION);
    apply_pcat("particles_fire", pcat::FIRE_LAVA);
    apply_pcat("particles_potions", pcat::POTION_MOB);
    apply_pcat("particles_ambient", pcat::AMBIENT_BIOME);
    apply_pcat("particles_sculk", pcat::SCULK_MAGIC);
    apply_pcat("particles_fireworks", pcat::FIREWORK);

    if let Some(v) = host.setting_bool("fog_terrain") {
        c.fog_terrain = v;
    }
    if let Some(v) = host.setting_bool("fog_nether") {
        c.fog_nether = v;
    }
    if let Some(v) = host.setting_bool("fog_water") {
        c.fog_water = v;
    }
    if let Some(v) = host.setting_bool("fog_lava") {
        c.fog_lava = v;
    }
    if let Some(v) = host.setting_bool("fog_powder_snow") {
        c.fog_powder_snow = v;
    }
    if let Some(idx) = host.setting_choice("fog_scale") {
        c.fog_scale_tenths = FOG_SCALE_CHOICES[(idx as usize).min(FOG_SCALE_CHOICES.len() - 1)];
    }
    if let Some(v) = host.setting_bool("menu_blur") {
        c.menu_blur = v;
    }
    if let Some(v) = host.setting_bool("render_weather") {
        c.render_weather = v;
    }
    if let Some(v) = host.setting_bool("render_stars") {
        c.render_stars = v;
    }
    if let Some(v) = host.setting_bool("overlay_vignette") {
        c.overlay_vignette = v;
    }
    if let Some(v) = host.setting_bool("overlay_portal") {
        c.overlay_portal = v;
    }
    if let Some(v) = host.setting_bool("overlay_fire") {
        c.overlay_fire = v;
    }
    if let Some(v) = host.setting_bool("overlay_underwater") {
        c.overlay_underwater = v;
    }
    if let Some(v) = host.setting_bool("toast_recipes") {
        c.toast_recipes = v;
    }
    if let Some(v) = host.setting_bool("toast_tutorials") {
        c.toast_tutorials = v;
    }
    if let Some(v) = host.setting_bool("entity_shadows") {
        c.entity_shadows = v;
    }
    if let Some(idx) = host.setting_choice("shadow_distance") {
        c.shadow_distance = SHADOW_DIST_CHOICES[(idx as usize).min(SHADOW_DIST_CHOICES.len() - 1)];
    }
    if let Some(idx) = host.setting_choice("item_frame_distance") {
        c.item_frame_distance =
            FRAME_DIST_CHOICES[(idx as usize).min(FRAME_DIST_CHOICES.len() - 1)];
    }
    if let Some(v) = host.setting_bool("render_nametags") {
        c.render_nametags = v;
    }
    if let Some(v) = host.setting_bool("hud_overlay") {
        c.hud_overlay = v;
    }
    shared().apply_config(c);
}

#[derive(Default)]
struct SodiumExtraMod {
    synced_once: AtomicBool,
}

#[mod_api::horizon_mod]
impl Hooks for SodiumExtraMod {
    fn register(&self, r: &mut dyn Registrar, _cx: &RegistrationContext) {
        let _ = r.register_setting(SettingSpec::toggle("enabled", "Sodium Extra Enabled", true));

        // Dynamic FPS
        let _ = r.register_setting(SettingSpec::toggle(
            "dynamic_fps",
            "Dynamic FPS (Unfocused / Minimized)",
            true,
        ));
        let _ = r.register_setting(SettingSpec::choice(
            "unfocused_fps",
            "Unfocused FPS Cap",
            ["Off", "5 FPS", "10 FPS", "15 FPS", "30 FPS"],
            3, // 15 FPS
        ));
        let _ = r.register_setting(SettingSpec::choice(
            "minimized_fps",
            "Minimized Mode",
            ["Off", "Skip Render (0 FPS)", "1 FPS", "5 FPS", "10 FPS"],
            1, // Skip Render (0 FPS)
        ));

        // Particles
        let _ = r.register_setting(SettingSpec::toggle("particles_enabled", "All Particles", true));
        let _ = r.register_setting(SettingSpec::choice(
            "particle_cap",
            "Max Active Particles",
            ["Unlimited", "300", "800", "1500", "3000", "6000"],
            3, // 1500
        ));
        let _ = r.register_setting(SettingSpec::choice(
            "particle_distance",
            "Particle Spawn Distance",
            ["Vanilla (32)", "14 blocks", "18 blocks", "24 blocks", "32 blocks"],
            3, // 24 blocks
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "particles_rain",
            "Particles: Rain & Splash",
            false,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "particles_ambient",
            "Particles: Biome Ambient / Spores / Leaves",
            false,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "particles_portal",
            "Particles: Portal & Enchant",
            true,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "particles_smoke",
            "Particles: Smoke & Campfire",
            true,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "particles_water",
            "Particles: Water / Bubbles / Drips",
            true,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "particles_blocks",
            "Particles: Block Break & Debris",
            true,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "particles_explosions",
            "Particles: Explosions & Gusts",
            true,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "particles_fire",
            "Particles: Fire & Lava",
            true,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "particles_potions",
            "Particles: Potions & Combat",
            true,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "particles_sculk",
            "Particles: Sculk / Dust / Magic",
            true,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "particles_fireworks",
            "Particles: Fireworks",
            true,
        ));

        // Granular Fog
        let _ = r.register_setting(SettingSpec::toggle(
            "fog_terrain",
            "Fog: Overworld/End Terrain (Off = Crisp Voxy DH)",
            false,
        ));
        let _ = r.register_setting(SettingSpec::toggle("fog_nether", "Fog: Nether", true));
        let _ = r.register_setting(SettingSpec::toggle("fog_water", "Fog: Underwater", true));
        let _ = r.register_setting(SettingSpec::toggle("fog_lava", "Fog: Lava", true));
        let _ = r.register_setting(SettingSpec::toggle(
            "fog_powder_snow",
            "Fog: Powder Snow",
            true,
        ));
        let _ = r.register_setting(SettingSpec::choice(
            "fog_scale",
            "Fog Distance Multiplier",
            ["1.0x", "1.5x", "2.0x", "3.0x", "4.0x", "8.0x"],
            1, // 1.5x
        ));

        // GPU Overdraw & Visual Details
        let _ = r.register_setting(SettingSpec::toggle(
            "menu_blur",
            "Menu Background Blur (Off = Faster iGPU Menus)",
            false,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "render_weather",
            "Render Rain & Snow",
            true,
        ));
        let _ = r.register_setting(SettingSpec::toggle("render_stars", "Render Stars", true));
        let _ = r.register_setting(SettingSpec::toggle(
            "overlay_vignette",
            "Overlay: Vignette",
            false,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "overlay_portal",
            "Overlay: Portal Swirl",
            true,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "overlay_fire",
            "Overlay: First-Person Fire",
            true,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "overlay_underwater",
            "Overlay: Underwater Tint",
            true,
        ));

        // Toasts
        let _ = r.register_setting(SettingSpec::toggle(
            "toast_recipes",
            "Toasts: Recipe Unlocks",
            false,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "toast_tutorials",
            "Toasts: Tutorial Hints",
            false,
        ));

        // SMP Entity & Shadow Culling
        let _ = r.register_setting(SettingSpec::toggle(
            "entity_shadows",
            "Entity Shadows",
            true,
        ));
        let _ = r.register_setting(SettingSpec::choice(
            "shadow_distance",
            "Entity Shadow Max Distance",
            ["Unlimited", "16 blocks", "20 blocks", "24 blocks", "28 blocks", "48 blocks"],
            4, // 28 blocks
        ));
        let _ = r.register_setting(SettingSpec::choice(
            "item_frame_distance",
            "Item Frame Items Max Distance",
            ["Unlimited", "16 blocks", "20 blocks", "28 blocks", "32 blocks", "48 blocks"],
            4, // 32 blocks
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "render_nametags",
            "Render Entity Name Tags",
            true,
        ));

        // Performance HUD
        let _ = r.register_setting(SettingSpec::toggle(
            "hud_overlay",
            "Sodium Extra Compact FPS HUD",
            false,
        ));
    }

    fn setting_changed(&self, host: &mut dyn ClientHost, _event: &mut SettingChangedEvent<'_>) {
        sync_from_host(host);
    }

    fn render_frame_pre(&self, host: &mut dyn ClientHost, _event: &mut RenderFramePreEvent) {
        if !self.synced_once.swap(true, Ordering::Relaxed) {
            sync_from_host(host);
        }
        for line in shared().drain_chat() {
            let _ = host.chat_line(Text::literal(line));
        }
    }

    fn framerate_limit(&self, _host: &dyn ClientHost, event: &mut FramerateLimitEvent) {
        let s = shared();
        let cfg = s.config();
        if let Some(new_limit) =
            policy::resolve_dynamic_fps(event.focused, event.minimized, event.limit, &cfg)
        {
            event.limit = new_limit;
            s.dfps_active_limit.store(new_limit, Ordering::Relaxed);
        } else {
            s.dfps_active_limit.store(-1, Ordering::Relaxed);
        }
    }

    fn render_fog(&self, _host: &dyn ClientHost, event: &mut RenderFogEvent<'_>) {
        let s = shared();
        let cfg = s.config();
        if !cfg.enabled {
            return;
        }
        let medium = match event.fog_type {
            FogType::Atmospheric => FogMedium::Atmospheric,
            FogType::Water => FogMedium::Water,
            FogType::Lava => FogMedium::Lava,
            FogType::PowderSnow => FogMedium::PowderSnow,
        };
        let mut d = FogDistances {
            environmental_start: event.fog.environmental_start,
            environmental_end: event.fog.environmental_end,
            render_distance_start: event.fog.render_distance_start,
            render_distance_end: event.fog.render_distance_end,
            sky_end: event.fog.sky_end,
            cloud_end: event.fog.cloud_end,
        };
        policy::apply_fog_policy(medium, s.dimension(), &mut d, &cfg);
        event.fog.environmental_start = d.environmental_start;
        event.fog.environmental_end = d.environmental_end;
        event.fog.render_distance_start = d.render_distance_start;
        event.fog.render_distance_end = d.render_distance_end;
        event.fog.sky_end = d.sky_end;
        event.fog.cloud_end = d.cloud_end;
    }

    fn menu_background(&self, _host: &dyn ClientHost, event: &mut MenuBackgroundEvent<'_>) {
        let cfg = shared().config();
        if cfg.enabled && !cfg.menu_blur {
            *event.radius = None;
        }
    }

    fn render_weather(
        &self,
        _host: &mut dyn ClientHost,
        _event: &mut RenderWeatherEvent<'_>,
    ) -> Flow {
        let cfg = shared().config();
        if cfg.enabled && !cfg.render_weather {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }

    fn render_stars(&self, _event: &mut RenderStarsEvent) -> Flow {
        let cfg = shared().config();
        if cfg.enabled && !cfg.render_stars {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }

    fn camera_overlay_pre(
        &self,
        _host: &dyn ClientHost,
        event: &mut CameraOverlayPreEvent<'_>,
    ) -> Flow {
        let cfg = shared().config();
        if !cfg.enabled {
            return Flow::Continue;
        }
        let allow = match event.overlay {
            CameraOverlay::Vignette => cfg.overlay_vignette,
            CameraOverlay::Portal => cfg.overlay_portal,
            CameraOverlay::PowderSnow => cfg.overlay_powder_snow,
            CameraOverlay::Equipment => cfg.overlay_pumpkin,
            CameraOverlay::Spyglass => true,
            _ => true,
        };
        if allow {
            Flow::Continue
        } else {
            Flow::Cancel
        }
    }

    fn extract_block_screen_effect(
        &self,
        _host: &dyn ClientHost,
        event: &mut ExtractBlockScreenEffectEvent,
    ) -> Flow {
        let cfg = shared().config();
        if !cfg.enabled {
            return Flow::Continue;
        }
        let allow = match event.effect {
            BlockScreenEffect::Fire => cfg.overlay_fire,
            BlockScreenEffect::Water => cfg.overlay_underwater,
            BlockScreenEffect::Block => cfg.overlay_block,
        };
        if allow {
            Flow::Continue
        } else {
            Flow::Cancel
        }
    }

    fn render_item_in_frame(
        &self,
        _host: &dyn ClientHost,
        event: &mut RenderItemInFrameEvent<'_>,
    ) -> Flow {
        let s = shared();
        let cfg = s.config();
        if !policy::allow_item_in_frame(event.pos, s.camera(), &cfg) {
            s.culled_frames.fetch_add(1, Ordering::Relaxed);
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }

    fn render_name_tag(&self, _host: &dyn ClientHost, event: &mut RenderNameTagEvent<'_>) {
        let cfg = shared().config();
        if cfg.enabled && !cfg.render_nametags {
            event.visible = false;
        }
    }

    fn toast_add(&self, _host: &dyn ClientHost, event: &mut ToastAddEvent<'_>) -> Flow {
        let s = shared();
        let cfg = s.config();
        if !cfg.enabled {
            return Flow::Continue;
        }
        let allow = match event.kind {
            ToastKind::Recipe => cfg.toast_recipes,
            ToastKind::Tutorial => cfg.toast_tutorials,
            ToastKind::Advancement => cfg.toast_advancements,
            ToastKind::System => cfg.toast_system,
            _ => true,
        };
        if allow {
            Flow::Continue
        } else {
            s.culled_toasts.fetch_add(1, Ordering::Relaxed);
            Flow::Cancel
        }
    }

    fn register_client_commands(
        &self,
        _host: &mut dyn ClientHost,
        event: &mut RegisterClientCommandsEvent<'_>,
    ) {
        for root in ["sox", "sodiumextra"] {
            event.commands.push(Command::new(root));
            event
                .commands
                .push(Command::new(&format!("{root} <args:text>")));
        }
    }

    fn command(&self, host: &mut dyn ClientHost, event: &mut CommandEvent<'_>) -> Flow {
        let parts: Vec<&str> = event.command.split_whitespace().collect();
        let Some(&root) = parts.first() else {
            return Flow::Continue;
        };
        if !matches!(root, "sox" | "sodiumextra") {
            return Flow::Continue;
        }
        let reply = |host: &mut dyn ClientHost, msg: String| {
            let _ = host.chat_line(Text::literal(msg));
        };
        let s = shared();
        let mut cfg = s.config();

        match parts.get(1).copied().unwrap_or("status") {
            "on" => {
                cfg.enabled = true;
                s.apply_config(cfg);
                reply(host, "[Sodium Extra] Enabled.".into());
            }
            "off" => {
                cfg.enabled = false;
                s.apply_config(cfg);
                reply(host, "[Sodium Extra] Disabled (vanilla behavior).".into());
            }
            "preset" => {
                let name = parts.get(2).copied().unwrap_or("");
                let Some(preset) = OptimizerPreset::from_name(name) else {
                    reply(
                        host,
                        "[Sodium Extra] Presets: igpu | smp | maxfps | quality | vanilla".into(),
                    );
                    return Flow::Cancel;
                };
                let (new_cfg, horizon_kvs) = preset.build();
                s.apply_config(new_cfg);
                s.queue_horizon_tuning(horizon_kvs);
                let kv_text: Vec<String> = horizon_kvs
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect();
                reply(
                    host,
                    format!(
                        "[Sodium Extra] Applied preset '{}' + Horizon tuning: {}",
                        preset.name(),
                        kv_text.join(", ")
                    ),
                );
            }
            "hud" => {
                if let Some(on) = parse_bool(parts.get(2).copied()) {
                    cfg.hud_overlay = on;
                    s.apply_config(cfg);
                    reply(
                        host,
                        format!(
                            "[Sodium Extra] Compact FPS HUD {}",
                            if on { "ON" } else { "OFF" }
                        ),
                    );
                } else {
                    reply(host, "[Sodium Extra] Usage: /sox hud <on|off>".into());
                }
            }
            "blur" => {
                if let Some(on) = parse_bool(parts.get(2).copied()) {
                    cfg.menu_blur = on;
                    s.apply_config(cfg);
                    reply(
                        host,
                        format!("[Sodium Extra] Menu blur {}", if on { "ON" } else { "OFF" }),
                    );
                } else {
                    reply(host, "[Sodium Extra] Usage: /sox blur <on|off>".into());
                }
            }
            "weather" => {
                if let Some(on) = parse_bool(parts.get(2).copied()) {
                    cfg.render_weather = on;
                    s.apply_config(cfg);
                    reply(
                        host,
                        format!(
                            "[Sodium Extra] Rain & Snow {}",
                            if on { "ON" } else { "OFF" }
                        ),
                    );
                } else {
                    reply(host, "[Sodium Extra] Usage: /sox weather <on|off>".into());
                }
            }
            "stars" => {
                if let Some(on) = parse_bool(parts.get(2).copied()) {
                    cfg.render_stars = on;
                    s.apply_config(cfg);
                    reply(
                        host,
                        format!("[Sodium Extra] Stars {}", if on { "ON" } else { "OFF" }),
                    );
                } else {
                    reply(host, "[Sodium Extra] Usage: /sox stars <on|off>".into());
                }
            }
            "nametags" => {
                if let Some(on) = parse_bool(parts.get(2).copied()) {
                    cfg.render_nametags = on;
                    s.apply_config(cfg);
                    reply(
                        host,
                        format!("[Sodium Extra] Name tags {}", if on { "ON" } else { "OFF" }),
                    );
                } else {
                    reply(host, "[Sodium Extra] Usage: /sox nametags <on|off>".into());
                }
            }
            "shadows" => match parts.get(2).copied() {
                Some("off" | "false") => {
                    cfg.entity_shadows = false;
                    s.apply_config(cfg);
                    reply(host, "[Sodium Extra] Entity shadows OFF.".into());
                }
                Some("on" | "true") => {
                    cfg.entity_shadows = true;
                    s.apply_config(cfg);
                    reply(
                        host,
                        format!(
                            "[Sodium Extra] Entity shadows ON (max dist: {}b, cap: {}).",
                            cfg.shadow_distance, cfg.shadow_cap
                        ),
                    );
                }
                Some(v) if v.parse::<u32>().is_ok() => {
                    let d = v.parse::<u32>().unwrap().min(128);
                    cfg.entity_shadows = true;
                    cfg.shadow_distance = d;
                    s.apply_config(cfg);
                    reply(
                        host,
                        format!("[Sodium Extra] Entity shadow max distance set to {d} blocks."),
                    );
                }
                _ => reply(
                    host,
                    "[Sodium Extra] Usage: /sox shadows <on|off|16|24|32|48>".into(),
                ),
            },
            "frames" => match parts.get(2).copied() {
                Some("off" | "unlimited" | "0") => {
                    cfg.item_frame_distance = 0;
                    s.apply_config(cfg);
                    reply(
                        host,
                        "[Sodium Extra] Item frame distance limit OFF (unlimited).".into(),
                    );
                }
                Some(v) if v.parse::<u32>().is_ok() => {
                    let d = v.parse::<u32>().unwrap().clamp(4, 128);
                    cfg.item_frame_distance = d;
                    s.apply_config(cfg);
                    reply(
                        host,
                        format!("[Sodium Extra] Item frame item max distance set to {d} blocks."),
                    );
                }
                _ => reply(
                    host,
                    "[Sodium Extra] Usage: /sox frames <unlimited|16|24|32|48>".into(),
                ),
            },
            "particles" => match parts.get(2).copied() {
                Some("all" | "on") => {
                    cfg.particles_enabled = true;
                    cfg.particle_mask = pcat::ALL;
                    s.apply_config(cfg);
                    reply(host, "[Sodium Extra] All particle categories ON.".into());
                }
                Some("minimal") => {
                    cfg.particles_enabled = true;
                    cfg.particle_mask = pcat::MINIMAL;
                    s.apply_config(cfg);
                    reply(
                        host,
                        "[Sodium Extra] Particles set to minimal (combat/fire/explosions/sculk)."
                            .into(),
                    );
                }
                Some("off" | "none") => {
                    cfg.particles_enabled = false;
                    s.apply_config(cfg);
                    reply(host, "[Sodium Extra] All particles OFF.".into());
                }
                Some("cap") => {
                    if let Some(n) = parts.get(3).and_then(|v| v.parse::<usize>().ok()) {
                        cfg.particle_cap = n.min(20_000);
                        s.apply_config(cfg);
                        reply(
                            host,
                            format!("[Sodium Extra] Active particle cap set to {} (0=unlimited).", cfg.particle_cap),
                        );
                    } else {
                        reply(host, "[Sodium Extra] Usage: /sox particles cap <0..20000>".into());
                    }
                }
                Some("dist" | "distance") => {
                    if let Some(n) = parts.get(3).and_then(|v| v.parse::<u32>().ok()) {
                        cfg.particle_distance = n.min(64);
                        s.apply_config(cfg);
                        reply(
                            host,
                            format!("[Sodium Extra] Particle spawn distance set to {} blocks (0=vanilla 32).", cfg.particle_distance),
                        );
                    } else {
                        reply(host, "[Sodium Extra] Usage: /sox particles dist <0..64>".into());
                    }
                }
                Some(cat_name) => {
                    if let Some((bit, label)) = pcat::from_name(cat_name) {
                        let currently_on = (cfg.particle_mask & bit) != 0;
                        let next = parse_bool(parts.get(3).copied()).unwrap_or(!currently_on);
                        if next {
                            cfg.particle_mask |= bit;
                        } else {
                            cfg.particle_mask &= !bit;
                        }
                        cfg.particles_enabled = true;
                        s.apply_config(cfg);
                        reply(
                            host,
                            format!(
                                "[Sodium Extra] Particles '{label}' {}",
                                if next { "ON" } else { "OFF" }
                            ),
                        );
                    } else {
                        reply(
                            host,
                            "[Sodium Extra] Categories: all|minimal|off|cap <N>|dist <N>|rain|portal|smoke|water|blocks|explosions|fire|potions|ambient|sculk|fireworks".into(),
                        );
                    }
                }
                None => reply(
                    host,
                    format!(
                        "[Sodium Extra] Particles: {} | cap={} dist={}b | disabled: {}",
                        if cfg.particles_enabled { "ON" } else { "OFF" },
                        cfg.particle_cap,
                        cfg.particle_distance,
                        pcat::format_disabled(cfg.particle_mask)
                    ),
                ),
            },
            "fog" => match parts.get(2).copied() {
                Some("terrain") => {
                    let next = parse_bool(parts.get(3).copied()).unwrap_or(!cfg.fog_terrain);
                    cfg.fog_terrain = next;
                    s.apply_config(cfg);
                    reply(host, format!("[Sodium Extra] Terrain fog {}", if next { "ON" } else { "OFF" }));
                }
                Some("nether") => {
                    let next = parse_bool(parts.get(3).copied()).unwrap_or(!cfg.fog_nether);
                    cfg.fog_nether = next;
                    s.apply_config(cfg);
                    reply(host, format!("[Sodium Extra] Nether fog {}", if next { "ON" } else { "OFF" }));
                }
                Some("water") => {
                    let next = parse_bool(parts.get(3).copied()).unwrap_or(!cfg.fog_water);
                    cfg.fog_water = next;
                    s.apply_config(cfg);
                    reply(host, format!("[Sodium Extra] Water fog {}", if next { "ON" } else { "OFF" }));
                }
                Some("lava") => {
                    let next = parse_bool(parts.get(3).copied()).unwrap_or(!cfg.fog_lava);
                    cfg.fog_lava = next;
                    s.apply_config(cfg);
                    reply(host, format!("[Sodium Extra] Lava fog {}", if next { "ON" } else { "OFF" }));
                }
                Some("snow") => {
                    let next = parse_bool(parts.get(3).copied()).unwrap_or(!cfg.fog_powder_snow);
                    cfg.fog_powder_snow = next;
                    s.apply_config(cfg);
                    reply(host, format!("[Sodium Extra] Powder snow fog {}", if next { "ON" } else { "OFF" }));
                }
                Some("scale") => {
                    if let Some(v) = parts.get(3).and_then(|x| x.parse::<f32>().ok()) {
                        let tenths = ((v * 10.0).round() as u32).clamp(5, 80);
                        cfg.fog_scale_tenths = tenths;
                        s.apply_config(cfg);
                        reply(
                            host,
                            format!("[Sodium Extra] Fog distance multiplier set to {:.1}x.", tenths as f32 / 10.0),
                        );
                    } else {
                        reply(host, "[Sodium Extra] Usage: /sox fog scale <0.5..8.0>".into());
                    }
                }
                _ => reply(
                    host,
                    "[Sodium Extra] Usage: /sox fog <terrain|nether|water|lava|snow|scale <1..8>> [on|off]".into(),
                ),
            },
            "dfps" => match parts.get(2).copied() {
                Some("on") => {
                    cfg.dynamic_fps = true;
                    s.apply_config(cfg);
                    reply(host, "[Sodium Extra] Dynamic FPS ON.".into());
                }
                Some("off") => {
                    cfg.dynamic_fps = false;
                    s.apply_config(cfg);
                    reply(host, "[Sodium Extra] Dynamic FPS OFF.".into());
                }
                Some("unfocused") => {
                    if let Some(n) = parts.get(3).and_then(|x| x.parse::<i32>().ok()) {
                        cfg.unfocused_fps = n.clamp(0, 120);
                        s.apply_config(cfg);
                        reply(
                            host,
                            format!("[Sodium Extra] Unfocused FPS cap set to {} (0=off).", cfg.unfocused_fps),
                        );
                    } else {
                        reply(host, "[Sodium Extra] Usage: /sox dfps unfocused <0..120>".into());
                    }
                }
                Some("minimized") => {
                    if let Some(n) = parts.get(3).and_then(|x| x.parse::<i32>().ok()) {
                        cfg.minimized_fps = n.clamp(-1, 60);
                        s.apply_config(cfg);
                        reply(
                            host,
                            format!("[Sodium Extra] Minimized FPS cap set to {} (0=skip render, -1=off).", cfg.minimized_fps),
                        );
                    } else {
                        reply(host, "[Sodium Extra] Usage: /sox dfps minimized <-1|0|1..60>".into());
                    }
                }
                _ => reply(
                    host,
                    format!(
                        "[Sodium Extra] Dynamic FPS: {} (unfocused={} FPS, minimized={})",
                        if cfg.dynamic_fps { "ON" } else { "OFF" },
                        cfg.unfocused_fps,
                        if cfg.minimized_fps == 0 {
                            "skip render".to_owned()
                        } else if cfg.minimized_fps < 0 {
                            "off".to_owned()
                        } else {
                            format!("{} FPS", cfg.minimized_fps)
                        }
                    ),
                ),
            },
            _ => {
                let t = s.telemetry();
                let cp = s.culled_particles.load(Ordering::Relaxed);
                let cs = s.culled_shadows.load(Ordering::Relaxed);
                let cf = s.culled_frames.load(Ordering::Relaxed);
                reply(
                    host,
                    format!(
                        "[Sodium Extra v{VERSION}] {} | {} FPS (1% low: {} FPS, {:.1}ms CPU, {:.1}ms GPU)",
                        if cfg.enabled { "ACTIVE" } else { "OFF" },
                        t.avg_fps,
                        t.low_1pct_fps,
                        t.avg_ms,
                        t.gpu_ms,
                    ),
                );
                reply(
                    host,
                    format!(
                        "  Culled: particles={cp} (live {}) | shadows={cs} | itemFrames={cf} | blur={} | dfps={}/{}",
                        t.active_particles,
                        if cfg.menu_blur { "on" } else { "off" },
                        cfg.unfocused_fps,
                        cfg.minimized_fps,
                    ),
                );
                reply(
                    host,
                    format!(
                        "  Fog: terrain={} water={} nether={} ({:.1}x) | Horizon: {}",
                        if cfg.fog_terrain { "on" } else { "off" },
                        if cfg.fog_water { "on" } else { "off" },
                        if cfg.fog_nether { "on" } else { "off" },
                        cfg.fog_scale_tenths as f32 / 10.0,
                        t.horizon_summary,
                    ),
                );
            }
        }
        Flow::Cancel
    }

    fn gui_render_post(&self, host: &dyn ClientHost, event: &mut GuiRenderPostEvent<'_>) {
        let s = shared();
        let cfg = s.config();
        if event.gui_hidden || host.is_paused() || !cfg.enabled || !cfg.hud_overlay {
            return;
        }
        let t = s.telemetry();
        if !t.in_world {
            return;
        }
        let dfps = s.dfps_active_limit.load(Ordering::Relaxed);
        let suffix = if dfps >= 0 {
            format!(" [DFPS:{dfps}]")
        } else {
            String::new()
        };
        let line1 = format!(
            "SOX {} FPS (1%: {}) | GPU {:.1}ms{}",
            t.avg_fps, t.low_1pct_fps, t.gpu_ms, suffix
        );
        let line2 = format!(
            "P:{} (-{})  Sh:-{}  Fr:-{}  Mobs:{}  Items:{}",
            t.active_particles,
            s.culled_particles.load(Ordering::Relaxed),
            s.culled_shadows.load(Ordering::Relaxed),
            s.culled_frames.load(Ordering::Relaxed),
            t.mobs,
            t.dropped_items,
        );
        let w = (line1.len().max(line2.len()) as f32) * 5.6 + 10.0;
        event.batch.fill([6.0, 6.0, w, 24.0], 0x9000_0000);
        event.batch.text(&line1, [10.0, 9.0], 0xFF7B_F1A8, true);
        event.batch.text(&line2, [10.0, 19.0], 0xFFD0_D8E0, true);
    }
}

fn parse_bool(s: Option<&str>) -> Option<bool> {
    match s?.to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" => Some(true),
        "off" | "false" | "0" | "no" => Some(false),
        _ => None,
    }
}
