// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use kylver_shell_core::{
    CoordinatorPaths, DesktopWidgetCoordinator, ShellHost, collect_desktop_extension_ids,
    default_config_path, default_grants_store_path, discover_bundled_extensions_dir,
    discover_user_extensions_dir, is_desktop_widgets_disabled_from_env,
};

pub(crate) fn exclude_desktop_ids(
    disabled: &mut BTreeSet<String>,
    bundled_dir: Option<&Path>,
    user_dir: Option<&Path>,
) {
    disabled.extend(collect_desktop_extension_ids(bundled_dir, user_dir));
}

pub(crate) fn attach_if_enabled(no_desktop_widgets: bool, no_watchers: bool, host: &mut ShellHost) {
    if is_desktop_widgets_disabled_from_env(no_desktop_widgets) || no_watchers {
        return;
    }
    let coord = DesktopWidgetCoordinator::from_paths(
        false,
        CoordinatorPaths {
            config_path: default_config_path(),
            grants_path: default_grants_store_path(),
            bundled_dir: discover_bundled_extensions_dir(),
            user_dir: discover_user_extensions_dir(),
        },
    );
    host.set_desktop_widgets(Arc::new(Mutex::new(coord)));
}
