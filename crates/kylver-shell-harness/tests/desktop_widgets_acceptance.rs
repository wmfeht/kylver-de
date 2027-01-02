// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::path::PathBuf;

use kylver_luau::ExtensionManifest;
use kylver_luau::desktop::{
    DesktopClock, DesktopContext, DesktopModuleBundle, DesktopThemeSnapshot, DesktopValue,
    DesktopWidgetInstance,
};
use kylver_luau::ext_manifest::compile_desktop_permissions;

#[path = "desktop_widgets_acceptance/geometry_input.rs"]
mod geometry_input;
#[path = "desktop_widgets_acceptance/permissions_lifecycle.rs"]
mod permissions_lifecycle;
#[path = "desktop_widgets_acceptance/replay_theme.rs"]
mod replay_theme;

pub(crate) fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("resolve repo root")
}

pub(crate) fn load_bundled_widget(
    id: &str,
) -> (
    ExtensionManifest,
    kylver_luau::ext_manifest::DesktopPermissionTable,
    DesktopModuleBundle,
) {
    let dir = repo_root().join("extensions").join(id);
    let manifest = ExtensionManifest::from_file(&dir.join("manifest.toml"))
        .unwrap_or_else(|err| panic!("failed to parse {id}/manifest.toml: {err}"));
    let perms = compile_desktop_permissions(&manifest)
        .unwrap_or_else(|err| panic!("failed to compile {id} permissions: {err}"));
    let source = std::fs::read_to_string(dir.join(&manifest.entry))
        .unwrap_or_else(|err| panic!("failed to read {id}/{}: {err}", manifest.entry));
    let bundle = DesktopModuleBundle::compile_from_source(id, &source)
        .unwrap_or_else(|err| panic!("failed to compile {id}: {err}"));
    (manifest, perms, bundle)
}

pub(crate) fn base_context(unix_s: i64, theme: DesktopThemeSnapshot) -> DesktopContext {
    DesktopContext {
        clock: DesktopClock {
            unix_s,
            time: "18:42:56".to_owned(),
            weekday: "Friday".to_owned(),
            date: "1 Jan".to_owned(),
            timezone: Some("UTC".to_owned()),
        },
        theme,
        settings: BTreeMap::from([("intensity".to_owned(), DesktopValue::Number(1.0))]),
        bounds: [0.0, 0.0, 320.0, 320.0],
        scale: 1.0,
        locale: "en-US".to_owned(),
        permissions: BTreeMap::new(),
        snapshots: BTreeMap::new(),
    }
}

pub(crate) fn mount_bundled(
    id: &str,
    placement_id: &str,
    now_ms: u64,
    ctx: DesktopContext,
) -> DesktopWidgetInstance {
    let (_manifest, perms, bundle) = load_bundled_widget(id);
    DesktopWidgetInstance::mount_with_permissions(placement_id, (bundle, Some(perms)), ctx, now_ms)
        .unwrap_or_else(|err| panic!("failed to mount {id}: {err}"))
        .0
}
