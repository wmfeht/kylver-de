// SPDX-License-Identifier: MIT

use anyhow::{Result, bail};

use super::SessionMode;
use super::detect::TargetProfile;

pub(crate) const SDDM_DISABLED_PREFIX: &str = "# disabled-by-kylver: ";
pub(crate) const KYLVER_SESSION_DESKTOP: &str = "kylver.desktop";
pub(crate) const GREETD_AUTOLOGIN_CMD: &str =
    "systemd-cat --identifier=kylver-session /usr/bin/kylver --session";
pub(crate) const GREETD_TUIGREET_CMD: &str =
    "tuigreet --time --sessions /usr/share/wayland-sessions --cmd '/usr/bin/kylver --session'";
pub(crate) const GREETD_AGREETY_CMD: &str = "agreety --cmd '/usr/bin/kylver --session'";

pub(crate) fn validate_username(user: &str) -> Result<()> {
    if user.is_empty() {
        bail!("target username must not be empty");
    }
    if user.len() > 64 {
        bail!("target username `{user}` exceeds 64 characters");
    }
    let valid = user
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'$'));
    if !valid || user.starts_with('-') {
        bail!("invalid target username `{user}`");
    }
    Ok(())
}

pub(crate) fn has_sddm_autologin_section(content: &str) -> bool {
    content.lines().any(|line| line.trim() == "[Autologin]")
}

pub(crate) fn is_ini_section_header(trimmed: &str) -> bool {
    trimmed.len() >= 2
        && trimmed.starts_with('[')
        && trimmed.ends_with(']')
        && !trimmed[1..trimmed.len() - 1].contains(']')
}

pub(crate) fn render_sddm_autologin(src: &str, user: &str) -> String {
    let mut out = String::with_capacity(src.len() + 64);
    let mut in_auto = false;
    let mut saw_section = false;
    let mut saw_user = false;
    let mut saw_session = false;

    for line in src.lines() {
        let trimmed = line.trim();
        if is_ini_section_header(trimmed) {
            if in_auto {
                flush_missing_autologin_keys(&mut out, user, saw_user, saw_session);
            }
            if trimmed == "[Autologin]" {
                in_auto = true;
                saw_section = true;
                saw_user = false;
                saw_session = false;
            } else {
                in_auto = false;
            }
            out.push_str(line);
            out.push('\n');
            continue;
        }

        if in_auto && is_ini_key(trimmed, "Session") {
            out.push_str("Session=");
            out.push_str(KYLVER_SESSION_DESKTOP);
            out.push('\n');
            saw_session = true;
            continue;
        }

        if in_auto && is_ini_key(trimmed, "User") {
            saw_user = true;
        }

        out.push_str(line);
        out.push('\n');
    }

    if in_auto {
        flush_missing_autologin_keys(&mut out, user, saw_user, saw_session);
    } else if !saw_section {
        out.push_str("\n[Autologin]\nUser=");
        out.push_str(user);
        out.push_str("\nSession=");
        out.push_str(KYLVER_SESSION_DESKTOP);
        out.push('\n');
    }

    out
}

pub(crate) fn render_sddm_new_autologin(user: &str) -> String {
    format!("[Autologin]\nUser={user}\nSession={KYLVER_SESSION_DESKTOP}\n")
}

pub(crate) fn render_sddm_picker(src: &str) -> String {
    let mut out = String::with_capacity(src.len() + 64);
    let mut in_auto = false;

    for line in src.lines() {
        let trimmed = line.trim();
        if trimmed == "[Autologin]" {
            in_auto = true;
            out.push_str(SDDM_DISABLED_PREFIX);
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if is_ini_section_header(trimmed) {
            in_auto = false;
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if in_auto && !trimmed.is_empty() && !trimmed.starts_with('#') {
            out.push_str(SDDM_DISABLED_PREFIX);
        }
        out.push_str(line);
        out.push('\n');
    }

    out
}

pub(crate) fn render_greetd_config(
    mode: SessionMode,
    target: TargetProfile,
    user: Option<&str>,
    has_tuigreet: bool,
) -> String {
    let mode_label = mode.as_str();
    let greeter_cmd = if has_tuigreet {
        GREETD_TUIGREET_CMD
    } else {
        GREETD_AGREETY_CMD
    };

    let mut out = format!(
        "# Configured by kylver-de ({mode_label}).\n\
         # Restore previous configuration with: sudo kylverctl login-manager restore\n"
    );
    if target == TargetProfile::Omarchy {
        let restore_user = user.unwrap_or("<user>");
        out.push_str(&format!(
            "# Or restore Omarchy's default login with: sudo omarchy-system-login {restore_user} --autologin\n"
        ));
    }

    out.push_str("\n[terminal]\nvt = 1\n");

    if mode == SessionMode::Autologin {
        let autologin_user = user.unwrap_or("");
        out.push_str(&format!(
            "\n[initial_session]\ncommand = \"{GREETD_AUTOLOGIN_CMD}\"\nuser = \"{autologin_user}\"\n"
        ));
    }

    out.push_str(&format!(
        "\n[default_session]\ncommand = \"{greeter_cmd}\"\nuser = \"greeter\"\n"
    ));

    out
}

fn flush_missing_autologin_keys(out: &mut String, user: &str, saw_user: bool, saw_session: bool) {
    if !saw_user {
        out.push_str("User=");
        out.push_str(user);
        out.push('\n');
    }
    if !saw_session {
        out.push_str("Session=");
        out.push_str(KYLVER_SESSION_DESKTOP);
        out.push('\n');
    }
}

fn is_ini_key(trimmed: &str, key: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix(key) else {
        return false;
    };
    rest.trim_start().starts_with('=')
}
