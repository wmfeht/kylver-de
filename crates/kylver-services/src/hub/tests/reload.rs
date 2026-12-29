// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn reload_config_salvages_valid_fields_on_schema_error_and_preserves_on_syntax_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = ServicePaths::in_dir(dir.path());
    let shell_toml = paths.shell_config.clone().expect("shell config path");
    fs::create_dir_all(shell_toml.parent().expect("parent")).expect("mkdir");
    let hub = ServiceHub::with_paths(paths);

    fs::write(
        &shell_toml,
        "[bar]\nposition = \"diagonal\"\n[launcher]\nbackdrop_dim = 60\n[notifications]\nmuted_apps = [\"Slack\"]\n",
    )
    .expect("write schema-invalid shell.toml");
    let salvaged = hub.reload_config();
    assert_eq!(
        (
            salvaged.bar.position,
            salvaged.launcher.backdrop_dim,
            salvaged.notifications.muted_apps.as_slice(),
        ),
        (BarPosition::Top, 60, &["Slack".to_owned()][..])
    );

    fs::write(&shell_toml, "[[[broken").expect("write syntax-invalid shell.toml");
    assert_eq!(hub.reload_config(), salvaged);
    hub.stop();
}
