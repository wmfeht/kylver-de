// SPDX-License-Identifier: MIT

mod actions;
mod clients;
mod harness;

use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use crate::local_box::LocalBox;
use actions::{GlobalShortcutsAction, build_choices};
use harness::{PortalGlobalShortcutsApp, PortalGlobalShortcutsSnap};

pub struct PortalGlobalShortcutsHost;

impl Host for PortalGlobalShortcutsHost {
    type App = LocalBox<PortalGlobalShortcutsApp>;
    type Action = GlobalShortcutsAction;
    type Reply = ();
    type Snap = PortalGlobalShortcutsSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(PortalGlobalShortcutsApp::open)
    }

    fn act(
        &self,
        app: &mut Self::App,
        action: GlobalShortcutsAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| inner.step(action));
        Ok(())
    }

    fn observe(&self, app: &Self::App, _ctx: &HostCtx) -> Option<PortalGlobalShortcutsSnap> {
        Some(app.exec(|inner| inner.snapshot()))
    }
}

pub struct PortalGlobalShortcutsTest;

impl Test for PortalGlobalShortcutsTest {
    type State = ();
    type Action = GlobalShortcutsAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "portal-global-shortcuts".to_owned(),
            description: Some(
                "xx-hotkey-v1, kylver_portal_bridge_manager_v1 v3 hotkey sessions, GlobalShortcuts v2 persistence/ConfigureShortcuts/prompt fail-closed, safe-trigger policy, exclusivity, lone modifier taps, inhibit/lock rules, and security context gating"
                    .to_owned(),
            ),
            max_steps: Some(24),
            bug: None,
            services: None,
            hosts: vec!["global_shortcuts".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("global_shortcuts", PortalGlobalShortcutsHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<GlobalShortcutsAction>> {
        build_choices()
    }

    fn act(&self, w: &mut World<'_, ()>, action: GlobalShortcutsAction) -> Result<(), Failure> {
        w.send("global_shortcuts", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<PortalGlobalShortcutsApp>>("global_shortcuts")
            .exec(|inner| inner.err.clone());
        if let Some((name, msg)) = err {
            return Err(Failure::assert(name, msg));
        }
        Ok(())
    }
}
