// SPDX-License-Identifier: MIT

use kylver_services::{PipeWireSnapshot, ShellSnapshot};
use serde::{Deserialize, Serialize};

use super::panels::guard_panel_call;
use super::{HostRuntime, HostTransport};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationBlocker {
    Locked,
    ProtectedModal,
    PanelConsent,
    PanelProtected,
    Revoked,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ObservationGate {
    pub locked: bool,
    pub protected_modal: bool,
    pub panel_consent: bool,
    pub panel_protected: bool,
    pub allowed: bool,
}

impl ObservationGate {
    #[must_use]
    pub const fn blocker(self) -> Option<ObservationBlocker> {
        if self.locked {
            Some(ObservationBlocker::Locked)
        } else if self.protected_modal {
            Some(ObservationBlocker::ProtectedModal)
        } else if self.panel_consent {
            Some(ObservationBlocker::PanelConsent)
        } else if self.panel_protected {
            Some(ObservationBlocker::PanelProtected)
        } else if !self.allowed {
            Some(ObservationBlocker::Revoked)
        } else {
            None
        }
    }

    #[must_use]
    pub const fn is_allowed(self) -> bool {
        self.blocker().is_none()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioSinkObservation {
    pub sink_ref: String,
    pub id: u32,
    pub volume_pct: u16,
    pub muted: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceObservation {
    pub revision: u64,
    pub audio_revision: u64,
    pub audio_available: bool,
    pub default_sink: Option<AudioSinkObservation>,
    pub blocker: Option<ObservationBlocker>,
}

fn project_default_sink(audio: &PipeWireSnapshot) -> Option<AudioSinkObservation> {
    let sink = audio.default_sink()?;
    Some(AudioSinkObservation {
        sink_ref: format!("sink:{}", sink.id),
        id: sink.id,
        volume_pct: sink.volume_pct,
        muted: sink.muted,
    })
}

#[must_use]
pub fn project_service_observation(
    snapshot: &ShellSnapshot,
    gate: ObservationGate,
) -> Option<ServiceObservation> {
    if !gate.is_allowed() {
        return None;
    }
    Some(ServiceObservation {
        revision: snapshot.revision,
        audio_revision: snapshot.slices.pipewire,
        audio_available: snapshot.pipewire.available,
        default_sink: project_default_sink(&snapshot.pipewire),
        blocker: None,
    })
}

#[must_use]
pub fn project_service_observation_status(
    snapshot: &ShellSnapshot,
    gate: ObservationGate,
) -> ServiceObservation {
    if let Some(blocker) = gate.blocker() {
        return ServiceObservation {
            revision: snapshot.revision,
            audio_revision: snapshot.slices.pipewire,
            audio_available: false,
            default_sink: None,
            blocker: Some(blocker),
        };
    }
    ServiceObservation {
        revision: snapshot.revision,
        audio_revision: snapshot.slices.pipewire,
        audio_available: snapshot.pipewire.available,
        default_sink: project_default_sink(&snapshot.pipewire),
        blocker: None,
    }
}

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn visible_protected_panel(&self) -> bool {
        self.panels.values().any(|panel| {
            panel.last_visible == Some(true)
                && (panel.protected
                    || guard_panel_call(&panel.panel_id, "is_protected", || {
                        panel.driver.is_protected()
                    })
                    .unwrap_or(true))
        })
    }

    pub(super) fn observation_gate(&self, panel_protected: bool, allowed: bool) -> ObservationGate {
        ObservationGate {
            locked: self.idle_daemon.lock_status().locked,
            protected_modal: self.active_modal.is_protected(),
            panel_consent: self.panel_consent.is_some(),
            panel_protected,
            allowed,
        }
    }

    pub(super) fn observation_blocker(&self) -> Option<ObservationBlocker> {
        self.observation_gate(self.visible_protected_panel(), true)
            .blocker()
    }

    pub(super) fn observation_allowed(&self) -> bool {
        self.observation_blocker().is_none()
    }

    #[cfg(test)]
    pub(super) fn observe_service_state(&self, allowed: bool) -> Option<ServiceObservation> {
        let gate = self.observation_gate(self.visible_protected_panel(), allowed);
        let snapshot = self.hub.snapshot();
        project_service_observation(&snapshot, gate)
    }

    #[cfg(test)]
    pub(super) fn service_observation_status(&self, allowed: bool) -> ServiceObservation {
        let gate = self.observation_gate(self.visible_protected_panel(), allowed);
        let snapshot = self.hub.snapshot();
        project_service_observation_status(&snapshot, gate)
    }
}
