// SPDX-License-Identifier: MIT

//! Input serial tracking, external activation token minting, and `xdg_activation_v1` handler
//! with focus/serial validation and quota enforcement.

use std::time::Instant;

use kylver_core::{Action, StashSuspendState, WindowId};
use smithay::{
    input::Seat,
    reexports::wayland_server::{Resource, backend::ClientId, protocol::wl_surface::WlSurface},
    utils::Serial,
    wayland::{
        seat::WaylandFocus,
        xdg_activation::{
            XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
        },
    },
};
use tracing::debug;

use super::{
    ActivationTokenVerdict, ClientState, KylverState, MAX_ACTIVATION_TOKEN_AGE,
    MAX_ACTIVATION_TOKENS, MAX_ACTIVATION_TOKENS_PER_CLIENT, MAX_RECENT_INPUT_SERIALS,
    MAX_UNTRUSTED_ACTIVATION_TOKENS,
};

fn focus_target_client_id(focus: Option<&crate::focus::FocusTarget>) -> Option<ClientId> {
    focus
        .and_then(WaylandFocus::wl_surface)
        .and_then(|s| s.client())
        .map(|c| c.id())
}

fn activation_reject_reason(fresh: bool, token_data: &XdgActivationTokenData) -> &'static str {
    if !fresh {
        "stale-token"
    } else if token_data.serial.is_none() {
        "missing-serial"
    } else {
        "untrusted-or-unfocused-requester"
    }
}

impl KylverState {
    /// Records a user-initiated input press serial actually delivered to `client_id` into the
    /// bounded ring buffer checked by `xdg_activation_v1`.
    pub(crate) fn record_input_serial(
        &mut self,
        serial: Serial,
        client_id: ClientId,
        now: Instant,
    ) {
        self.prune_expired_input_serials(now);
        while self.recent_input_serials.len() >= MAX_RECENT_INPUT_SERIALS {
            let _ = self.recent_input_serials.pop_front();
        }
        self.recent_input_serials
            .push_back((serial, client_id, now));
    }

    fn prune_expired_input_serials(&mut self, now: Instant) {
        while let Some((_, _, ts)) = self.recent_input_serials.front() {
            if now.saturating_duration_since(*ts) > MAX_ACTIVATION_TOKEN_AGE {
                let _ = self.recent_input_serials.pop_front();
            } else {
                break;
            }
        }
    }

    pub(super) fn is_recent_input_serial(
        &self,
        serial: Serial,
        client_id: &ClientId,
        now: Instant,
    ) -> bool {
        self.recent_input_serials
            .iter()
            .rev()
            .any(|(recorded, owner, ts)| {
                let same_entry = *recorded == serial && owner == client_id;
                same_entry && now.saturating_duration_since(*ts) <= MAX_ACTIVATION_TOKEN_AGE
            })
    }

    fn is_client_id_trusted_shell(&self, client_id: &ClientId) -> bool {
        self.display_handle
            .backend_handle()
            .get_client_data(client_id.clone())
            .ok()
            .and_then(|data| {
                (*data)
                    .downcast_ref::<ClientState>()
                    .map(|cs| cs.is_trusted_shell && !cs.is_sandboxed())
            })
            .unwrap_or(false)
    }

    fn client_matches_active_focus(&self, cid: &ClientId) -> bool {
        let kbd = focus_target_client_id(self.keyboard.current_focus().as_ref());
        let ptr = focus_target_client_id(self.pointer.current_focus().as_ref());
        if kbd.as_ref() == Some(cid) || ptr.as_ref() == Some(cid) {
            return true;
        }
        if kbd.is_some() || ptr.is_some() {
            return false;
        }
        let core = focus_target_client_id(self.focused_window_target().as_ref());
        core.as_ref() == Some(cid)
    }

    fn is_requester_focused(&self, data: &XdgActivationTokenData) -> bool {
        if let Some(ref req_surface) = data.surface {
            let Some(surf_client) = req_surface.client().map(|c| c.id()) else {
                return false;
            };
            if data
                .client_id
                .as_ref()
                .is_some_and(|cid| cid != &surf_client)
            {
                return false;
            }
            return self.client_matches_active_focus(&surf_client);
        }

        data.client_id
            .as_ref()
            .is_some_and(|cid| self.client_matches_active_focus(cid))
    }

    fn token_is_trusted(data: &XdgActivationTokenData) -> bool {
        data.user_data
            .get::<ActivationTokenVerdict>()
            .is_some_and(|v| v.trusted)
    }

    pub(super) fn token_is_untrusted_client(data: &XdgActivationTokenData) -> bool {
        data.client_id.is_some() && !Self::token_is_trusted(data)
    }

    fn oldest_token_matching(
        &self,
        pred: impl Fn(&XdgActivationTokenData) -> bool,
    ) -> Option<XdgActivationToken> {
        self.xdg_activation_state
            .tokens()
            .filter(|(_, d)| pred(d))
            .min_by_key(|(_, d)| d.timestamp)
            .map(|(tok, _)| tok.clone())
    }

    /// Mints a compositor-owned external `xdg_activation_v1` token (`client_id: None`) for newly
    /// spawned processes so user-initiated app launches focus cleanly, while respecting
    /// [`MAX_ACTIVATION_TOKENS`] via strict priority eviction (untrusted client -> non-external
    /// client -> external).
    pub fn mint_external_activation_token(&mut self, app_id: Option<String>) -> String {
        self.xdg_activation_state
            .retain_tokens(|_, d| d.timestamp.elapsed() <= MAX_ACTIVATION_TOKEN_AGE);
        while self.xdg_activation_state.tokens().count() >= MAX_ACTIVATION_TOKENS {
            let evict = self
                .oldest_token_matching(Self::token_is_untrusted_client)
                .or_else(|| self.oldest_token_matching(|d| d.client_id.is_some()))
                .or_else(|| self.oldest_token_matching(|_| true));
            let Some(evict) = evict else {
                break;
            };
            self.xdg_activation_state.remove_token(&evict);
        }
        let data = XdgActivationTokenData {
            app_id,
            ..XdgActivationTokenData::default()
        };
        let (token, _) = self.xdg_activation_state.create_external_token(data);
        token.as_str().to_owned()
    }

    fn evaluate_token_trust(
        &self,
        data: &XdgActivationTokenData,
        is_trusted_shell: bool,
        now: Instant,
    ) -> bool {
        if is_trusted_shell {
            return true;
        }
        let serial_valid = data.serial.as_ref().is_some_and(|(serial, seat_res)| {
            Seat::<Self>::from_resource(seat_res).is_some_and(|s| s == self.seat)
                && data
                    .client_id
                    .as_ref()
                    .is_some_and(|cid| self.is_recent_input_serial(*serial, cid, now))
        });
        serial_valid && self.is_requester_focused(data)
    }

    fn enforce_per_client_token_quota(&mut self, cid: &ClientId) {
        let client_tokens = self
            .xdg_activation_state
            .tokens()
            .filter(|(_, d)| d.client_id.as_ref() == Some(cid))
            .count();
        if client_tokens < MAX_ACTIVATION_TOKENS_PER_CLIENT {
            return;
        }
        let evict = self
            .oldest_token_matching(|d| {
                d.client_id.as_ref() == Some(cid) && !Self::token_is_trusted(d)
            })
            .or_else(|| self.oldest_token_matching(|d| d.client_id.as_ref() == Some(cid)));
        if let Some(evict) = evict {
            self.xdg_activation_state.remove_token(&evict);
        }
    }

    fn ensure_untrusted_token_capacity(&self, client_id: Option<&ClientId>) -> bool {
        let untrusted_count = self
            .xdg_activation_state
            .tokens()
            .filter(|(_, d)| Self::token_is_untrusted_client(d))
            .count();
        let total_count = self.xdg_activation_state.tokens().count();
        if untrusted_count >= MAX_UNTRUSTED_ACTIVATION_TOKENS
            || total_count >= MAX_ACTIVATION_TOKENS
        {
            debug!(
                ?client_id,
                untrusted_count,
                total_count,
                cap = MAX_ACTIVATION_TOKENS,
                untrusted_cap = MAX_UNTRUSTED_ACTIVATION_TOKENS,
                "rejecting untrusted xdg_activation_v1 token: pool cap reached"
            );
            return false;
        }
        true
    }

    fn ensure_trusted_token_capacity(
        &mut self,
        is_trusted_shell: bool,
        client_id: Option<&ClientId>,
    ) -> bool {
        if self.xdg_activation_state.tokens().count() < MAX_ACTIVATION_TOKENS {
            return true;
        }
        let evict = self
            .oldest_token_matching(Self::token_is_untrusted_client)
            .or_else(|| {
                is_trusted_shell.then(|| {
                    self.oldest_token_matching(|d| {
                        d.client_id
                            .as_ref()
                            .is_some_and(|cid| !self.is_client_id_trusted_shell(cid))
                    })
                })?
            });
        let Some(evict) = evict else {
            debug!(
                ?client_id,
                cap = MAX_ACTIVATION_TOKENS,
                "rejecting xdg_activation_v1 token: pool saturated with trusted/external tokens"
            );
            return false;
        };
        self.xdg_activation_state.remove_token(&evict);
        true
    }

    fn activate_trusted_window(&mut self, id: WindowId) {
        self.unrouted_new_windows.remove(&id);
        let Some(win) = self.core.window(id).cloned() else {
            self.dispatch(Action::FocusWindow { id });
            return;
        };
        if win.stashed {
            let target_workspace = self.core.active_workspace();
            self.dispatch(Action::UnstashWindow {
                id,
                target_workspace,
            });
            return;
        }
        if win.workspace != self.core.active_workspace() {
            self.dispatch(Action::SwitchWorkspace(win.workspace));
        }
        self.dispatch(Action::FocusWindow { id });
    }
}

impl XdgActivationHandler for KylverState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        let now = Instant::now();
        self.xdg_activation_state
            .retain_tokens(|_, d| d.timestamp.elapsed() <= MAX_ACTIVATION_TOKEN_AGE);
        self.prune_expired_input_serials(now);

        let is_trusted_shell = data
            .client_id
            .as_ref()
            .is_some_and(|cid| self.is_client_id_trusted_shell(cid));
        let trusted = self.evaluate_token_trust(&data, is_trusted_shell, now);

        // Enforce per-client quota for non-shell clients before global pool checks, evicting
        // only this same client's oldest token (preferring its oldest untrusted token).
        if !is_trusted_shell && let Some(ref cid) = data.client_id {
            self.enforce_per_client_token_quota(cid);
        }

        let has_capacity = if trusted {
            self.ensure_trusted_token_capacity(is_trusted_shell, data.client_id.as_ref())
        } else {
            self.ensure_untrusted_token_capacity(data.client_id.as_ref())
        };
        if !has_capacity {
            return false;
        }

        data.user_data
            .insert_if_missing_threadsafe(|| ActivationTokenVerdict { trusted });
        true
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        // Always consume single-use tokens immediately so replays are impossible.
        self.xdg_activation_state.remove_token(&token);

        if self.core.is_locked() {
            debug!(
                surface_id = ?surface.id(),
                "ignoring xdg_activation_v1 request while session is locked"
            );
            return;
        }

        let Some(&id) = self.surface_to_window.get(&surface.id()) else {
            debug!(
                surface_id = ?surface.id(),
                "ignoring xdg_activation_v1 request for unmanaged surface"
            );
            return;
        };

        match self.stash.thaw_window(id) {
            crate::stash::ThawOutcome::Thawed => {
                self.clear_stash_resume_failure(id);
                self.mirror_window_suspend_state(id, StashSuspendState::WaylandSuspended);
            }
            crate::stash::ThawOutcome::NotFrozen => {}
            crate::stash::ThawOutcome::Failed { error, .. } => {
                self.record_stash_resume_failure(id, &error, false);
                self.mirror_window_suspend_state(id, StashSuspendState::ProcessFrozen);
                self.push_shell_state_snapshot();
            }
        }

        // Close-triggered `"Save changes?"` rescue: if an overview close request was recently sent
        // to this window (or its parent), unstash/exit overview directly onto it even without a
        // user input serial inside the client.
        if self.maybe_rescue_overview_close_activation(id) {
            return;
        }

        let age = token_data.timestamp.elapsed();
        let fresh = age <= MAX_ACTIVATION_TOKEN_AGE;
        let is_authorized = token_data.client_id.is_none() || Self::token_is_trusted(&token_data);

        if fresh && is_authorized {
            self.activate_trusted_window(id);
            return;
        }

        let reason = activation_reject_reason(fresh, &token_data);
        debug!(
            window_id = id.0,
            reason,
            age_ms = age.as_millis(),
            client_id = ?token_data.client_id,
            "rejecting xdg_activation_v1 focus steal; marking target window urgent"
        );
        self.dispatch(Action::SetUrgent { id, urgent: true });
    }
}
