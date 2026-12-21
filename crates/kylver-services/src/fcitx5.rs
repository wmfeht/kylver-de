// SPDX-License-Identifier: MIT

//! Fcitx5 input method profile parser (`~/.config/fcitx5/profile`) and `org.fcitx.Fcitx5`
//! D-Bus controller client.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use zbus::fdo::{DBusProxy, NameOwnerChangedStream, PropertiesProxy};
use zbus::names::{BusName, InterfaceName, OwnedBusName};
use zbus::proxy::CacheProperties;
use zbus::{Connection, MatchRule, MessageStream, Proxy};

use crate::ServiceError;
use crate::fs_watch::{self, WatchGuard, WatchTarget};
use crate::tray::{SNI_DEFAULT_PATH, SNI_INTERFACE};

/// Fcitx5 well-known D-Bus service name.
pub const FCITX5_BUS_NAME: &str = "org.fcitx.Fcitx5";
/// Fcitx5 controller D-Bus object path.
pub const FCITX5_CONTROLLER_PATH: &str = "/controller";
/// Fcitx5 controller D-Bus interface name.
pub const FCITX5_CONTROLLER_INTERFACE: &str = "org.fcitx.Fcitx.Controller1";

type Fcitx5Subscriber = Arc<dyn Fn(&Fcitx5Snapshot) + Send + Sync>;

/// Single input method entry inside a Fcitx5 profile group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fcitx5InputMethod {
    /// Fcitx5 input method identifier (e.g. `"keyboard-us"`, `"mozc"`).
    pub name: String,
    /// Optional explicit XKB layout override.
    pub layout: String,
    /// Compact indicator glyph or 2-3 character layout code.
    pub short_label: String,
    /// `true` for raw keyboard layouts (`keyboard-*`), `false` for IMEs.
    pub is_keyboard: bool,
}

/// Input method group parsed from `~/.config/fcitx5/profile`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fcitx5Group {
    /// Group display name (e.g. `"Default"`).
    pub name: String,
    /// Default XKB keyboard layout for the group.
    pub default_layout: String,
    /// Default input method identifier for the group.
    pub default_im: String,
    /// Ordered input methods configured in this group.
    pub items: Vec<Fcitx5InputMethod>,
}

/// Complete parsed Fcitx5 profile configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fcitx5Profile {
    /// Configured input method groups ordered by `group_order`.
    pub groups: Vec<Fcitx5Group>,
    /// Explicit `[GroupOrder]` sequence.
    pub group_order: Vec<String>,
}

/// Reactive Fcitx5 state exposed through [`crate::ShellSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fcitx5Snapshot {
    /// Whether Fcitx5 D-Bus or a configured profile is available.
    pub available: bool,
    /// Currently active input method identifier.
    pub active_im: String,
    /// Compact bar glyph or layout label derived from `active_im`.
    pub short_label: String,
    /// `true` when an IME (non-raw-keyboard) is currently active.
    pub is_ime_active: bool,
    /// All parsed Fcitx5 profile groups.
    pub groups: Vec<Fcitx5Group>,
    /// Input methods in the primary group.
    pub input_methods: Vec<Fcitx5InputMethod>,
}

/// Maps a Fcitx5 input method identifier to a compact bar glyph or 2-3 character layout code.
#[must_use]
pub fn ime_short_label(im_name: &str) -> String {
    let trimmed = im_name.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "mozc" | "anthy" | "kkc" | "skk" => return "あ".to_owned(),
        "hangul" => return "한".to_owned(),
        "pinyin" | "libpinyin" | "rime" | "shuangpin" | "wubi" | "wbx" => return "拼".to_owned(),
        "chewing" | "bopomofo" => return "注".to_owned(),
        "cangjie5" | "cangjie" | "cangjie3" | "quick5" | "quick3" => return "倉".to_owned(),
        _ => {}
    }
    if let Some(rest) = lower.strip_prefix("keyboard-") {
        let primary = rest.split('-').next().unwrap_or(rest);
        return primary
            .chars()
            .take(3)
            .collect::<String>()
            .to_ascii_uppercase();
    }
    trimmed
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(3)
        .collect::<String>()
        .to_ascii_uppercase()
}

/// Returns `true` when `im_name` represents a non-raw-keyboard IME (such as `mozc` or `pinyin`).
#[must_use]
pub fn is_ime_name(im_name: &str) -> bool {
    let trimmed = im_name.trim();
    !trimmed.is_empty() && !trimmed.to_ascii_lowercase().starts_with("keyboard-")
}

/// Parses the INI-like `~/.config/fcitx5/profile` file into structured groups and input methods.
#[must_use]
pub fn parse_fcitx5_profile(raw: &str) -> Fcitx5Profile {
    let mut profile = ProfileBuilder::default();
    let mut current = Section::None;
    for line in raw.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            current = profile.section(header.trim());
        } else if let Some((key, value)) = line.split_once('=') {
            profile.set(current, key.trim(), value.trim());
        }
    }
    profile.finish()
}

#[derive(Clone, Copy)]
enum Section {
    None,
    Group(usize),
    GroupItem(usize, usize),
    GroupOrder,
}

#[derive(Default)]
struct ProfileBuilder {
    groups: BTreeMap<usize, Fcitx5Group>,
    items: BTreeMap<(usize, usize), (String, String)>,
    order: BTreeMap<usize, String>,
}

impl ProfileBuilder {
    fn section(&mut self, header: &str) -> Section {
        if header == "GroupOrder" {
            return Section::GroupOrder;
        }
        let Some(rest) = header.strip_prefix("Groups/") else {
            return Section::None;
        };
        match rest.split('/').collect::<Vec<_>>().as_slice() {
            [group] if let Ok(g) = group.parse() => {
                self.groups.entry(g).or_default();
                Section::Group(g)
            }
            [group, "Items", item] if let (Ok(g), Ok(i)) = (group.parse(), item.parse()) => {
                self.groups.entry(g).or_default();
                self.items.entry((g, i)).or_default();
                Section::GroupItem(g, i)
            }
            _ => Section::None,
        }
    }

    fn set(&mut self, section: Section, key: &str, value: &str) {
        match section {
            Section::Group(g) => {
                let group = self.groups.entry(g).or_default();
                match key {
                    "Name" => group.name = value.to_owned(),
                    "Default Layout" => group.default_layout = value.to_owned(),
                    "DefaultIM" => group.default_im = value.to_owned(),
                    _ => {}
                }
            }
            Section::GroupItem(g, i) => {
                let item = self.items.entry((g, i)).or_default();
                match key {
                    "Name" => item.0 = value.to_owned(),
                    "Layout" => item.1 = value.to_owned(),
                    _ => {}
                }
            }
            Section::GroupOrder => {
                if let Ok(index) = key.parse() {
                    self.order.insert(index, value.to_owned());
                }
            }
            Section::None => {}
        }
    }

    fn finish(mut self) -> Fcitx5Profile {
        for ((g_idx, _i_idx), (name, layout)) in self.items {
            if name.is_empty() {
                continue;
            }
            if let Some(grp) = self.groups.get_mut(&g_idx) {
                let is_keyboard = !is_ime_name(&name);
                let short_label = ime_short_label(&name);
                grp.items.push(Fcitx5InputMethod {
                    name,
                    layout,
                    short_label,
                    is_keyboard,
                });
            }
        }

        let group_order: Vec<String> = self.order.into_values().collect();
        let mut groups: Vec<Fcitx5Group> = self.groups.into_values().collect();
        if !group_order.is_empty() {
            groups.sort_by_key(|g| {
                group_order
                    .iter()
                    .position(|name| name == &g.name)
                    .unwrap_or(usize::MAX)
            });
        }

        Fcitx5Profile {
            groups,
            group_order,
        }
    }
}

/// Resolves the default Fcitx5 profile file path (`$XDG_CONFIG_HOME/fcitx5/profile` or
/// `~/.config/fcitx5/profile`).
#[must_use]
pub fn default_profile_path() -> PathBuf {
    if let Ok(xdg_cfg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg_cfg.trim().is_empty()
    {
        return PathBuf::from(xdg_cfg).join("fcitx5/profile");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home).join(".config/fcitx5/profile");
    }
    std::env::temp_dir().join("kylver-fcitx5-profile")
}

fn snapshot_from_profile(
    profile: Fcitx5Profile,
    active_im_override: Option<String>,
    dbus_available: bool,
) -> Fcitx5Snapshot {
    let input_methods: Vec<Fcitx5InputMethod> = profile
        .groups
        .first()
        .map(|g| g.items.clone())
        .unwrap_or_default();

    let active_im = active_im_override
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            profile
                .groups
                .first()
                .map(|g| g.default_im.clone())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| input_methods.first().map(|m| m.name.clone()))
        .unwrap_or_default();

    let short_label = ime_short_label(&active_im);
    let is_ime_active = is_ime_name(&active_im);
    let available = dbus_available || !input_methods.is_empty();

    Fcitx5Snapshot {
        available,
        active_im,
        short_label,
        is_ime_active,
        groups: profile.groups,
        input_methods,
    }
}

struct Fcitx5ServiceInner {
    profile_path: Option<PathBuf>,
    snapshot: RwLock<Fcitx5Snapshot>,
    last_ime: Mutex<Option<String>>,
    subscribers: Mutex<Vec<Fcitx5Subscriber>>,
    connection: Mutex<Option<Connection>>,
    watcher: Mutex<Option<WatchGuard>>,
}

/// Reactive Fcitx5 profile & `org.fcitx.Fcitx5` D-Bus service.
#[derive(Clone)]
pub struct Fcitx5Service {
    inner: Arc<Fcitx5ServiceInner>,
}

impl Fcitx5Service {
    /// Creates a [`Fcitx5Service`] pinned to an explicit profile path (offline-safe).
    #[must_use]
    pub fn with_profile_path(profile_path: PathBuf) -> Self {
        let profile = fs::read_to_string(&profile_path)
            .map(|raw| parse_fcitx5_profile(&raw))
            .unwrap_or_default();
        let initial = snapshot_from_profile(profile, None, false);
        let initial_ime = initial.is_ime_active.then(|| initial.active_im.clone());
        Self {
            inner: Arc::new(Fcitx5ServiceInner {
                profile_path: Some(profile_path),
                snapshot: RwLock::new(initial),
                last_ime: Mutex::new(initial_ime),
                subscribers: Mutex::new(Vec::new()),
                connection: Mutex::new(None),
                watcher: Mutex::new(None),
            }),
        }
    }

    /// Creates an isolated offline [`Fcitx5Service`] that never reads host Fcitx5 config or D-Bus.
    #[must_use]
    pub fn offline() -> Self {
        Self {
            inner: Arc::new(Fcitx5ServiceInner {
                profile_path: None,
                snapshot: RwLock::new(Fcitx5Snapshot::default()),
                last_ime: Mutex::new(None),
                subscribers: Mutex::new(Vec::new()),
                connection: Mutex::new(None),
                watcher: Mutex::new(None),
            }),
        }
    }

    /// Creates a live-configured [`Fcitx5Service`] pointing at `~/.config/fcitx5/profile`
    /// (offline until [`Self::start`] is called).
    #[must_use]
    pub fn live() -> Self {
        Self::with_profile_path(default_profile_path())
    }

    /// Registers a subscriber notified whenever the [`Fcitx5Snapshot`] changes due to profile
    /// reloads, local/offline state transitions, or live D-Bus updates.
    pub fn subscribe(&self, callback: impl Fn(&Fcitx5Snapshot) + Send + Sync + 'static) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::new(callback));
    }

    /// Returns the configured Fcitx5 profile path, if any.
    #[must_use]
    pub fn profile_path(&self) -> Option<&Path> {
        self.inner.profile_path.as_deref()
    }

    /// Returns a cloned copy of the latest [`Fcitx5Snapshot`].
    #[must_use]
    pub fn snapshot(&self) -> Fcitx5Snapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replaces the in-memory [`Fcitx5Snapshot`] directly (useful for headless tests and harness
    /// fixtures) and notifies registered subscribers.
    pub fn set_snapshot(&self, snapshot: Fcitx5Snapshot) {
        if snapshot.is_ime_active {
            *self
                .inner
                .last_ime
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(snapshot.active_im.clone());
        }
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot.clone();
        self.notify_subscribers(&snapshot);
    }

    /// Reloads `~/.config/fcitx5/profile` from disk, returning `Some(snapshot)` if state changed.
    pub fn reload_profile(&self) -> Option<Fcitx5Snapshot> {
        let path = self.inner.profile_path.as_deref()?;
        let profile = fs::read_to_string(path)
            .map(|raw| parse_fcitx5_profile(&raw))
            .unwrap_or_default();
        let updated = {
            let mut guard = self
                .inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev_active = (!guard.active_im.is_empty()).then(|| guard.active_im.clone());
            let next = snapshot_from_profile(profile, prev_active, guard.available);
            if *guard != next {
                *guard = next.clone();
                Some(next)
            } else {
                None
            }
        };
        if let Some(ref snap) = updated {
            if snap.is_ime_active {
                *self
                    .inner
                    .last_ime
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(snap.active_im.clone());
            }
            self.notify_subscribers(snap);
        }
        updated
    }

    /// Queries the current input method over `org.fcitx.Fcitx5` D-Bus (or returns the cached value
    /// offline).
    pub async fn current_input_method(&self) -> String {
        self.query_current_im()
            .await
            .unwrap_or_else(|| self.snapshot().active_im)
    }

    async fn query_current_im(&self) -> Option<String> {
        let conn = self.connection()?;
        let proxy = build_fcitx5_proxy(&conn).await?;
        let im = read_active_im(&proxy).await?;
        self.apply_active_im(im.clone(), true);
        Some(im)
    }

    fn connection(&self) -> Option<Connection> {
        self.inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Invokes `org.fcitx.Fcitx.Controller1.Toggle`, falling back to deterministic offline IME
    /// toggling (switching between the active/remembered IME and primary keyboard layout, or
    /// cycling when only keyboard layouts are configured).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if neither D-Bus nor profile input methods are available.
    pub async fn toggle(&self) -> Result<Fcitx5Snapshot, ServiceError> {
        if let Some(snapshot) = self.toggle_remote().await {
            return Ok(snapshot);
        }
        self.toggle_local()
    }

    async fn toggle_remote(&self) -> Option<Fcitx5Snapshot> {
        let conn = self.connection()?;
        let proxy = build_fcitx5_proxy(&conn).await?;
        proxy.call_method("Toggle", &()).await.ok()?;
        let _ = self.current_input_method().await;
        Some(self.snapshot())
    }

    /// Invokes `NextInputMethod` (falling back to `SetCurrentIM` on the next profile entry or
    /// `Toggle` when D-Bus controller doesn't expose `NextInputMethod`).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if cycling fails and no profile input methods exist.
    pub async fn next_input_method(&self) -> Result<Fcitx5Snapshot, ServiceError> {
        if let Some(conn) = self.connection()
            && let Some(proxy) = build_fcitx5_proxy(&conn).await
        {
            if proxy.call_method("NextInputMethod", &()).await.is_ok() {
                let _ = self.current_input_method().await;
                return Ok(self.snapshot());
            }
            if let Some(next_im) = self.next_im_name()
                && proxy
                    .call_method("SetCurrentIM", &(next_im.as_str(),))
                    .await
                    .is_ok()
            {
                self.apply_active_im(next_im, true);
                return Ok(self.snapshot());
            }
            if proxy.call_method("Toggle", &()).await.is_ok() {
                let _ = self.current_input_method().await;
                return Ok(self.snapshot());
            }
        }
        self.cycle_local()
    }

    /// Sets the active input method explicitly via `SetCurrentIM` (or locally against the loaded
    /// profile when offline).
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if `im_name` is empty or (when offline) not present
    /// in the configured profile, or [`ServiceError::Dbus`] if the live D-Bus call fails.
    pub async fn set_current_im(&self, im_name: &str) -> Result<Fcitx5Snapshot, ServiceError> {
        let trimmed = im_name.trim();
        if trimmed.is_empty() {
            return Err(ServiceError::InvalidArgs(
                "input method name must not be empty".to_owned(),
            ));
        }
        if let Some(conn) = self.connection()
            && let Some(proxy) = build_fcitx5_proxy(&conn).await
        {
            proxy
                .call_method("SetCurrentIM", &(trimmed,))
                .await
                .map_err(|e| ServiceError::Dbus(e.to_string()))?;
            self.apply_active_im(trimmed.to_owned(), true);
            return Ok(self.snapshot());
        }

        let snap = self.snapshot();
        let known = snap.input_methods.iter().any(|m| m.name == trimmed)
            || snap
                .groups
                .iter()
                .any(|g| g.items.iter().any(|m| m.name == trimmed));
        if !known {
            return Err(ServiceError::InvalidArgs(format!(
                "unknown Fcitx5 input method `{trimmed}`"
            )));
        }
        self.apply_active_im(trimmed.to_owned(), snap.available);
        Ok(self.snapshot())
    }

    /// Stops the profile filesystem watcher and clears any cached session D-Bus connection.
    pub fn stop(&self) {
        self.inner
            .watcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        self.disconnect();
    }

    /// Starts the Fcitx5 profile `inotify` watcher and (optionally) reactive session D-Bus signal
    /// listeners (`PropertiesChanged` on `/controller`, `org.fcitx.Fcitx.Controller1` signals, and
    /// `NameOwnerChanged` for `org.fcitx.Fcitx5`) with automatic 2-second polling fallback.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        connect_dbus: bool,
        on_change: impl Fn(Fcitx5Snapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let on_change = Arc::new(on_change);

        self.watch_profile(rt, &running, &on_change);
        rt.spawn(async move {
            if connect_dbus && running.load(Ordering::Acquire) {
                service.listen(running, on_change).await;
            }
        })
    }

    fn watch_profile(
        &self,
        rt: &tokio::runtime::Handle,
        running: &Arc<AtomicBool>,
        on_change: &Arc<impl Fn(Fcitx5Snapshot) + Send + Sync + 'static>,
    ) {
        if let Some(profile_path) = self.inner.profile_path.clone() {
            let targets = vec![WatchTarget::file(profile_path)];
            let svc_watch = self.clone();
            let cb_watch = Arc::clone(on_change);
            if let Ok(guard) = fs_watch::spawn_debounced_watcher(
                rt,
                targets,
                fs_watch::DEFAULT_DEBOUNCE,
                Arc::clone(running),
                move || {
                    if let Some(snap) = svc_watch.reload_profile() {
                        cb_watch(snap);
                    }
                },
            ) {
                *self
                    .inner
                    .watcher
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(guard);
            }
        }
    }

    async fn connect(&self) -> Option<Connection> {
        let conn = match Connection::session().await {
            Ok(c) => c,
            Err(err) => {
                tracing::debug!(error = %err, "session D-Bus unavailable; fcitx5 using profile only");
                return None;
            }
        };
        *self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(conn.clone());

        Some(conn)
    }

    fn disconnect(&self) {
        self.inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }

    async fn listen(
        &self,
        running: Arc<AtomicBool>,
        on_change: Arc<impl Fn(Fcitx5Snapshot) + Send + Sync + 'static>,
    ) {
        let Some(conn) = self.connect().await else {
            return;
        };
        let Some(mut monitor) = Fcitx5Monitor::connect(&conn).await else {
            self.disconnect();
            return;
        };
        if monitor.fcitx5_owner.is_some() {
            refresh_fcitx5_from_dbus(self, &monitor.proxy, &on_change).await;
        }

        while running.load(Ordering::Acquire) {
            let poll_delay = monitor.poll_interval();
            tokio::select! {
                signal = next_signal(&mut monitor.owner_stream) => {
                    if let Some(signal) = signal {
                        monitor.handle_owner_change(self, signal, &on_change).await;
                    } else {
                        monitor.owner_stream = None;
                    }
                }
                message = next_signal(&mut monitor.sni_stream) => {
                    match message {
                        Some(Ok(msg)) if is_sni_refresh_signal(&msg) => {
                            refresh_fcitx5_from_dbus(self, &monitor.proxy, &on_change).await;
                        }
                        Some(Ok(_) | Err(_)) => {}
                        None => monitor.sni_stream = None,
                    }
                }
                message = next_signal(&mut monitor.props_stream) => {
                    match message {
                        Some(Ok(_)) if monitor.fcitx5_owner.is_some() => {
                            refresh_fcitx5_from_dbus(self, &monitor.proxy, &on_change).await;
                        }
                        Some(Ok(_) | Err(_)) => {}
                        None => monitor.props_stream = None,
                    }
                }
                message = next_signal(&mut monitor.controller_stream) => {
                    match message {
                        Some(Ok(_)) if monitor.fcitx5_owner.is_some() => {
                            refresh_fcitx5_from_dbus(self, &monitor.proxy, &on_change).await;
                        }
                        Some(Ok(_) | Err(_)) => {}
                        None => monitor.controller_stream = None,
                    }
                }
                () = next_poll_tick(poll_delay) => {
                    if monitor.fcitx5_owner.is_some() {
                        refresh_fcitx5_from_dbus(self, &monitor.proxy, &on_change).await;
                    }
                }
            }
        }
        self.disconnect();
    }

    fn next_im_name(&self) -> Option<String> {
        let snap = self.snapshot();
        if snap.input_methods.is_empty() {
            return None;
        }
        let idx = snap
            .input_methods
            .iter()
            .position(|m| m.name == snap.active_im)
            .map_or(0, |i| (i + 1) % snap.input_methods.len());
        Some(snap.input_methods[idx].name.clone())
    }

    fn toggle_local(&self) -> Result<Fcitx5Snapshot, ServiceError> {
        let snap = self.snapshot();
        if snap.input_methods.is_empty() {
            return Err(ServiceError::Dbus(
                "no Fcitx5 input methods configured".to_owned(),
            ));
        }

        let target = if snap.is_ime_active {
            *self
                .inner
                .last_ime
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(snap.active_im.clone());
            snap.input_methods
                .iter()
                .find(|m| m.is_keyboard)
                .map(|m| m.name.clone())
        } else {
            let remembered = self
                .inner
                .last_ime
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            remembered
                .filter(|im| is_ime_name(im) && snap.input_methods.iter().any(|m| m.name == *im))
                .or_else(|| {
                    snap.input_methods
                        .iter()
                        .find(|m| !m.is_keyboard)
                        .map(|m| m.name.clone())
                })
        };

        if let Some(next_im) = target {
            self.apply_active_im(next_im, snap.available);
            Ok(self.snapshot())
        } else {
            self.cycle_local()
        }
    }

    fn cycle_local(&self) -> Result<Fcitx5Snapshot, ServiceError> {
        let Some(next) = self.next_im_name() else {
            return Err(ServiceError::Dbus(
                "no Fcitx5 input methods configured".to_owned(),
            ));
        };
        let avail = self.snapshot().available;
        self.apply_active_im(next, avail);
        Ok(self.snapshot())
    }

    fn apply_active_im(&self, active_im: String, available: bool) -> bool {
        let updated = {
            let mut guard = self
                .inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let short_label = ime_short_label(&active_im);
            let is_ime_active = is_ime_name(&active_im);
            let changed = guard.active_im != active_im
                || guard.short_label != short_label
                || guard.is_ime_active != is_ime_active
                || guard.available != available;
            if changed {
                guard.available = available;
                guard.active_im = active_im;
                guard.short_label = short_label;
                guard.is_ime_active = is_ime_active;
                Some(guard.clone())
            } else {
                None
            }
        };
        if let Some(snap) = updated {
            if snap.is_ime_active {
                *self
                    .inner
                    .last_ime
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(snap.active_im.clone());
            }
            self.notify_subscribers(&snap);
            true
        } else {
            false
        }
    }

    fn notify_subscribers(&self, snap: &Fcitx5Snapshot) {
        let subs: Vec<Fcitx5Subscriber> = self
            .inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for cb in subs {
            cb(snap);
        }
    }
}

struct Fcitx5Monitor<'a> {
    conn: &'a Connection,
    proxy: Proxy<'a>,
    owner_stream: Option<NameOwnerChangedStream>,
    props_stream: Option<MessageStream>,
    controller_stream: Option<MessageStream>,
    sni_stream: Option<MessageStream>,
    fcitx5_owner: Option<String>,
}

impl<'a> Fcitx5Monitor<'a> {
    async fn connect(conn: &'a Connection) -> Option<Self> {
        let proxy = build_fcitx5_proxy(conn).await?;
        let dbus_proxy = DBusProxy::builder(conn)
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .ok();
        let owner_stream = match dbus_proxy.as_ref() {
            Some(dbus) => dbus
                .receive_name_owner_changed_with_args(&[(0, FCITX5_BUS_NAME)])
                .await
                .ok(),
            None => None,
        };
        let props = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.freedesktop.DBus.Properties")
            .and_then(|b| b.member("PropertiesChanged"))
            .and_then(|b| b.path(FCITX5_CONTROLLER_PATH));
        let props_stream = signal_stream(conn, props.ok().map(|b| b.build())).await;
        let controller = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(FCITX5_CONTROLLER_INTERFACE);
        let controller_stream = signal_stream(conn, controller.ok().map(|b| b.build())).await;
        let mut monitor = Self {
            conn,
            proxy,
            owner_stream,
            props_stream,
            controller_stream,
            sni_stream: None,
            fcitx5_owner: None,
        };
        if let Some(dbus) = dbus_proxy.as_ref()
            && let Some(owner) = get_fcitx5_owner(dbus).await
        {
            monitor.attach_sni(owner).await;
        }
        Some(monitor)
    }

    fn poll_interval(&self) -> Option<Duration> {
        fcitx5_poll_interval(
            self.fcitx5_owner.is_some(),
            self.owner_stream.is_some(),
            self.sni_stream.is_some(),
        )
    }

    async fn handle_owner_change(
        &mut self,
        service: &Fcitx5Service,
        signal: zbus::fdo::NameOwnerChanged,
        on_change: &Arc<impl Fn(Fcitx5Snapshot) + Send + Sync + 'static>,
    ) {
        let Ok(args) = signal.args() else { return };
        if args.name().as_str() != FCITX5_BUS_NAME {
            return;
        }
        let next_owner = args
            .new_owner()
            .as_ref()
            .filter(|owner| !owner.is_empty())
            .map(ToString::to_string);
        match next_owner {
            None => {
                self.sni_stream = None;
                self.fcitx5_owner = None;
                apply_fcitx5_offline(service, on_change);
            }
            Some(owner) => {
                self.attach_sni(owner).await;
                refresh_fcitx5_from_dbus(service, &self.proxy, on_change).await;
            }
        }
    }

    async fn attach_sni(&mut self, owner: String) {
        self.sni_stream = None;
        self.sni_stream = open_sni_stream(self.conn, &owner).await;
        self.fcitx5_owner = Some(owner);
    }
}

fn apply_fcitx5_offline(
    service: &Fcitx5Service,
    on_change: &Arc<impl Fn(Fcitx5Snapshot) + Send + Sync + 'static>,
) {
    let cur = service.snapshot();
    let profile_available = !cur.input_methods.is_empty();
    let fallback_im = if profile_available {
        cur.active_im
    } else {
        String::new()
    };
    if service.apply_active_im(fallback_im, profile_available) {
        on_change(service.snapshot());
    }
}

async fn signal_stream(
    conn: &Connection,
    rule: Option<MatchRule<'static>>,
) -> Option<MessageStream> {
    MessageStream::for_match_rule(rule?, conn, Some(32))
        .await
        .ok()
}

const FCITX5_DEGRADED_POLL_INTERVAL: Duration = Duration::from_secs(2);
const FCITX5_SNI_PROBE_TIMEOUT: Duration = Duration::from_millis(250);

// Upstream fcitx5 emits no Controller1/PropertiesChanged signal on hotkey IM switches,
// so keep polling while running unless /StatusNotifierItem events are verified active.
fn fcitx5_poll_interval(
    fcitx5_running: bool,
    owner_stream_active: bool,
    sni_active: bool,
) -> Option<Duration> {
    if !fcitx5_running || (owner_stream_active && sni_active) {
        None
    } else {
        Some(FCITX5_DEGRADED_POLL_INTERVAL)
    }
}

fn build_sni_match_rule(owner: &str) -> Option<MatchRule<'static>> {
    let sender = OwnedBusName::try_from(owner.to_owned()).ok()?;
    MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(sender)
        .ok()?
        .path(SNI_DEFAULT_PATH)
        .ok()?
        .interface(SNI_INTERFACE)
        .ok()
        .map(|b| b.build())
}

fn is_sni_refresh_signal(msg: &zbus::Message) -> bool {
    matches!(
        msg.header().member().map(|m| m.as_str()),
        Some("NewIcon" | "NewToolTip")
    )
}

async fn get_fcitx5_owner(dbus: &DBusProxy<'_>) -> Option<String> {
    let name = BusName::try_from(FCITX5_BUS_NAME).ok()?;
    tokio::time::timeout(FCITX5_SNI_PROBE_TIMEOUT, dbus.get_name_owner(name))
        .await
        .ok()
        .and_then(Result::ok)
        .map(|owner| owner.to_string())
}

async fn probe_sni_object(conn: &Connection, owner: &str) -> bool {
    let Ok(interface) = InterfaceName::try_from(SNI_INTERFACE) else {
        return false;
    };
    tokio::time::timeout(FCITX5_SNI_PROBE_TIMEOUT, async {
        let proxy = PropertiesProxy::builder(conn)
            .destination(owner)
            .ok()?
            .path(SNI_DEFAULT_PATH)
            .ok()?
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .ok()?;
        if proxy.get(interface.clone(), "Id").await.is_ok() {
            return Some(());
        }
        proxy.get(interface, "IconName").await.ok().map(|_| ())
    })
    .await
    .ok()
    .flatten()
    .is_some()
}

async fn open_sni_stream(conn: &Connection, owner: &str) -> Option<MessageStream> {
    let stream = signal_stream(conn, build_sni_match_rule(owner)).await?;
    if probe_sni_object(conn, owner).await {
        Some(stream)
    } else {
        None
    }
}

async fn next_poll_tick(interval: Option<Duration>) {
    match interval {
        Some(delay) => tokio::time::sleep(delay).await,
        None => std::future::pending().await,
    }
}

async fn next_signal<S: futures_util::Stream + Unpin>(stream: &mut Option<S>) -> Option<S::Item> {
    match stream {
        Some(s) => s.next().await,
        None => std::future::pending().await,
    }
}

async fn read_active_im(proxy: &Proxy<'_>) -> Option<String> {
    let reply = proxy.call_method("CurrentInputMethod", &()).await.ok()?;
    reply.body().deserialize().ok()
}

async fn refresh_fcitx5_from_dbus(
    service: &Fcitx5Service,
    proxy: &Proxy<'_>,
    on_change: &Arc<impl Fn(Fcitx5Snapshot) + Send + Sync + 'static>,
) {
    if let Some(im) = read_active_im(proxy).await
        && service.apply_active_im(im, true)
    {
        on_change(service.snapshot());
    }
}

async fn build_fcitx5_proxy(conn: &Connection) -> Option<Proxy<'_>> {
    zbus::proxy::Builder::new(conn)
        .destination(FCITX5_BUS_NAME)
        .ok()?
        .path(FCITX5_CONTROLLER_PATH)
        .ok()?
        .interface(FCITX5_CONTROLLER_INTERFACE)
        .ok()?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ServiceHub, ServicePaths};

    const SAMPLE_PROFILE: &str = r#"
[Groups/0]
Name=Default
Default Layout=us
DefaultIM=mozc

[Groups/0/Items/0]
Name=keyboard-us
Layout=

[Groups/0/Items/1]
Name=mozc
Layout=

[Groups/0/Items/2]
Name=hangul
Layout=

[GroupOrder]
0=Default
"#;

    #[test]
    fn maps_ime_short_glyphs_and_keyboard_codes() {
        assert_eq!(ime_short_label("mozc"), "あ");
        assert_eq!(ime_short_label("hangul"), "한");
        assert_eq!(ime_short_label("pinyin"), "拼");
        assert_eq!(ime_short_label("chewing"), "注");
        assert_eq!(ime_short_label("cangjie5"), "倉");
        assert_eq!(ime_short_label("keyboard-us"), "US");
        assert_eq!(ime_short_label("keyboard-de-nodeadkeys"), "DE");
        assert!(is_ime_name("mozc"));
        assert!(!is_ime_name("keyboard-us"));
    }

    #[test]
    fn parses_fcitx5_profile_and_cycles_input_methods() {
        let parsed = parse_fcitx5_profile(SAMPLE_PROFILE);
        assert_eq!(parsed.groups.len(), 1);
        assert_eq!(parsed.groups[0].name, "Default");
        assert_eq!(parsed.groups[0].default_im, "mozc");
        assert_eq!(parsed.groups[0].items.len(), 3);
        assert_eq!(parsed.groups[0].items[0].short_label, "US");
        assert_eq!(parsed.groups[0].items[1].short_label, "あ");
        assert_eq!(parsed.groups[0].items[2].short_label, "한");

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("profile");
        fs::write(&path, SAMPLE_PROFILE).expect("write profile");

        let svc = Fcitx5Service::with_profile_path(path);
        let snap = svc.snapshot();
        assert!(snap.available);
        assert_eq!(snap.active_im, "mozc");
        assert_eq!(snap.short_label, "あ");
        assert!(snap.is_ime_active);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let next = rt.block_on(svc.next_input_method()).expect("cycle 1");
        assert_eq!(next.active_im, "hangul");
        assert_eq!(next.short_label, "한");

        let next2 = rt.block_on(svc.next_input_method()).expect("cycle 2");
        assert_eq!(next2.active_im, "keyboard-us");
        assert_eq!(next2.short_label, "US");
        assert!(!next2.is_ime_active);
    }

    #[test]
    fn offline_toggle_and_set_current_im_validate_and_bump_slice_revisions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let profile_dir = dir.path().join("config/fcitx5");
        fs::create_dir_all(&profile_dir).expect("create fcitx5 dir");
        fs::write(profile_dir.join("profile"), SAMPLE_PROFILE).expect("write profile");

        let hub = ServiceHub::with_paths(ServicePaths::in_dir(dir.path()));
        let rt = hub.runtime_handle();

        let rev0 = hub.snapshot().slices.fcitx5;
        assert_eq!(hub.snapshot().fcitx5.active_im, "mozc");
        assert!(hub.snapshot().fcitx5.is_ime_active);

        // Toggle off active IME -> switches to primary keyboard layout and bumps Fcitx5 slice.
        let toggled_off = rt.block_on(hub.fcitx5().toggle()).expect("toggle off");
        assert_eq!(toggled_off.active_im, "keyboard-us");
        assert_eq!(toggled_off.short_label, "US");
        assert!(!toggled_off.is_ime_active);
        let rev1 = hub.snapshot().slices.fcitx5;
        assert_eq!(rev1, rev0 + 1);
        assert_eq!(hub.snapshot().fcitx5.active_im, "keyboard-us");

        // Toggle back on -> restores remembered IME ("mozc") and bumps Fcitx5 slice.
        let toggled_on = rt.block_on(hub.fcitx5().toggle()).expect("toggle on");
        assert_eq!(toggled_on.active_im, "mozc");
        assert_eq!(toggled_on.short_label, "あ");
        assert!(toggled_on.is_ime_active);
        let rev2 = hub.snapshot().slices.fcitx5;
        assert_eq!(rev2, rev1 + 1);

        // set_current_im validates empty, whitespace-only, and unknown IM names without bumping.
        for invalid in ["", "   ", "nonexistent-im"] {
            let err = rt
                .block_on(hub.fcitx5().set_current_im(invalid))
                .expect_err("invalid IM must be rejected");
            assert!(
                matches!(err, ServiceError::InvalidArgs(_)),
                "expected InvalidArgs for `{invalid}`, got {err:?}"
            );
        }
        assert_eq!(hub.snapshot().slices.fcitx5, rev2);
        assert_eq!(hub.snapshot().fcitx5.active_im, "mozc");

        // set_current_im to already-active IM is a strict no-op (no slice revision bump).
        let noop = rt
            .block_on(hub.fcitx5().set_current_im("mozc"))
            .expect("noop set_current_im");
        assert_eq!(noop.active_im, "mozc");
        assert_eq!(hub.snapshot().slices.fcitx5, rev2);

        // set_current_im to another configured IM updates state, remembers last IME, and bumps.
        let hangul = rt
            .block_on(hub.fcitx5().set_current_im("hangul"))
            .expect("set hangul");
        assert_eq!(hangul.active_im, "hangul");
        assert_eq!(hangul.short_label, "한");
        assert!(hangul.is_ime_active);
        let rev3 = hub.snapshot().slices.fcitx5;
        assert_eq!(rev3, rev2 + 1);

        // Subsequent toggle remembers "hangul" across off -> on transitions.
        let off2 = rt.block_on(hub.fcitx5().toggle()).expect("toggle off 2");
        assert_eq!(off2.active_im, "keyboard-us");
        let on2 = rt.block_on(hub.fcitx5().toggle()).expect("toggle on 2");
        assert_eq!(on2.active_im, "hangul");
        assert_eq!(hub.snapshot().slices.fcitx5, rev3 + 2);

        hub.stop();
    }

    #[test]
    fn offline_service_without_profile_rejects_mutations_with_zero_dbus_io() {
        let svc = Fcitx5Service::offline();
        assert!(!svc.snapshot().available);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");

        assert!(rt.block_on(svc.toggle()).is_err());
        assert!(rt.block_on(svc.next_input_method()).is_err());
        assert!(matches!(
            rt.block_on(svc.set_current_im("")),
            Err(ServiceError::InvalidArgs(_))
        ));
        assert!(matches!(
            rt.block_on(svc.set_current_im("mozc")),
            Err(ServiceError::InvalidArgs(_))
        ));
        assert!(!svc.snapshot().available);
    }

    #[test]
    fn poll_interval_suppresses_polling_when_absent_or_sni_active() {
        assert_eq!(fcitx5_poll_interval(false, false, false), None);
        assert_eq!(fcitx5_poll_interval(false, true, false), None);
        assert_eq!(fcitx5_poll_interval(false, true, true), None);
        assert_eq!(fcitx5_poll_interval(false, false, true), None);
        assert_eq!(fcitx5_poll_interval(true, true, true), None);
        assert_eq!(
            fcitx5_poll_interval(true, true, false),
            Some(FCITX5_DEGRADED_POLL_INTERVAL)
        );
        assert_eq!(
            fcitx5_poll_interval(true, false, true),
            Some(FCITX5_DEGRADED_POLL_INTERVAL)
        );
        assert_eq!(
            fcitx5_poll_interval(true, false, false),
            Some(FCITX5_DEGRADED_POLL_INTERVAL)
        );
    }

    #[test]
    fn build_sni_match_rule_scopes_to_owner_path_and_interface() {
        let rule = build_sni_match_rule(":1.42").expect("valid unique bus name rule");
        assert_eq!(rule.msg_type(), Some(zbus::message::Type::Signal));
        assert_eq!(rule.sender().map(|sender| sender.as_str()), Some(":1.42"));
        assert!(matches!(
            rule.path_spec(),
            Some(zbus::match_rule::PathSpec::Path(path)) if path.as_str() == SNI_DEFAULT_PATH
        ));
        assert_eq!(
            rule.interface().map(|iface| iface.as_str()),
            Some(SNI_INTERFACE)
        );
        assert!(build_sni_match_rule("not a valid bus name").is_none());
    }
}
