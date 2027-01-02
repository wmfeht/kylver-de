// SPDX-License-Identifier: MIT

mod checks;
mod choices;
mod hdr;
mod theme_picker;

use std::sync::mpsc;

use kylver_services::{
    AudioDevice, ClipboardEntry, ClipboardEntryType, ClipboardModalConfig, EmojiPickerConfig,
    ShellSnapshot,
};
use kylver_shell_core::{ShellAction, ShellDispatcher};
use kylver_shell_ui::{
    ClipboardModalAction, ClipboardModalState, EmojiPickerAction, EmojiPickerState,
    HdrPopoverSurface, OsdAction, OsdPayload, OsdState, ThemePickerAction, ThemePickerOverlay,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use kylver_tear_support::LocalBox;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum OverlayAction {
    ClipOpen(String),
    ClipClose,
    ClipSyncEntries(u8),
    ClipSyncConfig {
        max_visible: u32,
        decode_max_px: u32,
    },
    ClipNavigate(i8),
    ClipType(String),
    ClipBackspace,
    ClipActivate,
    ClipTogglePin(Option<String>),
    ClipDelete(Option<String>),
    ClipTriggerClear(bool),
    ClipFireTimer {
        stale_offset: u64,
    },
    ClipEscape,
    ClipConfirm,
    ClipPasteSucceeded,
    ClipPinUpdated {
        id: String,
        pinned: bool,
    },
    ClipEntryDeleted(String),
    ClipHistoryCleared(bool),
    ClipActionFailed(String),
    EmojiOpen {
        query: String,
        category: String,
        page_rows: usize,
    },
    EmojiClose,
    EmojiSyncConfig {
        columns: u32,
        max_recents: u32,
    },
    EmojiCycleCategory(isize),
    EmojiSelectCategory(String),
    EmojiType(String),
    EmojiBackspace,
    EmojiWheel(isize),
    EmojiSetPageRows(usize),
    EmojiConfirm,
    EmojiCopySucceeded(String),
    EmojiCopyFailed(String),
    EmojiEscape,
    OsdSyncSnapshot {
        pw_available: bool,
        volume_pct: u16,
        muted: bool,
        backlight_available: bool,
        backlight_pct: u32,
        night_light_on: bool,
        kelvin: u32,
        caps_lock: bool,
        show_volume: bool,
        reduce_motion: bool,
        dt_ms: i64,
    },
    OsdShow {
        icon: String,
        percent: Option<u32>,
        timeout_ms: Option<u32>,
    },
    OsdIdentify {
        output: String,
        number: u32,
        timeout_ms: Option<u32>,
    },
    OsdClearIdentify,
    OsdHide(bool),
    OsdTick(i64),
    HdrOpen {
        window_id: Option<u64>,
        output: String,
    },
    HdrSnapshot(u8),
    HdrRevertPending {
        output: String,
        secs: u8,
        error: Option<String>,
    },
    HdrContext {
        light: bool,
        transparent: bool,
    },
    HdrSetVisible(bool),
    HdrKey(u8),
    HdrStepFrame,
    ThemeOpen {
        filter: String,
    },
    ThemeClose,
    ThemeType(String),
    ThemeBackspace,
    ThemeClearFilter,
    ThemeEscape,
    ThemeStep(isize),
    ThemeSetViewport {
        width: f32,
        height: f32,
        font_scale: f32,
        preset_idx: usize,
        roundness: Option<f32>,
    },
}

pub struct OverlayApp {
    pub clipboard: ClipboardModalState,
    pub emoji: EmojiPickerState,
    pub osd: OsdState,
    pub osd_now_ms: u64,
    pub hdr: HdrPopoverSurface,
    pub hdr_dispatcher: ShellDispatcher,
    pub hdr_rx: mpsc::Receiver<ShellAction>,
    pub hdr_last_seq: u32,
    pub theme_picker: ThemePickerOverlay,
    pub theme_viewport: theme_picker::ThemeViewport,
    pub theme_dirty: bool,
    pub invariant_err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct OverlaySnap {
    pub clip_opened: bool,
    pub clip_filtered: usize,
    pub emoji_opened: bool,
    pub emoji_recents: usize,
    pub osd_visible: bool,
    pub hdr_visible: bool,
}

struct OsdSnapshotSpec {
    pw_available: bool,
    volume_pct: u16,
    muted: bool,
    backlight_available: bool,
    backlight_pct: u32,
    night_light_on: bool,
    kelvin: u32,
    caps_lock: bool,
    show_volume: bool,
}

enum ClipboardPayload<'a> {
    Text(&'a str),
    Image(&'a str),
}

fn make_clipboard_entry(id: &str, payload: ClipboardPayload<'_>, pinned: bool) -> ClipboardEntry {
    match payload {
        ClipboardPayload::Text(text) => ClipboardEntry {
            id: id.to_owned(),
            entry_type: ClipboardEntryType::Text,
            text: Some(text.to_owned()),
            path: None,
            mime: Some("text/plain".to_owned()),
            captured_at: Some("12:00".to_owned()),
            inode: None,
            generation: Some(1),
            pinned,
            width: None,
            height: None,
            size_bytes: Some(text.len() as u64),
        },
        ClipboardPayload::Image(path) => ClipboardEntry {
            id: id.to_owned(),
            entry_type: ClipboardEntryType::Image,
            text: None,
            path: Some(path.to_owned()),
            mime: Some("image/png".to_owned()),
            captured_at: Some("12:01".to_owned()),
            inode: None,
            generation: Some(2),
            pinned,
            width: Some(1920),
            height: Some(1080),
            size_bytes: Some(64_000),
        },
    }
}

fn clipboard_fixture(kind: u8) -> Vec<ClipboardEntry> {
    match kind % 4 {
        0 => vec![
            make_clipboard_entry("c1", ClipboardPayload::Text("hello world"), true),
            make_clipboard_entry(
                "c2",
                ClipboardPayload::Text("cargo test --workspace"),
                false,
            ),
            make_clipboard_entry("c3", ClipboardPayload::Image("/tmp/shot.png"), false),
        ],
        1 => vec![
            make_clipboard_entry("c2", ClipboardPayload::Text("cargo test --workspace"), true),
            make_clipboard_entry("c4", ClipboardPayload::Text("rust clipboard entry"), false),
        ],
        2 => vec![
            make_clipboard_entry("c1", ClipboardPayload::Text("pinned only"), true),
            make_clipboard_entry("c1", ClipboardPayload::Text("duplicate id"), false),
            make_clipboard_entry("", ClipboardPayload::Text("blank id"), false),
        ],
        _ => Vec::new(),
    }
}

fn advance_ms(base: u64, delta: i64) -> u64 {
    if delta >= 0 {
        base.saturating_add(delta as u64)
    } else {
        base.saturating_sub(delta.unsigned_abs())
    }
}

fn build_osd_snapshot(spec: &OsdSnapshotSpec) -> ShellSnapshot {
    let mut snap = crate::start_menu::blank_shell_snapshot();
    snap.config.osd.show_volume = spec.show_volume;
    snap.pipewire.available = spec.pw_available;
    if spec.pw_available {
        snap.pipewire.sinks.push(AudioDevice {
            id: 41,
            name: "sink-default".to_owned(),
            description: "Speakers".to_owned(),
            volume: f64::from(spec.volume_pct) / 100.0,
            volume_pct: spec.volume_pct,
            muted: spec.muted,
            is_default: true,
            active_port: None,
            profile: None,
            state: "RUNNING".to_owned(),
        });
    }
    snap.monitor.display_backlight.available = spec.backlight_available;
    snap.monitor.display_backlight.percent = spec.backlight_pct;
    snap.monitor.night_light_enabled = spec.night_light_on;
    snap.monitor.night_light_kelvin = spec.kelvin;
    let mut raw = kylver_protocol::ipc::CompositorSnapshot::default();
    raw.keyboard_locks.caps_lock = spec.caps_lock;
    snap.compositor = kylver_services::KylverCompositorSnapshot::from_protocol(raw);
    snap
}

impl OverlayApp {
    fn apply(&mut self, action: OverlayAction) {
        use OverlayAction::*;
        match action {
            ClipOpen(_)
            | ClipClose
            | ClipSyncEntries(_)
            | ClipSyncConfig { .. }
            | ClipNavigate(_)
            | ClipType(_)
            | ClipBackspace
            | ClipActivate
            | ClipTogglePin(_)
            | ClipDelete(_)
            | ClipTriggerClear(_)
            | ClipFireTimer { .. }
            | ClipEscape
            | ClipConfirm
            | ClipPasteSucceeded
            | ClipPinUpdated { .. }
            | ClipEntryDeleted(_)
            | ClipHistoryCleared(_)
            | ClipActionFailed(_) => self.apply_clipboard(action),
            EmojiOpen { .. }
            | EmojiClose
            | EmojiSyncConfig { .. }
            | EmojiCycleCategory(_)
            | EmojiSelectCategory(_)
            | EmojiType(_)
            | EmojiBackspace
            | EmojiWheel(_)
            | EmojiSetPageRows(_)
            | EmojiConfirm
            | EmojiCopySucceeded(_)
            | EmojiCopyFailed(_)
            | EmojiEscape => self.apply_emoji(action),
            OsdSyncSnapshot { .. }
            | OsdShow { .. }
            | OsdIdentify { .. }
            | OsdClearIdentify
            | OsdHide(_)
            | OsdTick(_) => self.apply_osd(action),
            ThemeOpen { .. }
            | ThemeClose
            | ThemeType(_)
            | ThemeBackspace
            | ThemeClearFilter
            | ThemeEscape
            | ThemeStep(_)
            | ThemeSetViewport { .. } => self.apply_theme(action),
            other => self.apply_hdr(other),
        }
    }

    fn fire_clipboard_timer(&mut self, stale_offset: u64) {
        let target_gen = self.clipboard.clear_timer_gen.wrapping_add(stale_offset);
        let armed_before = self.clipboard.clear_confirm;
        let _ = self
            .clipboard
            .reduce(ClipboardModalAction::ClearTimerFired {
                generation: target_gen,
            });
        let stale_disarmed = stale_offset != 0 && armed_before && !self.clipboard.clear_confirm;
        if stale_disarmed {
            self.invariant_err = Some((
                "clipboard-stale-timer-ignored".to_owned(),
                format!("stale timer offset {stale_offset} disarmed clear_confirm"),
            ));
        }
    }

    fn apply_clipboard(&mut self, action: OverlayAction) {
        use OverlayAction::*;
        if let ClipFireTimer { stale_offset } = action {
            self.fire_clipboard_timer(stale_offset);
            return;
        }
        let msg = match action {
            ClipOpen(query) => ClipboardModalAction::Open { query },
            ClipClose => ClipboardModalAction::Close { reason: "test" },
            ClipSyncEntries(kind) => ClipboardModalAction::SyncEntries(clipboard_fixture(kind)),
            ClipSyncConfig {
                max_visible,
                decode_max_px,
            } => ClipboardModalAction::SyncConfig(ClipboardModalConfig {
                max_visible,
                decode_max_px,
            }),
            ClipNavigate(dir) => match dir {
                -2 => ClipboardModalAction::PageUp,
                -1 => ClipboardModalAction::MoveUp,
                1 => ClipboardModalAction::MoveDown,
                2 => ClipboardModalAction::PageDown,
                3 => ClipboardModalAction::Home,
                _ => ClipboardModalAction::End,
            },
            ClipType(text) => ClipboardModalAction::TypeText(text),
            ClipBackspace => ClipboardModalAction::Backspace,
            ClipActivate => ClipboardModalAction::ActivateSelected,
            ClipTogglePin(id) => ClipboardModalAction::TogglePin { id },
            ClipDelete(id) => ClipboardModalAction::DeleteEntry { id },
            ClipTriggerClear(include_pinned) => {
                ClipboardModalAction::TriggerClear { include_pinned }
            }
            ClipEscape => ClipboardModalAction::Escape,
            ClipConfirm => ClipboardModalAction::Confirm,
            ClipPasteSucceeded => ClipboardModalAction::PasteSucceeded,
            ClipPinUpdated { id, pinned } => ClipboardModalAction::PinUpdated { id, pinned },
            ClipEntryDeleted(id) => ClipboardModalAction::EntryDeleted { id },
            ClipHistoryCleared(include_pinned) => {
                ClipboardModalAction::HistoryCleared { include_pinned }
            }
            ClipActionFailed(msg) => ClipboardModalAction::ActionFailed(msg),
            _ => unreachable!("expected clipboard action"),
        };
        let _ = self.clipboard.reduce(msg);
    }

    fn apply_emoji(&mut self, action: OverlayAction) {
        use OverlayAction::*;
        let msg = match action {
            EmojiOpen {
                query,
                category,
                page_rows,
            } => EmojiPickerAction::Open {
                query,
                category,
                recents_override: String::new(),
                page_rows,
            },
            EmojiClose => EmojiPickerAction::Close { reason: "test" },
            EmojiSyncConfig {
                columns,
                max_recents,
            } => EmojiPickerAction::SyncConfig(EmojiPickerConfig {
                columns,
                max_recents,
                emojis_path: String::new(),
            }),
            EmojiCycleCategory(delta) => EmojiPickerAction::CycleCategory(delta),
            EmojiSelectCategory(cat) => EmojiPickerAction::SelectCategory(cat),
            EmojiType(text) => EmojiPickerAction::TypeText(text),
            EmojiBackspace => EmojiPickerAction::Backspace,
            EmojiWheel(dir) => EmojiPickerAction::Wheel(dir),
            EmojiSetPageRows(rows) => EmojiPickerAction::SetPageRows(rows),
            EmojiConfirm => EmojiPickerAction::Confirm,
            EmojiCopySucceeded(glyph) => EmojiPickerAction::CopySucceeded { glyph },
            EmojiCopyFailed(err) => EmojiPickerAction::CopyFailed(err),
            EmojiEscape => EmojiPickerAction::Escape,
            _ => unreachable!("expected emoji action"),
        };
        let _ = self.emoji.reduce(msg);
    }

    fn sync_osd_snapshot(&mut self, spec: &OsdSnapshotSpec, reduce_motion: bool, dt_ms: i64) {
        self.osd_now_ms = advance_ms(self.osd_now_ms, dt_ms);
        let snap = build_osd_snapshot(spec);
        let _ = self.osd.reduce(OsdAction::SyncSnapshot {
            snapshot: &snap,
            now_ms: self.osd_now_ms,
            reduce_motion,
        });
    }

    fn show_osd(&mut self, icon: String, percent: Option<u32>, timeout_ms: Option<u32>) {
        let payload = OsdPayload {
            icon: Some(icon),
            percent,
            timeout_ms,
            ..OsdPayload::default()
        };
        let _ = self.osd.reduce(OsdAction::Show {
            payload,
            default_icon: Some("volume"),
            now_ms: self.osd_now_ms,
        });
    }

    fn identify_osd(&mut self, output: String, number: u32, timeout_ms: Option<u32>) {
        let identify = kylver_shell_ui::OsdIdentify {
            number,
            label: format!("Display {number}"),
            output,
            detail: None,
        };
        let _ = self.osd.reduce(OsdAction::Identify {
            identify,
            timeout_ms,
            now_ms: self.osd_now_ms,
        });
    }

    fn apply_osd(&mut self, action: OverlayAction) {
        use OverlayAction::*;
        match action {
            OsdSyncSnapshot {
                pw_available,
                volume_pct,
                muted,
                backlight_available,
                backlight_pct,
                night_light_on,
                kelvin,
                caps_lock,
                show_volume,
                reduce_motion,
                dt_ms,
            } => self.sync_osd_snapshot(
                &OsdSnapshotSpec {
                    pw_available,
                    volume_pct,
                    muted,
                    backlight_available,
                    backlight_pct,
                    night_light_on,
                    kelvin,
                    caps_lock,
                    show_volume,
                },
                reduce_motion,
                dt_ms,
            ),
            OsdShow {
                icon,
                percent,
                timeout_ms,
            } => self.show_osd(icon, percent, timeout_ms),
            OsdIdentify {
                output,
                number,
                timeout_ms,
            } => self.identify_osd(output, number, timeout_ms),
            OsdClearIdentify => {
                let _ = self.osd.reduce(OsdAction::ClearIdentify {
                    now_ms: self.osd_now_ms,
                });
            }
            OsdHide(reduce_motion) => {
                let _ = self.osd.reduce(OsdAction::Hide {
                    now_ms: self.osd_now_ms,
                    reduce_motion,
                });
            }
            OsdTick(dt_ms) => {
                self.osd_now_ms = advance_ms(self.osd_now_ms, dt_ms);
                let _ = self.osd.reduce(OsdAction::Tick {
                    now_ms: self.osd_now_ms,
                });
            }
            _ => unreachable!("expected osd action"),
        }
    }
}

pub struct OverlayHost;

impl Host for OverlayHost {
    type App = LocalBox<OverlayApp>;
    type Action = OverlayAction;
    type Reply = ();
    type Snap = OverlaySnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LocalBox<OverlayApp>, Failure> {
        LocalBox::new(|| {
            let (tx, rx) = mpsc::channel();
            let dispatcher = ShellDispatcher::from_mpsc(tx);
            let hdr = HdrPopoverSurface::new(dispatcher.clone())
                .map_err(|e| Failure::assert("hdr-popover-init", format!("{e}")))?;
            let theme_picker = ThemePickerOverlay::new(
                None,
                kylver_shell_ui::default_image_cache(),
                dispatcher.clone(),
            );
            theme_picker
                .dispatch_action(ThemePickerAction::SyncThemes(theme_picker::sample_catalog()));
            Ok(OverlayApp {
                clipboard: ClipboardModalState::default(),
                emoji: EmojiPickerState::default(),
                osd: OsdState::new(),
                osd_now_ms: 10_000,
                hdr,
                hdr_dispatcher: dispatcher,
                hdr_rx: rx,
                hdr_last_seq: 0,
                theme_picker,
                theme_viewport: theme_picker::ThemeViewport::default(),
                theme_dirty: false,
                invariant_err: None,
            })
        })
    }

    fn act(
        &self,
        app: &mut LocalBox<OverlayApp>,
        action: OverlayAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |app| {
            app.invariant_err = None;
            while app.hdr_rx.try_recv().is_ok() {}
            app.apply(action);
        });
        Ok(())
    }

    fn observe(&self, app: &LocalBox<OverlayApp>, _ctx: &HostCtx) -> Option<OverlaySnap> {
        app.exec(|app| {
            use kylver_shell_core::PanelDriver;
            Some(OverlaySnap {
                clip_opened: app.clipboard.opened,
                clip_filtered: app.clipboard.filtered.len(),
                emoji_opened: app.emoji.opened,
                emoji_recents: app.emoji.recents.len(),
                osd_visible: app.osd.is_visible(),
                hdr_visible: app.hdr.is_visible(),
            })
        })
    }
}

pub struct ShellOverlaysTest;

impl Test for ShellOverlaysTest {
    type State = ();
    type Action = OverlayAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "shell-overlays".to_owned(),
            description: Some(
                "ClipboardModalState, EmojiPickerState, OsdState, and HdrPopoverSurface external snapshot resilience"
                    .to_owned(),
            ),
            max_steps: Some(30),
            bug: None,
            services: None,
            hosts: vec!["overlays".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("overlays", OverlayHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<OverlayAction>> {
        choices::all()
    }

    fn act(&self, w: &mut World<'_, ()>, action: OverlayAction) -> Result<(), Failure> {
        w.send("overlays", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        w.app::<LocalBox<OverlayApp>>("overlays")
            .exec(|app| app.validate())
    }
}
