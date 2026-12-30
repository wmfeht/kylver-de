// SPDX-License-Identifier: MIT

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use kylver_services::polkit::{
    HelperLine, PolkitDbusError, PolkitIdentity, PolkitPrompt, PolkitPromptKind, parse_helper_line,
    parse_polkit_identities, parse_username_from_passwd, resolve_polkit_helper_path_with,
    validate_block_device_path, validate_polkit_cookie, validate_polkit_username,
};
use tear_host::Failure;
use zbus::zvariant::OwnedValue;

use super::PppApp;

pub(super) struct EnqueueSpec {
    pub cookie: String,
    pub action_id: String,
    pub users: Vec<String>,
}

pub(super) struct DriveSpec {
    pub device: String,
    pub label: String,
}

pub(super) struct SelectSpec {
    pub cookie: String,
    pub username: String,
}

pub(super) struct ValidationSpec {
    pub cookie: String,
    pub username: String,
    pub device: String,
    pub helper_line: String,
}

pub(super) fn enqueue(app: &mut PppApp, spec: EnqueueSpec) {
    let ids: Vec<PolkitIdentity> = spec
        .users
        .into_iter()
        .enumerate()
        .map(|(i, u)| PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000 + i as u32),
            username: u,
        })
        .collect();
    let already_queued = app
        .polkit
        .snapshot()
        .queue
        .iter()
        .any(|p| p.cookie == spec.cookie);
    let mut rx = app.polkit.enqueue_test_prompt(
        spec.cookie.clone(),
        spec.action_id,
        "Auth required",
        "lock",
        ids,
    );
    if already_queued {
        if !matches!(rx.try_recv(), Ok(Err(PolkitDbusError::Failed(_)))) {
            app.err = Some((
                "polkit-duplicate-cookie-rejected".to_owned(),
                format!(
                    "duplicate cookie {:?} did not return Failed error",
                    spec.cookie
                ),
            ));
        }
        return;
    }
    app.polkit_rxs.push((spec.cookie, rx));
}

pub(super) fn unlock_drive(app: &mut PppApp, spec: DriveSpec) {
    let valid = validate_block_device_path(&spec.device).is_ok();
    let res = app.polkit.unlock_drive(spec.device.clone(), spec.label);
    if valid != res.is_ok() {
        app.err = Some((
            "unlock-drive-validates-device".to_owned(),
            format!(
                "device={:?} valid={valid} but unlock_drive={res:?}",
                spec.device
            ),
        ));
    }
}

pub(super) fn select_identity(app: &mut PppApp, spec: &SelectSpec) {
    let snap = app.polkit.snapshot();
    let exists_in_prompt = snap
        .queue
        .iter()
        .find(|p| p.cookie == spec.cookie)
        .is_some_and(|p| p.identities.iter().any(|id| id.username == spec.username));
    let updated = app.polkit.select_identity(&spec.cookie, &spec.username);
    if updated != exists_in_prompt {
        app.err = Some((
            "select-identity-membership".to_owned(),
            format!(
                "select_identity({:?}, {:?})={updated} != {exists_in_prompt}",
                spec.cookie, spec.username
            ),
        ));
    }
}

pub(super) fn cancel(app: &mut PppApp, cookie: &str) {
    let existed = app
        .polkit
        .snapshot()
        .queue
        .iter()
        .any(|p| p.cookie == cookie);
    let cancelled = app.polkit.cancel(cookie);
    if cancelled != existed {
        app.err = Some((
            "polkit-cancel-return".to_owned(),
            format!("cancel({cookie:?})={cancelled} != existed={existed}"),
        ));
        return;
    }
    if cancelled && let Some(pos) = app.polkit_rxs.iter().position(|(c, _)| c == cookie) {
        let (_, mut rx) = app.polkit_rxs.remove(pos);
        if !matches!(rx.try_recv(), Ok(Err(PolkitDbusError::Cancelled(_)))) {
            app.err = Some((
                "polkit-cancel-notifies-rx".to_owned(),
                format!("cancelled cookie {cookie:?} did not deliver Cancelled error"),
            ));
        }
    }
}

pub(super) fn cancel_all(app: &mut PppApp) {
    app.polkit.cancel_all();
    for (cookie, mut rx) in app.polkit_rxs.drain(..) {
        if !matches!(rx.try_recv(), Ok(Err(PolkitDbusError::Cancelled(_)))) {
            app.err = Some((
                "polkit-cancel-all-notifies".to_owned(),
                format!("cancel_all did not deliver Cancelled for {cookie:?}"),
            ));
            return;
        }
    }
}

pub(super) fn check_validation(app: &mut PppApp, spec: &ValidationSpec) {
    app.err = verify_cookie_and_user(spec)
        .and_then(|()| verify_device_path(&spec.device))
        .and_then(|()| verify_helper_line(&spec.helper_line))
        .err();
}

fn verify_cookie_and_user(spec: &ValidationSpec) -> Result<(), (String, String)> {
    let bad_cookie =
        spec.cookie.is_empty() || spec.cookie.chars().any(|c| matches!(c, '\n' | '\r' | '\0'));
    if validate_polkit_cookie(&spec.cookie).is_ok() == bad_cookie {
        return Err((
            "polkit-cookie-validation".to_owned(),
            format!(
                "cookie {:?} bad={bad_cookie} disagreed with validator",
                spec.cookie
            ),
        ));
    }
    let ids = vec![PolkitIdentity {
        kind: "unix-user".to_owned(),
        uid: Some(1000),
        username: "alice".to_owned(),
    }];
    let valid_user = spec.username == "alice";
    if validate_polkit_username(&spec.username, &ids).is_ok() != valid_user {
        return Err((
            "polkit-username-validation".to_owned(),
            format!("username {:?} expected valid={valid_user}", spec.username),
        ));
    }
    Ok(())
}

fn has_bad_device_segments(device: &str) -> bool {
    ["..", "//", "/./"].iter().any(|pat| device.contains(pat))
        || device.ends_with("/.")
        || device.ends_with('/')
}

fn is_unsafe_device(device: &str) -> bool {
    let bad_prefix = device.starts_with('-') || !device.starts_with("/dev/");
    let bad_char = device.chars().any(|c| c.is_control() || c.is_whitespace());
    bad_prefix || bad_char || has_bad_device_segments(device)
}

fn verify_device_path(device: &str) -> Result<(), (String, String)> {
    if validate_block_device_path(device).is_ok() && is_unsafe_device(device) {
        return Err((
            "polkit-device-traversal-rejected".to_owned(),
            format!("unsafe block device path accepted: {device:?}"),
        ));
    }
    Ok(())
}

fn verify_helper_line(line: &str) -> Result<(), (String, String)> {
    let parsed = parse_helper_line(line);
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let ok = match &parsed {
        HelperLine::Success => trimmed == "SUCCESS",
        HelperLine::Failure => trimmed == "FAILURE",
        HelperLine::PamPromptEchoOff(_) => trimmed.starts_with("PAM_PROMPT_ECHO_OFF"),
        HelperLine::PamPromptEchoOn(_) => trimmed.starts_with("PAM_PROMPT_ECHO_ON"),
        HelperLine::PamErrorMsg(_) => trimmed.starts_with("PAM_ERROR_MSG"),
        HelperLine::PamTextInfo(_) => trimmed.starts_with("PAM_TEXT_INFO"),
        HelperLine::Unknown(u) => u == trimmed,
    };
    if !ok {
        return Err((
            "polkit-helper-line-parse".to_owned(),
            format!("parse_helper_line({line:?}) = {parsed:?}"),
        ));
    }
    Ok(())
}

pub(super) fn check_identities_and_passwd(app: &mut PppApp) {
    app.err = verify_passwd()
        .and_then(|()| verify_identities())
        .and_then(|()| verify_helper_override())
        .err();
}

fn verify_passwd() -> Result<(), (String, String)> {
    let passwd = "# comment\nroot:x:0:0:root:/root:/bin/bash\nalice:x:1000:1000:Alice:/home/alice:/bin/zsh\n:x:500:500::/:\n";
    let ok = parse_username_from_passwd(passwd, 1000).as_deref() == Some("alice")
        && parse_username_from_passwd(passwd, 500).is_none();
    if !ok {
        return Err((
            "passwd-parse".to_owned(),
            "parse_username_from_passwd failed".to_owned(),
        ));
    }
    Ok(())
}

fn verify_identities() -> Result<(), (String, String)> {
    let mut details_u32 = HashMap::new();
    details_u32.insert("uid".to_owned(), OwnedValue::from(0u32));
    let mut details_neg = HashMap::new();
    details_neg.insert("uid".to_owned(), OwnedValue::from(-5i32));
    let raw = vec![
        ("unix-user".to_owned(), details_u32),
        ("unix-user".to_owned(), details_neg),
        ("unix-group".to_owned(), HashMap::new()),
    ];
    let parsed = parse_polkit_identities(&raw);
    let ok = parsed.len() == 2 && parsed[0].uid == Some(0) && parsed[1].uid.is_none();
    if !ok {
        return Err((
            "polkit-identities-parse".to_owned(),
            format!("unexpected parsed identities: {parsed:?}"),
        ));
    }
    Ok(())
}

fn verify_helper_override() -> Result<(), (String, String)> {
    let bad = resolve_polkit_helper_path_with(Some("/usr/../bin/evil"), &[]);
    if bad == Path::new("/usr/../bin/evil") {
        return Err((
            "polkit-helper-traversal-rejected".to_owned(),
            "resolve_polkit_helper_path_with accepted traversal path".to_owned(),
        ));
    }
    Ok(())
}

fn check_unique_cookies(queue: &[PolkitPrompt]) -> Result<(), Failure> {
    let mut seen = BTreeSet::new();
    for prompt in queue {
        if !seen.insert(prompt.cookie.as_str()) {
            return Err(Failure::assert(
                "polkit-unique-cookies",
                format!(
                    "duplicate cookie {:?} present in PolkitState.prompts",
                    prompt.cookie
                ),
            ));
        }
    }
    Ok(())
}

fn check_priority_order(queue: &[PolkitPrompt]) -> Result<(), Failure> {
    let first_drive = queue
        .iter()
        .position(|p| matches!(p.kind, PolkitPromptKind::DriveUnlock { .. }));
    let last_polkit = queue
        .iter()
        .rposition(|p| matches!(p.kind, PolkitPromptKind::Polkit));
    if let (Some(drive_idx), Some(polkit_idx)) = (first_drive, last_polkit)
        && polkit_idx > drive_idx
    {
        return Err(Failure::assert(
            "polkit-priority-order",
            "Polkit prompt appeared after DriveUnlock prompt in queue",
        ));
    }
    Ok(())
}

pub(super) fn check_invariants(app: &PppApp) -> Result<(), Failure> {
    let snap = app.polkit.snapshot();
    if snap.active != snap.queue.first().cloned() {
        return Err(Failure::assert(
            "polkit-active-equals-front",
            "PolkitSnapshot.active != queue.first()",
        ));
    }
    check_unique_cookies(&snap.queue)?;
    check_priority_order(&snap.queue)
}
