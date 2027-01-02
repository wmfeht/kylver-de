// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, VecDeque};

use crate::error::LuauError;
use crate::ext_manifest::DesktopPermissionTable;

use super::effect::{DesktopEffect, MAX_OUTSTANDING_REQUESTS, parse_effects};
use super::instance_msg::{
    ChangePayload, ContextChangePayload, EffectResultPayload, MsgTag, PointerPayload,
    ServicePayload, matching_sub_tag,
};
use super::instance_reconcile::{
    compute_every_delivery, compute_frame_dt, enqueue_bounded, reconcile_subscriptions,
};
use super::instance_types::{
    ActiveRequest, CorrelationId, DesktopClock, DesktopContext, FAULT_QUARANTINE_LIMIT,
    FAULT_QUARANTINE_WINDOW_MS, OneShotTimer, QueuedEvent, ReconciledSubscription, TurnOutcome,
};
use super::sandbox::DesktopModuleBundle;
use super::scene::{DesktopScene, validate_scene};
use super::subscription::{
    DesktopSubscription, FramePurpose, MAX_LIVE_TIMERS, parse_subscriptions,
};
use super::value::DesktopValue;

pub struct DesktopWidgetInstance {
    id: String,
    generation: u64,
    revision_seq: u64,
    bundle: DesktopModuleBundle,
    permissions: Option<DesktopPermissionTable>,
    context: DesktopContext,
    model: DesktopValue,
    scene: DesktopScene,
    subscriptions: BTreeMap<String, ReconciledSubscription>,
    one_shots: BTreeMap<String, OneShotTimer>,
    active_requests: BTreeMap<String, ActiveRequest>,
    queue: VecDeque<QueuedEvent>,
    visible: bool,
    snap_pending: bool,
    fault_timestamps_ms: VecDeque<u64>,
    quarantined: bool,
    last_error: Option<String>,
}

struct CandidateCommit {
    model: DesktopValue,
    scene: DesktopScene,
    subscriptions: Vec<DesktopSubscription>,
    effects: Vec<DesktopEffect>,
}

struct EvalBundle<'a> {
    bundle: &'a DesktopModuleBundle,
    permissions: Option<&'a DesktopPermissionTable>,
    ctx_val: &'a DesktopValue,
}

impl DesktopWidgetInstance {
    pub fn mount(
        id: impl Into<String>,
        bundle: DesktopModuleBundle,
        context: DesktopContext,
        now_ms: u64,
    ) -> Result<(Self, TurnOutcome), LuauError> {
        Self::mount_with_permissions(id, (bundle, None), context, now_ms)
    }

    pub fn mount_with_permissions(
        id: impl Into<String>,
        package: (DesktopModuleBundle, Option<DesktopPermissionTable>),
        context: DesktopContext,
        now_ms: u64,
    ) -> Result<(Self, TurnOutcome), LuauError> {
        let (bundle, permissions) = package;
        let id = id.into();
        let generation = 1;
        let ctx_val = context.to_value();
        let (model, raw_effects) = bundle.eval_init(&ctx_val)?;
        let eval = EvalBundle {
            bundle: &bundle,
            permissions: permissions.as_ref(),
            ctx_val: &ctx_val,
        };
        let candidate = validate_outputs(&eval, &model, &raw_effects)?;
        let mut rev_seq = 0u64;
        let mut alloc = || {
            rev_seq += 1;
            rev_seq
        };
        let scene_rev = alloc();
        let subscriptions = reconcile_subscriptions(
            &BTreeMap::new(),
            candidate.subscriptions,
            now_ms,
            &mut alloc,
        );
        let mut instance = Self {
            id,
            generation,
            revision_seq: rev_seq,
            bundle,
            permissions,
            context,
            model: candidate.model,
            scene: candidate.scene,
            subscriptions,
            one_shots: BTreeMap::new(),
            active_requests: BTreeMap::new(),
            queue: VecDeque::new(),
            visible: true,
            snap_pending: false,
            fault_timestamps_ms: VecDeque::new(),
            quarantined: false,
            last_error: None,
        };
        let emitted = instance.apply_effects(candidate.effects, now_ms);
        Ok((
            instance,
            TurnOutcome {
                generation,
                revision: scene_rev,
                emitted_effects: emitted,
                scene_changed: true,
            },
        ))
    }

    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[must_use]
    pub fn model(&self) -> &DesktopValue {
        &self.model
    }

    #[must_use]
    pub fn scene(&self) -> &DesktopScene {
        &self.scene
    }

    #[must_use]
    pub fn context(&self) -> &DesktopContext {
        &self.context
    }

    #[must_use]
    pub fn subscriptions(&self) -> &BTreeMap<String, ReconciledSubscription> {
        &self.subscriptions
    }

    #[must_use]
    pub fn one_shots(&self) -> &BTreeMap<String, OneShotTimer> {
        &self.one_shots
    }

    #[must_use]
    pub fn active_requests(&self) -> &BTreeMap<String, ActiveRequest> {
        &self.active_requests
    }

    #[must_use]
    pub fn live_timer_count(&self) -> usize {
        let sub_timers = self
            .subscriptions
            .values()
            .filter(|s| s.subscription.is_timer())
            .count();
        sub_timers + self.one_shots.len()
    }

    #[must_use]
    pub const fn is_visible(&self) -> bool {
        self.visible
    }

    #[must_use]
    pub const fn is_quarantined(&self) -> bool {
        self.quarantined
    }

    #[must_use]
    pub const fn take_snap_pending(&mut self) -> bool {
        let pending = self.snap_pending;
        self.snap_pending = false;
        pending
    }

    #[must_use]
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    #[must_use]
    pub fn queued_len(&self) -> usize {
        self.queue.len()
    }

    pub fn clear_quarantine(&mut self) {
        self.quarantined = false;
        self.fault_timestamps_ms.clear();
        self.last_error = None;
    }

    pub fn enqueue(&mut self, event: QueuedEvent) -> Result<(), String> {
        enqueue_bounded(&mut self.queue, event)
    }

    pub fn drain_next(&mut self, now_ms: u64) -> Option<Result<TurnOutcome, LuauError>> {
        if self.quarantined {
            return None;
        }
        let event = self.queue.pop_front()?;
        Some(self.process_event(event, now_ms))
    }

    pub fn dispatch_event(
        &mut self,
        event: QueuedEvent,
        now_ms: u64,
    ) -> Result<TurnOutcome, LuauError> {
        if self.quarantined {
            return Err(LuauError::InvalidOutput {
                plugin_id: self.id.clone(),
                message: "desktop widget instance is quarantined after repeated faults".to_owned(),
            });
        }
        self.process_event(event, now_ms)
    }

    pub fn set_visible(&mut self, visible: bool, now_ms: u64, fresh_clock: Option<DesktopClock>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        self.clear_frame_timestamps();
        if !visible {
            return;
        }
        self.resume_after_hidden(now_ms, fresh_clock);
    }

    fn clear_frame_timestamps(&mut self) {
        for entry in self.subscriptions.values_mut() {
            entry.last_frame_ms = None;
        }
    }

    fn resume_after_hidden(&mut self, now_ms: u64, fresh_clock: Option<DesktopClock>) {
        self.snap_pending = true;
        self.clamp_overdue_intervals(now_ms);
        for event in self.fire_due_one_shots(now_ms) {
            let _ = self.enqueue(event);
        }
        if let Some(clock) = fresh_clock {
            self.enqueue_clock_resample(clock);
        }
    }

    fn clamp_overdue_intervals(&mut self, now_ms: u64) {
        for entry in self.subscriptions.values_mut() {
            if matches!(entry.subscription, DesktopSubscription::Every { .. })
                && now_ms >= entry.next_due_ms
            {
                entry.next_due_ms = now_ms;
            }
        }
    }

    fn enqueue_clock_resample(&mut self, clock: DesktopClock) {
        self.context.clock = clock.clone();
        let wall_subs: Vec<(String, u64)> = self
            .subscriptions
            .values()
            .filter(|s| matches!(s.subscription, DesktopSubscription::WallClock { .. }))
            .map(|s| (s.subscription.key().to_owned(), s.revision))
            .collect();
        for (key, revision) in wall_subs {
            let _ = self.enqueue(QueuedEvent::WallClockTick {
                key,
                revision,
                clock: clock.clone(),
            });
        }
    }

    pub fn fire_due_one_shots(&mut self, now_ms: u64) -> Vec<QueuedEvent> {
        let due_keys: Vec<String> = self
            .one_shots
            .iter()
            .filter(|(_, shot)| shot.deadline_ms <= now_ms)
            .map(|(k, _)| k.clone())
            .collect();
        due_keys
            .into_iter()
            .filter_map(|key| {
                self.one_shots
                    .remove(&key)
                    .map(|shot| QueuedEvent::OneShot {
                        key: shot.key,
                        revision: shot.revision,
                        tag: shot.tag,
                    })
            })
            .collect()
    }

    pub fn reload_candidate(
        &mut self,
        candidate_bundle: DesktopModuleBundle,
        permissions: Option<DesktopPermissionTable>,
        now_ms: u64,
    ) -> Result<TurnOutcome, LuauError> {
        let ctx_val = self.context.to_value();
        let (model, raw_effects) = candidate_bundle.eval_init(&ctx_val)?;
        let eval = EvalBundle {
            bundle: &candidate_bundle,
            permissions: permissions.as_ref(),
            ctx_val: &ctx_val,
        };
        let candidate = validate_outputs(&eval, &model, &raw_effects)?;
        Ok(self.swap_generation((candidate_bundle, permissions), candidate, now_ms))
    }

    fn swap_generation(
        &mut self,
        package: (DesktopModuleBundle, Option<DesktopPermissionTable>),
        candidate: CandidateCommit,
        now_ms: u64,
    ) -> TurnOutcome {
        let (bundle, permissions) = package;
        self.generation += 1;
        let mut rev_seq = self.revision_seq;
        let mut alloc = || {
            rev_seq += 1;
            rev_seq
        };
        let scene_rev = alloc();
        let subscriptions = reconcile_subscriptions(
            &BTreeMap::new(),
            candidate.subscriptions,
            now_ms,
            &mut alloc,
        );
        self.revision_seq = rev_seq;
        self.bundle = bundle;
        self.permissions = permissions;
        self.model = candidate.model;
        self.scene = candidate.scene;
        self.subscriptions = subscriptions;
        self.one_shots.clear();
        self.active_requests.clear();
        self.queue.clear();
        self.quarantined = false;
        self.fault_timestamps_ms.clear();
        self.last_error = None;
        let emitted_effects = self.apply_effects(candidate.effects, now_ms);
        TurnOutcome {
            generation: self.generation,
            revision: scene_rev,
            emitted_effects,
            scene_changed: true,
        }
    }

    fn process_event(&mut self, event: QueuedEvent, now_ms: u64) -> Result<TurnOutcome, LuauError> {
        let res = match event {
            QueuedEvent::ContextRefresh { context } => {
                self.process_context_refresh(*context, now_ms)
            }
            other => self.process_standard_event(other, now_ms),
        };
        if let Err(err) = &res {
            self.record_fault(now_ms, err.to_string());
        }
        res
    }

    fn process_standard_event(
        &mut self,
        event: QueuedEvent,
        now_ms: u64,
    ) -> Result<TurnOutcome, LuauError> {
        let Some(msg) = self.event_to_message(&event) else {
            return Ok(TurnOutcome {
                generation: self.generation,
                revision: self.revision_seq,
                emitted_effects: Vec::new(),
                scene_changed: false,
            });
        };
        if let QueuedEvent::WallClockTick { clock, .. } = &event {
            self.context.clock = clock.clone();
        }
        self.run_update_turn(&msg, now_ms)
    }

    fn process_context_refresh(
        &mut self,
        next_ctx: DesktopContext,
        now_ms: u64,
    ) -> Result<TurnOutcome, LuauError> {
        let changed = self.context.changed_fields(&next_ctx);
        let ctx_val = next_ctx.to_value();
        let matched_tag = self.find_context_changed_tag(&changed);
        let (model_cand, effects_cand) = if let Some(tag) = matched_tag {
            let msg = MsgTag(&tag).context_changed(ContextChangePayload {
                fields: &changed,
                revision: &next_ctx.theme.revision,
            });
            self.bundle.eval_update(&self.model, &msg, &ctx_val)?
        } else {
            (self.model.clone(), Vec::new())
        };
        let eval = EvalBundle {
            bundle: &self.bundle,
            permissions: self.permissions.as_ref(),
            ctx_val: &ctx_val,
        };
        let candidate = validate_outputs(&eval, &model_cand, &effects_cand)?;
        self.context = next_ctx;
        Ok(self.commit_candidate(candidate, now_ms))
    }

    fn find_context_changed_tag(&self, changed: &[String]) -> Option<String> {
        self.subscriptions.values().find_map(|entry| {
            let DesktopSubscription::ContextChanged { fields, tag, .. } = &entry.subscription
            else {
                return None;
            };
            fields
                .iter()
                .any(|f| changed.contains(f))
                .then(|| tag.clone())
        })
    }

    fn run_update_turn(
        &mut self,
        msg: &DesktopValue,
        now_ms: u64,
    ) -> Result<TurnOutcome, LuauError> {
        let ctx_val = self.context.to_value();
        let (model_cand, raw_effects) = self.bundle.eval_update(&self.model, msg, &ctx_val)?;
        let eval = EvalBundle {
            bundle: &self.bundle,
            permissions: self.permissions.as_ref(),
            ctx_val: &ctx_val,
        };
        let candidate = validate_outputs(&eval, &model_cand, &raw_effects)?;
        Ok(self.commit_candidate(candidate, now_ms))
    }

    fn commit_candidate(&mut self, candidate: CandidateCommit, now_ms: u64) -> TurnOutcome {
        let scene_changed = candidate.scene != self.scene;
        let mut rev_seq = self.revision_seq;
        let mut alloc = || {
            rev_seq += 1;
            rev_seq
        };
        let scene_rev = alloc();
        let reconciled = reconcile_subscriptions(
            &self.subscriptions,
            candidate.subscriptions,
            now_ms,
            &mut alloc,
        );
        self.revision_seq = rev_seq;
        self.model = candidate.model;
        self.scene = candidate.scene;
        self.subscriptions = reconciled;
        self.last_error = None;
        let emitted_effects = self.apply_effects(candidate.effects, now_ms);
        TurnOutcome {
            generation: self.generation,
            revision: scene_rev,
            emitted_effects,
            scene_changed,
        }
    }

    fn event_to_message(&mut self, event: &QueuedEvent) -> Option<DesktopValue> {
        match event {
            QueuedEvent::Activate { tag, .. } | QueuedEvent::OneShot { tag, .. } => {
                Some(MsgTag(tag).activate())
            }
            QueuedEvent::Change {
                tag,
                include,
                value,
                ..
            } => Some(MsgTag(tag).change(ChangePayload {
                include: include.as_deref(),
                value,
            })),
            QueuedEvent::EffectResult { .. } => self.effect_result_message(event),
            QueuedEvent::EveryTick { .. } | QueuedEvent::FrameSample { .. } => {
                self.timed_source_message(event)
            }
            QueuedEvent::IpcReceive { rule, args } => self.ipc_receive_message(rule, args),
            QueuedEvent::ContextRefresh { .. } => None,
            other => self.subscribed_source_message(other),
        }
    }

    fn effect_result_message(&mut self, event: &QueuedEvent) -> Option<DesktopValue> {
        let QueuedEvent::EffectResult {
            correlation,
            ok,
            value,
            error,
        } = event
        else {
            return None;
        };
        if correlation.id != self.id || correlation.generation != self.generation {
            return None;
        }
        let matches = self
            .active_requests
            .get(&correlation.key)
            .is_some_and(|a| a.correlation == *correlation);
        if !matches {
            return None;
        }
        let active = self.active_requests.remove(&correlation.key)?;
        let payload = EffectResultPayload {
            ok: *ok,
            value: value.as_ref(),
            error: error.as_deref(),
        };
        Some(MsgTag(&active.tag).effect_result(payload))
    }

    fn timed_source_message(&mut self, event: &QueuedEvent) -> Option<DesktopValue> {
        if !self.visible {
            return None;
        }
        match event {
            QueuedEvent::EveryTick {
                key,
                revision,
                now_ms,
            } => self.every_message(key, *revision, *now_ms),
            QueuedEvent::FrameSample {
                key,
                revision,
                now_ms,
            } => self.frame_message(key, *revision, *now_ms),
            _ => None,
        }
    }

    fn every_message(&mut self, key: &str, revision: u64, now_ms: u64) -> Option<DesktopValue> {
        let entry = self.subscriptions.get_mut(key)?;
        if entry.revision != revision {
            return None;
        }
        let DesktopSubscription::Every {
            interval_ms, tag, ..
        } = entry.subscription.clone()
        else {
            return None;
        };
        let (elapsed_ms, missed, ts) = compute_every_delivery(entry, interval_ms, now_ms)?;
        Some(MsgTag(&tag).timing(&[
            ("elapsed_ms", elapsed_ms),
            ("missed", missed),
            ("now_ms", ts),
        ]))
    }

    fn frame_message(&mut self, key: &str, revision: u64, now_ms: u64) -> Option<DesktopValue> {
        let animations_on = self.context.theme.motion.animations_enabled;
        let entry = self.subscriptions.get_mut(key)?;
        if entry.revision != revision {
            return None;
        }
        let DesktopSubscription::Frames {
            max_hz,
            purpose,
            tag,
            ..
        } = entry.subscription.clone()
        else {
            return None;
        };
        if purpose == FramePurpose::Decorative && !animations_on {
            return None;
        }
        let (dt_ms, raw_elapsed) = compute_frame_dt(entry, max_hz, now_ms)?;
        Some(MsgTag(&tag).timing(&[
            ("now_ms", now_ms),
            ("dt_ms", dt_ms),
            ("raw_elapsed_ms", raw_elapsed),
        ]))
    }

    fn ipc_receive_message(&self, rule: &str, args: &[DesktopValue]) -> Option<DesktopValue> {
        let entry = self.subscriptions.values().find(|s| {
            matches!(
                &s.subscription,
                DesktopSubscription::IpcReceive { rule: r, .. } if r == rule
            )
        })?;
        let DesktopSubscription::IpcReceive { tag, .. } = &entry.subscription else {
            return None;
        };
        Some(MsgTag(tag).ipc_receive(args))
    }

    fn subscribed_source_message(&self, event: &QueuedEvent) -> Option<DesktopValue> {
        match event {
            QueuedEvent::WallClockTick {
                key,
                revision,
                clock,
            } => {
                let tag = self.verify_sub_tag(key, *revision, event)?;
                Some(MsgTag(tag).wall_clock(clock))
            }
            QueuedEvent::ServiceSample {
                key,
                revision,
                source,
                value,
                available,
                sample_ms,
            } => {
                let tag = self.verify_sub_tag(key, *revision, event)?;
                let payload = ServicePayload {
                    source,
                    value,
                    available: *available,
                    sample_ms: *sample_ms,
                };
                Some(MsgTag(tag).service(payload))
            }
            QueuedEvent::PointerMove {
                key,
                revision,
                x,
                y,
            } => {
                let tag = self.verify_sub_tag(key, *revision, event)?;
                Some(MsgTag(tag).pointer(PointerPayload {
                    kind: "move",
                    x: *x,
                    y: *y,
                }))
            }
            QueuedEvent::PointerDiscrete {
                key,
                revision,
                kind,
                x,
                y,
            } => {
                let tag = self.verify_sub_tag(key, *revision, event)?;
                Some(MsgTag(tag).pointer(PointerPayload { kind, x: *x, y: *y }))
            }
            _ => None,
        }
    }

    fn verify_sub_tag<'a>(
        &'a self,
        key: &str,
        revision: u64,
        event: &QueuedEvent,
    ) -> Option<&'a str> {
        let entry = self.subscriptions.get(key)?;
        if entry.revision != revision {
            return None;
        }
        matching_sub_tag(&entry.subscription, event)
    }

    fn apply_effects(&mut self, effects: Vec<DesktopEffect>, now_ms: u64) -> Vec<DesktopEffect> {
        let mut emitted = Vec::new();
        for effect in effects {
            if let Some(outbound) = self.apply_one_effect(effect, now_ms) {
                emitted.push(outbound);
            }
        }
        emitted
    }

    fn apply_one_effect(&mut self, effect: DesktopEffect, now_ms: u64) -> Option<DesktopEffect> {
        match effect {
            DesktopEffect::After { .. } => {
                self.schedule_one_shot(effect, now_ms);
                None
            }
            DesktopEffect::Cancel { key } => {
                self.one_shots.remove(&key);
                None
            }
            DesktopEffect::Request { .. } => self.register_request(effect),
            other => Some(other),
        }
    }

    fn schedule_one_shot(&mut self, effect: DesktopEffect, now_ms: u64) {
        let DesktopEffect::After { key, delay_ms, tag } = effect else {
            return;
        };
        let exists = self.one_shots.contains_key(&key);
        if !exists && self.live_timer_count() >= MAX_LIVE_TIMERS {
            return;
        }
        self.revision_seq += 1;
        self.one_shots.insert(
            key.clone(),
            OneShotTimer {
                key,
                tag,
                revision: self.revision_seq,
                deadline_ms: now_ms.saturating_add(delay_ms),
            },
        );
    }

    fn register_request(&mut self, effect: DesktopEffect) -> Option<DesktopEffect> {
        let DesktopEffect::Request {
            key,
            source,
            payload,
            tag,
        } = effect
        else {
            return None;
        };
        if self.active_requests.contains_key(&key)
            || self.active_requests.len() >= MAX_OUTSTANDING_REQUESTS
        {
            return None;
        }
        self.revision_seq += 1;
        let correlation = CorrelationId {
            id: self.id.clone(),
            generation: self.generation,
            key: key.clone(),
            revision: self.revision_seq,
        };
        self.active_requests.insert(
            key.clone(),
            ActiveRequest {
                correlation,
                tag: tag.clone(),
                source: source.clone(),
            },
        );
        Some(DesktopEffect::Request {
            key,
            source,
            payload,
            tag,
        })
    }

    fn record_fault(&mut self, now_ms: u64, message: String) {
        self.last_error = Some(message);
        self.fault_timestamps_ms.push_back(now_ms);
        while let Some(&front) = self.fault_timestamps_ms.front() {
            if now_ms.saturating_sub(front) > FAULT_QUARANTINE_WINDOW_MS {
                self.fault_timestamps_ms.pop_front();
            } else {
                break;
            }
        }
        if self.fault_timestamps_ms.len() >= FAULT_QUARANTINE_LIMIT {
            self.quarantined = true;
        }
    }
}

fn validate_outputs(
    eval: &EvalBundle<'_>,
    model: &DesktopValue,
    raw_effects: &[DesktopValue],
) -> Result<CandidateCommit, LuauError> {
    let effects = parse_effects(raw_effects, eval.permissions).map_err(|message| {
        LuauError::InvalidOutput {
            plugin_id: eval.bundle.plugin_id().to_owned(),
            message,
        }
    })?;
    let raw_subs = eval.bundle.eval_subscriptions(model, eval.ctx_val)?;
    let subscriptions = parse_subscriptions(&raw_subs, eval.permissions).map_err(|message| {
        LuauError::InvalidOutput {
            plugin_id: eval.bundle.plugin_id().to_owned(),
            message,
        }
    })?;
    let raw_view = eval.bundle.eval_view(model, eval.ctx_val)?;
    let root_opt =
        (!eval.bundle.package_root().as_os_str().is_empty()).then_some(eval.bundle.package_root());
    let scene =
        validate_scene(&raw_view, root_opt).map_err(|message| LuauError::InvalidOutput {
            plugin_id: eval.bundle.plugin_id().to_owned(),
            message,
        })?;
    Ok(CandidateCommit {
        model: model.clone(),
        scene,
        subscriptions,
        effects,
    })
}
