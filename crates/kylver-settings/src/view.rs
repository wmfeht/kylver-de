// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook, bounded_scroll_with_bar};
use rune::{Color, Cursor, Cx, DragAutoScroll, El, ScrollSpec, TextStyle, Tx, col, el, row, text};

use crate::controls::{
    SCROLLBAR_EDGE_INSET, SCROLLBAR_END_INSET, action_button, body_font, danger_action_button,
    global_search_field, mono_font, page_title_font, panel_border, row_desc_font, row_title_font,
    scaled_font, section_heading_font, settings_bar_look, shell_disabled_banner,
};
use crate::host::ConfigFileKind;
use crate::pages;
use crate::search::SearchQuery;
use crate::search_results;
use crate::state::{NAV_GROUPS, NavEntry, SettingsPage, SettingsState};

const RAIL_WIDTH: f32 = 250.0;
const COMPACT_WINDOW_BREAKPOINT: f32 = 880.0;
const WIDE_JUMPS_BREAKPOINT: f32 = 1040.0;
pub const STANDARD_CONTENT_MAX_WIDTH: f32 = 900.0;
pub const WIDE_CONTENT_MAX_WIDTH: f32 = 1180.0;

#[must_use]
pub fn page_content_max_width(state: &SettingsState) -> f32 {
    match state.page {
        SettingsPage::Displays
        | SettingsPage::Bar
        | SettingsPage::Audio
        | SettingsPage::WindowStyles => WIDE_CONTENT_MAX_WIDTH,
        _ => STANDARD_CONTENT_MAX_WIDTH,
    }
}

#[derive(Clone, Copy)]
struct ChromeMode {
    compact: bool,
    wide_jumps: bool,
    searching: bool,
    show_rail: bool,
    window_width: f32,
}

#[must_use]
pub fn view(state: &SettingsState, cx: &mut Cx<SettingsState>) -> El {
    let look = &state.look;
    let kit = &look.kit;
    let window_width = cx.window_width();
    let query = SearchQuery::parse(&state.search_query.text);
    let searching = !query.is_empty();
    let compact = window_width < COMPACT_WINDOW_BREAKPOINT;
    let wide_jumps = window_width >= WIDE_JUMPS_BREAKPOINT;
    let show_rail = if compact && searching {
        false
    } else {
        !compact || !state.nav.rail.collapsed
    };
    let chrome = ChromeMode {
        compact,
        wide_jumps,
        searching,
        show_rail,
        window_width,
    };
    let mut menu_layer = Vec::new();

    let main_col = build_main_column(state, chrome, &query, &mut menu_layer);

    // Compositor owns frosted backdrop blur behind this surface via `PanelGlassSpec` on
    // `commit_frame`; avoid in-surface `El::backdrop_blur` on the root canvas.
    let show_rail = chrome.show_rail;
    let is_compact = chrome.compact;
    let mut root = row()
        .key("kylver-settings-root")
        .role("dialog")
        .label("Kylver Settings")
        .w_full()
        .h_full()
        .fill(kit.c.bg_base)
        .on_window_focus(|s: &mut SettingsState, active: bool, _tx: &mut Tx| {
            s.set_window_active(active);
        })
        .on_layout_tx(move |s: &mut SettingsState, _rect: [f32; 4], tx: &mut Tx| {
            s.nav.rail.compact = is_compact;
            if !show_rail {
                s.nav.rail.pending_scroll = true;
            }
            tx.live_only();
        });
    if chrome.show_rail {
        root = root.child(build_rail(state, look));
    }
    root = root.child(main_col);

    if state.has_active_drag() {
        root = root.on_secondary_press(|s: &mut SettingsState, _, _| {
            let _ = s.cancel_active_drag();
        });
    }

    // Always keep `root` wrapped inside a keyed shell so pushing/popping popovers or drag
    // ghost overlays into `menu_layer` never changes tree depth or drops held pointer capture.
    let mut shell = el()
        .key("kylver-settings-shell")
        .w_full()
        .h_full()
        .child(root)
        .children(menu_layer);

    if let Some(modal) = active_overlay_modal(state, look) {
        shell = shell.child(modal);
    } else if let Some(focus_key) = state.nav.pending_focus_target.as_deref() {
        shell = shell.child(
            el().key(format!("settings-focus-flush-{focus_key}"))
                .pin(Some(0.0), Some(0.0), None, None)
                .size(1.0, 1.0)
                .inert()
                .a11y_hidden()
                .on_layout_tx(|s: &mut SettingsState, _rect: [f32; 4], tx: &mut Tx| {
                    if !s.flush_pending_focus(tx) {
                        tx.live_only();
                    }
                }),
        );
    }

    shell
}

fn active_overlay_modal(state: &SettingsState, look: &KylverLook) -> Option<El> {
    if let Some(pending) = &state.display_revert_pending {
        return Some(pages::displays::revert_confirmation_modal(look, pending));
    }
    if let Some(job) = state.hardware_ops.color_profile_ui.visible_modal() {
        return Some(pages::displays::color_profile_progress_modal(look, job));
    }
    if let Some(color_modal) = &state.window_styles_ui.custom_color_modal {
        return Some(pages::window_styles::custom_color_modal(
            state,
            look,
            color_modal,
        ));
    }
    if let Some(reset_modal) = &state.theme_ownership_ui.reset_modal {
        return Some(pages::appearance::reset_stock_modal(look, reset_modal));
    }
    if let Some(clone_modal) = &state.theme_ownership_ui.clone_modal {
        return Some(pages::appearance::clone_theme_modal(
            state,
            look,
            clone_modal,
        ));
    }
    state
        .confirm_reset_all
        .then(|| pages::system::reset_confirmation_modal(state, look))
}

fn rail_section_font(look: &KylverLook) -> TextStyle {
    scaled_font(
        look,
        TextStyle {
            size: 10.0,
            weight: 700.0,
            tracking: 1.4,
            ..look.ty.heading
        },
    )
}

fn navigation_items(state: &SettingsState, look: &KylverLook) -> El {
    let mut nav_items = col()
        .w_full()
        .min_w(0.0)
        .px(look.space.lg)
        .pb(look.space.xl)
        .gap(2.0);

    for group in NAV_GROUPS {
        let header = text(group.title.to_owned())
            .key(format!("settings-nav-section-{}", group.section.key()))
            .font(rail_section_font(look))
            .color(look.kit.c.text_muted)
            .pt(12.0)
            .pb(4.0)
            .px(11.0);
        nav_items = nav_items.child(header);

        for entry in group.entries {
            if entry.page == SettingsPage::Updates && !kylver_tokens::updates::updater_enabled() {
                continue;
            }
            nav_items = nav_items.child(nav_button(state, look, entry));
        }
    }

    nav_items
}

fn build_rail(state: &SettingsState, look: &KylverLook) -> El {
    let nav_items = navigation_items(state, look).on_layout_tx(
        |s: &mut SettingsState, _rect: [f32; 4], tx: &mut Tx| {
            s.flush_pending_rail_scroll(tx);
            tx.live_only();
        },
    );
    let nav_viewport = col()
        .key("settings-rail-scroll")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_scroll_offset(state.rail_bar.watch())
        .child(nav_items);

    let nav_scroller = bounded_scroll_with_bar::<SettingsState>(
        nav_viewport,
        &state.rail_bar,
        "settings-rail-scrollbar",
        "settings-rail-scroll",
        settings_bar_look(look, SCROLLBAR_EDGE_INSET, SCROLLBAR_END_INSET),
    )
    .grow(1.0);

    let search = col()
        .w_full()
        .px(look.space.lg)
        .pb(2.0)
        .child(global_search_field(state, look));

    col()
        .key("settings-rail")
        .w(RAIL_WIDTH)
        .h_full()
        .min_h(0.0)
        .pt(look.space.xl)
        .gap(look.space.lg)
        .fill(look.kit.c.layer_01)
        .border_sides([0.0, 1.0, 0.0, 0.0], panel_border(look))
        .child(
            text("KYLVER SETTINGS")
                .font(section_heading_font(look))
                .color(look.kit.c.text_muted)
                .px(look.space.lg + 10.0)
                .pt(2.0),
        )
        .child(search)
        .child(nav_scroller)
}

fn nav_button(state: &SettingsState, look: &KylverLook, entry: &NavEntry) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let active = state.page == entry.page && state.search_query.text.trim().is_empty();
    let (fill, hover, icon_color, title_color, sub_color) = if active {
        (
            kit.alpha(c.bg_accent, 0.14),
            kit.alpha(c.bg_accent, 0.18),
            c.icon_accent,
            c.text_base,
            kit.alpha(c.text_base, 0.78),
        )
    } else {
        (
            Color::TRANSPARENT,
            c.hover,
            kit.alpha(c.icon_accent, 0.65),
            c.text_muted,
            c.text_muted,
        )
    };
    let page = entry.page;

    row()
        .key(format!("settings-nav-{}", entry.page.key()))
        .role("button")
        .label(entry.label.to_owned())
        .w_full()
        .min_h(40.0)
        .px(11.0)
        .py(5.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .hover(hover)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            s.clear_search_return();
            s.search_query.clear();
            s.reset_search_selection();
            s.navigate_to(page);
            s.flush_pending_page_scroll(tx);
            s.flush_pending_rail_scroll(tx);
        })
        .child(look.icon_el(entry.icon, 17.0, icon_color))
        .child(nav_labels(look, entry, title_color, sub_color))
}

fn nav_labels(look: &KylverLook, entry: &NavEntry, title_color: Color, sub_color: Color) -> El {
    col()
        .grow(1.0)
        .min_w(0.0)
        .gap(1.0)
        .child(
            text(entry.label.to_owned())
                .font(row_title_font(look))
                .color(title_color)
                .truncate()
                .a11y_hidden(),
        )
        .child(
            text(entry.subtitle.to_owned())
                .font(row_desc_font(look))
                .color(sub_color)
                .truncate()
                .a11y_hidden(),
        )
}

fn close_button(look: &KylverLook) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    el().key("settings-close")
        .role("button")
        .label("Close settings")
        .size(28.0, 28.0)
        .center()
        .radius(kit.radius.sm)
        .fill(Color::TRANSPARENT)
        .hover(c.hover)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(|s: &mut SettingsState, tx: &mut Tx| s.close(tx))
        .child(look.icon_el(IconName::Close, 18.0, kit.alpha(c.icon_accent, 0.65)))
}

fn search_back_button(look: &KylverLook) -> El {
    action_button(
        look,
        "settings-search-back".to_owned(),
        "Back to results",
        Some(IconName::ArrowLeft),
        false,
        false,
        |s: &mut SettingsState, tx: &mut Tx| {
            let _ = s.return_to_search(tx);
        },
    )
}

fn compact_search_back_button(look: &KylverLook) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    row()
        .key("settings-search-compact-back")
        .role("button")
        .label("Back")
        .h(28.0)
        .px(8.0)
        .gap(6.0)
        .items_center()
        .radius(kit.radius.sm)
        .fill(Color::TRANSPARENT)
        .hover(c.hover)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(|s: &mut SettingsState| s.exit_compact_search())
        .child(look.icon_el(IconName::ArrowLeft, 16.0, c.text_accent))
        .child(
            text("Back")
                .font(row_title_font(look))
                .color(c.text_accent)
                .a11y_hidden(),
        )
}

fn rail_toggle_button(state: &SettingsState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let (icon, label) = if state.nav.rail.collapsed {
        (IconName::Menu, "Show sidebar")
    } else {
        (IconName::ChevronLeft, "Hide sidebar")
    };
    el().key("settings-rail-toggle")
        .role("button")
        .label(label)
        .checked(!state.nav.rail.collapsed)
        .size(28.0, 28.0)
        .center()
        .radius(kit.radius.sm)
        .fill(Color::TRANSPARENT)
        .hover(c.hover)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(|s: &mut SettingsState| s.toggle_rail())
        .child(look.icon_el(icon, 18.0, kit.alpha(c.icon_accent, 0.85)))
}

fn page_header(state: &SettingsState, look: &KylverLook, chrome: ChromeMode) -> El {
    if chrome.searching {
        return search_header(look, chrome.compact);
    }
    let mut header = row()
        .w_full()
        .min_w(0.0)
        .pl(if chrome.compact { 12.0 } else { 24.0 })
        .pr(12.0)
        .py(12.0)
        .gap(look.space.md)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], panel_border(look));

    if chrome.compact {
        header = header.child(rail_toggle_button(state, look));
    }
    if state.search_return().is_some() {
        header = header.child(search_back_button(look));
    }

    let mut header = header.child(
        text(state.page.title().to_owned())
            .font(page_title_font(look))
            .color(look.kit.c.text_base)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .truncate(),
    );
    if state.page == SettingsPage::Notifications {
        header = header.child(pages::notifications::header_status_pill(
            state,
            look,
            chrome.compact,
        ));
    } else if state.page == SettingsPage::WindowStyles {
        header = header.child(pages::window_styles::header_theme_pill(
            state,
            look,
            chrome.compact,
        ));
    } else if state.page == SettingsPage::Extensions {
        header = header.child(pages::extensions::header_actions(
            state,
            look,
            chrome.compact,
        ));
    }
    header.child(close_button(look))
}

fn search_header(look: &KylverLook, is_compact: bool) -> El {
    let mut header = row()
        .key("settings-search-header")
        .w_full()
        .min_w(0.0)
        .pl(if is_compact { 12.0 } else { 24.0 })
        .pr(12.0)
        .py(12.0)
        .gap(look.space.md)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], panel_border(look));

    let title = if is_compact {
        header = header
            .child(compact_search_back_button(look))
            .child(el().w(1.0).h(20.0).fill(panel_border(look)).a11y_hidden());
        "Search settings"
    } else {
        "Search results"
    };

    header
        .child(
            text(title)
                .font(page_title_font(look))
                .color(look.kit.c.text_base)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(close_button(look))
}

fn page_content(state: &SettingsState, chrome: ChromeMode, menu_layer: &mut Vec<El>) -> Vec<El> {
    let content_pad = if chrome.compact && chrome.show_rail {
        40.0
    } else {
        64.0
    };
    let rail_w = if chrome.show_rail { RAIL_WIDTH } else { 0.0 };
    let max_width = page_content_max_width(state);
    let content_width = (chrome.window_width - rail_w - content_pad)
        .min(max_width)
        .max(240.0);
    match state.page {
        SettingsPage::Appearance => pages::appearance::build(state, menu_layer),
        SettingsPage::AppSync => pages::app_sync::build(state, menu_layer),
        SettingsPage::Bar => {
            pages::bar::build_for_width(state, content_width, chrome.compact, menu_layer)
        }
        SettingsPage::Launcher => pages::launcher::build(state, menu_layer),
        SettingsPage::Notifications => {
            pages::notifications::build_with_layout(state, menu_layer, chrome.compact)
        }
        SettingsPage::WindowStyles => {
            pages::window_styles::build_for_width(state, content_width, menu_layer)
        }
        SettingsPage::Windows => pages::windows::build_for_width(state, content_width, menu_layer),
        SettingsPage::Keybinds => pages::keybinds::build(state),
        SettingsPage::Extensions => pages::extensions::build(state, menu_layer),
        SettingsPage::Displays => {
            pages::displays::build_for_compact(state, chrome.compact, menu_layer)
        }
        SettingsPage::Input => pages::input::build_with_layout(state, menu_layer, chrome.compact),
        SettingsPage::Audio => {
            pages::audio::build_with_layout(state, menu_layer, chrome.compact, content_width)
        }
        SettingsPage::Network => pages::network::build(state, menu_layer),
        SettingsPage::Bluetooth => {
            pages::bluetooth::build_with_layout(state, menu_layer, chrome.compact)
        }
        SettingsPage::PowerLock => {
            pages::power_lock::build_with_layout(state, content_width, chrome.compact, menu_layer)
        }
        SettingsPage::Startup => pages::startup::build_for_width(state, content_width, menu_layer),
        SettingsPage::Updates => pages::updates::build(state),
        SettingsPage::System => pages::system::build(state),
    }
}

struct BannerSpec<'a> {
    key: &'static str,
    role: Option<&'static str>,
    message: &'a str,
    margin_bottom: f32,
    fill: Color,
    border: Color,
    fg: Color,
}

fn build_banners(state: &SettingsState, look: &KylverLook) -> Vec<El> {
    let kit = &look.kit;
    let c = &kit.c;
    let mut banners = Vec::new();
    if state.search_query.text.trim().is_empty()
        && state.page.shows_shell_disabled_banner()
        && let Some(message) = state.shell_disabled_message()
    {
        banners.push(shell_disabled_banner(
            look,
            "settings-shell-disabled-banner",
            message,
        ));
    }
    for &kind in state.page.config_files() {
        if let Some(banner) = config_error_banner(state, look, kind) {
            banners.push(banner);
        }
    }
    if let Some(err) = &state.save_error {
        banners.push(banner_row(
            look,
            BannerSpec {
                key: "settings-error-banner",
                role: None,
                message: err,
                margin_bottom: 16.0,
                fill: c.danger.bg,
                border: c.danger.border,
                fg: c.danger.fg,
            },
        ));
    }
    let inline_test_feedback = state.page == SettingsPage::Notifications
        && pages::notifications::owns_status_banner(state);
    if !inline_test_feedback && let Some(banner) = state.visible_status_banner() {
        banners.push(banner_row(
            look,
            BannerSpec {
                key: "settings-status-banner",
                role: Some("status"),
                message: banner,
                margin_bottom: 12.0,
                fill: kit.alpha(c.bg_accent, 0.14),
                border: kit.alpha(c.bg_accent, 0.45),
                fg: c.text_accent,
            },
        ));
    }
    banners
}

fn banner_row(look: &KylverLook, spec: BannerSpec<'_>) -> El {
    let mut banner = row()
        .key(spec.key)
        .w_full()
        .mb(spec.margin_bottom)
        .px(14.0)
        .py(10.0)
        .radius(look.round(8.0))
        .fill(spec.fill)
        .border(1.0, spec.border)
        .child(
            text(spec.message.to_owned())
                .font(row_desc_font(look))
                .color(spec.fg)
                .wrap(),
        );
    if let Some(role) = spec.role {
        banner = banner.role(role);
    }
    banner
}

fn config_error_banner(
    state: &SettingsState,
    look: &KylverLook,
    kind: ConfigFileKind,
) -> Option<El> {
    let (path, message) = state.config_health.error_for(kind)?;
    let can_reset = kind != ConfigFileKind::Shell || path == state.diagnostics.shell_config_path;
    let c = &look.kit.c;
    let key_base = format!("settings-config-error-{}", kind.as_str());
    let title = format!(
        "Malformed {} \u{2014} edits blocked until repaired",
        kind.file_name()
    );
    let actions = config_error_actions(look, kind, &key_base, can_reset);

    Some(
        col()
            .key(key_base)
            .w_full()
            .mb(16.0)
            .px(14.0)
            .py(12.0)
            .gap(6.0)
            .radius(look.round(8.0))
            .fill(c.warning.bg)
            .border(1.0, c.warning.border)
            .child(
                row()
                    .gap(8.0)
                    .items_center()
                    .child(look.icon_el(IconName::Warning, 16.0, c.warning.fg))
                    .child(text(title).font(row_title_font(look)).color(c.warning.fg)),
            )
            .child(
                text(path.display().to_string())
                    .font(mono_font(look))
                    .color(c.text_base)
                    .wrap(),
            )
            .child(
                text(message.to_owned())
                    .font(row_desc_font(look))
                    .color(c.warning.fg)
                    .wrap(),
            )
            .child(actions),
    )
}

fn config_error_actions(
    look: &KylverLook,
    kind: ConfigFileKind,
    key_base: &str,
    can_reset: bool,
) -> El {
    let mut actions = row()
        .gap(8.0)
        .pt(4.0)
        .flex_wrap()
        .items_center()
        .child(action_button(
            look,
            format!("{key_base}-open"),
            "Open file",
            Some(IconName::FileText),
            false,
            false,
            move |s, _| s.open_config_file(kind),
        ))
        .child(action_button(
            look,
            format!("{key_base}-retry"),
            "Retry",
            Some(IconName::Refresh),
            false,
            false,
            move |s, _| s.retry_config_file(kind),
        ));
    if can_reset {
        actions = actions.child(danger_action_button(
            look,
            format!("{key_base}-backup-reset"),
            "Back up & Reset",
            Some(IconName::Trash),
            false,
            move |s, _| s.backup_and_reset_config(kind),
        ));
    }
    actions
}

struct CenteredColumnSpec {
    max_width: f32,
    h_pad: f32,
    pt: f32,
    pb: f32,
}

fn centered_column(inner: El, spec: CenteredColumnSpec) -> El {
    col()
        .w_full()
        .min_w(0.0)
        .px(spec.h_pad)
        .pt(spec.pt)
        .pb(spec.pb)
        .items_center()
        .child(inner.max_w(spec.max_width))
}

fn page_body(state: &SettingsState, look: &KylverLook, content: Vec<El>, compact_pad: bool) -> El {
    let banners = build_banners(state, look);
    let inner = col()
        .key(format!("settings-page-body-{}", state.page.key()))
        .w_full()
        .min_w(0.0)
        .children(banners)
        .children(content);
    centered_column(
        inner,
        CenteredColumnSpec {
            max_width: page_content_max_width(state),
            h_pad: if compact_pad { 20.0 } else { 32.0 },
            pt: 24.0,
            pb: 40.0,
        },
    )
}

struct SearchBodyData<'a> {
    query: &'a SearchQuery,
    results: &'a [search_results::SearchResult],
    compact: bool,
}

fn search_body(state: &SettingsState, look: &KylverLook, data: SearchBodyData<'_>) -> El {
    let inner = col()
        .key("settings-search-body")
        .w_full()
        .min_w(0.0)
        .children(build_banners(state, look));
    let inner = if data.results.is_empty() {
        inner.child(empty_search_state(state, look))
    } else {
        inner.children(search_results::results_panel_for(
            state,
            look,
            data.query,
            data.results,
        ))
    };
    let (h_pad, pt) = if data.compact {
        (16.0, 4.0)
    } else {
        (24.0, 20.0)
    };
    centered_column(
        inner,
        CenteredColumnSpec {
            max_width: STANDARD_CONTENT_MAX_WIDTH,
            h_pad,
            pt,
            pb: 24.0,
        },
    )
}

fn empty_search_state(state: &SettingsState, look: &KylverLook) -> El {
    let c = &look.kit.c;
    let raw_query = state.search_query.text.trim();
    col()
        .key("settings-empty-search")
        .w_full()
        .py(48.0)
        .px(24.0)
        .gap(12.0)
        .items_center()
        .child(
            text("No settings match your search.")
                .font(body_font(look))
                .color(c.text_muted)
                .wrap(),
        )
        .child(
            text(format!(
                "Nothing matched \u{201C}{raw_query}\u{201D}. Try a different term or clear the filter."
            ))
            .font(row_desc_font(look))
            .color(c.text_muted)
            .wrap(),
        )
        .child(action_button(
            look,
            "settings-empty-search-clear".to_owned(),
            "Clear search",
            Some(IconName::Close),
            false,
            false,
            |s: &mut SettingsState, tx: &mut Tx| {
                s.clear_search_and_refocus(tx);
            },
        ))
}

fn page_top_strip(state: &SettingsState, chrome: ChromeMode) -> Option<El> {
    if state.page == SettingsPage::Displays {
        return pages::displays::target_bar(state);
    }
    if state.page == SettingsPage::Keybinds {
        let compact_pad = chrome.compact && chrome.show_rail;
        return pages::keybinds::toolbar_bar_for(state, compact_pad, chrome.wide_jumps);
    }
    None
}

fn main_column_body(
    state: &SettingsState,
    chrome: ChromeMode,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> (El, Option<usize>) {
    let look = &state.look;
    if chrome.searching {
        let results = search_results::collect_search_results(state, query);
        let data = SearchBodyData {
            query,
            results: &results,
            compact: chrome.compact,
        };
        return (search_body(state, look, data), Some(results.len()));
    }
    let content = page_content(state, chrome, menu_layer);
    let compact_pad = chrome.compact && chrome.show_rail;
    (page_body(state, look, content, compact_pad), None)
}

fn main_column_scroller(state: &SettingsState, body_inner: El) -> El {
    let page_bar_watch = state.page_bar.watch();
    let awaiting_scroll_sync = state.nav.page_scroll.sync_handle();
    let mut viewport = col()
        .key("settings-page-scroll")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_scroll_offset(move |pos| {
            page_bar_watch(pos);
            awaiting_scroll_sync.set(false);
        })
        .child(body_inner);

    if state.is_drag_auto_scrolling() {
        viewport =
            viewport.scroll_drag_auto_scroll(DragAutoScroll::default().on_pointer_drag(true));
    }

    bounded_scroll_with_bar::<SettingsState>(
        viewport,
        &state.page_bar,
        "settings-page-scrollbar",
        "settings-page-scroll",
        settings_bar_look(&state.look, SCROLLBAR_EDGE_INSET, SCROLLBAR_END_INSET),
    )
    .key("settings-main-scroller")
    .grow(1.0)
    .chain_on_layout_tx(|s: &mut SettingsState, rect: [f32; 4], tx: &mut Tx| {
        s.bar_widget_drag.set_viewport_rect(rect);
        tx.live_only();
    })
}

fn main_column_top_strip(state: &SettingsState, chrome: ChromeMode) -> Option<El> {
    let strip = if chrome.searching {
        chrome.compact.then(|| {
            col()
                .w_full()
                .px(16.0)
                .pt(12.0)
                .pb(8.0)
                .child(global_search_field(state, &state.look))
        })
    } else {
        page_top_strip(state, chrome)
    };
    strip.map(|el| col().key("settings-main-top-strip").w_full().child(el))
}

fn build_main_column(
    state: &SettingsState,
    chrome: ChromeMode,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> El {
    let look = &state.look;
    let show_rail = chrome.show_rail;
    let (body_content, search_count) = main_column_body(state, chrome, query, menu_layer);
    let body_inner =
        body_content.on_layout_tx(move |s: &mut SettingsState, _rect: [f32; 4], tx: &mut Tx| {
            s.flush_pending_page_scroll(tx);
            if show_rail {
                s.flush_pending_rail_scroll(tx);
            }
            s.flush_pending_focus(tx);
            tx.live_only();
        });

    let mut main = col()
        .key("settings-main")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .child(page_header(state, look, chrome));
    if let Some(strip) = main_column_top_strip(state, chrome) {
        main = main.child(strip);
    }
    main = main.child(main_column_scroller(state, body_inner));
    if let Some(count) = search_count {
        main = main.child(search_results::results_footer(look, count, chrome.compact));
    }
    main
}
