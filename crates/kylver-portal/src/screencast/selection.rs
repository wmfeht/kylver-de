// SPDX-License-Identifier: MIT

//! Validate SelectSources options and resolve saved targets against the current catalog.

use super::{
    AVAILABLE_SOURCE_TYPES, CURSOR_MODE_HIDDEN, SOURCE_TYPE_MONITOR, SOURCE_TYPE_WINDOW,
    ScreenCastError,
};
use crate::{
    restore_tokens::{PersistMode, RestoreTargetKind, RestoreTargetSpec, RestoreTokenRecord},
    wayland_capture::{
        CaptureCatalog, CaptureTarget, CursorMode, OutputCatalogEntry, ToplevelCatalogEntry,
    },
};
use std::collections::HashMap;
use zbus::zvariant::OwnedValue;

/// Maximum accepted byte length for a `restore_token` supplied in `SelectSources`.
const MAX_RESTORE_TOKEN_LEN: usize = 256;

/// Validated `SelectSources` options saved on a ScreenCast session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectSourcesParams {
    /// Allowed source type bitmask (`1..=3`).
    pub types: u32,
    /// Whether multiple sources may be selected simultaneously.
    pub multiple: bool,
    /// Selected cursor rendering mode (`Hidden`, `Embedded`, or `Metadata`).
    pub cursor_mode: CursorMode,
    /// Optional restore token provided by the caller to skip interactive picking.
    pub restore_token: Option<String>,
    /// Requested persistence policy (`0`, `1`, or `2`).
    pub persist_mode: PersistMode,
}

impl SelectSourcesParams {
    /// Returns `true` when monitor sources are enabled in `types`.
    #[must_use]
    pub const fn allow_monitors(&self) -> bool {
        (self.types & SOURCE_TYPE_MONITOR) != 0
    }

    /// Returns `true` when window sources are enabled in `types`.
    #[must_use]
    pub const fn allow_windows(&self) -> bool {
        (self.types & SOURCE_TYPE_WINDOW) != 0
    }
}

/// Target specification resolved from the live catalog for stream startup.
#[derive(Debug, Clone)]
pub struct ResolvedCaptureSource {
    /// Stable stream ID (e.g. `"monitor:DP-1"` or `"window:<id>"`).
    pub id: String,
    /// Underlying Wayland capture target.
    pub target: CaptureTarget,
    /// Restore-token target descriptor for persisting this selection.
    pub restore_spec: RestoreTargetSpec,
    /// Portal source type (`1` Monitor or `2` Window).
    pub source_type: u32,
    /// Stable mapping ID (connector name or toplevel identifier).
    pub mapping_id: String,
    /// Human-readable target label used in PipeWire `node.description`.
    pub target_label: String,
    /// Logical `(x, y)` desktop position.
    pub position: (i32, i32),
    /// Initial width in pixels (`>= 1` fallback if unknown until capture constraints arrive).
    pub width: u32,
    /// Initial height in pixels (`>= 1` fallback if unknown until capture constraints arrive).
    pub height: u32,
    /// Maximum refresh rate in Hz.
    pub max_refresh_hz: u32,
}

impl ResolvedCaptureSource {
    pub(super) fn from_output(output: &OutputCatalogEntry) -> Self {
        let width = u32::try_from(if output.mode_width > 0 {
            output.mode_width
        } else {
            output.logical_width.max(1)
        })
        .unwrap_or(1920)
        .max(1);
        let height = u32::try_from(if output.mode_height > 0 {
            output.mode_height
        } else {
            output.logical_height.max(1)
        })
        .unwrap_or(1080)
        .max(1);
        Self {
            id: format!("monitor:{}", output.connector_name),
            target: CaptureTarget::Output(output.connector_name.clone()),
            restore_spec: RestoreTargetSpec {
                target_kind: RestoreTargetKind::Monitor,
                connector_name: Some(output.connector_name.clone()),
                target_app_id: None,
                window_title_hint: None,
            },
            source_type: SOURCE_TYPE_MONITOR,
            mapping_id: output.connector_name.clone(),
            target_label: output.connector_name.clone(),
            position: (output.logical_x, output.logical_y),
            width,
            height,
            max_refresh_hz: output.refresh_hz(),
        }
    }

    pub(super) fn from_toplevel(
        toplevel: &ToplevelCatalogEntry,
        width_hint: u32,
        height_hint: u32,
    ) -> Self {
        let label = if !toplevel.title.is_empty() {
            toplevel.title.clone()
        } else if !toplevel.app_id.is_empty() {
            toplevel.app_id.clone()
        } else {
            toplevel.identifier.clone()
        };
        Self {
            id: format!("window:{}", toplevel.identifier),
            target: CaptureTarget::Toplevel(toplevel.identifier.clone()),
            restore_spec: RestoreTargetSpec {
                target_kind: RestoreTargetKind::Window,
                connector_name: None,
                target_app_id: (!toplevel.app_id.is_empty()).then(|| toplevel.app_id.clone()),
                window_title_hint: (!toplevel.title.is_empty()).then(|| toplevel.title.clone()),
            },
            source_type: SOURCE_TYPE_WINDOW,
            mapping_id: toplevel.identifier.clone(),
            target_label: label,
            position: (0, 0),
            width: width_hint.max(1),
            height: height_hint.max(1),
            max_refresh_hz: 60,
        }
    }
}

/// Parses and validates the `options` dictionary passed to `ScreenCast.SelectSources`.
///
/// # Errors
/// Returns [`ScreenCastError::InvalidOption`] when `types`, `multiple`, `cursor_mode`,
/// `restore_token`, or `persist_mode` have invalid types or out-of-range values.
pub fn parse_select_sources_options(
    options: &HashMap<String, OwnedValue>,
) -> Result<SelectSourcesParams, ScreenCastError> {
    let types = match options.get("types") {
        Some(val) => u32::try_from(val)
            .map_err(|_| ScreenCastError::InvalidOption("`types` must be u32".to_owned()))?,
        None => SOURCE_TYPE_MONITOR,
    };
    if types == 0 || (types & !AVAILABLE_SOURCE_TYPES) != 0 {
        return Err(ScreenCastError::InvalidOption(format!(
            "unsupported `types` bitmask: {types} (allowed: 1..={AVAILABLE_SOURCE_TYPES})"
        )));
    }

    let multiple = match options.get("multiple") {
        Some(val) => bool::try_from(val)
            .map_err(|_| ScreenCastError::InvalidOption("`multiple` must be bool".to_owned()))?,
        None => false,
    };

    let cursor_mode_bits = match options.get("cursor_mode") {
        Some(val) => u32::try_from(val)
            .map_err(|_| ScreenCastError::InvalidOption("`cursor_mode` must be u32".to_owned()))?,
        None => CURSOR_MODE_HIDDEN,
    };
    let cursor_mode = CursorMode::from_portal_bits(cursor_mode_bits).ok_or_else(|| {
        ScreenCastError::InvalidOption(format!(
            "invalid `cursor_mode`: {cursor_mode_bits} (expected 1, 2, or 4)"
        ))
    })?;

    let restore_token = options
        .get("restore_token")
        .map(parse_restore_token)
        .transpose()?;
    let persist_mode_raw = match options.get("persist_mode") {
        Some(val) => u32::try_from(val)
            .map_err(|_| ScreenCastError::InvalidOption("`persist_mode` must be u32".to_owned()))?,
        None => 0,
    };
    let persist_mode = PersistMode::from_portal_u32(persist_mode_raw).ok_or_else(|| {
        ScreenCastError::InvalidOption(format!(
            "invalid `persist_mode`: {persist_mode_raw} (expected 0, 1, or 2)"
        ))
    })?;

    Ok(SelectSourcesParams {
        types,
        multiple,
        cursor_mode,
        restore_token,
        persist_mode,
    })
}

fn parse_restore_token(val: &OwnedValue) -> Result<String, ScreenCastError> {
    let token: &str = val
        .try_into()
        .map_err(|_| ScreenCastError::InvalidOption("`restore_token` must be string".to_owned()))?;
    let invalid_length = token.is_empty() || token.len() > MAX_RESTORE_TOKEN_LEN;
    if invalid_length || token.chars().any(invalid_token_character) {
        return Err(ScreenCastError::InvalidOption(
            "invalid `restore_token` syntax or length".to_owned(),
        ));
    }
    Ok(token.to_owned())
}

fn invalid_token_character(c: char) -> bool {
    c == '\0' || c.is_control()
}

/// Attempts to resolve all targets from a redeemed [`RestoreTokenRecord`] against the live
/// `catalog`, respecting the current `params.types` and `params.multiple` policy.
#[must_use]
pub fn match_restore_record_to_catalog(
    record: &RestoreTokenRecord,
    params: &SelectSourcesParams,
    catalog: &CaptureCatalog,
) -> Option<Vec<ResolvedCaptureSource>> {
    let specs = record.all_targets();
    if specs.is_empty() {
        return None;
    }
    if !params.multiple && specs.len() > 1 {
        return None;
    }

    let mut resolved = Vec::with_capacity(specs.len());
    for spec in &specs {
        match spec.target_kind {
            RestoreTargetKind::Monitor => {
                if !params.allow_monitors() {
                    return None;
                }
                let connector = spec.connector_name.as_deref()?;
                let output = catalog.output_by_name(connector)?;
                resolved.push(ResolvedCaptureSource::from_output(&output));
            }
            RestoreTargetKind::Window => {
                if !params.allow_windows() {
                    return None;
                }
                resolved.push(restore_window(spec, catalog)?);
            }
        }
    }
    Some(resolved)
}

fn restore_window(
    spec: &RestoreTargetSpec,
    catalog: &CaptureCatalog,
) -> Option<ResolvedCaptureSource> {
    let want_app = spec.target_app_id.as_deref()?;
    let toplevels = catalog.toplevels();
    let matching: Vec<&ToplevelCatalogEntry> =
        toplevels.iter().filter(|t| t.app_id == want_app).collect();
    if matching.is_empty() {
        return None;
    }
    let chosen = if let Some(title_hint) = spec.window_title_hint.as_deref() {
        matching
            .iter()
            .copied()
            .find(|t| t.title == title_hint)
            .unwrap_or(matching[0])
    } else {
        matching[0]
    };
    Some(ResolvedCaptureSource::from_toplevel(chosen, 0, 0))
}
