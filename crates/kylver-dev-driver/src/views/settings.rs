// SPDX-License-Identifier: MIT

use anyhow::{Context, Result, ensure};
use kylver_settings::{
    APP_ID, InMemorySettingsHost, SettingsState, dispatch_pointer_button, parse_page_target,
    reconcile_post_frame_recording, view,
};
use kylver_shell_core::CpuPanelRuntime;
use rune::{Pick, PointerButton};
use serde_json::{Value, json};
use std::sync::Arc;

type Settings = CpuPanelRuntime<SettingsState>;

fn frame(rt: &mut Settings) -> Result<()> {
    let glass = rt.runtime().state.glass_spec();
    if let Some(commit) = rt.step_frame(1. / 60., glass)? {
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    }
    reconcile_post_frame_recording(rt);
    Ok(())
}

fn click(rt: &mut Settings, key: &str) -> Result<()> {
    rt.update_state(|_, tx| {
        tx.scroll_center_in("settings-page-scroll", key);
        true
    });
    let mut previous = None;
    for _ in 0..90 {
        frame(rt)?;
        let (x, y) = rt
            .runtime()
            .find(key)
            .with_context(|| format!("missing {key}"))?;
        let hit = rt
            .runtime()
            .element_at_with(x, y, Pick::new().interactive(true));
        if hit.as_ref().and_then(|e| e.key()) == Some(key) && previous == Some((x, y)) {
            return press(rt, x, y);
        }
        previous = Some((x, y));
    }
    anyhow::bail!("{key} did not settle into view at {previous:?}")
}

fn press(rt: &mut Settings, x: f32, y: f32) -> Result<()> {
    rt.pointer_move(x, y);
    dispatch_pointer_button(rt, x, y, PointerButton::Primary, true);
    dispatch_pointer_button(rt, x, y, PointerButton::Primary, false);
    frame(rt)
}

fn snapshot(rt: &Settings, dirty: bool) -> Result<Value> {
    let state = &rt.runtime().state;
    let display = state
        .selected_display_draft()
        .context("no selected display")?;
    ensure!(display.name == "DP-1", "wrong display selected");
    ensure!(
        display.hdr_enabled == dirty && state.display_draft_has_changes() == dirty,
        "unexpected draft state, expected dirty={dirty}"
    );
    ensure!(rt.runtime().window_focused(), "settings lost focus");
    Ok(json!({
        "ref": display.name,
        "hdr": display.hdr_enabled,
        "pending": state.display_draft_has_changes(),
        "keyboard_owner": APP_ID,
        "focused_control": rt.runtime().presented_focus_key(),
    }))
}

pub(super) fn check() -> Result<Value> {
    let host = Arc::new(InMemorySettingsHost::new());
    let target = parse_page_target("displays#hdr:DP-1").context("invalid display target")?;
    let state = SettingsState::new(host.clone(), target);
    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (1440., 900.), 1.)?;
    rt.set_keyboard_focus(true);
    frame(&mut rt)?;
    let initial = snapshot(&rt, false).context("initial display")?;
    click(&mut rt, "displays-hdr-toggle-DP-1")?;
    let staged = snapshot(&rt, true)?;
    ensure!(
        rt.runtime().presented_focus_key() == Some("displays-hdr-toggle-DP-1"),
        "HDR toggle did not receive focus"
    );
    click(&mut rt, "displays-reset-draft")?;
    let reset = snapshot(&rt, false).context("reset display")?;
    let monitor = host.recorded_monitor_commands();
    let hdr = host.recorded_hdr_commands();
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
