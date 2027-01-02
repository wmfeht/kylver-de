// SPDX-License-Identifier: MIT

mod autostart_misc;
mod choices;
mod monitor;
mod sync;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use kylver_services::monitor::{BrightnessWriteQueue, DdcWriteDebouncer, InMemoryDdcTransport};
use kylver_services::sync::SyncLedger;
use kylver_tokens::XdgEnv;
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum EshAction {
    SyncPatchIni {
        existing: Option<String>,
        theme: String,
        font_size: i64,
    },
    SyncPatchJson {
        existing: Option<String>,
        accent: String,
        drop_legacy: bool,
    },
    SyncPatchToml {
        existing: Option<String>,
        theme: String,
        append_item: String,
    },
    SyncManagedBlock {
        existing: String,
        marker: String,
        comment: String,
        content: String,
        top: bool,
    },
    SyncMalformedBlock(u8),
    SyncLedgerRoundtrip {
        target_id: String,
        pending_global: bool,
    },
    SyncBackupAndSandbox {
        target_id: String,
        symlink_escape: bool,
        forbidden_target: bool,
    },
    MonParseDdc {
        variant: u8,
    },
    MonInMemoryDdc {
        bus: u32,
        percent: u32,
        force_err: bool,
    },
    MonDebouncerStep {
        output: String,
        percent: u32,
        advance_ms: u64,
        take_pending: bool,
    },
    MonWriteQueueStep {
        op: u8,
        percent: u32,
        advance_ms: u64,
    },
    MonSysfsBacklight {
        is_kbd: bool,
        set_pct: Option<u32>,
        delta: i32,
    },
    AutostartOp {
        op: u8,
        id: String,
        name: String,
        exec: String,
        enabled: bool,
    },
    FileChooserAndTray {
        uri: String,
        code: u32,
        sni_key: String,
    },
    ColorProfileOp {
        corrupt: bool,
        symlink_escape: bool,
        hdr: bool,
    },
}

pub struct EshApp {
    pub _tmp: TempDir,
    pub xdg: XdgEnv,
    pub backups_dir: PathBuf,
    pub ledger_path: PathBuf,
    pub ledger: SyncLedger,
    pub backlight_root: PathBuf,
    pub leds_root: PathBuf,
    pub user_autostart: PathBuf,
    pub sys_autostart: PathBuf,
    pub profiles_dir: PathBuf,
    pub ddc: InMemoryDdcTransport,
    pub debouncer: DdcWriteDebouncer,
    pub write_queue: BrightnessWriteQueue,
    pub clock: Instant,
    pub rt: tokio::runtime::Runtime,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct EshSnap {
    pub ledger_targets: usize,
    pub queue_in_flight: Option<u32>,
    pub queue_pending: Option<u32>,
    pub ddc_set_calls: usize,
}

pub struct EshHost;

impl Host for EshHost {
    type App = EshApp;
    type Action = EshAction;
    type Reply = ();
    type Snap = EshSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<EshApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let home = tmp.path().join("home");
        let xdg = XdgEnv {
            home: Some(home.clone()),
            xdg_config_home: Some(home.join(".config")),
            xdg_data_home: Some(home.join(".local/share")),
            xdg_cache_home: Some(home.join(".cache")),
            xdg_state_home: Some(home.join(".local/state")),
            ..XdgEnv::default()
        };
        let backups_dir = tmp.path().join("sync-backups");
        let ledger_path = tmp.path().join("sync-state.json");
        let backlight_root = tmp.path().join("sys/class/backlight");
        let leds_root = tmp.path().join("sys/class/leds");
        let user_autostart = tmp.path().join("autostart/user");
        let sys_autostart = tmp.path().join("autostart/sys");
        let profiles_dir = tmp.path().join("profiles");

        sync::seed_sandbox(&home, &xdg, &backups_dir)?;
        monitor::seed_sysfs(&backlight_root, &leds_root)?;
        autostart_misc::seed_autostart(&user_autostart, &sys_autostart)?;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .map_err(|e| Failure::assert("tokio-rt", format!("{e}")))?;

        Ok(EshApp {
            _tmp: tmp,
            xdg,
            backups_dir,
            ledger_path,
            ledger: SyncLedger::default(),
            backlight_root,
            leds_root,
            user_autostart,
            sys_autostart,
            profiles_dir,
            ddc: InMemoryDdcTransport::new().with_bus(3, 50).with_bus(5, 80),
            debouncer: DdcWriteDebouncer::new(Duration::from_millis(50)),
            write_queue: BrightnessWriteQueue::with_min_percent(Duration::from_millis(30), 1),
            clock: Instant::now(),
            rt,
            err: None,
        })
    }

    fn act(&self, app: &mut EshApp, action: EshAction, _ctx: &HostCtx) -> Result<(), Failure> {
        app.err = None;
        dispatch_sync_or_other(app, action);
        Ok(())
    }

    fn observe(&self, app: &EshApp, _ctx: &HostCtx) -> Option<EshSnap> {
        Some(EshSnap {
            ledger_targets: app.ledger.targets.len(),
            queue_in_flight: app.write_queue.in_flight(),
            queue_pending: app.write_queue.pending(),
            ddc_set_calls: app.ddc.set_calls().len(),
        })
    }
}

fn dispatch_sync_or_other(app: &mut EshApp, action: EshAction) {
    match action {
        EshAction::SyncPatchIni {
            existing,
            theme,
            font_size,
        } => sync::check_ini(app, existing.as_deref(), &theme, font_size),
        EshAction::SyncPatchJson {
            existing,
            accent,
            drop_legacy,
        } => sync::check_json(app, existing.as_deref(), &accent, drop_legacy),
        EshAction::SyncPatchToml {
            existing,
            theme,
            append_item,
        } => sync::check_toml(app, existing.as_deref(), &theme, &append_item),
        EshAction::SyncManagedBlock {
            existing,
            marker,
            comment,
            content,
            top,
        } => sync::check_managed_block(
            app,
            &sync::ManagedBlockSpec {
                existing,
                marker,
                comment,
                content,
                top,
            },
        ),
        EshAction::SyncMalformedBlock(which) => sync::check_malformed_block(app, which),
        EshAction::SyncLedgerRoundtrip {
            target_id,
            pending_global,
        } => sync::check_ledger(app, target_id, pending_global),
        EshAction::SyncBackupAndSandbox {
            target_id,
            symlink_escape,
            forbidden_target,
        } => sync::check_backup_and_sandbox(
            app,
            &sync::SandboxSpec {
                target_id,
                symlink_escape,
                forbidden_target,
            },
        ),
        other => dispatch_hw_or_misc(app, other),
    }
}

fn dispatch_hw_or_misc(app: &mut EshApp, action: EshAction) {
    match action {
        EshAction::MonParseDdc { variant } => monitor::check_ddc_parsers(app, variant),
        EshAction::MonInMemoryDdc {
            bus,
            percent,
            force_err,
        } => monitor::check_in_memory_ddc(
            app,
            monitor::DdcOpSpec {
                bus,
                percent,
                force_err,
            },
        ),
        EshAction::MonDebouncerStep {
            output,
            percent,
            advance_ms,
            take_pending,
        } => monitor::step_debouncer(
            app,
            &monitor::DebouncerSpec {
                output,
                percent,
                advance_ms,
                take_pending,
            },
        ),
        EshAction::MonWriteQueueStep {
            op,
            percent,
            advance_ms,
        } => monitor::step_write_queue(
            app,
            monitor::WriteQueueSpec {
                op,
                percent,
                advance_ms,
            },
        ),
        EshAction::MonSysfsBacklight {
            is_kbd,
            set_pct,
            delta,
        } => monitor::check_sysfs(
            app,
            monitor::SysfsSpec {
                is_kbd,
                set_pct,
                delta,
            },
        ),
        other => dispatch_misc(app, other),
    }
}

fn dispatch_misc(app: &mut EshApp, action: EshAction) {
    match action {
        EshAction::AutostartOp {
            op,
            id,
            name,
            exec,
            enabled,
        } => autostart_misc::autostart_op(
            app,
            &autostart_misc::AutostartInput {
                op,
                id,
                name,
                exec,
                enabled,
            },
        ),
        EshAction::FileChooserAndTray { uri, code, sni_key } => {
            autostart_misc::check_chooser_and_tray(app, &uri, code, &sni_key)
        }
        EshAction::ColorProfileOp {
            corrupt,
            symlink_escape,
            hdr,
        } => autostart_misc::check_color_profile(
            app,
            autostart_misc::ColorProfileInput {
                corrupt,
                symlink_escape,
                hdr,
            },
        ),
        _ => {}
    }
}

pub struct ExternalSyncHardwareTest;

impl Test for ExternalSyncHardwareTest {
    type State = ();
    type Action = EshAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "external-sync-hardware".to_owned(),
            description: Some(
                "App sync patchers/ledger/backups/sandbox, DDC & sysfs brightness queues, autostart, file chooser, tray, and color profiles".to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["esh".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("esh", EshHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<EshAction>> {
        choices::all()
    }

    fn act(&self, w: &mut World<'_, ()>, action: EshAction) -> Result<(), Failure> {
        w.send("esh", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<EshApp>("esh");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        monitor::check_invariants(app)
    }
}
