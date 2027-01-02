// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    os::unix::fs::symlink,
    path::PathBuf,
};

use kylver_portal::{
    restore_tokens::{
        PERSIST_MODE_PERSISTENT, PersistMode, RESTORE_TOKEN_TTL_MS, RestoreTargetKind,
        RestoreTargetSpec, RestoreTokenRecord, RestoreTokenStore,
    },
    screencast::{match_restore_record_to_catalog, parse_select_sources_options},
    wayland_capture::CaptureCatalog,
};
use zbus::zvariant::{OwnedValue, Str};

use super::actions::{TamperKind, TokenIssueSpec};

const BASE_UNIX_MS: u64 = 1_700_000_000_000;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct AppSlot(pub u8);

impl AppSlot {
    fn normalized(self) -> Self {
        Self(self.0 % 2)
    }

    fn other(self) -> Self {
        Self(1 - self.normalized().0)
    }

    fn app_id(self) -> String {
        format!("org.kylver.app{}", self.normalized().0)
    }
}

pub struct RedeemRequest<'a> {
    pub slot: AppSlot,
    pub wrong_app: bool,
    pub catalog: &'a CaptureCatalog,
}

pub struct RotateRequest {
    pub slot: AppSlot,
    pub persist_mode: PersistMode,
}

#[derive(Clone)]
struct TrackedToken {
    token: String,
    persist_mode: u32,
    updated_ms: u64,
}

pub struct TokenOps {
    store_path: PathBuf,
    store: RestoreTokenStore,
    now_ms: u64,
    tracked_tokens: BTreeMap<AppSlot, TrackedToken>,
}

impl TokenOps {
    pub fn new(store_path: PathBuf) -> Self {
        Self {
            store: RestoreTokenStore::load_from_path(store_path.clone(), BASE_UNIX_MS),
            store_path,
            now_ms: BASE_UNIX_MS,
            tracked_tokens: BTreeMap::new(),
        }
    }

    pub fn token_count(&self) -> usize {
        self.store.len()
    }

    fn make_record(&self, spec: &TokenIssueSpec, app_id: &str) -> RestoreTokenRecord {
        let target = if spec.target_monitor {
            RestoreTargetSpec {
                target_kind: RestoreTargetKind::Monitor,
                connector_name: Some("DP-1".to_owned()),
                target_app_id: None,
                window_title_hint: None,
            }
        } else {
            RestoreTargetSpec {
                target_kind: RestoreTargetKind::Window,
                connector_name: None,
                target_app_id: Some(app_id.to_owned()),
                window_title_hint: Some("Editor".to_owned()),
            }
        };
        RestoreTokenRecord::from_targets(
            &[target],
            1,
            PersistMode::from_portal_u32(spec.persist_mode).unwrap_or(PersistMode::DoNotPersist),
            self.now_ms,
        )
        .expect("non-empty targets")
    }

    pub fn issue_token(&mut self, spec: TokenIssueSpec) -> Result<(), (String, String)> {
        let slot = AppSlot(spec.app_slot).normalized();
        let app_id = slot.app_id();
        let rec = self.make_record(&spec, &app_id);
        let res = self
            .store
            .issue(&app_id, rec, self.now_ms)
            .map_err(|e| ("issue-token".to_owned(), e.to_string()))?;
        if spec.persist_mode == 0 {
            if res.is_some() {
                return Err((
                    "do-not-persist-issued-token".to_owned(),
                    "PersistMode::DoNotPersist returned a token".to_owned(),
                ));
            }
            return Ok(());
        }
        let Some(token) = res else {
            return Err((
                "persist-issue-returned-none".to_owned(),
                format!("persist_mode={} returned None", spec.persist_mode),
            ));
        };
        self.tracked_tokens.insert(
            slot,
            TrackedToken {
                token,
                persist_mode: spec.persist_mode,
                updated_ms: self.now_ms,
            },
        );
        Ok(())
    }

    pub fn redeem_token(&mut self, req: RedeemRequest<'_>) -> Result<(), (String, String)> {
        let slot = req.slot.normalized();
        let Some(tracked) = self.tracked_tokens.get(&slot).cloned() else {
            return Ok(());
        };
        if req.wrong_app {
            return self.verify_wrong_app_redeem(slot, &tracked.token);
        }
        self.verify_owner_redeem(slot, &tracked, req.catalog)
    }

    fn verify_wrong_app_redeem(
        &mut self,
        slot: AppSlot,
        token: &str,
    ) -> Result<(), (String, String)> {
        let other_app = slot.other().app_id();
        if self.store.redeem(&other_app, token, self.now_ms).is_some() {
            return Err((
                "cross-app-token-redeemed".to_owned(),
                format!("app {other_app} redeemed token of {}", slot.app_id()),
            ));
        }
        Ok(())
    }

    fn verify_owner_redeem(
        &mut self,
        slot: AppSlot,
        tracked: &TrackedToken,
        catalog: &CaptureCatalog,
    ) -> Result<(), (String, String)> {
        let owner_app = slot.app_id();
        let expired = self.now_ms.saturating_sub(tracked.updated_ms) > RESTORE_TOKEN_TTL_MS;
        let redeemed = self.store.redeem(&owner_app, &tracked.token, self.now_ms);
        if expired {
            if redeemed.is_some() {
                return Err((
                    "expired-token-redeemed".to_owned(),
                    "expired restore token was redeemed".to_owned(),
                ));
            }
            self.tracked_tokens.remove(&slot);
            return Ok(());
        }
        let Some(rec) = redeemed else {
            return Err((
                "valid-token-not-redeemed".to_owned(),
                format!("valid restore token for {owner_app} failed redemption"),
            ));
        };
        if let Some(entry) = self.tracked_tokens.get_mut(&slot) {
            entry.updated_ms = self.now_ms;
        }
        verify_restore_selection_matching(&rec, &tracked.token, catalog)
    }

    pub fn rotate_token(&mut self, req: RotateRequest) -> Result<(), (String, String)> {
        let slot = req.slot.normalized();
        let app_id = slot.app_id();
        let persist_u32 = match req.persist_mode {
            PersistMode::DoNotPersist => 0,
            PersistMode::Application => 1,
            PersistMode::Persistent => PERSIST_MODE_PERSISTENT,
        };
        let old = self.tracked_tokens.get(&slot).map(|t| t.token.clone());
        let rec = self.make_record(
            &TokenIssueSpec {
                app_slot: slot.0,
                persist_mode: persist_u32,
                target_monitor: true,
            },
            &app_id,
        );
        let next = self
            .store
            .rotate(&app_id, old.as_deref(), rec, self.now_ms)
            .map_err(|e| ("rotate-token".to_owned(), e.to_string()))?;
        if let Some(old_tok) = old
            && self.store.redeem(&app_id, &old_tok, self.now_ms).is_some()
        {
            return Err((
                "rotated-old-token-still-valid".to_owned(),
                "old restore token remained redeemable after rotation".to_owned(),
            ));
        }
        match next {
            Some(token) => {
                self.tracked_tokens.insert(
                    slot,
                    TrackedToken {
                        token,
                        persist_mode: persist_u32,
                        updated_ms: self.now_ms,
                    },
                );
            }
            None => {
                self.tracked_tokens.remove(&slot);
            }
        }
        Ok(())
    }

    pub fn revoke_token(&mut self, slot: AppSlot) -> Result<(), (String, String)> {
        let slot = slot.normalized();
        let Some(tracked) = self.tracked_tokens.remove(&slot) else {
            return Ok(());
        };
        let app_id = slot.app_id();
        let _ = self
            .store
            .revoke(&app_id, &tracked.token)
            .map_err(|e| ("revoke-token".to_owned(), e.to_string()))?;
        if self
            .store
            .redeem(&app_id, &tracked.token, self.now_ms)
            .is_some()
        {
            return Err((
                "revoked-token-redeemed".to_owned(),
                "revoked restore token was still redeemable".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn advance_clock(&mut self, days: std::time::Duration) {
        let delta_ms = u64::try_from(days.as_millis()).unwrap_or(u64::MAX);
        self.now_ms = self.now_ms.saturating_add(delta_ms);
        let _ = self.store.prune_expired(self.now_ms);
        let now = self.now_ms;
        self.tracked_tokens
            .retain(|_, t| now.saturating_sub(t.updated_ms) <= RESTORE_TOKEN_TTL_MS);
    }

    pub fn reload_store(&mut self) -> Result<(), (String, String)> {
        self.store = RestoreTokenStore::load_from_path(self.store_path.clone(), self.now_ms);
        let now = self.now_ms;
        self.tracked_tokens.retain(|_, t| {
            t.persist_mode == PERSIST_MODE_PERSISTENT
                && now.saturating_sub(t.updated_ms) <= RESTORE_TOKEN_TTL_MS
        });
        for (&slot, tracked) in &self.tracked_tokens {
            let app_id = slot.app_id();
            if self
                .store
                .redeem(&app_id, &tracked.token, self.now_ms)
                .is_none()
            {
                return Err((
                    "persistent-token-lost-on-reload".to_owned(),
                    format!("persistent token for {app_id} did not survive disk reload"),
                ));
            }
        }
        Ok(())
    }

    pub fn tamper_store(&mut self, kind: TamperKind) -> Result<(), (String, String)> {
        self.write_tampered_file(kind)?;
        let loaded = RestoreTokenStore::load_from_path(self.store_path.clone(), self.now_ms);
        if !loaded.is_empty() {
            return Err((
                "tampered-store-not-empty".to_owned(),
                format!("tampered store ({kind:?}) loaded {} entries", loaded.len()),
            ));
        }
        if kind == TamperKind::SymlinkTarget {
            self.verify_symlink_write_refused(loaded)?;
        }
        self.store = RestoreTokenStore::load_from_path(self.store_path.clone(), self.now_ms);
        self.tracked_tokens.clear();
        Ok(())
    }

    fn write_tampered_file(&self, kind: TamperKind) -> Result<(), (String, String)> {
        let _ = fs::remove_file(&self.store_path);
        match kind {
            TamperKind::InvalidJson => fs::write(&self.store_path, b"{not-valid-json")
                .map_err(|e| ("tamper-write".to_owned(), e.to_string())),
            TamperKind::WrongVersion => {
                fs::write(&self.store_path, br#"{"version":999,"entries":[]}"#)
                    .map_err(|e| ("tamper-write".to_owned(), e.to_string()))
            }
            TamperKind::SymlinkTarget => {
                let decoy = self.store_path.with_extension("decoy");
                fs::write(&decoy, br#"{"version":1,"entries":[]}"#)
                    .map_err(|e| ("tamper-decoy".to_owned(), e.to_string()))?;
                symlink(&decoy, &self.store_path)
                    .map_err(|e| ("tamper-symlink".to_owned(), e.to_string()))
            }
        }
    }

    fn verify_symlink_write_refused(
        &self,
        mut probe: RestoreTokenStore,
    ) -> Result<(), (String, String)> {
        let rec = self.make_record(
            &TokenIssueSpec {
                app_slot: 0,
                persist_mode: PERSIST_MODE_PERSISTENT,
                target_monitor: true,
            },
            "org.kylver.app0",
        );
        if probe.issue("org.kylver.app0", rec, self.now_ms).is_ok() {
            return Err((
                "symlink-store-write-allowed".to_owned(),
                "RestoreTokenStore wrote through symlink target".to_owned(),
            ));
        }
        let _ = fs::remove_file(&self.store_path);
        Ok(())
    }
}

fn verify_restore_selection_matching(
    rec: &RestoreTokenRecord,
    token: &str,
    catalog: &CaptureCatalog,
) -> Result<(), (String, String)> {
    let mut opts = HashMap::new();
    opts.insert("types".to_owned(), OwnedValue::from(3_u32));
    opts.insert(
        "restore_token".to_owned(),
        OwnedValue::from(Str::from(token.to_owned())),
    );
    let params = parse_select_sources_options(&opts)
        .map_err(|e| ("parse-select-opts".to_owned(), e.to_string()))?;
    let _ = match_restore_record_to_catalog(rec, &params, catalog);
    Ok(())
}
