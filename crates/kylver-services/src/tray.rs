// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use zbus::fdo::{DBusProxy, PropertiesProxy};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream, Proxy};

use crate::ServiceError;
use crate::config::{kylver_cache_dir, write_file_atomic_private};
pub use crate::icon_lookup::{
    default_xdg_icon_dirs, detect_active_icon_themes, detect_active_icon_themes_from,
    is_symbolic_icon, resolve_xdg_icon, resolve_xdg_icon_with_themes,
};

pub const SNW_BUS_NAME: &str = "org.kde.StatusNotifierWatcher";
pub const SNW_OBJECT_PATH: &str = "/StatusNotifierWatcher";
pub const SNI_INTERFACE: &str = "org.kde.StatusNotifierItem";
pub const SNI_DEFAULT_PATH: &str = "/StatusNotifierItem";
pub const DBUSMENU_INTERFACE: &str = "com.canonical.dbusmenu";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrayStatus {
    Passive,
    #[default]
    Active,
    NeedsAttention,
}

impl TrayStatus {
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "passive" => Self::Passive,
            "needsattention" | "needs-attention" | "needs_attention" => Self::NeedsAttention,
            _ => Self::Active,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayPixmapMeta {
    pub width: i32,
    pub height: i32,
    pub byte_len: usize,
    pub has_pixels: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayMenuItem {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub visible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toggle_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toggle_state: Option<i32>,
    pub is_separator: bool,
    #[serde(default)]
    pub children: Vec<TrayMenuItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayItem {
    pub service_key: String,
    pub bus_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_pid: Option<u32>,
    pub object_path: String,
    pub id: String,
    pub title: String,
    pub status: TrayStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_theme_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_path: Option<String>,
    pub is_symbolic: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pixmap: Option<TrayPixmapMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip_description: Option<String>,
    pub item_is_menu: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_path: Option<String>,
}

impl TrayItem {
    #[must_use]
    pub fn display_tooltip(&self) -> &str {
        if let Some(tip) = self.tooltip_title.as_deref()
            && !tip.trim().is_empty()
        {
            return tip;
        }
        if !self.title.trim().is_empty() {
            return &self.title;
        }
        &self.id
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraySnapshot {
    pub available: bool,
    pub watcher_hosted: bool,
    pub items: Vec<TrayItem>,
}

impl TraySnapshot {
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    #[must_use]
    pub fn items_json(&self) -> serde_json::Value {
        serde_json::to_value(&self.items).unwrap_or(serde_json::Value::Array(Vec::new()))
    }
}

#[must_use]
pub fn is_shell_owned_tray_id(id: &str) -> bool {
    matches!(
        id.trim().to_ascii_lowercase().as_str(),
        "nm-applet" | "blueman" | "blueman-tray"
    )
}

#[must_use]
pub fn filter_visible_items(items: &[TrayItem], exclude_shell_owned: bool) -> Vec<TrayItem> {
    items
        .iter()
        .filter(|item| item.status != TrayStatus::Passive)
        .filter(|item| !exclude_shell_owned || !is_shell_owned_tray_id(&item.id))
        .cloned()
        .collect()
}

#[must_use]
pub fn parse_sni_service_key(service: &str, sender: Option<&str>) -> Option<(String, String)> {
    let trimmed = service.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('/') {
        let bus = sender?.trim();
        return (!bus.is_empty()).then(|| (bus.to_owned(), trimmed.to_owned()));
    }
    if let Some((bus, rest)) = trimmed.split_once('/') {
        if bus.is_empty() {
            return None;
        }
        return Some((bus.to_owned(), format!("/{rest}")));
    }
    Some((trimmed.to_owned(), SNI_DEFAULT_PATH.to_owned()))
}

#[must_use]
pub fn format_sni_service_key(bus_name: &str, object_path: &str) -> String {
    let path = if object_path.starts_with('/') {
        object_path
    } else {
        SNI_DEFAULT_PATH
    };
    format!("{bus_name}{path}")
}

mod icons;
mod pixmap;
pub use icons::{
    ResolvedTrayIcon, SniIconInput, resolve_sni_icon, select_best_pixmap, select_best_pixmap_entry,
};
pub use pixmap::{
    argb32_to_rgba8888, cache_pixmap_png, default_tray_icon_cache_dir, encode_rgba_png,
};

pub type RawDbusMenuNode = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

#[must_use]
pub fn parse_dbusmenu_node(raw: &RawDbusMenuNode) -> TrayMenuItem {
    let (id, props, raw_children) = raw;
    let label = prop_string(props, "label").unwrap_or_default();
    let enabled = prop_bool(props, "enabled").unwrap_or(true);
    let visible = prop_bool(props, "visible").unwrap_or(true);
    let icon_name = prop_string(props, "icon-name").filter(|s| !s.is_empty());
    let toggle_type = prop_string(props, "toggle-type").filter(|s| !s.is_empty());
    let toggle_state = prop_i32(props, "toggle-state");
    let is_separator = prop_string(props, "type")
        .as_deref()
        .is_some_and(|t| t.eq_ignore_ascii_case("separator"));

    let mut children = Vec::with_capacity(raw_children.len());
    for child_val in raw_children {
        if let Ok(child_node) = RawDbusMenuNode::try_from(child_val.clone()) {
            children.push(parse_dbusmenu_node(&child_node));
        }
    }

    TrayMenuItem {
        id: *id,
        label,
        enabled,
        visible,
        icon_name,
        toggle_type,
        toggle_state,
        is_separator,
        children,
    }
}

fn prop_string(props: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    let val = props.get(key)?;
    String::try_from(val.clone()).ok()
}

fn prop_bool(props: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    let val = props.get(key)?;
    bool::try_from(val).ok()
}

fn prop_i32(props: &HashMap<String, OwnedValue>, key: &str) -> Option<i32> {
    let val = props.get(key)?;
    i32::try_from(val).ok()
}

mod properties;
mod watcher;

struct TrayServiceInner {
    snapshot: RwLock<TraySnapshot>,
    offline_menus: RwLock<HashMap<String, TrayMenuItem>>,
    offline_menu_clicks: RwLock<Vec<(String, i32)>>,
    connection: AsyncMutex<Option<Connection>>,
    icon_dirs: Vec<PathBuf>,
    icon_cache_dir: PathBuf,
}

#[derive(Clone)]
pub struct TrayService {
    inner: Arc<TrayServiceInner>,
}

impl TrayService {
    #[must_use]
    pub fn offline() -> Self {
        Self::with_icon_paths(default_xdg_icon_dirs(), default_tray_icon_cache_dir())
    }

    #[must_use]
    pub fn with_icon_paths(icon_dirs: Vec<PathBuf>, icon_cache_dir: PathBuf) -> Self {
        Self {
            inner: Arc::new(TrayServiceInner {
                snapshot: RwLock::new(TraySnapshot::default()),
                offline_menus: RwLock::new(HashMap::new()),
                offline_menu_clicks: RwLock::new(Vec::new()),
                connection: AsyncMutex::new(None),
                icon_dirs,
                icon_cache_dir,
            }),
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> TraySnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn set_snapshot(&self, snapshot: TraySnapshot) {
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

    pub fn set_offline_menu(&self, id_or_key: impl Into<String>, menu: TrayMenuItem) {
        self.inner
            .offline_menus
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id_or_key.into(), menu);
    }

    pub fn clear_offline_menus(&self) {
        self.inner
            .offline_menus
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    #[must_use]
    pub fn take_offline_menu_clicks(&self) -> Vec<(String, i32)> {
        std::mem::take(
            &mut *self
                .inner
                .offline_menu_clicks
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    fn find_offline_menu(&self, item: &TrayItem, requested: &str) -> Option<TrayMenuItem> {
        let menus = self
            .inner
            .offline_menus
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        menus
            .get(requested)
            .or_else(|| menus.get(&item.service_key))
            .or_else(|| menus.get(&item.id))
            .cloned()
    }

    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(TraySnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        rt.spawn(watcher::run(self.clone(), running, Arc::new(on_change)))
    }

    fn find_item(&self, id_or_key: &str) -> Result<TrayItem, ServiceError> {
        let snap = self.snapshot();
        snap.items
            .into_iter()
            .find(|item| item.service_key == id_or_key || item.id == id_or_key)
            .ok_or_else(|| ServiceError::Dbus(format!("tray item not found: {id_or_key}")))
    }

    async fn connection(&self) -> Result<Connection, ServiceError> {
        self.inner
            .connection
            .lock()
            .await
            .clone()
            .ok_or_else(|| ServiceError::Dbus("tray D-Bus session is not connected".to_owned()))
    }

    async fn invoke_at(
        &self,
        id: &str,
        method: &str,
        position: (i32, i32),
    ) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, item.object_path, SNI_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        proxy
            .call_method(method, &position)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    pub async fn activate(&self, id: &str, x: i32, y: i32) -> Result<(), ServiceError> {
        self.invoke_at(id, "Activate", (x, y)).await
    }

    pub async fn secondary_activate(&self, id: &str, x: i32, y: i32) -> Result<(), ServiceError> {
        self.invoke_at(id, "SecondaryActivate", (x, y)).await
    }

    pub async fn scroll(
        &self,
        id: &str,
        delta: i32,
        orientation: &str,
    ) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, item.object_path, SNI_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let orient = if orientation.eq_ignore_ascii_case("horizontal") {
            "horizontal"
        } else {
            "vertical"
        };
        proxy
            .call_method("Scroll", &(delta, orient))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    pub async fn context_menu_fallback(
        &self,
        id: &str,
        x: i32,
        y: i32,
    ) -> Result<(), ServiceError> {
        self.invoke_at(id, "ContextMenu", (x, y)).await
    }

    pub async fn open_dbusmenu(&self, id: &str) -> Result<TrayMenuItem, ServiceError> {
        let item = self.find_item(id)?;
        let maybe_conn = self.inner.connection.lock().await.clone();
        let Some(conn) = maybe_conn else {
            if let Some(menu) = self.find_offline_menu(&item, id) {
                return Ok(menu);
            }
            return Err(ServiceError::Dbus(
                "tray D-Bus session is not connected".to_owned(),
            ));
        };
        let menu_path = item
            .menu_path
            .ok_or_else(|| ServiceError::Dbus(format!("tray item '{id}' has no DBusMenu path")))?;
        let proxy = Proxy::new(&conn, item.bus_name, menu_path, DBUSMENU_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let _ = proxy.call_method("AboutToShow", &(0i32,)).await;
        let reply = proxy
            .call_method("GetLayout", &(0i32, -1i32, Vec::<String>::new()))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let (_revision, root): (u32, RawDbusMenuNode) = reply
            .body()
            .deserialize()
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(parse_dbusmenu_node(&root))
    }

    pub async fn click_menu_item(&self, id: &str, menu_id: i32) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let maybe_conn = self.inner.connection.lock().await.clone();
        let Some(conn) = maybe_conn else {
            if self.find_offline_menu(&item, id).is_some() {
                self.inner
                    .offline_menu_clicks
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((id.to_owned(), menu_id));
                return Ok(());
            }
            return Err(ServiceError::Dbus(
                "tray D-Bus session is not connected".to_owned(),
            ));
        };
        let menu_path = item
            .menu_path
            .ok_or_else(|| ServiceError::Dbus(format!("tray item '{id}' has no DBusMenu path")))?;
        let proxy = Proxy::new(&conn, item.bus_name, menu_path, DBUSMENU_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0u32, |d| u32::try_from(d.as_secs()).unwrap_or(u32::MAX));
        proxy
            .call_method("Event", &(menu_id, "clicked", Value::I32(0), timestamp))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
