// SPDX-License-Identifier: MIT

use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use clap::{Subcommand, ValueEnum};
use kylver_core::hdr::{
    MAX_CUBE_FILE_BYTES, MAX_ICC_SUPPORTED_BYTES, parse_cube, parse_icc_metadata,
    synthesize_edid_icc_v4,
};
use kylver_protocol::ipc::{ControlRequest, ControlResponse, HdrCommand};
use kylver_tokens::hdr::{OutputHdrPatch, OutputPatchField};

use crate::cli::parse_non_empty;

const PROFILES_DIR_REL: &str = "kylver/profiles";
static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ColorProfileSlotArg {
    Sdr,
    Hdr,
}

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum HdrProfileSubcommand {
    Get {
        #[arg(value_name = "OUTPUT", value_parser = parse_non_empty)]
        output: Option<String>,
    },

    Set {
        #[arg(value_name = "OUTPUT", value_parser = parse_non_empty)]
        output: String,

        #[arg(value_name = "PATH")]
        path: PathBuf,

        #[arg(long = "slot", value_enum)]
        slot: Option<ColorProfileSlotArg>,

        #[arg(long = "disabled")]
        disabled: bool,
    },

    Clear {
        #[arg(value_name = "OUTPUT", value_parser = parse_non_empty)]
        output: String,

        #[arg(long = "slot", value_enum)]
        slot: Option<ColorProfileSlotArg>,
    },

    Export {
        #[arg(value_name = "OUTPUT", value_parser = parse_non_empty)]
        output: String,

        #[arg(value_name = "DEST")]
        dest: PathBuf,

        #[arg(long = "slot", value_enum)]
        slot: Option<ColorProfileSlotArg>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedCliProfile {
    pub spec: String,
    pub dest_path: PathBuf,
    pub description: Option<String>,
}

pub fn default_profiles_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join(PROFILES_DIR_REL));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".config").join(PROFILES_DIR_REL))
}

pub fn import_profile_file(
    source_path: &Path,
    profiles_dir: &Path,
    output_name: &str,
    slot: ColorProfileSlotArg,
) -> Result<ImportedCliProfile, String> {
    let ext = normalized_profile_ext(source_path)?;
    let max_bytes = if ext == "cube" {
        MAX_CUBE_FILE_BYTES
    } else {
        MAX_ICC_SUPPORTED_BYTES
    };
    let bytes = read_regular_capped(source_path, max_bytes)?;
    let description = if ext == "cube" {
        let raw = std::str::from_utf8(&bytes)
            .map_err(|err| format!(".cube file is not valid UTF-8: {err}"))?;
        parse_cube(raw)
            .map_err(|err| format!("invalid .cube profile: {err}"))?
            .title()
            .map(str::to_owned)
    } else {
        parse_icc_metadata(&bytes)
            .map_err(|err| format!("invalid ICC profile: {err}"))?
            .description
    };

    fs::create_dir_all(profiles_dir).map_err(|err| {
        format!(
            "failed to create profiles directory `{}`: {err}",
            profiles_dir.display()
        )
    })?;
    let canon_dir = fs::canonicalize(profiles_dir)
        .map_err(|err| format!("profiles directory unavailable: {err}"))?;
    let slot_str = match slot {
        ColorProfileSlotArg::Sdr => "sdr",
        ColorProfileSlotArg::Hdr => "hdr",
    };
    let filename = format!("{}-{slot_str}.{ext}", sanitize_slug(output_name));
    let dest_path = canon_dir.join(&filename);
    if dest_path.parent() != Some(canon_dir.as_path()) || !dest_path.starts_with(&canon_dir) {
        return Err("destination profile path escapes profiles directory".to_owned());
    }
    write_atomic(&dest_path, &bytes)?;
    Ok(ImportedCliProfile {
        spec: format!("profiles/{filename}"),
        dest_path,
        description,
    })
}

pub struct ProfileExportSpec<'a> {
    pub output_name: &'a str,
    pub slot: ColorProfileSlotArg,
    pub active_spec: Option<&'a str>,
    pub profiles_dir: Option<&'a Path>,
}

pub fn export_profile_file(
    spec: &ProfileExportSpec<'_>,
    dest_path: &Path,
) -> Result<&'static str, String> {
    if let (Some(profile_spec), Some(dir)) = (
        spec.active_spec.map(str::trim).filter(|s| !s.is_empty()),
        spec.profiles_dir,
    ) && let Ok(path) = resolve_contained(dir, profile_spec)
    {
        let ext = normalized_profile_ext(&path).unwrap_or("icc");
        let max_bytes = if ext == "cube" {
            MAX_CUBE_FILE_BYTES
        } else {
            MAX_ICC_SUPPORTED_BYTES
        };
        if let Ok(bytes) = read_regular_capped(&path, max_bytes) {
            write_atomic(dest_path, &bytes)?;
            return Ok("active");
        }
    }
    let hdr_pq = matches!(spec.slot, ColorProfileSlotArg::Hdr);
    let bytes = synthesize_edid_icc_v4(&format!("{} (EDID)", spec.output_name), None, hdr_pq)
        .map_err(|err| format!("failed to synthesize EDID ICC v4 profile: {err}"))?;
    write_atomic(dest_path, &bytes)?;
    Ok("synthesized-edid-v4")
}

struct CliCtx<'a> {
    socket_path: &'a Path,
    json: bool,
}

pub fn execute_profile_command(
    command: &HdrProfileSubcommand,
    socket_path: &Path,
    json: bool,
) -> Result<String, String> {
    let ctx = CliCtx { socket_path, json };
    match command {
        HdrProfileSubcommand::Get { output } => run_get(&ctx, output.as_deref()),
        HdrProfileSubcommand::Set {
            output,
            path,
            slot,
            disabled,
        } => run_set(
            &ctx,
            output,
            path,
            SetOptions {
                slot: *slot,
                enabled: !*disabled,
            },
        ),
        HdrProfileSubcommand::Clear { output, slot } => run_clear(&ctx, output, *slot),
        HdrProfileSubcommand::Export { output, dest, slot } => {
            run_export(&ctx, output, dest, *slot)
        }
    }
}

fn slot_label(slot: ColorProfileSlotArg) -> &'static str {
    match slot {
        ColorProfileSlotArg::Sdr => "sdr",
        ColorProfileSlotArg::Hdr => "hdr",
    }
}

fn run_get(ctx: &CliCtx<'_>, output: Option<&str>) -> Result<String, String> {
    let resp = send_ipc(
        ctx.socket_path,
        &ControlRequest::Hdr {
            command: HdrCommand::CalibrationStatus {
                output: output.map(str::to_owned),
            },
        },
    )?;
    format_status_output(&resp, ctx.json)
}

struct SetOptions {
    slot: Option<ColorProfileSlotArg>,
    enabled: bool,
}

fn run_set(
    ctx: &CliCtx<'_>,
    output: &str,
    path: &Path,
    opts: SetOptions,
) -> Result<String, String> {
    let resolved_slot = resolve_slot(ctx.socket_path, output, opts.slot)?;
    let profiles_dir = default_profiles_dir()
        .ok_or_else(|| "could not resolve ~/.config/kylver/profiles".to_owned())?;
    let imported = import_profile_file(path, &profiles_dir, output, resolved_slot)?;
    let patch = build_set_patch(resolved_slot, imported.spec.clone(), opts.enabled);
    apply_output_patch_and_reload(ctx.socket_path, output, patch)?;
    let payload = serde_json::json!({
        "output": output,
        "slot": slot_label(resolved_slot),
        "profile": imported.spec,
        "description": imported.description,
        "enabled": opts.enabled,
    });
    format_json_or_text(
        &payload,
        ctx.json,
        format!("Set color profile for {output}: {}", imported.spec),
    )
}

fn run_clear(
    ctx: &CliCtx<'_>,
    output: &str,
    slot: Option<ColorProfileSlotArg>,
) -> Result<String, String> {
    let resolved_slot = resolve_slot(ctx.socket_path, output, slot)?;
    let field = match resolved_slot {
        ColorProfileSlotArg::Sdr => OutputPatchField::CalibrationSdrProfile,
        ColorProfileSlotArg::Hdr => OutputPatchField::CalibrationProfile,
    };
    let patch = OutputHdrPatch {
        clear_fields: vec![field],
        ..OutputHdrPatch::default()
    };
    apply_output_patch_and_reload(ctx.socket_path, output, patch)?;
    let label = slot_label(resolved_slot);
    let payload = serde_json::json!({
        "output": output,
        "slot": label,
        "cleared": true,
    });
    format_json_or_text(
        &payload,
        ctx.json,
        format!("Cleared {label} color profile for {output}"),
    )
}

fn run_export(
    ctx: &CliCtx<'_>,
    output: &str,
    dest: &Path,
    slot: Option<ColorProfileSlotArg>,
) -> Result<String, String> {
    let (resolved_slot, active_spec) = resolve_slot_and_spec(ctx.socket_path, output, slot)?;
    let profiles_dir = default_profiles_dir();
    let source = export_profile_file(
        &ProfileExportSpec {
            output_name: output,
            slot: resolved_slot,
            active_spec: active_spec.as_deref(),
            profiles_dir: profiles_dir.as_deref(),
        },
        dest,
    )?;
    let payload = serde_json::json!({
        "output": output,
        "dest": dest.display().to_string(),
        "source": source,
    });
    format_json_or_text(
        &payload,
        ctx.json,
        format!(
            "Exported color profile for {output} to {} ({source})",
            dest.display()
        ),
    )
}

fn apply_output_patch_and_reload(
    socket_path: &Path,
    output: &str,
    patch: OutputHdrPatch,
) -> Result<(), String> {
    let _ = send_ipc(
        socket_path,
        &ControlRequest::Hdr {
            command: HdrCommand::OutputSet {
                output: output.to_owned(),
                patch,
            },
        },
    )?;
    let _ = send_ipc(
        socket_path,
        &ControlRequest::Hdr {
            command: HdrCommand::CalibrationReload {
                output: Some(output.to_owned()),
            },
        },
    )?;
    Ok(())
}

pub fn build_set_patch(slot: ColorProfileSlotArg, spec: String, enabled: bool) -> OutputHdrPatch {
    match slot {
        ColorProfileSlotArg::Sdr => OutputHdrPatch {
            calibration_enabled: Some(enabled),
            calibration_sdr_profile: Some(spec),
            ..OutputHdrPatch::default()
        },
        ColorProfileSlotArg::Hdr => OutputHdrPatch {
            calibration_enabled: Some(enabled),
            calibration_profile: Some(spec),
            ..OutputHdrPatch::default()
        },
    }
}

fn resolve_slot(
    socket_path: &Path,
    output: &str,
    explicit: Option<ColorProfileSlotArg>,
) -> Result<ColorProfileSlotArg, String> {
    if let Some(s) = explicit {
        return Ok(s);
    }
    let (_, data) = send_ipc(
        socket_path,
        &ControlRequest::Hdr {
            command: HdrCommand::CalibrationStatus {
                output: Some(output.to_owned()),
            },
        },
    )?;
    let hdr_enabled = data
        .as_ref()
        .and_then(|v| v.get("hdr_enabled"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    Ok(if hdr_enabled {
        ColorProfileSlotArg::Hdr
    } else {
        ColorProfileSlotArg::Sdr
    })
}

pub(crate) fn extract_profile_spec(
    data: Option<&serde_json::Value>,
    slot: ColorProfileSlotArg,
) -> Option<String> {
    let key = match slot {
        ColorProfileSlotArg::Sdr => "calibration_sdr_profile",
        ColorProfileSlotArg::Hdr => "calibration_profile",
    };
    let root = data?;
    let cfg = root.get("config").unwrap_or(root);
    cfg.get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

fn resolve_slot_and_spec(
    socket_path: &Path,
    output: &str,
    explicit: Option<ColorProfileSlotArg>,
) -> Result<(ColorProfileSlotArg, Option<String>), String> {
    let slot = resolve_slot(socket_path, output, explicit)?;
    let (_, data) = send_ipc(
        socket_path,
        &ControlRequest::Hdr {
            command: HdrCommand::OutputGet {
                output: output.to_owned(),
            },
        },
    )?;
    let spec = extract_profile_spec(data.as_ref(), slot);
    Ok((slot, spec))
}

fn send_ipc(
    socket_path: &Path,
    request: &ControlRequest,
) -> Result<(Option<String>, Option<serde_json::Value>), String> {
    let resp = kylver_protocol::ipc::send_request(socket_path, request)
        .map_err(|err| format!("IPC error: {err}"))?;
    match resp {
        ControlResponse::Ok { message, data } => Ok((message, data)),
        ControlResponse::Err { message } => Err(message),
    }
}

fn format_status_output(
    resp: &(Option<String>, Option<serde_json::Value>),
    json: bool,
) -> Result<String, String> {
    let (message, data) = resp;
    if json {
        return serde_json::to_string_pretty(data.as_ref().unwrap_or(&serde_json::Value::Null))
            .map_err(|err| format!("failed to format JSON: {err}"));
    }
    let fallback = message.clone().unwrap_or_default();
    Ok(data
        .as_ref()
        .map(|d| serde_json::to_string_pretty(d).unwrap_or_else(|_| fallback.clone()))
        .unwrap_or(fallback))
}

fn format_json_or_text(
    payload: &serde_json::Value,
    json: bool,
    text: String,
) -> Result<String, String> {
    if json {
        serde_json::to_string_pretty(payload).map_err(|err| format!("failed to format JSON: {err}"))
    } else {
        Ok(text)
    }
}

fn normalized_profile_ext(path: &Path) -> Result<&'static str, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .ok_or_else(|| "color profile must end in .icc, .icm, or .cube".to_owned())?;
    if ext.eq_ignore_ascii_case("icc") {
        Ok("icc")
    } else if ext.eq_ignore_ascii_case("icm") {
        Ok("icm")
    } else if ext.eq_ignore_ascii_case("cube") {
        Ok("cube")
    } else {
        Err("supported color profile extensions are .icc, .icm, and .cube".to_owned())
    }
}

fn read_regular_capped(path: &Path, max_bytes: usize) -> Result<Vec<u8>, String> {
    let meta =
        fs::metadata(path).map_err(|err| format!("failed to stat `{}`: {err}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("`{}` is not a regular file", path.display()));
    }
    if meta.len() == 0 || meta.len() > max_bytes as u64 {
        return Err(format!(
            "`{}` size {} bytes outside 1..={max_bytes}",
            path.display(),
            meta.len()
        ));
    }
    let file = fs::File::open(path)
        .map_err(|err| format!("failed to open `{}`: {err}", path.display()))?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| format!("failed to read `{}`: {err}", path.display()))?;
    if bytes.is_empty() || bytes.len() > max_bytes {
        return Err(format!(
            "`{}` size {} bytes outside 1..={max_bytes}",
            path.display(),
            bytes.len()
        ));
    }
    Ok(bytes)
}

fn resolve_contained(profiles_dir: &Path, spec: &str) -> Result<PathBuf, String> {
    let trimmed = spec.trim();
    let stripped = trimmed.strip_prefix("profiles/").unwrap_or(trimmed);
    let rel = Path::new(stripped);
    if rel.is_absolute()
        || rel.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err("profile path escapes profiles/".to_owned());
    }
    let canon_dir = fs::canonicalize(profiles_dir)
        .map_err(|err| format!("profiles directory unavailable: {err}"))?;
    let canonical = fs::canonicalize(canon_dir.join(rel))
        .map_err(|err| format!("profile file unavailable: {err}"))?;
    if canonical == canon_dir || !canonical.starts_with(&canon_dir) {
        return Err("profile file escapes profiles directory".to_owned());
    }
    Ok(canonical)
}

fn is_slug_sep(ch: char) -> bool {
    matches!(ch, '-' | '.') || ch.is_whitespace()
}

fn should_push_dash(ch: char, last_dash: bool, out: &str) -> bool {
    is_slug_sep(ch) && !last_dash && !out.is_empty()
}

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.chars().take(64) {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
            last_dash = false;
        } else if should_push_dash(ch, last_dash, &out) {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "profile".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn write_atomic(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|err| format!("failed to create `{}`: {err}", parent.display()))?;
    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(
        ".{}.tmp-{}-{seq}",
        dest.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("profile"),
        std::process::id()
    ));
    let res = (|| {
        let mut file = fs::File::create(&tmp).map_err(|err| format!("create tmp: {err}"))?;
        file.write_all(bytes)
            .map_err(|err| format!("write tmp: {err}"))?;
        file.sync_all().map_err(|err| format!("sync tmp: {err}"))?;
        drop(file);
        fs::rename(&tmp, dest).map_err(|err| format!("rename tmp: {err}"))?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}
