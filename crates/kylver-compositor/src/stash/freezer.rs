// SPDX-License-Identifier: MIT

use std::{
    fs,
    future::Future,
    os::fd::BorrowedFd,
    pin::Pin,
    sync::Mutex,
    time::{Duration, Instant},
};
use zbus::{
    Connection, Proxy,
    proxy::CacheProperties,
    zvariant::{Fd as ZbusFd, OwnedObjectPath},
};

use super::{is_isolated_app_systemd_unit, is_pidfd_alive, parse_systemd_unit_from_cgroup};

/// D-Bus destination for `systemd --user`.
const SYSTEMD_BUS_NAME: &str = "org.freedesktop.systemd1";
/// D-Bus object path for `org.freedesktop.systemd1.Manager`.
const SYSTEMD_OBJECT_PATH: &str = "/org/freedesktop/systemd1";
/// D-Bus interface for `org.freedesktop.systemd1.Manager`.
const SYSTEMD_MANAGER_INTERFACE: &str = "org.freedesktop.systemd1.Manager";
/// Bounded RPC timeout for `systemd --user` D-Bus calls so the compositor loop never stalls.
const SYSTEMD_RPC_TIMEOUT: Duration = Duration::from_millis(1500);
/// Negative-cache backoff duration after session D-Bus connection failure so missing D-Bus
/// environments never stall the compositor loop repeatedly.
const SYSTEMD_UNAVAILABLE_BACKOFF: Duration = Duration::from_secs(30);

/// Abstract backend for resolving isolated `systemd --user` units from a `pidfd` and issuing
/// `FreezeUnit` / `ThawUnit` transitions.
///
/// Production uses [`SystemdUnitFreezer`]; hermetic tests inject a mock implementation with zero
/// host systemd/D-Bus side effects.
pub trait UnitFreezer: Send {
    /// Resolves the systemd user unit name for a live process identified by `pidfd` and `pid`.
    fn resolve_unit_for_pidfd(&self, pidfd: BorrowedFd<'_>, pid: u32) -> Option<String>;

    /// Resolves the systemd user unit name for an external activity PID (PipeWire `sec_pid`,
    /// MPRIS2 player PID, or SNI tray owner PID) to catch multi-process helper subprocesses inside
    /// the same isolated `app-*.scope`.
    fn resolve_unit_for_activity_pid(&self, pid: u32) -> Option<String> {
        if pid == 0 {
            return None;
        }
        let cgroup = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
        parse_systemd_unit_from_cgroup(&cgroup)
    }

    /// Freezes the isolated systemd user unit `unit`.
    ///
    /// # Errors
    /// Returns a human-readable error message if `FreezeUnit` fails or is unavailable.
    fn freeze_unit(&mut self, unit: &str) -> Result<(), String>;

    /// Thaws the systemd user unit `unit`.
    ///
    /// # Errors
    /// Returns a human-readable error message if `ThawUnit` fails or is unavailable.
    fn thaw_unit(&mut self, unit: &str) -> Result<(), String>;
}

/// Offline no-op [`UnitFreezer`] that never contacts D-Bus, `/proc`, or `systemd` (used in
/// headless tests).
#[derive(Debug, Default)]
pub struct NoopUnitFreezer;

impl UnitFreezer for NoopUnitFreezer {
    fn resolve_unit_for_pidfd(&self, _pidfd: BorrowedFd<'_>, _pid: u32) -> Option<String> {
        None
    }

    fn resolve_unit_for_activity_pid(&self, _pid: u32) -> Option<String> {
        None
    }

    fn freeze_unit(&mut self, _unit: &str) -> Result<(), String> {
        Err("systemd unit freezer disabled in offline/headless mode".to_owned())
    }

    fn thaw_unit(&mut self, _unit: &str) -> Result<(), String> {
        Ok(())
    }
}

struct SystemdDbusClient {
    connection: Connection,
    proxy: Proxy<'static>,
}

impl SystemdDbusClient {
    async fn connect() -> Result<Self, String> {
        let conn = tokio::time::timeout(SYSTEMD_RPC_TIMEOUT, Connection::session())
            .await
            .map_err(|_| "timed out connecting to session D-Bus".to_owned())?
            .map_err(|e| format!("session D-Bus unavailable: {e}"))?;
        let proxy = tokio::time::timeout(
            SYSTEMD_RPC_TIMEOUT,
            zbus::proxy::Builder::<Proxy<'static>>::new(&conn)
                .destination(SYSTEMD_BUS_NAME)
                .map_err(|e| format!("invalid systemd destination: {e}"))?
                .path(SYSTEMD_OBJECT_PATH)
                .map_err(|e| format!("invalid systemd path: {e}"))?
                .interface(SYSTEMD_MANAGER_INTERFACE)
                .map_err(|e| format!("invalid systemd interface: {e}"))?
                .cache_properties(CacheProperties::No)
                .build(),
        )
        .await
        .map_err(|_| "timed out building systemd Manager proxy".to_owned())?
        .map_err(|e| format!("failed to build systemd Manager proxy: {e}"))?;
        Ok(Self {
            connection: conn,
            proxy,
        })
    }
}

/// Production [`UnitFreezer`] talking to `systemd --user` (`org.freedesktop.systemd1.Manager`)
/// over the session D-Bus via a persistent `CacheProperties::No` `zbus::Proxy` with bounded RPC
/// timeouts and negative-cache backoff when D-Bus is unavailable.
pub struct SystemdUnitFreezer {
    runtime: Option<tokio::runtime::Runtime>,
    client: Mutex<Option<SystemdDbusClient>>,
    unavailable_until: Mutex<Option<Instant>>,
}

impl Default for SystemdUnitFreezer {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemdUnitFreezer {
    /// Creates a new [`SystemdUnitFreezer`] backed by a lightweight single-threaded Tokio runtime.
    #[must_use]
    pub fn new() -> Self {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok();
        Self {
            runtime,
            client: Mutex::new(None),
            unavailable_until: Mutex::new(None),
        }
    }

    fn with_manager_proxy<T>(
        &self,
        op: impl FnOnce(Proxy<'static>) -> Pin<Box<dyn Future<Output = Result<T, String>> + Send>>,
    ) -> Result<T, String> {
        // Fast-fail during negative-cache backoff if session D-Bus was recently unavailable.
        if let Some(until) = *self
            .unavailable_until
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            && Instant::now() < until
        {
            return Err("session D-Bus temporarily in unavailable backoff".to_owned());
        }

        let rt = self
            .runtime
            .as_ref()
            .ok_or_else(|| "systemd freezer tokio runtime unavailable".to_owned())?;

        let proxy = self.manager_proxy(rt)?;

        let result = rt.block_on(async {
            tokio::time::timeout(SYSTEMD_RPC_TIMEOUT, op(proxy))
                .await
                .map_err(|_| "systemd D-Bus call timed out".to_owned())?
        });

        if result.is_err() {
            let mut guard = self
                .client
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard
                .as_ref()
                .is_some_and(|c| c.connection.unique_name().is_none())
            {
                *guard = None;
                *self
                    .unavailable_until
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(Instant::now() + SYSTEMD_UNAVAILABLE_BACKOFF);
            }
        }
        result
    }

    fn manager_proxy(&self, rt: &tokio::runtime::Runtime) -> Result<Proxy<'static>, String> {
        let cached_proxy = {
            let guard = self
                .client
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .as_ref()
                .filter(|c| c.connection.unique_name().is_some())
                .map(|c| c.proxy.clone())
        };

        if let Some(proxy) = cached_proxy {
            return Ok(proxy);
        }
        let fresh = rt.block_on(SystemdDbusClient::connect()).inspect_err(|_| {
            *self
                .unavailable_until
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(Instant::now() + SYSTEMD_UNAVAILABLE_BACKOFF);
        })?;
        let proxy = fresh.proxy.clone();
        *self
            .client
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(fresh);
        *self
            .unavailable_until
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        Ok(proxy)
    }
}

impl UnitFreezer for SystemdUnitFreezer {
    fn resolve_unit_for_pidfd(&self, pidfd: BorrowedFd<'_>, pid: u32) -> Option<String> {
        if !is_pidfd_alive(pidfd) {
            return None;
        }

        if let Ok(dup_fd) = pidfd.try_clone_to_owned() {
            let dbus_res = self.with_manager_proxy(move |proxy| {
                Box::pin(async move {
                    let (_path, unit_id, _invocation_id): (OwnedObjectPath, String, Vec<u8>) =
                        proxy
                            .call("GetUnitByPIDFD", &(ZbusFd::from(dup_fd),))
                            .await
                            .map_err(|e| format!("GetUnitByPIDFD failed: {e}"))?;
                    Ok(unit_id)
                })
            });
            if let Ok(unit) = dbus_res
                && !unit.trim().is_empty()
            {
                return Some(unit);
            }
        }

        // Fallback: inspect `/proc/<pid>/cgroup` while verifying `pidfd` remained alive across
        // the read (prevents PID-reuse races).
        if !is_pidfd_alive(pidfd) {
            return None;
        }
        let cgroup = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
        if !is_pidfd_alive(pidfd) {
            return None;
        }
        parse_systemd_unit_from_cgroup(&cgroup)
    }

    fn freeze_unit(&mut self, unit: &str) -> Result<(), String> {
        if !is_isolated_app_systemd_unit(unit) {
            return Err(format!(
                "refusing to freeze non-isolated systemd unit `{unit}`"
            ));
        }
        let unit_owned = unit.to_owned();
        self.with_manager_proxy(move |proxy| {
            Box::pin(async move {
                let _: () = proxy
                    .call("FreezeUnit", &(unit_owned.as_str(),))
                    .await
                    .map_err(|e| format!("FreezeUnit({unit_owned}) failed: {e}"))?;
                Ok(())
            })
        })
    }

    fn thaw_unit(&mut self, unit: &str) -> Result<(), String> {
        let unit_owned = unit.to_owned();
        self.with_manager_proxy(move |proxy| {
            Box::pin(async move {
                let _: () = proxy
                    .call("ThawUnit", &(unit_owned.as_str(),))
                    .await
                    .map_err(|e| format!("ThawUnit({unit_owned}) failed: {e}"))?;
                Ok(())
            })
        })
    }
}
