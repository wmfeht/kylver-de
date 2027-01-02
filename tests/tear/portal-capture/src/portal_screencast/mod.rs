// SPDX-License-Identifier: MIT

mod actions;
mod backends_ops;
mod dmabuf_ops;
mod harness;
mod picker_settings_ops;
mod pool_ops;
mod pw_ops;
mod registry_ops;
mod token_ops;

use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use actions::{PortalAction, build_choices};
use harness::{PortalApp, PortalSnap};
use kylver_tear_support::LocalBox;

pub struct PortalHost;

impl Host for PortalHost {
    type App = LocalBox<PortalApp>;
    type Action = PortalAction;
    type Reply = ();
    type Snap = PortalSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(PortalApp::open)
    }

    fn act(
        &self,
        app: &mut Self::App,
        action: PortalAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| inner.step(action));
        Ok(())
    }

    fn observe(&self, app: &Self::App, _ctx: &HostCtx) -> Option<PortalSnap> {
        Some(app.exec(|inner| inner.snapshot()))
    }
}

pub struct PortalScreencastPipewireTest;

impl Test for PortalScreencastPipewireTest {
    type State = ();
    type Action = PortalAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "portal-screencast-pipewire".to_owned(),
            description: Some(
                "kylver-portal RequestRegistry, SessionRegistry, restore_tokens, pw_stream, dmabuf_pool, global_shortcuts, picker_client, screencast, and settings"
                    .to_owned(),
            ),
            max_steps: Some(30),
            bug: None,
            services: None,
            hosts: vec!["portal".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("portal", PortalHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<PortalAction>> {
        build_choices()
    }

    fn act(&self, w: &mut World<'_, ()>, action: PortalAction) -> Result<(), Failure> {
        w.send("portal", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<PortalApp>>("portal")
            .exec(|inner| inner.err.clone());
        if let Some((name, msg)) = err {
            return Err(Failure::assert(name, msg));
        }
        Ok(())
    }
}
