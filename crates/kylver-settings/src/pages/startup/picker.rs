// SPDX-License-Identifier: MIT

use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_services::DesktopApp;
use rune::{
    Color, Cursor, El, GrowthSpec, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, row, text,
    text_input,
};
use rune_kit::{Placement, popover};

use crate::controls::{body_font, compact_font, control_border, row_desc_font};
use crate::pages::startup::apply_installed_app_to_draft;
use crate::state::SettingsState;

const TOGGLE_KEY: &str = "startup-app-picker-toggle";
const POPOVER_KEY: &str = "startup-app-picker-menu";
const SEARCH_KEY: &str = "startup-app-picker-search";
const CLEAR_KEY: &str = "startup-app-picker-clear";
const SCROLL_KEY: &str = "startup-app-picker-scroll";
const ROWS_KEY: &str = "startup-app-picker-rows";
const EMPTY_KEY: &str = "startup-app-picker-empty";
const POPOVER_WIDTH: f32 = 320.0;
const LIST_MAX_HEIGHT: f32 = 320.0;
const ROW_HEIGHT: f32 = 44.0;
const PICKER_LABEL: &str = "Pick installed application";
const PICKER_PLACEHOLDER: &str = "Choose an app\u{2026}";

fn option_key(idx: usize) -> String {
    format!("startup-app-picker-opt-{idx}")
}

pub struct StartupAppPickerState {
    pub open: bool,
    pub apps: Vec<DesktopApp>,
    pub selected_label: Option<String>,
    pub query: TextEdit,
    pub active: Option<usize>,
    revision: u64,
}

impl Default for StartupAppPickerState {
    fn default() -> Self {
        Self::new()
    }
}

impl StartupAppPickerState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            open: false,
            apps: Vec::new(),
            selected_label: None,
            query: TextEdit::new(""),
            active: None,
            revision: 0,
        }
    }

    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    #[must_use]
    pub const fn query_focused(&self) -> bool {
        self.query.focused
    }

    pub fn set_apps(&mut self, apps: Vec<DesktopApp>) {
        self.apps = apps;
        self.revision = self.revision.wrapping_add(1);
        let count = self.filtered_indices().len();
        self.active = match self.active {
            Some(i) if i < count => Some(i),
            _ => (count > 0).then_some(0),
        };
    }

    pub fn close(&mut self) {
        self.open = false;
        self.query.focused = false;
    }

    pub fn reset(&mut self) {
        self.close();
        self.selected_label = None;
        self.query.replace_text("");
        self.active = None;
    }

    pub fn close_open_popover(&mut self, return_focus_ring: bool, tx: &mut Tx) -> bool {
        if !self.open {
            return false;
        }
        self.close();
        tx.focus(TOGGLE_KEY, return_focus_ring);
        true
    }

    #[must_use]
    pub fn filtered_indices(&self) -> Vec<usize> {
        let needle = self.query.text.trim().to_ascii_lowercase();
        self.apps
            .iter()
            .enumerate()
            .filter_map(|(idx, app)| app_matches_query(app, &needle).then_some(idx))
            .collect()
    }
}

#[must_use]
pub fn app_matches_query(app: &DesktopApp, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let contains = |field: &str| field.to_ascii_lowercase().contains(needle);
    contains(&app.name)
        || contains(&app.generic_name)
        || contains(&app.comment)
        || contains(&app.desktop_id)
        || contains(&app.exec)
        || app.keywords.iter().any(|k| contains(k))
}

fn open_popover(state: &mut SettingsState, tx: &mut Tx) {
    state.open_choice = None;
    state.close_font_pickers();
    state.refresh_startup_installed_apps();

    let picker = &mut state.startup_app_picker;
    if picker.apps.is_empty() {
        picker.close();
        return;
    }
    picker.query.replace_text("");
    picker.open = true;
    picker.active = Some(0);
    tx.focus_when_shown(SEARCH_KEY, true);
}

fn toggle_popover(state: &mut SettingsState, tx: &mut Tx) {
    if state.startup_app_picker.open {
        let return_ring = tx.focus_visible() || tx.by_keys();
        state.startup_app_picker.close_open_popover(return_ring, tx);
    } else {
        open_popover(state, tx);
    }
}

fn select_app(state: &mut SettingsState, app: &DesktopApp, return_focus_ring: bool, tx: &mut Tx) {
    apply_installed_app_to_draft(state, app);
    state.startup_app_picker.close();
    tx.focus(TOGGLE_KEY, return_focus_ring);
}

fn on_query_changed(state: &mut SettingsState, tx: &mut Tx) {
    let count = state.startup_app_picker.filtered_indices().len();
    state.startup_app_picker.active = (count > 0).then_some(0);
    tx.scroll_to_instant(SCROLL_KEY, 0.0, 0.0);
}

fn step_active(state: &mut SettingsState, delta: isize, tx: &mut Tx) {
    let len = state.startup_app_picker.filtered_indices().len();
    if len == 0 {
        state.startup_app_picker.active = None;
        return;
    }
    let picker = &mut state.startup_app_picker;
    let next = match picker.active.filter(|&i| i < len) {
        Some(i) => (i.cast_signed() + delta)
            .rem_euclid(len.cast_signed())
            .cast_unsigned(),
        None if delta >= 0 => 0,
        None => len - 1,
    };
    picker.active = Some(next);
    tx.scroll_into_view_in(SCROLL_KEY, option_key(next));
}

fn activate_highlighted(state: &mut SettingsState, tx: &mut Tx) {
    let filtered = state.startup_app_picker.filtered_indices();
    if filtered.is_empty() {
        return;
    }
    let pos = state
        .startup_app_picker
        .active
        .filter(|&i| i < filtered.len())
        .unwrap_or(0);
    let app_idx = filtered[pos];
    let Some(app) = state.startup_app_picker.apps.get(app_idx).cloned() else {
        return;
    };
    select_app(state, &app, true, tx);
}

fn has_shortcut_modifier(ev: &KeyEvent) -> bool {
    let m = ev.mods;
    m.ctrl || m.alt || m.cmd || m.logo
}

fn navigation_step(ev: &KeyEvent) -> Option<isize> {
    match ev.key {
        Key::Down if !ev.mods.shift => Some(1),
        Key::Up if !ev.mods.shift => Some(-1),
        Key::Tab => Some(if ev.mods.shift { -1 } else { 1 }),
        _ => None,
    }
}

fn handle_key(state: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if state.startup_app_picker.query.is_composing() {
        return false;
    }
    if ev.key == Key::Escape && !tx.key_repeat() {
        state.startup_app_picker.close_open_popover(true, tx);
        return true;
    }
    if has_shortcut_modifier(ev) {
        return false;
    }
    if let Some(delta) = navigation_step(ev) {
        step_active(state, delta, tx);
        return true;
    }
    handle_enter(state, ev, tx)
}

fn handle_enter(state: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key != Key::Enter || ev.mods.shift {
        return false;
    }
    if tx.focused() == Some(CLEAR_KEY) {
        return false;
    }
    activate_highlighted(state, tx);
    true
}

#[must_use]
pub fn build(state: &SettingsState, look: &KylverLook, menu_layer: &mut Vec<El>) -> El {
    let is_open = state.startup_app_picker.open;
    let current = state
        .startup_app_picker
        .selected_label
        .as_deref()
        .filter(|_| state.has_startup_draft())
        .unwrap_or(PICKER_PLACEHOLDER);
    let toggle = toggle_button(look, is_open, current);
    if is_open {
        menu_layer.push(build_popover(state, look));
    }
    toggle
}

fn toggle_button(look: &KylverLook, is_open: bool, current: &str) -> El {
    let c = &look.kit.c;
    let (fill, border, ink) = if is_open {
        (look.fill.highlight, c.border_active, c.text_accent)
    } else {
        (look.fill.muted, control_border(look), c.text_base)
    };
    let current_owned = current.to_owned();

    row()
        .key(TOGGLE_KEY)
        .role("button")
        .label(PICKER_LABEL)
        .description(current_owned.clone())
        .checked(is_open)
        .min_w(180.0)
        .max_w_full()
        .min_h(32.0)
        .px(12.0)
        .py(6.0)
        .gap(8.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, border)
        .focus_ring(2.0, -2.0, c.border_focus)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover(c.hover)
        .press(look.fill.highlight)
        .press_on_return()
        .on_press(toggle_popover)
        .on_key(|s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            let opens = ev.key == Key::Down && !ev.mods.shift && !has_shortcut_modifier(ev);
            if !s.startup_app_picker.open && opens {
                open_popover(s, tx);
                return true;
            }
            false
        })
        .child(
            el().grow(1.0).shrink().min_w(0.0).child(
                text(current_owned)
                    .font(body_font(look))
                    .color(ink)
                    .truncate()
                    .a11y_hidden(),
            ),
        )
        .child(look.icon_el(IconName::ChevronDown, 14.0, ink))
}

fn build_popover(state: &SettingsState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let picker = &state.startup_app_picker;
    let filtered = picker.filtered_indices();
    let active = picker.active.filter(|&i| i < filtered.len());
    let active_key = active.map(option_key);

    let content = if filtered.is_empty() {
        empty_state(look)
    } else {
        app_list(state, look, filtered, active)
    };

    let body = col()
        .key(POPOVER_KEY)
        .role("dialog")
        .label(PICKER_LABEL)
        .w(POPOVER_WIDTH)
        .focus_return(TOGGLE_KEY)
        .on_key(handle_key)
        .modal_tx(true, |s: &mut SettingsState, tx: &mut Tx| {
            s.startup_app_picker.close_open_popover(false, tx);
        })
        .modal_wheel_outside(true)
        .child(search_bar(look, &picker.query, active_key))
        .child(content);

    let mut surface = popover::raised(kit, body, kit.radius.md);
    if look.transparency.enabled {
        surface = surface
            .fill(look.transparency.overlay_color(look.bg_overlay))
            .border(
                1.0,
                look.transparency
                    .frosted_border(kit.alpha(c.std_border, 0.5)),
            );
    } else {
        surface = surface.fill(look.bg_overlay).border(1.0, c.border_base);
    }

    popover::anchored(kit, surface, TOGGLE_KEY, Placement::Bottom, look.space.xs)
}

fn search_bar(look: &KylverLook, edit: &TextEdit, active_key: Option<String>) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let divider = kit.alpha(c.std_border, c.std_border.a * 0.35);

    let mut field = text_input(edit, compact_font(look))
        .single_line()
        .key(SEARCH_KEY)
        .label("Search applications")
        .placeholder("Search applications", c.text_weak)
        .color(c.text_base)
        .caret(c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(|s: &mut SettingsState| &mut s.startup_app_picker.query)
        .on_input_change(on_query_changed)
        .on_input_key(handle_key);
    if let Some(key) = active_key {
        field = field.active_descendant(key);
    }

    let mut input_box = row()
        .h(32.0)
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(
            1.0,
            if edit.focused {
                c.border_focus
            } else {
                control_border(look)
            },
        )
        .child(look.icon_el(IconName::Search, 14.0, c.icon_muted))
        .child(field);

    if !edit.text.is_empty() {
        input_box = input_box.child(clear_search_button(look));
    }

    row()
        .w_full()
        .padding(look.space.sm)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], divider)
        .child(input_box)
}

fn clear_search_button(look: &KylverLook) -> El {
    let c = &look.kit.c;
    row()
        .key(CLEAR_KEY)
        .role("button")
        .label("Clear search")
        .size(20.0, 20.0)
        .center()
        .radius(look.round(4.0))
        .hover(c.hover)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .press_on_return()
        .on_press(|s: &mut SettingsState, tx: &mut Tx| {
            s.startup_app_picker.query.replace_text("");
            on_query_changed(s, tx);
            tx.focus(SEARCH_KEY, true);
        })
        .child(look.icon_el(IconName::Close, 12.0, c.icon_muted))
}

fn empty_state(look: &KylverLook) -> El {
    text("No applications match")
        .key(EMPTY_KEY)
        .font(row_desc_font(look))
        .color(look.kit.c.text_muted)
        .w_full()
        .px(look.space.lg)
        .py(look.space.lg)
        .wrap()
}

struct AppListData {
    look: KylverLook,
    items: Vec<DesktopApp>,
    active: Option<usize>,
}

fn app_list(
    state: &SettingsState,
    look: &KylverLook,
    filtered: Vec<usize>,
    active: Option<usize>,
) -> El {
    let picker = &state.startup_app_picker;
    let items: Vec<DesktopApp> = filtered
        .into_iter()
        .filter_map(|idx| picker.apps.get(idx).cloned())
        .collect();
    let count = items.len();
    let pad_y = look.space.xs;
    #[expect(
        clippy::cast_precision_loss,
        reason = "installed app count fits cleanly in f32 viewport height calculation"
    )]
    let viewport_h = (count as f32 * ROW_HEIGHT + pad_y * 2.0).min(LIST_MAX_HEIGHT);

    let data = Rc::new(AppListData {
        look: look.clone(),
        items,
        active,
    });
    let version = (
        picker.revision,
        picker.query.text.as_str(),
        active,
        look.name.as_str(),
    );

    let rows = col()
        .key(ROWS_KEY)
        .w_full()
        .min_w(0.0)
        .px(look.space.xs)
        .py(pad_y)
        .growth(GrowthSpec::default())
        .virtual_rows(
            count,
            ROW_HEIGHT,
            move |_: &SettingsState, i| option_key(i).into(),
            move |_: &SettingsState, i| build_option_row(&data, i),
        )
        .virtual_rows_version(version);

    col()
        .key(SCROLL_KEY)
        .role("listbox")
        .label(PICKER_LABEL)
        .w_full()
        .h(viewport_h)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .preserve_focus_on_press(true)
        .child(rows)
}

fn build_option_row(data: &AppListData, idx: usize) -> El {
    let look = &data.look;
    let kit = &look.kit;
    let c = &kit.c;
    let Some(app) = data.items.get(idx).cloned() else {
        return el().h(ROW_HEIGHT);
    };
    let is_active = data.active == Some(idx);
    let fill = if is_active {
        look.fill.highlight
    } else {
        Color::TRANSPARENT
    };
    let title = app.name.clone();
    let subtitle = if app.exec.trim().is_empty() {
        app.desktop_id.clone()
    } else {
        app.exec.clone()
    };

    let mut item = row()
        .w_full()
        .h(ROW_HEIGHT)
        .px(look.space.sm)
        .gap(8.0)
        .items_center()
        .radius(kit.radius.sm)
        .fill(fill)
        .hover(c.hover)
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .preserve_focus_on_press(true)
        .role("option")
        .label(title.clone())
        .focus_selected(is_active)
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            select_app(s, &app, tx.focus_visible() || tx.by_keys(), tx);
        })
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(title)
                        .font(body_font(look))
                        .color(c.text_base)
                        .truncate()
                        .a11y_hidden(),
                )
                .child(
                    text(subtitle)
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .truncate()
                        .a11y_hidden(),
                ),
        );

    if is_active {
        item = item.outline(1.0, -1.0, c.border_focus);
    }
    item
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;

    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_services::{AppBadge, ServicePaths};
    use kylver_shell_core::CpuPanelRuntime;
    use rune::Mods;

    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost, LiveSettingsHost};
    use crate::pages::startup::submit_startup_add_form;
    use crate::state::SettingsPage;
    use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

    fn make_app(idx: usize) -> DesktopApp {
        DesktopApp {
            id: format!("apps.app-{idx:03}"),
            desktop_id: format!("app-{idx:03}"),
            name: format!("App {idx:03}"),
            generic_name: format!("Utility {idx:03}"),
            comment: format!("Launches sample tool {idx:03}"),
            exec: format!("/usr/bin/sample-tool-{idx:03} --flag"),
            raw_exec: format!("/usr/bin/sample-tool-{idx:03} --flag"),
            icon_name: "application-x-executable".to_owned(),
            icon_path: None,
            keywords: vec![format!("kw{idx:03}")],
            categories: Vec::new(),
            terminal: false,
            prefers_non_default_gpu: false,
            startup_wm_class: None,
            badge: AppBadge::None,
            desktop_file: PathBuf::from(format!("/usr/share/applications/app-{idx:03}.desktop")),
        }
    }

    fn make_catalog(count: usize) -> Vec<DesktopApp> {
        (0..count).map(make_app).collect()
    }

    #[test]
    fn complete_catalog_beyond_60_is_searchable_and_selectable() {
        let host = Arc::new(InMemorySettingsHost::new());
        host.set_installed_apps(make_catalog(85));
        let mut state = SettingsState::new(host, SettingsPage::Startup);

        state.open_startup_add_form();
        assert_eq!(state.startup_app_picker.apps.len(), 85);
        assert_eq!(state.startup_app_picker.filtered_indices().len(), 85);

        for query in [
            "app 075",
            "app-075",
            "utility 075",
            "sample tool 075",
            "sample-tool-075",
            "kw075",
        ] {
            state.startup_app_picker.query.replace_text(query);
            let matches = state.startup_app_picker.filtered_indices();
            assert_eq!(matches, vec![75], "query `{query}` should match app 75");
        }

        let target = state.startup_app_picker.apps[75].clone();
        apply_installed_app_to_draft(&mut state, &target);
        assert_eq!(state.startup.draft_name, "App 075");
        assert_eq!(state.startup.draft_exec, "/usr/bin/sample-tool-075 --flag");
        assert!(submit_startup_add_form(&mut state));
        assert!(
            state
                .autostart_entries
                .iter()
                .any(|entry| entry.name == "App 075")
        );
    }

    #[test]
    fn reopening_form_refreshes_newly_added_apps() {
        let host = Arc::new(InMemorySettingsHost::new());
        host.set_installed_apps(make_catalog(65));
        let mut state = SettingsState::new(host.clone(), SettingsPage::Startup);

        state.open_startup_add_form();
        assert_eq!(state.startup_app_picker.apps.len(), 65);
        let first_rev = state.startup_app_picker.revision;

        let mut updated = make_catalog(65);
        updated.push(DesktopApp {
            id: "apps.late-install".to_owned(),
            desktop_id: "late-install".to_owned(),
            name: "Late Install".to_owned(),
            generic_name: "Added later".to_owned(),
            comment: "Installed while settings remained open".to_owned(),
            exec: "/usr/bin/late-install".to_owned(),
            raw_exec: "/usr/bin/late-install".to_owned(),
            icon_name: "late-install".to_owned(),
            icon_path: None,
            keywords: Vec::new(),
            categories: Vec::new(),
            terminal: false,
            prefers_non_default_gpu: false,
            startup_wm_class: None,
            badge: AppBadge::None,
            desktop_file: PathBuf::from("/usr/share/applications/late-install.desktop"),
        });
        host.set_installed_apps(updated);

        state.cancel_startup_add_form();
        state.open_startup_add_form();
        assert_eq!(state.startup_app_picker.apps.len(), 66);
        assert!(state.startup_app_picker.revision > first_rev);

        state.startup_app_picker.query.replace_text("late install");
        let matches = state.startup_app_picker.filtered_indices();
        assert_eq!(matches.len(), 1);
        assert_eq!(
            state.startup_app_picker.apps[matches[0]].name,
            "Late Install"
        );
    }

    #[test]
    fn live_host_refreshes_desktop_files_beyond_60_on_reopen() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = ServicePaths::in_dir(tmp.path());
        let apps_dir = paths.app_dirs[0].clone();
        fs::create_dir_all(&apps_dir).expect("create apps dir");

        for idx in 0..65 {
            let contents = format!(
                "[Desktop Entry]\nType=Application\nName=Disk App {idx:03}\nExec=disk-app-{idx:03}\n"
            );
            fs::write(
                apps_dir.join(format!("disk-app-{idx:03}.desktop")),
                contents,
            )
            .expect("write desktop file");
        }

        let host: Arc<dyn KylverSettingsHost> = Arc::new(LiveSettingsHost::with_service_paths(
            paths,
            None,
            tmp.path().join("kylver.sock"),
            None,
        ));
        let mut state = SettingsState::new(host, SettingsPage::Startup);

        state.open_startup_add_form();
        assert_eq!(state.startup_app_picker.apps.len(), 65);
        assert!(
            state
                .startup_app_picker
                .apps
                .iter()
                .any(|app| app.name == "Disk App 064")
        );

        fs::write(
            apps_dir.join("zebra-new.desktop"),
            "[Desktop Entry]\nType=Application\nName=Zebra New\nExec=zebra-new --tray\n",
        )
        .expect("write new desktop file");

        state.cancel_startup_add_form();
        state.open_startup_add_form();
        assert_eq!(state.startup_app_picker.apps.len(), 66);
        state.startup_app_picker.query.replace_text("zebra new");
        let matches = state.startup_app_picker.filtered_indices();
        assert_eq!(matches.len(), 1);
        assert_eq!(
            state.startup_app_picker.apps[matches[0]].exec,
            "zebra-new --tray"
        );
    }

    #[test]
    fn headless_picker_popover_filters_activates_and_dismisses_on_escape() {
        let host = Arc::new(InMemorySettingsHost::new());
        host.set_installed_apps(make_catalog(80));
        let state = SettingsState::new(host, SettingsPage::Startup);
        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create runtime");

        let _ = rt.update_state(|s, tx| {
            s.open_startup_add_form();
            open_popover(s, tx);
            true
        });
        let commit = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step open picker")
            .expect("picker frame");
        assert!(commit.instance_count > 10);
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);

        let _ = rt.update_state(|s, tx| {
            s.startup_app_picker.query.replace_text("075");
            on_query_changed(s, tx);
            let ev = KeyEvent {
                key: Key::Enter,
                mods: Mods::default(),
            };
            handle_key(s, &ev, tx)
        });
        assert!(!rt.inspect_state(|s| s.startup_app_picker.is_open()));
        assert_eq!(
            rt.inspect_state(|s| s.startup.draft_name.clone()),
            "App 075"
        );
        assert_eq!(
            rt.inspect_state(|s| s.startup.draft_exec.clone()),
            "/usr/bin/sample-tool-075 --flag"
        );

        let _ = rt.update_state(|s, tx| {
            open_popover(s, tx);
            let esc = KeyEvent {
                key: Key::Escape,
                mods: Mods::default(),
            };
            s.handle_key(&esc, tx)
        });
        assert!(!rt.inspect_state(|s| s.startup_app_picker.is_open()));
        assert!(rt.inspect_state(|s| s.startup.add_open));

        let _ = rt.update_state(|s, tx| {
            let esc = KeyEvent {
                key: Key::Escape,
                mods: Mods::default(),
            };
            s.handle_key(&esc, tx)
        });
        assert!(!rt.inspect_state(|s| s.startup.add_open));
    }

    #[test]
    fn open_popover_stays_closed_when_refreshed_catalog_becomes_empty() {
        let host = Arc::new(InMemorySettingsHost::new());
        host.set_installed_apps(make_catalog(2));
        let state = SettingsState::new(host.clone(), SettingsPage::Startup);
        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create runtime");

        let _ = rt.update_state(|s, _| {
            s.open_startup_add_form();
            true
        });
        assert_eq!(rt.inspect_state(|s| s.startup_app_picker.apps.len()), 2);

        host.set_installed_apps(Vec::new());
        let _ = rt.update_state(|s, tx| {
            open_popover(s, tx);
            true
        });
        assert!(rt.inspect_state(|s| s.startup_app_picker.apps.is_empty()));
        assert!(!rt.inspect_state(|s| s.startup_app_picker.is_open()));
        assert!(rt.inspect_state(|s| s.startup.add_open));

        let _ = rt.update_state(|s, tx| {
            let esc = KeyEvent {
                key: Key::Escape,
                mods: Mods::default(),
            };
            s.handle_key(&esc, tx)
        });
        assert!(!rt.inspect_state(|s| s.startup.add_open));
    }
}
