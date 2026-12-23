// SPDX-License-Identifier: MIT

use super::*;
use kylver_core::{MAX_OVERVIEW_FILTER_CHARS, WorkspaceKey};
use kylver_protocol::automation::command::DesktopAction;
use kylver_protocol::ipc::{Direction, OverviewAction};

#[derive(Deserialize)]
#[serde(untagged)]
enum Action {
    Desktop(DesktopAction),
    Window(Window),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Window {
    action: String,
    window: String,
}

#[derive(Deserialize)]
struct Manage {
    request_id: String,
    #[serde(flatten)]
    action: Action,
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
        self.with_history(op, args, |session, args| {
            let cmd = Manage::deserialize(args).map_err(|_| Code::InvalidArgument)?;
            session.dispatch(op, &cmd)
        })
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
        let deadline = Instant::now() + Duration::from_secs(2);
        let dialog = self.check_group(&before, deadline)?;
        let request = match (op, &cmd.action) {
            (Op::WindowManage, Action::Window(window)) => {
                self.window_command(&before, window, dialog.as_ref(), deadline)?
            }
            (Op::DesktopManage, Action::Desktop(desktop)) => {
                if dialog.is_some() {
                    return Err(Code::Blocked);
                }
                self.desktop_command(&before, desktop)?
            }
            _ => return Err(Code::InvalidArgument),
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

    fn window_command(
        &mut self,
        s: &CompositorSnapshot,
        cmd: &Window,
        dialog: Option<&app::DialogChain>,
        deadline: Instant,
    ) -> Result<ControlRequest, Code> {
        let id = self.refs.resolve_window(&self.id, &cmd.window)?;
        if self.apps.len() > 1 && !self.fixtures.contains(&id) {
            self.bound_application(s, id, dialog, deadline)?;
            if dialog.is_some_and(|d| d.leaf == id)
                && !matches!(cmd.action.as_str(), "focus" | "close")
            {
                return Err(Code::Blocked);
            }
        }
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
        cmd: &DesktopAction,
    ) -> Result<ControlRequest, Code> {
        let resolve = |target: &str| {
            s.outputs
                .iter()
                .enumerate()
                .find(|(index, _)| self.output(*index) == target)
                .map(|(_, o)| o.name.clone())
                .ok_or(Code::StaleTarget)
        };
        Ok(match cmd {
            DesktopAction::SetLayout { layout, output } => {
                if !matches!(
                    layout.as_str(),
                    "master" | "scroll" | "dwindle" | "floating"
                ) {
                    return Err(Code::InvalidArgument);
                }
                ControlRequest::LayoutSet {
                    id: layout.clone(),
                    output: Some(resolve(output)?),
                }
            }
            DesktopAction::CycleLayout { output } => ControlRequest::LayoutCycle {
                output: Some(resolve(output)?),
            },
            DesktopAction::SwitchWorkspace { workspace, output } => {
                if workspace.get() > WorkspaceKey::MAX_INDEX {
                    return Err(Code::InvalidArgument);
                }
                ControlRequest::SwitchWorkspace {
                    id: workspace.get(),
                    output: Some(resolve(output)?),
                }
            }
            _ => ControlRequest::Overview {
                action: overview_command(s, cmd)?,
            },
        })
    }
}

fn overview_command(s: &CompositorSnapshot, cmd: &DesktopAction) -> Result<OverviewAction, Code> {
    let action = match cmd {
        DesktopAction::OverviewOpen {} => return Ok(OverviewAction::Open),
        DesktopAction::OverviewClose {} => return Ok(OverviewAction::Close { confirm: false }),
        DesktopAction::OverviewToggle {} => return Ok(OverviewAction::Toggle),
        DesktopAction::OverviewFilter { filter } => {
            if filter.starts_with(char::is_whitespace)
                || filter.chars().any(char::is_control)
                || filter.chars().count() > MAX_OVERVIEW_FILTER_CHARS
            {
                return Err(Code::InvalidArgument);
            }
            OverviewAction::SetFilter {
                query: filter.clone(),
            }
        }
        DesktopAction::OverviewMove { direction } => OverviewAction::MoveSelection {
            direction: match direction.as_str() {
                "left" => Direction::Left,
                "right" => Direction::Right,
                "up" => Direction::Up,
                "down" => Direction::Down,
                _ => return Err(Code::InvalidArgument),
            },
        },
        _ => return Err(Code::Unsupported),
    };
    if !s.overview.as_ref().is_some_and(|o| o.active) {
        return Err(Code::Blocked);
    }
    Ok(action)
}
