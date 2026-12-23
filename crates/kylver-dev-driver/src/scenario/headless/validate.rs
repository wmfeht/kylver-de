// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use anyhow::{Result, ensure};
use kylver_core::{MAX_OVERVIEW_FILTER_CHARS, WorkspaceKey};
use kylver_protocol::automation::{Limits, command::DesktopAction};

use super::{Predicate, Selector, Step, valid_id};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Binding {
    Window(u8),
    Output,
}

#[derive(Default)]
pub(super) struct Preflight {
    aliases: HashMap<String, Binding>,
    mutations: usize,
}

impl Preflight {
    pub(super) fn step(&mut self, step: &Step, clients: u8) -> Result<()> {
        match step {
            Step::Remember { remember, alias } => self.bind(remember, alias, clients)?,
            Step::Window { window } => {
                self.window(&window.target)?;
                self.mutations += 1;
            }
            Step::Desktop { desktop } => {
                self.desktop(desktop)?;
                self.mutations += 1;
            }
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
            Selector::Output(0) => Binding::Output,
            Selector::Output(_) => anyhow::bail!("only output 0 is available"),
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

    fn output(&self, alias: &str) -> Result<()> {
        ensure!(
            self.aliases.get(alias) == Some(&Binding::Output),
            "unresolved output alias"
        );
        Ok(())
    }

    fn desktop(&self, action: &DesktopAction) -> Result<()> {
        match action {
            DesktopAction::SwitchWorkspace { output, workspace } => {
                self.output(output)?;
                check_workspace(workspace.get())?;
            }
            DesktopAction::SetLayout { output, layout } => {
                self.output(output)?;
                check_layout(layout)?;
            }
            DesktopAction::CycleLayout { output } => self.output(output)?,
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

    fn predicate(&self, predicate: &Predicate) -> Result<()> {
        match predicate {
            Predicate::Window {
                target,
                focused,
                floating,
                stashed,
                absent,
                bounds_match,
            } => {
                self.window(target)?;
                let checks = [focused, floating, stashed, bounds_match]
                    .iter()
                    .any(|v| v.is_some());
                ensure!(checks || absent.is_some(), "empty window predicate");
                ensure!(
                    !checks || *absent != Some(true),
                    "absent window has no properties"
                );
                ensure!(
                    *focused != Some(true) || *stashed != Some(true),
                    "stashed windows cannot be focused"
                );
            }
            Predicate::Output {
                target,
                layout,
                workspace,
            } => {
                self.output(target)?;
                ensure!(
                    layout.is_some() || workspace.is_some(),
                    "empty output predicate"
                );
                if let Some(layout) = layout {
                    check_layout(layout)?;
                }
                if let Some(workspace) = workspace {
                    check_workspace(*workspace)?;
                }
            }
            Predicate::Overview {
                active,
                filter,
                visible,
                selected,
            } => {
                if let Some(filter) = filter {
                    check_filter(filter)?;
                }
                ensure!(
                    *active || (filter.is_none() && visible.is_none() && selected.is_none()),
                    "closed overview has no properties"
                );
                self.overview_windows(visible.as_deref(), selected.as_deref())?;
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
