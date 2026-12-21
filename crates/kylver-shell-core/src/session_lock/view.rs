// SPDX-License-Identifier: MIT

//! Rune view state, callbacks and the default lock screen.

use std::sync::Arc;

use chrono::Local;
use kylver_services::{BatterySnapshot, MediaSnapshot, MprisPlayer, PlaybackStatus};
use kylver_tokens::SemanticTokens;
use rune::{Color, Cx, El, Pixels, TextStyle, col, el, text};
use serde::{Deserialize, Serialize};

use super::{LockPowerAction, LockRuntimeConfig, RgbaImageBuffer};
#[cfg(doc)]
use super::{NativeSessionLocker, dispatch_logind_power_action};
#[cfg(doc)]
use crate::panel_runtime::CpuPanelRuntime;

/// Maximum masked password dots rendered in the auth card before capping display count.
pub const MAX_DISPLAYED_PASSWORD_DOTS: usize = 32;

/// Compact now-playing media track summary shown in the lock screen top status strip.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockMediaInfo {
    /// Track title (`xesam:title`).
    pub title: String,
    /// Track artist (`xesam:artist`).
    pub artist: String,
    /// `true` if actively playing (controls play/pause indicator).
    pub playing: bool,
    #[serde(default)]
    pub can_go_previous: bool,
    #[serde(default)]
    pub can_go_next: bool,
    #[serde(default)]
    pub can_play: bool,
    #[serde(default)]
    pub can_pause: bool,
    #[serde(default)]
    pub can_control: bool,
}

impl LockMediaInfo {
    #[must_use]
    pub fn from_mpris_player(player: &MprisPlayer) -> Self {
        Self {
            title: player.title.clone(),
            artist: player.artist.clone(),
            playing: player.playback_status == PlaybackStatus::Playing,
            can_go_previous: player.can_go_previous,
            can_go_next: player.can_go_next,
            can_play: player.can_play,
            can_pause: player.can_pause,
            can_control: player.can_control,
        }
    }

    #[must_use]
    pub fn from_snapshot(snapshot: &MediaSnapshot) -> Option<Self> {
        snapshot
            .active
            .as_ref()
            .filter(|player| player.has_metadata())
            .map(Self::from_mpris_player)
    }

    #[must_use]
    pub const fn can_previous(&self) -> bool {
        self.can_control && self.can_go_previous
    }

    #[must_use]
    pub const fn can_next(&self) -> bool {
        self.can_control && self.can_go_next
    }

    #[must_use]
    pub const fn can_toggle_playback(&self) -> bool {
        self.can_control
            && if self.playing {
                self.can_pause
            } else {
                self.can_play
            }
    }

    #[must_use]
    pub const fn allows(&self, command: LockMediaCommand) -> bool {
        match command {
            LockMediaCommand::Previous => self.can_previous(),
            LockMediaCommand::PlayPause => self.can_toggle_playback(),
            LockMediaCommand::Next => self.can_next(),
        }
    }

    /// Formats a compact `"Title — Artist"` (or `"Title"`) status string.
    #[must_use]
    pub fn compact_label(&self) -> String {
        let title = self.title.trim();
        let artist = self.artist.trim();
        if !title.is_empty() && !artist.is_empty() {
            format!("{title} — {artist}")
        } else if !title.is_empty() {
            title.to_owned()
        } else {
            artist.to_owned()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockMediaCommand {
    Previous,
    PlayPause,
    Next,
}

/// UI interaction actions emitted by Rune lock screen elements (`on_press`) and drained by
/// [`NativeSessionLocker`] immediately after each frame step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockUiAction {
    /// User clicked the inline submit button on the password input field.
    SubmitPassword,
    /// User tapped one of the bottom quick power pills (Suspend / Reboot / Shutdown).
    PowerTap(LockPowerAction),
    /// User clicked outside the power pills, cancelling any armed Reboot/Shutdown confirmation.
    DismissPowerConfirm,
    MediaCommand(LockMediaCommand),
}

/// Complete per-output reactive view state rendered by a [`LockViewFn`] inside
/// [`CpuPanelRuntime<LockSurfaceState>`].
#[derive(Clone)]
pub struct LockSurfaceState {
    /// Wayland `wl_output` global ID.
    pub output_id: u32,
    /// Output connector name (e.g. `"eDP-1"`).
    pub output_name: String,
    /// Logical surface width in pixels.
    pub width: u32,
    /// Logical surface height in pixels.
    pub height: u32,
    /// `true` if this output displays the interactive password auth card and power pills.
    pub is_primary: bool,
    /// Formatted local wall-clock time string (e.g. `"09:42"`).
    pub time_text: String,
    /// Formatted local date subtitle (e.g. `"Saturday, December 12"`).
    pub date_text: String,
    /// Login username (`user` in `user@host`).
    pub username: String,
    /// Full display name (GECOS full name, falling back to `username`).
    pub display_name: String,
    /// Local system hostname (`host` in `user@host`).
    pub hostname: String,
    /// Optional decoded square user avatar RGBA8 pixels.
    pub avatar: Option<Arc<RgbaImageBuffer>>,
    /// Cached Rune [`Pixels`] handle for [`Self::avatar`].
    pub avatar_pixels: Option<Pixels>,
    /// Optional pre-blurred wallpaper RGBA8 pixels sized to `(width, height)`.
    pub wallpaper: Option<Arc<RgbaImageBuffer>>,
    /// Cached Rune [`Pixels`] handle for [`Self::wallpaper`].
    pub wallpaper_pixels: Option<Pixels>,
    /// Raw entered password character count (displayed dots clamp to
    /// [`MAX_DISPLAYED_PASSWORD_DOTS`]).
    pub password_dot_count: usize,
    /// `true` when Caps Lock is active.
    pub caps_lock: bool,
    /// `true` while PAM verification is in flight.
    pub verifying: bool,
    /// Current authentication error or `pam_faillock` lockout message, if any.
    pub error_message: Option<String>,
    /// Number of consecutive failed auth attempts.
    pub failed_attempts: u32,
    /// Current damped horizontal shake offset in logical pixels (`0.0` when idle).
    pub shake_offset_x: f32,
    /// Short active XKB keyboard layout badge (e.g. `"US"`, `"DE"`).
    pub xkb_layout: String,
    /// Live or cached battery snapshot (`!battery.is_present` hides battery pill on desktops).
    pub battery: BatterySnapshot,
    /// Optional compact media indicator (`None` when hidden or nothing playing).
    pub media: Option<LockMediaInfo>,
    /// Whether bottom Quick Power Action Pills (Suspend/Reboot/Shutdown) are shown.
    pub show_power_pills: bool,
    /// Currently armed destructive power pill awaiting a second tap within 4 seconds.
    pub pending_power_confirm: Option<LockPowerAction>,
    /// Active semantic theme tokens (used by `kylver-shell-ui` to derive `KylverLook`).
    pub tokens: SemanticTokens,
    /// Optional resolved active window decoration pack snapshot (used by `kylver-shell-ui` when
    /// `tokens.effects.shell_inherit_decorations` is enabled).
    pub decoration: Option<kylver_services::ShellDecorationSnapshot>,
    /// Pending UI actions queued by `on_press` handlers for [`NativeSessionLocker`].
    pending_actions: Vec<LockUiAction>,
}

impl LockSurfaceState {
    pub(super) fn for_output(
        output: super::OutputInfo,
        is_primary: bool,
        cfg: &LockRuntimeConfig,
        avatar: Option<Arc<RgbaImageBuffer>>,
    ) -> Self {
        let super::OutputInfo {
            output_id,
            name: output_name,
            width,
            height,
        } = output;
        let avatar_pixels = avatar.as_ref().map(|buf| buf.to_rune_pixels());
        let now = Local::now();
        Self {
            output_id,
            output_name,
            width: width.max(1),
            height: height.max(1),
            is_primary,
            time_text: now.format("%H:%M").to_string(),
            date_text: now.format("%A, %B %-d").to_string(),
            username: cfg.username.clone(),
            display_name: cfg.display_name.clone(),
            hostname: cfg.hostname.clone(),
            avatar,
            avatar_pixels,
            wallpaper: None,
            wallpaper_pixels: None,
            password_dot_count: 0,
            caps_lock: false,
            verifying: false,
            error_message: None,
            failed_attempts: 0,
            shake_offset_x: 0.0,
            xkb_layout: cfg.initial_xkb_layout.clone(),
            battery: cfg.battery.clone(),
            media: if cfg.lock_config.show_media_widget {
                cfg.media.clone()
            } else {
                None
            },
            show_power_pills: cfg.lock_config.show_power_pills,
            pending_power_confirm: None,
            tokens: cfg.tokens.clone(),
            decoration: cfg.decoration.clone(),
            pending_actions: Vec::new(),
        }
    }

    /// Returns the number of masked password dots to render, clamped to
    /// [`MAX_DISPLAYED_PASSWORD_DOTS`].
    #[must_use]
    pub fn displayed_dot_count(&self) -> usize {
        self.password_dot_count.min(MAX_DISPLAYED_PASSWORD_DOTS)
    }

    /// Derives 1–2 uppercase avatar initials from [`Self::display_name`] or [`Self::username`].
    #[must_use]
    pub fn user_initials(&self) -> String {
        let source = if self.display_name.trim().is_empty() {
            self.username.trim()
        } else {
            self.display_name.trim()
        };
        let parts: Vec<&str> = source.split_whitespace().collect();
        match parts.as_slice() {
            [] => "U".to_owned(),
            [single] => single.chars().take(2).collect::<String>().to_uppercase(),
            [first, .., last] => {
                let mut out = String::with_capacity(4);
                if let Some(ch) = first.chars().next() {
                    out.extend(ch.to_uppercase());
                }
                if let Some(ch) = last.chars().next() {
                    out.extend(ch.to_uppercase());
                }
                if out.is_empty() { "U".to_owned() } else { out }
            }
        }
    }

    /// Updates the cached blurred wallpaper buffer and Rune [`Pixels`] handle if the underlying
    /// buffer pointer changed.
    pub fn set_wallpaper(&mut self, buf: Option<Arc<RgbaImageBuffer>>) {
        let same = match (&self.wallpaper, &buf) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.wallpaper_pixels = buf.as_ref().map(|img| img.to_rune_pixels());
        self.wallpaper = buf;
    }

    /// Queues a [`LockUiAction`] from a Rune interaction callback.
    pub fn push_action(&mut self, action: LockUiAction) {
        self.pending_actions.push(action);
    }

    /// Drains all pending [`LockUiAction`]s queued during the latest Rune frame.
    pub fn drain_actions(&mut self) -> Vec<LockUiAction> {
        std::mem::take(&mut self.pending_actions)
    }
}

/// Function pointer signature for rendering a lock screen surface into a Rune [`El`] tree.
pub type LockViewFn = fn(&LockSurfaceState, &mut Cx<LockSurfaceState>) -> El;

/// Optional callback invoked when a per-output [`CpuPanelRuntime<LockSurfaceState>`] is created
/// so `kylver-shell-ui` / `kylver-kit` can register discovered Nerd/UI fonts on the runtime.
pub type LockFontSetupFn =
    Arc<dyn Fn(&mut rune::Runtime<LockSurfaceState>, &SemanticTokens) + Send + Sync>;

/// Power action execution callback (defaults to [`dispatch_logind_power_action`]).
pub type LockPowerExecutor = Arc<dyn Fn(LockPowerAction) + Send + Sync>;

pub type LockMediaExecutor = Arc<dyn Fn(LockMediaCommand) + Send + Sync>;

/// Minimal fallback Rune view used when [`NativeSessionLocker`] runs without an injected
/// `kylver-shell-ui::lock_screen::lock_screen_view`.
#[must_use]
pub fn default_lock_view(state: &LockSurfaceState, _cx: &mut Cx<LockSurfaceState>) -> El {
    let bg = rgba_to_linear_color(state.tokens.surface.base);
    let card_bg = rgba_to_linear_color(state.tokens.surface.overlay);
    let fg = rgba_to_linear_color(state.tokens.text.strong);
    let muted = rgba_to_linear_color(state.tokens.text.muted);
    let danger = rgba_to_linear_color(state.tokens.text.danger);

    let mut content = col()
        .center()
        .gap(12.0)
        .child(
            text(&state.time_text)
                .font(TextStyle::new(64.0, 600.0))
                .color(fg),
        )
        .child(
            text(&state.date_text)
                .font(TextStyle::new(16.0, 400.0))
                .color(muted),
        );

    if state.is_primary {
        let dots = "•".repeat(state.displayed_dot_count());
        let field_label = if state.verifying {
            "Verifying...".to_owned()
        } else if dots.is_empty() {
            "Enter password".to_owned()
        } else {
            dots
        };
        let mut card = col()
            .w(380.0)
            .padding(20.0)
            .gap(10.0)
            .radius(12.0)
            .fill(card_bg)
            .offset(state.shake_offset_x, 0.0)
            .child(
                text(format!(
                    "{} ({}@{})",
                    state.display_name, state.username, state.hostname
                ))
                .font(TextStyle::new(14.0, 600.0))
                .color(fg),
            )
            .child(
                text(field_label)
                    .font(TextStyle::new(14.0, 400.0))
                    .color(if state.verifying { muted } else { fg }),
            );
        if let Some(err) = state.error_message.as_deref() {
            card = card.child(text(err).font(TextStyle::new(12.0, 500.0)).color(danger));
        }
        content = content.child(card);
    }

    el().w(state.width as f32)
        .h(state.height as f32)
        .fill(bg)
        .center()
        .child(content)
}

fn rgba_to_linear_color(c: kylver_tokens::Rgba) -> Color {
    let to_lin = |v: f32| {
        let s = if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    Color {
        r: to_lin(c.r),
        g: to_lin(c.g),
        b: to_lin(c.b),
        a: if c.a.is_finite() {
            c.a.clamp(0.0, 1.0)
        } else {
            1.0
        },
    }
}
