// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct GpuLifecyclePolicy {
    pub(super) is_primary: bool,
    pub(super) allow_dormant_secondary: bool,
    pub(super) dormant_teardown_delay: Duration,
}

impl GpuLifecyclePolicy {
    pub(super) const fn can_enter_dormant(self) -> bool {
        !self.is_primary && self.allow_dormant_secondary
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GpuLifecyclePhase {
    Dormant {
        last_disconnected_at: Option<Instant>,
        suppressed_non_desktop_count: Option<usize>,
    },
    Active {
        connected_outputs: usize,
        empty_since: Option<Instant>,
        debounce_armed: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct GpuLifecycleState {
    pub(super) policy: GpuLifecyclePolicy,
    pub(super) phase: GpuLifecyclePhase,
}

#[cfg(test)]
impl GpuLifecycleState {
    pub(super) const fn dormant(policy: GpuLifecyclePolicy) -> Self {
        Self {
            policy,
            phase: GpuLifecyclePhase::Dormant {
                last_disconnected_at: None,
                suppressed_non_desktop_count: None,
            },
        }
    }

    pub(super) const fn active(policy: GpuLifecyclePolicy, connected_outputs: usize) -> Self {
        Self {
            policy,
            phase: GpuLifecyclePhase::Active {
                connected_outputs,
                empty_since: None,
                debounce_armed: false,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DesktopConnectorProbe {
    pub(super) desktop_connector_count: usize,
    pub(super) non_desktop_only: bool,
    pub(super) sysfs_connected_count: usize,
    pub(super) now: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GpuEvent {
    UdevAdded {
        sysfs_connected_count: usize,
        session_active: bool,
    },
    UdevChanged {
        sysfs_connected_count: usize,
        session_active: bool,
    },
    SessionActivated {
        sysfs_connected_count: usize,
    },
    ProbeDesktopConnectors(DesktopConnectorProbe),
    OutputsReconciled {
        connected_outputs: usize,
        now: Instant,
    },
    DebounceExpired {
        now: Instant,
    },
    UdevRemoved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GpuEffect {
    OpenAndProbe,
    CloseBackToDormant {
        disconnected_at: Instant,
        suppressed_non_desktop_count: Option<usize>,
    },
    ReconcileOutputs {
        force_probe: bool,
    },
    ArmDebounceTimer {
        delay: Duration,
    },
    CancelDebounceTimer,
    TeardownToDormant {
        disconnected_at: Instant,
    },
    RemoveGpu,
}

pub(super) fn reduce(
    state: GpuLifecycleState,
    event: GpuEvent,
) -> (GpuLifecycleState, Vec<GpuEffect>) {
    match event {
        GpuEvent::UdevAdded {
            sysfs_connected_count,
            session_active,
        } => reduce_udev_added(state, sysfs_connected_count, session_active),
        GpuEvent::UdevChanged {
            sysfs_connected_count,
            session_active,
        } => reduce_udev_changed(state, sysfs_connected_count, session_active),
        GpuEvent::SessionActivated {
            sysfs_connected_count,
        } => reduce_session_activated(state, sysfs_connected_count),
        GpuEvent::ProbeDesktopConnectors(probe) => reduce_probe_desktop_connectors(state, probe),
        GpuEvent::OutputsReconciled {
            connected_outputs,
            now,
        } => reduce_outputs_reconciled(state, connected_outputs, now),
        GpuEvent::DebounceExpired { now } => reduce_debounce_expired(state, now),
        GpuEvent::UdevRemoved => reduce_udev_removed(state),
    }
}

fn wake_or_reconcile(
    state: GpuLifecycleState,
    sysfs_connected_count: usize,
    open_when_dormant_and_empty: bool,
) -> (GpuLifecycleState, Vec<GpuEffect>) {
    match state.phase {
        GpuLifecyclePhase::Dormant {
            last_disconnected_at,
            ..
        } => {
            let next = GpuLifecycleState {
                phase: GpuLifecyclePhase::Dormant {
                    last_disconnected_at,
                    suppressed_non_desktop_count: None,
                },
                ..state
            };
            let should_open = sysfs_connected_count > 0 || open_when_dormant_and_empty;
            let effects = if should_open {
                vec![GpuEffect::OpenAndProbe]
            } else {
                Vec::new()
            };
            (next, effects)
        }
        GpuLifecyclePhase::Active { .. } => (
            state,
            vec![GpuEffect::ReconcileOutputs { force_probe: true }],
        ),
    }
}

fn reduce_udev_added(
    state: GpuLifecycleState,
    sysfs_connected_count: usize,
    session_active: bool,
) -> (GpuLifecycleState, Vec<GpuEffect>) {
    if !session_active {
        return (state, Vec::new());
    }
    wake_or_reconcile(
        state,
        sysfs_connected_count,
        !state.policy.can_enter_dormant(),
    )
}

fn reduce_udev_changed(
    state: GpuLifecycleState,
    sysfs_connected_count: usize,
    session_active: bool,
) -> (GpuLifecycleState, Vec<GpuEffect>) {
    match state.phase {
        // Wake-loop guard: closing a secondary card can emit a trailing change uevent; never
        // reopen `/dev/dri/cardX` when sysfs reports zero connected connectors or the exact
        // same count already probed as non-desktop HMD-only.
        GpuLifecyclePhase::Dormant {
            last_disconnected_at,
            suppressed_non_desktop_count,
        } => {
            if sysfs_connected_count == 0 {
                let next = GpuLifecycleState {
                    phase: GpuLifecyclePhase::Dormant {
                        last_disconnected_at,
                        suppressed_non_desktop_count: None,
                    },
                    ..state
                };
                return (next, Vec::new());
            }
            if suppressed_non_desktop_count == Some(sysfs_connected_count) {
                return (state, Vec::new());
            }
            if !session_active {
                return (state, Vec::new());
            }
            let next = GpuLifecycleState {
                phase: GpuLifecyclePhase::Dormant {
                    last_disconnected_at,
                    suppressed_non_desktop_count: None,
                },
                ..state
            };
            (next, vec![GpuEffect::OpenAndProbe])
        }
        GpuLifecyclePhase::Active { .. } => {
            if session_active {
                (
                    state,
                    vec![GpuEffect::ReconcileOutputs { force_probe: true }],
                )
            } else {
                (state, Vec::new())
            }
        }
    }
}

fn reduce_session_activated(
    state: GpuLifecycleState,
    sysfs_connected_count: usize,
) -> (GpuLifecycleState, Vec<GpuEffect>) {
    wake_or_reconcile(state, sysfs_connected_count, false)
}

const fn should_drop_back_to_dormant(
    policy: GpuLifecyclePolicy,
    desktop_connector_count: usize,
    non_desktop_only: bool,
) -> bool {
    policy.can_enter_dormant() && (non_desktop_only || desktop_connector_count == 0)
}

fn reduce_probe_desktop_connectors(
    state: GpuLifecycleState,
    probe: DesktopConnectorProbe,
) -> (GpuLifecycleState, Vec<GpuEffect>) {
    if should_drop_back_to_dormant(
        state.policy,
        probe.desktop_connector_count,
        probe.non_desktop_only,
    ) {
        let suppressed_non_desktop_count = (probe.non_desktop_only
            && probe.sysfs_connected_count > 0)
            .then_some(probe.sysfs_connected_count);
        let next = GpuLifecycleState {
            phase: GpuLifecyclePhase::Dormant {
                last_disconnected_at: Some(probe.now),
                suppressed_non_desktop_count,
            },
            ..state
        };
        return (
            next,
            vec![GpuEffect::CloseBackToDormant {
                disconnected_at: probe.now,
                suppressed_non_desktop_count,
            }],
        );
    }

    let next = GpuLifecycleState {
        phase: GpuLifecyclePhase::Active {
            connected_outputs: probe.desktop_connector_count,
            empty_since: None,
            debounce_armed: false,
        },
        ..state
    };
    (
        next,
        vec![GpuEffect::ReconcileOutputs { force_probe: true }],
    )
}

fn reduce_outputs_reconciled(
    state: GpuLifecycleState,
    connected_outputs: usize,
    now: Instant,
) -> (GpuLifecycleState, Vec<GpuEffect>) {
    let GpuLifecyclePhase::Active {
        empty_since,
        debounce_armed,
        ..
    } = state.phase
    else {
        return (state, Vec::new());
    };

    if connected_outputs > 0 {
        let effects = if debounce_armed {
            vec![GpuEffect::CancelDebounceTimer]
        } else {
            Vec::new()
        };
        let next = GpuLifecycleState {
            phase: GpuLifecyclePhase::Active {
                connected_outputs,
                empty_since: None,
                debounce_armed: false,
            },
            ..state
        };
        return (next, effects);
    }

    if !state.policy.can_enter_dormant() {
        let next = GpuLifecycleState {
            phase: GpuLifecyclePhase::Active {
                connected_outputs: 0,
                empty_since: None,
                debounce_armed: false,
            },
            ..state
        };
        return (next, Vec::new());
    }

    let next_empty_since = empty_since.or(Some(now));
    let effects = if debounce_armed {
        Vec::new()
    } else {
        vec![GpuEffect::ArmDebounceTimer {
            delay: state.policy.dormant_teardown_delay,
        }]
    };
    let next = GpuLifecycleState {
        phase: GpuLifecyclePhase::Active {
            connected_outputs: 0,
            empty_since: next_empty_since,
            debounce_armed: true,
        },
        ..state
    };
    (next, effects)
}

const fn should_cancel_debounce_expiry(
    policy: GpuLifecyclePolicy,
    connected_outputs: usize,
    debounce_armed: bool,
) -> bool {
    !debounce_armed || connected_outputs > 0 || !policy.can_enter_dormant()
}

fn reduce_debounce_expired(
    state: GpuLifecycleState,
    now: Instant,
) -> (GpuLifecycleState, Vec<GpuEffect>) {
    let GpuLifecyclePhase::Active {
        connected_outputs,
        empty_since,
        debounce_armed,
    } = state.phase
    else {
        return (state, Vec::new());
    };
    if should_cancel_debounce_expiry(state.policy, connected_outputs, debounce_armed) {
        let next = GpuLifecycleState {
            phase: GpuLifecyclePhase::Active {
                connected_outputs,
                empty_since: if connected_outputs > 0 {
                    None
                } else {
                    empty_since
                },
                debounce_armed: false,
            },
            ..state
        };
        return (next, Vec::new());
    }

    let Some(since) = empty_since else {
        return (
            GpuLifecycleState {
                phase: GpuLifecyclePhase::Active {
                    connected_outputs: 0,
                    empty_since: None,
                    debounce_armed: false,
                },
                ..state
            },
            Vec::new(),
        );
    };

    let elapsed = now.saturating_duration_since(since);
    if elapsed < state.policy.dormant_teardown_delay {
        let remaining = state.policy.dormant_teardown_delay.saturating_sub(elapsed);
        return (
            state,
            vec![GpuEffect::ArmDebounceTimer { delay: remaining }],
        );
    }

    let next = GpuLifecycleState {
        phase: GpuLifecyclePhase::Dormant {
            last_disconnected_at: Some(now),
            suppressed_non_desktop_count: None,
        },
        ..state
    };
    (
        next,
        vec![GpuEffect::TeardownToDormant {
            disconnected_at: now,
        }],
    )
}

fn reduce_udev_removed(state: GpuLifecycleState) -> (GpuLifecycleState, Vec<GpuEffect>) {
    if state.policy.is_primary {
        (state, Vec::new())
    } else {
        (state, vec![GpuEffect::RemoveGpu])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secondary_policy(delay_ms: u64) -> GpuLifecyclePolicy {
        GpuLifecyclePolicy {
            is_primary: false,
            allow_dormant_secondary: true,
            dormant_teardown_delay: Duration::from_millis(delay_ms),
        }
    }

    #[test]
    fn dormant_to_active_on_hotplug_with_connected_outputs() {
        let state = GpuLifecycleState::dormant(secondary_policy(5000));
        let (state, effects) = reduce(
            state,
            GpuEvent::UdevChanged {
                sysfs_connected_count: 1,
                session_active: true,
            },
        );
        assert_eq!(effects, vec![GpuEffect::OpenAndProbe]);

        let now = Instant::now();
        let (state, effects) = reduce(
            state,
            GpuEvent::ProbeDesktopConnectors(DesktopConnectorProbe {
                desktop_connector_count: 1,
                non_desktop_only: false,
                sysfs_connected_count: 1,
                now,
            }),
        );
        assert_eq!(
            effects,
            vec![GpuEffect::ReconcileOutputs { force_probe: true }]
        );
        assert_eq!(
            state.phase,
            GpuLifecyclePhase::Active {
                connected_outputs: 1,
                empty_since: None,
                debounce_armed: false,
            }
        );
    }

    #[test]
    fn udev_changed_wake_loop_guard_ignores_zero_connected_sysfs() {
        let state = GpuLifecycleState::dormant(secondary_policy(5000));
        let (next, effects) = reduce(
            state,
            GpuEvent::UdevChanged {
                sysfs_connected_count: 0,
                session_active: true,
            },
        );
        assert_eq!(next, state);
        assert!(effects.is_empty());

        let (next_added, added_effects) = reduce(
            state,
            GpuEvent::UdevAdded {
                sysfs_connected_count: 0,
                session_active: true,
            },
        );
        assert_eq!(next_added, state);
        assert!(added_effects.is_empty());
    }

    #[test]
    fn udev_added_while_session_paused_defers_open() {
        let dormant = GpuLifecycleState::dormant(secondary_policy(5000));
        let (next, effects) = reduce(
            dormant,
            GpuEvent::UdevAdded {
                sysfs_connected_count: 1,
                session_active: false,
            },
        );
        assert_eq!(next, dormant);
        assert!(effects.is_empty());

        let always_open_policy = GpuLifecyclePolicy {
            is_primary: false,
            allow_dormant_secondary: false,
            dormant_teardown_delay: Duration::from_millis(5000),
        };
        let always_open_dormant = GpuLifecycleState::dormant(always_open_policy);
        let (next_always_open, always_open_effects) = reduce(
            always_open_dormant,
            GpuEvent::UdevAdded {
                sysfs_connected_count: 0,
                session_active: false,
            },
        );
        assert_eq!(next_always_open, always_open_dormant);
        assert!(always_open_effects.is_empty());
    }

    fn hmd_suppressed_dormant_state(now: Instant) -> GpuLifecycleState {
        let state = GpuLifecycleState::dormant(secondary_policy(5000));
        let (next, effects) = reduce(
            state,
            GpuEvent::ProbeDesktopConnectors(DesktopConnectorProbe {
                desktop_connector_count: 0,
                non_desktop_only: true,
                sysfs_connected_count: 1,
                now,
            }),
        );
        assert_eq!(
            effects,
            vec![GpuEffect::CloseBackToDormant {
                disconnected_at: now,
                suppressed_non_desktop_count: Some(1),
            }]
        );
        next
    }

    #[test]
    fn non_desktop_hmd_only_drops_back_and_suppresses_trailing_change() {
        let now = Instant::now();
        let suppressed = hmd_suppressed_dormant_state(now);
        assert_eq!(
            suppressed.phase,
            GpuLifecyclePhase::Dormant {
                last_disconnected_at: Some(now),
                suppressed_non_desktop_count: Some(1),
            }
        );

        let (trailing, trailing_effects) = reduce(
            suppressed,
            GpuEvent::UdevChanged {
                sysfs_connected_count: 1,
                session_active: true,
            },
        );
        assert_eq!(trailing, suppressed);
        assert!(trailing_effects.is_empty());
    }

    #[test]
    fn non_desktop_hmd_suppression_clears_on_count_change_or_activate() {
        let now = Instant::now();
        let suppressed = hmd_suppressed_dormant_state(now);
        let cleared_phase = GpuLifecyclePhase::Dormant {
            last_disconnected_at: Some(now),
            suppressed_non_desktop_count: None,
        };

        let (added_monitor, added_effects) = reduce(
            suppressed,
            GpuEvent::UdevChanged {
                sysfs_connected_count: 2,
                session_active: true,
            },
        );
        assert_eq!(
            (added_monitor.phase, added_effects),
            (cleared_phase, vec![GpuEffect::OpenAndProbe])
        );

        let (unplugged, unplugged_effects) = reduce(
            suppressed,
            GpuEvent::UdevChanged {
                sysfs_connected_count: 0,
                session_active: true,
            },
        );
        assert_eq!(
            (unplugged.phase, unplugged_effects),
            (cleared_phase, vec![])
        );

        let (activated, activated_effects) = reduce(
            suppressed,
            GpuEvent::SessionActivated {
                sysfs_connected_count: 1,
            },
        );
        assert_eq!(
            (activated.phase, activated_effects),
            (cleared_phase, vec![GpuEffect::OpenAndProbe])
        );
    }

    #[test]
    fn empty_since_debounce_arms_and_tears_down_on_expiry() {
        let t0 = Instant::now();
        let state = GpuLifecycleState::active(secondary_policy(5000), 1);
        let (state, effects) = reduce(
            state,
            GpuEvent::OutputsReconciled {
                connected_outputs: 0,
                now: t0,
            },
        );
        assert_eq!(
            effects,
            vec![GpuEffect::ArmDebounceTimer {
                delay: Duration::from_millis(5000)
            }]
        );
        assert_eq!(
            state.phase,
            GpuLifecyclePhase::Active {
                connected_outputs: 0,
                empty_since: Some(t0),
                debounce_armed: true,
            }
        );

        let (state, dup_effects) = reduce(
            state,
            GpuEvent::OutputsReconciled {
                connected_outputs: 0,
                now: t0 + Duration::from_secs(1),
            },
        );
        assert!(dup_effects.is_empty());

        let t_early = t0 + Duration::from_millis(2000);
        let (state, early_effects) = reduce(state, GpuEvent::DebounceExpired { now: t_early });
        assert_eq!(
            early_effects,
            vec![GpuEffect::ArmDebounceTimer {
                delay: Duration::from_millis(3000)
            }]
        );

        let t_due = t0 + Duration::from_millis(5000);
        let (state, final_effects) = reduce(state, GpuEvent::DebounceExpired { now: t_due });
        assert_eq!(
            final_effects,
            vec![GpuEffect::TeardownToDormant {
                disconnected_at: t_due
            }]
        );
        assert_eq!(
            state.phase,
            GpuLifecyclePhase::Dormant {
                last_disconnected_at: Some(t_due),
                suppressed_non_desktop_count: None,
            }
        );
    }

    #[test]
    fn reconnect_during_debounce_cancels_timer_and_prevents_teardown() {
        let t0 = Instant::now();
        let state = GpuLifecycleState::active(secondary_policy(5000), 1);
        let (state, _) = reduce(
            state,
            GpuEvent::OutputsReconciled {
                connected_outputs: 0,
                now: t0,
            },
        );
        let (state, effects) = reduce(
            state,
            GpuEvent::OutputsReconciled {
                connected_outputs: 1,
                now: t0 + Duration::from_millis(1200),
            },
        );
        assert_eq!(effects, vec![GpuEffect::CancelDebounceTimer]);
        assert_eq!(
            state.phase,
            GpuLifecyclePhase::Active {
                connected_outputs: 1,
                empty_since: None,
                debounce_armed: false,
            }
        );

        let (state, after_expiry) = reduce(
            state,
            GpuEvent::DebounceExpired {
                now: t0 + Duration::from_millis(6000),
            },
        );
        assert!(after_expiry.is_empty());
        assert!(matches!(state.phase, GpuLifecyclePhase::Active { .. }));
    }

    #[test]
    fn udev_removed_removes_secondary_and_ignores_primary() {
        let secondary = GpuLifecycleState::active(secondary_policy(5000), 1);
        assert_eq!(
            reduce(secondary, GpuEvent::UdevRemoved).1,
            vec![GpuEffect::RemoveGpu]
        );
        let dormant_secondary = GpuLifecycleState::dormant(secondary_policy(5000));
        assert_eq!(
            reduce(dormant_secondary, GpuEvent::UdevRemoved).1,
            vec![GpuEffect::RemoveGpu]
        );

        let primary = GpuLifecycleState::active(
            GpuLifecyclePolicy {
                is_primary: true,
                allow_dormant_secondary: true,
                dormant_teardown_delay: Duration::from_millis(5000),
            },
            1,
        );
        assert!(reduce(primary, GpuEvent::UdevRemoved).1.is_empty());
    }

    #[test]
    fn session_activated_wakes_dormant_with_displays_and_reprobes_active_secondary() {
        let dormant = GpuLifecycleState::dormant(secondary_policy(5000));
        assert!(
            reduce(
                dormant,
                GpuEvent::SessionActivated {
                    sysfs_connected_count: 0
                }
            )
            .1
            .is_empty()
        );
        assert_eq!(
            reduce(
                dormant,
                GpuEvent::SessionActivated {
                    sysfs_connected_count: 2
                }
            )
            .1,
            vec![GpuEffect::OpenAndProbe]
        );

        let active = GpuLifecycleState::active(secondary_policy(5000), 1);
        assert_eq!(
            reduce(
                active,
                GpuEvent::SessionActivated {
                    sysfs_connected_count: 1
                }
            )
            .1,
            vec![GpuEffect::ReconcileOutputs { force_probe: true }]
        );
    }
}
