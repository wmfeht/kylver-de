// SPDX-License-Identifier: MIT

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

pub const MAX_DISPLAYED_PASSWORD_DOTS: usize = 32;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockMediaInfo {
    pub title: String,
    pub artist: String,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockUiAction {
    SubmitPassword,
    PowerTap(LockPowerAction),
    DismissPowerConfirm,
    MediaCommand(LockMediaCommand),
}

#[derive(Clone)]
pub struct LockSurfaceState {
    pub output_id: u32,
    pub output_name: String,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
    pub time_text: String,
    pub date_text: String,
    pub username: String,
    pub display_name: String,
    pub hostname: String,
    pub avatar: Option<Arc<RgbaImageBuffer>>,
    pub avatar_pixels: Option<Pixels>,
    pub wallpaper: Option<Arc<RgbaImageBuffer>>,
    pub wallpaper_pixels: Option<Pixels>,
    pub password_dot_count: usize,
    pub caps_lock: bool,
    pub verifying: bool,
    pub error_message: Option<String>,
    pub failed_attempts: u32,
    pub shake_offset_x: f32,
    pub xkb_layout: String,
    pub battery: BatterySnapshot,
    pub media: Option<LockMediaInfo>,
    pub show_power_pills: bool,
    pub pending_power_confirm: Option<LockPowerAction>,
    pub tokens: SemanticTokens,
    pub decoration: Option<kylver_services::ShellDecorationSnapshot>,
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

    #[must_use]
    pub fn displayed_dot_count(&self) -> usize {
        self.password_dot_count.min(MAX_DISPLAYED_PASSWORD_DOTS)
    }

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

    pub fn push_action(&mut self, action: LockUiAction) {
        self.pending_actions.push(action);
    }

    pub fn drain_actions(&mut self) -> Vec<LockUiAction> {
        std::mem::take(&mut self.pending_actions)
    }
}

pub type LockViewFn = fn(&LockSurfaceState, &mut Cx<LockSurfaceState>) -> El;

pub type LockFontSetupFn =
    Arc<dyn Fn(&mut rune::Runtime<LockSurfaceState>, &SemanticTokens) + Send + Sync>;

pub type LockPowerExecutor = Arc<dyn Fn(LockPowerAction) + Send + Sync>;

pub type LockMediaExecutor = Arc<dyn Fn(LockMediaCommand) + Send + Sync>;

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
