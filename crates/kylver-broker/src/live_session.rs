// SPDX-License-Identifier: MIT

pub mod atspi;
pub mod capture;
pub mod refs;
pub mod translate;
pub mod types;

pub use types::{LiveEndpoints, LiveError, LiveMuteResult, LiveOpenRequest};

use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::num::NonZeroU32;
use std::num::NonZeroU64;
use std::os::fd::AsFd;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use kylver_protocol::automation::command::{
    Act, Action, After, Desired, DesktopAction, Find, Input, Inspect, Predicate, Recipient, Scope,
    Screenshot, Selector, Sequence, Snapshot, Step, Subject, Wait, WindowAction, Within, Zoom,
};
use kylver_protocol::automation::{Delivery, ErrorCode, TargetRef};
use kylver_protocol::ipc::broker::live::{
    LIVE_MAX_DURATION_S, LiveActionResult, LiveDesktopSnapshot, LiveInputEvent,
    validate_capabilities,
};
use serde_json::{Value, json};

use crate::binding::{self, AtSpiSnapshot, GrantedWindow};
use crate::consent::live::{LiveConsentError, LiveGrantRequest, LiveShell};
use crate::images::{DeliveryRequest, ImageStore};
use crate::live_client::{
    ActivateInit, InputPerformParams, LiveClientError, LiveCompositorClient, WaitSettledParams,
};

use self::capture::{AnnotateInput, crop_png, maybe_annotate};
use self::refs::{LiveRefs, StoredCapture};
use self::translate::{
    action_result_to_json, snapshot_to_json, translate_desktop_action, translate_input_events,
    translate_window_action,
};

const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(25);
const DEFAULT_SETTLED_MS: u64 = 200;
const DEFAULT_WAIT_TIMEOUT_MS: u64 = 5000;

pub struct LiveSession {
    shell: LiveShell,
    compositor: LiveCompositorClient,
    dbus_address: zbus::Address,
    granted: Vec<String>,
    granted_set: HashSet<String>,
    deadline: Instant,
    export_dir: Option<tempfile::TempDir>,
    refs: LiveRefs,
    revoked: bool,
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        self.revoke();
    }
}

impl LiveSession {
    pub fn open(endpoints: &LiveEndpoints, req: LiveOpenRequest<'_>) -> Option<Self> {
        if validate_capabilities(req.capabilities).is_err() {
            return None;
        }
        let duration_s = req
            .deadline
            .saturating_duration_since(Instant::now())
            .as_secs()
            .clamp(1, LIVE_MAX_DURATION_S);
        let mut shell = LiveShell::request_with(
            endpoints.dbus_address.clone(),
            &endpoints.shell_exe,
            LiveGrantRequest {
                client: req.client,
                isolation: req.isolation,
                capabilities: req.capabilities,
                duration_s,
                deadline: req.deadline,
            },
        )?;
        let deadline = shell.deadline();
        let grant = generate_grant_token()?;
        let init = ActivateInit {
            session_id: req.session_id.to_owned(),
            grant,
            capabilities: req.capabilities.to_vec(),
            duration_s,
            deadline,
        };
        let Some(compositor_exe) = endpoints.resolve_compositor() else {
            shell.revoke();
            return None;
        };
        let (mut compositor, _activity, _outputs) = match LiveCompositorClient::activate(
            &endpoints.compositor_socket,
            compositor_exe,
            req.client.as_fd(),
            init,
        ) {
            Ok(ok) => ok,
            Err(_) => {
                shell.revoke();
                return None;
            }
        };
        let granted = req.capabilities.to_vec();
        let granted_set: HashSet<String> = granted.iter().cloned().collect();
        let export_dir = if granted_set.contains("capture") {
            let Some(dir) = create_private_export_dir() else {
                compositor.revoke();
                shell.revoke();
                return None;
            };
            Some(dir)
        } else {
            None
        };
        Some(Self {
            shell,
            compositor,
            dbus_address: endpoints.dbus_address.clone(),
            granted,
            granted_set,
            deadline,
            export_dir,
            refs: LiveRefs::new(),
            revoked: false,
        })
    }

    pub fn granted(&self) -> &[String] {
        &self.granted
    }

    pub fn has_capability(&self, cap: &str) -> bool {
        self.granted_set.contains(cap)
    }

    pub fn delivery_modes(&self) -> Vec<Delivery> {
        if !self.has_capability("capture") {
            return Vec::new();
        }
        vec![Delivery::Handle, Delivery::Inline, Delivery::File]
    }

    pub fn export_dir_path(&self) -> Option<&Path> {
        self.export_dir.as_ref().map(tempfile::TempDir::path)
    }

    pub const fn deadline(&self) -> Instant {
        self.deadline
    }

    pub fn check_alive(&mut self) -> Result<(), LiveError> {
        if self.revoked || Instant::now() >= self.deadline {
            self.revoke();
            return Err(LiveError::Revoked);
        }
        if !self.shell.is_current() || self.compositor.poll_revoked().is_some() {
            self.revoke();
            return Err(LiveError::Revoked);
        }
        Ok(())
    }

    pub fn revoke(&mut self) {
        if self.revoked {
            return;
        }
        self.revoked = true;
        self.refs.clear();
        self.compositor.revoke();
        self.shell.revoke();
    }

    fn require_cap(&mut self, cap: &str) -> Result<(), LiveError> {
        self.check_alive()?;
        if self.has_capability(cap) {
            Ok(())
        } else {
            Err(LiveError::Code(ErrorCode::Denied))
        }
    }

    pub fn doctor_windows(&mut self) -> (Vec<GrantedWindow>, AtSpiSnapshot) {
        let atspi = atspi::probe_atspi_snapshot_at(&self.dbus_address);
        if !self.has_capability("inspect") || self.check_alive().is_err() {
            return (Vec::new(), atspi);
        }
        let Ok(snapshot) = self.fetch_snapshot() else {
            return (Vec::new(), atspi);
        };
        let granted = snapshot
            .windows
            .iter()
            .filter_map(|win| {
                let target = self.refs.window_ref(win.id)?.to_owned();
                let pid = NonZeroU32::new(win.pid)?;
                Some(GrantedWindow {
                    target,
                    pid,
                    generation: 1,
                    expected_generation: 1,
                    app_id: (!win.app_id.is_empty()).then(|| win.app_id.clone()),
                    bounds_logical: win.bounds_logical.map(f64::from),
                    window_geometry_offset: [0.0, 0.0],
                })
            })
            .collect();
        self.refs.store_atspi(atspi.clone());
        (granted, atspi)
    }

    pub fn desktop_snapshot(&mut self, query: &Snapshot) -> Result<Value, LiveError> {
        self.require_cap("inspect")?;
        let snapshot = self.fetch_snapshot()?;
        Ok(snapshot_to_json(&snapshot, &self.refs, query.max_items))
    }

    pub fn ui_inspect(&mut self, inspect: &Inspect) -> Result<Value, LiveError> {
        match &inspect.subject {
            Subject::Scope {
                scope: Scope::Audio(_),
            } => self.inspect_audio(),
            Subject::Scope {
                scope: Scope::Surface(token),
            }
            | Subject::Bound { target: token } => self.inspect_window(token, inspect.max_items),
            Subject::Current {} => {
                let token = self.focused_window_token()?;
                self.inspect_window(&token, inspect.max_items)
            }
            Subject::Mark { capture, mark } => self.inspect_mark(capture, *mark),
        }
    }

    pub fn ui_find(&mut self, find: &Find) -> Result<Value, LiveError> {
        let Selector::Named { role, name } = &find.selector else {
            return Err(LiveError::Code(ErrorCode::Unsupported));
        };
        match &find.within {
            Within::Device { .. } => self.find_device(role, name),
            Within::Window { window: token }
            | Within::Surface { surface: token }
            | Within::Bound { target: token } => self.find_in_window(token, role, name),
        }
    }

    fn find_device(&mut self, role: &str, name: &str) -> Result<Value, LiveError> {
        let audio = self.inspect_audio()?;
        let role_match = role.eq_ignore_ascii_case("audio")
            || role.eq_ignore_ascii_case("device")
            || role.eq_ignore_ascii_case("toggle");
        let matches = role_match && name.to_ascii_lowercase().contains("default");
        let items = if matches { vec![audio] } else { Vec::new() };
        Ok(json!({ "matches": items }))
    }

    fn find_in_window(&mut self, token: &str, role: &str, name: &str) -> Result<Value, LiveError> {
        let inspected = self.inspect_window(token, Some(128))?;
        let wanted_role = role.to_ascii_lowercase();
        let wanted_name = name.to_ascii_lowercase();
        let matches: Vec<Value> = inspected["controls"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| control_matches_selector(item, &wanted_role, &wanted_name))
            .cloned()
            .collect();
        Ok(json!({ "matches": matches }))
    }

    pub fn ui_screenshot(
        &mut self,
        req: &Screenshot,
        images: &mut ImageStore,
    ) -> Result<Value, LiveError> {
        self.require_cap("capture")?;
        let target_token = req
            .window
            .as_deref()
            .or(req.surface.as_deref())
            .map(str::to_owned);
        let window_id = self.resolve_window_id_or_focused(target_token.as_deref())?;
        let payload = self
            .compositor
            .capture_window(window_id, req.region_px, self.deadline)
            .map_err(|err| self.map_client_err(err))?;
        let capture_id = self.refs.alloc_capture_id();
        let (origin_logical, scale_120) = self.capture_geometry(window_id);
        let controls = if req.annotate.is_some() {
            self.refresh_bound_controls_for(window_id)
        } else {
            Vec::new()
        };
        let crop_offset_px = req.region_px.map_or([0, 0], |[x, y, _, _]| [x, y]);
        let annotated = maybe_annotate(AnnotateInput {
            capture_id: &capture_id,
            frame_seq: payload.frame_seq,
            structural_revision: payload.structural_revision,
            png_bytes: payload.png,
            size: [payload.width, payload.height],
            origin_logical,
            scale_120,
            crop_offset_px,
            annotation: req.annotate.as_ref(),
            controls: &controls,
        })?;
        self.store_and_deliver(
            CaptureDelivery {
                capture_id,
                window_id,
                origin_logical,
                scale_120,
                width: annotated.width,
                height: annotated.height,
                frame_seq: payload.frame_seq,
                structural_revision: payload.structural_revision,
                png: annotated.png,
                marks: annotated.marks,
                mode: req.delivery,
                extra: json!({}),
            },
            images,
        )
    }

    pub fn ui_zoom(&mut self, req: &Zoom, images: &mut ImageStore) -> Result<Value, LiveError> {
        self.require_cap("capture")?;
        let source = self
            .refs
            .get_capture(&req.capture)
            .cloned()
            .ok_or(LiveError::Code(ErrorCode::StaleCapture))?;
        let (cropped, width, height) = crop_png(&source.png, req.region_px)?;
        let factor = 120.0 / f64::from(source.scale_120.max(1));
        let zoom_origin = [
            source.origin_logical[0] + f64::from(req.region_px[0]) * factor,
            source.origin_logical[1] + f64::from(req.region_px[1]) * factor,
        ];
        let capture_id = self.refs.alloc_capture_id();
        let annotated = maybe_annotate(AnnotateInput {
            capture_id: &capture_id,
            frame_seq: source.frame_seq,
            structural_revision: source.structural_revision,
            png_bytes: cropped,
            size: [width, height],
            origin_logical: [0.0, 0.0],
            scale_120: 120,
            crop_offset_px: [0, 0],
            annotation: req.annotate.as_ref(),
            controls: &[],
        })?;
        self.store_and_deliver(
            CaptureDelivery {
                capture_id,
                window_id: source.window_id,
                origin_logical: zoom_origin,
                scale_120: source.scale_120,
                width: annotated.width,
                height: annotated.height,
                frame_seq: source.frame_seq,
                structural_revision: source.structural_revision,
                png: annotated.png,
                marks: annotated.marks,
                mode: req.delivery,
                extra: json!({
                    "source_capture": req.capture,
                    "region_px": req.region_px,
                }),
            },
            images,
        )
    }

    pub fn ui_wait(&mut self, wait: &Wait) -> Result<Value, LiveError> {
        self.check_alive()?;
        let Some(predicate) = &wait.until else {
            return Err(LiveError::Code(ErrorCode::InvalidArgument));
        };
        let timeout_ms = wait.timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS);
        let until = self
            .deadline
            .min(Instant::now() + Duration::from_millis(timeout_ms));
        match predicate {
            Predicate::Scene { .. } => {
                self.require_cap("inspect")?;
                let (rev, frame_seq) = self
                    .compositor
                    .wait_settled(
                        WaitSettledParams {
                            window_id: None,
                            stable_ms: DEFAULT_SETTLED_MS,
                            timeout_ms,
                        },
                        self.deadline,
                    )
                    .map_err(|err| self.map_client_err(err))?;
                Ok(json!({ "settled": true, "structural_revision": rev, "frame_seq": frame_seq }))
            }
            Predicate::Surface { surface, stable_ms } => {
                self.require_cap("inspect")?;
                let window_id = self
                    .refs
                    .resolve_window(surface)
                    .map(|w| w.info.id)
                    .ok_or(LiveError::Code(ErrorCode::StaleTarget))?;
                let (rev, frame_seq) = self
                    .compositor
                    .wait_settled(
                        WaitSettledParams {
                            window_id: Some(window_id),
                            stable_ms: *stable_ms,
                            timeout_ms,
                        },
                        self.deadline,
                    )
                    .map_err(|err| self.map_client_err(err))?;
                Ok(json!({
                    "settled": true,
                    "surface": surface,
                    "structural_revision": rev,
                    "frame_seq": frame_seq,
                }))
            }
            Predicate::Audio { target, muted } => self.wait_audio(target, *muted, until),
            Predicate::Focus { focused_window } => self.wait_focus(focused_window, until),
            Predicate::Revision { target, revision } => {
                self.wait_revision(target, *revision, until)
            }
            Predicate::Virtual { .. } => Err(LiveError::Code(ErrorCode::Unsupported)),
        }
    }

    pub fn window_manage(&mut self, action: &WindowAction) -> Result<Value, LiveError> {
        self.require_cap("window_manage")?;
        let (window_id, live_action) = translate_window_action(action, &self.refs)?;
        let result = self
            .compositor
            .window_manage(window_id, live_action, self.deadline)
            .map_err(|err| self.map_client_err(err))?;
        self.finish_action(result)
    }

    pub fn desktop_manage(&mut self, action: &DesktopAction) -> Result<Value, LiveError> {
        self.require_cap("desktop_manage")?;
        let live_action = translate_desktop_action(action, &self.refs)?;
        let result = self
            .compositor
            .desktop_manage(live_action, self.deadline)
            .map_err(|err| self.map_client_err(err))?;
        self.finish_action(result)
    }

    pub fn input_perform(&mut self, input: &Input) -> Result<Value, LiveError> {
        self.require_cap("foreground_input")?;
        let (window_id, live_events) = self.prepare_input(input)?;
        if let Some(expected_focus) = input.expect_focus.as_deref() {
            let snapshot = self.fetch_snapshot()?;
            let actual = snapshot
                .focused_window
                .and_then(|id| self.refs.window_ref(id));
            if actual != Some(expected_focus) {
                return Err(LiveError::Code(ErrorCode::StaleTarget));
            }
        }
        let result = self
            .compositor
            .input_perform(
                InputPerformParams {
                    window_id,
                    expected_revision: input.expected_revision,
                    events: live_events,
                },
                self.deadline,
            )
            .map_err(|err| self.map_client_err(err))?;
        self.finish_action(result)
    }

    pub fn act_set_muted(&mut self, act: &Act) -> Result<LiveMuteResult, LiveError> {
        self.require_cap("audio.set_muted")?;
        if act.action != Action::SetMuted {
            return Err(LiveError::Code(ErrorCode::Unsupported));
        }
        let TargetRef::Bound { target } = &act.target else {
            return Err(LiveError::Code(ErrorCode::InvalidArgument));
        };
        let Some(Desired::Toggle(muted)) = act.value else {
            return Err(LiveError::Code(ErrorCode::InvalidArgument));
        };
        let (device_id, is_default) = self
            .refs
            .resolve_device(target)
            .map(|(id, d)| (id.to_owned(), d))
            .ok_or(LiveError::Code(ErrorCode::StaleTarget))?;
        let still_default =
            act.preconditions.as_ref().is_none_or(|p| p.still_default) && is_default;
        let outcome = self
            .shell
            .set_default_audio_muted(&device_id, muted, still_default)
            .map_err(|err| self.map_consent_err(err))?;
        Ok(LiveMuteResult {
            changed: outcome.changed,
            muted,
            volume_pct: outcome.volume_pct,
        })
    }

    pub fn preflight_step(&mut self, step: &Step) -> Result<(), LiveError> {
        match step {
            Step::UiAct(act) if act.action == Action::SetMuted => {
                self.require_cap("audio.set_muted")?;
                let TargetRef::Bound { target } = &act.target else {
                    return Err(LiveError::Code(ErrorCode::InvalidArgument));
                };
                self.refs
                    .resolve_device(target)
                    .ok_or(LiveError::Code(ErrorCode::StaleTarget))?;
                Ok(())
            }
            Step::UiAct(_) => Err(LiveError::Code(ErrorCode::Unsupported)),
            Step::InputPerform(input) => {
                self.require_cap("foreground_input")?;
                let _ = self.prepare_input(input)?;
                Ok(())
            }
        }
    }

    pub fn preflight_sequence(&mut self, sequence: &Sequence) -> Result<(), LiveError> {
        for step in &sequence.steps {
            self.preflight_step(step)?;
        }
        Ok(())
    }

    pub fn run_sequence(&mut self, sequence: &Sequence) -> Result<Value, (LiveError, usize)> {
        if let Err(err) = self.preflight_sequence(sequence) {
            return Err((err, 0));
        }
        let mut results = Vec::with_capacity(sequence.steps.len());
        for (completed, step) in sequence.steps.iter().enumerate() {
            let value = self
                .execute_sequence_step(step)
                .map_err(|err| (err, completed))?;
            results.push(value);
        }
        Ok(json!({
            "completed_steps": results.len(),
            "total_steps": sequence.steps.len(),
            "results": results,
        }))
    }

    fn execute_sequence_step(&mut self, step: &Step) -> Result<Value, LiveError> {
        self.check_alive()?;
        match step {
            Step::UiAct(act) => self.act_set_muted(act).map(|res| {
                json!({
                    "changed": res.changed,
                    "muted": res.muted,
                    "volume_pct": res.volume_pct,
                })
            }),
            Step::InputPerform(input) => self.input_perform(input),
        }
    }

    pub fn observe(
        &mut self,
        after: After,
        observe_audio: bool,
        images: &mut ImageStore,
    ) -> Result<Value, LiveError> {
        match after {
            After::None => Ok(Value::Null),
            After::Desktop => self.desktop_snapshot(&Snapshot {
                scope: None,
                changes_since: None,
                max_items: None,
            }),
            After::Ui if observe_audio => self.inspect_audio(),
            After::Ui => self.ui_inspect(&Inspect {
                subject: Subject::Current {},
                max_items: None,
                depth: None,
                cursor: None,
                include_non_actionable: false,
            }),
            After::Screenshot => self.ui_screenshot(
                &Screenshot {
                    surface: None,
                    window: None,
                    region_px: None,
                    max_width_px: None,
                    annotate: None,
                    delivery: Delivery::Handle,
                    dry_run: false,
                },
                images,
            ),
        }
    }

    fn inspect_audio(&mut self) -> Result<Value, LiveError> {
        self.require_cap("audio.inspect")?;
        let info = self
            .shell
            .inspect_default_audio()
            .map_err(|err| self.map_consent_err(err))?;
        let token = self.refs.bind_default_device(&info.device_id);
        Ok(json!({
            "ref": token,
            "scope": "audio.default_output",
            "muted": info.muted,
            "volume_pct": info.volume_pct,
            "still_default": true,
            "actions": ["set_muted"],
        }))
    }

    fn inspect_window(
        &mut self,
        token: &str,
        max_items: Option<usize>,
    ) -> Result<Value, LiveError> {
        self.require_cap("inspect")?;
        let window = self
            .refs
            .resolve_window(token)
            .cloned()
            .ok_or(LiveError::Code(ErrorCode::StaleTarget))?;
        let atspi = atspi::probe_atspi_snapshot_at(&self.dbus_address);
        self.refs.store_atspi(atspi.clone());
        let Some(pid) = NonZeroU32::new(window.info.pid) else {
            return Ok(unavailable_window_json(
                token,
                &window.info.app_id,
                &window.info.title,
            ));
        };
        let granted = [GrantedWindow {
            target: token.to_owned(),
            pid,
            generation: 1,
            expected_generation: 1,
            app_id: (!window.info.app_id.is_empty()).then(|| window.info.app_id.clone()),
            bounds_logical: window.info.bounds_logical.map(f64::from),
            window_geometry_offset: [0.0, 0.0],
        }];
        let Some(binding) = binding::classify_windows(&granted, &atspi)
            .into_iter()
            .next()
        else {
            return Ok(unavailable_window_json(
                token,
                &window.info.app_id,
                &window.info.title,
            ));
        };
        if binding.controls.is_empty() {
            return Ok(unavailable_window_json(
                token,
                &window.info.app_id,
                &window.info.title,
            ));
        }
        let limit = max_items.unwrap_or(128).min(128);
        let control_refs = self.refs.bind_controls(window.info.id, &binding.controls);
        let controls = format_bound_controls(&self.refs, control_refs, limit);
        Ok(json!({
            "ref": token,
            "app_id": window.info.app_id,
            "title": window.info.title,
            "coverage": binding.readiness.coverage,
            "structural_revision": window.structural_revision,
            "controls": controls,
        }))
    }

    fn inspect_mark(&mut self, capture_id: &str, mark: NonZeroU32) -> Result<Value, LiveError> {
        self.require_cap("inspect")?;
        let (capture, entry) = self
            .refs
            .find_mark(capture_id, mark)
            .ok_or(LiveError::Code(ErrorCode::StaleTarget))?;
        Ok(json!({
            "capture": capture.id,
            "mark": entry.mark.get(),
            "role": entry.role,
            "name": entry.name,
            "bounds_px": entry.bounds_px,
            "structural_revision": capture.structural_revision,
        }))
    }

    fn prepare_input(&mut self, input: &Input) -> Result<(u64, Vec<LiveInputEvent>), LiveError> {
        match &input.recipient {
            Recipient::Control(TargetRef::Bound { target }) => {
                if let Some(window) = self.refs.resolve_window(target) {
                    let [x, y, w, h] = window.info.bounds_logical;
                    let center = [
                        f64::from(x) + f64::from(w) / 2.0,
                        f64::from(y) + f64::from(h) / 2.0,
                    ];
                    let events = translate_input_events(&input.events, Some(center))?;
                    Ok((window.info.id, events))
                } else if let Some(control) = self.refs.resolve_control(target) {
                    let [x, y, w, h] = control.bounds_logical;
                    let center = [x + w / 2.0, y + h / 2.0];
                    let events = translate_input_events(&input.events, Some(center))?;
                    Ok((control.window_id, events))
                } else {
                    Err(LiveError::Code(ErrorCode::StaleTarget))
                }
            }
            Recipient::Control(TargetRef::Mark { capture, mark }) => {
                let (stored, entry) = self
                    .refs
                    .find_mark(capture, *mark)
                    .map(|(c, m)| (c.clone(), m.clone()))
                    .ok_or(LiveError::Code(ErrorCode::StaleTarget))?;
                let snapshot = self.fetch_snapshot()?;
                if snapshot.structural_revision != stored.structural_revision {
                    return Err(LiveError::Code(ErrorCode::StaleCapture));
                }
                let center = mark_center_logical(&stored, entry.bounds_px);
                let events = translate_input_events(&input.events, Some(center))?;
                Ok((stored.window_id, events))
            }
            Recipient::Image { capture } => {
                let stored = self
                    .refs
                    .get_capture(capture)
                    .cloned()
                    .ok_or(LiveError::Code(ErrorCode::StaleCapture))?;
                let events = translate_input_events(&input.events, None)?;
                Ok((stored.window_id, events))
            }
        }
    }

    fn wait_audio(
        &mut self,
        target: &str,
        muted: bool,
        until: Instant,
    ) -> Result<Value, LiveError> {
        self.require_cap("audio.inspect")?;
        loop {
            let info = self
                .shell
                .inspect_default_audio()
                .map_err(|err| self.map_consent_err(err))?;
            let bound = self.refs.bind_default_device(&info.device_id);
            if bound == target && info.muted == muted {
                return Ok(
                    json!({ "ref": bound, "muted": info.muted, "volume_pct": info.volume_pct }),
                );
            }
            self.sleep_or_timeout(until)?;
        }
    }

    fn wait_focus(&mut self, target: &str, until: Instant) -> Result<Value, LiveError> {
        self.require_cap("inspect")?;
        loop {
            let snapshot = self.fetch_snapshot()?;
            if snapshot
                .focused_window
                .and_then(|id| self.refs.window_ref(id))
                == Some(target)
            {
                return Ok(
                    json!({ "focused_window": target, "structural_revision": snapshot.structural_revision }),
                );
            }
            self.sleep_or_timeout(until)?;
        }
    }

    fn wait_revision(
        &mut self,
        _target: &str,
        revision: u64,
        until: Instant,
    ) -> Result<Value, LiveError> {
        self.require_cap("inspect")?;
        loop {
            let snapshot = self.fetch_snapshot()?;
            if snapshot.structural_revision >= revision {
                return Ok(json!({ "structural_revision": snapshot.structural_revision }));
            }
            self.sleep_or_timeout(until)?;
        }
    }

    fn sleep_or_timeout(&mut self, until: Instant) -> Result<(), LiveError> {
        self.check_alive()?;
        let Some(remaining) = until.checked_duration_since(Instant::now()) else {
            return Err(LiveError::Code(ErrorCode::Timeout));
        };
        std::thread::sleep(remaining.min(WAIT_POLL_INTERVAL));
        self.check_alive()
    }

    fn fetch_snapshot(&mut self) -> Result<LiveDesktopSnapshot, LiveError> {
        let snapshot = self
            .compositor
            .snapshot(self.deadline)
            .map_err(|err| self.map_client_err(err))?;
        self.refs.update_snapshot(&snapshot);
        Ok(snapshot)
    }

    fn finish_action(&mut self, result: LiveActionResult) -> Result<Value, LiveError> {
        Ok(action_result_to_json(&result, &self.refs))
    }

    fn focused_window_token(&mut self) -> Result<String, LiveError> {
        let snapshot = self.fetch_snapshot()?;
        let focused = snapshot
            .focused_window
            .ok_or(LiveError::Code(ErrorCode::NotFound))?;
        self.refs
            .window_ref(focused)
            .map(str::to_owned)
            .ok_or(LiveError::Code(ErrorCode::NotFound))
    }

    fn resolve_window_id_or_focused(&mut self, token: Option<&str>) -> Result<u64, LiveError> {
        if let Some(token) = token {
            return self
                .refs
                .resolve_window(token)
                .map(|w| w.info.id)
                .ok_or(LiveError::Code(ErrorCode::StaleTarget));
        }
        let snapshot = self.fetch_snapshot()?;
        snapshot
            .focused_window
            .ok_or(LiveError::Code(ErrorCode::NotFound))
    }

    fn refresh_bound_controls_for(&mut self, window_id: u64) -> Vec<binding::BoundControl> {
        let atspi = atspi::probe_atspi_snapshot_at(&self.dbus_address);
        self.refs.store_atspi(atspi);
        self.bound_controls_for(window_id)
    }

    fn bound_controls_for(&self, window_id: u64) -> Vec<binding::BoundControl> {
        let Some(window) = self
            .refs
            .last_snapshot()
            .and_then(|s| s.windows.iter().find(|w| w.id == window_id))
        else {
            return Vec::new();
        };
        let Some(atspi) = self.refs.last_atspi() else {
            return Vec::new();
        };
        let Some(pid) = NonZeroU32::new(window.pid) else {
            return Vec::new();
        };
        let granted = [GrantedWindow {
            target: window_id.to_string(),
            pid,
            generation: 1,
            expected_generation: 1,
            app_id: (!window.app_id.is_empty()).then(|| window.app_id.clone()),
            bounds_logical: window.bounds_logical.map(f64::from),
            window_geometry_offset: [0.0, 0.0],
        }];
        binding::classify_windows(&granted, atspi)
            .into_iter()
            .next()
            .map(|b| b.controls)
            .unwrap_or_default()
    }

    fn store_and_deliver(
        &mut self,
        delivery: CaptureDelivery,
        images: &mut ImageStore,
    ) -> Result<Value, LiveError> {
        let now = Instant::now();
        let deadline = self.deadline;
        let revoked = self.revoked;
        let has_capture = self.has_capability("capture");
        let meta = build_capture_meta(&delivery);
        let capture_id = delivery.capture_id.clone();
        let delivered = images
            .deliver(
                DeliveryRequest {
                    mode: delivery.mode,
                    capture_id: &capture_id,
                    png: delivery.png.clone(),
                    now,
                    deadline,
                },
                || authorize_capture(revoked, deadline, has_capture),
                |image| Ok(attach_image_descriptor(meta, image)),
            )
            .map_err(LiveError::from_image)?;
        self.refs.store_capture(StoredCapture {
            id: delivery.capture_id,
            window_id: delivery.window_id,
            origin_logical: delivery.origin_logical,
            scale_120: delivery.scale_120,
            width: delivery.width,
            height: delivery.height,
            frame_seq: delivery.frame_seq,
            structural_revision: delivery.structural_revision,
            png: delivery.png,
            marks: delivery.marks,
        });
        Ok(delivered)
    }

    fn capture_geometry(&self, window_id: u64) -> ([f64; 2], u32) {
        let Some(snapshot) = self.refs.last_snapshot() else {
            return ([0.0, 0.0], 120);
        };
        let Some(window) = snapshot.windows.iter().find(|w| w.id == window_id) else {
            return ([0.0, 0.0], 120);
        };
        let scale_120 = snapshot
            .outputs
            .iter()
            .find(|o| o.id == window.output_id)
            .map_or(120, |o| o.scale_120.max(1));
        (
            [
                f64::from(window.bounds_logical[0]),
                f64::from(window.bounds_logical[1]),
            ],
            scale_120,
        )
    }

    fn map_consent_err(&mut self, err: LiveConsentError) -> LiveError {
        if err == LiveConsentError::Revoked {
            self.revoke();
        }
        LiveError::from_consent(err)
    }

    fn map_client_err(&mut self, err: LiveClientError) -> LiveError {
        if matches!(err, LiveClientError::Revoked(_)) || Instant::now() >= self.deadline {
            self.revoke();
            return LiveError::Revoked;
        }
        LiveError::from_client(err)
    }
}

struct CaptureDelivery {
    capture_id: String,
    window_id: u64,
    origin_logical: [f64; 2],
    scale_120: u32,
    width: u32,
    height: u32,
    frame_seq: u64,
    structural_revision: u64,
    png: Vec<u8>,
    marks: Vec<refs::StoredMark>,
    mode: Delivery,
    extra: Value,
}

fn generate_grant_token() -> Option<NonZeroU64> {
    let mut bytes = [0u8; 8];
    File::open("/dev/urandom")
        .and_then(|mut urandom| urandom.read_exact(&mut bytes))
        .ok()?;
    let raw = u64::from_ne_bytes(bytes);
    NonZeroU64::new(raw.max(1))
}

fn mark_center_logical(capture: &StoredCapture, bounds_px: [u32; 4]) -> [f64; 2] {
    let [x, y, w, h] = bounds_px;
    let cx_px = f64::from(x) + f64::from(w) / 2.0;
    let cy_px = f64::from(y) + f64::from(h) / 2.0;
    let factor = 120.0 / f64::from(capture.scale_120.max(1));
    [
        capture.origin_logical[0] + cx_px * factor,
        capture.origin_logical[1] + cy_px * factor,
    ]
}

fn unavailable_window_json(token: &str, app_id: &str, title: &str) -> Value {
    json!({
        "ref": token,
        "app_id": app_id,
        "title": title,
        "status": "unavailable",
        "coverage": "unreachable",
        "controls": [],
    })
}

fn format_bound_controls(refs: &LiveRefs, control_refs: Vec<String>, limit: usize) -> Vec<Value> {
    control_refs
        .into_iter()
        .take(limit)
        .filter_map(|cref| {
            let entry = refs.resolve_control(&cref)?;
            let mut value = json!({
                "ref": cref,
                "role": entry.role,
                "bounds_logical": entry.bounds_logical,
            });
            if let Some(name) = &entry.name {
                value["name"] = json!(name);
            }
            Some(value)
        })
        .collect()
}

fn control_matches_selector(item: &Value, wanted_role: &str, wanted_name: &str) -> bool {
    let role_ok = item["role"]
        .as_str()
        .is_some_and(|r| r.to_ascii_lowercase() == wanted_role);
    let name_ok = item["name"]
        .as_str()
        .is_some_and(|n| n.to_ascii_lowercase().contains(wanted_name));
    role_ok && name_ok
}

fn authorize_capture(revoked: bool, deadline: Instant, has_capture: bool) -> Result<(), ErrorCode> {
    if revoked || Instant::now() >= deadline {
        return Err(ErrorCode::Revoked);
    }
    if has_capture {
        Ok(())
    } else {
        Err(ErrorCode::Denied)
    }
}

fn build_capture_meta(delivery: &CaptureDelivery) -> Value {
    let mut value = json!({
        "capture": delivery.capture_id,
        "width": delivery.width,
        "height": delivery.height,
        "frame_seq": delivery.frame_seq,
        "structural_revision": delivery.structural_revision,
    });
    if !delivery.marks.is_empty() {
        let marks: Vec<Value> = delivery
            .marks
            .iter()
            .map(|m| {
                json!({
                    "mark": m.mark.get(),
                    "role": m.role,
                    "name": m.name,
                    "bounds_px": m.bounds_px,
                })
            })
            .collect();
        value["control_map"] = json!({
            "capture": delivery.capture_id,
            "marks": marks,
        });
    }
    if let (Some(dst), Some(src)) = (value.as_object_mut(), delivery.extra.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    value
}

fn attach_image_descriptor(
    mut value: Value,
    image: kylver_protocol::automation::ImageDescriptor,
) -> Value {
    value["image"] = json!(image);
    value
}

fn create_private_export_dir() -> Option<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix("kylver-exports-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .ok()
}
