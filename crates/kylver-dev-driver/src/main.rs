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
    #[arg(long, conflicts_with_all=["list","files","select","socket"])]
    stdio: bool,
    #[arg(long,conflicts_with_all=["list","select","files"],help="Start a private headless compositor with two disposable clients")]
    isolated: bool,
    #[arg(long, conflicts_with_all=["list","files","select"])]
    socket: Option<PathBuf>,
    #[arg(long, conflicts_with_all=["isolated", "check_views", "list", "files", "select"],
          help="Allow offline clients to request remote ranking through this private broker socket")]
    decisions_socket: Option<PathBuf>,
    #[arg(
        long,
        conflicts_with_all = ["files", "list", "select", "stdio", "socket", "isolated"],
        help = "Check production launcher selection and Settings HDR drafts"
    )]
    check_views: bool,
    #[arg(required_unless_present_any = ["check_views", "stdio", "socket"])]
    files: Vec<PathBuf>,
}

fn main() -> Result<()> {
    let options = Options::parse();
    isolation::run(|| {
        if options.stdio {
            return kylver_dev_driver::session::stdio(options.isolated, options.decisions_socket);
        }
        if let Some(path) = &options.socket {
            return kylver_dev_driver::session::socket(
                path,
                options.isolated,
                options.decisions_socket,
            );
        }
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
