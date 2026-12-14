//! Display Power Management Signaling (DPMS) state machine, safe DRM connector `"DPMS"`
//! property helpers, wake-on-input keystroke hygiene, and laptop lid-close switch policies.
//!
//! This module is 100% safe Rust (zero `unsafe`) and supports multi-output DRM/KMS configurations
//! (both global DPMS power-off/on across all connectors and per-connector clamshell power-off of
//! internal laptop panels while external monitors stay active).

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::Context;
use kylver_core::{DpmsMode, LidCloseAction};
use serde::Deserialize;
use smithay::reexports::drm::control::{Device as ControlDevice, connector, property};
use tracing::{debug, warn};

pub use crate::monitors::is_internal_connector;

/// Linux DRM/KMS connector `"DPMS"` property value for powered-on display output
/// (`DRM_MODE_DPMS_ON`).
pub const DRM_MODE_DPMS_ON: u64 = 0;

/// Linux DRM/KMS connector `"DPMS"` property value for powered-off display output
/// (`DRM_MODE_DPMS_OFF`).
pub const DRM_MODE_DPMS_OFF: u64 = 3;

/// Default grace window after waking a locked session from DPMS off during which the first wake
/// keystroke is swallowed so accidental wake keys do not leak into the lock-screen password input.
pub const DEFAULT_DPMS_WAKE_GRACE: Duration = Duration::from_millis(150);

/// Linux evdev keycode for hardware power button (`KEY_POWER`).
const EVDEV_KEY_POWER: u32 = 116;

/// Linux evdev keycode for hardware sleep button (`KEY_SLEEP`).
const EVDEV_KEY_SLEEP: u32 = 142;

/// Linux evdev keycode for hardware suspend button (`KEY_SUSPEND`).
const EVDEV_KEY_SUSPEND: u32 = 205;

/// Default relative path for user shell/lock configuration under `$XDG_CONFIG_HOME` / `~/.config`.
const SHELL_CONFIG_REL: &str = "kylver/shell.toml";

/// Power state of a display output managed via DRM/KMS DPMS.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum OutputPowerState {
    /// Output is powered on and eligible for VBlank-paced scanout.
    #[default]
    On,
    /// Output is powered off (CRTC cleared / connector `"DPMS"` off) with zero GPU submissions.
    Off,
}

impl OutputPowerState {
    /// Returns `true` if the output is powered on.
    #[must_use]
    pub const fn is_on(self) -> bool {
        matches!(self, Self::On)
    }

    /// Returns `true` if the output is powered off.
    #[must_use]
    pub const fn is_off(self) -> bool {
        matches!(self, Self::Off)
    }

    /// Converts a boolean powered flag (`true` = on, `false` = off) into [`Self`].
    #[must_use]
    pub const fn from_powered(powered: bool) -> Self {
        if powered { Self::On } else { Self::Off }
    }

    /// Returns the Linux DRM/KMS connector `"DPMS"` property value (`0` = On, `3` = Off).
    #[must_use]
    pub const fn to_drm_dpms_value(self) -> u64 {
        match self {
            Self::On => DRM_MODE_DPMS_ON,
            Self::Off => DRM_MODE_DPMS_OFF,
        }
    }
}

/// High-level classification of an input event used to decide whether sleeping displays should
/// wake from DPMS off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputWakeKind {
    /// Standard keyboard key event (excluding hardware power/sleep keys).
    Keyboard,
    /// Pointer motion, button, scroll axis, or touchpad gesture.
    Pointer,
    /// Touchscreen contact event.
    Touch,
    /// Drawing tablet tool event.
    Tablet,
    /// Laptop lid opened (`Switch::Lid` transitioning to `SwitchState::Off`).
    LidOpen,
    /// Laptop lid closed (`Switch::Lid` transitioning to `SwitchState::On`); never wakes displays.
    LidClose,
    /// Hardware power-off or sleep key (`KEY_POWER`, `KEY_SLEEP`, `KEY_SUSPEND`); never wakes
    /// displays.
    PowerOffKey,
    /// Non-wake administrative or device hotplug event.
    Other,
}

/// Pure predicate returning `true` when `event_kind` represents active user input that should
/// wake sleeping displays out of DPMS off.
///
/// Keyboard, pointer, touch, tablet, and lid-open events wake displays; lid-close, hardware
/// power-off/sleep keys, and non-user events never wake displays.
#[must_use]
pub const fn should_wake_on_input(event_kind: InputWakeKind) -> bool {
    matches!(
        event_kind,
        InputWakeKind::Keyboard
            | InputWakeKind::Pointer
            | InputWakeKind::Touch
            | InputWakeKind::Tablet
            | InputWakeKind::LidOpen
    )
}

/// Pure decision helper returning `true` when the first wake keystroke after waking displays from
/// DPMS off should be swallowed instead of forwarded to the focused surface.
///
/// - When unlocked (`!is_locked`), keystrokes are never swallowed (`false`).
/// - When locked (`is_locked`), the first wake keystroke is swallowed **unless** the user
///   explicitly pressed a printable character (`is_printable`) at or after `grace`
///   ([`DEFAULT_DPMS_WAKE_GRACE`], `150 ms`) following the DPMS wake transition.
#[must_use]
pub const fn should_swallow_wake_key(
    is_locked: bool,
    is_printable: bool,
    elapsed_since_wake: Duration,
    grace: Duration,
) -> bool {
    if !is_locked {
        return false;
    }
    if is_printable && elapsed_since_wake.as_nanos() >= grace.as_nanos() {
        return false;
    }
    true
}

/// Classifies a Linux evdev keycode (before the `+ 8` XKB offset) into its [`InputWakeKind`] and
/// whether it corresponds to a printable character key when no non-Shift modifier (`Ctrl`, `Alt`,
/// `Logo`) is held.
#[must_use]
pub const fn classify_evdev_key_wake(
    evdev_code: u32,
    non_shift_modifier_held: bool,
) -> (InputWakeKind, bool) {
    if matches!(
        evdev_code,
        EVDEV_KEY_POWER | EVDEV_KEY_SLEEP | EVDEV_KEY_SUSPEND
    ) {
        return (InputWakeKind::PowerOffKey, false);
    }
    let is_printable_scancode = matches!(
        evdev_code,
        2..=13       // 1..=0, -, =
        | 16..=27    // Q..=P, [, ]
        | 30..=41    // A..=L, ;, ', `
        | 43..=53    // \, Z..=M, ,, ., /
        | 55         // KP *
        | 57         // Space
        | 71..=83    // KP 7..=KP .
        | 86         // ISO 102nd key (< > |)
        | 98 // KP /
    );
    (
        InputWakeKind::Keyboard,
        !non_shift_modifier_held && is_printable_scancode,
    )
}

/// Action outcome computed by [`evaluate_lid_close_policy`] when a laptop lid closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LidCloseOutcome {
    /// Lock the session and request system suspend (single-panel default).
    LockAndSuspend,
    /// Power off only internal laptop panel connector(s) via DPMS while leaving external monitors
    /// active (clamshell mode).
    DisableInternalPanel,
    /// Lock the session and power off internal panel connector(s) without suspending.
    LockOnly,
    /// Ignore the lid-close switch event.
    Ignore,
}

/// Evaluates the configured [`LidCloseAction`] against whether at least one enabled external
/// display is currently connected (`has_external_display`).
///
/// - [`LidCloseAction::LockAndSuspend`] automatically switches to clamshell
///   [`LidCloseOutcome::DisableInternalPanel`] when an external display is connected, and returns
///   [`LidCloseOutcome::LockAndSuspend`] on single-panel laptops.
/// - [`LidCloseAction::DisableInternalPanel`] returns [`LidCloseOutcome::DisableInternalPanel`]
///   when an external display is connected, or [`LidCloseOutcome::LockOnly`] when no external
///   display is present so closing an undocked laptop never leaves an unlocked session.
/// - [`LidCloseAction::LockOnly`] always returns [`LidCloseOutcome::LockOnly`].
/// - [`LidCloseAction::Ignore`] always returns [`LidCloseOutcome::Ignore`].
#[must_use]
pub const fn evaluate_lid_close_policy(
    action: LidCloseAction,
    has_external_display: bool,
) -> LidCloseOutcome {
    match action {
        LidCloseAction::LockAndSuspend => {
            if has_external_display {
                LidCloseOutcome::DisableInternalPanel
            } else {
                LidCloseOutcome::LockAndSuspend
            }
        }
        LidCloseAction::DisableInternalPanel => {
            if has_external_display {
                LidCloseOutcome::DisableInternalPanel
            } else {
                LidCloseOutcome::LockOnly
            }
        }
        LidCloseAction::LockOnly => LidCloseOutcome::LockOnly,
        LidCloseAction::Ignore => LidCloseOutcome::Ignore,
    }
}

/// Returns `true` if any connector name in `connector_names` is an external (non-internal) display
/// according to [`is_internal_connector`].
#[must_use]
pub fn has_external_connected_display<'a>(
    connector_names: impl IntoIterator<Item = &'a str>,
) -> bool {
    connector_names
        .into_iter()
        .any(|name| !is_internal_connector(name))
}

/// Returns `true` when clamshell policy should keep internal laptop panel(s) powered off for the
/// given `lid_closed` state, configured [`LidCloseAction`], and external display presence.
#[must_use]
pub const fn should_keep_internal_clamshell_off(
    lid_closed: bool,
    lid_close_action: LidCloseAction,
    has_external_display: bool,
) -> bool {
    lid_closed && has_external_display && !matches!(lid_close_action, LidCloseAction::Ignore)
}

/// Origin of a laptop lid-state observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LidStateSource {
    /// Authoritative live `org.freedesktop.login1.Manager.LidClosed` property change
    /// (`PropertiesChanged` signal).
    LogindSignal,
    /// Authoritative `org.freedesktop.login1.Manager.LidClosed` property snapshot read on
    /// startup, system resume (`PrepareForSleep(false)`), or VT reactivation.
    LogindSync,
    /// Fallback `libinput` `Switch::Lid` toggle event (active only when `systemd-logind` lid
    /// state monitoring is unavailable).
    LibinputFallback,
}

/// Actionable lid-state transition computed by [`DpmsController::apply_lid_state`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LidStateTransition {
    /// No transition occurred (superseded fallback toggle while `logind` is authoritative, or
    /// redundant duplicate state matching the current `lid_closed` value).
    Unchanged,
    /// Lid transitioned from closed to open (`true -> false`): wake sleeping outputs including
    /// internal panels.
    Opened,
    /// Lid transitioned live from open to closed (`false -> true`): execute the full configured
    /// [`LidCloseAction`] policy.
    Closed,
    /// Authoritative `logind` sync reported the lid is closed (startup, system resume, or VT
    /// reactivation): reconcile clamshell internal panel power-off without triggering a spurious
    /// suspend loop or forced lock.
    SyncedClosed,
}

/// Multi-output DPMS power controller tracking per-connector [`OutputPowerState`], pending KMS
/// transitions, last transition timestamps, clamshell lid state, and first-wake keystroke
/// swallowing while locked.
#[derive(Debug, Clone)]
pub struct DpmsController {
    outputs: BTreeMap<String, OutputPowerState>,
    global_state: OutputPowerState,
    pending_change: Option<OutputPowerState>,
    pending_outputs: BTreeMap<String, OutputPowerState>,
    last_transition: Option<Instant>,
    last_wake: Option<Instant>,
    wake_grace: Duration,
    lid_closed: bool,
    lid_close_action: LidCloseAction,
    logind_lid_authoritative: bool,
    pending_first_wake_key: bool,
    swallowed_wake_keycode: Option<u32>,
}

impl Default for DpmsController {
    fn default() -> Self {
        Self::new()
    }
}

impl DpmsController {
    /// Creates a new [`DpmsController`] initialized with [`OutputPowerState::On`] and
    /// [`DEFAULT_DPMS_WAKE_GRACE`] (`150 ms`).
    #[must_use]
    pub const fn new() -> Self {
        Self::with_wake_grace(DEFAULT_DPMS_WAKE_GRACE)
    }

    /// Creates a new [`DpmsController`] with a custom locked wake-keystroke `grace` duration.
    #[must_use]
    pub const fn with_wake_grace(grace: Duration) -> Self {
        Self {
            outputs: BTreeMap::new(),
            global_state: OutputPowerState::On,
            pending_change: None,
            pending_outputs: BTreeMap::new(),
            last_transition: None,
            last_wake: None,
            wake_grace: grace,
            lid_closed: false,
            lid_close_action: LidCloseAction::LockAndSuspend,
            logind_lid_authoritative: false,
            pending_first_wake_key: false,
            swallowed_wake_keycode: None,
        }
    }

    /// Registers a connector with its initial [`OutputPowerState`].
    pub fn register_output(
        &mut self,
        connector_name: impl Into<String>,
        initial_state: OutputPowerState,
    ) {
        self.outputs.insert(connector_name.into(), initial_state);
        self.recompute_global_state();
    }

    /// Removes a disconnected connector from DPMS tracking.
    pub fn unregister_output(&mut self, connector_name: &str) {
        self.outputs.remove(connector_name);
        self.pending_outputs.remove(connector_name);
        self.recompute_global_state();
    }

    /// Returns the tracked [`OutputPowerState`] for `connector_name` (falling back to
    /// [`Self::global_state`] if the connector is not yet registered).
    #[must_use]
    pub fn output_state(&self, connector_name: &str) -> OutputPowerState {
        self.outputs
            .get(connector_name)
            .copied()
            .unwrap_or(self.global_state)
    }

    /// Returns all registered per-connector power states.
    #[must_use]
    pub const fn outputs(&self) -> &BTreeMap<String, OutputPowerState> {
        &self.outputs
    }

    /// Returns the aggregate global power state (`On` if at least one registered output is on, or
    /// `Off` when all outputs are off).
    #[must_use]
    pub const fn global_state(&self) -> OutputPowerState {
        self.global_state
    }

    /// Returns `true` if any registered output is currently powered on (or if no outputs are
    /// registered and `global_state` is `On`).
    #[must_use]
    pub fn any_on(&self) -> bool {
        if self.outputs.is_empty() {
            self.global_state.is_on()
        } else {
            self.outputs.values().any(|state| state.is_on())
        }
    }

    /// Returns `true` if any registered output is currently powered off (or if no outputs are
    /// registered and `global_state` is `Off`).
    #[must_use]
    pub fn any_off(&self) -> bool {
        if self.outputs.is_empty() {
            self.global_state.is_off()
        } else {
            self.outputs.values().any(|state| state.is_off())
        }
    }

    /// Returns `true` if all registered outputs are powered off (or if no outputs are registered
    /// and `global_state` is `Off`).
    #[must_use]
    pub fn all_off(&self) -> bool {
        !self.any_on()
    }

    /// Returns the pending global DPMS power transition, if one has not yet been consumed.
    #[must_use]
    pub const fn pending_change(&self) -> Option<OutputPowerState> {
        self.pending_change
    }

    /// Takes and clears any pending global DPMS power transition.
    pub const fn take_pending_change(&mut self) -> Option<OutputPowerState> {
        self.pending_change.take()
    }

    /// Drains all pending per-connector DPMS transitions.
    pub fn take_pending_output_changes(&mut self) -> BTreeMap<String, OutputPowerState> {
        std::mem::take(&mut self.pending_outputs)
    }

    /// Returns the monotonic timestamp of the last DPMS power transition, if any.
    #[must_use]
    pub const fn last_transition(&self) -> Option<Instant> {
        self.last_transition
    }

    /// Returns the monotonic timestamp of the last DPMS wake (`Off -> On`) transition, if any.
    #[must_use]
    pub const fn last_wake(&self) -> Option<Instant> {
        self.last_wake
    }

    /// Returns the configured locked wake-keystroke grace window.
    #[must_use]
    pub const fn wake_grace(&self) -> Duration {
        self.wake_grace
    }

    /// Updates whether the laptop lid is currently closed (used to keep internal panels asleep in
    /// clamshell mode when external keyboard/pointer events arrive).
    pub const fn set_lid_closed(&mut self, closed: bool) {
        self.lid_closed = closed;
    }

    /// Returns `true` if the laptop lid is currently recorded as closed.
    #[must_use]
    pub const fn is_lid_closed(&self) -> bool {
        self.lid_closed
    }

    /// Updates the configured [`LidCloseAction`] used to determine whether clamshell mode
    /// suppresses waking internal laptop panels on non-lid input.
    pub const fn set_lid_close_action(&mut self, action: LidCloseAction) {
        self.lid_close_action = action;
    }

    /// Returns the configured [`LidCloseAction`] used for clamshell wake suppression.
    #[must_use]
    pub const fn lid_close_action(&self) -> LidCloseAction {
        self.lid_close_action
    }

    /// Returns `true` when `org.freedesktop.login1.Manager.LidClosed` is currently authoritative
    /// over `libinput` `Switch::Lid` fallback events.
    #[must_use]
    pub const fn is_logind_lid_authoritative(&self) -> bool {
        self.logind_lid_authoritative
    }

    /// Clears `systemd-logind` lid-state authority (for example when `LogindBridge` disconnects or
    /// `PropertiesChanged` monitoring stops), re-enabling `libinput` `Switch::Lid` fallback while
    /// preserving the last known `lid_closed` state.
    pub const fn clear_logind_lid_authority(&mut self) {
        self.logind_lid_authoritative = false;
    }

    /// Reconciles an incoming lid-state observation from `source` against the current lid state
    /// and authority, returning the resulting [`LidStateTransition`].
    ///
    /// - When `systemd-logind` is authoritative, [`LidStateSource::LibinputFallback`] events are
    ///   ignored ([`LidStateTransition::Unchanged`]) so stale or delayed `libinput` switch toggles
    ///   cannot override `org.freedesktop.login1.Manager.LidClosed`.
    /// - When `systemd-logind` is unavailable, [`LidStateSource::LibinputFallback`] updates
    ///   `lid_closed` while deduplicating redundant transitions.
    /// - [`LidStateSource::LogindSignal`] marks `logind` authoritative and emits
    ///   [`LidStateTransition::Closed`] / [`LidStateTransition::Opened`] only when `lid_closed`
    ///   actually changes.
    /// - [`LidStateSource::LogindSync`] marks `logind` authoritative, emits
    ///   [`LidStateTransition::Opened`] if a previously closed lid is now open (e.g. opened while
    ///   suspended or on another VT), and emits [`LidStateTransition::SyncedClosed`] when closed
    ///   so clamshell mode can be reconciled without triggering a spurious suspend loop.
    pub const fn apply_lid_state(
        &mut self,
        source: LidStateSource,
        closed: bool,
    ) -> LidStateTransition {
        match source {
            LidStateSource::LibinputFallback => {
                if self.logind_lid_authoritative || self.lid_closed == closed {
                    return LidStateTransition::Unchanged;
                }
                self.lid_closed = closed;
                if closed {
                    LidStateTransition::Closed
                } else {
                    LidStateTransition::Opened
                }
            }
            LidStateSource::LogindSignal => {
                self.logind_lid_authoritative = true;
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
            LidStateSource::LogindSync => {
                self.logind_lid_authoritative = true;
                let was_closed = self.lid_closed;
                self.lid_closed = closed;
                if closed {
                    LidStateTransition::SyncedClosed
                } else if was_closed {
                    LidStateTransition::Opened
                } else {
                    LidStateTransition::Unchanged
                }
            }
        }
    }

    /// Applies a global [`DpmsMode`] across all tracked outputs, returning `true` when at least
    /// one output (or the global state when no outputs are registered) requires a KMS commit.
    pub fn apply_mode(&mut self, mode: DpmsMode, now: Instant) -> bool {
        let currently_on = self.any_on();
        let target = OutputPowerState::from_powered(mode.resolve(currently_on));

        if self.outputs.is_empty() {
            if self.global_state == target {
                return false;
            }
            self.global_state = target;
            self.pending_change = Some(target);
            self.last_transition = Some(now);
            if target.is_on() {
                self.last_wake = Some(now);
            }
            return true;
        }

        let mut changed = false;
        for (name, state) in &mut self.outputs {
            if *state != target {
                *state = target;
                self.pending_outputs.insert(name.clone(), target);
                changed = true;
            }
        }
        if !changed && self.global_state == target {
            return false;
        }

        self.global_state = target;
        self.pending_change = Some(target);
        self.last_transition = Some(now);
        if target.is_on() {
            self.last_wake = Some(now);
        }
        true
    }

    /// Applies a [`DpmsMode`] transition to a single connector (e.g. powering off only an internal
    /// panel in clamshell mode), returning `true` if a KMS commit is required.
    pub fn apply_output_mode(
        &mut self,
        connector_name: &str,
        mode: DpmsMode,
        now: Instant,
    ) -> bool {
        let current = self.output_state(connector_name);
        let target = OutputPowerState::from_powered(mode.resolve(current.is_on()));
        if self.outputs.get(connector_name) == Some(&target) {
            return false;
        }
        self.outputs.insert(connector_name.to_owned(), target);
        self.pending_outputs
            .insert(connector_name.to_owned(), target);
        self.last_transition = Some(now);
        if target.is_on() {
            self.last_wake = Some(now);
        }
        self.recompute_global_state();
        true
    }

    /// Records the live applied [`OutputPowerState`] for `connector_name` without enqueuing a
    /// duplicate pending transition.
    pub fn mark_output_state(
        &mut self,
        connector_name: &str,
        state: OutputPowerState,
        now: Instant,
    ) {
        let prev = self.outputs.insert(connector_name.to_owned(), state);
        self.pending_outputs.remove(connector_name);
        if prev != Some(state) {
            self.last_transition = Some(now);
            if state.is_on() {
                self.last_wake = Some(now);
            }
        }
        self.recompute_global_state();
    }

    /// Returns `true` if `event_kind` should wake at least one currently sleeping wake-eligible
    /// output.
    ///
    /// While `self.lid_closed` is `true`, `self.lid_close_action` is not
    /// [`LidCloseAction::Ignore`], and an external display is connected, non-lid-open input
    /// (keyboard/pointer/touch/tablet) wakes sleeping external displays without waking the closed
    /// internal laptop panel. [`InputWakeKind::LidOpen`] wakes all sleeping outputs including
    /// internal panels.
    #[must_use]
    pub fn should_wake_on_input(&self, event_kind: InputWakeKind) -> bool {
        if !should_wake_on_input(event_kind) {
            return false;
        }
        if self.outputs.is_empty() {
            return self.global_state.is_off();
        }
        self.outputs.iter().any(|(name, state)| {
            state.is_off() && self.connector_eligible_for_wake(name, event_kind)
        })
    }

    /// Returns `true` if `connector_name` should be woken when `event_kind` triggers a DPMS wake.
    #[must_use]
    pub fn connector_eligible_for_wake(
        &self,
        connector_name: &str,
        event_kind: InputWakeKind,
    ) -> bool {
        if !should_wake_on_input(event_kind) {
            return false;
        }
        if event_kind == InputWakeKind::LidOpen {
            return true;
        }
        if is_internal_connector(connector_name) {
            let has_external =
                has_external_connected_display(self.outputs.keys().map(String::as_str));
            if should_keep_internal_clamshell_off(
                self.lid_closed,
                self.lid_close_action,
                has_external,
            ) {
                return false;
            }
        }
        true
    }

    /// Arms first-wake keystroke swallowing after waking sleeping displays at `now`.
    ///
    /// When `is_locked` is `false`, any armed wake-keystroke swallow state is cleared immediately.
    pub const fn record_wake(&mut self, now: Instant, is_locked: bool) {
        self.last_wake = Some(now);
        self.pending_first_wake_key = is_locked;
        if !is_locked {
            self.swallowed_wake_keycode = None;
        }
    }

    /// Evaluates whether a key press (`keycode`) following a DPMS wake should be swallowed when
    /// the session is locked.
    ///
    /// Consumes the pending first-wake-key latch on evaluation so at most one wake keystroke is
    /// swallowed per DPMS wake cycle, and records `keycode` when swallowed so its matching key
    /// release can also be suppressed via [`Self::take_swallowed_wake_keycode`].
    pub fn evaluate_wake_key_press(
        &mut self,
        is_locked: bool,
        is_printable: bool,
        now: Instant,
        keycode: u32,
    ) -> bool {
        if !self.pending_first_wake_key {
            return false;
        }
        self.pending_first_wake_key = false;

        let elapsed = self.last_wake.map_or(Duration::ZERO, |wake_ts| {
            now.saturating_duration_since(wake_ts)
        });
        let swallow = should_swallow_wake_key(is_locked, is_printable, elapsed, self.wake_grace);
        if swallow {
            self.swallowed_wake_keycode = Some(keycode);
        }
        swallow
    }

    /// Returns `true` and clears the tracked keycode if `keycode` matches the previously swallowed
    /// wake key press (so the matching `KeyState::Released` event is also suppressed).
    pub const fn take_swallowed_wake_keycode(&mut self, keycode: u32) -> bool {
        match self.swallowed_wake_keycode {
            Some(swallowed) if swallowed == keycode => {
                self.swallowed_wake_keycode = None;
                true
            }
            _ => false,
        }
    }

    /// Returns `true` if a first-wake keystroke evaluation is currently armed.
    #[must_use]
    pub const fn has_pending_wake_key_swallow(&self) -> bool {
        self.pending_first_wake_key
    }

    /// Clears any armed wake-keystroke swallow state (e.g. on VT pause or unlock).
    pub const fn clear_wake_key_swallow(&mut self) {
        self.pending_first_wake_key = false;
        self.swallowed_wake_keycode = None;
    }

    fn recompute_global_state(&mut self) {
        if self.outputs.is_empty() {
            return;
        }
        self.global_state = if self.outputs.values().any(|state| state.is_on()) {
            OutputPowerState::On
        } else {
            OutputPowerState::Off
        };
    }
}

/// Finds a mutable DRM connector `"DPMS"` property handle on `connector` via safe
/// [`ControlDevice::get_properties`] / [`ControlDevice::get_property`] calls.
#[must_use]
pub fn find_connector_dpms_property(
    drm: &impl ControlDevice,
    conn: connector::Handle,
) -> Option<property::Handle> {
    let Ok(props) = drm.get_properties(conn) else {
        debug!(?conn, "failed to query DRM connector properties for DPMS");
        return None;
    };

    for (&handle, _) in props.iter() {
        let Ok(info) = drm.get_property(handle) else {
            continue;
        };
        if info.name().to_bytes() != b"DPMS" {
            continue;
        }
        if !info.mutable() {
            debug!(
                ?conn,
                ?handle,
                "DRM connector DPMS property is immutable; skipping"
            );
            return None;
        }
        return Some(handle);
    }

    debug!(?conn, "DRM connector does not expose DPMS property");
    None
}

/// Sets a DRM connector's `"DPMS"` property (`prop`) to [`DRM_MODE_DPMS_ON`] (`0`) or
/// [`DRM_MODE_DPMS_OFF`] (`3`) using safe [`ControlDevice::set_property`].
///
/// # Errors
/// Returns an error if the underlying DRM `set_property` ioctl fails.
pub fn set_connector_dpms_property(
    drm: &impl ControlDevice,
    conn: connector::Handle,
    prop: property::Handle,
    state: OutputPowerState,
) -> anyhow::Result<()> {
    let value = state.to_drm_dpms_value();
    drm.set_property(conn, prop, value).with_context(|| {
        format!("failed to set DRM connector {conn:?} DPMS property {prop:?} to {value}")
    })
}

/// Probes `conn` for its `"DPMS"` property and sets it to `state`.
///
/// Returns `Ok(true)` if the connector exposed a mutable `"DPMS"` property and the ioctl
/// succeeded, or `Ok(false)` if the connector does not expose `"DPMS"`.
///
/// # Errors
/// Returns an error if the connector exposes `"DPMS"` but `set_property` fails.
pub fn apply_connector_dpms(
    drm: &impl ControlDevice,
    conn: connector::Handle,
    state: OutputPowerState,
) -> anyhow::Result<bool> {
    let Some(prop) = find_connector_dpms_property(drm, conn) else {
        return Ok(false);
    };
    set_connector_dpms_property(drm, conn, prop, state)?;
    Ok(true)
}

/// Cached DRM connector `"DPMS"` property handle mirroring [`crate::ctm::DrmCtmController`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DrmConnectorDpms {
    dpms_property: Option<property::Handle>,
}

impl DrmConnectorDpms {
    /// Returns a no-op helper for connectors that do not expose a mutable `"DPMS"` property.
    #[must_use]
    pub const fn unsupported() -> Self {
        Self {
            dpms_property: None,
        }
    }

    /// Probes `conn` on `drm` for a mutable `"DPMS"` property handle.
    #[must_use]
    pub fn probe(drm: &impl ControlDevice, conn: connector::Handle) -> Self {
        Self {
            dpms_property: find_connector_dpms_property(drm, conn),
        }
    }

    /// Returns `true` if this connector exposes a mutable `"DPMS"` property.
    #[must_use]
    pub const fn supported(&self) -> bool {
        self.dpms_property.is_some()
    }

    /// Returns the cached `"DPMS"` property handle, if available.
    #[must_use]
    pub const fn property(&self) -> Option<property::Handle> {
        self.dpms_property
    }

    /// Applies `state` (`On` = `0`, `Off` = `3`) to `conn` if a `"DPMS"` property was probed.
    ///
    /// Returns `Ok(false)` (0 ioctls) when `"DPMS"` is unsupported on this connector.
    ///
    /// # Errors
    /// Returns an error if the DRM `set_property` ioctl fails.
    pub fn set_power(
        &self,
        drm: &impl ControlDevice,
        conn: connector::Handle,
        state: OutputPowerState,
    ) -> anyhow::Result<bool> {
        let Some(prop) = self.dpms_property else {
            return Ok(false);
        };
        set_connector_dpms_property(drm, conn, prop, state)?;
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) const fn from_probed_for_test(prop: property::Handle) -> Self {
        Self {
            dpms_property: Some(prop),
        }
    }
}

/// Lightweight DRM lock & hardware switch policy loaded from `~/.config/kylver/shell.toml`
/// (`[lock]` section) without coupling `kylver-compositor` to `kylver-services`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrmLockPowerPolicy {
    /// Whether returning to the compositor's VT (`SessionEvent::ActivateSession`) locks the
    /// session before presenting an unlocked frame.
    pub lock_on_vt_return: bool,
    /// Policy evaluated on laptop lid-close switch events.
    pub lid_close_action: LidCloseAction,
    /// Grace window after DPMS wake for swallowing the first locked keystroke.
    pub wake_grace: Duration,
}

impl Default for DrmLockPowerPolicy {
    fn default() -> Self {
        Self {
            lock_on_vt_return: false,
            lid_close_action: LidCloseAction::LockAndSuspend,
            wake_grace: DEFAULT_DPMS_WAKE_GRACE,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ShellConfigLockEnvelope {
    lock: PartialLockTable,
}

#[derive(Debug, Deserialize)]
#[serde(default)]
struct PartialLockTable {
    lock_on_vt_return: bool,
    lid_close_action: LidCloseAction,
}

impl Default for PartialLockTable {
    fn default() -> Self {
        Self {
            lock_on_vt_return: false,
            lid_close_action: LidCloseAction::LockAndSuspend,
        }
    }
}

impl DrmLockPowerPolicy {
    /// Resolves the canonical user `shell.toml` path (`$XDG_CONFIG_HOME/kylver/shell.toml` or
    /// `~/.config/kylver/shell.toml`).
    #[must_use]
    pub fn default_config_path() -> Option<PathBuf> {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join(SHELL_CONFIG_REL));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| PathBuf::from(home).join(".config").join(SHELL_CONFIG_REL))
    }

    /// Parses lock/switch policy fields from a `shell.toml` string, returning defaults for any
    /// omitted fields.
    ///
    /// # Errors
    /// Returns an error if `raw` is not valid TOML or contains incompatible types under `[lock]`.
    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        let parsed: ShellConfigLockEnvelope = toml::from_str(raw)?;
        Ok(Self {
            lock_on_vt_return: parsed.lock.lock_on_vt_return,
            lid_close_action: parsed.lock.lid_close_action,
            wake_grace: DEFAULT_DPMS_WAKE_GRACE,
        })
    }

    /// Loads policy from `path`, falling back to [`Self::default`] when the file does not exist or
    /// cannot be parsed.
    #[must_use]
    pub fn load_from_path(path: &Path) -> Self {
        if !path.is_file() {
            return Self::default();
        }
        let raw = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to read shell.toml for DRM lock/switch policy; using defaults"
                );
                return Self::default();
            }
        };
        match Self::from_toml_str(&raw) {
            Ok(policy) => policy,
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to parse [lock] in shell.toml; using defaults"
                );
                Self::default()
            }
        }
    }

    /// Loads policy from [`Self::default_config_path`], silently falling back to defaults when
    /// absent.
    #[must_use]
    pub fn load_default() -> Self {
        match Self::default_config_path() {
            Some(path) => Self::load_from_path(&path),
            None => Self::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        fs::File,
        io,
        num::NonZeroU32,
        os::fd::{AsFd, BorrowedFd},
        time::{Duration, Instant},
    };

    use kylver_core::{DpmsMode, LidCloseAction};
    use smithay::reexports::drm::{
        Device as BasicDrmDevice,
        control::{Device as ControlDevice, ResourceHandle, connector, property},
    };

    use super::{
        DEFAULT_DPMS_WAKE_GRACE, DRM_MODE_DPMS_OFF, DRM_MODE_DPMS_ON, DpmsController,
        DrmConnectorDpms, DrmLockPowerPolicy, InputWakeKind, LidCloseOutcome, LidStateSource,
        LidStateTransition, OutputPowerState, classify_evdev_key_wake, evaluate_lid_close_policy,
        has_external_connected_display, is_internal_connector, set_connector_dpms_property,
        should_keep_internal_clamshell_off, should_swallow_wake_key, should_wake_on_input,
    };

    #[derive(Default)]
    struct FakeDrmState {
        set_calls: Vec<(u32, u32, u64)>,
        fail_set_property: bool,
    }

    struct FakeDrmDevice {
        dummy_fd: File,
        state: RefCell<FakeDrmState>,
    }

    impl FakeDrmDevice {
        fn new() -> Self {
            Self {
                dummy_fd: File::open("/dev/null").expect("open /dev/null for mock DRM fd"),
                state: RefCell::new(FakeDrmState::default()),
            }
        }
    }

    impl AsFd for FakeDrmDevice {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.dummy_fd.as_fd()
        }
    }

    impl BasicDrmDevice for FakeDrmDevice {}

    impl ControlDevice for FakeDrmDevice {
        fn set_property<T: ResourceHandle>(
            &self,
            handle: T,
            prop: property::Handle,
            value: property::RawValue,
        ) -> io::Result<()> {
            let mut st = self.state.borrow_mut();
            st.set_calls.push((handle.into(), prop.into(), value));
            if st.fail_set_property {
                return Err(io::Error::other("simulated DPMS set_property failure"));
            }
            Ok(())
        }
    }

    fn test_connector() -> connector::Handle {
        connector::Handle::from(NonZeroU32::new(31).expect("non-zero connector"))
    }

    fn test_dpms_prop() -> property::Handle {
        property::Handle::from(NonZeroU32::new(2).expect("non-zero property"))
    }

    #[test]
    fn dpms_controller_state_transitions_and_pending_changes() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(10);
        let t2 = t0 + Duration::from_secs(20);
        let t3 = t0 + Duration::from_secs(30);

        let mut ctrl = DpmsController::new();
        ctrl.register_output("eDP-1", OutputPowerState::On);
        ctrl.register_output("DP-1", OutputPowerState::On);

        assert_eq!(ctrl.global_state(), OutputPowerState::On);
        assert!(ctrl.any_on());
        assert!(!ctrl.any_off());
        assert_eq!(ctrl.pending_change(), None);
        assert_eq!(ctrl.last_transition(), None);

        // Redundant `On` is a strict no-op (no KMS commit required).
        assert!(!ctrl.apply_mode(DpmsMode::On, t0));
        assert_eq!(ctrl.pending_change(), None);
        assert_eq!(ctrl.last_transition(), None);

        // `Off` transitions every registered connector to Off and queues pending changes.
        assert!(ctrl.apply_mode(DpmsMode::Off, t1));
        assert_eq!(ctrl.global_state(), OutputPowerState::Off);
        assert!(ctrl.all_off());
        assert_eq!(ctrl.output_state("eDP-1"), OutputPowerState::Off);
        assert_eq!(ctrl.output_state("DP-1"), OutputPowerState::Off);
        assert_eq!(ctrl.pending_change(), Some(OutputPowerState::Off));
        assert_eq!(ctrl.last_transition(), Some(t1));
        assert_eq!(ctrl.take_pending_change(), Some(OutputPowerState::Off));
        let pending = ctrl.take_pending_output_changes();
        assert_eq!(pending.get("eDP-1"), Some(&OutputPowerState::Off));
        assert_eq!(pending.get("DP-1"), Some(&OutputPowerState::Off));

        // Redundant `Off` is a no-op.
        assert!(!ctrl.apply_mode(DpmsMode::Off, t2));

        // `Toggle` from Off wakes all connectors back to On.
        assert!(ctrl.apply_mode(DpmsMode::Toggle, t2));
        assert_eq!(ctrl.global_state(), OutputPowerState::On);
        assert!(ctrl.any_on());
        assert!(!ctrl.any_off());
        assert_eq!(ctrl.last_transition(), Some(t2));
        assert_eq!(ctrl.last_wake(), Some(t2));

        // Per-connector clamshell off powers off ONLY `eDP-1` while keeping `DP-1` on.
        assert!(ctrl.apply_output_mode("eDP-1", DpmsMode::Off, t3));
        assert_eq!(ctrl.output_state("eDP-1"), OutputPowerState::Off);
        assert_eq!(ctrl.output_state("DP-1"), OutputPowerState::On);
        assert_eq!(ctrl.global_state(), OutputPowerState::On);
        assert!(ctrl.any_on());
        assert!(ctrl.any_off());
        assert!(!ctrl.all_off());
    }

    #[test]
    fn should_wake_on_input_classifies_wake_and_non_wake_events_and_clamshell() {
        // Pure predicate checks.
        assert!(should_wake_on_input(InputWakeKind::Keyboard));
        assert!(should_wake_on_input(InputWakeKind::Pointer));
        assert!(should_wake_on_input(InputWakeKind::Touch));
        assert!(should_wake_on_input(InputWakeKind::Tablet));
        assert!(should_wake_on_input(InputWakeKind::LidOpen));
        assert!(!should_wake_on_input(InputWakeKind::LidClose));
        assert!(!should_wake_on_input(InputWakeKind::PowerOffKey));
        assert!(!should_wake_on_input(InputWakeKind::Other));

        let t0 = Instant::now();
        let mut ctrl = DpmsController::new();
        ctrl.register_output("eDP-1", OutputPowerState::On);
        ctrl.register_output("DP-1", OutputPowerState::On);

        // When all outputs are On, no wake is needed.
        assert!(!ctrl.should_wake_on_input(InputWakeKind::Keyboard));
        assert!(!ctrl.should_wake_on_input(InputWakeKind::Pointer));

        // All outputs Off: key/pointer/lid-open wake; lid-close and power-off never wake.
        assert!(ctrl.apply_mode(DpmsMode::Off, t0));
        assert!(ctrl.should_wake_on_input(InputWakeKind::Keyboard));
        assert!(ctrl.should_wake_on_input(InputWakeKind::Pointer));
        assert!(ctrl.should_wake_on_input(InputWakeKind::Touch));
        assert!(ctrl.should_wake_on_input(InputWakeKind::Tablet));
        assert!(ctrl.should_wake_on_input(InputWakeKind::LidOpen));
        assert!(!ctrl.should_wake_on_input(InputWakeKind::LidClose));
        assert!(!ctrl.should_wake_on_input(InputWakeKind::PowerOffKey));

        // Clamshell mode: lid closed, internal eDP-1 Off, external DP-1 On.
        // Typing on an external keyboard must NOT wake the closed internal panel!
        assert!(ctrl.apply_mode(DpmsMode::On, t0));
        ctrl.set_lid_closed(true);
        assert!(ctrl.apply_output_mode("eDP-1", DpmsMode::Off, t0));
        assert!(!ctrl.should_wake_on_input(InputWakeKind::Keyboard));
        assert!(!ctrl.should_wake_on_input(InputWakeKind::Pointer));
        assert!(!ctrl.connector_eligible_for_wake("eDP-1", InputWakeKind::Keyboard));
        assert!(ctrl.connector_eligible_for_wake("DP-1", InputWakeKind::Keyboard));
        // Opening the lid wakes the internal panel!
        assert!(ctrl.should_wake_on_input(InputWakeKind::LidOpen));
        assert!(ctrl.connector_eligible_for_wake("eDP-1", InputWakeKind::LidOpen));

        // If external DP-1 ALSO sleeps while lid is closed, keyboard wakes ONLY DP-1.
        assert!(ctrl.apply_output_mode("DP-1", DpmsMode::Off, t0));
        assert!(ctrl.should_wake_on_input(InputWakeKind::Keyboard));
        assert!(!ctrl.connector_eligible_for_wake("eDP-1", InputWakeKind::Keyboard));
        assert!(ctrl.connector_eligible_for_wake("DP-1", InputWakeKind::Keyboard));
    }

    #[test]
    fn wake_keystroke_swallowing_honors_lock_state_printability_and_150ms_grace() {
        let grace = DEFAULT_DPMS_WAKE_GRACE;
        assert_eq!(grace, Duration::from_millis(150));

        // Unlocked: never swallow.
        assert!(!should_swallow_wake_key(false, true, Duration::ZERO, grace));
        assert!(!should_swallow_wake_key(
            false,
            false,
            Duration::ZERO,
            grace
        ));

        // Locked within 150 ms grace: swallow both printable and non-printable wake keys.
        assert!(should_swallow_wake_key(true, true, Duration::ZERO, grace));
        assert!(should_swallow_wake_key(true, false, Duration::ZERO, grace));
        assert!(should_swallow_wake_key(
            true,
            true,
            Duration::from_millis(149),
            grace
        ));

        // Locked at or after 150 ms grace: explicit printable character passes through,
        // non-printable wake key (e.g. Enter/Shift) is still swallowed once.
        assert!(!should_swallow_wake_key(
            true,
            true,
            Duration::from_millis(150),
            grace
        ));
        assert!(!should_swallow_wake_key(
            true,
            true,
            Duration::from_millis(500),
            grace
        ));
        assert!(should_swallow_wake_key(
            true,
            false,
            Duration::from_millis(200),
            grace
        ));

        // Stateful controller test: swallows first wake key + its matching release, then lets
        // subsequent typing flow cleanly into the password input.
        let t_wake = Instant::now();
        let mut ctrl = DpmsController::new();
        ctrl.record_wake(t_wake, true);
        assert!(ctrl.has_pending_wake_key_swallow());

        // First wake keystroke at t=0ms (e.g. 'a', evdev 30): swallowed.
        assert!(ctrl.evaluate_wake_key_press(true, true, t_wake, 30));
        assert!(!ctrl.has_pending_wake_key_swallow());
        // Matching key release is also swallowed once.
        assert!(ctrl.take_swallowed_wake_keycode(30));
        assert!(!ctrl.take_swallowed_wake_keycode(30));
        // Second keystroke immediately afterwards is NOT swallowed (user is typing password).
        assert!(!ctrl.evaluate_wake_key_press(true, true, t_wake + Duration::from_millis(20), 31));

        // Printable character after 150ms grace is NOT swallowed.
        ctrl.record_wake(t_wake, true);
        assert!(!ctrl.evaluate_wake_key_press(true, true, t_wake + Duration::from_millis(160), 30));
        assert!(!ctrl.take_swallowed_wake_keycode(30));
    }

    #[test]
    fn lid_close_policy_handles_clamshell_single_panel_lock_only_and_ignore() {
        assert!(is_internal_connector("eDP-1"));
        assert!(is_internal_connector("LVDS-1"));
        assert!(is_internal_connector("DSI-1"));
        assert!(!is_internal_connector("DP-1"));
        assert!(!is_internal_connector("HDMI-A-1"));

        assert!(!has_external_connected_display(["eDP-1"]));
        assert!(has_external_connected_display(["eDP-1", "DP-1"]));
        assert!(has_external_connected_display(["HDMI-A-1"]));

        // LockAndSuspend: single-panel suspends; docked with external monitor uses clamshell.
        assert_eq!(
            evaluate_lid_close_policy(LidCloseAction::LockAndSuspend, false),
            LidCloseOutcome::LockAndSuspend
        );
        assert_eq!(
            evaluate_lid_close_policy(LidCloseAction::LockAndSuspend, true),
            LidCloseOutcome::DisableInternalPanel
        );

        // DisableInternalPanel: clamshell when docked; safe LockOnly when undocked.
        assert_eq!(
            evaluate_lid_close_policy(LidCloseAction::DisableInternalPanel, true),
            LidCloseOutcome::DisableInternalPanel
        );
        assert_eq!(
            evaluate_lid_close_policy(LidCloseAction::DisableInternalPanel, false),
            LidCloseOutcome::LockOnly
        );

        // LockOnly & Ignore are invariant to external display presence.
        assert_eq!(
            evaluate_lid_close_policy(LidCloseAction::LockOnly, false),
            LidCloseOutcome::LockOnly
        );
        assert_eq!(
            evaluate_lid_close_policy(LidCloseAction::LockOnly, true),
            LidCloseOutcome::LockOnly
        );
        assert_eq!(
            evaluate_lid_close_policy(LidCloseAction::Ignore, false),
            LidCloseOutcome::Ignore
        );
        assert_eq!(
            evaluate_lid_close_policy(LidCloseAction::Ignore, true),
            LidCloseOutcome::Ignore
        );
    }

    #[test]
    fn mock_drm_dpms_property_setter_writes_on_and_off_and_propagates_errors() {
        let drm = FakeDrmDevice::new();
        let conn = test_connector();
        let prop = test_dpms_prop();

        // Unsupported helper is a strict zero-ioctl no-op.
        let unsupported = DrmConnectorDpms::unsupported();
        assert!(!unsupported.supported());
        assert_eq!(unsupported.property(), None);
        assert!(
            !unsupported
                .set_power(&drm, conn, OutputPowerState::Off)
                .expect("unsupported no-op")
        );
        assert!(drm.state.borrow().set_calls.is_empty());

        // Probed helper writes DRM_MODE_DPMS_OFF (3) and DRM_MODE_DPMS_ON (0).
        let dpms = DrmConnectorDpms::from_probed_for_test(prop);
        assert!(dpms.supported());
        assert_eq!(dpms.property(), Some(prop));
        assert!(
            dpms.set_power(&drm, conn, OutputPowerState::Off)
                .expect("DPMS off ioctl")
        );
        assert!(
            dpms.set_power(&drm, conn, OutputPowerState::On)
                .expect("DPMS on ioctl")
        );
        set_connector_dpms_property(&drm, conn, prop, OutputPowerState::Off)
            .expect("direct helper DPMS off");

        assert_eq!(
            drm.state.borrow().set_calls,
            vec![
                (u32::from(conn), u32::from(prop), DRM_MODE_DPMS_OFF),
                (u32::from(conn), u32::from(prop), DRM_MODE_DPMS_ON),
                (u32::from(conn), u32::from(prop), DRM_MODE_DPMS_OFF),
            ]
        );

        // Simulated DRM ioctl error propagates cleanly without panicking.
        drm.state.borrow_mut().fail_set_property = true;
        assert!(dpms.set_power(&drm, conn, OutputPowerState::Off).is_err());
    }

    #[test]
    fn evdev_key_classification_distinguishes_power_printable_and_control_keys() {
        assert_eq!(
            classify_evdev_key_wake(116, false),
            (InputWakeKind::PowerOffKey, false)
        );
        assert_eq!(
            classify_evdev_key_wake(142, false),
            (InputWakeKind::PowerOffKey, false)
        );
        assert_eq!(
            classify_evdev_key_wake(30, false), // KEY_A
            (InputWakeKind::Keyboard, true)
        );
        assert_eq!(
            classify_evdev_key_wake(30, true), // Ctrl+A
            (InputWakeKind::Keyboard, false)
        );
        assert_eq!(
            classify_evdev_key_wake(57, false), // KEY_SPACE
            (InputWakeKind::Keyboard, true)
        );
        assert_eq!(
            classify_evdev_key_wake(28, false), // KEY_ENTER
            (InputWakeKind::Keyboard, false)
        );
        assert_eq!(
            classify_evdev_key_wake(42, false), // KEY_LEFTSHIFT
            (InputWakeKind::Keyboard, false)
        );
    }

    #[test]
    fn drm_lock_power_policy_parses_shell_toml_lock_section_with_defaults() {
        let empty = DrmLockPowerPolicy::from_toml_str("").expect("empty toml");
        assert!(!empty.lock_on_vt_return);
        assert_eq!(empty.lid_close_action, LidCloseAction::LockAndSuspend);
        assert_eq!(empty.wake_grace, DEFAULT_DPMS_WAKE_GRACE);

        let custom = DrmLockPowerPolicy::from_toml_str(
            r#"
[lock]
lock_on_vt_return = true
lid_close_action = "disable_internal_panel"
"#,
        )
        .expect("custom lock toml");
        assert!(custom.lock_on_vt_return);
        assert_eq!(
            custom.lid_close_action,
            LidCloseAction::DisableInternalPanel
        );
    }

    #[test]
    fn lid_state_reconciliation_prefers_authoritative_logind_and_falls_back_to_libinput() {
        let mut ctrl = DpmsController::new();
        assert!(!ctrl.is_lid_closed());
        assert!(!ctrl.is_logind_lid_authoritative());

        // 1. Offline / non-systemd fallback: libinput `Switch::Lid` drives transitions and
        //    deduplicates redundant events so repeated `closed` toggles never re-trigger suspend.
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LibinputFallback, true),
            LidStateTransition::Closed
        );
        assert!(ctrl.is_lid_closed());
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LibinputFallback, true),
            LidStateTransition::Unchanged
        );
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LibinputFallback, false),
            LidStateTransition::Opened
        );
        assert!(!ctrl.is_lid_closed());
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LibinputFallback, false),
            LidStateTransition::Unchanged
        );

        // 2. Stale libinput state (`lid_closed == true` from a missed open toggle): authoritative
        //    logind sync overrides it and emits `Opened` so sleeping internal panels wake!
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LibinputFallback, true),
            LidStateTransition::Closed
        );
        assert!(ctrl.is_lid_closed());

        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LogindSync, false),
            LidStateTransition::Opened
        );
        assert!(!ctrl.is_lid_closed());
        assert!(ctrl.is_logind_lid_authoritative());

        // 3. While logind is authoritative, delayed/stale libinput events are ignored completely.
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LibinputFallback, true),
            LidStateTransition::Unchanged
        );
        assert!(!ctrl.is_lid_closed());

        // 4. Live logind `PropertiesChanged` transitions update lid state and deduplicate repeats.
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LogindSignal, true),
            LidStateTransition::Closed
        );
        assert!(ctrl.is_lid_closed());
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LogindSignal, true),
            LidStateTransition::Unchanged
        );
        // Stale libinput open toggle while logind says closed is ignored.
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LibinputFallback, false),
            LidStateTransition::Unchanged
        );
        assert!(ctrl.is_lid_closed());

        // 5. Authoritative sync reporting closed (startup / resume / VT return) returns
        //    `SyncedClosed` rather than `Closed` so clamshell policy reconciles without
        //    re-triggering a suspend loop.
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LogindSync, true),
            LidStateTransition::SyncedClosed
        );
        assert!(ctrl.is_lid_closed());

        // 6. Losing logind monitoring cleanly restores libinput fallback while preserving state.
        ctrl.clear_logind_lid_authority();
        assert!(!ctrl.is_logind_lid_authoritative());
        assert!(ctrl.is_lid_closed());
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LibinputFallback, false),
            LidStateTransition::Opened
        );
        assert!(!ctrl.is_lid_closed());
    }

    #[test]
    fn clamshell_policy_integrates_with_logind_resume_resync_and_actions() {
        // Pure clamshell predicate honors `LidCloseAction::Ignore` and external display presence.
        assert!(should_keep_internal_clamshell_off(
            true,
            LidCloseAction::LockAndSuspend,
            true
        ));
        assert!(should_keep_internal_clamshell_off(
            true,
            LidCloseAction::DisableInternalPanel,
            true
        ));
        assert!(should_keep_internal_clamshell_off(
            true,
            LidCloseAction::LockOnly,
            true
        ));
        assert!(!should_keep_internal_clamshell_off(
            true,
            LidCloseAction::Ignore,
            true
        ));
        assert!(!should_keep_internal_clamshell_off(
            true,
            LidCloseAction::LockAndSuspend,
            false
        ));
        assert!(!should_keep_internal_clamshell_off(
            false,
            LidCloseAction::LockAndSuspend,
            true
        ));

        let t0 = Instant::now();
        let mut ctrl = DpmsController::new();
        ctrl.register_output("eDP-1", OutputPowerState::On);
        ctrl.register_output("DP-1", OutputPowerState::On);

        // Startup with lid already closed (`LogindSync(true)` -> `SyncedClosed`):
        // clamshell powers off internal `eDP-1` while keeping external `DP-1` active.
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LogindSync, true),
            LidStateTransition::SyncedClosed
        );
        assert!(should_keep_internal_clamshell_off(
            ctrl.is_lid_closed(),
            LidCloseAction::LockAndSuspend,
            has_external_connected_display(ctrl.outputs().keys().map(String::as_str)),
        ));
        assert!(ctrl.apply_output_mode("eDP-1", DpmsMode::Off, t0));
        assert_eq!(ctrl.output_state("eDP-1"), OutputPowerState::Off);
        assert_eq!(ctrl.output_state("DP-1"), OutputPowerState::On);
        assert!(!ctrl.connector_eligible_for_wake("eDP-1", InputWakeKind::Keyboard));

        // Simulate suspend -> lid opened while suspended (libinput misses toggle) -> resume
        // re-sync reports `LidClosed = false`:
        // `apply_lid_state(LogindSync, false)` returns `Opened`, clearing clamshell suppression
        // so `eDP-1` is re-enabled!
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LogindSync, false),
            LidStateTransition::Opened
        );
        assert!(!ctrl.is_lid_closed());
        assert!(!should_keep_internal_clamshell_off(
            ctrl.is_lid_closed(),
            LidCloseAction::LockAndSuspend,
            has_external_connected_display(ctrl.outputs().keys().map(String::as_str)),
        ));
        assert!(ctrl.should_wake_on_input(InputWakeKind::LidOpen));
        assert!(ctrl.connector_eligible_for_wake("eDP-1", InputWakeKind::LidOpen));
        assert!(ctrl.connector_eligible_for_wake("eDP-1", InputWakeKind::Keyboard));
        assert!(ctrl.apply_output_mode("eDP-1", DpmsMode::On, t0 + Duration::from_secs(30)));
        assert_eq!(ctrl.output_state("eDP-1"), OutputPowerState::On);
        assert_eq!(ctrl.output_state("DP-1"), OutputPowerState::On);
    }

    #[test]
    fn lid_close_action_ignore_allows_input_dpms_wake_for_internal_panel_even_when_lid_closed() {
        let t0 = Instant::now();
        let mut ctrl = DpmsController::new();
        assert_eq!(ctrl.lid_close_action(), LidCloseAction::LockAndSuspend);
        ctrl.register_output("eDP-1", OutputPowerState::On);
        ctrl.register_output("DP-1", OutputPowerState::On);
        ctrl.set_lid_close_action(LidCloseAction::Ignore);
        assert_eq!(ctrl.lid_close_action(), LidCloseAction::Ignore);

        // Lid reported closed (e.g. stuck-closed lid sensor) with external monitor attached.
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LogindSync, true),
            LidStateTransition::SyncedClosed
        );
        assert!(ctrl.is_lid_closed());

        // Idle DPMS powers off both outputs -> keyboard/pointer/touch/tablet input must wake
        // internal `eDP-1` as well as external `DP-1` when `LidCloseAction::Ignore` is active.
        assert!(ctrl.apply_mode(DpmsMode::Off, t0));
        for kind in [
            InputWakeKind::Keyboard,
            InputWakeKind::Pointer,
            InputWakeKind::Touch,
            InputWakeKind::Tablet,
        ] {
            assert!(ctrl.should_wake_on_input(kind));
            assert!(ctrl.connector_eligible_for_wake("eDP-1", kind));
            assert!(ctrl.connector_eligible_for_wake("DP-1", kind));
        }

        // Even when only `eDP-1` is sleeping and `DP-1` is on, input wakes `eDP-1` under Ignore.
        assert!(ctrl.apply_output_mode("DP-1", DpmsMode::On, t0 + Duration::from_secs(1)));
        assert_eq!(ctrl.output_state("eDP-1"), OutputPowerState::Off);
        assert!(ctrl.should_wake_on_input(InputWakeKind::Keyboard));
        assert!(ctrl.connector_eligible_for_wake("eDP-1", InputWakeKind::Keyboard));

        // Switching back to a clamshell-enforcing action suppresses non-lid wake on `eDP-1`.
        ctrl.set_lid_close_action(LidCloseAction::LockAndSuspend);
        assert!(!ctrl.should_wake_on_input(InputWakeKind::Keyboard));
        assert!(!ctrl.connector_eligible_for_wake("eDP-1", InputWakeKind::Keyboard));
        assert!(ctrl.connector_eligible_for_wake("eDP-1", InputWakeKind::LidOpen));
    }
}
