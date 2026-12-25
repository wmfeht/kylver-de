// SPDX-License-Identifier: MIT

use kylver_services::{BarLayoutConfig, ShellSnapshot};
use kylver_shell_core::{OutputInfo, PanelDriver, RunePanelComponent};
use tempfile::TempDir;

use super::*;
use crate::bar::status_bar::embedded_shell_fonts;

const PRESSURE_EXTS: &[(&str, &str, &str)] = &[
    (
        "kylver.workspaces",
        "left",
        r#"
local ext = {}
function ext.render_bar(_state, _ctx)
    return ui.row({ width = 264, height = 24 }, { ui.text("1 2 3 4 5") })
end
return ext
"#,
    ),
    (
        "kylver.clock",
        "center",
        r#"
local ext = {}
function ext.render_bar(_state, _ctx)
    return ui.row({ width = 118, height = 24 }, { ui.text("12:34") })
end
return ext
"#,
    ),
    (
        "kylver.capture",
        "center-end",
        r#"
local ext = {}
function ext.render_bar(_state, ctx)
    local w = if type(ctx.available_bar_span) == "number" then ctx.available_bar_span else 132
    return ui.row({ width = w, height = 24 }, { ui.text("REC 01:23") })
end
return ext
"#,
    ),
    (
        "kylver.perf",
        "right",
        r#"
local ext = {}
function ext.render_bar(_state, _ctx)
    return ui.row({ width = 126, height = 24 }, { ui.text("60 FPS") })
end
return ext
"#,
    ),
    (
        "kylver.media",
        "right",
        r#"
local ext = {}
function ext.render_bar(_state, ctx)
    local w = if type(ctx.available_bar_span) == "number" then ctx.available_bar_span else 204
    return ui.row({ width = w, height = 24 }, { ui.text("Track Title") })
end
return ext
"#,
    ),
];

fn write_ext(root: &std::path::Path, id: &str, section: &str, script: &str) {
    let dir = root.join(id);
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(
        dir.join("manifest.toml"),
        format!(
            "id = \"{id}\"\nname = \"{id}\"\nversion = \"0.1.0\"\nkinds = [\"bar\"]\n[defaults]\nsection = \"{section}\"\n"
        ),
    )
    .expect("write manifest");
    std::fs::write(dir.join("init.luau"), script).expect("write script");
}

fn load_pressure_extensions(tmp: &TempDir) -> (Arc<Mutex<ExtensionManager>>, BarLayoutConfig) {
    for (id, section, script) in PRESSURE_EXTS {
        write_ext(tmp.path(), id, section, script);
    }
    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    let errs = mgr.discover_and_load();
    assert!(errs.is_empty(), "unexpected load errors: {errs:?}");
    let layout = BarLayoutConfig {
        left: vec!["kylver.workspaces".to_owned()],
        center_begin: Vec::new(),
        center: vec!["kylver.clock".to_owned()],
        center_end: vec!["kylver.capture".to_owned()],
        right: vec!["kylver.perf".to_owned(), "kylver.media".to_owned()],
    };
    (Arc::new(Mutex::new(mgr)), layout)
}

fn recording_snapshot(layout: BarLayoutConfig) -> Arc<ShellSnapshot> {
    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.capture.status.recording = true;
    snap.capture.status.elapsed_ms = 83_000;
    snap.config.bar.layout = Some(layout);
    Arc::new(snap)
}

fn mount_bar(
    composer: &LuauBarExtensions,
    snap: Arc<ShellSnapshot>,
    output: &OutputInfo,
) -> RunePanelComponent<StatusBarState> {
    let ctx = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        snap,
        Some(output.clone()),
        (output.logical_width, 30.0),
        1.0,
        true,
    );
    StatusBar::for_output(output)
        .with_zone_indicators(composer.zone_indicators_hook())
        .with_bar_anchors(Arc::clone(&composer.bar_anchors))
        .with_shell_fonts(embedded_shell_fonts())
        .into_rune_component(ctx)
        .expect("mount status bar")
}

fn bar_diag(mgr: &Arc<Mutex<ExtensionManager>>, id: &str) -> (u64, u64) {
    let diag = mgr
        .lock()
        .expect("lock mgr")
        .list_extensions()
        .into_iter()
        .find(|ext| ext.id == id)
        .expect("extension info")
        .diagnostics;
    (diag.bar_renders, diag.bar_cache_hits)
}

#[test]
fn shared_composer_isolates_layout_plan_state_per_monitor() {
    let tmp = TempDir::new().expect("tempdir");
    let (mgr, layout) = load_pressure_extensions(&tmp);
    let anchors = Arc::new(BarAnchorRegistry::new());
    let composer = LuauBarExtensions::new(mgr, anchors, ShellDispatcher::noop());
    let snap = recording_snapshot(layout);
    let disp = ShellDispatcher::noop();

    let wide_out = OutputInfo::new(1, "DP-1", 1280.0, 720.0, 1.0, 60_000);
    let narrow_out = OutputInfo::new(2, "HDMI-A-1", 620.0, 720.0, 1.0, 60_000);
    let mut wide = mount_bar(&composer, Arc::clone(&snap), &wide_out);
    let mut narrow = mount_bar(&composer, snap, &narrow_out);

    let _ = wide.step_frame(0.0, &disp).expect("wide frame 0");
    let _ = narrow.step_frame(0.0, &disp).expect("narrow frame 0");
    let _ = wide.step_frame(1.0 / 60.0, &disp).expect("wide frame 1");
    let _ = narrow
        .step_frame(1.0 / 60.0, &disp)
        .expect("narrow frame 1");

    let state = composer.layout_state.lock().expect("lock layout state");
    assert_eq!(state.tracked_scopes(), 2);
    assert!(!state.is_marked_modified("status-bar-root", "DP-1", "kylver.capture"));
    assert!(state.is_marked_modified("status-bar-root", "HDMI-A-1", "kylver.capture"));
    assert!(
        state
            .cached_width("status-bar-root", "DP-1", "kylver.capture")
            .is_some()
    );
    assert!(
        state
            .cached_width("status-bar-root", "HDMI-A-1", "kylver.capture")
            .is_none()
    );
    drop(state);

    let overflow = composer.overflow_registry();
    assert!(overflow.items("DP-1").is_empty());
    assert!(
        overflow
            .items("HDMI-A-1")
            .iter()
            .any(|item| item.id == "kylver.perf")
    );
}

#[test]
fn pressured_widgets_render_once_per_frame_without_cache_thrashing() {
    let tmp = TempDir::new().expect("tempdir");
    let (mgr, layout) = load_pressure_extensions(&tmp);
    let anchors = Arc::new(BarAnchorRegistry::new());
    let composer = LuauBarExtensions::new(Arc::clone(&mgr), anchors, ShellDispatcher::noop());
    let snap = recording_snapshot(layout);
    let disp = ShellDispatcher::noop();

    let out = OutputInfo::new(1, "DP-1", 620.0, 720.0, 1.0, 60_000);
    let mut bar = mount_bar(&composer, snap, &out);
    let _ = bar.step_frame(0.0, &disp).expect("frame 0");

    let (cap_renders, cap_hits) = bar_diag(&mgr, "kylver.capture");
    let (media_renders, media_hits) = bar_diag(&mgr, "kylver.media");
    assert_eq!(cap_renders, 1);
    assert_eq!(media_renders, 1);

    bar.cpu_runtime_mut().mark_dirty();
    let _ = bar.step_frame(1.0 / 60.0, &disp).expect("frame 1");
    assert_eq!(bar_diag(&mgr, "kylver.capture"), (1, cap_hits + 1));
    assert_eq!(bar_diag(&mgr, "kylver.media"), (1, media_hits + 1));
}
