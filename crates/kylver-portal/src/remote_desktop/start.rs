// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use tokio::sync::mpsc;
use tracing::{debug, warn};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Str};

use super::{
    RemoteDesktopBackend, SelectDevicesParams, SessionState, StartedRemoteDesktop,
    caller_matches_session, stop_started_remote,
    translate::{
        DEVICE_TYPE_KEYBOARD, DEVICE_TYPE_POINTER, DEVICE_TYPE_TOUCHSCREEN, RemoteInputTranslator,
        StreamRegion,
    },
};
use crate::{
    picker_client::{
        OfferedCandidate, RemoteDesktopPickerDecision, RemoteDesktopPickerOptions,
        ThumbnailDirGuard, bound_picker_request_id, build_candidates_from_catalog,
        run_remote_desktop_picker_dialog,
    },
    portal_wayland::PortalSessionMonitorEvent,
    request::{
        PORTAL_RESPONSE_CANCELLED, PORTAL_RESPONSE_OTHER, PORTAL_RESPONSE_SUCCESS,
        RequestCancelToken,
    },
    restore_tokens::{PersistMode, RestoreTargetSpec, RestoreTokenRecord, current_unix_ms},
    screencast::{
        ResolvedCaptureSource, ScreenCastError, ScreenCastStreamInfo, SelectSourcesParams,
        StartedMediaStream, encode_streams_owned_value, match_restore_record_to_catalog,
    },
    wayland_capture::CaptureCatalog,
};

pub(super) struct StartRequest<'a> {
    pub(super) backend: &'a RemoteDesktopBackend,
    pub(super) request_handle: &'a OwnedObjectPath,
    pub(super) session_key: &'a str,
    pub(super) app_id: &'a str,
    pub(super) cancel_token: &'a RequestCancelToken,
}

pub(super) struct StartParams {
    devices: Option<SelectDevicesParams>,
    screencast: Option<SelectSourcesParams>,
}

impl StartParams {
    fn device_types(&self) -> u32 {
        self.devices.as_ref().map_or(0, |d| d.types)
    }

    fn device_restore_token(&self) -> Option<&str> {
        self.devices
            .as_ref()
            .and_then(|d| d.restore_token.as_deref())
    }

    fn device_persist_mode(&self) -> PersistMode {
        self.devices
            .as_ref()
            .map_or(PersistMode::DoNotPersist, |d| d.persist_mode)
    }
}

struct Selection {
    granted_devices: u32,
    sources: Vec<ResolvedCaptureSource>,
    should_issue_token: bool,
    redeemed_token: Option<String>,
}

pub(super) struct StartOutcome {
    granted_devices: u32,
    streams: Vec<ScreenCastStreamInfo>,
    started: StartedRemoteDesktop,
    restore_specs: Vec<RestoreTargetSpec>,
    should_issue_token: bool,
    redeemed_token: Option<String>,
}

impl StartRequest<'_> {
    pub(super) fn begin(&self, caller_bus_name: Option<&str>) -> Option<StartParams> {
        let mut guard = self
            .backend
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let rec = guard.get_mut(self.session_key)?;
        if !caller_matches_session(rec, self.app_id, caller_bus_name) {
            return None;
        }
        let prev = std::mem::replace(
            &mut rec.state,
            SessionState::Starting {
                cancel: self.cancel_token.clone(),
            },
        );
        match prev {
            SessionState::Configuring {
                devices,
                screencast,
            } => {
                if devices.is_none() && screencast.is_none() {
                    rec.state = SessionState::Configuring {
                        devices: None,
                        screencast: None,
                    };
                    return None;
                }
                Some(StartParams {
                    devices,
                    screencast,
                })
            }
            other => {
                rec.state = other;
                None
            }
        }
    }

    pub(super) async fn execute(&self, params: &StartParams) -> Result<StartOutcome, u32> {
        if self.cancel_token.is_cancelled() {
            return Err(PORTAL_RESPONSE_CANCELLED);
        }
        let catalog = if params.screencast.is_some() {
            Some(self.backend.media.catalog().map_err(|err| {
                warn!(session = self.session_key, error = %err, "ScreenCast catalog unavailable for RemoteDesktop");
                PORTAL_RESPONSE_OTHER
            })?)
        } else {
            self.backend.media.catalog().ok()
        };

        let selection = match self.restore(params, catalog.as_ref()) {
            Some(sel) => sel,
            None => self.pick(params, catalog.as_ref()).await?,
        };
        if self.cancel_token.is_cancelled() {
            return Err(PORTAL_RESPONSE_CANCELLED);
        }
        self.start_resources(params, catalog.as_ref(), selection)
            .await
    }

    fn effective_persist_mode(params: &StartParams) -> PersistMode {
        match (
            params.device_persist_mode(),
            params.screencast.as_ref().map(|s| s.persist_mode),
        ) {
            (PersistMode::DoNotPersist, Some(sc)) => sc,
            (dev, _) => dev,
        }
    }

    fn restore(&self, params: &StartParams, catalog: Option<&CaptureCatalog>) -> Option<Selection> {
        let token = params.device_restore_token().or_else(|| {
            params
                .screencast
                .as_ref()
                .and_then(|s| s.restore_token.as_deref())
        })?;
        let now = current_unix_ms();
        let requested_types = params.device_types();
        let persist = Self::effective_persist_mode(params);
        let consume_on_match = persist == PersistMode::DoNotPersist;
        let (granted_devices, sources) = {
            let mut store = self
                .backend
                .restore_store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let validate = |record: &RestoreTokenRecord| {
                let saved_devices = record.remote_device_types?;
                if (requested_types & !saved_devices) != 0 {
                    return None;
                }
                let granted_devices = saved_devices & requested_types;
                let sources = if let Some(sc_params) = params.screencast.as_ref() {
                    match_restore_record_to_catalog(record, sc_params, catalog?)?
                } else {
                    Vec::new()
                };
                Some((granted_devices, sources))
            };
            if consume_on_match {
                store.redeem_and_consume_if(self.app_id, token, now, validate)?
            } else {
                store.redeem_if(self.app_id, token, now, validate)?
            }
        };
        debug!(
            session = self.session_key,
            app_id = self.app_id,
            granted_devices,
            stream_count = sources.len(),
            "auto-matched RemoteDesktop session from restore token"
        );
        Some(Selection {
            granted_devices,
            sources,
            should_issue_token: persist != PersistMode::DoNotPersist,
            redeemed_token: Some(token.to_owned()),
        })
    }

    async fn prepare_thumbnails(
        &self,
        request_id: &str,
        offered: &mut [OfferedCandidate],
    ) -> Option<ThumbnailDirGuard> {
        let guard = match &self.backend.thumb_root_override {
            Some(root) => ThumbnailDirGuard::create_in(root, request_id).ok()?,
            None => ThumbnailDirGuard::create_default(request_id).ok()??,
        };
        self.backend
            .media
            .populate_thumbnails(offered, &guard, self.cancel_token)
            .await;
        Some(guard)
    }

    async fn pick(
        &self,
        params: &StartParams,
        catalog: Option<&CaptureCatalog>,
    ) -> Result<Selection, u32> {
        let persist_mode = Self::effective_persist_mode(params);
        let request_id = bound_picker_request_id(self.request_handle.as_str());
        let (mut offered, picker_opts) = if let Some(sc_params) = params.screencast.as_ref() {
            let cat = catalog.ok_or(PORTAL_RESPONSE_OTHER)?;
            let offered = build_candidates_from_catalog(
                cat,
                sc_params.allow_monitors(),
                sc_params.allow_windows(),
            );
            if offered.is_empty() {
                warn!(
                    session = self.session_key,
                    "no shareable sources for combined RemoteDesktop session"
                );
                return Err(PORTAL_RESPONSE_OTHER);
            }
            let opts = RemoteDesktopPickerOptions {
                device_types: params.device_types(),
                has_screencast: true,
                allow_monitors: sc_params.allow_monitors(),
                allow_windows: sc_params.allow_windows(),
                multiple: sc_params.multiple,
                allow_persist: persist_mode != PersistMode::DoNotPersist,
                cursor_mode: sc_params.cursor_mode.to_portal_bits(),
            };
            (offered, opts)
        } else {
            let opts = RemoteDesktopPickerOptions {
                device_types: params.device_types(),
                has_screencast: false,
                allow_monitors: false,
                allow_windows: false,
                multiple: false,
                allow_persist: persist_mode != PersistMode::DoNotPersist,
                cursor_mode: 1,
            };
            (Vec::new(), opts)
        };

        let thumb_guard = if offered.is_empty() {
            None
        } else {
            self.prepare_thumbnails(&request_id, &mut offered).await
        };
        if self.cancel_token.is_cancelled() {
            drop(thumb_guard);
            return Err(PORTAL_RESPONSE_CANCELLED);
        }

        let wire_candidates: Vec<_> = offered.iter().map(|o| o.candidate.clone()).collect();
        let decision = run_remote_desktop_picker_dialog(
            self.backend.picker.as_ref(),
            &request_id,
            self.app_id,
            &picker_opts,
            &wire_candidates,
            self.cancel_token,
        )
        .await;
        drop(thumb_guard);

        match decision {
            Ok(RemoteDesktopPickerDecision::Cancelled) => Err(PORTAL_RESPONSE_CANCELLED),
            Ok(RemoteDesktopPickerDecision::Accepted {
                granted_devices,
                selected_ids,
                persist,
            }) => {
                let sources = resolve_selected(&offered, selected_ids)?;
                Ok(Selection {
                    granted_devices,
                    sources,
                    should_issue_token: persist && persist_mode != PersistMode::DoNotPersist,
                    redeemed_token: None,
                })
            }
            Err(err) => {
                warn!(session = self.session_key, error = %err, "RemoteDesktop consent picker failed");
                Err(PORTAL_RESPONSE_OTHER)
            }
        }
    }

    async fn start_resources(
        &self,
        params: &StartParams,
        catalog: Option<&CaptureCatalog>,
        selection: Selection,
    ) -> Result<StartOutcome, u32> {
        let mut started_streams = Vec::with_capacity(selection.sources.len());
        let mut stream_infos = Vec::with_capacity(selection.sources.len());
        let mut regions = Vec::with_capacity(selection.sources.len());
        let restore_specs: Vec<RestoreTargetSpec> = selection
            .sources
            .iter()
            .map(|s| s.restore_spec.clone())
            .collect();

        if let Some(sc_params) = params.screencast.as_ref() {
            let label = sanitize_label(self.session_key);
            for (idx, source) in selection.sources.into_iter().enumerate() {
                let on_close = self.target_close_callback();
                match self
                    .backend
                    .media
                    .start_stream(
                        label.clone(),
                        idx,
                        source,
                        sc_params.cursor_mode,
                        self.cancel_token.clone(),
                        on_close,
                    )
                    .await
                {
                    Ok(started) => {
                        regions.push(StreamRegion {
                            node_id: started.info.node_id,
                            x: started.info.position.0,
                            y: started.info.position.1,
                            width: u32::try_from(started.info.size.0.max(1)).unwrap_or(1920),
                            height: u32::try_from(started.info.size.1.max(1)).unwrap_or(1080),
                            mapping_id: started.info.mapping_id.clone(),
                        });
                        stream_infos.push(started.info.clone());
                        started_streams.push(started);
                    }
                    Err(ScreenCastError::Cancelled) => {
                        stop_streams(started_streams);
                        return Err(PORTAL_RESPONSE_CANCELLED);
                    }
                    Err(err) => {
                        warn!(session = self.session_key, error = %err, "failed to start combined ScreenCast stream");
                        stop_streams(started_streams);
                        return Err(PORTAL_RESPONSE_OTHER);
                    }
                }
            }
        }

        let fallback_extent = catalog
            .and_then(|cat| {
                cat.outputs().first().map(|o| {
                    (
                        u32::try_from(o.logical_width.max(1)).unwrap_or(1920),
                        u32::try_from(o.logical_height.max(1)).unwrap_or(1080),
                    )
                })
            })
            .unwrap_or((1920, 1080));
        let translator = Arc::new(Mutex::new(RemoteInputTranslator::new(
            selection.granted_devices,
            regions,
            fallback_extent,
            self.backend.keysym_mapper.clone(),
        )));

        let want_pointer =
            (selection.granted_devices & (DEVICE_TYPE_POINTER | DEVICE_TYPE_TOUCHSCREEN)) != 0;
        let want_keyboard = (selection.granted_devices & DEVICE_TYPE_KEYBOARD) != 0;
        let virtual_input_id = if want_pointer || want_keyboard {
            match self.backend.wayland.create_virtual_input_session(
                want_pointer,
                want_keyboard,
                self.backend.keysym_mapper.keymap_bytes(),
            ) {
                Ok(id) => Some(id),
                Err(err) => {
                    warn!(session = self.session_key, error = %err, "failed to create virtual input session");
                    stop_streams(started_streams);
                    return Err(PORTAL_RESPONSE_OTHER);
                }
            }
        } else {
            None
        };

        let monitor_id = self.backend.next_monitor_id();
        let monitor_task = self
            .backend
            .wayland
            .add_monitor(monitor_id)
            .ok()
            .map(|rx| self.spawn_lock_abort_watcher(rx));

        let started = StartedRemoteDesktop {
            granted_devices: selection.granted_devices,
            streams: started_streams,
            translator,
            virtual_input_id,
            monitor_id: monitor_task.as_ref().map(|_| monitor_id),
            monitor_task,
            eis_cancel: None,
            eis_task: None,
        };

        Ok(StartOutcome {
            granted_devices: selection.granted_devices,
            streams: stream_infos,
            started,
            restore_specs,
            should_issue_token: selection.should_issue_token,
            redeemed_token: selection.redeemed_token,
        })
    }

    fn spawn_lock_abort_watcher(
        &self,
        mut rx: mpsc::UnboundedReceiver<PortalSessionMonitorEvent>,
    ) -> tokio::task::JoinHandle<()> {
        let sessions_reg = self.backend.sessions_registry.clone();
        let session_key = self.session_key.to_owned();
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                if matches!(
                    ev,
                    PortalSessionMonitorEvent::ScreensaverActiveChanged { active: true }
                ) {
                    debug!(
                        session = %session_key,
                        "aborting RemoteDesktop session on ext-session-lock"
                    );
                    let _ = sessions_reg
                        .close_session(&session_key, true, HashMap::new())
                        .await;
                    break;
                }
            }
        })
    }

    fn target_close_callback(&self) -> Arc<dyn Fn() + Send + Sync> {
        let reg = self.backend.sessions_registry.clone();
        let key = self.session_key.to_owned();
        Arc::new(move || {
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                let reg = reg.clone();
                let key = key.clone();
                rt.spawn(async move {
                    let _ = reg.close_session(&key, true, HashMap::new()).await;
                });
            }
        })
    }

    pub(super) fn finish(
        &self,
        params: StartParams,
        outcome: Result<StartOutcome, u32>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let exec = match outcome {
            Ok(exec) => exec,
            Err(code) => {
                self.rollback(params);
                return (code, HashMap::new());
            }
        };
        let encoded_streams = if params.screencast.is_some() {
            match encode_streams_owned_value(&exec.streams) {
                Ok(val) => Some(val),
                Err(_) => {
                    stop_started_remote(exec.started, &self.backend.wayland);
                    self.rollback(params);
                    return (PORTAL_RESPONSE_OTHER, HashMap::new());
                }
            }
        } else {
            None
        };
        if let Err(started) = self.commit(exec.started) {
            stop_started_remote(started, &self.backend.wayland);
            return (PORTAL_RESPONSE_CANCELLED, HashMap::new());
        }
        let issued_token = if exec.should_issue_token {
            self.issue_token(
                &params,
                exec.granted_devices,
                &exec.restore_specs,
                exec.redeemed_token.as_deref(),
            )
        } else {
            None
        };
        let mut results = HashMap::with_capacity(3);
        results.insert("devices".to_owned(), OwnedValue::from(exec.granted_devices));
        if let Some(streams_val) = encoded_streams {
            results.insert("streams".to_owned(), streams_val);
        }
        if let Some(token) = issued_token {
            results.insert(
                "restore_token".to_owned(),
                OwnedValue::from(Str::from(token)),
            );
        }
        (PORTAL_RESPONSE_SUCCESS, results)
    }

    pub(super) fn rollback(&self, params: StartParams) {
        let mut guard = self
            .backend
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(rec) = guard.get_mut(self.session_key)
            && matches!(rec.state, SessionState::Starting { .. })
        {
            rec.state = SessionState::Configuring {
                devices: params.devices,
                screencast: params.screencast,
            };
        }
    }

    fn commit(&self, started: StartedRemoteDesktop) -> Result<(), StartedRemoteDesktop> {
        let mut guard = self
            .backend
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(rec) = guard.get_mut(self.session_key)
            && matches!(rec.state, SessionState::Starting { .. })
        {
            rec.state = SessionState::Started(started);
            Ok(())
        } else {
            Err(started)
        }
    }

    fn issue_token(
        &self,
        params: &StartParams,
        granted_devices: u32,
        specs: &[RestoreTargetSpec],
        redeemed_token: Option<&str>,
    ) -> Option<String> {
        let now = current_unix_ms();
        let cursor_mode = params
            .screencast
            .as_ref()
            .map_or(1, |sc| sc.cursor_mode.to_portal_bits());
        let persist_mode = Self::effective_persist_mode(params);
        let rec = RestoreTokenRecord::for_remote_desktop(
            granted_devices,
            specs,
            cursor_mode,
            persist_mode,
            now,
        );
        match self
            .backend
            .restore_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .rotate(self.app_id, redeemed_token, rec, now)
        {
            Ok(token) => token,
            Err(err) => {
                warn!(session = %self.session_key, error = %err, "failed to store RemoteDesktop restore token");
                None
            }
        }
    }
}

fn stop_streams(streams: Vec<StartedMediaStream>) {
    for mut stream in streams {
        stream.stop();
    }
}

fn resolve_selected(
    offered: &[OfferedCandidate],
    selected_ids: Vec<String>,
) -> Result<Vec<ResolvedCaptureSource>, u32> {
    let mut chosen = Vec::with_capacity(selected_ids.len());
    for id in selected_ids {
        let Some(entry) = offered.iter().find(|o| o.candidate.id == id) else {
            return Err(PORTAL_RESPONSE_OTHER);
        };
        if let Some(output) = &entry.output {
            let width = u32::try_from(output.logical_width.max(1))
                .unwrap_or(1920)
                .max(1);
            let height = u32::try_from(output.logical_height.max(1))
                .unwrap_or(1080)
                .max(1);
            chosen.push(ResolvedCaptureSource {
                id: format!("monitor:{}", output.connector_name),
                target: crate::wayland_capture::CaptureTarget::Output(
                    output.connector_name.clone(),
                ),
                restore_spec: RestoreTargetSpec {
                    target_kind: crate::restore_tokens::RestoreTargetKind::Monitor,
                    connector_name: Some(output.connector_name.clone()),
                    target_app_id: None,
                    window_title_hint: None,
                },
                source_type: crate::screencast::SOURCE_TYPE_MONITOR,
                mapping_id: output.connector_name.clone(),
                target_label: output.connector_name.clone(),
                position: (output.logical_x, output.logical_y),
                width,
                height,
                max_refresh_hz: output.refresh_hz(),
            });
        } else if let Some(toplevel) = &entry.toplevel {
            let label = if !toplevel.title.is_empty() {
                toplevel.title.clone()
            } else if !toplevel.app_id.is_empty() {
                toplevel.app_id.clone()
            } else {
                toplevel.identifier.clone()
            };
            chosen.push(ResolvedCaptureSource {
                id: format!("window:{}", toplevel.identifier),
                target: crate::wayland_capture::CaptureTarget::Toplevel(
                    toplevel.identifier.clone(),
                ),
                restore_spec: RestoreTargetSpec {
                    target_kind: crate::restore_tokens::RestoreTargetKind::Window,
                    connector_name: None,
                    target_app_id: (!toplevel.app_id.is_empty()).then(|| toplevel.app_id.clone()),
                    window_title_hint: (!toplevel.title.is_empty()).then(|| toplevel.title.clone()),
                },
                source_type: crate::screencast::SOURCE_TYPE_WINDOW,
                mapping_id: toplevel.identifier.clone(),
                target_label: label,
                position: (0, 0),
                width: entry.candidate.width.max(1),
                height: entry.candidate.height.max(1),
                max_refresh_hz: 60,
            });
        } else {
            return Err(PORTAL_RESPONSE_OTHER);
        }
    }
    Ok(chosen)
}

fn sanitize_label(session_key: &str) -> String {
    let tail = session_key.rsplit('/').next().unwrap_or("rd");
    let cleaned: String = tail
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(32)
        .collect();
    if cleaned.is_empty() {
        "rd".to_owned()
    } else {
        cleaned
    }
}
