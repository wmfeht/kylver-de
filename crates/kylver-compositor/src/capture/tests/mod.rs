// SPDX-License-Identifier: MIT

use kylver_gpu::{CaptureCropRect, DRM_FORMAT_ARGB8888, DRM_FORMAT_XRGB8888};
use std::{io::Write, path::Path, thread};

use super::*;
use smithay::reexports::wayland_server::Display;
use wayland_client::{Connection, EventQueue, Proxy, QueueHandle, protocol::wl_registry};

/// Event and source information used by the in-process Wayland probes.
struct ProbeEvent<'a, T, P: Proxy, D = ()> {
    proxy: &'a P,
    event: P::Event,
    data: &'a D,
    queue: &'a QueueHandle<T>,
}

type RegistryEvent<'a, T> = ProbeEvent<'a, T, wl_registry::WlRegistry>;

// Generate only Wayland's trait glue, including child object registration where required.
// Each probe handles its typed events in a regular method.
macro_rules! delegate_probe {
    ($state:ty: $proxy:ty, $data:ty => $handler:ident $(, $child:item)?) => {
        impl wayland_client::Dispatch<$proxy, $data> for $state {
            fn event(
                state: &mut Self,
                proxy: &$proxy,
                event: <$proxy as wayland_client::Proxy>::Event,
                data: &$data,
                _: &wayland_client::Connection,
                queue: &wayland_client::QueueHandle<Self>,
            ) {
                state.$handler(ProbeEvent { proxy, event, data, queue });
            }
            $($child)?
        }
    };
}

mod clipboard;
mod duplicate;
mod hdr;
mod hdr_png_metadata;
mod mirror;
mod region;
mod scaling;
mod screencopy;
mod window_recording;
mod wire;

struct TestClient<T> {
    conn: Connection,
    queue: EventQueue<T>,
    registry: wl_registry::WlRegistry,
    data: T,
}

impl<T: Default + wayland_client::Dispatch<wl_registry::WlRegistry, ()> + 'static> TestClient<T> {
    fn new(conn: Connection) -> Self {
        let queue = conn.new_event_queue();
        let registry = conn.display().get_registry(&queue.handle(), ());
        Self {
            conn,
            queue,
            registry,
            data: T::default(),
        }
    }

    fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState, rounds: usize) {
        for _ in 0..rounds {
            self.conn.flush().expect("flush");
            display.dispatch_clients(state).expect("srv dispatch");
            display.flush_clients().expect("srv flush");
            if let Some(g) = self.conn.prepare_read() {
                let _ = g.read();
            }
            self.queue
                .dispatch_pending(&mut self.data)
                .expect("cli dispatch");
        }
    }
}

#[test]
fn headless_screenshot_writes_valid_png_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out_path = dir.path().join("shot.png");
    let mut mgr = CaptureManager::new();
    let outcome = mgr
        .handle_action(
            CaptureAction::Screenshot {
                target: CaptureTarget::Region {
                    x: 10,
                    y: 10,
                    width: 64,
                    height: 48,
                },
                include_cursor: false,
                copy_to_clipboard: false,
                save_path: Some(out_path.to_string_lossy().into_owned()),
                annotate: false,
            },
            CoreSize::new(1280, 720),
            &[],
            "wayland-test",
            true,
        )
        .expect("queue screenshot");
    assert!(matches!(outcome, CaptureActionOutcome::Ok { .. }));
    mgr.process_headless_captures();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut got_event = None;
    while Instant::now() < deadline {
        let events = mgr.poll_completions();
        if let Some(ev) = events.into_iter().next() {
            got_event = Some(ev);
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    match got_event {
        Some(CaptureEventPayload::ScreenshotSaved {
            path,
            width,
            height,
            copied_to_clipboard,
            ..
        }) => {
            assert_eq!(PathBuf::from(&path), out_path);
            assert_eq!((width, height), (64, 48));
            assert!(!copied_to_clipboard);
            let img = image::open(&out_path).expect("saved PNG should decode cleanly");
            assert_eq!(img.width(), 64);
            assert_eq!(img.height(), 48);
        }
        other => panic!("expected ScreenshotSaved event, got {other:?}"),
    }
}

#[test]
fn screenshot_annotate_flag_propagates_to_completion_event() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out_path = dir.path().join("annotate.png");
    let mut mgr = CaptureManager::new();
    let _ = mgr
        .handle_action(
            CaptureAction::Screenshot {
                target: CaptureTarget::Region {
                    x: 0,
                    y: 0,
                    width: 32,
                    height: 32,
                },
                include_cursor: false,
                copy_to_clipboard: false,
                save_path: Some(out_path.to_string_lossy().into_owned()),
                annotate: true,
            },
            CoreSize::new(640, 480),
            &[],
            "wayland-test",
            true,
        )
        .expect("queue screenshot");
    mgr.process_headless_captures();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut got_event = None;
    while Instant::now() < deadline {
        if let Some(ev) = mgr.poll_completions().into_iter().next() {
            got_event = Some(ev);
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(matches!(
        got_event,
        Some(CaptureEventPayload::ScreenshotSaved { annotate: true, .. })
    ));
}

#[test]
fn screencopy_dmabuf_flags_rejects_y_invert() {
    use std::os::fd::OwnedFd;

    use smithay::backend::allocator::{
        Fourcc, Modifier,
        dmabuf::{Dmabuf, DmabufFlags},
    };

    let make_dmabuf = |flags: DmabufFlags| {
        let file = tempfile::tempfile().expect("temp dmabuf fd");
        file.set_len(32 * 4 * 24).expect("size temp dmabuf");
        let mut builder = Dmabuf::builder((32, 24), Fourcc::Argb8888, Modifier::Linear, flags);
        assert!(builder.add_plane(OwnedFd::from(file), 0, 0, 32 * 4));
        builder.build().expect("build dmabuf")
    };

    let normal = make_dmabuf(DmabufFlags::empty());
    assert!(screencopy_dmabuf_flags_supported(&normal));

    let inverted = make_dmabuf(DmabufFlags::Y_INVERT);
    assert!(!screencopy_dmabuf_flags_supported(&inverted));
}
