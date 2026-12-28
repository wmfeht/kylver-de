// SPDX-License-Identifier: MIT

use super::*;
use kylver_kit::panel_ui::has_accessible_text;
use rune::rune_json::Value;

#[derive(Default)]
struct Audit {
    buttons: HashSet<String>,
    sliders: HashSet<String>,
    violations: Vec<String>,
}

impl Audit {
    fn inspect(&mut self, scene: &str, node: &Value) {
        let actions = node["actions"].as_array().map_or(&[][..], |a| a);
        let supports = |action: &str| actions.iter().any(|v| v.as_str() == Some(action));
        let key = node["key"].as_str().unwrap_or_default();
        let name = node["name"].as_str().unwrap_or_default();
        if node["role"].as_str() == Some("button") && supports("click") {
            self.buttons.insert(key.to_owned());
            if !has_accessible_text(name) {
                self.violations
                    .push(format!("{scene}: {key} has name {name:?}"));
            }
        }
        if node["role"].as_str() == Some("slider") {
            self.sliders.insert(key.to_owned());
            for action in ["increment", "decrement", "set-value"] {
                if !supports(action) {
                    self.violations
                        .push(format!("{scene}: {key} lacks {action}"));
                }
            }
        }
        if let Some(children) = node["children"].as_array() {
            for child in children {
                self.inspect(scene, child);
            }
        }
    }
}

fn scene_harness() -> HeadlessHarness {
    HeadlessHarness::new(HarnessConfig {
        viewport_size: (1440.0, 900.0),
        embedded_fonts: true,
        extensions_dir: Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")),
        ..HarnessConfig::default()
    })
    .expect("scene harness")
}

#[test]
fn scenes_name_clickable_buttons_and_expose_slider_actions() {
    assert!(SCENES.len() >= 26);
    let mut audit = Audit::default();
    for &(scene, _) in SCENES {
        let mut harness = scene_harness();
        harness.set_scene(scene);
        audit.inspect(scene, &harness.runtime.accessibility_json());
    }
    assert!(audit.violations.is_empty(), "{:?}", audit.violations);
    assert!(audit.buttons.len() >= 190, "{:?}", audit.buttons);
    for (panel, minimum) in [("audio", 4), ("monitor", 3), ("media", 1)] {
        let prefix = format!("luau:kylver.{panel}:");
        let count = audit
            .sliders
            .iter()
            .filter(|key| key.starts_with(&prefix))
            .count();
        assert!(count >= minimum, "{panel}: {:?}", audit.sliders);
    }
}

#[test]
fn audio_button_announces_the_next_action_after_pointer_click() {
    let mut harness = scene_harness();
    harness.set_scene("panel-audio");
    let key = "luau:kylver.audio:audio_hero_mute_btn";
    for name in ["Mute default output", "Unmute default output"] {
        let tree = harness.runtime.accessibility_tree();
        let (_, button) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.author_id() == Some(key))
            .expect("audio mute button");
        assert_eq!(button.role(), rune::rune_a11y::Role::Button);
        assert_eq!(button.label(), Some(name));
        assert!(button.supports_action(rune::rune_a11y::Action::Click));
        assert!(harness.click_key(key));
    }
}

#[test]
fn audio_panel_exposes_keyboard_actions_on_sliders_and_settings() {
    let harness = HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Stress),
        bar_mode: BarMode::LuauStatusBar,
        viewport_size: (320.0, 540.0),
        open_panel: Some("kylver.audio".into()),
        extensions_dir: Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")),
        embedded_fonts: true,
        ..HarnessConfig::default()
    })
    .expect("audio stress harness");
    let tree = harness.runtime.accessibility_tree();
    let find_node = |key: &str| {
        tree.nodes
            .iter()
            .find(|(_, node)| node.author_id() == Some(key))
            .map(|(_, node)| node)
            .unwrap_or_else(|| panic!("missing a11y node {key}"))
    };
    let settings = find_node("luau:kylver.audio:audio_settings_btn");
    assert_eq!(settings.role(), rune::rune_a11y::Role::Button);
    assert_eq!(settings.label(), Some("Audio settings"));
    assert!(settings.supports_action(rune::rune_a11y::Action::Click));

    for key in [
        "luau:kylver.audio:output_volume_slider-track",
        "luau:kylver.audio:input_volume_slider-track",
        "luau:kylver.audio:stream_volume:70-track",
        "luau:kylver.audio:stream_volume:71-track",
    ] {
        let slider = find_node(key);
        assert_eq!(slider.role(), rune::rune_a11y::Role::Slider);
        assert!(slider.supports_action(rune::rune_a11y::Action::Increment));
        assert!(slider.supports_action(rune::rune_a11y::Action::Decrement));
        assert!(slider.supports_action(rune::rune_a11y::Action::SetValue));
        assert!(slider.supports_action(rune::rune_a11y::Action::Focus));
    }
}
