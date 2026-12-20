// SPDX-License-Identifier: MIT

//! Thin binary entry point for `kylver-de` workspace `xtask` installer and packaging commands.

use anyhow::Result;

fn main() -> Result<()> {
    xtask::run_cli()
}
