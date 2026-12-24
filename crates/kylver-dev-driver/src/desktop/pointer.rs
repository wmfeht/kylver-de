// SPDX-License-Identifier: MIT

use anyhow::{Context, Result, bail, ensure};
use rune::ElementInfo;

use super::host::HitTarget;
use super::{ACTION_SETTLE_MS, Desktop, POINTER_SETTLE_MS};

pub(crate) struct PointerHit<'a> {
    element: &'a ElementInfo,
    point: [f32; 2],
    target: HitTarget,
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
    fn hits(&self, element: &ElementInfo, point: [f32; 2]) -> bool {
        self.host.hits(element, point)
    }

    pub(crate) fn check_hit<'a>(&self, element: &'a ElementInfo) -> Result<PointerHit<'a>> {
        ensure!(
            element.key.is_some() && !element.disabled && !element.exiting && !element.inert,
            "unavailable target"
        );
        let [x, y, w, h] = element.visible;
        let (width, height) = self.host.viewport_size();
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
            target: self.host.hit_target(),
        })
    }

    fn still_hits(&self, hit: &PointerHit<'_>) -> bool {
        hit.target == self.host.hit_target() && self.hits(hit.element, hit.point)
    }

    pub(crate) fn hover<'a>(&mut self, element: &'a ElementInfo) -> Result<PointerHit<'a>> {
        let hit = self.check_hit(element)?;
        let [x, y] = hit.point;
        self.host.pointer_move(hit.target, x, y);
        self.advance(POINTER_SETTLE_MS)?;
        #[cfg(test)]
        {
            self.now_ms += self.hover_lag_ms;
        }
        Ok(hit)
    }

    fn press(&mut self, hit: &PointerHit<'_>) -> Result<()> {
        ensure!(self.still_hits(hit), "target changed during hover");
        self.host.pointer_button(hit.target, hit.point, true);
        self.recipient.clone_from(&hit.element.key);
        Ok(())
    }

    fn release(&mut self, hit: PointerHit<'_>) -> Result<()> {
        if !self.still_hits(&hit) {
            self.host.cancel_and_leave(hit.target);
            bail!("target changed during press");
        }
        self.host.pointer_button(hit.target, hit.point, false);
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
            theme: None,
            launcher_pins: None,
            view: None,
            transform: kylver_protocol::automation::geometry::Transform::Normal,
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
        use kylver_shell_core::PanelDriver;
        let (mut desktop, backdrop) = bluetooth_panel()?;
        let hit = desktop.hover(&backdrop)?;
        desktop.press(&hit)?;
        let panels = desktop.host.panels_mut().context("bar panels")?;
        assert!(panels.popup.cpu_runtime().runtime().pressing());
        let bar_pointer = panels.bar.cpu_runtime().runtime().pointer();
        panels.popup.set_visible(false);
        assert!(desktop.release(hit).is_err());
        let panels = desktop.host.panels_mut().context("bar panels")?;
        assert!(!panels.popup.cpu_runtime().runtime().pressing());
        assert_eq!(panels.bar.cpu_runtime().runtime().pointer(), bar_pointer);
        panels.popup.set_visible(true);
        desktop.advance(96)?;
        assert_eq!(desktop.surface(), "bluetooth");
        desktop.click(&backdrop)?;
        assert_eq!(desktop.surface(), "bar");
        Ok(())
    }

    #[test]
    fn resize_during_press_cancels_when_point_leaves_popup() -> Result<()> {
        use kylver_shell_core::PanelDriver;
        let (mut desktop, backdrop) = bluetooth_panel()?;
        let hit = desktop.hover(&backdrop)?;
        desktop.press(&hit)?;
        desktop
            .host
            .panels_mut()
            .context("bar panels")?
            .popup
            .set_viewport((64., 64.), 1.);
        desktop.advance(512)?;
        assert!(
            desktop
                .host
                .panels()
                .context("bar panels")?
                .popup
                .cpu_runtime()
                .runtime()
                .pressing()
        );
        assert!(!desktop.hits(&backdrop, hit.point));
        assert!(desktop.release(hit).is_err());
        assert!(
            !desktop
                .host
                .panels()
                .context("bar panels")?
                .popup
                .cpu_runtime()
                .runtime()
                .pressing()
        );
        desktop
            .host
            .panels_mut()
            .context("bar panels")?
            .popup
            .set_viewport((800., 600.), 1.);
        desktop.advance(512)?;
        assert_eq!(desktop.surface(), "bluetooth");
        desktop.click(&backdrop)?;
        assert_eq!(desktop.surface(), "bar");
        Ok(())
    }
}
