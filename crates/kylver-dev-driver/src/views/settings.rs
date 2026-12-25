// SPDX-License-Identifier: MIT

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use kylver_settings::{
    APP_ID, InMemorySettingsHost, KylverSettingsHost, SettingsState, dispatch_pointer_button,
    parse_page_target, reconcile_post_frame_recording, view,
};
use kylver_shell_core::CpuPanelRuntime;
use rune::{Pick, PointerButton};
use serde_json::{Value, json};

use crate::scenario::DEFAULT_SETTINGS_TARGET;

type SettingsRuntime = CpuPanelRuntime<SettingsState>;

pub(crate) struct SettingsSnapshot {
    pub(crate) display: Option<String>,
    pub(crate) hdr: Option<bool>,
    pub(crate) pending: bool,
    pub(crate) hardware_writes: usize,
}

pub(crate) struct SettingsView {
    host: Arc<InMemorySettingsHost>,
    runtime: SettingsRuntime,
    size: (f32, f32),
    scale: f32,
}

impl SettingsView {
    pub(crate) fn open(
        target: Option<&str>,
        theme: Option<&str>,
        size: (f32, f32),
        scale: f32,
    ) -> Result<Self> {
        let target_str = target.unwrap_or(DEFAULT_SETTINGS_TARGET);
        let parsed = parse_page_target(target_str)
            .with_context(|| format!("invalid display target `{target_str}`"))?;
        let host = Arc::new(InMemorySettingsHost::new());
        if let Some(preset) = theme {
            host.set_theme_preset(preset)
                .map_err(|err| anyhow::anyhow!("failed to apply theme `{preset}`: {err}"))?;
        }
        let state = SettingsState::new(host.clone(), parsed);
        let mut runtime = CpuPanelRuntime::new(APP_ID, state, view, size, scale)?;
        runtime.set_keyboard_focus(true);
        let mut view = Self {
            host,
            runtime,
            size,
            scale,
        };
        view.step(16)?;
        Ok(view)
    }

    pub(crate) fn step(&mut self, elapsed_ms: u64) -> Result<()> {
        let glass = self.runtime.runtime().state.glass_spec();
        if let Some(commit) = self.runtime.step_frame(elapsed_ms as f64 / 1000., glass)? {
            self.runtime
                .on_frame_done(commit.slot_idx, commit.frame_seq);
        }
        reconcile_post_frame_recording(&mut self.runtime);
        Ok(())
    }

    pub(crate) fn reveal(&mut self, key: &str) -> Result<()> {
        self.runtime.update_state(|_, tx| {
            tx.scroll_center_in("settings-page-scroll", key);
            true
        });
        let mut previous = None;
        for _ in 0..90 {
            self.step(16)?;
            let (x, y) = self
                .runtime
                .runtime()
                .find(key)
                .with_context(|| format!("missing {key}"))?;
            let hit = self
                .runtime
                .runtime()
                .element_at_with(x, y, Pick::new().interactive(true));
            if hit.as_ref().and_then(|e| e.key()) == Some(key) && previous == Some((x, y)) {
                return Ok(());
            }
            previous = Some((x, y));
        }
        anyhow::bail!("{key} did not settle into view at {previous:?}")
    }

    pub(crate) fn pointer_button(
        &mut self,
        [x, y]: [f32; 2],
        button: PointerButton,
        pressed: bool,
    ) {
        dispatch_pointer_button(&mut self.runtime, x, y, button, pressed);
    }

    fn click(&mut self, key: &str) -> Result<()> {
        self.reveal(key)?;
        let (x, y) = self
            .runtime
            .runtime()
            .find(key)
            .with_context(|| format!("missing {key}"))?;
        self.runtime.pointer_move(x, y);
        self.pointer_button([x, y], PointerButton::Primary, true);
        self.pointer_button([x, y], PointerButton::Primary, false);
        self.step(16)
    }

    pub(crate) fn runtime(&self) -> &SettingsRuntime {
        &self.runtime
    }

    pub(crate) fn runtime_mut(&mut self) -> &mut SettingsRuntime {
        &mut self.runtime
    }

    pub(crate) fn state_snapshot(&self) -> SettingsSnapshot {
        let state = &self.runtime.runtime().state;
        let display = state.selected_display_draft();
        let hardware_writes =
            self.host.recorded_monitor_commands().len() + self.host.recorded_hdr_commands().len();
        SettingsSnapshot {
            display: display.map(|d| d.name.clone()),
            hdr: display.map(|d| d.hdr_enabled),
            pending: state.display_draft_has_changes(),
            hardware_writes,
        }
    }

    pub(crate) fn theme_preset(&self) -> String {
        self.runtime
            .runtime()
            .state
            .theme_snapshot
            .active_preset
            .clone()
    }

    pub(crate) fn viewport_size(&self) -> (f32, f32) {
        self.size
    }

    pub(crate) fn scale(&self) -> f32 {
        self.scale
    }

    pub(crate) fn observation(&self) -> Value {
        let snap = self.state_snapshot();
        json!({
            "ref": snap.display,
            "hdr": snap.hdr,
            "pending": snap.pending,
            "hardware_writes": snap.hardware_writes,
            "keyboard_owner": APP_ID,
            "focused_control": self.runtime.runtime().presented_focus_key(),
        })
    }

    fn check_snapshot(&self, dirty: bool) -> Result<Value> {
        let state = &self.runtime.runtime().state;
        let display = state
            .selected_display_draft()
            .context("no selected display")?;
        ensure!(display.name == "DP-1", "wrong display selected");
        ensure!(
            display.hdr_enabled == dirty && state.display_draft_has_changes() == dirty,
            "unexpected draft state, expected dirty={dirty}"
        );
        ensure!(
            self.runtime.runtime().window_focused(),
            "settings lost focus"
        );
        Ok(json!({
            "ref": display.name,
            "hdr": display.hdr_enabled,
            "pending": state.display_draft_has_changes(),
            "keyboard_owner": APP_ID,
            "focused_control": self.runtime.runtime().presented_focus_key(),
        }))
    }
}

pub(super) fn check() -> Result<Value> {
    let mut settings = SettingsView::open(Some("displays#hdr:DP-1"), None, (1440., 900.), 1.)?;
    let initial = settings.check_snapshot(false).context("initial display")?;
    settings.click("displays-hdr-toggle-DP-1")?;
    let staged = settings.check_snapshot(true)?;
    ensure!(
        settings.runtime.runtime().presented_focus_key() == Some("displays-hdr-toggle-DP-1"),
        "HDR toggle did not receive focus"
    );
    settings.click("displays-reset-draft")?;
    let reset = settings.check_snapshot(false).context("reset display")?;
    let monitor = settings.host.recorded_monitor_commands();
    let hdr = settings.host.recorded_hdr_commands();
    ensure!(
        monitor.is_empty() && hdr.is_empty(),
        "unexpected hardware command"
    );
    Ok(json!({
        "initial": initial,
        "staged": staged,
        "reset": reset,
        "monitor_commands": monitor,
        "hdr_commands": hdr,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_applies_requested_theme_preset_and_rejects_unknown_theme() {
        let view = SettingsView::open(None, Some("nord"), (1440., 900.), 1.)
            .expect("settings view with nord preset");
        assert_eq!(view.theme_preset(), "nord");
        assert_eq!(
            view.runtime().runtime().state.theme_snapshot.tokens.name,
            "nord"
        );
        assert!(SettingsView::open(None, Some("nonexistent-theme"), (1440., 900.), 1.).is_err());
    }
}
