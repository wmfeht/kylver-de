// SPDX-License-Identifier: MIT

use std::fs;
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};

use kylver_compositor::background_effect::has_pending_blur_region_dirty;
use kylver_core::Action;
use tear_host::Failure;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;
use wayland_protocols::xdg::shell::client::xdg_positioner;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;

use super::client::{
    ConnectedBgClient, ManagerHandle, SurfaceModel, TrackedBareSurface, TrackedLayerSurface,
    TrackedPopup, TrackedSubsurface, TrackedToplevel,
};
use super::region_ref::{RegionPreset, build_wl_region};
use super::{
    BLUR_APP_ID, BackgroundEffectApp, BgEffectAction, RuleMode, SurfaceTarget, ThemeChoice, probes,
    write_theme_file,
};
use kylver_tear_support::wayland::create_shm_buffer;

pub fn apply_action(app: &mut BackgroundEffectApp, action: BgEffectAction) -> Result<(), Failure> {
    match action {
        BgEffectAction::ConnectRegular => connect_regular(app),
        BgEffectAction::DisconnectRegular => disconnect_regular(app),
        BgEffectAction::ConnectSandboxed => connect_sandboxed(app),
        BgEffectAction::DisconnectSandboxed => disconnect_sandboxed(app),
        BgEffectAction::BindExtraManager { sandboxed } => bind_extra_mgr(app, sandboxed),
        BgEffectAction::DestroyExtraManager { sandboxed } => destroy_extra_mgr(app, sandboxed),
        BgEffectAction::ReloadTheme { theme } => reload_theme(app, theme),
        BgEffectAction::SetBlurRule { mode } => set_blur_rule(app, mode),
        BgEffectAction::EnsureToplevel { sandboxed } => ensure_toplevel(app, sandboxed),
        BgEffectAction::DestroyToplevel { sandboxed } => destroy_toplevel(app, sandboxed),
        BgEffectAction::ToggleToplevelFullscreen => toggle_toplevel_fullscreen(app),
        BgEffectAction::ToggleToplevelFocus => toggle_toplevel_focus(app),
        BgEffectAction::EnsurePopup => ensure_popup(app),
        BgEffectAction::DestroyPopup => destroy_popup(app),
        BgEffectAction::EnsureLayer { overlay } => ensure_layer(app, overlay),
        BgEffectAction::DestroyLayer => destroy_layer(app),
        BgEffectAction::EnsureSyncSub => ensure_sync_sub(app),
        BgEffectAction::DestroySyncSub => destroy_sync_sub(app),
        BgEffectAction::EnsureBare => ensure_bare(app),
        BgEffectAction::DestroyBare => destroy_bare(app),
        BgEffectAction::GetEffect {
            target,
            use_extra_mgr,
        } => get_effect(app, target, use_extra_mgr),
        BgEffectAction::SetBlurRegion { target, preset } => set_blur_region(app, target, preset),
        BgEffectAction::CommitSurface { target } => commit_surface(app, target),
        BgEffectAction::DestroyEffect { target } => destroy_effect(app, target),
        BgEffectAction::DestroyAndRecreateEffect { target, preset } => {
            destroy_and_recreate_effect(app, target, preset)
        }
        BgEffectAction::Probe { kind } => probes::run_probe(app, kind),
    }
}

fn connect_regular(app: &mut BackgroundEffectApp) -> Result<(), Failure> {
    if app.regular.is_some() {
        return Ok(());
    }
    let cli = ConnectedBgClient::connect_pair(&mut app.display, app.theme.expected_capability())?;
    app.regular = Some(cli);
    app.pump_all();
    Ok(())
}

fn disconnect_regular(app: &mut BackgroundEffectApp) -> Result<(), Failure> {
    if let Some(mut cli) = app.regular.take() {
        cli.destroy_all_surfaces();
        drop(cli);
        app.sandbox_listener.take();
        app.expect_regular_window_count = 0;
        app.expect_layer_count = 0;
        app.regular_toplevel_fullscreen = false;
        app.regular_toplevel_focused = false;
        app.pump_all();
    }
    Ok(())
}

fn ensure_sandbox_listener(app: &mut BackgroundEffectApp) -> Result<(), Failure> {
    if app.sandbox_listener.is_some() {
        return Ok(());
    }
    let Some(ref creator) = app.regular else {
        return Ok(());
    };
    let Some(ref mgr) = creator.data.sec_ctx_mgr else {
        return Ok(());
    };
    let seq = app.next_listener_seq;
    app.next_listener_seq += 1;
    let sock_path = app.tmp.path().join(format!("bg-sbx-{seq}.sock"));
    let listener = UnixListener::bind(&sock_path)
        .map_err(|e| Failure::assert("sbx-bind", format!("bind sandbox listener: {e}")))?;
    let (close_read, close_write) = UnixStream::pair()
        .map_err(|e| Failure::assert("close-pair", format!("close_fd pair: {e}")))?;
    let sec_ctx = mgr.create_listener(listener.as_fd(), close_read.as_fd(), &creator.qh, ());
    sec_ctx.set_sandbox_engine("flatpak".to_owned());
    sec_ctx.set_app_id(format!("org.kylver.bg.{seq}"));
    sec_ctx.set_instance_id(format!("inst-{seq}"));
    sec_ctx.commit();
    sec_ctx.destroy();
    drop(listener);
    drop(close_read);
    app.sandbox_listener = Some((sock_path, close_write));
    app.pump_all();
    Ok(())
}

fn connect_sandboxed(app: &mut BackgroundEffectApp) -> Result<(), Failure> {
    if app.sandboxed.is_some() {
        return Ok(());
    }
    ensure_sandbox_listener(app)?;
    let Some((ref sock_path, _)) = app.sandbox_listener else {
        return Ok(());
    };
    let stream = UnixStream::connect(sock_path)
        .map_err(|e| Failure::assert("sbx-connect", format!("connect sandbox listener: {e}")))?;
    let cli = ConnectedBgClient::connect_stream(stream, app.theme.expected_capability())?;
    app.sandboxed = Some(cli);
    app.pump_all();
    Ok(())
}

fn disconnect_sandboxed(app: &mut BackgroundEffectApp) -> Result<(), Failure> {
    if let Some(mut cli) = app.sandboxed.take() {
        cli.destroy_all_surfaces();
        drop(cli);
        app.expect_sandboxed_window_count = 0;
        app.pump_all();
    }
    Ok(())
}

fn bind_extra_mgr(app: &mut BackgroundEffectApp, sandboxed: bool) -> Result<(), Failure> {
    let cap = app.theme.expected_capability();
    let cli = if sandboxed {
        app.sandboxed.as_mut()
    } else {
        app.regular.as_mut()
    };
    let Some(cli) = cli else {
        return Ok(());
    };
    let Some((name, version)) = cli.data.bg_global else {
        return Ok(());
    };
    let tag = cli.next_mgr_tag;
    cli.next_mgr_tag += 1;
    let proxy = cli.registry.bind(name, version.min(1), &cli.qh, tag);
    cli.extra_mgrs.push(ManagerHandle {
        tag,
        proxy,
        expected_caps: vec![cap],
    });
    app.pump_all();
    Ok(())
}

fn destroy_extra_mgr(app: &mut BackgroundEffectApp, sandboxed: bool) -> Result<(), Failure> {
    let cli = if sandboxed {
        app.sandboxed.as_mut()
    } else {
        app.regular.as_mut()
    };
    let Some(cli) = cli else {
        return Ok(());
    };
    if let Some(mgr) = cli.extra_mgrs.pop() {
        mgr.proxy.destroy();
        cli.data.mgr_caps.remove(&mgr.tag);
        app.pump_all();
    }
    Ok(())
}

fn reload_theme(app: &mut BackgroundEffectApp, theme: ThemeChoice) -> Result<(), Failure> {
    write_theme_file(&app.theme_path, theme)?;
    let prev_cap = app.theme.expected_capability();
    let _ = app.state.reload_theme();
    app.theme = theme;
    let next_cap = theme.expected_capability();
    if next_cap != prev_cap {
        if let Some(ref mut cli) = app.regular {
            cli.record_broadcast(next_cap);
        }
        if let Some(ref mut cli) = app.sandboxed {
            cli.record_broadcast(next_cap);
        }
    }
    app.pump_all();
    Ok(())
}

fn set_blur_rule(app: &mut BackgroundEffectApp, mode: RuleMode) -> Result<(), Failure> {
    let rule_path = app.rules_dir.join("bg-blur-rule.toml");
    match mode {
        RuleMode::None => {
            let _ = fs::remove_file(&rule_path);
        }
        RuleMode::BlurTrue => write_rule(
            &rule_path,
            "mode = \"compositor\"\nopacity = 1.0\nunfocused_multiplier = 1.0\nblur = true\nfullscreen_exempt = false\n",
        )?,
        RuleMode::BlurFalse => write_rule(
            &rule_path,
            "mode = \"native\"\nblur = false\nfullscreen_exempt = false\n",
        )?,
        RuleMode::BlurUnsetNative => {
            write_rule(&rule_path, "mode = \"native\"\nfullscreen_exempt = false\n")?
        }
        RuleMode::BlurTrueFullscreenExempt => write_rule(
            &rule_path,
            "mode = \"compositor\"\nopacity = 1.0\nunfocused_multiplier = 1.0\nblur = true\nfullscreen_exempt = true\n",
        )?,
    }
    app.state
        .reload_rules_from_dirs(vec![app.rules_dir.clone()], None);
    app.rule_mode = mode;
    app.pump_all();
    Ok(())
}

fn write_rule(path: &std::path::Path, trans_body: &str) -> Result<(), Failure> {
    let body = format!(
        "[rule]\npriority = 10\n\n[match]\napp_id = {{ mode = \"exact\", value = \"{BLUR_APP_ID}\" }}\n\n[transparency]\n{trans_body}"
    );
    fs::write(path, body).map_err(|e| Failure::assert("write-rule", format!("write rule: {e}")))
}

fn ensure_toplevel(app: &mut BackgroundEffectApp, sandboxed: bool) -> Result<(), Failure> {
    let (app_id, tag) = if sandboxed {
        ("sbx-blur-app", 2)
    } else {
        (BLUR_APP_ID, 1)
    };
    let cli = if sandboxed {
        app.sandboxed.as_mut()
    } else {
        app.regular.as_mut()
    };
    let Some(cli) = cli else {
        return Ok(());
    };
    if cli.toplevel.is_some() {
        return Ok(());
    }
    let (Some(comp), Some(shm), Some(wm)) = (
        cli.data.compositor.clone(),
        cli.data.shm.clone(),
        cli.data.wm_base.clone(),
    ) else {
        return Ok(());
    };
    let wl_surface = comp.create_surface(&cli.qh, ());
    let xdg_surface = wm.get_xdg_surface(&wl_surface, &cli.qh, tag);
    let toplevel = xdg_surface.get_toplevel(&cli.qh, ());
    toplevel.set_app_id(app_id.to_owned());
    wl_surface.commit();
    let buffer = create_shm_buffer(&shm, &cli.qh, 200, 160)?;
    cli.toplevel = Some(TrackedToplevel {
        wl_surface,
        xdg_surface,
        toplevel,
        buffer,
        effect: None,
        model: SurfaceModel::new((200, 160), false),
    });
    app.pump_all();
    let cli = if sandboxed {
        app.sandboxed.as_mut()
    } else {
        app.regular.as_mut()
    };
    if let Some(tl) = cli.and_then(|c| c.toplevel.as_ref()) {
        tl.wl_surface.attach(Some(&tl.buffer.buffer), 0, 0);
        tl.wl_surface.commit();
    }
    if sandboxed {
        app.expect_sandboxed_window_count = 1;
    } else {
        app.expect_regular_window_count = 1;
    }
    app.pump_all();
    sync_regular_toplevel_flags(app);
    Ok(())
}

fn destroy_toplevel(app: &mut BackgroundEffectApp, sandboxed: bool) -> Result<(), Failure> {
    let cli = if sandboxed {
        app.sandboxed.as_mut()
    } else {
        app.regular.as_mut()
    };
    let Some(cli) = cli else {
        return Ok(());
    };
    if !sandboxed {
        if let Some(sub) = cli.subsurface.take() {
            sub.destroy();
        }
        if let Some(popup) = cli.popup.take() {
            popup.destroy();
        }
    }
    if let Some(tl) = cli.toplevel.take() {
        tl.destroy();
        if sandboxed {
            app.expect_sandboxed_window_count = 0;
        } else {
            app.expect_regular_window_count = 0;
            app.regular_toplevel_fullscreen = false;
            app.regular_toplevel_focused = false;
        }
        app.pump_all();
    }
    Ok(())
}

fn sync_regular_toplevel_flags(app: &mut BackgroundEffectApp) {
    if let Some(win_id) = app.state.find_window_by_app_id(BLUR_APP_ID) {
        app.regular_toplevel_fullscreen =
            app.state.core.window(win_id).is_some_and(|w| w.fullscreen);
        app.regular_toplevel_focused = app.state.core.focused_window() == Some(win_id);
    } else {
        app.regular_toplevel_fullscreen = false;
        app.regular_toplevel_focused = false;
    }
}

fn toggle_toplevel_fullscreen(app: &mut BackgroundEffectApp) -> Result<(), Failure> {
    let Some(win_id) = app.state.find_window_by_app_id(BLUR_APP_ID) else {
        return Ok(());
    };
    let _ = app.state.focus_window(win_id);
    app.state.dispatch(Action::ToggleFullscreen);
    app.pump_all();
    sync_regular_toplevel_flags(app);
    Ok(())
}

fn toggle_toplevel_focus(app: &mut BackgroundEffectApp) -> Result<(), Failure> {
    let Some(win_id) = app.state.find_window_by_app_id(BLUR_APP_ID) else {
        return Ok(());
    };
    if app.state.core.focused_window() == Some(win_id) {
        if let Some(sbx_id) = app.state.find_window_by_app_id("sbx-blur-app") {
            let _ = app.state.focus_window(sbx_id);
        } else {
            app.state.dispatch(Action::FocusNext);
        }
    } else {
        let _ = app.state.focus_window(win_id);
    }
    app.pump_all();
    sync_regular_toplevel_flags(app);
    Ok(())
}

fn ensure_popup(app: &mut BackgroundEffectApp) -> Result<(), Failure> {
    let Some(cli) = app.regular.as_mut() else {
        return Ok(());
    };
    if cli.popup.is_some() {
        return Ok(());
    }
    let Some(ref tl) = cli.toplevel else {
        return Ok(());
    };
    let (Some(comp), Some(shm), Some(wm)) = (
        cli.data.compositor.clone(),
        cli.data.shm.clone(),
        cli.data.wm_base.clone(),
    ) else {
        return Ok(());
    };
    let positioner = wm.create_positioner(&cli.qh, ());
    positioner.set_size(120, 80);
    positioner.set_anchor_rect(10, 10, 40, 20);
    positioner.set_anchor(xdg_positioner::Anchor::BottomLeft);
    positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
    let wl_surface = comp.create_surface(&cli.qh, ());
    let xdg_surface = wm.get_xdg_surface(&wl_surface, &cli.qh, 10);
    let popup = xdg_surface.get_popup(Some(&tl.xdg_surface), &positioner, &cli.qh, 10);
    wl_surface.commit();
    let buffer = create_shm_buffer(&shm, &cli.qh, 120, 80)?;
    cli.popup = Some(TrackedPopup {
        wl_surface,
        xdg_surface,
        popup,
        positioner,
        buffer,
        effect: None,
        model: SurfaceModel::new((120, 80), false),
    });
    app.pump_all();
    if let Some(p) = app.regular.as_ref().and_then(|c| c.popup.as_ref()) {
        p.wl_surface.attach(Some(&p.buffer.buffer), 0, 0);
        p.wl_surface.commit();
    }
    app.pump_all();
    Ok(())
}

fn destroy_popup(app: &mut BackgroundEffectApp) -> Result<(), Failure> {
    if let Some(popup) = app.regular.as_mut().and_then(|c| c.popup.take()) {
        popup.destroy();
        app.pump_all();
    }
    Ok(())
}

fn ensure_layer(app: &mut BackgroundEffectApp, overlay: bool) -> Result<(), Failure> {
    let Some(cli) = app.regular.as_mut() else {
        return Ok(());
    };
    if cli.layer.is_some() {
        return Ok(());
    }
    let (Some(comp), Some(shm), Some(ls)) = (
        cli.data.compositor.clone(),
        cli.data.shm.clone(),
        cli.data.layer_shell.clone(),
    ) else {
        return Ok(());
    };
    let layer_level = if overlay { Layer::Overlay } else { Layer::Top };
    let wl_surface = comp.create_surface(&cli.qh, ());
    let layer_surface = ls.get_layer_surface(
        &wl_surface,
        None,
        layer_level,
        "tear-bg-layer".to_owned(),
        &cli.qh,
        1,
    );
    layer_surface.set_size(200, 160);
    wl_surface.commit();
    let buffer = create_shm_buffer(&shm, &cli.qh, 200, 160)?;
    cli.layer = Some(TrackedLayerSurface {
        wl_surface,
        layer_surface,
        buffer,
        effect: None,
        overlay,
        model: SurfaceModel::new((200, 160), false),
    });
    app.pump_all();
    if let Some(l) = app.regular.as_ref().and_then(|c| c.layer.as_ref()) {
        l.wl_surface.attach(Some(&l.buffer.buffer), 0, 0);
        l.wl_surface.commit();
    }
    app.expect_layer_count = 1;
    app.pump_all();
    Ok(())
}

fn destroy_layer(app: &mut BackgroundEffectApp) -> Result<(), Failure> {
    if let Some(layer) = app.regular.as_mut().and_then(|c| c.layer.take()) {
        layer.destroy();
        app.expect_layer_count = 0;
        app.pump_all();
    }
    Ok(())
}

fn ensure_sync_sub(app: &mut BackgroundEffectApp) -> Result<(), Failure> {
    let Some(cli) = app.regular.as_mut() else {
        return Ok(());
    };
    if cli.subsurface.is_some() {
        return Ok(());
    }
    let Some(ref mut tl) = cli.toplevel else {
        return Ok(());
    };
    let (Some(comp), Some(shm), Some(subcomp)) = (
        cli.data.compositor.clone(),
        cli.data.shm.clone(),
        cli.data.subcompositor.clone(),
    ) else {
        return Ok(());
    };
    let wl_surface = comp.create_surface(&cli.qh, ());
    let subsurface = subcomp.get_subsurface(&wl_surface, &tl.wl_surface, &cli.qh, ());
    subsurface.set_sync();
    subsurface.set_position(10, 10);
    let buffer = create_shm_buffer(&shm, &cli.qh, 80, 60)?;
    wl_surface.attach(Some(&buffer.buffer), 0, 0);
    wl_surface.commit();
    tl.wl_surface.commit();
    tl.model.committed_preset = tl.model.pending_preset;
    cli.subsurface = Some(TrackedSubsurface {
        wl_surface,
        subsurface,
        buffer,
        effect: None,
        model: SurfaceModel::new((80, 60), true),
    });
    app.pump_all();
    Ok(())
}

fn destroy_sync_sub(app: &mut BackgroundEffectApp) -> Result<(), Failure> {
    if let Some(sub) = app.regular.as_mut().and_then(|c| c.subsurface.take()) {
        sub.destroy();
        if let Some(tl) = app.regular.as_mut().and_then(|c| c.toplevel.as_mut()) {
            tl.wl_surface.commit();
            tl.model.committed_preset = tl.model.pending_preset;
        }
        app.pump_all();
    }
    Ok(())
}

fn ensure_bare(app: &mut BackgroundEffectApp) -> Result<(), Failure> {
    let Some(cli) = app.regular.as_mut() else {
        return Ok(());
    };
    if cli.bare.is_some() {
        return Ok(());
    }
    let (Some(comp), Some(shm)) = (cli.data.compositor.clone(), cli.data.shm.clone()) else {
        return Ok(());
    };
    let wl_surface = comp.create_surface(&cli.qh, ());
    let buffer = create_shm_buffer(&shm, &cli.qh, 100, 80)?;
    wl_surface.attach(Some(&buffer.buffer), 0, 0);
    wl_surface.commit();
    cli.bare = Some(TrackedBareSurface {
        wl_surface,
        buffer,
        effect: None,
        model: SurfaceModel::new((100, 80), false),
    });
    app.pump_all();
    Ok(())
}

fn destroy_bare(app: &mut BackgroundEffectApp) -> Result<(), Failure> {
    if let Some(bare) = app.regular.as_mut().and_then(|c| c.bare.take()) {
        bare.destroy();
        app.pump_all();
    }
    Ok(())
}

struct TargetRefs<'a> {
    surface: &'a WlSurface,
    effect: &'a mut Option<ExtBackgroundEffectSurfaceV1>,
    model: &'a mut SurfaceModel,
}

fn target_refs(cli: &mut ConnectedBgClient, target: SurfaceTarget) -> Option<TargetRefs<'_>> {
    match target {
        SurfaceTarget::RegularToplevel | SurfaceTarget::SandboxedToplevel => {
            let tl = cli.toplevel.as_mut()?;
            Some(TargetRefs {
                surface: &tl.wl_surface,
                effect: &mut tl.effect,
                model: &mut tl.model,
            })
        }
        SurfaceTarget::RegularPopup => {
            let p = cli.popup.as_mut()?;
            Some(TargetRefs {
                surface: &p.wl_surface,
                effect: &mut p.effect,
                model: &mut p.model,
            })
        }
        SurfaceTarget::RegularLayer => {
            let l = cli.layer.as_mut()?;
            Some(TargetRefs {
                surface: &l.wl_surface,
                effect: &mut l.effect,
                model: &mut l.model,
            })
        }
        SurfaceTarget::RegularSyncSub => {
            let s = cli.subsurface.as_mut()?;
            Some(TargetRefs {
                surface: &s.wl_surface,
                effect: &mut s.effect,
                model: &mut s.model,
            })
        }
        SurfaceTarget::RegularBare => {
            let b = cli.bare.as_mut()?;
            Some(TargetRefs {
                surface: &b.wl_surface,
                effect: &mut b.effect,
                model: &mut b.model,
            })
        }
    }
}

fn client_for_target(
    app: &mut BackgroundEffectApp,
    target: SurfaceTarget,
) -> Option<&mut ConnectedBgClient> {
    if target == SurfaceTarget::SandboxedToplevel {
        app.sandboxed.as_mut()
    } else {
        app.regular.as_mut()
    }
}

fn get_effect(
    app: &mut BackgroundEffectApp,
    target: SurfaceTarget,
    use_extra_mgr: bool,
) -> Result<(), Failure> {
    let Some(cli) = client_for_target(app, target) else {
        return Ok(());
    };
    let mgr = if use_extra_mgr {
        cli.extra_mgrs.last().map(|m| m.proxy.clone())
    } else {
        cli.data.bg_mgr.clone()
    };
    let Some(mgr) = mgr else {
        return Ok(());
    };
    let qh = cli.qh.clone();
    let Some(refs) = target_refs(cli, target) else {
        return Ok(());
    };
    if refs.effect.is_some() {
        return Ok(());
    }
    let effect = mgr.get_background_effect(refs.surface, &qh, ());
    *refs.effect = Some(effect);
    refs.model.has_effect = true;
    app.pump_all();
    Ok(())
}

fn apply_preset_with_copy_semantics(
    comp: &wayland_client::protocol::wl_compositor::WlCompositor,
    qh: &wayland_client::QueueHandle<super::client::BgClientData>,
    effect: &ExtBackgroundEffectSurfaceV1,
    preset: RegionPreset,
) {
    match build_wl_region(comp, qh, preset) {
        Some(region) => {
            effect.set_blur_region(Some(&region));
            region.add(0, 0, 200, 160);
            region.destroy();
        }
        None => effect.set_blur_region(None),
    }
}

fn stored_preset(preset: RegionPreset) -> Option<RegionPreset> {
    if matches!(preset, RegionPreset::None | RegionPreset::EmptyRegion) {
        None
    } else {
        Some(preset)
    }
}

fn set_blur_region(
    app: &mut BackgroundEffectApp,
    target: SurfaceTarget,
    preset: RegionPreset,
) -> Result<(), Failure> {
    let Some(cli) = client_for_target(app, target) else {
        return Ok(());
    };
    let Some(comp) = cli.data.compositor.clone() else {
        return Ok(());
    };
    let qh = cli.qh.clone();
    let Some(refs) = target_refs(cli, target) else {
        return Ok(());
    };
    let Some(effect) = refs.effect.as_ref() else {
        return Ok(());
    };
    apply_preset_with_copy_semantics(&comp, &qh, effect, preset);
    refs.model.pending_preset = stored_preset(preset);
    app.pump_all();
    Ok(())
}

fn commit_surface(app: &mut BackgroundEffectApp, target: SurfaceTarget) -> Result<(), Failure> {
    let display_handle = app.display.handle();
    let (dirty_before, is_sync_sub) = {
        let Some(cli) = client_for_target(app, target) else {
            return Ok(());
        };
        let srv_client = cli.server_client.clone();
        let Some(refs) = target_refs(cli, target) else {
            return Ok(());
        };
        let is_sync = refs.model.is_sync_subsurface;
        let expected_dirty = if is_sync {
            false
        } else {
            refs.model.effective_pending_differs()
        };
        let srv_dirty = srv_client.as_ref().and_then(|sc| {
            use wayland_client::Proxy;
            sc.object_from_protocol_id::<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>(
                &display_handle,
                refs.surface.id().protocol_id(),
            )
            .ok()
        }).map(|srv| smithay::wayland::compositor::with_states(&srv, has_pending_blur_region_dirty));
        if expected_dirty && srv_dirty == Some(false) {
            return Err(Failure::assert(
                "blur-dirty-flag",
                format!(
                    "expected has_pending_blur_region_dirty=true before commit on {target:?} (pending={:?}, current={:?})",
                    refs.model.pending_preset, refs.model.committed_preset
                ),
            ));
        }
        refs.surface.commit();
        if is_sync {
            refs.model.queued_commits.push(refs.model.pending_preset);
        } else {
            refs.model.committed_preset = refs.model.pending_preset;
        }
        (expected_dirty, is_sync)
    };
    let mut sub_dirty = false;
    if target == SurfaceTarget::RegularToplevel
        && let Some(sub) = app.regular.as_mut().and_then(|c| c.subsurface.as_mut())
        && let Some(last) = sub.model.queued_commits.pop()
    {
        sub.model.queued_commits.clear();
        sub_dirty = sub.model.committed_preset != last;
        sub.model.committed_preset = last;
    }
    let is_visible_target = match target {
        SurfaceTarget::RegularBare => false,
        SurfaceTarget::RegularLayer => app
            .regular
            .as_ref()
            .and_then(|c| c.layer.as_ref())
            .is_some_and(|l| l.overlay || !app.regular_toplevel_fullscreen),
        SurfaceTarget::SandboxedToplevel => !app.regular_toplevel_fullscreen,
        SurfaceTarget::RegularToplevel
        | SurfaceTarget::RegularPopup
        | SurfaceTarget::RegularSyncSub => true,
    };
    let expect_redraw = ((dirty_before && !is_sync_sub) || sub_dirty) && is_visible_target;
    if expect_redraw {
        app.state.needs_redraw = false;
    }
    app.pump_all();
    if expect_redraw && !app.state.needs_redraw {
        return Err(Failure::assert(
            "blur-commit-redraw",
            format!(
                "commit changing blur region on {target:?} did not set needs_redraw (sub_dirty={sub_dirty})"
            ),
        ));
    }
    Ok(())
}

fn destroy_effect(app: &mut BackgroundEffectApp, target: SurfaceTarget) -> Result<(), Failure> {
    let Some(cli) = client_for_target(app, target) else {
        return Ok(());
    };
    let Some(refs) = target_refs(cli, target) else {
        return Ok(());
    };
    if let Some(effect) = refs.effect.take() {
        effect.destroy();
        refs.model.has_effect = false;
        refs.model.pending_preset = None;
        app.pump_all();
    }
    Ok(())
}

fn destroy_and_recreate_effect(
    app: &mut BackgroundEffectApp,
    target: SurfaceTarget,
    preset: RegionPreset,
) -> Result<(), Failure> {
    let Some(cli) = client_for_target(app, target) else {
        return Ok(());
    };
    let (Some(comp), Some(mgr)) = (cli.data.compositor.clone(), cli.data.bg_mgr.clone()) else {
        return Ok(());
    };
    let qh = cli.qh.clone();
    let Some(refs) = target_refs(cli, target) else {
        return Ok(());
    };
    let Some(old) = refs.effect.take() else {
        return Ok(());
    };
    old.destroy();
    let next = mgr.get_background_effect(refs.surface, &qh, ());
    if preset != RegionPreset::None {
        apply_preset_with_copy_semantics(&comp, &qh, &next, preset);
        refs.model.pending_preset = stored_preset(preset);
    } else {
        refs.model.pending_preset = None;
    }
    *refs.effect = Some(next);
    refs.model.has_effect = true;
    app.pump_all();
    Ok(())
}
