// SPDX-License-Identifier: MIT

//! A single Start request, from the ownership check through stream commit or rollback.

use super::{
    ResolvedCaptureSource, ScreenCastBackend, ScreenCastError, ScreenCastStreamInfo,
    SelectSourcesParams, SessionState, StartedMediaStream, caller_matches_session,
    encode_streams_owned_value, match_restore_record_to_catalog, stop_streams,
};
use crate::{
    picker_client::{
        OfferedCandidate, PickerDecision, PortalPickerOptions, ThumbnailDirGuard,
        bound_picker_request_id, build_candidates_from_catalog, run_picker_dialog,
    },
    request::{
        PORTAL_RESPONSE_CANCELLED, PORTAL_RESPONSE_OTHER, PORTAL_RESPONSE_SUCCESS,
        RequestCancelToken,
    },
    restore_tokens::{PersistMode, RestoreTargetSpec, RestoreTokenRecord, current_unix_ms},
    wayland_capture::CaptureCatalog,
};
use std::{collections::HashMap, sync::Arc};
use tracing::{debug, warn};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Str};

pub(super) struct StartRequest<'a> {
    pub(super) backend: &'a ScreenCastBackend,
    pub(super) request_handle: &'a OwnedObjectPath,
    pub(super) session_key: &'a str,
    pub(super) app_id: &'a str,
    pub(super) cancel_token: &'a RequestCancelToken,
}

struct Selection {
    sources: Vec<ResolvedCaptureSource>,
    should_issue_token: bool,
    redeemed_token: Option<String>,
}

pub(super) struct StartExecutionOutcome {
    streams: Vec<ScreenCastStreamInfo>,
    started_handles: Vec<StartedMediaStream>,
    restore_specs: Vec<RestoreTargetSpec>,
    should_issue_token: bool,
    redeemed_token: Option<String>,
}

impl StartRequest<'_> {
    // Atomically verify ownership and transition SourcesSelected -> Starting { cancel }.
    pub(super) fn begin(&self, caller_bus_name: Option<&str>) -> Option<SelectSourcesParams> {
        let mut guard = self
            .backend
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let record = guard.get_mut(self.session_key)?;
        if !caller_matches_session(record, self.app_id, caller_bus_name) {
            return None;
        }
        let prev = std::mem::replace(
            &mut record.state,
            SessionState::Starting {
                cancel: self.cancel_token.clone(),
            },
        );
        match prev {
            SessionState::SourcesSelected(p) => Some(p),
            other => {
                record.state = other;
                None
            }
        }
    }

    pub(super) async fn execute(
        &self,
        params: &SelectSourcesParams,
    ) -> Result<StartExecutionOutcome, u32> {
        let session_key = self.session_key;
        let cancel_token = self.cancel_token;
        if cancel_token.is_cancelled() {
            return Err(PORTAL_RESPONSE_CANCELLED);
        }

        let catalog = self.backend.media.catalog().map_err(|err| {
            warn!(session = session_key, error = %err, "ScreenCast catalog unavailable");
            PORTAL_RESPONSE_OTHER
        })?;

        let selection = match self.restore(params, &catalog) {
            Some(selection) => selection,
            None => self.pick(params, &catalog).await?,
        };
        if cancel_token.is_cancelled() {
            return Err(PORTAL_RESPONSE_CANCELLED);
        }

        self.start_streams(params, selection).await
    }

    fn restore(&self, params: &SelectSourcesParams, catalog: &CaptureCatalog) -> Option<Selection> {
        let token = params.restore_token.as_deref()?;
        let app_id = self.app_id;
        let session_key = self.session_key;
        let now = current_unix_ms();
        let record = self
            .backend
            .restore_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .redeem(app_id, token, now)?;
        let matched = match_restore_record_to_catalog(&record, params, catalog)?;
        debug!(
            session = session_key,
            app_id,
            stream_count = matched.len(),
            "auto-matched ScreenCast sources from restore token"
        );
        Some(Selection {
            sources: matched,
            redeemed_token: Some(token.to_owned()),
            should_issue_token: params.persist_mode != PersistMode::DoNotPersist,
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
        params: &SelectSourcesParams,
        catalog: &CaptureCatalog,
    ) -> Result<Selection, u32> {
        let session_key = self.session_key;
        let cancel_token = self.cancel_token;
        let mut offered =
            build_candidates_from_catalog(catalog, params.allow_monitors(), params.allow_windows());
        if offered.is_empty() {
            warn!(
                session = session_key,
                "no shareable ScreenCast sources available"
            );
            return Err(PORTAL_RESPONSE_OTHER);
        }

        let request_id = bound_picker_request_id(self.request_handle.as_str());
        let thumb_guard = self.prepare_thumbnails(&request_id, &mut offered).await;
        if cancel_token.is_cancelled() {
            drop(thumb_guard);
            return Err(PORTAL_RESPONSE_CANCELLED);
        }

        let wire_candidates: Vec<_> = offered.iter().map(|o| o.candidate.clone()).collect();
        let picker_opts = PortalPickerOptions {
            allow_monitors: params.allow_monitors(),
            allow_windows: params.allow_windows(),
            multiple: params.multiple,
            allow_persist: params.persist_mode != PersistMode::DoNotPersist,
            cursor_mode: params.cursor_mode.to_portal_bits(),
        };

        let decision = run_picker_dialog(
            self.backend.picker.as_ref(),
            &request_id,
            self.app_id,
            &picker_opts,
            &wire_candidates,
            cancel_token,
        )
        .await;

        // Drop ephemeral thumbnails immediately once PickSources settles or cancels.
        drop(thumb_guard);

        match decision {
            Ok(PickerDecision::Cancelled) => Err(PORTAL_RESPONSE_CANCELLED),
            Ok(PickerDecision::Selected {
                selected_ids,
                persist,
            }) => {
                let should_issue_token =
                    persist && params.persist_mode != PersistMode::DoNotPersist;
                let sources = resolve_selected(&offered, selected_ids)?;
                Ok(Selection {
                    sources,
                    should_issue_token,
                    redeemed_token: None,
                })
            }
            Err(err) => {
                warn!(session = session_key, error = %err, "ScreenCast source picker failed");
                Err(PORTAL_RESPONSE_OTHER)
            }
        }
    }

    async fn start_streams(
        &self,
        params: &SelectSourcesParams,
        selection: Selection,
    ) -> Result<StartExecutionOutcome, u32> {
        let Selection {
            sources: resolved_sources,
            should_issue_token,
            redeemed_token,
        } = selection;
        let session_key = self.session_key;
        let session_label = sanitize_session_label(session_key);
        let mut started_handles: Vec<StartedMediaStream> =
            Vec::with_capacity(resolved_sources.len());
        let mut stream_infos: Vec<ScreenCastStreamInfo> =
            Vec::with_capacity(resolved_sources.len());
        let restore_specs: Vec<RestoreTargetSpec> = resolved_sources
            .iter()
            .map(|s| s.restore_spec.clone())
            .collect();

        for (idx, source) in resolved_sources.into_iter().enumerate() {
            let on_target_closed = self.target_close_callback();
            match self
                .backend
                .media
                .start_stream(
                    session_label.clone(),
                    idx,
                    source,
                    params.cursor_mode,
                    self.cancel_token.clone(),
                    on_target_closed,
                )
                .await
            {
                Ok(started) => {
                    stream_infos.push(started.info.clone());
                    started_handles.push(started);
                }
                Err(ScreenCastError::Cancelled) => {
                    stop_streams(started_handles);
                    return Err(PORTAL_RESPONSE_CANCELLED);
                }
                Err(err) => {
                    warn!(session = session_key, error = %err, "failed to start ScreenCast stream");
                    stop_streams(started_handles);
                    return Err(PORTAL_RESPONSE_OTHER);
                }
            }
        }

        Ok(StartExecutionOutcome {
            streams: stream_infos,
            started_handles,
            restore_specs,
            should_issue_token,
            redeemed_token,
        })
    }

    fn target_close_callback(&self) -> Arc<dyn Fn() + Send + Sync> {
        let sess_reg = self.backend.sessions_registry.clone();
        let sess_key_owned = self.session_key.to_owned();
        Arc::new(move || {
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                let reg = sess_reg.clone();
                let key = sess_key_owned.clone();
                rt.spawn(async move {
                    let _ = reg.close_session(&key, true, HashMap::new()).await;
                });
            }
        })
    }

    pub(super) fn finish(
        &self,
        params: SelectSourcesParams,
        outcome: Result<StartExecutionOutcome, u32>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let exec = match outcome {
            Ok(exec) => exec,
            Err(code) => {
                self.rollback(params);
                return (code, HashMap::new());
            }
        };
        // Encode wire streams payload BEFORE committing SessionState::Started so an
        // encoding error never leaves orphan running streams behind.
        let Ok(streams_val) = encode_streams_owned_value(&exec.streams) else {
            stop_streams(exec.started_handles);
            self.rollback(params);
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        // Commit Started state unless Session.Close() raced while starting; stop handles
        // strictly OUTSIDE the sessions mutex if closed concurrently.
        if let Err(handles) = self.commit(exec.started_handles) {
            stop_streams(handles);
            return (PORTAL_RESPONSE_CANCELLED, HashMap::new());
        }
        // Only persist/rotate restore tokens AFTER SessionState::Started is committed.
        let issued_token = if exec.should_issue_token {
            self.issue_token(&params, &exec.restore_specs, exec.redeemed_token.as_deref())
        } else {
            None
        };
        let mut results = HashMap::with_capacity(2);
        results.insert("streams".to_owned(), streams_val);
        if let Some(token) = issued_token {
            results.insert(
                "restore_token".to_owned(),
                OwnedValue::from(Str::from(token)),
            );
        }
        (PORTAL_RESPONSE_SUCCESS, results)
    }

    fn rollback(&self, params: SelectSourcesParams) {
        // Roll back Starting -> SourcesSelected if session was not closed concurrently.
        let mut guard = self
            .backend
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(rec) = guard.get_mut(self.session_key)
            && matches!(rec.state, SessionState::Starting { .. })
        {
            rec.state = SessionState::SourcesSelected(params);
        }
    }

    fn commit(&self, streams: Vec<StartedMediaStream>) -> Result<(), Vec<StartedMediaStream>> {
        let mut guard = self
            .backend
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(rec) = guard.get_mut(self.session_key)
            && matches!(rec.state, SessionState::Starting { .. })
        {
            rec.state = SessionState::Started { streams };
            Ok(())
        } else {
            Err(streams)
        }
    }

    fn issue_token(
        &self,
        params: &SelectSourcesParams,
        specs: &[RestoreTargetSpec],
        redeemed_token: Option<&str>,
    ) -> Option<String> {
        let session_key = self.session_key;
        let now = current_unix_ms();
        let rec = RestoreTokenRecord::from_targets(
            specs,
            params.cursor_mode.to_portal_bits(),
            params.persist_mode,
            now,
        )?;
        match self
            .backend
            .restore_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .rotate(self.app_id, redeemed_token, rec, now)
        {
            Ok(token) => token,
            Err(err) => {
                warn!(session = %session_key, error = %err, "failed to store ScreenCast restore token");
                None
            }
        }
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
            chosen.push(ResolvedCaptureSource::from_output(output));
        } else if let Some(toplevel) = &entry.toplevel {
            chosen.push(ResolvedCaptureSource::from_toplevel(
                toplevel,
                entry.candidate.width,
                entry.candidate.height,
            ));
        } else {
            return Err(PORTAL_RESPONSE_OTHER);
        }
    }
    Ok(chosen)
}

fn sanitize_session_label(session_key: &str) -> String {
    let tail = session_key.rsplit('/').next().unwrap_or("session");
    let cleaned: String = tail
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(32)
        .collect();
    if cleaned.is_empty() {
        "session".to_owned()
    } else {
        cleaned
    }
}
