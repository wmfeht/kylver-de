// SPDX-License-Identifier: MIT

mod audio;
mod encoder_probe;
mod libav;
mod session;

use std::os::unix::net::UnixStream;
use std::process::ExitCode;

use clap::Parser;
use kylver_protocol::recorder::RecorderGpuInfo;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "kylver-recorder",
    version,
    about = "Out-of-process screen recorder for kylver-de"
)]
struct Cli {
    #[arg(long)]
    ipc_fd: Option<i32>,
    #[arg(long)]
    probe: bool,
    #[arg(long)]
    render_node: Option<String>,
    #[arg(long)]
    nvidia: bool,
    #[arg(long)]
    software: bool,
    #[arg(long)]
    mock: bool,
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

fn main() -> ExitCode {
    init_tracing();
    let cli = Cli::parse();
    let gpu = RecorderGpuInfo {
        render_node_path: cli.render_node,
        is_nvidia: cli.nvidia,
        is_software: cli.software,
    };

    if cli.probe {
        let result = encoder_probe::probe_system(&gpu);
        match serde_json::to_string(&result) {
            Ok(json) => {
                println!("{json}");
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                eprintln!("failed to serialize probe result: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    let Some(raw_fd) = cli.ipc_fd else {
        eprintln!("--ipc-fd is required unless --probe is specified");
        return ExitCode::FAILURE;
    };

    let owned = match libav::adopt_inherited_fd(raw_fd) {
        Ok(fd) => fd,
        Err(err) => {
            eprintln!("failed to adopt --ipc-fd {raw_fd}: {err}");
            return ExitCode::FAILURE;
        }
    };
    let stream = UnixStream::from(owned);
    libav::lower_process_nice(5);

    if let Err(err) = session::run_session(stream, gpu, cli.mock) {
        tracing::error!(error = %err, "kylver-recorder session failed");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
