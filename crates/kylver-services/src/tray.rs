// SPDX-License-Identifier: MIT

//! System Tray service hosting `org.kde.StatusNotifierWatcher`, querying
//! `org.kde.StatusNotifierItem` properties/pixmaps, and bridging `com.canonical.dbusmenu`.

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

/// StatusNotifierWatcher well-known D-Bus service name.
pub const SNW_BUS_NAME: &str = "org.kde.StatusNotifierWatcher";
/// StatusNotifierWatcher D-Bus object path.
pub const SNW_OBJECT_PATH: &str = "/StatusNotifierWatcher";
/// StatusNotifierItem D-Bus interface name.
pub const SNI_INTERFACE: &str = "org.kde.StatusNotifierItem";
/// Default StatusNotifierItem D-Bus object path when omitted by the registering app.
pub const SNI_DEFAULT_PATH: &str = "/StatusNotifierItem";
/// Canonical DBusMenu interface name.
pub const DBUSMENU_INTERFACE: &str = "com.canonical.dbusmenu";

/// Canonical `StatusNotifierItem.Status` visibility state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrayStatus {
    /// Item is passive and normally hidden from the bar.
    Passive,
    /// Item is active and visible in the tray.
    #[default]
    Active,
    /// Item requests urgent user attention (often using an alternate icon).
    NeedsAttention,
}

impl TrayStatus {
    /// Parses a StatusNotifierItem `Status` string (`"Passive"`, `"Active"`, `"NeedsAttention"`).
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "passive" => Self::Passive,
            "needsattention" | "needs-attention" | "needs_attention" => Self::NeedsAttention,
            _ => Self::Active,
        }
    }
}

/// Metadata extracted from a StatusNotifierItem ARGB32 `IconPixmap` entry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayPixmapMeta {
    /// Pixmap width in pixels.
    pub width: i32,
    /// Pixmap height in pixels.
    pub height: i32,
    /// Total byte length of the transmitted pixel buffer.
    pub byte_len: usize,
    /// `true` if dimensions are within bounds and `byte_len >= width * height * 4`.
    pub has_pixels: bool,
}

/// Recursive menu entry parsed from `com.canonical.dbusmenu.GetLayout`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayMenuItem {
    /// DBusMenu integer item ID.
    pub id: i32,
    /// Display label text.
    pub label: String,
    /// Whether the menu item is clickable.
    pub enabled: bool,
    /// Whether the menu item should be shown.
    pub visible: bool,
    /// Optional freedesktop icon name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_name: Option<String>,
    /// Optional toggle type (`"checkmark"` or `"radio"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toggle_type: Option<String>,
    /// Optional toggle state (`0` = off, `1` = on, `-1` = indeterminate).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toggle_state: Option<i32>,
    /// `true` when this entry represents a visual separator line.
    pub is_separator: bool,
    /// Nested submenu items.
    #[serde(default)]
    pub children: Vec<TrayMenuItem>,
}

/// Serializable state for a single StatusNotifierItem in the tray.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayItem {
    /// Unique watcher registration key (`<bus_name><object_path>`).
    pub service_key: String,
    /// D-Bus bus name owning this SNI object.
    pub bus_name: String,
    /// D-Bus connection owner Unix PID resolved via `org.freedesktop.DBus.GetConnectionUnixProcessID`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_pid: Option<u32>,
    /// D-Bus object path (typically `/StatusNotifierItem`).
    pub object_path: String,
    /// Application-reported `Id` property (e.g. `"steam"`, `"nm-applet"`).
    pub id: String,
    /// Human-readable title (`Title` property).
    pub title: String,
    /// Visibility status (`Passive`, `Active`, `NeedsAttention`).
    pub status: TrayStatus,
    /// Optional freedesktop icon name (`IconName` property).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_name: Option<String>,
    /// Optional app-supplied icon theme root (`IconThemePath` property).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_theme_path: Option<String>,
    /// Resolved on-disk icon path when found via XDG icon lookup or cached pixmap PNG.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_path: Option<String>,
    /// `true` when the icon follows the freedesktop `*-symbolic` naming convention and should be
    /// tinted with the active bar foreground color.
    pub is_symbolic: bool,
    /// Best ARGB32 pixmap metadata when `IconPixmap` is populated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pixmap: Option<TrayPixmapMeta>,
    /// Tooltip title (`ToolTip.2`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip_title: Option<String>,
    /// Tooltip body (`ToolTip.3`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip_description: Option<String>,
    /// Whether primary click should open the menu instead of `Activate` (`ItemIsMenu`).
    pub item_is_menu: bool,
    /// Optional `com.canonical.dbusmenu` object path (`Menu` property).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_path: Option<String>,
}

impl TrayItem {
    /// Best tooltip label for bar hover display (`tooltip_title || title || id`).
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

/// Snapshot of all registered tray items exposed through [`crate::ShellSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraySnapshot {
    /// Whether the session D-Bus tray watcher or client connection is active.
    pub available: bool,
    /// `true` when this process owns `org.kde.StatusNotifierWatcher`.
    pub watcher_hosted: bool,
    /// All registered StatusNotifierItems sorted deterministically by `(id, service_key)`.
    pub items: Vec<TrayItem>,
}

impl TraySnapshot {
    /// Serializes this snapshot to a JSON value.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    /// Serializes just the tray items array to a JSON value.
    #[must_use]
    pub fn items_json(&self) -> serde_json::Value {
        serde_json::to_value(&self.items).unwrap_or(serde_json::Value::Array(Vec::new()))
    }
}

/// Returns `true` for tray app IDs owned natively by `kylver-shell` bar indicators (filtered out
/// of the generic tray when deduplication is requested).
#[must_use]
pub fn is_shell_owned_tray_id(id: &str) -> bool {
    matches!(
        id.trim().to_ascii_lowercase().as_str(),
        "nm-applet" | "blueman" | "blueman-tray"
    )
}

/// Filters tray items according to SNI visibility (`Passive` hidden) and optional shell-owned
/// duplicate suppression.
#[must_use]
pub fn filter_visible_items(items: &[TrayItem], exclude_shell_owned: bool) -> Vec<TrayItem> {
    items
        .iter()
        .filter(|item| item.status != TrayStatus::Passive)
        .filter(|item| !exclude_shell_owned || !is_shell_owned_tray_id(&item.id))
        .cloned()
        .collect()
}

/// Splits an SNI registration entry (`"org.foo.Bar/StatusNotifierItem"`, `":1.42/org/..."`, or
/// `"org.foo.Bar"`) into `(bus_name, object_path)`.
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

/// Formats a canonical watcher registration key `<bus_name><object_path>`.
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

/// Raw `com.canonical.dbusmenu` layout node `(id, properties, children)`.
pub type RawDbusMenuNode = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

/// Parses a `com.canonical.dbusmenu` recursive layout tuple into [`TrayMenuItem`].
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
    connection: AsyncMutex<Option<Connection>>,
    icon_dirs: Vec<PathBuf>,
    icon_cache_dir: PathBuf,
}

/// Reactive System Tray service managing `StatusNotifierWatcher`, SNI items, and DBusMenu trees.
#[derive(Clone)]
pub struct TrayService {
    inner: Arc<TrayServiceInner>,
}

impl TrayService {
    /// Creates a new offline/initial [`TrayService`] without touching D-Bus.
    #[must_use]
    pub fn offline() -> Self {
        Self::with_icon_paths(default_xdg_icon_dirs(), default_tray_icon_cache_dir())
    }

    /// Creates an offline [`TrayService`] with explicit icon search directories and pixmap cache
    /// directory (useful for isolated tests or custom `ServicePaths`).
    #[must_use]
    pub fn with_icon_paths(icon_dirs: Vec<PathBuf>, icon_cache_dir: PathBuf) -> Self {
        Self {
            inner: Arc::new(TrayServiceInner {
                snapshot: RwLock::new(TraySnapshot::default()),
                connection: AsyncMutex::new(None),
                icon_dirs,
                icon_cache_dir,
            }),
        }
    }

    /// Returns a cloned snapshot of the current tray state.
    #[must_use]
    pub fn snapshot(&self) -> TraySnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replaces the in-memory snapshot (useful for deterministic headless tests or mock injection).
    pub fn set_snapshot(&self, snapshot: TraySnapshot) {
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

    /// Starts the async session D-Bus watcher (`org.kde.StatusNotifierWatcher` host or client
    /// fallback) on `rt`. Never blocks the caller.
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

    /// Invokes `org.kde.StatusNotifierItem.Activate(x, y)`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item or D-Bus session is unavailable.
    pub async fn activate(&self, id: &str, x: i32, y: i32) -> Result<(), ServiceError> {
        self.invoke_at(id, "Activate", (x, y)).await
    }

    /// Invokes `org.kde.StatusNotifierItem.SecondaryActivate(x, y)`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item or D-Bus session is unavailable.
    pub async fn secondary_activate(&self, id: &str, x: i32, y: i32) -> Result<(), ServiceError> {
        self.invoke_at(id, "SecondaryActivate", (x, y)).await
    }

    /// Invokes `org.kde.StatusNotifierItem.Scroll(delta, orientation)`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item or D-Bus session is unavailable.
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

    /// Invokes `org.kde.StatusNotifierItem.ContextMenu(x, y)` (fallback for non-DBusMenu items).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item or D-Bus session is unavailable.
    pub async fn context_menu_fallback(
        &self,
        id: &str,
        x: i32,
        y: i32,
    ) -> Result<(), ServiceError> {
        self.invoke_at(id, "ContextMenu", (x, y)).await
    }

    /// Fetches the recursive `com.canonical.dbusmenu` layout tree for `id`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item has no menu path or the D-Bus call fails.
    pub async fn open_dbusmenu(&self, id: &str) -> Result<TrayMenuItem, ServiceError> {
        let item = self.find_item(id)?;
        let menu_path = item
            .menu_path
            .ok_or_else(|| ServiceError::Dbus(format!("tray item '{id}' has no DBusMenu path")))?;
        let conn = self.connection().await?;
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

    /// Fires `com.canonical.dbusmenu.Event(menu_id, "clicked", 0, timestamp)` on `id`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item has no menu path or the D-Bus call fails.
    pub async fn click_menu_item(&self, id: &str, menu_id: i32) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let menu_path = item
            .menu_path
            .ok_or_else(|| ServiceError::Dbus(format!("tray item '{id}' has no DBusMenu path")))?;
        let conn = self.connection().await?;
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
