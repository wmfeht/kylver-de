// SPDX-License-Identifier: MIT

use std::{env, io, path::PathBuf};

use anyhow::{Context, Result, ensure};
use kylver_compositor::{BackendKind, CompositorConfig, HeadlessHandle, spawn_headless};
use kylver_core::WindowId;
use kylver_protocol::automation::{FrameError, read_frame, write_frame};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    window: u64,
    revision: u64,
    dry_run: bool,
    keys: Vec<(u32, bool)>,
}

fn config() -> Result<CompositorConfig> {
    let args = env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    ensure!(
        args.len() == 4 && args.iter().all(|a| a.is_absolute()),
        "expected absolute Wayland and control socket paths, layouts and workflows directories"
    );
    Ok(CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(
            args[0]
                .to_str()
                .context("invalid Wayland socket path")?
                .to_owned(),
        ),
        control_socket: Some(args[1].clone()),
        layouts_dir: Some(args[2].clone()),
        workflows_dir: Some(args[3].clone()),
        ..CompositorConfig::default()
    })
}

fn serve(host: &HeadlessHandle) -> Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    loop {
        let accepted = match read_frame::<Batch>(&mut input, 4096) {
            Ok(Some(batch)) => host.send_window_keys(
                WindowId(batch.window),
                batch.revision,
                batch.dry_run,
                batch.keys,
            )?,
            Ok(None) => return Ok(()),
            Err(FrameError::Malformed) => false,
            Err(error) => return Err(error.into()),
        };
        let status = if accepted { "accepted" } else { "blocked" };
        write_frame(&mut output, &json!({"status":status}), 128)?;
    }
}

fn main() -> Result<()> {
    let host = spawn_headless(config()?)?;
    serve(&host)?;
    host.stop()
}
