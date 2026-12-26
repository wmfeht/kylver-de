// SPDX-License-Identifier: MIT

use clap::Parser;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "kylver-settings", version, about)]
struct Cli {
    page: Option<String>,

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
