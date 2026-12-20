// SPDX-License-Identifier: MIT

use super::PamAuthResult;

// Linux-PAM return code constants (from `<security/_pam_types.h>`).
pub(crate) const PAM_SUCCESS: i32 = 0;
pub(crate) const PAM_PERM_DENIED: i32 = 6;
pub(crate) const PAM_AUTH_ERR: i32 = 7;
pub(crate) const PAM_CRED_INSUFFICIENT: i32 = 8;
pub(crate) const PAM_AUTHINFO_UNAVAIL: i32 = 9;
pub(crate) const PAM_USER_UNKNOWN: i32 = 10;
pub(crate) const PAM_MAXTRIES: i32 = 11;
pub(crate) const PAM_NEW_AUTHTOK_REQD: i32 = 12;
pub(crate) const PAM_ACCT_EXPIRED: i32 = 13;
pub(crate) const PAM_AUTHTOK_EXPIRED: i32 = 27;

/// Maps a Linux-PAM return status plus any `PAM_ERROR_MSG` / `PAM_TEXT_INFO` conversation messages
/// (such as `pam_faillock` lockout banners) into a [`PamAuthResult`].
#[must_use]
pub fn map_pam_status(
    status: i32,
    error_messages: &[String],
    info_messages: &[String],
    strerror: &str,
) -> PamAuthResult {
    if status == PAM_SUCCESS {
        return PamAuthResult::Authenticated;
    }

    let combined = combine_pam_messages(error_messages, info_messages);
    let looks_locked_out = status == PAM_MAXTRIES || is_lockout_message(&combined);

    if looks_locked_out {
        return PamAuthResult::LockedOut {
            message: lockout_message(combined, strerror),
        };
    }

    match status {
        PAM_AUTH_ERR
        | PAM_PERM_DENIED
        | PAM_CRED_INSUFFICIENT
        | PAM_AUTHINFO_UNAVAIL
        | PAM_USER_UNKNOWN
        | PAM_ACCT_EXPIRED
        | PAM_AUTHTOK_EXPIRED
        | PAM_NEW_AUTHTOK_REQD => PamAuthResult::Denied {
            message: denial_message(status, combined, strerror),
        },
        _ => PamAuthResult::Error(error_message(status, combined, strerror)),
    }
}

fn lockout_message(combined: String, strerror: &str) -> String {
    if !combined.is_empty() {
        combined
    } else if !strerror.trim().is_empty() {
        strerror.trim().to_owned()
    } else {
        "Account temporarily locked due to too many failed attempts".to_owned()
    }
}

fn denial_message(status: i32, combined: String, strerror: &str) -> String {
    if !combined.is_empty() {
        combined
    } else if status == PAM_AUTH_ERR {
        "Authentication failed".to_owned()
    } else if !strerror.trim().is_empty() {
        strerror.trim().to_owned()
    } else {
        "Authentication denied".to_owned()
    }
}

fn error_message(status: i32, combined: String, strerror: &str) -> String {
    if !combined.is_empty() {
        combined
    } else if !strerror.trim().is_empty() {
        format!("PAM error ({status}): {}", strerror.trim())
    } else {
        format!("PAM error ({status})")
    }
}

fn combine_pam_messages(error_messages: &[String], info_messages: &[String]) -> String {
    let mut parts = Vec::new();
    for msg in error_messages.iter().chain(info_messages.iter()) {
        let trimmed = msg.trim();
        if !trimmed.is_empty() && !parts.iter().any(|existing: &String| existing == trimmed) {
            parts.push(trimmed.to_owned());
        }
    }
    parts.join(" ")
}

fn is_lockout_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("account is locked")
        || lower.contains("account locked")
        || lower.contains("locked due to")
        || lower.contains("lockout")
        || lower.contains("too many failed")
        || lower.contains("left to unlock")
}
