// SPDX-License-Identifier: MIT

use std::fs;
use std::path::PathBuf;

use kylver_compositor::ssd_input::{
    SsdPointerOutcome, build_ssd_window_spec_with_policy,
    hit_test_windows_ssd_with_policy_and_hover, route_ssd_button_press_with_policy_and_hover,
};
use kylver_core::{Action, ChromeMode, Rect, TabCloseVisibility, WindowId};
use kylver_luau::DecorationPluginRegistry;
use kylver_ssd::{
    ResizeEdge, SsdHitZone, SsdMetrics, TabStripHitState, compute_tab_strip_layout_for_state,
    compute_titlebar_layout,
};
use kylver_tokens::DEFAULT_DECORATION_ID;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use super::{SsdApp, SsdHost};

const COMPACT_ID: &str = "kylver.compact";
const TALL_BAR_ID: &str = "test.tall-bar";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DecoPackKind {
    Default,
    Compact,
    TallBar,
}

impl DecoPackKind {
    const fn id(self) -> &'static str {
        match self {
            Self::Default => DEFAULT_DECORATION_ID,
            Self::Compact => COMPACT_ID,
            Self::TallBar => TALL_BAR_ID,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HoverProbeMode {
    None,
    SameTabSelect,
    SameTabClose,
    OtherTabSelect,
    OtherWindowTabSelect,
}

pub(super) fn init_registry() -> Result<(TempDir, DecorationPluginRegistry), (String, String)> {
    let tmp = tempfile::tempdir().map_err(|e| ("deco-tempdir".to_owned(), e.to_string()))?;
    let tall_dir = tmp.path().join("tall-bar");
    fs::create_dir_all(&tall_dir).map_err(|e| ("deco-mkdir".to_owned(), e.to_string()))?;
    fs::write(
        tall_dir.join("manifest.toml"),
        format!(
            "id = \"{TALL_BAR_ID}\"\nname = \"Tall Bar\"\nversion = \"0.1.0\"\nkind = \"decoration\"\nentry = \"decoration.luau\"\n"
        ),
    )
    .map_err(|e| ("deco-manifest".to_owned(), e.to_string()))?;
    fs::write(
        tall_dir.join("decoration.luau"),
        "return { base = { titlebar = { height = 56 }, tab_strip = { height = 56 } } }",
    )
    .map_err(|e| ("deco-script".to_owned(), e.to_string()))?;
    let bundled = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../decorations");
    let reg = DecorationPluginRegistry::discover(
        vec![bundled, tmp.path().to_path_buf()],
        Some(DEFAULT_DECORATION_ID),
    );
    Ok((tmp, reg))
}

pub(super) fn switch_pack(app: &mut SsdApp, kind: DecoPackKind) {
    let id = kind.id();
    if let Err(err) = app.state.decoration_registry.set_active(id) {
        app.err = Some(("switch-deco-pack".to_owned(), format!("{id}: {err}")));
    }
}

pub(super) fn probe_hover_tab_close(
    app: &mut SsdApp,
    tab_idx: usize,
    hover_mode: HoverProbeMode,
    left_button: bool,
) {
    let prev_pack = app.state.decoration_registry.active_id().to_owned();
    let prev_tab = app.use_tab_strip;
    let prev_overview = app.state.core.is_overview_active();
    if prev_overview {
        SsdHost::dispatch_and_settle(app, Action::ToggleOverview);
    }
    if let Err(err) = app.state.decoration_registry.set_active(COMPACT_ID) {
        app.err = Some(("hover-probe-pack".to_owned(), err.to_string()));
        return;
    }
    while app.state.core.window_order().len() < 2 {
        SsdHost::add_window(app, None);
    }
    app.use_tab_strip = true;
    SsdHost::settle(&mut app.state, true);

    let err = run_hover_tab_close_check(app, tab_idx, hover_mode, left_button);
    let _ = app.state.decoration_registry.set_active(&prev_pack);
    app.use_tab_strip = prev_tab;
    if prev_overview && !app.state.core.is_overview_active() {
        SsdHost::dispatch_and_settle(app, Action::ToggleOverview);
    } else {
        SsdHost::settle(&mut app.state, prev_tab);
    }
    if let Some(e) = err {
        app.err = Some(e);
    }
}

fn run_hover_tab_close_check(
    app: &mut SsdApp,
    tab_idx: usize,
    hover_mode: HoverProbeMode,
    left_button: bool,
) -> Option<(String, String)> {
    let win_id = app
        .state
        .core
        .focused_window()
        .or_else(|| app.state.core.window_order().first().copied())?;
    let spec = build_ssd_window_spec_with_policy(&app.state, win_id, None, app.policy)?;
    if spec.chrome_mode != ChromeMode::TabStrip
        || spec.chrome.tab_strip.close_visibility != TabCloseVisibility::Hover
    {
        return None;
    }
    let idx = tab_idx.min(spec.tabs.len().saturating_sub(1));
    let tokens = app.state.theme_store.snapshot().tokens.clone();
    let metrics = SsdMetrics::from_tokens_and_chrome(&tokens, &spec.chrome).without_border();
    let slots = compute_tab_strip_layout_for_state(
        spec.pose.rect.width,
        spec.state,
        TabStripHitState {
            tab_count: spec.tabs.len(),
            active_index: spec.tabs.iter().position(|t| t.active),
            hovered_tab: Some(idx),
        },
        &metrics,
    );
    let close_rect = slots.get(idx)?.close_button?;
    let px = spec.pose.rect.x + close_rect.x + close_rect.width * 0.5;
    let py = spec.pose.rect.y + close_rect.y + close_rect.height * 0.5;

    let other_idx = if idx == 0 { 1 } else { 0 };
    let other_win = WindowId(win_id.0.wrapping_add(999));
    let hover = match hover_mode {
        HoverProbeMode::None => (None, None),
        HoverProbeMode::SameTabSelect => (Some(win_id), Some(SsdHitZone::TabSelect(idx))),
        HoverProbeMode::SameTabClose => (Some(win_id), Some(SsdHitZone::TabClose(idx))),
        HoverProbeMode::OtherTabSelect => (Some(win_id), Some(SsdHitZone::TabSelect(other_idx))),
        HoverProbeMode::OtherWindowTabSelect => (Some(other_win), Some(SsdHitZone::TabSelect(idx))),
    };
    let hit = hit_test_windows_ssd_with_policy_and_hover(&app.state, px, py, app.policy, hover);
    let outcome = route_ssd_button_press_with_policy_and_hover(
        &app.state,
        px,
        py,
        left_button,
        app.policy,
        hover,
    );
    let expect_close = matches!(
        hover_mode,
        HoverProbeMode::SameTabSelect | HoverProbeMode::SameTabClose
    );
    let expected_zone = if expect_close {
        SsdHitZone::TabClose(idx)
    } else {
        SsdHitZone::TabSelect(idx)
    };
    if !matches!(hit, Some((_, z)) if z == expected_zone) {
        return Some((
            "hover-tab-close-hit".to_owned(),
            format!("mode={hover_mode:?} idx={idx}: expected {expected_zone:?}, got {hit:?}"),
        ));
    }
    let SsdPointerOutcome::HandledAction {
        zone, close_window, ..
    } = outcome
    else {
        return Some((
            "hover-tab-close-outcome".to_owned(),
            format!("mode={hover_mode:?}: expected HandledAction, got {outcome:?}"),
        ));
    };
    if zone != expected_zone || close_window != (expect_close && left_button) {
        return Some((
            "hover-tab-close-routing".to_owned(),
            format!(
                "mode={hover_mode:?} left={left_button}: zone={zone:?} close={close_window} != ({expected_zone:?}, {})",
                expect_close && left_button
            ),
        ));
    }
    let mut seq_hover = kylver_compositor::ssd_input::SsdHoverState::new();
    let _ = seq_hover.update_from_pointer_with_policy(
        &app.state,
        spec.pose.rect.x + slots[idx].rect.x + 8.0,
        spec.pose.rect.y + slots[idx].rect.y + slots[idx].rect.height * 0.5,
        app.policy,
    );
    let _ = seq_hover.update_from_pointer_with_policy(&app.state, px, py, app.policy);
    if seq_hover.zone() != Some(SsdHitZone::TabClose(idx)) {
        return Some((
            "hover-tab-close-sequence".to_owned(),
            format!(
                "expected SsdHoverState transition to TabClose({idx}), got {:?}",
                seq_hover.hovered()
            ),
        ));
    }
    None
}

pub(super) fn probe_borderless_compact_resize(app: &mut SsdApp) {
    let prev_pack = app.state.decoration_registry.active_id().to_owned();
    let prev_tab = app.use_tab_strip;
    let prev_overview = app.state.core.is_overview_active();
    if prev_overview {
        SsdHost::dispatch_and_settle(app, Action::ToggleOverview);
    }
    if let Err(err) = app.state.decoration_registry.set_active(COMPACT_ID) {
        app.err = Some(("compact-probe-pack".to_owned(), err.to_string()));
        return;
    }
    let id = app.state.core.allocate_window_id();
    app.use_tab_strip = false;
    app.state.dispatch(Action::WindowAdded { id });
    app.state.dispatch(Action::SetFloatingRect {
        id,
        rect: Rect::new(160.0, 120.0, 480.0, 320.0),
    });
    SsdHost::settle(&mut app.state, false);

    let err = run_compact_resize_check(app, id);
    app.state.dispatch(Action::WindowRemoved { id });
    let _ = app.state.decoration_registry.set_active(&prev_pack);
    app.use_tab_strip = prev_tab;
    if prev_overview && !app.state.core.is_overview_active() {
        SsdHost::dispatch_and_settle(app, Action::ToggleOverview);
    } else {
        SsdHost::settle(&mut app.state, prev_tab);
    }
    if let Some(e) = err {
        app.err = Some(e);
    }
}

fn run_compact_resize_check(app: &SsdApp, id: WindowId) -> Option<(String, String)> {
    let spec = build_ssd_window_spec_with_policy(&app.state, id, None, app.policy)?;
    if spec.chrome_mode != ChromeMode::Titlebar {
        return None;
    }
    let tokens = app.state.theme_store.snapshot().tokens.clone();
    let metrics = SsdMetrics::from_tokens_and_chrome(&tokens, &spec.chrome).without_border();
    let layout = compute_titlebar_layout(spec.pose.rect.width, spec.state, &metrics);
    for (slot_opt, expected) in [
        (layout.close_button(), SsdHitZone::ButtonClose),
        (layout.maximize_button(), SsdHitZone::ButtonMaximize),
    ] {
        let slot = slot_opt?;
        if slot.y >= 4.0 {
            return Some((
                "compact-button-band-overlap".to_owned(),
                format!("expected button y < 4.0, got {slot:?}"),
            ));
        }
        let px = spec.pose.rect.x + slot.x + slot.width * 0.5;
        let py = spec.pose.rect.y + 3.0;
        let hit = hit_test_windows_ssd_with_policy_and_hover(
            &app.state,
            px,
            py,
            app.policy,
            (None, None),
        );
        let outcome = route_ssd_button_press_with_policy_and_hover(
            &app.state,
            px,
            py,
            true,
            app.policy,
            (None, None),
        );
        if hit != Some((id, expected)) {
            return Some((
                "compact-button-beats-resize-hit".to_owned(),
                format!("expected ({id:?}, {expected:?}) at y=3.0, got {hit:?}"),
            ));
        }
        if !matches!(
            outcome,
            SsdPointerOutcome::HandledAction {
                zone,
                start_resize: None,
                ..
            } if zone == expected
        ) {
            return Some((
                "compact-button-beats-resize-route".to_owned(),
                format!("expected {expected:?} with start_resize=None, got {outcome:?}"),
            ));
        }
    }
    let drag_x = spec.pose.rect.x + layout.title_rect.x + layout.title_rect.width * 0.5;
    let drag_y = spec.pose.rect.y + 2.0;
    let edge_hit = hit_test_windows_ssd_with_policy_and_hover(
        &app.state,
        drag_x,
        drag_y,
        app.policy,
        (None, None),
    );
    if edge_hit != Some((id, SsdHitZone::BorderResize(ResizeEdge::Top))) {
        return Some((
            "compact-drag-band-top-resize".to_owned(),
            format!("expected BorderResize(Top), got {edge_hit:?}"),
        ));
    }
    None
}

pub(super) fn probe_tall_titlebar_fast_path(app: &mut SsdApp) {
    let prev_pack = app.state.decoration_registry.active_id().to_owned();
    let prev_tab = app.use_tab_strip;
    let prev_overview = app.state.core.is_overview_active();
    if prev_overview {
        SsdHost::dispatch_and_settle(app, Action::ToggleOverview);
    }
    if let Err(err) = app.state.decoration_registry.set_active(TALL_BAR_ID) {
        app.err = Some(("tall-probe-pack".to_owned(), err.to_string()));
        return;
    }
    let id = app.state.core.allocate_window_id();
    app.use_tab_strip = false;
    app.state.dispatch(Action::WindowAdded { id });
    app.state.dispatch(Action::SetFloatingRect {
        id,
        rect: Rect::new(140.0, 100.0, 500.0, 360.0),
    });
    SsdHost::settle(&mut app.state, false);

    let err = run_tall_fast_path_check(app, id);
    app.state.dispatch(Action::WindowRemoved { id });
    let _ = app.state.decoration_registry.set_active(&prev_pack);
    app.use_tab_strip = prev_tab;
    if prev_overview && !app.state.core.is_overview_active() {
        SsdHost::dispatch_and_settle(app, Action::ToggleOverview);
    } else {
        SsdHost::settle(&mut app.state, prev_tab);
    }
    if let Some(e) = err {
        app.err = Some(e);
    }
}

fn run_tall_fast_path_check(app: &SsdApp, id: WindowId) -> Option<(String, String)> {
    let spec = build_ssd_window_spec_with_policy(&app.state, id, None, app.policy)?;
    if spec.chrome_mode != ChromeMode::Titlebar {
        return None;
    }
    let px = spec.pose.rect.x + spec.pose.rect.width * 0.5;
    let inside_y = spec.pose.rect.y + 48.0;
    let below_y = spec.pose.rect.y + 60.0;

    let mut hover = kylver_compositor::ssd_input::SsdHoverState::new();
    let _ = hover.update_from_pointer_with_policy(&app.state, px, below_y, app.policy);
    if hover.hovered() != (Some(id), Some(SsdHitZone::ClientArea)) {
        return Some((
            "tall-bar-client-warmup".to_owned(),
            format!("expected ClientArea at y+60, got {:?}", hover.hovered()),
        ));
    }
    let _ = hover.update_from_pointer_with_policy(&app.state, px, inside_y, app.policy);
    if hover.hovered() != (Some(id), Some(SsdHitZone::TitlebarDrag)) {
        return Some((
            "tall-bar-fast-path-titlebar".to_owned(),
            format!(
                "expected TitlebarDrag at y+48 on 56px bar, got {:?}",
                hover.hovered()
            ),
        ));
    }
    let outcome = route_ssd_button_press_with_policy_and_hover(
        &app.state,
        px,
        inside_y,
        true,
        app.policy,
        (Some(id), Some(SsdHitZone::ClientArea)),
    );
    if !matches!(
        outcome,
        SsdPointerOutcome::HandledAction {
            zone: SsdHitZone::TitlebarDrag,
            start_move: true,
            ..
        }
    ) {
        return Some((
            "tall-bar-route-titlebar".to_owned(),
            format!("expected TitlebarDrag with start_move=true, got {outcome:?}"),
        ));
    }
    None
}
