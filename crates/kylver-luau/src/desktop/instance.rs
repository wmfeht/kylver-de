// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet, VecDeque};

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
    FAULT_QUARANTINE_WINDOW_MS, MAX_QUEUE_CAPACITY, OneShotTimer, QueuedEvent,
    ReconciledSubscription, TurnOutcome,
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
    permissions: DesktopPermissionTable,
    context: DesktopContext,
    model: DesktopValue,
    scene: DesktopScene,
    subscriptions: BTreeMap<String, ReconciledSubscription>,
    one_shots: BTreeMap<String, OneShotTimer>,
    dispatched_one_shots: BTreeMap<String, DispatchedOneShot>,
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
    permissions: &'a DesktopPermissionTable,
    ctx_val: &'a DesktopValue,
    existing_one_shots: &'a BTreeMap<String, OneShotTimer>,
}

struct DispatchedOneShot {
    generation: u64,
    revision: u64,
    tag: String,
}

#[derive(Default)]
struct StagedTurn {
    msg: Option<DesktopValue>,
    clock: Option<DesktopClock>,
    every_update: Option<(String, u64, u64)>,
    frame_update: Option<(String, u64)>,
    remove_request: Option<String>,
    consume_one_shot: Option<(String, u64)>,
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
        let (bundle, opt_perms) = package;
        let permissions = opt_perms.unwrap_or_default();
        let id = id.into();
        let generation = 1;
        let ctx_val = context.to_value();
        let (model, raw_effects) = bundle.eval_init(&ctx_val)?;
        let empty_shots = BTreeMap::new();
        let eval = EvalBundle {
            bundle: &bundle,
            permissions: &permissions,
            ctx_val: &ctx_val,
            existing_one_shots: &empty_shots,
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
            dispatched_one_shots: BTreeMap::new(),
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

    #[must_use]
    pub fn dispatched_one_shot_count(&self) -> usize {
        self.dispatched_one_shots.len()
    }

    pub fn clear_quarantine(&mut self) {
        self.quarantined = false;
        self.fault_timestamps_ms.clear();
        self.last_error = None;
    }

    pub fn enqueue(&mut self, event: QueuedEvent) -> Result<(), String> {
        let evicted = enqueue_bounded(&mut self.queue, event)?;
        self.handle_evicted_event(evicted);
        Ok(())
    }

    fn handle_evicted_event(&mut self, evicted: Option<QueuedEvent>) {
        if let Some(QueuedEvent::OneShot { key, revision, .. }) = evicted {
            self.remove_dispatched_if_match(&key, revision);
        }
    }

    fn remove_dispatched_if_match(&mut self, key: &str, rev: u64) {
        if self
            .dispatched_one_shots
            .get(key)
            .is_some_and(|d| d.generation == self.generation && d.revision == rev)
        {
            self.dispatched_one_shots.remove(key);
        }
    }

    fn record_dispatched_one_shot(&mut self, key: String, revision: u64, tag: String) {
        let needs_evict = !self.dispatched_one_shots.contains_key(&key)
            && self.dispatched_one_shots.len() >= MAX_QUEUE_CAPACITY;
        if needs_evict {
            self.evict_oldest_dispatched();
        }
        self.dispatched_one_shots.insert(
            key,
            DispatchedOneShot {
                generation: self.generation,
                revision,
                tag,
            },
        );
    }

    fn evict_oldest_dispatched(&mut self) {
        let oldest = self
            .dispatched_one_shots
            .iter()
            .min_by_key(|(_, entry)| entry.revision)
            .map(|(k, _)| k.clone());
        if let Some(oldest_key) = oldest {
            self.dispatched_one_shots.remove(&oldest_key);
        }
    }

    pub fn drain_next(&mut self, now_ms: u64) -> Option<Result<TurnOutcome, LuauError>> {
        if self.quarantined {
            return None;
        }
        let event = self.queue.pop_front()?;
        let one_shot_meta = match &event {
            QueuedEvent::OneShot { key, revision, .. } => Some((key.clone(), *revision)),
            _ => None,
        };
        let res = self.process_event(event, now_ms);
        if res.is_err()
            && let Some((key, rev)) = one_shot_meta
        {
            self.remove_dispatched_if_match(&key, rev);
        }
        Some(res)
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
        self.enqueue_due_one_shots(now_ms);
        if let Some(clock) = fresh_clock {
            self.enqueue_clock_resample(clock);
        }
    }

    fn enqueue_due_one_shots(&mut self, now_ms: u64) {
        let due_keys: Vec<String> = self
            .one_shots
            .iter()
            .filter(|(_, shot)| shot.deadline_ms <= now_ms)
            .map(|(k, _)| k.clone())
            .collect();
        for key in due_keys {
            let Some(shot) = self.one_shots.get(&key).cloned() else {
                continue;
            };
            let ev = QueuedEvent::OneShot {
                key: shot.key,
                revision: shot.revision,
                tag: shot.tag.clone(),
            };
            if let Ok(evicted) = enqueue_bounded(&mut self.queue, ev) {
                self.handle_evicted_event(evicted);
                self.one_shots.remove(&key);
                self.record_dispatched_one_shot(key, shot.revision, shot.tag);
            }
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
        let wall_subs: Vec<(String, u64)> = self
            .subscriptions
            .values()
            .filter(|s| matches!(s.subscription, DesktopSubscription::WallClock { .. }))
            .map(|s| (s.subscription.key().to_owned(), s.revision))
            .collect();
        for (key, revision) in wall_subs {
            let _ = enqueue_bounded(
                &mut self.queue,
                QueuedEvent::WallClockTick {
                    key,
                    revision,
                    clock: clock.clone(),
                },
            );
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
                self.one_shots.remove(&key).map(|shot| {
                    self.record_dispatched_one_shot(key, shot.revision, shot.tag.clone());
                    QueuedEvent::OneShot {
                        key: shot.key,
                        revision: shot.revision,
                        tag: shot.tag,
                    }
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
        let next_perms = permissions.unwrap_or_default();
        let ctx_val = self.context.to_value();
        let (model, raw_effects) = candidate_bundle.eval_init(&ctx_val)?;
        let empty_shots = BTreeMap::new();
        let eval = EvalBundle {
            bundle: &candidate_bundle,
            permissions: &next_perms,
            ctx_val: &ctx_val,
            existing_one_shots: &empty_shots,
        };
        let candidate = validate_outputs(&eval, &model, &raw_effects)?;
        Ok(self.swap_generation((candidate_bundle, next_perms), candidate, now_ms))
    }

    fn swap_generation(
        &mut self,
        package: (DesktopModuleBundle, DesktopPermissionTable),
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
        self.dispatched_one_shots.clear();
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
            other => self.process_standard_event(&other, now_ms),
        };
        if let Err(err) = &res {
            self.record_fault(now_ms, err.to_string());
        }
        res
    }

    fn process_standard_event(
        &mut self,
        event: &QueuedEvent,
        now_ms: u64,
    ) -> Result<TurnOutcome, LuauError> {
        let staged = self.stage_event(event);
        let Some(msg) = staged.msg.clone() else {
            return Ok(TurnOutcome {
                generation: self.generation,
                revision: self.revision_seq,
                emitted_effects: Vec::new(),
                scene_changed: false,
            });
        };
        let mut next_ctx = self.context.clone();
        if let Some(clock) = &staged.clock {
            next_ctx.clock = clock.clone();
        }
        let ctx_val = next_ctx.to_value();
        let (model_cand, raw_effects) = self.bundle.eval_update(&self.model, &msg, &ctx_val)?;
        let eval = EvalBundle {
            bundle: &self.bundle,
            permissions: &self.permissions,
            ctx_val: &ctx_val,
            existing_one_shots: &self.one_shots,
        };
        let candidate = validate_outputs(&eval, &model_cand, &raw_effects)?;
        self.apply_staged(&staged);
        Ok(self.commit_candidate(candidate, now_ms))
    }

    fn apply_staged(&mut self, staged: &StagedTurn) {
        if let Some(clock) = &staged.clock {
            self.context.clock = clock.clone();
        }
        if let Some((key, tick_index, next_due_ms)) = &staged.every_update
            && let Some(entry) = self.subscriptions.get_mut(key)
        {
            entry.tick_index = *tick_index;
            entry.next_due_ms = *next_due_ms;
        }
        if let Some((key, frame_ms)) = &staged.frame_update
            && let Some(entry) = self.subscriptions.get_mut(key)
        {
            entry.last_frame_ms = Some(*frame_ms);
        }
        if let Some(req_key) = &staged.remove_request {
            self.active_requests.remove(req_key);
        }
        if let Some((key, rev)) = &staged.consume_one_shot {
            self.consume_one_shot(key, *rev);
        }
    }

    fn consume_one_shot(&mut self, key: &str, rev: u64) {
        if self.one_shots.get(key).is_some_and(|s| s.revision == rev) {
            self.one_shots.remove(key);
        }
        self.remove_dispatched_if_match(key, rev);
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
            permissions: &self.permissions,
            ctx_val: &ctx_val,
            existing_one_shots: &self.one_shots,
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

    fn stage_event(&self, event: &QueuedEvent) -> StagedTurn {
        match event {
            QueuedEvent::Activate { node_key, tag } => self.stage_activate(node_key, tag),
            QueuedEvent::Change { .. } => self.stage_change(event),
            QueuedEvent::OneShot { key, revision, tag } => self.stage_one_shot(key, *revision, tag),
            QueuedEvent::EffectResult { .. } => self.stage_effect_result(event),
            QueuedEvent::EveryTick { .. } | QueuedEvent::FrameSample { .. } => {
                self.stage_timed_source(event)
            }
            QueuedEvent::IpcReceive { rule, args } => StagedTurn {
                msg: self.ipc_receive_message(rule, args),
                ..Default::default()
            },
            QueuedEvent::WallClockTick { .. } => self.stage_wall_clock(event),
            _ => StagedTurn {
                msg: self.subscribed_source_message(event),
                ..Default::default()
            },
        }
    }

    fn stage_one_shot(&self, key: &str, revision: u64, tag: &str) -> StagedTurn {
        let live_match = self
            .one_shots
            .get(key)
            .is_some_and(|s| s.revision == revision && s.tag == tag);
        let dispatched_match = self.dispatched_one_shots.get(key).is_some_and(|d| {
            d.generation == self.generation && d.revision == revision && d.tag == tag
        });
        if !live_match && !dispatched_match {
            return StagedTurn::default();
        }
        StagedTurn {
            msg: Some(MsgTag(tag).activate()),
            consume_one_shot: Some((key.to_owned(), revision)),
            ..Default::default()
        }
    }

    fn stage_activate(&self, node_key: &str, tag: &str) -> StagedTurn {
        let valid = self.scene.hit_rects.iter().any(|h| {
            h.key == node_key && !h.disabled && h.on_activate.as_ref().is_some_and(|b| b.tag == tag)
        });
        StagedTurn {
            msg: valid.then(|| MsgTag(tag).activate()),
            ..Default::default()
        }
    }

    fn stage_change(&self, event: &QueuedEvent) -> StagedTurn {
        let QueuedEvent::Change {
            node_key,
            tag,
            include,
            value,
        } = event
        else {
            return StagedTurn::default();
        };
        let valid = self.scene.hit_rects.iter().any(|h| {
            h.key == *node_key
                && !h.disabled
                && h.on_change
                    .as_ref()
                    .is_some_and(|b| b.tag == *tag && b.include == *include)
        });
        let msg = valid.then(|| {
            MsgTag(tag).change(ChangePayload {
                include: include.as_deref(),
                value,
            })
        });
        StagedTurn {
            msg,
            ..Default::default()
        }
    }

    fn stage_wall_clock(&self, event: &QueuedEvent) -> StagedTurn {
        let QueuedEvent::WallClockTick {
            key,
            revision,
            clock,
        } = event
        else {
            return StagedTurn::default();
        };
        let Some(tag) = self.verify_sub_tag(key, *revision, event) else {
            return StagedTurn::default();
        };
        StagedTurn {
            msg: Some(MsgTag(tag).wall_clock(clock)),
            clock: Some(clock.clone()),
            ..Default::default()
        }
    }

    fn stage_effect_result(&self, event: &QueuedEvent) -> StagedTurn {
        let QueuedEvent::EffectResult {
            correlation,
            ok,
            value,
            error,
        } = event
        else {
            return StagedTurn::default();
        };
        if correlation.id != self.id || correlation.generation != self.generation {
            return StagedTurn::default();
        }
        let Some(active) = self.active_requests.get(&correlation.key) else {
            return StagedTurn::default();
        };
        if active.correlation != *correlation {
            return StagedTurn::default();
        }
        let payload = EffectResultPayload {
            ok: *ok,
            value: value.as_ref(),
            error: error.as_deref(),
        };
        StagedTurn {
            msg: Some(MsgTag(&active.tag).effect_result(payload)),
            remove_request: Some(correlation.key.clone()),
            ..Default::default()
        }
    }

    fn stage_timed_source(&self, event: &QueuedEvent) -> StagedTurn {
        if !self.visible {
            return StagedTurn::default();
        }
        match event {
            QueuedEvent::EveryTick {
                key,
                revision,
                now_ms,
            } => self.stage_every(key, *revision, *now_ms),
            QueuedEvent::FrameSample {
                key,
                revision,
                now_ms,
            } => self.stage_frame(key, *revision, *now_ms),
            _ => StagedTurn::default(),
        }
    }

    fn stage_every(&self, key: &str, revision: u64, now_ms: u64) -> StagedTurn {
        let Some(existing) = self.subscriptions.get(key) else {
            return StagedTurn::default();
        };
        if existing.revision != revision {
            return StagedTurn::default();
        }
        let DesktopSubscription::Every {
            interval_ms, tag, ..
        } = existing.subscription.clone()
        else {
            return StagedTurn::default();
        };
        let mut scratch = existing.clone();
        let Some((elapsed_ms, missed, ts)) =
            compute_every_delivery(&mut scratch, interval_ms, now_ms)
        else {
            return StagedTurn::default();
        };
        StagedTurn {
            msg: Some(MsgTag(&tag).timing(&[
                ("elapsed_ms", elapsed_ms),
                ("missed", missed),
                ("now_ms", ts),
            ])),
            every_update: Some((key.to_owned(), scratch.tick_index, scratch.next_due_ms)),
            ..Default::default()
        }
    }

    fn stage_frame(&self, key: &str, revision: u64, now_ms: u64) -> StagedTurn {
        let Some(existing) = self.subscriptions.get(key) else {
            return StagedTurn::default();
        };
        if existing.revision != revision {
            return StagedTurn::default();
        }
        let DesktopSubscription::Frames {
            max_hz,
            purpose,
            tag,
            ..
        } = existing.subscription.clone()
        else {
            return StagedTurn::default();
        };
        if purpose == FramePurpose::Decorative && !self.context.theme.motion.animations_enabled {
            return StagedTurn::default();
        }
        let mut scratch = existing.clone();
        let Some((dt_ms, raw_elapsed)) = compute_frame_dt(&mut scratch, max_hz, now_ms) else {
            return StagedTurn::default();
        };
        StagedTurn {
            msg: Some(MsgTag(&tag).timing(&[
                ("now_ms", now_ms),
                ("dt_ms", dt_ms),
                ("raw_elapsed_ms", raw_elapsed),
            ])),
            frame_update: Some((key.to_owned(), now_ms)),
            ..Default::default()
        }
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
        let mut net_timers: BTreeMap<String, Option<(u64, String)>> = BTreeMap::new();
        let mut emitted = Vec::new();
        for effect in effects {
            match effect {
                DesktopEffect::After { key, delay_ms, tag } => {
                    net_timers.insert(key, Some((delay_ms, tag)));
                }
                DesktopEffect::Cancel { key } => {
                    net_timers.insert(key, None);
                }
                DesktopEffect::Request { .. } => {
                    if let Some(outbound) = self.register_request(effect) {
                        emitted.push(outbound);
                    }
                }
                other => emitted.push(other),
            }
        }
        self.apply_net_one_shots(net_timers, now_ms);
        emitted
    }

    fn apply_net_one_shots(
        &mut self,
        net_timers: BTreeMap<String, Option<(u64, String)>>,
        now_ms: u64,
    ) {
        // Apply cancellations before additions so paired Cancel + After at MAX_LIVE_TIMERS succeeds.
        for (key, spec) in &net_timers {
            if spec.is_none() {
                self.one_shots.remove(key);
                self.dispatched_one_shots.remove(key);
            }
        }
        for (key, spec) in net_timers {
            let Some((delay_ms, tag)) = spec else {
                continue;
            };
            self.dispatched_one_shots.remove(&key);
            self.schedule_one_shot(DesktopEffect::After { key, delay_ms, tag }, now_ms);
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

fn check_combined_timer_limit(
    existing_one_shots: &BTreeMap<String, OneShotTimer>,
    subscriptions: &[DesktopSubscription],
    effects: &[DesktopEffect],
) -> Result<(), String> {
    let sub_timers = subscriptions.iter().filter(|s| s.is_timer()).count();
    let mut projected_shots: BTreeSet<&str> =
        existing_one_shots.keys().map(String::as_str).collect();
    for effect in effects {
        match effect {
            DesktopEffect::After { key, .. } => {
                projected_shots.insert(key.as_str());
            }
            DesktopEffect::Cancel { key } => {
                projected_shots.remove(key.as_str());
            }
            _ => {}
        }
    }
    let total = sub_timers.saturating_add(projected_shots.len());
    if total > MAX_LIVE_TIMERS {
        return Err(format!(
            "exceeded combined live timer limit ({total} > {MAX_LIVE_TIMERS})"
        ));
    }
    Ok(())
}

fn validate_outputs(
    eval: &EvalBundle<'_>,
    model: &DesktopValue,
    raw_effects: &[DesktopValue],
) -> Result<CandidateCommit, LuauError> {
    let effects = parse_effects(raw_effects, Some(eval.permissions)).map_err(|message| {
        LuauError::InvalidOutput {
            plugin_id: eval.bundle.plugin_id().to_owned(),
            message,
        }
    })?;
    let raw_subs = eval.bundle.eval_subscriptions(model, eval.ctx_val)?;
    let subscriptions =
        parse_subscriptions(&raw_subs, Some(eval.permissions)).map_err(|message| {
            LuauError::InvalidOutput {
                plugin_id: eval.bundle.plugin_id().to_owned(),
                message,
            }
        })?;
    check_combined_timer_limit(eval.existing_one_shots, &subscriptions, &effects).map_err(
        |message| LuauError::InvalidOutput {
            plugin_id: eval.bundle.plugin_id().to_owned(),
            message,
        },
    )?;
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
