//! Voxy DH (Super-Optimized) — Native Mod Crate for Horizon 26.4.1 (API 0.2).
//!
//! Responsibilities of this crate (compiled once against the Horizon SDK with zero
//! external crates.io dependencies):
//! - Registers in-game settings (`Options > Mods > Voxy DH > Config`).
//! - Registers `/voxy` (and `/dh` alias) client commands with chat feedback.
//! - Renders an optional compact performance & VRAM telemetry HUD (`gui_render_post`).
//! - Publishes a lock-free / lightweight `SharedState` read by the `voxy_dh_bridge`
//!   and `voxy_dh_engine` support modules running inside `horizon_client::game`.

use mod_api::{
    ClientHost, Command, CommandEvent, Flow, GuiRenderPostEvent, Hooks,
    RegisterClientCommandsEvent, Registrar, RegistrationContext, RenderFramePreEvent,
    SettingChangedEvent, SettingSpec, Text,
};
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU64, Ordering},
};

pub const MOD_ID: &str = "voxy_dh";
pub const VERSION: &str = "0.4.0";

/// Supported LOD render distances in chunks.
pub const DISTANCES: [i32; 6] = [64, 128, 256, 384, 512, 1024];

/// Horizontal detail presets matching Distant Horizons / Voxy quadtree split ratios.
pub const HORIZONTAL_NAMES: [&str; 5] = ["lowest", "low", "medium", "high", "extreme"];

/// Voxy-style vertical RLE compression presets.
pub const VERTICAL_NAMES: [&str; 4] = ["low", "medium", "high", "ultra"];

/// Snapshot of user settings consumed by the native bridge each frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfigSnapshot {
    pub enabled: bool,
    pub distance_chunks: i32,
    /// 0=Lowest, 1=Low, 2=Medium, 3=High, 4=Extreme
    pub horizontal_quality: u8,
    /// 0=Low (max FPS / iGPU), 1=Medium, 2=High, 3=Ultra (lossless RLE)
    pub vertical_quality: u8,
    pub distant_generation: bool,
    pub cave_culling: bool,
    pub narrow_pack_12b: bool,
    pub anvil_preload: bool,
    pub overdraw_margin: i32,
    pub hud_stats: bool,
    pub debug_colors: bool,
}

impl Default for ConfigSnapshot {
    fn default() -> Self {
        Self {
            enabled: true,
            distance_chunks: 256,
            horizontal_quality: 2, // Medium
            vertical_quality: 2,   // High (great iGPU balance)
            distant_generation: true,
            cave_culling: true,
            narrow_pack_12b: true,
            anvil_preload: true,
            overdraw_margin: 0,
            hud_stats: false,
            debug_colors: false,
        }
    }
}

/// Live telemetry written by `voxy_dh_bridge` and rendered by `gui_render_post` / `/voxy status`.
#[derive(Clone, Debug, Default)]
pub struct TelemetrySnapshot {
    pub active: bool,
    pub paused_by_builtin_lod: bool,
    pub shown_sections: usize,
    pub wanted_sections: usize,
    pub queued_jobs: usize,
    pub loaded_sections: usize,
    pub generated_sections: usize,
    pub chunks_ingested: usize,
    pub quads: usize,
    pub packed_narrow_tiles: usize,
    pub packed_wide_tiles: usize,
    pub raw_tiles: usize,
    pub anvil_queued: usize,
    pub anvil_done: usize,
    pub anvil_sections_total: usize,
    pub anvil_sections_done: usize,
    pub anvil_skipped_proto: usize,
    pub anvil_relighted: usize,
    pub valid_dhs_reused: usize,
    pub stale_dhs_replaced: usize,
    pub dark_columns_pct: u8,
    pub anvil_running: bool,
    pub near_radius: i32,
    pub generator_available: bool,
    pub storage_mode: String,
    pub vram_est_kib: usize,
}

/// One-shot control actions issued by `/voxy` commands and consumed by `voxy_dh_bridge`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlAction {
    Save,
    Clear,
    Replan,
    PreloadNow,
}

/// Shared state connecting the `mod_api::Hooks` crate with the game-mirror support modules.
pub struct SharedState {
    pub enabled: AtomicBool,
    pub distance_chunks: AtomicI32,
    pub horizontal_quality: AtomicU8,
    pub vertical_quality: AtomicU8,
    pub distant_generation: AtomicBool,
    pub cave_culling: AtomicBool,
    pub narrow_pack_12b: AtomicBool,
    pub anvil_preload: AtomicBool,
    pub overdraw_margin: AtomicI32,
    pub hud_stats: AtomicBool,
    pub debug_colors: AtomicBool,
    pub config_generation: AtomicU64,
    pub active_radius_chunks: AtomicI32,
    actions: Mutex<Vec<ControlAction>>,
    telemetry: Mutex<TelemetrySnapshot>,
    pending_chat: Mutex<Vec<String>>,
}

impl SharedState {
    fn new() -> Self {
        let d = ConfigSnapshot::default();
        Self {
            enabled: AtomicBool::new(d.enabled),
            distance_chunks: AtomicI32::new(d.distance_chunks),
            horizontal_quality: AtomicU8::new(d.horizontal_quality),
            vertical_quality: AtomicU8::new(d.vertical_quality),
            distant_generation: AtomicBool::new(d.distant_generation),
            cave_culling: AtomicBool::new(d.cave_culling),
            narrow_pack_12b: AtomicBool::new(d.narrow_pack_12b),
            anvil_preload: AtomicBool::new(d.anvil_preload),
            overdraw_margin: AtomicI32::new(d.overdraw_margin),
            hud_stats: AtomicBool::new(d.hud_stats),
            debug_colors: AtomicBool::new(d.debug_colors),
            config_generation: AtomicU64::new(1),
            active_radius_chunks: AtomicI32::new(0),
            actions: Mutex::new(Vec::new()),
            telemetry: Mutex::new(TelemetrySnapshot::default()),
            pending_chat: Mutex::new(Vec::new()),
        }
    }

    pub fn config(&self) -> ConfigSnapshot {
        ConfigSnapshot {
            enabled: self.enabled.load(Ordering::Relaxed),
            distance_chunks: self.distance_chunks.load(Ordering::Relaxed),
            horizontal_quality: self.horizontal_quality.load(Ordering::Relaxed),
            vertical_quality: self.vertical_quality.load(Ordering::Relaxed),
            distant_generation: self.distant_generation.load(Ordering::Relaxed),
            cave_culling: self.cave_culling.load(Ordering::Relaxed),
            narrow_pack_12b: self.narrow_pack_12b.load(Ordering::Relaxed),
            anvil_preload: self.anvil_preload.load(Ordering::Relaxed),
            overdraw_margin: self.overdraw_margin.load(Ordering::Relaxed),
            hud_stats: self.hud_stats.load(Ordering::Relaxed),
            debug_colors: self.debug_colors.load(Ordering::Relaxed),
        }
    }

    pub fn apply_config(&self, cfg: ConfigSnapshot) {
        self.enabled.store(cfg.enabled, Ordering::Relaxed);
        self.distance_chunks
            .store(cfg.distance_chunks.clamp(32, 1024), Ordering::Relaxed);
        self.horizontal_quality
            .store(cfg.horizontal_quality.min(4), Ordering::Relaxed);
        self.vertical_quality
            .store(cfg.vertical_quality.min(3), Ordering::Relaxed);
        self.distant_generation
            .store(cfg.distant_generation, Ordering::Relaxed);
        self.cave_culling.store(cfg.cave_culling, Ordering::Relaxed);
        self.narrow_pack_12b
            .store(cfg.narrow_pack_12b, Ordering::Relaxed);
        self.anvil_preload
            .store(cfg.anvil_preload, Ordering::Relaxed);
        self.overdraw_margin
            .store(cfg.overdraw_margin.clamp(0, 4), Ordering::Relaxed);
        self.hud_stats.store(cfg.hud_stats, Ordering::Relaxed);
        self.debug_colors.store(cfg.debug_colors, Ordering::Relaxed);
        self.config_generation.fetch_add(1, Ordering::Release);
    }

    pub fn push_action(&self, action: ControlAction) {
        if let Ok(mut q) = self.actions.lock() {
            q.push(action);
        }
    }

    pub fn drain_actions(&self) -> Vec<ControlAction> {
        self.actions
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default()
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
}

pub fn shared() -> &'static SharedState {
    static STATE: OnceLock<SharedState> = OnceLock::new();
    STATE.get_or_init(SharedState::new)
}

fn sync_from_host(host: &dyn ClientHost) {
    let mut cfg = ConfigSnapshot::default();
    if let Some(v) = host.setting_bool("enabled") {
        cfg.enabled = v;
    }
    if let Some(idx) = host.setting_choice("distance") {
        cfg.distance_chunks = DISTANCES[(idx as usize).min(DISTANCES.len() - 1)];
    }
    if let Some(idx) = host.setting_choice("horizontal_quality") {
        cfg.horizontal_quality = (idx as u8).min(4);
    }
    if let Some(idx) = host.setting_choice("vertical_quality") {
        cfg.vertical_quality = (idx as u8).min(3);
    }
    if let Some(v) = host.setting_bool("distant_generation") {
        cfg.distant_generation = v;
    }
    if let Some(v) = host.setting_bool("cave_culling") {
        cfg.cave_culling = v;
    }
    if let Some(v) = host.setting_bool("narrow_pack_12b") {
        cfg.narrow_pack_12b = v;
    }
    if let Some(v) = host.setting_bool("anvil_preload") {
        cfg.anvil_preload = v;
    }
    if let Some(v) = host.setting_f64("overdraw_margin") {
        cfg.overdraw_margin = (v.round() as i32).clamp(0, 4);
    }
    if let Some(v) = host.setting_bool("hud_stats") {
        cfg.hud_stats = v;
    }
    if let Some(v) = host.setting_bool("debug_colors") {
        cfg.debug_colors = v;
    }
    shared().apply_config(cfg);
}

#[derive(Default)]
struct VoxyDhMod {
    synced_once: AtomicBool,
}

#[mod_api::horizon_mod]
impl Hooks for VoxyDhMod {
    fn register(&self, r: &mut dyn Registrar, _cx: &RegistrationContext) {
        let _ = r.register_setting(SettingSpec::toggle("enabled", "Voxy DH Enabled", true));
        let _ = r.register_setting(SettingSpec::choice(
            "distance",
            "LOD Render Distance (chunks)",
            ["64", "128", "256", "384", "512", "1024"],
            2, // 256 chunks default
        ));
        let _ = r.register_setting(SettingSpec::choice(
            "horizontal_quality",
            "Horizontal Detail",
            ["Lowest", "Low", "Medium", "High", "Extreme"],
            2, // Medium
        ));
        let _ = r.register_setting(SettingSpec::choice(
            "vertical_quality",
            "Vertical RLE Quality (Voxy)",
            ["Low (Max FPS)", "Medium", "High", "Ultra (Lossless)"],
            2, // High
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "narrow_pack_12b",
            "12-Byte Narrow GPU Quads (10x VRAM)",
            true,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "cave_culling",
            "Overworld Cave Culling",
            true,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "distant_generation",
            "Distant Worldgen (Singleplayer)",
            true,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "anvil_preload",
            "Multithreaded Anvil/Bobby Preloader",
            true,
        ));
        let _ = r.register_setting(SettingSpec::range(
            "overdraw_margin",
            "Near Overdraw Margin (chunks)",
            0.0,
            4.0,
            1.0,
            0.0,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "hud_stats",
            "Performance Telemetry HUD",
            false,
        ));
        let _ = r.register_setting(SettingSpec::toggle(
            "debug_colors",
            "Debug LOD Detail Colors",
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

    fn register_client_commands(
        &self,
        _host: &mut dyn ClientHost,
        event: &mut RegisterClientCommandsEvent<'_>,
    ) {
        for root in ["voxy", "dh"] {
            event.commands.push(Command::new(root));
            event
                .commands
                .push(Command::new(&format!("{root} <args:text>")));
        }
    }

    fn command(&self, host: &mut dyn ClientHost, event: &mut CommandEvent<'_>) -> Flow {
        let mut words = event.command.split_whitespace();
        let Some(root) = words.next() else {
            return Flow::Continue;
        };
        if !matches!(root, "voxy" | "dh" | "distanthorizons") {
            return Flow::Continue;
        }
        let args: Vec<&str> = words.collect();
        let state = shared();
        let mut cfg = state.config();

        let reply = match args.as_slice() {
            [] | ["status"] => {
                let t = state.telemetry();
                if t.paused_by_builtin_lod {
                    format!(
                        "[Voxy DH {VERSION}] Paused: Video Settings > LOD Distance > 0. Set built-in LOD Distance to Off to use Voxy DH."
                    )
                } else if !t.active {
                    format!(
                        "[Voxy DH {VERSION}] Inactive (enabled={}, distance={}c)",
                        cfg.enabled, cfg.distance_chunks
                    )
                } else {
                    let preload = if t.anvil_running {
                        format!(
                            " | preload {}/{} D6 ({} chk, {} relit, {} proto)",
                            t.anvil_sections_done,
                            t.anvil_sections_total,
                            t.anvil_done,
                            t.anvil_relighted,
                            t.anvil_skipped_proto,
                        )
                    } else if t.anvil_done > 0 || t.stale_dhs_replaced > 0 {
                        format!(
                            " | cache {} ok / {} rebuilt ({} chk, {} relit)",
                            t.valid_dhs_reused,
                            t.stale_dhs_replaced,
                            t.anvil_done,
                            t.anvil_relighted,
                        )
                    } else {
                        String::new()
                    };
                    format!(
                        "[Voxy DH {VERSION}] {}/{} sec ({} quads, ~{:.1} MiB VRAM: {} 12B/{} 24B/{} raw) | {} q | {} RAM | dark {}% | near {}c (m={}) | gen {} | {}{}",
                        t.shown_sections,
                        t.wanted_sections,
                        t.quads,
                        t.vram_est_kib as f64 / 1024.0,
                        t.packed_narrow_tiles,
                        t.packed_wide_tiles,
                        t.raw_tiles,
                        t.queued_jobs,
                        t.loaded_sections,
                        t.dark_columns_pct,
                        t.near_radius,
                        cfg.overdraw_margin,
                        if t.generator_available { "on" } else { "cache" },
                        t.storage_mode,
                        preload,
                    )
                }
            }
            ["on"] | ["off"] => {
                cfg.enabled = args[0] == "on";
                host.set_setting(MOD_ID, "enabled", &cfg.enabled.to_string());
                state.apply_config(cfg);
                format!(
                    "[Voxy DH] {}",
                    if cfg.enabled { "Enabled" } else { "Disabled" }
                )
            }
            ["distance", n] => match n.parse::<i32>() {
                Ok(n) => {
                    let idx = DISTANCES
                        .iter()
                        .position(|&d| d >= n)
                        .unwrap_or(DISTANCES.len() - 1);
                    cfg.distance_chunks = DISTANCES[idx];
                    host.set_setting(MOD_ID, "distance", &idx.to_string());
                    state.apply_config(cfg);
                    format!("[Voxy DH] LOD render distance: {} chunks", cfg.distance_chunks)
                }
                Err(_) => "[Voxy DH] Usage: /voxy distance <64|128|256|384|512|1024>".to_owned(),
            },
            ["quality", q] => {
                if let Some(idx) = HORIZONTAL_NAMES.iter().position(|&n| n == q.to_lowercase()) {
                    cfg.horizontal_quality = idx as u8;
                    host.set_setting(MOD_ID, "horizontal_quality", &idx.to_string());
                    state.apply_config(cfg);
                    format!("[Voxy DH] Horizontal quality: {}", HORIZONTAL_NAMES[idx])
                } else {
                    format!(
                        "[Voxy DH] Quality presets: {}",
                        HORIZONTAL_NAMES.join(" | ")
                    )
                }
            }
            ["vertical", q] => {
                if let Some(idx) = VERTICAL_NAMES.iter().position(|&n| n == q.to_lowercase()) {
                    cfg.vertical_quality = idx as u8;
                    host.set_setting(MOD_ID, "vertical_quality", &idx.to_string());
                    state.apply_config(cfg);
                    state.push_action(ControlAction::Replan);
                    format!("[Voxy DH] Vertical RLE quality: {}", VERTICAL_NAMES[idx])
                } else {
                    format!(
                        "[Voxy DH] Vertical presets: {}",
                        VERTICAL_NAMES.join(" | ")
                    )
                }
            }
            ["caves", v] if matches!(*v, "on" | "off") => {
                cfg.cave_culling = *v == "on";
                host.set_setting(MOD_ID, "cave_culling", &cfg.cave_culling.to_string());
                state.apply_config(cfg);
                format!("[Voxy DH] Cave culling: {}", v)
            }
            ["generation", v] if matches!(*v, "on" | "off") => {
                cfg.distant_generation = *v == "on";
                host.set_setting(
                    MOD_ID,
                    "distant_generation",
                    &cfg.distant_generation.to_string(),
                );
                state.apply_config(cfg);
                format!("[Voxy DH] Distant generation: {}", v)
            }
            ["pack", v] if matches!(*v, "on" | "off") => {
                cfg.narrow_pack_12b = *v == "on";
                host.set_setting(MOD_ID, "narrow_pack_12b", &cfg.narrow_pack_12b.to_string());
                state.apply_config(cfg);
                state.push_action(ControlAction::Replan);
                format!("[Voxy DH] 12-byte narrow GPU quad packing: {}", v)
            }
            ["margin", n] => match n.parse::<i32>() {
                Ok(m) if (0..=4).contains(&m) => {
                    cfg.overdraw_margin = m;
                    host.set_setting(MOD_ID, "overdraw_margin", &m.to_string());
                    state.apply_config(cfg);
                    state.push_action(ControlAction::Replan);
                    format!("[Voxy DH] Near overdraw margin: {} chunks", m)
                }
                _ => "[Voxy DH] Usage: /voxy margin <0..4>".to_owned(),
            },
            ["hud", v] if matches!(*v, "on" | "off") => {
                cfg.hud_stats = *v == "on";
                host.set_setting(MOD_ID, "hud_stats", &cfg.hud_stats.to_string());
                state.apply_config(cfg);
                format!("[Voxy DH] Telemetry HUD: {}", v)
            }
            ["debug", v] if matches!(*v, "on" | "off") => {
                cfg.debug_colors = *v == "on";
                host.set_setting(MOD_ID, "debug_colors", &cfg.debug_colors.to_string());
                state.apply_config(cfg);
                format!("[Voxy DH] Debug LOD colors: {}", v)
            }
            ["save"] => {
                state.push_action(ControlAction::Save);
                "[Voxy DH] Flushing dirty LOD sections to disk...".to_owned()
            }
            ["clear"] => {
                state.push_action(ControlAction::Clear);
                "[Voxy DH] Clearing LOD cache and rebuilding...".to_owned()
            }
            ["preload"] => {
                state.push_action(ControlAction::PreloadNow);
                "[Voxy DH] Triggered multithreaded Anvil/Bobby cache scan...".to_owned()
            }
            _ => "[Voxy DH] /voxy [status | on | off | distance <64..1024> | quality <lowest..extreme> | vertical <low..ultra> | caves <on|off> | generation <on|off> | pack <on|off> | margin <0..4> | hud <on|off> | debug <on|off> | preload | save | clear]".to_owned(),
        };

        let _ = host.chat_line(Text::literal(reply));
        Flow::Cancel
    }

    fn gui_render_post(&self, host: &dyn ClientHost, event: &mut GuiRenderPostEvent<'_>) {
        if event.gui_hidden || host.is_paused() {
            return;
        }
        let state = shared();
        let cfg = state.config();
        if !cfg.hud_stats && !cfg.debug_colors {
            return;
        }
        let t = state.telemetry();
        if !t.active {
            return;
        }
        let [_, screen_h] = event.batch.size();
        let mut lines = Vec::with_capacity(3);
        lines.push(format!(
            "Voxy DH {VERSION}: {}/{} sec | {}k quads | ~{:.1} MiB",
            t.shown_sections,
            t.wanted_sections,
            t.quads / 1000,
            t.vram_est_kib as f64 / 1024.0,
        ));
        lines.push(format!(
            "q:{} ram:{} dark:{}% | 12B:{} 24B:{} raw:{}",
            t.queued_jobs,
            t.loaded_sections,
            t.dark_columns_pct,
            t.packed_narrow_tiles,
            t.packed_wide_tiles,
            t.raw_tiles,
        ));
        if t.anvil_running {
            lines.push(format!(
                "Anvil: {}/{} D6 ({} chk, {} relit)",
                t.anvil_sections_done, t.anvil_sections_total, t.anvil_done, t.anvil_relighted
            ));
        }

        let box_w = 225.0f32;
        let box_h = 10.0 * lines.len() as f32 + 6.0;
        let ox = 4.0f32;
        let oy = (screen_h - box_h - 4.0).max(4.0);
        event.batch.fill([ox, oy, box_w, box_h], 0x9000_0000);
        for (i, line) in lines.iter().enumerate() {
            event.batch.text(
                line,
                [ox + 4.0, oy + 3.0 + 10.0 * i as f32],
                0xFF_E6F0FF,
                true,
            );
        }
    }
}
