// SPDX-License-Identifier: MIT

pub(crate) mod slider;

use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use image::RgbaImage;
use kylver_services::AudioDevice;
use kylver_shell_core::{BarEdge, ComponentPanelDriver, PanelDriver};
use kylver_shell_harness::{
    HarnessConfig, HarnessMode, OfflinePanels, fixtures::FixtureProfile, render_runtime,
};
use rune::{ElementInfo, Pick, PointerButton};
use serde_json::{Value, json};

use crate::scenario::{Edge, Fault, Selector, Variant};

pub(crate) const POINTER_SETTLE_MS: u64 = 16;
pub(crate) const FIXTURE_START_MS: u64 = 96;
pub(crate) const ACTION_SETTLE_MS: u64 = 96;

pub struct Desktop {
    panels: OfflinePanels,
    bar_edge: BarEdge,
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
        let [width, height] = variant.size;
        let bar_edge = match variant.edge {
            Edge::Left => BarEdge::Left,
            Edge::Right => BarEdge::Right,
            Edge::Top => BarEdge::Top,
            Edge::Bottom => BarEdge::Bottom,
        };
        let panels = OfflinePanels::new(HarnessConfig {
            mode: HarnessMode::Offline(fixture),
            viewport_size: (width as f32, height as f32),
            scale: variant.scale,
            embedded_fonts: true,
            edge: Some(bar_edge),
            extensions_dir: Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions")),
            ..HarnessConfig::default()
        })?;
        let mut desktop = Self {
            panels,
            bar_edge,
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
            self.panels.step(self.now_ms, delta)?;
            ms -= delta;
        }
        Ok(())
    }

    pub fn surface(&self) -> String {
        self.panels.popup_owner().map_or_else(
            || "bar".into(),
            |owner| owner.trim_start_matches("kylver.").to_owned(),
        )
    }

    pub(crate) fn bar_edge(&self) -> Option<BarEdge> {
        (!self.panels.popup.is_visible()).then_some(self.bar_edge)
    }

    fn panel(&self) -> &ComponentPanelDriver {
        if self.panels.popup.is_visible() {
            &self.panels.popup
        } else {
            &self.panels.bar
        }
    }

    pub(crate) fn focus_key(&self) -> Option<&str> {
        self.panel().cpu_runtime().runtime().presented_focus_key()
    }

    pub fn elements(&self) -> Vec<ElementInfo> {
        self.panel()
            .cpu_runtime()
            .runtime()
            .elements()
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

    fn validate_hit(&self, key: &str, path: &str, x: f32, y: f32) -> Result<()> {
        let picked = self
            .panel()
            .cpu_runtime()
            .runtime()
            .element_at_with(x, y, Pick::new().interactive(true))
            .context("no hit")?;
        ensure!(
            picked.key() == Some(key) && picked.path() == path,
            "pointer target changed, hit {:?}",
            picked.key()
        );
        Ok(())
    }

    pub(crate) fn check_hit(&self, element: &ElementInfo) -> Result<()> {
        let [x, y, w, h] = element.visible;
        self.validate_hit(
            element.key.as_deref().context("unkeyed")?,
            &element.path,
            x + w * 0.5,
            y + h * 0.5,
        )
    }

    pub(crate) fn activate(&mut self, element: &ElementInfo) -> Result<()> {
        let key = element.key.as_deref().context("unkeyed")?;
        let panel = if self.panels.popup.is_visible() {
            &mut self.panels.popup
        } else {
            &mut self.panels.bar
        };
        let runtime = panel.cpu_runtime_mut().runtime_mut();
        ensure!(
            runtime.accessibility_action(key, rune::rune_a11y::Action::Click, None),
            "unavailable action"
        );
        self.recipient = Some(key.into());
        self.advance(ACTION_SETTLE_MS)
    }

    fn pointer(&mut self, element: &ElementInfo, phase: Option<bool>) -> Result<()> {
        ensure!(!element.disabled, "disabled");
        self.check_hit(element)?;
        let [left, top, w, h] = element.visible;
        let (x, y) = (left + w * 0.5, top + h * 0.5);
        let panel = if self.panels.popup.is_visible() {
            &mut self.panels.popup
        } else {
            &mut self.panels.bar
        };
        if let Some(pressed) = phase {
            panel.on_pointer_button(x, y, PointerButton::Primary, pressed);
        } else {
            panel.on_pointer_move(x, y);
        }
        Ok(())
    }

    pub(crate) fn hover(&mut self, element: &ElementInfo) -> Result<()> {
        self.pointer(element, None)?;
        self.advance(POINTER_SETTLE_MS)?;
        #[cfg(test)]
        {
            self.now_ms += self.hover_lag_ms;
        }
        Ok(())
    }

    pub(crate) fn press_and_release(&mut self, element: &ElementInfo) -> Result<()> {
        self.pointer(element, Some(true))?;
        self.recipient.clone_from(&element.key);
        self.pointer(element, Some(false))?;
        self.advance(ACTION_SETTLE_MS)
    }

    pub fn click(&mut self, element: &ElementInfo) -> Result<()> {
        let before = self.panels.hub().pipewire().snapshot();
        self.hover(element)?;
        self.press_and_release(element)?;
        if self.suppress {
            self.panels.hub().pipewire().set_snapshot(before);
            self.panels.hub().sync_service_snapshots();
        }
        Ok(())
    }

    pub fn default_output(&self) -> Result<AudioDevice> {
        self.panels
            .hub()
            .pipewire()
            .snapshot()
            .default_sink()
            .cloned()
            .context("no default output")
    }

    pub(crate) fn outputs(&self) -> Vec<AudioDevice> {
        self.panels.hub().pipewire().snapshot().sinks
    }

    pub fn device(&self, id: u32) -> Result<AudioDevice> {
        self.outputs()
            .into_iter()
            .find(|s| s.id == id)
            .context("stale device")
    }

    pub fn set_muted(&mut self, id: u32, muted: bool) -> Result<&'static str> {
        let service = self.panels.hub().pipewire();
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
                let service = self.panels.hub().pipewire();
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
        }
        Ok(())
    }

    pub(crate) fn image_geometry(&self) -> ([f64; 2], u32, u64) {
        let panel = self.panel().cpu_runtime();
        let origin = if self.panels.popup.is_visible() {
            [0., 0.]
        } else {
            self.panels.bar_origin.map(f64::from)
        };
        (
            origin,
            (panel.runtime().state.ctx.scale * 120.).round() as u32,
            u64::from(panel.frame_seq()),
        )
    }

    pub fn pixels(&self) -> Result<RgbaImage> {
        let rt = self.panel().cpu_runtime().runtime();
        let ctx = &rt.state.ctx;
        Ok(render_runtime(rt, ctx.logical_size, ctx.scale)?.0)
    }

    pub(crate) fn finish_reply(&mut self) -> Result<()> {
        if std::mem::take(&mut self.delayed) {
            self.advance(crate::scenario::REPLY_DELAY_MS)?;
        }
        Ok(())
    }

    pub(crate) fn effects(&self) -> Vec<Value> {
        self.panels.effects()
    }

    pub(crate) fn theme_preset(&self) -> String {
        self.panels.hub().snapshot_arc().theme.active_preset.clone()
    }

    pub fn observation(&self) -> Value {
        let rt = self.panel().cpu_runtime();
        json!({"renderer":"production-panel-driver","view_mode":"interactive","surface":self.surface(),
            "frame_id":rt.frame_seq(),"at_ms":self.now_ms,"recipient":self.recipient,"effects":self.panels.effects(),
            "devices":self.panels.hub().pipewire().snapshot().sinks})
    }
}
