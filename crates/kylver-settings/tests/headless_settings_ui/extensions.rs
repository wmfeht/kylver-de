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
