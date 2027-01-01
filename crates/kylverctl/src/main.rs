// SPDX-License-Identifier: MIT

mod cli;
mod doctor;
mod drive;
mod format;
mod launch;
mod login_manager;
mod plugin;
mod shell_control;
#[cfg(test)]
mod tests;
mod update;

use std::io::{self, Write};
use std::process::ExitCode;

use clap::Parser;
use kylver_protocol::ipc::{ControlResponse, send_request};

use crate::cli::{
    Cli, Command, HdrSubcommand, PatchSetSpec, ShellSubcommand, SocketPatchIpc, StdProcessRunner,
    format_calibrate_report, format_verify_report, run_calibrate, run_verify, validate_patch_spec,
};
use crate::doctor::{DoctorContext, run_doctor};
use crate::format::{
    format_doctor_report, format_error_response, format_response, format_shell_status_report,
    format_transport_error,
};
use crate::shell_control::{
    ShellControlEnv, StdSystemdClient, SystemdClient, query_shell_status, set_shell_enabled,
};

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut stdout = io::stdout();
    let mut stderr = io::stderr().lock();
    execute(&cli, &mut stdout, &mut stderr)
}

fn execute(cli: &Cli, out: &mut impl Write, err: &mut impl Write) -> ExitCode {
    if let Some(code) = execute_local_command(cli, out, err) {
        return code;
    }

    let socket_path = cli.socket_path();
    let Some(request) = cli.to_request() else {
        let _ = writeln!(err, "error: subcommand does not dispatch over IPC");
        return ExitCode::FAILURE;
    };

    if let Err(msg) = validate_request(&request) {
        return write_cli_error(err, cli.json, msg);
    }

    let response = match send_request(&socket_path, &request) {
        Ok(response) => response,
        Err(ipc_err) => {
            let rendered = format_transport_error(&ipc_err, cli.json);
            let _ = writeln!(err, "{rendered}");
            return ExitCode::FAILURE;
        }
    };

    if !response.is_ok() {
        let rendered = format_error_response(&response, cli.json);
        let _ = writeln!(err, "{rendered}");
        return ExitCode::FAILURE;
    }

    emit_ipc_response(&request, &response, cli.json, &mut IoStreams { out, err })
}

fn execute_local_command(
    cli: &Cli,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Option<ExitCode> {
    match &cli.command {
        Command::Drive(options) => Some(drive::execute(options, cli.socket.clone(), out, err)),
        Command::Launch(options) => {
            Some(launch::execute(options, &cli.socket_path(), cli.json, err))
        }
        Command::Plugin { command } => Some(plugin::execute(command, cli.json, err)),
        Command::Doctor { strict, automation } => {
            let ctx = DoctorContext::from_env(cli.socket.clone());
            let options = DoctorOptions {
                strict: *strict,
                automation: *automation,
                json: cli.json,
            };
            Some(execute_doctor(&ctx, options, out, err))
        }
        Command::Update { command } => Some(update::execute(command, cli.json, out, err)),
        Command::LoginManager(args) => Some(login_manager::execute(args, cli.json, out, err)),
        Command::Hdr { command } => execute_hdr_calibration(command, cli, out, err),
        Command::Shell { command } => {
            let env = ShellControlEnv::from_env(cli.socket_path());
            let systemd = StdSystemdClient;
            execute_shell_local(command, &env, &systemd, cli.json, out, err)
        }
        _ => None,
    }
}

fn execute_shell_local(
    command: &ShellSubcommand,
    env: &ShellControlEnv,
    systemd: &dyn SystemdClient,
    json: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Option<ExitCode> {
    match command {
        ShellSubcommand::Status => {
            let report = query_shell_status(env, systemd);
            let rendered = if json {
                let payload = ControlResponse::ok_data("shell status", report.to_json_value());
                serde_json::to_string_pretty(&payload)
                    .map_err(|e| format!("failed to serialize shell status JSON: {e}"))
            } else {
                Ok(format_shell_status_report(&report))
            };
            Some(emit_rendered(rendered, json, out, err))
        }
        ShellSubcommand::Enable => Some(execute_shell_toggle(env, systemd, true, json, out, err)),
        ShellSubcommand::Disable => Some(execute_shell_toggle(env, systemd, false, json, out, err)),
        _ => None,
    }
}

fn execute_shell_toggle(
    env: &ShellControlEnv,
    systemd: &dyn SystemdClient,
    enabled: bool,
    json: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> ExitCode {
    let rendered = set_shell_enabled(env, systemd, enabled).and_then(|outcome| {
        if json {
            let payload = ControlResponse::ok_data(outcome.summary(), outcome.to_json_value());
            Ok(serde_json::to_string_pretty(&payload)?)
        } else {
            let mut text = outcome.summary();
            for note in &outcome.notes {
                text.push('\n');
                text.push_str("note: ");
                text.push_str(note);
            }
            Ok(text)
        }
    });
    emit_rendered(rendered.map_err(|e| e.to_string()), json, out, err)
}

fn emit_rendered(
    rendered: Result<String, String>,
    json: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> ExitCode {
    match rendered {
        Ok(text) => match writeln!(out, "{text}") {
            Ok(()) => ExitCode::SUCCESS,
            Err(write_err) => {
                let _ = writeln!(err, "error: failed to write output: {write_err}");
                ExitCode::FAILURE
            }
        },
        Err(msg) => write_cli_error(err, json, msg),
    }
}

struct IoStreams<'a, O: Write, E: Write> {
    out: &'a mut O,
    err: &'a mut E,
}

fn validate_request(request: &kylver_protocol::ipc::ControlRequest) -> Result<(), String> {
    let kylver_protocol::ipc::ControlRequest::Hdr {
        command:
            kylver_protocol::ipc::HdrCommand::CalibrationPatchSet {
                encoding,
                rgb,
                surround_rgb,
                window_area_fraction,
                apply_calibration_lut,
                ttl_secs,
                ..
            },
    } = request
    else {
        return Ok(());
    };
    validate_patch_spec(&PatchSetSpec {
        encoding: *encoding,
        rgb: *rgb,
        surround_rgb: *surround_rgb,
        window_area_fraction: *window_area_fraction,
        apply_calibration_lut: *apply_calibration_lut,
        ttl_secs: *ttl_secs,
    })
}

fn emit_ipc_response<O: Write, E: Write>(
    request: &kylver_protocol::ipc::ControlRequest,
    response: &kylver_protocol::ipc::ControlResponse,
    json: bool,
    streams: &mut IoStreams<'_, O, E>,
) -> ExitCode {
    match format_response(request, response, json) {
        Ok(rendered) => {
            if let Err(write_err) = writeln!(streams.out, "{rendered}") {
                let _ = writeln!(streams.err, "error: failed to write output: {write_err}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(format_err) => {
            let _ = writeln!(streams.err, "error: {format_err}");
            ExitCode::FAILURE
        }
    }
}

struct DoctorOptions {
    automation: bool,
    strict: bool,
    json: bool,
}

fn execute_doctor(
    ctx: &DoctorContext,
    options: DoctorOptions,
    out: &mut impl Write,
    err: &mut impl Write,
) -> ExitCode {
    let report = if options.automation {
        doctor::automation::report(ctx)
    } else {
        run_doctor(ctx)
    };
    let rendered = match format_doctor_report(&report, options.json) {
        Ok(rendered) => rendered,
        Err(format_err) => {
            let _ = writeln!(err, "error: {format_err}");
            return ExitCode::FAILURE;
        }
    };

    if let Err(write_err) = writeln!(out, "{rendered}") {
        let _ = writeln!(err, "error: failed to write output: {write_err}");
        return ExitCode::FAILURE;
    }

    report.exit_code(options.strict)
}

fn execute_hdr_calibration(
    command: &HdrSubcommand,
    cli: &Cli,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Option<ExitCode> {
    let rendered = match command {
        HdrSubcommand::Profile { command } => {
            crate::cli::execute_profile_command(command, &cli.socket_path(), cli.json)
        }
        HdrSubcommand::Calibrate(args) => {
            let mut ipc = SocketPatchIpc::new(cli.socket_path());
            let mut runner = StdProcessRunner;
            run_calibrate(&args.to_job(), &mut ipc, &mut runner)
                .and_then(|report| format_calibrate_report(&report, cli.json))
        }
        HdrSubcommand::Verify(args) => {
            let mut ipc = SocketPatchIpc::new(cli.socket_path());
            let mut runner = StdProcessRunner;
            run_verify(&args.run.to_run_config(), &mut ipc, &mut runner)
                .and_then(|report| format_verify_report(&report, cli.json))
        }
        _ => return None,
    };
    Some(match rendered {
        Ok(text) => match writeln!(out, "{text}") {
            Ok(()) => ExitCode::SUCCESS,
            Err(write_err) => {
                let _ = writeln!(err, "error: failed to write output: {write_err}");
                ExitCode::FAILURE
            }
        },
        Err(msg) => write_cli_error(err, cli.json, msg),
    })
}

fn write_cli_error(err: &mut impl Write, json: bool, msg: String) -> ExitCode {
    let payload = kylver_protocol::ipc::ControlResponse::err(msg);
    let _ = writeln!(err, "{}", format_error_response(&payload, json));
    ExitCode::FAILURE
}
