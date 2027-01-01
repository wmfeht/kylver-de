// SPDX-License-Identifier: MIT

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::Serialize;
use thiserror::Error;
use tracing::warn;
use zbus::{Connection, Proxy, proxy::CacheProperties};

use crate::{
    picker_client::{PORTAL_PICKER_BUS_NAME, PORTAL_PICKER_INTERFACE, PORTAL_PICKER_OBJECT_PATH},
    portal_wayland::{PortalWallpaperApplyError, PortalWaylandClient},
    request::RequestCancelToken,
};

const CANCEL_PREVIEW_TIMEOUT: Duration = Duration::from_secs(2);

pub type WallpaperFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait WallpaperBridge: Send + Sync {
    fn apply_wallpaper<'a>(
        &'a self,
        app_id: String,
        path: String,
        target: u32,
        cancel_token: RequestCancelToken,
    ) -> WallpaperFuture<'a, Result<(), PortalWallpaperApplyError>>;
}

pub struct WaylandWallpaperBridge {
    wayland: Arc<PortalWaylandClient>,
}

impl WaylandWallpaperBridge {
    #[must_use]
    pub fn new(wayland: Arc<PortalWaylandClient>) -> Self {
        Self { wayland }
    }
}

impl WallpaperBridge for WaylandWallpaperBridge {
    fn apply_wallpaper<'a>(
        &'a self,
        app_id: String,
        path: String,
        target: u32,
        cancel_token: RequestCancelToken,
    ) -> WallpaperFuture<'a, Result<(), PortalWallpaperApplyError>> {
        Box::pin(async move {
            if cancel_token.is_cancelled() {
                return Err(PortalWallpaperApplyError::Cancelled);
            }
            let (id, rx) = self
                .wayland
                .start_wallpaper(app_id, path, target)
                .map_err(|err| PortalWallpaperApplyError::Unavailable(err.to_string()))?;
            tokio::select! {
                biased;
                () = cancel_token.cancelled() => {
                    let _ = self.wayland.cancel_wallpaper(id);
                    Err(PortalWallpaperApplyError::Cancelled)
                }
                res = rx => res.unwrap_or_else(|_| {
                    Err(PortalWallpaperApplyError::Unavailable(
                        "portal Wayland worker dropped wallpaper request".to_owned(),
                    ))
                }),
            }
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct WallpaperPreviewRequest {
    pub filename: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_path: Option<String>,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Error)]
pub enum WallpaperPreviewError {
    #[error("wallpaper preview JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("wallpaper preview D-Bus error: {0}")]
    Dbus(#[from] zbus::Error),
    #[error("kylver-shell wallpaper preview is unavailable")]
    Unavailable,
}

pub trait WallpaperPreviewClient: Send + Sync {
    fn confirm_wallpaper<'a>(
        &'a self,
        request_id: &'a str,
        app_id: &'a str,
        target: &'a str,
        preview: &'a WallpaperPreviewRequest,
        cancel_token: &'a RequestCancelToken,
    ) -> WallpaperFuture<'a, Result<bool, WallpaperPreviewError>>;

    fn clear_connection(&self) {}
}

#[derive(Debug, Clone)]
pub struct DbusWallpaperPreviewClient {
    connection: Arc<Mutex<Option<Connection>>>,
}

impl DbusWallpaperPreviewClient {
    #[must_use]
    pub fn new(connection: Connection) -> Self {
        Self {
            connection: Arc::new(Mutex::new(Some(connection))),
        }
    }

    async fn build_proxy(&self) -> Result<Proxy<'static>, WallpaperPreviewError> {
        let conn = self
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or(WallpaperPreviewError::Unavailable)?;
        let builder = zbus::proxy::Builder::<Proxy<'static>>::new(&conn)
            .destination(PORTAL_PICKER_BUS_NAME)?
            .path(PORTAL_PICKER_OBJECT_PATH)?
            .interface(PORTAL_PICKER_INTERFACE)?;
        Ok(builder
            .cache_properties(CacheProperties::No)
            .build()
            .await?)
    }

    async fn send_cancel(&self, request_id: &str) {
        if let Ok(proxy) = self.build_proxy().await {
            let _ = tokio::time::timeout(
                CANCEL_PREVIEW_TIMEOUT,
                proxy.call::<_, _, ()>("CancelPick", &(request_id,)),
            )
            .await;
        }
    }
}

fn classify_preview_dbus_error(err: zbus::Error) -> WallpaperPreviewError {
    match &err {
        zbus::Error::MethodError(name, _, _)
            if matches!(
                name.as_str(),
                "org.freedesktop.DBus.Error.ServiceUnknown"
                    | "org.freedesktop.DBus.Error.NameHasNoOwner"
                    | "org.freedesktop.DBus.Error.UnknownMethod"
            ) =>
        {
            WallpaperPreviewError::Unavailable
        }
        _ => WallpaperPreviewError::Dbus(err),
    }
}

impl WallpaperPreviewClient for DbusWallpaperPreviewClient {
    fn confirm_wallpaper<'a>(
        &'a self,
        request_id: &'a str,
        app_id: &'a str,
        target: &'a str,
        preview: &'a WallpaperPreviewRequest,
        cancel_token: &'a RequestCancelToken,
    ) -> WallpaperFuture<'a, Result<bool, WallpaperPreviewError>> {
        Box::pin(async move {
            if cancel_token.is_cancelled() {
                return Ok(false);
            }
            let options_json = serde_json::to_string(preview)?;
            let proxy = self.build_proxy().await?;
            let call_args = (request_id, app_id, target, options_json);
            let call = proxy.call::<_, _, bool>("PreviewWallpaper", &call_args);
            tokio::select! {
                biased;
                () = cancel_token.cancelled() => {
                    self.send_cancel(request_id).await;
                    Ok(false)
                }
                result = call => match result {
                    Ok(accepted) => Ok(accepted),
                    Err(err) => {
                        let classified = classify_preview_dbus_error(err);
                        warn!(request_id, error = %classified, "PreviewWallpaper call failed");
                        Err(classified)
                    }
                },
            }
        })
    }

    fn clear_connection(&self) {
        *self
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}
