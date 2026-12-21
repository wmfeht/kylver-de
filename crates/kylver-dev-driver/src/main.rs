// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use kylver_dev_driver::{isolation, scenario};

#[derive(Parser)]
struct Options {
    #[arg(long, help = "Preflight all files and list selected variants")]
    list: bool,
    #[arg(long)]
    select: Option<String>,
    #[arg(
        long,
        conflicts_with_all = ["files", "list", "select"],
        help = "Check production launcher selection and Settings HDR drafts"
    )]
    check_views: bool,
    #[arg(required_unless_present = "check_views")]
    files: Vec<PathBuf>,
}

fn main() -> Result<()> {
    let options = Options::parse();
    isolation::run(|| {
        if options.check_views {
            println!("{}", kylver_dev_driver::views::check()?);
            return Ok(());
        }
        for run in scenario::load(&options.files, options.select.as_deref())? {
            if options.list {
                println!("{}", run.name());
            } else {
                kylver_dev_driver::replay::execute(&run)?;
                println!("{} passed", run.name());
            }
        }
        Ok(())
    })
}
