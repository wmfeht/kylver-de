// SPDX-License-Identifier: MIT

//! Arch version validation and snapshot version derivation.
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::Path;
use std::process::Command;

/// Validates that `pkgver` conforms to Arch Linux `makepkg` rules (`[A-Za-z0-9._+]+`, starting
/// with an ASCII alphanumeric character, with zero `-`, `:`, `/`, or whitespace).
pub fn validate_arch_pkgver(pkgver: &str) -> Result<()> {
    if pkgver.is_empty() {
        bail!("invalid Arch pkgver: must not be empty");
    }
    if let Some(first) = pkgver.chars().next()
        && !first.is_ascii_alphanumeric()
    {
        bail!(
            "invalid Arch pkgver `{pkgver}`: must start with an ASCII alphanumeric character (got `{first}`)"
        );
    }
    for ch in pkgver.chars() {
        if !(ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '+')) {
            bail!(
                "invalid Arch pkgver `{pkgver}`: disallowed character `{ch}` (allowed: [A-Za-z0-9._+])"
            );
        }
    }
    Ok(())
}

/// Sanitizes a Cargo semver string (for example `0.1.0-rc.1`) into an Arch-compliant version
/// component containing only `[A-Za-z0-9._+]` and zero `-`.
pub fn sanitize_cargo_version_for_arch(raw: &str) -> Result<String> {
    let mut sanitized = String::with_capacity(raw.len());
    for ch in raw.trim().chars().filter_map(arch_version_char) {
        if ch != '.' || !sanitized.ends_with('.') {
            sanitized.push(ch);
        }
    }
    let trimmed = sanitized.trim_matches('.');
    validate_arch_pkgver(trimmed)?;
    Ok(trimmed.to_owned())
}

fn arch_version_char(ch: char) -> Option<char> {
    match ch {
        '-' => Some('.'),
        '.' | '_' | '+' => Some(ch),
        c if c.is_ascii_alphanumeric() => Some(c),
        _ => None,
    }
}

/// Reads the workspace version from `<repo_root>/Cargo.toml` (`[workspace.package].version`, with
/// fallback to `[package].version`).
pub fn read_workspace_version(repo_root: &Path) -> Result<String> {
    let cargo_toml_path = repo_root.join("Cargo.toml");
    let content = fs::read_to_string(&cargo_toml_path)
        .with_context(|| format!("read {}", cargo_toml_path.display()))?;
    parse_workspace_version_from_cargo_toml(&content)
        .with_context(|| format!("parse workspace version from {}", cargo_toml_path.display()))
}

pub(super) fn parse_workspace_version_from_cargo_toml(content: &str) -> Result<String> {
    let mut section = "";
    let mut package_fallback = None;
    for line in content.lines().map(str::trim) {
        if let Some(header) = line.strip_prefix('[') {
            if let Some((name, _)) = header.split_once(']') {
                section = name.trim();
            }
            continue;
        }
        if !matches!(section, "workspace.package" | "package") {
            continue;
        }
        let Some(version) = version_assignment(line) else {
            continue;
        };
        if section == "workspace.package" {
            return Ok(version);
        }
        package_fallback = Some(version);
    }

    package_fallback.ok_or_else(|| {
        anyhow::anyhow!("missing `version = \"...\"` under `[workspace.package]` in Cargo.toml")
    })
}

fn version_assignment(line: &str) -> Option<String> {
    let (key, raw) = line.split_once('=')?;
    if key.trim() != "version" {
        return None;
    }
    parse_toml_string_literal(raw.trim())
}

fn parse_toml_string_literal(raw: &str) -> Option<String> {
    let quote = raw.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let rest = raw.get(1..)?;
    let end = rest.find(quote)?;
    let value = rest.get(..end)?.trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_owned())
    }
}

/// Derives an Arch-compliant snapshot version `<ver>.r<revcount>.g<shortsha>` from the workspace
/// `Cargo.toml` and `git` history at `repo_root`.
pub fn derive_arch_pkgver(repo_root: &Path) -> Result<String> {
    let raw_version = read_workspace_version(repo_root)?;
    let base_ver = sanitize_cargo_version_for_arch(&raw_version)?;

    let rev_count = run_git_capture(repo_root, &["rev-list", "--count", "HEAD"])?;
    let rev_count = rev_count.trim();
    if rev_count.is_empty() || !rev_count.bytes().all(|b| b.is_ascii_digit()) {
        bail!("unexpected `git rev-list --count HEAD` output: `{rev_count}`");
    }

    let short_sha = run_git_capture(repo_root, &["rev-parse", "--short=7", "HEAD"])?;
    let short_sha = short_sha.trim();
    if short_sha.is_empty() || !short_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("unexpected `git rev-parse --short=7 HEAD` output: `{short_sha}`");
    }

    let derived = format!("{base_ver}.r{rev_count}.g{short_sha}");
    validate_arch_pkgver(&derived)?;
    Ok(derived)
}

fn run_git_capture(repo_root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(args)
        .output()
        .with_context(|| format!("spawn `git {}` in {}", args.join(" "), repo_root.display()))?;
    if !output.status.success() {
        bail!(
            "`git {}` failed in {}: {}",
            args.join(" "),
            repo_root.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    String::from_utf8(output.stdout)
        .with_context(|| format!("decode UTF-8 output from `git {}`", args.join(" ")))
}
