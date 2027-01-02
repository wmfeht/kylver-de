// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use kylver_portal::{
    GlobalShortcutsBackend, RequestRegistry, ScreenCastBackend, SessionRegistry,
    global_shortcuts::{GlobalShortcutsBridge, ShortcutDescriptor, parse_bind_shortcuts},
    picker_client::{OfferedCandidate, PickerFuture, PortalPickerTransport, ThumbnailDirGuard},
    request::{
        PORTAL_RESPONSE_CANCELLED, PORTAL_RESPONSE_OTHER, PORTAL_RESPONSE_SUCCESS,
        PortalCallContext, RequestCancelToken,
    },
    restore_tokens::RestoreTokenStore,
    screencast::{
        MediaFuture, ResolvedCaptureSource, ScreenCastError, ScreenCastMediaBackend,
        ScreenCastPhase, ScreenCastStreamInfo, StartedMediaStream,
    },
    wayland_capture::{CaptureCatalog, CursorMode, OutputCatalogEntry, ToplevelCatalogEntry},
};
use wayland_client::protocol::wl_output;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Str};

use super::actions::{ScreenCastSpec, ShortcutsSpec};

#[derive(Default)]
struct RecordingShortcutsBridge {
    bound_events: Mutex<Vec<(String, usize)>>,
    closed_events: Mutex<Vec<String>>,
}

impl GlobalShortcutsBridge for RecordingShortcutsBridge {
    fn on_shortcuts_bound(
        &self,
        session_handle: &str,
        _app_id: &str,
        shortcuts: &[ShortcutDescriptor],
    ) {
        self.bound_events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((session_handle.to_owned(), shortcuts.len()));
    }

    fn on_session_closed(&self, session_handle: &str, _app_id: &str) {
        self.closed_events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(session_handle.to_owned());
    }
}

struct MockMediaBackend {
    catalog: CaptureCatalog,
    next_node_id: AtomicUsize,
    stopped_streams: Arc<AtomicUsize>,
}

impl MockMediaBackend {
    fn new(stopped_streams: Arc<AtomicUsize>) -> Self {
        let mut catalog = CaptureCatalog::new();
        catalog.upsert_output(OutputCatalogEntry {
            global_id: 1,
            connector_name: "DP-1".to_owned(),
            description: "Primary Display".to_owned(),
            logical_x: 0,
            logical_y: 0,
            logical_width: 1920,
            logical_height: 1080,
            mode_width: 1920,
            mode_height: 1080,
            refresh_mhz: 60_000,
            scale: 1,
            transform: wl_output::Transform::Normal,
            wl_output: None,
        });
        catalog.upsert_toplevel(ToplevelCatalogEntry {
            identifier: "tl-1".to_owned(),
            app_id: "org.kylver.app".to_owned(),
            title: "Main Window".to_owned(),
            handle: None,
        });
        Self {
            catalog,
            next_node_id: AtomicUsize::new(100),
            stopped_streams,
        }
    }
}

macro_rules! impl_mock_portal_backends {
    ($media:ty, $picker:ty) => {
        impl ScreenCastMediaBackend for $media {
            fn catalog(&self) -> Result<CaptureCatalog, ScreenCastError> {
                Ok(self.catalog.clone())
            }

            fn populate_thumbnails<'a>(
                &'a self,
                _offered: &'a mut [OfferedCandidate],
                _thumb_dir: &'a ThumbnailDirGuard,
                _cancel_token: &'a RequestCancelToken,
            ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
                Box::pin(async {})
            }

            fn start_stream<'a>(
                &'a self,
                _session_label: String,
                _stream_index: usize,
                source: ResolvedCaptureSource,
                _cursor_mode: CursorMode,
                _cancel_token: RequestCancelToken,
                _on_target_closed: Arc<dyn Fn() + Send + Sync>,
            ) -> MediaFuture<'a, StartedMediaStream> {
                self.spawn_mock_stream(source)
            }
        }

        impl PortalPickerTransport for $picker {
            fn pick_sources<'a>(
                &'a self,
                _request_id: &'a str,
                _app_id: &'a str,
                _options_json: &'a str,
                _candidates_json: &'a str,
            ) -> PickerFuture<'a, (bool, String, bool)> {
                self.resolve_pick()
            }

            fn cancel_pick<'a>(&'a self, _request_id: &'a str) -> PickerFuture<'a, ()> {
                Box::pin(async { Ok(()) })
            }
        }
    };
}

impl MockMediaBackend {
    fn spawn_mock_stream<'a>(
        &'a self,
        source: ResolvedCaptureSource,
    ) -> MediaFuture<'a, StartedMediaStream> {
        let node_id =
            u32::try_from(self.next_node_id.fetch_add(1, Ordering::AcqRel)).unwrap_or(100);
        let stopped = Arc::clone(&self.stopped_streams);
        Box::pin(async move {
            Ok(StartedMediaStream::new(
                ScreenCastStreamInfo {
                    node_id,
                    id: source.id,
                    source_type: source.source_type,
                    position: source.position,
                    size: (source.width as i32, source.height as i32),
                    mapping_id: source.mapping_id,
                },
                Box::new(move || {
                    stopped.fetch_add(1, Ordering::AcqRel);
                }),
            ))
        })
    }
}

struct MockPicker {
    accept: AtomicBool,
    persist: AtomicBool,
}

impl MockPicker {
    fn new() -> Self {
        Self {
            accept: AtomicBool::new(true),
            persist: AtomicBool::new(false),
        }
    }

    fn resolve_pick<'a>(&'a self) -> PickerFuture<'a, (bool, String, bool)> {
        let accept = self.accept.load(Ordering::Acquire);
        let persist = self.persist.load(Ordering::Acquire);
        Box::pin(async move {
            if accept {
                Ok((true, r#"["monitor:DP-1"]"#.to_owned(), persist))
            } else {
                Ok((false, "[]".to_owned(), false))
            }
        })
    }
}

impl_mock_portal_backends!(MockMediaBackend, MockPicker);

pub struct BackendsOps {
    shortcuts_bridge: Arc<RecordingShortcutsBridge>,
    shortcuts_sessions: SessionRegistry,
    shortcuts_backend: GlobalShortcutsBackend,
    screencast_sessions: SessionRegistry,
    screencast_picker: Arc<MockPicker>,
    screencast_backend: ScreenCastBackend,
    screencast_stopped_streams: Arc<AtomicUsize>,
    last_sc_restore_token: Option<String>,
    seq: u64,
}

impl BackendsOps {
    pub fn new(thumb_root: PathBuf) -> Self {
        let shortcuts_bridge = Arc::new(RecordingShortcutsBridge::default());
        let shortcuts_sessions = SessionRegistry::new();
        let shortcuts_backend = GlobalShortcutsBackend::with_bridge(
            RequestRegistry::new(),
            shortcuts_sessions.clone(),
            Arc::clone(&shortcuts_bridge) as Arc<dyn GlobalShortcutsBridge>,
        );
        let stopped_streams = Arc::new(AtomicUsize::new(0));
        let media = Arc::new(MockMediaBackend::new(Arc::clone(&stopped_streams)));
        let picker = Arc::new(MockPicker::new());
        let screencast_sessions = SessionRegistry::new();
        let screencast_backend = ScreenCastBackend::with_components(
            RequestRegistry::new(),
            screencast_sessions.clone(),
            RestoreTokenStore::in_memory(),
            media,
            Arc::clone(&picker) as Arc<dyn PortalPickerTransport>,
        )
        .with_thumbnail_root(thumb_root);
        Self {
            shortcuts_bridge,
            shortcuts_sessions,
            shortcuts_backend,
            screencast_sessions,
            screencast_picker: picker,
            screencast_backend,
            screencast_stopped_streams: stopped_streams,
            last_sc_restore_token: None,
            seq: 1,
        }
    }

    fn next_path(&mut self, kind: &str, suffix: &str) -> OwnedObjectPath {
        self.seq += 1;
        OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/{kind}/{suffix}_{}",
            self.seq
        ))
        .expect("valid portal object path")
    }

    pub fn shortcuts_create_and_bind(
        &mut self,
        rt: &tokio::runtime::Runtime,
        spec: ShortcutsSpec,
    ) -> Result<(), (String, String)> {
        let req = self.next_path("request", "gs");
        let sess = self.next_path("session", &format!("gs{}", spec.slot));
        let (code, _) = rt.block_on(self.shortcuts_backend.create_session(
            None,
            Some(":1.200".to_owned()),
            req.clone(),
            sess.clone(),
            "org.kylver.shortcuts".to_owned(),
            HashMap::new(),
        ));
        if code != PORTAL_RESPONSE_SUCCESS {
            return Err((
                "shortcuts-create-failed".to_owned(),
                format!("GlobalShortcuts.create_session returned {code}"),
            ));
        }
        self.bind_and_verify_shortcuts(rt, (&req, &sess), spec)?;
        self.close_and_verify_shortcuts(rt, sess.as_str())
    }

    fn bind_and_verify_shortcuts(
        &self,
        rt: &tokio::runtime::Runtime,
        (req, sess): (&OwnedObjectPath, &OwnedObjectPath),
        spec: ShortcutsSpec,
    ) -> Result<(), (String, String)> {
        let raw = build_shortcut_payload(spec);
        let invalid = spec.invalid_trigger || spec.duplicate_id;
        if invalid && parse_bind_shortcuts(&raw).is_ok() {
            return Err((
                "shortcuts-invalid-accepted".to_owned(),
                "parse_bind_shortcuts accepted invalid trigger or duplicate id".to_owned(),
            ));
        }
        let (bind_code, _) = rt.block_on(self.shortcuts_backend.bind_shortcuts(
            PortalCallContext::local_caller(":1.200"),
            req.clone(),
            sess.clone(),
            raw,
            String::new(),
            HashMap::new(),
        ));
        if invalid {
            return expect_code(bind_code, PORTAL_RESPONSE_OTHER, "shortcuts-invalid-bind");
        }
        expect_code(bind_code, PORTAL_RESPONSE_SUCCESS, "shortcuts-valid-bind")?;
        self.verify_shortcuts_bound_and_listed(req, sess)
    }

    fn verify_shortcuts_bound_and_listed(
        &self,
        req: &OwnedObjectPath,
        sess: &OwnedObjectPath,
    ) -> Result<(), (String, String)> {
        let (list_code, _) = self
            .shortcuts_backend
            .list_shortcuts(Some(":1.200"), req, sess);
        expect_code(list_code, PORTAL_RESPONSE_SUCCESS, "shortcuts-list")?;
        let (wrong_list, _) = self
            .shortcuts_backend
            .list_shortcuts(Some(":1.999"), req, sess);
        expect_code(wrong_list, PORTAL_RESPONSE_OTHER, "shortcuts-wrong-caller")?;
        let bound_ok = self
            .shortcuts_bridge
            .bound_events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|(s, count)| s == sess.as_str() && *count == 1);
        if !bound_ok {
            return Err((
                "shortcuts-bridge-missing-bind".to_owned(),
                "GlobalShortcutsBridge::on_shortcuts_bound was not invoked".to_owned(),
            ));
        }
        Ok(())
    }

    fn close_and_verify_shortcuts(
        &self,
        rt: &tokio::runtime::Runtime,
        sess_path: &str,
    ) -> Result<(), (String, String)> {
        let closed = rt.block_on(self.shortcuts_sessions.close_session(
            sess_path,
            false,
            HashMap::new(),
        ));
        if !closed || self.shortcuts_backend.active_session_count() != 0 {
            return Err((
                "shortcuts-close-leak".to_owned(),
                format!(
                    "close failed or leaked (closed={closed}, active={})",
                    self.shortcuts_backend.active_session_count()
                ),
            ));
        }
        let close_logged = self
            .shortcuts_bridge
            .closed_events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|s| s == sess_path);
        if !close_logged {
            return Err((
                "shortcuts-bridge-missing-close".to_owned(),
                "GlobalShortcutsBridge::on_session_closed was not invoked".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn screencast_lifecycle(
        &mut self,
        rt: &tokio::runtime::Runtime,
        spec: ScreenCastSpec,
    ) -> Result<(), (String, String)> {
        self.screencast_picker
            .accept
            .store(spec.picker_accepts, Ordering::Release);
        self.screencast_picker
            .persist
            .store(spec.persist, Ordering::Release);
        let sess = self.create_screencast_session(rt, spec.slot)?;
        let using_restore = self.select_screencast_sources(&sess, spec.picker_accepts)?;
        self.start_and_close_screencast(rt, &sess, (spec, using_restore))
    }

    fn create_screencast_session(
        &mut self,
        rt: &tokio::runtime::Runtime,
        slot: u8,
    ) -> Result<OwnedObjectPath, (String, String)> {
        let req = self.next_path("request", "sca");
        let sess = self.next_path("session", &format!("sc{slot}"));
        let (code, _) = rt.block_on(self.screencast_backend.create_session(
            None,
            Some(":1.300".to_owned()),
            req,
            sess.clone(),
            "org.kylver.cast".to_owned(),
            HashMap::new(),
        ));
        expect_code(code, PORTAL_RESPONSE_SUCCESS, "screencast-create")?;
        if self.screencast_backend.session_phase(sess.as_str()) != Some(ScreenCastPhase::Created) {
            return Err((
                "screencast-create-phase".to_owned(),
                "expected Created phase after create_session".to_owned(),
            ));
        }
        Ok(sess)
    }

    fn select_screencast_sources(
        &mut self,
        sess: &OwnedObjectPath,
        picker_accepts: bool,
    ) -> Result<bool, (String, String)> {
        let req = self.next_path("request", "scb");
        let mut opts = HashMap::new();
        opts.insert("types".to_owned(), OwnedValue::from(3_u32));
        opts.insert("persist_mode".to_owned(), OwnedValue::from(2_u32));
        let using_restore = !picker_accepts && self.last_sc_restore_token.is_some();
        if let Some(ref tok) = self.last_sc_restore_token
            && using_restore
        {
            opts.insert(
                "restore_token".to_owned(),
                OwnedValue::from(Str::from(tok.clone())),
            );
        }
        let (s_code, _) = self.screencast_backend.select_sources(
            Some(":1.300"),
            &req,
            sess,
            "org.kylver.cast",
            &opts,
        );
        expect_code(s_code, PORTAL_RESPONSE_SUCCESS, "screencast-select")?;
        if self.screencast_backend.session_phase(sess.as_str())
            != Some(ScreenCastPhase::SourcesSelected)
        {
            return Err((
                "screencast-select-phase".to_owned(),
                "expected SourcesSelected phase".to_owned(),
            ));
        }
        let (dup, _) = self.screencast_backend.select_sources(
            Some(":1.300"),
            &req,
            sess,
            "org.kylver.cast",
            &opts,
        );
        expect_code(dup, PORTAL_RESPONSE_OTHER, "screencast-double-select")?;
        Ok(using_restore)
    }

    fn start_and_close_screencast(
        &mut self,
        rt: &tokio::runtime::Runtime,
        sess: &OwnedObjectPath,
        (spec, using_restore): (ScreenCastSpec, bool),
    ) -> Result<(), (String, String)> {
        let req = self.next_path("request", "scc");
        let stopped_before = self.screencast_stopped_streams.load(Ordering::Acquire);
        let (st_code, st_res) = rt.block_on(self.screencast_backend.start(
            PortalCallContext::local_caller(":1.300"),
            req,
            sess.clone(),
            "org.kylver.cast".to_owned(),
            String::new(),
            HashMap::new(),
        ));
        let expect_started = spec.picker_accepts || using_restore;
        if expect_started {
            self.verify_started_screencast(sess.as_str(), (st_code, &st_res), spec.persist)?;
        } else {
            expect_code(st_code, PORTAL_RESPONSE_CANCELLED, "screencast-cancel")?;
        }
        let _ = rt.block_on(self.screencast_sessions.close_session(
            sess.as_str(),
            false,
            HashMap::new(),
        ));
        if expect_started {
            let stopped_after = self.screencast_stopped_streams.load(Ordering::Acquire);
            if stopped_after != stopped_before + 1 {
                return Err((
                    "screencast-close-did-not-stop-stream".to_owned(),
                    format!("stopped_streams {stopped_before} -> {stopped_after}"),
                ));
            }
        }
        Ok(())
    }

    fn verify_started_screencast(
        &mut self,
        sess_path: &str,
        (st_code, st_res): (u32, &HashMap<String, OwnedValue>),
        persist: bool,
    ) -> Result<(), (String, String)> {
        expect_code(st_code, PORTAL_RESPONSE_SUCCESS, "screencast-start")?;
        let phase_ok =
            self.screencast_backend.session_phase(sess_path) == Some(ScreenCastPhase::Started);
        if !phase_ok || !st_res.contains_key("streams") {
            return Err((
                "screencast-start-accepted".to_owned(),
                "accepted start missing streams or Started phase".to_owned(),
            ));
        }
        if let Some(tok_val) = st_res.get("restore_token")
            && let Ok(tok_str) = <&str>::try_from(tok_val)
        {
            self.last_sc_restore_token = Some(tok_str.to_owned());
        } else if persist {
            return Err((
                "screencast-missing-restore-token".to_owned(),
                "persist=true accepted start did not return restore_token".to_owned(),
            ));
        }
        Ok(())
    }
}

fn build_shortcut_payload(spec: ShortcutsSpec) -> Vec<(String, HashMap<String, OwnedValue>)> {
    let mut props = HashMap::new();
    props.insert(
        "description".to_owned(),
        OwnedValue::from(Str::from("Push to talk")),
    );
    let trigger = if spec.invalid_trigger {
        "Ctrl++A"
    } else {
        "Ctrl+Alt+M"
    };
    props.insert(
        "preferred_trigger".to_owned(),
        OwnedValue::from(Str::from(trigger)),
    );
    let mut raw = vec![("ptt".to_owned(), props.clone())];
    if spec.duplicate_id {
        raw.push(("ptt".to_owned(), props));
    }
    raw
}

fn expect_code(actual: u32, expected: u32, label: &str) -> Result<(), (String, String)> {
    if actual != expected {
        return Err((
            label.to_owned(),
            format!("expected response code {expected}, got {actual}"),
        ));
    }
    Ok(())
}
