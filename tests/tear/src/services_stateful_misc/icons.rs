// SPDX-License-Identifier: MIT

use super::{MiscAction, MiscApp};
use kylver_services::icon_lookup::{XdgIconCache, is_symbolic_icon};
use std::fs;
use tear_host::{Choice, Failure};

pub(super) fn cache(tmp: &tempfile::TempDir) -> Result<(XdgIconCache, usize), Failure> {
    // Icon theme dirs with cyclic inheritance to stress expand_theme_search_order!
    let icons_root = tmp.path().join("icons");
    fs::create_dir_all(icons_root.join("ThemeA/48x48/apps"))
        .map_err(|e| Failure::assert("mkdir-icon-a", format!("{e}")))?;
    fs::create_dir_all(icons_root.join("ThemeB/scalable/apps"))
        .map_err(|e| Failure::assert("mkdir-icon-b", format!("{e}")))?;
    fs::create_dir_all(icons_root.join("hicolor/48x48/apps"))
        .map_err(|e| Failure::assert("mkdir-hicolor", format!("{e}")))?;
    fs::write(
        icons_root.join("ThemeA/index.theme"),
        "[Icon Theme]\nName=ThemeA\nInherits=ThemeB,hicolor\n",
    )
    .map_err(|e| Failure::assert("write-idx-a", format!("{e}")))?;
    // Cycle: ThemeB inherits ThemeA!
    fs::write(
        icons_root.join("ThemeB/index.theme"),
        "[Icon Theme]\nName=ThemeB\nInherits=ThemeA\n",
    )
    .map_err(|e| Failure::assert("write-idx-b", format!("{e}")))?;
    for i in 0..6 {
        fs::write(
            icons_root.join(format!("hicolor/48x48/apps/app-{i}.png")),
            b"png",
        )
        .map_err(|e| Failure::assert("write-icon", format!("{e}")))?;
    }
    fs::write(
        icons_root.join("ThemeB/scalable/apps/inherited-app.svg"),
        b"<svg/>",
    )
    .map_err(|e| Failure::assert("write-inherited-icon", format!("{e}")))?;

    let icon_cap = 3;
    let icon_cache =
        XdgIconCache::with_roots(icon_cap, vec![icons_root], Some(vec!["ThemeA".to_owned()]));
    Ok((icon_cache, icon_cap))
}

pub(super) fn resolve(app: &mut MiscApp, name: &str, theme_path: Option<&str>) {
    let res = app.icon_cache.resolve(name, theme_path);
    // Must never resolve path-traversal relative icon names!
    let traversal = name.contains("..") && !name.starts_with('/');
    if traversal && res.is_some() {
        app.err = Some((
            "icon-rejects-traversal".to_owned(),
            format!("icon_cache resolved traversal name {name:?} -> {res:?}"),
        ));
        return;
    }
    if app.icon_cache.len() > app.icon_cap {
        app.err = Some((
            "icon-cache-bounded".to_owned(),
            format!(
                "icon_cache.len()={} > capacity {}",
                app.icon_cache.len(),
                app.icon_cap
            ),
        ));
    }
}

pub(super) fn invalidate(app: &mut MiscApp) {
    app.icon_cache.invalidate();
    if !app.icon_cache.is_empty() {
        app.err = Some((
            "icon-invalidate-empties".to_owned(),
            format!(
                "icon_cache non-empty after invalidate: {}",
                app.icon_cache.len()
            ),
        ));
    }
}

pub(super) fn symbolic(app: &mut MiscApp, name: &str) {
    let sym = is_symbolic_icon(name);
    if name.ends_with("-symbolic.svg") && !sym {
        app.err = Some((
            "icon-symbolic-detects-svg".to_owned(),
            format!("is_symbolic_icon({name:?}) returned false"),
        ));
    }
}

pub(super) fn choices(out: &mut Vec<Choice<MiscAction>>) {
    out.extend([
        Choice::exact(MiscAction::IconResolve {
            name: "app-0".to_owned(),
            theme_path: None,
        }),
        Choice::exact(MiscAction::IconResolve {
            name: "app-1".to_owned(),
            theme_path: None,
        }),
        Choice::exact(MiscAction::IconResolve {
            name: "app-2".to_owned(),
            theme_path: None,
        }),
        Choice::exact(MiscAction::IconResolve {
            name: "app-3".to_owned(),
            theme_path: None,
        }),
        Choice::exact(MiscAction::IconResolve {
            name: "inherited-app".to_owned(),
            theme_path: None,
        }),
        Choice::exact(MiscAction::IconResolve {
            name: "../../etc/passwd".to_owned(),
            theme_path: None,
        }),
        Choice::exact(MiscAction::IconResolve {
            name: "missing-icon".to_owned(),
            theme_path: None,
        }),
        Choice::exact(MiscAction::IconInvalidate),
        Choice::exact(MiscAction::IconSymbolicCheck(
            "audio-volume-high-symbolic.svg".to_owned(),
        )),
        Choice::exact(MiscAction::IconSymbolicCheck("firefox.png".to_owned())),
    ]);
}
