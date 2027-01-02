// SPDX-License-Identifier: MIT

mod actions;
mod harness;
mod probes;

use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use actions::{InputCaptureAction, build_choices};
use harness::{PortalInputCaptureApp, PortalInputCaptureSnap};
use kylver_tear_support::LocalBox;

pub struct PortalInputCaptureHost;

impl Host for PortalInputCaptureHost {
    type App = LocalBox<PortalInputCaptureApp>;
    type Action = InputCaptureAction;
    type Reply = ();
    type Snap = PortalInputCaptureSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(PortalInputCaptureApp::open)
    }

    fn act(
        &self,
        app: &mut Self::App,
        action: InputCaptureAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| inner.step(action));
        Ok(())
    }

    fn observe(&self, app: &Self::App, _ctx: &HostCtx) -> Option<PortalInputCaptureSnap> {
        Some(app.exec(|inner| inner.snapshot()))
    }
}

pub struct PortalInputCaptureTest;

impl Test for PortalInputCaptureTest {
    type State = ();
    type Action = InputCaptureAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "portal-input-capture".to_owned(),
            description: Some(
                "Stateful interleaved model for kylver_portal_input_capture_v1, InputCapture v1 D-Bus, reis EIS receiver, barrier validation, half-open sub-pixel crossings, capability gating, modifiers, held input release, output hotplug/resize zone_set invalidation, release chord + custom chord + OSD + IME bypass, VT switch pause, ext-session-lock abort, security-context sandbox gating, wrong-caller/app_id/Sender rejection, and compositor restart fail-safe"
                    .to_owned(),
            ),
            max_steps: Some(48),
            bug: None,
            services: None,
            hosts: vec!["input_capture".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("input_capture", PortalInputCaptureHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<InputCaptureAction>> {
        build_choices()
    }

    fn act(&self, w: &mut World<'_, ()>, action: InputCaptureAction) -> Result<(), Failure> {
        w.send("input_capture", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<PortalInputCaptureApp>>("input_capture")
            .exec(|inner| inner.err.clone());
        if let Some((name, msg)) = err {
            return Err(Failure::assert(name, msg));
        }
        Ok(())
    }
}
