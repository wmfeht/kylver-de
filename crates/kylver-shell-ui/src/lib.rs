// SPDX-License-Identifier: MIT

pub mod bar;
pub mod capture_hud;
pub mod capture_overlay;
pub mod clipboard_modal;
pub mod decoration_bridge;
pub mod desktop_widgets;
pub mod dock;
pub mod emoji_picker;
pub mod hdr_popover;
pub mod lock_screen;
pub mod luau_bar;
pub mod luau_modal;
pub mod luau_panel;
pub mod luau_renderer;
mod luau_scroll;
pub mod notifications_overlay;
pub mod osd_hud;
mod picker_common;
pub mod start_menu;
pub mod theme_picker;
pub mod tooltip;
pub mod wallpaper_picker;

pub(crate) fn look_from_snapshot(
    snapshot: &kylver_services::ShellSnapshot,
) -> kylver_kit::look::KylverLook {
    look_from_snapshot_with_transparency(snapshot, true)
}

pub(crate) fn look_from_snapshot_with_transparency(
    snapshot: &kylver_services::ShellSnapshot,
    allow_transparency: bool,
) -> kylver_kit::look::KylverLook {
    let hover_width = snapshot
        .config
        .scrollbars
        .expand_on_hover
        .then_some(snapshot.config.scrollbars.hover_width as f32);
    let mut overridden;
    let tokens = if allow_transparency {
        &snapshot.theme.tokens
    } else {
        overridden = snapshot.theme.tokens.clone();
        overridden.transparency.enabled = Some(false);
        &overridden
    };
    let look =
        kylver_kit::look::KylverLook::from_tokens(tokens).with_scrollbar_hover_width(hover_width);
    if tokens.effects.bar_decoration_effects || tokens.effects.shell_inherit_decorations {
        let chrome = decoration_bridge::resolve_shell_decoration_chrome(tokens);
        look.with_decoration(chrome)
    } else {
        look
    }
}

#[must_use]
pub(crate) fn panel_glass_spec_from_look(
    look: &kylver_kit::look::KylverLook,
) -> kylver_protocol::shm_ring::PanelGlassSpec {
    let t = &look.transparency;
    if !t.enabled {
        return kylver_protocol::shm_ring::PanelGlassSpec::default();
    }
    let blur_px = if t.frosted_glass && t.backdrop_blur.is_finite() {
        t.backdrop_blur.round().clamp(0.0, 64.0) as u32
    } else {
        0
    };
    let opacity_u8 = (t.overlay_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    kylver_protocol::shm_ring::PanelGlassSpec {
        blur_px,
        opacity_u8,
    }
}

pub(crate) fn panel_blur_rect_from_f32(
    rect: [f32; 4],
    corner_radius: f32,
) -> Option<kylver_shell_core::PanelBlurRect> {
    let [x, y, w, h] = rect;
    let valid =
        x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0;
    if !valid {
        return None;
    }
    let corner_radius_px = if corner_radius.is_finite() {
        corner_radius.round().max(0.0) as u32
    } else {
        0
    };
    Some(kylver_shell_core::PanelBlurRect {
        x: x.round() as i32,
        y: y.round() as i32,
        width: w.round().max(1.0) as u32,
        height: h.round().max(1.0) as u32,
        corner_radius_px,
    })
}

pub(crate) fn blur_rect_from_element(
    elements: &[rune::ElementInfo],
    matches_key: impl Fn(&str) -> bool,
    corner_radius: f32,
) -> Option<kylver_shell_core::PanelBlurRect> {
    let el = elements
        .iter()
        .find(|el| !el.exiting && el.key.as_deref().is_some_and(&matches_key))?;
    panel_blur_rect_from_f32(el.rect, corner_radius)
}

#[must_use]
pub(crate) fn shell_font_families_for_look(
    look: &kylver_kit::look::KylverLook,
    explicit_fonts: Option<&kylver_kit::fonts::ShellFonts>,
) -> (String, String) {
    match explicit_fonts {
        Some(fonts) => fonts.families_for_look(&look.families),
        None => kylver_kit::fonts::shell_fonts().families_for_look(&look.families),
    }
}

pub use bar::{
    BAR_HEIGHT, BarBackgroundMode, BarChromePalette, BarGlyph, BarIconButtonSpec, BarMetrics,
    BarSlotKind, DEFAULT_MIN_WORKSPACES, FiveZoneBarOptions, FiveZoneGeometry, FiveZoneSizes,
    FiveZoneSlots, RightIndicatorsHook, STATUS_BAR_ID, STATUS_BAR_SLICES, StatusBar,
    StatusBarActionSink, StatusBarState, WorkspacePillItem, ZoneIndicatorsBatch,
    ZoneIndicatorsHook, ZoneSpan, bar_icon_button, bar_icon_button_el, bar_panel_id,
    compose_five_zone_bar, compute_five_zone_geometry, compute_five_zone_geometry_with_notch,
    status_bar_driver, status_bar_driver_with_indicators, status_bar_driver_with_zone_indicators,
    status_bar_driver_with_zone_indicators_and_anchors, status_bar_factory,
    status_bar_factory_with_indicators, status_bar_factory_with_zone_indicators,
    status_bar_factory_with_zone_indicators_and_anchors, status_bar_view,
};
pub use capture_hud::{CAPTURE_HUD_SLICES, CaptureHudSurface};
pub use capture_overlay::{
    CAPTURE_OVERLAY_SLICES, CaptureOverlay, CaptureOverlayState, CaptureTargetKind,
};
pub use clipboard_modal::{
    CLIPBOARD_COMMANDS, CLIPBOARD_MODAL_ID, ClipboardItem, ClipboardItemKind, ClipboardModalAction,
    ClipboardModalEffect, ClipboardModalOverlay, ClipboardModalState, clipboard_bar_widget,
    is_clipboard_modal_id,
};
pub use decoration_bridge::resolve_shell_decoration_chrome;
pub use desktop_widgets::{
    AccessibleWidgetAction, AuditSummaryRow, CachedMeshTile, CpuMeshTileCache,
    DesktopChromePalette, DesktopEditorOverlayModel, EDITOR_ACTION_HEIGHT_PX,
    EDITOR_HANDLE_SIZE_PX, LowerSceneInput, LoweredDesktopScene, LoweredHitRecord, LoweredTextItem,
    LoweringPath, MIN_HIT_TARGET_PX, MIN_TEXT_CONTRAST_RATIO, PermissionApprovalModalState,
    PermissionRulePrompt, PlacementInspectorModel, PluginSettingField, WidgetChooserItem,
    ensure_contrast, lower_desktop_scene, mesh_paint_to_wire, opaque, parse_hex_rgba_or,
    render_desktop_editor_overlay, rgba_to_rune_color,
};
pub use emoji_picker::{
    EMOJI_PICKER_COMMANDS, EMOJI_PICKER_MODAL_ID, EmojiEntry, EmojiPickerAction, EmojiPickerEffect,
    EmojiPickerOverlay, EmojiPickerState, emoji_bar_widget, is_emoji_picker_id,
};
pub use hdr_popover::{
    HDR_POPOVER_BASE_RADIUS_PX, HDR_POPOVER_CARD_WIDTH, HDR_POPOVER_MARGIN_PX, HDR_POPOVER_SLICES,
    HDR_POPOVER_TOP_OFFSET_PX, HdrControlRow, HdrDockSide, HdrPopoverState, HdrPopoverSurface,
    HdrPopoverTab,
};
pub use lock_screen::{
    AUTH_CARD_WIDTH, AVATAR_SIZE_PX, LockScreenPalette, LockScreenView, MIN_LOCK_CONTRAST_RATIO,
    PASSWORD_FIELD_HEIGHT, composite_srgb_over, linear_contrast_ratio, lock_screen_font_setup,
    lock_screen_view, readable_accent_ink, readable_ink_for_preferred,
};
pub use luau_bar::{LUAU_BAR_SLICES, LuauBarExtensions, LuauStatusBar};
pub use luau_modal::resolve_native_modal;
pub use luau_modal::{LUAU_MODAL_SLICES, LuauModalSurface, resolve_modal_rect};
pub use luau_panel::{LUAU_OVERLAY_SLICES, LuauHudSurface, LuauPanelSurface};
pub use luau_renderer::{
    CachedPixels, CanvasLayer, DEFAULT_IMAGE_POOL_CAPACITY, DEFAULT_TOOLTIP_ANCHOR_CAPACITY,
    DEFAULT_WHEEL_STEP_PX, ExtensionActionSink, LuauActionSink, LuauHostTarget, NoopActionSink,
    RenderViewCtx, ScaledImagePool, ScaledImageStatus, TooltipAnchorCache, WheelAccumulator,
    build_canvas_shape, build_marquee_loop_spec, create_image_cache, default_image_cache,
    describe_key, key_event_to_json, key_event_to_json_with_repeat, merge_event_payload,
    parse_hex_color, partition_canvas_layers, render_view_node, render_view_node_for,
    resolve_color, resolve_font_family, resolve_named_icon, resolve_spring_spec, snap_slider_value,
};
pub use notifications_overlay::{
    NOTIFICATION_TOAST_SLICES, NotificationToastSurface, notification_toasts_should_be_visible,
};
pub use osd_hud::{
    EXIT_ANIMATION_MS, IDENTIFY_DEFAULT_TIMEOUT_MS, NIGHT_LIGHT_MAX_K, NIGHT_LIGHT_MIN_K,
    OSD_HUD_SLICES, OsdAction, OsdEffect, OsdHudSurface, OsdIcon, OsdIdentify, OsdPayload,
    OsdPhase, OsdState,
};
pub use start_menu::{
    ContextMenuOrigin, ContextMenuState, HomeFocus, OMACAST_HEIGHT, OMACAST_WIDTH, PinnedTile,
    QUERY_FIELD_KEY, RECENT_FOLDER_ID, START_MENU_ID, START_MENU_SLICES, SearchRow, SearchSection,
    StartMenu, StartMenuState, TreeRow, TreeRowKind, ViewMode,
};
pub use theme_picker::{
    THEME_PICKER_COMMANDS, THEME_PICKER_MODAL_ID, ThemePickerAction, ThemePickerEffect,
    ThemePickerOverlay, ThemePickerState, is_theme_picker_id, theme_picker_bar_widget,
};
pub use tooltip::{
    MIN_TOOLTIP_CONTRAST_RATIO, TOOLTIP_SLICES, TooltipPalette, TooltipSurface,
    resolve_tooltip_palette,
};
pub use wallpaper_picker::{
    WALLPAPER_PICKER_COMMANDS, WALLPAPER_PICKER_MODAL_ID, WallpaperPickerAction,
    WallpaperPickerEffect, WallpaperPickerOverlay, WallpaperPickerState, is_wallpaper_picker_id,
};
