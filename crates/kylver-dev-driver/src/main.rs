// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use kylver_dev_driver::{isolation, scenario, session};

#[derive(Parser)]
struct Options {
    #[arg(long, help = "Preflight all files and list selected variants")]
    list: bool,
    #[arg(long)]
    select: Option<String>,
    #[arg(long, conflicts_with_all=["list","files","select","socket"])]
    stdio: bool,
    #[arg(long,conflicts_with_all=["list","select","files"],help="Start a private headless compositor with disposable Wayland clients")]
    isolated: bool,
    #[arg(
        long,
        requires = "isolated",
        conflicts_with_all = ["check_views", "decisions_socket", "list", "select", "files"],
        value_parser = clap::value_parser!(u8).range(2..=4),
        default_value_t = 2,
        help = "Number of disposable Wayland clients for --isolated (2 to 4)"
    )]
    clients: u8,
    #[arg(
        long,
        requires = "isolated",
        conflicts_with_all = ["check_views", "decisions_socket", "list", "select", "files"],
        help = "Launch a sandboxed application on the private Wayland display"
    )]
    app: Option<session::App>,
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
        let host = if options.isolated {
            session::Host::Isolated {
                clients: options.clients,
                app: options.app,
            }
        } else {
            session::Host::Offline {
                decisions_socket: options.decisions_socket,
            }
        };
        if options.stdio {
            return session::stdio(host);
        }
        if let Some(path) = &options.socket {
            return session::socket(path, host);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_app_requires_an_isolated_session_and_known_application() {
        for args in [
            &["--stdio", "--app", "zenity"][..],
            &["--isolated", "--app", "/usr/bin/zenity", "--stdio"],
            &["--check-views", "--app", "zenity"],
            &[
                "--stdio",
                "--app",
                "zenity",
                "--decisions-socket",
                "private",
            ],
            &["--list", "--app", "zenity", "file"],
        ] {
            assert!(Options::try_parse_from(["driver"].iter().chain(args)).is_err());
        }
        let args = Options::try_parse_from([
            "driver",
            "--isolated",
            "--app",
            "zenity",
            "--clients",
            "4",
            "--stdio",
        ])
        .expect("supported fixture");
        assert!(matches!(args.app, Some(session::App::Zenity)));
        assert_eq!(args.clients, 4);
    }
}
