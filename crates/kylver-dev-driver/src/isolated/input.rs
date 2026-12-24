// SPDX-License-Identifier: MIT

mod pointer;
pub(crate) mod sequence;

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsFd;
use std::process::Child;
use std::time::{Duration, Instant};

use kylver_protocol::automation::{
    Environment, TargetRef,
    command::{After, Command, Event, Input, KeyAction, Modifier, Mutation, Recipient, Route},
    read_frame, write_frame,
};
use kylver_protocol::ipc::{CompositorSnapshot, SceneTarget};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Code, Isolated, Op, Response};

type Tap = (u32, Option<Modifier>);
const MAX_TAPS: usize = 256;

fn printable(byte: u8) -> Result<Tap, Code> {
    const ROWS: [(u32, &[u8], &[u8]); 5] = [
        (2, b"1234567890-=", b"!@#$%^&*()_+"),
        (16, b"qwertyuiop[]", b"QWERTYUIOP{}"),
        (30, b"asdfghjkl;'`", b"ASDFGHJKL:\"~"),
        (43, b"\\zxcvbnm,./", b"|ZXCVBNM<>?"),
        (57, b" ", b""),
    ];
    for (start, plain, shifted) in ROWS {
        for (row, modifier) in [(plain, None), (shifted, Some(Modifier::Shift))] {
            if let Some(index) = row.iter().position(|&ch| ch == byte) {
                return Ok((start + index as u32, modifier));
            }
        }
    }
    Err(Code::Unsupported)
}

fn named_key(key: &str, mods: &[Modifier]) -> Result<Tap, Code> {
    let code = match (key, mods) {
        ("Escape", []) => 1,
        ("Backspace", []) => 14,
        ("Tab", [] | [Modifier::Shift]) => 15,
        ("Enter", []) => 28,
        ("a" | "A", [Modifier::Ctrl]) => 30,
        ("f" | "F", [Modifier::Ctrl]) => 33,
        ("l" | "L", [Modifier::Ctrl]) => 38,
        ("Space", []) => 57,
        ("F2", []) => 60,
        ("Home", []) => 102,
        ("ArrowUp", []) => 103,
        ("PageUp", []) => 104,
        ("ArrowLeft", []) => 105,
        ("ArrowRight", []) => 106,
        ("End", []) => 107,
        ("ArrowDown", []) => 108,
        ("PageDown", []) => 109,
        ("Delete", []) => 111,
        _ => return Err(Code::Unsupported),
    };
    Ok((code, mods.first().copied()))
}

fn invalid_key_position(count: usize, is_last: bool, key: &str) -> bool {
    count == MAX_TAPS || (!is_last && is_terminal_key(key))
}

fn legacy_taps(events: &[Event]) -> Result<Vec<Tap>, Code> {
    let mut keys = Vec::new();
    let last = events.len().saturating_sub(1);
    for (index, event) in events.iter().enumerate() {
        match event {
            Event::Text { text } => {
                if keys.len() + text.len() > MAX_TAPS {
                    return Err(Code::InvalidArgument);
                }
                for byte in text.bytes() {
                    keys.push(printable(byte)?);
                }
            }
            Event::Key {
                key,
                mods,
                action: None | Some(KeyAction::Press),
            } => {
                let tap = named_key(key, mods)?;
                if invalid_key_position(keys.len(), index == last, key) {
                    return Err(Code::InvalidArgument);
                }
                keys.push(tap);
            }
            _ => return Err(Code::Unsupported),
        }
    }
    Ok(keys)
}

fn is_terminal_key(key: &str) -> bool {
    matches!(key, "Enter" | "Escape")
}

fn unsupported_options(cmd: &Mutation<Input>) -> bool {
    let bad_after = !matches!(cmd.observe_after, After::None | After::Desktop);
    bad_after || cmd.until.is_some() || cmd.observation.is_some() || cmd.timeout_ms.is_some()
}

fn bound_payload(
    window: u64,
    revision: u64,
    dry_run: bool,
    input: &Input,
) -> Result<WireRequest, Code> {
    if input.route != Some(Route::Compositor)
        && let Ok(keys) = legacy_taps(&input.events)
    {
        return Ok(WireRequest::Batch(Batch {
            window,
            revision,
            dry_run,
            payload: Payload::Keys { keys },
        }));
    }
    Ok(WireRequest::Sequence(sequence::build_request(
        sequence::TargetSpec {
            window,
            revision,
            dry_run,
        },
        input,
    )?))
}

fn decode(args: &Value) -> Result<Mutation<Input>, Code> {
    let Command::InputPerform(cmd) =
        crate::session::decode(Environment::Isolated, Op::InputPerform, args)?
    else {
        return Err(Code::InvalidArgument);
    };
    if unsupported_options(&cmd) {
        return Err(Code::Unsupported);
    }
    Ok(cmd)
}

fn scene_blocks_target(
    scene: &CompositorSnapshot,
    window: &kylver_protocol::ipc::WindowSummary,
    recipient: &Option<SceneTarget>,
) -> bool {
    let overview_active = scene.overview.as_ref().is_some_and(|o| o.active);
    let unmanaged_modal = window.modal_parent.is_some() && scene.blocking_modal.is_none();
    let other_modal = scene.blocking_modal.is_some() && scene.blocking_modal != *recipient;
    scene.locked || overview_active || unmanaged_modal || other_modal
}

fn target_unfocused(
    scene: &CompositorSnapshot,
    window: &kylver_protocol::ipc::WindowSummary,
    id: u64,
    recipient: &Option<SceneTarget>,
) -> bool {
    let settling_or_stashed = scene.settling || window.settling || window.stashed;
    let focus_mismatch = !window.focused || scene.focused_window_id != Some(id);
    settling_or_stashed || focus_mismatch || scene.keyboard_owner != *recipient
}

pub(super) fn guard(
    scene: &CompositorSnapshot,
    id: u64,
    revision: Option<u64>,
) -> Result<(), Code> {
    if revision.is_some_and(|r| r != scene.structural_revision) {
        return Err(Code::StaleTarget);
    }
    let window = scene
        .windows
        .iter()
        .find(|w| w.id == id)
        .ok_or(Code::StaleTarget)?;
    let recipient = Some(SceneTarget::Window { window_id: id });
    if scene_blocks_target(scene, window, &recipient)
        || target_unfocused(scene, window, id, &recipient)
    {
        return Err(Code::Blocked);
    }
    Ok(())
}

impl Isolated {
    pub(super) fn input(&mut self, args: Value) -> Response {
        self.require("foreground_input")?;
        self.with_history(Op::InputPerform, args, |session, args| {
            let cmd = decode(args)?;
            session.deliver_input(cmd)
        })
    }

    fn allows_virtual_fixture(&self) -> bool {
        self.timing == kylver_protocol::automation::Timing::Virtual
            && self.apps.is_empty()
            && !self.dry_run
    }

    fn require_virtual_fixture(&self) -> Result<(), Code> {
        self.require("desktop_manage")?;
        if !self.allows_virtual_fixture() {
            return Err(Code::Unsupported);
        }
        Ok(())
    }

    pub(crate) fn set_window_modal(&mut self, dialog: u64, parent: u64) -> Result<(), Code> {
        self.require_virtual_fixture()?;
        sequence::set_window_modal(&mut self.child, sequence::ModalPair { dialog, parent })
    }

    pub(crate) fn set_window_modal_ref(&mut self, dialog: &str, parent: &str) -> Result<(), Code> {
        let dialog_id = self.refs.resolve_window(&self.id, dialog)?;
        let parent_id = self.refs.resolve_window(&self.id, parent)?;
        self.set_window_modal(dialog_id, parent_id)
    }

    pub(crate) fn set_session_locked(&mut self, locked: bool) -> Result<(), Code> {
        self.require_virtual_fixture()?;
        sequence::set_session_locked(&mut self.child, locked)
    }

    fn prepare_input(
        &mut self,
        input: Input,
        dry_run: bool,
    ) -> Result<(String, WireRequest), Code> {
        let (target, capture_revision, pointer_payload) = match &input.recipient {
            Recipient::Control(TargetRef::Bound { target }) => (target.clone(), None, None),
            Recipient::Image { capture } | Recipient::Control(TargetRef::Mark { capture, .. }) => {
                self.require("inspect")?;
                self.require("capture")?;
                let (revision, payload) = pointer::prepare(&self.images, capture, &input)?;
                (
                    self.images.window_source(capture)?.to_owned(),
                    Some(revision),
                    Some(payload),
                )
            }
        };
        let window = self.refs.resolve_window(&self.id, &target)?;
        let scene = self.snapshot()?;
        self.application(&scene, window)?;
        if input
            .expect_focus
            .as_deref()
            .is_some_and(|name| name != target)
        {
            return Err(Code::Blocked);
        }
        guard(&scene, window, input.expected_revision)?;
        let revision = scene.structural_revision;
        if capture_revision.is_some_and(|expected| expected != revision) {
            return Err(Code::StaleFrame);
        }
        if let Recipient::Control(TargetRef::Mark { capture, .. }) = &input.recipient {
            let controls = self.window_controls(&scene, window)?;
            self.images.verify_controls(capture, &controls)?;
        }
        let wire = match pointer_payload {
            Some(payload) => WireRequest::Batch(Batch {
                window,
                revision,
                dry_run,
                payload,
            }),
            None => bound_payload(window, revision, dry_run, &input)?,
        };
        Ok((target, wire))
    }

    fn submit_batch(&mut self, batch: &Batch, dry_run: bool) -> Result<Option<Value>, Code> {
        let status = match submit(&mut self.child, batch)? {
            Some(Answer::Stale {}) => return Err(Code::StaleFrame),
            Some(Answer::Blocked {}) => return Err(Code::Blocked),
            Some(Answer::Accepted {}) if dry_run => "rehearsed",
            Some(Answer::Accepted {}) => "accepted",
            None => return Ok(None),
        };
        Ok(Some(json!({"status": status, "delivered": !dry_run})))
    }

    fn submit_sequence(
        &mut self,
        req: &sequence::SequenceRequest,
        dry_run: bool,
    ) -> Result<Option<Value>, Code> {
        let Some(outcome) = sequence::submit(&mut self.child, req)? else {
            return Ok(None);
        };
        match outcome.status {
            sequence::SequenceStatus::Blocked => Err(Code::Blocked),
            sequence::SequenceStatus::Interrupted => Err(Code::Interrupted),
            sequence::SequenceStatus::Accepted => Ok(Some(json!({
                "status": if dry_run { "rehearsed" } else { "accepted" },
                "delivered": !dry_run,
                "completed_steps": outcome.completed_steps,
                "partial_events": outcome.partial_events,
                "released": outcome.released,
            }))),
        }
    }

    fn submit_wire(&mut self, wire: &WireRequest, dry_run: bool) -> Result<Option<Value>, Code> {
        match wire {
            WireRequest::Batch(batch) => self.submit_batch(batch, dry_run),
            WireRequest::Sequence(req) => self.submit_sequence(req, dry_run),
        }
    }

    fn deliver_input(&mut self, cmd: Mutation<Input>) -> Response {
        if cmd.observe_after == After::Desktop {
            self.require("inspect")?;
        }
        let dry_run = self.dry_run || cmd.dry_run;
        let (target, wire) = self.prepare_input(cmd.operation, dry_run)?;
        let Some(mut result) = self.submit_wire(&wire, dry_run)? else {
            return Ok(json!({"request_id":cmd.request_id,"status":"unknown"}));
        };
        result["request_id"] = json!(cmd.request_id);
        result["ref"] = json!(target);
        if cmd.observe_after == After::Desktop {
            match self.snapshot().and_then(|s| self.observation(&s)) {
                Ok(observation) => result["observation"] = observation,
                Err(code) => result["observation_error"] = json!({"code":code}),
            }
        }
        Ok(result)
    }
}

enum WireRequest {
    Batch(Batch),
    Sequence(sequence::SequenceRequest),
}

#[derive(Serialize)]
struct Batch {
    window: u64,
    revision: u64,
    dry_run: bool,
    #[serde(flatten)]
    payload: Payload,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Payload {
    Keys { keys: Vec<Tap> },
    Click { frame_id: u64, point: [u32; 2] },
    Pointer { frame_id: u64, pointer: Event },
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase", deny_unknown_fields)]
enum Answer {
    Accepted {},
    Stale {},
    Blocked {},
}

fn ready(fd: &impl AsFd, event: PollFlags, deadline: Instant) -> io::Result<()> {
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .ok_or(io::ErrorKind::TimedOut)?;
    let timeout = Timespec::try_from(remaining).map_err(|_| io::ErrorKind::TimedOut)?;
    let mut fds = [PollFd::new(fd, event)];
    if poll(&mut fds, Some(&timeout))? == 0 {
        return Err(io::ErrorKind::TimedOut.into());
    }
    if !fds[0].revents().contains(event) {
        return Err(io::ErrorKind::BrokenPipe.into());
    }
    Ok(())
}

struct Timed<R>(R, Instant);

impl<R: Read + AsFd> Read for Timed<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        ready(&self.0, PollFlags::IN, self.1)?;
        self.0.read(buf)
    }
}

fn submit(child: &mut Child, batch: &Batch) -> Result<Option<Answer>, Code> {
    exchange(child, batch, |reader| {
        read_frame(reader, 128).ok().flatten()
    })
}

const HOST_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_FRAME_BYTES: usize = 4096;

pub(super) struct ExchangeWindow {
    pub(super) submit_by: Instant,
    pub(super) reply_timeout: Duration,
}

struct FrameSpec<'a> {
    window: &'a ExchangeWindow,
    limit: usize,
}

pub(super) fn encode_request(request: &impl Serialize, limit: usize) -> Result<Vec<u8>, Code> {
    let mut encoded = Vec::new();
    write_frame(&mut encoded, request, limit).map_err(|_| Code::InvalidArgument)?;
    Ok(encoded)
}

pub(super) fn exchange<T>(
    child: &mut Child,
    request: &impl Serialize,
    receive: impl FnOnce(&mut dyn BufRead) -> Option<T>,
) -> Result<Option<T>, Code> {
    exchange_until(child, request, Instant::now() + HOST_TIMEOUT, receive)
}

pub(super) fn exchange_bounded<T>(
    child: &mut Child,
    request: &impl Serialize,
    limit: usize,
    receive: impl FnOnce(&mut dyn BufRead) -> Option<T>,
) -> Result<Option<T>, Code> {
    let window = ExchangeWindow {
        submit_by: Instant::now() + HOST_TIMEOUT,
        reply_timeout: HOST_TIMEOUT,
    };
    exchange_with_spec(
        child,
        request,
        FrameSpec {
            window: &window,
            limit,
        },
        receive,
    )
}

pub(super) fn exchange_until<T>(
    child: &mut Child,
    request: &impl Serialize,
    submit_by: Instant,
    receive: impl FnOnce(&mut dyn BufRead) -> Option<T>,
) -> Result<Option<T>, Code> {
    exchange_for(
        child,
        request,
        ExchangeWindow {
            submit_by,
            reply_timeout: HOST_TIMEOUT,
        },
        receive,
    )
}

pub(super) fn exchange_for<T>(
    child: &mut Child,
    request: &impl Serialize,
    window: ExchangeWindow,
    receive: impl FnOnce(&mut dyn BufRead) -> Option<T>,
) -> Result<Option<T>, Code> {
    exchange_with_spec(
        child,
        request,
        FrameSpec {
            window: &window,
            limit: DEFAULT_FRAME_BYTES,
        },
        receive,
    )
}

fn exchange_with_spec<T>(
    child: &mut Child,
    request: &impl Serialize,
    spec: FrameSpec<'_>,
    receive: impl FnOnce(&mut dyn BufRead) -> Option<T>,
) -> Result<Option<T>, Code> {
    let encoded = encode_request(request, spec.limit)?;
    let tx = child.stdin.as_ref().ok_or(Code::Unavailable)?;
    let writable = ready(tx, PollFlags::OUT, spec.window.submit_by);
    if Instant::now() >= spec.window.submit_by {
        return Err(Code::Timeout);
    }
    writable.map_err(|_| Code::Unavailable)?;
    // Drain a submitted request even if the wait expires, so its reply and clock stay in sync.
    let deadline = Instant::now() + spec.window.reply_timeout;
    let mut tx = child.stdin.take().ok_or(Code::Unavailable)?;
    let rx = child.stdout.take().ok_or(Code::Unavailable)?;
    // Retire both ends on any uncertain reply so a delayed response cannot acknowledge the next request.
    if tx.write_all(&encoded).and_then(|()| tx.flush()).is_err() {
        return Ok(None);
    }
    let mut reader = BufReader::new(Timed(rx, deadline));
    let Some(answer) = receive(&mut reader) else {
        return Ok(None);
    };
    if !reader.buffer().is_empty() || Instant::now() >= deadline {
        return Ok(None);
    }
    child.stdin = Some(tx);
    child.stdout = Some(reader.into_inner().0);
    Ok(Some(answer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_protocol::ipc::{OverviewSnapshot, WindowSummary};
    use std::os::unix::net::UnixStream;
    use std::process::{Command as Process, Stdio};

    fn keys(events: Value) -> Result<Vec<Tap>, Code> {
        let cmd = decode(&json!({"ref":"w1","request_id":"input","events":events}))?;
        legacy_taps(&cmd.operation.events)
    }

    #[test]
    fn printable_us_keys_and_explicit_taps() {
        let all: std::collections::HashSet<_> = (32..=126)
            .map(|byte| {
                let (key, modifier) = printable(byte).expect("printable ASCII");
                (key, modifier == Some(Modifier::Shift))
            })
            .collect();
        assert_eq!(all.len(), 95);
        assert_eq!(
            keys(json!([{"text":"Az 4!?"},{"key":"Backspace","action":"press"},{"key":"Enter"}]))
                .expect("US text and editing keys"),
            [
                (30, Some(Modifier::Shift)),
                (44, None),
                (57, None),
                (5, None),
                (2, Some(Modifier::Shift)),
                (53, Some(Modifier::Shift)),
                (14, None),
                (28, None)
            ]
        );
        assert_eq!(
            keys(json!([{"key":"Escape"}])).expect("escape key"),
            [(1, None)]
        );
        assert_eq!(
            keys(json!([{"text":"x".repeat(255)},{"key":"Enter"}]))
                .expect("maximum tap count")
                .len(),
            256
        );
    }

    #[test]
    fn navigation_taps_keep_modifiers_local_to_their_key() {
        let events = json!([
            {"key":"Tab"},{"key":"Tab","mods":["shift"]},{"key":"Space"},
            {"key":"Home"},{"key":"ArrowUp"},{"key":"PageUp"},{"key":"ArrowLeft"},
            {"key":"ArrowRight"},{"key":"End"},{"key":"ArrowDown"},{"key":"PageDown"},
            {"key":"Delete"},{"key":"F2"},{"key":"L","mods":["ctrl"]},{"key":"a","mods":["ctrl"]},
            {"key":"F","mods":["ctrl"]},{"text":"a"}
        ]);
        let ctrl = Some(Modifier::Ctrl);
        assert_eq!(
            keys(events).expect("navigation"),
            [
                (15, None),
                (15, Some(Modifier::Shift)),
                (57, None),
                (102, None),
                (103, None),
                (104, None),
                (105, None),
                (106, None),
                (107, None),
                (108, None),
                (109, None),
                (111, None),
                (60, None),
                (38, ctrl),
                (30, ctrl),
                (33, ctrl),
                (30, None)
            ]
        );
    }

    #[test]
    fn reject_invalid_tails_before_submission() {
        for tail in [
            json!({"key":"Enter","mods":["ctrl"]}),
            json!({"key":"Escape","action":"down"}),
            json!({"key":"Tab","mods":["ctrl"]}),
            json!({"key":"F2","mods":["shift"]}),
            json!({"key":"L","mods":["super"]}),
            json!({"key":"a","mods":["ctrl","shift"]}),
            json!({"key":"w","mods":["ctrl"]}),
            json!({"key":"ArrowRight","action":"up"}),
            json!({"text":"é"}),
            json!({"text":"\t"}),
            json!({"click":true}),
            json!({"text":"x".repeat(256)}),
            json!({"text":"ok","extra":true}),
        ] {
            assert!(keys(json!([{"text":"ok"},tail])).is_err(), "{tail}");
        }
        for key in ["Enter", "Escape"] {
            assert_eq!(
                keys(json!([{"key":key},{"text":"rest"}])),
                Err(Code::InvalidArgument)
            );
        }
        assert_eq!(
            keys(json!([{"text":"x".repeat(256)},{"key":"Enter"}])),
            Err(Code::InvalidArgument)
        );
    }

    #[test]
    fn input_options_are_strict_and_only_accept_delivery() {
        let mut args = json!({"ref":"w1","request_id":"id", "expected_revision":1,"expect_focus":"w1",
           "route":"target","observe_after":"desktop","events":[{"text":"hello"}],"require_strength":"accepted"});
        assert!(decode(&args).is_ok());
        for (option, value) in [
            ("require_strength", json!("committed")),
            ("unknown", Value::Null),
            ("timeout_ms", json!(200)),
            ("observation", json!({"depth":2})),
            ("observe_after", json!("ui")),
            ("capture", json!("c1")),
        ] {
            let mut bad = args.clone();
            bad[option] = value;
            assert!(decode(&bad).is_err(), "{bad}");
        }
        let mut comp = args.clone();
        comp["route"] = json!("compositor");
        assert!(decode(&comp).is_ok(), "isolated allows compositor route");
        assert!(
            crate::session::decode(Environment::Offline, Op::InputPerform, &comp).is_err(),
            "offline must reject compositor route"
        );
        assert!(
            crate::session::decode(Environment::Live, Op::InputPerform, &comp).is_err(),
            "live must reject compositor route"
        );
        args["events"] = json!([]);
        assert!(decode(&args).is_err());
    }

    #[test]
    fn guard_matches_a_settled_focused_window_and_keyboard_owner() {
        let scene = CompositorSnapshot {
            keyboard_owner: Some(SceneTarget::Window { window_id: 11 }),
            windows: vec![WindowSummary {
                id: 11,
                focused: true,
                ..Default::default()
            }],
            focused_window_id: Some(11),
            structural_revision: 42,
            ..Default::default()
        };
        assert_eq!(guard(&scene, 11, Some(42)), Ok(()));
        assert_eq!(guard(&scene, 12, None), Err(Code::StaleTarget));
        assert_eq!(guard(&scene, 11, Some(41)), Err(Code::StaleTarget));
        let mut modal = scene.clone();
        modal.windows[0].modal_parent = Some(10);
        assert_eq!(guard(&modal, 11, None), Err(Code::Blocked));
        modal.blocking_modal = scene.keyboard_owner.clone();
        assert_eq!(guard(&modal, 11, None), Ok(()));
        let block = |change: fn(&mut CompositorSnapshot)| {
            let mut altered = scene.clone();
            change(&mut altered);
            assert_eq!(guard(&altered, 11, None), Err(Code::Blocked));
        };
        block(|s| s.keyboard_owner = Some(SceneTarget::Window { window_id: 12 }));
        block(|s| s.focused_window_id = None);
        block(|s| s.blocking_modal = Some(SceneTarget::Protected));
        block(|s| s.blocking_modal = Some(SceneTarget::Window { window_id: 12 }));
        block(|s| s.windows[0].focused = false);
        block(|s| s.windows[0].stashed = true);
        block(|s| s.windows[0].settling = true);
        block(|s| s.locked = true);
        block(|s| s.settling = true);
        block(|s| {
            s.overview = Some(OverviewSnapshot {
                active: true,
                ..Default::default()
            })
        });
    }

    #[test]
    fn input_pipe_reuses_only_complete_acknowledgements() {
        let mut child = Process::new("/bin/sh")
            .args([
                "-c",
                r#"for status in accepted blocked invalid; do
                read -r req || exit 1
                [ "$req" = '{"window":7,"revision":2,"dry_run":true,"keys":[[30,"shift"]]}' ] || exit 2
                printf '{"status":"%s"}\n' "$status"
            done"#,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("mock host");
        let batch = Batch {
            window: 7,
            revision: 2,
            dry_run: true,
            payload: Payload::Keys {
                keys: vec![(30, Some(Modifier::Shift))],
            },
        };
        let results = (0..4)
            .map(|_| submit(&mut child, &batch))
            .collect::<Vec<_>>();
        assert!(child.wait().expect("mock status").success());
        assert_eq!(
            results,
            [
                Ok(Some(Answer::Accepted {})),
                Ok(Some(Answer::Blocked {})),
                Ok(None),
                Err(Code::Unavailable)
            ]
        );
    }

    #[test]
    fn isolated_wait_drains_late_host_acknowledgement_before_retry() {
        let mut child = Process::new("/bin/sh")
            .args([
                "-c",
                r#"read -r req || exit 1
                /usr/bin/sleep 0.1
                echo '{"status":"advanced","virtual_ms":16}'
                read -r req || exit 2
                echo '{"status":"sampled","frame_id":42}'"#,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("mock host");
        let read = |reader: &mut dyn BufRead| read_frame::<Value>(reader, 128).ok().flatten();
        let deadline = Instant::now() + Duration::from_millis(50);
        let advance = exchange_until(&mut child, &json!({"advance_ms":16}), deadline, read);
        assert!(Instant::now() >= deadline);
        let sample = exchange(&mut child, &json!({"sample":7}), read);
        drop(child.stdin.take());
        let status = child.wait().expect("mock status");
        assert_eq!(
            advance,
            Ok(Some(json!({"status":"advanced","virtual_ms":16})))
        );
        assert_eq!(sample, Ok(Some(json!({"status":"sampled","frame_id":42}))));
        assert!(status.success());
    }

    #[test]
    fn incomplete_reply_stops_at_the_deadline() {
        let (rx, mut tx) = UnixStream::pair().expect("test socket pair");
        std::io::Write::write_all(&mut tx, b"{").expect("partial response");
        let mut reader = BufReader::new(Timed(rx, Instant::now() + Duration::from_millis(10)));
        assert!(matches!(
            read_frame::<Answer>(&mut reader,128),
            Err(kylver_protocol::automation::FrameError::Io(err)) if err.kind()==io::ErrorKind::TimedOut
        ));
    }
}
