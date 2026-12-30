// SPDX-License-Identifier: MIT

use serde::Serialize;
use tear_host::Failure;
use tempfile::TempDir;

use super::{
    actions::PortalAction, backends_ops::BackendsOps, dmabuf_ops::DmabufOps,
    picker_settings_ops::PickerSettingsOps, pool_ops::PoolOps, pw_ops::PwOps,
    registry_ops::RegistryOps, token_ops::TokenOps,
};

#[derive(Clone, Debug, Serialize)]
pub struct PortalSnap {
    pub active_requests: usize,
    pub active_sessions: usize,
    pub restore_tokens: usize,
    pub pool_generation: u64,
    pub pool_free: usize,
}

pub struct PortalApp {
    _tmp: TempDir,
    rt: tokio::runtime::Runtime,
    registry: RegistryOps,
    backends: BackendsOps,
    pw: PwOps,
    pool: PoolOps,
    dmabuf: DmabufOps,
    tokens: TokenOps,
    picker_settings: PickerSettingsOps,
    pub err: Option<(String, String)>,
}

impl PortalApp {
    pub fn open() -> Result<Self, Failure> {
        let tmp =
            TempDir::new().map_err(|e| Failure::assert("tempdir", format!("tempdir: {e}")))?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| Failure::assert("tokio-rt", format!("tokio runtime: {e}")))?;
        let store_path = tmp.path().join("restore-tokens.json");
        let thumb_root = tmp.path().join("thumbs");
        Ok(Self {
            _tmp: tmp,
            rt,
            registry: RegistryOps::new(),
            backends: BackendsOps::new(thumb_root.clone()),
            pw: PwOps::new(),
            pool: PoolOps::new().map_err(|e| Failure::assert("pool-init", e))?,
            dmabuf: DmabufOps::new().map_err(|e| Failure::assert("dmabuf-init", e))?,
            tokens: TokenOps::new(store_path),
            picker_settings: PickerSettingsOps::new(thumb_root),
            err: None,
        })
    }

    pub fn snapshot(&self) -> PortalSnap {
        PortalSnap {
            active_requests: self.registry.active_request_count(),
            active_sessions: self.registry.active_session_count(),
            restore_tokens: self.tokens.token_count(),
            pool_generation: self.pool.generation(),
            pool_free: self.pool.free_count(),
        }
    }

    pub fn step(&mut self, action: PortalAction) {
        self.err = None;
        if let Err(err) = self.run_action(action) {
            self.err = Some(err);
            return;
        }
        if let Err(err) = self.registry.verify_invariants() {
            self.err = Some(err);
            return;
        }
        if let Err(err) = self.pool.verify_invariants() {
            self.err = Some(err);
        }
    }

    fn run_action(&mut self, action: PortalAction) -> Result<(), (String, String)> {
        match action {
            PortalAction::BeginRequest(_)
            | PortalAction::CancelRequest(_)
            | PortalAction::FinishRequest { .. }
            | PortalAction::CancelAllRequests
            | PortalAction::RegisterSession(_)
            | PortalAction::CloseSessionByCaller { .. }
            | PortalAction::DisconnectOwner(_)
            | PortalAction::CloseAllSessions
            | PortalAction::ShortcutsCreateAndBind(_)
            | PortalAction::ScreenCastFullLifecycle(_) => self.run_registry_action(action),
            PortalAction::IssueRestoreToken(_)
            | PortalAction::RedeemRestoreToken { .. }
            | PortalAction::RotateRestoreToken { .. }
            | PortalAction::RevokeRestoreToken(_)
            | PortalAction::AdvanceTokenClock { .. }
            | PortalAction::ReloadRestoreStore
            | PortalAction::TamperRestoreStore(_)
            | PortalAction::PickerCatalogAndStorageStep(_)
            | PortalAction::UpdatePortalSettings(_) => self.run_store_action(action),
            _ => self.run_media_action(action),
        }
    }

    fn run_registry_action(&mut self, action: PortalAction) -> Result<(), (String, String)> {
        match action {
            PortalAction::BeginRequest(spec) => self.registry.begin_request(spec),
            PortalAction::CancelRequest(slot) => self.registry.cancel_request(slot),
            PortalAction::FinishRequest { slot, drop_guard } => {
                self.registry.finish_request(&self.rt, slot, drop_guard)
            }
            PortalAction::CancelAllRequests => self.registry.cancel_all_requests(),
            PortalAction::RegisterSession(spec) => self.registry.register_session(spec),
            PortalAction::CloseSessionByCaller { slot, caller } => self
                .registry
                .close_session_by_caller(&self.rt, slot, caller),
            PortalAction::DisconnectOwner(owner) => self.registry.disconnect_owner(&self.rt, owner),
            PortalAction::CloseAllSessions => self.registry.close_all_sessions(&self.rt),
            PortalAction::ShortcutsCreateAndBind(spec) => {
                self.backends.shortcuts_create_and_bind(&self.rt, spec)
            }
            PortalAction::ScreenCastFullLifecycle(spec) => {
                self.backends.screencast_lifecycle(&self.rt, spec)
            }
            _ => Ok(()),
        }
    }

    fn run_store_action(&mut self, action: PortalAction) -> Result<(), (String, String)> {
        match action {
            PortalAction::IssueRestoreToken(spec) => self.tokens.issue_token(spec),
            PortalAction::RedeemRestoreToken {
                app_slot,
                wrong_app,
            } => self.tokens.redeem_token(super::token_ops::RedeemRequest {
                slot: super::token_ops::AppSlot(app_slot),
                wrong_app,
                catalog: self.picker_settings.catalog(),
            }),
            PortalAction::RotateRestoreToken {
                app_slot,
                persist_mode,
            } => self.tokens.rotate_token(super::token_ops::RotateRequest {
                slot: super::token_ops::AppSlot(app_slot),
                persist_mode: kylver_portal::restore_tokens::PersistMode::from_portal_u32(
                    persist_mode,
                )
                .unwrap_or(kylver_portal::restore_tokens::PersistMode::DoNotPersist),
            }),
            PortalAction::RevokeRestoreToken(app_slot) => self
                .tokens
                .revoke_token(super::token_ops::AppSlot(app_slot)),
            PortalAction::AdvanceTokenClock { days } => {
                self.tokens
                    .advance_clock(std::time::Duration::from_secs(days.saturating_mul(86_400)));
                Ok(())
            }
            PortalAction::ReloadRestoreStore => self.tokens.reload_store(),
            PortalAction::TamperRestoreStore(kind) => self.tokens.tamper_store(kind),
            PortalAction::PickerCatalogAndStorageStep(spec) => {
                self.picker_settings.picker_step(spec)
            }
            PortalAction::UpdatePortalSettings(spec) => self.picker_settings.update_settings(spec),
            _ => Ok(()),
        }
    }

    fn run_media_action(&mut self, action: PortalAction) -> Result<(), (String, String)> {
        match action {
            PortalAction::NegotiatePwFormat(case) => self.pw.negotiate_pw_format(case),
            PortalAction::PwStreamStateStep(step) => self.pw.stream_state_step(step),
            PortalAction::PoolAcquire => self.pool.acquire(),
            PortalAction::PoolQueue(slot) => self.pool.queue(slot),
            PortalAction::PoolRelease(slot) => self.pool.release(slot),
            PortalAction::PoolResize(spec) => self.pool.resize(spec),
            PortalAction::ValidateDmabuf(case) => self.dmabuf.validate_dmabuf(case),
            PortalAction::SyncTimelineStep(spec) => self.dmabuf.sync_timeline_step(spec),
            _ => Ok(()),
        }
    }
}
