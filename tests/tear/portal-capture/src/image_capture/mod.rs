// SPDX-License-Identifier: MIT

mod actions;
mod client;
mod harness;

use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use actions::{ImageCaptureAction, build_choices};
use harness::{ImageCaptureApp, ImageCaptureSnap};
use kylver_tear_support::LocalBox;

pub struct ImageCaptureHost;

impl Host for ImageCaptureHost {
    type App = LocalBox<ImageCaptureApp>;
    type Action = ImageCaptureAction;
    type Reply = ();
    type Snap = ImageCaptureSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(ImageCaptureApp::open)
    }

    fn act(
        &self,
        app: &mut Self::App,
        action: ImageCaptureAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| inner.step(action));
        Ok(())
    }

    fn observe(&self, app: &Self::App, _ctx: &HostCtx) -> Option<ImageCaptureSnap> {
        Some(app.exec(|inner| inner.snapshot()))
    }
}

pub struct WaylandImageCaptureTest;

impl Test for WaylandImageCaptureTest {
    type State = ();
    type Action = ImageCaptureAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-image-capture".to_owned(),
            description: Some(
                "Wayland ext_image_copy_capture_v1, capture sources, foreign_toplevel_list_v1, and zwlr_screencopy_v1 over real UnixStream::pair()"
                    .to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["cap".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("cap", ImageCaptureHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<ImageCaptureAction>> {
        build_choices()
    }

    fn act(&self, w: &mut World<'_, ()>, action: ImageCaptureAction) -> Result<(), Failure> {
        w.send("cap", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<ImageCaptureApp>>("cap")
            .exec(|inner| inner.err.clone());
        if let Some((name, msg)) = err {
            return Err(Failure::assert(name, msg));
        }
        Ok(())
    }
}
