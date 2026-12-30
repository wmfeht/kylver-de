// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};
use tear_host::Choice;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BufferKind {
    MatchingValid,
    WrongSize,
    WrongFormat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreencopySpec {
    pub with_damage: bool,
    pub wrong_size: bool,
    pub region_oob: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageCaptureAction {
    OpenWindow(u8),
    ResizeWindow {
        slot: u8,
        width: u32,
        height: u32,
    },
    RetitleWindow {
        slot: u8,
        title_idx: u8,
    },
    CloseWindow(u8),
    ResizeOutput {
        width: u32,
        height: u32,
    },
    AddSecondaryOutput,
    RemoveSecondaryOutput,
    MarkOutputDirty,
    MovePointer {
        x: i32,
        y: i32,
    },
    CreateOutputSession {
        paint_cursors: bool,
        secondary: bool,
    },
    CreateToplevelSession {
        window_slot: u8,
        paint_cursors: bool,
    },
    CreateCursorSession,
    CaptureFrame {
        session_idx: u8,
        buffer_kind: BufferKind,
    },
    ProcessCaptures,
    DestroySource(u8),
    DestroyFrame(u8),
    DestroySession(u8),
    LockSession,
    UnlockSession,
    Screencopy(ScreencopySpec),
    ParkScreencopyThenLock,
    DisconnectAndReconnectCapturer,
}

pub fn build_choices() -> Vec<Choice<ImageCaptureAction>> {
    let mut out = Vec::new();
    push_window_choices(&mut out);
    push_output_and_session_choices(&mut out);
    push_frame_choices(&mut out);
    push_lock_and_screencopy_choices(&mut out);
    out
}

fn push_window_choices(out: &mut Vec<Choice<ImageCaptureAction>>) {
    for slot in 0..3 {
        out.push(Choice::exact(ImageCaptureAction::OpenWindow(slot)).weight(6));
        for (width, height) in [(160, 120), (240, 180)] {
            out.push(
                Choice::exact(ImageCaptureAction::ResizeWindow {
                    slot,
                    width,
                    height,
                })
                .weight(3),
            );
        }
        out.push(Choice::exact(ImageCaptureAction::RetitleWindow { slot, title_idx: 1 }).weight(3));
        out.push(Choice::exact(ImageCaptureAction::RetitleWindow { slot, title_idx: 2 }).weight(2));
        out.push(Choice::exact(ImageCaptureAction::CloseWindow(slot)).weight(4));
        for (paint_cursors, weight) in [(false, 5), (true, 3)] {
            out.push(
                Choice::exact(ImageCaptureAction::CreateToplevelSession {
                    window_slot: slot,
                    paint_cursors,
                })
                .weight(weight),
            );
        }
    }
}

fn push_output_and_session_choices(out: &mut Vec<Choice<ImageCaptureAction>>) {
    for (width, height) in [(320, 240), (480, 320), (640, 360)] {
        out.push(Choice::exact(ImageCaptureAction::ResizeOutput { width, height }).weight(3));
    }
    out.push(Choice::exact(ImageCaptureAction::AddSecondaryOutput).weight(3));
    out.push(Choice::exact(ImageCaptureAction::RemoveSecondaryOutput).weight(3));
    out.push(Choice::exact(ImageCaptureAction::MarkOutputDirty).weight(4));
    out.push(Choice::exact(ImageCaptureAction::MovePointer { x: 80, y: 60 }).weight(3));
    out.push(Choice::exact(ImageCaptureAction::MovePointer { x: 400, y: 60 }).weight(2));
    for (paint_cursors, secondary, weight) in
        [(false, false, 6), (true, false, 4), (false, true, 3)]
    {
        out.push(
            Choice::exact(ImageCaptureAction::CreateOutputSession {
                paint_cursors,
                secondary,
            })
            .weight(weight),
        );
    }
    out.push(Choice::exact(ImageCaptureAction::CreateCursorSession).weight(4));
}

fn push_frame_choices(out: &mut Vec<Choice<ImageCaptureAction>>) {
    for session_idx in 0..4 {
        for (buffer_kind, weight) in [
            (BufferKind::MatchingValid, 6),
            (BufferKind::WrongSize, 3),
            (BufferKind::WrongFormat, 3),
        ] {
            out.push(
                Choice::exact(ImageCaptureAction::CaptureFrame {
                    session_idx,
                    buffer_kind,
                })
                .weight(weight),
            );
        }
        out.push(Choice::exact(ImageCaptureAction::DestroySource(session_idx)).weight(2));
        out.push(Choice::exact(ImageCaptureAction::DestroyFrame(session_idx)).weight(3));
        out.push(Choice::exact(ImageCaptureAction::DestroySession(session_idx)).weight(3));
    }
}

fn push_lock_and_screencopy_choices(out: &mut Vec<Choice<ImageCaptureAction>>) {
    out.push(Choice::exact(ImageCaptureAction::ProcessCaptures).weight(10));
    out.push(Choice::exact(ImageCaptureAction::LockSession).weight(4));
    out.push(Choice::exact(ImageCaptureAction::UnlockSession).weight(5));
    for (spec, weight) in [
        (
            ScreencopySpec {
                with_damage: false,
                wrong_size: false,
                region_oob: false,
            },
            4,
        ),
        (
            ScreencopySpec {
                with_damage: true,
                wrong_size: false,
                region_oob: false,
            },
            4,
        ),
        (
            ScreencopySpec {
                with_damage: false,
                wrong_size: true,
                region_oob: false,
            },
            3,
        ),
        (
            ScreencopySpec {
                with_damage: false,
                wrong_size: false,
                region_oob: true,
            },
            3,
        ),
    ] {
        out.push(Choice::exact(ImageCaptureAction::Screencopy(spec)).weight(weight));
    }
    out.push(Choice::exact(ImageCaptureAction::ParkScreencopyThenLock).weight(3));
    out.push(Choice::exact(ImageCaptureAction::DisconnectAndReconnectCapturer).weight(3));
}
