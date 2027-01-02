// SPDX-License-Identifier: MIT

use anyhow::Result;
use kylver_plugin_preview::cli::parse_cli;
use kylver_plugin_preview::headless::run_headless;
use kylver_plugin_preview::wayland_app::run_wayland_preview;
use tracing_subscriber::EnvFilter;

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(
            "kylver_plugin_preview=info,kylver_shell_core=warn,kylver_shell_ui=warn,kylver_luau=info",
        )
    });
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

fn main() -> Result<()> {
    init_tracing();
    let Some(cli) = parse_cli(std::env::args().skip(1).collect())? else {
        return Ok(());
    };
    if cli.headless.is_active() || cli.trace_out.is_some() {
        run_headless(&cli)
    } else {
        run_wayland_preview(&cli)
    }
}
