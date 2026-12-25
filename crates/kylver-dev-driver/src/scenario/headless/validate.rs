// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};

use anyhow::{Result, ensure};
use kylver_core::{MAX_OVERVIEW_FILTER_CHARS, WorkspaceKey};
use kylver_protocol::automation::{Limits, command::DesktopAction};

use super::{
    Backend, Fault, OutputCheck, Predicate, Selector, Step, Window, WindowAction, WindowCheck,
    valid_id,
};
use crate::isolated::output::Topology;
use crate::scenario::snap;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Binding {
    Window(u8),
    Output(u8),
    StaticOutput(usize),
}

pub(super) struct Preflight {
    backend: Backend,
    initial_outputs: usize,
    multi_output_variant: bool,
    aliases: HashMap<String, Binding>,
    captures: HashSet<String>,
    closed: HashSet<u8>,
    mutations: usize,
    topology: Topology,
}

struct OverviewSpec<'a> {
    active: bool,
    filter: Option<&'a str>,
    visible: Option<&'a [String]>,
    selected: Option<&'a str>,
}

impl Preflight {
    pub(super) fn new(
        backend: Backend,
        initial_outputs: usize,
        multi_output_variant: bool,
    ) -> Self {
        Self {
            backend,
            initial_outputs,
            multi_output_variant,
            aliases: HashMap::new(),
            captures: HashSet::new(),
            closed: HashSet::new(),
            mutations: 0,
            topology: Topology::default(),
        }
    }

    pub(super) fn step(&mut self, step: &Step, clients: u8, virtual_only: bool) -> Result<()> {
        match step {
            Step::Remember { remember, alias } => self.bind(remember, alias, clients)?,
            Step::Window {
                window,
                expect_error,
            } => {
                if let Some(code) = expect_error {
                    check_error_code(code)?;
                }
                self.window_action(window, virtual_only, expect_error.as_deref())?;
                self.mutations += 1;
            }
            Step::Desktop {
                desktop,
                expect_error,
            } => {
                if let Some(code) = expect_error {
                    check_error_code(code)?;
                }
                let allow_stale = expect_error.as_deref() == Some("stale_target");
                self.desktop(desktop, allow_stale)?;
                self.mutations += 1;
            }
            Step::Fault { fault } => self.fault(fault, virtual_only)?,
            Step::Settle { settle } => ensure!(
                (1..=Limits::default().max_wait_ms).contains(&settle.timeout_ms),
                "invalid settlement deadline"
            ),
            Step::Expect { expect, message } => {
                ensure!(
                    !message.trim().is_empty() && !message.chars().any(char::is_control),
                    "invalid diagnostic"
                );
                self.predicate(expect)?;
            }
            Step::Snap { snap, alias } => match self.backend {
                Backend::Headless => {
                    anyhow::bail!(
                        "snap is rejected on backend \"headless\": placeholder pixels cannot satisfy visual assertions"
                    );
                }
                Backend::Nested => {
                    snap::validate_nested_snap(snap, alias.as_deref(), &mut self.captures)?;
                }
            },
        }
        ensure!(self.mutations <= 256, "exceeds isolated request history");
        Ok(())
    }

    fn bind(&mut self, selector: &Selector, alias: &str, clients: u8) -> Result<()> {
        let binding = match selector {
            Selector::Window { app_id } => {
                let index = (1..=clients).find(|i| *app_id == format!("org.kylver.Fixture{i}"));
                Binding::Window(
                    index.ok_or_else(|| anyhow::anyhow!("window unavailable in a variant"))?,
                )
            }
            Selector::Output(index) => {
                if *index < self.initial_outputs && self.multi_output_variant {
                    Binding::StaticOutput(*index)
                } else {
                    Binding::Output(
                        self.topology
                            .generation(*index)
                            .ok_or_else(|| anyhow::anyhow!("output unavailable"))?,
                    )
                }
            }
        };
        ensure!(
            valid_id(alias) && self.aliases.insert(alias.to_owned(), binding).is_none(),
            "invalid or duplicate alias"
        );
        Ok(())
    }

    fn window(&self, alias: &str) -> Result<u8> {
        match self.aliases.get(alias) {
            Some(Binding::Window(index)) => Ok(*index),
            _ => anyhow::bail!("unresolved window alias"),
        }
    }

    fn current_output(&self, alias: &str) -> Result<()> {
        match self.aliases.get(alias) {
            Some(Binding::Output(0) | Binding::StaticOutput(_)) => Ok(()),
            Some(Binding::Output(generation)) => {
                ensure!(
                    self.topology.generation(1) == Some(*generation),
                    "stale output alias"
                );
                Ok(())
            }
            _ => anyhow::bail!("unresolved output alias"),
        }
    }

    fn check_output_alias(&self, alias: &str, allow_stale: bool) -> Result<()> {
        if allow_stale {
            self.bound_output(alias)
        } else {
            self.current_output(alias)
        }
    }

    fn window_action(
        &mut self,
        window: &Window,
        virtual_only: bool,
        expect_error: Option<&str>,
    ) -> Result<()> {
        let allow_stale = expect_error == Some("stale_target");
        let id = self.window(&window.target)?;
        if !allow_stale {
            ensure!(!self.closed.contains(&id), "closed window alias");
        }
        match &window.action {
            WindowAction::MoveWorkspace { workspace } => {
                ensure!(virtual_only, "window moves require virtual timing");
                check_workspace(*workspace)?;
            }
            WindowAction::MoveOutput { output } => {
                ensure!(virtual_only, "window moves require virtual timing");
                self.check_output_alias(output, allow_stale)?;
            }
            WindowAction::Close {} if expect_error.is_none() => {
                self.closed.insert(id);
            }
            WindowAction::Close {}
            | WindowAction::Focus {}
            | WindowAction::ToggleFloat {}
            | WindowAction::Stash {}
            | WindowAction::Unstash {} => {}
        }
        Ok(())
    }

    fn desktop(&self, action: &DesktopAction, allow_stale: bool) -> Result<()> {
        match action {
            DesktopAction::SwitchWorkspace { output, workspace } => {
                self.check_output_alias(output, allow_stale)?;
                check_workspace(workspace.get())?;
            }
            DesktopAction::SetLayout { output, layout } => {
                self.check_output_alias(output, allow_stale)?;
                check_layout(layout)?;
            }
            DesktopAction::CycleLayout { output } => {
                self.check_output_alias(output, allow_stale)?;
            }
            DesktopAction::OverviewOpen {}
            | DesktopAction::OverviewClose {}
            | DesktopAction::OverviewToggle {} => {}
            DesktopAction::OverviewMove { direction } => ensure!(
                matches!(direction.as_str(), "left" | "right" | "up" | "down"),
                "invalid direction"
            ),
            DesktopAction::OverviewFilter { filter } => check_filter(filter)?,
            _ => anyhow::bail!("unsupported headless desktop action"),
        }
        Ok(())
    }

    fn fault(&mut self, fault: &Fault, virtual_only: bool) -> Result<()> {
        let label = if matches!(fault, Fault::Hotplug { .. }) {
            "output hotplug"
        } else {
            "fault injection"
        };
        ensure!(
            self.backend == Backend::Headless,
            "{label} requires headless backend"
        );
        ensure!(virtual_only, "{label} requires virtual timing");
        match fault {
            Fault::Hotplug { hotplug_output } => {
                ensure!(
                    !self.multi_output_variant,
                    "output hotplug is unsupported with multi-output variants"
                );
                self.topology = self
                    .topology
                    .change(*hotplug_output)
                    .ok_or_else(|| anyhow::anyhow!("invalid or excessive output transitions"))?;
            }
            Fault::SetModal { set_modal, parent } => {
                let dialog_id = self.window(set_modal)?;
                let parent_id = self.window(parent)?;
                ensure!(dialog_id != parent_id, "modal cannot parent itself");
                ensure!(
                    !self.closed.contains(&dialog_id) && !self.closed.contains(&parent_id),
                    "closed window alias"
                );
            }
            Fault::SetLocked { .. } => {}
        }
        Ok(())
    }

    fn bound_output(&self, alias: &str) -> Result<()> {
        ensure!(
            matches!(
                self.aliases.get(alias),
                Some(Binding::Output(_) | Binding::StaticOutput(_))
            ),
            "unresolved output alias"
        );
        Ok(())
    }

    fn check_overview(&self, spec: OverviewSpec<'_>) -> Result<()> {
        if let Some(filter) = spec.filter {
            check_filter(filter)?;
        }
        ensure!(
            spec.active
                || (spec.filter.is_none() && spec.visible.is_none() && spec.selected.is_none()),
            "closed overview has no properties"
        );
        self.overview_windows(spec.visible, spec.selected)
    }

    fn check_blocking_modal(&self, active: bool, target: Option<&str>) -> Result<()> {
        ensure!(
            active || target.is_none(),
            "inactive blocking modal has no target"
        );
        if let Some(alias) = target {
            self.window(alias)?;
        }
        Ok(())
    }

    fn predicate(&self, predicate: &Predicate) -> Result<()> {
        match predicate {
            Predicate::Window(check) => {
                self.window(&check.target)?;
                if let Some(alias) = &check.output {
                    self.current_output(alias)?;
                }
                if let Some(parent) = &check.modal_parent {
                    self.window(parent)?;
                }
                check.validate()?;
            }
            Predicate::Output(check) => {
                self.bound_output(&check.target)?;
                check.validate()?;
            }
            Predicate::Overview {
                active,
                filter,
                visible,
                selected,
            } => self.check_overview(OverviewSpec {
                active: *active,
                filter: filter.as_deref(),
                visible: visible.as_deref(),
                selected: selected.as_deref(),
            })?,
            Predicate::BlockingModal { active, target } => {
                self.check_blocking_modal(*active, target.as_deref())?;
            }
            Predicate::TiledNonoverlap(_) | Predicate::Settled(_) => {}
        }
        Ok(())
    }

    fn overview_windows(&self, visible: Option<&[String]>, selected: Option<&str>) -> Result<()> {
        let selected = selected.map(|alias| self.window(alias)).transpose()?;
        if let Some(windows) = visible {
            let mut seen = std::collections::HashSet::new();
            for alias in windows {
                ensure!(seen.insert(self.window(alias)?), "duplicate visible window");
            }
            ensure!(
                selected.is_none_or(|id| seen.contains(&id)),
                "selection must be visible"
            );
        }
        Ok(())
    }
}

fn check_workspace(index: u32) -> Result<()> {
    ensure!(
        (1..=WorkspaceKey::MAX_INDEX).contains(&index),
        "invalid workspace"
    );
    Ok(())
}

fn check_layout(layout: &str) -> Result<()> {
    ensure!(
        matches!(layout, "master" | "scroll" | "dwindle" | "floating"),
        "unknown layout"
    );
    Ok(())
}

fn check_filter(filter: &str) -> Result<()> {
    ensure!(
        !filter.starts_with(char::is_whitespace)
            && !filter.chars().any(char::is_control)
            && filter.chars().count() <= MAX_OVERVIEW_FILTER_CHARS,
        "invalid overview filter"
    );
    Ok(())
}

fn check_error_code(code: &str) -> Result<()> {
    ensure!(
        matches!(
            code,
            "blocked"
                | "stale_target"
                | "stale_frame"
                | "session_locked"
                | "unsupported"
                | "invalid_argument"
                | "denied"
                | "interrupted"
                | "timeout"
        ),
        "unknown expected error code `{code}`"
    );
    Ok(())
}

fn check_insets(insets: [i32; 4], label: &str) -> Result<()> {
    ensure!(insets.iter().all(|&v| v >= 0), "negative {label} insets");
    Ok(())
}

fn check_rect(rect: [i32; 4], label: &str) -> Result<()> {
    ensure!(rect[2] > 0 && rect[3] > 0, "invalid {label}");
    Ok(())
}

impl WindowCheck {
    fn has_state_properties(&self) -> bool {
        self.focused.is_some()
            || self.floating.is_some()
            || self.stashed.is_some()
            || self.workspace.is_some()
            || self.output.is_some()
            || self.modal_parent.is_some()
    }

    fn has_geometry_properties(&self) -> bool {
        self.bounds_match.is_some()
            || self.decoration_insets.is_some()
            || self.content_bounds_logical.is_some()
            || self.content_insets_consistent.is_some()
            || self.hit_target_in_content.is_some()
    }

    fn has_properties(&self) -> bool {
        self.has_state_properties() || self.has_geometry_properties()
    }

    fn validate(&self) -> Result<()> {
        let properties = self.has_properties();
        ensure!(
            properties || self.absent.is_some(),
            "empty window predicate"
        );
        ensure!(
            !properties || self.absent != Some(true),
            "absent window has no properties"
        );
        ensure!(
            self.focused != Some(true) || self.stashed != Some(true),
            "stashed windows cannot be focused"
        );
        if let Some(insets) = self.decoration_insets {
            check_insets(insets, "decoration")?;
        }
        if let Some(rect) = self.content_bounds_logical {
            check_rect(rect, "content bounds")?;
        }
        self.workspace.map_or(Ok(()), check_workspace)
    }
}

impl OutputCheck {
    fn has_properties(&self) -> bool {
        self.layout.is_some()
            || self.workspace.is_some()
            || self.scale_120.is_some()
            || self.transform.is_some()
            || self.bounds_logical.is_some()
            || self.exclusive_zones.is_some()
            || self.usable_bounds_logical.is_some()
            || self.usable_insets_consistent.is_some()
    }

    fn validate_geometry(&self) -> Result<()> {
        if let Some(scale) = self.scale_120 {
            ensure!((60..=480).contains(&scale), "invalid output scale");
        }
        if let Some(transform) = self.transform {
            ensure!(transform <= 3, "invalid output transform");
        }
        if let Some(bounds) = self.bounds_logical {
            check_rect(bounds, "output bounds")?;
        }
        if let Some(insets) = self.exclusive_zones {
            check_insets(insets, "exclusive zone")?;
        }
        if let Some(usable) = self.usable_bounds_logical {
            check_rect(usable, "usable bounds")?;
        }
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        let properties = self.has_properties();
        ensure!(
            properties || self.absent.is_some(),
            "empty output predicate"
        );
        ensure!(
            !properties || self.absent != Some(true),
            "absent output has no properties"
        );
        self.layout.as_deref().map_or(Ok(()), check_layout)?;
        self.workspace.map_or(Ok(()), check_workspace)?;
        self.validate_geometry()
    }
}
