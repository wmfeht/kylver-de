// SPDX-License-Identifier: MIT

//! Configuration ownership and single-assignment rules for head edits.
use super::{
    ConfigError, ConfigHeadError, ConfiguredHead, HeadConfigEdits, KylverState, Ordering,
    OutputConfigHeadData, OutputHeadData, OutputManagerId, OutputModeData, PendingConfiguration,
    RequestedMode, Resource, WEnum, ZwlrOutputConfigurationHeadV1, ZwlrOutputHeadV1,
    ZwlrOutputModeV1, scale_to_scale_120, zwlr_output_configuration_head_v1::Request,
};

pub(super) fn is_head_stale(
    state: &KylverState,
    manager_id: OutputManagerId,
    head: &ZwlrOutputHeadV1,
    head_data: &OutputHeadData,
) -> bool {
    if head_data.finished.load(Ordering::Relaxed) {
        return true;
    }
    if let Some(bound) = state.output_management.managers.get(&manager_id) {
        return !bound.heads.get(&head_data.output_id).is_some_and(|h| {
            h.resource.id() == head.id() && h.head_generation == head_data.head_generation
        });
    }
    false
}

impl PendingConfiguration {
    pub(super) fn record(
        &mut self,
        data: &OutputHeadData,
        stale: bool,
        setting: ConfiguredHead,
    ) -> Result<(), (ConfigError, String)> {
        if self.used {
            let message = match setting {
                ConfiguredHead::Enabled(_) => {
                    "enable_head sent after configuration was tested or applied"
                }
                ConfiguredHead::Disabled => {
                    "disable_head sent after configuration was tested or applied"
                }
            };
            return Err((ConfigError::AlreadyUsed, message.to_owned()));
        }
        if data.manager_id != self.manager_id {
            self.foreign_head_error = true;
            return Ok(());
        }
        if stale {
            self.stale_head_error = true;
            return Ok(());
        }
        if self.heads.contains_key(&data.output_id) {
            return Err((
                ConfigError::AlreadyConfiguredHead,
                format!("head {:?} was already configured", data.output_id),
            ));
        }
        self.heads.insert(data.output_id, setting);
        Ok(())
    }
}

impl HeadConfigEdits {
    pub(super) fn set(
        &mut self,
        resource: &ZwlrOutputConfigurationHeadV1,
        data: &OutputConfigHeadData,
        request: Request,
    ) {
        match request {
            Request::SetMode { mode } => set_once(resource, "mode", &mut self.mode, || {
                listed_mode(data, &mode)
            }),
            Request::SetCustomMode {
                width,
                height,
                refresh,
            } => set_once(resource, "mode", &mut self.mode, || {
                custom_mode(width, height, refresh)
            }),
            Request::SetPosition { x, y } => {
                set_once(resource, "position", &mut self.position, || Ok((x, y)))
            }
            Request::SetTransform { transform } => set_once(
                resource,
                "transform",
                &mut self.transform,
                || match transform {
                    WEnum::Value(value) => Ok(value),
                    WEnum::Unknown(raw) => Err((
                        ConfigHeadError::InvalidTransform,
                        format!("unknown wl_output.transform value {raw}"),
                    )),
                },
            ),
            Request::SetScale { scale } => set_once(resource, "scale", &mut self.scale_120, || {
                scale_to_scale_120(scale).ok_or_else(|| {
                    (
                        ConfigHeadError::InvalidScale,
                        format!("scale must be positive and finite, got {scale}"),
                    )
                })
            }),
            Request::SetAdaptiveSync { state } => set_once(
                resource,
                "adaptive_sync",
                &mut self.adaptive_sync,
                || match state {
                    WEnum::Value(value) => Ok(value),
                    WEnum::Unknown(raw) => Err((
                        ConfigHeadError::InvalidAdaptiveSyncState,
                        format!("unknown adaptive_sync_state value {raw}"),
                    )),
                },
            ),
            _ => {}
        }
    }
}

type EditResult<T> = Result<T, (ConfigHeadError, String)>;

// Check duplicates before parsing the new value: AlreadySet takes precedence.
fn set_once<T>(
    resource: &ZwlrOutputConfigurationHeadV1,
    field: &str,
    slot: &mut Option<T>,
    parse: impl FnOnce() -> EditResult<T>,
) {
    if slot.is_some() {
        resource.post_error(
            ConfigHeadError::AlreadySet,
            format!("{field} has already been set on this head configuration"),
        );
        return;
    }
    match parse() {
        Ok(value) => *slot = Some(value),
        Err((error, message)) => resource.post_error(error, message),
    }
}

fn listed_mode(data: &OutputConfigHeadData, mode: &ZwlrOutputModeV1) -> EditResult<RequestedMode> {
    let Some(mode_data) = mode.data::<OutputModeData>() else {
        return Err((
            ConfigHeadError::InvalidMode,
            "mode resource is unknown".to_owned(),
        ));
    };
    if !mode_data.belongs_to(data) {
        return Err((
            ConfigHeadError::InvalidMode,
            "mode does not belong to the configured head".to_owned(),
        ));
    }
    Ok(RequestedMode::Listed(mode_data.spec))
}

impl OutputModeData {
    fn belongs_to(&self, data: &OutputConfigHeadData) -> bool {
        self.manager_id == data.manager_id
            && self.output_id == data.output_id
            && self.head_generation == data.head_generation
    }
}

fn custom_mode(width: i32, height: i32, refresh: i32) -> EditResult<RequestedMode> {
    let invalid_size = width <= 0 || height <= 0;
    if invalid_size || refresh < 0 {
        return Err((
            ConfigHeadError::InvalidCustomMode,
            format!("invalid custom mode {width}x{height}@{refresh}mHz"),
        ));
    }
    Ok(RequestedMode::Custom {
        width: u32::try_from(width).unwrap_or(1),
        height: u32::try_from(height).unwrap_or(1),
        refresh_mhz: u32::try_from(refresh).unwrap_or(0),
    })
}
