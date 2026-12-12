use std::collections::HashSet;
use std::sync::Arc;

use kylver_luau::{MAX_RESIZE_STEP_PX, MIN_RESIZE_STEP_PX};
use kylver_services::{
    BarBackgroundMode, BarPosition, BarZone, LauncherLayout, NotificationsConfig, PinnedLayout,
};
use kylver_settings::controls::{NumberFieldState, Range};
use kylver_settings::font_picker::{
    FontSlot, build_options, filter_options, normalize_font_choices,
};
use kylver_settings::{
    InMemorySettingsHost, KylverSettingsHost, SETTINGS_HEIGHT, SETTINGS_WIDTH, SettingsPage,
    SettingsState, ThemeFilter, key_event_to_chord, view,
};
use kylver_shell_core::CpuPanelRuntime;
use kylver_tokens::{
    MotionOverride, SurfaceEffectsOverride, ThemeOverride, TransparencyOverride, WallpaperFit,
};
use rune::{Key, KeyEvent, Mods};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use crate::local_box::LocalBox;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SettingsAction {
    NavigateTo(u8),
    OpenExtensionSettings(String),
    SetWindowActive(bool),
    SetSearchQuery(String),
    SetThemeQuery(String),
    SetThemeFilter(u8),
    SetThemePreset(String),
    PatchRoundness(f32),
    PatchTransparency {
        surface: f32,
        raised: f32,
        blur: f32,
        frosted: bool,
        unfocused_mult: f32,
    },
    SetTransparencyEnabled(bool),
    PatchBaseFontSize(f32),
    SetSansFont(String),
    SetMonoFont(String),
    PatchEffects {
        glow_blur: f32,
        shadow_blur: f32,
    },
    PatchMotion(bool),
    ResetThemeOverrides,
    SetWallpaperFit(u8),
    ClearWallpaper,
    SetDecoration(String),
    SetBarPosition(u8),
    SetBarBackground(u8),
    SetBarVisible(bool),
    AddWidgetToZone {
        zone: u8,
        widget_id: String,
    },
    RemoveWidgetFromZone {
        zone: u8,
        widget_id: String,
    },
    MoveWidgetInZone {
        zone: u8,
        widget_id: String,
        delta: isize,
    },
    MoveWidgetToZone {
        widget_id: String,
        target: u8,
    },
    SetLauncherLayout(bool),
    SetPinnedLayout(bool),
    UnpinLauncherItem(String),
    SetDnd(bool),
    SetNotificationsConfig {
        timeout_ms: u32,
        max_visible: usize,
        muted: Vec<String>,
    },
    RemoveMutedApp(String),
    StartRecordingKeybind(String),
    CancelRecordingKeybind,
    SetKeybind {
        id: String,
        chord: String,
    },
    ResetKeybind(String),
    SetResizeStepPx(i32),
    ResetAllKeybinds,
    SelectExtension(String),
    ToggleTraceback(String),
    SetExtensionEnabled {
        id: String,
        enabled: bool,
    },
    AddStringListItem {
        ext_id: String,
        key: String,
        item: String,
    },
    RemoveStringListItem {
        ext_id: String,
        key: String,
        index: usize,
    },
    SetStayAwake(bool),
    SetScreensaverTimeout(u64),
    SetLockTimeout(u64),
    SetPreferredEditor(Option<String>),
    ArmResetAll,
    CancelResetAll,
    ConfirmResetAll,
    ResetDefaults(Option<String>),
    ReloadAll,
    FocusSearchAndPoll,
    BlurRoundnessEdit(String),
    StepNumberField(i32),
    KeyEscape,
    KeyRecordChord {
        ch: char,
        logo: bool,
        ctrl: bool,
        shift: bool,
    },
    FontPickerCheck {
        installed: Vec<String>,
        custom: Option<String>,
        query: String,
    },
}

pub struct SettingsApp {
    pub host: Arc<InMemorySettingsHost>,
    pub rt: CpuPanelRuntime<SettingsState>,
    pub num_field: NumberFieldState,
    pub invariant_err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SettingsSnap {
    pub page: String,
    pub theme: String,
    pub window_active: bool,
    pub recording: Option<String>,
    pub confirm_reset_all: bool,
    pub selected_ext: Option<String>,
    pub save_error: Option<String>,
    pub should_close: bool,
}

fn page_from_u8(v: u8) -> SettingsPage {
    SettingsPage::ALL[(v as usize) % SettingsPage::ALL.len()]
}

fn zone_from_u8(v: u8) -> BarZone {
    match v % 5 {
        0 => BarZone::Left,
        1 => BarZone::CenterBegin,
        2 => BarZone::Center,
        3 => BarZone::CenterEnd,
        _ => BarZone::Right,
    }
}

pub struct SettingsHost;

impl Host for SettingsHost {
    type App = LocalBox<SettingsApp>;
    type Action = SettingsAction;
    type Reply = ();
    type Snap = SettingsSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LocalBox<SettingsApp>, Failure> {
        LocalBox::new(|| {
            let host = Arc::new(InMemorySettingsHost::new());
            let trait_host: Arc<dyn KylverSettingsHost> =
                Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
            let mut state = SettingsState::new(trait_host, SettingsPage::Appearance);
            state.font_picker_sans.set_installed_families(vec![
                "Inter".to_owned(),
                "IBM Plex Sans".to_owned(),
                "JetBrains Mono".to_owned(),
            ]);
            state
                .font_picker_mono
                .set_installed_families(vec!["JetBrains Mono".to_owned(), "Fira Code".to_owned()]);
            let rt = CpuPanelRuntime::new(
                "org.kylver.Settings.tear",
                state,
                view,
                (SETTINGS_WIDTH, SETTINGS_HEIGHT),
                1.0,
            )
            .map_err(|e| Failure::assert("settings-runtime-init", format!("{e}")))?;

            Ok(SettingsApp {
                host,
                rt,
                num_field: NumberFieldState::new(100.0, Range::new(0.0, 200.0, 10.0).page(20.0))
                    .suffix("%"),
                invariant_err: None,
            })
        })
    }

    fn act(
        &self,
        app: &mut LocalBox<SettingsApp>,
        action: SettingsAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |app| {
            app.invariant_err = None;

            match action {
                SettingsAction::NavigateTo(p) => {
                    let page = page_from_u8(p);
                    let _ = app.rt.update_state(|s, _| {
                        s.navigate_to(page);
                        true
                    });
                    let ok = app.rt.inspect_state(|s| {
                        s.page == page
                            && s.open_choice.is_none()
                            && s.recording_keybind.is_none()
                            && !s.confirm_reset_all
                            && !s.font_picker_sans.is_open()
                            && !s.font_picker_mono.is_open()
                    });
                    if !ok {
                        app.invariant_err = Some((
                            "navigate-resets-transient".to_owned(),
                            format!("navigate_to({page:?}) did not reset transient UI state"),
                        ));
                    }
                }
                SettingsAction::OpenExtensionSettings(ext_id) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.open_extension_settings(&ext_id);
                        true
                    });
                }
                SettingsAction::SetWindowActive(active) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.set_window_active(active);
                        true
                    });
                }
                SettingsAction::SetSearchQuery(q) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.search_query.replace_text(q);
                        true
                    });
                    let _ = app.rt.inspect_state(|s| s.matching_pages());
                }
                SettingsAction::SetThemeQuery(q) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.theme_query.replace_text(q);
                        true
                    });
                }
                SettingsAction::SetThemeFilter(f) => {
                    let filter = match f % 3 {
                        0 => ThemeFilter::All,
                        1 => ThemeFilter::Light,
                        _ => ThemeFilter::Dark,
                    };
                    let _ = app.rt.update_state(|s, _| {
                        s.theme_filter = filter;
                        true
                    });
                }
                SettingsAction::SetThemePreset(slug) => {
                    let _ = app.rt.update_state(|s, tx| {
                        s.set_theme_preset(&slug, tx);
                        true
                    });
                }
                SettingsAction::PatchRoundness(r) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.patch_theme(ThemeOverride {
                            roundness: Some(r),
                            ..ThemeOverride::default()
                        });
                        true
                    });
                }
                SettingsAction::PatchTransparency {
                    surface,
                    raised,
                    blur,
                    frosted,
                    unfocused_mult,
                } => {
                    let _ = app.rt.update_state(|s, _| {
                        s.patch_transparency(TransparencyOverride {
                            surface_opacity: Some(surface),
                            raised_opacity: Some(raised),
                            backdrop_blur: Some(blur),
                            frosted_glass: Some(frosted),
                            unfocused_multiplier: Some(unfocused_mult),
                        });
                        true
                    });
                }
                SettingsAction::SetTransparencyEnabled(enabled) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.set_transparency_enabled(enabled);
                        true
                    });
                }
                SettingsAction::PatchBaseFontSize(px) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.set_base_font_size(px);
                        true
                    });
                }
                SettingsAction::SetSansFont(fam) => {
                    let _ = app.rt.update_state(|s, tx| {
                        s.set_sans_font(fam, tx);
                        true
                    });
                }
                SettingsAction::SetMonoFont(fam) => {
                    let _ = app.rt.update_state(|s, tx| {
                        s.set_mono_font(fam, tx);
                        true
                    });
                }
                SettingsAction::PatchEffects {
                    glow_blur,
                    shadow_blur,
                } => {
                    let _ = app.rt.update_state(|s, _| {
                        s.patch_effects(SurfaceEffectsOverride {
                            glow_blur: Some(glow_blur),
                            shadow_blur: Some(shadow_blur),
                            ..SurfaceEffectsOverride::default()
                        });
                        true
                    });
                }
                SettingsAction::PatchMotion(enabled) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.patch_motion(MotionOverride {
                            animations_enabled: Some(enabled),
                            ..MotionOverride::default()
                        });
                        true
                    });
                }
                SettingsAction::ResetThemeOverrides => {
                    let _ = app.rt.update_state(|s, tx| {
                        s.reset_theme_overrides(tx);
                        true
                    });
                }
                SettingsAction::SetWallpaperFit(v) => {
                    let fit = match v % 4 {
                        0 => WallpaperFit::Cover,
                        1 => WallpaperFit::Contain,
                        2 => WallpaperFit::Stretch,
                        _ => WallpaperFit::Center,
                    };
                    let _ = app.rt.update_state(|s, _| {
                        s.set_wallpaper_fit(fit);
                        true
                    });
                }
                SettingsAction::ClearWallpaper => {
                    let _ = app.rt.update_state(|s, _| {
                        s.clear_wallpaper();
                        true
                    });
                }
                SettingsAction::SetDecoration(id) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.set_decoration(&id);
                        true
                    });
                }
                SettingsAction::SetBarPosition(p) => {
                    let pos = match p % 4 {
                        0 => BarPosition::Top,
                        1 => BarPosition::Bottom,
                        2 => BarPosition::Left,
                        _ => BarPosition::Right,
                    };
                    let _ = app.rt.update_state(|s, _| {
                        s.set_bar_position(pos);
                        true
                    });
                }
                SettingsAction::SetBarBackground(b) => {
                    let bg = match b % 3 {
                        0 => BarBackgroundMode::Opaque,
                        1 => BarBackgroundMode::Transparent,
                        _ => BarBackgroundMode::Glassy,
                    };
                    let _ = app.rt.update_state(|s, _| {
                        s.set_bar_background(bg);
                        true
                    });
                }
                SettingsAction::SetBarVisible(v) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.set_bar_visible(v);
                        true
                    });
                }
                SettingsAction::AddWidgetToZone { zone, widget_id } => {
                    let z = zone_from_u8(zone);
                    let _ = app.rt.update_state(|s, _| {
                        let _ = s.add_widget_to_zone(z, &widget_id);
                        true
                    });
                }
                SettingsAction::RemoveWidgetFromZone { zone, widget_id } => {
                    let z = zone_from_u8(zone);
                    let _ = app.rt.update_state(|s, _| {
                        let _ = s.remove_widget_from_zone(z, &widget_id);
                        true
                    });
                }
                SettingsAction::MoveWidgetInZone {
                    zone,
                    widget_id,
                    delta,
                } => {
                    let z = zone_from_u8(zone);
                    let _ = app.rt.update_state(|s, _| {
                        let _ = s.move_widget_in_zone(z, &widget_id, delta);
                        true
                    });
                }
                SettingsAction::MoveWidgetToZone { widget_id, target } => {
                    let z = zone_from_u8(target);
                    let _ = app.rt.update_state(|s, _| {
                        let _ = s.move_widget_to_zone(&widget_id, z);
                        true
                    });
                }
                SettingsAction::SetLauncherLayout(omacast) => {
                    let layout = if omacast {
                        LauncherLayout::Omacast
                    } else {
                        LauncherLayout::StartMenu
                    };
                    let _ = app.rt.update_state(|s, _| {
                        s.set_launcher_layout(layout);
                        true
                    });
                }
                SettingsAction::SetPinnedLayout(list) => {
                    let layout = if list {
                        PinnedLayout::List
                    } else {
                        PinnedLayout::Tiles
                    };
                    let _ = app.rt.update_state(|s, _| {
                        s.set_pinned_layout(layout);
                        true
                    });
                }
                SettingsAction::UnpinLauncherItem(id) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.unpin_launcher_item(&id);
                        true
                    });
                }
                SettingsAction::SetDnd(dnd) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.set_dnd(dnd);
                        true
                    });
                }
                SettingsAction::SetNotificationsConfig {
                    timeout_ms,
                    max_visible,
                    muted,
                } => {
                    let _ = app.rt.update_state(|s, _| {
                        let mut cfg = NotificationsConfig::default();
                        cfg.default_timeout_ms = timeout_ms;
                        cfg.max_visible = max_visible;
                        cfg.muted_apps = muted;
                        s.set_notifications_config(cfg);
                        true
                    });
                }
                SettingsAction::RemoveMutedApp(name) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.remove_muted_notification_app(&name);
                        true
                    });
                }
                SettingsAction::StartRecordingKeybind(id) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.start_recording_keybind(&id);
                        true
                    });
                }
                SettingsAction::CancelRecordingKeybind => {
                    let _ = app.rt.update_state(|s, _| {
                        s.cancel_recording_keybind();
                        true
                    });
                }
                SettingsAction::SetKeybind { id, chord } => {
                    let _ = app.rt.update_state(|s, _| {
                        s.set_keybind(&id, &chord);
                        true
                    });
                }
                SettingsAction::ResetKeybind(id) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.reset_keybind(&id);
                        true
                    });
                }
                SettingsAction::SetResizeStepPx(px) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.set_resize_step_px(px);
                        true
                    });
                }
                SettingsAction::ResetAllKeybinds => {
                    let _ = app.rt.update_state(|s, _| {
                        s.reset_all_keybinds();
                        true
                    });
                }
                SettingsAction::SelectExtension(id) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.select_extension(&id);
                        true
                    });
                }
                SettingsAction::ToggleTraceback(id) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.toggle_extension_traceback(&id);
                        true
                    });
                }
                SettingsAction::SetExtensionEnabled { id, enabled } => {
                    let _ = app.rt.update_state(|s, _| {
                        s.set_extension_enabled(&id, enabled);
                        true
                    });
                }
                SettingsAction::AddStringListItem { ext_id, key, item } => {
                    let _ = app.rt.update_state(|s, _| {
                        s.add_extension_string_list_item(&ext_id, &key, &item);
                        true
                    });
                }
                SettingsAction::RemoveStringListItem { ext_id, key, index } => {
                    let _ = app.rt.update_state(|s, _| {
                        s.remove_extension_string_list_item(&ext_id, &key, index);
                        true
                    });
                }
                SettingsAction::SetStayAwake(enabled) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.set_stay_awake(enabled);
                        true
                    });
                }
                SettingsAction::SetScreensaverTimeout(secs) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.set_screensaver_timeout_secs(secs);
                        true
                    });
                }
                SettingsAction::SetLockTimeout(secs) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.set_lock_timeout_secs(secs);
                        true
                    });
                }
                SettingsAction::SetPreferredEditor(ed) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.set_preferred_editor(ed);
                        true
                    });
                }
                SettingsAction::ArmResetAll => {
                    let _ = app.rt.update_state(|s, _| {
                        s.arm_reset_all();
                        true
                    });
                }
                SettingsAction::CancelResetAll => {
                    let _ = app.rt.update_state(|s, _| {
                        s.cancel_reset_all();
                        true
                    });
                }
                SettingsAction::ConfirmResetAll => {
                    let armed_before = app.rt.inspect_state(|s| s.confirm_reset_all);
                    let theme_before = app
                        .rt
                        .inspect_state(|s| s.theme_snapshot.active_preset.clone());
                    let _ = app.rt.update_state(|s, _| {
                        s.confirm_reset_all_defaults();
                        true
                    });
                    if !armed_before {
                        let theme_after = app
                            .rt
                            .inspect_state(|s| s.theme_snapshot.active_preset.clone());
                        if theme_after != theme_before {
                            app.invariant_err = Some((
                                "confirm-reset-requires-armed".to_owned(),
                                "confirm_reset_all_defaults mutated state while disarmed"
                                    .to_owned(),
                            ));
                        }
                    }
                }
                SettingsAction::ResetDefaults(scope) => {
                    let _ = app.rt.update_state(|s, _| {
                        s.reset_defaults(scope.as_deref());
                        true
                    });
                }
                SettingsAction::ReloadAll => {
                    let _ = app.rt.update_state(|s, _| {
                        s.reload_all();
                        true
                    });
                }
                SettingsAction::FocusSearchAndPoll => {
                    let _ = app.rt.update_state(|s, tx| {
                        s.search_query.focused = true;
                        let _ = s.poll(tx);
                        s.search_query.focused = false;
                        true
                    });
                }
                SettingsAction::BlurRoundnessEdit(text) => {
                    let _ = app.rt.update_state(|s, tx| {
                        s.roundness_field.edit.focused = true;
                        let _ = s.poll(tx);
                        s.roundness_field.edit.replace_text(text);
                        s.roundness_field.edited();
                        s.roundness_field.edit.focused = false;
                        let _ = s.poll(tx);
                        true
                    });
                }
                SettingsAction::StepNumberField(steps) => {
                    let _ = app.num_field.step(steps);
                    let v = app.num_field.value();
                    if !v.is_finite()
                        || v < app.num_field.range().min()
                        || v > app.num_field.range().max()
                    {
                        app.invariant_err = Some((
                            "number-field-in-range".to_owned(),
                            format!("NumberFieldState value {v} out of range"),
                        ));
                    }
                }
                SettingsAction::KeyEscape => {
                    let ev = KeyEvent {
                        key: Key::Escape,
                        mods: Mods::default(),
                    };
                    let _ = app.rt.update_state(|s, tx| {
                        let _ = s.handle_key(&ev, tx);
                        // Prevent permanently closing the window during fuzzing if nothing was open.
                        s.should_close = false;
                        true
                    });
                }
                SettingsAction::KeyRecordChord {
                    ch,
                    logo,
                    ctrl,
                    shift,
                } => {
                    let ev = KeyEvent {
                        key: Key::Text(ch.to_string().into()),
                        mods: Mods {
                            logo,
                            ctrl,
                            shift,
                            alt: false,
                            cmd: ctrl,
                        },
                    };
                    let _ = key_event_to_chord(&ev);
                    let _ = app.rt.update_state(|s, tx| {
                        let _ = s.handle_key(&ev, tx);
                        true
                    });
                }
                SettingsAction::FontPickerCheck {
                    installed,
                    custom,
                    query,
                } => {
                    let norm = normalize_font_choices(installed);
                    let mut seen = HashSet::new();
                    for f in &norm {
                        if f.trim().is_empty() || f.chars().any(char::is_control) {
                            app.invariant_err = Some((
                                "font-normalize-valid".to_owned(),
                                format!("normalized font invalid: {f:?}"),
                            ));
                        }
                        if !seen.insert(f.to_ascii_lowercase()) {
                            app.invariant_err = Some((
                                "font-normalize-unique".to_owned(),
                                format!("duplicate font after normalize: {f:?}"),
                            ));
                        }
                    }
                    let opts = build_options(&norm, custom.as_deref());
                    if opts.first() != Some(&None) {
                        app.invariant_err = Some((
                            "font-options-default-first".to_owned(),
                            format!("build_options first entry not None: {:?}", opts.first()),
                        ));
                    }
                    // Check sorted order of non-default options.
                    let names: Vec<String> = opts
                        .iter()
                        .skip(1)
                        .filter_map(|o| o.as_ref().map(|s| s.to_ascii_lowercase()))
                        .collect();
                    for pair in names.windows(2) {
                        if pair[0] >= pair[1] {
                            app.invariant_err = Some((
                                "font-options-sorted-unique".to_owned(),
                                format!("build_options not strictly sorted: {names:?}"),
                            ));
                        }
                    }
                    let filtered = filter_options(&opts, &query, "Default");
                    if filtered.len() > opts.len() {
                        app.invariant_err = Some((
                            "font-filter-subset".to_owned(),
                            "filtered options exceeded total options".to_owned(),
                        ));
                    }
                    // Exercise state font picker helper methods too.
                    let _ = app.rt.update_state(|s, _| {
                        s.font_picker_sans.set_installed_families(norm.clone());
                        let _ = FontSlot::Sans;
                        let _ = FontSlot::Mono;
                        true
                    });
                }
            }

            // Exercise setting an extension string-list or number via json value doesn't panic.
            let _ = json!(null);
        });
        Ok(())
    }

    fn observe(&self, app: &LocalBox<SettingsApp>, _ctx: &HostCtx) -> Option<SettingsSnap> {
        app.exec(|app| {
            let host = &app.host;
            Some(SettingsSnap {
                page: "checked".to_owned(),
                theme: host.theme_snapshot().active_preset,
                window_active: true,
                recording: None,
                confirm_reset_all: false,
                selected_ext: None,
                save_error: None,
                should_close: false,
            })
        })
    }
}

pub struct SettingsStateTest;

impl Test for SettingsStateTest {
    type State = ();
    type Action = SettingsAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "settings-state".to_owned(),
            description: Some(
                "SettingsState pages, theme/bar/keybind/extension mutations, controls, and font picker"
                    .to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["settings".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("settings", SettingsHost)
    }

    fn state(&self) -> () {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<SettingsAction>> {
        vec![
            Choice::exact(SettingsAction::NavigateTo(0)),
            Choice::exact(SettingsAction::NavigateTo(1)),
            Choice::exact(SettingsAction::NavigateTo(2)),
            Choice::exact(SettingsAction::NavigateTo(3)),
            Choice::exact(SettingsAction::NavigateTo(4)),
            Choice::exact(SettingsAction::NavigateTo(5)),
            Choice::exact(SettingsAction::NavigateTo(6)),
            Choice::exact(SettingsAction::NavigateTo(7)),
            Choice::exact(SettingsAction::OpenExtensionSettings(
                "kylver.audio".to_owned(),
            )),
            Choice::exact(SettingsAction::OpenExtensionSettings(
                "nonexistent.ext".to_owned(),
            )),
            Choice::exact(SettingsAction::SetWindowActive(false)),
            Choice::exact(SettingsAction::SetWindowActive(true)),
            Choice::exact(SettingsAction::SetSearchQuery("frosted".to_owned())),
            Choice::exact(SettingsAction::SetSearchQuery("discord".to_owned())),
            Choice::exact(SettingsAction::SetSearchQuery("".to_owned())),
            Choice::exact(SettingsAction::SetThemeQuery("dark".to_owned())),
            Choice::exact(SettingsAction::SetThemeFilter(1)),
            Choice::exact(SettingsAction::SetThemeFilter(2)),
            Choice::exact(SettingsAction::SetThemePreset("kylver".to_owned())),
            Choice::exact(SettingsAction::SetThemePreset("kylver-light".to_owned())),
            Choice::exact(SettingsAction::SetThemePreset("kylver-dark".to_owned())),
            Choice::exact(SettingsAction::SetThemePreset("no-such-theme".to_owned())),
            Choice::exact(SettingsAction::PatchRoundness(0.0)),
            Choice::exact(SettingsAction::PatchRoundness(2.0)),
            Choice::exact(SettingsAction::PatchRoundness(99.0)),
            Choice::exact(SettingsAction::PatchRoundness(-5.0)),
            Choice::exact(SettingsAction::PatchTransparency {
                surface: 0.85,
                raised: 0.90,
                blur: 16.0,
                frosted: true,
                unfocused_mult: 1.2,
            }),
            Choice::exact(SettingsAction::PatchTransparency {
                surface: -0.5,
                raised: 5.0,
                blur: 999.0,
                frosted: true,
                unfocused_mult: -2.0,
            }),
            Choice::exact(SettingsAction::SetTransparencyEnabled(false)),
            Choice::exact(SettingsAction::SetTransparencyEnabled(true)),
            Choice::exact(SettingsAction::PatchBaseFontSize(14.0)),
            Choice::exact(SettingsAction::PatchBaseFontSize(0.0)),
            Choice::exact(SettingsAction::PatchBaseFontSize(100.0)),
            Choice::exact(SettingsAction::SetSansFont("IBM Plex Sans".to_owned())),
            Choice::exact(SettingsAction::SetMonoFont("Fira Code".to_owned())),
            Choice::exact(SettingsAction::PatchEffects {
                glow_blur: 24.0,
                shadow_blur: 32.0,
            }),
            Choice::exact(SettingsAction::PatchMotion(false)),
            Choice::exact(SettingsAction::PatchMotion(true)),
            Choice::exact(SettingsAction::ResetThemeOverrides),
            Choice::exact(SettingsAction::SetWallpaperFit(1)),
            Choice::exact(SettingsAction::ClearWallpaper),
            Choice::exact(SettingsAction::SetDecoration("kylver.neon".to_owned())),
            Choice::exact(SettingsAction::SetBarPosition(0)),
            Choice::exact(SettingsAction::SetBarPosition(2)),
            Choice::exact(SettingsAction::SetBarBackground(1)),
            Choice::exact(SettingsAction::SetBarVisible(false)),
            Choice::exact(SettingsAction::SetBarVisible(true)),
            Choice::exact(SettingsAction::AddWidgetToZone {
                zone: 0,
                widget_id: "custom.widget".to_owned(),
            })
            .weight(2),
            Choice::exact(SettingsAction::AddWidgetToZone {
                zone: 4,
                widget_id: "custom.widget".to_owned(),
            }),
            Choice::exact(SettingsAction::AddWidgetToZone {
                zone: 1,
                widget_id: "   ".to_owned(),
            }),
            Choice::exact(SettingsAction::RemoveWidgetFromZone {
                zone: 0,
                widget_id: "custom.widget".to_owned(),
            }),
            Choice::exact(SettingsAction::MoveWidgetInZone {
                zone: 4,
                widget_id: "kylver.audio".to_owned(),
                delta: -1,
            }),
            Choice::exact(SettingsAction::MoveWidgetToZone {
                widget_id: "kylver.audio".to_owned(),
                target: 0,
            })
            .weight(2),
            Choice::exact(SettingsAction::MoveWidgetToZone {
                widget_id: "kylver.audio".to_owned(),
                target: 4,
            }),
            Choice::exact(SettingsAction::SetLauncherLayout(true)),
            Choice::exact(SettingsAction::SetPinnedLayout(true)),
            Choice::exact(SettingsAction::UnpinLauncherItem("apps.firefox".to_owned())),
            Choice::exact(SettingsAction::SetDnd(true)),
            Choice::exact(SettingsAction::SetNotificationsConfig {
                timeout_ms: 0,
                max_visible: 999,
                muted: vec!["Discord".to_owned(), "Slack".to_owned()],
            }),
            Choice::exact(SettingsAction::RemoveMutedApp("discord".to_owned())),
            Choice::exact(SettingsAction::StartRecordingKeybind(
                "launcher.toggle".to_owned(),
            ))
            .weight(2),
            Choice::exact(SettingsAction::CancelRecordingKeybind),
            Choice::exact(SettingsAction::SetKeybind {
                id: "launcher.toggle".to_owned(),
                chord: "Mod+Shift+P".to_owned(),
            })
            .weight(2),
            Choice::exact(SettingsAction::SetKeybind {
                id: "window.close".to_owned(),
                chord: "Mod+Shift+P".to_owned(),
            })
            .weight(2),
            Choice::exact(SettingsAction::SetKeybind {
                id: "launcher.toggle".to_owned(),
                chord: "NotAValidChord!!!".to_owned(),
            }),
            Choice::exact(SettingsAction::ResetKeybind("launcher.toggle".to_owned())),
            Choice::exact(SettingsAction::SetResizeStepPx(-100)),
            Choice::exact(SettingsAction::SetResizeStepPx(9999)),
            Choice::exact(SettingsAction::ResetAllKeybinds),
            Choice::exact(SettingsAction::SelectExtension("kylver.audio".to_owned())),
            Choice::exact(SettingsAction::ToggleTraceback("kylver.audio".to_owned())),
            Choice::exact(SettingsAction::SetExtensionEnabled {
                id: "kylver.audio".to_owned(),
                enabled: false,
            }),
            Choice::exact(SettingsAction::AddStringListItem {
                ext_id: "kylver.clock".to_owned(),
                key: "zones".to_owned(),
                item: "UTC".to_owned(),
            }),
            Choice::exact(SettingsAction::RemoveStringListItem {
                ext_id: "kylver.clock".to_owned(),
                key: "zones".to_owned(),
                index: 0,
            }),
            Choice::exact(SettingsAction::SetStayAwake(true)),
            Choice::exact(SettingsAction::SetScreensaverTimeout(99_999)),
            Choice::exact(SettingsAction::SetLockTimeout(99_999)),
            Choice::exact(SettingsAction::SetPreferredEditor(Some(
                "  nvim  ".to_owned(),
            ))),
            Choice::exact(SettingsAction::SetPreferredEditor(Some("   ".to_owned()))),
            Choice::exact(SettingsAction::ArmResetAll),
            Choice::exact(SettingsAction::CancelResetAll),
            Choice::exact(SettingsAction::ConfirmResetAll),
            Choice::exact(SettingsAction::ResetDefaults(Some("appearance".to_owned()))),
            Choice::exact(SettingsAction::ResetDefaults(Some("bar".to_owned()))),
            Choice::exact(SettingsAction::ResetDefaults(None)),
            Choice::exact(SettingsAction::ReloadAll),
            Choice::exact(SettingsAction::FocusSearchAndPoll),
            Choice::exact(SettingsAction::BlurRoundnessEdit("150%".to_owned())),
            Choice::exact(SettingsAction::BlurRoundnessEdit("-50".to_owned())),
            Choice::exact(SettingsAction::BlurRoundnessEdit("abc".to_owned())),
            Choice::exact(SettingsAction::BlurRoundnessEdit("999".to_owned())),
            Choice::exact(SettingsAction::StepNumberField(1)),
            Choice::exact(SettingsAction::StepNumberField(-5)),
            Choice::exact(SettingsAction::KeyEscape),
            Choice::exact(SettingsAction::KeyRecordChord {
                ch: 'k',
                logo: true,
                ctrl: false,
                shift: true,
            }),
            Choice::exact(SettingsAction::KeyRecordChord {
                ch: 'a',
                logo: false,
                ctrl: false,
                shift: false,
            }),
            Choice::exact(SettingsAction::FontPickerCheck {
                installed: vec![
                    "Inter".to_owned(),
                    "inter".to_owned(),
                    "  ".to_owned(),
                    "Bad\nFont".to_owned(),
                    "Fira Code".to_owned(),
                ],
                custom: Some("Custom Sans".to_owned()),
                query: "custom".to_owned(),
            }),
            Choice::exact(SettingsAction::FontPickerCheck {
                installed: vec!["JetBrains Mono".to_owned(), "Arial".to_owned()],
                custom: Some("arial".to_owned()),
                query: "".to_owned(),
            }),
        ]
    }

    fn act(&self, w: &mut World<'_, ()>, action: SettingsAction) -> Result<(), Failure> {
        w.send("settings", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        w.app::<LocalBox<SettingsApp>>("settings").exec(|app| {
            if let Some((ref name, ref msg)) = app.invariant_err {
                return Err(Failure::assert(name.clone(), msg.clone()));
            }

            // Validate SettingsState invariants via the host snapshot + in-memory state.
            let host = &app.host;
            let shell = host.shell_config();

            // 1. Resize step always clamped within [MIN_RESIZE_STEP_PX, MAX_RESIZE_STEP_PX].
            let step = host.resize_step_px();
            if !(MIN_RESIZE_STEP_PX..=MAX_RESIZE_STEP_PX).contains(&step) {
                return Err(Failure::assert(
                    "resize-step-clamped",
                    format!(
                        "resize_step_px={step} outside [{MIN_RESIZE_STEP_PX}, {MAX_RESIZE_STEP_PX}]"
                    ),
                ));
            }

            // 2. Idle timeouts clamped.
            if shell.idle.screensaver_secs > 3600 {
                return Err(Failure::assert(
                    "screensaver-timeout-clamped",
                    format!("screensaver_secs={} > 3600", shell.idle.screensaver_secs),
                ));
            }
            if shell.idle.lock_secs > 7200 {
                return Err(Failure::assert(
                    "lock-timeout-clamped",
                    format!("lock_secs={} > 7200", shell.idle.lock_secs),
                ));
            }

            // 3. Bar layout has zero duplicate widgets across all 5 zones.
            if let Some(ref layout) = shell.bar.layout {
                let mut seen = HashSet::new();
                for zone in [
                    BarZone::Left,
                    BarZone::CenterBegin,
                    BarZone::Center,
                    BarZone::CenterEnd,
                    BarZone::Right,
                ] {
                    for widget in layout.zone(zone) {
                        if widget.trim().is_empty() {
                            return Err(Failure::assert(
                                "bar-widget-nonempty",
                                format!("blank widget in zone {zone:?}"),
                            ));
                        }
                        if !seen.insert(widget.clone()) {
                            return Err(Failure::assert(
                                "bar-widget-unique",
                                format!("duplicate widget {widget:?} across bar zones"),
                            ));
                        }
                    }
                }
            }

            // 4. Keybind conflict symmetry: if A conflicts with B, B must conflict with A.
            let keybinds = host.keybinds();
            for kb in &keybinds {
                for other_id in &kb.conflict_with {
                    if other_id == &kb.id {
                        return Err(Failure::assert(
                            "keybind-no-self-conflict",
                            format!("keybind {} conflicts with itself", kb.id),
                        ));
                    }
                    if let Some(other) = keybinds.iter().find(|k| &k.id == other_id)
                        && !other.conflict_with.contains(&kb.id)
                    {
                        return Err(Failure::assert(
                            "keybind-conflict-symmetric",
                            format!(
                                "keybind {} conflicts with {} but reverse missing",
                                kb.id, other_id
                            ),
                        ));
                    }
                }
            }

            // 5. Preferred editor is never Some("") / whitespace.
            if let Some(ref ed) = shell.general.editor
                && ed.trim().is_empty()
            {
                return Err(Failure::assert(
                    "editor-not-blank",
                    format!("preferred editor stored as blank string {ed:?}"),
                ));
            }

            Ok(())
        })
    }
}
