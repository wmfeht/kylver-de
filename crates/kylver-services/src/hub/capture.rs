// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{CaptureEventPayload, CaptureStatusSnapshot};
use serde::{Deserialize, Serialize};
use std::path::Path;

use super::{ServiceHub, ServiceSlice};
use crate::{IncomingNotification, NotificationUrgency};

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

fn capture_toast(event: &CaptureEventPayload) -> Option<(String, String, NotificationUrgency)> {
    match event {
        CaptureEventPayload::ScreenshotSaved {
            path,
            hdr_path,
            width,
            height,
            copied_to_clipboard,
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
            Some((
                "Screenshot Saved".to_owned(),
                format!("{files_label} ({width}×{height}){clip_note}"),
                NotificationUrgency::Normal,
            ))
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
            Some((
                "Recording Saved".to_owned(),
                format!(
                    "{name} ({width}×{height} • {:02}:{:02})",
                    secs / 60,
                    secs % 60
                ),
                NotificationUrgency::Normal,
            ))
        }
        CaptureEventPayload::Error { message } => Some((
            "Capture Error".to_owned(),
            message.clone(),
            NotificationUrgency::Critical,
        )),
        CaptureEventPayload::RecordingStarted { .. } => None,
    }
}

impl CaptureServiceSnapshot {
    fn record(&mut self, event: CaptureEventPayload, now_ms: u64) {
        match &event {
            CaptureEventPayload::ScreenshotSaved {
                path,
                hdr_path,
                width,
                height,
                copied_to_clipboard: _,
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

        let toast = capture_toast(&event);
        self.inner.mutate_slice(ServiceSlice::Capture, |snap| {
            snap.capture.record(event, now_ms);
            true
        });

        if let Some((summary, body, urgency)) = toast {
            let incoming = IncomingNotification {
                app_name: "Kylver Capture".to_owned(),
                summary,
                body,
                urgency,
                expire_timeout: 4500,
                ..IncomingNotification::default()
            };
            let _ = self.inner.notifications.ingest(incoming);
            let next_notif = self.inner.notifications.snapshot();
            self.inner.mutate_slices(|snap| {
                snap.notifications = std::sync::Arc::new(next_notif);
                vec![ServiceSlice::Notifications]
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dual_screenshot_reports_both_sdr_and_hdr_files() {
        let event = CaptureEventPayload::ScreenshotSaved {
            path: "/tmp/shot-1.png".to_owned(),
            hdr_path: Some("/tmp/shot-1-hdr.png".to_owned()),
            width: 3840,
            height: 2160,
            copied_to_clipboard: true,
        };

        let (summary, body, urgency) = capture_toast(&event).expect("screenshot toast");
        assert_eq!(summary, "Screenshot Saved");
        assert_eq!(
            body,
            "shot-1.png + shot-1-hdr.png (3840×2160) • copied to clipboard"
        );
        assert_eq!(urgency, NotificationUrgency::Normal);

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
            };
            let (_, body, _) = capture_toast(&event).expect("screenshot toast");
            assert_eq!(body, format!("{expected_name} (1920×1080)"));

            let mut snap = CaptureServiceSnapshot::default();
            snap.record(event, 7);
            assert_eq!(snap.status.last_screenshot_path.as_deref(), Some(path));
            assert_eq!(snap.recent[0].hdr_path, None);
            assert_eq!(snap.recent[0].filename, expected_name);
        }
    }
}
