// SPDX-License-Identifier: MIT

mod actions;
mod clients;
mod fixtures;
mod harness;
mod probes;

use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use actions::{WallpaperAction, build_choices};
use harness::{PortalWallpaperApp, PortalWallpaperSnap};
use kylver_tear_support::LocalBox;

pub struct PortalWallpaperHost;

impl Host for PortalWallpaperHost {
    type App = LocalBox<PortalWallpaperApp>;
    type Action = WallpaperAction;
    type Reply = ();
    type Snap = PortalWallpaperSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(PortalWallpaperApp::open)
    }

    fn act(
        &self,
        app: &mut Self::App,
        action: WallpaperAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| inner.step(action));
        Ok(())
    }

    fn observe(&self, app: &Self::App, _ctx: &HostCtx) -> Option<PortalWallpaperSnap> {
        Some(app.exec(|inner| inner.snapshot()))
    }
}

pub struct PortalWallpaperTest;

impl Test for PortalWallpaperTest {
    type State = ();
    type Action = WallpaperAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "portal-wallpaper".to_owned(),
            description: Some(
                "org.freedesktop.impl.portal.Wallpaper URI/file validation, set-on targets, preview/Request.Close lifecycle, temp PNG cleanup, bridge v1/v2, disconnect/global-remove, security context gating, and D-Bus wire semantics"
                    .to_owned(),
            ),
            max_steps: Some(30),
            bug: None,
            services: None,
            hosts: vec!["wallpaper".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("wallpaper", PortalWallpaperHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<WallpaperAction>> {
        build_choices()
    }

    fn act(&self, w: &mut World<'_, ()>, action: WallpaperAction) -> Result<(), Failure> {
        w.send("wallpaper", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<PortalWallpaperApp>>("wallpaper")
            .exec(|inner| inner.err.clone());
        if let Some((name, msg)) = err {
            return Err(Failure::assert(name, msg));
        }
        Ok(())
    }
}
