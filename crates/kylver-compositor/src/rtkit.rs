// SPDX-License-Identifier: MIT

use std::{path::Path, time::Duration};

use rustix::process::{Pid, setpriority_process};
use tracing::{debug, info, warn};
use zbus::{Address, Proxy, proxy::CacheProperties};

use crate::logind::DEFAULT_SYSTEM_BUS_SOCKET;

pub const RTKIT_BUS_NAME: &str = "org.freedesktop.RealtimeKit1";
pub const RTKIT_OBJECT_PATH: &str = "/org/freedesktop/RealtimeKit1";
pub const RTKIT_INTERFACE: &str = "org.freedesktop.RealtimeKit1";
pub const RTKIT_MIN_NICE_LEVEL_PROPERTY: &str = "MinNiceLevel";
pub const RTKIT_MAKE_THREAD_HIGH_PRIORITY_METHOD: &str = "MakeThreadHighPriority";
pub const DEFAULT_DRM_TARGET_NICE_LEVEL: i32 = -10;

const MIN_POSIX_NICE_LEVEL: i32 = -20;
const RTKIT_CALL_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadPriorityOutcome {
    Rtkit(i32),
    FallbackSetpriority(i32),
    DisallowedByRtkit { min_nice_level: i32 },
    Unchanged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RtkitError {
    Unavailable(String),
    CallFailed(String),
}

pub trait RtkitClient {
    fn min_nice_level(&self) -> Result<i32, RtkitError>;
    fn make_thread_high_priority(&self, tid: u64, nice_level: i32) -> Result<(), RtkitError>;
}

#[must_use]
pub const fn clamp_rtkit_nice_level(min_nice_level: i32, target: i32) -> Option<i32> {
    if min_nice_level >= 0 {
        return None;
    }
    let floor = if min_nice_level < MIN_POSIX_NICE_LEVEL {
        MIN_POSIX_NICE_LEVEL
    } else {
        min_nice_level
    };
    Some(if target < floor {
        floor
    } else if target > -1 {
        -1
    } else {
        target
    })
}

#[must_use]
pub fn pid_to_rtkit_tid(tid: Pid) -> u64 {
    u64::from(tid.as_raw_pid().cast_unsigned())
}

pub fn apply_thread_priority_with<F>(
    tid: u64,
    target_nice: i32,
    client: Result<&dyn RtkitClient, RtkitError>,
    fallback: F,
) -> ThreadPriorityOutcome
where
    F: FnOnce(i32) -> Result<(), rustix::io::Errno>,
{
    match try_apply_via_rtkit(tid, target_nice, client) {
        Ok(outcome) => outcome,
        Err(err) => {
            debug!(
                tid,
                target_nice,
                error = ?err,
                "rtkit unavailable or call failed; trying setpriority fallback"
            );
            try_apply_fallback(target_nice, fallback)
        }
    }
}

fn try_apply_via_rtkit(
    tid: u64,
    target_nice: i32,
    client: Result<&dyn RtkitClient, RtkitError>,
) -> Result<ThreadPriorityOutcome, RtkitError> {
    let rtkit = client?;
    let min_nice_level = rtkit.min_nice_level()?;
    let Some(clamped) = clamp_rtkit_nice_level(min_nice_level, target_nice) else {
        return Ok(ThreadPriorityOutcome::DisallowedByRtkit { min_nice_level });
    };
    rtkit.make_thread_high_priority(tid, clamped)?;
    Ok(ThreadPriorityOutcome::Rtkit(clamped))
}

fn try_apply_fallback<F>(target_nice: i32, fallback: F) -> ThreadPriorityOutcome
where
    F: FnOnce(i32) -> Result<(), rustix::io::Errno>,
{
    match fallback(target_nice) {
        Ok(()) => ThreadPriorityOutcome::FallbackSetpriority(target_nice),
        Err(err) => {
            debug!(
                target_nice,
                error = %err,
                "setpriority fallback denied or unsupported"
            );
            ThreadPriorityOutcome::Unchanged
        }
    }
}

pub fn request_drm_thread_high_priority() {
    let tid = rustix::thread::gettid();
    let tid_u64 = pid_to_rtkit_tid(tid);
    let bus_address = resolve_system_bus_address();
    let spawn_res = std::thread::Builder::new()
        .name("kylver-rtkit".to_owned())
        .spawn(move || {
            let client = bus_address
                .as_deref()
                .ok_or_else(|| RtkitError::Unavailable("system D-Bus socket absent".to_owned()))
                .and_then(SystemBusRtkitClient::connect);
            let outcome = apply_thread_priority_with(
                tid_u64,
                DEFAULT_DRM_TARGET_NICE_LEVEL,
                client
                    .as_ref()
                    .map(|c| c as &dyn RtkitClient)
                    .map_err(Clone::clone),
                |nice| set_thread_nice_fallback(tid, nice),
            );
            log_priority_outcome(tid_u64, &outcome);
        });
    if let Err(err) = spawn_res {
        warn!(error = %err, "failed to spawn rtkit priority helper thread");
    }
}

fn resolve_system_bus_address() -> Option<String> {
    resolve_system_bus_address_from(
        std::env::var("DBUS_SYSTEM_BUS_ADDRESS").ok().as_deref(),
        Path::new(DEFAULT_SYSTEM_BUS_SOCKET).exists(),
    )
}

fn resolve_system_bus_address_from(env_addr: Option<&str>, socket_exists: bool) -> Option<String> {
    if let Some(addr) = env_addr.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(addr.to_owned());
    }
    socket_exists.then(|| format!("unix:path={DEFAULT_SYSTEM_BUS_SOCKET}"))
}

fn set_thread_nice_fallback(tid: Pid, nice_level: i32) -> Result<(), rustix::io::Errno> {
    // On Linux, PRIO_PROCESS with a kernel TID adjusts only that thread.
    setpriority_process(Some(tid), nice_level)
}

fn log_priority_outcome(tid: u64, outcome: &ThreadPriorityOutcome) {
    match outcome {
        ThreadPriorityOutcome::Rtkit(nice) => {
            info!(tid, nice, "raised DRM main thread priority via rtkit");
        }
        ThreadPriorityOutcome::FallbackSetpriority(nice) => {
            info!(
                tid,
                nice, "raised DRM main thread priority via setpriority fallback"
            );
        }
        ThreadPriorityOutcome::DisallowedByRtkit { min_nice_level } => {
            debug!(
                tid,
                min_nice_level,
                "rtkit MinNiceLevel disallows negative nice; leaving DRM thread priority unchanged"
            );
        }
        ThreadPriorityOutcome::Unchanged => {
            debug!(
                tid,
                "could not raise DRM main thread priority; continuing at default priority"
            );
        }
    }
}

struct SystemBusRtkitClient {
    // Drop the D-Bus proxy (and its cloned connection handle) before tearing down the Tokio runtime.
    proxy: Proxy<'static>,
    runtime: tokio::runtime::Runtime,
}

impl SystemBusRtkitClient {
    fn connect(raw_addr: &str) -> Result<Self, RtkitError> {
        let addr = Address::try_from(raw_addr)
            .map_err(|err| RtkitError::Unavailable(format!("invalid bus address: {err}")))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| RtkitError::Unavailable(format!("tokio runtime init failed: {err}")))?;
        let proxy = runtime.block_on(connect_rtkit_proxy(addr))?;
        Ok(Self { proxy, runtime })
    }
}

impl RtkitClient for SystemBusRtkitClient {
    fn min_nice_level(&self) -> Result<i32, RtkitError> {
        self.runtime.block_on(async {
            tokio::time::timeout(
                RTKIT_CALL_TIMEOUT,
                self.proxy
                    .get_property::<i32>(RTKIT_MIN_NICE_LEVEL_PROPERTY),
            )
            .await
            .map_err(|_| RtkitError::CallFailed("timed out reading MinNiceLevel".to_owned()))?
            .map_err(|err| RtkitError::CallFailed(format!("MinNiceLevel query failed: {err}")))
        })
    }

    fn make_thread_high_priority(&self, tid: u64, nice_level: i32) -> Result<(), RtkitError> {
        self.runtime.block_on(async {
            tokio::time::timeout(
                RTKIT_CALL_TIMEOUT,
                self.proxy
                    .call::<_, _, ()>(RTKIT_MAKE_THREAD_HIGH_PRIORITY_METHOD, &(tid, nice_level)),
            )
            .await
            .map_err(|_| {
                RtkitError::CallFailed("timed out calling MakeThreadHighPriority".to_owned())
            })?
            .map_err(|err| RtkitError::CallFailed(format!("MakeThreadHighPriority failed: {err}")))
        })
    }
}

async fn connect_rtkit_proxy(address: Address) -> Result<Proxy<'static>, RtkitError> {
    let conn_builder = zbus::connection::Builder::address(address)
        .map_err(|err| RtkitError::Unavailable(format!("system bus builder failed: {err}")))?;
    let conn = tokio::time::timeout(RTKIT_CALL_TIMEOUT, conn_builder.build())
        .await
        .map_err(|_| RtkitError::Unavailable("timed out connecting to system bus".to_owned()))?
        .map_err(|err| RtkitError::Unavailable(format!("system bus connect failed: {err}")))?;
    let proxy_builder = zbus::proxy::Builder::<Proxy<'static>>::new(&conn)
        .destination(RTKIT_BUS_NAME)
        .and_then(|b| b.path(RTKIT_OBJECT_PATH))
        .and_then(|b| b.interface(RTKIT_INTERFACE))
        .map_err(|err| RtkitError::Unavailable(format!("rtkit proxy config failed: {err}")))?
        .cache_properties(CacheProperties::No);
    let proxy = tokio::time::timeout(RTKIT_CALL_TIMEOUT, proxy_builder.build())
        .await
        .map_err(|_| RtkitError::Unavailable("timed out building rtkit proxy".to_owned()))?
        .map_err(|err| RtkitError::Unavailable(format!("rtkit proxy build failed: {err}")))?;
    Ok(proxy)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use rustix::io::Errno;

    use super::*;

    struct FakeRtkit {
        min_nice: Result<i32, RtkitError>,
        call_result: Result<(), RtkitError>,
        calls: RefCell<Vec<(u64, i32)>>,
    }

    impl FakeRtkit {
        fn allowing(min_nice: i32) -> Self {
            Self {
                min_nice: Ok(min_nice),
                call_result: Ok(()),
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl RtkitClient for FakeRtkit {
        fn min_nice_level(&self) -> Result<i32, RtkitError> {
            self.min_nice.clone()
        }

        fn make_thread_high_priority(&self, tid: u64, nice_level: i32) -> Result<(), RtkitError> {
            self.calls.borrow_mut().push((tid, nice_level));
            self.call_result.clone()
        }
    }

    #[test]
    fn clamp_rtkit_nice_level_handles_bounds_and_disallowed_policies() {
        assert_eq!(clamp_rtkit_nice_level(-20, -10), Some(-10));
        assert_eq!(clamp_rtkit_nice_level(-20, -25), Some(-20));
        assert_eq!(clamp_rtkit_nice_level(-25, -30), Some(-20));
        assert_eq!(clamp_rtkit_nice_level(-15, -10), Some(-10));
        assert_eq!(clamp_rtkit_nice_level(-15, -15), Some(-15));
        assert_eq!(clamp_rtkit_nice_level(-10, -10), Some(-10));
        assert_eq!(clamp_rtkit_nice_level(-5, -10), Some(-5));
        assert_eq!(clamp_rtkit_nice_level(-1, -10), Some(-1));
        assert_eq!(clamp_rtkit_nice_level(0, -10), None);
        assert_eq!(clamp_rtkit_nice_level(5, -10), None);
        assert_eq!(clamp_rtkit_nice_level(-15, 0), Some(-1));
        assert_eq!(clamp_rtkit_nice_level(-15, 5), Some(-1));
    }

    #[test]
    fn apply_thread_priority_uses_clamped_rtkit_level() {
        let fake = FakeRtkit::allowing(-5);
        let mut fallback_called = false;
        let outcome = apply_thread_priority_with(4242, -10, Ok(&fake), |_| {
            fallback_called = true;
            Ok(())
        });
        assert_eq!(outcome, ThreadPriorityOutcome::Rtkit(-5));
        assert_eq!(*fake.calls.borrow(), vec![(4242, -5)]);
        assert!(!fallback_called);
    }

    #[test]
    fn apply_thread_priority_respects_non_negative_min_nice_level() {
        let fake = FakeRtkit::allowing(0);
        let mut fallback_called = false;
        let outcome = apply_thread_priority_with(4242, -10, Ok(&fake), |_| {
            fallback_called = true;
            Ok(())
        });
        assert_eq!(
            outcome,
            ThreadPriorityOutcome::DisallowedByRtkit { min_nice_level: 0 }
        );
        assert!(fake.calls.borrow().is_empty());
        assert!(!fallback_called);
    }

    #[test]
    fn apply_thread_priority_falls_back_when_bus_absent_or_denied() {
        let mut captured = None;
        let applied = apply_thread_priority_with(
            99,
            DEFAULT_DRM_TARGET_NICE_LEVEL,
            Err(RtkitError::Unavailable("no bus".to_owned())),
            |nice| {
                captured = Some(nice);
                Ok(())
            },
        );
        assert_eq!(
            applied,
            ThreadPriorityOutcome::FallbackSetpriority(DEFAULT_DRM_TARGET_NICE_LEVEL)
        );
        assert_eq!(captured, Some(DEFAULT_DRM_TARGET_NICE_LEVEL));

        let unchanged = apply_thread_priority_with(
            99,
            DEFAULT_DRM_TARGET_NICE_LEVEL,
            Err(RtkitError::Unavailable("no bus".to_owned())),
            |_| Err(Errno::ACCESS),
        );
        assert_eq!(unchanged, ThreadPriorityOutcome::Unchanged);
    }

    #[test]
    fn apply_thread_priority_falls_back_when_rtkit_rpc_fails() {
        let fake = FakeRtkit {
            min_nice: Ok(-15),
            call_result: Err(RtkitError::CallFailed("denied".to_owned())),
            calls: RefCell::new(Vec::new()),
        };
        let outcome = apply_thread_priority_with(1234, -10, Ok(&fake), |_| Err(Errno::PERM));
        assert_eq!(*fake.calls.borrow(), vec![(1234, -10)]);
        assert_eq!(outcome, ThreadPriorityOutcome::Unchanged);
    }

    #[test]
    fn resolve_system_bus_address_prefers_env_then_socket() {
        assert_eq!(
            resolve_system_bus_address_from(Some(" unix:path=/tmp/custom "), true),
            Some("unix:path=/tmp/custom".to_owned())
        );
        assert_eq!(
            resolve_system_bus_address_from(Some("   "), true),
            Some(format!("unix:path={DEFAULT_SYSTEM_BUS_SOCKET}"))
        );
        assert_eq!(resolve_system_bus_address_from(None, false), None);
    }
}
