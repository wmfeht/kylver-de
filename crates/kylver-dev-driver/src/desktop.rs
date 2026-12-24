// SPDX-License-Identifier: MIT

pub(crate) mod control;
mod host;
mod pointer;
pub(crate) mod slider;

use std::time::Instant;

use anyhow::{Context, Result, ensure};
use image::RgbaImage;
use kylver_protocol::automation::geometry::Transform;
use kylver_services::AudioDevice;
use kylver_shell_core::BarEdge;
use kylver_shell_harness::fixtures::FixtureProfile;
use rune::ElementInfo;
use serde_json::{Value, json};

use self::host::Host;
use crate::scenario::{Edge, Fault, KeyInput, Selector, Variant};
use crate::views::launcher::LauncherSnapshot;
use crate::views::settings::SettingsSnapshot;

pub(crate) const POINTER_SETTLE_MS: u64 = 16;
pub(crate) const FIXTURE_START_MS: u64 = 96;
pub(crate) const ACTION_SETTLE_MS: u64 = 96;

pub struct Desktop {
    host: Host,
    bar_edge: BarEdge,
    transform: Transform,
    pub now_ms: u64,
    pub recipient: Option<String>,
    suppress: bool,
    delayed: bool,
    pub(crate) deadline: Option<Instant>,
    #[cfg(test)]
    pub(crate) hover_lag_ms: u64,
}

fn matches_control(el: &ElementInfo, selector: &Selector) -> bool {
    if let Some(key) = &selector.key {
        return el.key.as_ref() == Some(key);
    }
    Some(el.role) == selector.role.as_deref() && el.accessible_name == selector.name
}

fn label(value: Option<&str>) -> Option<String> {
    value.map(|s| s.chars().take(128).collect())
}

impl Desktop {
    pub fn new(fixture: FixtureProfile, variant: &Variant) -> Result<Self> {
        let bar_edge = match variant.edge {
            Edge::Left => BarEdge::Left,
            Edge::Right => BarEdge::Right,
            Edge::Top => BarEdge::Top,
            Edge::Bottom => BarEdge::Bottom,
        };
        let host = Host::open(fixture, variant, bar_edge)?;
        let mut desktop = Self {
            host,
            bar_edge,
            transform: variant.transform,
            now_ms: 0,
            recipient: None,
            suppress: false,
            delayed: false,
            deadline: None,
            #[cfg(test)]
            hover_lag_ms: 0,
        };
        desktop.advance(FIXTURE_START_MS)?;
        Ok(desktop)
    }

    pub fn advance(&mut self, mut ms: u64) -> Result<()> {
        while ms > 0 {
            if let Some(deadline) = self.deadline {
                ensure!(Instant::now() < deadline, "fixture deadline exceeded");
            }
            let delta = ms.min(16);
            self.now_ms += delta;
            self.host.step(self.now_ms, delta)?;
            ms -= delta;
        }
        Ok(())
    }

    pub fn surface(&self) -> String {
        self.host.surface()
    }

    pub(crate) fn bar_edge(&self) -> Option<BarEdge> {
        self.host.bar_edge(self.bar_edge)
    }

    pub(crate) fn focus_key(&self) -> Option<&str> {
        self.host.focus_key()
    }

    pub(crate) fn window_focused(&self) -> bool {
        self.host.window_focused()
    }

    pub(crate) fn keyboard_exclusive(&self) -> bool {
        self.host.keyboard_exclusive()
    }

    pub fn elements(&self) -> Vec<ElementInfo> {
        self.host
            .raw_elements()
            .into_iter()
            .filter(|e| !e.exiting && e.visible[2] > 0. && e.visible[3] > 0. && e.opacity > 0.)
            .collect()
    }

    pub fn find(&self, selector: &Selector) -> Result<Option<ElementInfo>> {
        if self.surface() != selector.within.surface {
            return Ok(None);
        }
        let mut matches = self
            .elements()
            .into_iter()
            .filter(|el| matches_control(el, selector));
        let first = matches.next();
        ensure!(matches.next().is_none(), "ambiguous target");
        Ok(first)
    }

    pub(crate) fn selector_evidence(&self, selector: &Selector) -> Value {
        const LIMIT: usize = 32;
        let in_scope = self.surface() == selector.within.surface;
        let mut candidates = self.elements();
        candidates.retain(|el| match &selector.role {
            Some(role) => el.role == role || el.accessible_name == selector.name,
            None => el.key.is_some(),
        });
        let matched = |el: &ElementInfo| in_scope && matches_control(el, selector);
        candidates.sort_by_key(|el| !matched(el));
        let count = candidates.iter().take_while(|el| matched(el)).count();
        let controls: Vec<_> = candidates
            .iter()
            .take(LIMIT)
            .map(|el| {
                json!({
                    "key":label(el.key.as_deref()), "role":el.role,
                    "name":label(el.accessible_name.as_deref()), "matches":matched(el),
                    "disabled":el.disabled, "bounds":el.visible
                })
            })
            .collect();
        json!({"in_scope":in_scope,"match_count":count,"controls":controls,"truncated":candidates.len()>LIMIT})
    }

    pub(crate) fn activate(&mut self, element: &ElementInfo) -> Result<()> {
        let key = element.key.as_deref().context("unkeyed")?;
        ensure!(
            self.host
                .accessibility_action(key, rune::rune_a11y::Action::Click, None),
            "unavailable action"
        );
        self.recipient = Some(key.into());
        self.advance(ACTION_SETTLE_MS)
    }

    pub(crate) fn reveal(&mut self, selector: &Selector) -> Result<()> {
        let key = match &selector.key {
            Some(key) => key.clone(),
            None => self
                .find(selector)?
                .and_then(|el| el.key)
                .context("control not found for reveal")?,
        };
        self.host.reveal_key(&key)?;
        self.advance(16)
    }

    pub(crate) fn hover_offset(&mut self, selector: &Selector, offset: [f32; 2]) -> Result<()> {
        let el = self
            .find(selector)?
            .context("control not found for hover")?;
        let key = el.key.context("unkeyed control for hover")?;
        let (x, y) = self.host.find_position(&key)?;
        let target = self.host.hit_target();
        self.host.pointer_move(target, x + offset[0], y + offset[1]);
        self.recipient = Some(key);
        self.advance(POINTER_SETTLE_MS)
    }

    pub(crate) fn send_key(&mut self, input: &KeyInput) -> Result<()> {
        self.host.send_key(input)
    }

    pub(crate) fn launcher_snapshot(&self) -> Result<LauncherSnapshot> {
        self.host.launcher_snapshot()
    }

    pub(crate) fn settings_snapshot(&self) -> Result<SettingsSnapshot> {
        self.host.settings_snapshot()
    }

    pub fn click(&mut self, element: &ElementInfo) -> Result<()> {
        let before = self.host.panels().map(|p| p.hub().pipewire().snapshot());
        let hit = self.hover(element)?;
        self.press_and_release(hit)?;
        if self.suppress
            && let (Some(panels), Some(before)) = (self.host.panels(), before)
        {
            panels.hub().pipewire().set_snapshot(before);
            panels.hub().sync_service_snapshots();
        }
        Ok(())
    }

    pub fn default_output(&self) -> Result<AudioDevice> {
        self.host
            .panels()
            .context("audio requires bar view")?
            .hub()
            .pipewire()
            .snapshot()
            .default_sink()
            .cloned()
            .context("no default output")
    }

    pub(crate) fn outputs(&self) -> Vec<AudioDevice> {
        self.host
            .panels()
            .map(|p| p.hub().pipewire().snapshot().sinks)
            .unwrap_or_default()
    }

    pub fn device(&self, id: u32) -> Result<AudioDevice> {
        self.outputs()
            .into_iter()
            .find(|s| s.id == id)
            .context("stale device")
    }

    pub fn set_muted(&mut self, id: u32, muted: bool) -> Result<&'static str> {
        let service = self
            .host
            .panels()
            .context("audio requires bar view")?
            .hub()
            .pipewire();
        let mut snapshot = service.snapshot();
        let device = snapshot
            .sinks
            .iter_mut()
            .find(|s| s.id == id)
            .context("stale device")?;
        if device.muted == muted {
            return Ok("unchanged");
        }
        if self.suppress {
            return Ok("accepted");
        }
        device.muted = muted;
        service.set_snapshot(snapshot);
        self.advance(16)?;
        Ok("applied")
    }

    pub fn fault(&mut self, fault: &Fault) -> Result<()> {
        match fault {
            Fault::SuppressServiceUpdate => self.suppress = true,
            Fault::DelayReply => self.delayed = true,
            Fault::ChangeDefaultDevice => {
                let service = self
                    .host
                    .panels()
                    .context("audio requires bar view")?
                    .hub()
                    .pipewire();
                let mut snapshot = service.snapshot();
                let other = snapshot
                    .sinks
                    .iter()
                    .find(|s| Some(s.id) != snapshot.default_sink_id)
                    .context("no second sink")?
                    .id;
                snapshot.default_sink_id = Some(other);
                for sink in &mut snapshot.sinks {
                    sink.is_default = sink.id == other;
                }
                service.set_snapshot(snapshot);
                self.advance(16)?;
            }
            Fault::RemovePrecedingResult => self.host.remove_preceding_result()?,
        }
        Ok(())
    }

    pub(crate) fn image_geometry(&self) -> ([f64; 2], u32, u64) {
        self.host.image_geometry()
    }

    pub(crate) fn transform(&self) -> Transform {
        self.transform
    }

    pub fn pixels(&self) -> Result<RgbaImage> {
        self.host.pixels()
    }

    pub(crate) fn finish_reply(&mut self) -> Result<()> {
        if std::mem::take(&mut self.delayed) {
            self.advance(crate::scenario::REPLY_DELAY_MS)?;
        }
        Ok(())
    }

    pub(crate) fn effects(&self) -> Vec<Value> {
        self.host.effects()
    }

    pub(crate) fn theme_preset(&self) -> String {
        self.host.theme_preset()
    }

    pub fn observation(&self) -> Value {
        let mut obs = json!({
            "renderer":"production-panel-driver",
            "view_mode":"interactive",
            "surface":self.surface(),
            "frame_id":self.host.frame_seq(),
            "at_ms":self.now_ms,
            "focus_key":self.focus_key(),
            "window_focused":self.window_focused(),
            "exclusive":self.keyboard_exclusive(),
            "recipient":self.recipient,
            "effects":self.host.effects(),
        });
        if let (Some(dst), Some(extra)) = (
            obs.as_object_mut(),
            self.host.extra_observation().as_object(),
        ) {
            for (k, v) in extra {
                dst.insert(k.clone(), v.clone());
            }
        }
        obs
    }
}
