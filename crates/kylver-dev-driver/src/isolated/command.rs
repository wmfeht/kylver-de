// SPDX-License-Identifier: MIT

use super::*;
use kylver_core::WorkspaceKey;
use kylver_protocol::ipc::OverviewAction;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manage {
    request_id: String,
    action: String,
    window: Option<String>,
    output: Option<String>,
    layout: Option<String>,
    workspace: Option<u32>,
    #[serde(default)]
    dry_run: bool,
    observe_after: Option<String>,
    #[serde(default = "default_strength")]
    require_strength: OutcomeStrength,
}

fn default_strength() -> OutcomeStrength {
    OutcomeStrength::Accepted
}

impl Isolated {
    pub(super) fn manage(&mut self, op: Op, args: Value) -> Response {
        self.require(if op == Op::WindowManage {
            "window_manage"
        } else {
            "desktop_manage"
        })?;
        let cmd = Manage::deserialize(&args).map_err(|_| Code::InvalidArgument)?;
        if cmd.request_id.is_empty() || cmd.request_id.len() > 128 {
            return Err(Code::InvalidArgument);
        }
        if let Some((prior_op, prior_args, result)) = self.history.get(&cmd.request_id) {
            if *prior_op != op || *prior_args != args {
                return Err(Code::RequestConflict);
            }
            return result.clone();
        }
        if self.history.len() >= 256 {
            return Err(Code::Unavailable);
        }
        let result = self.dispatch(op, &cmd);
        self.history
            .insert(cmd.request_id, (op, args, result.clone()));
        result
    }

    fn dispatch(&mut self, op: Op, cmd: &Manage) -> Response {
        if !OutcomeStrength::Accepted.supports(cmd.require_strength) {
            return Err(Code::Unsupported);
        }
        let observe = match cmd.observe_after.as_deref() {
            None | Some("none") => false,
            Some("desktop") => {
                self.require("inspect")?;
                true
            }
            _ => return Err(Code::Unsupported),
        };
        let before = self.snapshot()?;
        let request = if op == Op::WindowManage {
            self.window_command(&before, cmd)?
        } else {
            self.desktop_command(&before, cmd)?
        };
        let dry_run = cmd.dry_run || self.dry_run;
        let mut result = json!({"request_id":cmd.request_id,"status":if dry_run{"rehearsed"}else{"accepted"},"delivered":!dry_run});
        if !dry_run {
            match self.control(&request) {
                Ok(_) => {}
                Err(Code::Unavailable) => {
                    return Ok(json!({"request_id":cmd.request_id,"status":"unknown"}));
                }
                Err(code) => return Err(code),
            }
        }
        if observe {
            match self.snapshot().and_then(|s| self.observation(&s)) {
                Ok(observation) => result["observation"] = observation,
                Err(code) => result["observation_error"] = json!({"code":code}),
            }
        }
        Ok(result)
    }

    fn window_command(&self, s: &CompositorSnapshot, cmd: &Manage) -> Result<ControlRequest, Code> {
        if cmd.output.is_some() || cmd.workspace.is_some() || cmd.layout.is_some() {
            return Err(Code::InvalidArgument);
        }
        let target = cmd.window.as_deref().ok_or(Code::InvalidArgument)?;
        let id = self.refs.resolve_window(&self.id, target)?;
        let window = s
            .windows
            .iter()
            .find(|w| w.id == id)
            .ok_or(Code::StaleTarget)?;
        Ok(match cmd.action.as_str() {
            "focus" if window.stashed => return Err(Code::Blocked),
            "focus" => ControlRequest::WindowFocus { id },
            "toggle_float" => ControlRequest::WindowToggleFloat { id: Some(id) },
            "close" => ControlRequest::WindowClose { id: Some(id) },
            "stash" => ControlRequest::StashWindow { id: Some(id) },
            "unstash" if !window.stashed => return Err(Code::Blocked),
            "unstash" => ControlRequest::UnstashWindow { id: Some(id) },
            _ => return Err(Code::Unsupported),
        })
    }

    fn desktop_command(
        &self,
        s: &CompositorSnapshot,
        cmd: &Manage,
    ) -> Result<ControlRequest, Code> {
        if cmd.window.is_some() {
            return Err(Code::InvalidArgument);
        }
        let output = cmd
            .output
            .as_ref()
            .map(|target| {
                s.outputs
                    .iter()
                    .enumerate()
                    .find(|(index, _)| self.output(*index) == *target)
                    .map(|(_, o)| o.name.clone())
                    .ok_or(Code::StaleTarget)
            })
            .transpose()?;
        let layout = cmd.layout.as_deref();
        Ok(match (cmd.action.as_str(), layout, cmd.workspace, output) {
            (
                "set_layout",
                Some(id @ ("master" | "scroll" | "dwindle" | "floating")),
                None,
                Some(out),
            ) => ControlRequest::LayoutSet {
                id: id.to_owned(),
                output: Some(out),
            },
            ("cycle_layout", None, None, Some(out)) => {
                ControlRequest::LayoutCycle { output: Some(out) }
            }
            ("switch_workspace", None, Some(id @ 1..=WorkspaceKey::MAX_INDEX), Some(out)) => {
                ControlRequest::SwitchWorkspace {
                    id,
                    output: Some(out),
                }
            }
            ("overview.open", None, None, None) => ControlRequest::Overview {
                action: OverviewAction::Open,
            },
            ("overview.close", None, None, None) => ControlRequest::Overview {
                action: OverviewAction::Close { confirm: false },
            },
            ("overview.toggle", None, None, None) => ControlRequest::Overview {
                action: OverviewAction::Toggle,
            },
            _ => return Err(Code::InvalidArgument),
        })
    }
}
