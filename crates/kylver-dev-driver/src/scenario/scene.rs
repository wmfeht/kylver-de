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
    #[serde(default)]
    blocking_modal: Option<ModalRef>,
}

#[derive(Deserialize)]
struct ModalRef {
    #[serde(rename = "ref")]
    target: Option<String>,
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
    #[serde(default)]
    decoration_insets: Option<[i32; 4]>,
    #[serde(default)]
    content_bounds_logical: Option<[i32; 4]>,
    #[serde(default)]
    modal_parent: Option<String>,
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
    #[serde(default)]
    exclusive_zones: Option<[i32; 4]>,
    #[serde(default)]
    usable_bounds_logical: Option<[i32; 4]>,
}

impl Output {
    fn matches(&self, check: &OutputCheck) -> Result<bool> {
        Ok(self.metadata_matches(check) && self.geometry_matches(check)?)
    }

    fn metadata_matches(&self, check: &OutputCheck) -> bool {
        check.absent != Some(true)
            && check.workspace.is_none_or(|v| v == self.active_workspace)
            && check
                .layout
                .as_ref()
                .is_none_or(|v| self.active_layout.strip_prefix("kylver.") == Some(v.as_str()))
            && check.scale_120.is_none_or(|v| v == self.scale_120)
            && check.transform.is_none_or(|v| v == self.transform)
    }

    fn geometry_matches(&self, check: &OutputCheck) -> Result<bool> {
        Ok(check
            .bounds_logical
            .is_none_or(|v| v == self.bounds_logical)
            && check
                .exclusive_zones
                .is_none_or(|v| self.exclusive_zones == Some(v))
            && check
                .usable_bounds_logical
                .is_none_or(|v| self.usable_bounds_logical == Some(v))
            && self.usable_consistent(check.usable_insets_consistent)?)
    }

    fn usable_consistent(&self, expected: Option<bool>) -> Result<bool> {
        let Some(expected) = expected else {
            return Ok(true);
        };
        let insets = self.exclusive_zones.context("missing exclusive_zones")?;
        ensure!(
            insets.iter().all(|&v| v >= 0),
            "negative exclusive_zones insets"
        );
        let usable = self
            .usable_bounds_logical
            .context("missing usable_bounds_logical")?;
        let consistent = has_positive_size(self.bounds_logical)
            && has_positive_size(usable)
            && inset_rect(self.bounds_logical, insets) == Some(usable);
        Ok(consistent == expected)
    }
}

struct OverviewCheck<'a> {
    active: bool,
    filter: Option<&'a str>,
    visible: Option<&'a [String]>,
    selected: Option<&'a str>,
}
#[derive(Deserialize)]
struct Overview {
    filter: String,
    visible_windows: Vec<String>,
    selected_window: Option<String>,
}

impl Window {
    fn matches(&self, check: &WindowCheck, outputs: &[Output], aliases: &Bindings) -> Result<bool> {
        Ok(self.state_matches(check)
            && self.relations_match(check, aliases)?
            && self.geometry_matches(check, outputs)?)
    }

    fn state_matches(&self, check: &WindowCheck) -> bool {
        check.absent != Some(true)
            && check.focused.is_none_or(|v| v == self.focused)
            && check.floating.is_none_or(|v| v == self.floating)
            && check.stashed.is_none_or(|v| v == self.stashed)
            && check.workspace.is_none_or(|v| v == self.workspace)
    }

    fn relations_match(&self, check: &WindowCheck, aliases: &Bindings) -> Result<bool> {
        let output = check
            .output
            .as_deref()
            .map(|alias| aliases.get(alias))
            .transpose()?;
        let parent = check
            .modal_parent
            .as_deref()
            .map(|alias| aliases.get(alias))
            .transpose()?;
        Ok(output.is_none_or(|id| self.output.as_deref() == Some(id))
            && parent.is_none_or(|id| self.modal_parent.as_deref() == Some(id)))
    }

    fn geometry_matches(&self, check: &WindowCheck, outputs: &[Output]) -> Result<bool> {
        Ok(self.bounds_match(check.bounds_match)?
            && self.insets_consistent(check.content_insets_consistent)?
            && self.hit_target_valid(check.hit_target_in_content, outputs)?
            && check
                .decoration_insets
                .is_none_or(|v| self.decoration_insets == Some(v))
            && check
                .content_bounds_logical
                .is_none_or(|v| self.content_bounds_logical == Some(v)))
    }

    fn bounds_match(&self, expected: Option<bool>) -> Result<bool> {
        let Some(expected) = expected else {
            return Ok(true);
        };
        let desired = bounds(self.desired_bounds_logical)?;
        let visual = bounds(self.visual_bounds_logical)?;
        Ok((desired == visual) == expected)
    }

    fn insets_consistent(&self, expected: Option<bool>) -> Result<bool> {
        let Some(expected) = expected else {
            return Ok(true);
        };
        let outer = self
            .visual_bounds_logical
            .context("missing visual_bounds_logical")?;
        let insets = self
            .decoration_insets
            .context("missing decoration_insets")?;
        ensure!(insets.iter().all(|&v| v >= 0), "negative decoration_insets");
        let content = self
            .content_bounds_logical
            .context("missing content_bounds_logical")?;
        let consistent = has_positive_size(outer)
            && has_positive_size(content)
            && inset_rect(outer, insets) == Some(content);
        Ok(consistent == expected)
    }

    fn hit_target_valid(&self, expected: Option<bool>, outputs: &[Output]) -> Result<bool> {
        let Some(expected) = expected else {
            return Ok(true);
        };
        let visual = bounds(self.visual_bounds_logical)?;
        let content = bounds(self.content_bounds_logical)?;
        let cx = content[0] + (content[2] - content[0]) / 2;
        let cy = content[1] + (content[3] - content[1]) / 2;
        let inside_visual = contains_point(visual, cx, cy) && contains_rect(visual, content);
        let output_id = self.output.as_deref().context("missing window output")?;
        let output = outputs
            .iter()
            .find(|o| o.id == output_id)
            .context("window output missing from scene")?;
        let usable = bounds(Some(
            output
                .usable_bounds_logical
                .context("missing usable_bounds_logical")?,
        ))?;
        let inside_usable = contains_point(usable, cx, cy);
        Ok((inside_visual && inside_usable) == expected)
    }
}

impl Scene {
    pub fn matches(&self, predicate: &Predicate, aliases: &Bindings) -> Result<bool> {
        match predicate {
            Predicate::Window(check) => {
                let id = aliases.get(&check.target)?;
                match self.windows.iter().find(|w| w.id == id) {
                    Some(window) => window.matches(check, &self.outputs, aliases),
                    None => Ok(check.absent == Some(true)),
                }
            }
            Predicate::Output(check) => {
                let id = aliases.get(&check.target)?;
                match self.outputs.iter().find(|o| o.id == id) {
                    Some(output) => output.matches(check),
                    None => Ok(check.absent == Some(true)),
                }
            }
            Predicate::Overview {
                active,
                filter,
                visible,
                selected,
            } => self.overview_matches(
                OverviewCheck {
                    active: *active,
                    filter: filter.as_deref(),
                    visible: visible.as_deref(),
                    selected: selected.as_deref(),
                },
                aliases,
            ),
            Predicate::BlockingModal { active, target } => {
                self.modal_matches(*active, target.as_deref(), aliases)
            }
            Predicate::TiledNonoverlap(expected) => Ok(self.tiles_separate()? == *expected),
            Predicate::Settled(expected) => Ok(self.settled() == *expected),
        }
    }

    fn modal_matches(
        &self,
        active: bool,
        target: Option<&str>,
        aliases: &Bindings,
    ) -> Result<bool> {
        let current = self
            .blocking_modal
            .as_ref()
            .and_then(|m| m.target.as_deref());
        if active != current.is_some() {
            return Ok(false);
        }
        let Some(alias) = target else {
            return Ok(true);
        };
        let expected = aliases.get(alias)?;
        Ok(current == Some(expected))
    }

    pub fn contains_any(&self, targets: &[String]) -> bool {
        self.windows
            .iter()
            .any(|window| targets.contains(&window.id))
    }

    pub fn settled(&self) -> bool {
        !self.settling && !self.windows.iter().any(|w| w.settling)
    }

    fn overview_matches(&self, check: OverviewCheck<'_>, aliases: &Bindings) -> Result<bool> {
        if self.overview != check.active {
            return Ok(false);
        }
        let Some(state) = &self.overview_state else {
            return Ok(!check.active);
        };
        let selection = check.selected.map(|v| aliases.get(v)).transpose()?;
        let windows = check
            .visible
            .map(|list| {
                list.iter()
                    .map(|v| aliases.get(v))
                    .collect::<Result<Vec<_>>>()
            })
            .transpose()?;
        Ok(check.active
            && check.filter.is_none_or(|v| v == state.filter)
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

fn has_positive_size(rect: [i32; 4]) -> bool {
    rect[2] > 0 && rect[3] > 0
}

fn inset_rect(outer: [i32; 4], insets: [i32; 4]) -> Option<[i32; 4]> {
    if !has_positive_size(outer) || insets.iter().any(|&v| v < 0) {
        return None;
    }
    let [x, y, w, h] = outer.map(i64::from);
    let [top, right, bottom, left] = insets.map(i64::from);
    if w <= left + right || h <= top + bottom {
        return None;
    }
    let nx = i32::try_from(x + left).ok()?;
    let ny = i32::try_from(y + top).ok()?;
    let nw = i32::try_from(w - left - right).ok()?;
    let nh = i32::try_from(h - top - bottom).ok()?;
    Some([nx, ny, nw, nh])
}

fn contains_point(rect: [i64; 4], x: i64, y: i64) -> bool {
    x >= rect[0] && x < rect[2] && y >= rect[1] && y < rect[3]
}

fn contains_rect(outer: [i64; 4], inner: [i64; 4]) -> bool {
    inner[0] >= outer[0] && inner[1] >= outer[1] && inner[2] <= outer[2] && inner[3] <= outer[3]
}

fn disjoint(a: [i64; 4], b: [i64; 4]) -> bool {
    a[2] <= b[0] || b[2] <= a[0] || a[3] <= b[1] || b[3] <= a[1]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_output(id: &str, usable: Option<[i32; 4]>, exclusive: Option<[i32; 4]>) -> Output {
        Output {
            id: id.to_owned(),
            active_workspace: 1,
            active_layout: "kylver.dwindle".to_owned(),
            scale_120: 120,
            transform: 0,
            bounds_logical: [0, 0, 1440, 900],
            exclusive_zones: exclusive,
            usable_bounds_logical: usable,
        }
    }

    fn sample_window(output: Option<&str>, insets: Option<[i32; 4]>) -> Window {
        Window {
            id: "w1".to_owned(),
            app_id: "org.kylver.Fixture1".to_owned(),
            workspace: 1,
            output: output.map(str::to_owned),
            focused: true,
            floating: false,
            stashed: false,
            settling: false,
            desired_bounds_logical: Some([0, 32, 720, 868]),
            visual_bounds_logical: Some([0, 32, 720, 868]),
            decoration_insets: insets,
            content_bounds_logical: Some([2, 60, 716, 838]),
            modal_parent: None,
        }
    }

    #[test]
    fn hit_target_valid_requires_window_output_and_usable_bounds() {
        let win_no_output = sample_window(None, Some([28, 2, 2, 2]));
        let err = win_no_output
            .hit_target_valid(Some(true), &[])
            .expect_err("missing window output must error");
        assert!(err.to_string().contains("missing window output"), "{err}");

        let win = sample_window(Some("out-1"), Some([28, 2, 2, 2]));
        let err = win
            .hit_target_valid(Some(true), &[])
            .expect_err("output absent from scene must error");
        assert!(err.to_string().contains("missing from scene"), "{err}");

        let out_no_usable = sample_output("out-1", None, Some([32, 0, 0, 0]));
        let err = win
            .hit_target_valid(Some(true), &[out_no_usable])
            .expect_err("missing usable_bounds_logical must error");
        assert!(
            err.to_string().contains("missing usable_bounds_logical"),
            "{err}"
        );

        let out_ok = sample_output("out-1", Some([0, 32, 1440, 868]), Some([32, 0, 0, 0]));
        assert!(
            win.hit_target_valid(Some(true), &[out_ok])
                .expect("valid hit target")
        );
    }

    #[test]
    fn insets_checks_reject_negative_insets_and_handle_i32_overflow() {
        let neg_out = sample_output("out-1", Some([0, 32, 1440, 868]), Some([-1, 0, 0, 0]));
        assert!(
            neg_out
                .usable_consistent(Some(true))
                .expect_err("negative exclusive_zones must error")
                .to_string()
                .contains("negative")
        );

        let neg_win = sample_window(Some("out-1"), Some([28, -2, 2, 2]));
        assert!(
            neg_win
                .insets_consistent(Some(true))
                .expect_err("negative decoration_insets must error")
                .to_string()
                .contains("negative")
        );

        assert_eq!(inset_rect([i32::MAX, 0, 10, 10], [0, 0, 0, 1]), None);
        assert_eq!(inset_rect([0, i32::MAX, 10, 10], [1, 0, 0, 0]), None);
        assert_eq!(
            inset_rect([0, 0, i32::MAX, 10], [0, 1, 0, 1]),
            Some([1, 0, i32::MAX - 2, 10])
        );
        assert_eq!(inset_rect([0, 0, 10, 10], [-1, 0, 0, 0]), None);
        let overflow_out = Output {
            bounds_logical: [i32::MAX, 0, 10, 10],
            exclusive_zones: Some([0, 0, 0, 1]),
            usable_bounds_logical: Some([i32::MAX, 0, 9, 10]),
            ..sample_output("out-1", None, None)
        };
        assert!(
            !overflow_out
                .usable_consistent(Some(true))
                .expect("overflow returns false")
        );
    }

    #[test]
    fn inset_rect_rejects_zero_sized_and_over_inset_rects() {
        assert_eq!(inset_rect([0, 0, 0, 10], [0, 0, 0, 0]), None);
        assert_eq!(inset_rect([0, 0, 10, 0], [0, 0, 0, 0]), None);
        assert_eq!(inset_rect([0, 0, -4, 10], [0, 0, 0, 0]), None);
        assert_eq!(inset_rect([0, 0, 10, 10], [0, 5, 0, 5]), None);
        assert_eq!(inset_rect([0, 0, 10, 10], [0, 6, 0, 5]), None);
        assert_eq!(inset_rect([0, 0, 10, 10], [5, 0, 5, 0]), None);
        assert_eq!(inset_rect([0, 0, 10, 10], [6, 0, 5, 0]), None);
        assert_eq!(inset_rect([0, 0, 10, 10], [4, 4, 5, 5]), Some([5, 4, 1, 1]));

        let over_inset_out = Output {
            bounds_logical: [0, 0, 100, 100],
            exclusive_zones: Some([60, 0, 60, 0]),
            usable_bounds_logical: Some([0, 60, 100, 0]),
            ..sample_output("out-1", None, None)
        };
        assert!(
            !over_inset_out
                .usable_consistent(Some(true))
                .expect("over-inset output is inconsistent")
        );
        assert!(
            over_inset_out
                .usable_consistent(Some(false))
                .expect("over-inset output matches expected false")
        );

        let zero_out = Output {
            bounds_logical: [0, 0, 0, 0],
            exclusive_zones: Some([0, 0, 0, 0]),
            usable_bounds_logical: Some([0, 0, 0, 0]),
            ..sample_output("out-1", None, None)
        };
        assert!(
            !zero_out
                .usable_consistent(Some(true))
                .expect("zero-sized output is inconsistent")
        );

        let zero_win = Window {
            visual_bounds_logical: Some([0, 0, 0, 0]),
            decoration_insets: Some([0, 0, 0, 0]),
            content_bounds_logical: Some([0, 0, 0, 0]),
            ..sample_window(Some("out-1"), Some([0, 0, 0, 0]))
        };
        assert!(
            !zero_win
                .insets_consistent(Some(true))
                .expect("zero-sized window is inconsistent")
        );

        let over_inset_win = Window {
            visual_bounds_logical: Some([0, 0, 20, 20]),
            decoration_insets: Some([12, 12, 12, 12]),
            content_bounds_logical: Some([12, 12, 0, 0]),
            ..sample_window(Some("out-1"), Some([12, 12, 12, 12]))
        };
        assert!(
            !over_inset_win
                .insets_consistent(Some(true))
                .expect("over-inset window is inconsistent")
        );
    }
}
