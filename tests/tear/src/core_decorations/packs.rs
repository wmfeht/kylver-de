// SPDX-License-Identifier: MIT

use super::{DecoApp, sanitized::verify_spec_sanitized};
use kylver_core::{DecorationProvider, WindowDecorationContext, WindowId};
use kylver_luau::decoration::LuauDecorationPlugin;
use std::fs;
use tear_host::Failure;

pub(super) fn switch(app: &mut DecoApp, raw: &str) {
    let resolved = app.registry.resolve_id(raw);
    match app.registry.set_active(raw) {
        Ok(canonical) => {
            if app.registry.active_id() != canonical {
                app.err = Some((
                    "registry-set-active-match".to_owned(),
                    format!(
                        "set_active({raw:?}) returned {canonical:?} but active_id={:?}",
                        app.registry.active_id()
                    ),
                ));
            }
        }
        Err(_) => {
            if let Some(id) = resolved
                && app.registry.ordered_decoration_ids().contains(&id)
            {
                // Only fail if it was a valid loaded pack
                app.err = Some((
                    "registry-set-active-loaded-failed".to_owned(),
                    format!("set_active({raw:?}) failed despite being loaded"),
                ));
            }
        }
    }
}

pub(super) fn sync(app: &mut DecoApp, raw: &str) {
    let prev = app.registry.active_id().to_owned();
    let changed = app.registry.sync_from_theme(raw);
    if changed && app.registry.active_id() == prev {
        app.err = Some((
            "sync-from-theme-changed-flag".to_owned(),
            format!("sync_from_theme({raw:?}) returned true without changing active_id"),
        ));
    }
}

pub(super) fn write(
    app: &mut DecoApp,
    pack_id: &str,
    corrupt: bool,
    width_base: i32,
) -> Result<(), Failure> {
    let dir = app.user_root.join(pack_id.replace('.', "_"));
    fs::create_dir_all(&dir).map_err(|e| Failure::assert("mkdir-pack", format!("{e}")))?;
    fs::write(
                    dir.join("manifest.toml"),
                    format!(
                        "id = \"{pack_id}\"\nname = \"{pack_id}\"\nkind = \"decoration\"\nentry = \"decoration.luau\"\n"
                    ),
                )
                .map_err(|e| Failure::assert("write-manifest", format!("{e}")))?;
    let script = if corrupt {
        "return {{{ syntax error".to_owned()
    } else {
        format!(
            r##"
local calls = 0
return {{
    base = {{
        border = {{ width = {width_base}, color = "border.subtle" }},
        radius = {{ tl = 8, tr = 8, br = 8, bl = 8 }},
    }},
    rules = {{
        {{ when = {{ focused = true }}, border = {{ width = {width_base} + 1, color = "border.accent" }} }},
        {{ when = {{ fullscreen = true }}, enabled = false }},
    }},
    resolve = function(ctx)
        calls = calls + 1
        if ctx.urgent then
            return {{ border = {{ width = math.min(32, {width_base} + calls), color = "#ff0055" }} }}
        end
        return nil
    end,
}}
"##
        )
    };
    fs::write(dir.join("decoration.luau"), script)
        .map_err(|e| Failure::assert("write-script", format!("{e}")))?;
    if !corrupt && let Ok(p) = LuauDecorationPlugin::load_dir(&dir) {
        app.dynamic_plugin = Some(p);
    }
    Ok(())
}

pub(super) fn reload(app: &mut DecoApp) {
    let prev_rev = app.registry.revision();
    app.registry.rescan_and_reload();
    if app.registry.revision() != prev_rev + 1 {
        app.err = Some((
            "registry-reload-rev-bump".to_owned(),
            format!(
                "expected revision {}, got {}",
                prev_rev + 1,
                app.registry.revision()
            ),
        ));
    }
}

pub(super) fn check_memoization(app: &mut DecoApp) {
    if let Some(plugin) = app.dynamic_plugin.as_mut() {
        let ctx = WindowDecorationContext {
            window_id: WindowId(42),
            urgent: true,
            ..WindowDecorationContext::default()
        };
        let s1 = plugin.resolve(&ctx, app.theme_revision);
        let s2 = plugin.resolve(&ctx, app.theme_revision);
        if s1 != s2 {
            app.err = Some((
                "dynamic-resolve-memoized".to_owned(),
                format!(
                    "consecutive calls with identical (ctx, rev) differed:\n s1={s1:?}\n s2={s2:?}"
                ),
            ));
            return;
        }
        let s3 = plugin.resolve(&ctx, app.theme_revision + 1);
        if let Err(e) = verify_spec_sanitized(&s3) {
            app.err = Some(e);
            return;
        }
        // Because `calls` increments on urgent windows, bumping theme_revision must re-run resolve()
        // unless width already hit the cap of 32.
        if s1.borders[0].widths.max_width() < 32.0 && s1 == s3 {
            app.err = Some((
                "dynamic-resolve-rev-invalidates".to_owned(),
                format!("bumping theme_revision did not invalidate resolve cache: {s1:?}"),
            ));
        }
    }
}
