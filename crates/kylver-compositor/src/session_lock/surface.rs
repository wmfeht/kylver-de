// SPDX-License-Identifier: MIT

//! Configure tracking and commit validation for a single lock surface.
use super::*;
use smithay::wayland::compositor::SurfaceData;

/// Configure state sent to an `ext_session_lock_surface_v1`.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub struct LockSurfaceState {
    /// Configured logical `(width, height)` for the lock surface.
    pub size: Option<Size<u32, Logical>>,
}

/// A pending configure event tracked for `ext_session_lock_surface_v1.ack_configure` validation.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct LockSurfaceConfigure {
    /// Logical size communicated by the configure event.
    pub state: LockSurfaceState,
    /// Protocol serial sent in `ext_session_lock_surface_v1.configure`.
    pub serial: Serial,
}

impl LockSurfaceConfigure {
    fn new(state: LockSurfaceState) -> Self {
        Self {
            serial: SERIAL_COUNTER.next_serial(),
            state,
        }
    }
}

/// Per-`wl_surface` `ext_session_lock_surface_v1` state stored in Smithay's `SurfaceData::data_map`.
#[derive(Debug)]
struct LockSurfaceAttributes {
    surface: ExtSessionLockSurfaceV1,
    configure_serial: Option<Serial>,
    pending_configures: Vec<LockSurfaceConfigure>,
    last_acked: Option<LockSurfaceState>,
    current: LockSurfaceState,
}

impl LockSurfaceAttributes {
    fn new(surface: ExtSessionLockSurfaceV1) -> Self {
        Self {
            surface,
            configure_serial: None,
            pending_configures: Vec::new(),
            last_acked: None,
            current: LockSurfaceState::default(),
        }
    }

    fn ack_configure(&mut self, serial: Serial) -> Option<LockSurfaceConfigure> {
        let pos = self
            .pending_configures
            .iter()
            .position(|configure| configure.serial == serial)?;
        let configure = self.pending_configures[pos];
        self.pending_configures.drain(..=pos);
        self.last_acked = Some(configure.state);
        self.configure_serial = Some(serial);
        Some(configure)
    }
}

/// Handle wrapping an active `ext_session_lock_surface_v1` resource and its underlying `wl_surface`.
#[derive(Clone, Debug)]
pub struct LockSurface {
    shell_surface: ExtSessionLockSurfaceV1,
    surface: WlSurface,
}

impl PartialEq for LockSurface {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.surface == other.surface && self.shell_surface == other.shell_surface
    }
}

impl LockSurface {
    fn new(surface: WlSurface, shell_surface: ExtSessionLockSurfaceV1) -> Self {
        Self {
            shell_surface,
            surface,
        }
    }

    /// Returns `true` while both the `wl_surface` and its `ext_session_lock_surface_v1` role
    /// resource are alive.
    #[inline]
    #[must_use]
    pub fn alive(&self) -> bool {
        self.surface.alive() && self.shell_surface.is_alive()
    }

    /// Accesses the underlying [`WlSurface`].
    #[inline]
    #[must_use]
    pub fn wl_surface(&self) -> &WlSurface {
        &self.surface
    }

    /// Accesses the underlying [`ExtSessionLockSurfaceV1`] role resource.
    #[inline]
    #[must_use]
    pub fn shell_surface(&self) -> &ExtSessionLockSurfaceV1 {
        &self.shell_surface
    }

    /// Records a pending configure for `(width, height)` and sends
    /// `ext_session_lock_surface_v1.configure`.
    pub fn send_configure_size(&self, width: u32, height: u32) {
        let next_state = LockSurfaceState {
            size: Some(Size::from((width, height))),
        };
        let serial = compositor::with_states(&self.surface, |states| {
            let mut attrs = attributes(states)?;
            let configure = LockSurfaceConfigure::new(next_state);
            let serial = configure.serial;
            attrs.pending_configures.push(configure);
            Some(serial)
        });
        if let Some(serial) = serial {
            self.shell_surface.configure(serial.into(), width, height);
        }
    }
}

fn attributes(states: &SurfaceData) -> Option<std::sync::MutexGuard<'_, LockSurfaceAttributes>> {
    let lock = states.data_map.get::<Mutex<LockSurfaceAttributes>>()?;
    Some(
        lock.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

impl LockSurfaceUserData {
    pub(super) fn ack_configure(&self, lock_surface: &ExtSessionLockSurfaceV1, serial: u32) {
        if !self.active {
            return;
        }
        let Ok(surface) = self.surface.upgrade() else {
            return;
        };
        let serial = Serial::from(serial);
        let configure =
            compositor::with_states(&surface, |states| attributes(states)?.ack_configure(serial));
        if configure.is_none() {
            lock_surface.post_error(
                ext_session_lock_surface_v1::Error::InvalidSerial,
                format!("invalid configure serial: {}", u32::from(serial)),
            );
        }
    }
}

impl LockSurface {
    pub(super) fn install(surface: &WlSurface, lock_surface_res: ExtSessionLockSurfaceV1) -> Self {
        // Initialize surface-local configure tracking attributes.
        compositor::with_states(surface, |states| {
            let inserted = states.data_map.insert_if_missing_threadsafe(|| {
                Mutex::new(LockSurfaceAttributes::new(lock_surface_res.clone()))
            });
            if !inserted && let Some(mut attrs) = attributes(states) {
                attrs.surface = lock_surface_res.clone();
                attrs.pending_configures.clear();
                attrs.last_acked = None;
                attrs.configure_serial = None;
                attrs.current = LockSurfaceState::default();
            }
        });
        compositor::add_pre_commit_hook::<KylverState, _>(surface, |_, _, surf| {
            compositor::with_states(surf, validate_commit);
        });
        compositor::add_post_commit_hook::<KylverState, _>(surface, |_, _, surf| {
            compositor::with_states(surf, |states| {
                let Some(mut attrs) = attributes(states) else {
                    return;
                };
                if let Some(acked_state) = attrs.last_acked {
                    attrs.current = acked_state;
                }
            });
        });
        Self::new(surface.clone(), lock_surface_res)
    }
}

fn validate_commit(states: &SurfaceData) {
    let Some(attrs) = attributes(states) else {
        return;
    };
    if !attrs.surface.is_alive() {
        return;
    }

    let Some(acked_state) = attrs.last_acked else {
        attrs.surface.post_error(
            ext_session_lock_surface_v1::Error::CommitBeforeFirstAck,
            "committed lock surface before first ack_configure",
        );
        return;
    };

    let mut guard = states.cached_state.get::<SurfaceAttributes>();
    let surface_attrs = guard.pending();
    if let Some(assignment) = surface_attrs.buffer.as_ref() {
        match assignment {
            BufferAssignment::Removed => {
                attrs.surface.post_error(
                    ext_session_lock_surface_v1::Error::NullBuffer,
                    "lock surface committed with a null buffer",
                );
            }
            BufferAssignment::NewBuffer(buffer) => {
                let Some(buf_size) = buffer_dimensions(buffer) else {
                    return;
                };
                let viewport_dst = states
                    .cached_state
                    .get::<ViewportCachedState>()
                    .pending()
                    .dst;
                let logical_size = viewport_dst.unwrap_or_else(|| {
                    buf_size.to_logical(
                        surface_attrs.buffer_scale,
                        surface_attrs.buffer_transform.into(),
                    )
                });
                let surface_size = Size::from((
                    u32::try_from(logical_size.w.max(0)).unwrap_or(0),
                    u32::try_from(logical_size.h.max(0)).unwrap_or(0),
                ));
                if Some(surface_size) != acked_state.size {
                    attrs.surface.post_error(
                        ext_session_lock_surface_v1::Error::DimensionsMismatch,
                        "lock surface dimensions do not match acked configure",
                    );
                }
            }
        }
    }
}
