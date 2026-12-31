// SPDX-License-Identifier: MIT

use kylver_compositor::toplevel_tag::surface_toplevel_record;
use kylver_core::rules::PlacementSource;
use kylver_protocol::ipc::WindowSummary;
use tear_host::Failure;

use super::{ClientKind, ToplevelTagApp, expected_opacity_for};

fn check_summary_json(
    label: &str,
    summary: &WindowSummary,
    expected_tag: &Option<String>,
    expected_desc: &Option<String>,
) -> Result<(), Failure> {
    if summary.tag != *expected_tag || summary.description != *expected_desc {
        return Err(Failure::assert(
            "summary-fields",
            format!(
                "{label}: WindowSummary mismatch: got tag={:?} desc={:?}, expected tag={expected_tag:?} desc={expected_desc:?}",
                summary.tag, summary.description
            ),
        ));
    }
    let val = serde_json::to_value(summary)
        .map_err(|e| Failure::assert("summary-json", format!("serialize WindowSummary: {e}")))?;
    let obj = val
        .as_object()
        .ok_or_else(|| Failure::assert("summary-json-obj", "WindowSummary JSON not object"))?;
    match expected_tag {
        None => {
            if obj.contains_key("tag") {
                return Err(Failure::assert(
                    "summary-json-omit-tag",
                    format!(
                        "{label}: JSON should omit tag when None, got {:?}",
                        obj.get("tag")
                    ),
                ));
            }
        }
        Some(t) => {
            if obj.get("tag").and_then(serde_json::Value::as_str) != Some(t.as_str()) {
                return Err(Failure::assert(
                    "summary-json-tag",
                    format!("{label}: JSON tag mismatch: got {:?}", obj.get("tag")),
                ));
            }
        }
    }
    match expected_desc {
        None => {
            if obj.contains_key("description") {
                return Err(Failure::assert(
                    "summary-json-omit-desc",
                    format!(
                        "{label}: JSON should omit description when None, got {:?}",
                        obj.get("description")
                    ),
                ));
            }
        }
        Some(d) => {
            if obj.get("description").and_then(serde_json::Value::as_str) != Some(d.as_str()) {
                return Err(Failure::assert(
                    "summary-json-desc",
                    format!(
                        "{label}: JSON description mismatch: got {:?}",
                        obj.get("description")
                    ),
                ));
            }
        }
    }
    Ok(())
}

pub fn check_invariants(app: &mut ToplevelTagApp) -> Result<(), Failure> {
    if let Some(fail) = app.recorded_failure.clone() {
        return Err(fail);
    }
    if let Some(ref err) = app.protocol_error {
        return Err(Failure::assert(
            "wayland-protocol-error",
            format!("unexpected Wayland protocol error: {err}"),
        ));
    }

    for (kind, cli) in [
        (ClientKind::Regular, app.regular.as_ref()),
        (ClientKind::External, app.external.as_ref()),
        (ClientKind::Sandboxed, app.sandboxed.as_ref()),
    ] {
        if let Some(cli) = cli
            && cli.data.tag_global.map(|(_, v)| v) != Some(1)
        {
            return Err(Failure::assert(
                "global-version",
                format!(
                    "{kind:?} expected xdg_toplevel_tag_manager_v1 v1, got {:?}",
                    cli.data.tag_global
                ),
            ));
        }
    }

    let actual_count = app.state.windows.len();
    let expected_count = app.slots.values().filter(|e| e.win_id.is_some()).count();
    if actual_count != expected_count {
        return Err(Failure::assert(
            "window-count",
            format!("server window count {actual_count} != expected {expected_count}"),
        ));
    }

    let snap = app.state.compositor_snapshot();
    let pub_snap = app.state.public_compositor_snapshot();

    for (&slot, entry) in &app.slots {
        let Some(win_id) = entry.win_id else {
            continue;
        };
        let Some(win) = app.state.core.window(win_id) else {
            return Err(Failure::assert(
                "missing-window",
                format!("{slot:?} win_id {win_id:?} missing from core"),
            ));
        };
        let expected_tag_str = entry.expected_tag.as_deref().unwrap_or("");
        let actual_tag = app.state.toplevel_tag.window_tag(win_id);
        if actual_tag != expected_tag_str {
            return Err(Failure::assert(
                "window-tag",
                format!("{slot:?}: window_tag={actual_tag:?}, expected {expected_tag_str:?}"),
            ));
        }
        let actual_meta = app.state.toplevel_tag.window_metadata(win_id);
        if actual_meta != (entry.expected_tag.clone(), entry.expected_desc.clone()) {
            return Err(Failure::assert(
                "window-metadata",
                format!(
                    "{slot:?}: window_metadata={actual_meta:?}, expected ({:?}, {:?})",
                    entry.expected_tag, entry.expected_desc
                ),
            ));
        }

        if let Some(kylver_compositor::xwayland::ManagedWindow::Wayland(tl)) =
            app.state.windows.get(&win_id)
        {
            let surf_rec = surface_toplevel_record(tl.wl_surface());
            if surf_rec.tag != entry.expected_tag || surf_rec.description != entry.expected_desc {
                return Err(Failure::assert(
                    "surface-record",
                    format!(
                        "{slot:?}: surface record {surf_rec:?} != expected ({:?}, {:?})",
                        entry.expected_tag, entry.expected_desc
                    ),
                ));
            }
        }

        let summary = snap
            .windows
            .iter()
            .find(|w| w.id == win_id.0)
            .ok_or_else(|| {
                Failure::assert("snap-missing", format!("{slot:?} missing from snapshot"))
            })?;
        check_summary_json(
            &format!("{slot:?}/internal"),
            summary,
            &entry.expected_tag,
            &entry.expected_desc,
        )?;
        let pub_summary = pub_snap
            .windows
            .iter()
            .find(|w| w.id == win_id.0)
            .ok_or_else(|| {
                Failure::assert(
                    "pub-snap-missing",
                    format!("{slot:?} missing from public snapshot"),
                )
            })?;
        check_summary_json(
            &format!("{slot:?}/public"),
            pub_summary,
            &entry.expected_tag,
            &entry.expected_desc,
        )?;

        if win.floating != entry.floating
            || win.fullscreen != entry.fullscreen
            || win.maximized != entry.maximized
            || win.stashed != entry.stashed
        {
            return Err(Failure::assert(
                "window-mode-mismatch",
                format!(
                    "{slot:?}: actual(float={}, fs={}, max={}, stash={}) != expected(float={}, fs={}, max={}, stash={})",
                    win.floating,
                    win.fullscreen,
                    win.maximized,
                    win.stashed,
                    entry.floating,
                    entry.fullscreen,
                    entry.maximized,
                    entry.stashed
                ),
            ));
        }

        let actual_source = app.state.window_placement_source(win_id);
        if actual_source != entry.source {
            return Err(Failure::assert(
                "placement-source-mismatch",
                format!(
                    "{slot:?}: placement_source={actual_source:?}, expected {:?}",
                    entry.source
                ),
            ));
        }

        let actual_modal = app.state.modal_windows.contains(&win_id);
        if actual_modal != entry.modal {
            return Err(Failure::assert(
                "modal-mismatch",
                format!("{slot:?}: modal={actual_modal}, expected {}", entry.modal),
            ));
        }

        let expected_opacity = expected_opacity_for(slot.app_id(), entry.expected_tag.as_deref());
        let actual_opacity = app
            .state
            .transparency_rule_match_for_window(win_id)
            .and_then(|(_, s)| s.opacity)
            .map(|o| (o * 100.0).round() as u32);
        if actual_opacity != expected_opacity {
            return Err(Failure::assert(
                "transparency-tag-mismatch",
                format!(
                    "{slot:?}: transparency opacity={actual_opacity:?}, expected {expected_opacity:?} for tag={:?}",
                    entry.expected_tag
                ),
            ));
        }

        if entry.floating
            && !entry.fullscreen
            && !entry.maximized
            && !entry.stashed
            && !entry.modal
            && !entry.user_moved_or_resized
            && entry.source != PlacementSource::SessionRestore
            && let Some((rw, rh)) = entry.expected_rule_size
            && let Some(rect) = win.floating_rect
        {
            let usable = app.state.core.usable_rect_for_output(win.output);
            let insets = kylver_compositor::ssd_input::floating_window_ssd_insets(
                &app.state,
                win_id,
                Default::default(),
            );
            let exp_w =
                (rw as f32 + insets.left + insets.right).clamp(160.0, usable.width.max(160.0));
            let exp_h =
                (rh as f32 + insets.top + insets.bottom).clamp(100.0, usable.height.max(100.0));
            if (rect.width - exp_w).abs() > 2.0 || (rect.height - exp_h).abs() > 2.0 {
                return Err(Failure::assert(
                    "floating-rule-size",
                    format!(
                        "{slot:?}: floating_rect size ({}, {}) != expected ({exp_w}, {exp_h}) for rule size ({rw}, {rh})",
                        rect.width, rect.height
                    ),
                ));
            }
            if entry.expected_centered == Some(false)
                && ((rect.x - usable.x).abs() > 2.0 || (rect.y - usable.y).abs() > 2.0)
            {
                return Err(Failure::assert(
                    "floating-uncentered-origin",
                    format!(
                        "{slot:?}: uncentered floating_rect origin ({}, {}) != usable origin ({}, {})",
                        rect.x, rect.y, usable.x, usable.y
                    ),
                ));
            }
        }
    }

    for &retired in &app.retired_window_ids {
        if app.state.core.window(retired).is_some() {
            continue;
        }
        let meta = app.state.toplevel_tag.window_metadata(retired);
        if meta != (None, None) {
            return Err(Failure::assert(
                "retired-tag-leak",
                format!("retired window {retired:?} leaked metadata {meta:?}"),
            ));
        }
        let src = app.state.window_placement_source(retired);
        if src != PlacementSource::Default {
            return Err(Failure::assert(
                "retired-source-leak",
                format!("retired window {retired:?} leaked placement_source {src:?}"),
            ));
        }
    }

    Ok(())
}
