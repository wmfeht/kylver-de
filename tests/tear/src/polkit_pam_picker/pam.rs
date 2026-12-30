// SPDX-License-Identifier: MIT

use std::fs;
use std::path::Path;
use std::time::Duration;

use kylver_services::pam::{
    DEFAULT_PAM_SERVICE, FALLBACK_PAM_SERVICE, PamAuthResult, SecretBuffer,
    discover_user_avatar_in, map_pam_status, parse_gecos_display_name, resolve_pam_service_in,
    resolve_username_with,
};
use tear_host::Failure;

use super::PppApp;

pub(super) struct StatusCheckSpec {
    pub status: i32,
    pub err_msg: String,
    pub info_msg: String,
    pub override_name: Option<String>,
}

pub(super) fn seed_dirs(pam_dir: &Path, home_dir: &Path, icons_dir: &Path) -> Result<(), Failure> {
    for dir in [pam_dir, home_dir, icons_dir] {
        fs::create_dir_all(dir).map_err(|e| Failure::assert("mkdir-pam-seed", format!("{e}")))?;
    }
    fs::write(
        pam_dir.join(DEFAULT_PAM_SERVICE),
        "auth include system-auth\n",
    )
    .map_err(|e| Failure::assert("write-pam-default", format!("{e}")))?;
    fs::write(pam_dir.join("custom-lock"), "auth include system-auth\n")
        .map_err(|e| Failure::assert("write-pam-custom", format!("{e}")))?;
    fs::write(home_dir.join(".face.icon"), b"icon")
        .map_err(|e| Failure::assert("write-face-icon", format!("{e}")))?;
    fs::write(icons_dir.join("bob"), b"avatar")
        .map_err(|e| Failure::assert("write-acct-icon", format!("{e}")))?;
    Ok(())
}

pub(super) fn secret_op(app: &mut PppApp, push_str: &str, pop_count: usize, take_and_clear: bool) {
    app.err = run_secret_op(app, push_str, pop_count, take_and_clear).err();
}

fn run_secret_op(
    app: &mut PppApp,
    push_str: &str,
    pop_count: usize,
    take_and_clear: bool,
) -> Result<(), (String, String)> {
    for ch in push_str.chars() {
        app.secret_buf.push_char(ch);
        app.secret_model.push(ch);
    }
    pop_secret_chars(app, pop_count)?;
    if take_and_clear {
        verify_take_and_clear(app)?;
    }
    Ok(())
}

fn pop_secret_chars(app: &mut PppApp, pop_count: usize) -> Result<(), (String, String)> {
    for _ in 0..pop_count {
        let popped = app.secret_buf.pop_char();
        let expected = app.secret_model.pop().is_some();
        if popped != expected {
            return Err((
                "secret-buffer-pop-agrees".to_owned(),
                format!("pop_char returned {popped}, expected {expected}"),
            ));
        }
    }
    Ok(())
}

fn verify_take_and_clear(app: &mut PppApp) -> Result<(), (String, String)> {
    let mut taken = app.secret_buf.take_secret();
    if taken.as_bytes() != app.secret_model.as_bytes() {
        return Err((
            "secret-buffer-take-bytes".to_owned(),
            "take_secret bytes did not match model".to_owned(),
        ));
    }
    let dbg = format!("{taken:?}");
    if !app.secret_model.is_empty() && dbg.contains(&app.secret_model) {
        return Err((
            "secret-buffer-debug-redacted".to_owned(),
            format!("Debug leaked secret: {dbg}"),
        ));
    }
    taken.clear();
    if !taken.is_empty() || taken.len_bytes() != 0 {
        return Err((
            "secret-buffer-clear-empty".to_owned(),
            "clear() did not empty SecretBuffer".to_owned(),
        ));
    }
    app.secret_model.clear();
    Ok(())
}

pub(super) fn submit(app: &mut PppApp, username: String, password: String, force_mode: u8) {
    let forced = match force_mode % 4 {
        1 => Some(PamAuthResult::Authenticated),
        2 => Some(PamAuthResult::LockedOut {
            message: "forced lockout".to_owned(),
        }),
        3 => Some(PamAuthResult::Error("forced error".to_owned())),
        _ => None,
    };
    app.pam_mock.set_forced_result(forced);

    let Some(worker) = app.pam_worker.as_ref() else {
        return;
    };
    let req_id = app.pam_req_seq;
    app.pam_req_seq += 1;
    let secret = SecretBuffer::from_str_secret(&password);
    if let Err(e) = worker.submit(req_id, username.clone(), secret) {
        app.err = Some((
            "pam-worker-submit".to_owned(),
            format!("unexpected submit error: {e}"),
        ));
        return;
    }
    match worker.recv_timeout(Duration::from_secs(2)) {
        Ok(resp) => app.err = verify_pam_response(&username, req_id, resp).err(),
        Err(e) => {
            app.err = Some((
                "pam-worker-recv".to_owned(),
                format!("recv_timeout failed: {e}"),
            ));
        }
    }
}

fn verify_pam_response(
    username: &str,
    req_id: u64,
    resp: kylver_services::pam::PamAuthResponse,
) -> Result<(), (String, String)> {
    if resp.request_id != req_id {
        return Err((
            "pam-worker-req-id".to_owned(),
            format!("expected request_id {req_id}, got {}", resp.request_id),
        ));
    }
    if username.trim().is_empty() && !matches!(resp.result, PamAuthResult::Error(_)) {
        return Err((
            "pam-empty-user-error".to_owned(),
            format!("empty username did not return Error: {:?}", resp.result),
        ));
    }
    Ok(())
}

pub(super) fn check_status_and_service(app: &mut PppApp, spec: &StatusCheckSpec) {
    app.err = verify_status_mapping(spec)
        .and_then(|()| verify_service_resolution(&app.pam_dir, spec.override_name.as_deref()))
        .and_then(|()| verify_avatars_and_identity(&app.home_dir, &app.icons_dir))
        .err();
}

fn verify_status_mapping(spec: &StatusCheckSpec) -> Result<(), (String, String)> {
    let errs = if spec.err_msg.is_empty() {
        Vec::new()
    } else {
        vec![spec.err_msg.clone(), spec.err_msg.clone()]
    };
    let infos = if spec.info_msg.is_empty() {
        Vec::new()
    } else {
        vec![spec.info_msg.clone()]
    };
    let mapped = map_pam_status(spec.status, &errs, &infos, "pam strerror");
    let valid = match spec.status {
        0 => mapped == PamAuthResult::Authenticated,
        11 => matches!(mapped, PamAuthResult::LockedOut { .. }),
        _ => mapped.message().is_some_and(|m| !m.is_empty()),
    };
    if !valid {
        return Err((
            "pam-map-status".to_owned(),
            format!("unexpected map_pam_status({}): {mapped:?}", spec.status),
        ));
    }
    Ok(())
}

fn verify_service_resolution(
    pam_dir: &Path,
    override_name: Option<&str>,
) -> Result<(), (String, String)> {
    let svc = resolve_pam_service_in(pam_dir, override_name);
    let unsafe_name = svc.contains("..") || svc.contains('/') || svc.is_empty();
    if unsafe_name {
        return Err((
            "pam-service-safe".to_owned(),
            format!("unsafe resolved PAM service name: {svc:?}"),
        ));
    }
    let fallback_empty = resolve_pam_service_in(Path::new("/nonexistent/pam.d"), override_name);
    if fallback_empty != FALLBACK_PAM_SERVICE {
        return Err((
            "pam-service-fallback".to_owned(),
            format!("expected fallback {FALLBACK_PAM_SERVICE:?}, got {fallback_empty:?}"),
        ));
    }
    Ok(())
}

fn verify_avatars_and_identity(home_dir: &Path, icons_dir: &Path) -> Result<(), (String, String)> {
    if discover_user_avatar_in(None, icons_dir, "../etc/passwd").is_some() {
        return Err((
            "pam-avatar-traversal".to_owned(),
            "discover_user_avatar_in accepted traversal username".to_owned(),
        ));
    }
    if discover_user_avatar_in(Some(home_dir), icons_dir, "bob").is_none()
        || discover_user_avatar_in(None, icons_dir, "bob").is_none()
    {
        return Err((
            "pam-avatar-discovery".to_owned(),
            "discover_user_avatar_in missed seeded avatar".to_owned(),
        ));
    }
    let gecos_ok = parse_gecos_display_name("Alice Doe,Room 1,,").as_deref() == Some("Alice Doe")
        && parse_gecos_display_name("bad\0name,1").is_none();
    let user_ok = resolve_username_with(
        Some("  ".into()),
        Some("bob\0".into()),
        Some("carol".into()),
    )
    .as_deref()
        == Some("carol");
    if !gecos_ok || !user_ok {
        return Err((
            "pam-identity-helpers".to_owned(),
            "PAM identity helper returned unexpected value".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn check_invariants(app: &PppApp) -> Result<(), Failure> {
    if app.secret_buf.as_bytes() != app.secret_model.as_bytes() {
        return Err(Failure::assert(
            "secret-buffer-matches-model",
            "SecretBuffer bytes diverged from model",
        ));
    }
    if app.secret_buf.char_count() != app.secret_model.chars().count() {
        return Err(Failure::assert(
            "secret-buffer-char-count",
            format!(
                "char_count {} != {}",
                app.secret_buf.char_count(),
                app.secret_model.chars().count()
            ),
        ));
    }
    Ok(())
}
