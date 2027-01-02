// SPDX-License-Identifier: MIT

use kylver_core::ChromeMode;
use kylver_services::BarBackgroundMode;
use kylver_shell_core::BarEdge;
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_ssd::SsdHitZone;
use kylver_tokens::{BUNDLED_PRESET_NAMES, ThemeTone};

use crate::detect::DetectedKind;
use crate::overlay::SyntheticEvent;

pub const PREVIEW_SCALES: [f32; 4] = [1.0, 1.25, 1.5, 2.0];
pub const PREVIEW_BAR_SCALES: [f32; 3] = [0.85, 1.0, 1.35];
pub const PREVIEW_TAB_COUNTS: [usize; 3] = [1, 3, 5];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PreviewChromeState {
    Rest,
    #[default]
    Focused,
    Urgent,
    HoverClose,
    HoverMinimize,
    HoverMaximize,
    HoverTab,
}

impl PreviewChromeState {
    pub const ALL: [Self; 7] = [
        Self::Rest,
        Self::Focused,
        Self::Urgent,
        Self::HoverClose,
        Self::HoverMinimize,
        Self::HoverMaximize,
        Self::HoverTab,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rest => "rest",
            Self::Focused => "focused",
            Self::Urgent => "urgent",
            Self::HoverClose => "hover-close",
            Self::HoverMinimize => "hover-min",
            Self::HoverMaximize => "hover-max",
            Self::HoverTab => "hover-tab",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rest => "Rest",
            Self::Focused => "Focused",
            Self::Urgent => "Urgent",
            Self::HoverClose => "Hover Close",
            Self::HoverMinimize => "Hover Min",
            Self::HoverMaximize => "Hover Max",
            Self::HoverTab => "Hover Tab",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "rest" | "normal" | "unfocused" => Some(Self::Rest),
            "focused" | "focus" | "active" => Some(Self::Focused),
            "urgent" => Some(Self::Urgent),
            "hover-close" | "hover_close" | "close" => Some(Self::HoverClose),
            "hover-min" | "hover-minimize" | "hover_minimize" => Some(Self::HoverMinimize),
            "hover-max" | "hover-maximize" | "hover_maximize" => Some(Self::HoverMaximize),
            "hover-tab" | "hover_tab" => Some(Self::HoverTab),
            _ => None,
        }
    }

    #[must_use]
    pub const fn hovered_zone(self) -> Option<SsdHitZone> {
        match self {
            Self::HoverClose => Some(SsdHitZone::ButtonClose),
            Self::HoverMinimize => Some(SsdHitZone::ButtonMinimize),
            Self::HoverMaximize => Some(SsdHitZone::ButtonMaximize),
            Self::HoverTab => Some(SsdHitZone::TabSelect(1)),
            Self::Rest | Self::Focused | Self::Urgent => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DiagnosticReport {
    pub kind: &'static str,
    pub message: String,
    pub detail: Option<String>,
    pub last_render_us: Option<u64>,
    pub reloads: u64,
    pub timeouts: u64,
    pub stale: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreviewUiState {
    pub plugin_kind: DetectedKind,
    pub plugin_id: String,
    pub plugin_name: String,
    pub fixture: FixtureProfile,
    pub preset_index: usize,
    pub last_dark_preset_index: usize,
    pub tone: ThemeTone,
    pub scale: f32,
    pub edge: BarEdge,
    pub floating: bool,
    pub bar_background: BarBackgroundMode,
    pub bar_scale: f32,
    pub panel_open: bool,
    pub modal_open: bool,
    pub chrome_mode: ChromeMode,
    pub chrome_state: PreviewChromeState,
    pub tab_count: usize,
    pub show_hit_overlay: bool,
    pub desktop_frozen: bool,
    pub desktop_show_hit_regions: bool,
    pub desktop_show_mesh_points: bool,
    pub desktop_show_inspector: bool,
    pub pointer_hit_zone: Option<SsdHitZone>,
    pub show_diagnostics_panel: bool,
    pub synthetic_events: Vec<SyntheticEvent>,
    pub diagnostic: Option<DiagnosticReport>,
    pub status_line: Option<String>,
    pub reload_count: u64,
}

impl PreviewUiState {
    #[must_use]
    pub fn new(plugin_kind: DetectedKind, plugin_id: String, plugin_name: String) -> Self {
        let default_idx = preset_index_of("kylver-dark").unwrap_or(0);
        Self {
            plugin_kind,
            plugin_id,
            plugin_name,
            fixture: FixtureProfile::Rich,
            preset_index: default_idx,
            last_dark_preset_index: default_idx,
            tone: ThemeTone::Default,
            scale: 1.0,
            edge: BarEdge::Top,
            floating: false,
            bar_background: BarBackgroundMode::Glassy,
            bar_scale: 1.0,
            panel_open: false,
            modal_open: false,
            chrome_mode: ChromeMode::Titlebar,
            chrome_state: PreviewChromeState::Focused,
            tab_count: 3,
            show_hit_overlay: true,
            desktop_frozen: false,
            desktop_show_hit_regions: false,
            desktop_show_mesh_points: false,
            desktop_show_inspector: true,
            pointer_hit_zone: None,
            show_diagnostics_panel: false,
            synthetic_events: Vec::new(),
            diagnostic: None,
            status_line: None,
            reload_count: 0,
        }
    }

    #[must_use]
    pub fn active_preset(&self) -> &'static str {
        BUNDLED_PRESET_NAMES
            .get(self.preset_index)
            .copied()
            .unwrap_or("kylver-dark")
    }

    #[must_use]
    pub fn is_light_preset(&self) -> bool {
        self.active_preset() == "kylver-light"
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PreviewAction {
    SetFixture(FixtureProfile),
    CycleFixture,
    SetPreset(String),
    CyclePreset(i32),
    ToggleLightDark,
    CycleTone,
    SetTone(ThemeTone),
    SetScale(f32),
    CycleScale,
    SetEdge(BarEdge),
    CycleEdge,
    ToggleFloating,
    SetBarBackground(BarBackgroundMode),
    CycleBarBackground,
    SetBarScale(f32),
    CycleBarScale,
    TogglePanel,
    ToggleModal,
    TriggerSyntheticEvent(usize),
    SetChromeMode(ChromeMode),
    CycleChromeMode,
    SetChromeState(PreviewChromeState),
    CycleChromeState,
    SetTabCount(usize),
    CycleTabCount,
    ToggleHitOverlay,
    DesktopStep,
    DesktopAdvanceMs(u64),
    DesktopToggleFreeze,
    DesktopToggleHitRegions,
    DesktopToggleMeshPoints,
    DesktopToggleInspector,
    DesktopCycleWallpaper,
    DesktopCyclePermission(String),
    DesktopExportTrace,
    SetPointerHitZone(Option<SsdHitZone>),
    ToggleDiagnosticsPanel,
    ReloadRequested,
    ReloadCompleted {
        diagnostic: Option<DiagnosticReport>,
        status: String,
    },
    SetSyntheticEvents(Vec<SyntheticEvent>),
    SetDiagnostic(Option<DiagnosticReport>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum PreviewEffect {
    ApplyFixture(FixtureProfile),
    ApplyTheme {
        preset: &'static str,
        tone: ThemeTone,
    },
    ApplyScale(f32),
    ApplyBarConfig {
        edge: BarEdge,
        floating: bool,
        background: BarBackgroundMode,
        bar_scale: f32,
    },
    SyncPanelOpen(bool),
    SyncModalOpen(bool),
    DeliverEvent(SyntheticEvent),
    DesktopStep,
    DesktopAdvanceMs(u64),
    DesktopSetFrozen(bool),
    DesktopCycleWallpaper,
    DesktopCyclePermission(String),
    DesktopExportTrace,
    SyncChromePreview,
    ReloadPlugin,
}

pub fn update(state: &mut PreviewUiState, action: PreviewAction) -> Vec<PreviewEffect> {
    if let Some(effects) = crate::desktop::update_desktop_action(state, &action) {
        return effects;
    }
    match action {
        PreviewAction::SetFixture(profile) => set_fixture(state, profile),
        PreviewAction::CycleFixture => {
            let next = cycle_item(&FixtureProfile::ALL, state.fixture, 1);
            set_fixture(state, next)
        }
        PreviewAction::SetPreset(slug) => set_preset(state, &slug),
        PreviewAction::CyclePreset(delta) => cycle_preset(state, delta),
        PreviewAction::ToggleLightDark => toggle_light_dark(state),
        PreviewAction::CycleTone => {
            let next = cycle_item(&ThemeTone::ALL, state.tone, 1);
            set_tone(state, next)
        }
        PreviewAction::SetTone(tone) => set_tone(state, tone),
        PreviewAction::SetScale(scale) => set_scale(state, scale),
        PreviewAction::CycleScale => {
            let next = cycle_f32(&PREVIEW_SCALES, state.scale);
            set_scale(state, next)
        }
        PreviewAction::SetEdge(edge) => set_bar_edge(state, edge),
        PreviewAction::CycleEdge => {
            let edges = [BarEdge::Top, BarEdge::Bottom, BarEdge::Left, BarEdge::Right];
            let next = cycle_item(&edges, state.edge, 1);
            set_bar_edge(state, next)
        }
        PreviewAction::ToggleFloating => {
            state.floating = !state.floating;
            vec![bar_config_effect(state)]
        }
        PreviewAction::SetBarBackground(bg) => {
            state.bar_background = bg;
            vec![bar_config_effect(state)]
        }
        PreviewAction::CycleBarBackground => cycle_bar_background(state),
        PreviewAction::SetBarScale(scale) => {
            state.bar_scale = scale.clamp(0.5, 2.0);
            vec![bar_config_effect(state)]
        }
        PreviewAction::CycleBarScale => {
            state.bar_scale = cycle_f32(&PREVIEW_BAR_SCALES, state.bar_scale);
            vec![bar_config_effect(state)]
        }
        PreviewAction::TogglePanel => {
            state.panel_open = !state.panel_open;
            if state.panel_open {
                state.modal_open = false;
            }
            vec![
                PreviewEffect::SyncModalOpen(state.modal_open),
                PreviewEffect::SyncPanelOpen(state.panel_open),
            ]
        }
        PreviewAction::ToggleModal => {
            state.modal_open = !state.modal_open;
            if state.modal_open {
                state.panel_open = false;
            }
            vec![
                PreviewEffect::SyncPanelOpen(state.panel_open),
                PreviewEffect::SyncModalOpen(state.modal_open),
            ]
        }
        PreviewAction::TriggerSyntheticEvent(idx) => {
            let Some(ev) = state.synthetic_events.get(idx).cloned() else {
                return Vec::new();
            };
            state.status_line = Some(format!("Triggered event: {}", ev.name));
            vec![PreviewEffect::DeliverEvent(ev)]
        }
        PreviewAction::SetChromeMode(mode) => {
            state.chrome_mode = mode;
            state.pointer_hit_zone = None;
            vec![PreviewEffect::SyncChromePreview]
        }
        PreviewAction::CycleChromeMode => {
            let modes = [ChromeMode::Titlebar, ChromeMode::TabStrip, ChromeMode::None];
            state.chrome_mode = cycle_item(&modes, state.chrome_mode, 1);
            state.pointer_hit_zone = None;
            vec![PreviewEffect::SyncChromePreview]
        }
        PreviewAction::SetChromeState(next) => {
            state.chrome_state = next;
            vec![PreviewEffect::SyncChromePreview]
        }
        PreviewAction::CycleChromeState => {
            state.chrome_state = cycle_item(&PreviewChromeState::ALL, state.chrome_state, 1);
            vec![PreviewEffect::SyncChromePreview]
        }
        PreviewAction::SetTabCount(count) => {
            state.tab_count = count.clamp(1, 6);
            vec![PreviewEffect::SyncChromePreview]
        }
        PreviewAction::CycleTabCount => {
            state.tab_count = cycle_item(&PREVIEW_TAB_COUNTS, state.tab_count, 1);
            vec![PreviewEffect::SyncChromePreview]
        }
        PreviewAction::ToggleHitOverlay => {
            state.show_hit_overlay = !state.show_hit_overlay;
            vec![PreviewEffect::SyncChromePreview]
        }
        PreviewAction::SetPointerHitZone(zone) => {
            state.pointer_hit_zone = zone;
            Vec::new()
        }
        PreviewAction::ToggleDiagnosticsPanel => {
            state.show_diagnostics_panel = !state.show_diagnostics_panel;
            Vec::new()
        }
        PreviewAction::ReloadRequested => vec![PreviewEffect::ReloadPlugin],
        PreviewAction::ReloadCompleted { diagnostic, status } => {
            state.reload_count = state.reload_count.saturating_add(1);
            state.diagnostic = diagnostic;
            state.status_line = Some(status);
            Vec::new()
        }
        PreviewAction::SetSyntheticEvents(events) => {
            state.synthetic_events = events;
            Vec::new()
        }
        PreviewAction::SetDiagnostic(diag) => {
            state.diagnostic = diag;
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn cycle_bar_background(state: &mut PreviewUiState) -> Vec<PreviewEffect> {
    let modes = [
        BarBackgroundMode::Opaque,
        BarBackgroundMode::Glassy,
        BarBackgroundMode::Transparent,
    ];
    state.bar_background = cycle_item(&modes, state.bar_background, 1);
    vec![bar_config_effect(state)]
}

fn set_fixture(state: &mut PreviewUiState, profile: FixtureProfile) -> Vec<PreviewEffect> {
    state.fixture = profile;
    state.status_line = Some(format!("Fixture: {}", profile.as_str()));
    vec![PreviewEffect::ApplyFixture(profile)]
}

fn set_preset(state: &mut PreviewUiState, slug: &str) -> Vec<PreviewEffect> {
    let Some(idx) = preset_index_of(slug) else {
        return Vec::new();
    };
    state.preset_index = idx;
    if slug != "kylver-light" {
        state.last_dark_preset_index = idx;
    }
    vec![PreviewEffect::ApplyTheme {
        preset: state.active_preset(),
        tone: state.tone,
    }]
}

fn cycle_preset(state: &mut PreviewUiState, delta: i32) -> Vec<PreviewEffect> {
    let len = BUNDLED_PRESET_NAMES.len() as i32;
    if len == 0 {
        return Vec::new();
    }
    let next = (state.preset_index as i32 + delta).rem_euclid(len) as usize;
    state.preset_index = next;
    if state.active_preset() != "kylver-light" {
        state.last_dark_preset_index = next;
    }
    vec![PreviewEffect::ApplyTheme {
        preset: state.active_preset(),
        tone: state.tone,
    }]
}

fn toggle_light_dark(state: &mut PreviewUiState) -> Vec<PreviewEffect> {
    if state.is_light_preset() {
        state.preset_index = state.last_dark_preset_index;
    } else if let Some(light_idx) = preset_index_of("kylver-light") {
        state.last_dark_preset_index = state.preset_index;
        state.preset_index = light_idx;
    }
    vec![PreviewEffect::ApplyTheme {
        preset: state.active_preset(),
        tone: state.tone,
    }]
}

fn set_tone(state: &mut PreviewUiState, tone: ThemeTone) -> Vec<PreviewEffect> {
    state.tone = tone;
    vec![PreviewEffect::ApplyTheme {
        preset: state.active_preset(),
        tone,
    }]
}

fn set_scale(state: &mut PreviewUiState, scale: f32) -> Vec<PreviewEffect> {
    state.scale = if scale.is_finite() {
        scale.clamp(0.5, 4.0)
    } else {
        1.0
    };
    vec![PreviewEffect::ApplyScale(state.scale)]
}

fn set_bar_edge(state: &mut PreviewUiState, edge: BarEdge) -> Vec<PreviewEffect> {
    state.edge = edge;
    vec![bar_config_effect(state)]
}

fn bar_config_effect(state: &PreviewUiState) -> PreviewEffect {
    PreviewEffect::ApplyBarConfig {
        edge: state.edge,
        floating: state.floating,
        background: state.bar_background,
        bar_scale: state.bar_scale,
    }
}

fn preset_index_of(slug: &str) -> Option<usize> {
    let normalized = slug.trim().to_ascii_lowercase().replace('_', "-");
    BUNDLED_PRESET_NAMES
        .iter()
        .position(|&name| name == normalized || (normalized == "default" && name == "kylver-dark"))
}

fn cycle_item<T: Copy + PartialEq>(items: &[T], current: T, delta: usize) -> T {
    let idx = items.iter().position(|&item| item == current).unwrap_or(0);
    items[(idx + delta) % items.len()]
}

fn cycle_f32(items: &[f32], current: f32) -> f32 {
    let idx = items
        .iter()
        .position(|&item| (item - current).abs() < 0.01)
        .unwrap_or(0);
    items[(idx + 1) % items.len()]
}
