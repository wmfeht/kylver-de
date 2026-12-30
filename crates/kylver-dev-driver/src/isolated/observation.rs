// SPDX-License-Identifier: MIT

use std::io::{self, BufReader, ErrorKind, Read};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use kylver_protocol::automation::{
    InputTarget, MAX_REPLY_BYTES, MAX_REQUEST_BYTES, Modal, OutcomeStrength, Timing, read_frame,
    write_frame,
};
use kylver_protocol::ipc::{CompositorSnapshot, ControlRequest, ControlResponse, SceneTarget};
use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType, connect, socket_with};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Code, Isolated, Response};

#[derive(Default)]
pub(super) struct References {
    targets: Vec<SceneTarget>,
}

impl References {
    fn bind(&mut self, session: &str, kind: &str, target: &SceneTarget) -> String {
        let index = self
            .targets
            .iter()
            .position(|t| t == target)
            .unwrap_or_else(|| {
                self.targets.push(target.clone());
                self.targets.len() - 1
            });
        format!("{kind}{session}-{index}")
    }

    pub(super) fn window(&mut self, session: &str, window_id: u64) -> String {
        self.bind(session, "w", &SceneTarget::Window { window_id })
    }

    pub(super) fn resolve_window(&self, session: &str, name: &str) -> Result<u64, Code> {
        self.targets
            .iter()
            .enumerate()
            .find_map(|(index, target)| match target {
                SceneTarget::Window { window_id } if name == format!("w{session}-{index}") => {
                    Some(*window_id)
                }
                _ => None,
            })
            .ok_or(Code::StaleTarget)
    }

    fn input(&mut self, session: &str, target: Option<&SceneTarget>) -> Option<InputTarget> {
        let target = target?;
        let (kind, prefix) = match target {
            SceneTarget::Window { .. } => ("window", "w"),
            SceneTarget::Panel { .. } => ("panel", "p"),
            SceneTarget::LayerSurface { .. } => ("layer_surface", "l"),
            SceneTarget::Overview => ("overview", "v"),
            SceneTarget::Protected => return None,
        };
        let target = self.bind(session, prefix, target);
        Some(InputTarget {
            kind: Some(kind.into()),
            surface: target.clone(),
            target,
        })
    }
}

pub(super) fn snapshot(value: Value) -> Result<CompositorSnapshot, Code> {
    snapshot_for(value, OutcomeStrength::Committed)
}

pub(super) fn snapshot_for(
    value: Value,
    expected: OutcomeStrength,
) -> Result<CompositorSnapshot, Code> {
    if !value["settling"].is_boolean() || !value["structural_revision"].is_u64() {
        return Err(Code::Unsupported);
    }
    let state = CompositorSnapshot::deserialize(value).map_err(|_| Code::Internal)?;
    if state.locked {
        return Err(Code::SessionLocked);
    }
    if [
        state.blocking_modal.as_ref(),
        state.keyboard_owner.as_ref(),
        state.pointer_target.as_ref(),
    ]
    .contains(&Some(&SceneTarget::Protected))
    {
        return Err(Code::ProtectedSurface);
    }
    if state.max_outcome_strength != Some(expected) {
        return Err(Code::Unsupported);
    }
    Ok(state)
}

impl Isolated {
    pub(super) fn observation(&mut self, snapshot: &CompositorSnapshot) -> Response {
        self.require("inspect")?;
        let outputs = snapshot.outputs.iter().enumerate().map(|(index,o)| Ok(json!({
            "ref":self.topology.reference(&self.id, index)?,"active_layout":o.active_layout,"active_workspace":o.active_workspace,
            "bounds_logical":super::output::bounds(o),"scale_120":o.scale_120,"transform":o.transform,
            "exclusive_zones":o.exclusive_zones,"usable_bounds_logical":o.usable_bounds_logical
        }))).collect::<Result<Vec<_>, Code>>()?;
        let windows: Vec<_> = snapshot.windows.iter().map(|w|json!({
            "ref":self.window(w.id),"app_id":w.app_id,"workspace":w.workspace_id,"floating":w.floating,"stashed":w.stashed,
            "output":snapshot.outputs.iter().position(|o|o.name == w.output_name).map(|index| &outputs[index]["ref"]),
            "bounds_logical":w.geometry,"focused":w.focused,
            "desired_bounds_logical":w.desired_bounds_logical,"visual_bounds_logical":w.visual_bounds_logical,
            "decoration_insets":w.decoration_insets,"content_bounds_logical":w.content_bounds_logical,
            "settling":w.settling,"modal_parent":w.modal_parent.map(|id| self.window(id))
        })).collect();
        let overview = snapshot.overview.as_ref().filter(|o| o.active);
        let overview_state = overview.map(|o| {
            let visible: Vec<_> = o.window_ids.iter().map(|&id| self.window(id)).collect();
            json!({
                "filter":o.filter_query,
                "visible_windows":visible,
                "selected_window":o.selected_window_id.map(|id| self.window(id)),
            })
        });
        let blocking_modal = self
            .refs
            .input(&self.id, snapshot.blocking_modal.as_ref())
            .map(|t| Modal {
                target: Some(t.target),
                protected: false,
            });
        let mut result = json!({
            "session":self.id,"environment":"isolated","max_outcome_strength":snapshot.max_outcome_strength,
            "outputs":outputs,"windows":windows,"focused_window":snapshot.focused_window_id.map(|id|self.window(id)),
            "keyboard_owner":self.refs.input(&self.id, snapshot.keyboard_owner.as_ref()),
            "pointer_target":self.refs.input(&self.id, snapshot.pointer_target.as_ref()),
            "blocking_modal":blocking_modal,"structural_revision":snapshot.structural_revision,
            "settling":snapshot.settling,"granted":self.grants,
            "overview":overview.is_some(),"overview_state":overview_state,"locked":false
        });
        result["timing"] = json!(self.timing);
        if self.timing != Timing::Realtime {
            result["virtual_ms"] = json!(self.virtual_ms);
        }
        let mut observations = Vec::with_capacity(self.apps.len());
        for app in &mut self.apps {
            let window = self.refs.window(&self.id, app.window_id());
            observations.push(app.observation(window, &snapshot.windows)?);
        }
        if let Some(primary) = observations.first() {
            result["application"] = primary.clone();
        }
        if observations.len() > 1 {
            result["applications"] = Value::Array(observations);
        }
        Ok(result)
    }

    pub(super) fn poll_snapshot(&mut self, deadline: Instant) -> Result<CompositorSnapshot, Code> {
        if self
            .child
            .try_wait()
            .map_err(|_| Code::Unavailable)?
            .is_some()
        {
            return Err(Code::Revoked);
        }
        let address = SocketAddrUnix::new(&self.socket).map_err(|_| Code::Unavailable)?;
        let fd = socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )
        .map_err(|_| Code::Unavailable)?;
        connect(&fd, &address).map_err(|_| Code::Unavailable)?;
        let mut stream = UnixStream::from(fd);
        write_frame(&mut stream, &ControlRequest::Status, MAX_REQUEST_BYTES)
            .map_err(|_| Code::Unavailable)?;
        stream
            .set_nonblocking(false)
            .map_err(|_| Code::Unavailable)?;
        let mut reader = BufReader::new(DeadlineReader { stream, deadline });
        match read_frame(&mut reader, MAX_REPLY_BYTES).map_err(|_| Code::Unavailable)? {
            Some(ControlResponse::Ok {
                data: Some(value), ..
            }) => snapshot(value),
            Some(ControlResponse::Err { .. }) => Err(Code::Blocked),
            _ => Err(Code::Unavailable),
        }
    }
}

struct DeadlineReader {
    stream: UnixStream,
    deadline: Instant,
}

impl Read for DeadlineReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        read_until(self.deadline, |remaining| {
            self.stream.set_read_timeout(Some(remaining))?;
            self.stream.read(buf)
        })
    }
}

fn read_until(
    deadline: Instant,
    mut read: impl FnMut(Duration) -> io::Result<usize>,
) -> io::Result<usize> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        // SO_RCVTIMEO can expire at a kernel tick before the request deadline.
        match read(remaining) {
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => continue,
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_snapshot_retries_early_socket_timeouts_only() {
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut attempts = [
            Err(ErrorKind::WouldBlock.into()),
            Err(ErrorKind::TimedOut.into()),
            Ok(42),
        ]
        .into_iter();
        let result = read_until(deadline, |remaining| {
            assert!(!remaining.is_zero() && remaining <= Duration::from_secs(1));
            attempts.next().expect("too many reads")
        });
        assert_eq!(result.expect("snapshot bytes"), 42);
        let failure = read_until(deadline, |_| Err(ErrorKind::ConnectionReset.into()));
        assert_eq!(
            failure.expect_err("connection lost").kind(),
            ErrorKind::ConnectionReset
        );
    }

    #[test]
    fn isolated_snapshot_stops_retrying_at_the_request_deadline() {
        let deadline = Instant::now() + Duration::from_millis(5);
        let result = read_until(deadline, |remaining| {
            std::thread::sleep(remaining);
            Err(ErrorKind::WouldBlock.into())
        });
        assert_eq!(
            result.expect_err("wait expired").kind(),
            ErrorKind::TimedOut
        );
    }

    #[test]
    fn isolated_scene_rejects_untrusted_snapshots() {
        let mut scene = CompositorSnapshot::default();
        assert_eq!(snapshot(json!(scene)), Err(Code::Unsupported));
        scene.max_outcome_strength = Some(OutcomeStrength::Committed);
        let mut missing = json!(scene);
        missing
            .as_object_mut()
            .expect("snapshot")
            .remove("settling");
        assert_eq!(snapshot(missing), Err(Code::Unsupported));
        scene.blocking_modal = Some(SceneTarget::Protected);
        assert_eq!(snapshot(json!(scene)), Err(Code::ProtectedSurface));
    }

    #[test]
    fn isolated_scene_references_hide_raw_ids_and_match_keyboard_target() {
        let mut refs = References::default();
        let window = refs.window("fixture", 98765);
        let target = refs
            .input("fixture", Some(&SceneTarget::Window { window_id: 98765 }))
            .expect("keyboard target");
        assert_eq!(target.target, window);
        assert!(!window.contains("98765"));
        assert_eq!(refs.resolve_window("fixture", &window), Ok(98765));
        assert_eq!(
            refs.resolve_window("other", &window),
            Err(Code::StaleTarget)
        );
        let panel = refs
            .input(
                "fixture",
                Some(&SceneTarget::Panel {
                    panel_id: "private-panel".into(),
                }),
            )
            .expect("modal");
        assert!(!json!(panel).to_string().contains("private-panel"));
        let layer = refs
            .input(
                "fixture",
                Some(&SceneTarget::LayerSurface {
                    namespace: "private-layer".into(),
                }),
            )
            .expect("layer target");
        assert_eq!(layer.kind.as_deref(), Some("layer_surface"));
        assert!(!json!(layer).to_string().contains("private-layer"));
        assert!(
            refs.input("fixture", Some(&SceneTarget::Protected))
                .is_none()
        );
    }
}
