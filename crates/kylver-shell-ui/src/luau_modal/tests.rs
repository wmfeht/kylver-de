// SPDX-License-Identifier: MIT

use std::sync::mpsc;

use kylver_luau::NoopHostBridge;
use kylver_services::ServiceHub;
use kylver_shell_core::{ActiveModal, ComponentPanelDriver, PanelDriver};
use serde_json::json;
use tempfile::TempDir;

use super::*;

fn load_modals(tmp: &TempDir) -> ExtensionManager {
    load_modals_with_bridge(tmp, Arc::new(NoopHostBridge))
}

fn load_modals_with_bridge(
    tmp: &TempDir,
    bridge: Arc<dyn kylver_luau::HostBridge>,
) -> ExtensionManager {
    let mut mgr = ExtensionManager::with_dirs(bridge, Some(tmp.path().to_path_buf()), None);
    assert!(mgr.discover_and_load().is_empty());
    mgr
}

fn theme_picker(tmp: &TempDir, body: &str) -> ExtensionManager {
    let ext_dir = tmp.path().join("theme-picker");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.picker"
name = "Picker"
version = "0.1.0"
kinds = ["modal"]

[modal]
placement = "center"
width = 480
height = 360
chrome = "card"
dismiss_on_escape = true
dismiss_on_outside_click = true
"#,
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local ext = {}
function ext.render_modal(_state, _ctx)
    return ui.col({
        ui.panel_hero({ title = "Theme Picker" }),
        ui.text("BODY")
    })
end
return ext
"#
        .replace("BODY", body),
    )
    .expect("script");

    load_modals(tmp)
}

#[test]
fn luau_modal_surface_renders_with_exclusive_keys_and_dismisses_on_escape() {
    let tmp = TempDir::new().expect("tempdir");
    let mgr = theme_picker(&tmp, "Select a preset");
    let spec = mgr.modal_spec("test.picker").expect("modal spec");

    let active_modal = ActiveModalState::new();
    active_modal.set(ActiveModal {
        ext_id: "test.picker".to_owned(),
        args: json!({}),
        monitor: None,
        spec,
    });

    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let surface = LuauModalSurface::new(
        Arc::new(Mutex::new(mgr)),
        active_modal.clone(),
        dispatcher.clone(),
    );
    assert_eq!(surface.spec().keyboard_mode, KeyboardMode::Exclusive);
    assert_eq!(surface.spec().role, PanelRole::Modal);

    let hub = ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        snap,
        None,
        (1440.0, 900.0),
        1.0,
        true,
    );
    let mut driver = ComponentPanelDriver::new(Box::new(surface), ctx, dispatcher.clone())
        .expect("create modal driver");
    let meta = driver
        .step_frame(0.0, &dispatcher)
        .expect("step modal")
        .expect("commit");
    assert!(meta.instance_count > 0);

    driver.on_keyboard_enter();
    assert!(driver.on_key(KeyEvent::from(Key::Escape), true, false, &dispatcher));
    let _ = driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step after escape");
    assert!(!active_modal.is_open());
    assert_eq!(
        rx.try_recv().expect("hide modal"),
        ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned())
    );
}

#[test]
fn luau_modal_interior_click_does_not_dismiss_while_backdrop_click_does() {
    let tmp = TempDir::new().expect("tempdir");
    let mgr = theme_picker(&tmp, "Non-interactive body area");
    let spec = mgr.modal_spec("test.picker").expect("modal spec");
    let modal_rect = resolve_modal_rect(&spec, (1440.0, 900.0));

    let active_modal = ActiveModalState::new();
    active_modal.set(ActiveModal {
        ext_id: "test.picker".to_owned(),
        args: json!({}),
        monitor: None,
        spec,
    });

    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let surface = LuauModalSurface::new(
        Arc::new(Mutex::new(mgr)),
        active_modal.clone(),
        dispatcher.clone(),
    );
    let hub = ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        snap,
        None,
        (1440.0, 900.0),
        1.0,
        true,
    );
    let mut driver = ComponentPanelDriver::new(Box::new(surface), ctx, dispatcher.clone())
        .expect("create modal driver");
    let _ = driver
        .step_frame(0.0, &dispatcher)
        .expect("initial modal frame");

    // Click inside the modal card on static text -> must NOT dismiss.
    let inside_x = modal_rect.x + 24.0;
    let inside_y = modal_rect.y + 24.0;
    driver.on_pointer_move(inside_x, inside_y);
    driver.on_pointer_button(inside_x, inside_y, rune::PointerButton::Primary, true);
    driver.on_pointer_button(inside_x, inside_y, rune::PointerButton::Primary, false);
    let _ = driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step after interior modal click");
    assert!(
        active_modal.is_open(),
        "clicking inside modal card must not dismiss modal"
    );
    assert!(rx.try_recv().is_err());

    // Click outside on the dimmed backdrop -> must dismiss.
    driver.on_pointer_move(20.0, 20.0);
    driver.on_pointer_button(20.0, 20.0, rune::PointerButton::Primary, true);
    driver.on_pointer_button(20.0, 20.0, rune::PointerButton::Primary, false);
    let _ = driver
        .step_frame(2.0 / 60.0, &dispatcher)
        .expect("step after backdrop modal click");
    assert!(!active_modal.is_open());
    assert_eq!(
        rx.try_recv().expect("hide modal from backdrop"),
        ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned())
    );
}

fn install_menu_dialog(tmp: &TempDir) {
    let ext_dir = tmp.path().join("menu-dialog");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.menu-dialog"
name = "Menu Dialog"
version = "0.1.0"
kinds = ["modal"]
capabilities = ["ipc"]

[modal]
placement = "center"
chrome = "card"
commands = ["menu-dialog", "menu.confirm", "menu.power"]
"#,
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local M = {}

function M.init(_ctx)
    return { last_args = nil, last_ctx = nil, open_count = 0, close_count = 0 }
end

function M.on_open(state, args, modal_ctx)
    state.open_count = state.open_count + 1
    state.last_args = args
    state.last_ctx = {
        monitor_name = modal_ctx.monitor_name,
        monitor_width = modal_ctx.monitor_width,
        monitor_height = modal_ctx.monitor_height,
        scale = modal_ctx.scale,
        corner_radius = modal_ctx.corner_radius,
        reduce_motion = modal_ctx.reduce_motion,
        is_light = modal_ctx.is_light,
        args = modal_ctx.args,
    }
    return { cancel = false }
end

function M.on_close(state, _reason)
    state.close_count = state.close_count + 1
end

function M.render_modal(_state, _ctx)
    return ui.col({ ui.text("menu") })
end

function M.on_ipc(state, action, _args)
    if action == "state" then
        return {
            open_count = state.open_count,
            close_count = state.close_count,
            last_args = state.last_args,
            last_ctx = state.last_ctx,
        }
    end
    return nil
end

return M
"#,
    )
    .expect("script");
}

fn assert_confirmation_args(active: &ActiveModal) {
    assert_eq!(active.args["session_action"], json!("reboot"));
    assert_eq!(active.args["countdown_secs"], json!(12));
    assert_eq!(active.args["default_focus"], json!("cancel"));
}

fn assert_monitor(ctx: &serde_json::Value, name: &str, width: u32, height: u32) {
    assert_eq!(ctx["monitor_name"], json!(name));
    assert_eq!(ctx["monitor_width"], json!(width));
    assert_eq!(ctx["monitor_height"], json!(height));
}

fn assert_open_context(ctx: &serde_json::Value) {
    assert_monitor(ctx, "DP-2", 2560, 1440);
    assert_eq!(ctx["scale"], json!(1.5));
    assert_eq!(ctx["is_light"], json!(true));
    assert_eq!(ctx["reduce_motion"], json!(true));
}

fn assert_reopen_context(ctx: &serde_json::Value) {
    assert_monitor(ctx, "HDMI-A-1", 3840, 2160);
    assert_eq!(ctx["scale"].as_f64(), Some(2.0));
    assert_eq!(ctx["is_light"], json!(false));
    assert_eq!(ctx["reduce_motion"], json!(false));
}

fn open_confirmation(
    driver: &mut ComponentPanelDriver,
    dispatcher: &ShellDispatcher,
    active_modal: &ActiveModalState,
    exts: &Mutex<ExtensionManager>,
) {
    let open_args = vec![
        "menu.confirm".to_owned(),
        r#"{"session_action":"reboot","countdown_secs":12,"default_focus":"cancel"}"#.to_owned(),
    ];
    let res = driver
        .on_command("open", &open_args, dispatcher)
        .expect("open menu.confirm");
    assert_eq!(res["modal_id"], json!("test.menu-dialog"));
    assert_eq!(res["visible"], json!(true));

    let active = active_modal.get().expect("active modal");
    assert_confirmation_args(&active);
    assert_eq!(active.args["_command"], json!("menu.confirm"));
    let state = exts
        .lock()
        .expect("lock")
        .on_ipc("test.menu-dialog", "state", Vec::new())
        .expect("ipc state");
    assert_eq!(state["open_count"], json!(1));
    assert_eq!(state["last_args"]["session_action"], json!("reboot"));
    assert_eq!(state["last_args"]["_command"], json!("menu.confirm"));
    assert_open_context(&state["last_ctx"]);
    assert_eq!(state["last_ctx"]["args"]["_command"], json!("menu.confirm"));
}

fn toggle_power_twice(
    driver: &mut ComponentPanelDriver,
    dispatcher: &ShellDispatcher,
    active_modal: &ActiveModalState,
    exts: &Mutex<ExtensionManager>,
) {
    // Toggle with a DIFFERENT command alias ("menu.power") switches cleanly with its JSON args.
    let toggle_power_args = vec![
        "menu.power".to_owned(),
        r#"{"countdown_secs":5}"#.to_owned(),
    ];
    let res_power = driver
        .on_command("toggle", &toggle_power_args, dispatcher)
        .expect("toggle menu.power");
    assert_eq!(res_power["visible"], json!(true));
    let state_power = exts
        .lock()
        .expect("lock")
        .on_ipc("test.menu-dialog", "state", Vec::new())
        .expect("ipc state power");
    assert_eq!(state_power["open_count"], json!(2));
    assert_eq!(state_power["last_args"]["_command"], json!("menu.power"));
    assert_eq!(state_power["last_args"]["countdown_secs"], json!(5));

    // Repeat toggle on the same alias ("menu.power") dismisses cleanly.
    let res_close = driver
        .on_command("toggle", &toggle_power_args, dispatcher)
        .expect("toggle close menu.power");
    assert_eq!(res_close["visible"], json!(false));
    assert!(!active_modal.is_open());
}

fn reopen_with_invalid_json(
    driver: &mut ComponentPanelDriver,
    dispatcher: &ShellDispatcher,
    active_modal: &ActiveModalState,
    exts: &Mutex<ExtensionManager>,
) {
    // Invalid JSON falls back cleanly to `{ "_command": "menu.power" }` without panicking
    // and delivers the updated hidden-time context metrics.
    let invalid_args = vec!["menu.power".to_owned(), "{not-valid-json".to_owned()];
    let res_invalid = driver
        .on_command("toggle", &invalid_args, dispatcher)
        .expect("toggle invalid json fallback");
    assert_eq!(res_invalid["visible"], json!(true));
    let active_invalid = active_modal.get().expect("active modal after fallback");
    assert_eq!(active_invalid.args, json!({ "_command": "menu.power" }));
    let state_reopen = exts
        .lock()
        .expect("lock")
        .on_ipc("test.menu-dialog", "state", Vec::new())
        .expect("ipc state reopen");
    assert_reopen_context(&state_reopen["last_ctx"]);
}

#[test]
fn luau_modal_on_command_passes_parsed_json_args_command_alias_and_live_context() {
    let tmp = TempDir::new().expect("tempdir");
    install_menu_dialog(&tmp);
    let mgr = load_modals(&tmp);
    let exts = Arc::new(Mutex::new(mgr));
    let active_modal = ActiveModalState::new();
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let surface =
        LuauModalSurface::new(Arc::clone(&exts), active_modal.clone(), dispatcher.clone());

    let hub = ServiceHub::offline();
    let initial_ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(hub.snapshot()),
        None,
        (1280.0, 720.0),
        1.0,
        false,
    );
    let mut driver = ComponentPanelDriver::new(Box::new(surface), initial_ctx, dispatcher.clone())
        .expect("create modal driver");

    // Push updated output/theme/motion context via PanelDriver::on_context BEFORE any step_frame/view.
    let mut snap = hub.snapshot();
    snap.theme.tokens.is_light = true;
    snap.theme.tokens.motion.animations_enabled = false;
    let output = kylver_shell_core::OutputInfo::new(7, "DP-2", 2560.0, 1440.0, 1.5, 144_000);
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(snap),
        Some(output),
        (2560.0, 1440.0),
        1.5,
        false,
    );
    driver.on_context(&ctx);

    open_confirmation(&mut driver, &dispatcher, &active_modal, &exts);
    toggle_power_twice(&mut driver, &dispatcher, &active_modal, &exts);
    // Updating context while hidden refreshes live metrics for the next open (still zero step_frame).
    let mut snap2 = hub.snapshot();
    snap2.theme.tokens.is_light = false;
    snap2.theme.tokens.motion.animations_enabled = true;
    let output2 = kylver_shell_core::OutputInfo::new(9, "HDMI-A-1", 3840.0, 2160.0, 2.0, 60_000);
    let ctx2 = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(snap2),
        Some(output2),
        (3840.0, 2160.0),
        2.0,
        false,
    );
    driver.on_context(&ctx2);

    reopen_with_invalid_json(&mut driver, &dispatcher, &active_modal, &exts);
}

fn install_image_modal(tmp: &TempDir, id: &str, title: &str, image: &std::path::Path) {
    let dir = tmp.path().join(id);
    std::fs::create_dir_all(&dir).expect("mkdir image modal");
    std::fs::write(
        dir.join("manifest.toml"),
        format!(
            r#"
id = "test.{id}"
name = "{title}"
version = "0.1.0"
kinds = ["modal"]

[modal]
placement = "center"
width = 360
height = 240
dismiss_on_escape = true
dismiss_on_outside_click = true
"#
        ),
    )
    .expect("image modal manifest");
    std::fs::write(
        dir.join("init.luau"),
        format!(
            r#"
local M = {{}}
function M.render_modal(_state, _ctx)
    return ui.col({{
        ui.image({{ source = "{path}", width = 64, height = 64 }}),
        ui.text("{title}")
    }})
end
return M
"#,
            path = image.display()
        ),
    )
    .expect("image modal script");
}

fn switch_images_and_dismiss(
    driver: &mut ComponentPanelDriver,
    dispatcher: &ShellDispatcher,
    active_modal: &ActiveModalState,
    pool: &ScaledImagePool,
) {
    // 1. Open modal A and render -> image_pool populates.
    driver
        .on_command("open", &["test.modal-a".to_owned()], dispatcher)
        .expect("open modal A");
    let _ = driver.step_frame(0.0, dispatcher).expect("render modal A");
    assert!(
        !pool.is_empty(),
        "image_pool should contain cached entry while modal A is active"
    );

    // 2. Switch directly modal A -> modal B -> image_pool is evicted immediately on switch.
    driver
        .on_command("open", &["test.modal-b".to_owned()], dispatcher)
        .expect("switch to modal B");
    assert_eq!(
        pool.len(),
        0,
        "switching modal A -> modal B must clear stale modal A thumbnails immediately"
    );
    let _ = driver
        .step_frame(1.0 / 60.0, dispatcher)
        .expect("render modal B");
    assert!(
        !pool.is_empty(),
        "image_pool should populate for modal B after render"
    );

    // 3. Dismiss via Escape -> image_pool.len() == 0 immediately.
    driver.on_keyboard_enter();
    assert!(driver.on_key(KeyEvent::from(Key::Escape), true, false, dispatcher));
    let _ = driver
        .step_frame(1.5 / 60.0, dispatcher)
        .expect("step after Escape");
    assert!(!active_modal.is_open(), "modal B should close on Escape");
    assert_eq!(
        pool.len(),
        0,
        "image_pool must be empty immediately after Escape dismissal"
    );
}

fn check_command_and_external_close(
    driver: &mut ComponentPanelDriver,
    dispatcher: &ShellDispatcher,
    active_modal: &ActiveModalState,
    pool: &ScaledImagePool,
) {
    // 4. Re-open modal A, render, then close via `close` command -> image_pool.len() == 0.
    driver
        .on_command("open", &["test.modal-a".to_owned()], dispatcher)
        .expect("reopen modal A");
    let _ = driver
        .step_frame(2.0 / 60.0, dispatcher)
        .expect("rerender modal A");
    assert!(!pool.is_empty());
    driver
        .on_command("close", &[], dispatcher)
        .expect("close modal A");
    assert_eq!(
        pool.len(),
        0,
        "image_pool must be empty immediately after close command"
    );

    // 5. Re-open modal A, render, then simulate external close (as on Apply / shell.modal.close()
    //    which clears active_modal and triggers HidePanel -> set_visible(false) -> on_hide) -> image_pool.len() == 0.
    driver.set_visible(true);
    driver
        .on_command("open", &["test.modal-a".to_owned()], dispatcher)
        .expect("reopen modal A for external close");
    let _ = driver
        .step_frame(3.0 / 60.0, dispatcher)
        .expect("render modal A for external close");
    assert!(!pool.is_empty());
    let _ = active_modal.clear();
    driver.set_visible(false);
    assert_eq!(
        pool.len(),
        0,
        "image_pool must be empty immediately on on_hide after modal close"
    );
}

#[test]
fn luau_modal_evicts_scaled_image_pool_on_close_and_modal_switch() {
    let tmp = TempDir::new().expect("tempdir");

    let img_a = tmp.path().join("thumb-a.png");
    let img_b = tmp.path().join("thumb-b.png");
    image::RgbaImage::from_pixel(16, 16, image::Rgba([220, 80, 60, 255]))
        .save(&img_a)
        .expect("save thumb-a.png");
    image::RgbaImage::from_pixel(16, 16, image::Rgba([60, 140, 220, 255]))
        .save(&img_b)
        .expect("save thumb-b.png");

    install_image_modal(&tmp, "modal-a", "Modal A", &img_a);
    install_image_modal(&tmp, "modal-b", "Modal B", &img_b);
    let mgr = load_modals(&tmp);

    let exts = Arc::new(Mutex::new(mgr));
    let active_modal = ActiveModalState::new();
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let surface =
        LuauModalSurface::new(Arc::clone(&exts), active_modal.clone(), dispatcher.clone());
    let pool = Arc::clone(&surface.image_pool);

    let hub = ServiceHub::offline();
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(hub.snapshot()),
        None,
        (1280.0, 720.0),
        1.0,
        true,
    );
    let mut driver = ComponentPanelDriver::new(Box::new(surface), ctx, dispatcher.clone())
        .expect("create modal driver");

    switch_images_and_dismiss(&mut driver, &dispatcher, &active_modal, &pool);
    check_command_and_external_close(&mut driver, &dispatcher, &active_modal, &pool);
    // 6. External active_modal clear followed by a context update / redraw also evicts.
    driver.set_visible(true);
    driver
        .on_command("open", &["test.modal-a".to_owned()], &dispatcher)
        .expect("reopen modal A for context-sync close");
    let _ = driver
        .step_frame(4.0 / 60.0, &dispatcher)
        .expect("render modal A for context-sync close");
    assert!(!pool.is_empty());
    let _ = active_modal.clear();
    let next_ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(hub.snapshot()),
        None,
        (1280.0, 720.0),
        1.0,
        true,
    );
    driver.on_context(&next_ctx);
    assert_eq!(
        pool.len(),
        0,
        "image_pool must be empty immediately when active_modal transitions Some(_)->None externally"
    );

    hub.stop();
}

fn nil_modal(tmp: &TempDir) -> ExtensionManager {
    let ext_dir = tmp.path().join("nil-modal");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.nil-modal"
name = "Nil Modal"
version = "0.1.0"
kinds = ["modal"]
"#,
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local M = {}
function M.render_modal(_state, _ctx)
    return nil
end
return M
"#,
    )
    .expect("script");

    load_modals(tmp)
}

#[test]
fn luau_modal_empty_or_unrenderable_stays_click_through_and_hides() {
    let tmp = TempDir::new().expect("tempdir");
    let mgr = nil_modal(&tmp);
    let exts = Arc::new(Mutex::new(mgr));
    let active_modal = ActiveModalState::new();
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);

    let hub = ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let hidden_ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::clone(&snap),
        None,
        (1440.0, 900.0),
        1.0,
        false,
    );
    let surface = LuauModalSurface::new(exts, active_modal.clone(), dispatcher.clone());
    let mut driver = ComponentPanelDriver::new(Box::new(surface), hidden_ctx, dispatcher.clone())
        .expect("create modal driver");

    // Hidden -> empty click-through.
    assert_eq!(driver.input_region(), Some(Vec::new()));

    // Visible with no active modal -> click-through + HidePanel.
    let visible_ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::clone(&snap),
        None,
        (1440.0, 900.0),
        1.0,
        true,
    );
    driver.set_visible(true);
    driver.on_context(&visible_ctx);
    let _ = driver
        .step_frame(0.0, &dispatcher)
        .expect("step empty modal");
    assert_eq!(driver.input_region(), Some(Vec::new()));
    assert_eq!(
        rx.try_recv().expect("HidePanel for empty modal"),
        ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned())
    );

    // Visible with active modal whose render_modal returns nil -> clears active_modal,
    // emits HidePanel, and stays click-through.
    active_modal.set(ActiveModal {
        ext_id: "test.nil-modal".to_owned(),
        args: json!({}),
        monitor: None,
        spec: ModalSpec::default(),
    });
    driver.on_context(&visible_ctx);
    let _ = driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step nil modal");
    assert_eq!(driver.input_region(), Some(Vec::new()));
    assert!(
        !active_modal.is_open(),
        "unrenderable modal must clear active_modal"
    );
    assert_eq!(
        rx.try_recv().expect("HidePanel for nil modal"),
        ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned())
    );
}

fn opaque_snapshot(hub: &ServiceHub) -> kylver_services::ShellSnapshot {
    let mut disabled_snap = hub.snapshot();
    disabled_snap.theme.tokens.transparency.surface_opacity = 1.0;
    disabled_snap.theme.tokens.transparency.raised_opacity = 1.0;
    disabled_snap.theme.tokens.transparency.frosted_glass = false;
    disabled_snap.theme.tokens.typography.sans = "IBM Plex Sans".to_owned();
    disabled_snap.theme.tokens.typography.mono = "Fira Code".to_owned();
    disabled_snap.theme.revision = 1;
    disabled_snap
}

#[test]
fn luau_modal_dynamically_inherits_transparency_glass_and_live_fonts() {
    let mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::new(kylver_luau::NoopHostBridge),
        None,
        None,
    )));
    let active_modal = ActiveModalState::new();
    let dispatcher = ShellDispatcher::noop();
    let surface = LuauModalSurface::new(mgr, active_modal, dispatcher.clone());

    let hub = kylver_services::ServiceHub::offline();
    let disabled_snap = opaque_snapshot(&hub);
    let disabled_ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(disabled_snap.clone()),
        None,
        (1440.0, 900.0),
        1.0,
        true,
    );

    let mut driver = ComponentPanelDriver::new(Box::new(surface), disabled_ctx, dispatcher.clone())
        .expect("mount LuauModalSurface");
    let meta_disabled = driver
        .step_frame(0.0, &dispatcher)
        .expect("step modal disabled")
        .expect("commit modal disabled");
    assert_eq!(meta_disabled.glass, PanelGlassSpec::default());

    let mut frosted_snap = disabled_snap;
    frosted_snap.theme.tokens.transparency.surface_opacity = 0.55;
    frosted_snap.theme.tokens.transparency.frosted_glass = true;
    frosted_snap.theme.tokens.transparency.backdrop_blur = 20.0;
    frosted_snap.theme.tokens.typography.sans = "Ubuntu".to_owned();
    frosted_snap.theme.tokens.typography.mono = "JetBrains Mono".to_owned();
    frosted_snap.theme.revision = 2;
    let frosted_ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(frosted_snap),
        None,
        (1440.0, 900.0),
        1.0,
        true,
    );
    driver.on_context(&frosted_ctx);
    let meta_frosted = driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step modal frosted")
        .expect("commit modal frosted");
    assert_eq!(
        meta_frosted.glass,
        PanelGlassSpec {
            blur_px: 20,
            opacity_u8: 140,
        }
    );
    let (sans, mono) = driver
        .cpu_runtime()
        .runtime()
        .state
        .component
        .font_families(&frosted_ctx)
        .expect("LuauModalSurface font_families");
    assert!(sans.contains("Ubuntu"));
    assert!(mono.contains("JetBrains Mono"));
}

fn frameless_carousel(tmp: &TempDir) -> ExtensionManager {
    let ext_dir = tmp.path().join("carousel");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.carousel"
name = "Carousel"
version = "0.1.0"
kinds = ["modal"]

[modal]
placement = "center"
width = 800
height = 420
chrome = "frameless"
backdrop_dim = true
"#,
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local ext = {}
function ext.render_modal(_state, _ctx)
    return ui.text("Poster")
end
return ext
"#,
    )
    .expect("script");
    load_modals(tmp)
}

#[test]
fn luau_modal_blur_rect_tracks_card_modal_and_is_none_for_frameless_modal() {
    let tmp = TempDir::new().expect("tempdir");
    let card_mgr = theme_picker(&tmp, "Card modal body");
    let card_spec = card_mgr.modal_spec("test.picker").expect("card spec");

    let active_modal = ActiveModalState::new();
    active_modal.set(ActiveModal {
        ext_id: "test.picker".to_owned(),
        args: json!({}),
        monitor: None,
        spec: card_spec,
    });
    let dispatcher = ShellDispatcher::noop();
    let hub = ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::clone(&snap),
        None,
        (1440.0, 900.0),
        1.0,
        true,
    );
    let mut card_driver = ComponentPanelDriver::new(
        Box::new(LuauModalSurface::new(
            Arc::new(Mutex::new(card_mgr)),
            active_modal,
            dispatcher.clone(),
        )),
        ctx.clone(),
        dispatcher.clone(),
    )
    .expect("card modal driver");
    let _ = card_driver
        .step_frame(0.0, &dispatcher)
        .expect("step card modal");

    let blur = card_driver
        .blur_rect()
        .expect("card modal must report card blur_rect");
    assert!(blur.x > 0 && blur.y > 0);
    assert!(blur.width > 0 && blur.width < 1440);
    assert!(blur.height > 0 && blur.height < 900);
    assert!(blur.corner_radius_px > 0);

    let frameless_tmp = TempDir::new().expect("frameless tempdir");
    let frameless_mgr = frameless_carousel(&frameless_tmp);
    let frameless_spec = frameless_mgr
        .modal_spec("test.carousel")
        .expect("frameless spec");
    let frameless_state = ActiveModalState::new();
    frameless_state.set(ActiveModal {
        ext_id: "test.carousel".to_owned(),
        args: json!({}),
        monitor: None,
        spec: frameless_spec,
    });
    let mut frameless_driver = ComponentPanelDriver::new(
        Box::new(LuauModalSurface::new(
            Arc::new(Mutex::new(frameless_mgr)),
            frameless_state,
            dispatcher.clone(),
        )),
        ctx,
        dispatcher.clone(),
    )
    .expect("frameless modal driver");
    let _ = frameless_driver
        .step_frame(0.0, &dispatcher)
        .expect("step frameless modal");
    assert_eq!(
        frameless_driver.blur_rect(),
        None,
        "frameless modal must not emit a full-card blur_rect"
    );
}

#[test]
fn luau_modal_blur_rect_is_none_for_fullscreen_card_modal() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("fullscreen-card");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.fullscreen_card"
name = "Fullscreen Card"
version = "0.1.0"
kinds = ["modal"]

[modal]
placement = "fullscreen"
chrome = "card"
dismiss_on_escape = true
dismiss_on_outside_click = true
"#,
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local ext = {}
function ext.render_modal(_state, _ctx)
    return ui.col({ ui.text("Fullscreen card body") })
end
return ext
"#,
    )
    .expect("script");

    let mgr = load_modals(&tmp);
    let spec = mgr
        .modal_spec("test.fullscreen_card")
        .expect("fullscreen card spec");
    assert_eq!(spec.placement, kylver_luau::ModalPlacement::Fullscreen);
    assert_eq!(spec.chrome, kylver_luau::ModalChrome::Card);

    let active_modal = ActiveModalState::new();
    active_modal.set(ActiveModal {
        ext_id: "test.fullscreen_card".to_owned(),
        args: json!({}),
        monitor: None,
        spec,
    });
    let dispatcher = ShellDispatcher::noop();
    let hub = ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        snap,
        None,
        (1440.0, 900.0),
        1.0,
        true,
    );
    let mut driver = ComponentPanelDriver::new(
        Box::new(LuauModalSurface::new(
            Arc::new(Mutex::new(mgr)),
            active_modal,
            dispatcher.clone(),
        )),
        ctx,
        dispatcher.clone(),
    )
    .expect("fullscreen card driver");
    let _ = driver
        .step_frame(0.0, &dispatcher)
        .expect("step fullscreen card modal");
    assert_eq!(
        driver.blur_rect(),
        None,
        "fullscreen card modal must not emit a full-output blur_rect"
    );
}

#[derive(Default)]
struct EscapeCountBridge {
    calls: std::sync::atomic::AtomicUsize,
}

impl kylver_luau::HostBridge for EscapeCountBridge {
    fn compositor_call(
        &self,
        _ext_id: &str,
        method: &str,
        _params: serde_json::Value,
    ) -> kylver_luau::HostResult<serde_json::Value> {
        if method == "workspaces" {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(json!([]))
    }
}

fn write_lua_escape_modal(tmp: &TempDir) {
    let ext_dir = tmp.path().join("lua-escape");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.lua_escape"
name = "Lua Escape"
version = "0.1.0"
kinds = ["modal"]
capabilities = ["compositor"]

[modal]
placement = "center"
dismiss_on_escape = false
"#,
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local ext = {}
function ext.render_modal()
    return ui.text("BODY")
end
function ext.on_key(_state, ev)
    if ev.key == "Escape" then
        shell.compositor.workspaces()
        return true
    end
    return false
end
return ext
"#,
    )
    .expect("script");
}

#[test]
fn luau_modal_escape_retries_briefly_contended_extension_manager() {
    let tmp = TempDir::new().expect("tempdir");
    write_lua_escape_modal(&tmp);

    let bridge = Arc::new(EscapeCountBridge::default());
    let mgr = load_modals_with_bridge(&tmp, bridge.clone());
    assert_eq!(
        mgr.extension_status("test.lua_escape"),
        Some(&kylver_luau::ExtensionStatus::Active)
    );
    let spec = mgr.modal_spec("test.lua_escape").expect("modal spec");
    assert!(!spec.dismiss_on_escape);

    let extensions = Arc::new(Mutex::new(mgr));
    let active_modal = ActiveModalState::new();
    active_modal.set(ActiveModal {
        ext_id: "test.lua_escape".to_owned(),
        args: json!({}),
        monitor: None,
        spec,
    });
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let surface = LuauModalSurface::new(Arc::clone(&extensions), active_modal, dispatcher.clone());
    let hub = ServiceHub::offline();
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(hub.snapshot()),
        None,
        (1440.0, 900.0),
        1.0,
        true,
    );
    let mut driver = ComponentPanelDriver::new(Box::new(surface), ctx, dispatcher.clone())
        .expect("create modal driver");
    let _ = driver
        .step_frame(0.0, &dispatcher)
        .expect("step modal")
        .expect("commit");
    driver.on_keyboard_enter();

    let (locked_tx, locked_rx) = mpsc::channel();
    let contended = Arc::clone(&extensions);
    let holder = std::thread::spawn(move || {
        let _guard = contended.lock().expect("lock extensions");
        locked_tx.send(()).expect("signal locked");
        std::thread::sleep(std::time::Duration::from_millis(8));
    });
    locked_rx.recv().expect("wait for lock");

    let _ = driver.on_key(KeyEvent::from(Key::Escape), true, false, &dispatcher);
    let _ = driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step after escape");
    holder.join().expect("join holder");

    let actions: Vec<_> = rx.try_iter().collect();
    assert_eq!(
        actions,
        vec![ShellAction::RequestRedraw],
        "expected Escape to reach Lua on_key and request redraw"
    );
    assert_eq!(
        bridge.calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "expected Lua on_key to invoke compositor_call once"
    );
}

#[test]
fn protected_modal_covers_security_prompts_and_leaves_picker_public() {
    let tmp = TempDir::new().expect("tempdir");
    let mgr = theme_picker(&tmp, "Select a preset");
    let spec = mgr.modal_spec("test.picker").expect("modal spec");
    let active = ActiveModalState::new();
    let surface = LuauModalSurface::new(
        Arc::new(Mutex::new(mgr)),
        active.clone(),
        ShellDispatcher::noop(),
    );
    for id in [
        "kylver.polkit",
        "kylver.portal-picker",
        "kylver.agent-consent",
        "test.picker",
    ] {
        active.set(ActiveModal {
            ext_id: id.to_owned(),
            args: json!({}),
            monitor: None,
            spec: spec.clone(),
        });
        assert_eq!(surface.is_protected(), id != "test.picker");
    }
}

fn consent_driver(active: &ActiveModalState) -> ComponentPanelDriver {
    let tmp = TempDir::new().expect("tempdir");
    let dispatcher = ShellDispatcher::noop();
    let surface = LuauModalSurface::new(
        Arc::new(Mutex::new(load_modals(&tmp))),
        active.clone(),
        dispatcher.clone(),
    );
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        ServiceHub::offline().snapshot_arc(),
        None,
        (800.0, 600.0),
        1.0,
        true,
    );
    let mut driver =
        ComponentPanelDriver::new(Box::new(surface), ctx, dispatcher.clone()).expect("driver");
    driver.set_visible(true);
    driver
        .step_frame(0.0, &dispatcher)
        .expect("frame")
        .expect("commit");
    assert!(driver.is_protected());
    driver
}

#[test]
fn agent_consent_defaults_to_deny_and_retires_stale_callbacks() {
    let active = ActiveModalState::new();
    for key in [Key::Enter, Key::Escape] {
        let (prompt, mut decision) =
            kylver_services::ConsentPrompt::channel("/usr/bin/test (PID 100)".into());
        let id = prompt.id();
        assert!(active.open_agent_consent(prompt));
        let mut driver = consent_driver(&active);
        driver.on_keyboard_enter();
        assert!(driver.on_key(KeyEvent::from(key), true, false, &ShellDispatcher::noop()));
        driver
            .step_frame(1. / 60., &ShellDispatcher::noop())
            .expect("key frame");
        assert_eq!(decision.try_recv(), Ok(false));
        assert!(!active.is_open());
        assert!(!active.answer_agent_consent(id, true));
    }
}

#[test]
fn agent_consent_allows_only_a_direct_pointer_click_on_the_current_button() {
    let active = ActiveModalState::new();
    let (prompt, mut decision) =
        kylver_services::ConsentPrompt::channel("/usr/bin/test (PID 100)".into());
    assert!(active.open_agent_consent(prompt));
    let mut driver = consent_driver(&active);
    assert!(
        driver
            .on_command("allow", &[], &ShellDispatcher::noop())
            .is_err()
    );
    let button = driver
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .find(|e| e.accessible_name.as_deref() == Some("Allow once") && e.role == "button")
        .expect("Allow once");
    let key = button.key.expect("key");
    let _ = driver.cpu_runtime_mut().runtime_mut().accessibility_action(
        &key,
        rune::rune_a11y::Action::Click,
        None,
    );
    driver
        .step_frame(1. / 60., &ShellDispatcher::noop())
        .expect("accessibility frame");
    assert!(decision.try_recv().is_err());
    assert!(active.is_open());
    let [x, y, w, h] = button.visible;
    assert!(w > 0.0 && h > 0.0);
    let (x, y) = (x + w * 0.5, y + h * 0.5);
    driver.on_pointer_move(x, y);
    driver.on_pointer_button(x, y, rune::PointerButton::Primary, false);
    driver.on_pointer_button(x, y, rune::PointerButton::Primary, true);
    driver.on_pointer_button(1.0, 1.0, rune::PointerButton::Primary, false);
    assert!(active.is_open());
    driver.on_pointer_button(x, y, rune::PointerButton::Primary, true);
    driver.on_pointer_leave();
    driver.on_pointer_move(x, y);
    driver.on_pointer_button(x, y, rune::PointerButton::Primary, false);
    assert!(active.is_open());
    assert!(decision.try_recv().is_err());
    for pressed in [true, false] {
        driver.on_pointer_button(x, y, rune::PointerButton::Primary, pressed);
    }
    driver
        .step_frame(1. / 60., &ShellDispatcher::noop())
        .expect("click frame");
    assert_eq!(decision.try_recv(), Ok(true));
    assert!(!active.is_open());
}

#[test]
fn agent_consent_denies_hidden_and_replaced_prompts() {
    let active = ActiveModalState::new();
    let (first, mut dropped) = kylver_services::ConsentPrompt::channel("first".into());
    let id = first.id();
    assert!(active.open_agent_consent(first));
    let (second, _) = kylver_services::ConsentPrompt::channel("second".into());
    assert!(!active.open_agent_consent(second));
    let mut driver = consent_driver(&active);
    driver.set_visible(false);
    assert_eq!(dropped.try_recv(), Ok(false));
    let (third, replaced) = kylver_services::ConsentPrompt::channel("third".into());
    assert!(active.open_agent_consent(third));
    assert!(!active.answer_agent_consent(id, true));
    active.set(ActiveModal {
        ext_id: "kylver.portal-picker".into(),
        args: json!({}),
        monitor: None,
        spec: ModalSpec::default(),
    });
    assert!(replaced.blocking_recv().is_err());
    let (fourth, _) = kylver_services::ConsentPrompt::channel("fourth".into());
    assert!(!active.open_agent_consent(fourth));
}

#[test]
fn agent_consent_hide_retires_only_the_rendered_prompt() {
    let active = ActiveModalState::new();
    let (first, _) = kylver_services::ConsentPrompt::channel("first".into());
    assert!(active.open_agent_consent(first));
    let mut driver = consent_driver(&active);
    assert!(active.deny_agent_consent());

    let (replacement, mut answer) = kylver_services::ConsentPrompt::channel("second".into());
    let id = replacement.id();
    assert!(active.open_agent_consent(replacement));
    driver.set_visible(false);
    assert!(active.answer_agent_consent(id, false));
    assert_eq!(answer.try_recv(), Ok(false));
}

#[test]
#[ignore = "private peer for the status bar modal tests"]
fn status_bar_modal_peer() {
    use std::io::Read;
    let Some(path) = std::env::var_os("KYLVER_TEST_PANEL_SOCKET") else {
        return;
    };
    let _client = std::os::unix::net::UnixStream::connect(path).expect("connect");
    assert_eq!(std::io::stdin().read(&mut [0]).expect("wait for parent"), 0);
}

fn with_panel_client(check: impl FnOnce(&std::os::unix::net::UnixStream, String)) {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    // The visible caller path is limited to 64 bytes.
    let dir = TempDir::new_in("/tmp").expect("tempdir");
    let binary = dir.path().join("client");
    std::fs::copy(std::env::current_exe().expect("binary"), &binary).expect("copy");
    let path = dir.path().join("broker");
    let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let mut client = Command::new(&binary)
        .args([
            "--ignored",
            "--exact",
            "luau_modal::tests::status_bar_modal_peer",
        ])
        .env("KYLVER_TEST_PANEL_SOCKET", path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .expect("client");
    let deadline = Instant::now() + Duration::from_secs(5);
    let socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(client.try_wait().expect("status").is_none());
                assert!(Instant::now() < deadline, "client timeout");
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => panic!("accept failed: {e}"),
        }
    };
    check(
        &socket,
        format!("{} (PID {})", binary.display(), client.id()),
    );
    assert!(client.wait().expect("exit").success());
}

fn consent_text(driver: &ComponentPanelDriver) -> String {
    driver
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .filter_map(|element| element.text)
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(debug_assertions)]
#[test]
fn agent_consent_window_distinguishes_updates_and_denies_on_enter_or_escape() {
    use kylver_services::ConsentPrompt;

    with_panel_client(|socket, caller| {
        let active = ActiveModalState::new();
        for (request, title, detail) in [
            (
                ConsentPrompt::window_for_client as fn(&_, &_) -> _,
                "Share details of the focused window on DP-1?",
                "one fixed snapshot of native window bounds",
            ),
            (
                ConsentPrompt::window_updates_for_client,
                "Share updates for the focused window on DP-1?",
                "changes to the same native window’s bounds",
            ),
            (
                ConsentPrompt::xwayland_window_for_client,
                "Share details of the focused XWayland window on DP-1?",
                "one fixed snapshot of window bounds",
            ),
            (
                ConsentPrompt::xwayland_window_updates_for_client,
                "Share updates for the focused XWayland window on DP-1?",
                "changes to the same window’s bounds",
            ),
        ] {
            for key in [Key::Enter, Key::Escape] {
                let (prompt, mut decision) = request(socket, "DP-1").expect("window");
                assert!(active.open_agent_consent(prompt));
                let mut driver = consent_driver(&active);
                check_window_prompt(&consent_text(&driver), &caller, title, detail);
                driver.on_keyboard_enter();
                assert!(driver.on_key(KeyEvent::from(key), true, false, &ShellDispatcher::noop()));
                driver
                    .step_frame(1. / 60., &ShellDispatcher::noop())
                    .expect("key frame");
                assert_eq!(decision.try_recv(), Ok(false));
            }
        }
    });
}

#[cfg(debug_assertions)]
#[test]
fn agent_consent_launcher_names_the_caller_and_scope_and_denies_on_enter_or_escape() {
    with_panel_client(|socket, caller| {
        let active = ActiveModalState::new();
        for key in [Key::Enter, Key::Escape] {
            let (prompt, mut decision) =
                kylver_services::ConsentPrompt::launcher_for_client(socket, "DP-1")
                    .expect("launcher");
            assert!(active.open_agent_consent(prompt));
            let mut driver = consent_driver(&active);
            let copy = consent_text(&driver);
            for phrase in [
                &caller,
                "Share launcher selection updates on DP-1?",
                "visible option positions, sizes, selection and input routing",
                "8 reads in 10 seconds",
                "No names, search text, images or actions",
                "15 seconds",
                "Deny",
                "Allow for 10 seconds",
            ] {
                assert!(copy.contains(phrase), "{copy}");
            }
            driver.on_keyboard_enter();
            assert!(driver.on_key(KeyEvent::from(key), true, false, &ShellDispatcher::noop()));
            driver
                .step_frame(1. / 60., &ShellDispatcher::noop())
                .expect("key frame");
            assert_eq!(decision.try_recv(), Ok(false));
        }
    });
}

#[cfg(debug_assertions)]
fn check_window_prompt(copy: &str, caller: &str, title: &str, detail: &str) {
    for phrase in [
        caller,
        title,
        detail,
        "8 reads in 10 seconds",
        "bounds, focus and input routing",
        "No titles,",
        "screenshots or input control",
        "15 seconds",
        "Deny",
        "Allow for 10 seconds",
    ] {
        assert!(copy.contains(phrase), "{copy}");
    }
    assert!(!copy.contains("status bar"));
    assert_eq!(copy.contains("updates"), title.contains("updates"));
    assert_eq!(
        copy.contains("one fixed snapshot"),
        !title.contains("updates")
    );
    assert_eq!(
        copy.contains("No titles, labels,"),
        title.contains("XWayland")
    );
}

#[test]
fn agent_consent_panel_names_the_caller_and_scope_and_denies_on_enter_or_escape() {
    with_panel_client(|socket, caller| {
        for output in ["", "../bad", "DP-1\nAllow", "DP‐1", &"x".repeat(33)] {
            assert!(kylver_services::ConsentPrompt::panel_for_client(socket, output).is_none());
            #[cfg(debug_assertions)]
            for request in [
                kylver_services::ConsentPrompt::launcher_for_client,
                kylver_services::ConsentPrompt::window_for_client,
                kylver_services::ConsentPrompt::window_updates_for_client,
                kylver_services::ConsentPrompt::xwayland_window_for_client,
                kylver_services::ConsentPrompt::xwayland_window_updates_for_client,
            ] {
                assert!(request(socket, output).is_none());
            }
        }
        let active = ActiveModalState::new();
        for key in [Key::Enter, Key::Escape] {
            let (prompt, mut decision) =
                kylver_services::ConsentPrompt::panel_for_client(socket, "DP-1").expect("panel");
            let id = prompt.id();
            assert!(active.open_agent_consent(prompt));
            assert!(active.agent_consent_current(id));
            let mut driver = consent_driver(&active);
            let copy = consent_text(&driver);
            for phrase in [
                &caller,
                "status bar on DP-1",
                "Local, unconfined",
                "8 reads in 10 seconds",
                "including updates",
                "private labels",
                "No actions or screenshots",
                "15 seconds",
                "Deny",
            ] {
                assert!(copy.contains(phrase), "{copy}");
            }
            assert!(!copy.contains("audio"));
            driver.on_keyboard_enter();
            assert!(driver.on_key(KeyEvent::from(key), true, false, &ShellDispatcher::noop()));
            driver
                .step_frame(1. / 60., &ShellDispatcher::noop())
                .expect("key frame");
            assert_eq!(decision.try_recv(), Ok(false));
            assert!(!active.agent_consent_current(id));
        }
    });
}

#[test]
fn agent_consent_rejects_stale_audio_and_unmatched_pointer_approvals() {
    with_panel_client(|socket, _| {
        use kylver_services::ConsentPrompt;
        for request in [
            ConsentPrompt::panel_for_client,
            #[cfg(debug_assertions)]
            ConsentPrompt::window_for_client,
            #[cfg(debug_assertions)]
            ConsentPrompt::window_updates_for_client,
            #[cfg(debug_assertions)]
            ConsentPrompt::xwayland_window_for_client,
            #[cfg(debug_assertions)]
            ConsentPrompt::xwayland_window_updates_for_client,
            #[cfg(debug_assertions)]
            ConsentPrompt::launcher_for_client,
        ] {
            let active = ActiveModalState::new();
            let (audio, mut denied) =
                kylver_services::ConsentPrompt::channel("audio client".into());
            let stale = audio.id();
            assert!(active.open_agent_consent(audio));
            assert!(active.deny_agent_consent());
            assert_eq!(denied.try_recv(), Ok(false));
            let (prompt, mut reply) = request(socket, "DP-1").expect("inspection");
            assert!(active.open_agent_consent(prompt));
            assert!(!active.answer_agent_consent(stale, true));
            let mut driver = consent_driver(&active);
            let button = driver
                .cpu_runtime()
                .runtime()
                .elements()
                .into_iter()
                .find(|e| {
                    e.accessible_name.as_deref() == Some("Allow for 10 seconds")
                        && e.role == "button"
                })
                .expect("Allow");
            let [x, y, w, h] = button.visible;
            assert!(w > 0.0 && h > 0.0);
            let (x, y) = (x + w * 0.5, y + h * 0.5);
            driver.on_pointer_move(x, y);
            driver.on_pointer_button(x, y, rune::PointerButton::Primary, false);
            assert!(reply.try_recv().is_err());
            for pressed in [true, false] {
                driver.on_pointer_button(x, y, rune::PointerButton::Primary, pressed);
            }
            assert_eq!(reply.try_recv(), Ok(true));
        }
    });
}

#[cfg(debug_assertions)]
#[test]
fn audio_demo_prompt_shows_stop_interval_and_checks_direct_denial() {
    if !kylver_protocol::ipc::broker::scene::audio_demo_requested() {
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "luau_modal::tests::audio_demo_prompt_shows_stop_interval_and_checks_direct_denial",
            ])
            .env("KYLVER_TEST_AUDIO_INSPECTION", "1")
            .output()
            .expect("run test with demo opt-in");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        return;
    }
    let active = ActiveModalState::new();
    let (prompt, mut decision) =
        kylver_services::ConsentPrompt::channel("/usr/bin/test (PID 100)".into());
    assert!(active.open_agent_consent(prompt));
    let mut driver = consent_driver(&active);
    assert!(consent_text(&driver).contains("5 seconds to stop"));
    let button = driver
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .find(|e| e.accessible_name.as_deref() == Some("Deny") && e.role == "button")
        .expect("Deny");
    let [x, y, w, h] = button.visible;
    let (x, y) = (x + w * 0.5, y + h * 0.5);
    driver.on_pointer_move(x, y);
    driver.on_pointer_button(x, y, rune::PointerButton::Primary, false);
    assert!(active.is_open());
    driver.on_pointer_button(x, y, rune::PointerButton::Primary, true);
    driver.on_pointer_button(x, y, rune::PointerButton::Primary, false);
    assert_eq!(decision.try_recv(), Ok(false));
    assert!(!active.is_open());
}

#[test]
fn agent_consent_live_session_renders_details_denies_by_key_and_requires_explicit_click() {
    use kylver_services::{ConsentPrompt, ConsentPurpose};

    for (isolation, badge) in [
        ("sandboxed", "Sandboxed"),
        ("local-unconfined", "Local (unconfined)"),
    ] {
        for key in [Key::Enter, Key::Escape] {
            let active = ActiveModalState::new();
            let (prompt, mut decision) = ConsentPrompt::with_purpose(
                "/usr/bin/agent (PID 4242)".into(),
                ConsentPurpose::LiveSession {
                    isolation: isolation.to_owned(),
                    capabilities: vec!["inspect".into(), "audio.set_muted".into()],
                    duration_s: 120,
                },
            );
            assert!(active.open_agent_consent(prompt));
            let mut driver = consent_driver(&active);
            let copy = consent_text(&driver);
            for phrase in [
                "Allow live agent control?",
                "/usr/bin/agent (PID 4242)",
                badge,
                "Inspect windows and desktop state",
                "Mute or unmute the default audio output",
                "120s",
                "Press Super+Escape or click STOP anytime to revoke.",
                "Deny",
                "Allow for 120s",
                "15 seconds",
            ] {
                assert!(copy.contains(phrase), "{copy}");
            }
            driver.on_keyboard_enter();
            assert!(driver.on_key(KeyEvent::from(key), true, false, &ShellDispatcher::noop()));
            driver
                .step_frame(1. / 60., &ShellDispatcher::noop())
                .expect("key frame");
            assert_eq!(decision.try_recv(), Ok(false));
        }
    }

    let active = ActiveModalState::new();
    let (prompt, mut decision) = ConsentPrompt::with_purpose(
        "/usr/bin/agent (PID 4242)".into(),
        ConsentPurpose::LiveSession {
            isolation: "sandboxed".into(),
            capabilities: vec!["capture".into()],
            duration_s: 60,
        },
    );
    assert!(active.open_agent_consent(prompt));
    let mut driver = consent_driver(&active);
    let button = driver
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .find(|e| e.accessible_name.as_deref() == Some("Allow for 60s") && e.role == "button")
        .expect("Allow");
    let [x, y, w, h] = button.visible;
    let (x, y) = (x + w * 0.5, y + h * 0.5);
    driver.on_pointer_move(x, y);
    driver.on_pointer_button(x, y, rune::PointerButton::Primary, false);
    assert!(decision.try_recv().is_err());
    driver.on_pointer_button(x, y, rune::PointerButton::Primary, true);
    driver.on_pointer_button(x, y, rune::PointerButton::Primary, false);
    assert_eq!(decision.try_recv(), Ok(true));
}
