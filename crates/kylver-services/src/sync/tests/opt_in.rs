// SPDX-License-Identifier: MIT

use super::*;

const AUTO_DECLARED: PluginFixture = PluginFixture {
    source: ManifestSource::User,
    dir_name: "user.auto",
    manifest: r#"
id = "user.auto"
name = "Auto Declared"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"
default_mode = "auto"

[detect]
binaries = ["app-present"]

[permissions]
writes = ["$XDG_CONFIG_HOME/user-auto/app.conf"]
"#,
    script: r#"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = { { kind = "write", path = "$XDG_CONFIG_HOME/user-auto/app.conf", content = "auto\n" } },
    }
end
return Sync
"#,
};

const ALWAYS_DECLARED: PluginFixture = PluginFixture {
    source: ManifestSource::User,
    dir_name: "user.always",
    manifest: r#"
id = "user.always"
name = "Always Declared"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"
default_mode = "always"

[detect]
binaries = ["app-present"]

[permissions]
writes = ["$XDG_CONFIG_HOME/user-always/app.conf"]
"#,
    script: r#"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = { { kind = "write", path = "$XDG_CONFIG_HOME/user-always/app.conf", content = "always\n" } },
    }
end
return Sync
"#,
};

const OPT_IN_DECLARED: PluginFixture = PluginFixture {
    source: ManifestSource::User,
    dir_name: "user.opt-in",
    manifest: r#"
id = "user.opt-in"
name = "Opt-in Declared"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"
default_mode = "opt-in"

[detect]
binaries = ["app-present"]

[permissions]
writes = ["$XDG_CONFIG_HOME/user-opt-in/app.conf"]
"#,
    script: r#"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = { { kind = "write", path = "$XDG_CONFIG_HOME/user-opt-in/app.conf", content = "opt-in\n" } },
    }
end
return Sync
"#,
};

const OMITTED_DEFAULT_MODE: PluginFixture = PluginFixture {
    source: ManifestSource::User,
    dir_name: "user.omitted",
    manifest: r#"
id = "user.omitted"
name = "Omitted Default Mode"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"

[detect]
binaries = ["app-present"]

[permissions]
writes = ["$XDG_CONFIG_HOME/user-omitted/app.conf"]
"#,
    script: r#"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = { { kind = "write", path = "$XDG_CONFIG_HOME/user-omitted/app.conf", content = "omitted\n" } },
    }
end
return Sync
"#,
};

const KITTY_OVERRIDE: PluginFixture = PluginFixture {
    source: ManifestSource::User,
    dir_name: "kylver.kitty",
    manifest: r#"
id = "kylver.kitty"
name = "Kitty Terminal Override"
version = "2.0.0"
kind = "sync"
entry = "sync.luau"
category = "terminal"
default_mode = "opt-in"

[detect]
binaries = ["kitty"]
paths = ["$XDG_CONFIG_HOME/kitty"]

[permissions]
writes = ["$XDG_CONFIG_HOME/kitty/kylver-theme.conf"]
"#,
    script: r##"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = {
            {
                kind = "write",
                path = "$XDG_CONFIG_HOME/kitty/kylver-theme.conf",
                content = "# override tone=" .. ctx.theme.tone .. "\n",
            },
        },
    }
end
return Sync
"##,
};

#[test]
fn new_plugins_start_disabled_regardless_of_manifest_default_mode() {
    let fx = TestFixture::new();
    for plugin in [
        &AUTO_DECLARED,
        &ALWAYS_DECLARED,
        &OPT_IN_DECLARED,
        &OMITTED_DEFAULT_MODE,
    ] {
        fx.write_plugin(plugin);
    }

    let svc = fx.build_service(
        MockDetectEnv::default().with_binary("app-present"),
        Arc::new(MockReloadRunner::new()),
    );
    let inputs = SyncRuntimeInputs::default();

    let snap = svc.status_snapshot();
    assert_eq!(snap.targets.len(), 4);
    for target in &snap.targets {
        assert!(target.detected, "{} should be detected", target.id);
        assert_eq!(target.mode, SyncTargetMode::Disabled, "{}", target.id);
        assert!(!target.active, "{} must start inactive", target.id);
        assert_eq!(target.status, SyncTargetState::Disabled, "{}", target.id);
        assert!(!svc.should_auto_sync(Some(&target.id)));
        assert!(
            svc.run_if_auto_sync(Some(&target.id), &inputs)
                .expect("run_if_auto_sync")
                .targets
                .is_empty()
        );
    }

    assert!(
        svc.run(None, false, &inputs)
            .expect("run")
            .targets
            .is_empty()
    );
    assert!(
        svc.preview(None, &inputs)
            .expect("preview")
            .targets
            .is_empty()
    );

    let cfg = fx.xdg.config_home().expect("cfg");
    for rel in [
        "user-auto/app.conf",
        "user-always/app.conf",
        "user-opt-in/app.conf",
        "user-omitted/app.conf",
    ] {
        assert!(!cfg.join(rel).exists(), "{rel} must not be written");
    }
}

#[test]
fn explicit_user_modes_persist_across_reloads_and_overrides() {
    let fx = TestFixture::new();
    fx.write_plugin(&KITTY);
    fx.write_plugin(&OPT_IN_DECLARED);
    let kitty_dir = fx.xdg.config_home().expect("cfg").join("kitty");
    fs::create_dir_all(&kitty_dir).expect("mkdir kitty");
    let kitty_theme = kitty_dir.join("kylver-theme.conf");

    let svc = fx.build_service(
        MockDetectEnv::default().with_binary("kitty"),
        Arc::new(MockReloadRunner::new()),
    );
    let inputs = SyncRuntimeInputs::default();

    // Bundled kitty starts disabled even when detected; undetected plugin stays disabled too.
    assert!(!svc.should_auto_sync(Some("kylver.kitty")));
    assert!(!svc.should_auto_sync(Some("user.opt-in")));

    // User opts kitty into Auto (active when detected) and undetected plugin into Enabled (always active).
    svc.set_target_mode("kylver.kitty", SyncTargetMode::Auto)
        .expect("set kitty auto");
    svc.set_target_mode("user.opt-in", SyncTargetMode::Enabled)
        .expect("set opt-in enabled");
    assert!(svc.should_auto_sync(Some("kylver.kitty")));
    assert!(svc.should_auto_sync(Some("user.opt-in")));

    // Override bundled kitty with a user plugin declaring default_mode = "opt-in".
    fx.write_plugin(&KITTY_OVERRIDE);
    svc.reload_config().expect("reload config");
    svc.reload_plugins();

    let snap = svc.status_snapshot();
    let kitty = snap
        .targets
        .iter()
        .find(|t| t.id == "kylver.kitty")
        .expect("kitty status");
    assert_eq!(kitty.mode, SyncTargetMode::Auto);
    assert!(kitty.active);
    assert_eq!(kitty.source, "user");

    let opt_in = snap
        .targets
        .iter()
        .find(|t| t.id == "user.opt-in")
        .expect("opt-in status");
    assert_eq!(opt_in.mode, SyncTargetMode::Enabled);
    assert!(opt_in.active);
    assert!(!opt_in.detected);

    svc.run(Some("kylver.kitty"), false, &inputs)
        .expect("run overridden kitty");
    assert_eq!(
        fs::read_to_string(&kitty_theme).expect("read override output"),
        "# override tone=default\n"
    );

    // Explicit Disabled persists across reload even when detected.
    svc.set_target_mode("kylver.kitty", SyncTargetMode::Disabled)
        .expect("disable kitty");
    svc.reload_config().expect("reload config");
    svc.reload_plugins();
    let kitty_after = svc
        .status_snapshot()
        .targets
        .into_iter()
        .find(|t| t.id == "kylver.kitty")
        .expect("kitty after disable");
    assert_eq!(kitty_after.mode, SyncTargetMode::Disabled);
    assert!(!kitty_after.active);
    assert_eq!(kitty_after.status, SyncTargetState::Disabled);
}
