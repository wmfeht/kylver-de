// SPDX-License-Identifier: MIT

//! Match notification invocation targets to compositor windows.

use kylver_protocol::ipc::WindowSummary;

/// Resolves the best matching compositor window ID for a notification invoke target using
/// Kylver's native [`WindowSummary`] list (matching `desktop_entry` then `app_name` against
/// `app_id`, including reverse-DNS last-segment matching).
#[must_use]
pub fn match_notification_window_id(
    windows: &[WindowSummary],
    desktop_entry: Option<&str>,
    app_name: &str,
) -> Option<u64> {
    if windows.is_empty() {
        return None;
    }

    desktop_entry
        .and_then(|entry| match_desktop_entry(windows, entry))
        .or_else(|| match_app_name(windows, app_name))
        .map(|window| window.id)
}

fn match_desktop_entry<'a>(windows: &'a [WindowSummary], entry: &str) -> Option<&'a WindowSummary> {
    let trimmed = entry.trim();
    let stripped = trimmed
        .strip_suffix(".desktop")
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_lowercase();
    if stripped.is_empty() {
        return None;
    }
    find_window_by_app_id(windows, &stripped).or_else(|| {
        let (_, last) = stripped.rsplit_once('.')?;
        if last.is_empty() {
            return None;
        }
        find_window_by_app_id(windows, last)
    })
}

fn match_app_name<'a>(windows: &'a [WindowSummary], app_name: &str) -> Option<&'a WindowSummary> {
    let app_lower = app_name.trim().to_ascii_lowercase();
    if app_lower.is_empty() {
        return None;
    }
    find_window_by_app_id(windows, &app_lower).or_else(|| {
        let hyphenated = app_lower.replace(' ', "-");
        if hyphenated == app_lower {
            return None;
        }
        find_window_by_app_id(windows, &hyphenated)
    })
}

fn find_window_by_app_id<'a>(
    windows: &'a [WindowSummary],
    needle_lower: &str,
) -> Option<&'a WindowSummary> {
    windows
        .iter()
        .find(|w| !w.stashed && w.app_id.eq_ignore_ascii_case(needle_lower))
        .or_else(|| {
            windows.iter().find(|w| {
                !w.stashed
                    && w.app_id
                        .rsplit('.')
                        .next()
                        .is_some_and(|seg| seg.eq_ignore_ascii_case(needle_lower))
            })
        })
}
