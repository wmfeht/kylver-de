// SPDX-License-Identifier: MIT

use std::env;
use std::process::Command;

fn main() {
    println!("cargo::rerun-if-env-changed=KYLVER_RELEASE_TAG");
    println!("cargo::rerun-if-env-changed=KYLVER_BUILD_COMMIT");
    println!("cargo::rerun-if-env-changed=KYLVER_BUILD_KIND");
    println!("cargo::rerun-if-env-changed=KYLVER_UPDATER");

    let updater = parse_updater_flag();
    println!("cargo::rustc-env=KYLVER_COMPILED_UPDATER={updater}");

    let release_tag = env_non_empty("KYLVER_RELEASE_TAG").unwrap_or_default();
    if !release_tag.is_empty() && !is_valid_release_tag(&release_tag) {
        panic!("invalid KYLVER_RELEASE_TAG `{release_tag}`");
    }
    println!("cargo::rustc-env=KYLVER_COMPILED_RELEASE_TAG={release_tag}");

    let build_kind = resolve_build_kind(&release_tag);
    println!("cargo::rustc-env=KYLVER_COMPILED_BUILD_KIND={build_kind}");

    let commit = resolve_commit();
    println!("cargo::rustc-env=KYLVER_COMPILED_BUILD_COMMIT={commit}");
}

fn env_non_empty(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|val| val.trim().to_owned())
        .filter(|val| !val.is_empty())
}

fn parse_updater_flag() -> &'static str {
    match env_non_empty("KYLVER_UPDATER").as_deref() {
        None | Some("enabled") => "enabled",
        Some("disabled") => "disabled",
        Some(other) => {
            panic!("invalid KYLVER_UPDATER `{other}`: expected `enabled` or `disabled`")
        }
    }
}

fn resolve_build_kind(release_tag: &str) -> &'static str {
    if let Some(explicit) = env_non_empty("KYLVER_BUILD_KIND") {
        return match explicit.as_str() {
            "stable" => "stable",
            "alpha" => "alpha",
            "beta" => "beta",
            "rc" => "rc",
            "nightly" => "nightly",
            "dev" => "dev",
            other => panic!("invalid KYLVER_BUILD_KIND `{other}`"),
        };
    }
    if release_tag.is_empty() {
        return "dev";
    }
    if release_tag.contains("-alpha.") {
        "alpha"
    } else if release_tag.contains("-beta.") {
        "beta"
    } else if release_tag.contains("-rc.") {
        "rc"
    } else if release_tag.contains("-nightly.") {
        "nightly"
    } else {
        "stable"
    }
}

fn resolve_commit() -> String {
    if let Some(explicit) = env_non_empty("KYLVER_BUILD_COMMIT") {
        if !is_lower_hex_sha(&explicit) {
            panic!("invalid KYLVER_BUILD_COMMIT `{explicit}`: expected 40-char lowercase hex SHA");
        }
        return explicit;
    }
    git_head_commit().unwrap_or_default()
}

fn git_head_commit() -> Option<String> {
    let output = Command::new("git")
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8(output.stdout).ok()?;
    let trimmed = sha.trim();
    is_lower_hex_sha(trimmed).then(|| trimmed.to_owned())
}

fn is_lower_hex_sha(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_valid_release_tag(tag: &str) -> bool {
    let Some(rest) = tag.strip_prefix('v') else {
        return false;
    };
    let (core, suffix) = match rest.split_once('-') {
        Some((c, s)) => (c, Some(s)),
        None => (rest, None),
    };
    let mut parts = core.split('.');
    let valid_core = parts
        .by_ref()
        .take(3)
        .filter(|part| is_strict_u64(part))
        .count()
        == 3
        && parts.next().is_none();
    if !valid_core {
        return false;
    }
    match suffix {
        None => true,
        Some(pre) => is_valid_prerelease(pre),
    }
}

fn is_valid_prerelease(suffix: &str) -> bool {
    let mut parts = suffix.split('.');
    let Some(kind) = parts.next() else {
        return false;
    };
    match kind {
        "alpha" | "beta" | "rc" => {
            matches!(parts.next(), Some(n) if is_strict_positive_u64(n)) && parts.next().is_none()
        }
        "nightly" => {
            let Some(date) = parts.next() else {
                return false;
            };
            if date.len() != 8 || !date.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            match parts.next() {
                None => true,
                Some(n) => is_strict_positive_u64(n) && parts.next().is_none(),
            }
        }
        _ => false,
    }
}

fn is_strict_u64(part: &str) -> bool {
    !part.is_empty()
        && (part == "0" || !part.starts_with('0'))
        && part.bytes().all(|b| b.is_ascii_digit())
        && part.parse::<u64>().is_ok()
}

fn is_strict_positive_u64(part: &str) -> bool {
    is_strict_u64(part) && part != "0"
}
