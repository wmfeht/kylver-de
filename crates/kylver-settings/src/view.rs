// SPDX-License-Identifier: MIT

//! Root two-pane Strata-modeled Settings window view (`250px` left rail + scrollable page body +
//! top-level `menu_layer` for dropdown & font picker popovers).

use kylver_kit::{IconName, KylverLook, bounded_scroll_with_bar};
use rune::{Color, Cursor, Cx, DragAutoScroll, El, ScrollSpec, TextStyle, Tx, col, el, row, text};

use crate::controls::{
    BadgeTone, SCROLLBAR_EDGE_INSET, SCROLLBAR_END_INSET, action_button, badge_pill, body_font,
    danger_action_button, global_search_field, mono_font, page_title_font, panel_border,
    row_desc_font, row_title_font, scaled_font, section_heading_font, settings_bar_look,
};
use crate::host::ConfigFileKind;
use crate::pages;
use crate::search::SearchQuery;
use crate::search_results;
use crate::state::{NAV_GROUPS, NavEntry, SettingsPage, SettingsState};

const RAIL_WIDTH: f32 = 250.0;
const COMPACT_WINDOW_BREAKPOINT: f32 = 880.0;

#[derive(Clone, Copy)]
struct ChromeMode {
    compact: bool,
    show_rail: bool,
}

/// Renders the complete Kylver Desktop Settings window view.
#[must_use]
pub fn view(state: &SettingsState, cx: &mut Cx<SettingsState>) -> El {
    let look = &state.look;
    let kit = &look.kit;
    let compact = cx.window_width() < COMPACT_WINDOW_BREAKPOINT;
    let chrome = ChromeMode {
        compact,
        show_rail: !compact || !state.nav.rail.collapsed,
    };
    let mut menu_layer = Vec::new();

    let main_col = build_main_column(state, look, chrome, &mut menu_layer);

    // Compositor owns frosted backdrop blur behind this surface via `PanelGlassSpec` on
    // `commit_frame`; avoid in-surface `El::backdrop_blur` on the root canvas.
    let show_rail = chrome.show_rail;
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

    if let Some(pending) = &state.display_revert_pending {
        shell = shell.child(pages::displays::revert_confirmation_modal(look, pending));
    } else if state.confirm_reset_all {
        shell = shell.child(pages::about::reset_confirmation_modal(state, look));
    }

    shell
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
    let searching = !state.search_query.text.trim().is_empty();
    let mut nav_items = col()
        .w_full()
        .min_w(0.0)
        .px(look.space.lg)
        .pb(look.space.xl)
        .gap(2.0);

    for group in NAV_GROUPS {
        let group_has_match = !searching
            || group
                .entries
                .iter()
                .any(|entry| state.page_matches_search(entry.page));
        let mut header = text(group.title.to_owned())
            .key(format!("settings-nav-section-{}", group.section.key()))
            .font(rail_section_font(look))
            .color(look.kit.c.text_muted)
            .pt(12.0)
            .pb(4.0)
            .px(11.0);
        if !group_has_match {
            header = header.layer_opacity(0.45);
        }
        nav_items = nav_items.child(header);

        for entry in group.entries {
            nav_items = nav_items.child(nav_button(state, look, entry, searching));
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

fn nav_button(state: &SettingsState, look: &KylverLook, entry: &NavEntry, searching: bool) -> El {
    let matched = state.page_matches_search(entry.page);
    let kit = &look.kit;
    let c = &kit.c;
    let active = state.page == entry.page;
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

    let mut btn = row()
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
            s.navigate_to(page);
            s.flush_pending_page_scroll(tx);
            s.flush_pending_rail_scroll(tx);
        })
        .child(look.icon_el(entry.icon, 17.0, icon_color))
        .child(nav_labels(look, entry, title_color, sub_color));

    if searching && matched {
        btn = btn.child(badge_pill(look, "Match", BadgeTone::Accent));
    } else if searching && !matched {
        btn = btn.layer_opacity(0.45);
    }

    btn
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
        "Back to search",
        Some(IconName::ChevronLeft),
        false,
        false,
        |s: &mut SettingsState, tx: &mut Tx| {
            let _ = s.return_to_search(tx);
        },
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

fn page_header(state: &SettingsState, look: &KylverLook, is_compact: bool) -> El {
    let mut header = row()
        .w_full()
        .min_w(0.0)
        .pl(if is_compact { 12.0 } else { 24.0 })
        .pr(12.0)
        .py(12.0)
        .gap(look.space.md)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], panel_border(look));

    if is_compact {
        header = header.child(rail_toggle_button(state, look));
    }
    if state.search_return().is_some() {
        header = header.child(search_back_button(look));
    }

    header
        .child(
            text(state.page.title().to_owned())
                .font(page_title_font(look))
                .color(look.kit.c.text_base)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(close_button(look))
}

fn page_content(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    match state.page {
        SettingsPage::Appearance => pages::appearance::build(state, menu_layer),
        SettingsPage::AppSync => pages::app_sync::build(state, menu_layer),
        SettingsPage::Bar => pages::bar::build(state, menu_layer),
        SettingsPage::Launcher => pages::launcher::build(state, menu_layer),
        SettingsPage::Notifications => pages::notifications::build(state, menu_layer),
        SettingsPage::Windows => pages::windows::build(state, menu_layer),
        SettingsPage::Keybinds => pages::keybinds::build(state),
        SettingsPage::Extensions => pages::extensions::build(state, menu_layer),
        SettingsPage::Displays => pages::displays::build(state, menu_layer),
        SettingsPage::Input => pages::input::build(state, menu_layer),
        SettingsPage::Audio => pages::audio::build(state, menu_layer),
        SettingsPage::Network => pages::network::build(state, menu_layer),
        SettingsPage::Bluetooth => pages::bluetooth::build(state, menu_layer),
        SettingsPage::PowerLock => pages::power_lock::build(state, menu_layer),
        SettingsPage::Startup => pages::startup::build(state, menu_layer),
        SettingsPage::System => pages::system::build(state),
        SettingsPage::About => pages::about::build(state),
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
    if let Some(banner) = state.visible_status_banner() {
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

fn page_body(state: &SettingsState, look: &KylverLook, content: Vec<El>, compact_pad: bool) -> El {
    let banners = build_banners(state, look);
    let query = SearchQuery::parse(&state.search_query.text);
    let (results, matched_current_page) =
        search_results::results_panel_with_page_match(state, look, &query);
    let mut body = col()
        .key(format!("settings-page-body-{}", state.page.key()))
        .w_full()
        .min_w(0.0)
        .px(if compact_pad { 20.0 } else { 32.0 })
        .pt(24.0)
        .pb(40.0)
        .children(banners)
        .children(results);
    if content.is_empty() && !matched_current_page {
        body = body.child(empty_search_state(state, look));
    } else {
        body = body.children(content);
    }
    body
}

fn empty_search_state(state: &SettingsState, look: &KylverLook) -> El {
    let c = &look.kit.c;
    let other_matches: Vec<SettingsPage> = state
        .matching_pages()
        .into_iter()
        .filter(|&p| p != state.page)
        .collect();
    let empty = col()
        .key("settings-empty-search")
        .w_full()
        .py(48.0)
        .px(24.0)
        .gap(12.0)
        .items_center();
    if other_matches.is_empty() {
        return empty.child(
            text("No settings match your search.")
                .font(body_font(look))
                .color(c.text_muted)
                .wrap(),
        );
    }

    let mut links = row()
        .key("settings-empty-search-links")
        .w_full()
        .flex_wrap()
        .gap(8.0)
        .justify_center()
        .items_center();
    for target in other_matches {
        links = links.child(empty_search_page_link(look, target));
    }

    empty
        .child(
            text("No matches on this page. Matching sections found in:")
                .font(body_font(look))
                .color(c.text_muted)
                .wrap(),
        )
        .child(links)
}

fn empty_search_page_link(look: &KylverLook, target: SettingsPage) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let title = target.title().to_owned();
    row()
        .key(format!("settings-empty-search-link-{}", target.key()))
        .role("link")
        .label(title.clone())
        .min_h(28.0)
        .px(10.0)
        .py(4.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(kit.alpha(c.bg_accent, 0.12))
        .border(1.0, kit.alpha(c.bg_accent, 0.40))
        .hover(kit.alpha(c.bg_accent, 0.22))
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            s.clear_search_return();
            s.navigate_to(target);
            s.flush_pending_page_scroll(tx);
            s.flush_pending_rail_scroll(tx);
        })
        .child(
            text(title)
                .font(row_desc_font(look))
                .color(c.text_accent)
                .a11y_hidden(),
        )
}

fn page_top_strip(state: &SettingsState) -> Option<El> {
    if state.page == SettingsPage::Displays {
        return pages::displays::target_bar(state);
    }
    if state.page == SettingsPage::Keybinds {
        return pages::keybinds::toolbar_bar(state);
    }
    None
}

fn build_main_column(
    state: &SettingsState,
    look: &KylverLook,
    chrome: ChromeMode,
    menu_layer: &mut Vec<El>,
) -> El {
    let topbar = page_header(state, look, chrome.compact);
    let content = page_content(state, menu_layer);
    let show_rail = chrome.show_rail;
    let body_inner = page_body(state, look, content, chrome.compact && show_rail).on_layout_tx(
        move |s: &mut SettingsState, _rect: [f32; 4], tx: &mut Tx| {
            s.flush_pending_page_scroll(tx);
            if show_rail {
                s.flush_pending_rail_scroll(tx);
            }
            s.flush_pending_focus(tx);
            tx.live_only();
        },
    );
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

    let scroller = bounded_scroll_with_bar::<SettingsState>(
        viewport,
        &state.page_bar,
        "settings-page-scrollbar",
        "settings-page-scroll",
        settings_bar_look(look, SCROLLBAR_EDGE_INSET, SCROLLBAR_END_INSET),
    )
    .grow(1.0)
    .chain_on_layout_tx(|s: &mut SettingsState, rect: [f32; 4], tx: &mut Tx| {
        s.bar_widget_drag.set_viewport_rect(rect);
        tx.live_only();
    });

    let mut main = col()
        .key("settings-main")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .child(topbar);
    if let Some(strip) = page_top_strip(state) {
        main = main.child(strip);
    }
    main.child(scroller)
}
