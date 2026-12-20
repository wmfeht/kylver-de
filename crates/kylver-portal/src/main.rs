// SPDX-License-Identifier: MIT

//! Binary entrypoint for the standalone `kylver-portal` XDG Desktop Portal backend.

use anyhow::Result;
use clap::Parser;
use kylver_portal::{Cli, init_tracing, run};

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    init_tracing(cli.verbose);
    run(&cli).await
}
