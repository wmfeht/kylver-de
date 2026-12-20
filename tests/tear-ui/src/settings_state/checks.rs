// SPDX-License-Identifier: MIT

use super::{BarZone, Failure, HashSet, KylverSettingsHost, SettingsApp};
use kylver_luau::{MAX_RESIZE_STEP_PX, MIN_RESIZE_STEP_PX};
use kylver_services::ShellConfig;

impl SettingsApp {
    pub(super) fn validate(&self) -> Result<(), Failure> {
        if let Some((ref name, ref msg)) = self.invariant_err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }

        // Validate SettingsState invariants via the host snapshot + in-memory state.
        let host = &self.host;
        let shell = host.shell_config();

        self.check_limits(&shell)?;
        check_widgets(&shell)?;
        self.check_keybinds()?;
        // 5. Preferred editor is never Some("") / whitespace.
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

    fn check_limits(&self, shell: &ShellConfig) -> Result<(), Failure> {
        // 1. Resize step always clamped within [MIN_RESIZE_STEP_PX, MAX_RESIZE_STEP_PX].
        let step = self.host.resize_step_px();
        if !(MIN_RESIZE_STEP_PX..=MAX_RESIZE_STEP_PX).contains(&step) {
            return Err(Failure::assert(
                "resize-step-clamped",
                format!(
                    "resize_step_px={step} outside [{MIN_RESIZE_STEP_PX}, {MAX_RESIZE_STEP_PX}]"
                ),
            ));
        }

        // 2. Idle timeouts clamped.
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
        // 4. Keybind conflict symmetry: if A conflicts with B, B must conflict with A.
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
    // 3. Bar layout has zero duplicate widgets across all 5 zones.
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
