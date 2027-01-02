// SPDX-License-Identifier: MIT

use std::{
    fs::File,
    io::{ErrorKind, Write},
    os::{fd::AsFd, unix::net::UnixStream},
    sync::Arc,
    time::Duration,
};

use kylver_compositor::{
    monitors::MonitorConfigStore,
    night_light::NightLightManager,
    presentation::{
        CLOCK_MONOTONIC_ID, DrmVBlankSample, FrameContents, MAX_OUTPUT_EVIDENCE_HISTORY,
        PendingPresentationFeedbacks, PresentationEvidenceTracker, compose_presentation_flags,
        compute_presentation_refresh, drm_vblank_seq_after, drm_vblank_seq_at_least,
        mode_frame_interval, surface_content_type, surface_presentation_hint,
        surface_wants_async_flip,
    },
    state::{ClientState, KylverState},
};
use kylver_core::{Action, OutputId, Size, WindowId};
use rustix::fs::{MemfdFlags, memfd_create};
use serde::{Deserialize, Serialize};
use smithay::reexports::{
    wayland_protocols::wp::{
        content_type::v1::server::wp_content_type_v1 as srv_ct,
        tearing_control::v1::server::{
            wp_tearing_control_manager_v1 as srv_tc_mgr, wp_tearing_control_v1 as srv_tc,
        },
    },
    wayland_server::{Display, protocol::wl_surface::WlSurface as ServerSurface},
};
use wayland_client::{
    Connection, EventQueue, QueueHandle, WEnum,
    backend::WaylandError,
    delegate_dispatch, delegate_noop,
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_output::WlOutput,
        wl_registry::{self, WlRegistry},
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::{
    wp::{
        content_type::v1::client::{
            wp_content_type_manager_v1::WpContentTypeManagerV1,
            wp_content_type_v1::{self, WpContentTypeV1},
        },
        presentation_time::client::{
            wp_presentation::{self, WpPresentation},
            wp_presentation_feedback::{self, WpPresentationFeedback},
        },
        tearing_control::v1::client::{
            wp_tearing_control_manager_v1::WpTearingControlManagerV1,
            wp_tearing_control_v1::{self, WpTearingControlV1},
        },
    },
    xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::XdgToplevel,
        xdg_wm_base::{self, XdgWmBase},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameSpec {
    pub direct_scanout: bool,
    pub async_flip: bool,
    pub has_hw_meta: bool,
    pub vrr: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContentTypeArg {
    None,
    Photo,
    Video,
    Game,
}

impl ContentTypeArg {
    fn to_client(self) -> wp_content_type_v1::Type {
        match self {
            Self::None => wp_content_type_v1::Type::None,
            Self::Photo => wp_content_type_v1::Type::Photo,
            Self::Video => wp_content_type_v1::Type::Video,
            Self::Game => wp_content_type_v1::Type::Game,
        }
    }

    fn to_server(self) -> srv_ct::Type {
        match self {
            Self::None => srv_ct::Type::None,
            Self::Photo => srv_ct::Type::Photo,
            Self::Video => srv_ct::Type::Video,
            Self::Game => srv_ct::Type::Game,
        }
    }
}

use crate::wayland_output_color::wire::{
    HandleEvent as HandlePresEvent, TestDispatch as PresDispatch,
};

#[derive(Clone, Copy, Debug, Default)]
struct FeedbackOutcome {
    sync_outputs: usize,
    presented_seq: Option<u64>,
    presented_flags: Option<u32>,
    discarded: bool,
}

impl FeedbackOutcome {
    fn matches_presented(self, seq: u64, expected_flags: u32) -> bool {
        self.sync_outputs > 0
            && self.presented_seq == Some(seq)
            && self.presented_flags == Some(expected_flags)
    }
}

#[derive(Default)]
struct PresClientData {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    presentation: Option<WpPresentation>,
    tearing_mgr: Option<WpTearingControlManagerV1>,
    content_type_mgr: Option<WpContentTypeManagerV1>,
    outputs: Vec<WlOutput>,
    clock_id: Option<u32>,
    feedbacks: Vec<FeedbackOutcome>,
}

delegate_dispatch!(PresClientData: [WlRegistry: ()] => PresDispatch);
delegate_dispatch!(PresClientData: [XdgWmBase: ()] => PresDispatch);
delegate_dispatch!(PresClientData: [XdgSurface: ()] => PresDispatch);
delegate_dispatch!(PresClientData: [WpPresentation: ()] => PresDispatch);
delegate_dispatch!(PresClientData: [WpPresentationFeedback: usize] => PresDispatch);
delegate_noop!(PresClientData: ignore WlCompositor);
delegate_noop!(PresClientData: ignore WlSurface);
delegate_noop!(PresClientData: ignore WlShm);
delegate_noop!(PresClientData: ignore WlShmPool);
delegate_noop!(PresClientData: ignore WlBuffer);
delegate_noop!(PresClientData: ignore WlOutput);
delegate_noop!(PresClientData: ignore XdgToplevel);
delegate_noop!(PresClientData: ignore WpTearingControlManagerV1);
delegate_noop!(PresClientData: ignore WpTearingControlV1);
delegate_noop!(PresClientData: ignore WpContentTypeManagerV1);
delegate_noop!(PresClientData: ignore WpContentTypeV1);

impl HandlePresEvent<WlRegistry> for PresClientData {
    fn handle(
        &mut self,
        ev: wl_registry::Event,
        (): &(),
        (reg, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_compositor" => self.compositor = Some(reg.bind(name, version.min(6), qh, ())),
                "wl_shm" => self.shm = Some(reg.bind(name, version.min(1), qh, ())),
                "xdg_wm_base" => self.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
                "wl_output" => self.outputs.push(reg.bind(name, version.min(4), qh, ())),
                "wp_presentation" => {
                    self.presentation = Some(reg.bind(name, version.min(2), qh, ()));
                }
                "wp_tearing_control_manager_v1" => {
                    self.tearing_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "wp_content_type_manager_v1" => {
                    self.content_type_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl HandlePresEvent<XdgWmBase> for PresClientData {
    fn handle(
        &mut self,
        ev: xdg_wm_base::Event,
        (): &(),
        (wm, _): (&XdgWmBase, &QueueHandle<Self>),
    ) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

impl HandlePresEvent<XdgSurface> for PresClientData {
    fn handle(
        &mut self,
        ev: xdg_surface::Event,
        (): &(),
        (xdg, _): (&XdgSurface, &QueueHandle<Self>),
    ) {
        if let xdg_surface::Event::Configure { serial } = ev {
            xdg.ack_configure(serial);
        }
    }
}

impl HandlePresEvent<WpPresentation> for PresClientData {
    fn handle(
        &mut self,
        ev: wp_presentation::Event,
        (): &(),
        _: (&WpPresentation, &QueueHandle<Self>),
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = ev {
            self.clock_id = Some(clk_id);
        }
    }
}

impl HandlePresEvent<WpPresentationFeedback, usize> for PresClientData {
    fn handle(
        &mut self,
        ev: wp_presentation_feedback::Event,
        &slot: &usize,
        _: (&WpPresentationFeedback, &QueueHandle<Self>),
    ) {
        let Some(rec) = self.feedbacks.get_mut(slot) else {
            return;
        };
        match ev {
            wp_presentation_feedback::Event::SyncOutput { .. } => rec.sync_outputs += 1,
            wp_presentation_feedback::Event::Presented {
                seq_hi,
                seq_lo,
                flags,
                ..
            } => {
                rec.presented_seq = Some((u64::from(seq_hi) << 32) | u64::from(seq_lo));
                rec.presented_flags = Some(match flags {
                    WEnum::Value(k) => k.bits(),
                    WEnum::Unknown(v) => v,
                });
            }
            wp_presentation_feedback::Event::Discarded => rec.discarded = true,
            _ => {}
        }
    }
}

struct MappedSurface {
    surface: WlSurface,
    xdg: XdgSurface,
    toplevel: XdgToplevel,
    _pool: WlShmPool,
    buffer: WlBuffer,
    _backing: File,
    tearing: Option<WpTearingControlV1>,
    content_type: Option<WpContentTypeV1>,
    mapped: bool,
    pending_hint_async: Option<bool>,
    committed_hint_async: bool,
    pending_ct: Option<ContentTypeArg>,
    committed_ct: ContentTypeArg,
    queued_feedback_slots: Vec<usize>,
    _feedback_proxies: Vec<WpPresentationFeedback>,
}

impl MappedSurface {
    fn commit(&mut self) {
        self.surface.commit();
        if let Some(h) = self.pending_hint_async.take() {
            self.committed_hint_async = h;
        }
        if let Some(ct) = self.pending_ct.take() {
            self.committed_ct = ct;
        }
    }

    fn destroy_all(self) -> Vec<usize> {
        if let Some(tc) = self.tearing {
            tc.destroy();
        }
        if let Some(ct) = self.content_type {
            ct.destroy();
        }
        self.toplevel.destroy();
        self.xdg.destroy();
        self.surface.destroy();
        self.queued_feedback_slots
    }
}

struct ClientSession {
    conn: Connection,
    queue: EventQueue<PresClientData>,
    data: PresClientData,
}

impl ClientSession {
    fn connect(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> Result<Self, String> {
        let conn = connect_socket(display)?;
        let mut queue = conn.new_event_queue::<PresClientData>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut data = PresClientData::default();
        pump_session(display, state, (&conn, &mut queue, &mut data));
        Ok(Self { conn, queue, data })
    }

    fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        pump_session(
            display,
            state,
            (&self.conn, &mut self.queue, &mut self.data),
        );
    }
}

pub(super) struct WaylandPresHarness {
    display: Display<KylverState>,
    state: KylverState,
    output_id: OutputId,
    client: ClientSession,
    win: Option<MappedSurface>,
    next_seq: u64,
    fullscreen: bool,
    evidence: PresentationEvidenceTracker,
    pub(super) presented_count: usize,
    pub(super) discarded_count: usize,
}

impl WaylandPresHarness {
    pub(super) fn new() -> Result<Self, String> {
        let mut display: Display<KylverState> =
            Display::new().map_err(|e| format!("Display::new failed: {e}"))?;
        let mut state = KylverState::new(
            display.handle(),
            "kylver-tear-pres-sync".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .map_err(|e| format!("KylverState::new failed: {e}"))?;
        state.monitor_store = MonitorConfigStore::in_memory();
        state.night_light = NightLightManager::in_memory();
        let output_id = state
            .primary_output()
            .ok_or_else(|| "missing primary output".to_owned())?
            .id;

        let client = ClientSession::connect(&mut display, &mut state)?;
        if client.data.clock_id != Some(CLOCK_MONOTONIC_ID) {
            return Err(format!(
                "wp_presentation clock_id {:?} != CLOCK_MONOTONIC ({CLOCK_MONOTONIC_ID})",
                client.data.clock_id
            ));
        }

        let mut harness = Self {
            display,
            state,
            output_id,
            client,
            win: None,
            next_seq: 1,
            fullscreen: false,
            evidence: PresentationEvidenceTracker::new(),
            presented_count: 0,
            discarded_count: 0,
        };
        harness.ensure_mapped_surface()?;
        Ok(harness)
    }

    fn pump(&mut self) {
        self.client.pump(&mut self.display, &mut self.state);
    }

    fn server_surface(&self) -> Option<(WindowId, ServerSurface)> {
        self.state
            .windows
            .iter()
            .find_map(|(&id, w)| w.wl_surface().map(|s| (id, s)))
    }

    fn ensure_mapped_surface(&mut self) -> Result<(), String> {
        if let Some(w) = self.win.as_mut() {
            if !w.mapped {
                w.surface.attach(Some(&w.buffer), 0, 0);
                w.surface.damage_buffer(0, 0, 64, 64);
                w.commit();
                w.mapped = true;
                self.pump();
            }
            return Ok(());
        }
        let comp = self
            .client
            .data
            .compositor
            .clone()
            .ok_or_else(|| "missing wl_compositor".to_owned())?;
        let shm = self
            .client
            .data
            .shm
            .clone()
            .ok_or_else(|| "missing wl_shm".to_owned())?;
        let wm = self
            .client
            .data
            .wm_base
            .clone()
            .ok_or_else(|| "missing xdg_wm_base".to_owned())?;
        let qh = self.client.queue.handle();

        let surface = comp.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        surface.commit();
        self.pump();

        let (pool, buffer, backing) = create_shm_buffer(&shm, &qh)?;
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, 64, 64);
        surface.commit();
        self.pump();

        self.win = Some(MappedSurface {
            surface,
            xdg,
            toplevel,
            _pool: pool,
            buffer,
            _backing: backing,
            tearing: None,
            content_type: None,
            mapped: true,
            pending_hint_async: None,
            committed_hint_async: false,
            pending_ct: None,
            committed_ct: ContentTypeArg::None,
            queued_feedback_slots: Vec::new(),
            _feedback_proxies: Vec::new(),
        });
        Ok(())
    }

    pub(super) fn queue_feedback(&mut self) -> Result<(), (String, String)> {
        self.ensure_mapped_surface()
            .map_err(|e| ("pres-map".to_owned(), e))?;
        let pres = self
            .client
            .data
            .presentation
            .clone()
            .expect("wp_presentation");
        let slot = self.client.data.feedbacks.len();
        self.client.data.feedbacks.push(FeedbackOutcome::default());
        let qh = self.client.queue.handle();
        if let Some(w) = self.win.as_mut() {
            let fb = pres.feedback(&w.surface, &qh, slot);
            w.queued_feedback_slots.push(slot);
            w._feedback_proxies.push(fb);
            w.commit();
        }
        self.pump();
        self.check_no_protocol_error("pres-queue-error")
    }

    pub(super) fn complete_frame(&mut self, spec: FrameSpec) -> Result<(), (String, String)> {
        let batch = PendingPresentationFeedbacks::collect_for_output(
            &self.state,
            self.output_id,
            None,
            true,
            spec.direct_scanout,
            spec.async_flip,
        );
        let collected = batch.len();
        let expected_flags =
            compose_presentation_flags(spec.has_hw_meta, spec.direct_scanout, spec.async_flip)
                .bits();
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        let ts = Duration::new(100 + seq, 123_456);
        let refresh = compute_presentation_refresh(mode_frame_interval(144_000), spec.vrr);
        let smithay_out = self
            .state
            .primary_output()
            .expect("primary output")
            .wl_output
            .clone();
        let delivered = batch.deliver(&smithay_out, ts, refresh, seq, spec.has_hw_meta);
        self.pump();

        if delivered != collected {
            return Err((
                "pres-delivered-count".to_owned(),
                format!("delivered {delivered} != collected {collected}"),
            ));
        }

        self.verify_presented_slots(seq, expected_flags)?;
        self.record_evidence(seq, ts, spec.has_hw_meta)?;
        self.check_no_protocol_error("pres-complete-error")
    }

    fn verify_presented_slots(
        &mut self,
        seq: u64,
        expected_flags: u32,
    ) -> Result<(), (String, String)> {
        let slots = match self.win.as_mut() {
            Some(w) if w.mapped => std::mem::take(&mut w.queued_feedback_slots),
            _ => return Ok(()),
        };
        for slot in slots {
            self.check_feedback_slot(slot, seq, expected_flags)?;
        }
        Ok(())
    }

    fn check_feedback_slot(
        &mut self,
        slot: usize,
        seq: u64,
        expected_flags: u32,
    ) -> Result<(), (String, String)> {
        let rec = self.client.data.feedbacks[slot];
        if rec.discarded && rec.presented_seq.is_some() {
            return Err((
                "pres-mutual-exclusion".to_owned(),
                format!("feedback {slot} received BOTH presented and discarded"),
            ));
        }
        if rec.discarded {
            self.discarded_count += 1;
            return Ok(());
        }
        if !rec.matches_presented(seq, expected_flags) {
            return Err((
                "pres-delivered-metadata".to_owned(),
                format!(
                    "feedback {slot} expected seq={seq} flags={expected_flags:#x}, got {rec:?}"
                ),
            ));
        }
        self.presented_count += 1;
        Ok(())
    }

    fn record_evidence(
        &mut self,
        seq: u64,
        ts: Duration,
        has_hw_meta: bool,
    ) -> Result<(), (String, String)> {
        let sample = DrmVBlankSample {
            vblank_seq: seq,
            vblank_ts: ts,
            has_hw_metadata: has_hw_meta,
        };
        let accepted = self
            .evidence
            .record_drm_vblank(self.output_id, sample, FrameContents::default())
            .is_some();
        if !accepted {
            return Err((
                "evidence-monotonic-accept".to_owned(),
                format!("monotonic vblank seq {seq} rejected"),
            ));
        }
        if has_hw_meta
            && self
                .evidence
                .record_drm_vblank(self.output_id, sample, FrameContents::default())
                .is_some()
        {
            return Err((
                "evidence-rejects-duplicate-seq".to_owned(),
                format!("duplicate hw vblank seq {seq} was not rejected"),
            ));
        }
        self.check_evidence_bounds(seq)
    }

    fn check_evidence_bounds(&self, seq: u64) -> Result<(), (String, String)> {
        let history_len = self.evidence.history(self.output_id).map_or(0, |h| h.len());
        if history_len > MAX_OUTPUT_EVIDENCE_HISTORY {
            return Err((
                "evidence-history-bounded".to_owned(),
                format!("history len {history_len} > {MAX_OUTPUT_EVIDENCE_HISTORY}"),
            ));
        }
        if !drm_vblank_seq_at_least(seq, seq) || !drm_vblank_seq_after(seq, seq + 1) {
            return Err((
                "evidence-vblank-order".to_owned(),
                format!("drm_vblank_seq ordering broken at seq={seq}"),
            ));
        }
        Ok(())
    }

    pub(super) fn discard_frame(&mut self) -> Result<(), (String, String)> {
        let batch = PendingPresentationFeedbacks::collect_for_output(
            &self.state,
            self.output_id,
            None,
            true,
            false,
            false,
        );
        drop(batch);
        self.pump();
        let slots = match self.win.as_mut() {
            Some(w) if w.mapped => std::mem::take(&mut w.queued_feedback_slots),
            _ => Vec::new(),
        };
        for slot in slots {
            let rec = self.client.data.feedbacks[slot];
            if !rec.discarded || rec.presented_seq.is_some() {
                return Err((
                    "pres-discard-on-drop".to_owned(),
                    format!("dropped feedback {slot} expected discarded, got {rec:?}"),
                ));
            }
            self.discarded_count += 1;
        }
        self.check_no_protocol_error("pres-discard-error")
    }

    pub(super) fn unmap_or_remap(&mut self, map: bool) -> Result<(), (String, String)> {
        if map {
            return self
                .ensure_mapped_surface()
                .map_err(|e| ("pres-remap".to_owned(), e));
        }
        if let Some(w) = self.win.as_mut()
            && w.mapped
        {
            w.surface.attach(None, 0, 0);
            w.commit();
            w.mapped = false;
            self.pump();
        }
        self.check_no_protocol_error("pres-unmap-error")
    }

    pub(super) fn destroy_surface(&mut self) -> Result<(), (String, String)> {
        let Some(w) = self.win.take() else {
            return Ok(());
        };
        let queued = w.destroy_all();
        self.pump();
        self.fullscreen = false;
        for slot in queued {
            let rec = self.client.data.feedbacks[slot];
            if rec.presented_seq.is_some() && rec.discarded {
                return Err((
                    "pres-destroy-mutual-exclusion".to_owned(),
                    format!("destroyed feedback {slot} got both presented & discarded"),
                ));
            }
        }
        self.check_no_protocol_error("pres-destroy-error")
    }

    pub(super) fn set_tearing_hint(
        &mut self,
        wants_async: bool,
        commit: bool,
    ) -> Result<(), (String, String)> {
        self.ensure_mapped_surface()
            .map_err(|e| ("tearing-map".to_owned(), e))?;
        let expected_before = self.stage_tearing_hint(wants_async);
        self.pump();
        self.assert_tearing_async(expected_before, "tearing-double-buffered")?;
        if commit {
            self.commit_active_surface();
            let expected = self.win.as_ref().is_some_and(|w| w.committed_hint_async);
            self.assert_tearing_hint_matches(expected)?;
        }
        self.check_no_protocol_error("tearing-error")
    }

    fn stage_tearing_hint(&mut self, wants_async: bool) -> bool {
        let mgr = self.client.data.tearing_mgr.clone().expect("tearing_mgr");
        let qh = self.client.queue.handle();
        let w = self.win.as_mut().expect("mapped win");
        let tc = w
            .tearing
            .get_or_insert_with(|| mgr.get_tearing_control(&w.surface, &qh, ()));
        let hint = if wants_async {
            wp_tearing_control_v1::PresentationHint::Async
        } else {
            wp_tearing_control_v1::PresentationHint::Vsync
        };
        tc.set_presentation_hint(hint);
        w.pending_hint_async = Some(wants_async);
        w.committed_hint_async
    }

    fn commit_active_surface(&mut self) {
        if let Some(w) = self.win.as_mut() {
            w.commit();
        }
        self.pump();
    }

    fn assert_tearing_async(&self, expected: bool, label: &str) -> Result<(), (String, String)> {
        if let Some((_, srv)) = self.server_surface()
            && surface_wants_async_flip(&srv) != expected
        {
            return Err((
                label.to_owned(),
                format!(
                    "expected wants_async={expected}, got {}",
                    surface_wants_async_flip(&srv)
                ),
            ));
        }
        Ok(())
    }

    fn assert_tearing_hint_matches(&self, wants_async: bool) -> Result<(), (String, String)> {
        let Some((_, srv)) = self.server_surface() else {
            return Ok(());
        };
        let actual = surface_presentation_hint(&srv);
        let expected = if wants_async {
            srv_tc::PresentationHint::Async
        } else {
            srv_tc::PresentationHint::Vsync
        };
        if actual != expected {
            return Err((
                "tearing-commit-applies".to_owned(),
                format!("expected {expected:?}, got {actual:?}"),
            ));
        }
        Ok(())
    }

    pub(super) fn destroy_tearing(&mut self) -> Result<(), (String, String)> {
        if let Some(w) = self.win.as_mut()
            && let Some(tc) = w.tearing.take()
        {
            tc.destroy();
            w.pending_hint_async = None;
            w.committed_hint_async = false;
            w.commit();
            self.pump();
            self.assert_tearing_async(false, "tearing-destroy-resets")?;
        }
        self.check_no_protocol_error("tearing-destroy-error")
    }

    pub(super) fn probe_duplicate_tearing(&mut self) -> Result<(), (String, String)> {
        let mut probe = ClientSession::connect(&mut self.display, &mut self.state)
            .map_err(|e| ("probe-conn".to_owned(), e))?;
        let qh = probe.queue.handle();
        let comp = probe.data.compositor.clone().expect("probe compositor");
        let mgr = probe.data.tearing_mgr.clone().expect("probe tearing mgr");
        let surf = comp.create_surface(&qh, ());
        let _tc1 = mgr.get_tearing_control(&surf, &qh, ());
        let _tc2 = mgr.get_tearing_control(&surf, &qh, ());
        probe.pump(&mut self.display, &mut self.state);
        let Some(err) = probe.conn.protocol_error() else {
            return Err((
                "tearing-duplicate-error".to_owned(),
                "duplicate wp_tearing_control_v1 did not trigger protocol error".to_owned(),
            ));
        };
        if err.code != srv_tc_mgr::Error::TearingControlExists as u32 {
            return Err((
                "tearing-duplicate-code".to_owned(),
                format!("expected TearingControlExists, got {err:?}"),
            ));
        }
        Ok(())
    }

    pub(super) fn set_content_type(
        &mut self,
        ct_arg: ContentTypeArg,
        commit: bool,
    ) -> Result<(), (String, String)> {
        self.ensure_mapped_surface()
            .map_err(|e| ("ct-map".to_owned(), e))?;
        let expected_before = self.stage_content_type(ct_arg);
        self.pump();
        self.assert_content_type(expected_before, "ct-double-buffered")?;
        if commit {
            self.commit_active_surface();
            self.assert_content_type(ct_arg.to_server(), "ct-commit-applies")?;
            self.assert_fullscreen_content_type(ct_arg.to_server())?;
        }
        self.check_no_protocol_error("ct-error")
    }

    fn stage_content_type(&mut self, ct_arg: ContentTypeArg) -> srv_ct::Type {
        let mgr = self.client.data.content_type_mgr.clone().expect("ct_mgr");
        let qh = self.client.queue.handle();
        let w = self.win.as_mut().expect("win");
        let ct = w
            .content_type
            .get_or_insert_with(|| mgr.get_surface_content_type(&w.surface, &qh, ()));
        ct.set_content_type(ct_arg.to_client());
        w.pending_ct = Some(ct_arg);
        w.committed_ct.to_server()
    }

    fn assert_content_type(
        &self,
        expected: srv_ct::Type,
        label: &str,
    ) -> Result<(), (String, String)> {
        if let Some((_, srv)) = self.server_surface()
            && surface_content_type(&srv) != expected
        {
            return Err((
                label.to_owned(),
                format!(
                    "expected {expected:?}, got {:?}",
                    surface_content_type(&srv)
                ),
            ));
        }
        Ok(())
    }

    fn assert_fullscreen_content_type(
        &self,
        expected: srv_ct::Type,
    ) -> Result<(), (String, String)> {
        if self.fullscreen && self.state.active_fullscreen_content_type(self.output_id) != expected
        {
            return Err((
                "ct-fullscreen-reflects".to_owned(),
                format!(
                    "active_fullscreen_content_type={:?} != {expected:?}",
                    self.state.active_fullscreen_content_type(self.output_id)
                ),
            ));
        }
        Ok(())
    }

    pub(super) fn toggle_fullscreen(&mut self) -> Result<(), (String, String)> {
        self.ensure_mapped_surface()
            .map_err(|e| ("fs-map".to_owned(), e))?;
        self.state.dispatch(Action::ToggleFullscreen);
        self.fullscreen = !self.fullscreen;
        self.pump();
        let expected = self
            .win
            .as_ref()
            .map_or(srv_ct::Type::None, |w| w.committed_ct.to_server());
        self.assert_fullscreen_content_type(expected)
    }

    fn check_no_protocol_error(&self, label: &str) -> Result<(), (String, String)> {
        if let Some(err) = self.client.conn.protocol_error() {
            return Err((label.to_owned(), format!("{err:?}")));
        }
        Ok(())
    }
}

fn connect_socket(display: &mut Display<KylverState>) -> Result<Connection, String> {
    let (server_sock, client_sock) =
        UnixStream::pair().map_err(|e| format!("UnixStream::pair: {e}"))?;
    client_sock
        .set_nonblocking(true)
        .map_err(|e| format!("nonblocking: {e}"))?;
    display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .map_err(|e| format!("insert_client: {e}"))?;
    Connection::from_socket(client_sock).map_err(|e| format!("from_socket: {e}"))
}

fn pump_session<D>(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    (conn, queue, data): (&Connection, &mut EventQueue<D>, &mut D),
) {
    for _ in 0..5 {
        let _ = allow_would_block(conn.flush());
        let _ = display.dispatch_clients(state);
        let _ = display.flush_clients();
        if let Some(guard) = conn.prepare_read() {
            let _ = allow_would_block(guard.read());
        }
        let _ = queue.dispatch_pending(data);
    }
}

fn allow_would_block<T>(res: Result<T, WaylandError>) -> Result<(), WaylandError> {
    match res {
        Ok(_) => Ok(()),
        Err(WaylandError::Io(e)) if e.kind() == ErrorKind::WouldBlock => Ok(()),
        Err(e) => Err(e),
    }
}

fn create_shm_buffer(
    shm: &WlShm,
    qh: &QueueHandle<PresClientData>,
) -> Result<(WlShmPool, WlBuffer, File), String> {
    let stride = 64 * 4;
    let len = usize::try_from(stride * 64).unwrap_or(0);
    let fd = memfd_create("tear-pres-shm", MemfdFlags::CLOEXEC)
        .map_err(|e| format!("memfd_create: {e}"))?;
    let mut file = File::from(fd);
    file.write_all(&vec![0xFFu8; len])
        .map_err(|e| format!("write shm: {e}"))?;
    let pool = shm.create_pool(file.as_fd(), stride * 64, qh, ());
    let buffer = pool.create_buffer(0, 64, 64, stride, wl_shm::Format::Argb8888, qh, ());
    Ok((pool, buffer, file))
}
