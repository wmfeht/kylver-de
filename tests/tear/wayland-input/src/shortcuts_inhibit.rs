// SPDX-License-Identifier: MIT

mod clients;
mod engine;
mod probes;

use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use engine::ShortcutsInhibitApp;
use kylver_tear_support::LocalBox;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChordChoice {
    DefaultSuperEsc,
    CtrlAltEsc,
    CtrlEscDiskReload,
    ModEscAlias,
    InvalidEmpty,
    InvalidBareEscape,
    InvalidShiftOnly,
    InvalidMultiKey,
    CtrlAltDelAlias,
    SuperPgDnAlias,
    SuperPgUpAlias,
    SuperInsAlias,
    InvalidUnknownKeysym,
    InvalidModifierShift,
    InvalidModifierLock,
    InvalidModifierLevel5,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ShortcutsInhibitAction {
    FocusApp(Option<u8>),
    CreateInhibitor { app: u8 },
    DestroyInhibitor { app: u8 },
    RecreateInhibitor { app: u8 },
    UnmapSurface { app: u8 },
    RemapSurface { app: u8 },
    DestroySurface { app: u8 },
    DisconnectAndReconnect { app: u8 },
    PressSuperO,
    PressSuper2,
    PressAltTab,
    PressSuperEscape,
    PressActiveReleaseChordWithRepeat,
    PressVtSwitchF2,
    SetReleaseChord { kind: ChordChoice },
    ToggleOverview,
    ExtLock,
    ExtUnlock,
    CompositorLock,
    AdminUnlock,
    ImeConnectAndGrab,
    ImeReleaseAndDisconnect,
    VkbSuperO,
    ProbeAlreadyInhibitedError,
    ProbeManagerDestroyKeepsInhibitor,
    ProbeLayerShellCannotInhibit,
    ProbeDoubleBoundSeat,
    ProbeReleaseChordSnapshotAndAliases,
    ProbeSurfaceGoneCleanup,
    TeardownAndVerifyClean,
}

#[derive(Clone, Debug, Serialize)]
pub struct ShortcutsInhibitSnap {
    pub focused_app: Option<u8>,
    pub overview_active: bool,
    pub locked: bool,
    pub ime_grab: bool,
    pub app0_inhibited: bool,
    pub app0_active: bool,
    pub app0_released: bool,
    pub app1_inhibited: bool,
    pub app1_active: bool,
    pub app1_released: bool,
    pub chord: String,
}

pub struct ShortcutsInhibitHost;

impl Host for ShortcutsInhibitHost {
    type App = LocalBox<ShortcutsInhibitApp>;
    type Action = ShortcutsInhibitAction;
    type Reply = ();
    type Snap = ShortcutsInhibitSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(ShortcutsInhibitApp::open)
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

pub struct ShortcutsInhibitTest;

impl Test for ShortcutsInhibitTest {
    type State = ();
    type Action = ShortcutsInhibitAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-shortcuts-inhibit".to_owned(),
            description: Some(
                "Real Wayland wire clients exercising keyboard-shortcuts-inhibit-v1 lifecycle, release chord breakout, config reload, Overview, ext-session-lock, VT switch, IME grab, and virtual keyboard"
                    .to_owned(),
            ),
            max_steps: Some(40),
            bug: None,
            services: None,
            hosts: vec!["inhibit".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("inhibit", ShortcutsInhibitHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<ShortcutsInhibitAction>> {
        let mut out = Vec::new();
        append_lifecycle_choices(&mut out);
        append_input_and_chord_choices(&mut out);
        append_precedence_and_probe_choices(&mut out);
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: ShortcutsInhibitAction) -> Result<(), Failure> {
        w.send("inhibit", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<ShortcutsInhibitApp>>("inhibit")
            .exec(|inner| inner.err.clone());
        if let Some(failure) = err {
            return Err(failure);
        }
        Ok(())
    }
}

fn append_lifecycle_choices(out: &mut Vec<Choice<ShortcutsInhibitAction>>) {
    for target in [Some(0), Some(1), None] {
        out.push(Choice::exact(ShortcutsInhibitAction::FocusApp(target)).weight(4));
    }
    for app in [0, 1] {
        out.push(Choice::exact(ShortcutsInhibitAction::CreateInhibitor { app }).weight(4));
        out.push(Choice::exact(ShortcutsInhibitAction::DestroyInhibitor { app }).weight(3));
        out.push(Choice::exact(ShortcutsInhibitAction::RecreateInhibitor { app }).weight(2));
        out.push(Choice::exact(ShortcutsInhibitAction::UnmapSurface { app }).weight(2));
        out.push(Choice::exact(ShortcutsInhibitAction::RemapSurface { app }).weight(2));
        out.push(Choice::exact(ShortcutsInhibitAction::DestroySurface {
            app,
        }));
        out.push(Choice::exact(ShortcutsInhibitAction::DisconnectAndReconnect { app }).weight(2));
    }
}

fn append_input_and_chord_choices(out: &mut Vec<Choice<ShortcutsInhibitAction>>) {
    out.push(Choice::exact(ShortcutsInhibitAction::PressSuperO).weight(5));
    out.push(Choice::exact(ShortcutsInhibitAction::PressSuper2).weight(4));
    out.push(Choice::exact(ShortcutsInhibitAction::PressAltTab).weight(3));
    out.push(Choice::exact(ShortcutsInhibitAction::PressSuperEscape).weight(4));
    out.push(Choice::exact(ShortcutsInhibitAction::PressActiveReleaseChordWithRepeat).weight(5));
    out.push(Choice::exact(ShortcutsInhibitAction::PressVtSwitchF2).weight(3));
    for kind in [
        ChordChoice::DefaultSuperEsc,
        ChordChoice::CtrlAltEsc,
        ChordChoice::CtrlEscDiskReload,
        ChordChoice::ModEscAlias,
        ChordChoice::InvalidEmpty,
        ChordChoice::InvalidBareEscape,
        ChordChoice::InvalidShiftOnly,
        ChordChoice::InvalidMultiKey,
        ChordChoice::CtrlAltDelAlias,
        ChordChoice::SuperPgDnAlias,
        ChordChoice::SuperPgUpAlias,
        ChordChoice::SuperInsAlias,
        ChordChoice::InvalidUnknownKeysym,
        ChordChoice::InvalidModifierShift,
        ChordChoice::InvalidModifierLock,
        ChordChoice::InvalidModifierLevel5,
    ] {
        out.push(Choice::exact(ShortcutsInhibitAction::SetReleaseChord { kind }).weight(2));
    }
}

fn append_precedence_and_probe_choices(out: &mut Vec<Choice<ShortcutsInhibitAction>>) {
    out.push(Choice::exact(ShortcutsInhibitAction::ToggleOverview).weight(3));
    out.push(Choice::exact(ShortcutsInhibitAction::ExtLock).weight(3));
    out.push(Choice::exact(ShortcutsInhibitAction::ExtUnlock).weight(3));
    out.push(Choice::exact(ShortcutsInhibitAction::CompositorLock).weight(2));
    out.push(Choice::exact(ShortcutsInhibitAction::AdminUnlock).weight(2));
    out.push(Choice::exact(ShortcutsInhibitAction::ImeConnectAndGrab).weight(3));
    out.push(Choice::exact(ShortcutsInhibitAction::ImeReleaseAndDisconnect).weight(2));
    out.push(Choice::exact(ShortcutsInhibitAction::VkbSuperO).weight(2));
    out.push(Choice::exact(
        ShortcutsInhibitAction::ProbeAlreadyInhibitedError,
    ));
    out.push(Choice::exact(
        ShortcutsInhibitAction::ProbeManagerDestroyKeepsInhibitor,
    ));
    out.push(Choice::exact(
        ShortcutsInhibitAction::ProbeLayerShellCannotInhibit,
    ));
    out.push(Choice::exact(ShortcutsInhibitAction::ProbeDoubleBoundSeat));
    out.push(Choice::exact(
        ShortcutsInhibitAction::ProbeReleaseChordSnapshotAndAliases,
    ));
    out.push(Choice::exact(
        ShortcutsInhibitAction::ProbeSurfaceGoneCleanup,
    ));
    out.push(Choice::exact(ShortcutsInhibitAction::TeardownAndVerifyClean).weight(3));
}
