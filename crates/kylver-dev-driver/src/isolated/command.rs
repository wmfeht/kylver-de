// SPDX-License-Identifier: MIT

use super::app::DialogChain;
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
        self.validate_observe_after(&cmd.observe_after)?;
        let before = self.snapshot()?;
        let dry_run = cmd.dry_run || self.dry_run;
        if let Delivery::Unknown = run(self, &before, &cmd.operation, dry_run)? {
            return Ok(json!({"request_id":cmd.request_id,"status":"unknown"}));
        }
        let status = if dry_run { "rehearsed" } else { "accepted" };
        let mut result = json!({"request_id":cmd.request_id,"status":status,"delivered":!dry_run});
        if cmd.observe_after == After::Desktop {
            self.attach_observation(&mut result);
        }
        Ok(result)
    }

    fn validate_observe_after(&self, observe_after: &After) -> Result<(), Code> {
        match observe_after {
            After::None => Ok(()),
            After::Desktop => self.require("inspect"),
            _ => Err(Code::Unsupported),
        }
    }

    fn attach_observation(&mut self, result: &mut Value) {
        match self.snapshot().and_then(|s| self.observation(&s)) {
            Ok(observation) => result["observation"] = observation,
            Err(code) => result["observation_error"] = json!({"code":code}),
        }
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
        if s.locked {
            return Err(Code::SessionLocked);
        }
        if s.blocking_modal.is_some()
            || self
                .check_group(s, Instant::now() + Duration::from_secs(2))?
                .is_some()
        {
            return Err(Code::Blocked);
        }
        self.send_control(&self.desktop_command(s, cmd)?, dry_run)
    }
}

fn target_window_ref(cmd: &WindowAction) -> &str {
    use WindowAction::*;
    match cmd {
        Focus { window }
        | Close { window }
        | ToggleFloat { window }
        | Stash { window }
        | Unstash { window }
        | MoveWorkspace { window, .. }
        | MoveOutput { window, .. } => window,
    }
}

fn is_modal_allowed_action(cmd: &WindowAction) -> bool {
    matches!(cmd, WindowAction::Focus { .. } | WindowAction::Close { .. })
}

fn is_relocation(cmd: &WindowAction) -> bool {
    matches!(
        cmd,
        WindowAction::MoveWorkspace { .. } | WindowAction::MoveOutput { .. }
    )
}

fn check_non_window_modal(s: &CompositorSnapshot) -> Result<(), Code> {
    if matches!(
        s.blocking_modal,
        Some(ref modal) if !matches!(modal, kylver_protocol::ipc::SceneTarget::Window { .. })
    ) {
        return Err(Code::Blocked);
    }
    Ok(())
}

fn is_bound_root_modal(
    s: &CompositorSnapshot,
    modal: &kylver_protocol::ipc::SceneTarget,
    app_roots: &[u64],
) -> bool {
    let kylver_protocol::ipc::SceneTarget::Window { window_id } = modal else {
        return false;
    };
    app_roots.contains(window_id)
        && s.windows
            .iter()
            .any(|w| w.id == *window_id && w.modal_parent.is_none())
}

fn check_blocking_modal(
    s: &CompositorSnapshot,
    id: u64,
    cmd: &WindowAction,
    app_roots: &[u64],
) -> Result<(), Code> {
    let Some(modal) = &s.blocking_modal else {
        return Ok(());
    };
    let is_modal = *modal == kylver_protocol::ipc::SceneTarget::Window { window_id: id };
    if is_modal {
        return if is_modal_allowed_action(cmd) {
            Ok(())
        } else {
            Err(Code::Blocked)
        };
    }
    if is_bound_root_modal(s, modal, app_roots) {
        return Ok(());
    }
    Err(Code::Blocked)
}

fn require_stashed(stashed: bool, expected: bool) -> Result<(), Code> {
    if stashed != expected {
        return Err(Code::Blocked);
    }
    Ok(())
}

fn build_window_request(
    window: &kylver_protocol::ipc::WindowSummary,
    cmd: &WindowAction,
) -> Result<ControlRequest, Code> {
    use WindowAction::*;
    let id = window.id;
    Ok(match cmd {
        Focus { .. } => {
            require_stashed(window.stashed, false)?;
            ControlRequest::WindowFocus { id }
        }
        ToggleFloat { .. } => ControlRequest::WindowToggleFloat { id: Some(id) },
        Close { .. } => ControlRequest::WindowClose { id: Some(id) },
        Stash { .. } => ControlRequest::StashWindow { id: Some(id) },
        Unstash { .. } => {
            require_stashed(window.stashed, true)?;
            ControlRequest::UnstashWindow { id: Some(id) }
        }
        MoveWorkspace { .. } | MoveOutput { .. } => return Err(Code::Unsupported),
    })
}

fn map_relocation_reply(reply: Option<Relocation>, dry_run: bool) -> Result<Delivery, Code> {
    match reply {
        Some(Relocation::Moved {}) => Ok(Delivery::Confirmed),
        Some(Relocation::Blocked {}) => Err(Code::Blocked),
        None if dry_run => Err(Code::Unavailable),
        None => Ok(Delivery::Unknown),
    }
}

struct RelocateArgs<'a> {
    id: u64,
    cmd: &'a WindowAction,
    dry_run: bool,
    deadline: Instant,
}

struct WindowAccess<'a> {
    id: u64,
    cmd: &'a WindowAction,
    dialog: Option<&'a DialogChain>,
    deadline: Instant,
}

impl Isolated {
    fn can_relocate(&self, id: u64) -> bool {
        self.timing == Timing::Virtual && self.apps.is_empty() && self.fixtures.contains(&id)
    }

    fn validate_app_window(
        &mut self,
        s: &CompositorSnapshot,
        access: &WindowAccess<'_>,
    ) -> Result<(), Code> {
        if self.apps.len() <= 1 || self.fixtures.contains(&access.id) {
            return Ok(());
        }
        self.bound_application(s, access.id, access.dialog, access.deadline)?;
        if access.dialog.is_some_and(|d| d.leaf == access.id)
            && !is_modal_allowed_action(access.cmd)
        {
            return Err(Code::Blocked);
        }
        Ok(())
    }

    fn manage_window(
        &mut self,
        s: &CompositorSnapshot,
        cmd: &WindowAction,
        dry_run: bool,
    ) -> Result<Delivery, Code> {
        if s.locked {
            return Err(Code::SessionLocked);
        }
        check_non_window_modal(s)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        let dialog = self.check_group(s, deadline)?;
        let id = self.refs.resolve_window(&self.id, target_window_ref(cmd))?;
        let access = WindowAccess {
            id,
            cmd,
            dialog: dialog.as_ref(),
            deadline,
        };
        self.validate_app_window(s, &access)?;
        let app_roots: Vec<u64> = self.apps.iter().map(|a| a.window_id()).collect();
        check_blocking_modal(s, id, cmd, &app_roots)?;
        let window = s
            .windows
            .iter()
            .find(|w| w.id == id)
            .ok_or(Code::StaleTarget)?;
        if is_relocation(cmd) {
            return self.relocate(
                s,
                RelocateArgs {
                    id,
                    cmd,
                    dry_run,
                    deadline,
                },
            );
        }
        let request = build_window_request(window, cmd)?;
        self.send_control(&request, dry_run)
    }

    fn relocation_destination(
        &self,
        s: &CompositorSnapshot,
        cmd: &WindowAction,
    ) -> Result<Value, Code> {
        match cmd {
            WindowAction::MoveWorkspace { workspace, .. } => {
                Ok(json!({"workspace": valid_workspace(workspace.get())?}))
            }
            WindowAction::MoveOutput { output, .. } => {
                Ok(json!({"output": self.topology.resolve(&self.id, output, &s.outputs)?}))
            }
            _ => Err(Code::InvalidArgument),
        }
    }

    fn relocate(
        &mut self,
        s: &CompositorSnapshot,
        args: RelocateArgs<'_>,
    ) -> Result<Delivery, Code> {
        if !self.can_relocate(args.id) {
            return Err(Code::Unsupported);
        }
        let destination = self.relocation_destination(s, args.cmd)?;
        let request = json!({
            "relocate": args.id,
            "revision": s.structural_revision,
            "destination": destination,
            "dry_run": args.dry_run
        });
        let reply = input::exchange_until(&mut self.child, &request, args.deadline, |reader| {
            read_frame::<Relocation>(reader, 128).ok().flatten()
        })?;
        map_relocation_reply(reply, args.dry_run)
    }

    fn desktop_command(
        &self,
        s: &CompositorSnapshot,
        cmd: &DesktopAction,
    ) -> Result<ControlRequest, Code> {
        let resolve = |target: &str| self.topology.resolve(&self.id, target, &s.outputs);
        Ok(match cmd {
            DesktopAction::SetLayout { layout, output } => ControlRequest::LayoutSet {
                id: valid_layout(layout)?,
                output: Some(resolve(output)?),
            },
            DesktopAction::CycleLayout { output } => ControlRequest::LayoutCycle {
                output: Some(resolve(output)?),
            },
            DesktopAction::SwitchWorkspace { workspace, output } => {
                ControlRequest::SwitchWorkspace {
                    id: valid_workspace(workspace.get())?,
                    output: Some(resolve(output)?),
                }
            }
            _ => ControlRequest::Overview {
                action: overview_command(s, cmd)?,
            },
        })
    }
}

fn valid_layout(layout: &str) -> Result<String, Code> {
    if !matches!(layout, "master" | "scroll" | "dwindle" | "floating") {
        return Err(Code::InvalidArgument);
    }
    Ok(layout.to_owned())
}

fn valid_workspace(workspace: u32) -> Result<u32, Code> {
    if workspace > WorkspaceKey::MAX_INDEX {
        return Err(Code::InvalidArgument);
    }
    Ok(workspace)
}

fn valid_overview_filter(filter: &str) -> bool {
    !filter.starts_with(char::is_whitespace)
        && !filter.chars().any(char::is_control)
        && filter.chars().count() <= MAX_OVERVIEW_FILTER_CHARS
}

fn parse_direction(direction: &str) -> Result<Direction, Code> {
    const DIRECTIONS: [(&str, Direction); 4] = [
        ("left", Direction::Left),
        ("right", Direction::Right),
        ("up", Direction::Up),
        ("down", Direction::Down),
    ];
    DIRECTIONS
        .iter()
        .find(|(name, _)| *name == direction)
        .map(|(_, dir)| *dir)
        .ok_or(Code::InvalidArgument)
}

fn overview_filter_action(filter: &str) -> Result<OverviewAction, Code> {
    if !valid_overview_filter(filter) {
        return Err(Code::InvalidArgument);
    }
    Ok(OverviewAction::SetFilter {
        query: filter.to_owned(),
    })
}

fn require_overview_active(s: &CompositorSnapshot) -> Result<(), Code> {
    if !s.overview.as_ref().is_some_and(|o| o.active) {
        return Err(Code::Blocked);
    }
    Ok(())
}

fn overview_command(s: &CompositorSnapshot, cmd: &DesktopAction) -> Result<OverviewAction, Code> {
    let action = match cmd {
        DesktopAction::OverviewOpen {} => return Ok(OverviewAction::Open),
        DesktopAction::OverviewClose {} => return Ok(OverviewAction::Close { confirm: false }),
        DesktopAction::OverviewToggle {} => return Ok(OverviewAction::Toggle),
        DesktopAction::OverviewFilter { filter } => overview_filter_action(filter)?,
        DesktopAction::OverviewMove { direction } => OverviewAction::MoveSelection {
            direction: parse_direction(direction)?,
        },
        _ => return Err(Code::Unsupported),
    };
    require_overview_active(s)?;
    Ok(action)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_protocol::ipc::{SceneTarget, WindowSummary};

    fn focus(window: &str) -> WindowAction {
        WindowAction::Focus {
            window: window.into(),
        }
    }

    fn stash(window: &str) -> WindowAction {
        WindowAction::Stash {
            window: window.into(),
        }
    }

    #[test]
    fn bound_root_parentless_modal_allows_focusing_another_window() {
        let snapshot = CompositorSnapshot {
            blocking_modal: Some(SceneTarget::Window { window_id: 1 }),
            windows: vec![
                WindowSummary {
                    id: 1,
                    modal_parent: None,
                    ..Default::default()
                },
                WindowSummary {
                    id: 2,
                    modal_parent: None,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let app_roots = [1, 2];
        assert_eq!(
            check_blocking_modal(&snapshot, 2, &focus("w2"), &app_roots),
            Ok(())
        );
        assert_eq!(
            check_blocking_modal(&snapshot, 1, &stash("w1"), &app_roots),
            Err(Code::Blocked)
        );
    }

    #[test]
    fn unowned_missing_and_non_window_modals_fail_closed() {
        let windows = vec![
            WindowSummary {
                id: 1,
                modal_parent: None,
                ..Default::default()
            },
            WindowSummary {
                id: 2,
                modal_parent: None,
                ..Default::default()
            },
        ];
        for modal in [
            SceneTarget::Panel {
                panel_id: "modal".into(),
            },
            SceneTarget::Protected,
            SceneTarget::Overview,
        ] {
            let snapshot = CompositorSnapshot {
                blocking_modal: Some(modal),
                windows: windows.clone(),
                ..Default::default()
            };
            assert_eq!(check_non_window_modal(&snapshot), Err(Code::Blocked));
            assert_eq!(
                check_blocking_modal(&snapshot, 2, &focus("w2"), &[1, 2]),
                Err(Code::Blocked)
            );
        }

        let missing = CompositorSnapshot {
            blocking_modal: Some(SceneTarget::Window { window_id: 99 }),
            windows: windows.clone(),
            ..Default::default()
        };
        assert_eq!(check_non_window_modal(&missing), Ok(()));
        assert_eq!(
            check_blocking_modal(&missing, 2, &focus("w2"), &[1, 2, 99]),
            Err(Code::Blocked)
        );

        let unowned = CompositorSnapshot {
            blocking_modal: Some(SceneTarget::Window { window_id: 1 }),
            windows,
            ..Default::default()
        };
        assert_eq!(check_non_window_modal(&unowned), Ok(()));
        assert_eq!(
            check_blocking_modal(&unowned, 2, &focus("w2"), &[]),
            Err(Code::Blocked)
        );
        assert_eq!(
            check_blocking_modal(&unowned, 2, &focus("w2"), &[2]),
            Err(Code::Blocked)
        );
    }

    #[test]
    fn owned_modal_blocks_other_windows_and_non_dismiss_actions() {
        let snapshot = CompositorSnapshot {
            blocking_modal: Some(SceneTarget::Window { window_id: 2 }),
            windows: vec![
                WindowSummary {
                    id: 1,
                    modal_parent: None,
                    ..Default::default()
                },
                WindowSummary {
                    id: 2,
                    modal_parent: Some(1),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let app_roots = [1];
        assert_eq!(
            check_blocking_modal(&snapshot, 1, &focus("w1"), &app_roots),
            Err(Code::Blocked)
        );
        assert_eq!(
            check_blocking_modal(&snapshot, 2, &focus("w2"), &app_roots),
            Ok(())
        );
        assert_eq!(
            check_blocking_modal(&snapshot, 2, &stash("w2"), &app_roots),
            Err(Code::Blocked)
        );
    }
}
