// SPDX-License-Identifier: MIT

use kylver_luau::{SyncContextInput, SyncDefaultMode, SyncPlugin};
use kylver_protocol::ipc::SyncTargetMode;
use kylver_tokens::ThemeTone;

use super::{SyncConfig, SyncRuntimeInputs, SyncService, detect_target, read_allowed_sync_files};

/// One selected target, evaluated against the same configuration in dry runs and live runs.
pub(super) struct Target<'a> {
    pub id: &'a str,
    pub detected: bool,
    pub active: bool,
    pub effective_tone: ThemeTone,
    pub context: SyncContextInput,
}

impl SyncService {
    pub(super) fn prepare_target<'a>(
        &self,
        plugin: &'a SyncPlugin,
        config: &SyncConfig,
        request: &Request<'_>,
    ) -> Option<Target<'a>> {
        let id = &plugin.manifest().id;
        let user_cfg = config.targets.get(id);
        let detected = detect_target(
            &plugin.manifest().detect,
            self.inner.detector.as_ref(),
            &self.inner.xdg,
        );
        let (_mode, active) = resolve_mode_and_active(
            plugin.manifest().default_mode,
            user_cfg.and_then(|u| u.mode),
            detected,
        );

        let enabled = config.enabled && active;
        if !request.explicit && !enabled {
            return None;
        }
        let effective_tone = user_cfg.and_then(|u| u.tone).unwrap_or(config.tone);
        let user_settings = user_cfg.map(|u| u.settings.clone()).unwrap_or_default();
        let files = read_allowed_sync_files(&plugin.manifest().permissions.reads, &self.inner.xdg);
        let ctx =
            request
                .inputs
                .to_context_input(effective_tone, &self.inner.xdg, files, user_settings);
        Some(Target {
            id,
            detected,
            active,
            effective_tone,
            context: ctx,
        })
    }
}

pub(super) struct Request<'a> {
    pub inputs: &'a SyncRuntimeInputs,
    pub explicit: bool,
}

pub(super) fn resolve_mode_and_active(
    default_mode: SyncDefaultMode,
    user_mode: Option<SyncTargetMode>,
    detected: bool,
) -> (SyncTargetMode, bool) {
    let effective_mode = match user_mode {
        Some(mode) => mode,
        None => match default_mode {
            SyncDefaultMode::Auto => SyncTargetMode::Auto,
            SyncDefaultMode::OptIn => SyncTargetMode::Disabled,
            SyncDefaultMode::Always => SyncTargetMode::Enabled,
        },
    };
    let active = match effective_mode {
        SyncTargetMode::Auto => detected,
        SyncTargetMode::Enabled => true,
        SyncTargetMode::Disabled => false,
    };
    (effective_mode, active)
}
