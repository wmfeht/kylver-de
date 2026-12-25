// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use clap::builder::TypedValueParser;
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
        value_parser = clap::value_parser!(u8).range(0..=4),
        requires_if("0", "application"),
        requires_if("1", "application"),
        default_value_t = 2,
        help = "Disposable clients for --isolated (2 to 4, or 0 to 4 with an application)"
    )]
    clients: u8,
    #[arg(
        long,
        requires = "isolated",
        conflicts_with_all = ["check_views", "decisions_socket", "list", "select", "files"],
        group = "application",
        help = "Launch a sandboxed application on the private Wayland display"
    )]
    app: Option<session::App>,
    #[arg(
        long, requires = "isolated", group = "application",
        value_parser = clap::builder::PathBufValueParser::new().try_map(|path: PathBuf| {
            path.is_absolute().then_some(path).ok_or("expected an absolute path")
        }),
        help = "Launch a Wayland executable inside the disposable sandbox"
    )]
    app_exec: Option<PathBuf>,
    #[arg(
        long,
        requires = "app_exec",
        conflicts_with = "app",
        help = "Add Firefox with a private profile and offline form"
    )]
    with_firefox: bool,
    #[arg(
        long, requires = "app_exec", conflicts_with = "app",
        value_parser = clap::builder::PathBufValueParser::new().try_map(|path: PathBuf| {
            path.is_absolute().then_some(path).ok_or("expected an absolute path")
        }),
        help = "Add Kylver Settings from an absolute executable path"
    )]
    with_settings: Option<PathBuf>,
    #[arg(
        long,
        requires = "app_exec",
        help = "Pass one literal argument (repeatable, use --app-arg=--flag for flags)"
    )]
    app_arg: Vec<std::ffi::OsString>,
    #[arg(
        long,
        requires = "app_exec",
        help = "Provide a sample directory tree in /tmp/Demo inside the sandbox"
    )]
    demo_files: bool,
    #[arg(
        long,
        requires = "demo_files",
        help = "Add a temporary writable copy of the demo files at /tmp/Workspace"
    )]
    writable_demo: bool,
    #[arg(
        long,
        requires = "writable_demo",
        help = "Verify a sample project change after the application exits"
    )]
    verify_demo: Option<session::DemoCheck>,
    #[arg(
        long, requires_all = ["isolated", "stdio", "application"],
        conflicts_with_all = ["socket", "files", "check_views", "decisions_socket", "list", "select"],
        value_parser = clap::builder::PathBufValueParser::new().try_map(|path: PathBuf| {
            (path.is_absolute() && path.extension().is_some_and(|ext| ext == "mp4"))
                .then_some(path).ok_or("expected an absolute .mp4 path")
        }),
        help = "Record bound application windows to a new MP4 in a private directory (--clients 0)"
    )]
    record: Option<PathBuf>,
    #[arg(long, conflicts_with_all=["list","files","select"])]
    socket: Option<PathBuf>,
    #[arg(long, conflicts_with_all=["isolated", "check_views", "list", "files", "select"],
          help="Allow offline clients to request remote ranking through this private broker socket")]
    decisions_socket: Option<PathBuf>,
    #[arg(
        long,
        value_enum,
        default_value_t = ViewArg::Bar,
        conflicts_with_all = ["isolated", "check_views", "list", "files", "select"],
        help = "Interactive offline view to host for --stdio or --socket"
    )]
    view: ViewArg,
    #[arg(
        long,
        conflicts_with_all = ["isolated", "check_views", "list", "files", "select"],
        help = "Theme preset slug for offline interactive sessions"
    )]
    theme: Option<String>,
    #[arg(
        long,
        value_enum,
        conflicts_with_all = ["isolated", "check_views", "list", "files", "select"],
        help = "Pinned launcher layout (list or grid) for --view launcher"
    )]
    launcher_pins: Option<PinsArg>,
    #[arg(
        long,
        conflicts_with_all = ["isolated", "check_views", "list", "files", "select"],
        help = "Settings page target (e.g. displays#hdr:DP-1) for --view settings"
    )]
    settings_target: Option<String>,
    #[arg(
        long,
        conflicts_with_all = ["isolated", "check_views", "list", "files", "select"],
        help = "Ordinary Luau modal extension id or command alias for --view modal"
    )]
    modal_id: Option<String>,
    #[arg(
        long,
        conflicts_with_all = ["files", "list", "select", "stdio", "socket", "isolated"],
        help = "Check production launcher selection and Settings HDR drafts"
    )]
    check_views: bool,
    #[arg(required_unless_present_any = ["check_views", "stdio", "socket"])]
    files: Vec<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum ViewArg {
    Bar,
    Launcher,
    Settings,
    Modal,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum PinsArg {
    List,
    Grid,
}

impl Options {
    fn applications(&self) -> Vec<session::App> {
        let Some(path) = &self.app_exec else {
            return self.app.clone().into_iter().collect();
        };
        let demo_files = if self.writable_demo {
            session::DemoFiles::Workspace(self.verify_demo)
        } else if self.demo_files {
            session::DemoFiles::ReadOnly
        } else {
            session::DemoFiles::None
        };
        let mut apps = vec![session::App::Executable {
            path: path.clone(),
            args: self.app_arg.clone(),
            demo_files,
        }];
        if self.with_firefox {
            apps.push(session::App::Executable {
                path: "/usr/bin/firefox".into(),
                args: [
                    "--no-remote",
                    "--profile",
                    "/tmp/profile",
                    "file:///tmp/Demo/index.html",
                ]
                .into_iter()
                .map(Into::into)
                .collect(),
                demo_files: session::DemoFiles::ReadOnly,
            });
        }
        if let Some(path) = &self.with_settings {
            apps.push(session::App::Executable {
                path: path.clone(),
                args: Vec::new(),
                demo_files: session::DemoFiles::None,
            });
        }
        apps
    }
    fn offline_options(&self) -> Result<session::OfflineOptions> {
        anyhow::ensure!(
            self.modal_id.is_none() || self.view == ViewArg::Modal,
            "--modal-id requires --view modal"
        );
        anyhow::ensure!(
            self.settings_target.is_none() || self.view == ViewArg::Settings,
            "--settings-target requires --view settings"
        );
        anyhow::ensure!(
            self.launcher_pins.is_none() || self.view == ViewArg::Launcher,
            "--launcher-pins requires --view launcher"
        );
        let launcher_pins = self.launcher_pins.map(|p| match p {
            PinsArg::List => scenario::LauncherPins::List,
            PinsArg::Grid => scenario::LauncherPins::Grid,
        });
        let view = match self.view {
            ViewArg::Bar => scenario::View::Bar,
            ViewArg::Launcher => scenario::View::Launcher {
                pins: launcher_pins,
            },
            ViewArg::Settings => scenario::View::Settings {
                target: self.settings_target.clone(),
            },
            ViewArg::Modal => scenario::View::Modal {
                id: self
                    .modal_id
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("--view modal requires --modal-id"))?,
            },
        };
        let offline = session::OfflineOptions {
            decisions_socket: self.decisions_socket.clone(),
            view,
            theme: self.theme.clone(),
            launcher_pins,
        };
        if self.stdio || self.socket.is_some() {
            offline.validate()?;
        }
        Ok(offline)
    }
}

fn main() -> Result<()> {
    let options = Options::parse();
    isolation::run(|| {
        let host = if options.isolated {
            session::Host::Isolated {
                clients: options.clients,
                apps: options.applications(),
            }
        } else {
            session::Host::Offline(options.offline_options()?)
        };
        if let Some(output) = options.record {
            return session::record_stdio(host, output);
        }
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
        scenario::run_files(&options.files, options.select.as_deref(), options.list)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_requires_an_isolated_stdio_app_and_an_absolute_mp4() {
        let opts = ["driver", "--record", "/private/movie.mp4"];
        for extra in [
            &["--stdio"][..],
            &["--stdio", "--isolated"],
            &["--socket", "/path", "--isolated", "--app", "zenity"],
        ] {
            assert!(
                Options::try_parse_from(opts.iter().chain(extra)).is_err(),
                "{extra:?}"
            );
        }
        let args = [
            "driver",
            "--isolated",
            "--stdio",
            "--clients",
            "0",
            "--app",
            "zenity",
            "--record",
        ];
        for path in ["movie.mp4", "/private/image.png", "/private/movie.mp4"] {
            assert_eq!(
                Options::try_parse_from(args.into_iter().chain([path])).is_ok(),
                path == opts[2]
            );
        }
    }

    #[test]
    fn isolated_app_alone_requires_explicit_application() {
        for clients in ["0", "1"] {
            let args = ["driver", "--stdio", "--isolated", "--clients", clients];
            assert!(Options::try_parse_from(args).is_err());
            assert!(Options::try_parse_from(args.into_iter().chain(["--app", "zenity"])).is_ok());
            assert!(
                Options::try_parse_from(args.into_iter().chain(["--app-exec", "/opt/strata"]))
                    .is_ok()
            );
        }
    }

    #[test]
    fn isolated_app_executable_arguments_require_operator_selection() {
        for args in [
            &["--app-exec", "/usr/bin/zenity"][..],
            &["--isolated", "--app-exec", "zenity"],
            &[
                "--isolated",
                "--app-exec",
                "/usr/bin/zenity",
                "--app",
                "zenity",
            ],
            &["--isolated", "--app-arg", "hello"],
            &["--isolated", "--demo-files"],
            &["--isolated", "--app-exec", "/opt/strata", "--writable-demo"],
        ] {
            assert!(Options::try_parse_from(["driver", "--stdio"].iter().chain(args)).is_err());
        }
        let args = Options::try_parse_from([
            "driver",
            "--stdio",
            "--isolated",
            "--app-exec",
            "/opt/strata",
            "--app-arg=--open",
            "--app-arg",
            "/tmp/Demo/a b",
            "--demo-files",
            "--writable-demo",
        ])
        .expect("sandboxed executable");
        assert_eq!(args.app_arg, ["--open", "/tmp/Demo/a b"]);
        assert!(args.demo_files && args.writable_demo);
    }

    #[test]
    fn isolated_app_companions_require_an_operator_executable() {
        let args = ["driver", "--stdio", "--isolated"];
        for extra in [
            &["--with-firefox"][..],
            &["--with-settings", "/app/settings"],
            &["--app", "zenity", "--with-firefox"],
            &["--app", "zenity", "--with-settings", "/app/settings"],
            &["--app-exec", "/app/main", "--with-settings", "settings"],
        ] {
            assert!(Options::try_parse_from(args.iter().chain(extra)).is_err());
        }
        let options = Options::try_parse_from(args.into_iter().chain([
            "--app-exec",
            "/app/main",
            "--with-settings",
            "/app/settings",
            "--with-firefox",
            "--demo-files",
            "--writable-demo",
        ]))
        .expect("application group");
        let apps = options.applications();
        let names = apps
            .iter()
            .map(|app| match app {
                session::App::Executable { path, .. } => path.to_str().expect("path"),
                _ => panic!("expected an executable"),
            })
            .collect::<Vec<_>>();
        assert_eq!(names, ["/app/main", "/usr/bin/firefox", "/app/settings"]);
        assert!(matches!(
            apps[1],
            session::App::Executable {
                demo_files: session::DemoFiles::ReadOnly,
                ..
            }
        ));
        assert!(matches!(
            apps[2],
            session::App::Executable {
                demo_files: session::DemoFiles::None,
                ..
            }
        ));
    }

    #[test]
    fn isolated_app_verification_requires_a_writable_workspace() {
        let args = [
            "driver",
            "--stdio",
            "--isolated",
            "--app-exec",
            "/opt/strata",
            "--demo-files",
        ];
        let verify = ["--verify-demo", "create"];
        assert!(Options::try_parse_from(args.into_iter().chain(verify)).is_err());
        let writable = args.into_iter().chain(["--writable-demo"]);
        for mode in ["create", "rename", "unknown"] {
            let options = Options::try_parse_from(writable.clone().chain(["--verify-demo", mode]));
            assert_eq!(options.is_ok(), mode != "unknown");
        }
    }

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
