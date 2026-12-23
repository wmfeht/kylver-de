// SPDX-License-Identifier: MIT

mod accessibility;

use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;

use rune::render::cpu_boot::{Scene, Target, paint};
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::protocol::{wl_buffer, wl_shm, wl_shm_pool, wl_surface};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};

use super::{SettingsState, WaylandAppState};
use accessibility::Inspection;

pub(super) fn requested() -> bool {
    std::env::var_os("KYLVER_PRIVATE_APP_QA").is_some_and(|value| value == "1")
}

#[derive(Default)]
struct Slots {
    pending: usize,
    failed: bool,
}

impl Slots {
    fn ready(&self) -> bool {
        !self.failed && self.pending < 2
    }

    fn submit<T>(&mut self, buffer: Option<T>) -> Option<T> {
        if buffer.is_some() {
            self.pending += 1;
        } else {
            self.failed = true;
        }
        buffer
    }

    fn release(&mut self) {
        self.pending = self.pending.saturating_sub(1);
    }
}

pub(super) struct Frames {
    shm: wl_shm::WlShm,
    queue: QueueHandle<WaylandAppState>,
    scratch: Vec<u8>,
    slots: Slots,
    inspection: Option<Inspection>,
}

impl Frames {
    pub(super) fn new(shm: wl_shm::WlShm, queue: QueueHandle<WaylandAppState>) -> Self {
        Self {
            shm,
            queue,
            scratch: Vec::new(),
            slots: Slots::default(),
            inspection: Inspection::new(),
        }
    }

    pub(super) fn needs_inspection(&self) -> bool {
        self.inspection.as_ref().is_some_and(Inspection::requested)
    }

    pub(super) fn ready(&self) -> bool {
        self.slots.ready()
    }

    pub(super) fn check(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.slots.failed,
            "failed to publish private Settings frame"
        );
        Ok(())
    }

    pub(super) fn attach(
        &mut self,
        surface: &wl_surface::WlSurface,
        runtime: &rune::Runtime<SettingsState>,
        width: u32,
        height: u32,
        scale: f32,
    ) -> bool {
        let buffer = self.buffer(runtime, width, height, scale);
        let Some(buffer) = self.slots.submit(buffer) else {
            return false;
        };
        surface.attach(Some(&buffer), 0, 0);
        surface.damage(0, 0, width as i32, height as i32);
        if let Some(inspection) = &mut self.inspection {
            inspection.update(runtime, width, height);
        }
        true
    }

    fn buffer(
        &mut self,
        runtime: &rune::Runtime<SettingsState>,
        width: u32,
        height: u32,
        scale: f32,
    ) -> Option<wl_buffer::WlBuffer> {
        let len = byte_count(width, height, scale)?;
        self.scratch.resize(len, 0);
        let scene = Scene::new(
            &runtime.instances,
            &runtime.text.atlas,
            &runtime.images,
            (width, height),
            runtime.clear_color(),
        )
        .fade_stops(runtime.fade_stops())
        .srgb_blend(runtime.srgb_blend())
        .font_smoothing(runtime.font_smoothing())
        .degraded(true);
        let mut target = Target::new(&mut self.scratch, width, height);
        paint(&scene, &mut target, 1).ok()?;
        let mut file = File::from(memfd_create("settings-frame", MemfdFlags::CLOEXEC).ok()?);
        file.write_all(&self.scratch).ok()?;
        let pool = self
            .shm
            .create_pool(file.as_fd(), len as i32, &self.queue, ());
        let buffer = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            width as i32 * 4,
            wl_shm::Format::Argb8888,
            &self.queue,
            (),
        );
        pool.destroy();
        Some(buffer)
    }
}

fn byte_count(width: u32, height: u32, scale: f32) -> Option<usize> {
    if scale != 1.0 || !(1..=2048).contains(&width) || !(1..=2048).contains(&height) {
        return None;
    }
    Some((4 * width * height) as usize)
}

delegate_noop!(WaylandAppState: ignore wl_shm::WlShm);
delegate_noop!(WaylandAppState: ignore wl_shm_pool::WlShmPool);

impl Dispatch<wl_buffer::WlBuffer, ()> for WaylandAppState {
    fn event(
        state: &mut Self,
        buffer: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            buffer.destroy();
            if let Some(frames) = &mut state.pixels {
                frames.slots.release();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_frames_resume_after_buffer_release() {
        let mut slots = Slots::default();
        assert_eq!(slots.submit(Some(1)), Some(1));
        assert!(slots.ready());
        assert_eq!(slots.submit(Some(2)), Some(2));
        assert!(!slots.ready());
        slots.release();
        assert!(slots.ready());
        assert_eq!(slots.submit(Some(3)), Some(3));
        assert!(!slots.ready());
        slots.release();
        assert!(slots.ready());
        assert_eq!(slots.submit(None::<u8>), None);
        slots.release();
        assert!(!slots.ready());
    }

    #[test]
    fn private_frames_require_native_capture_dimensions() {
        assert_eq!(byte_count(2048, 2048, 1.0), Some(16 * 1024 * 1024));
        for invalid in [0, 2049, u32::MAX] {
            assert_eq!(byte_count(800, invalid, 1.0), None);
            assert_eq!(byte_count(invalid, 800, 1.0), None);
        }
        for scale in [0.0, 0.5, 1.25, 2.0, f32::NAN] {
            assert_eq!(byte_count(800, 600, scale), None);
        }
    }
}
