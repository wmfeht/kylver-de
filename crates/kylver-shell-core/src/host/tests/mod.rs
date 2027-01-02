// SPDX-License-Identifier: MIT

use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::os::fd::BorrowedFd;
use std::path::{Path, PathBuf};

use calloop::channel::Event as ChannelEvent;
use calloop::generic::Generic;
use calloop::{EventLoop, Interest, Mode, PostAction};
use kylver_luau::ExtensionStatus;
use kylver_protocol::ipc::SyncCommand;
use kylver_protocol::shm_ring::FrameCommitMeta;
use kylver_services::{BarDisplayMode, IdleNotificationKind, PlaybackStatus, SessionPowerAction};
use wayland_client::Connection;
use wayland_client::backend::ObjectId;

use crate::luau_host::{LUAU_MODAL_SURFACE_ID, LUAU_PANEL_SURFACE_ID};
use crate::overlay_host::{TOOLTIP_OFFSET_PX, compute_request_tooltip_rect};
use crate::signals::ShutdownSignalWatcher;
use crate::surface::{
    CAPTURE_OVERLAY_SURFACE_ID, DpmsMode, HDR_POPOVER_SURFACE_ID, OutputChangeEvent, PanelBlurRect,
    PanelImeState, PanelRole, SurfaceLayer, TOOLTIP_SURFACE_ID,
};
use crate::wayland::{KeyRepeatInfo, WaylandEvent, WaylandShellState};

use super::activity::initial_activity_service_readiness;
use super::commands::parse_command_args;
use super::event_loop::{register_a11y_source, register_signal_source, run_event_loop};
use super::launch::{AppCommand, build_detached_app_command, build_scoped_desktop_app_command};
use super::network::{parse_nmcli_saved_profiles, read_iface_mac_address, read_resolv_conf_dns};
use super::transport::PanelRequest;

use std::collections::{HashMap, VecDeque};

use rune::{Color, Cx, El, Key, el, text};

use super::*;
use crate::cutout::NotchSpec;
use crate::overlay_host::{
    BarSection, BarWidgetAnchor, TOOLTIP_INITIAL_DELAY, TOOLTIP_WARM_WINDOW,
    TOOLTIP_WATCHDOG_INTERVAL, TooltipRequest,
};
use crate::panel_runtime::RunePanelComponent;
use crate::surface::SurfaceSpec;

type RecordedInputRegion = (String, Option<Vec<(i32, i32, i32, i32)>>);

#[derive(Default)]
struct MockRecords {
    created_panels: Vec<String>,
    created_panel_outputs: Vec<(String, Option<u32>)>,
    destroyed_panels: Vec<String>,
    ring_attachments: Vec<String>,
    commits: Vec<(String, FrameCommitMeta)>,
    geometries: Vec<(String, (i32, i32, u32, u32))>,
    exclusive_zones: Vec<(String, Option<(BarEdge, u32)>)>,
    keyboard_modes: Vec<(String, KeyboardMode)>,
    protections: Vec<(String, bool)>,
    legacy_manager: bool,
    fail_next_create_panel: bool,
    visibilities: Vec<(String, bool)>,
    panel_events: Vec<(String, String)>,
    input_regions: Vec<RecordedInputRegion>,
    shell_replies: Vec<(u32, bool, String)>,
    capture_requests: Vec<(String, String)>,
    quit_session_calls: usize,
    night_light_calls: Vec<(bool, u32, String)>,
    dpms_calls: Vec<(DpmsMode, Option<String>)>,
    lock_calls: usize,
    keyboard_layout_switches: Vec<i32>,
    keyboard_layout_indices: Vec<u32>,
    activity_snapshots: Vec<String>,
    app_catalogs: Vec<String>,
    idle_timeouts: Vec<(IdleNotificationKind, u32)>,
    cleared_idle_timeouts: Vec<IdleNotificationKind>,
    text_input_syncs: Vec<PanelImeState>,
    blur_rects: Vec<(String, PanelBlurRect)>,
    window_hdr_sets: Vec<(u64, String)>,
    window_hdr_saves: Vec<(u64, String, String, bool)>,
    window_hdr_resets: Vec<(u64, bool)>,
    output_hdr_sets: Vec<(String, String)>,
    output_hdr_enabled: Vec<(String, bool)>,
    output_hdr_confirms: Vec<(String, bool)>,
    hdr_ab_compares: Vec<(u64, bool)>,
    launch_desktop_app_results: Vec<(u64, bool, String)>,
    focused_windows: Vec<u64>,
    paste_windows: Vec<u64>,
    fail_paste_window: bool,
}

struct MockPanelHandle {
    panel_id: String,
    surface_key: SurfaceKey,
    records: Arc<Mutex<MockRecords>>,
}

impl PanelTransport for MockPanelHandle {
    fn surface_key(&self) -> SurfaceKey {
        self.surface_key.clone()
    }

    fn attach_ring(&self, _memfd: BorrowedFd<'_>, _byte_size: u32) {
        self.records
            .lock()
            .expect("records lock")
            .ring_attachments
            .push(self.panel_id.clone());
    }

    fn set_geometry(&self, (x, y, width, height): (i32, i32, u32, u32)) {
        self.records
            .lock()
            .expect("records lock")
            .geometries
            .push((self.panel_id.clone(), (x, y, width, height)));
    }

    fn set_exclusive_zone(&self, zone: Option<(BarEdge, u32)>) {
        self.records
            .lock()
            .expect("records lock")
            .exclusive_zones
            .push((self.panel_id.clone(), zone));
    }

    fn set_keyboard_interactivity(&self, mode: KeyboardMode) {
        let mut records = self.records.lock().expect("records lock");
        records.keyboard_modes.push((self.panel_id.clone(), mode));
        records
            .panel_events
            .push((self.panel_id.clone(), format!("kb:{mode:?}")));
    }

    fn set_protected(&self, protected: bool) -> bool {
        let mut records = self.records.lock().expect("records lock");
        if records.legacy_manager {
            return false;
        }
        records.protections.push((self.panel_id.clone(), protected));
        true
    }

    fn set_visible(&self, visible: bool) {
        let mut records = self.records.lock().expect("records lock");
        records.visibilities.push((self.panel_id.clone(), visible));
        records
            .panel_events
            .push((self.panel_id.clone(), format!("visible:{visible}")));
    }

    fn set_input_region(&self, rects: Option<&[(i32, i32, i32, i32)]>) {
        self.records
            .lock()
            .expect("records lock")
            .input_regions
            .push((
                self.panel_id.clone(),
                rects.map(<[(i32, i32, i32, i32)]>::to_vec),
            ));
    }

    fn set_blur_rect(&self, rect: PanelBlurRect) {
        let mut records = self.records.lock().expect("records lock");
        records.blur_rects.push((self.panel_id.clone(), rect));
        records
            .panel_events
            .push((self.panel_id.clone(), format!("blur:{}", rect.width)));
    }

    fn commit_frame(&self, meta: &FrameCommitMeta) {
        let mut records = self.records.lock().expect("records lock");
        records.commits.push((self.panel_id.clone(), *meta));
        records
            .panel_events
            .push((self.panel_id.clone(), format!("commit:{}", meta.frame_seq)));
    }
}

impl Drop for MockPanelHandle {
    fn drop(&mut self) {
        self.records
            .lock()
            .expect("records lock")
            .destroyed_panels
            .push(self.panel_id.clone());
    }
}

struct MockHostTransport {
    next_surface_id: u64,
    events: VecDeque<WaylandEvent>,
    surface_to_panel: HashMap<SurfaceKey, String>,
    repeat_info: KeyRepeatInfo,
    quit_session_supported: bool,
    records: Arc<Mutex<MockRecords>>,
}

impl MockHostTransport {
    fn new() -> (Self, Arc<Mutex<MockRecords>>) {
        let records = Arc::new(Mutex::new(MockRecords::default()));
        (
            Self {
                next_surface_id: 1,
                events: VecDeque::new(),
                surface_to_panel: HashMap::new(),
                repeat_info: KeyRepeatInfo {
                    rate_hz: 20,
                    delay_ms: 50,
                },
                quit_session_supported: true,
                records: Arc::clone(&records),
            },
            records,
        )
    }

    fn push_event(&mut self, event: WaylandEvent) {
        self.events.push_back(event);
    }

    fn register_wayland_surface(&mut self, surface_id: ObjectId, panel_id: impl Into<String>) {
        self.surface_to_panel
            .insert(SurfaceKey::Wayland(surface_id), panel_id.into());
    }
}

impl HostTransport for MockHostTransport {
    fn drain_events(&mut self) -> Vec<WaylandEvent> {
        self.events.drain(..).collect()
    }

    fn panel_id_for_surface(&self, surface_key: &SurfaceKey) -> Option<&str> {
        self.surface_to_panel.get(surface_key).map(String::as_str)
    }

    fn unregister_surface(&mut self, surface_key: &SurfaceKey) {
        self.surface_to_panel.remove(surface_key);
    }

    fn repeat_info(&self) -> KeyRepeatInfo {
        self.repeat_info
    }

    fn create_panel(
        &mut self,
        PanelRequest {
            panel_id,
            output_global_name,
            ..
        }: PanelRequest,
    ) -> Result<Box<dyn PanelTransport>, WaylandClientError> {
        {
            let mut rec = self.records.lock().expect("records lock");
            if rec.fail_next_create_panel {
                rec.fail_next_create_panel = false;
                return Err(WaylandClientError::MissingGlobal {
                    global: "wl_output",
                });
            }
        }
        let key = SurfaceKey::Mock(self.next_surface_id);
        self.next_surface_id += 1;
        self.surface_to_panel.insert(key.clone(), panel_id.clone());
        {
            let mut rec = self.records.lock().expect("records lock");
            rec.created_panels.push(panel_id.clone());
            rec.created_panel_outputs
                .push((panel_id.clone(), output_global_name));
        }
        Ok(Box::new(MockPanelHandle {
            panel_id,
            surface_key: key,
            records: Arc::clone(&self.records),
        }))
    }

    fn switch_workspace(&self, _workspace_id: u32) {}
    fn cycle_layout(&self) {}
    fn set_layout(&self, _layout_id: &str) {}
    fn focus_window(&self, window_id: u64) {
        self.records
            .lock()
            .expect("records lock")
            .focused_windows
            .push(window_id);
    }
    fn retry_resume_window(&self, _window_id: u64) -> bool {
        true
    }
    fn paste_window(&self, window_id: u64) -> bool {
        let mut rec = self.records.lock().expect("records lock");
        rec.paste_windows.push(window_id);
        !rec.fail_paste_window
    }
    fn close_window(&self, _window_id: u64) {}
    fn toggle_float(&self, _window_id: u64) {}
    fn reload_theme(&self) {}

    fn shell_reply(&self, seq: u32, ok: bool, json_payload: &str) {
        self.records
            .lock()
            .expect("records lock")
            .shell_replies
            .push((seq, ok, json_payload.to_owned()));
    }

    fn capture_request(&self, action: &str, args_json: &str) {
        self.records
            .lock()
            .expect("records lock")
            .capture_requests
            .push((action.to_owned(), args_json.to_owned()));
    }

    fn quit_session(&self) -> bool {
        self.records
            .lock()
            .expect("records lock")
            .quit_session_calls += 1;
        self.quit_session_supported
    }

    fn set_night_light(&self, enabled: bool, temperature_k: u32, mode: &str) -> bool {
        self.records
            .lock()
            .expect("records lock")
            .night_light_calls
            .push((enabled, temperature_k, mode.to_owned()));
        true
    }

    fn set_dpms(&self, mode: DpmsMode, output_name: Option<&str>) -> bool {
        self.records
            .lock()
            .expect("records lock")
            .dpms_calls
            .push((mode, output_name.map(str::to_owned)));
        true
    }

    fn request_lock(&self) -> bool {
        self.records.lock().expect("records lock").lock_calls += 1;
        true
    }

    fn switch_keyboard_layout(&mut self, delta: i32) -> bool {
        self.records
            .lock()
            .expect("records lock")
            .keyboard_layout_switches
            .push(delta);
        true
    }

    fn set_keyboard_layout_index(&mut self, index: u32) -> bool {
        self.records
            .lock()
            .expect("records lock")
            .keyboard_layout_indices
            .push(index);
        true
    }

    fn sync_activity_snapshot(&self, json_payload: &str) -> bool {
        self.records
            .lock()
            .expect("records lock")
            .activity_snapshots
            .push(json_payload.to_owned());
        true
    }

    fn sync_app_catalog_fd(&self, memfd: BorrowedFd<'_>, byte_size: u32) -> bool {
        use std::io::Read as _;
        let owned = memfd.try_clone_to_owned().expect("clone catalog memfd");
        let mut file = File::from(owned);
        file.seek(SeekFrom::Start(0)).expect("rewind catalog memfd");
        let mut buf = vec![0_u8; byte_size as usize];
        file.read_exact(&mut buf).expect("read catalog memfd bytes");
        let json = String::from_utf8(buf).expect("valid utf8 catalog json");
        self.records
            .lock()
            .expect("records lock")
            .app_catalogs
            .push(json);
        true
    }

    fn register_idle_timeout(&mut self, kind: IdleNotificationKind, timeout_ms: u32) -> bool {
        self.records
            .lock()
            .expect("records lock")
            .idle_timeouts
            .push((kind, timeout_ms));
        true
    }

    fn clear_idle_timeout(&mut self, kind: IdleNotificationKind) {
        self.records
            .lock()
            .expect("records lock")
            .cleared_idle_timeouts
            .push(kind);
    }

    fn sync_text_input(
        &mut self,
        enabled: bool,
        secure: bool,
        cursor_rect: Option<[i32; 4]>,
    ) -> bool {
        self.records
            .lock()
            .expect("records lock")
            .text_input_syncs
            .push(PanelImeState {
                enabled,
                secure,
                cursor_rect,
            });
        true
    }

    fn set_window_hdr(&self, window_id: u64, patch_json: &str) -> bool {
        self.records
            .lock()
            .expect("records lock")
            .window_hdr_sets
            .push((window_id, patch_json.to_owned()));
        true
    }

    fn save_window_hdr(
        &self,
        window_id: u64,
        scope: &str,
        label: &str,
        output_scoped: bool,
    ) -> bool {
        self.records
            .lock()
            .expect("records lock")
            .window_hdr_saves
            .push((window_id, scope.to_owned(), label.to_owned(), output_scoped));
        true
    }

    fn reset_window_hdr(&self, window_id: u64, delete_saved: bool) -> bool {
        self.records
            .lock()
            .expect("records lock")
            .window_hdr_resets
            .push((window_id, delete_saved));
        true
    }

    fn set_output_hdr(&self, output_name: &str, patch_json: &str) -> bool {
        self.records
            .lock()
            .expect("records lock")
            .output_hdr_sets
            .push((output_name.to_owned(), patch_json.to_owned()));
        true
    }

    fn set_output_hdr_enabled(&self, output_name: &str, enabled: bool) -> bool {
        self.records
            .lock()
            .expect("records lock")
            .output_hdr_enabled
            .push((output_name.to_owned(), enabled));
        true
    }

    fn confirm_output_hdr(&self, output_name: &str, keep: bool) -> bool {
        self.records
            .lock()
            .expect("records lock")
            .output_hdr_confirms
            .push((output_name.to_owned(), keep));
        true
    }

    fn set_hdr_ab_compare(&self, window_id: u64, bypass: bool) -> bool {
        self.records
            .lock()
            .expect("records lock")
            .hdr_ab_compares
            .push((window_id, bypass));
        true
    }

    fn launch_desktop_app_result(&self, request_id: u64, ok: bool, error_message: &str) -> bool {
        self.records
            .lock()
            .expect("records lock")
            .launch_desktop_app_results
            .push((request_id, ok, error_message.to_owned()));
        true
    }
}

#[derive(Default)]
struct MockPanelState {
    label: String,
    commands: Vec<String>,
    key_hits: usize,
}

fn mock_panel_view(state: &MockPanelState, _cx: &mut Cx<MockPanelState>) -> El {
    el().w_full()
        .h_full()
        .child(text(&state.label).color(Color::WHITE))
}

fn build_mock_panel(spec: SurfaceSpec, label: &str) -> Box<dyn PanelDriver> {
    let panel = RunePanelComponent::new(
        spec,
        MockPanelState {
            label: label.to_owned(),
            commands: Vec::new(),
            key_hits: 0,
        },
        mock_panel_view,
    )
    .expect("build mock rune panel")
    .with_on_key(|s, _ev, _tx| {
        s.key_hits += 1;
        true
    })
    .with_on_command(|s, action, args, _disp| {
        s.commands.push(format!("{action}:{args:?}"));
        s.label = format!("cmd:{action}");
        Ok(serde_json::json!({ "handled": action, "args": args }))
    });
    Box::new(panel)
}

fn new_test_host(
    cutouts: DisplayCutouts,
) -> (HostRuntime<MockHostTransport>, Arc<Mutex<MockRecords>>) {
    new_test_host_with_hub(
        ServiceHub::offline(),
        cutouts,
        PathBuf::from("/tmp/stay-awake"),
    )
}

fn default_test_bar_factory() -> crate::host::BarDriverFactory {
    Box::new(|out, _disp| {
        let spec = SurfaceSpec::bar(format!("bar:{}", out.connector_name), BarEdge::Top, 30.0);
        Ok(build_mock_panel(spec, &out.connector_name))
    })
}

fn new_test_host_with_hub(
    hub: ServiceHub,
    cutouts: DisplayCutouts,
    stay_awake_path: PathBuf,
) -> (HostRuntime<MockHostTransport>, Arc<Mutex<MockRecords>>) {
    let snap = Arc::new(hub.snapshot());
    let slices = snap.slices;
    let idle_daemon = IdleDaemon::new(&snap.config.idle, stay_awake_path);
    let (transport, records) = MockHostTransport::new();
    let runtime = HostRuntime {
        observation: None,
        a11y_wake: None,
        hub,
        wayland: transport,
        dispatcher: ShellDispatcher::noop(),
        sync_reply_tx: None,
        clipboard_reply_tx: None,
        clipboard_copy_seq: 0,
        launch_reply_tx: None,
        launch_seq: 0,
        pin_result_seq: 0,
        bar_factory: Some(default_test_bar_factory()),
        luau_panel_factory: None,
        cutouts,
        bar_anchors: Arc::new(BarAnchorRegistry::new()),
        popups: Arc::new(Mutex::new(PopupCoordinator::new())),
        last_luau_popout: None,
        active_modal: ActiveModalState::new(),
        ext_configs: Arc::new(Mutex::new(std::collections::HashMap::new())),
        extensions: None,
        desktop_widgets: None,
        on_reload: None,
        tooltips: Arc::new(TooltipManager::new()),
        idle_daemon,
        launcher_panel_id: DEFAULT_LAUNCHER_PANEL_ID.to_owned(),
        launcher_provider_diagnostics: kylver_services::LauncherProviderDiagnostics::default(),
        notified_launcher_conflict_keys: std::collections::BTreeSet::new(),
        outputs: BTreeMap::new(),
        configured_geometry: BTreeMap::new(),
        panels: BTreeMap::new(),
        latest_snapshot: snap,
        snapshot_channel_active: false,
        last_slices: slices,
        last_activity_snapshot: None,
        last_app_catalog: None,
        activity_pipewire_ready: true,
        activity_media_ready: true,
        activity_tray_ready: true,
        bar_hidden: false,
        held_repeat: None,
        hovered_panel_id: None,
        hovered_panel_surface: None,
        tooltip_source_panel_id: None,
        focused_keyboard_panel: None,
        focused_ime_panel: None,
        hdr_ab_bypass_window: None,
        should_quit: false,
        session_quit_requested: false,
        settings_socket_override: None,
        settings_bin_override: None,
        launched_desktop_apps: None,
        clipboard_override: None,
        launch_override: None,
        audio_test_sound_override: None,
    };
    (runtime, records)
}

mod activity;
mod anchors;
mod bars;
mod capture;
mod commands;
mod devices;
mod ephemeral_luau_panel;
mod event_loop;
mod geometry;
mod gpu_offload;
mod idle;
mod input;
mod launcher_diagnostics;
mod lifecycle;
mod modals;
mod monitors;
mod observation;
mod panic;
mod regions;
mod semantic_actions;
mod session;
mod settings;
mod settings_app;
mod sync;
mod tooltips;

type TestHost = HostRuntime<MockHostTransport>;
type Records = Arc<Mutex<MockRecords>>;

mod hardware;
mod hdr;
mod history;
mod launch_recovery;
mod osd_outputs;
mod overview_launch;
mod stash_resume;
mod tooltip_outputs;
