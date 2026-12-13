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
use zbus::fdo::DBusProxy;
use zbus::proxy::CacheProperties;
use zbus::{Connection, MatchRule, MessageStream, Proxy};

use crate::ServiceError;
use crate::fs_watch::{self, WatchGuard, WatchTarget};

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
    let mut group_map: BTreeMap<usize, Fcitx5Group> = BTreeMap::new();
    let mut group_items: BTreeMap<(usize, usize), (String, String)> = BTreeMap::new();
    let mut order_map: BTreeMap<usize, String> = BTreeMap::new();

    #[derive(Clone, Copy)]
    enum Section {
        None,
        Group(usize),
        GroupItem(usize, usize),
        GroupOrder,
    }

    let mut current = Section::None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some(header) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let header = header.trim();
            if header == "GroupOrder" {
                current = Section::GroupOrder;
            } else if let Some(rest) = header.strip_prefix("Groups/") {
                let parts: Vec<&str> = rest.split('/').collect();
                if parts.len() == 1
                    && let Ok(g_idx) = parts[0].parse::<usize>()
                {
                    group_map.entry(g_idx).or_default();
                    current = Section::Group(g_idx);
                } else if parts.len() == 3
                    && parts[1] == "Items"
                    && let (Ok(g_idx), Ok(i_idx)) =
                        (parts[0].parse::<usize>(), parts[2].parse::<usize>())
                {
                    group_map.entry(g_idx).or_default();
                    group_items.entry((g_idx, i_idx)).or_default();
                    current = Section::GroupItem(g_idx, i_idx);
                } else {
                    current = Section::None;
                }
            } else {
                current = Section::None;
            }
            continue;
        }

        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();

        match current {
            Section::None => {}
            Section::Group(g_idx) => {
                let grp = group_map.entry(g_idx).or_default();
                match key {
                    "Name" => grp.name = value.to_owned(),
                    "Default Layout" => grp.default_layout = value.to_owned(),
                    "DefaultIM" => grp.default_im = value.to_owned(),
                    _ => {}
                }
            }
            Section::GroupItem(g_idx, i_idx) => {
                let item = group_items.entry((g_idx, i_idx)).or_default();
                match key {
                    "Name" => item.0 = value.to_owned(),
                    "Layout" => item.1 = value.to_owned(),
                    _ => {}
                }
            }
            Section::GroupOrder => {
                if let Ok(ord_idx) = key.parse::<usize>() {
                    order_map.insert(ord_idx, value.to_owned());
                }
            }
        }
    }

    for ((g_idx, _i_idx), (name, layout)) in group_items {
        if name.is_empty() {
            continue;
        }
        if let Some(grp) = group_map.get_mut(&g_idx) {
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

    let group_order: Vec<String> = order_map.into_values().collect();
    let mut groups: Vec<Fcitx5Group> = group_map.into_values().collect();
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
        let conn_opt = self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(conn) = conn_opt
            && let Some(proxy) = build_fcitx5_proxy(&conn).await
            && let Ok(reply) = proxy.call_method("CurrentInputMethod", &()).await
            && let Ok(im) = reply.body().deserialize::<String>()
        {
            self.apply_active_im(im.clone(), true);
            return im;
        }
        self.snapshot().active_im
    }

    /// Invokes `org.fcitx.Fcitx.Controller1.Toggle`, falling back to deterministic offline IME
    /// toggling (switching between the active/remembered IME and primary keyboard layout, or
    /// cycling when only keyboard layouts are configured).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if neither D-Bus nor profile input methods are available.
    pub async fn toggle(&self) -> Result<Fcitx5Snapshot, ServiceError> {
        let conn_opt = self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(conn) = conn_opt
            && let Some(proxy) = build_fcitx5_proxy(&conn).await
            && proxy.call_method("Toggle", &()).await.is_ok()
        {
            let _ = self.current_input_method().await;
            return Ok(self.snapshot());
        }
        self.toggle_local()
    }

    /// Invokes `NextInputMethod` (falling back to `SetCurrentIM` on the next profile entry or
    /// `Toggle` when D-Bus controller doesn't expose `NextInputMethod`).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if cycling fails and no profile input methods exist.
    pub async fn next_input_method(&self) -> Result<Fcitx5Snapshot, ServiceError> {
        let conn_opt = self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(conn) = conn_opt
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
        let conn_opt = self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(conn) = conn_opt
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
        self.inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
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

        if let Some(profile_path) = self.inner.profile_path.clone() {
            let targets = vec![WatchTarget::file(profile_path)];
            let svc_watch = self.clone();
            let cb_watch = Arc::clone(&on_change);
            if let Ok(guard) = fs_watch::spawn_debounced_watcher(
                rt,
                targets,
                fs_watch::DEFAULT_DEBOUNCE,
                Arc::clone(&running),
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

        rt.spawn(async move {
            if !connect_dbus || !running.load(Ordering::Acquire) {
                return;
            }
            let conn = match Connection::session().await {
                Ok(c) => c,
                Err(err) => {
                    tracing::debug!(error = %err, "session D-Bus unavailable; fcitx5 using profile only");
                    return;
                }
            };
            *service
                .inner
                .connection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(conn.clone());

            let Some(proxy) = build_fcitx5_proxy(&conn).await else {
                service
                    .inner
                    .connection
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                return;
            };

            let mut owner_stream = match DBusProxy::new(&conn).await {
                Ok(dbus) => dbus.receive_name_owner_changed().await.ok(),
                Err(_) => None,
            };
            let mut props_stream = match MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface("org.freedesktop.DBus.Properties")
                .and_then(|b| b.member("PropertiesChanged"))
                .and_then(|b| b.path(FCITX5_CONTROLLER_PATH))
            {
                Ok(builder) => MessageStream::for_match_rule(builder.build(), &conn, Some(32))
                    .await
                    .ok(),
                Err(_) => None,
            };
            let mut controller_stream = match MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(FCITX5_CONTROLLER_INTERFACE)
            {
                Ok(builder) => MessageStream::for_match_rule(builder.build(), &conn, Some(32))
                    .await
                    .ok(),
                Err(_) => None,
            };

            refresh_fcitx5_from_dbus(&service, &proxy, &on_change).await;

            let mut poll_interval = tokio::time::interval(Duration::from_secs(2));
            poll_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // Consume the immediate first tick because we just refreshed above.
            poll_interval.tick().await;

            while running.load(Ordering::Acquire) {
                tokio::select! {
                    sig_opt = async {
                        match owner_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(sig) => {
                                if let Ok(args) = sig.args()
                                    && args.name().as_str() == FCITX5_BUS_NAME
                                {
                                    let gone = args
                                        .new_owner()
                                        .as_ref()
                                        .is_none_or(|owner| owner.is_empty());
                                    if gone {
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
                                    } else {
                                        refresh_fcitx5_from_dbus(&service, &proxy, &on_change).await;
                                    }
                                }
                            }
                            None => {
                                owner_stream = None;
                            }
                        }
                    }
                    msg_opt = async {
                        match props_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match msg_opt {
                            Some(Ok(_)) => {
                                refresh_fcitx5_from_dbus(&service, &proxy, &on_change).await;
                            }
                            Some(Err(_)) => {}
                            None => {
                                props_stream = None;
                            }
                        }
                    }
                    msg_opt = async {
                        match controller_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match msg_opt {
                            Some(Ok(_)) => {
                                refresh_fcitx5_from_dbus(&service, &proxy, &on_change).await;
                            }
                            Some(Err(_)) => {}
                            None => {
                                controller_stream = None;
                            }
                        }
                    }
                    _ = poll_interval.tick() => {
                        refresh_fcitx5_from_dbus(&service, &proxy, &on_change).await;
                    }
                }
            }
            service
                .inner
                .connection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
        })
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
            if guard.active_im != active_im
                || guard.short_label != short_label
                || guard.is_ime_active != is_ime_active
                || guard.available != available
            {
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

async fn refresh_fcitx5_from_dbus(
    service: &Fcitx5Service,
    proxy: &Proxy<'_>,
    on_change: &Arc<impl Fn(Fcitx5Snapshot) + Send + Sync + 'static>,
) {
    if let Ok(reply) = proxy.call_method("CurrentInputMethod", &()).await
        && let Ok(im) = reply.body().deserialize::<String>()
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
}
