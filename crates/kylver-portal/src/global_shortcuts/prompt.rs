// SPDX-License-Identifier: MIT

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::warn;
use zbus::{Connection, Proxy, proxy::CacheProperties};

use crate::{
    picker_client::{PORTAL_PICKER_BUS_NAME, PORTAL_PICKER_INTERFACE, PORTAL_PICKER_OBJECT_PATH},
    request::RequestCancelToken,
};

const CANCEL_PROMPT_TIMEOUT: Duration = Duration::from_secs(2);

pub type PromptFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutApprovalItem {
    pub id: String,
    pub description: String,
    pub trigger: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_trigger: Option<String>,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutApprovalDecision {
    pub id: String,
    pub trigger: String,
    pub enabled: bool,
}

#[derive(Debug, Error)]
pub enum ShortcutsPromptError {
    #[error("global shortcuts prompt JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("global shortcuts prompt D-Bus error: {0}")]
    Dbus(#[from] zbus::Error),
    #[error("kylver-shell global shortcuts approval dialog is unavailable")]
    Unavailable,
}

pub trait GlobalShortcutsPromptClient: Send + Sync {
    fn prompt_shortcuts<'a>(
        &'a self,
        request_id: &'a str,
        app_id: &'a str,
        configure_only: bool,
        items: &'a [ShortcutApprovalItem],
        cancel_token: &'a RequestCancelToken,
    ) -> PromptFuture<'a, Result<Option<Vec<ShortcutApprovalDecision>>, ShortcutsPromptError>>;

    fn clear_connection(&self) {}
}

#[derive(Debug, Clone)]
pub struct DbusGlobalShortcutsPromptClient {
    connection: Arc<Mutex<Option<Connection>>>,
}

impl DbusGlobalShortcutsPromptClient {
    #[must_use]
    pub fn new(connection: Connection) -> Self {
        Self {
            connection: Arc::new(Mutex::new(Some(connection))),
        }
    }

    async fn build_proxy(&self) -> Result<Proxy<'static>, ShortcutsPromptError> {
        let conn = self
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or(ShortcutsPromptError::Unavailable)?;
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
                CANCEL_PROMPT_TIMEOUT,
                proxy.call::<_, _, ()>("CancelPick", &(request_id,)),
            )
            .await;
        }
    }
}

fn classify_dbus_error(err: zbus::Error) -> ShortcutsPromptError {
    match &err {
        zbus::Error::MethodError(name, _, _)
            if matches!(
                name.as_str(),
                "org.freedesktop.DBus.Error.ServiceUnknown"
                    | "org.freedesktop.DBus.Error.NameHasNoOwner"
                    | "org.freedesktop.DBus.Error.UnknownMethod"
            ) =>
        {
            ShortcutsPromptError::Unavailable
        }
        _ => ShortcutsPromptError::Dbus(err),
    }
}

impl GlobalShortcutsPromptClient for DbusGlobalShortcutsPromptClient {
    fn prompt_shortcuts<'a>(
        &'a self,
        request_id: &'a str,
        app_id: &'a str,
        configure_only: bool,
        items: &'a [ShortcutApprovalItem],
        cancel_token: &'a RequestCancelToken,
    ) -> PromptFuture<'a, Result<Option<Vec<ShortcutApprovalDecision>>, ShortcutsPromptError>> {
        Box::pin(async move {
            if cancel_token.is_cancelled() {
                return Ok(None);
            }
            let mode = if configure_only { "configure" } else { "bind" };
            let shortcuts_json = serde_json::to_string(items)?;
            let proxy = self.build_proxy().await?;
            let call_args = (request_id, app_id, mode, shortcuts_json);
            let call = proxy.call::<_, _, (bool, String)>("ConfigureShortcuts", &call_args);
            tokio::select! {
                biased;
                () = cancel_token.cancelled() => {
                    self.send_cancel(request_id).await;
                    Ok(None)
                }
                result = call => match result {
                    Ok((false, _)) => Ok(None),
                    Ok((true, decisions_json)) => {
                        let decisions: Vec<ShortcutApprovalDecision> =
                            serde_json::from_str(&decisions_json)?;
                        Ok(Some(decisions))
                    }
                    Err(err) => {
                        let classified = classify_dbus_error(err);
                        warn!(request_id, error = %classified, "ConfigureShortcuts dialog call failed");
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

#[derive(Debug, Default)]
pub struct UnavailableShortcutsPromptClient;

impl GlobalShortcutsPromptClient for UnavailableShortcutsPromptClient {
    fn prompt_shortcuts<'a>(
        &'a self,
        _request_id: &'a str,
        _app_id: &'a str,
        _configure_only: bool,
        _items: &'a [ShortcutApprovalItem],
        _cancel_token: &'a RequestCancelToken,
    ) -> PromptFuture<'a, Result<Option<Vec<ShortcutApprovalDecision>>, ShortcutsPromptError>> {
        Box::pin(async { Err(ShortcutsPromptError::Unavailable) })
    }
}
