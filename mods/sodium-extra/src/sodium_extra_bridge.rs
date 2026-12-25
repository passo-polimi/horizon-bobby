//! Horizon 26.4.1 Bridge for Sodium Extra + Dynamic FPS (`game::sodium_extra_bridge`).
//!
//! Runs inside `horizon_client::game` via two lightweight, zero-conflict mixins:
//! - `frame_post` (`native_render_frame_post`, disjoint from `voxy_dh`'s `native_render_frame_pre`):
//!   syncs live camera/dimension, collects GPU/entity/particle/FPS telemetry, and applies
//!   one-click Horizon native graphics presets (`graphics_ui::set_key` + `Event::Changed`).
//! - `entity_shadows` (`entity_shadow_casters` RETURN): distance-culls & caps entity shadow
//!   casters around the camera.

use crate::game::Game;
use glam::DVec3;
use std::cell::RefCell;
use std::time::{Duration, Instant};

const TELEMETRY_EVERY: Duration = Duration::from_millis(200);

struct BridgeState {
    metrics: sodium_extra::policy::FrameMetrics,
    last_telemetry: Instant,
}

impl Default for BridgeState {
    fn default() -> Self {
        Self {
            metrics: sodium_extra::policy::FrameMetrics::default(),
            last_telemetry: Instant::now() - TELEMETRY_EVERY,
        }
    }
}

thread_local! {
    static STATE: RefCell<BridgeState> = RefCell::new(BridgeState::default());
}

/// Called once per frame from `native_render_frame_post` (`HEAD` mixin).
pub(crate) fn frame_post(game: &mut Game<'_>, elapsed: Duration) {
    let shared = sodium_extra::shared();

    // Sync live camera position & dimension for distance-based culling and granular fog.
    if let Some((pos, _, _)) = game.camera_view(1.0) {
        shared.set_camera([pos.x, pos.y, pos.z]);
    } else if let Some(player) = &game.player {
        shared.set_camera([player.position.x, player.position.y, player.position.z]);
    }
    shared.set_dimension(sodium_extra::policy::DimensionKind::from_id(game.dim.id()));

    // Apply any queued Horizon native graphics preset/tuning keys cleanly via Horizon's
    // own `graphics_ui::set_key` + `Event::Changed` path (auto-saves `horizon-graphics.txt`!).
    let pending_keys = shared.drain_horizon_tuning();
    if !pending_keys.is_empty() {
        let mut applied = 0usize;
        let mut errors = Vec::new();
        for (key, value) in pending_keys {
            match horizon_client::graphics_ui::set_key(&mut game.settings, &key, &value) {
                Ok(()) => applied += 1,
                Err(why) => errors.push(format!("{key}={value} ({why})")),
            }
        }
        if applied > 0 {
            let _ = game.handle_option_events(vec![horizon_client::options_ui::Event::Changed]);
        }
        if !errors.is_empty() {
            shared.push_chat(format!("[Sodium Extra] Skipped tuning: {}", errors.join("; ")));
        }
    }

    // Update 120-frame FPS / 1% Low ring buffer & publish telemetry every 200ms.
    let us = elapsed.as_micros().min(u128::from(u32::MAX)) as u32;
    STATE.with_borrow_mut(|st| {
        if us > 0 {
            st.metrics.record_us(us);
        }
        if st.last_telemetry.elapsed() < TELEMETRY_EVERY {
            return;
        }
        st.last_telemetry = Instant::now();
        let (avg_fps, low_1pct_fps, avg_ms) = st.metrics.summary();
        let gpu_ms = game
            .renderer
            .as_ref()
            .and_then(|r| r.gpu_times.last().copied())
            .unwrap_or(0.0);
        let h = &game.settings.horizon;
        let horizon_summary = format!(
            "ent={:?} part={:?} leaf={:?} simp={} fog={}",
            h.entity_culling,
            h.particle_culling,
            h.leaf_culling,
            h.simple_distant_chunks,
            if h.fog { "on" } else { "off" }
        );
        shared.set_telemetry(sodium_extra::TelemetrySnapshot {
            in_world: game.player.is_some() && game.title.is_none(),
            focused: game.focused,
            avg_fps,
            low_1pct_fps,
            avg_ms,
            gpu_ms,
            active_particles: game.particles.len(),
            mobs: game.mobs.len(),
            dropped_items: game.dropped.len(),
            xp_orbs: game.orbs.len(),
            item_frames: game.item_frames.len(),
            horizon_summary,
        });
    });
}

/// Filters `Game::entity_shadow_casters` by distance & nearest-N cap around the live camera.
pub(crate) fn filter_shadow_casters(
    game: &Game<'_>,
    casters: Vec<(DVec3, f32, f32)>,
) -> Vec<(DVec3, f32, f32)> {
    let shared = sodium_extra::shared();
    let cfg = shared.config();
    if !cfg.enabled {
        return casters;
    }
    let camera = shared.camera();
    let _ = game;
    let raw: Vec<([f64; 3], f32, f32)> = casters
        .into_iter()
        .map(|(p, r, s)| ([p.x, p.y, p.z], r, s))
        .collect();
    let (kept, culled) = sodium_extra::policy::filter_shadow_casters_raw(camera, raw, &cfg);
    if culled > 0 {
        shared.note_culled_shadows(culled as u64);
    }
    kept.into_iter()
        .map(|(p, r, s)| (DVec3::new(p[0], p[1], p[2]), r, s))
        .collect()
}
