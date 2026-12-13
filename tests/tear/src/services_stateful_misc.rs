use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kylver_services::editor::{
    EditorTarget, prepare_editor_target, resolve_editor_command_with_env,
};
use kylver_services::icon_lookup::{XdgIconCache, is_symbolic_icon};
use kylver_services::idle::{
    IdleAction, IdleMonitorConfig, IdleNotificationKind, IdleStateMachine,
    ScreenSaverInhibitRegistry,
};
use kylver_services::power::{BatteryUsageHistory, BatteryUsageSample};
use kylver_services::thumbnails::{
    GenerationOutcome, ThumbnailManager, md5_hex, parse_image_dimensions,
};
use serde::{Deserialize, Serialize};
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

        // Bundled plugin dir for editor copy-on-edit tests
        let bundled_dir = tmp.path().join("bundled/my-plugin");
        let user_plugin_dir = tmp.path().join("user/my-plugin");
        fs::create_dir_all(bundled_dir.join("sub"))
            .map_err(|e| Failure::assert("mkdir-bundled", format!("{e}")))?;
        fs::write(bundled_dir.join("init.luau"), b"-- bundled init")
            .map_err(|e| Failure::assert("write-init", format!("{e}")))?;
        fs::write(bundled_dir.join("sub/helper.luau"), b"-- bundled helper")
            .map_err(|e| Failure::assert("write-helper", format!("{e}")))?;

        // Icon theme dirs with cyclic inheritance to stress expand_theme_search_order!
        let icons_root = tmp.path().join("icons");
        fs::create_dir_all(icons_root.join("ThemeA/48x48/apps"))
            .map_err(|e| Failure::assert("mkdir-icon-a", format!("{e}")))?;
        fs::create_dir_all(icons_root.join("ThemeB/scalable/apps"))
            .map_err(|e| Failure::assert("mkdir-icon-b", format!("{e}")))?;
        fs::create_dir_all(icons_root.join("hicolor/48x48/apps"))
            .map_err(|e| Failure::assert("mkdir-hicolor", format!("{e}")))?;
        fs::write(
            icons_root.join("ThemeA/index.theme"),
            "[Icon Theme]\nName=ThemeA\nInherits=ThemeB,hicolor\n",
        )
        .map_err(|e| Failure::assert("write-idx-a", format!("{e}")))?;
        // Cycle: ThemeB inherits ThemeA!
        fs::write(
            icons_root.join("ThemeB/index.theme"),
            "[Icon Theme]\nName=ThemeB\nInherits=ThemeA\n",
        )
        .map_err(|e| Failure::assert("write-idx-b", format!("{e}")))?;
        for i in 0..6 {
            fs::write(
                icons_root.join(format!("hicolor/48x48/apps/app-{i}.png")),
                b"png",
            )
            .map_err(|e| Failure::assert("write-icon", format!("{e}")))?;
        }
        fs::write(
            icons_root.join("ThemeB/scalable/apps/inherited-app.svg"),
            b"<svg/>",
        )
        .map_err(|e| Failure::assert("write-inherited-icon", format!("{e}")))?;

        let icon_cap = 3;
        let icon_cache =
            XdgIconCache::with_roots(icon_cap, vec![icons_root], Some(vec!["ThemeA".to_owned()]));

        // ThumbnailManager with deterministic fake generator
        let thumb_cache = tmp.path().join("thumbs");
        let thumb_src_ok = tmp.path().join("ok.png");
        let thumb_src_fail = tmp.path().join("bad.png");
        fs::write(&thumb_src_ok, b"fake-ok-image")
            .map_err(|e| Failure::assert("write-ok", format!("{e}")))?;
        fs::write(&thumb_src_fail, b"fake-bad-image")
            .map_err(|e| Failure::assert("write-bad", format!("{e}")))?;

        let thumb_gen_calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = Arc::clone(&thumb_gen_calls);
        let ok_path_clone = thumb_src_ok.clone();
        let thumb_mgr = ThumbnailManager::with_generator(
            thumb_cache,
            Arc::new(move |src, tmp_out, _max_px| {
                calls_clone.fetch_add(1, Ordering::SeqCst);
                if src == ok_path_clone {
                    let _ = fs::write(tmp_out, b"thumb-jpg-bytes");
                    GenerationOutcome::Generated
                } else {
                    GenerationOutcome::FailedPermanent
                }
            }),
        );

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
            } => {
                let term_args = vec!["-e".to_owned()];
                let term = if has_terminal {
                    Some(("ghostty", term_args.as_slice()))
                } else {
                    None
                };
                let res = resolve_editor_command_with_env(
                    configured.as_deref(),
                    Path::new(&target),
                    visual.as_deref(),
                    editor.as_deref(),
                    None,
                    term,
                );
                if target.is_empty() {
                    if res.is_some() {
                        app.err = Some((
                            "editor-empty-target-none".to_owned(),
                            "resolve_editor_command accepted empty target".to_owned(),
                        ));
                    }
                } else {
                    match res {
                        None => {
                            app.err = Some((
                                "editor-nonempty-resolves".to_owned(),
                                format!(
                                    "resolve_editor_command returned None for target={target:?}"
                                ),
                            ));
                        }
                        Some(ed) => {
                            if ed.args.last().map(String::as_str) != Some(target.as_str()) {
                                app.err = Some((
                                    "editor-args-end-with-target".to_owned(),
                                    format!(
                                        "editor args {:?} did not end with {target:?}",
                                        ed.args
                                    ),
                                ));
                            }
                            if ed.via_terminal && !has_terminal {
                                app.err = Some((
                                    "editor-no-terminal-without-term".to_owned(),
                                    format!("via_terminal=true when no terminal provided: {ed:?}"),
                                ));
                            }
                        }
                    }
                }
            }
            MiscAction::EditorPrepareBundled {
                entry_file,
                precreate_user_file,
                user_inside_bundled,
                user_is_symlink,
            } => {
                let _ = fs::remove_dir_all(&app.user_plugin_dir);
                let _ = fs::remove_file(&app.user_plugin_dir);

                let user_dir = if user_inside_bundled {
                    app.bundled_dir.join("nested-user")
                } else {
                    app.user_plugin_dir.clone()
                };

                if user_is_symlink && !user_inside_bundled {
                    if let Some(p) = user_dir.parent() {
                        let _ = fs::create_dir_all(p);
                    }
                    #[cfg(unix)]
                    let _ = std::os::unix::fs::symlink(&app.bundled_dir, &user_dir);
                } else if precreate_user_file && !user_inside_bundled {
                    let _ = fs::create_dir_all(&user_dir);
                    let _ = fs::write(user_dir.join("init.luau"), b"-- USER CUSTOM");
                }

                let res = prepare_editor_target(&EditorTarget::BundledPlugin {
                    bundled_dir: app.bundled_dir.clone(),
                    user_dir: user_dir.clone(),
                    entry_file: entry_file.clone(),
                });

                let unsafe_entry = entry_file.trim().is_empty()
                    || entry_file.starts_with('/')
                    || entry_file.contains("..");
                if (unsafe_entry || user_inside_bundled || user_is_symlink) && res.is_ok() {
                    app.err = Some((
                        "editor-prepare-rejects-unsafe".to_owned(),
                        format!(
                            "prepare_editor_target unexpectedly accepted entry={entry_file:?} inside={user_inside_bundled} symlink={user_is_symlink}"
                        ),
                    ));
                    return Ok(());
                }
                if !unsafe_entry
                    && !user_inside_bundled
                    && !user_is_symlink
                    && entry_file == "init.luau"
                {
                    match res {
                        Ok((resolved, created)) => {
                            if precreate_user_file {
                                let content = fs::read_to_string(&resolved).unwrap_or_default();
                                if created || content != "-- USER CUSTOM" {
                                    app.err = Some((
                                        "editor-copy-on-edit-non-destructive".to_owned(),
                                        format!(
                                            "preexisting user file overwritten or created={created}: content={content:?}"
                                        ),
                                    ));
                                }
                            } else if !created {
                                app.err = Some((
                                    "editor-copy-on-edit-creates-copy".to_owned(),
                                    "expected created_user_copy=true on fresh copy".to_owned(),
                                ));
                            }
                        }
                        Err(e) => {
                            app.err = Some((
                                "editor-prepare-valid-succeeds".to_owned(),
                                format!(
                                    "prepare_editor_target failed for valid bundled plugin: {e}"
                                ),
                            ));
                        }
                    }
                }
            }
            MiscAction::IconResolve { name, theme_path } => {
                let res = app.icon_cache.resolve(&name, theme_path.as_deref());
                // Must never resolve path-traversal relative icon names!
                if name.contains("..") && !name.starts_with('/') && res.is_some() {
                    app.err = Some((
                        "icon-rejects-traversal".to_owned(),
                        format!("icon_cache resolved traversal name {name:?} -> {res:?}"),
                    ));
                    return Ok(());
                }
                if app.icon_cache.len() > app.icon_cap {
                    app.err = Some((
                        "icon-cache-bounded".to_owned(),
                        format!(
                            "icon_cache.len()={} > capacity {}",
                            app.icon_cache.len(),
                            app.icon_cap
                        ),
                    ));
                }
            }
            MiscAction::IconInvalidate => {
                app.icon_cache.invalidate();
                if !app.icon_cache.is_empty() {
                    app.err = Some((
                        "icon-invalidate-empties".to_owned(),
                        format!(
                            "icon_cache non-empty after invalidate: {}",
                            app.icon_cache.len()
                        ),
                    ));
                }
            }
            MiscAction::IconSymbolicCheck(name) => {
                let sym = is_symbolic_icon(&name);
                if name.ends_with("-symbolic.svg") && !sym {
                    app.err = Some((
                        "icon-symbolic-detects-svg".to_owned(),
                        format!("is_symbolic_icon({name:?}) returned false"),
                    ));
                }
            }
            MiscAction::ThumbParseDims(bytes) => {
                if let Some((w, h)) = parse_image_dimensions(&bytes)
                    && (w == 0 || h == 0)
                {
                    app.err = Some((
                        "thumb-dims-nonzero".to_owned(),
                        format!("parse_image_dimensions returned zero dim ({w}, {h})"),
                    ));
                }
                let digest = md5_hex(&bytes);
                if digest.len() != 32 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                    app.err = Some((
                        "md5-hex-format".to_owned(),
                        format!("invalid md5_hex output: {digest:?}"),
                    ));
                }
            }
            MiscAction::ThumbPrefetch { which, max_px } => {
                let path = if which == 0 {
                    app.thumb_src_ok.clone()
                } else {
                    app.thumb_src_fail.clone()
                };
                app.thumb_mgr
                    .prefetch(vec![path.clone(), path], max_px, |_| {});
                // Brief deterministic wait only if we didn't already cache it.
                let _ = app.thumb_mgr.cached_path_for(&app.thumb_src_ok);
                if app.thumb_mgr.cached_path_for(&app.thumb_src_fail).is_some() {
                    app.err = Some((
                        "thumb-failed-not-cached".to_owned(),
                        "FailedPermanent source appeared in cached_path_for".to_owned(),
                    ));
                }
            }
            MiscAction::IdleSetConfig {
                enabled,
                screensaver_secs,
                lock_secs,
            } => {
                let (actions, _) = app.idle_sm.set_config(IdleMonitorConfig {
                    enabled,
                    screensaver_secs,
                    lock_secs,
                    ..IdleMonitorConfig::default()
                });
                if actions.iter().any(|a| {
                    matches!(
                        a,
                        IdleAction::DimBacklight { .. }
                            | IdleAction::DpmsOff
                            | IdleAction::Lock
                            | IdleAction::Suspend
                    )
                }) {
                    app.err = Some((
                        "idle-config-never-starts-action".to_owned(),
                        format!("set_config unexpectedly returned {actions:?}"),
                    ));
                }
            }
            MiscAction::IdleSetStayAwake(flag) => {
                let active = app.idle_sm.status().timers.screensaver;
                let _ = active;
                let _ = app.idle_sm.set_inhibit_state(flag, 0);
            }
            MiscAction::IdleSetActiveInhibitors(count) => {
                let stay = app.idle_sm.status().stay_awake;
                let _ = app.idle_sm.set_inhibit_state(stay, count);
            }
            MiscAction::IdleInhibitApp {
                owner,
                app: app_name,
                reason,
            } => {
                if let Ok(cookie) = app.inhibit_reg.inhibit(owner.clone(), &app_name, &reason) {
                    if cookie == 0 {
                        app.err = Some((
                            "inhibit-cookie-nonzero".to_owned(),
                            "ScreenSaverInhibitRegistry allocated cookie 0".to_owned(),
                        ));
                        return Ok(());
                    }
                    if app.cookies.iter().any(|(_, c)| *c == cookie) {
                        app.err = Some((
                            "inhibit-cookie-unique".to_owned(),
                            format!("duplicate live inhibit cookie {cookie}"),
                        ));
                        return Ok(());
                    }
                    app.cookies.push((owner, cookie));
                    let _ = app.idle_sm.set_app_inhibitors(app.inhibit_reg.list());
                }
            }
            MiscAction::IdleUninhibitLast { owner } => {
                if let Some((true_owner, cookie)) = app.cookies.last().cloned() {
                    let removed = app.inhibit_reg.uninhibit(&owner, cookie);
                    if owner != true_owner && removed {
                        app.err = Some((
                            "inhibit-owner-isolation".to_owned(),
                            format!(
                                "owner {owner:?} uninhibited cookie {cookie} owned by {true_owner:?}"
                            ),
                        ));
                        return Ok(());
                    }
                    if owner == true_owner {
                        if !removed {
                            app.err = Some((
                                "inhibit-owner-can-release".to_owned(),
                                format!("owner {owner:?} failed to release own cookie {cookie}"),
                            ));
                            return Ok(());
                        }
                        app.cookies.pop();
                        let _ = app.idle_sm.set_app_inhibitors(app.inhibit_reg.list());
                    }
                }
            }
            MiscAction::IdleRemoveOwner(owner) => {
                let _ = app.inhibit_reg.remove_owner(&owner);
                app.cookies.retain(|(o, _)| o != &owner);
                let _ = app.idle_sm.set_app_inhibitors(app.inhibit_reg.list());
            }
            MiscAction::IdleClearInhibitors => {
                let _ = app.inhibit_reg.clear();
                app.cookies.clear();
                let _ = app.idle_sm.set_app_inhibitors(Vec::new());
            }
            MiscAction::IdleSetLocked(locked) => {
                let _ = app.idle_sm.set_locked(locked);
            }
            MiscAction::IdleNotify { screensaver, idled } => {
                let was_inhibited = app.idle_sm.is_inhibited();
                let kind = if screensaver {
                    IdleNotificationKind::screensaver()
                } else {
                    IdleNotificationKind::Lock
                };
                let acts = app.idle_sm.handle_notification(kind, idled);
                if was_inhibited
                    && acts.iter().any(|a| {
                        matches!(
                            a,
                            IdleAction::DimBacklight { .. }
                                | IdleAction::DpmsOff
                                | IdleAction::Lock
                                | IdleAction::Suspend
                        )
                    })
                {
                    app.err = Some((
                        "idle-inhibit-blocks-actions".to_owned(),
                        format!("emitted {acts:?} while inhibited"),
                    ));
                }
            }
            MiscAction::BatteryRecordSample {
                timestamp_secs,
                percentage,
                charging,
                now_secs,
            } => {
                app.battery_now = now_secs;
                app.battery.record_sample(
                    BatteryUsageSample {
                        timestamp_secs,
                        percentage: percentage.as_f64(),
                        charging,
                        energy_rate_w: 10.0,
                    },
                    now_secs,
                );
            }
            MiscAction::BatteryPrune(now_secs) => {
                app.battery_now = now_secs;
                app.battery.prune(now_secs);
            }
            MiscAction::BatterySaveReloadCheck => {
                if let Err(e) = app.battery.save_atomic(&app.battery_path) {
                    app.err = Some((
                        "battery-save-atomic".to_owned(),
                        format!("BatteryUsageHistory::save_atomic failed: {e}"),
                    ));
                    return Ok(());
                }
                let reloaded = BatteryUsageHistory::load(&app.battery_path);
                if reloaded.samples.len() != app.battery.samples.len() {
                    app.err = Some((
                        "battery-save-load-len".to_owned(),
                        format!(
                            "reloaded samples len {} != {}",
                            reloaded.samples.len(),
                            app.battery.samples.len()
                        ),
                    ));
                }
            }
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

    fn state(&self) -> () {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<MiscAction>> {
        let mut out = vec![
            // editor.rs
            Choice::exact(MiscAction::EditorResolveCheck {
                configured: Some("nvim -u NONE".to_owned()),
                visual: Some("zed".to_owned()),
                editor: None,
                has_terminal: true,
                target: "/tmp/shell.toml".to_owned(),
            }),
            Choice::exact(MiscAction::EditorResolveCheck {
                configured: Some("nvim".to_owned()),
                visual: Some("zed --wait".to_owned()),
                editor: None,
                has_terminal: false,
                target: "/tmp/shell.toml".to_owned(),
            }),
            Choice::exact(MiscAction::EditorResolveCheck {
                configured: Some("env FOO=1 emacs -nw".to_owned()),
                visual: None,
                editor: None,
                has_terminal: true,
                target: "/tmp/file.txt".to_owned(),
            }),
            Choice::exact(MiscAction::EditorResolveCheck {
                configured: None,
                visual: None,
                editor: None,
                has_terminal: false,
                target: "".to_owned(),
            }),
            Choice::exact(MiscAction::EditorPrepareBundled {
                entry_file: "init.luau".to_owned(),
                precreate_user_file: false,
                user_inside_bundled: false,
                user_is_symlink: false,
            }),
            Choice::exact(MiscAction::EditorPrepareBundled {
                entry_file: "init.luau".to_owned(),
                precreate_user_file: true,
                user_inside_bundled: false,
                user_is_symlink: false,
            }),
            Choice::exact(MiscAction::EditorPrepareBundled {
                entry_file: "../escape.luau".to_owned(),
                precreate_user_file: false,
                user_inside_bundled: false,
                user_is_symlink: false,
            }),
            Choice::exact(MiscAction::EditorPrepareBundled {
                entry_file: "init.luau".to_owned(),
                precreate_user_file: false,
                user_inside_bundled: true,
                user_is_symlink: false,
            }),
            Choice::exact(MiscAction::EditorPrepareBundled {
                entry_file: "init.luau".to_owned(),
                precreate_user_file: false,
                user_inside_bundled: false,
                user_is_symlink: true,
            }),
            // icon_lookup.rs
            Choice::exact(MiscAction::IconResolve {
                name: "app-0".to_owned(),
                theme_path: None,
            }),
            Choice::exact(MiscAction::IconResolve {
                name: "app-1".to_owned(),
                theme_path: None,
            }),
            Choice::exact(MiscAction::IconResolve {
                name: "app-2".to_owned(),
                theme_path: None,
            }),
            Choice::exact(MiscAction::IconResolve {
                name: "app-3".to_owned(),
                theme_path: None,
            }),
            Choice::exact(MiscAction::IconResolve {
                name: "inherited-app".to_owned(),
                theme_path: None,
            }),
            Choice::exact(MiscAction::IconResolve {
                name: "../../etc/passwd".to_owned(),
                theme_path: None,
            }),
            Choice::exact(MiscAction::IconResolve {
                name: "missing-icon".to_owned(),
                theme_path: None,
            }),
            Choice::exact(MiscAction::IconInvalidate),
            Choice::exact(MiscAction::IconSymbolicCheck(
                "audio-volume-high-symbolic.svg".to_owned(),
            )),
            Choice::exact(MiscAction::IconSymbolicCheck("firefox.png".to_owned())),
            // thumbnails.rs
            Choice::exact(MiscAction::ThumbParseDims(vec![])),
            Choice::exact(MiscAction::ThumbParseDims(vec![
                0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D',
                b'R', 0, 0, 0, 0, 0, 0, 0, 10,
            ])),
            Choice::exact(MiscAction::ThumbParseDims(vec![
                0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x10, 0x00, 0x20, 0xFF, 0xD9,
            ])),
            Choice::exact(MiscAction::ThumbParseDims(vec![
                b'B', b'M', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 40, 0, 0, 0, 0xFF, 0xFF, 0xFF,
                0xFF, 0x00, 0x00, 0x00, 0x80,
            ])), // negative width + i32::MIN height BMP!
            Choice::exact(MiscAction::ThumbParseDims(vec![
                b'R', b'I', b'F', b'F', 0, 0, 0, 0, b'W', b'E', b'B', b'P', b'V', b'P', b'8', b'X',
                0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
            ])),
            Choice::exact(MiscAction::ThumbPrefetch {
                which: 0,
                max_px: 512,
            }),
            Choice::exact(MiscAction::ThumbPrefetch {
                which: 1,
                max_px: 50,
            }),
            // idle.rs
            Choice::exact(MiscAction::IdleSetConfig {
                enabled: true,
                screensaver_secs: 120,
                lock_secs: 300,
            }),
            Choice::exact(MiscAction::IdleSetConfig {
                enabled: true,
                screensaver_secs: 0,
                lock_secs: 60,
            }),
            Choice::exact(MiscAction::IdleSetConfig {
                enabled: false,
                screensaver_secs: 120,
                lock_secs: 300,
            }),
            Choice::exact(MiscAction::IdleSetStayAwake(true)),
            Choice::exact(MiscAction::IdleSetStayAwake(false)),
            Choice::exact(MiscAction::IdleSetActiveInhibitors(1)),
            Choice::exact(MiscAction::IdleSetActiveInhibitors(0)),
            Choice::exact(MiscAction::IdleInhibitApp {
                owner: ":1.10".to_owned(),
                app: "mpv".to_owned(),
                reason: "Playing video".to_owned(),
            })
            .weight(2),
            Choice::exact(MiscAction::IdleInhibitApp {
                owner: ":1.20".to_owned(),
                app: "firefox".to_owned(),
                reason: "WebRTC call".to_owned(),
            }),
            Choice::exact(MiscAction::IdleUninhibitLast {
                owner: ":1.10".to_owned(),
            }),
            Choice::exact(MiscAction::IdleUninhibitLast {
                owner: ":1.20".to_owned(),
            }),
            Choice::exact(MiscAction::IdleRemoveOwner(":1.10".to_owned())),
            Choice::exact(MiscAction::IdleClearInhibitors),
            Choice::exact(MiscAction::IdleSetLocked(true)),
            Choice::exact(MiscAction::IdleSetLocked(false)),
            Choice::exact(MiscAction::IdleNotify {
                screensaver: true,
                idled: true,
            })
            .weight(2),
            Choice::exact(MiscAction::IdleNotify {
                screensaver: true,
                idled: false,
            }),
            Choice::exact(MiscAction::IdleNotify {
                screensaver: false,
                idled: true,
            })
            .weight(2),
            Choice::exact(MiscAction::IdleNotify {
                screensaver: false,
                idled: false,
            }),
            // power.rs
            Choice::exact(MiscAction::BatteryRecordSample {
                timestamp_secs: 1_750_000_000,
                percentage: FloatInput::Finite(80.0),
                charging: false,
                now_secs: 1_750_000_100,
            }),
            Choice::exact(MiscAction::BatteryRecordSample {
                timestamp_secs: 1_750_003_600,
                percentage: FloatInput::Finite(150.0),
                charging: true,
                now_secs: 1_750_003_700,
            }),
            Choice::exact(MiscAction::BatteryRecordSample {
                timestamp_secs: 1_750_007_200,
                percentage: FloatInput::Nan,
                charging: false,
                now_secs: 1_750_007_300,
            }),
            Choice::exact(MiscAction::BatteryRecordSample {
                timestamp_secs: 1_749_900_000,
                percentage: FloatInput::Finite(20.0),
                charging: false,
                now_secs: 1_750_007_300,
            }),
            Choice::exact(MiscAction::BatteryPrune(1_750_050_000)),
            Choice::exact(MiscAction::BatterySaveReloadCheck),
        ];

        let _ = &mut out;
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

        // IdleStateMachine continuous invariants:
        let st = app.idle_sm.status();
        // 1. Screensaver and lock screen must never be simultaneously active.
        if st.screensaver_started && app.idle_sm.is_locked() {
            return Err(Failure::assert(
                "idle-screensaver-lock-mutex",
                "screensaver_started and locked both true simultaneously".to_owned(),
            ));
        }
        // 2. If inhibited, screensaver must never be active!
        if app.idle_sm.is_inhibited() && st.screensaver_started {
            return Err(Failure::assert(
                "idle-inhibited-no-screensaver",
                "screensaver_started is true while IdleStateMachine is inhibited".to_owned(),
            ));
        }
        // 3. status().is_inhibited() must agree with IdleStateMachine::is_inhibited()!
        if st.is_inhibited() != app.idle_sm.is_inhibited() {
            return Err(Failure::assert(
                "idle-status-inhibit-agrees",
                format!(
                    "status.is_inhibited()={} != sm.is_inhibited()={}",
                    st.is_inhibited(),
                    app.idle_sm.is_inhibited()
                ),
            ));
        }
        // 4. Inhibitor registry len matches tracked live cookies.
        if app.inhibit_reg.len() != app.cookies.len() {
            return Err(Failure::assert(
                "inhibit-reg-len-matches",
                format!(
                    "inhibit_reg.len()={} != tracked cookies {}",
                    app.inhibit_reg.len(),
                    app.cookies.len()
                ),
            ));
        }

        // BatteryUsageHistory continuous invariants:
        // 1. Chronological order of samples.
        for pair in app.battery.samples.windows(2) {
            if pair[0].timestamp_secs > pair[1].timestamp_secs {
                return Err(Failure::assert(
                    "battery-samples-chronological",
                    format!(
                        "samples out of order: {} > {}",
                        pair[0].timestamp_secs, pair[1].timestamp_secs
                    ),
                ));
            }
        }
        // 2. All recorded sample percentages must be finite and in 0.0..=100.0!
        for sample in &app.battery.samples {
            if !sample.percentage.is_finite() || !(0.0..=100.0).contains(&sample.percentage) {
                return Err(Failure::assert(
                    "battery-sample-percentage-finite-clamped",
                    format!("recorded sample has invalid percentage: {:?}", sample),
                ));
            }
        }
        // 3. hourly_buckets <= 24, strictly increasing hour_epoch, min <= avg <= max, all finite.
        let buckets = app.battery.hourly_buckets(app.battery_now);
        if buckets.len() > 24 {
            return Err(Failure::assert(
                "battery-buckets-max-24",
                format!("hourly_buckets returned {} > 24", buckets.len()),
            ));
        }
        let mut seen_hours = BTreeSet::new();
        for b in &buckets {
            if !seen_hours.insert(b.hour_epoch) {
                return Err(Failure::assert(
                    "battery-buckets-unique-hours",
                    format!("duplicate hour_epoch {}", b.hour_epoch),
                ));
            }
            if !b.avg_percentage.is_finite()
                || !b.min_percentage.is_finite()
                || !b.max_percentage.is_finite()
                || b.min_percentage > b.avg_percentage + 1e-6
                || b.avg_percentage > b.max_percentage + 1e-6
            {
                return Err(Failure::assert(
                    "battery-bucket-stats-valid",
                    format!("invalid bucket stats: {b:?}"),
                ));
            }
        }

        Ok(())
    }
}
