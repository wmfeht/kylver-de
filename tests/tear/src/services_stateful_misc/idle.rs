use kylver_services::idle::{IdleAction, IdleMonitorStatus, IdleStateMachine};
use tear_host::Failure;

pub(super) fn starts_stage(action: &IdleAction) -> bool {
    match action {
        IdleAction::DimBacklight { .. }
        | IdleAction::Lock
        | IdleAction::DpmsOff
        | IdleAction::Suspend => true,
        IdleAction::RestoreBacklight | IdleAction::DpmsOn => false,
    }
}

pub(super) fn check_timers(
    machine: &IdleStateMachine,
    st: &IdleMonitorStatus,
) -> Result<(), Failure> {
    // Dim and lock can coexist; neither may keep its own timer armed while active.
    if st.screensaver_started != machine.is_dimmed() || st.locked != machine.is_locked() {
        return Err(Failure::assert(
            "idle-stage-status-agrees",
            format!("inconsistent dim or lock status: {st:?}"),
        ));
    }
    if st.screensaver_started && st.timers.screensaver {
        return Err(Failure::assert(
            "idle-dim-timer-disarmed",
            "screensaver timer armed while dimmed".to_owned(),
        ));
    }
    if machine.is_locked() && st.timers.lock {
        return Err(Failure::assert(
            "idle-lock-timer-disarmed",
            "lock timer armed while locked".to_owned(),
        ));
    }
    Ok(())
}
