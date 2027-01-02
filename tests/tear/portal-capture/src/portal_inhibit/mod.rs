// SPDX-License-Identifier: MIT

mod actions;
mod clients;
mod harness;
mod probes;

use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use crate::local_box::LocalBox;
use actions::{InhibitAction, build_choices};
use harness::{PortalInhibitApp, PortalInhibitSnap};

pub struct PortalInhibitHost;

impl Host for PortalInhibitHost {
    type App = LocalBox<PortalInhibitApp>;
    type Action = InhibitAction;
    type Reply = ();
    type Snap = PortalInhibitSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(PortalInhibitApp::open)
    }

    fn act(
        &self,
        app: &mut Self::App,
        action: InhibitAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| inner.step(action));
        Ok(())
    }

    fn observe(&self, app: &Self::App, _ctx: &HostCtx) -> Option<PortalInhibitSnap> {
        Some(app.exec(|inner| inner.snapshot()))
    }
}

pub struct PortalInhibitTest;

impl Test for PortalInhibitTest {
    type State = ();
    type Action = InhibitAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "portal-inhibit".to_owned(),
            description: Some(
                "org.freedesktop.impl.portal.Inhibit, PortalWaylandClient reconnect/resync, kylver_portal_bridge_manager_v1, security context gating, and IdleTracker semantics"
                    .to_owned(),
            ),
            max_steps: Some(30),
            bug: None,
            services: None,
            hosts: vec!["inhibit".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("inhibit", PortalInhibitHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<InhibitAction>> {
        build_choices()
    }

    fn act(&self, w: &mut World<'_, ()>, action: InhibitAction) -> Result<(), Failure> {
        w.send("inhibit", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<PortalInhibitApp>>("inhibit")
            .exec(|inner| inner.err.clone());
        if let Some((name, msg)) = err {
            return Err(Failure::assert(name, msg));
        }
        Ok(())
    }
}
