// SPDX-License-Identifier: MIT

//! Record events on the capture client and bind advertised globals.
use super::*;
impl HandleEvent<wl_callback::WlCallback, usize> for CaptureClient {
    fn handle(
        &mut self,
        ev: wl_callback::Event,
        slot: &usize,
        (_, _): (&wl_callback::WlCallback, &QueueHandle<Self>),
    ) {
        if matches!(ev, wl_callback::Event::Done { .. }) {
            self.frame_done_counts[*slot] += 1;
        }
    }
}

impl HandleEvent<wl_registry::WlRegistry> for CaptureClient {
    fn handle(
        &mut self,
        ev: wl_registry::Event,
        _: &(),
        (reg, qh): (&wl_registry::WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_compositor" => self.compositor = Some(reg.bind(name, version.min(5), qh, ())),
                "wl_shm" => self.shm = Some(reg.bind(name, version.min(1), qh, ())),
                "xdg_wm_base" => self.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
                "wl_seat" => self.seat = Some(reg.bind(name, version.min(7), qh, ())),
                "wl_output" => {
                    let idx = self.outputs.len();
                    let out = reg.bind(name, version.min(4), qh, idx);
                    self.outputs.push((out, None));
                }
                "kylver_shell_manager_v1" => {
                    self.shell_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "ext_foreign_toplevel_list_v1" => {
                    self.foreign_list = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "ext_output_image_capture_source_manager_v1" => {
                    self.output_source_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                    self.toplevel_source_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "ext_image_copy_capture_manager_v1" => {
                    self.copy_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "zwlr_screencopy_manager_v1" => {
                    self.sc_global = Some((name, version.min(3)));
                }
                _ => {}
            }
        }
    }
}

impl HandleEvent<wl_output::WlOutput, usize> for CaptureClient {
    fn handle(
        &mut self,
        ev: wl_output::Event,
        &idx: &usize,
        (_, _): (&wl_output::WlOutput, &QueueHandle<Self>),
    ) {
        if let wl_output::Event::Name { name } = ev
            && let Some(slot) = self.outputs.get_mut(idx)
        {
            slot.1 = Some(name);
        }
    }
}

impl HandleEvent<wl_seat::WlSeat> for CaptureClient {
    fn handle(
        &mut self,
        ev: wl_seat::Event,
        _: &(),
        (seat, qh): (&wl_seat::WlSeat, &QueueHandle<Self>),
    ) {
        if let wl_seat::Event::Capabilities { .. } = ev
            && self.pointer.is_none()
        {
            self.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

impl HandleEvent<xdg_wm_base::XdgWmBase> for CaptureClient {
    fn handle(
        &mut self,
        ev: xdg_wm_base::Event,
        _: &(),
        (wm, _): (&xdg_wm_base::XdgWmBase, &QueueHandle<Self>),
    ) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

impl HandleEvent<xdg_surface::XdgSurface> for CaptureClient {
    fn handle(
        &mut self,
        ev: xdg_surface::Event,
        _: &(),
        (xdg, _): (&xdg_surface::XdgSurface, &QueueHandle<Self>),
    ) {
        let xdg_surface::Event::Configure { serial } = ev else {
            return;
        };
        xdg.ack_configure(serial);
    }
}

impl HandleEvent<ExtForeignToplevelListV1> for CaptureClient {
    fn handle(
        &mut self,
        ev: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        (_, _): (&ExtForeignToplevelListV1, &QueueHandle<Self>),
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = ev {
            self.foreign_handles.push(ForeignRecord {
                handle: Some(toplevel),
                title: String::new(),
                closed: false,
            });
        }
    }

    wayland_client::event_created_child!(
        CaptureClient,
        ExtForeignToplevelListV1,
        [
            ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
        ]
    );
}

impl HandleEvent<ExtForeignToplevelHandleV1> for CaptureClient {
    fn handle(
        &mut self,
        ev: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        (proxy, _): (&ExtForeignToplevelHandleV1, &QueueHandle<Self>),
    ) {
        let Some(rec) = self
            .foreign_handles
            .iter_mut()
            .find(|r| r.handle.as_ref() == Some(proxy))
        else {
            return;
        };
        match ev {
            ext_foreign_toplevel_handle_v1::Event::Title { title } => rec.title = title,
            ext_foreign_toplevel_handle_v1::Event::Closed => rec.closed = true,
            _ => {}
        }
    }
}

impl HandleEvent<ExtImageCopyCaptureSessionV1, usize> for CaptureClient {
    fn handle(
        &mut self,
        ev: ext_image_copy_capture_session_v1::Event,
        &slot: &usize,
        (_, _): (&ExtImageCopyCaptureSessionV1, &QueueHandle<Self>),
    ) {
        let Some(rec) = self.sessions.get_mut(slot) else {
            return;
        };
        match ev {
            ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                rec.sizes.push((width, height));
            }
            ext_image_copy_capture_session_v1::Event::ShmFormat {
                format: WEnum::Value(fmt),
            } => rec.shm_formats.push(fmt),
            ext_image_copy_capture_session_v1::Event::Done => rec.done_count += 1,
            ext_image_copy_capture_session_v1::Event::Stopped => rec.stopped = true,
            _ => {}
        }
    }
}

impl HandleEvent<ExtImageCopyCaptureFrameV1, usize> for CaptureClient {
    fn handle(
        &mut self,
        ev: ext_image_copy_capture_frame_v1::Event,
        &slot: &usize,
        (_, _): (&ExtImageCopyCaptureFrameV1, &QueueHandle<Self>),
    ) {
        let Some(rec) = self.frames.get_mut(slot) else {
            return;
        };
        match ev {
            ext_image_copy_capture_frame_v1::Event::Transform {
                transform: WEnum::Value(tr),
            } => rec.transforms.push(tr),
            ext_image_copy_capture_frame_v1::Event::Damage {
                x,
                y,
                width,
                height,
            } => rec.damages.push((x, y, width, height)),
            ext_image_copy_capture_frame_v1::Event::PresentationTime {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => rec.presentation_times.push((tv_sec_hi, tv_sec_lo, tv_nsec)),
            ext_image_copy_capture_frame_v1::Event::Ready => rec.ready = true,
            ext_image_copy_capture_frame_v1::Event::Failed {
                reason: WEnum::Value(reason),
            } => rec.failed = Some(reason),
            _ => {}
        }
    }
}

impl HandleEvent<ExtImageCopyCaptureCursorSessionV1, usize> for CaptureClient {
    fn handle(
        &mut self,
        ev: ext_image_copy_capture_cursor_session_v1::Event,
        &slot: &usize,
        (_, _): (&ExtImageCopyCaptureCursorSessionV1, &QueueHandle<Self>),
    ) {
        let Some(rec) = self.cursors.get_mut(slot) else {
            return;
        };
        match ev {
            ext_image_copy_capture_cursor_session_v1::Event::Enter => rec.enters += 1,
            ext_image_copy_capture_cursor_session_v1::Event::Leave => rec.leaves += 1,
            ext_image_copy_capture_cursor_session_v1::Event::Position { x, y } => {
                rec.positions.push((x, y));
            }
            ext_image_copy_capture_cursor_session_v1::Event::Hotspot { x, y } => {
                rec.hotspots.push((x, y));
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(CaptureClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(CaptureClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(CaptureClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(CaptureClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(CaptureClient: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(CaptureClient: ignore wl_pointer::WlPointer);
wayland_client::delegate_noop!(CaptureClient: ignore xdg_toplevel::XdgToplevel);
wayland_client::delegate_noop!(CaptureClient: ignore KylverShellManagerV1);
wayland_client::delegate_noop!(CaptureClient: ignore KylverShellPanelV1);
wayland_client::delegate_noop!(CaptureClient: ignore ExtOutputImageCaptureSourceManagerV1);
wayland_client::delegate_noop!(CaptureClient: ignore ExtForeignToplevelImageCaptureSourceManagerV1);
wayland_client::delegate_noop!(CaptureClient: ignore ExtImageCaptureSourceV1);
wayland_client::delegate_noop!(CaptureClient: ignore ExtImageCopyCaptureManagerV1);
