// SPDX-License-Identifier: MIT

use super::*;

/// Session D-Bus `org.freedesktop.ScreenSaver` object server interface backed by a shared
/// [`ScreenSaverInhibitRegistry`].
///
/// Exported at both `/org/freedesktop/ScreenSaver` and `/ScreenSaver` on the session bus so
/// desktop media players, browsers, and power tools can inhibit idle dimming, DPMS, lock, and
/// auto-suspend cleanly.
#[derive(Clone)]
pub struct ScreenSaverDbusInterface {
    registry: Arc<Mutex<ScreenSaverInhibitRegistry>>,
    active_flag: Arc<AtomicBool>,
    on_inhibitors_changed: Arc<dyn Fn() + Send + Sync>,
    on_user_activity: Arc<dyn Fn() + Send + Sync>,
}

impl std::fmt::Debug for ScreenSaverDbusInterface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScreenSaverDbusInterface")
            .field("active", &self.active_flag.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl ScreenSaverDbusInterface {
    /// Creates a new [`ScreenSaverDbusInterface`] backed by shared `registry` and `active_flag`
    /// state plus change/activity notification hooks.
    #[must_use]
    pub fn new(
        registry: Arc<Mutex<ScreenSaverInhibitRegistry>>,
        active_flag: Arc<AtomicBool>,
        on_inhibitors_changed: impl Fn() + Send + Sync + 'static,
        on_user_activity: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            registry,
            active_flag,
            on_inhibitors_changed: Arc::new(on_inhibitors_changed),
            on_user_activity: Arc::new(on_user_activity),
        }
    }

    /// Registers an inhibit cookie for `owner` (`app`, `reason`) and triggers the inhibitor change
    /// callback.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if the maximum number of concurrent inhibits is
    /// reached.
    pub fn inhibit_for_owner(
        &self,
        owner: &str,
        app: &str,
        reason: &str,
    ) -> Result<u32, ServiceError> {
        let cookie = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .inhibit(owner, app, reason)?;
        (self.on_inhibitors_changed)();
        Ok(cookie)
    }

    /// Releases `cookie` only if it is owned by `owner`. Returns `true` if removed.
    pub fn uninhibit_for_owner(&self, owner: &str, cookie: u32) -> bool {
        self.release_inhibitors(|registry| registry.uninhibit(owner, cookie))
    }

    /// Removes all inhibit cookies held by a disconnected D-Bus unique `owner`. Returns `true` if
    /// any cookies were purged.
    pub fn remove_owner(&self, owner: &str) -> bool {
        self.release_inhibitors(|registry| registry.remove_owner(owner))
    }

    fn release_inhibitors(
        &self,
        release: impl FnOnce(&mut ScreenSaverInhibitRegistry) -> bool,
    ) -> bool {
        let removed = {
            let mut registry = self
                .registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            release(&mut registry)
        };
        if removed {
            (self.on_inhibitors_changed)();
        }
        removed
    }

    /// Returns `true` when dimming, DPMS-off, or session lock is currently active.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active_flag.load(Ordering::Acquire)
    }

    /// Emits a simulated user activity wake signal.
    pub fn trigger_user_activity(&self) {
        (self.on_user_activity)();
    }
}

fn unique_sender(header: &zbus::message::Header<'_>) -> zbus::fdo::Result<String> {
    header
        .sender()
        .map(|s| s.as_str().to_owned())
        .ok_or_else(|| zbus::fdo::Error::InvalidArgs("missing D-Bus unique sender name".to_owned()))
}

#[zbus::interface(name = "org.freedesktop.ScreenSaver")]
impl ScreenSaverDbusInterface {
    /// Registers an idle/screensaver inhibit cookie for the calling D-Bus client.
    #[zbus(name = "Inhibit")]
    fn inhibit(
        &self,
        app: String,
        reason: String,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<u32> {
        let owner = unique_sender(&header)?;
        self.inhibit_for_owner(&owner, &app, &reason)
            .map_err(|err| zbus::fdo::Error::Failed(err.to_string()))
    }

    /// Releases an inhibit cookie previously returned by `Inhibit` (enforcing owner isolation).
    #[zbus(name = "UnInhibit")]
    fn un_inhibit(
        &self,
        cookie: u32,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let owner = unique_sender(&header)?;
        let _ = self.uninhibit_for_owner(&owner, cookie);
        Ok(())
    }

    /// Returns `true` when dimming, DPMS-off, or session lock is currently active.
    #[zbus(name = "GetActive")]
    fn get_active(&self) -> bool {
        self.is_active()
    }

    /// Simulates user activity to wake a dimmed or DPMS-off display.
    #[zbus(name = "SimulateUserActivity")]
    fn simulate_user_activity(&self) {
        self.trigger_user_activity();
    }
}

/// In-memory cookie registry backing `org.freedesktop.ScreenSaver` `Inhibit` / `UnInhibit`.
#[derive(Clone, Debug)]
pub struct ScreenSaverInhibitRegistry {
    entries: HashMap<u32, StoredInhibitor>,
    next_cookie: u32,
}

#[derive(Clone, Debug)]
struct StoredInhibitor {
    app: String,
    reason: String,
    owner: String,
}

impl Default for ScreenSaverInhibitRegistry {
    fn default() -> Self {
        Self::new(1)
    }
}

impl ScreenSaverInhibitRegistry {
    /// Creates a new registry starting cookie allocation at `initial_cookie` (clamped non-zero).
    #[must_use]
    pub fn new(initial_cookie: u32) -> Self {
        Self {
            entries: HashMap::new(),
            next_cookie: if initial_cookie == 0 {
                1
            } else {
                initial_cookie
            },
        }
    }

    /// Allocates a non-zero inhibit cookie owned by `owner`.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] when the global 256-inhibitor cap or per-owner
    /// 32-inhibitor cap is reached.
    pub fn inhibit(
        &mut self,
        owner: impl Into<String>,
        app: &str,
        reason: &str,
    ) -> Result<u32, ServiceError> {
        let owner = owner.into();
        if self.entries.len() >= MAX_SCREENSAVER_INHIBITORS {
            return Err(ServiceError::InvalidArgs(
                "too many outstanding ScreenSaver inhibits".to_owned(),
            ));
        }
        let owner_count = self
            .entries
            .values()
            .filter(|entry| entry.owner == owner)
            .count();
        if owner_count >= MAX_SCREENSAVER_INHIBITORS_PER_OWNER {
            return Err(ServiceError::InvalidArgs(
                "per-owner ScreenSaver inhibit limit reached".to_owned(),
            ));
        }
        let cookie = self.allocate_cookie();
        self.entries.insert(
            cookie,
            StoredInhibitor {
                app: truncate_utf8(app, MAX_INHIBITOR_TEXT_BYTES),
                reason: truncate_utf8(reason, MAX_INHIBITOR_TEXT_BYTES),
                owner,
            },
        );
        Ok(cookie)
    }

    /// Releases `cookie` only if it is owned by `owner`. Returns `true` if removed.
    pub fn uninhibit(&mut self, owner: &str, cookie: u32) -> bool {
        if self
            .entries
            .get(&cookie)
            .is_some_and(|entry| entry.owner == owner)
        {
            self.entries.remove(&cookie);
            true
        } else {
            false
        }
    }

    /// Releases every inhibit cookie held by a disconnected D-Bus unique `owner`.
    pub fn remove_owner(&mut self, owner: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|_, entry| entry.owner != owner);
        self.entries.len() != before
    }

    /// Clears all outstanding inhibits (e.g. when the bus name is lost).
    pub fn clear(&mut self) -> bool {
        if self.entries.is_empty() {
            false
        } else {
            self.entries.clear();
            true
        }
    }

    /// Returns the number of active inhibits.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no inhibits are active.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns a deterministically ordered list of active [`AppInhibitor`]s.
    #[must_use]
    pub fn list(&self) -> Vec<AppInhibitor> {
        let mut pairs: Vec<(u32, &StoredInhibitor)> =
            self.entries.iter().map(|(&c, v)| (c, v)).collect();
        pairs.sort_by_key(|(c, _)| *c);
        pairs
            .into_iter()
            .map(|(_, v)| AppInhibitor {
                app: v.app.clone(),
                reason: v.reason.clone(),
            })
            .collect()
    }

    fn allocate_cookie(&mut self) -> u32 {
        while self.next_cookie == 0 || self.entries.contains_key(&self.next_cookie) {
            self.next_cookie = self.next_cookie.wrapping_add(1);
            if self.next_cookie == 0 {
                self.next_cookie = 1;
            }
        }
        let cookie = self.next_cookie;
        self.next_cookie = self.next_cookie.wrapping_add(1);
        if self.next_cookie == 0 {
            self.next_cookie = 1;
        }
        cookie
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}
