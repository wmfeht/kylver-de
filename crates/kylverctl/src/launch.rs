// SPDX-License-Identifier: MIT

use std::io::Write;
use std::path::Path;
use std::process::{Command, ExitCode};

use clap::{Args, ValueEnum};
use kylver_protocol::ipc::{
    CompositorSnapshot, ControlRequest, ControlResponse, GpuSummary,
    resolve_discrete_gpu_offload_env, send_request,
};

use crate::format::{format_error_response, format_transport_error};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum LaunchGpuMode {
    #[default]
    Dgpu,
    Igpu,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct LaunchOptions {
    #[arg(long, value_enum, default_value_t = LaunchGpuMode::Dgpu)]
    pub gpu: LaunchGpuMode,

    #[arg(
        required = true,
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "COMMAND"
    )]
    pub command: Vec<String>,
}

pub(crate) fn env_for_gpu_mode(
    mode: LaunchGpuMode,
    gpus: &[GpuSummary],
) -> Result<Vec<(&'static str, String)>, String> {
    match mode {
        LaunchGpuMode::Igpu => Ok(Vec::new()),
        LaunchGpuMode::Dgpu => resolve_discrete_gpu_offload_env(gpus),
    }
}

pub(crate) fn build_launch_command(
    program: &str,
    args: &[String],
    env_overrides: &[(&'static str, String)],
) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args);
    for (key, value) in env_overrides {
        cmd.env(key, value);
    }
    cmd
}

pub(crate) fn execute(
    options: &LaunchOptions,
    socket_path: &Path,
    json: bool,
    err: &mut impl Write,
) -> ExitCode {
    let Some((program, args)) = options.command.split_first() else {
        return emit_launch_error(err, json, "launch requires a command to run");
    };

    let env_overrides = match resolve_env_for_launch(options.gpu, socket_path, json, err) {
        Ok(vars) => vars,
        Err(code) => return code,
    };

    let mut cmd = build_launch_command(program, args, &env_overrides);
    match cmd.status() {
        Ok(status) => exit_code_from_status(status),
        Err(spawn_err) => emit_launch_error(
            err,
            json,
            &format!("failed to launch `{program}`: {spawn_err}"),
        ),
    }
}

fn resolve_env_for_launch(
    gpu_mode: LaunchGpuMode,
    socket_path: &Path,
    json: bool,
    err: &mut impl Write,
) -> Result<Vec<(&'static str, String)>, ExitCode> {
    if gpu_mode == LaunchGpuMode::Igpu {
        return Ok(Vec::new());
    }
    let gpus = query_gpus(socket_path, json, err)?;
    env_for_gpu_mode(gpu_mode, &gpus).map_err(|msg| emit_launch_error(err, json, &msg))
}

fn exit_code_from_status(status: std::process::ExitStatus) -> ExitCode {
    status.code().map_or(ExitCode::FAILURE, |code| {
        ExitCode::from(u8::try_from(code).unwrap_or(1))
    })
}

fn emit_launch_error(err: &mut impl Write, json: bool, msg: &str) -> ExitCode {
    let payload = ControlResponse::err(msg);
    let _ = writeln!(err, "{}", format_error_response(&payload, json));
    ExitCode::FAILURE
}

fn query_gpus(
    socket_path: &Path,
    json: bool,
    err: &mut impl Write,
) -> Result<Vec<GpuSummary>, ExitCode> {
    let response = match send_request(socket_path, &ControlRequest::Status) {
        Ok(resp) => resp,
        Err(ipc_err) => {
            let rendered = format_transport_error(&ipc_err, json);
            let _ = writeln!(err, "{rendered}");
            return Err(ExitCode::FAILURE);
        }
    };
    let ControlResponse::Ok {
        data: Some(data), ..
    } = response
    else {
        let rendered = format_error_response(&response, json);
        let _ = writeln!(err, "{rendered}");
        return Err(ExitCode::FAILURE);
    };
    serde_json::from_value::<CompositorSnapshot>(data)
        .map(|snap| snap.gpus)
        .map_err(|decode_err| {
            let payload =
                ControlResponse::err(format!("invalid compositor status payload: {decode_err}"));
            let _ = writeln!(err, "{}", format_error_response(&payload, json));
            ExitCode::FAILURE
        })
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use kylver_protocol::ipc::GpuRole;

    use super::*;
    use crate::cli::{Cli, Command};

    fn igpu() -> GpuSummary {
        GpuSummary {
            card_path: "/dev/dri/card0".to_owned(),
            render_path: Some("/dev/dri/renderD128".to_owned()),
            pci_bus_id: Some("0000:00:02.0".to_owned()),
            driver: "i915".to_owned(),
            adapter_name: Some("Intel Iris Xe".to_owned()),
            role: GpuRole::PrimaryRender,
            presentation_tier: Some("local".to_owned()),
            explicit_sync: true,
            connected_outputs: vec!["eDP-1".to_owned()],
        }
    }

    fn amd_dgpu() -> GpuSummary {
        GpuSummary {
            card_path: "/dev/dri/card1".to_owned(),
            render_path: Some("/dev/dri/renderD129".to_owned()),
            pci_bus_id: Some("0000:01:00.0".to_owned()),
            driver: "amdgpu".to_owned(),
            adapter_name: Some("AMD Radeon RX 7700S".to_owned()),
            role: GpuRole::Dormant,
            presentation_tier: None,
            explicit_sync: false,
            connected_outputs: Vec::new(),
        }
    }

    fn nvidia_dgpu() -> GpuSummary {
        GpuSummary {
            card_path: "/dev/dri/card1".to_owned(),
            render_path: Some("/dev/dri/renderD129".to_owned()),
            pci_bus_id: Some("0000:01:00.0".to_owned()),
            driver: "nvidia-drm".to_owned(),
            adapter_name: Some("NVIDIA GeForce RTX 4060".to_owned()),
            role: GpuRole::SecondaryDisplay,
            presentation_tier: Some("gpu-blit".to_owned()),
            explicit_sync: true,
            connected_outputs: vec!["HDMI-A-1".to_owned()],
        }
    }

    #[test]
    fn parses_launch_dgpu_arguments_with_passthrough_flags() {
        let cli = Cli::try_parse_from(["kylverctl", "launch", "--gpu", "dgpu", "glxinfo", "-B"])
            .expect("parse launch command");
        assert_eq!(
            cli.command,
            Command::Launch(LaunchOptions {
                gpu: LaunchGpuMode::Dgpu,
                command: vec!["glxinfo".to_owned(), "-B".to_owned()],
            })
        );
        assert!(cli.to_request().is_none());
    }

    #[test]
    fn env_for_gpu_mode_handles_nvidia_mesa_and_single_gpu() {
        assert!(
            env_for_gpu_mode(LaunchGpuMode::Igpu, &[igpu()])
                .expect("igpu")
                .is_empty()
        );
        assert!(env_for_gpu_mode(LaunchGpuMode::Dgpu, &[igpu()]).is_err());

        let mesa =
            env_for_gpu_mode(LaunchGpuMode::Dgpu, &[igpu(), amd_dgpu()]).expect("mesa offload");
        assert_eq!(mesa, vec![("DRI_PRIME", "pci-0000_01_00_0".to_owned())]);

        let nv = env_for_gpu_mode(LaunchGpuMode::Dgpu, &[igpu(), nvidia_dgpu()])
            .expect("nvidia offload");
        assert_eq!(nv.len(), 4);
        assert!(nv.contains(&("__NV_PRIME_RENDER_OFFLOAD", "1".to_owned())));
        assert!(nv.contains(&("__GLX_VENDOR_LIBRARY_NAME", "nvidia".to_owned())));
    }
}
