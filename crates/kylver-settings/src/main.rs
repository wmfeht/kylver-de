//! Standalone GPU-free Kylver Desktop Settings binary (`kylver-settings`).

use clap::Parser;
use tracing_subscriber::EnvFilter;

/// Kylver Desktop Settings — standalone GPU-free Wayland application.
#[derive(Debug, Parser)]
#[command(name = "kylver-settings", version, about)]
struct Cli {
    /// Optional settings page to open (`appearance`, `bar`, `launcher`, `notifications`,
    /// `keybinds`, `extensions`, `system`, `about`).
    page: Option<String>,
}

fn main() -> anyhow::Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .with_target(false)
        .try_init();

    let cli = Cli::parse();

    if kylver_settings::try_focus_existing(cli.page.as_deref()) {
        return Ok(());
    }

    kylver_settings::run_settings(cli.page.as_deref())
}
