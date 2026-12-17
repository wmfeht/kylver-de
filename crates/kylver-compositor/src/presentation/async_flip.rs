// SPDX-License-Identifier: MIT

use smithay::reexports::drm::{
    Device as BasicDrmDevice, DriverCapability,
    control::{Device as ControlDevice, atomic::AtomicModeReq, framebuffer, plane, property},
};
use std::{
    io,
    os::fd::{AsRawFd, BorrowedFd},
};

/// Probed DRM driver asynchronous page-flip (tearing) capabilities.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DrmAsyncFlipCaps {
    /// Driver advertises `DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP` (`!= 0`).
    pub atomic_async_flip: bool,
    /// Driver advertises legacy `DRM_CAP_ASYNC_PAGE_FLIP` (`!= 0`).
    pub legacy_async_flip: bool,
}

impl DrmAsyncFlipCaps {
    /// Probes `drm` for atomic and legacy asynchronous page-flip driver capabilities.
    #[must_use]
    pub fn probe(drm: &impl BasicDrmDevice) -> Self {
        let atomic_async_flip = drm
            .get_driver_capability(DriverCapability::AtomicASyncPageFlip)
            .is_ok_and(|val| val != 0);
        let legacy_async_flip = drm
            .get_driver_capability(DriverCapability::ASyncPageFlip)
            .is_ok_and(|val| val != 0);
        Self {
            atomic_async_flip,
            legacy_async_flip,
        }
    }

    /// Returns `true` if async page flips are supported for a surface with legacy flag `is_legacy`.
    #[must_use]
    pub const fn supports_for_surface(self, is_legacy: bool) -> bool {
        if is_legacy {
            self.legacy_async_flip
        } else {
            self.atomic_async_flip
        }
    }
}

/// Cached KMS property handles on a CRTC primary plane required for atomic asynchronous page
/// flips (`FB_ID` and optional `IN_FENCE_FD`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DrmPrimaryPlaneAsyncProps {
    /// Handle of the primary plane's `"FB_ID"` property.
    pub fb_id: Option<property::Handle>,
    /// Handle of the primary plane's `"IN_FENCE_FD"` property, if supported.
    pub in_fence_fd: Option<property::Handle>,
}

impl DrmPrimaryPlaneAsyncProps {
    /// Probes `plane` on `drm` for `"FB_ID"` and `"IN_FENCE_FD"` property handles.
    #[must_use]
    pub fn probe(drm: &impl ControlDevice, plane: plane::Handle) -> Self {
        let Ok(props) = drm.get_properties(plane) else {
            return Self::default();
        };
        let mut out = Self::default();
        for (&handle, _) in props.iter() {
            let Ok(info) = drm.get_property(handle) else {
                continue;
            };
            match info.name().to_bytes() {
                b"FB_ID" => out.fb_id = Some(handle),
                b"IN_FENCE_FD" => out.in_fence_fd = Some(handle),
                _ => {}
            }
        }
        out
    }

    pub(super) fn atomic_request(
        self,
        primary_plane: plane::Handle,
        fb: framebuffer::Handle,
        in_fence_fd: Option<BorrowedFd<'_>>,
    ) -> io::Result<AtomicModeReq> {
        let Some(fb_id_prop) = self.fb_id else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "primary DRM plane is missing FB_ID property handle for atomic async flip",
            ));
        };

        let mut req = AtomicModeReq::new();
        req.add_property(
            primary_plane,
            fb_id_prop,
            property::Value::Framebuffer(Some(fb)),
        );
        if let Some(fence_fd) = in_fence_fd {
            let Some(in_fence_prop) = self.in_fence_fd else {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "primary DRM plane is missing IN_FENCE_FD property handle for atomic async flip",
                ));
            };
            let raw_fd = u64::try_from(fence_fd.as_raw_fd()).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "negative IN_FENCE_FD cannot be submitted to DRM atomic async flip",
                )
            })?;
            req.add_raw_property(primary_plane.into(), in_fence_prop, raw_fd);
        }
        Ok(req)
    }
}
