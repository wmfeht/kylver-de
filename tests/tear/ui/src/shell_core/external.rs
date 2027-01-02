// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_luau::ModalSpec;
use kylver_protocol::ipc::{KeyboardLayoutSnapshot, XkbLayoutEntry};
use kylver_services::PamAuthResult;
use kylver_shell_core::{
    ActiveModal, BarEdge, LUAU_PANEL_SURFACE_ID, LockStatusSnapshot, MAX_PASSWORD_CHARS,
    OutputInfo, PopoutKind, PopupCardSpec, SurfaceContext, resolve_modal_xkb_layout,
};

use super::popups::section_from_u8;
use super::{ShellCoreAction, ShellCoreApp, bar_rect};

struct LuauRefreshArgs {
    output_gid: Option<u32>,
    output_name: String,
    size: (f32, f32),
    scale: f32,
}

fn luau_card_spec(owner_id: String, section: u8, mon_gid: Option<u32>) -> PopupCardSpec {
    PopupCardSpec {
        panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
        owner_id,
        section: section_from_u8(section),
        anchor_rect: bar_rect(1200.0),
        size: (320.0, 260.0),
        max_height: None,
        bar_edge: BarEdge::Top,
        bar_thickness: 30.0,
        gaps_out: 8.0,
        monitor_size: (1920.0, 1080.0),
        monitor_global_id: mon_gid,
        outside_click_dismiss: true,
    }
}

fn pam_result_from_u8(kind: u8) -> PamAuthResult {
    match kind % 5 {
        0 => PamAuthResult::Authenticated,
        1 => PamAuthResult::Denied {
            message: "Wrong password".to_owned(),
        },
        2 => PamAuthResult::LockedOut {
            message: String::new(),
        },
        3 => PamAuthResult::Error("PAM backend offline".to_owned()),
        _ => PamAuthResult::Denied {
            message: "   ".to_owned(),
        },
    }
}

fn is_content_id_unnormalized(owner: Option<&str>, content: &str) -> bool {
    content.trim().is_empty() || owner == Some(content)
}

fn is_secure_snapshot_valid(locked: bool, snap: &LockStatusSnapshot) -> bool {
    locked
        && snap.session_locked
        && !snap.surfaces.is_empty()
        && snap.surfaces.iter().all(|s| s.committed)
}

impl ShellCoreApp {
    pub(super) fn apply_external(&mut self, action: ShellCoreAction) {
        use ShellCoreAction::*;
        match action {
            RequestLuauPopout { .. }
            | ReplacePopoutWithReturn { .. }
            | PopReturnPopout
            | DismissIfOwnerOrContent { .. }
            | RefreshLuauPanel { .. } => self.apply_luau_popout(action),
            OpenModal { .. } | CloseModalIfExt(_) | ClearModal | CheckModalXkbLayout { .. } => {
                self.apply_modal(action)
            }
            other => self.apply_lock(other),
        }
    }

    fn apply_luau_popout(&mut self, action: ShellCoreAction) {
        use ShellCoreAction::*;
        match action {
            RequestLuauPopout {
                owner_id,
                content_panel_id,
                section,
                mon_gid,
                toggle_if_same,
            } => {
                let spec = luau_card_spec(owner_id, section, mon_gid);
                let _ = self.popups.request_popout_with_content_id(
                    PopoutKind::Card(spec),
                    content_panel_id,
                    toggle_if_same,
                    self.now,
                );
            }
            ReplacePopoutWithReturn {
                owner_id,
                content_panel_id,
                section,
                mon_gid,
            } => {
                let spec = luau_card_spec(owner_id, section, mon_gid);
                let _ = self.popups.replace_with_return(
                    PopoutKind::Card(spec),
                    content_panel_id,
                    self.now,
                );
            }
            PopReturnPopout => {
                let _ = self.popups.pop_return_popout();
            }
            DismissIfOwnerOrContent { ext_id, panel_id } => {
                let dismissed = self
                    .popups
                    .dismiss_if_owner_or_content(&ext_id, panel_id.as_deref());
                if dismissed && self.popups.return_popout_owner().is_some() {
                    self.invariant_err = Some((
                        "popup-dismiss-clears-return".to_owned(),
                        "dismiss_if_owner_or_content left stale return_popout".to_owned(),
                    ));
                }
            }
            RefreshLuauPanel {
                output_gid,
                output_name,
                mon_w,
                mon_h,
                scale,
            } => self.refresh_luau_panel(LuauRefreshArgs {
                output_gid,
                output_name,
                size: (mon_w, mon_h),
                scale,
            }),
            _ => unreachable!("expected luau popout action"),
        }
    }

    fn apply_modal(&mut self, action: ShellCoreAction) {
        use ShellCoreAction::*;
        match action {
            OpenModal {
                ext_id,
                target_window_id,
                monitor,
            } => {
                let modal = ActiveModal {
                    ext_id,
                    args: serde_json::json!({}),
                    monitor,
                    spec: ModalSpec::default(),
                };
                let _ = self.modals.set_with_target(modal, target_window_id);
            }
            CloseModalIfExt(ext_id) => {
                let _ = self.modals.clear_if_ext(&ext_id);
            }
            ClearModal => {
                let _ = self.modals.clear();
            }
            CheckModalXkbLayout {
                active_short,
                active_index,
                layouts,
            } => self.check_modal_xkb(active_short, active_index, layouts),
            _ => unreachable!("expected modal action"),
        }
    }

    fn refresh_luau_panel(&mut self, args: LuauRefreshArgs) {
        let output = args.output_gid.map(|gid| {
            OutputInfo::new(
                gid,
                args.output_name,
                args.size.0,
                args.size.1,
                args.scale,
                60_000,
            )
        });
        let ctx = SurfaceContext::new(
            LUAU_PANEL_SURFACE_ID,
            Arc::new(crate::start_menu::blank_shell_snapshot()),
            output,
            args.size,
            args.scale,
            true,
        );
        let _ = self.popups.refresh_luau_panel(&ctx, &self.anchors);
        if let Some(active) = self.popups.active()
            && active.kind.monitor_global_id() == Some(0)
        {
            self.invariant_err = Some((
                "luau-panel-rejects-zero-monitor-gid".to_owned(),
                "refresh_luau_panel stored sentinel monitor_global_id Some(0)".to_owned(),
            ));
        }
    }

    fn check_modal_xkb(
        &mut self,
        active_short: String,
        active_index: u32,
        layouts: Vec<(u32, String)>,
    ) {
        let kb = KeyboardLayoutSnapshot {
            active_index,
            active_short_code: active_short,
            layouts: layouts
                .into_iter()
                .map(|(index, short_code)| XkbLayoutEntry {
                    index,
                    short_code,
                    ..XkbLayoutEntry::default()
                })
                .collect(),
            ..KeyboardLayoutSnapshot::default()
        };
        let resolved = resolve_modal_xkb_layout(&kb);
        if resolved.trim().is_empty() || resolved != resolved.trim() {
            self.invariant_err = Some((
                "modal-xkb-layout-nonblank".to_owned(),
                format!("resolve_modal_xkb_layout returned invalid code {resolved:?}"),
            ));
        }
    }

    fn apply_lock(&mut self, action: ShellCoreAction) {
        use ShellCoreAction::*;
        match action {
            LockSetPam(configured) => self.lock.set_pam_configured(configured),
            LockRequest => {
                let _ = self.lock.request_lock();
            }
            LockCompositorLocked => self.lock.on_compositor_locked(),
            LockCompositorFinished => self.lock.on_compositor_finished(),
            LockSurfaceCommitted(id) => self.lock.on_surface_committed(id),
            LockOutputRemoved(id) => self.lock.on_output_removed(id),
            LockOutputFocused(id) => {
                let _ = self.lock.on_output_focused(id);
            }
            LockClearOutputs => self.lock.clear_outputs(),
            LockTypeChar(ch) => {
                let _ = self.lock.on_char(ch);
            }
            LockBackspace => {
                let _ = self.lock.on_backspace();
            }
            LockClear => {
                let _ = self.lock.on_clear();
            }
            LockSubmit => {
                let _ = self.lock.on_submit();
            }
            LockPamResult(kind) => {
                let _ = self.lock.on_pam_result(pam_result_from_u8(kind));
            }
            LockRuntimeError(msg) => self.lock.on_runtime_error(msg),
            LockWake => {
                let _ = self.lock.wake_reply();
            }
            _ => unreachable!("expected lock action"),
        }
    }

    pub(super) fn check_external_invariants(&mut self) {
        self.check_popout_identity();
        if self.invariant_err.is_none() {
            self.check_modal_invariants();
        }
        if self.invariant_err.is_none() {
            self.check_lock_invariants();
        }
    }

    fn check_popout_identity(&mut self) {
        let id = self.popups.active_popout_identity();
        let owner = self.popups.active_popout_owner().map(str::to_owned);
        let content = self.popups.active_content_panel_id().map(str::to_owned);
        let expected = owner.clone().map(|o| (o, content.clone()));
        if id != expected {
            self.invariant_err = Some((
                "popup-identity-matches-parts".to_owned(),
                format!("active_popout_identity={id:?} != {expected:?}"),
            ));
            return;
        }
        if let Some(ref c) = content
            && is_content_id_unnormalized(owner.as_deref(), c)
        {
            self.invariant_err = Some((
                "popup-content-id-normalized".to_owned(),
                format!("unnormalized content_panel_id {c:?} for owner {owner:?}"),
            ));
        }
    }

    fn check_modal_invariants(&mut self) {
        let modal = self.modals.get();
        if self.modals.is_open() != modal.is_some() {
            self.invariant_err = Some((
                "modal-open-agrees".to_owned(),
                "ActiveModalState::is_open disagrees with get()".to_owned(),
            ));
            return;
        }
        if modal.is_none() && self.modals.target_window_id().is_some() {
            self.invariant_err = Some((
                "modal-closed-clears-target-window".to_owned(),
                "closed modal retained target_window_id".to_owned(),
            ));
            return;
        }
        let expect_protected = modal
            .as_ref()
            .is_some_and(|m| m.ext_id == "kylver.polkit" || m.ext_id == "kylver.portal-picker");
        if self.modals.is_protected() != expect_protected {
            self.invariant_err = Some((
                "modal-protected-matches-ext".to_owned(),
                format!(
                    "is_protected={} != expected {expect_protected} for {:?}",
                    self.modals.is_protected(),
                    modal.map(|m| m.ext_id)
                ),
            ));
        }
    }

    fn check_lock_invariants(&mut self) {
        let pw_len = self.lock.password_char_count();
        if pw_len > MAX_PASSWORD_CHARS {
            self.invariant_err = Some((
                "lock-password-bounded".to_owned(),
                format!("password_char_count={pw_len} > {MAX_PASSWORD_CHARS}"),
            ));
            return;
        }
        let snap = self.lock.status_snapshot();
        if self.check_lock_phase_consistency(&snap, pw_len) {
            self.check_lock_status_json(&snap);
        }
    }

    fn check_lock_phase_consistency(&mut self, snap: &LockStatusSnapshot, pw_len: usize) -> bool {
        let locked = self.lock.is_locked();
        let secure = self.lock.is_secure();
        let auth = self.lock.is_authenticating();
        if secure && !is_secure_snapshot_valid(locked, snap) {
            self.invariant_err = Some((
                "lock-secure-requires-committed-surfaces".to_owned(),
                format!("is_secure=true with invalid snapshot: {snap:?}"),
            ));
            return false;
        }
        if !self.check_lock_verifying(locked, auth, pw_len) {
            return false;
        }
        self.check_lock_unlocked(locked, secure || auth || pw_len != 0)
    }

    fn check_lock_verifying(&mut self, locked: bool, auth: bool, pw_len: usize) -> bool {
        if !auth {
            return true;
        }
        if !locked || pw_len != 0 {
            self.invariant_err = Some((
                "lock-verifying-clears-password".to_owned(),
                format!("verifying with locked={locked}, pw_len={pw_len}"),
            ));
            return false;
        }
        true
    }

    fn check_lock_unlocked(&mut self, locked: bool, has_residue: bool) -> bool {
        if !locked && has_residue {
            self.invariant_err = Some((
                "lock-unlocked-clean".to_owned(),
                "unlocked state retained secure/auth/password residue".to_owned(),
            ));
            return false;
        }
        true
    }

    fn check_lock_status_json(&mut self, snap: &LockStatusSnapshot) {
        match serde_json::from_str::<LockStatusSnapshot>(&self.lock.status_json()) {
            Ok(parsed) if parsed == *snap => {}
            other => {
                self.invariant_err = Some((
                    "lock-status-json-roundtrip".to_owned(),
                    format!("status_json mismatch: {other:?} vs {snap:?}"),
                ));
            }
        }
    }
}
