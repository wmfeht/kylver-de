// SPDX-License-Identifier: MIT

//! Thin binary entrypoint for `kylverctl`, the native Rust control CLI for `kylver-de`.

mod cli;
mod doctor;
mod drive;
mod format;
#[cfg(test)]
mod tests;

use std::io::{self, Write};
use std::process::ExitCode;

use clap::Parser;
use kylver_protocol::ipc::send_request;

use crate::cli::{
    Cli, Command, HdrSubcommand, PatchSetSpec, SocketPatchIpc, StdProcessRunner,
    format_calibrate_report, format_verify_report, run_calibrate, run_verify, validate_patch_spec,
};
use crate::doctor::{DoctorContext, run_doctor};
use crate::format::{
    format_doctor_report, format_error_response, format_response, format_transport_error,
};

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut stdout = io::stdout();
    let mut stderr = io::stderr().lock();
    execute(&cli, &mut stdout, &mut stderr)
}

/// Executes a parsed [`Cli`] invocation (locally for `doctor`, or over the resolved compositor
/// Unix socket for IPC subcommands) and writes formatted output to `out` or error details to `err`.
fn execute(cli: &Cli, out: &mut impl Write, err: &mut impl Write) -> ExitCode {
    if let Command::Drive(options) = &cli.command {
        return drive::execute(options, cli.socket.clone(), out, err);
    }
    if let Command::Doctor { strict, automation } = &cli.command {
        let ctx = DoctorContext::from_env(cli.socket.clone());
        let options = DoctorOptions {
            strict: *strict,
            automation: *automation,
            json: cli.json,
        };
        return execute_doctor(&ctx, options, out, err);
    }

    if let Command::Hdr { command } = &cli.command
        && let Some(code) = execute_hdr_calibration(command, cli, out, err)
    {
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

/// Runs `kylverctl doctor` against an injected [`DoctorContext`], writes formatted output to `out`,
/// and enforces the strict exit-code policy.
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
