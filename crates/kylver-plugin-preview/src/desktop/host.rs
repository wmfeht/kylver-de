// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Result, bail};
use kylver_luau::ExtensionManifest;
use kylver_luau::desktop::{
    DesktopEffect, DesktopModuleBundle, DesktopSubscription, DesktopValue, DesktopWidgetInstance,
    QueuedEvent, SceneTrackState,
};
use kylver_luau::ext_manifest::compile_desktop_permissions;
use kylver_shell_harness::desktop_trace::{
    DesktopTrace, TRACE_FORMAT_VERSION, TraceEvent, TraceStepRecord, TraceTrackSnapshot,
    diff_model_keys, export_sanitized_trace, format_utc_clock, next_timer_deadline_ms,
    next_wall_clock_due_ms, snapshot_tracks_with_prev,
};
use kylver_tokens::SemanticTokens;
use serde_json::{Value, json};

use super::fixture::{ContextRequest, DesktopFixtureConfig, PermissionOutcome, WallpaperBackdrop};
use super::raster::MeshTileCache;
use crate::state::DiagnosticReport;

pub struct DesktopPreviewInit {
    pub plugin_dir: PathBuf,
    pub plugin_id: String,
    pub tokens: SemanticTokens,
    pub active_preset: String,
    pub scale: f32,
}

struct StepEntry<'a> {
    event_kind: &'a str,
    prev_model: &'a DesktopValue,
    emitted_effects: Vec<String>,
    blocked_effects: Vec<String>,
    skipped_samples: u64,
}

pub struct DesktopPreviewHost {
    plugin_dir: PathBuf,
    plugin_id: String,
    manifest: Option<ExtensionManifest>,
    instance: Option<DesktopWidgetInstance>,
    tracks: SceneTrackState,
    cache: MeshTileCache,
    pub fixture: DesktopFixtureConfig,
    tokens: SemanticTokens,
    active_preset: String,
    theme_revision: u64,
    now_ms: u64,
    frozen: bool,
    reloads: u64,
    last_eval_us: u64,
    diagnostic: Option<DiagnosticReport>,
    events: Vec<TraceEvent>,
    timeline: Vec<TraceStepRecord>,
    last_tracks: Vec<TraceTrackSnapshot>,
    blocked_external_effects: Vec<String>,
}

impl DesktopPreviewHost {
    #[must_use]
    pub fn new(init: DesktopPreviewInit) -> Self {
        let manifest = ExtensionManifest::from_file(&init.plugin_dir.join("manifest.toml")).ok();
        let fixture = DesktopFixtureConfig::for_manifest(manifest.as_ref(), init.scale);
        let mut host = Self {
            plugin_dir: init.plugin_dir,
            plugin_id: init.plugin_id,
            manifest,
            instance: None,
            tracks: SceneTrackState::default(),
            cache: MeshTileCache::new(),
            fixture,
            tokens: init.tokens,
            active_preset: init.active_preset,
            theme_revision: 1,
            now_ms: 0,
            frozen: false,
            reloads: 0,
            last_eval_us: 0,
            diagnostic: None,
            events: Vec::new(),
            timeline: Vec::new(),
            last_tracks: Vec::new(),
            blocked_external_effects: Vec::new(),
        };
        let _ = host.reload(false);
        host
    }

    pub fn reload(&mut self, is_reload: bool) -> (Option<DiagnosticReport>, String) {
        if is_reload {
            self.reloads = self.reloads.saturating_add(1);
        }
        let started = Instant::now();
        let res = self.load_and_mount(started, is_reload);
        match res {
            Ok(label) => {
                self.diagnostic = None;
                (None, label)
            }
            Err(err) => {
                self.last_eval_us = started.elapsed().as_micros() as u64;
                let diag = self.error_report("Desktop widget error", err);
                self.diagnostic = Some(diag.clone());
                (Some(diag), "Desktop widget reload failed".to_owned())
            }
        }
    }

    fn error_report(&self, kind: &'static str, message: String) -> DiagnosticReport {
        DiagnosticReport {
            kind,
            message,
            detail: Some(
                "Keeping previous scene inert. External commands are never executed offline."
                    .to_owned(),
            ),
            last_render_us: Some(self.last_eval_us),
            reloads: self.reloads,
            timeouts: 0,
            stale: self.instance.is_some(),
        }
    }

    fn load_and_mount(
        &mut self,
        started: Instant,
        is_reload: bool,
    ) -> std::result::Result<String, String> {
        let manifest_path = self.plugin_dir.join("manifest.toml");
        let manifest = ExtensionManifest::from_file(&manifest_path)
            .map_err(|e| format!("manifest error: {e}"))?;
        let perms =
            compile_desktop_permissions(&manifest).map_err(|e| format!("permission error: {e}"))?;
        let bundle =
            DesktopModuleBundle::compile_from_dir(&manifest.id, &self.plugin_dir, &manifest.entry)
                .map_err(|e| format!("script error: {e}"))?;
        if is_reload {
            self.fixture.merge_manifest(&manifest);
        } else {
            self.fixture = DesktopFixtureConfig::for_manifest(Some(&manifest), self.fixture.scale);
        }
        let ctx = self.fixture.build_context(ContextRequest {
            tokens: &self.tokens,
            active_preset: &self.active_preset,
            theme_revision: self.theme_revision,
            unix_s: self.fixture.initial_unix_s,
            frozen: self.frozen,
        });
        let (inst, outcome) = DesktopWidgetInstance::mount_with_permissions(
            format!("{}-preview", manifest.id),
            (bundle, Some(perms)),
            ctx,
            0,
        )
        .map_err(|e| format!("mount error: {e}"))?;
        self.last_eval_us = started.elapsed().as_micros() as u64;
        let label = format!(
            "Loaded desktop widget {} ({}us)",
            manifest.id, self.last_eval_us
        );
        self.manifest = Some(manifest);
        self.now_ms = 0;
        self.events.clear();
        self.timeline.clear();
        self.blocked_external_effects.clear();
        self.tracks = SceneTrackState::default();
        self.tracks.sync_scene(inst.scene(), 0, self.frozen);
        self.last_tracks = snapshot_tracks_with_prev(&self.tracks, &[], 0, self.frozen);
        self.simulate_effects(&outcome.emitted_effects, &mut Vec::new());
        self.instance = Some(inst);
        Ok(label)
    }

    #[must_use]
    pub fn instance(&self) -> Option<&DesktopWidgetInstance> {
        self.instance.as_ref()
    }

    #[must_use]
    pub fn tracks(&self) -> &SceneTrackState {
        &self.tracks
    }

    #[must_use]
    pub fn cache(&self) -> &MeshTileCache {
        &self.cache
    }

    #[must_use]
    pub const fn now_ms(&self) -> u64 {
        self.now_ms
    }

    #[must_use]
    pub fn current_unix_s(&self) -> i64 {
        self.fixture.initial_unix_s + (self.now_ms / 1_000) as i64
    }

    #[must_use]
    pub const fn is_frozen(&self) -> bool {
        self.frozen
    }

    #[must_use]
    pub fn timeline(&self) -> &[TraceStepRecord] {
        &self.timeline
    }

    #[must_use]
    pub fn diagnostic(&self) -> Option<&DiagnosticReport> {
        self.diagnostic.as_ref()
    }

    pub fn set_frozen(&mut self, frozen: bool) {
        self.frozen = frozen;
        self.refresh_context();
    }

    pub fn set_wallpaper(&mut self, wallpaper: WallpaperBackdrop) {
        self.fixture.wallpaper = wallpaper;
    }

    pub fn set_unix_time(&mut self, unix_s: i64) {
        self.fixture.initial_unix_s = unix_s;
        self.now_ms = 0;
        self.refresh_context();
    }

    pub fn set_scale(&mut self, scale: f32) {
        self.fixture.scale = scale.clamp(0.5, 4.0);
        self.refresh_context();
    }

    pub fn apply_theme(&mut self, tokens: SemanticTokens, preset: &str) {
        self.tokens = tokens;
        self.active_preset = preset.to_owned();
        self.theme_revision = self.theme_revision.saturating_add(1);
        self.refresh_context();
    }

    pub fn set_permission_outcome(&mut self, rule_id: &str, outcome: PermissionOutcome) {
        self.fixture.permissions.insert(rule_id.to_owned(), outcome);
        self.refresh_context();
    }

    pub fn cycle_permission(&mut self, rule_id: &str) {
        let next = self
            .fixture
            .permissions
            .get(rule_id)
            .copied()
            .unwrap_or(PermissionOutcome::Pending)
            .next();
        self.set_permission_outcome(rule_id, next);
    }

    pub fn refresh_context(&mut self) {
        let unix_s = self.current_unix_s();
        let next_ctx = self.fixture.build_context(ContextRequest {
            tokens: &self.tokens,
            active_preset: &self.active_preset,
            theme_revision: self.theme_revision,
            unix_s,
            frozen: self.frozen,
        });
        let Some(inst) = self.instance.as_mut() else {
            return;
        };
        let reduced = self.frozen || !next_ctx.theme.motion.animations_enabled;
        let prev_model = inst.model().clone();
        if let Err(err) = inst.dispatch_event(
            QueuedEvent::ContextRefresh {
                context: Box::new(next_ctx),
            },
            self.now_ms,
        ) {
            let msg = format!("context refresh failed: {err}");
            let diag = self.error_report("Desktop widget error", msg);
            self.diagnostic = Some(diag);
            return;
        }
        self.tracks.sync_scene(inst.scene(), self.now_ms, reduced);
        self.events.push(TraceEvent::ContextRefresh {
            at_ms: self.now_ms,
            theme: Some(DesktopFixtureConfig::trace_theme_config(
                &self.tokens,
                &self.active_preset,
                self.frozen,
            )),
            bounds: Some(self.fixture.bounds),
            scale: Some(self.fixture.scale),
        });
        self.record_step(StepEntry {
            event_kind: "context_refresh",
            prev_model: &prev_model,
            emitted_effects: Vec::new(),
            blocked_effects: Vec::new(),
            skipped_samples: 0,
        });
    }

    pub fn step_one_message(&mut self) -> Result<bool> {
        let reduced = self.reduced_motion();
        let Some(inst) = self.instance.as_mut() else {
            return Ok(false);
        };
        if inst.queued_len() > 0 {
            let prev_model = inst.model().clone();
            if let Some(res) = inst.drain_next(self.now_ms) {
                let outcome = res.map_err(|e| anyhow::anyhow!("step failed: {e}"))?;
                let effects = outcome.emitted_effects;
                let emitted = effects.iter().map(effect_tag).collect();
                self.tracks.sync_scene(inst.scene(), self.now_ms, reduced);
                let _ = inst;
                let mut blocked = Vec::new();
                self.simulate_effects(&effects, &mut blocked);
                self.record_step(StepEntry {
                    event_kind: "queued_event",
                    prev_model: &prev_model,
                    emitted_effects: emitted,
                    blocked_effects: blocked,
                    skipped_samples: 0,
                });
                return Ok(true);
            }
        }
        let next_ms = self
            .next_due_ms()
            .unwrap_or(self.now_ms.saturating_add(1_000));
        self.advance_time_ms(next_ms.saturating_sub(self.now_ms))?;
        Ok(true)
    }

    pub fn advance_time_ms(&mut self, delta_ms: u64) -> Result<()> {
        let prev_ms = self.now_ms;
        let target_ms = prev_ms.saturating_add(delta_ms);
        self.now_ms = target_ms;
        if delta_ms == 0 {
            return self.record_plain_advance(0);
        }
        let mut fired = false;
        fired |= self.fire_due_wall_clocks(prev_ms, target_ms)?;
        fired |= self.fire_due_every_timers(prev_ms, target_ms)?;
        fired |= self.fire_due_one_shot_timers(target_ms)?;
        if !fired {
            self.record_plain_advance(0)?;
        }
        Ok(())
    }

    fn record_plain_advance(&mut self, skipped: u64) -> Result<()> {
        self.events
            .push(TraceEvent::AdvanceTime { at_ms: self.now_ms });
        if let Some(inst) = self.instance.as_ref() {
            let prev_model = inst.model().clone();
            self.record_step(StepEntry {
                event_kind: "advance_time",
                prev_model: &prev_model,
                emitted_effects: Vec::new(),
                blocked_effects: Vec::new(),
                skipped_samples: skipped,
            });
        }
        Ok(())
    }

    fn fire_due_wall_clocks(&mut self, prev_ms: u64, target_ms: u64) -> Result<bool> {
        let due = self.collect_due_wall_clocks(prev_ms, target_ms);
        if due.is_empty() {
            return Ok(false);
        }
        let unix_s = self.current_unix_s();
        let tz = (!self.fixture.timezone.is_empty()).then(|| self.fixture.timezone.clone());
        let clock = format_utc_clock(unix_s, tz);
        for (key, revision, skipped) in due {
            self.events.push(TraceEvent::WallClockTick {
                at_ms: target_ms,
                unix_s: clock.unix_s,
                time: clock.time.clone(),
                weekday: clock.weekday.clone(),
                date: clock.date.clone(),
            });
            self.dispatch_and_record(
                "wall_clock_tick",
                QueuedEvent::WallClockTick {
                    key,
                    revision,
                    clock: clock.clone(),
                },
                skipped,
            )?;
        }
        Ok(true)
    }

    fn fire_due_every_timers(&mut self, prev_ms: u64, target_ms: u64) -> Result<bool> {
        let due = self.collect_due_every_timers(prev_ms, target_ms);
        if due.is_empty() {
            return Ok(false);
        }
        for (key, revision, skipped) in due {
            self.events.push(TraceEvent::EveryTick {
                at_ms: target_ms,
                key: key.clone(),
            });
            self.dispatch_and_record(
                "every_tick",
                QueuedEvent::EveryTick {
                    key,
                    revision,
                    now_ms: target_ms,
                },
                skipped,
            )?;
        }
        Ok(true)
    }

    fn fire_due_one_shot_timers(&mut self, target_ms: u64) -> Result<bool> {
        let shots = match self.instance.as_mut() {
            Some(inst) => inst.fire_due_one_shots(target_ms),
            None => return Ok(false),
        };
        if shots.is_empty() {
            return Ok(false);
        }
        for shot in shots {
            self.events
                .push(TraceEvent::AdvanceTime { at_ms: target_ms });
            self.dispatch_and_record("one_shot", shot, 0)?;
        }
        Ok(true)
    }

    fn collect_due_wall_clocks(&self, prev_ms: u64, target_ms: u64) -> Vec<(String, u64, u64)> {
        let Some(inst) = self.instance.as_ref() else {
            return Vec::new();
        };
        inst.subscriptions()
            .iter()
            .filter_map(|(k, s)| match s.subscription {
                DesktopSubscription::WallClock { step_ms, .. } => {
                    let due = next_wall_clock_due_ms(prev_ms, step_ms, s.anchor_ms);
                    (due <= target_ms).then(|| {
                        let crossed = crossed_steps(prev_ms, target_ms, s.anchor_ms, step_ms);
                        (k.clone(), s.revision, crossed.saturating_sub(1))
                    })
                }
                _ => None,
            })
            .collect()
    }

    fn collect_due_every_timers(&self, prev_ms: u64, target_ms: u64) -> Vec<(String, u64, u64)> {
        let Some(inst) = self.instance.as_ref() else {
            return Vec::new();
        };
        inst.subscriptions()
            .iter()
            .filter_map(|(k, s)| match s.subscription {
                DesktopSubscription::Every { interval_ms, .. } => {
                    let due = if s.next_due_ms > prev_ms {
                        s.next_due_ms
                    } else {
                        next_wall_clock_due_ms(prev_ms, interval_ms, s.anchor_ms)
                    };
                    (due <= target_ms).then(|| {
                        let crossed = crossed_steps(prev_ms, target_ms, s.anchor_ms, interval_ms);
                        (k.clone(), s.revision, crossed.saturating_sub(1))
                    })
                }
                _ => None,
            })
            .collect()
    }

    pub fn activate_node(&mut self, node_key: &str, tag: Option<&str>) -> Result<()> {
        let Some(inst) = self.instance.as_ref() else {
            bail!("no desktop widget loaded");
        };
        let resolved_tag = tag
            .map(str::to_owned)
            .or_else(|| {
                inst.scene()
                    .hit_rects
                    .iter()
                    .find(|h| h.key == node_key)
                    .and_then(|h| h.on_activate.as_ref().map(|b| b.tag.clone()))
            })
            .ok_or_else(|| anyhow::anyhow!("no activate binding found for node `{node_key}`"))?;
        self.events.push(TraceEvent::Activate {
            at_ms: self.now_ms,
            node_key: node_key.to_owned(),
            tag: resolved_tag.clone(),
        });
        self.dispatch_and_record(
            "activate",
            QueuedEvent::Activate {
                node_key: node_key.to_owned(),
                tag: resolved_tag,
            },
            0,
        )
    }

    pub fn deliver_service_sample(
        &mut self,
        source: &str,
        available: bool,
        value: DesktopValue,
    ) -> Result<()> {
        let Some(inst) = self.instance.as_ref() else {
            bail!("no desktop widget loaded");
        };
        let Some((key, rev)) =
            inst.subscriptions()
                .iter()
                .find_map(|(k, s)| match &s.subscription {
                    DesktopSubscription::Service { source: s_src, .. } if s_src == source => {
                        Some((k.clone(), s.revision))
                    }
                    _ => None,
                })
        else {
            return Ok(());
        };
        self.events.push(TraceEvent::ServiceSample {
            at_ms: self.now_ms,
            key: key.clone(),
            source: source.to_owned(),
            available,
            value: value.clone(),
        });
        self.dispatch_and_record(
            "service_sample",
            QueuedEvent::ServiceSample {
                key,
                revision: rev,
                source: source.to_owned(),
                value,
                available,
                sample_ms: self.now_ms,
            },
            0,
        )
    }

    fn dispatch_and_record(
        &mut self,
        label: &str,
        event: QueuedEvent,
        skipped_samples: u64,
    ) -> Result<()> {
        let reduced = self.reduced_motion();
        let Some(inst) = self.instance.as_mut() else {
            return Ok(());
        };
        let prev_model = inst.model().clone();
        let outcome = inst
            .dispatch_event(event, self.now_ms)
            .map_err(|e| anyhow::anyhow!("dispatch {label} failed: {e}"))?;
        let mut blocked = Vec::new();
        let emitted: Vec<String> = outcome.emitted_effects.iter().map(effect_tag).collect();
        let effects = outcome.emitted_effects;
        self.tracks.sync_scene(inst.scene(), self.now_ms, reduced);
        let _ = inst;
        self.simulate_effects(&effects, &mut blocked);
        self.record_step(StepEntry {
            event_kind: label,
            prev_model: &prev_model,
            emitted_effects: emitted,
            blocked_effects: blocked,
            skipped_samples,
        });
        Ok(())
    }

    fn simulate_effects(&mut self, effects: &[DesktopEffect], step_blocked: &mut Vec<String>) {
        // Offline preview strictly simulates external effects without running commands or IPC.
        for effect in effects {
            if matches!(
                effect,
                DesktopEffect::IpcCall { .. } | DesktopEffect::ProcessRun { .. }
            ) {
                let tag = effect_tag(effect);
                step_blocked.push(tag.clone());
                self.blocked_external_effects.push(tag);
            }
        }
    }

    fn record_step(&mut self, entry: StepEntry<'_>) {
        let Some(inst) = self.instance.as_ref() else {
            return;
        };
        let reduced = self.reduced_motion();
        let current_tracks =
            snapshot_tracks_with_prev(&self.tracks, &self.last_tracks, self.now_ms, reduced);
        let changed_properties = diff_model_keys(entry.prev_model, inst.model());
        let next_deadline_ms = self.next_due_ms();
        let subscriptions = inst.subscriptions().keys().cloned().collect();
        let seq = self.timeline.len() as u64 + 1;
        self.timeline.push(TraceStepRecord {
            seq,
            at_ms: self.now_ms,
            event_kind: entry.event_kind.to_owned(),
            changed_properties,
            model: inst.model().clone(),
            emitted_effects: entry.emitted_effects,
            blocked_effects: entry.blocked_effects,
            live_timers: inst.live_timer_count(),
            subscriptions,
            tracks: current_tracks.clone(),
            skipped_samples: entry.skipped_samples,
            next_deadline_ms,
        });
        self.last_tracks = current_tracks;
    }

    #[must_use]
    pub fn build_trace(&self) -> DesktopTrace {
        DesktopTrace {
            version: TRACE_FORMAT_VERSION,
            plugin_id: self.plugin_id.clone(),
            initial_unix_s: self.fixture.initial_unix_s,
            timezone: self.fixture.timezone.clone(),
            locale: self.fixture.locale.clone(),
            bounds: self.fixture.bounds,
            scale: self.fixture.scale,
            theme: DesktopFixtureConfig::trace_theme_config(
                &self.tokens,
                &self.active_preset,
                self.frozen,
            ),
            settings: self.fixture.settings.clone(),
            initial_snapshots: BTreeMap::new(),
            events: self.events.clone(),
            steps: self.timeline.clone(),
            blocked_external_effects: self.blocked_external_effects.clone(),
        }
    }

    pub fn export_sanitized_trace(&self) -> Result<Value> {
        export_sanitized_trace(&self.build_trace())
    }

    #[must_use]
    pub fn next_due_ms(&self) -> Option<u64> {
        let inst = self.instance.as_ref()?;
        let timer_due = next_timer_deadline_ms(inst, self.now_ms);
        let track_due = self
            .tracks
            .opacity
            .values()
            .map(kylver_core::desktop_widgets::animation::RetargetedTrack::deadline_ms)
            .chain(self.tracks.meshes.values().map(|t| t.deadline_ms()))
            .filter(|&d| d > self.now_ms)
            .min();
        match (timer_due, track_due) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn reduced_motion(&self) -> bool {
        self.frozen || !self.tokens.motion.animations_enabled
    }

    #[must_use]
    pub fn telemetry_json(&self) -> Value {
        json!({
            "plugin_id": self.plugin_id,
            "now_ms": self.now_ms,
            "unix_s": self.current_unix_s(),
            "frozen": self.frozen,
            "wallpaper": self.fixture.wallpaper.as_str(),
            "raster_count": self.cache.raster_count(),
            "timeline_len": self.timeline.len(),
            "blocked_external_effects": self.blocked_external_effects,
            "live_timers": self.instance.as_ref().map_or(0, DesktopWidgetInstance::live_timer_count),
            "timeline": self.timeline,
        })
    }
}

fn crossed_steps(prev_ms: u64, target_ms: u64, anchor_ms: u64, step_ms: u64) -> u64 {
    let step = step_ms.max(1);
    let prev_idx = prev_ms.saturating_sub(anchor_ms) / step;
    let next_idx = target_ms.saturating_sub(anchor_ms) / step;
    next_idx.saturating_sub(prev_idx)
}

fn effect_tag(effect: &DesktopEffect) -> String {
    match effect {
        DesktopEffect::After { key, delay_ms, .. } => format!("after:{key}:{delay_ms}ms"),
        DesktopEffect::Cancel { key } => format!("cancel:{key}"),
        DesktopEffect::Request { key, source, .. } => format!("request:{key}:{source}"),
        DesktopEffect::IpcCall { key, rule, .. } => format!("ipc.call:{key}:{rule}"),
        DesktopEffect::ProcessRun { key, rule, .. } => format!("process.run:{key}:{rule}"),
    }
}
