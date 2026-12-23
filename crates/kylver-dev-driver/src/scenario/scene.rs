// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use super::headless::{OutputCheck, Predicate, Selector, WindowCheck};

#[derive(Default)]
pub(super) struct Bindings(HashMap<String, String>);

impl Bindings {
    pub fn get(&self, alias: &str) -> Result<&str> {
        self.0
            .get(alias)
            .map(String::as_str)
            .context("missing binding")
    }

    pub fn remember(&mut self, scene: &Scene, selector: &Selector, alias: &str) -> Result<()> {
        let target = match selector {
            Selector::Window { app_id } => {
                let mut windows = scene.windows.iter().filter(|w| w.app_id == *app_id);
                let window = windows.next().context("window not found")?;
                ensure!(windows.next().is_none(), "ambiguous window");
                &window.id
            }
            Selector::Output(index) => &scene.outputs.get(*index).context("output not found")?.id,
        };
        self.0.insert(alias.to_owned(), target.clone());
        Ok(())
    }
}

#[derive(Deserialize)]
pub(super) struct Scene {
    windows: Vec<Window>,
    outputs: Vec<Output>,
    settling: bool,
    overview: bool,
    overview_state: Option<Overview>,
}

#[derive(Deserialize)]
struct Window {
    #[serde(rename = "ref")]
    id: String,
    app_id: String,
    workspace: u32,
    output: Option<String>,
    focused: bool,
    floating: bool,
    stashed: bool,
    settling: bool,
    desired_bounds_logical: Option<[i32; 4]>,
    visual_bounds_logical: Option<[i32; 4]>,
}

#[derive(Deserialize)]
struct Output {
    #[serde(rename = "ref")]
    id: String,
    active_workspace: u32,
    active_layout: String,
    scale_120: u32,
    transform: u8,
    bounds_logical: [i32; 4],
}

impl Output {
    fn matches(&self, check: &OutputCheck) -> bool {
        check.absent != Some(true)
            && check.workspace.is_none_or(|v| v == self.active_workspace)
            && check
                .layout
                .as_ref()
                .is_none_or(|v| self.active_layout.strip_prefix("kylver.") == Some(v.as_str()))
            && check.scale_120.is_none_or(|v| v == self.scale_120)
            && check.transform.is_none_or(|v| v == self.transform)
            && check
                .bounds_logical
                .is_none_or(|v| v == self.bounds_logical)
    }
}

#[derive(Deserialize)]
struct Overview {
    filter: String,
    visible_windows: Vec<String>,
    selected_window: Option<String>,
}

impl Window {
    fn matches(&self, check: &WindowCheck, aliases: &Bindings) -> Result<bool> {
        let output = check
            .output
            .as_deref()
            .map(|alias| aliases.get(alias))
            .transpose()?;
        Ok(self.bounds_match(check.bounds_match)?
            && check.absent != Some(true)
            && check.focused.is_none_or(|v| v == self.focused)
            && check.floating.is_none_or(|v| v == self.floating)
            && check.stashed.is_none_or(|v| v == self.stashed)
            && check.workspace.is_none_or(|v| v == self.workspace)
            && output.is_none_or(|id| self.output.as_deref() == Some(id)))
    }

    fn bounds_match(&self, expected: Option<bool>) -> Result<bool> {
        let Some(expected) = expected else {
            return Ok(true);
        };
        let desired = bounds(self.desired_bounds_logical)?;
        let visual = bounds(self.visual_bounds_logical)?;
        Ok((desired == visual) == expected)
    }
}

impl Scene {
    pub fn matches(&self, predicate: &Predicate, aliases: &Bindings) -> Result<bool> {
        match predicate {
            Predicate::Window(check) => {
                let id = aliases.get(&check.target)?;
                match self.windows.iter().find(|w| w.id == id) {
                    Some(window) => window.matches(check, aliases),
                    None => Ok(check.absent == Some(true)),
                }
            }
            Predicate::Output(check) => {
                let id = aliases.get(&check.target)?;
                Ok(match self.outputs.iter().find(|o| o.id == id) {
                    Some(output) => output.matches(check),
                    None => check.absent == Some(true),
                })
            }
            Predicate::Overview {
                active,
                filter,
                visible,
                selected,
            } => self.overview_matches(
                *active,
                filter.as_deref(),
                visible.as_deref(),
                selected.as_deref(),
                aliases,
            ),
            Predicate::TiledNonoverlap(expected) => Ok(self.tiles_separate()? == *expected),
            Predicate::Settled(expected) => Ok(self.settled() == *expected),
        }
    }

    pub fn contains_any(&self, targets: &[String]) -> bool {
        self.windows
            .iter()
            .any(|window| targets.contains(&window.id))
    }

    pub fn settled(&self) -> bool {
        !self.settling && !self.windows.iter().any(|w| w.settling)
    }

    fn overview_matches(
        &self,
        active: bool,
        filter: Option<&str>,
        visible: Option<&[String]>,
        selected: Option<&str>,
        aliases: &Bindings,
    ) -> Result<bool> {
        if self.overview != active {
            return Ok(false);
        }
        let Some(state) = &self.overview_state else {
            return Ok(!active);
        };
        let selection = selected.map(|v| aliases.get(v)).transpose()?;
        let windows = visible
            .map(|list| {
                list.iter()
                    .map(|v| aliases.get(v))
                    .collect::<Result<Vec<_>>>()
            })
            .transpose()?;
        Ok(active
            && filter.is_none_or(|v| v == state.filter)
            && windows.is_none_or(|v| v == state.visible_windows)
            && selection.is_none_or(|v| Some(v) == state.selected_window.as_deref()))
    }

    fn tiles_separate(&self) -> Result<bool> {
        let output = self.outputs.first().context("missing output")?;
        ensure!(
            output.active_layout != "kylver.floating",
            "floating layout has no tiles"
        );
        let tiles = self
            .windows
            .iter()
            .filter(|w| {
                !w.stashed
                    && !w.floating
                    && w.workspace == output.active_workspace
                    && w.output.as_ref() == Some(&output.id)
            })
            .map(|w| bounds(w.visual_bounds_logical))
            .collect::<Result<Vec<_>>>()?;
        ensure!(tiles.len() >= 2, "expected at least two tiles");
        Ok(tiles
            .iter()
            .enumerate()
            .all(|(i, a)| tiles[..i].iter().all(|b| disjoint(*a, *b))))
    }
}

fn bounds(rect: Option<[i32; 4]>) -> Result<[i64; 4]> {
    let [x, y, w, h] = rect.context("missing geometry")?.map(i64::from);
    ensure!(w > 0 && h > 0, "empty geometry");
    Ok([x, y, x + w, y + h])
}

fn disjoint(a: [i64; 4], b: [i64; 4]) -> bool {
    a[2] <= b[0] || b[2] <= a[0] || a[3] <= b[1] || b[3] <= a[1]
}
