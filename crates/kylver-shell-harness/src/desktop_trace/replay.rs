// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use kylver_core::desktop_widgets::animation::RetargetedTrack;
use kylver_core::desktop_widgets::mesh_anim::MeshTransitionMode;
use kylver_luau::desktop::{
    DesktopClock, DesktopContext, DesktopEffect, DesktopModuleBundle, DesktopNode, DesktopNodeKind,
    DesktopScene, DesktopSubscription, DesktopThemeSnapshot, DesktopValue, DesktopWidgetInstance,
    QueuedEvent, SceneTrackState,
};
use kylver_luau::ext_manifest::DesktopPermissionTable;
use kylver_tokens::{SemanticTokens, ThemeSnapshot, preset_by_name};

use super::types::{
    DesktopTrace, TraceEvent, TraceReplayReport, TraceStepRecord, TraceThemeConfig,
    TraceTrackSnapshot, TrackStopReason,
};

#[must_use]
pub fn format_utc_clock(unix_s: i64, timezone: Option<String>) -> DesktopClock {
    let days = unix_s.div_euclid(86_400);
    let secs_of_day = unix_s.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    let (_year, month, day) = civil_from_days(days);
    DesktopClock {
        unix_s,
        time: format!("{hour:02}:{minute:02}:{second:02}"),
        weekday: weekday_short(days).to_owned(),
        date: format!("{day} {}", month_short(month)),
        timezone,
    }
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

const fn weekday_short(days_since_epoch: i64) -> &'static str {
    const NAMES: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    NAMES[days_since_epoch.rem_euclid(7) as usize]
}

const fn month_short(month: u32) -> &'static str {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let idx = month.saturating_sub(1);
    let clamped = if idx > 11 { 11 } else { idx };
    MONTHS[clamped as usize]
}

#[must_use]
pub fn build_trace_theme(cfg: &TraceThemeConfig, revision: u64) -> DesktopThemeSnapshot {
    let mut tokens = preset_by_name(&cfg.preset).unwrap_or_else(|| {
        if cfg.is_light {
            preset_by_name("kylver-light").unwrap_or_else(SemanticTokens::dark_default)
        } else {
            SemanticTokens::dark_default()
        }
    });
    tokens.is_light = cfg.is_light;
    tokens.typography.sans = cfg.sans.clone();
    tokens.typography.mono = cfg.mono.clone();
    tokens.typography.base_size = cfg.base_size;
    tokens.roundness = cfg.roundness;
    tokens.motion.animations_enabled = cfg.animations_enabled;
    let snap = ThemeSnapshot {
        tokens,
        revision,
        active_preset: cfg.preset.clone(),
        wallpaper_config: Default::default(),
    };
    DesktopThemeSnapshot::from_snapshot(&snap)
}

#[must_use]
pub fn build_trace_context(trace: &DesktopTrace, revision: u64) -> DesktopContext {
    let tz = (!trace.timezone.is_empty()).then(|| trace.timezone.clone());
    DesktopContext {
        clock: format_utc_clock(trace.initial_unix_s, tz),
        theme: build_trace_theme(&trace.theme, revision),
        settings: trace.settings.clone(),
        bounds: trace.bounds,
        scale: trace.scale,
        locale: trace.locale.clone(),
        permissions: BTreeMap::new(),
        snapshots: trace.initial_snapshots.clone(),
    }
}

pub fn replay_desktop_trace(
    bundle: DesktopModuleBundle,
    trace: &DesktopTrace,
) -> Result<TraceReplayReport> {
    replay_desktop_trace_with_permissions(bundle, None, trace)
}

struct ReplayRunner<'a> {
    trace: &'a DesktopTrace,
    inst: DesktopWidgetInstance,
    tracks: SceneTrackState,
    theme_rev: u64,
    prev_model: DesktopValue,
    prev_tracks: Vec<TraceTrackSnapshot>,
    blocked_all: Vec<String>,
    last_at_ms: u64,
}

impl<'a> ReplayRunner<'a> {
    fn step(&mut self, idx: usize, event: &TraceEvent) -> Result<TraceStepRecord> {
        let at_ms = event.at_ms();
        let skipped_samples = u64::from(at_ms < self.last_at_ms);
        self.last_at_ms = self.last_at_ms.max(at_ms);
        let reduced = !self.inst.context().theme.motion.animations_enabled;
        let (emitted_effects, blocked_effects) = self.dispatch_event(idx, event, at_ms)?;
        let current_tracks =
            snapshot_tracks_with_prev(&self.tracks, &self.prev_tracks, at_ms, reduced);
        let record = TraceStepRecord {
            seq: idx as u64 + 1,
            at_ms,
            event_kind: event.label().to_owned(),
            changed_properties: diff_model_keys(&self.prev_model, self.inst.model()),
            model: self.inst.model().clone(),
            emitted_effects,
            blocked_effects,
            live_timers: self.inst.live_timer_count(),
            subscriptions: self.inst.subscriptions().keys().cloned().collect(),
            tracks: current_tracks.clone(),
            skipped_samples,
            next_deadline_ms: next_deadline(&self.inst, &self.tracks, at_ms),
        };
        self.prev_model = self.inst.model().clone();
        self.prev_tracks = current_tracks;
        Ok(record)
    }

    fn dispatch_event(
        &mut self,
        idx: usize,
        event: &TraceEvent,
        at_ms: u64,
    ) -> Result<(Vec<String>, Vec<String>)> {
        let Some(queued) = event_to_queued(&self.inst, event, self.trace, &mut self.theme_rev)
        else {
            return Ok((Vec::new(), Vec::new()));
        };
        let outcome = self
            .inst
            .dispatch_event(queued, at_ms)
            .with_context(|| format!("dispatch trace event #{idx} ({})", event.label()))?;
        let emitted = outcome.emitted_effects.iter().map(effect_label).collect();
        let mut step_blocked = Vec::new();
        record_blocked_effects(&outcome.emitted_effects, &mut step_blocked);
        self.blocked_all.extend(step_blocked.iter().cloned());
        let next_reduced = !self.inst.context().theme.motion.animations_enabled;
        self.tracks
            .sync_scene(self.inst.scene(), at_ms, next_reduced);
        Ok((emitted, step_blocked))
    }
}

pub fn replay_desktop_trace_with_permissions(
    bundle: DesktopModuleBundle,
    permissions: Option<DesktopPermissionTable>,
    trace: &DesktopTrace,
) -> Result<TraceReplayReport> {
    let initial_ctx = build_trace_context(trace, 1);
    let reduced_motion = !initial_ctx.theme.motion.animations_enabled;
    let (inst, mount_out) = DesktopWidgetInstance::mount_with_permissions(
        trace.plugin_id.clone(),
        (bundle, permissions),
        initial_ctx,
        0,
    )
    .context("mount desktop widget for trace replay")?;

    let initial_model = inst.model().clone();
    let mut tracks = SceneTrackState::default();
    tracks.sync_scene(inst.scene(), 0, reduced_motion);
    let mut blocked_all = Vec::new();
    record_blocked_effects(&mount_out.emitted_effects, &mut blocked_all);
    let initial_tracks = snapshot_tracks(&tracks, 0, reduced_motion);

    let mut runner = ReplayRunner {
        trace,
        inst,
        tracks,
        theme_rev: 1,
        prev_model: initial_model.clone(),
        prev_tracks: initial_tracks,
        blocked_all,
        last_at_ms: 0,
    };

    let mut steps = Vec::with_capacity(trace.events.len());
    for (idx, event) in trace.events.iter().enumerate() {
        steps.push(runner.step(idx, event)?);
    }

    let mut final_scene_texts = BTreeMap::new();
    let mut final_scene_buttons = BTreeMap::new();
    collect_scene_labels(
        &runner.inst.scene().root,
        &mut final_scene_texts,
        &mut final_scene_buttons,
    );

    Ok(TraceReplayReport {
        plugin_id: trace.plugin_id.clone(),
        initial_model,
        steps,
        blocked_external_effects: runner.blocked_all,
        final_live_timers: runner.inst.live_timer_count(),
        final_subscriptions: runner.inst.subscriptions().keys().cloned().collect(),
        final_tracks: runner.prev_tracks,
        final_scene_texts,
        final_scene_buttons,
    })
}

fn event_to_queued(
    inst: &DesktopWidgetInstance,
    event: &TraceEvent,
    trace: &DesktopTrace,
    theme_rev: &mut u64,
) -> Option<QueuedEvent> {
    match event {
        TraceEvent::WallClockTick { .. } => wall_clock_event(inst, event, &trace.timezone),
        TraceEvent::EveryTick { at_ms, key } => {
            inst.subscriptions()
                .get(key)
                .map(|sub| QueuedEvent::EveryTick {
                    key: key.clone(),
                    revision: sub.revision,
                    now_ms: *at_ms,
                })
        }
        TraceEvent::Activate { node_key, tag, .. } => Some(QueuedEvent::Activate {
            node_key: node_key.clone(),
            tag: tag.clone(),
        }),
        TraceEvent::ServiceSample { .. } => service_sample_event(inst, event),
        TraceEvent::ContextRefresh { .. } => context_refresh_event(inst, event, theme_rev),
        TraceEvent::AdvanceTime { .. } => None,
    }
}

fn wall_clock_event(
    inst: &DesktopWidgetInstance,
    event: &TraceEvent,
    timezone: &str,
) -> Option<QueuedEvent> {
    let TraceEvent::WallClockTick {
        unix_s,
        time,
        weekday,
        date,
        ..
    } = event
    else {
        return None;
    };
    let (key, sub) = inst
        .subscriptions()
        .iter()
        .find(|(_, s)| matches!(s.subscription, DesktopSubscription::WallClock { .. }))?;
    Some(QueuedEvent::WallClockTick {
        key: key.clone(),
        revision: sub.revision,
        clock: DesktopClock {
            unix_s: *unix_s,
            time: time.clone(),
            weekday: weekday.clone(),
            date: date.clone(),
            timezone: (!timezone.is_empty()).then(|| timezone.to_owned()),
        },
    })
}

fn service_sample_event(inst: &DesktopWidgetInstance, event: &TraceEvent) -> Option<QueuedEvent> {
    let TraceEvent::ServiceSample {
        at_ms,
        key,
        source,
        available,
        value,
    } = event
    else {
        return None;
    };
    let sub = inst.subscriptions().get(key)?;
    Some(QueuedEvent::ServiceSample {
        key: key.clone(),
        revision: sub.revision,
        source: source.clone(),
        value: value.clone(),
        available: *available,
        sample_ms: *at_ms,
    })
}

fn context_refresh_event(
    inst: &DesktopWidgetInstance,
    event: &TraceEvent,
    theme_rev: &mut u64,
) -> Option<QueuedEvent> {
    let TraceEvent::ContextRefresh {
        theme,
        bounds,
        scale,
        ..
    } = event
    else {
        return None;
    };
    let mut next = inst.context().clone();
    if let Some(t) = theme {
        *theme_rev += 1;
        next.theme = build_trace_theme(t, *theme_rev);
    }
    if let Some(b) = bounds {
        next.bounds = *b;
    }
    if let Some(s) = scale {
        next.scale = *s;
    }
    Some(QueuedEvent::ContextRefresh {
        context: Box::new(next),
    })
}

fn effect_label(effect: &DesktopEffect) -> String {
    match effect {
        DesktopEffect::After { key, delay_ms, .. } => format!("after:{key}:{delay_ms}ms"),
        DesktopEffect::Cancel { key } => format!("cancel:{key}"),
        DesktopEffect::Request { key, source, .. } => format!("request:{key}:{source}"),
        DesktopEffect::IpcCall { key, rule, .. } => format!("ipc.call:{key}:{rule}"),
        DesktopEffect::ProcessRun { key, rule, .. } => format!("process.run:{key}:{rule}"),
    }
}

fn record_blocked_effects(effects: &[DesktopEffect], out: &mut Vec<String>) {
    for effect in effects {
        if matches!(
            effect,
            DesktopEffect::IpcCall { .. } | DesktopEffect::ProcessRun { .. }
        ) {
            out.push(effect_label(effect));
        }
    }
}

#[must_use]
pub fn diff_model_keys(prev: &DesktopValue, next: &DesktopValue) -> Vec<String> {
    let (Some(a), Some(b)) = (prev.as_record(), next.as_record()) else {
        return if prev == next {
            Vec::new()
        } else {
            vec!["model".to_owned()]
        };
    };
    let mut keys: Vec<String> = b
        .iter()
        .filter(|(k, v)| a.get(*k) != Some(*v))
        .map(|(k, _)| k.clone())
        .collect();
    keys.extend(a.keys().filter(|k| !b.contains_key(*k)).cloned());
    keys.sort();
    keys
}

#[derive(Clone, Copy)]
struct TrackQuery {
    now_ms: u64,
    reduced_motion: bool,
}

#[must_use]
pub fn snapshot_tracks(
    tracks: &SceneTrackState,
    now_ms: u64,
    reduced_motion: bool,
) -> Vec<TraceTrackSnapshot> {
    snapshot_tracks_with_prev(tracks, &[], now_ms, reduced_motion)
}

#[must_use]
pub fn snapshot_tracks_with_prev(
    tracks: &SceneTrackState,
    prev: &[TraceTrackSnapshot],
    now_ms: u64,
    reduced_motion: bool,
) -> Vec<TraceTrackSnapshot> {
    let query = TrackQuery {
        now_ms,
        reduced_motion,
    };
    let mut out = Vec::new();
    for (key, track) in &tracks.opacity {
        let current = tracks
            .sample_opacity(key, query.now_ms, query.reduced_motion)
            .unwrap_or(track.target);
        let deadline = track.deadline_ms();
        let target_str = format!("{:.4}", track.target);
        out.push(TraceTrackSnapshot {
            node_key: key.clone(),
            field: "opacity".to_owned(),
            current: format!("{current:.4}"),
            stop_reason: opacity_stop_reason(prev, (key, &target_str), deadline, query),
            target: target_str,
            deadline_ms: Some(deadline),
        });
    }
    for (key, track) in &tracks.meshes {
        let sample = track.sample(query.now_ms, query.reduced_motion);
        let center_cur = sample.point(sample.rows() / 2, sample.cols() / 2);
        let center_tgt = track.to.point(track.to.rows() / 2, track.to.cols() / 2);
        let deadline = track.deadline_ms();
        out.push(TraceTrackSnapshot {
            node_key: key.clone(),
            field: "fill.points".to_owned(),
            current: format!("({:.4},{:.4})", center_cur.x, center_cur.y),
            target: format!("({:.4},{:.4})", center_tgt.x, center_tgt.y),
            deadline_ms: Some(deadline),
            stop_reason: mesh_stop_reason(track.mode, deadline, query),
        });
    }
    out
}

fn was_retargeted(prev: &[TraceTrackSnapshot], key: &str, target_str: &str) -> bool {
    prev.iter().any(|t| {
        t.node_key == key
            && t.field == "opacity"
            && t.target != target_str
            && t.stop_reason == TrackStopReason::Active
    })
}

fn opacity_stop_reason(
    prev: &[TraceTrackSnapshot],
    id_target: (&str, &str),
    deadline_ms: u64,
    query: TrackQuery,
) -> TrackStopReason {
    if query.reduced_motion {
        return TrackStopReason::ReducedMotion;
    }
    if was_retargeted(prev, id_target.0, id_target.1) {
        return TrackStopReason::Retargeted;
    }
    if query.now_ms >= deadline_ms {
        TrackStopReason::Completed
    } else {
        TrackStopReason::Active
    }
}

fn mesh_stop_reason(
    mode: MeshTransitionMode,
    deadline_ms: u64,
    query: TrackQuery,
) -> TrackStopReason {
    if query.reduced_motion {
        return TrackStopReason::ReducedMotion;
    }
    if mode == MeshTransitionMode::Snap {
        return TrackStopReason::UnsafeTransition;
    }
    if query.now_ms >= deadline_ms {
        TrackStopReason::Completed
    } else {
        TrackStopReason::Active
    }
}

#[must_use]
pub fn next_wall_clock_due_ms(now_ms: u64, step_ms: u64, anchor_ms: u64) -> u64 {
    let step = step_ms.max(1);
    let elapsed = now_ms.saturating_sub(anchor_ms);
    anchor_ms.saturating_add((elapsed / step).saturating_add(1).saturating_mul(step))
}

#[must_use]
pub fn next_timer_deadline_ms(inst: &DesktopWidgetInstance, now_ms: u64) -> Option<u64> {
    let sub_due = inst
        .subscriptions()
        .values()
        .filter_map(|s| match s.subscription {
            DesktopSubscription::WallClock { step_ms, .. } => {
                Some(next_wall_clock_due_ms(now_ms, step_ms, s.anchor_ms))
            }
            DesktopSubscription::Every { interval_ms, .. } => {
                if s.next_due_ms > now_ms {
                    Some(s.next_due_ms)
                } else {
                    Some(next_wall_clock_due_ms(now_ms, interval_ms, s.anchor_ms))
                }
            }
            _ => None,
        });
    let shot_due = inst
        .one_shots()
        .values()
        .map(|s| s.deadline_ms)
        .filter(|&d| d > now_ms);
    sub_due.chain(shot_due).min()
}

fn next_deadline(
    inst: &DesktopWidgetInstance,
    tracks: &SceneTrackState,
    now_ms: u64,
) -> Option<u64> {
    let timer_due = next_timer_deadline_ms(inst, now_ms);
    let track_due = tracks
        .opacity
        .values()
        .map(RetargetedTrack::deadline_ms)
        .chain(tracks.meshes.values().map(|t| t.deadline_ms()))
        .filter(|&d| d > now_ms)
        .min();
    match (timer_due, track_due) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn collect_scene_labels(
    node: &DesktopNode,
    texts: &mut BTreeMap<String, String>,
    buttons: &mut BTreeMap<String, String>,
) {
    match &node.kind {
        DesktopNodeKind::Text { text, .. } => {
            texts.insert(node.key.clone(), text.clone());
        }
        DesktopNodeKind::Button { label, .. } => {
            buttons.insert(node.key.clone(), label.clone());
        }
        DesktopNodeKind::Scene { children }
        | DesktopNodeKind::Group { children }
        | DesktopNodeKind::Row { children, .. }
        | DesktopNodeKind::Column { children, .. }
        | DesktopNodeKind::Stack { children, .. } => {
            for child in children {
                collect_scene_labels(child, texts, buttons);
            }
        }
        _ => {}
    }
}

#[must_use]
pub fn scene_text_map(scene: &DesktopScene) -> BTreeMap<String, String> {
    let mut texts = BTreeMap::new();
    let mut buttons = BTreeMap::new();
    collect_scene_labels(&scene.root, &mut texts, &mut buttons);
    texts
}
