// SPDX-License-Identifier: MIT

use super::{BuiltInMenuRoute, LauncherApp, ResolvedRoute};

pub(super) fn check_modal(app: &mut LauncherApp, resolved: &ResolvedRoute, modal_id: &str) {
    if modal_id.is_empty() || resolved.modal_id() != Some(modal_id) {
        app.err = Some((
            "modal-id".to_owned(),
            format!("invalid modal: {resolved:?}"),
        ));
    }
    if resolved.submenu_id().is_some() {
        app.err = Some(("modal-no-submenu-id".to_owned(), format!("{resolved:?}")));
    }
    if resolved.canonical_route_key() != format!("modal:{modal_id}") {
        app.err = Some(("modal-canonical-key".to_owned(), format!("{resolved:?}")));
    }
}

pub(super) fn check_builtin(
    app: &mut LauncherApp,
    resolved: &ResolvedRoute,
    route: &BuiltInMenuRoute,
) {
    if resolved.submenu_id().is_some() {
        app.err = Some((
            "builtin-no-submenu-id".to_owned(),
            format!("BuiltInRoute({route:?}) returned submenu_id"),
        ));
    }
    if resolved.canonical_route_key() != format!("builtin:{}", route.as_str()) {
        app.err = Some((
            "builtin-canonical-key".to_owned(),
            format!("unexpected canonical key for {route:?}"),
        ));
    }
}
