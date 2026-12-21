// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use kylver_protocol::ipc::{CaptureEventPayload, CaptureStatusSnapshot};
use serde::{Deserialize, Serialize};

use super::{ServiceHub, ServiceSlice};
use crate::launcher::actions::parse_exec_argv;
use crate::notifications::MAX_NOTIFICATION_HISTORY_LIMIT;
use crate::{IncomingNotification, NotificationSnapshot, NotificationUrgency};

pub const SCREENSHOT_ANNOTATE_ACTION_KEY: &str = "annotate";
const MAX_NOTIFICATION_PATHS: usize = MAX_NOTIFICATION_HISTORY_LIMIT;

/// Single completed screenshot or video recording tracked in [`CaptureServiceSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentCaptureEntry {
    /// `"screenshot"` or `"recording"`.
    pub kind: String,
    /// Full filesystem path to the saved PNG or MP4 file.
    pub path: String,
    /// Optional companion 16-bit ST 2084 PQ HDR PNG path when `screenshot_mode = "both"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr_path: Option<String>,
    /// Display filename basename.
    pub filename: String,
    /// Captured width in pixels.
    pub width: u32,
    /// Captured height in pixels.
    pub height: u32,
    /// Optional duration in milliseconds (for video recordings).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Unix epoch timestamp in milliseconds when the capture completed.
    pub timestamp_unix_ms: u64,
}

/// Reactive shell-side screen/video capture snapshot combining live compositor recording state
/// with recent captures and the latest lifecycle event.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureServiceSnapshot {
    /// Live capture/recording state reported by the compositor.
    pub status: CaptureStatusSnapshot,
    /// Newest-first bounded history of screenshots and recordings saved during this session.
    pub recent: Vec<RecentCaptureEntry>,
    /// Most recent capture lifecycle event received from the compositor, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event: Option<CaptureEventPayload>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub notification_paths: BTreeMap<u32, String>,
}

#[derive(Debug, PartialEq, Eq)]
struct CaptureToastSpec {
    summary: String,
    body: String,
    urgency: NotificationUrgency,
    actions: Vec<String>,
}

#[must_use]
pub fn annotated_output_path(input: &Path) -> PathBuf {
    let mut filename = input
        .file_stem()
        .filter(|s| !s.is_empty())
        .map_or_else(|| OsString::from("screenshot"), OsStr::to_os_string);
    filename.push("-annotated.");
    match input.extension().filter(|s| !s.is_empty()) {
        Some(ext) => filename.push(ext),
        None => filename.push("png"),
    }
    input.with_file_name(filename)
}

fn substitute_placeholders(arg: &str, input: &str, output: &str) -> String {
    let mut out = String::with_capacity(arg.len());
    let mut rest = arg;
    while let Some(idx) = rest.find('{') {
        out.push_str(&rest[..idx]);
        let after = &rest[idx..];
        if let Some(tail) = after.strip_prefix("{input}") {
            out.push_str(input);
            rest = tail;
        } else if let Some(tail) = after.strip_prefix("{output}") {
            out.push_str(output);
            rest = tail;
        } else {
            out.push('{');
            rest = &after[1..];
        }
    }
    out.push_str(rest);
    out
}

pub fn build_annotate_command(
    template: &str,
    input: &Path,
    output: &Path,
) -> Result<(String, Vec<String>), String> {
    let argv = parse_exec_argv(template.trim());
    let Some((program, raw_args)) = argv.split_first() else {
        return Err("screenshot annotator command is empty".to_owned());
    };
    if program.trim().is_empty() {
        return Err("screenshot annotator command is empty".to_owned());
    }
    let input_str = input
        .to_str()
        .ok_or_else(|| "screenshot path contains invalid UTF-8".to_owned())?;
    let output_str = output
        .to_str()
        .ok_or_else(|| "annotated output path contains invalid UTF-8".to_owned())?;
    // Substitute placeholders after tokenization so untrusted filenames remain single argv elements.
    let args = raw_args
        .iter()
        .map(|arg| substitute_placeholders(arg, input_str, output_str))
        .collect();
    Ok((program.clone(), args))
}

fn filename(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(path)
}

fn companion_hdr_path<'a>(path: &str, hdr_path: Option<&'a str>) -> Option<&'a str> {
    hdr_path
        .map(str::trim)
        .filter(|hdr| !hdr.is_empty() && *hdr != path)
}

fn capture_toast(event: &CaptureEventPayload) -> Option<CaptureToastSpec> {
    match event {
        CaptureEventPayload::ScreenshotSaved {
            path,
            hdr_path,
            width,
            height,
            copied_to_clipboard,
            ..
        } => {
            let name = filename(path);
            let files_label = match companion_hdr_path(path, hdr_path.as_deref()) {
                Some(hdr) => format!("{name} + {}", filename(hdr)),
                None => name.to_owned(),
            };
            let clip_note = if *copied_to_clipboard {
                " • copied to clipboard"
            } else {
                ""
            };
            let actions = if path.trim().is_empty() {
                Vec::new()
            } else {
                vec![
                    SCREENSHOT_ANNOTATE_ACTION_KEY.to_owned(),
                    "Annotate".to_owned(),
                ]
            };
            Some(CaptureToastSpec {
                summary: "Screenshot Saved".to_owned(),
                body: format!("{files_label} ({width}×{height}){clip_note}"),
                urgency: NotificationUrgency::Normal,
                actions,
            })
        }
        CaptureEventPayload::RecordingStopped {
            path,
            duration_ms,
            width,
            height,
            ..
        } => {
            let name = filename(path);
            let secs = duration_ms / 1000;
            Some(CaptureToastSpec {
                summary: "Recording Saved".to_owned(),
                body: format!(
                    "{name} ({width}×{height} • {:02}:{:02})",
                    secs / 60,
                    secs % 60
                ),
                urgency: NotificationUrgency::Normal,
                actions: Vec::new(),
            })
        }
        CaptureEventPayload::Error { message } => Some(CaptureToastSpec {
            summary: "Capture Error".to_owned(),
            body: message.clone(),
            urgency: NotificationUrgency::Critical,
            actions: Vec::new(),
        }),
        CaptureEventPayload::RecordingStarted { .. } => None,
    }
}

impl CaptureServiceSnapshot {
    fn record_notification_path(&mut self, notification_id: u32, path: String) {
        self.notification_paths.insert(notification_id, path);
        while self.notification_paths.len() > MAX_NOTIFICATION_PATHS {
            if let Some(oldest) = self.notification_paths.keys().next().copied() {
                self.notification_paths.remove(&oldest);
            } else {
                break;
            }
        }
    }

    #[must_use]
    pub fn screenshot_path_for_notification(&self, notification_id: u32) -> Option<&str> {
        self.notification_paths
            .get(&notification_id)
            .map(String::as_str)
    }

    pub(super) fn prune_notification_paths(
        &mut self,
        notifications: &NotificationSnapshot,
    ) -> bool {
        if self.notification_paths.is_empty() {
            return false;
        }
        let before = self.notification_paths.len();
        self.notification_paths.retain(|id, _| {
            notifications.active_toasts.iter().any(|t| t.id() == *id)
                || notifications.history.iter().any(|h| h.id == *id)
        });
        self.notification_paths.len() != before
    }

    fn record(&mut self, event: CaptureEventPayload, now_ms: u64) {
        match &event {
            CaptureEventPayload::ScreenshotSaved {
                path,
                hdr_path,
                width,
                height,
                copied_to_clipboard: _,
                annotate: _,
            } => {
                let normalized_hdr =
                    companion_hdr_path(path, hdr_path.as_deref()).map(str::to_owned);
                self.status.last_screenshot_path = Some(path.clone());
                self.push_recent(RecentCaptureEntry {
                    kind: "screenshot".to_owned(),
                    path: path.clone(),
                    hdr_path: normalized_hdr,
                    filename: filename(path).to_owned(),
                    width: *width,
                    height: *height,
                    duration_ms: None,
                    timestamp_unix_ms: now_ms,
                });
            }
            CaptureEventPayload::RecordingStopped {
                path,
                duration_ms,
                width,
                height,
                ..
            } => {
                self.status.last_recording_path = Some(path.clone());
                self.push_recent(RecentCaptureEntry {
                    kind: "recording".to_owned(),
                    path: path.clone(),
                    hdr_path: None,
                    filename: filename(path).to_owned(),
                    width: *width,
                    height: *height,
                    duration_ms: Some(*duration_ms),
                    timestamp_unix_ms: now_ms,
                });
            }
            CaptureEventPayload::RecordingStarted { .. } | CaptureEventPayload::Error { .. } => {}
        }

        self.last_event = Some(event);
    }

    fn push_recent(&mut self, entry: RecentCaptureEntry) {
        const MAX_RECENT_CAPTURES: usize = 12;
        self.recent.retain(|e| e.path != entry.path);
        self.recent.insert(0, entry);
        self.recent.truncate(MAX_RECENT_CAPTURES);
    }
}

impl ServiceHub {
    /// Records a [`CaptureEventPayload`] received from the compositor, updates recent capture
    /// history, wakes [`ServiceSlice::Capture`] subscribers, and posts a desktop notification
    /// toast summarizing the capture result.
    pub fn record_capture_event(&self, event: CaptureEventPayload) {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|d| u64::try_from(d.as_millis()).ok())
            .unwrap_or(0);

        let screenshot_path = match &event {
            CaptureEventPayload::ScreenshotSaved { path, .. } if !path.trim().is_empty() => {
                Some(path.clone())
            }
            _ => None,
        };
        let toast = capture_toast(&event);
        self.inner.mutate_slice(ServiceSlice::Capture, |snap| {
            snap.capture.record(event, now_ms);
            true
        });

        if let Some(spec) = toast {
            let incoming = IncomingNotification {
                app_name: "Kylver Capture".to_owned(),
                summary: spec.summary,
                body: spec.body,
                actions: spec.actions,
                urgency: spec.urgency,
                expire_timeout: 4500,
                ..IncomingNotification::default()
            };
            let outcome = self.inner.notifications.ingest(incoming);
            let next_notif = self.inner.notifications.snapshot();
            self.inner.mutate_slices(|snap| {
                let recorded_path = if !outcome.ignored
                    && let Some(path) = screenshot_path
                {
                    snap.capture.record_notification_path(outcome.id, path);
                    true
                } else {
                    false
                };
                snap.notifications = std::sync::Arc::new(next_notif);
                if recorded_path {
                    vec![ServiceSlice::Capture, ServiceSlice::Notifications]
                } else {
                    vec![ServiceSlice::Notifications]
                }
            });
        }
    }

    #[must_use]
    pub fn screenshot_path_for_notification(&self, notification_id: u32) -> Option<String> {
        self.snapshot()
            .capture
            .screenshot_path_for_notification(notification_id)
            .map(str::to_owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DEFAULT_ANNOTATE_COMMAND;

    #[test]
    fn dual_screenshot_reports_both_sdr_and_hdr_files() {
        let event = CaptureEventPayload::ScreenshotSaved {
            path: "/tmp/shot-1.png".to_owned(),
            hdr_path: Some("/tmp/shot-1-hdr.png".to_owned()),
            width: 3840,
            height: 2160,
            copied_to_clipboard: true,
            annotate: false,
        };

        let spec = capture_toast(&event).expect("screenshot toast");
        assert_eq!(spec.summary, "Screenshot Saved");
        assert_eq!(
            spec.body,
            "shot-1.png + shot-1-hdr.png (3840×2160) • copied to clipboard"
        );
        assert_eq!(spec.urgency, NotificationUrgency::Normal);
        assert_eq!(spec.actions, vec!["annotate", "Annotate"]);

        let mut snap = CaptureServiceSnapshot::default();
        snap.record(event, 42);
        assert_eq!(
            snap.status.last_screenshot_path.as_deref(),
            Some("/tmp/shot-1.png")
        );
        assert_eq!(snap.recent.len(), 1);
        assert_eq!(snap.recent[0].path, "/tmp/shot-1.png");
        assert_eq!(
            snap.recent[0].hdr_path.as_deref(),
            Some("/tmp/shot-1-hdr.png")
        );
        assert_eq!(snap.recent[0].filename, "shot-1.png");
    }

    #[test]
    fn single_file_screenshots_omit_duplicate_or_blank_hdr_path() {
        for (path, hdr_path, expected_name) in [
            ("/tmp/sdr.png", None, "sdr.png"),
            ("/tmp/only-hdr-hdr.png", None, "only-hdr-hdr.png"),
            ("/tmp/dup.png", Some("/tmp/dup.png".to_owned()), "dup.png"),
            ("/tmp/blank.png", Some("   ".to_owned()), "blank.png"),
        ] {
            let event = CaptureEventPayload::ScreenshotSaved {
                path: path.to_owned(),
                hdr_path,
                width: 1920,
                height: 1080,
                copied_to_clipboard: false,
                annotate: false,
            };
            let spec = capture_toast(&event).expect("screenshot toast");
            assert_eq!(spec.body, format!("{expected_name} (1920×1080)"));
            assert_eq!(spec.actions, vec!["annotate", "Annotate"]);

            let mut snap = CaptureServiceSnapshot::default();
            snap.record(event, 7);
            assert_eq!(snap.status.last_screenshot_path.as_deref(), Some(path));
            assert_eq!(snap.recent[0].hdr_path, None);
            assert_eq!(snap.recent[0].filename, expected_name);
        }
    }

    #[test]
    fn annotated_output_path_preserves_parent_and_handles_edge_cases() {
        for (input, expected) in [
            (
                "/home/user/Pictures/Screenshots/kylver-2026-12-21-120000.png",
                "/home/user/Pictures/Screenshots/kylver-2026-12-21-120000-annotated.png",
            ),
            ("/tmp/my.dir/shot", "/tmp/my.dir/shot-annotated.png"),
            ("/tmp/shot.v2.jpg", "/tmp/shot.v2-annotated.jpg"),
            ("/tmp/.hidden", "/tmp/.hidden-annotated.png"),
            ("shot.png", "shot-annotated.png"),
            (
                "/tmp/shot-annotated.png",
                "/tmp/shot-annotated-annotated.png",
            ),
        ] {
            assert_eq!(
                annotated_output_path(Path::new(input)),
                PathBuf::from(expected),
                "unexpected annotated path for {input}"
            );
        }
    }

    #[test]
    fn build_annotate_command_substitutes_safely_without_shell_expansion() {
        let input = Path::new("/tmp/my shots/evil $(id); 'quoted' {output}.png");
        let output = annotated_output_path(input);
        let (program, args) = build_annotate_command(DEFAULT_ANNOTATE_COMMAND, input, &output)
            .expect("default template");
        assert_eq!(program, "satty");
        assert_eq!(
            args,
            vec![
                "--filename",
                "/tmp/my shots/evil $(id); 'quoted' {output}.png",
                "--output-filename",
                "/tmp/my shots/evil $(id); 'quoted' {output}-annotated.png",
            ]
        );

        let (swappy_prog, swappy_args) = build_annotate_command(
            "swappy -f '{input}' -o {output}",
            Path::new("/tmp/a.png"),
            Path::new("/tmp/a-annotated.png"),
        )
        .expect("swappy template");
        assert_eq!(swappy_prog, "swappy");
        assert_eq!(
            swappy_args,
            vec!["-f", "/tmp/a.png", "-o", "/tmp/a-annotated.png"]
        );

        let (inline_prog, inline_args) = build_annotate_command(
            "satty --filename={input}",
            Path::new("/tmp/b.png"),
            Path::new("/tmp/b-annotated.png"),
        )
        .expect("inline template");
        assert_eq!(inline_prog, "satty");
        assert_eq!(inline_args, vec!["--filename=/tmp/b.png"]);

        for invalid in ["", "   ", "''", "\"\""] {
            assert!(
                build_annotate_command(invalid, input, &output).is_err(),
                "expected error for empty template {invalid:?}"
            );
        }
    }

    #[test]
    fn record_capture_event_maps_notification_ids_to_screenshot_paths() {
        let hub = ServiceHub::offline();
        hub.record_capture_event(CaptureEventPayload::ScreenshotSaved {
            path: "/tmp/first.png".to_owned(),
            hdr_path: None,
            width: 800,
            height: 600,
            copied_to_clipboard: false,
            annotate: false,
        });
        hub.record_capture_event(CaptureEventPayload::ScreenshotSaved {
            path: "/tmp/second.png".to_owned(),
            hdr_path: None,
            width: 1920,
            height: 1080,
            copied_to_clipboard: true,
            annotate: false,
        });

        let snap = hub.snapshot();
        assert_eq!(snap.notifications.active_toasts.len(), 2);
        let second_toast = &snap.notifications.active_toasts[0];
        let first_toast = &snap.notifications.active_toasts[1];
        assert_eq!(
            hub.screenshot_path_for_notification(first_toast.id()),
            Some("/tmp/first.png".to_owned())
        );
        assert_eq!(
            hub.screenshot_path_for_notification(second_toast.id()),
            Some("/tmp/second.png".to_owned())
        );
        assert!(
            first_toast
                .record
                .actions
                .iter()
                .any(|a| a.key == SCREENSHOT_ANNOTATE_ACTION_KEY && a.label == "Annotate")
        );
        assert_eq!(hub.screenshot_path_for_notification(9999), None);
    }

    #[test]
    fn notification_path_map_is_bounded() {
        assert_eq!(MAX_NOTIFICATION_PATHS, MAX_NOTIFICATION_HISTORY_LIMIT);
        let mut snap = CaptureServiceSnapshot::default();
        let total = MAX_NOTIFICATION_PATHS as u32 + 10;
        for id in 1..=total {
            snap.record_notification_path(id, format!("/tmp/shot-{id}.png"));
        }
        assert_eq!(snap.notification_paths.len(), MAX_NOTIFICATION_PATHS);
        assert_eq!(snap.screenshot_path_for_notification(1), None);
        assert_eq!(snap.screenshot_path_for_notification(10), None);
        assert_eq!(
            snap.screenshot_path_for_notification(11),
            Some("/tmp/shot-11.png")
        );
        assert_eq!(
            snap.screenshot_path_for_notification(total),
            Some(format!("/tmp/shot-{total}.png").as_str())
        );
    }

    #[test]
    fn empty_screenshot_path_omits_annotate_action_and_does_not_record_path() {
        let hub = ServiceHub::offline();
        let before_capture_rev = hub.snapshot().slices.capture;
        for (width, path) in [(640, ""), (800, "   ")] {
            let event = CaptureEventPayload::ScreenshotSaved {
                path: path.to_owned(),
                hdr_path: None,
                width,
                height: 480,
                copied_to_clipboard: false,
                annotate: false,
            };
            let spec = capture_toast(&event).expect("screenshot toast");
            assert!(
                spec.actions.is_empty(),
                "empty path {path:?} must omit annotate action"
            );
            hub.record_capture_event(event);
        }

        let snap = hub.snapshot();
        assert!(snap.capture.notification_paths.is_empty());
        assert_eq!(snap.notifications.active_toasts.len(), 2);
        for toast in &snap.notifications.active_toasts {
            assert!(toast.record.actions.is_empty());
        }
        // Only the capture.record() slice mutation should bump Capture when no path is recorded.
        assert_eq!(snap.slices.capture, before_capture_rev + 2);
    }

    #[test]
    fn record_capture_event_bumps_capture_slice_when_recording_notification_path() {
        use std::sync::{Arc, Mutex};

        let hub = ServiceHub::offline();
        let seen_paths = Arc::new(Mutex::new(Vec::<usize>::new()));
        let seen_cb = Arc::clone(&seen_paths);
        hub.subscribe_slices(&[ServiceSlice::Capture], move |snap| {
            seen_cb
                .lock()
                .expect("seen_paths lock")
                .push(snap.capture.notification_paths.len());
        });

        let before_capture_rev = hub.snapshot().slices.capture;
        hub.record_capture_event(CaptureEventPayload::ScreenshotSaved {
            path: "/tmp/rev-check.png".to_owned(),
            hdr_path: None,
            width: 1920,
            height: 1080,
            copied_to_clipboard: true,
            annotate: false,
        });

        let snap = hub.snapshot();
        assert_eq!(snap.slices.capture, before_capture_rev + 2);
        let toast_id = snap.notifications.active_toasts[0].id();
        assert_eq!(
            hub.screenshot_path_for_notification(toast_id),
            Some("/tmp/rev-check.png".to_owned())
        );
        assert_eq!(*seen_paths.lock().expect("seen_paths lock"), vec![0, 1]);
    }

    #[test]
    fn remove_history_clear_history_and_eviction_prune_notification_paths() {
        let hub = ServiceHub::offline();
        for path in ["/tmp/one.png", "/tmp/two.png"] {
            hub.record_capture_event(CaptureEventPayload::ScreenshotSaved {
                path: path.to_owned(),
                hdr_path: None,
                width: 800,
                height: 600,
                copied_to_clipboard: false,
                annotate: false,
            });
        }
        let snap = hub.snapshot();
        let two_id = snap.notifications.active_toasts[0].id();
        let one_id = snap.notifications.active_toasts[1].id();

        // Dismissing toasts leaves entries in history, so paths remain available for Notification Center.
        assert!(hub.notifications().dismiss(one_id));
        assert!(hub.notifications().dismiss(two_id));
        assert_eq!(
            hub.screenshot_path_for_notification(one_id),
            Some("/tmp/one.png".to_owned())
        );
        assert_eq!(
            hub.screenshot_path_for_notification(two_id),
            Some("/tmp/two.png".to_owned())
        );

        let before_remove_rev = hub.snapshot().slices.capture;
        assert!(hub.notifications().remove_history(one_id));
        assert_eq!(hub.screenshot_path_for_notification(one_id), None);
        assert_eq!(
            hub.screenshot_path_for_notification(two_id),
            Some("/tmp/two.png".to_owned())
        );
        assert!(hub.snapshot().slices.capture > before_remove_rev);

        let before_clear_rev = hub.snapshot().slices.capture;
        hub.notifications().clear_history();
        assert_eq!(hub.screenshot_path_for_notification(two_id), None);
        assert!(hub.snapshot().capture.notification_paths.is_empty());
        assert!(hub.snapshot().slices.capture > before_clear_rev);

        let cfg = crate::NotificationsConfig {
            history_limit: crate::notifications::MIN_NOTIFICATION_HISTORY_LIMIT,
            ..crate::NotificationsConfig::default()
        };
        hub.notifications().update_config(cfg);
        hub.record_capture_event(CaptureEventPayload::ScreenshotSaved {
            path: "/tmp/evict-me.png".to_owned(),
            hdr_path: None,
            width: 800,
            height: 600,
            copied_to_clipboard: false,
            annotate: false,
        });
        let evicted_id = hub.snapshot().notifications.active_toasts[0].id();
        assert!(hub.notifications().dismiss(evicted_id));
        for i in 0..crate::notifications::MIN_NOTIFICATION_HISTORY_LIMIT {
            hub.record_capture_event(CaptureEventPayload::ScreenshotSaved {
                path: format!("/tmp/keep-{i}.png"),
                hdr_path: None,
                width: 800,
                height: 600,
                copied_to_clipboard: false,
                annotate: false,
            });
            let id = hub.snapshot().notifications.active_toasts[0].id();
            assert!(hub.notifications().dismiss(id));
        }
        let kept_id = hub.snapshot().notifications.history[0].id;
        assert_eq!(hub.screenshot_path_for_notification(evicted_id), None);
        assert_eq!(
            hub.screenshot_path_for_notification(kept_id),
            Some(format!(
                "/tmp/keep-{}.png",
                crate::notifications::MIN_NOTIFICATION_HISTORY_LIMIT - 1
            ))
        );
    }
}
