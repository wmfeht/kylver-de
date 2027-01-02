// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;

use super::{BarZone, Failure, HashSet, KylverSettingsHost, SettingsApp};
use kylver_luau::{MAX_RESIZE_STEP_PX, MIN_RESIZE_STEP_PX};
use kylver_services::ShellConfig;
use kylver_settings::SettingsState;
use kylver_tokens::TransparencyTokens;

fn finite_in_range(value: f32, min: f32, max: f32) -> bool {
    value.is_finite() && (min..=max).contains(&value)
}

fn transparency_in_bounds(t: &TransparencyTokens) -> bool {
    finite_in_range(t.surface_opacity, 0.0, 1.0)
        && finite_in_range(t.raised_opacity, 0.0, 1.0)
        && finite_in_range(t.backdrop_blur, 0.0, 64.0)
        && finite_in_range(t.unfocused_multiplier, 0.0, 2.0)
}

fn has_transient_audio_state(s: &SettingsState) -> bool {
    let ar = &s.audio_routing;
    !ar.pending_moves.is_empty()
        || ar.drag.is_some()
        || ar.undo_entry.is_some()
        || ar.keyboard_wire_origin.is_some()
}

fn check_audio_state(s: &SettingsState) -> Result<(), Failure> {
    if !s.audio.available {
        return check_audio_unavailable(s);
    }
    if let Some(ref drag) = s.audio_routing.drag
        && let Some(id_str) = drag.source_socket_key.strip_prefix("audio-device-socket-")
        && let Ok(device_id) = id_str.parse::<u32>()
    {
        let alive = match drag.direction {
            kylver_services::AudioStreamDirection::Playback => {
                s.audio.sinks.iter().any(|d| d.id == device_id)
            }
            kylver_services::AudioStreamDirection::Record => {
                s.audio.sources.iter().any(|d| d.id == device_id)
            }
        };
        if !alive {
            return Err(Failure::assert(
                "audio-drag-source-device-live",
                format!("active drag still references unplugged source device {device_id}"),
            ));
        }
    }
    check_pending_audio_moves(s)
}

fn check_recorders_exclusive(s: &SettingsState) -> Result<(), Failure> {
    let search_rec = s.keybind_search_state().recording;
    let active = usize::from(s.recording_keybind.is_some())
        + usize::from(s.recording_app_shortcut.is_some())
        + usize::from(search_rec);
    if active > 1 {
        return Err(Failure::assert(
            "recorders-mutually-exclusive",
            format!(
                "multiple shortcut recorders active simultaneously (keybind={:?}, app={:?}, search={search_rec})",
                s.recording_keybind, s.recording_app_shortcut
            ),
        ));
    }
    Ok(())
}

fn check_audio_unavailable(s: &SettingsState) -> Result<(), Failure> {
    if has_transient_audio_state(s) {
        return Err(Failure::assert(
            "audio-unavailable-clears-transient",
            "PipeWire unavailable left stale pending/drag/undo state",
        ));
    }
    Ok(())
}

fn check_pending_audio_moves(s: &SettingsState) -> Result<(), Failure> {
    for (&sid, pending) in &s.audio_routing.pending_moves {
        let stream_ok = s.audio.stream_handle(sid) == Some(pending.stream);
        let target_ok = s.audio.device_handle(pending.to_device.node_id) == Some(pending.to_device);
        if !stream_ok || !target_ok {
            return Err(Failure::assert(
                "audio-pending-move-endpoints-live",
                format!(
                    "pending move for stream {sid} references stale endpoint (stream_ok={stream_ok}, target_ok={target_ok})"
                ),
            ));
        }
    }
    Ok(())
}

fn check_selected_display(s: &SettingsState) -> Result<(), Failure> {
    let Some(ref sel) = s.selected_display_connector else {
        return Ok(());
    };
    if !s.displays.outputs.iter().any(|o| o.name == *sel) {
        return Err(Failure::assert(
            "display-selected-is-live",
            format!("selected_display_connector={sel:?} not in live displays"),
        ));
    }
    if !s.display_draft_outputs.iter().any(|o| o.name == *sel) {
        return Err(Failure::assert(
            "display-selected-in-draft",
            format!("selected live display {sel:?} missing from display_draft_outputs"),
        ));
    }
    Ok(())
}

fn check_display_state(s: &SettingsState) -> Result<(), Failure> {
    if s.displays.backlight.percent > 100 {
        return Err(Failure::assert(
            "display-backlight-clamped",
            format!("backlight percent {} > 100", s.displays.backlight.percent),
        ));
    }
    if s.displays.outputs.is_empty() {
        return Ok(());
    }
    check_selected_display(s)?;
    let live_names: BTreeSet<&str> = s.displays.outputs.iter().map(|o| o.name.as_str()).collect();
    let draft_names: BTreeSet<&str> = s
        .display_draft_outputs
        .iter()
        .map(|o| o.name.as_str())
        .collect();
    if live_names != draft_names {
        return Err(Failure::assert(
            "display-draft-matches-live",
            format!(
                "display_draft_outputs {draft_names:?} diverged from live outputs {live_names:?}"
            ),
        ));
    }
    Ok(())
}

impl SettingsApp {
    pub(super) fn validate(&mut self) -> Result<(), Failure> {
        if let Some((ref name, ref msg)) = self.invariant_err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }

        let shell = self.host.shell_config();
        self.check_limits(&shell)?;
        self.check_transparency()?;
        self.rt.inspect_state(|s| check_audio_state(s))?;
        self.rt.inspect_state(|s| check_display_state(s))?;
        self.rt.inspect_state(|s| check_recorders_exclusive(s))?;
        self.rt
            .inspect_state(|s| super::desktop_widgets::check_desktop_widgets_state(s))?;
        check_widgets(&shell)?;
        self.check_keybinds()?;
        if let Some(ref ed) = shell.general.editor
            && ed.trim().is_empty()
        {
            return Err(Failure::assert(
                "editor-not-blank",
                format!("preferred editor stored as blank string {ed:?}"),
            ));
        }
        Ok(())
    }

    pub(super) fn check_transparency_enabled(&mut self, expected: bool) {
        let ok = self.rt.inspect_state(|s| {
            let t = &s.theme_snapshot.tokens.transparency;
            t.enabled == Some(expected)
                && t.is_enabled() == expected
                && s.look.transparency.enabled == expected
        });
        if !ok {
            self.invariant_err = Some((
                "transparency-toggle-consistent".to_owned(),
                format!(
                    "set_transparency_enabled({expected}) left inconsistent transparency state"
                ),
            ));
        }
    }

    fn check_transparency(&mut self) -> Result<(), Failure> {
        let t = self.host.theme_snapshot().tokens.transparency;
        if !transparency_in_bounds(&t) {
            return Err(Failure::assert(
                "transparency-tokens-clamped",
                format!("transparency tokens out of bounds: {t:?}"),
            ));
        }
        let look_agrees = self.rt.inspect_state(|s| {
            s.look.transparency.enabled == s.theme_snapshot.tokens.transparency.is_enabled()
        });
        if !look_agrees {
            return Err(Failure::assert(
                "transparency-look-matches-tokens",
                "KylverLook transparency.enabled disagrees with ThemeSnapshot tokens.transparency.is_enabled()",
            ));
        }
        Ok(())
    }

    fn check_limits(&self, shell: &ShellConfig) -> Result<(), Failure> {
        let step = self.host.resize_step_px();
        if !(MIN_RESIZE_STEP_PX..=MAX_RESIZE_STEP_PX).contains(&step) {
            return Err(Failure::assert(
                "resize-step-clamped",
                format!(
                    "resize_step_px={step} outside [{MIN_RESIZE_STEP_PX}, {MAX_RESIZE_STEP_PX}]"
                ),
            ));
        }
        if shell.idle.screensaver_secs > 3600 {
            return Err(Failure::assert(
                "screensaver-timeout-clamped",
                format!("screensaver_secs={} > 3600", shell.idle.screensaver_secs),
            ));
        }
        if shell.idle.lock_secs > 7200 {
            return Err(Failure::assert(
                "lock-timeout-clamped",
                format!("lock_secs={} > 7200", shell.idle.lock_secs),
            ));
        }
        Ok(())
    }

    fn check_keybinds(&self) -> Result<(), Failure> {
        let keybinds = self.host.keybinds();
        for kb in &keybinds {
            for other_id in &kb.conflict_with {
                if other_id == &kb.id {
                    return Err(Failure::assert(
                        "keybind-no-self-conflict",
                        format!("keybind {} conflicts with itself", kb.id),
                    ));
                }
                if let Some(other) = keybinds.iter().find(|k| &k.id == other_id)
                    && !other.conflict_with.contains(&kb.id)
                {
                    return Err(Failure::assert(
                        "keybind-conflict-symmetric",
                        format!(
                            "keybind {} conflicts with {} but reverse missing",
                            kb.id, other_id
                        ),
                    ));
                }
            }
        }
        Ok(())
    }
}

fn check_widgets(shell: &ShellConfig) -> Result<(), Failure> {
    if let Some(ref layout) = shell.bar.layout {
        let mut seen = HashSet::new();
        for zone in [
            BarZone::Left,
            BarZone::CenterBegin,
            BarZone::Center,
            BarZone::CenterEnd,
            BarZone::Right,
        ] {
            check_zone(zone, layout.zone(zone), &mut seen)?;
        }
    }
    Ok(())
}

fn check_zone(
    zone: BarZone,
    widgets: &[String],
    seen: &mut HashSet<String>,
) -> Result<(), Failure> {
    for widget in widgets {
        if widget.trim().is_empty() {
            return Err(Failure::assert(
                "bar-widget-nonempty",
                format!("blank widget in zone {zone:?}"),
            ));
        }
        if !seen.insert(widget.clone()) {
            return Err(Failure::assert(
                "bar-widget-unique",
                format!("duplicate widget {widget:?} across bar zones"),
            ));
        }
    }
    Ok(())
}
