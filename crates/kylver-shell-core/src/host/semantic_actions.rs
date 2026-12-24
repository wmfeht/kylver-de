// SPDX-License-Identifier: MIT

use std::fmt;

use kylver_protocol::automation::command::Desired;
use kylver_protocol::automation::{Capability, ErrorCode, Status};
use kylver_services::{PipeWireService, PipeWireSnapshot};
use rune::rune_a11y::{Action, ActionData, Role, Toggled};

use crate::panel_runtime::{ControlTarget, VerifiedControl};

use super::audio::{Edit, NOT_DEFAULT_ERROR, UNKNOWN_DEVICE_ERROR};
#[cfg(test)]
use super::panels::guard_panel_call;
use super::service_observation::ObservationBlocker;
#[cfg(test)]
use super::transport::HostTransport;
#[cfg(test)]
use super::{HostRuntime, MountedPanel};

const SESSION_POWER_ACTIONS: &[&str] = &[
    "quit",
    "logout",
    "log-out",
    "log_out",
    "suspend",
    "poweroff",
    "power-off",
    "power_off",
    "shutdown",
    "shut-down",
    "shut_down",
    "reboot",
    "lock",
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SemanticActionError {
    pub code: ErrorCode,
    pub message: String,
}

impl SemanticActionError {
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn from_code(code: ErrorCode) -> Self {
        let message = match code {
            ErrorCode::StaleFrame => "observed frame is no longer current",
            ErrorCode::StaleTarget => "target control changed or is no longer present",
            ErrorCode::ProtectedSurface => "target surface or control is protected",
            ErrorCode::SessionLocked => "session is locked",
            ErrorCode::Disabled => "target control is disabled",
            ErrorCode::InvalidArgument => "invalid action argument or value out of range",
            ErrorCode::Denied => "action is not permitted",
            ErrorCode::Revoked => "automation access is revoked",
            ErrorCode::Blocked => "consent prompt is active",
            ErrorCode::NotFound => "target panel is not mounted",
            ErrorCode::Unsupported => "target control does not support action",
            ErrorCode::Unavailable => "target service is unavailable",
            _ => "semantic action failed",
        };
        Self::new(code, message)
    }
}

impl fmt::Display for SemanticActionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for SemanticActionError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ActionAuthority<'a> {
    pub granted: &'a [Capability],
    pub allowed: bool,
}

impl<'a> ActionAuthority<'a> {
    #[must_use]
    pub fn allows(self, capability: Capability) -> bool {
        self.allowed && self.granted.contains(&capability)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioMuteRequest {
    pub device_id: u32,
    pub muted: bool,
    pub still_default: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioMuteOutcome {
    pub device_id: u32,
    pub muted: bool,
    pub status: Status,
    pub volume_pct: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ControlAction {
    Click,
    Reveal,
    SetChecked(bool),
    SetValue(f64),
    Increment,
    Decrement,
    Select,
}

impl ControlAction {
    pub fn parse(name: &str, value: Option<Desired>) -> Result<Self, SemanticActionError> {
        reject_session_power_action(name)?;
        match (name, value) {
            ("click", None) => Ok(Self::Click),
            ("reveal", None) => Ok(Self::Reveal),
            ("set_checked", Some(Desired::Toggle(checked))) => Ok(Self::SetChecked(checked)),
            ("set_value", Some(Desired::Number(number))) => {
                if !number.is_finite() {
                    return Err(SemanticActionError::new(
                        ErrorCode::InvalidArgument,
                        "numeric value must be finite",
                    ));
                }
                Ok(Self::SetValue(number))
            }
            ("increment", None) => Ok(Self::Increment),
            ("decrement", None) => Ok(Self::Decrement),
            ("select", None) => Ok(Self::Select),
            ("click" | "reveal" | "increment" | "decrement" | "select", Some(_)) => {
                Err(SemanticActionError::new(
                    ErrorCode::InvalidArgument,
                    "action does not accept a value",
                ))
            }
            ("set_checked", _) => Err(SemanticActionError::new(
                ErrorCode::InvalidArgument,
                "set_checked requires a boolean value",
            )),
            ("set_value", _) => Err(SemanticActionError::new(
                ErrorCode::InvalidArgument,
                "set_value requires a finite numeric value",
            )),
            _ => Err(SemanticActionError::new(
                ErrorCode::Unsupported,
                format!("unsupported control action `{name}`"),
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PanelControlRequest {
    pub panel_id: String,
    pub target: ControlTarget,
    pub action: ControlAction,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ControlActionOutcome {
    pub panel_id: String,
    pub node_id: u64,
    pub status: Status,
}

#[must_use]
pub fn is_session_power_action(action: &str) -> bool {
    let normalized = action.trim().to_ascii_lowercase();
    let tail = normalized
        .rsplit_once(['.', ':', '/'])
        .map_or(normalized.as_str(), |(_, part)| part);
    SESSION_POWER_ACTIONS.contains(&tail) || SESSION_POWER_ACTIONS.contains(&normalized.as_str())
}

pub fn reject_session_power_action(action: &str) -> Result<(), SemanticActionError> {
    if is_session_power_action(action) {
        return Err(SemanticActionError::new(
            ErrorCode::Denied,
            format!("session-power action `{action}` is forbidden"),
        ));
    }
    Ok(())
}

#[must_use]
pub fn map_observation_blocker(blocker: ObservationBlocker) -> SemanticActionError {
    let (code, message) = match blocker {
        ObservationBlocker::Locked => (ErrorCode::SessionLocked, "session is locked"),
        ObservationBlocker::ProtectedModal => {
            (ErrorCode::ProtectedSurface, "protected modal is visible")
        }
        ObservationBlocker::PanelConsent => (ErrorCode::Blocked, "consent prompt is active"),
        ObservationBlocker::PanelProtected => {
            (ErrorCode::ProtectedSurface, "protected panel is visible")
        }
        ObservationBlocker::Revoked => (ErrorCode::Revoked, "automation access is revoked"),
    };
    SemanticActionError::new(code, message)
}

pub fn authorize_action(
    blocker: Option<ObservationBlocker>,
    authority: ActionAuthority<'_>,
    required: Capability,
) -> Result<(), SemanticActionError> {
    if let Some(blocker) = blocker {
        return Err(map_observation_blocker(blocker));
    }
    if !authority.allowed {
        return Err(map_observation_blocker(ObservationBlocker::Revoked));
    }
    if !authority.granted.contains(&required) {
        return Err(SemanticActionError::new(
            ErrorCode::Denied,
            "missing required capability",
        ));
    }
    Ok(())
}

#[must_use]
pub fn audio_status(status: &str) -> Status {
    match status {
        "applied" => Status::Applied,
        "unchanged" => Status::Unchanged,
        "accepted" => Status::Accepted,
        _ => Status::Unknown,
    }
}

fn map_audio_error(err: String) -> SemanticActionError {
    let stale = matches!(
        err.as_str(),
        UNKNOWN_DEVICE_ERROR | NOT_DEFAULT_ERROR | "unknown stream"
    );
    let code = if stale {
        ErrorCode::StaleTarget
    } else {
        ErrorCode::Unavailable
    };
    SemanticActionError::new(code, err)
}

fn device_volume_pct(snapshot: &PipeWireSnapshot, device_id: u32) -> Option<u16> {
    snapshot
        .sinks
        .iter()
        .chain(snapshot.sources.iter())
        .find(|device| device.id == device_id)
        .map(|device| device.volume_pct)
}

#[cfg(test)]
fn confirm_offline_mute(snapshot: &PipeWireSnapshot, request: AudioMuteRequest) -> Status {
    let mut probe = snapshot.clone();
    let edit = Edit::for_mute(request.device_id, request.muted, request.still_default);
    if matches!(edit.apply(&mut probe), Ok(false)) {
        Status::Applied
    } else {
        Status::Accepted
    }
}

pub async fn deliver_audio_mute(
    service: &PipeWireService,
    request: AudioMuteRequest,
) -> Result<AudioMuteOutcome, SemanticActionError> {
    let edit = Edit::for_mute(request.device_id, request.muted, request.still_default);
    let raw_status = edit.deliver(service).await.map_err(map_audio_error)?;
    let snapshot = service.snapshot();
    Ok(AudioMuteOutcome {
        device_id: request.device_id,
        muted: request.muted,
        status: audio_status(raw_status),
        volume_pct: device_volume_pct(&snapshot, request.device_id),
    })
}

fn is_checkable(control: &VerifiedControl) -> bool {
    control.toggled.is_some() || matches!(control.role, Role::CheckBox | Role::Switch)
}

fn is_selectable(control: &VerifiedControl) -> bool {
    control.selected.is_some()
        || matches!(
            control.role,
            Role::ListBoxOption
                | Role::Tab
                | Role::RadioButton
                | Role::TreeItem
                | Role::MenuItemRadio
        )
}

fn decide_set_value(
    control: &VerifiedControl,
    value: f64,
) -> Result<Option<(Action, Option<ActionData>)>, ErrorCode> {
    if !value.is_finite() {
        return Err(ErrorCode::InvalidArgument);
    }
    if !control.supports_set_value {
        return Err(ErrorCode::Unsupported);
    }
    if control.min_numeric_value.is_some_and(|min| value < min)
        || control.max_numeric_value.is_some_and(|max| value > max)
    {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(Some((
        Action::SetValue,
        Some(ActionData::NumericValue(value)),
    )))
}

fn decide_step(
    control: &VerifiedControl,
    increment: bool,
) -> Result<Option<(Action, Option<ActionData>)>, ErrorCode> {
    let supported = if increment {
        control.supports_increment
    } else {
        control.supports_decrement
    };
    if !supported {
        return Err(ErrorCode::Unsupported);
    }
    let at_bound = if increment {
        control
            .numeric_value
            .zip(control.max_numeric_value)
            .is_some_and(|(value, max)| value >= max)
    } else {
        control
            .numeric_value
            .zip(control.min_numeric_value)
            .is_some_and(|(value, min)| value <= min)
    };
    if at_bound {
        return Ok(None);
    }
    let action = if increment {
        Action::Increment
    } else {
        Action::Decrement
    };
    Ok(Some((action, None)))
}

pub fn decide_control_action(
    control: &VerifiedControl,
    action: &ControlAction,
) -> Result<Option<(Action, Option<ActionData>)>, ErrorCode> {
    if is_session_power_action(&control.key) {
        return Err(ErrorCode::Denied);
    }
    match *action {
        ControlAction::Click => control
            .supports_click
            .then_some(Some((Action::Click, None)))
            .ok_or(ErrorCode::Unsupported),
        ControlAction::Reveal => Ok(Some((Action::ScrollIntoView, None))),
        ControlAction::SetChecked(desired) => {
            if !is_checkable(control) {
                return Err(ErrorCode::Unsupported);
            }
            let already = match control.toggled {
                Some(Toggled::True) => desired,
                Some(Toggled::False) => !desired,
                _ => false,
            };
            if already {
                return Ok(None);
            }
            control
                .supports_click
                .then_some(Some((Action::Click, None)))
                .ok_or(ErrorCode::Unsupported)
        }
        ControlAction::SetValue(value) => decide_set_value(control, value),
        ControlAction::Increment => decide_step(control, true),
        ControlAction::Decrement => decide_step(control, false),
        ControlAction::Select => {
            if !is_selectable(control) {
                return Err(ErrorCode::Unsupported);
            }
            if control.selected == Some(true) {
                return Ok(None);
            }
            control
                .supports_click
                .then_some(Some((Action::Click, None)))
                .ok_or(ErrorCode::Unsupported)
        }
    }
}

#[cfg(test)]
fn check_panel_target(panel: &MountedPanel, surface_id: u32) -> Result<(), SemanticActionError> {
    if panel.last_visible != Some(true) {
        return Err(SemanticActionError::new(
            ErrorCode::StaleTarget,
            "panel is hidden",
        ));
    }
    if panel.protected {
        return Err(SemanticActionError::new(
            ErrorCode::ProtectedSurface,
            "panel is protected",
        ));
    }
    if panel.wayland.surface_key().protocol_id() != surface_id {
        return Err(SemanticActionError::new(
            ErrorCode::StaleTarget,
            "surface id does not match mounted panel",
        ));
    }
    Ok(())
}

#[cfg(test)]
impl<T: HostTransport> HostRuntime<T> {
    fn action_blocker(&self, allowed: bool) -> Option<ObservationBlocker> {
        self.observation_blocker()
            .or((!allowed).then_some(ObservationBlocker::Revoked))
    }

    pub(super) fn dispatch_audio_set_muted(
        &mut self,
        authority: ActionAuthority<'_>,
        request: AudioMuteRequest,
    ) -> Result<AudioMuteOutcome, SemanticActionError> {
        authorize_action(
            self.action_blocker(authority.allowed),
            authority,
            Capability::AudioSetMuted,
        )?;
        let service = self.hub.pipewire().clone();
        let outcome = if service.is_live() {
            self.deliver_audio_on(&service, request)?
        } else {
            self.apply_offline_audio_mute(&service, request)?
        };
        self.finish_audio_outcome(outcome)
    }

    pub(super) fn dispatch_audio_set_muted_with_service(
        &mut self,
        service: &PipeWireService,
        authority: ActionAuthority<'_>,
        request: AudioMuteRequest,
    ) -> Result<AudioMuteOutcome, SemanticActionError> {
        authorize_action(
            self.action_blocker(authority.allowed),
            authority,
            Capability::AudioSetMuted,
        )?;
        let outcome = self.deliver_audio_on(service, request)?;
        self.finish_audio_outcome(outcome)
    }

    fn deliver_audio_on(
        &self,
        service: &PipeWireService,
        request: AudioMuteRequest,
    ) -> Result<AudioMuteOutcome, SemanticActionError> {
        self.block_on_settings_future("audio-set-muted", deliver_audio_mute(service, request))
            .map_err(|err| SemanticActionError::new(ErrorCode::Timeout, err))?
    }

    fn finish_audio_outcome(
        &self,
        outcome: AudioMuteOutcome,
    ) -> Result<AudioMuteOutcome, SemanticActionError> {
        if outcome.status != Status::Unchanged {
            self.hub.sync_service_snapshots();
        }
        Ok(outcome)
    }

    fn apply_offline_audio_mute(
        &self,
        service: &PipeWireService,
        request: AudioMuteRequest,
    ) -> Result<AudioMuteOutcome, SemanticActionError> {
        let edit = Edit::for_mute(request.device_id, request.muted, request.still_default);
        let mut snapshot = service.snapshot();
        if !edit.apply(&mut snapshot).map_err(map_audio_error)? {
            return Ok(AudioMuteOutcome {
                device_id: request.device_id,
                muted: request.muted,
                status: Status::Unchanged,
                volume_pct: device_volume_pct(&snapshot, request.device_id),
            });
        }
        service.set_snapshot(snapshot);
        let verified = service.snapshot();
        let status = confirm_offline_mute(&verified, request);
        Ok(AudioMuteOutcome {
            device_id: request.device_id,
            muted: request.muted,
            status,
            volume_pct: device_volume_pct(&verified, request.device_id),
        })
    }

    pub(super) fn dispatch_panel_control_action(
        &mut self,
        authority: ActionAuthority<'_>,
        request: &PanelControlRequest,
    ) -> Result<ControlActionOutcome, SemanticActionError> {
        authorize_action(
            self.action_blocker(authority.allowed),
            authority,
            Capability::SemanticAct,
        )?;
        let panel = self.panels.get_mut(&request.panel_id).ok_or_else(|| {
            SemanticActionError::new(ErrorCode::NotFound, "target panel is not mounted")
        })?;
        check_panel_target(panel, request.target.wl_surface_id)?;
        let result = guard_panel_call(&panel.panel_id, "dispatch_verified_control", || {
            panel
                .driver
                .dispatch_verified_control(request.target, &mut |control| {
                    decide_control_action(control, &request.action)
                })
        })
        .unwrap_or(Err(ErrorCode::Internal));
        let dispatched = result.map_err(SemanticActionError::from_code)?;
        Ok(ControlActionOutcome {
            panel_id: request.panel_id.clone(),
            node_id: request.target.node_id,
            status: if dispatched {
                Status::Accepted
            } else {
                Status::Unchanged
            },
        })
    }
}
