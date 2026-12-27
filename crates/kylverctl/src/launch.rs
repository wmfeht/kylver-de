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

pub(crate) const OFFLOAD_ENV_VARS: [&str; 5] = [
    "DRI_PRIME",
    "__NV_PRIME_RENDER_OFFLOAD",
    "__GLX_VENDOR_LIBRARY_NAME",
    "__VK_LAYER_NV_optimus",
    "__NV_PRIME_RENDER_OFFLOAD_PROVIDER",
];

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
    mode: LaunchGpuMode,
    program: &str,
    args: &[String],
    env_overrides: &[(&'static str, String)],
) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args);
    if mode == LaunchGpuMode::Igpu {
        for key in OFFLOAD_ENV_VARS {
            cmd.env_remove(key);
        }
    }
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

    let mut cmd = build_launch_command(options.gpu, program, args, &env_overrides);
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
    use kylver_protocol::ipc::{GpuDeviceClass, GpuRole};

    use super::*;
    use crate::cli::{Cli, Command};

    #[derive(Clone, Copy)]
    enum SampleGpu {
        Igpu,
        AmdDgpu,
        NvidiaDgpu,
    }

    fn sample_gpu(kind: SampleGpu) -> GpuSummary {
        let (card, render, pci, driver, name, role, class) = match kind {
            SampleGpu::Igpu => (
                "/dev/dri/card0",
                "/dev/dri/renderD128",
                "0000:00:02.0",
                "i915",
                "Intel Iris Xe",
                GpuRole::PrimaryRender,
                GpuDeviceClass::Integrated,
            ),
            SampleGpu::AmdDgpu => (
                "/dev/dri/card1",
                "/dev/dri/renderD129",
                "0000:01:00.0",
                "amdgpu",
                "AMD Radeon RX 7700S",
                GpuRole::Dormant,
                GpuDeviceClass::Discrete,
            ),
            SampleGpu::NvidiaDgpu => (
                "/dev/dri/card1",
                "/dev/dri/renderD129",
                "0000:01:00.0",
                "nvidia-drm",
                "NVIDIA GeForce RTX 4060",
                GpuRole::SecondaryDisplay,
                GpuDeviceClass::Discrete,
            ),
        };
        let (presentation_tier, explicit_sync, connected_outputs) = match role {
            GpuRole::PrimaryRender => (Some("local".to_owned()), true, vec!["eDP-1".to_owned()]),
            GpuRole::SecondaryDisplay => (
                Some("gpu-blit".to_owned()),
                true,
                vec!["HDMI-A-1".to_owned()],
            ),
            GpuRole::Dormant => (None, false, Vec::new()),
        };
        GpuSummary {
            card_path: card.to_owned(),
            render_path: Some(render.to_owned()),
            pci_bus_id: Some(pci.to_owned()),
            driver: driver.to_owned(),
            adapter_name: Some(name.to_owned()),
            role,
            device_class: class,
            presentation_tier,
            explicit_sync,
            connected_outputs,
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
    fn parses_launch_with_double_dash_separator_stripped() {
        let cli = Cli::try_parse_from([
            "kylverctl",
            "launch",
            "--gpu",
            "igpu",
            "--",
            "env",
            "--version",
        ])
        .expect("parse launch with --");
        assert_eq!(
            cli.command,
            Command::Launch(LaunchOptions {
                gpu: LaunchGpuMode::Igpu,
                command: vec!["env".to_owned(), "--version".to_owned()],
            })
        );
    }

    #[test]
    fn igpu_launch_command_explicitly_removes_offload_env_vars() {
        let cmd = build_launch_command(LaunchGpuMode::Igpu, "true", &[], &[]);
        let envs: std::collections::HashMap<_, _> = cmd.get_envs().collect();
        for key in OFFLOAD_ENV_VARS {
            assert_eq!(
                envs.get(std::ffi::OsStr::new(key)),
                Some(&None),
                "expected {key} to be explicitly removed for --gpu igpu"
            );
        }
    }

    #[test]
    fn emit_launch_error_formats_json_and_text() {
        let mut json_buf = Vec::new();
        assert_eq!(
            emit_launch_error(&mut json_buf, true, "no discrete GPU"),
            ExitCode::FAILURE
        );
        let parsed: serde_json::Value =
            serde_json::from_slice(&json_buf).expect("valid json error payload");
        assert_eq!(parsed["status"], "err");
        assert_eq!(parsed["message"], "no discrete GPU");

        let mut text_buf = Vec::new();
        assert_eq!(
            emit_launch_error(&mut text_buf, false, "no discrete GPU"),
            ExitCode::FAILURE
        );
        let text = String::from_utf8(text_buf).expect("utf8 error");
        assert!(text.contains("no discrete GPU"), "got: {text}");
    }

    #[test]
    fn env_for_gpu_mode_handles_nvidia_mesa_and_single_gpu() {
        let igpu = sample_gpu(SampleGpu::Igpu);
        assert!(
            env_for_gpu_mode(LaunchGpuMode::Igpu, std::slice::from_ref(&igpu))
                .expect("igpu")
                .is_empty()
        );
        assert!(env_for_gpu_mode(LaunchGpuMode::Dgpu, std::slice::from_ref(&igpu)).is_err());

        let mesa = env_for_gpu_mode(
            LaunchGpuMode::Dgpu,
            &[igpu.clone(), sample_gpu(SampleGpu::AmdDgpu)],
        )
        .expect("mesa offload");
        assert_eq!(mesa, vec![("DRI_PRIME", "pci-0000_01_00_0".to_owned())]);

        let nv = env_for_gpu_mode(
            LaunchGpuMode::Dgpu,
            &[igpu, sample_gpu(SampleGpu::NvidiaDgpu)],
        )
        .expect("nvidia offload");
        assert_eq!(nv.len(), 4);
        assert!(nv.contains(&("__NV_PRIME_RENDER_OFFLOAD", "1".to_owned())));
        assert!(nv.contains(&("__GLX_VENDOR_LIBRARY_NAME", "nvidia".to_owned())));
    }
}
