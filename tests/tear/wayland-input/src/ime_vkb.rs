// SPDX-License-Identifier: MIT

mod checks;
mod engine;
pub(crate) mod ime_wire;
mod text_client;
pub(crate) mod vkb_wire;

use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use engine::ImeVkbApp;
use kylver_tear_support::LocalBox;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeymapKind {
    Us,
    De,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ImeVkbAction {
    FocusApp(Option<u8>),
    TextInputEnable {
        app: u8,
    },
    TextInputDisable {
        app: u8,
    },
    TextInputUpdate {
        app: u8,
        surrounding: String,
        cursor_x: i32,
        cursor_y: i32,
        cursor_w: i32,
        cursor_h: i32,
        hint_password: bool,
    },
    TextInputCommit {
        app: u8,
    },
    ImeConnect,
    ImeDisconnect,
    ImeDuplicateAttempt,
    ImeGrabKeyboard,
    ImeReleaseKeyboardGrab,
    ImeCreatePopup {
        width: u32,
        height: u32,
    },
    ImeDestroyPopup,
    ImeCommitComposition {
        preedit: Option<String>,
        commit: Option<String>,
        delete_before: u32,
        delete_after: u32,
    },
    ImeEchoKey {
        key: u32,
        pressed: bool,
    },
    VkbConnect,
    VkbUploadKeymap {
        kind: KeymapKind,
    },
    VkbKey {
        key: u32,
        pressed: bool,
    },
    VkbModifiers {
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    },
    VkbDestroy,
    VkbDisconnect,
    PhysicalKey {
        key: u32,
        pressed: bool,
    },
    SwitchLayout {
        delta: i32,
    },
    ResetPausedKeys,
    ToggleSessionLock,
    ProbeVkbNoKeymapError,
    TeardownAllAndVerifyClean,
}

#[derive(Clone, Debug, Serialize)]
pub struct ImeVkbSnap {
    pub focused_app: Option<u8>,
    pub has_ime: bool,
    pub has_grab: bool,
    pub visible_popups: usize,
    pub vk_count: usize,
    pub physical_held: usize,
    pub seat_pressed: usize,
    pub active_layout: u32,
    pub locked: bool,
}

pub struct ImeVkbHost;

impl Host for ImeVkbHost {
    type App = LocalBox<ImeVkbApp>;
    type Action = ImeVkbAction;
    type Reply = ();
    type Snap = ImeVkbSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(ImeVkbApp::open)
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

pub struct ImeVkbTest;

impl Test for ImeVkbTest {
    type State = ();
    type Action = ImeVkbAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-ime-vkb".to_owned(),
            description: Some(
                "Real Wayland wire clients exercising text_input_v3, input_method_v2, virtual_keyboard_v1, and XkbRuntimeState"
                    .to_owned(),
            ),
            max_steps: Some(36),
            bug: None,
            services: None,
            hosts: vec!["ime".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("ime", ImeVkbHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<ImeVkbAction>> {
        let mut out = Vec::new();
        append_focus_and_text_choices(&mut out);
        append_ime_choices(&mut out);
        append_vkb_and_key_choices(&mut out);
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: ImeVkbAction) -> Result<(), Failure> {
        w.send("ime", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<ImeVkbApp>>("ime")
            .exec(|inner| inner.err.clone());
        if let Some(failure) = err {
            return Err(failure);
        }
        Ok(())
    }
}

fn append_focus_and_text_choices(out: &mut Vec<Choice<ImeVkbAction>>) {
    for target in [Some(0), Some(1), None] {
        out.push(Choice::exact(ImeVkbAction::FocusApp(target)).weight(3));
    }
    for app in [0, 1] {
        out.push(Choice::exact(ImeVkbAction::TextInputEnable { app }).weight(3));
        out.push(Choice::exact(ImeVkbAction::TextInputDisable { app }).weight(2));
        out.push(Choice::exact(ImeVkbAction::TextInputCommit { app }).weight(4));
        out.push(
            Choice::exact(ImeVkbAction::TextInputUpdate {
                app,
                surrounding: "hello world".to_owned(),
                cursor_x: 80,
                cursor_y: 120,
                cursor_w: 2,
                cursor_h: 18,
                hint_password: false,
            })
            .weight(2),
        );
        out.push(Choice::exact(ImeVkbAction::TextInputUpdate {
            app,
            surrounding: "edge-caret".to_owned(),
            cursor_x: 1240,
            cursor_y: 690,
            cursor_w: 4,
            cursor_h: 20,
            hint_password: true,
        }));
    }
}

fn append_ime_choices(out: &mut Vec<Choice<ImeVkbAction>>) {
    out.push(Choice::exact(ImeVkbAction::ImeConnect).weight(4));
    out.push(Choice::exact(ImeVkbAction::ImeDisconnect).weight(2));
    out.push(Choice::exact(ImeVkbAction::ImeDuplicateAttempt).weight(2));
    out.push(Choice::exact(ImeVkbAction::ImeGrabKeyboard).weight(3));
    out.push(Choice::exact(ImeVkbAction::ImeReleaseKeyboardGrab).weight(2));
    out.push(
        Choice::exact(ImeVkbAction::ImeCreatePopup {
            width: 140,
            height: 48,
        })
        .weight(2),
    );
    out.push(Choice::exact(ImeVkbAction::ImeCreatePopup {
        width: 320,
        height: 120,
    }));
    out.push(Choice::exact(ImeVkbAction::ImeDestroyPopup).weight(2));
    out.push(
        Choice::exact(ImeVkbAction::ImeCommitComposition {
            preedit: Some("nihon".to_owned()),
            commit: None,
            delete_before: 0,
            delete_after: 0,
        })
        .weight(3),
    );
    out.push(
        Choice::exact(ImeVkbAction::ImeCommitComposition {
            preedit: None,
            commit: Some("日本".to_owned()),
            delete_before: 2,
            delete_after: 0,
        })
        .weight(3),
    );
    for key in [30_u32, 42, 29] {
        out.push(Choice::exact(ImeVkbAction::ImeEchoKey {
            key,
            pressed: true,
        }));
        out.push(Choice::exact(ImeVkbAction::ImeEchoKey {
            key,
            pressed: false,
        }));
    }
}

fn append_vkb_and_key_choices(out: &mut Vec<Choice<ImeVkbAction>>) {
    out.push(Choice::exact(ImeVkbAction::VkbConnect).weight(3));
    out.push(
        Choice::exact(ImeVkbAction::VkbUploadKeymap {
            kind: KeymapKind::Us,
        })
        .weight(3),
    );
    out.push(
        Choice::exact(ImeVkbAction::VkbUploadKeymap {
            kind: KeymapKind::De,
        })
        .weight(2),
    );
    for key in [30_u32, 21, 42, 29] {
        out.push(Choice::exact(ImeVkbAction::VkbKey { key, pressed: true }).weight(2));
        out.push(
            Choice::exact(ImeVkbAction::VkbKey {
                key,
                pressed: false,
            })
            .weight(2),
        );
    }
    for (dep, lock, grp) in [(1, 0, 0), (4, 0, 0), (0, 2, 0), (0, 0, 0), (0, 0, 1)] {
        out.push(Choice::exact(ImeVkbAction::VkbModifiers {
            depressed: dep,
            latched: 0,
            locked: lock,
            group: grp,
        }));
    }
    out.push(Choice::exact(ImeVkbAction::VkbDestroy).weight(2));
    out.push(Choice::exact(ImeVkbAction::VkbDisconnect).weight(2));
    for key in [30_u32, 21, 42, 29, 56] {
        out.push(Choice::exact(ImeVkbAction::PhysicalKey { key, pressed: true }).weight(2));
        out.push(
            Choice::exact(ImeVkbAction::PhysicalKey {
                key,
                pressed: false,
            })
            .weight(2),
        );
    }
    out.push(Choice::exact(ImeVkbAction::SwitchLayout { delta: 1 }).weight(2));
    out.push(Choice::exact(ImeVkbAction::SwitchLayout { delta: -1 }));
    out.push(Choice::exact(ImeVkbAction::ResetPausedKeys).weight(2));
    out.push(Choice::exact(ImeVkbAction::ToggleSessionLock).weight(2));
    out.push(Choice::exact(ImeVkbAction::ProbeVkbNoKeymapError));
    out.push(Choice::exact(ImeVkbAction::TeardownAllAndVerifyClean).weight(4));
}
