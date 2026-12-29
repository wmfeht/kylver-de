// SPDX-License-Identifier: MIT

use crate::host::{ConfigFileKind, HostResult, InMemorySettingsHost};
use kylver_luau::{ManifestSource, SyncCategory};
use kylver_protocol::ipc::{
    SyncFileDiff, SyncPreviewReport, SyncRevertMode, SyncRunReport, SyncStatusSnapshot,
    SyncTargetMode, SyncTargetPreview, SyncTargetRunOutcome, SyncTargetState, SyncTargetSummary,
    SyncToneOverride,
};
use kylver_services::SyncPluginDescriptor;
use kylver_tokens::SemanticTokens;
use serde_json::Value;

pub(in crate::host) fn sync_status(host: &InMemorySettingsHost) -> SyncStatusSnapshot {
    let g = host.lock();
    let targets = g
        .sync_targets
        .iter()
        .map(|t| SyncTargetSummary {
            id: t.id.clone(),
            name: t.name.clone(),
            category: t.category.as_str().to_owned(),
            source: match t.source {
                ManifestSource::Bundled => "bundled".to_owned(),
                ManifestSource::User => "user".to_owned(),
            },
            mode: t.mode,
            tone_override: t.tone_override,
            effective_tone: t.effective_tone,
            detected: t.detected,
            active: t.active,
            status: t.status,
            last_run_unix: t.last_run_unix,
            last_error: t.last_error.clone(),
            conflict_paths: t.conflict_paths.clone(),
            owned_file_count: t.owned_file_count,
        })
        .collect();
    SyncStatusSnapshot {
        enabled: g.sync_enabled,
        auto_sync_on_change: g.sync_auto,
        global_tone: g.sync_global_tone,
        last_context_hash: Some("sha256:fixture".to_owned()),
        targets,
    }
}

pub(in crate::host) fn sync_plugin_descriptors(
    host: &InMemorySettingsHost,
) -> Vec<SyncPluginDescriptor> {
    host.lock().sync_targets.clone()
}

pub(in crate::host) fn sync_set_enabled(host: &InMemorySettingsHost, enabled: bool) -> HostResult {
    let mut g = host.lock();
    g.guard_config_write(ConfigFileKind::Sync)?;
    g.sync_enabled = enabled;
    Ok(())
}

pub(in crate::host) fn sync_set_auto(host: &InMemorySettingsHost, auto_sync: bool) -> HostResult {
    let mut g = host.lock();
    g.guard_config_write(ConfigFileKind::Sync)?;
    g.sync_auto = auto_sync;
    Ok(())
}

pub(in crate::host) fn sync_set_target_mode(
    host: &InMemorySettingsHost,
    id: &str,
    mode: SyncTargetMode,
) -> HostResult {
    let mut g = host.lock();
    g.guard_config_write(ConfigFileKind::Sync)?;
    let target = g.sync_target(id)?;
    target.mode = mode;
    target.active = match mode {
        SyncTargetMode::Enabled => true,
        SyncTargetMode::Disabled => false,
        SyncTargetMode::Auto => target.detected,
    };
    target.status = match mode {
        SyncTargetMode::Disabled => SyncTargetState::Disabled,
        SyncTargetMode::Auto if !target.detected => SyncTargetState::NotDetected,
        _ => match target.status {
            SyncTargetState::Disabled | SyncTargetState::NotDetected => SyncTargetState::NeverRun,
            other => other,
        },
    };
    Ok(())
}

pub(in crate::host) fn sync_set_target_tone(
    host: &InMemorySettingsHost,
    id: &str,
    tone: SyncToneOverride,
) -> HostResult {
    let mut g = host.lock();
    g.guard_config_write(ConfigFileKind::Sync)?;
    let global = g.sync_global_tone;
    let target = g.sync_target(id)?;
    target.tone_override = tone.as_tone();
    target.effective_tone = target.tone_override.unwrap_or(global);
    Ok(())
}

fn edit_sync_target(
    host: &InMemorySettingsHost,
    id: &str,
    mutate: impl FnOnce(&mut SyncPluginDescriptor),
) -> HostResult {
    let mut g = host.lock();
    g.guard_config_write(ConfigFileKind::Sync)?;
    mutate(g.sync_target(id)?);
    Ok(())
}

pub(in crate::host) fn sync_set_target_setting(
    host: &InMemorySettingsHost,
    id: &str,
    key: &str,
    value: Value,
) -> HostResult {
    edit_sync_target(host, id, |target| {
        target.user_settings.insert(key.to_owned(), value.clone());
        target.resolved_settings.insert(key.to_owned(), value);
    })
}

pub(in crate::host) fn sync_reset_target_settings(
    host: &InMemorySettingsHost,
    id: &str,
) -> HostResult {
    edit_sync_target(host, id, |target| {
        target.user_settings.clear();
        target.resolved_settings = target.defaults.clone();
    })
}

pub(in crate::host) fn sync_run(
    host: &InMemorySettingsHost,
    target: Option<&str>,
    force: bool,
) -> HostResult<SyncRunReport> {
    let mut g = host.lock();
    g.sync_run_calls.push((target.map(str::to_owned), force));
    g.validate_target(target)?;
    let enabled = g.sync_enabled;
    let mut outcomes = Vec::new();
    for item in &mut g.sync_targets {
        if selected(item, target, enabled) {
            outcomes.push(run_target(item, force));
        }
    }
    Ok(SyncRunReport { targets: outcomes })
}

pub(in crate::host) fn sync_preview(
    host: &InMemorySettingsHost,
    target: Option<&str>,
) -> HostResult<SyncPreviewReport> {
    let mut g = host.lock();
    g.sync_preview_calls.push(target.map(str::to_owned));
    g.validate_target(target)?;
    let global_tone = g.sync_global_tone;
    let base_tokens = g.theme_snapshot.tokens.clone();
    let enabled = g.sync_enabled;
    let mut previews = Vec::new();
    for item in &g.sync_targets {
        if selected(item, target, enabled) {
            previews.push(preview_target(item, &base_tokens));
        }
    }
    Ok(SyncPreviewReport {
        global_tone,
        targets: previews,
    })
}

pub(in crate::host) fn sync_revert(
    host: &InMemorySettingsHost,
    id: &str,
    mode: SyncRevertMode,
) -> HostResult<SyncTargetRunOutcome> {
    let mut g = host.lock();
    g.sync_revert_calls.push(id.to_owned());
    g.sync_revert_modes.push((id.to_owned(), mode));
    let target = g.sync_target(id)?;
    if mode == SyncRevertMode::Safe && !target.conflict_paths.is_empty() {
        return Ok(SyncTargetRunOutcome {
            target_id: id.to_owned(),
            status: SyncTargetState::Conflict,
            conflicts: target.conflict_paths.clone(),
            ..SyncTargetRunOutcome::default()
        });
    }
    let reverted_files = if mode == SyncRevertMode::Keep {
        0
    } else {
        target.owned_file_count
    };
    target.owned_file_count = 0;
    target.conflict_paths.clear();
    target.last_error = None;
    target.status = match target.mode {
        SyncTargetMode::Disabled => SyncTargetState::Disabled,
        SyncTargetMode::Auto if !target.detected => SyncTargetState::NotDetected,
        _ => SyncTargetState::NeverRun,
    };
    Ok(SyncTargetRunOutcome {
        target_id: id.to_owned(),
        status: SyncTargetState::Ok,
        files_written: reverted_files,
        ..SyncTargetRunOutcome::default()
    })
}

pub(in crate::host) fn sync_reload_plugins(host: &InMemorySettingsHost) -> HostResult {
    let mut g = host.lock();
    g.sync_reload_calls = g.sync_reload_calls.saturating_add(1);
    Ok(())
}

impl super::InMemoryInner {
    pub(in crate::host) fn refresh_sync_tone_from_appearance(&mut self) {
        let tone = self
            .shell_config
            .theme_variant(&self.theme_snapshot.active_preset);
        self.sync_global_tone = tone;
        for target in &mut self.sync_targets {
            if target.tone_override.is_none() {
                target.effective_tone = tone;
            }
        }
    }

    fn sync_target(&mut self, id: &str) -> HostResult<&mut SyncPluginDescriptor> {
        self.sync_targets
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| format!("Unknown sync target `{id}`"))
    }

    fn validate_target(&self, target: Option<&str>) -> HostResult {
        if let Some(id) = target
            && !self.sync_targets.iter().any(|t| t.id == id)
        {
            return Err(format!("Unknown sync target `{id}`"));
        }

        Ok(())
    }
}

fn selected(item: &SyncPluginDescriptor, target: Option<&str>, enabled: bool) -> bool {
    match target {
        Some(id) => item.id == id,
        None => enabled && item.active,
    }
}

fn run_target(item: &mut SyncPluginDescriptor, force: bool) -> SyncTargetRunOutcome {
    if !force && !item.conflict_paths.is_empty() {
        return SyncTargetRunOutcome {
            target_id: item.id.clone(),
            status: SyncTargetState::Conflict,
            conflicts: item.conflict_paths.clone(),
            ..SyncTargetRunOutcome::default()
        };
    }
    item.conflict_paths.clear();
    item.last_error = None;
    item.status = match item.mode {
        SyncTargetMode::Disabled => SyncTargetState::Disabled,
        SyncTargetMode::Auto if !item.detected => SyncTargetState::NotDetected,
        SyncTargetMode::Auto | SyncTargetMode::Enabled => SyncTargetState::Ok,
    };
    item.last_run_unix = Some(1_797_200_100);
    item.owned_file_count = item.owned_file_count.max(1);
    SyncTargetRunOutcome {
        target_id: item.id.clone(),
        status: SyncTargetState::Ok,
        files_written: 1,
        files_unchanged: 0,
        gsettings_changed: usize::from(item.id == "kylver.gtk"),
        reloads_fired: usize::from(item.category == SyncCategory::Terminal),
        conflicts: Vec::new(),
        error: None,
    }
}

fn preview_target(item: &SyncPluginDescriptor, base_tokens: &SemanticTokens) -> SyncTargetPreview {
    let toned = base_tokens.with_tone(item.effective_tone);
    let bg_hex = toned.surface.base.to_hex_rgb();
    let fg_hex = toned.text.base.to_hex_rgb();
    let accent_hex = toned.surface.accent.to_hex_rgb();
    let slug = item.id.strip_prefix("kylver.").unwrap_or(&item.id);
    let file_path = format!("/virtual/config/{slug}/kylver-theme.conf");
    let conflict = !item.conflict_paths.is_empty();
    let diff = format!(
        "--- {file_path}\n+++ {file_path}\n@@ -1,3 +1,3 @@\n-background #101218\n+background {bg_hex}\n-foreground #d8dee9\n+foreground {fg_hex}\n-accent #5e9cff\n+accent {accent_hex}\n"
    );
    let gsettings = if item.id == "kylver.gtk" {
        vec![format!(
            "org.gnome.desktop.interface color-scheme = '{}'",
            if toned.is_light {
                "prefer-light"
            } else {
                "prefer-dark"
            }
        )]
    } else {
        Vec::new()
    };
    let reloads = match item.id.as_str() {
        "kylver.kitty" => vec!["signal SIGUSR1 -> kitty".to_owned()],
        "kylver.ghostty" => vec!["signal SIGUSR2 -> ghostty".to_owned()],
        "kylver.btop" => vec!["signal SIGUSR2 -> btop".to_owned()],
        _ => Vec::new(),
    };
    SyncTargetPreview {
        target_id: item.id.clone(),
        detected: item.detected,
        active: item.active,
        effective_tone: item.effective_tone,
        files: vec![SyncFileDiff {
            path: file_path,
            op_kind: "write".to_owned(),
            changed: true,
            conflict,
            unified_diff: diff,
        }],
        gsettings,
        reloads,
        error: item.last_error.clone(),
    }
}
