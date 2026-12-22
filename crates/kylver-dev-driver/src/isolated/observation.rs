// SPDX-License-Identifier: MIT

use std::io::{BufReader, Read};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use kylver_protocol::automation::{
    InputTarget, Limits, MAX_REPLY_BYTES, MAX_REQUEST_BYTES, Modal, OutcomeStrength, read_frame,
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wait {
    until: Until,
    #[serde(default = "default_timeout")]
    timeout_ms: u64,
}

fn default_timeout() -> u64 {
    Limits::default().max_wait_ms
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Until {
    settled: bool,
}

pub(super) fn snapshot(value: Value) -> Result<CompositorSnapshot, Code> {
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
    if state.max_outcome_strength != Some(OutcomeStrength::Committed) {
        return Err(Code::Unsupported);
    }
    Ok(state)
}

impl Isolated {
    pub(super) fn observation(&mut self, snapshot: &CompositorSnapshot) -> Response {
        self.require("inspect")?;
        let outputs: Vec<_> = snapshot.outputs.iter().enumerate().map(|(index,o)|json!({
            "ref":self.output(index),"active_layout":o.active_layout,"active_workspace":o.active_workspace,
            "bounds_logical":[o.x,o.y,o.width,o.height],"scale_120":o.scale_120
        })).collect();
        let windows: Vec<_> = snapshot.windows.iter().map(|w|json!({
            "ref":self.window(w.id),"app_id":w.app_id,"workspace":w.workspace_id,"floating":w.floating,"stashed":w.stashed,
            "bounds_logical":w.geometry,"focused":w.focused,
            "desired_bounds_logical":w.desired_bounds_logical,"visual_bounds_logical":w.visual_bounds_logical,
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
        if let Some(app) = &mut self.app {
            let window = self.refs.window(&self.id, app.window_id());
            result["application"] = app.observation(window, &snapshot.windows)?;
        }
        Ok(result)
    }

    pub(super) fn wait(&mut self, args: Value) -> Response {
        let wait = Wait::deserialize(args).map_err(|_| Code::InvalidArgument)?;
        if !wait.until.settled || !(1..=default_timeout()).contains(&wait.timeout_ms) {
            return Err(Code::InvalidArgument);
        }
        let deadline = Instant::now() + Duration::from_millis(wait.timeout_ms);
        let scene = wait_for_scene(deadline, || self.poll_snapshot(deadline))?;
        self.observation(&scene)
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

fn wait_for_scene(
    deadline: Instant,
    mut sample: impl FnMut() -> Result<CompositorSnapshot, Code>,
) -> Result<CompositorSnapshot, Code> {
    while Instant::now() < deadline {
        let result = sample();
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or(Code::Timeout)?;
        let scene = result?;
        if !scene.settling && scene.windows.iter().all(|w| !w.settling) {
            return Ok(scene);
        }
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    }
    Err(Code::Timeout)
}

struct DeadlineReader {
    stream: UnixStream,
    deadline: Instant,
}

impl Read for DeadlineReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or(std::io::ErrorKind::TimedOut)?;
        self.stream.set_read_timeout(Some(remaining))?;
        self.stream.read(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_scene_wait_rejects_late_settlement_and_untrusted_snapshots() {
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
        scene.blocking_modal = None;
        scene.settling = true;
        let deadline = Instant::now() + Duration::from_millis(5);
        assert_eq!(
            wait_for_scene(deadline, || Ok(scene.clone())),
            Err(Code::Timeout)
        );
        scene.settling = false;
        let deadline = Instant::now() + Duration::from_millis(5);
        assert_eq!(
            wait_for_scene(deadline, || {
                std::thread::sleep(Duration::from_millis(10));
                Ok(scene.clone())
            }),
            Err(Code::Timeout)
        );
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
        assert!(
            refs.input("fixture", Some(&SceneTarget::Protected))
                .is_none()
        );
    }
}
