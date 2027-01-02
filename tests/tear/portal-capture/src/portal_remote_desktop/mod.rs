// SPDX-License-Identifier: MIT

mod actions;
mod clients;
mod harness;
mod probes;

use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use actions::{RemoteDesktopAction, build_choices};
use harness::{PortalRemoteDesktopApp, PortalRemoteDesktopSnap};
use kylver_tear_support::LocalBox;

pub struct PortalRemoteDesktopHost;

impl Host for PortalRemoteDesktopHost {
    type App = LocalBox<PortalRemoteDesktopApp>;
    type Action = RemoteDesktopAction;
    type Reply = ();
    type Snap = PortalRemoteDesktopSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(PortalRemoteDesktopApp::open)
    }

    fn act(
        &self,
        app: &mut Self::App,
        action: RemoteDesktopAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| inner.step(action));
        Ok(())
    }

    fn observe(&self, app: &Self::App, _ctx: &HostCtx) -> Option<PortalRemoteDesktopSnap> {
        Some(app.exec(|inner| inner.snapshot()))
    }
}

pub struct PortalRemoteDesktopTest;

impl Test for PortalRemoteDesktopTest {
    type State = ();
    type Action = RemoteDesktopAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "portal-remote-desktop".to_owned(),
            description: Some(
                "Stateful interleaved model for zwlr_virtual_pointer_v1, zwp_virtual_keyboard_v1, RemoteDesktop v2, combined ScreenCast sessions, reis EIS receiver, RestoreTokenStore, ext-session-lock suppression/abort, wp_security_context_v1 gating, D-Bus disconnect cleanup, and compositor restart reconnect"
                    .to_owned(),
            ),
            max_steps: Some(45),
            bug: None,
            services: None,
            hosts: vec!["remote_desktop".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("remote_desktop", PortalRemoteDesktopHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<RemoteDesktopAction>> {
        build_choices()
    }

    fn act(&self, w: &mut World<'_, ()>, action: RemoteDesktopAction) -> Result<(), Failure> {
        w.send("remote_desktop", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<PortalRemoteDesktopApp>>("remote_desktop")
            .exec(|inner| inner.err.clone());
        if let Some((name, msg)) = err {
            return Err(Failure::assert(name, msg));
        }
        Ok(())
    }
}
