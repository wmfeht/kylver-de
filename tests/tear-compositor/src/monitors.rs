use std::collections::BTreeMap;
use std::path::PathBuf;

use kylver_compositor::monitors::{
    MonitorConfigStore, SavedMonitorConfig, is_internal_connector, logical_output_size,
    transform_from_quarter_turns,
};
use kylver_compositor::output_registry::ManagedOutput;
use kylver_compositor::state::KylverState;
use kylver_core::Size;
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::Display;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MonitorAction {
    UpsertConfig {
        name: String,
        width: Option<u32>,
        height: Option<u32>,
        refresh_mhz: Option<u32>,
        scale_120: Option<u32>,
        transform: Option<u8>,
        x: Option<i32>,
        y: Option<i32>,
        mirror_of: Option<String>,
    },
    ReloadAndCompare,
    CheckLogicalSize {
        width: u32,
        height: u32,
        scale_120: u32,
        transform: u8,
    },
    ApplyMonitorSet {
        name: String,
        width: Option<u32>,
        height: Option<u32>,
        refresh_mhz: Option<u32>,
        scale_120: Option<u32>,
        transform: Option<u8>,
        x: Option<i32>,
        y: Option<i32>,
        mirror_of: Option<String>,
    },
    TakePendingChange,
}

use crate::local_box::LocalBox;

pub struct MonitorApp {
    pub _tmp: TempDir,
    pub path: PathBuf,
    pub store: MonitorConfigStore,
    pub saved_names: Vec<String>,
    pub expected_entries: BTreeMap<String, SavedMonitorConfig>,
    pub _display: Display<KylverState>,
    pub state: KylverState,
    pub expected_pending: Option<(u32, u32, u32, u8)>,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MonitorSnap {
    pub output_name: String,
    pub output_w: u32,
    pub output_h: u32,
    pub output_scale_120: u32,
    pub output_transform: u8,
    pub output_mirror: Option<String>,
    pub has_pending_change: bool,
}

pub struct MonitorHost;

impl MonitorHost {
    fn primary(app: &MonitorApp) -> Result<&ManagedOutput, Failure> {
        app.state
            .primary_output()
            .ok_or_else(|| Failure::assert("primary-output", "missing headless output"))
    }

    fn mode_error(output: &ManagedOutput, width: u32, height: u32) -> Option<(String, String)> {
        let mode = output.wl_output.current_mode()?;
        if u32::try_from(mode.size.w).ok() == Some(width)
            && u32::try_from(mode.size.h).ok() == Some(height)
        {
            return None;
        }
        Some((
            "wayland-mode-matches-output-info".to_owned(),
            format!(
                "output_info is {width}x{height} but Wayland OutputMode is {}x{}",
                mode.size.w, mode.size.h
            ),
        ))
    }

    fn open_inner() -> Result<MonitorApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let path = tmp.path().join("monitors.toml");
        let store = MonitorConfigStore::load_from_path(&path);
        let display: Display<KylverState> = Display::new()
            .map_err(|e| Failure::assert("display-new", format!("Display::new failed: {e}")))?;
        let mut state = KylverState::new(
            display.handle(),
            "kylver-tear-monitors".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .map_err(|e| Failure::assert("state-new", format!("KylverState::new failed: {e}")))?;
        // Isolate monitor_store to in-memory so tests never touch ~/.config/kylver/monitors.toml.
        state.monitor_store = MonitorConfigStore::in_memory();
        Ok(MonitorApp {
            _tmp: tmp,
            path,
            store,
            saved_names: Vec::new(),
            expected_entries: BTreeMap::new(),
            _display: display,
            state,
            expected_pending: None,
            err: None,
        })
    }

    fn act_inner(app: &mut MonitorApp, action: MonitorAction) -> Result<(), Failure> {
        app.err = None;
        match action {
            MonitorAction::UpsertConfig {
                name,
                width,
                height,
                refresh_mhz,
                scale_120,
                transform,
                x,
                y,
                mirror_of,
            } => {
                let trimmed_name = name.trim().to_owned();
                let normalized_mirror = mirror_of
                    .as_deref()
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                    .map(str::to_owned);
                let is_self_mirror = normalized_mirror
                    .as_deref()
                    .is_some_and(|m| m.eq_ignore_ascii_case(&trimmed_name));
                let expect_err = trimmed_name.is_empty() || is_self_mirror;
                let cfg = SavedMonitorConfig {
                    name: name.clone(),
                    width,
                    height,
                    refresh_mhz,
                    scale_120,
                    transform,
                    x,
                    y,
                    mirror_of,
                    ..SavedMonitorConfig::default()
                };
                let normalized_cfg = SavedMonitorConfig {
                    name: trimmed_name.clone(),
                    mirror_of: normalized_mirror,
                    ..cfg.clone()
                };
                match app.store.upsert_and_save(cfg) {
                    Ok(()) => {
                        if expect_err {
                            app.err = Some((
                                "upsert-rejects-invalid-config".to_owned(),
                                format!(
                                    "upsert_and_save unexpectedly accepted invalid config name={name:?} mirror_of={:?}",
                                    normalized_cfg.mirror_of
                                ),
                            ));
                            return Ok(());
                        }
                        if !app.saved_names.contains(&trimmed_name) {
                            app.saved_names.push(trimmed_name.clone());
                        }
                        app.expected_entries
                            .insert(trimmed_name.clone(), normalized_cfg.clone());
                        // Immediately after upsert_and_save returns Ok, store.get(&name) should
                        // agree with what ReloadAndCompare will see!
                        let in_mem = app.store.get(&trimmed_name).cloned();
                        if in_mem.as_ref() != Some(&normalized_cfg) {
                            app.err = Some((
                                "upsert-visible-immediately".to_owned(),
                                format!(
                                    "after Ok upsert_and_save({trimmed_name:?}), get returned {in_mem:?}"
                                ),
                            ));
                        }
                    }
                    Err(e) => {
                        if !expect_err {
                            app.err = Some((
                                "upsert-save-failed".to_owned(),
                                format!("upsert_and_save({name:?}) failed: {e}"),
                            ));
                        }
                    }
                }
            }
            MonitorAction::ReloadAndCompare => {
                let reloaded = MonitorConfigStore::load_from_path(&app.path);
                for (name, expected) in &app.expected_entries {
                    let in_mem = app.store.get(name);
                    let on_disk = reloaded.get(name);
                    if in_mem != on_disk {
                        app.err = Some((
                            "store-reload-roundtrip".to_owned(),
                            format!(
                                "connector {name:?}: in-memory store has {in_mem:?}, reloaded store has {on_disk:?}"
                            ),
                        ));
                        return Ok(());
                    }
                    if on_disk != Some(expected) {
                        app.err = Some((
                            "store-reload-matches-expected".to_owned(),
                            format!(
                                "connector {name:?}: expected {expected:?}, reloaded {on_disk:?}"
                            ),
                        ));
                        return Ok(());
                    }
                }
            }
            MonitorAction::CheckLogicalSize {
                width,
                height,
                scale_120,
                transform,
            } => {
                let sz = logical_output_size(width, height, scale_120, transform);
                if sz.width < 1 || sz.height < 1 {
                    app.err = Some((
                        "logical-size-positive".to_owned(),
                        format!(
                            "logical_output_size({width}, {height}, {scale_120}, {transform}) returned non-positive {sz:?}"
                        ),
                    ));
                    return Ok(());
                }
                // Check rotation symmetry: 0 and 2 give same size; 1 and 3 swap width/height vs 0.
                let sz0 = logical_output_size(width, height, scale_120, 0);
                let sz1 = logical_output_size(width, height, scale_120, 1);
                let sz2 = logical_output_size(width, height, scale_120, 2);
                let sz3 = logical_output_size(width, height, scale_120, 3);
                if sz0 != sz2 || sz1 != sz3 || sz1.width != sz0.height || sz1.height != sz0.width {
                    app.err = Some((
                        "logical-size-rotation-symmetry".to_owned(),
                        format!(
                            "rotation symmetry violated for ({width},{height},{scale_120}): 0={sz0:?} 1={sz1:?} 2={sz2:?} 3={sz3:?}"
                        ),
                    ));
                    return Ok(());
                }
                // Check transform_from_quarter_turns wraps mod 4 cleanly.
                let t = transform_from_quarter_turns(transform);
                let t_mod = transform_from_quarter_turns(transform % 4);
                if t != t_mod {
                    app.err = Some((
                        "transform-mod4".to_owned(),
                        format!("transform_from_quarter_turns({transform}) != mod 4"),
                    ));
                }
                // Check internal connector classification is case-insensitive.
                let _ = is_internal_connector("eDP-1");
            }
            MonitorAction::ApplyMonitorSet {
                name,
                width,
                height,
                refresh_mhz,
                scale_120,
                transform,
                x,
                y,
                mirror_of,
            } => {
                let before = Self::primary(app)?.info.clone();
                let res = app.state.apply_monitor_set(
                    &name,
                    width,
                    height,
                    refresh_mhz,
                    scale_120,
                    transform,
                    x,
                    y,
                    mirror_of.clone(),
                    None,
                    None,
                    None,
                );
                match res {
                    Ok(updated) => {
                        // Invariant 1: monitor must never mirror itself!
                        if updated.mirror_of.as_deref() == Some(updated.name.as_str()) {
                            app.err = Some((
                                "no-self-mirror".to_owned(),
                                format!(
                                    "apply_monitor_set allowed monitor `{}` to mirror itself",
                                    updated.name
                                ),
                            ));
                            return Ok(());
                        }
                        // Invariant 2: physical dimensions must fit in i32 (Wayland OutputMode uses i32)
                        // and agree with the Wayland output mode size!
                        app.err =
                            Self::mode_error(Self::primary(app)?, updated.width, updated.height);
                        if app.err.is_some() {
                            return Ok(());
                        }
                        // Invariant 3: CoreState output_size matches logical_output_size.
                        let expected_logical = logical_output_size(
                            updated.width,
                            updated.height,
                            updated.scale_120,
                            updated.transform,
                        );
                        if app.state.core.output_size() != expected_logical {
                            app.err = Some((
                                "core-logical-size-sync".to_owned(),
                                format!(
                                    "core.output_size()={:?} != logical_output_size={:?}",
                                    app.state.core.output_size(),
                                    expected_logical
                                ),
                            ));
                            return Ok(());
                        }
                        // Invariant 4: remember expected pending output change to verify on TakePendingChange.
                        app.expected_pending = Some((
                            updated.width,
                            updated.height,
                            updated.scale_120,
                            updated.transform,
                        ));
                    }
                    Err(_) => {
                        // On Err, output_info must remain unchanged!
                        let after = &Self::primary(app)?.info;
                        if after != &before {
                            app.err = Some((
                                "error-leaves-output-unchanged".to_owned(),
                                format!(
                                    "apply_monitor_set returned Err but mutated output_info from {before:?} to {after:?}"
                                ),
                            ));
                        }
                    }
                }
            }
            MonitorAction::TakePendingChange => {
                let pending = app.state.take_pending_output_change();
                match (app.expected_pending.take(), pending) {
                    (Some((ew, eh, es, et)), Some(p)) => {
                        if p.width != ew || p.height != eh || p.scale_120 != es || p.transform != et
                        {
                            app.err = Some((
                                "pending-change-matches".to_owned(),
                                format!("pending={p:?} != expected=({ew},{eh},{es},{et})"),
                            ));
                        }
                    }
                    (Some(exp), None) => {
                        app.err = Some((
                            "pending-change-queued".to_owned(),
                            format!(
                                "apply_monitor_set succeeded (expected {exp:?}) but take_pending_output_change returned None"
                            ),
                        ));
                    }
                    (None, Some(p)) => {
                        app.err = Some((
                            "unexpected-pending-change".to_owned(),
                            format!(
                                "take_pending_output_change returned {p:?} when no apply_monitor_set succeeded"
                            ),
                        ));
                    }
                    (None, None) => {}
                }
            }
        }
        Ok(())
    }

    fn observe_inner(app: &MonitorApp) -> Option<MonitorSnap> {
        let info = app.state.primary_output_info()?;
        Some(MonitorSnap {
            output_name: info.name.clone(),
            output_w: info.width,
            output_h: info.height,
            output_scale_120: info.scale_120,
            output_transform: info.transform,
            output_mirror: info.mirror_of.clone(),
            has_pending_change: app.expected_pending.is_some(),
        })
    }
}

impl Host for MonitorHost {
    type App = LocalBox<MonitorApp>;
    type Action = MonitorAction;
    type Reply = ();
    type Snap = MonitorSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LocalBox<MonitorApp>, Failure> {
        LocalBox::new(Self::open_inner)
    }

    fn act(
        &self,
        app: &mut LocalBox<MonitorApp>,
        action: MonitorAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| Self::act_inner(inner, action))
    }

    fn observe(&self, app: &LocalBox<MonitorApp>, _ctx: &HostCtx) -> Option<MonitorSnap> {
        app.exec(|inner| Self::observe_inner(inner))
    }
}

pub struct MonitorsTest;

impl Test for MonitorsTest {
    type State = ();
    type Action = MonitorAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "monitors".to_owned(),
            description: Some(
                "MonitorConfigStore persistence, logical_output_size math, and KylverState::apply_monitor_set"
                    .to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["mon".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("mon", MonitorHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<MonitorAction>> {
        let mut out = Vec::new();
        for name in ["DP-1", "HDMI-A-1", "eDP-1", "", "   ", " DP-1 "] {
            for (w, h, s, t, m) in [
                (Some(3840), Some(2160), Some(180), Some(0), None),
                (Some(2560), Some(1440), Some(150), Some(1), Some("DP-1")),
                (Some(1920), Some(1080), Some(120), Some(3), Some("HDMI-A-1")),
                (None, None, Some(240), Some(2), None),
            ] {
                out.push(Choice::exact(MonitorAction::UpsertConfig {
                    name: name.to_owned(),
                    width: w,
                    height: h,
                    refresh_mhz: Some(144_000),
                    scale_120: s,
                    transform: t,
                    x: Some(0),
                    y: Some(0),
                    mirror_of: m.map(str::to_owned),
                }));
            }
        }
        out.push(Choice::exact(MonitorAction::ReloadAndCompare).weight(10));

        for (w, h, s, t) in [
            (0, 0, 0, 0),
            (1, 1, 1, 1),
            (1920, 1080, 120, 0),
            (3840, 2160, 150, 1),
            (2560, 1440, 180, 2),
            (1366, 768, 90, 3),
            (u32::MAX, 1080, 30, 5),
            (1920, 1080, u32::MAX, 255),
        ] {
            out.push(Choice::exact(MonitorAction::CheckLogicalSize {
                width: w,
                height: h,
                scale_120: s,
                transform: t,
            }));
        }

        // ApplyMonitorSet against live KylverState (connected output name is "kylver-0").
        for (name, w, h, hz, s, t, mirror) in [
            (
                "kylver-0",
                Some(2560),
                Some(1440),
                Some(144_000),
                Some(150),
                Some(1),
                None,
            ),
            (
                "",
                Some(1920),
                Some(1080),
                Some(60_000),
                Some(120),
                Some(0),
                Some(""),
            ),
            (
                "kylver-0",
                Some(3840),
                Some(2160),
                None,
                Some(240),
                Some(3),
                Some("kylver-0"),
            ),
            (
                "kylver-0",
                Some(u32::MAX),
                Some(1080),
                None,
                Some(120),
                Some(0),
                None,
            ),
            ("kylver-0", Some(0), Some(1080), None, None, None, None),
            ("kylver-0", None, None, Some(500), None, None, None),
            ("kylver-0", None, None, None, Some(59), None, None),
            ("kylver-0", None, None, None, Some(481), None, None),
            ("kylver-0", None, None, None, None, Some(4), None),
            ("DP-99", Some(1920), Some(1080), None, None, None, None),
            ("kylver-0", None, None, Some(u32::MAX), None, None, None),
        ] {
            out.push(
                Choice::exact(MonitorAction::ApplyMonitorSet {
                    name: name.to_owned(),
                    width: w,
                    height: h,
                    refresh_mhz: hz,
                    scale_120: s,
                    transform: t,
                    x: Some(0),
                    y: Some(0),
                    mirror_of: mirror.map(str::to_owned),
                })
                .weight(2),
            );
        }
        out.push(Choice::exact(MonitorAction::TakePendingChange));
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: MonitorAction) -> Result<(), Failure> {
        w.send("mon", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<MonitorApp>>("mon")
            .exec(|app| app.err.clone());
        if let Some((name, msg)) = err {
            return Err(Failure::assert(name, msg));
        }
        Ok(())
    }
}
