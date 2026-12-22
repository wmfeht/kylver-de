// SPDX-License-Identifier: MIT

use anyhow::{Context, Result, bail, ensure};
use kylver_shell_core::{ComponentPanelDriver, PanelDriver};
use rune::{ElementInfo, Pick, PointerButton};

use super::{ACTION_SETTLE_MS, Desktop, POINTER_SETTLE_MS};

pub(crate) struct PointerHit<'a> {
    element: &'a ElementInfo,
    point: [f32; 2],
    popup: bool,
}

fn samples(start: f32, length: f32, limit: f32) -> Option<[f32; 7]> {
    let end = (start + length).min(limit);
    let first = start.max(0.);
    if !start.is_finite() || !length.is_finite() || first >= end {
        return None;
    }
    let span = end - first;
    let inset = (span * 0.5).min(0.5);
    Some(
        [
            first + span * 0.5,
            first + span * 0.25,
            first + span * 0.75,
            first + span * 0.125,
            first + span * 0.875,
            first + inset,
            end - inset,
        ]
        .map(|p| p.min(end.next_down())),
    )
}

impl Desktop {
    fn hits(&self, element: &ElementInfo, [x, y]: [f32; 2]) -> bool {
        self.panel()
            .cpu_runtime()
            .runtime()
            .element_at_with(x, y, Pick::new().interactive(true))
            .is_some_and(|picked| {
                picked.key() == element.key.as_deref() && picked.path() == element.path
            })
    }

    pub(crate) fn check_hit<'a>(&self, element: &'a ElementInfo) -> Result<PointerHit<'a>> {
        ensure!(
            element.key.is_some() && !element.disabled && !element.exiting && !element.inert,
            "unavailable target"
        );
        let [x, y, w, h] = element.visible;
        let (width, height) = self.panel().cpu_runtime().runtime().state.ctx.logical_size;
        let xs = samples(x, w, width).context("empty visible width")?;
        let ys = samples(y, h, height).context("empty visible height")?;
        let point = ys
            .into_iter()
            .flat_map(|y| xs.map(|x| [x, y]))
            .find(|&point| self.hits(element, point))
            .context("no exposed hit on target")?;
        Ok(PointerHit {
            element,
            point,
            popup: self.panels.popup.is_visible(),
        })
    }

    fn pointer_panel(&mut self, hit: &PointerHit<'_>) -> &mut ComponentPanelDriver {
        if hit.popup {
            &mut self.panels.popup
        } else {
            &mut self.panels.bar
        }
    }

    fn still_hits(&self, hit: &PointerHit<'_>) -> bool {
        hit.popup == self.panels.popup.is_visible() && self.hits(hit.element, hit.point)
    }

    pub(crate) fn hover<'a>(&mut self, element: &'a ElementInfo) -> Result<PointerHit<'a>> {
        let hit = self.check_hit(element)?;
        let [x, y] = hit.point;
        self.pointer_panel(&hit).on_pointer_move(x, y);
        self.advance(POINTER_SETTLE_MS)?;
        #[cfg(test)]
        {
            self.now_ms += self.hover_lag_ms;
        }
        Ok(hit)
    }

    fn press(&mut self, hit: &PointerHit<'_>) -> Result<()> {
        ensure!(self.still_hits(hit), "target changed during hover");
        let [x, y] = hit.point;
        self.pointer_panel(hit)
            .on_pointer_button(x, y, PointerButton::Primary, true);
        self.recipient.clone_from(&hit.element.key);
        Ok(())
    }

    fn release(&mut self, hit: PointerHit<'_>) -> Result<()> {
        if !self.still_hits(&hit) {
            let panel = self.pointer_panel(&hit);
            panel.cpu_runtime_mut().runtime_mut().cancel_pointer();
            panel.on_pointer_leave();
            bail!("target changed during press");
        }
        let [x, y] = hit.point;
        self.pointer_panel(&hit)
            .on_pointer_button(x, y, PointerButton::Primary, false);
        self.advance(ACTION_SETTLE_MS)
    }

    pub(crate) fn press_and_release(&mut self, hit: PointerHit<'_>) -> Result<()> {
        self.press(&hit)?;
        self.release(hit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenario::{Edge, Variant};
    use kylver_shell_harness::fixtures::FixtureProfile;

    #[test]
    fn samples_stay_inside_the_clipped_interval() {
        for (start, length) in [(-8., 12.), (2., 12.), (4., 0.25)] {
            let samples = samples(start, length, 8.).expect("visible interval");
            assert!(
                samples
                    .iter()
                    .all(|p| (start..start + length).contains(p) && (0.0..8.).contains(p))
            );
        }
        for (start, length) in [
            (-4., 4.),
            (8., 2.),
            (2., 0.),
            (f32::NAN, 1.),
            (0., f32::INFINITY),
        ] {
            assert!(samples(start, length, 8.).is_none());
        }
    }

    fn bluetooth_panel() -> Result<(Desktop, ElementInfo)> {
        let variant = Variant {
            id: "compact".into(),
            size: [800, 600],
            scale: 1.,
            edge: Edge::Top,
        };
        let mut desktop = Desktop::new(FixtureProfile::Rich, &variant)?;
        let button = desktop
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("luau-bar:kylver.bluetooth:bt_bar_btn"))
            .context("Bluetooth button")?;
        desktop.click(&button)?;
        let backdrop = desktop
            .elements()
            .into_iter()
            .find(|e| e.accessible_name.as_deref() == Some("Dismiss panel"))
            .context("dismiss button")?;
        Ok((desktop, backdrop))
    }

    #[test]
    fn fully_covered_or_stale_targets_are_refused() -> Result<()> {
        let (mut desktop, mut backdrop) = bluetooth_panel()?;
        let recipient = desktop.recipient.clone();
        let visible = backdrop.visible;
        backdrop.visible = [396., 296., 8., 8.];
        assert!(desktop.click(&backdrop).is_err());
        backdrop.visible = visible;
        backdrop.path.push_str("/stale");
        assert!(desktop.click(&backdrop).is_err());
        assert_eq!(desktop.recipient, recipient);
        assert_eq!(desktop.surface(), "bluetooth");
        Ok(())
    }

    #[test]
    fn blocked_hover_point_aborts_instead_of_retargeting() -> Result<()> {
        let (mut desktop, backdrop) = bluetooth_panel()?;
        let recipient = desktop.recipient.clone();
        let mut hit = desktop.hover(&backdrop)?;
        hit.point = [400., 300.];
        assert!(desktop.press_and_release(hit).is_err());
        assert_eq!(desktop.recipient, recipient);
        assert_eq!(desktop.surface(), "bluetooth");
        desktop.click(&backdrop)?;
        assert_eq!(desktop.surface(), "bar");
        Ok(())
    }

    #[test]
    fn panel_change_during_press_cancels_the_original_gesture() -> Result<()> {
        let (mut desktop, backdrop) = bluetooth_panel()?;
        let hit = desktop.hover(&backdrop)?;
        desktop.press(&hit)?;
        assert!(desktop.panels.popup.cpu_runtime().runtime().pressing());
        let bar_pointer = desktop.panels.bar.cpu_runtime().runtime().pointer();
        desktop.panels.popup.set_visible(false);
        assert!(desktop.release(hit).is_err());
        assert!(!desktop.panels.popup.cpu_runtime().runtime().pressing());
        assert_eq!(
            desktop.panels.bar.cpu_runtime().runtime().pointer(),
            bar_pointer
        );
        desktop.panels.popup.set_visible(true);
        desktop.advance(96)?;
        assert_eq!(desktop.surface(), "bluetooth");
        desktop.click(&backdrop)?;
        assert_eq!(desktop.surface(), "bar");
        Ok(())
    }

    #[test]
    fn resize_during_press_cancels_when_point_leaves_popup() -> Result<()> {
        let (mut desktop, backdrop) = bluetooth_panel()?;
        let hit = desktop.hover(&backdrop)?;
        desktop.press(&hit)?;
        desktop.panels.popup.set_viewport((64., 64.), 1.);
        desktop.advance(512)?;
        assert!(desktop.panel().cpu_runtime().runtime().pressing());
        assert!(!desktop.hits(&backdrop, hit.point));
        assert!(desktop.release(hit).is_err());
        assert!(!desktop.panel().cpu_runtime().runtime().pressing());
        desktop.panels.popup.set_viewport((800., 600.), 1.);
        desktop.advance(512)?;
        assert_eq!(desktop.surface(), "bluetooth");
        desktop.click(&backdrop)?;
        assert_eq!(desktop.surface(), "bar");
        Ok(())
    }
}
