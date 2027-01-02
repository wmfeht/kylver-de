// SPDX-License-Identifier: MIT

mod battery;
mod editor;
mod icons;
mod idle;
mod thumbnails;

use kylver_services::icon_lookup::XdgIconCache;
use kylver_services::idle::{IdleMonitorConfig, IdleStateMachine, ScreenSaverInhibitRegistry};
use kylver_services::power::BatteryUsageHistory;
use kylver_services::thumbnails::ThumbnailManager;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, atomic::AtomicUsize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MiscAction {
    // editor.rs
    EditorResolveCheck {
        configured: Option<String>,
        visual: Option<String>,
        editor: Option<String>,
        has_terminal: bool,
        target: String,
    },
    EditorPrepareBundled {
        entry_file: String,
        precreate_user_file: bool,
        user_inside_bundled: bool,
        user_is_symlink: bool,
    },

    // icon_lookup.rs
    IconResolve {
        name: String,
        theme_path: Option<String>,
    },
    IconInvalidate,
    IconSymbolicCheck(String),

    // thumbnails.rs
    ThumbParseDims(Vec<u8>),
    ThumbPrefetch {
        which: u8,
        max_px: u32,
    },

    // idle.rs
    IdleSetConfig {
        enabled: bool,
        screensaver_secs: u64,
        lock_secs: u64,
    },
    IdleSetStayAwake(bool),
    IdleSetActiveInhibitors(u32),
    IdleInhibitApp {
        owner: String,
        app: String,
        reason: String,
    },
    IdleUninhibitLast {
        owner: String,
    },
    IdleRemoveOwner(String),
    IdleClearInhibitors,
    IdleSetLocked(bool),
    IdleNotify {
        screensaver: bool,
        idled: bool,
    },

    // power.rs
    BatteryRecordSample {
        timestamp_secs: u64,
        percentage: FloatInput,
        charging: bool,
        now_secs: u64,
    },
    BatteryPrune(u64),
    BatterySaveReloadCheck,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum FloatInput {
    Finite(f64),
    Nan,
    Inf,
}

impl FloatInput {
    fn as_f64(self) -> f64 {
        match self {
            Self::Finite(v) => v,
            Self::Nan => f64::NAN,
            Self::Inf => f64::INFINITY,
        }
    }
}

pub struct MiscApp {
    pub _tmp: TempDir,
    pub bundled_dir: PathBuf,
    pub user_plugin_dir: PathBuf,
    pub icon_cache: XdgIconCache,
    pub icon_cap: usize,
    pub thumb_mgr: ThumbnailManager,
    pub _thumb_gen_calls: Arc<AtomicUsize>,
    pub thumb_src_ok: PathBuf,
    pub thumb_src_fail: PathBuf,
    pub idle_sm: IdleStateMachine,
    pub inhibit_reg: ScreenSaverInhibitRegistry,
    pub cookies: Vec<(String, u32)>,
    pub battery: BatteryUsageHistory,
    pub battery_path: PathBuf,
    pub battery_now: u64,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MiscSnap {
    pub icon_cache_len: usize,
    pub idle_locked: bool,
    pub idle_screensaver: bool,
    pub idle_inhibited: bool,
    pub inhibitor_count: usize,
    pub battery_samples: usize,
}

pub struct MiscHost;

impl Host for MiscHost {
    type App = MiscApp;
    type Action = MiscAction;
    type Reply = ();
    type Snap = MiscSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<MiscApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;

        let (bundled_dir, user_plugin_dir) = editor::plugin_dirs(&tmp)?;
        let (icon_cache, icon_cap) = icons::cache(&tmp)?;
        let thumbnails::Sources {
            manager: thumb_mgr,
            calls: thumb_gen_calls,
            ok: thumb_src_ok,
            fail: thumb_src_fail,
        } = thumbnails::sources(&tmp)?;
        let battery_path = tmp.path().join("battery/usage.json");
        let idle_sm = IdleStateMachine::with_stay_awake_path(
            IdleMonitorConfig::default(),
            tmp.path().join("stay-awake"),
        );

        Ok(MiscApp {
            _tmp: tmp,
            bundled_dir,
            user_plugin_dir,
            icon_cache,
            icon_cap,
            thumb_mgr,
            _thumb_gen_calls: thumb_gen_calls,
            thumb_src_ok,
            thumb_src_fail,
            idle_sm,
            inhibit_reg: ScreenSaverInhibitRegistry::new(u32::MAX - 2), // test cookie wraparound!
            cookies: Vec::new(),
            battery: BatteryUsageHistory::default(),
            battery_path,
            battery_now: 1_750_000_000,
            err: None,
        })
    }

    fn act(&self, app: &mut MiscApp, action: MiscAction, _ctx: &HostCtx) -> Result<(), Failure> {
        app.err = None;
        match action {
            MiscAction::EditorResolveCheck {
                configured,
                visual,
                editor,
                has_terminal,
                target,
            } => editor::Environment {
                visual,
                editor,
                has_terminal,
            }
            .resolve(app, configured, &target),
            MiscAction::EditorPrepareBundled {
                entry_file,
                precreate_user_file,
                user_inside_bundled,
                user_is_symlink,
            } => editor::UserPlugin {
                precreate_user_file,
                user_inside_bundled,
                user_is_symlink,
            }
            .prepare(app, entry_file),
            MiscAction::IconResolve { name, theme_path } => {
                icons::resolve(app, &name, theme_path.as_deref())
            }
            MiscAction::IconInvalidate => icons::invalidate(app),
            MiscAction::IconSymbolicCheck(name) => icons::symbolic(app, &name),
            MiscAction::ThumbParseDims(bytes) => thumbnails::parse(app, &bytes),
            MiscAction::ThumbPrefetch { which, max_px } => thumbnails::prefetch(app, which, max_px),
            MiscAction::IdleSetConfig {
                enabled,
                screensaver_secs,
                lock_secs,
            } => idle::configure(app, enabled, screensaver_secs, lock_secs),
            MiscAction::IdleSetStayAwake(flag) => idle::stay_awake(app, flag),
            MiscAction::IdleSetActiveInhibitors(count) => idle::active_inhibitors(app, count),
            MiscAction::IdleInhibitApp {
                owner,
                app: app_name,
                reason,
            } => idle::inhibit(app, owner, &app_name, &reason),
            MiscAction::IdleUninhibitLast { owner } => idle::uninhibit(app, &owner),
            MiscAction::IdleRemoveOwner(owner) => idle::remove_owner(app, &owner),
            MiscAction::IdleClearInhibitors => idle::clear(app),
            MiscAction::IdleSetLocked(locked) => {
                let _ = app.idle_sm.set_locked(locked);
            }
            MiscAction::IdleNotify { screensaver, idled } => idle::notify(app, screensaver, idled),
            MiscAction::BatteryRecordSample {
                timestamp_secs,
                percentage,
                charging,
                now_secs,
            } => {
                app.battery_now = now_secs;
                let sample = battery::sample(timestamp_secs, percentage, charging);
                app.battery.record_sample(sample, now_secs);
            }
            MiscAction::BatteryPrune(now_secs) => battery::prune(app, now_secs),
            MiscAction::BatterySaveReloadCheck => battery::save_reload(app),
        }
        Ok(())
    }

    fn observe(&self, app: &MiscApp, _ctx: &HostCtx) -> Option<MiscSnap> {
        let st = app.idle_sm.status();
        Some(MiscSnap {
            icon_cache_len: app.icon_cache.len(),
            idle_locked: app.idle_sm.is_locked(),
            idle_screensaver: st.screensaver_started,
            idle_inhibited: app.idle_sm.is_inhibited(),
            inhibitor_count: app.inhibit_reg.len(),
            battery_samples: app.battery.samples.len(),
        })
    }
}

pub struct ServicesStatefulMiscTest;

impl Test for ServicesStatefulMiscTest {
    type State = ();
    type Action = MiscAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "services-stateful-misc".to_owned(),
            description: Some(
                "Editor resolution/copy-on-edit, XdgIconCache, ThumbnailManager/header parsing, IdleStateMachine/inhibitors, and BatteryUsageHistory".to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["misc".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("misc", MiscHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<MiscAction>> {
        let mut out = Vec::new();
        editor::choices(&mut out);
        icons::choices(&mut out);
        thumbnails::choices(&mut out);
        idle::choices(&mut out);
        battery::choices(&mut out);
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: MiscAction) -> Result<(), Failure> {
        w.send("misc", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<MiscApp>("misc");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }

        idle::check(app)?;
        battery::check(app)
    }
}
