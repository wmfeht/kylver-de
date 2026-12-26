// SPDX-License-Identifier: MIT

//! Standalone GPU-free Kylver Desktop Settings binary (`kylver-settings`).

use clap::Parser;
use tracing_subscriber::EnvFilter;

/// Kylver Desktop Settings — standalone GPU-free Wayland application.
#[derive(Debug, Parser)]
#[command(name = "kylver-settings", version, about)]
struct Cli {
    /// Optional settings page or deep-link to open (e.g. `displays`, `hdr`, `displays#hdr:DP-1`,
    /// `appearance`, `bar`, `launcher`, `notifications`, `keybinds`, `extensions`, `input`,
    /// `audio`, `network`, `bluetooth`, `power-lock`, `startup`, `system`, `about`).
    page: Option<String>,

    /// Optional settings page or deep-link specified via `--page <PAGE>` flag (overrides positional `page`).
    #[arg(long = "page", value_name = "PAGE")]
    page_flag: Option<String>,
}

fn main() -> anyhow::Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .with_target(false)
        .try_init();

    let cli = Cli::parse();
    let target_page = cli.page_flag.as_deref().or(cli.page.as_deref());

    match kylver_settings::focus_existing(target_page) {
        kylver_settings::FocusAttempt::Focused => return Ok(()),
        kylver_settings::FocusAttempt::NotRunning => {}
        kylver_settings::FocusAttempt::Failed(reason) => anyhow::bail!("{reason}"),
    }

    kylver_settings::run_settings(target_page)
}
