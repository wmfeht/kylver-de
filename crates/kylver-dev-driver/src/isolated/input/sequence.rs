// SPDX-License-Identifier: MIT

use std::process::Child;

use kylver_protocol::automation::{
    command::{Event, Input, KeyAction, Modifier, Route},
    read_frame,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{Code, MAX_TAPS, encode_request, exchange, exchange_bounded, printable};

const MAX_REPLY_BYTES: usize = 512;
// Matches kylver-test-host's read_frame limit.
pub(super) const MAX_FRAME_BYTES: usize = 16_384;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InputRoute {
    #[default]
    Window,
    Compositor,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum KeyStepAction {
    #[default]
    Tap,
    Down,
    Up,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SequenceHook {
    LockSession,
    RevokeFocus,
    MarkModal,
    ShiftWindow { dx: i32, dy: i32 },
    BumpRevision,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SequenceStep {
    Key {
        key: u32,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        modifiers: Vec<Modifier>,
        #[serde(default)]
        action: KeyStepAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<SequenceHook>,
    },
    PointerMotion {
        point: [u32; 2],
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<SequenceHook>,
    },
    PointerButton {
        button: u32,
        pressed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<SequenceHook>,
    },
    PointerScroll {
        point: [u32; 2],
        steps: [i32; 2],
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<SequenceHook>,
    },
    WaitMs {
        ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<SequenceHook>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SequenceRequest {
    pub(crate) window: u64,
    pub(crate) revision: u64,
    #[serde(default)]
    pub(crate) dry_run: bool,
    #[serde(default)]
    pub(crate) route: InputRoute,
    pub(crate) steps: Vec<SequenceStep>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SequenceStatus {
    Accepted,
    Interrupted,
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SequenceOutcome {
    pub(crate) status: SequenceStatus,
    pub(crate) completed_steps: usize,
    pub(crate) partial_events: usize,
    pub(crate) released: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "lowercase", deny_unknown_fields)]
enum SimpleStatus {
    Accepted {},
    Blocked {},
}

fn letter_or_symbol_code(ch: u8) -> Option<u32> {
    Some(match ch.to_ascii_lowercase() {
        b'a' => 30,
        b'b' => 48,
        b'c' => 46,
        b'd' => 32,
        b'e' => 18,
        b'f' => 33,
        b'g' => 34,
        b'h' => 35,
        b'i' => 23,
        b'j' => 36,
        b'k' => 37,
        b'l' => 38,
        b'm' => 50,
        b'n' => 49,
        b'o' => 24,
        b'p' => 25,
        b'q' => 16,
        b'r' => 19,
        b's' => 31,
        b't' => 20,
        b'u' => 22,
        b'v' => 47,
        b'w' => 17,
        b'x' => 45,
        b'y' => 21,
        b'z' => 44,
        b'1'..=b'9' => 2 + u32::from(ch - b'1'),
        b'0' => 11,
        b'-' => 12,
        b'=' => 13,
        b'[' => 26,
        b']' => 27,
        b';' => 39,
        b'\'' => 40,
        b'`' => 41,
        b'\\' => 43,
        b',' => 51,
        b'.' => 52,
        b'/' => 53,
        _ => return None,
    })
}

pub(super) fn key_code(key: &str) -> Result<u32, Code> {
    if let [ch] = key.as_bytes() {
        return letter_or_symbol_code(*ch).ok_or(Code::Unsupported);
    }
    Ok(match key {
        "Escape" => 1,
        "Backspace" => 14,
        "Tab" => 15,
        "Enter" => 28,
        "Space" => 57,
        "F1" => 59,
        "F2" => 60,
        "F3" => 61,
        "F4" => 62,
        "F5" => 63,
        "F6" => 64,
        "F7" => 65,
        "F8" => 66,
        "F9" => 67,
        "F10" => 68,
        "F11" => 87,
        "F12" => 88,
        "Home" => 102,
        "ArrowUp" => 103,
        "PageUp" => 104,
        "ArrowLeft" => 105,
        "ArrowRight" => 106,
        "End" => 107,
        "ArrowDown" => 108,
        "PageDown" => 109,
        "Insert" => 110,
        "Delete" => 111,
        _ => return Err(Code::Unsupported),
    })
}

fn key_action(action: Option<KeyAction>) -> KeyStepAction {
    match action {
        None | Some(KeyAction::Press) => KeyStepAction::Tap,
        Some(KeyAction::Down) => KeyStepAction::Down,
        Some(KeyAction::Up) => KeyStepAction::Up,
    }
}

fn is_valid_point(point: [i32; 2]) -> bool {
    point[0] >= 0 && point[1] >= 0
}

struct StepBuilder {
    route: InputRoute,
    steps: Vec<SequenceStep>,
}

impl StepBuilder {
    fn new(route: InputRoute) -> Self {
        Self {
            route,
            steps: Vec::new(),
        }
    }

    fn push_checked(&mut self, valid: bool, step: SequenceStep) -> Result<(), Code> {
        if !valid || self.steps.len() >= MAX_TAPS {
            return Err(Code::InvalidArgument);
        }
        self.steps.push(step);
        Ok(())
    }

    fn push_text(&mut self, text: &str) -> Result<(), Code> {
        if self.steps.len() + text.len() > MAX_TAPS {
            return Err(Code::InvalidArgument);
        }
        for byte in text.bytes() {
            let (code, modifier) = printable(byte)?;
            self.steps.push(SequenceStep::Key {
                key: code,
                modifiers: modifier.into_iter().collect(),
                action: KeyStepAction::Tap,
                before: None,
            });
        }
        Ok(())
    }

    fn reject_terminal(&self, action: KeyStepAction, key: &str, is_last: bool) -> bool {
        !is_last
            && self.route == InputRoute::Window
            && action == KeyStepAction::Tap
            && matches!(key, "Enter" | "Escape")
    }

    fn push_event(&mut self, event: &Event, is_last: bool) -> Result<(), Code> {
        match event {
            Event::Text { text } => self.push_text(text),
            Event::Key { key, mods, action } => {
                let code = key_code(key)?;
                let step_action = key_action(*action);
                if self.steps.len() >= MAX_TAPS || self.reject_terminal(step_action, key, is_last) {
                    return Err(Code::InvalidArgument);
                }
                self.steps.push(SequenceStep::Key {
                    key: code,
                    modifiers: mods.clone(),
                    action: step_action,
                    before: None,
                });
                Ok(())
            }
            Event::Down { down } => self.push_checked(
                (0x110..=0x117).contains(down),
                SequenceStep::PointerButton {
                    button: *down,
                    pressed: true,
                    before: None,
                },
            ),
            Event::Up { up } => self.push_checked(
                (0x110..=0x117).contains(up),
                SequenceStep::PointerButton {
                    button: *up,
                    pressed: false,
                    before: None,
                },
            ),
            Event::Move { point } => self.push_checked(
                is_valid_point(*point),
                SequenceStep::PointerMotion {
                    point: [point[0].max(0) as u32, point[1].max(0) as u32],
                    before: None,
                },
            ),
            _ => Err(Code::Unsupported),
        }
    }
}

pub(super) fn build_steps(events: &[Event], route: InputRoute) -> Result<Vec<SequenceStep>, Code> {
    let mut builder = StepBuilder::new(route);
    let last = events.len().saturating_sub(1);
    for (index, event) in events.iter().enumerate() {
        builder.push_event(event, index == last)?;
    }
    if builder.steps.is_empty() {
        return Err(Code::InvalidArgument);
    }
    Ok(builder.steps)
}

#[derive(Clone, Copy)]
pub(super) struct TargetSpec {
    pub(super) window: u64,
    pub(super) revision: u64,
    pub(super) dry_run: bool,
}

pub(super) struct ModalPair {
    pub(super) dialog: u64,
    pub(super) parent: u64,
}

pub(super) fn build_request(target: TargetSpec, input: &Input) -> Result<SequenceRequest, Code> {
    let route = match input.route {
        Some(Route::Compositor) => InputRoute::Compositor,
        None | Some(Route::Target) => InputRoute::Window,
    };
    let steps = build_steps(&input.events, route)?;
    let req = SequenceRequest {
        window: target.window,
        revision: target.revision,
        dry_run: target.dry_run,
        route,
        steps,
    };
    encode_request(&req, MAX_FRAME_BYTES)?;
    Ok(req)
}

pub(super) fn submit(
    child: &mut Child,
    req: &SequenceRequest,
) -> Result<Option<SequenceOutcome>, Code> {
    exchange_bounded(child, req, MAX_FRAME_BYTES, |reader| {
        read_frame(reader, MAX_REPLY_BYTES).ok().flatten()
    })
}

fn send_simple_status(child: &mut Child, payload: &serde_json::Value) -> Result<(), Code> {
    let reply = exchange(child, payload, |reader| {
        read_frame::<SimpleStatus>(reader, 128).ok().flatten()
    })?;
    match reply {
        Some(SimpleStatus::Accepted {}) => Ok(()),
        Some(SimpleStatus::Blocked {}) => Err(Code::Blocked),
        None => Err(Code::Unavailable),
    }
}

pub(super) fn set_window_modal(child: &mut Child, pair: ModalPair) -> Result<(), Code> {
    send_simple_status(
        child,
        &json!({"set_modal": pair.dialog, "parent": pair.parent}),
    )
}

pub(super) fn set_session_locked(child: &mut Child, locked: bool) -> Result<(), Code> {
    send_simple_status(child, &json!({"set_locked": locked}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::isolated::input::decode;

    fn steps_for(args: serde_json::Value) -> Result<Vec<SequenceStep>, Code> {
        let cmd = decode(&args)?;
        let route = match cmd.operation.route {
            Some(Route::Compositor) => InputRoute::Compositor,
            None | Some(Route::Target) => InputRoute::Window,
        };
        build_steps(&cmd.operation.events, route)
    }

    #[test]
    fn sequence_supports_broader_chords_and_down_up() {
        let args = json!({
            "ref": "w1",
            "request_id": "chords",
            "events": [
                {"key": "c", "mods": ["ctrl"]},
                {"key": "v", "mods": ["ctrl"]},
                {"key": "x", "mods": ["ctrl"]},
                {"key": "z", "mods": ["ctrl"]},
                {"key": "y", "mods": ["ctrl"]},
                {"key": "Z", "mods": ["ctrl", "shift"]},
                {"key": "Tab", "mods": ["alt"]},
                {"key": "F4", "mods": ["alt"]},
                {"key": "a", "mods": ["super"]},
                {"key": "F1", "action": "down"},
                {"key": "F1", "action": "up"}
            ]
        });
        let steps = steps_for(args).expect("chord steps");
        assert_eq!(steps.len(), 11);
        assert!(matches!(
            &steps[0],
            SequenceStep::Key { key: 46, modifiers, action: KeyStepAction::Tap, .. }
            if modifiers == &[Modifier::Ctrl]
        ));
        assert!(matches!(
            &steps[5],
            SequenceStep::Key { key: 44, modifiers, action: KeyStepAction::Tap, .. }
            if modifiers == &[Modifier::Ctrl, Modifier::Shift]
        ));
        assert!(matches!(
            &steps[6],
            SequenceStep::Key { key: 15, modifiers, action: KeyStepAction::Tap, .. }
            if modifiers == &[Modifier::Alt]
        ));
        assert!(matches!(
            &steps[8],
            SequenceStep::Key { key: 30, modifiers, action: KeyStepAction::Tap, .. }
            if modifiers == &[Modifier::Super]
        ));
        assert!(matches!(
            &steps[9],
            SequenceStep::Key {
                key: 59,
                action: KeyStepAction::Down,
                ..
            }
        ));
        assert!(matches!(
            &steps[10],
            SequenceStep::Key {
                key: 59,
                action: KeyStepAction::Up,
                ..
            }
        ));
    }

    #[test]
    fn sequence_supports_motion_and_held_buttons() {
        let args = json!({
            "ref": "w1",
            "request_id": "pointer",
            "events": [
                {"move": [12, 24]},
                {"down": 0x110},
                {"up": 0x110}
            ]
        });
        let steps = steps_for(args).expect("pointer steps");
        assert_eq!(
            steps,
            [
                SequenceStep::PointerMotion {
                    point: [12, 24],
                    before: None
                },
                SequenceStep::PointerButton {
                    button: 0x110,
                    pressed: true,
                    before: None
                },
                SequenceStep::PointerButton {
                    button: 0x110,
                    pressed: false,
                    before: None
                },
            ]
        );
    }

    #[test]
    fn sequence_rejects_invalid_buttons_negative_motion_and_unknown_keys() {
        for events in [
            json!([{"down": 42}]),
            json!([{"up": 0x120}]),
            json!([{"move": [-1, 5]}]),
            json!([{"move": [5, -1]}]),
            json!([{"key": "NoSuchKey"}]),
            json!([{"key": "Enter"}, {"text": "after"}]),
            json!([{"key": "Escape"}, {"key": "a"}]),
        ] {
            let err = steps_for(json!({"ref":"w1","request_id":"bad","events":events}))
                .expect_err("must reject invalid event");
            assert!(
                matches!(err, Code::InvalidArgument | Code::Unsupported),
                "{err:?}"
            );
        }
    }

    #[test]
    fn compositor_route_maps_only_on_isolated_requests() {
        let args = json!({
            "ref": "w1",
            "request_id": "comp",
            "route": "compositor",
            "events": [{"key": "a", "mods": ["super"]}]
        });
        let cmd = decode(&args).expect("isolated allows compositor route");
        let req = build_request(
            TargetSpec {
                window: 7,
                revision: 3,
                dry_run: true,
            },
            &cmd.operation,
        )
        .expect("sequence request");
        assert_eq!(req.route, InputRoute::Compositor);
        assert_eq!(req.window, 7);
        assert_eq!(req.revision, 3);
        assert!(req.dry_run);
        assert_eq!(req.steps.len(), 1);
    }

    #[test]
    fn oversized_sequence_rejects_without_breaking_session_pipe() {
        let mut child = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                r#"read -r req || exit 1
                printf '{"status":"accepted","completed_steps":1,"partial_events":0,"released":false}\n'"#,
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("mock host");

        let oversized = SequenceRequest {
            window: 7,
            revision: 3,
            dry_run: false,
            route: InputRoute::Window,
            steps: vec![
                SequenceStep::Key {
                    key: 46,
                    modifiers: vec![
                        Modifier::Ctrl,
                        Modifier::Shift,
                        Modifier::Alt,
                        Modifier::Super,
                    ],
                    action: KeyStepAction::Tap,
                    before: None,
                };
                MAX_TAPS
            ],
        };
        assert_eq!(submit(&mut child, &oversized), Err(Code::InvalidArgument));

        let mid_sized = SequenceRequest {
            window: 7,
            revision: 3,
            dry_run: false,
            route: InputRoute::Window,
            steps: vec![
                SequenceStep::Key {
                    key: 30,
                    modifiers: vec![],
                    action: KeyStepAction::Tap,
                    before: None,
                };
                120
            ],
        };
        let mid_bytes = encode_request(&mid_sized, MAX_FRAME_BYTES).expect("fits host limit");
        assert!(mid_bytes.len() > 4096 && mid_bytes.len() <= MAX_FRAME_BYTES);

        let reply = submit(&mut child, &mid_sized).expect("pipe remains reusable");
        assert_eq!(
            reply,
            Some(SequenceOutcome {
                status: SequenceStatus::Accepted,
                completed_steps: 1,
                partial_events: 0,
                released: false,
                reason: None,
            })
        );
        assert!(child.wait().expect("mock status").success());
    }
}
