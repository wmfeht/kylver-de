// SPDX-License-Identifier: MIT

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use clap::Subcommand;
use kylver_tokens::XdgEnv;
use kylver_tokens::updates::{
    BuildInfo, Channel, DetectionReport, InstallProvider, InstallSource, ReleaseSummary,
    UPDATE_CHECK_CACHE_FILENAME, UPDATE_STATE_FILENAME, UpdateState, UpdatesConfig, Version,
    detect_install_source, parse_shell_updates_config_toml, parse_update_check_cache_toml,
    parse_update_state_toml, render_update_state_toml, select_candidate, updater_enabled,
};
use serde_json::json;

const RELEASE_INSTALL_SCRIPT_URL: &str =
    "https://raw.githubusercontent.com/wmfeht/kylver-de/master/install.sh";

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum UpdateSubcommand {
    #[command(about = "Show installed version, install source, channel, and cached update status")]
    Status,
    #[command(about = "Apply an update or print the owning package manager command")]
    Apply {
        #[arg(long, value_name = "TAG")]
        tag: Option<String>,
        #[arg(long, value_name = "CHANNEL")]
        channel: Option<String>,
        #[arg(long, default_value_t = false)]
        allow_downgrade: bool,
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },
    #[command(about = "Suppress notifications and indicators for a specific release tag")]
    Skip {
        #[arg(value_name = "TAG")]
        tag: String,
    },
    #[command(about = "Clear any previously skipped release tag")]
    ClearSkip,
}

#[derive(Debug, Clone)]
pub struct UpdateContext {
    pub build: BuildInfo,
    pub detection: DetectionReport,
    pub xdg: XdgEnv,
    pub install_script_override: Option<PathBuf>,
}

impl UpdateContext {
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            build: BuildInfo::current(),
            detection: detect_install_source(),
            xdg: XdgEnv::from_env(),
            install_script_override: std::env::var_os("KYLVER_INSTALL_SCRIPT")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
        }
    }

    fn shell_config_path(&self) -> Option<PathBuf> {
        self.xdg
            .config_home()
            .map(|dir| dir.join("kylver/shell.toml"))
    }

    fn state_file_path(&self) -> Option<PathBuf> {
        self.xdg
            .state_home()
            .map(|dir| dir.join("kylver").join(UPDATE_STATE_FILENAME))
    }

    fn cache_file_path(&self) -> Option<PathBuf> {
        self.xdg
            .cache_home()
            .map(|dir| dir.join("kylver").join(UPDATE_CHECK_CACHE_FILENAME))
    }

    fn load_updates_config(&self) -> UpdatesConfig {
        let Some(path) = self.shell_config_path() else {
            return UpdatesConfig::default();
        };
        fs::read_to_string(path)
            .ok()
            .and_then(|raw| parse_shell_updates_config_toml(&raw))
            .unwrap_or_default()
    }

    fn load_state(&self) -> UpdateState {
        let Some(path) = self.state_file_path() else {
            return UpdateState::default();
        };
        fs::read_to_string(path)
            .ok()
            .and_then(|raw| parse_update_state_toml(&raw))
            .unwrap_or_default()
    }

    fn save_state(&self, state: &UpdateState) -> Result<(), String> {
        static NEXT_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

        let Some(path) = self.state_file_path() else {
            return Err("could not determine XDG_STATE_HOME for update-state.toml".to_owned());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("failed to create {}: {err}", parent.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
        let content = render_update_state_toml(state)
            .map_err(|err| format!("failed to serialize update state: {err}"))?;
        let seq = NEXT_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(UPDATE_STATE_FILENAME);
        let tmp = path.with_file_name(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));

        let write_result = (|| -> std::io::Result<()> {
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp)?;
            file.write_all(content.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp);
            return Err(format!("failed to write {}: {err}", tmp.display()));
        }
        fs::rename(&tmp, &path).map_err(|err| {
            let _ = fs::remove_file(&tmp);
            format!("failed to replace {}: {err}", path.display())
        })
    }
}

pub fn execute(
    subcommand: &UpdateSubcommand,
    json_mode: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> ExitCode {
    let ctx = UpdateContext::from_env();
    execute_with_context(subcommand, &ctx, json_mode, out, err)
}

pub fn execute_with_context(
    subcommand: &UpdateSubcommand,
    ctx: &UpdateContext,
    json_mode: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> ExitCode {
    let res = match subcommand {
        UpdateSubcommand::Status => run_status(ctx, json_mode, out),
        UpdateSubcommand::Apply {
            tag,
            channel,
            allow_downgrade,
            dry_run,
        } => run_apply(
            ctx,
            ApplyArgs {
                tag: tag.as_deref(),
                channel: channel.as_deref(),
                allow_downgrade: *allow_downgrade,
                dry_run: *dry_run,
                json_mode,
            },
            out,
        ),
        UpdateSubcommand::Skip { tag } => run_skip(ctx, Some(tag.as_str()), json_mode, out),
        UpdateSubcommand::ClearSkip => run_skip(ctx, None, json_mode, out),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            if json_mode {
                let _ = writeln!(err, "{}", json!({ "ok": false, "error": msg }));
            } else {
                let _ = writeln!(err, "error: {msg}");
            }
            ExitCode::FAILURE
        }
    }
}

struct ApplyArgs<'a> {
    tag: Option<&'a str>,
    channel: Option<&'a str>,
    allow_downgrade: bool,
    dry_run: bool,
    json_mode: bool,
}

fn run_status(ctx: &UpdateContext, json_mode: bool, out: &mut impl Write) -> Result<(), String> {
    let cfg = ctx.load_updates_config();
    let state = ctx.load_state();
    let effective_channel = ctx.detection.source.pinned_channel().unwrap_or(cfg.channel);
    let binary_replaced = ctx
        .detection
        .executable
        .as_ref()
        .is_some_and(|exe| exe.replaced_on_disk);

    let cache = ctx
        .cache_file_path()
        .and_then(|path| fs::read_to_string(path).ok())
        .and_then(|raw| parse_update_check_cache_toml(&raw));

    let cached_available = cache.as_ref().and_then(|cached| {
        if !ctx.build.updater_enabled
            || cached.failure.is_some()
            || cached.channel != effective_channel.as_str()
        {
            return None;
        }
        let current = ctx.build.installed_version();
        let summaries: Vec<ReleaseSummary> = cached
            .releases
            .iter()
            .filter_map(|r| {
                let version = Version::parse(&r.tag)?;
                if version.tag() != r.tag {
                    return None;
                }
                Some(ReleaseSummary {
                    tag: version.tag(),
                    version,
                    draft: r.draft,
                    prerelease: r.prerelease,
                    has_signed_manifest: r.has_signed_manifest,
                    asset_name: r.asset_name.clone(),
                    download_url: r.download_url.clone(),
                    published_at: r.published_at.clone(),
                    notes: r.notes.clone(),
                })
            })
            .collect();
        match ctx.detection.source.probe_kind() {
            kylver_tokens::updates::UpdateProbeKind::NixStable
            | kylver_tokens::updates::UpdateProbeKind::PacmanSync { .. } => summaries
                .iter()
                .filter(|summary| !summary.draft && summary.version > current)
                .max_by(|a, b| a.version.cmp(&b.version))
                .map(|summary| summary.tag.clone()),
            kylver_tokens::updates::UpdateProbeKind::GithubReleases => {
                select_candidate(effective_channel, &current, &summaries)
                    .map(|(choice, _)| choice.tag.clone())
            }
        }
    });

    let update_command = ctx.detection.source.update_command();

    if json_mode {
        let payload = json!({
            "version": ctx.build.version,
            "release_tag": ctx.build.release_tag,
            "commit": ctx.build.commit,
            "build_kind": ctx.build.build_kind.as_str(),
            "updater_enabled": ctx.build.updater_enabled,
            "install_source": ctx.detection.source,
            "install_source_label": ctx.detection.source.display_name(),
            "binary_replaced_on_disk": binary_replaced,
            "auto_check": cfg.auto_check,
            "notify": cfg.notify,
            "show_indicator": cfg.show_indicator,
            "channel": effective_channel.as_str(),
            "channel_pinned": ctx.detection.source.pinned_channel().is_some(),
            "skipped_tag": state.skipped_tag,
            "last_checked_unix_secs": cache.as_ref().map(|c| c.checked_at),
            "cached_available_tag": cached_available,
            "update_command": update_command,
        });
        let rendered = serde_json::to_string_pretty(&payload)
            .map_err(|err| format!("failed to format JSON: {err}"))?;
        writeln!(out, "{rendered}").map_err(|err| err.to_string())?;
        return Ok(());
    }

    let commit = ctx.build.short_commit().unwrap_or("unknown");
    writeln!(out, "Version:        v{} ({commit})", ctx.build.version)
        .map_err(|e| e.to_string())?;
    writeln!(
        out,
        "Install source: {}",
        ctx.detection.source.display_name()
    )
    .map_err(|e| e.to_string())?;
    writeln!(
        out,
        "Channel:        {}{}",
        effective_channel.display_label(),
        if ctx.detection.source.pinned_channel().is_some() {
            " (pinned)"
        } else {
            ""
        }
    )
    .map_err(|e| e.to_string())?;
    writeln!(
        out,
        "Updater:        {}",
        if !ctx.build.updater_enabled {
            "disabled at build time"
        } else if cfg.auto_check {
            "enabled (automatic checks on)"
        } else {
            "enabled (automatic checks off — opt-in)"
        }
    )
    .map_err(|e| e.to_string())?;
    if binary_replaced {
        writeln!(
            out,
            "Restart:        required (binaries on disk were replaced)"
        )
        .map_err(|e| e.to_string())?;
    }
    if let Some(tag) = cached_available.as_deref() {
        let skipped = if state.skipped_tag.as_deref() == Some(tag) {
            " (skipped)"
        } else {
            ""
        };
        writeln!(out, "Available:      {tag}{skipped}").map_err(|e| e.to_string())?;
    }
    if let Some(cmd) = update_command.as_deref() {
        writeln!(out, "Upgrade cmd:    {cmd}").map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn run_skip(
    ctx: &UpdateContext,
    tag: Option<&str>,
    json_mode: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    let mut state = ctx.load_state();
    match tag {
        Some(raw) => {
            let canonical = validate_tag_arg(raw)?;
            state.skipped_tag = Some(canonical);
        }
        None => {
            state.skipped_tag = None;
        }
    }
    ctx.save_state(&state)?;

    if json_mode {
        let rendered = serde_json::to_string_pretty(&json!({
            "ok": true,
            "skipped_tag": state.skipped_tag,
        }))
        .map_err(|err| format!("failed to format JSON: {err}"))?;
        writeln!(out, "{rendered}").map_err(|e| e.to_string())?;
    } else if let Some(skipped) = state.skipped_tag.as_deref() {
        writeln!(out, "Skipped update version {skipped}").map_err(|e| e.to_string())?;
    } else {
        writeln!(out, "Cleared skipped update version").map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn run_apply(ctx: &UpdateContext, args: ApplyArgs<'_>, out: &mut impl Write) -> Result<(), String> {
    if !updater_enabled() || !ctx.build.updater_enabled {
        return Err("updates are disabled in this build (KYLVER_UPDATER=disabled)".to_owned());
    }
    let validated_tag = match args.tag {
        Some(tag) => Some(validate_tag_arg(tag)?),
        None => None,
    };
    let requested_channel = match args.channel {
        Some(raw) => {
            let ch = Channel::parse(raw).ok_or_else(|| {
                format!("unknown channel `{raw}` (expected stable, preview, or nightly)")
            })?;
            Some(ch)
        }
        None => None,
    };

    if !is_script_managed_source(&ctx.detection.source) {
        let instruction = ctx.detection.source.update_instruction();
        let command = ctx.detection.source.update_command();
        if args.json_mode {
            let rendered = serde_json::to_string_pretty(&json!({
                "ok": true,
                "managed": true,
                "install_source": ctx.detection.source.display_name(),
                "instruction": instruction,
                "command": command,
            }))
            .map_err(|err| format!("failed to format JSON: {err}"))?;
            writeln!(out, "{rendered}").map_err(|e| e.to_string())?;
        } else {
            writeln!(
                out,
                "Kylver is managed by {}.",
                ctx.detection.source.display_name()
            )
            .map_err(|e| e.to_string())?;
            writeln!(out, "{instruction}").map_err(|e| e.to_string())?;
        }
        return Ok(());
    }

    let cfg = ctx.load_updates_config();
    let effective_channel = requested_channel
        .or_else(|| ctx.detection.source.pinned_channel())
        .unwrap_or(cfg.channel);

    let mut script_args = vec![
        "--upgrade".to_owned(),
        format!("--channel={}", effective_channel.as_str()),
    ];
    if let Some(tag) = validated_tag {
        script_args.push(format!("--version={tag}"));
    }
    if args.allow_downgrade {
        script_args.push("--allow-downgrade".to_owned());
    }

    let local_script = find_local_install_script(ctx);
    let display_cmd = match &local_script {
        Some(path) => format!("{} {}", path.display(), script_args.join(" ")),
        None => format!(
            "curl -fsSL {RELEASE_INSTALL_SCRIPT_URL} | bash -s -- {}",
            script_args.join(" ")
        ),
    };

    let Some(script_path) = local_script.filter(|_| !args.dry_run) else {
        if args.json_mode {
            let rendered = serde_json::to_string_pretty(&json!({
                "ok": true,
                "managed": false,
                "executed": false,
                "command": display_cmd,
                "args": script_args,
            }))
            .map_err(|err| format!("failed to format JSON: {err}"))?;
            writeln!(out, "{rendered}").map_err(|e| e.to_string())?;
        } else {
            if !args.dry_run {
                writeln!(
                    out,
                    "No local install.sh found; run the signed installer directly:"
                )
                .map_err(|e| e.to_string())?;
            }
            writeln!(out, "{display_cmd}").map_err(|e| e.to_string())?;
        }
        return Ok(());
    };

    let status = Command::new("bash")
        .arg(&script_path)
        .args(&script_args)
        .status()
        .map_err(|err| format!("failed to launch {}: {err}", script_path.display()))?;
    if !status.success() {
        return Err(format!(
            "installer exited with status {}",
            status.code().unwrap_or(1)
        ));
    }
    Ok(())
}

fn is_script_managed_source(source: &InstallSource) -> bool {
    match source {
        InstallSource::InstallScript { state } => state.is_release_pkg(),
        InstallSource::Managed { marker } => {
            marker.provider_kind() == InstallProvider::GithubRelease
        }
        _ => false,
    }
}

fn find_local_install_script(ctx: &UpdateContext) -> Option<PathBuf> {
    if let Some(override_path) = ctx.install_script_override.as_deref()
        && override_path.is_file()
    {
        return Some(override_path.to_path_buf());
    }
    let candidates = [
        Path::new("/usr/share/kylver/install.sh"),
        Path::new("/usr/local/share/kylver/install.sh"),
    ];
    for candidate in candidates {
        if candidate.is_file() {
            return Some(candidate.to_path_buf());
        }
    }
    None
}

fn validate_tag_arg(tag: &str) -> Result<String, String> {
    let trimmed = tag.trim();
    let Some(version) = Version::parse(trimmed) else {
        return Err(format!("invalid release tag `{tag}`"));
    };
    let canonical = version.tag();
    if trimmed != canonical {
        return Err(format!(
            "invalid release tag `{tag}` (expected canonical tag `{canonical}`)"
        ));
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::process::ExitCode;

    use kylver_tokens::XdgEnv;
    use kylver_tokens::updates::{BuildInfo, BuildKind, DetectionReport, InstallerState};
    use tempfile::TempDir;

    use super::*;
    use crate::doctor::CheckStatus;
    use crate::doctor::install_source::build_install_source_check;

    fn test_xdg(root: &Path) -> XdgEnv {
        XdgEnv {
            home: Some(root.to_path_buf()),
            xdg_config_home: Some(root.join("config")),
            xdg_data_home: Some(root.join("data")),
            xdg_cache_home: Some(root.join("cache")),
            xdg_state_home: Some(root.join("state")),
            ..XdgEnv::default()
        }
    }

    fn test_build() -> BuildInfo {
        BuildInfo {
            version: "0.1.0-alpha.1".to_owned(),
            release_tag: Some("v0.1.0-alpha.1".to_owned()),
            commit: Some("deadbeef1234567890".to_owned()),
            build_kind: BuildKind::Alpha,
            updater_enabled: true,
        }
    }

    #[test]
    fn update_status_and_skip_round_trip_json() {
        let tmp = TempDir::new().expect("tempdir");
        let ctx = UpdateContext {
            build: test_build(),
            detection: DetectionReport {
                executable: None,
                source: InstallSource::InstallScript {
                    state: InstallerState {
                        origin: Some("release-pkg".to_owned()),
                        channel: Some("stable".to_owned()),
                        ..InstallerState::default()
                    },
                },
            },
            xdg: test_xdg(tmp.path()),
            install_script_override: None,
        };

        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = execute_with_context(
            &UpdateSubcommand::Skip {
                tag: "v0.2.0".to_owned(),
            },
            &ctx,
            true,
            &mut out,
            &mut err,
        );
        assert_eq!(code, ExitCode::SUCCESS);

        out.clear();
        let code = execute_with_context(&UpdateSubcommand::Status, &ctx, true, &mut out, &mut err);
        assert_eq!(code, ExitCode::SUCCESS);
        let parsed: serde_json::Value = serde_json::from_slice(&out).expect("valid json");
        assert_eq!(parsed["skipped_tag"], "v0.2.0");
        assert_eq!(parsed["auto_check"], false);
        assert_eq!(parsed["channel"], "stable");

        out.clear();
        let code =
            execute_with_context(&UpdateSubcommand::ClearSkip, &ctx, true, &mut out, &mut err);
        assert_eq!(code, ExitCode::SUCCESS);

        out.clear();
        let code = execute_with_context(&UpdateSubcommand::Status, &ctx, true, &mut out, &mut err);
        assert_eq!(code, ExitCode::SUCCESS);
        let parsed: serde_json::Value = serde_json::from_slice(&out).expect("valid json");
        assert!(parsed["skipped_tag"].is_null());
    }

    #[test]
    fn update_apply_prints_manager_command_for_managed_installs() {
        let tmp = TempDir::new().expect("tempdir");
        let ctx = UpdateContext {
            build: test_build(),
            detection: DetectionReport {
                executable: None,
                source: InstallSource::Omarchy {
                    package: "kylver-de".to_owned(),
                },
            },
            xdg: test_xdg(tmp.path()),
            install_script_override: None,
        };
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = execute_with_context(
            &UpdateSubcommand::Apply {
                tag: None,
                channel: None,
                allow_downgrade: false,
                dry_run: false,
            },
            &ctx,
            true,
            &mut out,
            &mut err,
        );
        if updater_enabled() {
            assert_eq!(code, ExitCode::SUCCESS);
            let parsed: serde_json::Value = serde_json::from_slice(&out).expect("valid json");
            assert_eq!(parsed["managed"], true);
            assert_eq!(parsed["command"], "omarchy-update");
        } else {
            assert_eq!(code, ExitCode::FAILURE);
            assert!(String::from_utf8_lossy(&err).contains("KYLVER_UPDATER=disabled"));
        }
    }

    #[test]
    fn update_apply_runs_local_install_script_with_upgrade_flags() {
        let tmp = TempDir::new().expect("tempdir");
        let script = tmp.path().join("install.sh");
        let log = tmp.path().join("args.log");
        fs::write(
            &script,
            format!(
                "#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" > {}\n",
                log.display()
            ),
        )
        .expect("write stub script");
        let ctx = UpdateContext {
            build: test_build(),
            detection: DetectionReport {
                executable: None,
                source: InstallSource::InstallScript {
                    state: InstallerState {
                        origin: Some("release-pkg".to_owned()),
                        channel: Some("stable".to_owned()),
                        ..InstallerState::default()
                    },
                },
            },
            xdg: test_xdg(tmp.path()),
            install_script_override: Some(script),
        };
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = execute_with_context(
            &UpdateSubcommand::Apply {
                tag: Some("v0.2.0".to_owned()),
                channel: Some("preview".to_owned()),
                allow_downgrade: true,
                dry_run: false,
            },
            &ctx,
            false,
            &mut out,
            &mut err,
        );
        if updater_enabled() {
            assert_eq!(code, ExitCode::SUCCESS);
            let args = fs::read_to_string(&log).expect("read args");
            assert!(args.contains("--upgrade"));
            assert!(args.contains("--channel=preview"));
            assert!(args.contains("--version=v0.2.0"));
            assert!(args.contains("--allow-downgrade"));
        } else {
            assert_eq!(code, ExitCode::FAILURE);
            assert!(String::from_utf8_lossy(&err).contains("KYLVER_UPDATER=disabled"));
        }
    }

    #[test]
    fn update_skip_and_apply_reject_non_canonical_tags() {
        assert_eq!(validate_tag_arg("v0.2.0").as_deref(), Ok("v0.2.0"));
        assert!(validate_tag_arg("0.2.0").is_err());
        assert!(validate_tag_arg("../v0.2.0").is_err());
        assert!(validate_tag_arg("v0.2.0?foo=bar").is_err());
        assert!(validate_tag_arg("not-a-tag").is_err());
    }

    #[test]
    fn doctor_install_source_warns_when_binary_replaced() {
        let build = test_build();
        let report = DetectionReport {
            executable: Some(kylver_tokens::updates::ExecutableInfo {
                path: PathBuf::from("/usr/bin/kylver"),
                replaced_on_disk: true,
            }),
            source: InstallSource::PacmanRepo {
                package: "kylver-de".to_owned(),
                repo: Some("extra".to_owned()),
            },
        };
        let check = build_install_source_check(&build, &report);
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.summary.contains("restart pending"));
    }
}
