// SPDX-License-Identifier: MIT

use kylver_core::{
    AudioAction, BrightnessAction, BrightnessTarget, MediaAction, NotificationAction,
};

use super::*;
use crate::keybinds::LockscreenKeybindPolicy;

#[test]
fn lock_session_action_binds_mod_escape_and_xf86screensaver_and_enforces_capability() {
    let ctx = test_ctx();

    // 1. Default bundled `workflows/keybinds` plugin binds Mod+Escape and XF86ScreenSaver.
    let workspace_workflows =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows/keybinds");
    let plugin = LuauWorkflowPlugin::load_dir(&workspace_workflows)
        .expect("load bundled workflows/keybinds");

    let mod_escape = KeyChord::parse("Mod+Escape").expect("parse Mod+Escape");
    let screensaver = KeyChord::parse("XF86ScreenSaver").expect("parse XF86ScreenSaver");
    assert_eq!(
        plugin
            .trigger(&mod_escape, &ctx)
            .expect("trigger Mod+Escape"),
        Some(vec![Action::LockSession])
    );
    assert_eq!(
        plugin
            .trigger(&screensaver, &ctx)
            .expect("trigger XF86ScreenSaver"),
        Some(vec![Action::LockSession])
    );

    assert_lock_override(&workspace_workflows, &mod_escape, &ctx);

    // 3. Fallback keybinds without plugins also map Mod+Escape and XF86ScreenSaver.
    let empty_registry = WorkflowRegistry::discover(Vec::new());
    assert_eq!(
        empty_registry.dispatch_key(&mod_escape, &ctx),
        Some(vec![Action::LockSession])
    );
    assert_eq!(
        empty_registry.dispatch_key(&screensaver, &ctx),
        Some(vec![Action::LockSession])
    );

    assert_lock_requires_capability(&mod_escape, &ctx);
}

fn assert_lock_override(workspace_workflows: &Path, mod_escape: &KeyChord, ctx: &WorkflowContext) {
    // 2. `session_lock` is overridable via `KeybindOverrides` (`keybinds.toml`).
    let overrides = KeybindOverrides {
        resize_step_px: None,
        bindings: BTreeMap::from([("session_lock".to_owned(), "Mod+Ctrl+X".to_owned())]),
        ..KeybindOverrides::default()
    };
    let rebound = LuauWorkflowPlugin::load_dir_with_overrides(workspace_workflows, &overrides)
        .expect("load bundled workflows/keybinds with override");
    let custom_chord = KeyChord::parse("Mod+Ctrl+X").expect("parse Mod+Ctrl+X");
    assert_eq!(
        rebound.trigger(mod_escape, ctx).expect("old chord unbound"),
        None
    );
    assert_eq!(
        rebound
            .trigger(&custom_chord, ctx)
            .expect("trigger overridden lock chord"),
        Some(vec![Action::LockSession])
    );
}

fn assert_lock_requires_capability(mod_escape: &KeyChord, ctx: &WorkflowContext) {
    // 4. A workflow without `session.control` capability is denied `kylver.action.lock_session()`.
    let tmp = tempfile::tempdir().expect("tempdir");
    write_init_plugin(
        tmp.path(),
        r#"
id = "test.unprivileged_lock"
name = "Unprivileged Lock"
version = "0.1.0"
kind = "workflow"
entry = "init.luau"
capabilities = ["window.manage"]
"#,
        LOCK_SCRIPT,
    );
    let unpriv = LuauWorkflowPlugin::load_dir(tmp.path()).expect("load unprivileged plugin");
    let err = unpriv
        .trigger(mod_escape, ctx)
        .expect_err("lock_session must require session.control capability");
    assert!(
        matches!(
            err,
            LuauError::CapabilityDenied {
                capability: "session.control",
                ..
            }
        ),
        "unexpected error: {err:?}"
    );
}

const LOCK_SCRIPT: &str = r#"
local M = {}
function M.setup(kylver)
    kylver.bind("Mod+Escape", function(_ctx)
        return { kylver.action.lock_session() }
    end)
end
return M
"#;

#[test]
fn bundled_workflow_and_fallback_cover_workspaces_1_to_9_and_hardware_keys() {
    let ctx = test_ctx();
    let workflows_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
    let bundled = WorkflowRegistry::discover(vec![workflows_root]);
    let fallback = WorkflowRegistry::discover(Vec::new());

    assert_workspace_bindings(&bundled, &fallback, &ctx);
    assert_hardware_bindings(&bundled, &fallback, &ctx);
    assert_overlay_bindings(&bundled, &ctx);
    assert_direct_quit(&ctx);
}

fn assert_workspace_bindings(
    bundled: &WorkflowRegistry,
    fallback: &WorkflowRegistry,
    ctx: &WorkflowContext,
) {
    // 1. Both bundled Luau workflow and fallback cover Mod+1..9, Mod+0 (ws 10) and Shift variants.
    for ws in 1..=10_u32 {
        let key_digit = if ws == 10 { 0 } else { ws };
        let switch_chord =
            KeyChord::parse(&format!("Mod+{key_digit}")).expect("parse workspace switch chord");
        let move_chord =
            KeyChord::parse(&format!("Mod+Shift+{key_digit}")).expect("parse workspace move chord");
        for (chord, spec, expected) in [
            (
                switch_chord,
                format!("Mod+{key_digit}"),
                Action::SwitchWorkspace(ws),
            ),
            (
                move_chord,
                format!("Mod+Shift+{key_digit}"),
                Action::MoveFocusedToWorkspace(ws),
            ),
        ] {
            assert_eq!(
                bundled.dispatch_key(&chord, ctx),
                Some(vec![expected.clone()]),
                "bundled {spec}"
            );
            assert_eq!(
                fallback.dispatch_key(&chord, ctx),
                Some(vec![expected]),
                "fallback {spec}"
            );
        }
    }
}

fn assert_hardware_bindings(
    bundled: &WorkflowRegistry,
    fallback: &WorkflowRegistry,
    ctx: &WorkflowContext,
) {
    // 2. Hardware XF86 audio, media, brightness, and lock keys match in both bundled & fallback.
    let expected_hw = [
        (
            "XF86AudioRaiseVolume",
            Action::Audio(AudioAction::VolumeStep { delta_pct: 5 }),
        ),
        (
            "XF86AudioLowerVolume",
            Action::Audio(AudioAction::VolumeStep { delta_pct: -5 }),
        ),
        ("XF86AudioMute", Action::Audio(AudioAction::ToggleMute)),
        (
            "XF86AudioMicMute",
            Action::Audio(AudioAction::ToggleMicMute),
        ),
        ("XF86AudioPlay", Action::Media(MediaAction::PlayPause)),
        ("XF86AudioPause", Action::Media(MediaAction::Pause)),
        ("XF86AudioNext", Action::Media(MediaAction::Next)),
        ("XF86AudioPrev", Action::Media(MediaAction::Previous)),
        ("XF86AudioStop", Action::Media(MediaAction::Stop)),
        (
            "XF86MonBrightnessUp",
            brightness(BrightnessTarget::Display, 5),
        ),
        (
            "XF86MonBrightnessDown",
            brightness(BrightnessTarget::Display, -5),
        ),
        (
            "XF86KbdBrightnessUp",
            brightness(BrightnessTarget::Keyboard, 5),
        ),
        (
            "XF86KbdBrightnessDown",
            brightness(BrightnessTarget::Keyboard, -5),
        ),
        ("XF86ScreenSaver", Action::LockSession),
    ];
    for (chord_str, expected_action) in expected_hw {
        let chord = KeyChord::parse(chord_str).expect("parse hardware chord");
        assert_eq!(
            bundled.dispatch_key(&chord, ctx),
            Some(vec![expected_action.clone()]),
            "bundled {chord_str}"
        );
        assert_eq!(
            fallback.dispatch_key(&chord, ctx),
            Some(vec![expected_action]),
            "fallback {chord_str}"
        );
    }
}

fn assert_overlay_bindings(bundled: &WorkflowRegistry, ctx: &WorkflowContext) {
    let modal = |id: &str| Action::OpenShellModal {
        modal_id: id.to_owned(),
        args_json: None,
    };
    // 3. System overlay & utility modal bindings + Mod+Ctrl+V conflict resolution.
    let expected_overlays = [
        ("Mod+Ctrl+V", Action::SwitchFocusBetweenFloatingAndTiling),
        ("Mod+Shift+V", modal("kylver.clipboard")),
        ("Mod+Period", modal("kylver.emoji")),
        ("Mod+Shift+T", modal("kylver.theme-picker")),
        (
            "Mod+Shift+N",
            Action::Notifications(NotificationAction::ToggleDnd),
        ),
        (
            "Mod+Ctrl+N",
            Action::Notifications(NotificationAction::DismissLatest),
        ),
        ("Mod+Shift+P", Action::OpenPowerMenu),
        ("Mod+Shift+B", Action::ToggleBar),
        ("Mod+Slash", modal("menu.keybindings")),
        (
            "Mod+Shift+E",
            Action::OpenShellModal {
                modal_id: "menu.confirm".to_owned(),
                args_json: Some(r#"{"action":"logout"}"#.to_owned()),
            },
        ),
    ];
    for (chord_str, expected_action) in expected_overlays {
        let chord = KeyChord::parse(chord_str).expect("parse overlay chord");
        assert_eq!(
            bundled.dispatch_key(&chord, ctx),
            Some(vec![expected_action]),
            "bundled {chord_str}"
        );
    }
}

fn assert_direct_quit(ctx: &WorkflowContext) {
    // 4. Setting `confirm_session_quit = false` in a custom manifest routes Mod+Shift+E to Quit.
    let tmp = tempfile::tempdir().expect("tempdir");
    let src_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows/keybinds");
    let raw_manifest =
        std::fs::read_to_string(src_dir.join("manifest.toml")).expect("read manifest");
    let raw_luau =
        std::fs::read_to_string(src_dir.join("keybinds.luau")).expect("read keybinds.luau");
    std::fs::write(
        tmp.path().join("manifest.toml"),
        raw_manifest.replace(
            "confirm_session_quit = true",
            "confirm_session_quit = false",
        ),
    )
    .expect("write modified manifest");
    std::fs::write(tmp.path().join("keybinds.luau"), raw_luau).expect("write keybinds.luau");
    let direct_quit_plugin = LuauWorkflowPlugin::load_dir(tmp.path()).expect("load plugin");
    let quit_chord = KeyChord::parse("Mod+Shift+E").expect("parse Mod+Shift+E");
    assert_eq!(
        direct_quit_plugin
            .trigger(&quit_chord, ctx)
            .expect("trigger Mod+Shift+E"),
        Some(vec![Action::Quit])
    );
}

#[test]
fn dispatch_key_with_policy_enforces_lockscreen_allowlist_and_repeat_filtering() {
    let ctx = test_ctx();
    let workflows_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
    let mut registry = WorkflowRegistry::discover(vec![workflows_root]);

    let vol_up = KeyChord::parse("XF86AudioRaiseVolume").expect("parse vol up");
    let mute = KeyChord::parse("XF86AudioMute").expect("parse mute");
    let play = KeyChord::parse("XF86AudioPlay").expect("parse play");
    let bright_up = KeyChord::parse("XF86MonBrightnessUp").expect("parse bright up");
    let kbd_up = KeyChord::parse("XF86KbdBrightnessUp").expect("parse kbd up");
    let terminal = KeyChord::parse("Mod+Return").expect("parse terminal");
    let clipboard = KeyChord::parse("Mod+Shift+V").expect("parse clipboard");
    let power = KeyChord::parse("Mod+Shift+P").expect("parse power");
    let resize = KeyChord::parse("Mod+Shift+H").expect("parse resize");
    let lock = KeyChord::parse("Mod+Escape").expect("parse lock");

    let locked = |key| registry.dispatch_key_with_policy(key, &ctx, true, false);
    let volume = Action::Audio(AudioAction::VolumeStep { delta_pct: 5 });
    let display = brightness(BrightnessTarget::Display, 5);
    // Locked with default policy: only hardware actions pass.
    for (key, expected) in [
        (&vol_up, volume.clone()),
        (&mute, Action::Audio(AudioAction::ToggleMute)),
        (&play, Action::Media(MediaAction::PlayPause)),
        (&bright_up, display.clone()),
        (&kbd_up, brightness(BrightnessTarget::Keyboard, 5)),
    ] {
        assert_eq!(locked(key), Some(vec![expected]), "{key:?}");
    }
    for key in [&terminal, &clipboard, &power, &lock] {
        assert_eq!(locked(key), None, "{key:?}");
    }

    // Continuous steps repeat, discrete toggles do not.
    let repeat = |key, locked| registry.dispatch_key_with_policy(key, &ctx, locked, true);
    for (key, locked, expected) in [
        (&vol_up, false, vec![volume]),
        (&bright_up, true, vec![display]),
        (
            &resize,
            false,
            vec![Action::ResizeFocused { dx: -64.0, dy: 0.0 }],
        ),
        (&mute, false, vec![]),
        (&mute, true, vec![]),
        (&play, false, vec![]),
        (&clipboard, false, vec![]),
        (&lock, false, vec![]),
    ] {
        assert_eq!(repeat(key, locked), Some(expected), "{key:?}");
    }

    // Disabling `allow_audio_keys` blocks audio while keeping media & brightness allowed.
    registry.set_overrides(KeybindOverrides {
        lockscreen: LockscreenKeybindPolicy {
            allow_audio_keys: false,
            allow_media_keys: true,
            allow_brightness_keys: true,
        },
        ..KeybindOverrides::default()
    });
    let locked = |key| registry.dispatch_key_with_policy(key, &ctx, true, false);
    assert_eq!(locked(&vol_up), None);
    assert_eq!(locked(&mute), None);
    assert!(locked(&play).is_some());
    assert!(locked(&bright_up).is_some());
}

fn brightness(target: BrightnessTarget, delta_pct: i8) -> Action {
    Action::Brightness(BrightnessAction::Step { target, delta_pct })
}

#[test]
fn hdr_keybinds_fallback_lock_suppression_and_capabilities() {
    let ctx = test_ctx();
    let workflows_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
    let bundled = WorkflowRegistry::discover(vec![workflows_root]);
    let fallback = WorkflowRegistry::discover(Vec::new());

    let popover = KeyChord::parse("Mod+H").expect("parse Mod+H");
    let output_toggle = KeyChord::parse("Mod+Ctrl+Shift+H").expect("parse Mod+Ctrl+Shift+H");

    // Built-in catalog entries exist under SystemOverlays with allow_when_locked = false.
    let popover_spec =
        crate::keybinds::builtin_keybind_by_id("hdr_popover_toggle").expect("popover spec");
    assert_eq!(popover_spec.default_chord, "Mod+H");
    assert!(!popover_spec.allow_when_locked);
    assert_eq!(
        popover_spec.category,
        crate::keybinds::KeybindCategory::SystemOverlays
    );
    let output_spec =
        crate::keybinds::builtin_keybind_by_id("hdr_output_toggle").expect("output spec");
    assert_eq!(output_spec.default_chord, "Mod+Ctrl+Shift+H");
    assert!(!output_spec.allow_when_locked);
    assert_eq!(
        output_spec.category,
        crate::keybinds::KeybindCategory::SystemOverlays
    );

    // Bundled workflow and fallback both resolve Mod+H and Mod+Ctrl+Shift+H.
    assert_eq!(
        bundled.dispatch_key(&popover, &ctx),
        Some(vec![Action::ToggleHdrPopover])
    );
    assert_eq!(
        fallback.dispatch_key(&popover, &ctx),
        Some(vec![Action::ToggleHdrPopover])
    );
    assert_eq!(
        bundled.dispatch_key(&output_toggle, &ctx),
        Some(vec![Action::ToggleFocusedOutputHdr])
    );
    assert_eq!(
        fallback.dispatch_key(&output_toggle, &ctx),
        Some(vec![Action::ToggleFocusedOutputHdr])
    );

    // Both remain strictly suppressed while session is locked.
    assert_eq!(
        bundled.dispatch_key_with_policy(&popover, &ctx, true, false),
        None
    );
    assert_eq!(
        bundled.dispatch_key_with_policy(&output_toggle, &ctx, true, false),
        None
    );

    // Capability checks: shell.control for popover, hardware.control for output toggle.
    let tmp = tempfile::tempdir().expect("tempdir");
    write_init_plugin(
        tmp.path(),
        r#"
id = "test.unprivileged_hdr"
name = "Unprivileged HDR"
version = "0.1.0"
kind = "workflow"
entry = "init.luau"
capabilities = ["window.manage"]
"#,
        r#"
local M = {}
function M.setup(kylver)
    kylver.bind("Mod+H", function(_ctx)
        return { kylver.action.toggle_hdr_popover() }
    end)
    kylver.bind("Mod+Ctrl+Shift+H", function(_ctx)
        return { kylver.action.toggle_focused_output_hdr() }
    end)
end
return M
"#,
    );
    let unpriv = LuauWorkflowPlugin::load_dir(tmp.path()).expect("load unprivileged HDR plugin");
    assert!(matches!(
        unpriv
            .trigger(&popover, &ctx)
            .expect_err("popover needs shell.control"),
        LuauError::CapabilityDenied {
            capability: "shell.control",
            ..
        }
    ));
    assert!(matches!(
        unpriv
            .trigger(&output_toggle, &ctx)
            .expect_err("output toggle needs hardware.control"),
        LuauError::CapabilityDenied {
            capability: "hardware.control",
            ..
        }
    ));
}

#[test]
fn active_bindings_reflect_overrides_layout_and_custom_workflows() {
    let workflows_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
    let bundled = WorkflowRegistry::discover(vec![workflows_root.clone()]);

    let master_bindings = bundled.active_bindings("kylver.master");
    let cheatsheet = master_bindings
        .iter()
        .find(|kb| kb.id == "keybinds_cheatsheet")
        .expect("cheatsheet binding must be listed");
    assert_eq!(cheatsheet.chord, "Mod+Slash");
    assert_eq!(cheatsheet.default_chord, "Mod+Slash");
    assert!(!cheatsheet.overridden);
    assert!(
        master_bindings.iter().any(|kb| kb.chord == "Mod+Q"),
        "default alias Mod+Q must appear"
    );
    assert!(
        master_bindings.iter().all(|kb| kb.layout.is_none()),
        "scroll-only bindings must not appear under kylver.master"
    );

    let scroll_bindings = bundled.active_bindings("kylver.scroll");
    assert!(
        scroll_bindings
            .iter()
            .any(|kb| kb.chord == "Mod+Shift+C" && kb.layout.as_deref() == Some("kylver.scroll")),
        "scroll-only bindings must appear under kylver.scroll"
    );
    assert!(
        scroll_bindings
            .iter()
            .any(|kb| kb.chord == "Mod+R" && kb.layout.as_deref() == Some("kylver.scroll"))
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let kb_path = tmp.path().join("keybinds.toml");
    let overrides = KeybindOverrides {
        bindings: BTreeMap::from([
            ("window_close".to_owned(), "Mod+X".to_owned()),
            ("keybinds_cheatsheet".to_owned(), "Mod+Slash".to_owned()),
            ("launcher_toggle".to_owned(), "super+space".to_owned()),
        ]),
        ..KeybindOverrides::default()
    };
    overrides.save_atomic(&kb_path).expect("save overrides");

    let overridden_only = WorkflowRegistry::discover_with_keybinds_path(
        vec![workflows_root.clone()],
        Some(kb_path.clone()),
    );
    let without_custom = overridden_only.active_bindings("kylver.master");
    let window_close = without_custom
        .iter()
        .find(|kb| kb.id == "window_close")
        .expect("overridden window_close");
    assert_eq!(window_close.chord, "Mod+X");
    assert!(window_close.overridden);
    assert!(
        !window_close.description.contains("Mod+Q"),
        "overridden window_close must not claim Mod+Q alias: {}",
        window_close.description
    );
    assert!(
        !without_custom.iter().any(|kb| kb.chord == "Mod+W"),
        "overriding window_close must drop Mod+W"
    );
    assert!(
        !without_custom.iter().any(|kb| kb.chord == "Mod+Q"),
        "overriding window_close must drop Mod+Q on its own"
    );
    let unchanged_cheatsheet = without_custom
        .iter()
        .find(|kb| kb.id == "keybinds_cheatsheet")
        .expect("keybinds_cheatsheet");
    assert_eq!(unchanged_cheatsheet.chord, "Mod+Slash");
    assert!(
        !unchanged_cheatsheet.overridden,
        "explicitly setting default chord must not mark binding overridden"
    );
    let unchanged_launcher = without_custom
        .iter()
        .find(|kb| kb.id == "launcher_toggle")
        .expect("launcher_toggle");
    assert_eq!(unchanged_launcher.chord, "Mod+Space");
    assert!(
        !unchanged_launcher.overridden,
        "case/alias-equivalent default chord must not mark binding overridden"
    );

    let custom_overrides = KeybindOverrides {
        bindings: BTreeMap::from([
            ("window_close".to_owned(), "Mod+X".to_owned()),
            ("keybinds_cheatsheet".to_owned(), "Mod+F1".to_owned()),
        ]),
        ..KeybindOverrides::default()
    };
    custom_overrides
        .save_atomic(&kb_path)
        .expect("save custom overrides");

    let user_wf_dir = tmp.path().join("workflows/custom");
    std::fs::create_dir_all(&user_wf_dir).expect("mkdir custom workflow");
    write_init_plugin(
        &user_wf_dir,
        r#"
id = "user.custom"
name = "Custom"
version = "0.1.0"
kind = "workflow"
entry = "init.luau"
capabilities = ["window.manage"]
"#,
        r#"
local M = {}
function M.setup(kylver)
    kylver.bind("Mod+Y", function(_ctx)
        return { kylver.action.focus_next() }
    end)
    kylver.bind("Mod+Z", function(_ctx)
        return { kylver.action.focus_prev() }
    end, { category = "Alpha Extras" })
    kylver.bind("Mod+Q", function(_ctx)
        return { kylver.action.focus_prev() }
    end)
end
return M
"#,
    );

    let registry = WorkflowRegistry::discover_with_keybinds_path(
        vec![workflows_root, tmp.path().join("workflows")],
        Some(kb_path),
    );
    let live = registry.active_bindings("kylver.master");
    assert!(
        live.iter()
            .any(|kb| kb.id == "window_close" && kb.chord == "Mod+X" && kb.overridden)
    );
    assert!(
        !live
            .iter()
            .any(|kb| kb.id == "window_close" && kb.chord == "Mod+W")
    );
    assert!(
        live.iter()
            .any(|kb| kb.id == "keybinds_cheatsheet" && kb.chord == "Mod+F1" && kb.overridden)
    );
    assert!(
        live.iter()
            .any(|kb| kb.chord == "Mod+Y" && kb.category == "Custom Workflows")
    );
    assert!(
        live.iter()
            .any(|kb| kb.chord == "Mod+Q" && kb.category == "Custom Workflows"),
        "later custom plugin must shadow earlier alias"
    );
    let custom_wf_pos = live
        .iter()
        .position(|kb| kb.category == "Custom Workflows")
        .expect("Custom Workflows entry");
    let unknown_cat_pos = live
        .iter()
        .position(|kb| kb.category == "Alpha Extras")
        .expect("Alpha Extras entry");
    assert!(
        custom_wf_pos < unknown_cat_pos,
        "Custom Workflows must sort before unknown categories"
    );
}
