// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use crate::gpu_policy::is_internal_panel_connector;
use crate::output::{OutputCoreState, OutputId};
use crate::session_lock::{
    DpmsMode, LidCloseAction, LidCloseOutcome, SessionLockPhase, evaluate_lid_close_policy,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DpmsOffSource {
    Idle,
    Explicit,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum OutputPowerState {
    #[default]
    On,
    Off,
}

impl OutputPowerState {
    #[must_use]
    pub const fn is_on(self) -> bool {
        matches!(self, Self::On)
    }

    #[must_use]
    pub const fn is_off(self) -> bool {
        matches!(self, Self::Off)
    }

    #[must_use]
    pub const fn from_powered(powered: bool) -> Self {
        if powered { Self::On } else { Self::Off }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DesiredOutputPower {
    On,
    DpmsOff,
    ClamshellDisabled,
    Disabled,
    SessionInactive,
}

impl DesiredOutputPower {
    #[must_use]
    pub const fn is_on(self) -> bool {
        matches!(self, Self::On)
    }

    #[must_use]
    pub const fn is_dpms_off(self) -> bool {
        matches!(self, Self::DpmsOff)
    }

    #[must_use]
    pub const fn is_clamshell_disabled(self) -> bool {
        matches!(self, Self::ClamshellDisabled)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LidStateSource {
    LogindSignal,
    LogindSync,
    LibinputFallback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LidStateTransition {
    Unchanged,
    Opened,
    Closed,
    SyncedClosed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputWakeKind {
    Keyboard,
    Pointer,
    Touch,
    Tablet,
    LidOpen,
    LidClose,
    PowerOffKey,
    Other,
}

impl InputWakeKind {
    #[must_use]
    pub const fn is_qualifying_wake(self) -> bool {
        matches!(
            self,
            Self::Keyboard | Self::Pointer | Self::Touch | Self::Tablet | Self::LidOpen
        )
    }

    #[must_use]
    pub const fn is_user_input(self) -> bool {
        matches!(
            self,
            Self::Keyboard | Self::Pointer | Self::Touch | Self::Tablet
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SuspendBarrierPhase {
    #[default]
    Idle,
    Locking,
    WaitForLockedFrame,
    ReadyToSuspend,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SuspendBarrierInput {
    pub lock_phase: SessionLockPhase,
    pub locked_frame_submitted: bool,
    pub timed_out: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerOutputInput {
    pub id: OutputId,
    pub user_enabled: bool,
    pub is_internal: bool,
}

impl PowerOutputInput {
    #[must_use]
    pub fn from_core(out: &OutputCoreState) -> Self {
        Self {
            id: out.id,
            user_enabled: out.enabled,
            is_internal: is_internal_panel_connector(&out.name),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LidUpdateOutcome {
    pub transition: LidStateTransition,
    pub lock_session: bool,
    pub suspend_pending: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserInputOutcome {
    pub woke_any_output: bool,
    pub arm_wake_key_swallow: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerState {
    pub session_active: bool,
    pub lid_closed: bool,
    pub lid_close_gen: u64,
    pub handled_suspend_gen: u64,
    pub lid_policy: LidCloseAction,
    pub lid_blanked: bool,
    pub dpms_global_off: Option<DpmsOffSource>,
    pub dpms_output_override: BTreeMap<OutputId, OutputPowerState>,
    pub logind_lid_authoritative: bool,
    pub suspend_barrier: SuspendBarrierPhase,
}

impl Default for PowerState {
    fn default() -> Self {
        Self::new()
    }
}

impl PowerState {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            session_active: true,
            lid_closed: false,
            lid_close_gen: 0,
            handled_suspend_gen: 0,
            lid_policy: LidCloseAction::LockAndSuspend,
            lid_blanked: false,
            dpms_global_off: None,
            dpms_output_override: BTreeMap::new(),
            logind_lid_authoritative: false,
            suspend_barrier: SuspendBarrierPhase::Idle,
        }
    }

    #[must_use]
    pub fn has_pending_suspend(&self) -> bool {
        self.lid_close_gen > self.handled_suspend_gen
    }

    #[must_use]
    pub fn has_user_input_dpms_state(&self) -> bool {
        self.dpms_global_off.is_some() || !self.dpms_output_override.is_empty()
    }

    #[must_use]
    pub fn resolve_output(
        &self,
        output: PowerOutputInput,
        all_outputs: &[PowerOutputInput],
    ) -> DesiredOutputPower {
        resolve_output_power(output, self, all_outputs)
    }

    #[must_use]
    pub fn any_powered(&self, outputs: &[PowerOutputInput]) -> bool {
        if outputs.is_empty() || !self.session_active {
            return self.dpms_global_off.is_none()
                && !(self.lid_closed
                    && self.lid_blanked
                    && self.lid_policy != LidCloseAction::Ignore);
        }
        outputs
            .iter()
            .any(|&output| resolve_output_power(output, self, outputs).is_on())
    }

    #[must_use]
    pub fn has_enabled_external(outputs: &[PowerOutputInput]) -> bool {
        outputs.iter().any(|o| !o.is_internal && o.user_enabled)
    }

    pub fn set_global_dpms(
        &mut self,
        mode: DpmsMode,
        source: DpmsOffSource,
        outputs: &[PowerOutputInput],
    ) -> bool {
        let currently_on = self.any_powered(outputs);
        let powered = mode.resolve(currently_on);
        if powered {
            self.dpms_global_off = None;
            self.dpms_output_override.clear();
            self.lid_blanked = false;
        } else {
            self.dpms_global_off = Some(source);
            self.clear_on_overrides();
        }
        powered
    }

    pub fn set_output_dpms(
        &mut self,
        output_id: OutputId,
        mode: DpmsMode,
        outputs: &[PowerOutputInput],
    ) -> OutputPowerState {
        let currently_on = outputs.iter().find(|o| o.id == output_id).map_or_else(
            || {
                self.dpms_output_override
                    .get(&output_id)
                    .copied()
                    .unwrap_or_else(|| {
                        OutputPowerState::from_powered(self.dpms_global_off.is_none())
                    })
                    .is_on()
            },
            |&output| resolve_output_power(output, self, outputs).is_on(),
        );
        let target = OutputPowerState::from_powered(mode.resolve(currently_on));
        self.dpms_output_override.insert(output_id, target);
        target
    }

    pub fn apply_lid_update(
        &mut self,
        source: LidStateSource,
        closed: bool,
        outputs: &[PowerOutputInput],
    ) -> LidUpdateOutcome {
        let transition = self.record_lid_transition(source, closed);
        match transition {
            LidStateTransition::Unchanged | LidStateTransition::SyncedClosed => LidUpdateOutcome {
                transition,
                lock_session: false,
                suspend_pending: self.has_pending_suspend(),
            },
            LidStateTransition::Opened => {
                self.lid_blanked = false;
                self.dpms_global_off = None;
                self.cancel_pending_suspend();
                LidUpdateOutcome {
                    transition,
                    lock_session: false,
                    suspend_pending: false,
                }
            }
            LidStateTransition::Closed => self.apply_lid_closed_edge(outputs),
        }
    }

    fn record_lid_transition(
        &mut self,
        source: LidStateSource,
        closed: bool,
    ) -> LidStateTransition {
        match source {
            LidStateSource::LibinputFallback if self.logind_lid_authoritative => {
                return LidStateTransition::Unchanged;
            }
            LidStateSource::LibinputFallback => {}
            LidStateSource::LogindSignal => self.logind_lid_authoritative = true,
            LidStateSource::LogindSync => {
                self.logind_lid_authoritative = true;
                let was_closed = self.lid_closed;
                self.lid_closed = closed;
                return if closed {
                    LidStateTransition::SyncedClosed
                } else if was_closed {
                    LidStateTransition::Opened
                } else {
                    LidStateTransition::Unchanged
                };
            }
        }
        if self.lid_closed == closed {
            return LidStateTransition::Unchanged;
        }
        self.lid_closed = closed;
        if closed {
            LidStateTransition::Closed
        } else {
            LidStateTransition::Opened
        }
    }

    fn apply_lid_closed_edge(&mut self, outputs: &[PowerOutputInput]) -> LidUpdateOutcome {
        self.lid_close_gen = self.lid_close_gen.saturating_add(1);
        let has_external = Self::has_enabled_external(outputs);
        let outcome = evaluate_lid_close_policy(self.lid_policy, has_external);
        let mut lock_session = false;
        match outcome {
            LidCloseOutcome::DisableInternalPanel => {
                self.clear_on_overrides();
                self.handled_suspend_gen = self.lid_close_gen;
                self.suspend_barrier = SuspendBarrierPhase::Idle;
            }
            LidCloseOutcome::Ignore => {
                self.handled_suspend_gen = self.lid_close_gen;
                self.suspend_barrier = SuspendBarrierPhase::Idle;
            }
            LidCloseOutcome::LockOnly => {
                self.clear_on_overrides();
                lock_session = true;
                if !has_external {
                    self.lid_blanked = true;
                }
                self.handled_suspend_gen = self.lid_close_gen;
                self.suspend_barrier = SuspendBarrierPhase::Idle;
            }
            LidCloseOutcome::LockAndSuspend => {
                self.clear_on_overrides();
                lock_session = true;
                self.lid_blanked = true;
                self.suspend_barrier = SuspendBarrierPhase::Locking;
            }
        }
        LidUpdateOutcome {
            transition: LidStateTransition::Closed,
            lock_session,
            suspend_pending: self.has_pending_suspend(),
        }
    }

    fn clear_on_overrides(&mut self) {
        self.dpms_output_override
            .retain(|_, state| *state != OutputPowerState::On);
    }

    pub fn cancel_pending_suspend(&mut self) {
        self.handled_suspend_gen = self.lid_close_gen;
        self.suspend_barrier = SuspendBarrierPhase::Idle;
    }

    pub fn on_outputs_changed(&mut self, outputs: &[PowerOutputInput]) {
        self.dpms_output_override
            .retain(|id, _| outputs.iter().any(|o| o.id == *id));
        if self.lid_closed && Self::has_enabled_external(outputs) {
            self.lid_blanked = false;
            self.cancel_pending_suspend();
        }
    }

    pub fn on_sleep_resume(&mut self) {
        self.dpms_global_off = None;
    }

    pub fn on_session_unlocked(&mut self) {
        self.dpms_global_off = None;
        self.lid_blanked = false;
        self.cancel_pending_suspend();
    }

    pub fn on_user_input(
        &mut self,
        kind: InputWakeKind,
        is_locked: bool,
        outputs: &[PowerOutputInput],
    ) -> UserInputOutcome {
        if !kind.is_user_input() || !self.has_user_input_dpms_state() {
            return UserInputOutcome {
                woke_any_output: false,
                arm_wake_key_swallow: false,
            };
        }
        let before: Vec<DesiredOutputPower> = outputs
            .iter()
            .map(|&out| resolve_output_power(out, self, outputs))
            .collect();
        self.dpms_global_off = None;
        self.dpms_output_override.clear();
        let woke_any_output = outputs.iter().zip(before).any(|(&out, prev)| {
            prev.is_dpms_off() && resolve_output_power(out, self, outputs).is_on()
        });
        UserInputOutcome {
            woke_any_output,
            arm_wake_key_swallow: is_locked && woke_any_output,
        }
    }

    pub fn advance_suspend_barrier(
        &mut self,
        input: SuspendBarrierInput,
        outputs: &[PowerOutputInput],
    ) -> bool {
        if !self.has_pending_suspend() {
            self.suspend_barrier = SuspendBarrierPhase::Idle;
            return false;
        }
        if !self.lid_closed || Self::has_enabled_external(outputs) {
            self.cancel_pending_suspend();
            return false;
        }
        self.step_suspend_barrier(input)
    }

    fn step_suspend_barrier(&mut self, input: SuspendBarrierInput) -> bool {
        if input.timed_out {
            return self.complete_suspend_barrier();
        }
        match input.lock_phase {
            SessionLockPhase::Locked if input.locked_frame_submitted => {
                self.complete_suspend_barrier()
            }
            SessionLockPhase::Locked => {
                self.suspend_barrier = SuspendBarrierPhase::WaitForLockedFrame;
                false
            }
            SessionLockPhase::Unlocked
            | SessionLockPhase::Locking
            | SessionLockPhase::LockedCrashed => {
                self.suspend_barrier = SuspendBarrierPhase::Locking;
                false
            }
        }
    }

    fn complete_suspend_barrier(&mut self) -> bool {
        self.suspend_barrier = SuspendBarrierPhase::ReadyToSuspend;
        self.handled_suspend_gen = self.lid_close_gen;
        true
    }

    pub const fn clear_ready_to_suspend(&mut self) {
        if matches!(self.suspend_barrier, SuspendBarrierPhase::ReadyToSuspend) {
            self.suspend_barrier = SuspendBarrierPhase::Idle;
        }
    }
}

fn resolve_lid_internal_power(
    output: PowerOutputInput,
    state: &PowerState,
    all_outputs: &[PowerOutputInput],
) -> Option<DesiredOutputPower> {
    if !output.is_internal || !state.lid_closed {
        return None;
    }
    if state.lid_policy == LidCloseAction::Ignore {
        return None;
    }
    let has_other_enabled = all_outputs
        .iter()
        .any(|other| other.id != output.id && other.user_enabled);
    if has_other_enabled {
        return Some(DesiredOutputPower::ClamshellDisabled);
    }
    state.lid_blanked.then_some(DesiredOutputPower::DpmsOff)
}

fn resolve_dpms_power(output: OutputId, state: &PowerState) -> DesiredOutputPower {
    if state.dpms_output_override.get(&output) == Some(&OutputPowerState::Off) {
        return DesiredOutputPower::DpmsOff;
    }
    if state.dpms_global_off.is_some() {
        return DesiredOutputPower::DpmsOff;
    }
    DesiredOutputPower::On
}

#[must_use]
pub fn resolve_output_power(
    output: PowerOutputInput,
    state: &PowerState,
    all_outputs: &[PowerOutputInput],
) -> DesiredOutputPower {
    if !state.session_active {
        return DesiredOutputPower::SessionInactive;
    }
    if !output.user_enabled {
        return DesiredOutputPower::Disabled;
    }
    if state.dpms_output_override.get(&output.id) == Some(&OutputPowerState::On) {
        return DesiredOutputPower::On;
    }
    resolve_lid_internal_power(output, state, all_outputs)
        .unwrap_or_else(|| resolve_dpms_power(output.id, state))
}
