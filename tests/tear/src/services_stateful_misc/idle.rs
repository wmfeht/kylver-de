// SPDX-License-Identifier: MIT

use super::{MiscAction, MiscApp};
use kylver_services::idle::{IdleAction, IdleMonitorStatus, IdleStateMachine};
use kylver_services::idle::{IdleMonitorConfig, IdleNotificationKind};
use tear_host::{Choice, Failure};

fn starts_stage(action: &IdleAction) -> bool {
    match action {
        IdleAction::DimBacklight { .. }
        | IdleAction::Lock
        | IdleAction::DpmsOff
        | IdleAction::Suspend => true,
        IdleAction::RestoreBacklight | IdleAction::DpmsOn => false,
    }
}

fn check_timers(machine: &IdleStateMachine, st: &IdleMonitorStatus) -> Result<(), Failure> {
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

pub(super) fn configure(app: &mut MiscApp, enabled: bool, screensaver_secs: u64, lock_secs: u64) {
    let (actions, _) = app.idle_sm.set_config(IdleMonitorConfig {
        enabled,
        screensaver_secs,
        lock_secs,
        ..IdleMonitorConfig::default()
    });
    if actions.iter().any(starts_stage) {
        app.err = Some((
            "idle-config-never-starts-action".to_owned(),
            format!("set_config unexpectedly returned {actions:?}"),
        ));
    }
}

pub(super) fn stay_awake(app: &mut MiscApp, flag: bool) {
    let active = app.idle_sm.status().timers.screensaver;
    let _ = active;
    let _ = app.idle_sm.set_inhibit_state(flag, 0);
}

pub(super) fn active_inhibitors(app: &mut MiscApp, count: u32) {
    let stay = app.idle_sm.status().stay_awake;
    let _ = app.idle_sm.set_inhibit_state(stay, count);
}

pub(super) fn inhibit(app: &mut MiscApp, owner: String, app_name: &str, reason: &str) {
    if let Ok(cookie) = app.inhibit_reg.inhibit(owner.clone(), app_name, reason) {
        if cookie == 0 {
            app.err = Some((
                "inhibit-cookie-nonzero".to_owned(),
                "ScreenSaverInhibitRegistry allocated cookie 0".to_owned(),
            ));
            return;
        }
        if app.cookies.iter().any(|(_, c)| *c == cookie) {
            app.err = Some((
                "inhibit-cookie-unique".to_owned(),
                format!("duplicate live inhibit cookie {cookie}"),
            ));
            return;
        }
        app.cookies.push((owner, cookie));
        let _ = app.idle_sm.set_app_inhibitors(app.inhibit_reg.list());
    }
}

pub(super) fn uninhibit(app: &mut MiscApp, owner: &str) {
    let Some((true_owner, cookie)) = app.cookies.last().cloned() else {
        return;
    };
    let removed = app.inhibit_reg.uninhibit(owner, cookie);
    if owner != true_owner && removed {
        app.err = Some((
            "inhibit-owner-isolation".to_owned(),
            format!("owner {owner:?} uninhibited cookie {cookie} owned by {true_owner:?}"),
        ));
        return;
    }
    if owner == true_owner {
        if !removed {
            app.err = Some((
                "inhibit-owner-can-release".to_owned(),
                format!("owner {owner:?} failed to release own cookie {cookie}"),
            ));
            return;
        }
        app.cookies.pop();
        let _ = app.idle_sm.set_app_inhibitors(app.inhibit_reg.list());
    }
}

pub(super) fn remove_owner(app: &mut MiscApp, owner: &str) {
    let _ = app.inhibit_reg.remove_owner(owner);
    app.cookies.retain(|(o, _)| o != owner);
    let _ = app.idle_sm.set_app_inhibitors(app.inhibit_reg.list());
}

pub(super) fn clear(app: &mut MiscApp) {
    let _ = app.inhibit_reg.clear();
    app.cookies.clear();
    let _ = app.idle_sm.set_app_inhibitors(Vec::new());
}

pub(super) fn notify(app: &mut MiscApp, screensaver: bool, idled: bool) {
    let was_inhibited = app.idle_sm.is_inhibited();
    let kind = if screensaver {
        IdleNotificationKind::Dim
    } else {
        IdleNotificationKind::Lock
    };
    let act = app.idle_sm.handle_notification(kind, idled);
    if was_inhibited && act.iter().any(starts_stage) {
        app.err = Some((
            "idle-inhibit-blocks-actions".to_owned(),
            format!("emitted {act:?} while inhibited"),
        ));
    }
}

pub(super) fn check(app: &MiscApp) -> Result<(), Failure> {
    // IdleStateMachine continuous invariants:
    let st = app.idle_sm.status();
    check_timers(&app.idle_sm, &st)?;
    // 2. If inhibited, screensaver must never be active!
    if app.idle_sm.is_inhibited() && st.screensaver_started {
        return Err(Failure::assert(
            "idle-inhibited-no-screensaver",
            "screensaver_started is true while IdleStateMachine is inhibited".to_owned(),
        ));
    }
    // 3. status().is_inhibited() must agree with IdleStateMachine::is_inhibited()!
    if st.is_inhibited() != app.idle_sm.is_inhibited() {
        return Err(Failure::assert(
            "idle-status-inhibit-agrees",
            format!(
                "status.is_inhibited()={} != sm.is_inhibited()={}",
                st.is_inhibited(),
                app.idle_sm.is_inhibited()
            ),
        ));
    }
    // 4. Inhibitor registry len matches tracked live cookies.
    if app.inhibit_reg.len() != app.cookies.len() {
        return Err(Failure::assert(
            "inhibit-reg-len-matches",
            format!(
                "inhibit_reg.len()={} != tracked cookies {}",
                app.inhibit_reg.len(),
                app.cookies.len()
            ),
        ));
    }
    Ok(())
}

pub(super) fn choices(out: &mut Vec<Choice<MiscAction>>) {
    out.extend([
        Choice::exact(MiscAction::IdleSetConfig {
            enabled: true,
            screensaver_secs: 120,
            lock_secs: 300,
        }),
        Choice::exact(MiscAction::IdleSetConfig {
            enabled: true,
            screensaver_secs: 0,
            lock_secs: 60,
        }),
        Choice::exact(MiscAction::IdleSetConfig {
            enabled: false,
            screensaver_secs: 120,
            lock_secs: 300,
        }),
        Choice::exact(MiscAction::IdleSetStayAwake(true)),
        Choice::exact(MiscAction::IdleSetStayAwake(false)),
        Choice::exact(MiscAction::IdleSetActiveInhibitors(1)),
        Choice::exact(MiscAction::IdleSetActiveInhibitors(0)),
        Choice::exact(MiscAction::IdleInhibitApp {
            owner: ":1.10".to_owned(),
            app: "mpv".to_owned(),
            reason: "Playing video".to_owned(),
        })
        .weight(2),
        Choice::exact(MiscAction::IdleInhibitApp {
            owner: ":1.20".to_owned(),
            app: "firefox".to_owned(),
            reason: "WebRTC call".to_owned(),
        }),
        Choice::exact(MiscAction::IdleUninhibitLast {
            owner: ":1.10".to_owned(),
        }),
        Choice::exact(MiscAction::IdleUninhibitLast {
            owner: ":1.20".to_owned(),
        }),
        Choice::exact(MiscAction::IdleRemoveOwner(":1.10".to_owned())),
        Choice::exact(MiscAction::IdleClearInhibitors),
        Choice::exact(MiscAction::IdleSetLocked(true)),
        Choice::exact(MiscAction::IdleSetLocked(false)),
        Choice::exact(MiscAction::IdleNotify {
            screensaver: true,
            idled: true,
        })
        .weight(2),
        Choice::exact(MiscAction::IdleNotify {
            screensaver: true,
            idled: false,
        }),
        Choice::exact(MiscAction::IdleNotify {
            screensaver: false,
            idled: true,
        })
        .weight(2),
        Choice::exact(MiscAction::IdleNotify {
            screensaver: false,
            idled: false,
        }),
    ]);
}
