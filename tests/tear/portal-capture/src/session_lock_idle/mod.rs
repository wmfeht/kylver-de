// SPDX-License-Identifier: MIT

mod actions;
mod clients;
mod harness;

use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use actions::{SessionLockIdleAction, build_choices};
use harness::{SessionLockIdleApp, SessionLockIdleSnap};
use kylver_tear_support::LocalBox;

pub struct SessionLockIdleHost;

impl Host for SessionLockIdleHost {
    type App = LocalBox<SessionLockIdleApp>;
    type Action = SessionLockIdleAction;
    type Reply = ();
    type Snap = SessionLockIdleSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(SessionLockIdleApp::open)
    }

    fn act(
        &self,
        app: &mut Self::App,
        action: SessionLockIdleAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| inner.step(action));
        Ok(())
    }

    fn observe(&self, app: &Self::App, _ctx: &HostCtx) -> Option<SessionLockIdleSnap> {
        Some(app.exec(|inner| inner.snapshot()))
    }
}

pub struct WaylandSessionLockIdleTest;

impl Test for WaylandSessionLockIdleTest {
    type State = ();
    type Action = SessionLockIdleAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-session-lock-idle".to_owned(),
            description: Some(
                "Wayland ext_session_lock_v1, ext_idle_notify_v1, zwp_idle_inhibit_manager_v1, DPMS, logind, and LockerSupervisor"
                    .to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["lock".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("lock", SessionLockIdleHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<SessionLockIdleAction>> {
        build_choices()
    }

    fn act(&self, w: &mut World<'_, ()>, action: SessionLockIdleAction) -> Result<(), Failure> {
        w.send("lock", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<SessionLockIdleApp>>("lock")
            .exec(|inner| inner.err.clone());
        if let Some((name, msg)) = err {
            return Err(Failure::assert(name, msg));
        }
        Ok(())
    }
}
