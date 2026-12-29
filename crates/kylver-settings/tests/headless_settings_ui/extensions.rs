// SPDX-License-Identifier: MIT

use super::*;
use kylver_luau::{SettingFieldKind, SettingFieldSchema};
use kylver_settings::{ExtensionHealth, ExtensionSettingsDescriptor};

#[test]
fn extensions_page_scripts_toggles_traceback_schema_mutations_and_editor_handoff() {
    let (host, mut rt) = open_page(SettingsPage::Extensions);

    edit_layout_and_decoration(&mut rt, &host);
    reload_clock_and_expand_traceback(&mut rt, &host);
    edit_clock_settings(&mut rt, &host);

    // Render with expanded traceback and schema controls together.
    let commit = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("step_frame on Extensions")
        .expect("Extensions frame commit");
    assert!(commit.instance_count > 20);
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
}

fn edit_layout_and_decoration(rt: &mut Panel, host: &InMemorySettingsHost) {
    let _ = rt.update_state(|state, _| {
        state.set_layout("kylver.dwindle");
        state.set_decoration("kylver.minimal");
        state.reload_decorations();
        let layout_target = state
            .luau_configs
            .iter()
            .find(|c| c.id == "kylver.dwindle")
            .expect("dwindle layout config")
            .target
            .clone();
        state.open_in_editor(&layout_target);
        let deco_target = state
            .decorations
            .iter()
            .find(|d| d.id == "kylver.minimal")
            .expect("minimal decoration")
            .editor_target
            .clone();
        state.open_in_editor(&deco_target);
        true
    });
    rt.inspect_state(|s| {
        assert_eq!(s.diagnostics.active_layout, "kylver.dwindle");
        assert_eq!(s.diagnostics.active_decoration, "kylver.minimal");
    });
    assert_eq!(host.decoration_reloads(), 1);
    assert_eq!(host.recorded_editor_opens().len(), 2);
}

fn extension<'a>(state: &'a SettingsState, id: &str) -> &'a ExtensionSettingsDescriptor {
    state
        .extensions
        .iter()
        .find(|e| e.id == id)
        .unwrap_or_else(|| panic!("missing extension {id}"))
}

fn reload_clock_and_expand_traceback(rt: &mut Panel, host: &InMemorySettingsHost) {
    let _ = rt.update_state(|state, _| {
        state.set_extension_enabled("kylver.perf", false);
        state.reload_extension("kylver.clock");
        state.toggle_extension_traceback("kylver.broken");
        state.select_extension("kylver.clock");
        true
    });
    rt.inspect_state(|s| {
        let perf = extension(s, "kylver.perf");
        assert!(!perf.enabled);
        assert_eq!(perf.health, ExtensionHealth::Disabled);
    });
    assert_eq!(host.reloaded_extensions(), vec!["kylver.clock"]);
    assert!(rt.inspect_state(|s| s.expanded_tracebacks.contains("kylver.broken")));
}

fn edit_clock_settings(rt: &mut Panel, host: &InMemorySettingsHost) {
    let _ = rt.update_state(|state, _| {
        state.update_extension_setting("kylver.clock", "show_seconds", json!(true));
        state.update_extension_setting("kylver.clock", "refresh_interval", json!(15));
        state.update_extension_setting("kylver.clock", "scale", json!(1.5));
        state.update_extension_setting("kylver.clock", "format", json!("12h"));
        state.update_extension_setting("kylver.clock", "timezone", json!("Asia/Tokyo"));
        state.update_extension_setting("kylver.clock", "custom_prefix", json!("LOC "));
        state.add_extension_string_list_item("kylver.clock", "world_clocks", "Berlin");
        state.remove_extension_string_list_item("kylver.clock", "world_clocks", 1);
        let target =
            pages::extensions::extension_editor_target(state, extension(state, "kylver.clock"));
        state.open_in_editor(&target);
        true
    });

    rt.inspect_state(|s| {
        let clock = extension(s, "kylver.clock");
        assert_eq!(clock.values["show_seconds"], json!(true));
        assert_eq!(clock.values["refresh_interval"], json!(15));
        assert_eq!(clock.values["scale"], json!(1.5));
        assert_clock_format(clock);
        assert_eq!(clock.values["world_clocks"], json!(["UTC", "Berlin"]));
    });
    assert!(matches!(
        host.recorded_editor_opens().last(),
        Some(EditorTarget::BundledPlugin { entry_file, .. }) if entry_file == "init.luau"
    ));
}

fn assert_clock_format(clock: &ExtensionSettingsDescriptor) {
    assert_eq!(clock.values["format"], json!("12h"));
    assert_eq!(clock.values["timezone"], json!("Asia/Tokyo"));
    assert_eq!(clock.values["custom_prefix"], json!("LOC "));
}

#[test]
fn extensions_pathological_numeric_schema_bounds_render_without_panicking() {
    let (_host, mut rt) = open_page(SettingsPage::Extensions);

    let _ = rt.update_state(|state, _| {
        state.extensions.push(pathological_extension());
        state.select_extension("test.pathological");
        true
    });

    let commit = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("step_frame must not panic on pathological bounds")
        .expect("frame commit");
    assert!(commit.instance_count > 10);
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
}

fn numeric_field(key: &str, label: &str, kind: SettingFieldKind) -> SettingFieldSchema {
    SettingFieldSchema {
        key: key.to_owned(),
        label: label.to_owned(),
        description: None,
        section: None,
        kind,
    }
}

fn pathological_extension() -> ExtensionSettingsDescriptor {
    ExtensionSettingsDescriptor {
        id: "test.pathological".to_owned(),
        name: "Pathological Bounds".to_owned(),
        version: "0.1.0".to_owned(),
        description: "Tests defensive numeric schema bounds".to_owned(),
        enabled: true,
        is_bar_widget: false,
        core: false,
        health: ExtensionHealth::Active,
        settings_schema: pathological_bounds(),
        values: json!({
            "inverted_int": 50,
            "high_min_int": 25_000,
            "low_max_int": -25_000,
            "nan_float": 1.0,
            "inverted_float": 25.0,
        }),
        bundled_dir: None,
        user_dir: None,
        entry_file: "init.luau".to_owned(),
    }
}

fn pathological_bounds() -> Vec<SettingFieldSchema> {
    let int = |min, max, step| SettingFieldKind::Int {
        min,
        max,
        step,
        unit: None,
    };
    let float = |min, max, step| SettingFieldKind::Float {
        min: Some(min),
        max: Some(max),
        step: Some(step),
        unit: None,
    };
    vec![
        numeric_field(
            "inverted_int",
            "Inverted Int",
            int(Some(100), Some(10), Some(0)),
        ),
        numeric_field(
            "high_min_int",
            "High Min Int",
            int(Some(20_000), None, Some(-5)),
        ),
        numeric_field("low_max_int", "Low Max Int", int(None, Some(-20_000), None)),
        numeric_field(
            "nan_float",
            "NaN Float",
            float(f64::NAN, f64::INFINITY, 0.0),
        ),
        numeric_field("inverted_float", "Inverted Float", float(50.0, 10.0, -1.0)),
    ]
}

fn unmark_core(host: &InMemorySettingsHost, state: &mut SettingsState, ids: &[&str]) {
    for &id in ids {
        host.set_extension_core(id, false);
    }
    for ext in &mut state.extensions {
        if ids.contains(&ext.id.as_str()) {
            ext.core = false;
        }
    }
}

#[test]
fn extension_drawer_toggles_in_place_and_leaves_row_actions_independent() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Extensions, (SETTINGS_WIDTH, 1500.0));
    let _ = rt.update_state(|s, _| {
        unmark_core(
            &host,
            s,
            &["kylver.clock", "kylver.workspaces", "kylver.indicators"],
        );
        true
    });
    step_expect_frame(&mut rt, "collapsed extensions");
    let clock = "extensions-select-kylver.clock";
    let seconds = "settings-switch-ext-kylver.clock-show_seconds";
    let workspaces = "extensions-select-kylver.workspaces";
    let editor = "extensions-empty-schema-open-kylver.workspaces";
    assert!(rt.runtime().find(editor).is_none());
    assert!(rt.runtime().find(seconds).is_none());

    click_control(&mut rt, workspaces, "open extension with no schema");
    assert!(rt.runtime().find(editor).is_some());
    click_control(
        &mut rt,
        "extensions-reload-kylver.clock",
        "reload a sibling",
    );
    assert_eq!(host.reloaded_extensions(), ["kylver.clock"]);
    assert!(rt.runtime().find(editor).is_some());
    click_control(&mut rt, clock, "switch drawers");
    assert!(rt.runtime().find(editor).is_none());
    settle_drawer(&mut rt);
    assert_inline(&rt, [clock, seconds, "extensions-select-kylver.indicators"]);

    click_control(&mut rt, seconds, "edit the clock in place");
    rt.inspect_state(|s| assert_eq!(extension(s, "kylver.clock").values["show_seconds"], true));
    assert!(rt.runtime().find(seconds).is_some());
    click_control(&mut rt, clock, "collapse clock");
    assert!(rt.runtime().find(seconds).is_none());

    for (key, open) in [(Key::Enter, true), (Key::Text(" ".into()), false)] {
        let _ = rt.key_event(KeyEvent::from(key), true, false);
        step_expect_frame(&mut rt, "keyboard drawer toggle");
        assert_eq!(rt.runtime().find(seconds).is_some(), open);
    }
    click_control(&mut rt, "extensions-toggle-kylver.clock", "disable clock");
    assert!(!rt.inspect_state(|s| extension(s, "kylver.clock").enabled));
    assert!(rt.runtime().find(seconds).is_none());
}

fn extensions_page_view(state: &SettingsState, _cx: &mut rune::Cx<SettingsState>) -> rune::El {
    let mut menu_layer = Vec::new();
    let content = pages::extensions::build(state, &mut menu_layer);
    rune::col()
        .w_full()
        .h_full()
        .children(content)
        .children(menu_layer)
}

#[test]
fn extension_drawer_respects_search_collapse_until_the_query_changes() {
    let (host, mut state_rt) = open_page_at_size(SettingsPage::Extensions, (MIN_WIDTH, MIN_HEIGHT));
    let state = state_rt.inspect_state(|s| {
        let mut copy = SettingsState::new(Arc::clone(&s.host), SettingsPage::Extensions);
        unmark_core(&host, &mut copy, &["kylver.clock", "kylver.workspaces"]);
        copy.select_extension("kylver.workspaces");
        copy.search_query.replace_text("world clocks");
        copy
    });
    let mut rt = CpuPanelRuntime::new(
        kylver_settings::APP_ID,
        state,
        extensions_page_view,
        (MIN_WIDTH, MIN_HEIGHT),
        1.0,
    )
    .expect("create extensions page runtime");
    step_expect_frame(&mut rt, "field-only search");
    let field = "settings-row-ext-kylver.clock-world_clocks";
    assert!(rt.runtime().find(field).is_some());
    assert!(
        rt.runtime()
            .find("extensions-select-kylver.workspaces")
            .is_none()
    );
    rt.inspect_state(|s| {
        assert!(s.page_matches_search(SettingsPage::Extensions));
        assert_eq!(pages::extensions::build(s, &mut Vec::new()).len(), 2);
    });
    click_control(
        &mut rt,
        "extensions-select-kylver.clock",
        "close search result",
    );
    assert!(rt.runtime().find(field).is_none());
    let _ = rt.update_state(|s, _| {
        s.refresh_from_host();
        true
    });
    step_expect_frame(&mut rt, "refresh collapsed search");
    assert!(rt.runtime().find(field).is_none());
    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("show_seconds");
        true
    });
    step_expect_frame(&mut rt, "changed search");
    assert!(
        rt.runtime()
            .find("settings-switch-ext-kylver.clock-show_seconds")
            .is_some()
    );
    assert!(rt.runtime().find(field).is_none());
}

#[test]
fn bar_gear_opens_and_focuses_the_widget_drawer() {
    let (_host, mut rt) = open_page(SettingsPage::Bar);
    let _ = rt.update_state(|s, _| {
        s.select_extension("kylver.clock");
        s.search_query.replace_text("kylver.media");
        true
    });
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::Bar)));
    let _ = rt.update_state(|s, _| {
        s.search_query.clear();
        let _ = s.select_bar_widget("kylver.media");
        true
    });
    step_expect_frame(&mut rt, "selected bar widget");
    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-page-scroll", "bar-selected-settings");
        true
    });
    step_expect_frame(&mut rt, "scroll bar gear into view");
    click_control(&mut rt, "bar-selected-settings", "Bar gear jump");
    settle_drawer(&mut rt);
    assert!(
        rt.runtime()
            .elements()
            .iter()
            .any(|e| { e.focused && e.key.as_deref() == Some("extensions-select-kylver.media") })
    );
    assert!(
        rt.runtime()
            .find("extensions-select-kylver.clock")
            .is_none()
    );
    assert!(
        rt.runtime()
            .find("extensions-toggle-kylver.media")
            .is_none()
    );
    assert!(
        rt.runtime()
            .find("extensions-drawer-kylver.media")
            .is_some()
    );
    assert!(
        rt.runtime()
            .find("extensions-drawer-kylver.clock")
            .is_none()
    );
}

#[test]
fn switching_past_a_tall_drawer_keeps_the_new_header_visible() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Extensions, (MIN_WIDTH, MIN_HEIGHT));
    let _ = rt.update_state(|s, _| {
        unmark_core(&host, s, &["kylver.clock", "kylver.indicators"]);
        true
    });
    step_expect_frame(&mut rt, "compact plugin list");
    let clock = "extensions-select-kylver.clock";
    let next = "extensions-select-kylver.indicators";
    for key in [clock, next] {
        let _ = rt.update_state(|_, tx| {
            tx.scroll_center_in_instant("settings-page-scroll", key);
            true
        });
        step_expect_frame(&mut rt, "scroll to plugin header");
        click_control(&mut rt, key, "open compact plugin drawer");
        settle_drawer(&mut rt);

        let elements = rt.runtime().elements();
        let header = elements
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .expect("header");
        assert!(header.focused);
        assert_eq!(header.expanded, Some(true));
        let viewport = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("settings-page-scroll"))
            .expect("page viewport");
        let [_, y, _, height] = header.rect;
        let [_, top, _, shown] = viewport.rect;
        assert!(
            y >= top - 1.0 && y + height < top + shown - 30.0,
            "{key}: header {:?}, viewport {:?}",
            header.rect,
            viewport.rect
        );
    }
}

#[test]
fn compact_drawer_keeps_the_last_world_clock_removable() {
    for last in ["Europe/Amsterdam", &"x".repeat(120)] {
        remove_last_world_clock(last);
    }
}

fn remove_last_world_clock(last: &str) {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Extensions, (MIN_WIDTH, MIN_HEIGHT));
    let _ = rt.update_state(|s, _| {
        s.select_extension("kylver.clock");
        s.update_extension_setting(
            "kylver.clock",
            "world_clocks",
            json!(["UTC", "America/New_York", "Asia/Tokyo", last]),
        );
        true
    });
    step_expect_frame(&mut rt, "compact world clocks");
    let remove = "settings-strlist-ext-kylver.clock-world_clocks-rm-3";
    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-page-scroll", remove);
        true
    });
    step_expect_frame(&mut rt, "scroll world clock remove into view");
    click_control(&mut rt, remove, "remove final world clock");
    rt.inspect_state(|s| {
        assert_eq!(
            extension(s, "kylver.clock").values["world_clocks"],
            json!(["UTC", "America/New_York", "Asia/Tokyo"])
        );
    });
}

fn layout_element(rt: &Panel, key: &str) -> rune::ElementInfo {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element `{key}`"))
}

fn layout_switch_toggled(rt: &Panel, label: &str) -> Option<rune::rune_a11y::Toggled> {
    let tree = rt.runtime().accessibility_tree();
    tree.nodes
        .iter()
        .map(|(_, node)| node)
        .find(|node| node.role() == rune::rune_a11y::Role::Switch && node.label() == Some(label))
        .unwrap_or_else(|| panic!("missing switch a11y node `{label}`"))
        .toggled()
}

fn assert_no_legacy_layout_controls(rt: &Panel) {
    let els = rt.runtime().elements();
    assert!(els.iter().any(|e| e.key.as_deref() == Some("layouts-card")));
    assert!(
        els.iter()
            .any(|e| e.key.as_deref() == Some("layouts-reload-button"))
    );
    assert!(
        !els.iter()
            .any(|e| e.key.as_deref() == Some("workspace-layouts-card"))
    );
    assert!(
        !els.iter()
            .any(|e| e.key.as_deref() == Some("workspace-layouts-heading"))
    );
    assert!(!els.iter().any(|e| {
        e.key
            .as_deref()
            .is_some_and(|k| k.starts_with("layouts-use-"))
    }));
    assert!(!els.iter().any(|e| {
        e.key
            .as_deref()
            .is_some_and(|k| k.starts_with("settings-choice-workspace-layout-"))
    }));
}

fn assert_scroll_stays_disabled_after_reopen(host: &Arc<InMemorySettingsHost>) {
    let host_dyn: Arc<dyn KylverSettingsHost> = host.clone();
    let reopened = SettingsState::new(host_dyn, SettingsPage::Extensions);
    assert!(
        reopened
            .layouts
            .iter()
            .find(|l| l.id == "kylver.scroll")
            .is_some_and(|l| !l.enabled)
    );
    let mut reopened_rt = CpuPanelRuntime::new(
        "org.kylver.Settings.test",
        reopened,
        view,
        (1440.0, 900.0),
        1.0,
    )
    .expect("reopen settings");
    step_expect_frame(&mut reopened_rt, "reopened extensions layouts");
    let scroll_after = layout_element(&reopened_rt, "layouts-toggle-kylver.scroll");
    assert_eq!(scroll_after.label.as_deref(), Some("Enable Scroll"));
    assert_eq!(
        layout_switch_toggled(&reopened_rt, "Enable Scroll"),
        Some(rune::rune_a11y::Toggled::False)
    );
    assert_eq!(
        layout_element(&reopened_rt, "layouts-enabled-count")
            .text
            .as_deref(),
        Some("3 of 4 enabled")
    );
    assert!(reopened_rt.inspect_state(|s| {
        s.layouts
            .iter()
            .find(|l| l.id == "kylver.scroll")
            .is_some_and(|l| !l.defaults.is_empty())
    }));
}

#[test]
fn layout_cards_replace_use_buttons_and_workspace_list_with_enable_switches() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Extensions, (1440.0, 900.0));
    step_expect_frame(&mut rt, "extensions layouts initial");

    assert_no_legacy_layout_controls(&rt);
    assert_eq!(
        layout_element(&rt, "layouts-enabled-count").text.as_deref(),
        Some("4 of 4 enabled")
    );
    let scroll_switch = layout_element(&rt, "layouts-toggle-kylver.scroll");
    assert_eq!(scroll_switch.role, "switch");
    assert_eq!(scroll_switch.label.as_deref(), Some("Enable Scroll"));
    assert_eq!(
        layout_switch_toggled(&rt, "Enable Scroll"),
        Some(rune::rune_a11y::Toggled::True)
    );

    click_control(
        &mut rt,
        "layouts-toggle-kylver.scroll",
        "disable Scroll layout",
    );
    click_control(&mut rt, "layouts-reload-button", "reload layouts");
    assert_eq!(host.layout_reloads(), 1);
    assert!(host.workspace_layouts().is_disabled("kylver.scroll"));

    assert_scroll_stays_disabled_after_reopen(&host);
}

#[test]
fn layout_keyboard_expand_is_independent_of_switch_and_orders_options_above_files() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Extensions, (1440.0, 900.0));
    step_expect_frame(&mut rt, "extensions keyboard initial");

    let _ = rt.update_state(|_, tx| {
        tx.focus("layouts-select-kylver.master", true);
        true
    });
    step_expect_frame(&mut rt, "focus master trigger");
    let _ = rt.key_event(KeyEvent::from(Key::Enter), true, false);
    settle_drawer(&mut rt);

    assert_eq!(
        layout_element(&rt, "layouts-select-kylver.master").expanded,
        Some(true)
    );
    assert_eq!(
        layout_switch_toggled(&rt, "Enable Master Stack"),
        Some(rune::rune_a11y::Toggled::True)
    );
    let options_y = layout_element(&rt, "layouts-options-kylver.master").rect[1];
    let files_y = layout_element(&rt, "layouts-files-kylver.master").rect[1];
    assert!(
        options_y < files_y,
        "layout options ({options_y}) must appear above Layout files ({files_y})"
    );
    assert!(
        rt.runtime()
            .find("layouts-drawer-edit-script-kylver.master")
            .is_some()
    );
    assert!(
        rt.runtime()
            .find("layouts-drawer-edit-manifest-kylver.master")
            .is_some()
    );

    let _ = rt.update_state(|s, _| {
        s.select_layout_plugin("kylver.dwindle");
        true
    });
    settle_drawer(&mut rt);
    assert!(
        rt.runtime()
            .find("layouts-options-kylver.dwindle")
            .is_none()
    );
    assert!(rt.runtime().find("layouts-files-kylver.dwindle").is_some());
}

fn assert_layout_card_alignment(rt: &CpuPanelRuntime<SettingsState>, card: [f32; 4], ctx: &str) {
    let divider = layout_element(rt, "layouts-drawer-divider-kylver.master").rect;
    let heading_title = layout_element(rt, "layouts-heading-title").rect;
    let enabled_count = layout_element(rt, "layouts-enabled-count").rect;
    let option_title = layout_element(
        rt,
        "settings-row-title-layout-kylver.master-min_master_ratio",
    )
    .rect;
    let enable_row = layout_element(rt, "layouts-enable-kylver.master").rect;
    let trigger = layout_element(rt, "layouts-select-kylver.master").rect;
    let thumb_left = card[0] + 1.0 + 44.0;
    assert!(
        (divider[0] - thumb_left).abs() <= 1.0,
        "{ctx}: drawer divider x ({}) should align with thumbnail left edge ({thumb_left})",
        divider[0]
    );
    assert!(
        (option_title[0] - thumb_left).abs() <= 1.0,
        "{ctx}: schema option title x ({}) should align with Layout files ({thumb_left})",
        option_title[0]
    );
    let title_center_y = heading_title[1] + heading_title[3] * 0.5;
    let count_center_y = enabled_count[1] + enabled_count[3] * 0.5;
    assert!(
        (title_center_y - count_center_y).abs() <= 1.5,
        "{ctx}: count center y ({count_center_y}) should align with heading center y ({title_center_y})"
    );
    if enable_row[1] >= trigger[1] + trigger[3] - 1.0 {
        let status = layout_element(rt, "layouts-status-kylver.master").rect;
        assert!(
            (status[0] - thumb_left).abs() <= 1.0,
            "{ctx}: wrapped status label x ({}) should align with thumbnail left edge ({thumb_left})",
            status[0]
        );
    }
}

#[test]
fn layout_cards_fit_desktop_and_compact_widths_in_rounded_and_square_modes() {
    for (w, h, roundness, ctx) in [
        (1440.0, 900.0, 1.0, "layouts 1440x900 rounded"),
        (1440.0, 900.0, 0.0, "layouts 1440x900 square"),
        (760.0, 640.0, 1.0, "layouts 760x640 compact"),
        (620.0, 560.0, 0.0, "layouts 620x560 narrow square"),
    ] {
        let (_host, mut rt) = open_page_at_size(SettingsPage::Extensions, (w, h));
        let _ = rt.update_state(|s, _| {
            s.select_layout_plugin("kylver.master");
            s.set_layout_enabled("kylver.scroll", false);
            s.look.roundness = roundness;
            true
        });
        settle_drawer(&mut rt);
        step_expect_frame(&mut rt, ctx);

        let card = layout_element(&rt, "layouts-row-kylver.master").rect;
        let toggle = layout_element(&rt, "layouts-toggle-kylver.master").rect;
        let scroll_toggle = layout_element(&rt, "layouts-toggle-kylver.scroll").rect;
        let files = layout_element(&rt, "layouts-files-kylver.master").rect;
        assert!(
            toggle[0] + toggle[2] <= card[0] + card[2] + 0.5,
            "{ctx}: toggle ({toggle:?}) overflows card ({card:?})"
        );
        assert!(
            files[0] + files[2] <= card[0] + card[2] + 0.5,
            "{ctx}: files ({files:?}) overflows card ({card:?})"
        );
        assert_layout_card_alignment(&rt, card, ctx);
        if roundness == 0.0 {
            assert_eq!(layout_element(&rt, "layouts-row-kylver.master").radius, 0.0);
            assert_eq!(
                layout_element(&rt, "layouts-toggle-kylver.master").radius,
                0.0
            );
        } else {
            assert!(layout_element(&rt, "layouts-row-kylver.master").radius > 0.0);
            assert!(layout_element(&rt, "layouts-toggle-kylver.master").radius > 0.0);
        }
        assert_eq!(scroll_toggle.len(), 4);
        assert!(rt.runtime().find("layouts-reload-button").is_some());
    }
}

#[test]
fn layout_empty_state_keeps_reload_button_visible() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Extensions, (SETTINGS_WIDTH, 1600.0));
    let _ = rt.update_state(|s, _| {
        s.layouts.clear();
        true
    });
    step_expect_frame(&mut rt, "extensions layouts empty state");

    let els = rt.runtime().elements();
    assert!(
        els.iter()
            .any(|e| e.key.as_deref() == Some("layouts-empty-state"))
    );
    assert!(
        els.iter()
            .any(|e| e.key.as_deref() == Some("layouts-reload-button"))
    );
    click_control(
        &mut rt,
        "layouts-reload-button",
        "empty state reload layouts button",
    );
    assert_eq!(host.layout_reloads(), 1);
}

#[test]
fn extension_error_search_excludes_healthy_entries_and_filters_configured() {
    let (_host, mut state_rt) = open_page(SettingsPage::Extensions);
    let state = state_rt.inspect_state(|s| {
        let mut copy = SettingsState::new(Arc::clone(&s.host), SettingsPage::Extensions);
        copy.search_query.replace_text("error");
        copy
    });
    let mut rt = CpuPanelRuntime::new(
        kylver_settings::APP_ID,
        state,
        extensions_page_view,
        (SETTINGS_WIDTH, SETTINGS_HEIGHT),
        1.0,
    )
    .expect("create extensions page runtime");
    step_expect_frame(&mut rt, "extensions filtered by error");

    assert!(rt.runtime().find("extensions-row-kylver.broken").is_some());
    assert!(rt.runtime().find("extensions-row-kylver.clock").is_none());
    assert!(rt.runtime().find("extensions-row-kylver.media").is_none());

    let _ = rt.update_state(|s, _| {
        for ext in &mut s.extensions {
            if ext.health == ExtensionHealth::Active {
                ext.health = ExtensionHealth::Configured;
            }
        }
        s.search_query.replace_text("configured");
        true
    });
    step_expect_frame(&mut rt, "extensions filtered by configured");
    assert!(rt.runtime().find("extensions-row-kylver.osd").is_some());
    assert!(rt.runtime().find("extensions-row-kylver.clock").is_none());
    assert!(rt.runtime().find("extensions-row-kylver.broken").is_none());
}

#[test]
fn core_extensions_are_hidden_from_list_and_search_while_bar_stays_configurable() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Extensions, (SETTINGS_WIDTH, 1500.0));
    step_expect_frame(&mut rt, "extensions hides core by default");

    assert!(rt.runtime().find("extensions-row-kylver.osd").is_some());
    assert!(rt.runtime().find("extensions-row-kylver.broken").is_some());
    for core_id in [
        "kylver.workspaces",
        "kylver.media",
        "kylver.clock",
        "kylver.indicators",
        "kylver.stay-awake",
        "kylver.tray",
        "kylver.keyboard-layout",
        "kylver.bluetooth",
        "kylver.audio",
        "kylver.network",
        "kylver.notifications",
        "kylver.power",
        "kylver.perf",
    ] {
        assert!(
            rt.runtime()
                .find(&format!("extensions-row-{core_id}"))
                .is_none(),
            "core extension `{core_id}` must stay hidden from Installed Shell Extensions"
        );
    }

    rt.inspect_state(|s| {
        let query = kylver_settings::search::SearchQuery::parse("clock");
        let hits = pages::extensions::search_hits(s, &query);
        assert!(
            hits.iter()
                .all(|h| h.extension_id.as_deref() != Some("kylver.clock")),
            "core extension must not appear in Extensions search hits: {hits:?}"
        );
        assert!(!pages::extensions::matches_query(s, &query));
        assert!(
            pages::bar::matches_search(s, "kylver.clock"),
            "core bar widget must stay discoverable through Bar settings"
        );
    });

    let _ = rt.update_state(|s, _| {
        s.extensions.retain(|ext| ext.core);
        true
    });
    step_expect_frame(&mut rt, "extensions empty state with only core");
    assert!(rt.runtime().find("extensions-empty-state").is_some());
}
