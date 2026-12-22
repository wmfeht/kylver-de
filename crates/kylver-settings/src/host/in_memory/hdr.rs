// SPDX-License-Identifier: MIT

//! Deterministic in-memory HDR host operations for headless tests and UI verification.

use kylver_protocol::ipc::{HdrCommand, HdrPresetTarget, HdrSaveScope};
use kylver_tokens::hdr::{
    CaptureHdrConfig, CaptureHdrPatch, HdrContentPatch, HdrRuleSource, MatchPattern,
    OutputHdrConfig, OutputHdrPatch, OverriddenFieldMask, ResolvedWindowHdr, SdrToHdrPatch,
    WindowHdrMatcher, WindowHdrRule, diff_hdr_config, diff_sdr_config, hdr_preset_by_slug,
    sanitize_capture_config, sanitize_hdr_config, sanitize_output_config, sanitize_sdr_config,
    validate_capture_patch, validate_hdr_patch, validate_output_patch, validate_sdr_patch,
    validate_window_rule,
};

use crate::host::{HdrSettingsSnapshot, HostResult, InMemorySettingsHost};

#[path = "hdr_calibration.rs"]
mod calibration;
pub(in crate::host) use calibration::*;

pub(in crate::host) fn load_hdr_settings(host: &InMemorySettingsHost) -> HdrSettingsSnapshot {
    host.lock().hdr.clone()
}

pub(in crate::host) fn hdr_output_get(
    host: &InMemorySettingsHost,
    output: &str,
) -> HostResult<OutputHdrConfig> {
    let name = trimmed_non_empty(output, "Output connector name")?;
    let mut g = host.lock();
    g.hdr_commands.push(HdrCommand::OutputGet {
        output: name.clone(),
    });
    if let Some(cfg) = g.hdr.outputs.get(&name) {
        return Ok(cfg.clone());
    }
    let serial = g
        .displays
        .outputs
        .iter()
        .find(|o| o.name == name)
        .map(|o| o.serial.clone())
        .unwrap_or_default();
    Ok(OutputHdrConfig {
        name,
        serial,
        ..OutputHdrConfig::default()
    })
}

pub(in crate::host) fn hdr_output_set(
    host: &InMemorySettingsHost,
    output: &str,
    patch: &OutputHdrPatch,
) -> HostResult {
    let name = trimmed_non_empty(output, "Output connector name")?;
    validate_output_patch(patch).map_err(|e| format!("{e:?}"))?;
    let mut g = host.lock();
    g.hdr_commands.push(HdrCommand::OutputSet {
        output: name.clone(),
        patch: patch.clone(),
    });
    let serial = g
        .displays
        .outputs
        .iter()
        .find(|o| o.name == name)
        .map(|o| o.serial.clone())
        .unwrap_or_default();
    let cfg = g
        .hdr
        .outputs
        .entry(name.clone())
        .or_insert_with(|| OutputHdrConfig {
            name: name.clone(),
            serial,
            ..OutputHdrConfig::default()
        });
    patch.apply_to(cfg);
    let mut warnings = Vec::new();
    sanitize_output_config(cfg, &name, &mut warnings);
    if let Some(out) = g.displays.outputs.iter_mut().find(|o| o.name == name)
        && let Some(force) = patch.force_hdr_capable
    {
        out.hdr_capable = force || out.edid_max_luminance_nits.is_some();
        if !out.hdr_capable {
            out.hdr_enabled = false;
            out.hdr_active = false;
            out.hdr_revert_remaining_secs = None;
        }
    }
    Ok(())
}

pub(in crate::host) fn hdr_defaults_set(
    host: &InMemorySettingsHost,
    sdr: Option<&SdrToHdrPatch>,
    hdr: Option<&HdrContentPatch>,
) -> HostResult {
    if let Some(p) = sdr {
        validate_sdr_patch(p).map_err(|e| format!("{e:?}"))?;
    }
    if let Some(p) = hdr {
        validate_hdr_patch(p).map_err(|e| format!("{e:?}"))?;
    }
    let mut g = host.lock();
    g.hdr_commands.push(HdrCommand::DefaultsSet {
        sdr: sdr.cloned(),
        hdr: hdr.cloned(),
    });
    let mut warnings = Vec::new();
    if let Some(p) = sdr {
        let base = g.hdr.defaults.sdr;
        p.apply_to(&mut g.hdr.defaults.sdr, &base);
        sanitize_sdr_config(&mut g.hdr.defaults.sdr, "defaults.sdr", &mut warnings);
    }
    if let Some(p) = hdr {
        let base = g.hdr.defaults.hdr;
        p.apply_to(&mut g.hdr.defaults.hdr, &base);
        sanitize_hdr_config(&mut g.hdr.defaults.hdr, "defaults.hdr", &mut warnings);
    }
    Ok(())
}

pub(in crate::host) fn hdr_capture_get(
    host: &InMemorySettingsHost,
) -> HostResult<CaptureHdrConfig> {
    let mut g = host.lock();
    g.hdr_commands.push(HdrCommand::CaptureGet);
    Ok(g.hdr.capture)
}

pub(in crate::host) fn hdr_capture_set(
    host: &InMemorySettingsHost,
    patch: &CaptureHdrPatch,
) -> HostResult {
    validate_capture_patch(patch).map_err(|e| format!("{e:?}"))?;
    let mut g = host.lock();
    g.hdr_commands.push(HdrCommand::CaptureSet {
        patch: patch.clone(),
    });
    patch.apply_to(&mut g.hdr.capture);
    let mut warnings = Vec::new();
    sanitize_capture_config(&mut g.hdr.capture, "capture", &mut warnings);
    Ok(())
}

pub(in crate::host) fn hdr_window_get(
    host: &InMemorySettingsHost,
    window_id: Option<u64>,
) -> HostResult<ResolvedWindowHdr> {
    let mut g = host.lock();
    g.hdr_commands.push(HdrCommand::WindowGet { window_id });
    let id = resolve_window_id(&g.hdr, window_id)?;
    Ok(resolve_window_profile(&g.hdr, id))
}

pub(in crate::host) fn hdr_window_set(
    host: &InMemorySettingsHost,
    window_id: Option<u64>,
    sdr: Option<&SdrToHdrPatch>,
    hdr: Option<&HdrContentPatch>,
) -> HostResult {
    if let Some(p) = sdr {
        validate_sdr_patch(p).map_err(|e| format!("{e:?}"))?;
    }
    if let Some(p) = hdr {
        validate_hdr_patch(p).map_err(|e| format!("{e:?}"))?;
    }
    let mut g = host.lock();
    g.hdr_commands.push(HdrCommand::WindowSet {
        window_id,
        sdr: sdr.cloned(),
        hdr: hdr.cloned(),
    });
    let id = resolve_window_id(&g.hdr, window_id)?;
    let (base_sdr, base_hdr) = (g.hdr.defaults.sdr, g.hdr.defaults.hdr);
    let entry = g.hdr_session_overrides.entry(id).or_default();
    if let Some(p) = sdr {
        entry.0.merge_preserving_clears(p);
    }
    if let Some(p) = hdr {
        entry.1.merge_preserving_clears(p);
    }
    let (mut resolved_sdr, mut resolved_hdr) = (base_sdr, base_hdr);
    let (session_sdr, session_hdr) = entry.clone();
    session_sdr.apply_to(&mut resolved_sdr, &base_sdr);
    session_hdr.apply_to(&mut resolved_hdr, &base_hdr);
    let mut warnings = Vec::new();
    sanitize_sdr_config(&mut resolved_sdr, "window.sdr", &mut warnings);
    sanitize_hdr_config(&mut resolved_hdr, "window.hdr", &mut warnings);

    let has_override = !session_sdr.is_empty() || !session_hdr.is_empty();
    let mask = OverriddenFieldMask {
        sdr_bits: session_sdr.set_field_bits(),
        hdr_bits: session_hdr.set_field_bits(),
        session_sdr_bits: session_sdr.set_field_bits(),
        session_hdr_bits: session_hdr.set_field_bits(),
    };
    let resolved = ResolvedWindowHdr {
        sdr: resolved_sdr,
        hdr: resolved_hdr,
        source: if has_override {
            HdrRuleSource::SessionOverride
        } else {
            HdrRuleSource::OutputDefault
        },
        overridden_fields: mask,
        effective_peak_nits: 1000.0,
        ..ResolvedWindowHdr::default()
    };
    g.hdr.window_profiles.insert(id, resolved);
    if let Some(win) = g.hdr.open_windows.iter_mut().find(|w| w.id == id) {
        win.has_hdr_override = has_override;
        win.hdr_override_source = if has_override {
            "session-override".to_owned()
        } else {
            "output-default".to_owned()
        };
    }
    Ok(())
}

pub(in crate::host) fn hdr_window_save(
    host: &InMemorySettingsHost,
    window_id: Option<u64>,
    scope: HdrSaveScope,
    label: Option<&str>,
    output_scoped: bool,
) -> HostResult {
    let mut g = host.lock();
    g.hdr_commands.push(HdrCommand::WindowSave {
        window_id,
        scope,
        label: label.map(str::to_owned),
        output_scoped,
    });
    let id = resolve_window_id(&g.hdr, window_id)?;
    let win = g
        .hdr
        .open_windows
        .iter()
        .find(|w| w.id == id)
        .cloned()
        .ok_or_else(|| format!("Unknown window `{id}`"))?;
    let (session_sdr, session_hdr) = g.hdr_session_overrides.remove(&id).unwrap_or_default();
    let mut sdr = SdrToHdrPatch::default();
    let mut hdr = HdrContentPatch::default();
    sdr.merge_stripping_clears(&session_sdr);
    hdr.merge_stripping_clears(&session_hdr);

    let rule_id = format!("{}-{id}", scope.as_str());
    let rule = WindowHdrRule {
        id: rule_id.clone(),
        label: label
            .filter(|s| !s.trim().is_empty())
            .map_or_else(|| win.title.clone(), str::to_owned),
        enabled: true,
        matcher: WindowHdrMatcher {
            app_id: MatchPattern::Exact(win.app_id),
            title: (scope == HdrSaveScope::Window).then_some(MatchPattern::Exact(win.title)),
            output_name: output_scoped.then_some(win.output_name),
            output_serial: None,
        },
        sdr,
        hdr,
        session_gen: 0,
    };
    g.hdr.window_rules.retain(|r| r.id != rule_id);
    g.hdr.window_rules.push(rule);
    if let Some(w) = g.hdr.open_windows.iter_mut().find(|w| w.id == id) {
        w.has_hdr_override = true;
        w.hdr_override_source = "saved-rule".to_owned();
    }
    Ok(())
}

pub(in crate::host) fn hdr_window_reset(
    host: &InMemorySettingsHost,
    window_id: Option<u64>,
    delete_saved: bool,
) -> HostResult {
    let mut g = host.lock();
    g.hdr_commands.push(HdrCommand::WindowReset {
        window_id,
        delete_saved,
    });
    let id = resolve_window_id(&g.hdr, window_id)?;
    g.hdr_session_overrides.remove(&id);
    g.hdr.window_profiles.remove(&id);
    if delete_saved {
        let app_id = g
            .hdr
            .open_windows
            .iter()
            .find(|w| w.id == id)
            .map(|w| w.app_id.clone());
        if let Some(app_id) = app_id {
            g.hdr
                .window_rules
                .retain(|r| r.matcher.app_id.as_str() != app_id);
        }
    }
    if let Some(w) = g.hdr.open_windows.iter_mut().find(|w| w.id == id) {
        w.has_hdr_override = false;
        w.hdr_override_source = "output-default".to_owned();
    }
    Ok(())
}

pub(in crate::host) fn hdr_rule_upsert(
    host: &InMemorySettingsHost,
    rule: &WindowHdrRule,
) -> HostResult {
    validate_window_rule(rule).map_err(|e| format!("{e:?}"))?;
    let mut g = host.lock();
    g.hdr_commands
        .push(HdrCommand::RuleUpsert { rule: rule.clone() });
    if let Some(existing) = g.hdr.window_rules.iter_mut().find(|r| r.id == rule.id) {
        *existing = rule.clone();
    } else {
        g.hdr.window_rules.push(rule.clone());
    }
    Ok(())
}

pub(in crate::host) fn hdr_rule_delete(host: &InMemorySettingsHost, id: &str) -> HostResult {
    let trimmed = trimmed_non_empty(id, "HDR rule ID")?;
    let mut g = host.lock();
    g.hdr_commands.push(HdrCommand::RuleDelete {
        id: trimmed.clone(),
    });
    g.hdr.window_rules.retain(|r| r.id != trimmed);
    Ok(())
}

pub(in crate::host) fn hdr_preset_apply(
    host: &InMemorySettingsHost,
    target: &HdrPresetTarget,
    slug: &str,
) -> HostResult {
    let preset = hdr_preset_by_slug(slug).ok_or_else(|| format!("Unknown HDR preset `{slug}`"))?;
    let mut g = host.lock();
    g.hdr_commands.push(HdrCommand::PresetApply {
        target: target.clone(),
        slug: slug.to_owned(),
    });
    match target {
        HdrPresetTarget::Defaults => {
            let (base_sdr, base_hdr) = (g.hdr.defaults.sdr, g.hdr.defaults.hdr);
            preset.sdr.apply_to(&mut g.hdr.defaults.sdr, &base_sdr);
            preset.hdr.apply_to(&mut g.hdr.defaults.hdr, &base_hdr);
        }
        HdrPresetTarget::Output { name } => {
            let serial = g
                .displays
                .outputs
                .iter()
                .find(|o| o.name == *name)
                .map(|o| o.serial.clone())
                .unwrap_or_default();
            let cfg = g
                .hdr
                .outputs
                .entry(name.clone())
                .or_insert_with(|| OutputHdrConfig {
                    name: name.clone(),
                    serial,
                    ..OutputHdrConfig::default()
                });
            cfg.sdr_defaults.merge_stripping_clears(&preset.sdr);
            cfg.hdr_defaults.merge_stripping_clears(&preset.hdr);
        }
        HdrPresetTarget::Window { window_id } => {
            let (mut sdr, mut hdr) = (g.hdr.defaults.sdr, g.hdr.defaults.hdr);
            preset.sdr.apply_to(&mut sdr, &g.hdr.defaults.sdr);
            preset.hdr.apply_to(&mut hdr, &g.hdr.defaults.hdr);
            let sdr_patch = diff_sdr_config(&sdr, &g.hdr.defaults.sdr);
            let hdr_patch = diff_hdr_config(&hdr, &g.hdr.defaults.hdr);
            let entry = g.hdr_session_overrides.entry(*window_id).or_default();
            entry.0.merge_preserving_clears(&sdr_patch);
            entry.1.merge_preserving_clears(&hdr_patch);
        }
    }
    Ok(())
}

pub(in crate::host) fn hdr_reload(host: &InMemorySettingsHost) -> HostResult {
    let mut g = host.lock();
    g.hdr_commands.push(HdrCommand::Reload);
    g.hdr_reload_calls = g.hdr_reload_calls.saturating_add(1);
    Ok(())
}

fn trimmed_non_empty(raw: &str, label: &str) -> HostResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    Ok(trimmed.to_owned())
}

fn resolve_window_id(snap: &HdrSettingsSnapshot, window_id: Option<u64>) -> HostResult<u64> {
    if let Some(id) = window_id {
        return Ok(id);
    }
    snap.open_windows
        .iter()
        .find(|w| w.focused)
        .or_else(|| snap.open_windows.first())
        .map(|w| w.id)
        .ok_or_else(|| "No focused window".to_owned())
}

fn resolve_window_profile(snap: &HdrSettingsSnapshot, id: u64) -> ResolvedWindowHdr {
    if let Some(profile) = snap.window_profiles.get(&id) {
        return profile.clone();
    }
    ResolvedWindowHdr {
        sdr: snap.defaults.sdr,
        hdr: snap.defaults.hdr,
        effective_peak_nits: 1000.0,
        ..ResolvedWindowHdr::default()
    }
}
