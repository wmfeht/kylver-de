// SPDX-License-Identifier: MIT

mod app_peer;
mod checks;
mod dispatch;
mod engine;
mod ext_peer;
mod wlr_peer;

use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use engine::DataControlApp;
use kylver_tear_support::LocalBox;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PayloadKind {
    Clear,
    TextAlpha,
    TextBeta,
    MultiMime,
    EmptyMimeList,
    SensitiveSecret,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActorKind {
    App0,
    App1,
    Ext,
    Wlr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReaderKind {
    FocusedApp,
    ExtMonitor,
    WlrClient,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DataControlAction {
    FocusApp(Option<u8>),
    AppSetClipboard { app: u8, kind: PayloadKind },
    AppSetPrimary { app: u8, kind: PayloadKind },
    ExtSetClipboard { kind: PayloadKind },
    ExtSetPrimary { kind: PayloadKind },
    WlrSetClipboard { kind: PayloadKind },
    WlrSetPrimary { kind: PayloadKind },
    CompositorPublishClipboard { kind: PayloadKind },
    ReceiveClipboard { reader: ReaderKind },
    ReceivePrimary { reader: ReaderKind },
    DestroyOwnerSource { primary: bool },
    DisconnectAndReconnect { actor: ActorKind },
    RapidReplaceBurst,
    CheckBoundedIoDirect,
    ToggleSessionLock,
}

#[derive(Clone, Debug, Serialize)]
pub struct DataControlSnap {
    pub focused_app: Option<u8>,
    pub locked: bool,
    pub cached_bytes: usize,
    pub sensitive: bool,
    pub monitor_has_clip: bool,
    pub monitor_has_primary: bool,
}

pub struct DataControlHost;

impl Host for DataControlHost {
    type App = LocalBox<DataControlApp>;
    type Action = DataControlAction;
    type Reply = ();
    type Snap = DataControlSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(DataControlApp::open)
    }

    fn act(
        &self,
        app: &mut Self::App,
        action: Self::Action,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| inner.step(action));
        Ok(())
    }

    fn observe(&self, app: &Self::App, _ctx: &HostCtx) -> Option<Self::Snap> {
        Some(app.exec(|inner| inner.snapshot()))
    }
}

pub struct DataControlTest;

impl Test for DataControlTest {
    type State = ();
    type Action = DataControlAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-data-control".to_owned(),
            description: Some(
                "Real Wayland clients exercising wl_data_device, primary_selection, ext/wlr data_control, and ClipboardPersistenceStore"
                    .to_owned(),
            ),
            max_steps: Some(32),
            bug: None,
            services: None,
            hosts: vec!["dc".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("dc", DataControlHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<DataControlAction>> {
        let mut out = Vec::new();
        for target in [Some(0), Some(1), None] {
            out.push(Choice::exact(DataControlAction::FocusApp(target)).weight(3));
        }
        let kinds = [
            PayloadKind::TextAlpha,
            PayloadKind::TextBeta,
            PayloadKind::MultiMime,
            PayloadKind::EmptyMimeList,
            PayloadKind::SensitiveSecret,
            PayloadKind::Clear,
        ];
        for kind in kinds {
            for app in [0, 1] {
                out.push(Choice::exact(DataControlAction::AppSetClipboard { app, kind }).weight(2));
                out.push(Choice::exact(DataControlAction::AppSetPrimary {
                    app,
                    kind,
                }));
            }
            out.push(Choice::exact(DataControlAction::ExtSetClipboard { kind }).weight(2));
            out.push(Choice::exact(DataControlAction::ExtSetPrimary { kind }));
            out.push(Choice::exact(DataControlAction::WlrSetClipboard { kind }).weight(2));
            out.push(Choice::exact(DataControlAction::WlrSetPrimary { kind }));
            out.push(Choice::exact(
                DataControlAction::CompositorPublishClipboard { kind },
            ));
        }
        for reader in [
            ReaderKind::FocusedApp,
            ReaderKind::ExtMonitor,
            ReaderKind::WlrClient,
        ] {
            out.push(Choice::exact(DataControlAction::ReceiveClipboard { reader }).weight(4));
            out.push(Choice::exact(DataControlAction::ReceivePrimary { reader }).weight(2));
        }
        out.push(Choice::exact(DataControlAction::DestroyOwnerSource { primary: false }).weight(2));
        out.push(Choice::exact(DataControlAction::DestroyOwnerSource { primary: true }).weight(2));
        for actor in [
            ActorKind::App0,
            ActorKind::App1,
            ActorKind::Ext,
            ActorKind::Wlr,
        ] {
            out.push(Choice::exact(DataControlAction::DisconnectAndReconnect { actor }).weight(3));
        }
        out.push(Choice::exact(DataControlAction::RapidReplaceBurst).weight(3));
        out.push(Choice::exact(DataControlAction::CheckBoundedIoDirect).weight(2));
        out.push(Choice::exact(DataControlAction::ToggleSessionLock).weight(2));
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: DataControlAction) -> Result<(), Failure> {
        w.send("dc", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<DataControlApp>>("dc")
            .exec(|inner| inner.err.clone());
        if let Some(failure) = err {
            return Err(failure);
        }
        Ok(())
    }
}
