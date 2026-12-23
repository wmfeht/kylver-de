// SPDX-License-Identifier: MIT

use super::*;
use kylver_core::{MAX_OVERVIEW_FILTER_CHARS, WorkspaceKey};
use kylver_protocol::automation::command::{After, Command, DesktopAction, Mutation, WindowAction};
use kylver_protocol::automation::read_frame;
use kylver_protocol::ipc::{Direction, OverviewAction};
use serde::Deserialize;

enum Delivery {
    Confirmed,
    Unknown,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "lowercase", deny_unknown_fields)]
enum Relocation {
    Moved {},
    Blocked {},
}

impl Isolated {
    pub(super) fn manage(&mut self, op: Op, args: Value) -> Response {
        self.require(if op == Op::WindowManage {
            "window_manage"
        } else {
            "desktop_manage"
        })?;
        self.with_history(op, args, |session, args| {
            let command = decode(Environment::Isolated, op, args)?;
            if has_fields(args, &["observation", "until", "timeout_ms"]) {
                return Err(Code::InvalidArgument);
            }
            match command {
                Command::WindowManage(cmd) => session.dispatch(&cmd, Self::manage_window),
                Command::DesktopManage(cmd) => session.dispatch(&cmd, Self::manage_desktop),
                _ => Err(Code::InvalidArgument),
            }
        })
    }

    fn dispatch<T>(
        &mut self,
        cmd: &Mutation<T>,
        run: impl FnOnce(&mut Self, &CompositorSnapshot, &T, bool) -> Result<Delivery, Code>,
    ) -> Response {
        match cmd.observe_after {
            After::None => {}
            After::Desktop => self.require("inspect")?,
            _ => return Err(Code::Unsupported),
        }
        let before = self.snapshot()?;
        let dry_run = cmd.dry_run || self.dry_run;
        if let Delivery::Unknown = run(self, &before, &cmd.operation, dry_run)? {
            return Ok(json!({"request_id":cmd.request_id,"status":"unknown"}));
        }
        let mut result = json!({"request_id":cmd.request_id,"status":if dry_run{"rehearsed"}else{"accepted"},"delivered":!dry_run});
        if cmd.observe_after == After::Desktop {
            match self.snapshot().and_then(|s| self.observation(&s)) {
                Ok(observation) => result["observation"] = observation,
                Err(code) => result["observation_error"] = json!({"code":code}),
            }
        }
        Ok(result)
    }

    fn send_control(&mut self, request: &ControlRequest, dry_run: bool) -> Result<Delivery, Code> {
        if dry_run {
            return Ok(Delivery::Confirmed);
        }
        match self.control(request) {
            Ok(_) => Ok(Delivery::Confirmed),
            Err(Code::Unavailable) => Ok(Delivery::Unknown),
            Err(code) => Err(code),
        }
    }

    fn manage_desktop(
        &mut self,
        s: &CompositorSnapshot,
        cmd: &DesktopAction,
        dry_run: bool,
    ) -> Result<Delivery, Code> {
        if self
            .check_group(s, Instant::now() + Duration::from_secs(2))?
            .is_some()
        {
            return Err(Code::Blocked);
        }
        self.send_control(&self.desktop_command(s, cmd)?, dry_run)
    }

    fn manage_window(
        &mut self,
        s: &CompositorSnapshot,
        cmd: &WindowAction,
        dry_run: bool,
    ) -> Result<Delivery, Code> {
        use WindowAction::*;
        let deadline = Instant::now() + Duration::from_secs(2);
        let dialog = self.check_group(s, deadline)?;
        let target = match cmd {
            Focus { window }
            | Close { window }
            | ToggleFloat { window }
            | Stash { window }
            | Unstash { window }
            | MoveWorkspace { window, .. }
            | MoveOutput { window, .. } => window,
        };
        let id = self.refs.resolve_window(&self.id, target)?;
        if self.apps.len() > 1 && !self.fixtures.contains(&id) {
            self.bound_application(s, id, dialog.as_ref(), deadline)?;
            if dialog.is_some_and(|d| d.leaf == id) && !matches!(cmd, Focus { .. } | Close { .. }) {
                return Err(Code::Blocked);
            }
        }
        let window = s
            .windows
            .iter()
            .find(|w| w.id == id)
            .ok_or(Code::StaleTarget)?;
        let request = match cmd {
            Focus { .. } if window.stashed => return Err(Code::Blocked),
            Focus { .. } => ControlRequest::WindowFocus { id },
            ToggleFloat { .. } => ControlRequest::WindowToggleFloat { id: Some(id) },
            Close { .. } => ControlRequest::WindowClose { id: Some(id) },
            Stash { .. } => ControlRequest::StashWindow { id: Some(id) },
            Unstash { .. } if !window.stashed => return Err(Code::Blocked),
            Unstash { .. } => ControlRequest::UnstashWindow { id: Some(id) },
            MoveWorkspace { .. } | MoveOutput { .. } => {
                return self.relocate(s, id, cmd, dry_run, deadline);
            }
        };
        self.send_control(&request, dry_run)
    }

    fn relocate(
        &mut self,
        s: &CompositorSnapshot,
        id: u64,
        cmd: &WindowAction,
        dry_run: bool,
        deadline: Instant,
    ) -> Result<Delivery, Code> {
        if self.timing != Timing::Virtual || !self.apps.is_empty() || !self.fixtures.contains(&id) {
            return Err(Code::Unsupported);
        }
        let destination = match cmd {
            WindowAction::MoveWorkspace { workspace, .. }
                if workspace.get() <= WorkspaceKey::MAX_INDEX =>
            {
                json!({"workspace":workspace})
            }
            WindowAction::MoveOutput { output, .. } => {
                json!({"output":self.topology.resolve(&self.id, output, &s.outputs)?})
            }
            _ => return Err(Code::InvalidArgument),
        };
        let request = json!({"relocate":id,"revision":s.structural_revision,"destination":destination,"dry_run":dry_run});
        let reply = input::exchange_until(&mut self.child, &request, deadline, |reader| {
            read_frame::<Relocation>(reader, 128).ok().flatten()
        })?;
        match reply {
            Some(Relocation::Moved {}) => Ok(Delivery::Confirmed),
            Some(Relocation::Blocked {}) => Err(Code::Blocked),
            None if dry_run => Err(Code::Unavailable),
            None => Ok(Delivery::Unknown),
        }
    }

    fn desktop_command(
        &self,
        s: &CompositorSnapshot,
        cmd: &DesktopAction,
    ) -> Result<ControlRequest, Code> {
        let resolve = |target: &str| self.topology.resolve(&self.id, target, &s.outputs);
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
