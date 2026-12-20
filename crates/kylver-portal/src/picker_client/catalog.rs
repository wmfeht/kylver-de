// SPDX-License-Identifier: MIT

use super::{MAX_PICKER_CANDIDATES, OfferedCandidate, PortalCandidate, PortalSourceKind};
use crate::wayland_capture::{
    CaptureCatalog, CaptureTarget, OutputCatalogEntry, ToplevelCatalogEntry,
};

/// Builds deterministic monitor and window [`OfferedCandidate`] entries from a live
/// [`CaptureCatalog`], filtered by `allow_monitors` and `allow_windows` and bounded to
/// [`MAX_PICKER_CANDIDATES`] (`256`) matching `org.kylver.Shell.PortalPicker`.
#[must_use]
pub fn build_candidates_from_catalog(
    catalog: &CaptureCatalog,
    allow_monitors: bool,
    allow_windows: bool,
) -> Vec<OfferedCandidate> {
    let mut offered = Vec::new();

    if allow_monitors {
        for output in catalog.outputs() {
            if offered.len() >= MAX_PICKER_CANDIDATES {
                return offered;
            }
            if output.connector_name.is_empty() {
                continue;
            }
            offered.push(monitor_candidate(output));
        }
    }

    if allow_windows {
        append_windows(catalog, &mut offered);
    }

    offered
}

fn append_windows(catalog: &CaptureCatalog, offered: &mut Vec<OfferedCandidate>) {
    for toplevel in catalog.toplevels() {
        if offered.len() >= MAX_PICKER_CANDIDATES {
            break;
        }
        if !toplevel.identifier.is_empty() {
            offered.push(window_candidate(toplevel));
        }
    }
}

fn monitor_candidate(output: OutputCatalogEntry) -> OfferedCandidate {
    let width = u32::try_from(if output.mode_width > 0 {
        output.mode_width
    } else {
        output.logical_width.max(0)
    })
    .unwrap_or(0);
    let height = u32::try_from(if output.mode_height > 0 {
        output.mode_height
    } else {
        output.logical_height.max(0)
    })
    .unwrap_or(0);
    let subtitle = if width > 0 && height > 0 {
        format!("{width}×{height} @ {} Hz", output.refresh_hz())
    } else if !output.description.is_empty() {
        output.description.clone()
    } else {
        "Display".to_owned()
    };
    let id = format!("monitor:{}", output.connector_name);
    let title = output.connector_name.clone();
    OfferedCandidate {
        candidate: PortalCandidate {
            id,
            kind: PortalSourceKind::Monitor,
            title,
            subtitle,
            app_id: None,
            width,
            height,
            thumbnail_path: None,
        },
        target: CaptureTarget::Output(output.connector_name.clone()),
        output: Some(output),
        toplevel: None,
    }
}

fn window_candidate(toplevel: ToplevelCatalogEntry) -> OfferedCandidate {
    let title = if toplevel.title.is_empty() {
        if toplevel.app_id.is_empty() {
            toplevel.identifier.clone()
        } else {
            toplevel.app_id.clone()
        }
    } else {
        toplevel.title.clone()
    };
    let app_id_opt = (!toplevel.app_id.is_empty()).then(|| toplevel.app_id.clone());
    let id = format!("window:{}", toplevel.identifier);
    OfferedCandidate {
        candidate: PortalCandidate {
            id,
            kind: PortalSourceKind::Window,
            title,
            subtitle: toplevel.app_id.clone(),
            app_id: app_id_opt,
            width: 0,
            height: 0,
            thumbnail_path: None,
        },
        target: CaptureTarget::Toplevel(toplevel.identifier.clone()),
        output: None,
        toplevel: Some(toplevel),
    }
}
