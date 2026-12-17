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

fn capture_toast(event: &CaptureEventPayload) -> Option<(String, String, NotificationUrgency)> {
    match event {
        CaptureEventPayload::ScreenshotSaved {
            path,
            width,
            height,
            copied_to_clipboard,
        } => {
            let name = filename(path);
            let clip_note = if *copied_to_clipboard {
                " • copied to clipboard"
            } else {
                ""
            };
            Some((
                "Screenshot Saved".to_owned(),
                format!("{name} ({width}×{height}){clip_note}"),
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
                width,
                height,
                ..
            } => {
                self.status.last_screenshot_path = Some(path.clone());
                self.push_recent(RecentCaptureEntry {
                    kind: "screenshot".to_owned(),
                    path: path.clone(),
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
                snap.notifications = next_notif;
                vec![ServiceSlice::Notifications]
            });
        }
    }
}
