// SPDX-License-Identifier: MIT

use super::{LauncherApp, direct_routes};
use kylver_services::launcher::{
    BuiltInMenuRoute, MenuKind, MenuTree, ResolvedRoute, parse_route_input, resolve_route,
};

pub(super) fn check(app: &mut LauncherApp, raw: &str) {
    let snap = app.snapshot();
    let tree = &snap.menu_tree;
    let parsed = parse_route_input(raw);
    let resolved = resolve_route(tree, raw);
    app.last_route_input = Some(raw.to_owned());
    app.last_resolved = Some(resolved.clone());

    // Verify snapshot.resolve_route agrees with free function resolve_route.
    if snap.resolve_route(raw) != resolved {
        app.err = Some((
            "resolve-route-method-agrees".to_owned(),
            format!("snapshot.resolve_route({raw:?}) != resolve_route"),
        ));
        return;
    }

    // If parsed is None, must fall back to Root.
    if parsed.is_none() && resolved != ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Root) {
        app.err = Some((
            "empty-route-falls-back-root".to_owned(),
            format!("parse_route_input({raw:?}) was None but resolved to {resolved:?}"),
        ));
        return;
    }

    // Resolved route invariants.
    match &resolved {
        ResolvedRoute::ModalRedirect { modal_id, .. } => {
            direct_routes::check_modal(app, &resolved, modal_id);
        }
        ResolvedRoute::BuiltInRoute(route) => {
            direct_routes::check_builtin(app, &resolved, route);
        }
        ResolvedRoute::Submenu(path) => {
            check_submenu(app, tree, path, raw);
        }
        ResolvedRoute::Action {
            item_id,
            parent_path,
            ..
        } => {
            check_action(app, tree, item_id, raw);
            for pid in parent_path {
                if pid == "root" || tree.get(pid).is_none() {
                    app.err = Some((
                        "action-valid-parent-path".to_owned(),
                        format!("Action {item_id:?} has invalid parent_path {parent_path:?}"),
                    ));
                    break;
                }
            }
        }
    }
    check_wrapper(app, tree, raw, &resolved);
}

fn check_submenu(app: &mut LauncherApp, tree: &MenuTree, path: &[String], raw: &str) {
    if path.is_empty() {
        app.err = Some((
            "submenu-non-empty-path".to_owned(),
            format!("Submenu returned empty path for {raw:?}"),
        ));
    }
    for node_id in path {
        if node_id == "root" || tree.get(node_id).is_none() {
            app.err = Some((
                "submenu-valid-nodes".to_owned(),
                format!("Submenu path {path:?} contains invalid node {node_id:?}"),
            ));
            break;
        }
    }
    if let Some(last) = path.last()
        && tree
            .get(last)
            .is_some_and(|item| item.kind == MenuKind::App)
    {
        app.err = Some((
            "route-never-resolves-app".to_owned(),
            format!("resolve_route({raw:?}) resolved to App {last:?}"),
        ));
    }
}

fn check_action(app: &mut LauncherApp, tree: &MenuTree, item_id: &str, raw: &str) {
    match tree.get(item_id) {
        None => {
            app.err = Some((
                "action-exists-in-tree".to_owned(),
                format!("Action item_id {item_id:?} not in tree"),
            ));
        }
        Some(item) => {
            if item.kind == MenuKind::App {
                app.err = Some((
                    "route-never-resolves-app".to_owned(),
                    format!("resolve_route({raw:?}) resolved to App {item_id:?}"),
                ));
            }
            if item.is_container() {
                app.err = Some((
                    "action-not-container".to_owned(),
                    format!("resolve_route({raw:?}) returned Action for container {item_id:?}"),
                ));
            }
        }
    }
}

fn check_wrapper(app: &mut LauncherApp, tree: &MenuTree, raw: &str, resolved: &ResolvedRoute) {
    // JSON wrapper equivalence: if raw is a plain non-JSON, non-quoted route token,
    // wrapping it in {"route": raw} must resolve identically!
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('{') {
        return;
    }
    if trimmed.starts_with('"') {
        return;
    }
    let wrapped = serde_json::json!({ "route": trimmed }).to_string();
    let via_json = resolve_route(tree, &wrapped);
    if &via_json != resolved {
        app.err = Some((
            "json-route-equivalence".to_owned(),
            format!(
                "resolve_route({raw:?})={resolved:?} != resolve_route({wrapped:?})={via_json:?}"
            ),
        ));
    }
}
