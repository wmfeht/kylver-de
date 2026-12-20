// SPDX-License-Identifier: MIT

use super::*;
use crate::wayland_capture::CaptureTarget;
use kylver_protocol::ipc::{
    CaptureAction, CaptureOverlayMode, ControlRequest, ControlResponse, default_socket_path,
    send_request,
};
use tokio::time::{Instant, sleep};

/// Live [`ScreenshotProvider`] backed by [`LiveScreenCastMediaBackend`]'s `WaylandCaptureClient`
/// and `kylver-protocol` compositor control IPC.
pub struct LiveScreenshotProvider {
    media: Arc<LiveScreenCastMediaBackend>,
    socket_path: PathBuf,
}

impl LiveScreenshotProvider {
    /// Creates a live provider using `media` for Wayland snapshots and `kylver`'s default Unix
    /// control socket path for interactive overlay requests.
    #[must_use]
    pub fn new(media: Arc<LiveScreenCastMediaBackend>) -> Self {
        Self {
            media,
            socket_path: default_socket_path(),
        }
    }

    /// Creates a live provider targeting an explicit compositor control socket path.
    #[must_use]
    pub fn with_socket_path(media: Arc<LiveScreenCastMediaBackend>, socket_path: PathBuf) -> Self {
        Self { media, socket_path }
    }
}

impl ScreenshotProvider for LiveScreenshotProvider {
    fn capture_noninteractive<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, CapturedImage> {
        Box::pin(async move {
            if cancel_token.is_cancelled() {
                return Err(ScreenshotError::Cancelled);
            }
            let wl = self
                .media
                .ensure_wayland()
                .map_err(|err| ScreenshotError::Capture(err.to_string()))?;
            let target_output = resolve_primary_or_focused_output(&wl, &self.socket_path).await?;
            tokio::select! {
                biased;
                () = cancel_token.cancelled() => Err(ScreenshotError::Cancelled),
                res = wl.capture_snapshot(CaptureTarget::Output(target_output), false) => {
                    res.map_err(|err| ScreenshotError::Capture(err.to_string()))
                }
            }
        })
    }

    fn capture_interactive<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, PathBuf> {
        let socket_path = self.socket_path.clone();
        Box::pin(async move {
            if cancel_token.is_cancelled() {
                return Err(ScreenshotError::Cancelled);
            }

            // Record any previously saved screenshot path so we only accept a freshly saved image.
            let prior_path = query_last_screenshot_path(&socket_path).await;

            let overlay_req = ControlRequest::Capture {
                action: CaptureAction::Overlay {
                    mode: Some(CaptureOverlayMode::Screenshot),
                },
            };
            let overlay_resp = send_ipc_async(socket_path.clone(), overlay_req).await?;
            if let Some(direct_path) = extract_screenshot_path_from_response(&overlay_resp)
                && Some(&direct_path) != prior_path.as_ref()
            {
                return Ok(direct_path);
            }

            wait_for_screenshot(&socket_path, prior_path.as_deref(), &cancel_token).await
        })
    }

    fn pick_color_rgb8<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, (u8, u8, u8)> {
        let socket_path = self.socket_path.clone();
        Box::pin(async move {
            if cancel_token.is_cancelled() {
                return Err(ScreenshotError::Cancelled);
            }

            // Try compositor interactive color-pick coordinate or direct RGB response first, then
            // sample 1x1 pixel from the active output snapshot.
            let wl = self
                .media
                .ensure_wayland()
                .map_err(|err| ScreenshotError::Capture(err.to_string()))?;
            let target_output = resolve_primary_or_focused_output(&wl, &socket_path).await?;
            let sample_coord = query_compositor_pick_point(&socket_path).await;

            let image = tokio::select! {
                biased;
                () = cancel_token.cancelled() => return Err(ScreenshotError::Cancelled),
                res = wl.capture_snapshot(CaptureTarget::Output(target_output), false) => {
                    res.map_err(|err| ScreenshotError::Capture(err.to_string()))?
                }
            };

            let (px, py) = sample_coord.unwrap_or((image.width / 2, image.height / 2));
            let clamped_x = px.min(image.width.saturating_sub(1));
            let clamped_y = py.min(image.height.saturating_sub(1));
            sample_pixel_rgb8(&image, clamped_x, clamped_y).ok_or_else(|| {
                ScreenshotError::Capture("failed to sample pixel from output snapshot".to_owned())
            })
        })
    }
}

async fn wait_for_screenshot(
    socket_path: &Path,
    prior_path: Option<&Path>,
    cancel_token: &RequestCancelToken,
) -> Result<PathBuf, ScreenshotError> {
    let deadline = Instant::now() + INTERACTIVE_SCREENSHOT_TIMEOUT;
    loop {
        if cancel_token.is_cancelled() {
            return Err(ScreenshotError::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(ScreenshotError::Ipc(
                "interactive screenshot overlay timed out".to_owned(),
            ));
        }

        tokio::select! {
            biased;
            () = cancel_token.cancelled() => return Err(ScreenshotError::Cancelled),
            () = sleep(INTERACTIVE_POLL_INTERVAL) => {}
        }

        let Some(latest) = query_last_screenshot_path(socket_path).await else {
            continue;
        };
        if Some(latest.as_path()) != prior_path && latest.is_file() {
            return Ok(latest);
        }
    }
}

async fn send_ipc_async(
    socket_path: PathBuf,
    req: ControlRequest,
) -> Result<ControlResponse, ScreenshotError> {
    let resp = tokio::task::spawn_blocking(move || send_request(&socket_path, &req))
        .await
        .map_err(|err| ScreenshotError::Ipc(err.to_string()))?
        .map_err(|err| ScreenshotError::Ipc(err.to_string()))?;
    match resp {
        ControlResponse::Ok { .. } => Ok(resp),
        ControlResponse::Err { message } => Err(ScreenshotError::Ipc(message)),
    }
}

async fn query_last_screenshot_path(socket_path: &Path) -> Option<PathBuf> {
    let req = ControlRequest::Capture {
        action: CaptureAction::Status,
    };
    let resp = send_ipc_async(socket_path.to_path_buf(), req).await.ok()?;
    extract_screenshot_path_from_response(&resp)
}

fn extract_screenshot_path_from_response(resp: &ControlResponse) -> Option<PathBuf> {
    let ControlResponse::Ok {
        data: Some(data), ..
    } = resp
    else {
        return None;
    };
    let raw = data
        .get("last_screenshot_path")
        .or_else(|| data.get("path"))
        .and_then(serde_json::Value::as_str)?;
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    path.is_absolute().then_some(path)
}

async fn query_compositor_pick_point(socket_path: &Path) -> Option<(u32, u32)> {
    let resp = send_ipc_async(socket_path.to_path_buf(), ControlRequest::Status)
        .await
        .ok()?;
    let ControlResponse::Ok {
        data: Some(data), ..
    } = resp
    else {
        return None;
    };
    let x = data
        .get("pointer_x")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())?;
    let y = data
        .get("pointer_y")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())?;
    Some((x, y))
}

/// Extracts the focused output connector name from a compositor `ControlRequest::Status` JSON
/// payload, checking the canonical `CompositorSnapshot.outputs` array (`item["focused"] == true`
/// → `item["name"]`) first and falling back to a flat `"focused_output"` string field.
#[must_use]
pub fn extract_focused_output_name(data: &serde_json::Value) -> Option<&str> {
    if let Some(outputs) = data.get("outputs").and_then(serde_json::Value::as_array)
        && let Some(name) = outputs.iter().find_map(|item| {
            let focused = item
                .get("focused")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            if focused {
                item.get("name")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
            } else {
                None
            }
        })
    {
        return Some(name);
    }
    data.get("focused_output")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
}

async fn resolve_primary_or_focused_output(
    wl: &crate::wayland_capture::WaylandCaptureClient,
    socket_path: &Path,
) -> Result<String, ScreenshotError> {
    let outputs = wl.outputs();
    if outputs.is_empty() {
        return Err(ScreenshotError::Capture(
            "no connected Wayland outputs available for screenshot".to_owned(),
        ));
    }

    if let Ok(ControlResponse::Ok {
        data: Some(data), ..
    }) = send_ipc_async(socket_path.to_path_buf(), ControlRequest::Status).await
        && let Some(focused) = extract_focused_output_name(&data)
        && outputs.iter().any(|o| o.connector_name == focused)
    {
        return Ok(focused.to_owned());
    }

    outputs
        .into_iter()
        .find(|o| !o.connector_name.is_empty())
        .map(|o| o.connector_name)
        .ok_or_else(|| {
            ScreenshotError::Capture("connected output had empty connector name".to_owned())
        })
}
