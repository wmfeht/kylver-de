// SPDX-License-Identifier: MIT

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::Context;
use kylver_core::{DpmsMode, LidCloseAction};
pub use kylver_core::{
    InputWakeKind, LidCloseOutcome, LidStateSource, LidStateTransition, OutputPowerState,
    evaluate_lid_close_policy,
};
use serde::Deserialize;
use smithay::reexports::drm::control::{Device as ControlDevice, connector, property};
use tracing::{debug, warn};

pub use crate::monitors::is_internal_connector;

pub const DRM_MODE_DPMS_ON: u64 = 0;

pub const DRM_MODE_DPMS_OFF: u64 = 3;

pub const DEFAULT_DPMS_WAKE_GRACE: Duration = Duration::from_millis(150);

const EVDEV_KEY_POWER: u32 = 116;

const EVDEV_KEY_SLEEP: u32 = 142;

const EVDEV_KEY_SUSPEND: u32 = 205;

const SHELL_CONFIG_REL: &str = "kylver/shell.toml";

pub trait OutputPowerStateDrmExt {
    fn to_drm_dpms_value(self) -> u64;
}

impl OutputPowerStateDrmExt for OutputPowerState {
    fn to_drm_dpms_value(self) -> u64 {
        match self {
            Self::On => DRM_MODE_DPMS_ON,
            Self::Off => DRM_MODE_DPMS_OFF,
        }
    }
}

#[must_use]
pub const fn should_wake_on_input(event_kind: InputWakeKind) -> bool {
    event_kind.is_qualifying_wake()
}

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

#[must_use]
pub fn has_external_connected_display<'a>(
    connector_names: impl IntoIterator<Item = &'a str>,
) -> bool {
    connector_names
        .into_iter()
        .any(|name| !is_internal_connector(name))
}

#[must_use]
pub const fn should_keep_internal_clamshell_off(
    lid_closed: bool,
    lid_close_action: LidCloseAction,
    has_external_display: bool,
) -> bool {
    lid_closed && has_external_display && !matches!(lid_close_action, LidCloseAction::Ignore)
}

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
    #[must_use]
    pub const fn new() -> Self {
        Self::with_wake_grace(DEFAULT_DPMS_WAKE_GRACE)
    }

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

    pub fn register_output(
        &mut self,
        connector_name: impl Into<String>,
        initial_state: OutputPowerState,
    ) {
        self.outputs.insert(connector_name.into(), initial_state);
        self.recompute_global_state();
    }

    pub fn unregister_output(&mut self, connector_name: &str) {
        self.outputs.remove(connector_name);
        self.pending_outputs.remove(connector_name);
        self.recompute_global_state();
    }

    #[must_use]
    pub fn output_state(&self, connector_name: &str) -> OutputPowerState {
        self.outputs
            .get(connector_name)
            .copied()
            .unwrap_or(self.global_state)
    }

    #[must_use]
    pub const fn outputs(&self) -> &BTreeMap<String, OutputPowerState> {
        &self.outputs
    }

    #[must_use]
    pub const fn global_state(&self) -> OutputPowerState {
        self.global_state
    }

    #[must_use]
    pub fn any_on(&self) -> bool {
        if self.outputs.is_empty() {
            self.global_state.is_on()
        } else {
            self.outputs.values().any(|state| state.is_on())
        }
    }

    #[must_use]
    pub fn any_off(&self) -> bool {
        if self.outputs.is_empty() {
            self.global_state.is_off()
        } else {
            self.outputs.values().any(|state| state.is_off())
        }
    }

    #[must_use]
    pub fn all_off(&self) -> bool {
        !self.any_on()
    }

    #[must_use]
    pub const fn pending_change(&self) -> Option<OutputPowerState> {
        self.pending_change
    }

    pub const fn take_pending_change(&mut self) -> Option<OutputPowerState> {
        self.pending_change.take()
    }

    pub fn take_pending_output_changes(&mut self) -> BTreeMap<String, OutputPowerState> {
        std::mem::take(&mut self.pending_outputs)
    }

    #[must_use]
    pub const fn last_transition(&self) -> Option<Instant> {
        self.last_transition
    }

    #[must_use]
    pub const fn last_wake(&self) -> Option<Instant> {
        self.last_wake
    }

    #[must_use]
    pub const fn wake_grace(&self) -> Duration {
        self.wake_grace
    }

    pub const fn set_lid_closed(&mut self, closed: bool) {
        self.lid_closed = closed;
    }

    #[must_use]
    pub const fn is_lid_closed(&self) -> bool {
        self.lid_closed
    }

    pub const fn set_lid_close_action(&mut self, action: LidCloseAction) {
        self.lid_close_action = action;
    }

    #[must_use]
    pub const fn lid_close_action(&self) -> LidCloseAction {
        self.lid_close_action
    }

    #[must_use]
    pub const fn is_logind_lid_authoritative(&self) -> bool {
        self.logind_lid_authoritative
    }

    pub const fn clear_logind_lid_authority(&mut self) {
        self.logind_lid_authoritative = false;
    }

    pub const fn apply_lid_state(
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
                return self.sync_lid_state(closed);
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

    const fn sync_lid_state(&mut self, closed: bool) -> LidStateTransition {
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

    pub fn apply_mode(&mut self, mode: DpmsMode, now: Instant) -> bool {
        let currently_on = self.any_on();
        let target = OutputPowerState::from_powered(mode.resolve(currently_on));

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

    pub const fn record_wake(&mut self, now: Instant, is_locked: bool) {
        self.last_wake = Some(now);
        self.pending_first_wake_key = is_locked;
        if !is_locked {
            self.swallowed_wake_keycode = None;
        }
    }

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

    pub const fn take_swallowed_wake_keycode(&mut self, keycode: u32) -> bool {
        match self.swallowed_wake_keycode {
            Some(swallowed) if swallowed == keycode => {
                self.swallowed_wake_keycode = None;
                true
            }
            _ => false,
        }
    }

    #[must_use]
    pub const fn has_pending_wake_key_swallow(&self) -> bool {
        self.pending_first_wake_key
    }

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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DrmConnectorDpms {
    dpms_property: Option<property::Handle>,
}

impl DrmConnectorDpms {
    #[must_use]
    pub const fn unsupported() -> Self {
        Self {
            dpms_property: None,
        }
    }

    #[must_use]
    pub fn probe(drm: &impl ControlDevice, conn: connector::Handle) -> Self {
        Self {
            dpms_property: find_connector_dpms_property(drm, conn),
        }
    }

    #[must_use]
    pub const fn supported(&self) -> bool {
        self.dpms_property.is_some()
    }

    #[must_use]
    pub const fn property(&self) -> Option<property::Handle> {
        self.dpms_property
    }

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrmLockPowerPolicy {
    pub lock_on_vt_return: bool,
    pub lid_close_action: LidCloseAction,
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

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PartialLockTable {
    lock_on_vt_return: Option<bool>,
    lid_close_action: Option<LidCloseAction>,
}

impl PartialLockTable {
    fn apply_onto(self, policy: &mut DrmLockPowerPolicy) {
        if let Some(lock_on_vt_return) = self.lock_on_vt_return {
            policy.lock_on_vt_return = lock_on_vt_return;
        }
        if let Some(lid_close_action) = self.lid_close_action {
            policy.lid_close_action = lid_close_action;
        }
    }
}

impl DrmLockPowerPolicy {
    #[must_use]
    pub fn default_config_path() -> Option<PathBuf> {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join(SHELL_CONFIG_REL));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| PathBuf::from(home).join(".config").join(SHELL_CONFIG_REL))
    }

    #[must_use]
    pub fn default_config_paths() -> Vec<PathBuf> {
        crate::frame_scheduling::FrameSchedulingConfig::default_config_paths()
    }

    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        let parsed: ShellConfigLockEnvelope = toml::from_str(raw)?;
        let mut policy = Self::default();
        parsed.lock.apply_onto(&mut policy);
        Ok(policy)
    }

    fn apply_layer(&mut self, path: &Path) {
        if !path.is_file() {
            return;
        }
        let raw = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to read config for DRM lock/switch policy; keeping prior layer"
                );
                return;
            }
        };
        match toml::from_str::<ShellConfigLockEnvelope>(&raw) {
            Ok(parsed) => parsed.lock.apply_onto(self),
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to parse [lock] for DRM lock/switch policy; keeping prior layer"
                );
            }
        }
    }

    #[must_use]
    pub fn load_from_path(path: &Path) -> Self {
        let mut policy = Self::default();
        policy.apply_layer(path);
        policy
    }

    #[must_use]
    pub fn load_layered(paths: &[PathBuf]) -> Self {
        let mut policy = Self::default();
        for path in paths {
            policy.apply_layer(path);
        }
        policy
    }

    #[must_use]
    pub fn load_default() -> Self {
        Self::load_layered(&Self::default_config_paths())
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
    fn dual_output_controller() -> DpmsController {
        let mut ctrl = DpmsController::new();
        ctrl.register_output("eDP-1", OutputPowerState::On);
        ctrl.register_output("DP-1", OutputPowerState::On);
        ctrl
    }

    fn assert_all_on(ctrl: &DpmsController) {
        assert_eq!(ctrl.global_state(), OutputPowerState::On);
        assert!(ctrl.any_on());
        assert!(!ctrl.any_off());
    }

    fn assert_no_transition(ctrl: &DpmsController) {
        assert_eq!(ctrl.pending_change(), None);
        assert_eq!(ctrl.last_transition(), None);
    }

    fn assert_all_off(ctrl: &DpmsController) {
        assert_eq!(ctrl.global_state(), OutputPowerState::Off);
        assert!(ctrl.all_off());
        for connector in ["eDP-1", "DP-1"] {
            assert_eq!(ctrl.output_state(connector), OutputPowerState::Off);
        }
    }

    fn drain_pending_power_off(ctrl: &mut DpmsController, t1: Instant) {
        assert_eq!(ctrl.pending_change(), Some(OutputPowerState::Off));
        assert_eq!(ctrl.last_transition(), Some(t1));
        assert_eq!(ctrl.take_pending_change(), Some(OutputPowerState::Off));
        let pending = ctrl.take_pending_output_changes();
        assert_eq!(pending.get("eDP-1"), Some(&OutputPowerState::Off));
        assert_eq!(pending.get("DP-1"), Some(&OutputPowerState::Off));
    }

    fn assert_only_external_on(ctrl: &DpmsController) {
        assert_eq!(ctrl.output_state("eDP-1"), OutputPowerState::Off);
        assert_eq!(ctrl.output_state("DP-1"), OutputPowerState::On);
    }

    fn assert_keyboard_and_pointer_do_not_wake(ctrl: &DpmsController) {
        assert!(!ctrl.should_wake_on_input(InputWakeKind::Keyboard));
        assert!(!ctrl.should_wake_on_input(InputWakeKind::Pointer));
    }

    fn assert_keyboard_targets_external_only(ctrl: &DpmsController) {
        assert!(!ctrl.connector_eligible_for_wake("eDP-1", InputWakeKind::Keyboard));
        assert!(ctrl.connector_eligible_for_wake("DP-1", InputWakeKind::Keyboard));
    }

    fn assert_lid_open_wakes_panel(ctrl: &DpmsController) {
        // Opening the lid wakes the internal panel!
        assert!(ctrl.should_wake_on_input(InputWakeKind::LidOpen));
        assert!(ctrl.connector_eligible_for_wake("eDP-1", InputWakeKind::LidOpen));
    }

    fn assert_first_key_swallowed_once(ctrl: &mut DpmsController, t_wake: Instant) {
        // First wake keystroke at t=0ms (e.g. 'a', evdev 30): swallowed.
        assert!(ctrl.evaluate_wake_key_press(true, true, t_wake, 30));
        assert!(!ctrl.has_pending_wake_key_swallow());
        // Matching key release is also swallowed once.
        let release_swallowed = ctrl.take_swallowed_wake_keycode(30);
        assert!(release_swallowed);
        assert!(!ctrl.take_swallowed_wake_keycode(30));
    }

    fn assert_unsupported_noop(drm: &FakeDrmDevice, conn: connector::Handle) {
        // Unsupported helper is a strict zero-ioctl no-op.
        let unsupported = DrmConnectorDpms::unsupported();
        assert!(!unsupported.supported());
        assert_eq!(unsupported.property(), None);
        let applied = unsupported
            .set_power(drm, conn, OutputPowerState::Off)
            .expect("unsupported no-op");
        assert!(!applied);
        assert!(drm.state.borrow().set_calls.is_empty());
    }

    fn probed_connector(prop: property::Handle) -> DrmConnectorDpms {
        let dpms = DrmConnectorDpms::from_probed_for_test(prop);
        assert!(dpms.supported());
        assert_eq!(dpms.property(), Some(prop));
        dpms
    }

    fn close_via_libinput(ctrl: &mut DpmsController) {
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LibinputFallback, true),
            LidStateTransition::Closed
        );
        assert!(ctrl.is_lid_closed());
    }

    fn check_repeated_open(ctrl: &mut DpmsController) {
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LibinputFallback, false),
            LidStateTransition::Opened
        );
        assert!(!ctrl.is_lid_closed());
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LibinputFallback, false),
            LidStateTransition::Unchanged
        );
    }

    fn sync_open_lid(ctrl: &mut DpmsController) {
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LogindSync, false),
            LidStateTransition::Opened
        );
        assert!(!ctrl.is_lid_closed());
        assert!(ctrl.is_logind_lid_authoritative());
    }

    fn ignore_stale_close(ctrl: &mut DpmsController) {
        // 3. While logind is authoritative, delayed/stale libinput events are ignored completely.
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LibinputFallback, true),
            LidStateTransition::Unchanged
        );
        assert!(!ctrl.is_lid_closed());
    }

    fn check_repeated_logind_close(ctrl: &mut DpmsController) {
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
    }

    fn ignore_stale_open(ctrl: &mut DpmsController) {
        // Stale libinput open toggle while logind says closed is ignored.
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LibinputFallback, false),
            LidStateTransition::Unchanged
        );
        assert!(ctrl.is_lid_closed());
    }

    fn sync_closed_lid(ctrl: &mut DpmsController) {
        // 5. Authoritative sync reporting closed (startup / resume / VT return) returns
        //    `SyncedClosed` rather than `Closed` so clamshell policy reconciles without
        //    re-triggering a suspend loop.
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LogindSync, true),
            LidStateTransition::SyncedClosed
        );
        assert!(ctrl.is_lid_closed());
    }

    fn restore_libinput(ctrl: &mut DpmsController) {
        // 6. Losing logind monitoring cleanly restores libinput fallback while preserving state.
        ctrl.clear_logind_lid_authority();
        assert!(!ctrl.is_logind_lid_authoritative());
        assert!(ctrl.is_lid_closed());
        let transition = ctrl.apply_lid_state(LidStateSource::LibinputFallback, false);
        assert_eq!(transition, LidStateTransition::Opened);
        assert!(!ctrl.is_lid_closed());
    }

    fn assert_startup_clamshell(ctrl: &mut DpmsController) {
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LogindSync, true),
            LidStateTransition::SyncedClosed
        );
        assert!(should_keep_internal_clamshell_off(
            ctrl.is_lid_closed(),
            LidCloseAction::LockAndSuspend,
            has_external_connected_display(ctrl.outputs().keys().map(String::as_str)),
        ));
    }

    fn assert_resume_opened_lid(ctrl: &mut DpmsController) {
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
    }

    fn wake_internal_panel(ctrl: &mut DpmsController, t0: Instant) {
        assert!(ctrl.apply_output_mode("eDP-1", DpmsMode::On, t0 + Duration::from_secs(30)));
        assert_eq!(ctrl.output_state("eDP-1"), OutputPowerState::On);
        assert_eq!(ctrl.output_state("DP-1"), OutputPowerState::On);
    }

    fn assert_keyboard_wakes_internal_panel(ctrl: &DpmsController) {
        assert_eq!(ctrl.output_state("eDP-1"), OutputPowerState::Off);
        assert!(ctrl.should_wake_on_input(InputWakeKind::Keyboard));
        assert!(ctrl.connector_eligible_for_wake("eDP-1", InputWakeKind::Keyboard));
    }

    #[test]
    fn dpms_controller_state_transitions_and_pending_changes() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(10);
        let t2 = t0 + Duration::from_secs(20);
        let t3 = t0 + Duration::from_secs(30);

        let mut ctrl = dual_output_controller();

        assert_all_on(&ctrl);
        assert_no_transition(&ctrl);

        // Redundant `On` is a strict no-op (no KMS commit required).
        assert!(!ctrl.apply_mode(DpmsMode::On, t0));
        assert_no_transition(&ctrl);

        // `Off` transitions every registered connector to Off and queues pending changes.
        assert!(ctrl.apply_mode(DpmsMode::Off, t1));
        assert_all_off(&ctrl);
        drain_pending_power_off(&mut ctrl, t1);

        // Redundant `Off` is a no-op.
        assert!(!ctrl.apply_mode(DpmsMode::Off, t2));

        // `Toggle` from Off wakes all connectors back to On.
        assert!(ctrl.apply_mode(DpmsMode::Toggle, t2));
        assert_all_on(&ctrl);
        assert_eq!(ctrl.last_transition(), Some(t2));
        assert_eq!(ctrl.last_wake(), Some(t2));

        // Per-connector clamshell off powers off ONLY `eDP-1` while keeping `DP-1` on.
        assert!(ctrl.apply_output_mode("eDP-1", DpmsMode::Off, t3));
        assert_only_external_on(&ctrl);
        assert_eq!(ctrl.global_state(), OutputPowerState::On);
        assert_mixed_power(&ctrl);
    }

    fn assert_mixed_power(ctrl: &DpmsController) {
        assert!(ctrl.any_on());
        assert!(ctrl.any_off());
        assert!(!ctrl.all_off());
    }

    #[test]
    fn should_wake_on_input_classifies_wake_and_non_wake_events_and_clamshell() {
        for kind in [
            InputWakeKind::Keyboard,
            InputWakeKind::Pointer,
            InputWakeKind::Touch,
            InputWakeKind::Tablet,
            InputWakeKind::LidOpen,
        ] {
            assert!(should_wake_on_input(kind));
        }
        for kind in [
            InputWakeKind::LidClose,
            InputWakeKind::PowerOffKey,
            InputWakeKind::Other,
        ] {
            assert!(!should_wake_on_input(kind));
        }

        let t0 = Instant::now();
        let mut ctrl = dual_output_controller();

        // When all outputs are On, no wake is needed.
        assert_keyboard_and_pointer_do_not_wake(&ctrl);

        // All outputs Off: key/pointer/lid-open wake; lid-close and power-off never wake.
        assert!(ctrl.apply_mode(DpmsMode::Off, t0));
        for kind in [
            InputWakeKind::Keyboard,
            InputWakeKind::Pointer,
            InputWakeKind::Touch,
            InputWakeKind::Tablet,
            InputWakeKind::LidOpen,
        ] {
            assert!(ctrl.should_wake_on_input(kind));
        }
        assert!(!ctrl.should_wake_on_input(InputWakeKind::LidClose));
        assert!(!ctrl.should_wake_on_input(InputWakeKind::PowerOffKey));

        // Clamshell mode: lid closed, internal eDP-1 Off, external DP-1 On.
        // Typing on an external keyboard must NOT wake the closed internal panel!
        assert!(ctrl.apply_mode(DpmsMode::On, t0));
        ctrl.set_lid_closed(true);
        assert!(ctrl.apply_output_mode("eDP-1", DpmsMode::Off, t0));
        assert_keyboard_and_pointer_do_not_wake(&ctrl);
        assert_keyboard_targets_external_only(&ctrl);
        assert_lid_open_wakes_panel(&ctrl);

        // If external DP-1 ALSO sleeps while lid is closed, keyboard wakes ONLY DP-1.
        assert!(ctrl.apply_output_mode("DP-1", DpmsMode::Off, t0));
        assert!(ctrl.should_wake_on_input(InputWakeKind::Keyboard));
        assert_keyboard_targets_external_only(&ctrl);
    }

    #[test]
    fn wake_keystroke_swallowing_honors_lock_state_printability_and_150ms_grace() {
        let grace = DEFAULT_DPMS_WAKE_GRACE;
        assert_eq!(grace, Duration::from_millis(150));

        // Unlocked, locked within grace, and locked at or beyond the boundary.
        for (locked, printable, elapsed, swallow) in [
            (false, true, 0, false),
            (false, false, 0, false),
            (true, true, 0, true),
            (true, false, 0, true),
            (true, true, 149, true),
            (true, true, 150, false),
            (true, true, 500, false),
            (true, false, 200, true),
        ] {
            assert_eq!(
                should_swallow_wake_key(locked, printable, Duration::from_millis(elapsed), grace),
                swallow,
                "locked={locked}, printable={printable}, elapsed={elapsed}ms"
            );
        }

        // Stateful controller test: swallows first wake key + its matching release, then lets
        // subsequent typing flow cleanly into the password input.
        let t_wake = Instant::now();
        let mut ctrl = DpmsController::new();
        ctrl.record_wake(t_wake, true);
        assert!(ctrl.has_pending_wake_key_swallow());

        assert_first_key_swallowed_once(&mut ctrl, t_wake);
        // Second keystroke immediately afterwards is NOT swallowed (user is typing password).
        assert!(!ctrl.evaluate_wake_key_press(true, true, t_wake + Duration::from_millis(20), 31));

        // Printable character after 150ms grace is NOT swallowed.
        ctrl.record_wake(t_wake, true);
        assert!(!ctrl.evaluate_wake_key_press(true, true, t_wake + Duration::from_millis(160), 30));
        assert!(!ctrl.take_swallowed_wake_keycode(30));
    }

    #[test]
    fn lid_close_policy_handles_clamshell_single_panel_lock_only_and_ignore() {
        for panel in ["eDP-1", "LVDS-1", "DSI-1"] {
            assert!(is_internal_connector(panel));
        }
        for external in ["DP-1", "HDMI-A-1"] {
            assert!(!is_internal_connector(external));
        }

        assert!(!has_external_connected_display(["eDP-1"]));
        assert!(has_external_connected_display(["eDP-1", "DP-1"]));
        assert!(has_external_connected_display(["HDMI-A-1"]));

        for (action, docked, expected) in [
            (
                LidCloseAction::LockAndSuspend,
                false,
                LidCloseOutcome::LockAndSuspend,
            ),
            (
                LidCloseAction::LockAndSuspend,
                true,
                LidCloseOutcome::DisableInternalPanel,
            ),
            (
                LidCloseAction::DisableInternalPanel,
                true,
                LidCloseOutcome::DisableInternalPanel,
            ),
            (
                LidCloseAction::DisableInternalPanel,
                false,
                LidCloseOutcome::LockOnly,
            ),
            (LidCloseAction::LockOnly, false, LidCloseOutcome::LockOnly),
            (LidCloseAction::LockOnly, true, LidCloseOutcome::LockOnly),
            (LidCloseAction::Ignore, false, LidCloseOutcome::Ignore),
            (LidCloseAction::Ignore, true, LidCloseOutcome::Ignore),
        ] {
            assert_eq!(
                evaluate_lid_close_policy(action, docked),
                expected,
                "{action:?}, docked={docked}"
            );
        }
    }

    #[test]
    fn mock_drm_dpms_property_setter_writes_on_and_off_and_propagates_errors() {
        let drm = FakeDrmDevice::new();
        let conn = test_connector();
        let prop = test_dpms_prop();

        assert_unsupported_noop(&drm, conn);

        // Probed helper writes DRM_MODE_DPMS_OFF (3) and DRM_MODE_DPMS_ON (0).
        let dpms = probed_connector(prop);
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
        for code in [116, 142] {
            assert_eq!(
                classify_evdev_key_wake(code, false),
                (InputWakeKind::PowerOffKey, false)
            );
        }
        // A, Ctrl+A, space, enter, left shift.
        for (code, modifier, printable) in [
            (30, false, true),
            (30, true, false),
            (57, false, true),
            (28, false, false),
            (42, false, false),
        ] {
            assert_eq!(
                classify_evdev_key_wake(code, modifier),
                (InputWakeKind::Keyboard, printable),
                "code={code}, modifier={modifier}"
            );
        }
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

        for action in [
            LidCloseAction::LockAndSuspend,
            LidCloseAction::DisableInternalPanel,
            LidCloseAction::LockOnly,
            LidCloseAction::Ignore,
        ] {
            let raw = format!("[lock]\nlid_close_action = \"{}\"\n", action.as_str());
            let parsed = DrmLockPowerPolicy::from_toml_str(&raw).expect("parse lid_close_action");
            assert_eq!(parsed.lid_close_action, action);
        }
    }

    #[test]
    fn lid_state_reconciliation_prefers_authoritative_logind_and_falls_back_to_libinput() {
        let mut ctrl = DpmsController::new();
        assert!(!ctrl.is_lid_closed());
        assert!(!ctrl.is_logind_lid_authoritative());

        // 1. Offline / non-systemd fallback: libinput `Switch::Lid` drives transitions and
        //    deduplicates redundant events so repeated `closed` toggles never re-trigger suspend.
        close_via_libinput(&mut ctrl);
        assert_eq!(
            ctrl.apply_lid_state(LidStateSource::LibinputFallback, true),
            LidStateTransition::Unchanged
        );
        check_repeated_open(&mut ctrl);

        // 2. Stale libinput state (`lid_closed == true` from a missed open toggle): authoritative
        //    logind sync overrides it and emits `Opened` so sleeping internal panels wake!
        close_via_libinput(&mut ctrl);

        sync_open_lid(&mut ctrl);

        ignore_stale_close(&mut ctrl);

        check_repeated_logind_close(&mut ctrl);
        ignore_stale_open(&mut ctrl);

        sync_closed_lid(&mut ctrl);

        restore_libinput(&mut ctrl);
    }

    #[test]
    fn clamshell_policy_integrates_with_logind_resume_resync_and_actions() {
        // Pure clamshell predicate honors `LidCloseAction::Ignore` and external display presence.
        for action in [
            LidCloseAction::LockAndSuspend,
            LidCloseAction::DisableInternalPanel,
            LidCloseAction::LockOnly,
        ] {
            assert!(should_keep_internal_clamshell_off(true, action, true));
        }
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
        let mut ctrl = dual_output_controller();

        // Startup with lid already closed (`LogindSync(true)` -> `SyncedClosed`):
        // clamshell powers off internal `eDP-1` while keeping external `DP-1` active.
        assert_startup_clamshell(&mut ctrl);
        assert!(ctrl.apply_output_mode("eDP-1", DpmsMode::Off, t0));
        assert_only_external_on(&ctrl);
        assert!(!ctrl.connector_eligible_for_wake("eDP-1", InputWakeKind::Keyboard));

        // Simulate suspend -> lid opened while suspended (libinput misses toggle) -> resume
        // re-sync reports `LidClosed = false`:
        // `apply_lid_state(LogindSync, false)` returns `Opened`, clearing clamshell suppression
        // so `eDP-1` is re-enabled!
        assert_resume_opened_lid(&mut ctrl);
        assert_lid_open_wakes_panel(&ctrl);
        assert!(ctrl.connector_eligible_for_wake("eDP-1", InputWakeKind::Keyboard));
        wake_internal_panel(&mut ctrl, t0);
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
        sync_closed_lid(&mut ctrl);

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
        assert_keyboard_wakes_internal_panel(&ctrl);

        // Switching back to a clamshell-enforcing action suppresses non-lid wake on `eDP-1`.
        ctrl.set_lid_close_action(LidCloseAction::LockAndSuspend);
        assert!(!ctrl.should_wake_on_input(InputWakeKind::Keyboard));
        assert!(!ctrl.connector_eligible_for_wake("eDP-1", InputWakeKind::Keyboard));
        assert!(ctrl.connector_eligible_for_wake("eDP-1", InputWakeKind::LidOpen));
    }

    #[test]
    fn drm_lock_power_policy_layers_shell_and_kylver_toml() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let shell_toml = tmp.path().join("shell.toml");
        let kylver_toml = tmp.path().join("kylver.toml");
        let paths = [shell_toml.clone(), kylver_toml.clone()];

        std::fs::write(
            &shell_toml,
            "[lock]\nlock_on_vt_return = true\nlid_close_action = \"lock_and_suspend\"\n",
        )
        .expect("write shell.toml");
        std::fs::write(&kylver_toml, "[lock]\nlid_close_action = \"ignore\"\n")
            .expect("write kylver.toml");

        let policy = DrmLockPowerPolicy::load_layered(&paths);
        assert!(policy.lock_on_vt_return);
        assert_eq!(policy.lid_close_action, LidCloseAction::Ignore);
    }
}
