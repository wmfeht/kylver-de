// SPDX-License-Identifier: MIT

//! Standards-compliant `org.freedesktop.impl.portal.Settings` (v1) backend for `kylver-portal`.
//!
//! Serves XDG Desktop Portal appearance settings (`org.freedesktop.appearance`: `color-scheme`,
//! `accent-color`, `contrast`) at `/org/freedesktop/portal/desktop` under
//! `org.freedesktop.impl.portal.desktop.kylver`.
//!
//! Initial values are seeded from [`kylver_tokens::ThemeStore::load_default`] so early-boot apps
//! never see missing settings before the compositor finishes D-Bus startup. A cancellable
//! background Tokio task then keeps the cached snapshot synchronized with live
//! `org.kylver.Compositor.GetAppearanceSettings` queries, `AppearanceChanged` signals, and
//! `org.freedesktop.DBus.NameOwnerChanged` restarts, emitting `SettingChanged` strictly for keys
//! whose value actually changed.

use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
    time::Duration,
};

use futures_util::StreamExt;
use kylver_tokens::{SemanticTokens, ThemeStore};
use tokio::{sync::watch, task::JoinHandle};
use tracing::{debug, warn};
use zbus::{
    Connection, Proxy,
    fdo::DBusProxy,
    proxy::CacheProperties,
    zvariant::{OwnedValue, Structure, Value},
};

use crate::PORTAL_OBJECT_PATH;

/// XDG Desktop Portal appearance namespace (`org.freedesktop.appearance`).
pub const APPEARANCE_NAMESPACE: &str = "org.freedesktop.appearance";

/// Appearance key for light/dark preference (`0` = no preference, `1` = prefer dark,
/// `2` = prefer light).
pub const COLOR_SCHEME_KEY: &str = "color-scheme";

/// Appearance key for accent color (`(ddd)` sRGB triple in `[0.0, 1.0]`).
pub const ACCENT_COLOR_KEY: &str = "accent-color";

/// Appearance key for contrast preference (`0` = no preference, `1` = higher contrast).
pub const CONTRAST_KEY: &str = "contrast";

/// XDG Desktop Portal `color-scheme` value indicating no preference (`0`).
pub const COLOR_SCHEME_NO_PREFERENCE: u32 = 0;

/// XDG Desktop Portal `color-scheme` value indicating dark preference (`1`).
pub const COLOR_SCHEME_PREFER_DARK: u32 = 1;

/// XDG Desktop Portal `color-scheme` value indicating light preference (`2`).
pub const COLOR_SCHEME_PREFER_LIGHT: u32 = 2;

/// XDG Desktop Portal `contrast` value indicating no elevated-contrast preference (`0`).
pub const CONTRAST_NO_PREFERENCE: u32 = 0;

/// XDG Desktop Portal `contrast` value indicating higher contrast preference (`1`).
pub const CONTRAST_HIGHER: u32 = 1;

/// XDG Desktop Portal backend `org.freedesktop.impl.portal.Settings` interface version (`1`).
pub const PORTAL_SETTINGS_VERSION: u32 = 1;

/// Well-known session D-Bus name owned by the `kylver` compositor.
pub const COMPOSITOR_BUS_NAME: &str = "org.kylver.Compositor";

/// D-Bus object path exposing `org.kylver.Compositor`.
pub const COMPOSITOR_OBJECT_PATH: &str = "/org/kylver/Compositor";

/// D-Bus interface name on [`COMPOSITOR_BUS_NAME`] queried for live appearance settings.
pub const COMPOSITOR_INTERFACE_NAME: &str = "org.kylver.Compositor";

/// Method on `org.kylver.Compositor` returning `(color_scheme, accent_color, contrast)`.
const COMPOSITOR_APPEARANCE_METHOD: &str = "GetAppearanceSettings";

/// Signal on `org.kylver.Compositor` emitted when appearance settings change.
const COMPOSITOR_APPEARANCE_SIGNAL: &str = "AppearanceChanged";

/// Upper bound on waiting for a `GetAppearanceSettings` RPC reply from the compositor.
const COMPOSITOR_RPC_TIMEOUT: Duration = Duration::from_secs(2);

/// Upper bound on awaiting clean exit of the background sync task during shutdown.
const SYNC_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);

/// D-Bus errors returned by `org.freedesktop.impl.portal.Settings`.
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.portal.Error")]
pub enum PortalSettingsError {
    /// Underlying `zbus` transport error.
    #[zbus(error)]
    ZBus(zbus::Error),
    /// Requested `(namespace, key)` setting does not exist (`org.freedesktop.portal.Error.NotFound`).
    NotFound(String),
}

/// Strongly typed setting value served by `org.freedesktop.impl.portal.Settings`.
#[derive(Debug, Clone, PartialEq)]
pub enum PortalSettingValue {
    /// Unsigned 32-bit enum setting (`color-scheme`, `contrast`).
    U32(u32),
    /// Normalized sRGB `(r, g, b)` color triple in `[0.0, 1.0]` (`accent-color`).
    Rgb(f64, f64, f64),
}

impl PortalSettingValue {
    /// Converts this typed setting into a single-variant D-Bus [`struct@OwnedValue`] (`u` or
    /// `(ddd)`).
    ///
    /// Per the `org.freedesktop.impl.portal.Settings` v1 wire specification, the returned
    /// [`struct@OwnedValue`] directly wraps the typed payload (never double-wrapped inside a
    /// nested `Value::Value`).
    #[must_use]
    pub fn to_owned_value(&self) -> OwnedValue {
        match *self {
            Self::U32(v) => OwnedValue::from(v),
            Self::Rgb(r, g, b) => {
                OwnedValue::try_from(Value::Structure(Structure::from((r, g, b))))
                    .unwrap_or_else(|_| OwnedValue::from(0_u32))
            }
        }
    }

    /// Converts this typed setting into a borrowed [`enum@Value`] (`u` or `(ddd)`).
    #[must_use]
    pub fn to_value(&self) -> Value<'static> {
        match *self {
            Self::U32(v) => Value::U32(v),
            Self::Rgb(r, g, b) => Value::Structure(Structure::from((r, g, b))),
        }
    }
}

/// A single key change produced when comparing two [`PortalSettings`] snapshots.
#[derive(Debug, Clone, PartialEq)]
pub struct PortalSettingChange {
    /// Setting namespace (e.g. `"org.freedesktop.appearance"`).
    pub namespace: &'static str,
    /// Setting key (e.g. `"color-scheme"`).
    pub key: &'static str,
    /// New typed setting value.
    pub value: PortalSettingValue,
}

/// Snapshot of XDG Desktop Portal `org.freedesktop.appearance` settings.
#[derive(Debug, Clone, PartialEq)]
pub struct PortalSettings {
    color_scheme: u32,
    accent_color: (f64, f64, f64),
    contrast: u32,
}

impl Default for PortalSettings {
    fn default() -> Self {
        portal_settings_from_tokens(&SemanticTokens::default())
    }
}

impl PortalSettings {
    /// Builds a sanitized [`PortalSettings`] snapshot from raw wire values.
    ///
    /// Defensively constrains all fields to the XDG `org.freedesktop.appearance` specification:
    /// - `color_scheme`: values in `0..=2` are preserved; out-of-range values fall back to
    ///   [`COLOR_SCHEME_NO_PREFERENCE`] (`0`).
    /// - `accent_color`: each channel is clamped to `[0.0, 1.0]`, replacing non-finite (`NaN`,
    ///   `±inf`) channels with `0.0`.
    /// - `contrast`: clamped into `0..=1` (`0` = no preference, `1` = higher contrast).
    #[must_use]
    pub fn from_raw(color_scheme: u32, accent_color: (f64, f64, f64), contrast: u32) -> Self {
        Self {
            color_scheme: sanitize_color_scheme(color_scheme),
            accent_color: (
                sanitize_rgb_channel_f64(accent_color.0),
                sanitize_rgb_channel_f64(accent_color.1),
                sanitize_rgb_channel_f64(accent_color.2),
            ),
            contrast: sanitize_contrast(contrast),
        }
    }

    /// Derives [`PortalSettings`] from [`SemanticTokens`].
    #[must_use]
    pub fn from_tokens(tokens: &SemanticTokens) -> Self {
        portal_settings_from_tokens(tokens)
    }

    /// Derives [`PortalSettings`] from the active snapshot of a [`ThemeStore`].
    #[must_use]
    pub fn from_theme_store(store: &ThemeStore) -> Self {
        let snap = store.snapshot();
        portal_settings_from_tokens(&snap.tokens)
    }

    /// Seeds initial [`PortalSettings`] from [`ThemeStore::load_default`], gracefully falling back
    /// to built-in defaults when disk theme files are absent or unreadable.
    #[must_use]
    pub fn load_initial() -> Self {
        let store = ThemeStore::load_default();
        Self::from_theme_store(&store)
    }

    /// Returns the `org.freedesktop.appearance` / `color-scheme` value (`0..=2`).
    #[must_use]
    pub const fn color_scheme(&self) -> u32 {
        self.color_scheme
    }

    /// Returns the `org.freedesktop.appearance` / `accent-color` sRGB triple in `[0.0, 1.0]`.
    #[must_use]
    pub const fn accent_color(&self) -> (f64, f64, f64) {
        self.accent_color
    }

    /// Returns the `org.freedesktop.appearance` / `contrast` preference (`0` = no preference,
    /// `1` = higher contrast).
    #[must_use]
    pub const fn contrast(&self) -> u32 {
        self.contrast
    }

    /// Returns the `(color_scheme, accent_color, contrast)` tuple matching
    /// `org.kylver.Compositor.GetAppearanceSettings`.
    #[must_use]
    pub const fn as_dbus_tuple(&self) -> (u32, (f64, f64, f64), u32) {
        (self.color_scheme, self.accent_color, self.contrast)
    }

    /// Looks up a single `(namespace, key)` setting as a typed [`PortalSettingValue`].
    #[must_use]
    pub fn get(&self, namespace: &str, key: &str) -> Option<PortalSettingValue> {
        if namespace != APPEARANCE_NAMESPACE {
            return None;
        }
        match key {
            COLOR_SCHEME_KEY => Some(PortalSettingValue::U32(self.color_scheme)),
            ACCENT_COLOR_KEY => Some(PortalSettingValue::Rgb(
                self.accent_color.0,
                self.accent_color.1,
                self.accent_color.2,
            )),
            CONTRAST_KEY => Some(PortalSettingValue::U32(self.contrast)),
            _ => None,
        }
    }

    /// Evaluates `org.freedesktop.impl.portal.Settings.Read(namespace, key)`.
    ///
    /// Returns the single-variant D-Bus [`struct@OwnedValue`] (`u` for `color-scheme`/`contrast`,
    /// `(ddd)` for `accent-color`) without legacy v1 double-wrapping.
    ///
    /// # Errors
    /// Returns [`PortalSettingsError::NotFound`] (`org.freedesktop.portal.Error.NotFound`) when
    /// `(namespace, key)` is unknown.
    pub fn read(&self, namespace: &str, key: &str) -> Result<OwnedValue, PortalSettingsError> {
        self.get(namespace, key)
            .map(|value| value.to_owned_value())
            .ok_or_else(|| {
                PortalSettingsError::NotFound(format!("unknown setting {namespace}/{key}"))
            })
    }

    /// Evaluates `org.freedesktop.impl.portal.Settings.ReadAll(namespaces)` using XDG namespace
    /// globbing semantics (`[]`, `[""]`, `["*"]`, exact match, and `"prefix.*"`).
    #[must_use]
    pub fn read_all(&self, namespaces: &[String]) -> HashMap<String, HashMap<String, OwnedValue>> {
        let mut out = HashMap::new();
        if namespace_matches_any(APPEARANCE_NAMESPACE, namespaces) {
            let mut appearance = HashMap::with_capacity(3);
            appearance.insert(
                COLOR_SCHEME_KEY.to_owned(),
                PortalSettingValue::U32(self.color_scheme).to_owned_value(),
            );
            appearance.insert(
                ACCENT_COLOR_KEY.to_owned(),
                PortalSettingValue::Rgb(
                    self.accent_color.0,
                    self.accent_color.1,
                    self.accent_color.2,
                )
                .to_owned_value(),
            );
            appearance.insert(
                CONTRAST_KEY.to_owned(),
                PortalSettingValue::U32(self.contrast).to_owned_value(),
            );
            out.insert(APPEARANCE_NAMESPACE.to_owned(), appearance);
        }
        out
    }

    /// Computes the minimal list of changed settings between `self` (previous) and `updated`.
    #[must_use]
    pub fn diff(&self, updated: &Self) -> Vec<PortalSettingChange> {
        let mut changes = Vec::new();
        if self.color_scheme != updated.color_scheme {
            changes.push(PortalSettingChange {
                namespace: APPEARANCE_NAMESPACE,
                key: COLOR_SCHEME_KEY,
                value: PortalSettingValue::U32(updated.color_scheme),
            });
        }
        if self.accent_color != updated.accent_color {
            changes.push(PortalSettingChange {
                namespace: APPEARANCE_NAMESPACE,
                key: ACCENT_COLOR_KEY,
                value: PortalSettingValue::Rgb(
                    updated.accent_color.0,
                    updated.accent_color.1,
                    updated.accent_color.2,
                ),
            });
        }
        if self.contrast != updated.contrast {
            changes.push(PortalSettingChange {
                namespace: APPEARANCE_NAMESPACE,
                key: CONTRAST_KEY,
                value: PortalSettingValue::U32(updated.contrast),
            });
        }
        changes
    }
}

/// Pure mapper deriving XDG Desktop Portal appearance settings from [`SemanticTokens`].
///
/// - `org.freedesktop.appearance` / `color-scheme`: `1` (prefer dark) when `!tokens.is_light`,
///   `2` (prefer light) when `tokens.is_light`.
/// - `org.freedesktop.appearance` / `accent-color`: clamped finite `(r, g, b)` `f64` triple from
///   `tokens.surface.accent`.
/// - `org.freedesktop.appearance` / `contrast`: `1` (higher contrast) when `tokens.name`
///   explicitly identifies a high-contrast theme preset, otherwise `0` (no preference).
#[must_use]
pub fn portal_settings_from_tokens(tokens: &SemanticTokens) -> PortalSettings {
    let color_scheme = if tokens.is_light {
        COLOR_SCHEME_PREFER_LIGHT
    } else {
        COLOR_SCHEME_PREFER_DARK
    };
    let accent = tokens.surface.accent;
    let accent_color = (
        sanitize_rgb_channel_f64(f64::from(accent.r)),
        sanitize_rgb_channel_f64(f64::from(accent.g)),
        sanitize_rgb_channel_f64(f64::from(accent.b)),
    );
    let contrast = if is_high_contrast_theme_name(&tokens.name) {
        CONTRAST_HIGHER
    } else {
        CONTRAST_NO_PREFERENCE
    };
    PortalSettings {
        color_scheme,
        accent_color,
        contrast,
    }
}

/// Returns `true` when `name` explicitly denotes a high-contrast theme preset (e.g.
/// `"high-contrast"`, `"kylver-high-contrast"`, `"High Contrast"`, `"kylver_hc"`).
#[must_use]
pub fn is_high_contrast_theme_name(name: &str) -> bool {
    let normalized = name.trim().to_ascii_lowercase().replace(['_', ' '], "-");
    normalized.contains("high-contrast")
        || normalized.contains("highcontrast")
        || normalized.split('-').any(|segment| segment == "hc")
}

/// Returns `true` when `namespace` matches the XDG Desktop Portal `ReadAll` pattern list.
///
/// Implements the `org.freedesktop.impl.portal.Settings.ReadAll` glob rules:
/// - An empty pattern list `[]` matches all namespaces.
/// - `""` and `"*"` match all namespaces.
/// - Exact matches (`pattern == namespace`) match.
/// - Component-boundary suffix globs `"prefix.*"` match namespaces starting with `"prefix."`
///   (e.g. `"org.freedesktop.*"` matches `"org.freedesktop.appearance"`, while
///   `"org.freedesktop.appearance.*"` does not).
#[must_use]
pub fn namespace_matches_any(namespace: &str, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return true;
    }
    patterns.iter().any(|pattern| {
        if matches!(pattern.as_str(), "" | "*") || pattern == namespace {
            return true;
        }
        if let Some(prefix_with_dot) = pattern.strip_suffix('*')
            && prefix_with_dot.ends_with('.')
        {
            return namespace.starts_with(prefix_with_dot);
        }
        false
    })
}

const fn sanitize_color_scheme(raw: u32) -> u32 {
    if raw <= COLOR_SCHEME_PREFER_LIGHT {
        raw
    } else {
        COLOR_SCHEME_NO_PREFERENCE
    }
}

const fn sanitize_contrast(raw: u32) -> u32 {
    if raw <= CONTRAST_HIGHER {
        raw
    } else {
        CONTRAST_HIGHER
    }
}

fn sanitize_rgb_channel_f64(channel: f64) -> f64 {
    if channel.is_finite() {
        let clamped = channel.clamp(0.0, 1.0);
        if clamped == 0.0 { 0.0 } else { clamped }
    } else {
        0.0
    }
}

mod dbus_interface {
    use std::{
        collections::HashMap,
        sync::{Arc, RwLock},
    };

    use zbus::{
        object_server::SignalEmitter,
        zvariant::{OwnedValue, Value},
    };

    use super::{PORTAL_SETTINGS_VERSION, PortalSettings, PortalSettingsError};

    pub(super) struct PortalSettingsInterface {
        pub(super) settings: Arc<RwLock<PortalSettings>>,
    }

    #[zbus::interface(name = "org.freedesktop.impl.portal.Settings")]
    impl PortalSettingsInterface {
        #[zbus(name = "ReadAll")]
        pub(super) fn read_all(
            &self,
            namespaces: Vec<String>,
        ) -> HashMap<String, HashMap<String, OwnedValue>> {
            let settings = self
                .settings
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            settings.read_all(&namespaces)
        }

        #[zbus(name = "Read")]
        pub(super) fn read(
            &self,
            namespace: String,
            key: String,
        ) -> Result<OwnedValue, PortalSettingsError> {
            let settings = self
                .settings
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            settings.read(&namespace, &key)
        }

        #[zbus(property, name = "version")]
        pub(super) fn version(&self) -> u32 {
            PORTAL_SETTINGS_VERSION
        }

        #[zbus(signal, name = "SettingChanged")]
        pub(super) async fn setting_changed(
            emitter: &SignalEmitter<'_>,
            namespace: &str,
            key: &str,
            value: Value<'_>,
        ) -> zbus::Result<()>;
    }
}

use dbus_interface::PortalSettingsInterface;

/// Shared state handle and registration controller for `org.freedesktop.impl.portal.Settings`.
#[derive(Debug, Clone)]
pub struct PortalSettingsBackend {
    settings: Arc<RwLock<PortalSettings>>,
}

impl PortalSettingsBackend {
    /// Creates a new backend initialized with `initial` settings.
    #[must_use]
    pub fn new(initial: PortalSettings) -> Self {
        Self {
            settings: Arc::new(RwLock::new(initial)),
        }
    }

    /// Creates a new backend seeded from [`ThemeStore::load_default`].
    #[must_use]
    pub fn from_default_theme_store() -> Self {
        Self::new(PortalSettings::load_initial())
    }

    /// Creates a new backend seeded from an explicit [`ThemeStore`].
    #[must_use]
    pub fn from_theme_store(store: &ThemeStore) -> Self {
        Self::new(PortalSettings::from_theme_store(store))
    }

    /// Returns a cloned snapshot of the currently cached [`PortalSettings`].
    #[must_use]
    pub fn snapshot(&self) -> PortalSettings {
        self.settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Atomically replaces the cached snapshot with `next` when any setting differs, returning
    /// the minimal list of [`PortalSettingChange`] entries to broadcast via `SettingChanged`.
    #[must_use]
    pub fn update(&self, next: PortalSettings) -> Vec<PortalSettingChange> {
        let mut guard = self
            .settings
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let changes = guard.diff(&next);
        if !changes.is_empty() {
            *guard = next;
        }
        changes
    }

    /// Registers `org.freedesktop.impl.portal.Settings` at [`PORTAL_OBJECT_PATH`] on `connection`.
    ///
    /// Callers MUST invoke this **before** claiming `org.freedesktop.impl.portal.desktop.kylver`
    /// so early `xdg-desktop-portal` requests never race a missing object.
    ///
    /// # Errors
    /// Returns a [`zbus::Error`] if the interface cannot be mounted on the object server.
    pub async fn register(&self, connection: &Connection) -> zbus::Result<()> {
        let iface = PortalSettingsInterface {
            settings: Arc::clone(&self.settings),
        };
        let _ = connection
            .object_server()
            .at(PORTAL_OBJECT_PATH, iface)
            .await?;
        Ok(())
    }

    /// Spawns a cancellable background Tokio task that synchronizes appearance settings from
    /// `org.kylver.Compositor` (`GetAppearanceSettings`, `AppearanceChanged`, and
    /// `NameOwnerChanged` restarts) and emits `SettingChanged` for any changed keys.
    #[must_use]
    pub fn spawn_sync_task(&self, connection: Connection) -> SettingsSyncHandle {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let settings = Arc::clone(&self.settings);
        let task = tokio::spawn(async move {
            run_compositor_sync_task(connection, settings, shutdown_rx).await;
        });
        SettingsSyncHandle {
            shutdown_tx,
            task: Some(task),
        }
    }
}

/// Lifecycle handle for the background compositor appearance sync task.
///
/// Call [`Self::shutdown`] to stop the task gracefully during daemon exit. Dropping the handle
/// without awaiting [`Self::shutdown`] still cancels and aborts the task so it never leaks.
pub struct SettingsSyncHandle {
    shutdown_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl SettingsSyncHandle {
    /// Signals cancellation and awaits termination of the background sync task within a bounded
    /// timeout, aborting if an underlying D-Bus call does not unwind promptly.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(mut handle) = self.task.take() {
            let wait_result = tokio::time::timeout(SYNC_SHUTDOWN_TIMEOUT, &mut handle).await;
            if wait_result.is_err() {
                handle.abort();
            }
        }
    }
}

impl Drop for SettingsSyncHandle {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
    }
}

async fn compositor_appearance_proxy(connection: &Connection) -> zbus::Result<Proxy<'static>> {
    zbus::proxy::Builder::<Proxy<'static>>::new(connection)
        .destination(COMPOSITOR_BUS_NAME)
        .and_then(|b| b.path(COMPOSITOR_OBJECT_PATH))
        .and_then(|b| b.interface(COMPOSITOR_INTERFACE_NAME))
        .inspect_err(|err| {
            warn!(
                bus_name = COMPOSITOR_BUS_NAME,
                error = %err,
                "invalid org.kylver.Compositor proxy coordinates"
            );
        })?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .inspect_err(|err| {
            warn!(
                bus_name = COMPOSITOR_BUS_NAME,
                error = %err,
                "failed to build org.kylver.Compositor proxy for appearance sync"
            );
        })
}

async fn run_compositor_sync_task(
    connection: Connection,
    settings: Arc<RwLock<PortalSettings>>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    if *shutdown_rx.borrow() {
        return;
    }

    let dbus_proxy = match DBusProxy::new(&connection).await {
        Ok(proxy) => proxy,
        Err(err) => {
            warn!(
                error = %err,
                "failed to create org.freedesktop.DBus proxy for compositor appearance sync"
            );
            return;
        }
    };

    let mut owner_stream = match dbus_proxy
        .receive_name_owner_changed_with_args(&[(0, COMPOSITOR_BUS_NAME)])
        .await
    {
        Ok(stream) => stream,
        Err(err) => {
            warn!(
                bus_name = COMPOSITOR_BUS_NAME,
                error = %err,
                "failed to subscribe to NameOwnerChanged for compositor appearance sync"
            );
            return;
        }
    };

    let Ok(compositor_proxy) = compositor_appearance_proxy(&connection).await else {
        return;
    };

    // Subscribe to AppearanceChanged BEFORE querying GetAppearanceSettings so no transition
    // between initial query and subscription can be missed.
    let mut appearance_stream = match compositor_proxy
        .receive_signal(COMPOSITOR_APPEARANCE_SIGNAL)
        .await
    {
        Ok(stream) => stream,
        Err(err) => {
            warn!(
                bus_name = COMPOSITOR_BUS_NAME,
                signal = COMPOSITOR_APPEARANCE_SIGNAL,
                error = %err,
                "failed to subscribe to org.kylver.Compositor.AppearanceChanged"
            );
            return;
        }
    };

    let sync = AppearanceSync {
        connection: &connection,
        settings: &settings,
        proxy: &compositor_proxy,
    };
    sync.refresh(&mut shutdown_rx).await;
    sync.listen(&mut shutdown_rx, &mut appearance_stream, &mut owner_stream)
        .await;
}

struct AppearanceSync<'a> {
    connection: &'a Connection,
    settings: &'a Arc<RwLock<PortalSettings>>,
    proxy: &'a Proxy<'static>,
}

impl AppearanceSync<'_> {
    async fn refresh(&self, shutdown_rx: &mut watch::Receiver<bool>) {
        if let Some(next) = query_compositor_appearance(self.proxy, shutdown_rx).await {
            apply_and_emit_changes(self.connection, self.settings, next).await;
        }
    }

    async fn listen(
        &self,
        shutdown_rx: &mut watch::Receiver<bool>,
        appearance_stream: &mut zbus::proxy::SignalStream<'_>,
        owner_stream: &mut zbus::fdo::NameOwnerChangedStream,
    ) {
        loop {
            if *shutdown_rx.borrow() {
                debug!("shutting down compositor appearance settings sync task");
                break;
            }

            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        debug!("shutting down compositor appearance settings sync task");
                        break;
                    }
                }
                maybe_signal = appearance_stream.next() => {
                    let Some(signal_msg) = maybe_signal else {
                        debug!("AppearanceChanged signal stream ended; stopping appearance sync task");
                        break;
                    };
                    self.appearance_changed(&signal_msg).await;
                }
                maybe_owner = owner_stream.next() => {
                    let Some(owner_msg) = maybe_owner else {
                        debug!("NameOwnerChanged stream ended; stopping appearance sync task");
                        break;
                    };
                    self.owner_changed(&owner_msg, shutdown_rx).await;
                }
            }
        }
    }

    async fn appearance_changed(&self, signal_msg: &zbus::Message) {
        match signal_msg
            .body()
            .deserialize::<(u32, (f64, f64, f64), u32)>()
        {
            Ok((color_scheme, accent_color, contrast)) => {
                let next = PortalSettings::from_raw(color_scheme, accent_color, contrast);
                apply_and_emit_changes(self.connection, self.settings, next).await;
            }
            Err(err) => {
                debug!(
                    error = %err,
                    "failed to deserialize org.kylver.Compositor.AppearanceChanged payload"
                );
            }
        }
    }

    async fn owner_changed(
        &self,
        owner_msg: &zbus::fdo::NameOwnerChanged,
        shutdown_rx: &mut watch::Receiver<bool>,
    ) {
        match owner_msg.args() {
            Ok(args) if args.name().as_str() == COMPOSITOR_BUS_NAME => {
                let new_owner = args.new_owner().as_ref().map(|u| u.as_str());
                if let Some(owner) = new_owner
                    && !owner.is_empty()
                {
                    debug!(
                        bus_name = COMPOSITOR_BUS_NAME,
                        new_owner = owner,
                        "compositor bus name appeared; re-syncing appearance settings"
                    );
                    self.refresh(shutdown_rx).await;
                } else {
                    debug!(
                        bus_name = COMPOSITOR_BUS_NAME,
                        "compositor bus name released; retaining last known appearance settings"
                    );
                }
            }
            Ok(_) => {}
            Err(err) => {
                debug!(error = %err, "failed to parse NameOwnerChanged signal arguments");
            }
        }
    }
}

async fn query_compositor_appearance(
    proxy: &Proxy<'_>,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Option<PortalSettings> {
    let rpc = tokio::time::timeout(
        COMPOSITOR_RPC_TIMEOUT,
        proxy.call::<_, _, (u32, (f64, f64, f64), u32)>(COMPOSITOR_APPEARANCE_METHOD, &()),
    );
    tokio::select! {
        _ = shutdown_rx.wait_for(|shutting_down| *shutting_down) => None,
        result = rpc => match result {
            Ok(Ok((color_scheme, accent_color, contrast))) => {
                Some(PortalSettings::from_raw(color_scheme, accent_color, contrast))
            }
            Ok(Err(err)) => {
                debug!(
                    bus_name = COMPOSITOR_BUS_NAME,
                    method = COMPOSITOR_APPEARANCE_METHOD,
                    error = %err,
                    "org.kylver.Compositor.GetAppearanceSettings unavailable; keeping cached settings"
                );
                None
            }
            Err(_) => {
                warn!(
                    bus_name = COMPOSITOR_BUS_NAME,
                    timeout_ms = COMPOSITOR_RPC_TIMEOUT.as_millis(),
                    "timed out querying org.kylver.Compositor.GetAppearanceSettings"
                );
                None
            }
        }
    }
}

async fn apply_and_emit_changes(
    connection: &Connection,
    settings: &Arc<RwLock<PortalSettings>>,
    next: PortalSettings,
) {
    let changes = {
        let mut guard = settings
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let diff = guard.diff(&next);
        if !diff.is_empty() {
            *guard = next;
        }
        diff
    };
    if changes.is_empty() {
        return;
    }
    emit_setting_changes(connection, &changes).await;
}

async fn emit_setting_changes(connection: &Connection, changes: &[PortalSettingChange]) {
    let Ok(iface_ref) = connection
        .object_server()
        .interface::<_, PortalSettingsInterface>(PORTAL_OBJECT_PATH)
        .await
    else {
        debug!(
            path = PORTAL_OBJECT_PATH,
            "org.freedesktop.impl.portal.Settings not registered when emitting SettingChanged"
        );
        return;
    };
    let emitter = iface_ref.signal_emitter();
    for change in changes {
        if let Err(err) = PortalSettingsInterface::setting_changed(
            emitter,
            change.namespace,
            change.key,
            change.value.to_value(),
        )
        .await
        {
            debug!(
                namespace = change.namespace,
                key = change.key,
                error = %err,
                "failed to emit org.freedesktop.impl.portal.Settings.SettingChanged"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use kylver_tokens::{Rgba, ThemeStore, kylver_dark, kylver_light, tokyo_night};
    use zbus::{
        DBusError,
        object_server::Interface,
        zvariant::{OwnedValue, Structure, Value},
    };

    use super::{
        ACCENT_COLOR_KEY, APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY, COLOR_SCHEME_NO_PREFERENCE,
        COLOR_SCHEME_PREFER_DARK, COLOR_SCHEME_PREFER_LIGHT, CONTRAST_HIGHER, CONTRAST_KEY,
        CONTRAST_NO_PREFERENCE, PORTAL_SETTINGS_VERSION, PortalSettingChange, PortalSettingValue,
        PortalSettings, PortalSettingsBackend, PortalSettingsError, PortalSettingsInterface,
        is_high_contrast_theme_name, namespace_matches_any, portal_settings_from_tokens,
    };
    use crate::PORTAL_SETTINGS_INTERFACE;

    struct TempTestDir(PathBuf);

    impl TempTestDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "kylver-portal-settings-{label}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }
    }

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn decode_u32(val: &OwnedValue) -> u32 {
        val.downcast_ref::<u32>()
            .expect("expected D-Bus u32 OwnedValue")
    }

    fn decode_rgb(val: &OwnedValue) -> (f64, f64, f64) {
        let structure = val
            .downcast_ref::<Structure<'_>>()
            .expect("expected D-Bus (ddd) Structure OwnedValue");
        let fields = structure.fields();
        assert_eq!(fields.len(), 3, "accent-color must have exactly 3 fields");
        let r = fields[0].downcast_ref::<f64>().expect("r channel f64");
        let g = fields[1].downcast_ref::<f64>().expect("g channel f64");
        let b = fields[2].downcast_ref::<f64>().expect("b channel f64");
        (r, g, b)
    }

    #[test]
    fn read_all_globbing_matches_xdg_spec_and_edge_cases() {
        let dark_portal = portal_settings_from_tokens(&kylver_dark());

        // Matching patterns: empty slice, empty string, "*", exact match, and component-boundary globs.
        for patterns in [
            vec![],
            vec![String::new()],
            vec!["*".to_owned()],
            vec![APPEARANCE_NAMESPACE.to_owned()],
            vec!["org.*".to_owned()],
            vec!["org.freedesktop.*".to_owned()],
            vec![
                "org.example.other".to_owned(),
                "org.freedesktop.*".to_owned(),
            ],
            vec!["org.example.other".to_owned(), "*".to_owned()],
            vec!["org.example.other".to_owned(), String::new()],
        ] {
            assert!(
                namespace_matches_any(APPEARANCE_NAMESPACE, &patterns),
                "expected match for {patterns:?}"
            );
            let map = dark_portal.read_all(&patterns);
            let appearance = map
                .get(APPEARANCE_NAMESPACE)
                .expect("org.freedesktop.appearance must be present");
            assert_eq!(appearance.len(), 3);
            let scheme = appearance.get(COLOR_SCHEME_KEY).expect("color-scheme");
            assert_eq!(scheme.value_signature(), "u");
            assert_eq!(decode_u32(scheme), COLOR_SCHEME_PREFER_DARK);

            let contrast = appearance.get(CONTRAST_KEY).expect("contrast");
            assert_eq!(contrast.value_signature(), "u");
            assert_eq!(decode_u32(contrast), CONTRAST_NO_PREFERENCE);

            let accent = appearance.get(ACCENT_COLOR_KEY).expect("accent-color");
            assert_eq!(accent.value_signature(), "(ddd)");
            assert_eq!(decode_rgb(accent), dark_portal.accent_color());
        }

        // Non-matching patterns and edge cases.
        for non_matching in [
            vec!["org.example.unknown".to_owned()],
            vec!["org.freedesktop2.*".to_owned()],
            vec!["org.freedesktop.appearance.*".to_owned()],
            vec!["org.freedesktop".to_owned()],
            vec!["org.freedesktop*".to_owned()],
            vec![".*".to_owned()],
            vec!["org.freedesktop.*.*".to_owned()],
        ] {
            assert!(
                !namespace_matches_any(APPEARANCE_NAMESPACE, &non_matching),
                "expected no match for {non_matching:?}"
            );
            assert!(
                dark_portal.read_all(&non_matching).is_empty(),
                "expected empty ReadAll result for {non_matching:?}"
            );
        }
    }

    #[test]
    fn read_returns_single_variant_wire_encoding_and_not_found_error() {
        let dark_portal = portal_settings_from_tokens(&kylver_dark());

        // color-scheme: single variant wrapping u32 ("u", NEVER nested "v").
        let scheme = dark_portal
            .read(APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY)
            .expect("read color-scheme");
        assert_single_variant(&scheme, "u");
        assert!(
            matches!(&*scheme, Value::U32(COLOR_SCHEME_PREFER_DARK)),
            "color-scheme must directly wrap Value::U32, not nested Value::Value"
        );
        assert_eq!(decode_u32(&scheme), COLOR_SCHEME_PREFER_DARK);

        // contrast: single variant wrapping u32 ("u", NEVER nested "v").
        let contrast = dark_portal
            .read(APPEARANCE_NAMESPACE, CONTRAST_KEY)
            .expect("read contrast");
        assert_single_variant(&contrast, "u");
        assert!(
            matches!(&*contrast, Value::U32(CONTRAST_NO_PREFERENCE)),
            "contrast must directly wrap Value::U32, not nested Value::Value"
        );
        assert_eq!(decode_u32(&contrast), CONTRAST_NO_PREFERENCE);

        // accent-color: single variant wrapping (ddd) struct ("(ddd)", NEVER nested "v").
        let accent = dark_portal
            .read(APPEARANCE_NAMESPACE, ACCENT_COLOR_KEY)
            .expect("read accent-color");
        assert_single_variant(&accent, "(ddd)");
        assert!(
            matches!(&*accent, Value::Structure(_)),
            "accent-color must directly wrap Value::Structure, not nested Value::Value"
        );
        assert_eq!(decode_rgb(&accent), dark_portal.accent_color());

        // Unknown namespace or key MUST return org.freedesktop.portal.Error.NotFound.
        for (ns, key) in [
            ("org.example.unknown", COLOR_SCHEME_KEY),
            (APPEARANCE_NAMESPACE, "unknown-key"),
            ("", COLOR_SCHEME_KEY),
            (APPEARANCE_NAMESPACE, ""),
        ] {
            let err = dark_portal
                .read(ns, key)
                .expect_err("unknown setting must return NotFound");
            assert!(matches!(err, PortalSettingsError::NotFound(_)));
            assert_eq!(
                err.name().as_str(),
                "org.freedesktop.portal.Error.NotFound",
                "D-Bus error name must match org.freedesktop.portal.Error.NotFound"
            );
        }
    }

    fn assert_single_variant(value: &OwnedValue, signature: &str) {
        assert_eq!(
            value.value_signature(),
            signature,
            "org.freedesktop.impl.portal.Settings.Read must return single variant ({signature}), not double-wrapped (v)"
        );
        assert_ne!(value.value_signature(), "v");
    }

    #[test]
    fn dbus_interface_exposes_impl_portal_settings_v1_contract() {
        let light = portal_settings_from_tokens(&kylver_light());
        let backend = PortalSettingsBackend::new(light.clone());
        let iface = PortalSettingsInterface {
            settings: std::sync::Arc::clone(&backend.settings),
        };

        assert_eq!(PortalSettingsInterface::name(), PORTAL_SETTINGS_INTERFACE);
        assert_eq!(iface.version(), PORTAL_SETTINGS_VERSION);
        assert_eq!(PORTAL_SETTINGS_VERSION, 1);

        let scheme = iface
            .read(APPEARANCE_NAMESPACE.to_owned(), COLOR_SCHEME_KEY.to_owned())
            .expect("interface Read color-scheme");
        assert_eq!(scheme.value_signature(), "u");
        assert_eq!(decode_u32(&scheme), COLOR_SCHEME_PREFER_LIGHT);

        let all = iface.read_all(vec!["*".to_owned()]);
        assert_eq!(
            decode_rgb(
                all.get(APPEARANCE_NAMESPACE)
                    .expect("appearance namespace")
                    .get(ACCENT_COLOR_KEY)
                    .expect("accent-color")
            ),
            light.accent_color()
        );

        let err = iface
            .read(APPEARANCE_NAMESPACE.to_owned(), "nonexistent".to_owned())
            .expect_err("interface Read unknown key must return NotFound");
        assert_eq!(err.name().as_str(), "org.freedesktop.portal.Error.NotFound");

        assert_settings_introspection(&iface);
    }

    fn assert_settings_introspection(iface: &PortalSettingsInterface) {
        let mut xml = String::new();
        iface.introspect_to_writer(&mut xml, 0);
        assert!(xml.contains("ReadAll"), "missing ReadAll in XML: {xml}");
        assert!(xml.contains("Read"), "missing Read in XML: {xml}");
        assert!(
            xml.contains("SettingChanged"),
            "missing SettingChanged signal in XML: {xml}"
        );
        assert!(
            xml.contains("name=\"version\" type=\"u\" access=\"read\""),
            "missing read-only u32 version property in XML: {xml}"
        );
    }

    #[test]
    fn diff_and_backend_update_emit_only_changed_keys() {
        let dark = portal_settings_from_tokens(&kylver_dark());
        assert!(dark.diff(&dark).is_empty());

        let backend = PortalSettingsBackend::new(dark.clone());
        assert!(backend.update(dark.clone()).is_empty());

        // Only accent-color changed (dark -> tokyo-night).
        let tokyo = portal_settings_from_tokens(&tokyo_night());
        assert_accent_only(&backend.update(tokyo.clone()));
        assert_eq!(backend.snapshot(), tokyo);

        // Re-applying identical settings emits nothing.
        assert!(backend.update(tokyo).is_empty());

        // Scheme + accent change (tokyo-night -> kylver-light).
        let light = portal_settings_from_tokens(&kylver_light());
        let scheme_and_accent = backend.update(light.clone());
        assert_eq!(scheme_and_accent.len(), 2);
        assert!(scheme_and_accent.iter().any(|c| {
            c.namespace == APPEARANCE_NAMESPACE
                && c.key == COLOR_SCHEME_KEY
                && c.value == PortalSettingValue::U32(COLOR_SCHEME_PREFER_LIGHT)
        }));
        assert!(
            scheme_and_accent
                .iter()
                .any(|c| c.namespace == APPEARANCE_NAMESPACE && c.key == ACCENT_COLOR_KEY)
        );

        // Contrast-only change.
        let mut hc_light = kylver_light();
        hc_light.name = "kylver-high-contrast".to_owned();
        let hc_portal = portal_settings_from_tokens(&hc_light);
        let contrast_only = backend.update(hc_portal);
        assert_eq!(
            contrast_only,
            vec![PortalSettingChange {
                namespace: APPEARANCE_NAMESPACE,
                key: CONTRAST_KEY,
                value: PortalSettingValue::U32(CONTRAST_HIGHER),
            }]
        );
    }

    fn assert_accent_only(changes: &[PortalSettingChange]) {
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].namespace, APPEARANCE_NAMESPACE);
        assert_eq!(changes[0].key, ACCENT_COLOR_KEY);
    }

    #[test]
    fn offline_theme_store_seeding_high_contrast_and_defensive_clamping() {
        // 1. Missing disk theme falls back cleanly to built-in dark defaults.
        let empty_store = ThemeStore::load_from_paths(None, None);
        let seeded_default = PortalSettings::from_theme_store(&empty_store);
        assert_eq!(seeded_default, PortalSettings::default());
        assert_eq!(seeded_default.color_scheme(), COLOR_SCHEME_PREFER_DARK);
        assert_eq!(seeded_default.contrast(), CONTRAST_NO_PREFERENCE);

        // 2. Explicit user theme.toml seeds light polarity and custom accent color offline.
        let dir = TempTestDir::new("seed");
        let user_theme = dir.0.join("theme.toml");
        fs::write(
            &user_theme,
            "preset = \"kylver-light\"\n[surface]\naccent = \"#ff8000\"\n",
        )
        .expect("write user theme.toml");
        let disk_store = ThemeStore::load_from_paths(None, Some(user_theme));
        let seeded_disk = PortalSettingsBackend::from_theme_store(&disk_store).snapshot();
        assert_eq!(seeded_disk.color_scheme(), COLOR_SCHEME_PREFER_LIGHT);
        assert_eq!(seeded_disk.contrast(), CONTRAST_NO_PREFERENCE);
        let (r, g, b) = seeded_disk.accent_color();
        assert!((r - 1.0).abs() < 1e-3);
        assert!((g - (128.0 / 255.0)).abs() < 1e-3);
        assert!(b.abs() < 1e-6);

        assert_contrast_presets();
        assert_accent_clamping();
    }

    fn assert_contrast_presets() {
        for hc in [
            "high-contrast",
            "kylver-high-contrast",
            "High Contrast",
            "kylver_high_contrast_dark",
            "highcontrast",
            "kylver-hc",
            "hc",
        ] {
            assert!(
                is_high_contrast_theme_name(hc),
                "expected high-contrast detection for `{hc}`"
            );
            let mut tokens = kylver_dark();
            tokens.name = hc.to_owned();
            assert_eq!(
                portal_settings_from_tokens(&tokens).contrast(),
                CONTRAST_HIGHER
            );
        }
        for normal in [
            "kylver-dark",
            "kylver-light",
            "tokyo-night",
            "custom-sketch",
        ] {
            assert!(
                !is_high_contrast_theme_name(normal),
                "unexpected high-contrast detection for `{normal}`"
            );
        }
    }

    fn assert_accent_clamping() {
        // Token-based NaN / Inf / out-of-range accent clamping.
        let mut wild_tokens = kylver_dark();
        wild_tokens.surface.accent = Rgba {
            r: 2.5,
            g: -0.3,
            b: f32::NAN,
            a: 1.0,
        };
        assert_eq!(
            portal_settings_from_tokens(&wild_tokens).accent_color(),
            (1.0, 0.0, 0.0)
        );

        // Wire-level defensive sanitization via PortalSettings::from_raw.
        let sanitized = PortalSettings::from_raw(99, (f64::NAN, f64::INFINITY, -0.5), 7);
        assert_eq!(sanitized.color_scheme(), COLOR_SCHEME_NO_PREFERENCE);
        assert_eq!(sanitized.accent_color(), (0.0, 0.0, 0.0));
        assert_eq!(sanitized.contrast(), CONTRAST_HIGHER);

        let sanitized_neg_inf = PortalSettings::from_raw(
            COLOR_SCHEME_PREFER_LIGHT,
            (1.75, f64::NEG_INFINITY, -0.0),
            CONTRAST_NO_PREFERENCE,
        );
        assert_eq!(sanitized_neg_inf.color_scheme(), COLOR_SCHEME_PREFER_LIGHT);
        assert_eq!(sanitized_neg_inf.accent_color(), (1.0, 0.0, 0.0));
        assert_eq!(sanitized_neg_inf.contrast(), CONTRAST_NO_PREFERENCE);
        assert!(sanitized_neg_inf.accent_color().2.is_sign_positive());
    }
}
