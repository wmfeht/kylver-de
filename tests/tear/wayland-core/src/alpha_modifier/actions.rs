// SPDX-License-Identifier: MIT

use std::fs;
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};

use kylver_compositor::alpha_modifier::has_pending_alpha_modifier_dirty;
use kylver_core::Action;
use smithay::wayland::compositor::with_states;
use tear_host::Failure;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::wp::alpha_modifier::v1::client::wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1;
use wayland_protocols::xdg::shell::client::xdg_positioner;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;

use super::client::{
    ConnectedAlphaClient, FactorPreset, QueuedSubCommit, SurfaceModel, TrackedBareSurface,
    TrackedLayerSurface, TrackedPopup, TrackedSubsurface, TrackedToplevel,
};
use super::{
    ALPHA_APP_ID, AlphaModifierAction, AlphaModifierApp, RuleMode, SBX_ALPHA_APP_ID, SurfaceTarget,
    probes,
};
use kylver_tear_support::wayland::create_shm_buffer;

pub fn apply_action(
    app: &mut AlphaModifierApp,
    action: AlphaModifierAction,
) -> Result<(), Failure> {
    match action {
        AlphaModifierAction::ConnectRegular => connect_regular(app),
        AlphaModifierAction::DisconnectRegular => disconnect_regular(app),
        AlphaModifierAction::ConnectSandboxed => connect_sandboxed(app),
        AlphaModifierAction::DisconnectSandboxed => disconnect_sandboxed(app),
        AlphaModifierAction::BindExtraManager { sandboxed } => bind_extra_mgr(app, sandboxed),
        AlphaModifierAction::DestroyExtraManager { sandboxed } => destroy_extra_mgr(app, sandboxed),
        AlphaModifierAction::SetOpacityRule { mode } => set_opacity_rule(app, mode),
        AlphaModifierAction::EnsureToplevel { sandboxed } => ensure_toplevel(app, sandboxed),
        AlphaModifierAction::DestroyToplevel { sandboxed } => destroy_toplevel(app, sandboxed),
        AlphaModifierAction::ToggleToplevelFullscreen => toggle_toplevel_fullscreen(app),
        AlphaModifierAction::ToggleToplevelFocus => toggle_toplevel_focus(app),
        AlphaModifierAction::EnsurePopup => ensure_popup(app),
        AlphaModifierAction::DestroyPopup => destroy_popup(app),
        AlphaModifierAction::EnsureLayer { overlay } => ensure_layer(app, overlay),
        AlphaModifierAction::DestroyLayer => destroy_layer(app),
        AlphaModifierAction::EnsureSyncSub { mapped } => ensure_sync_sub(app, mapped),
        AlphaModifierAction::DestroySyncSub => destroy_sync_sub(app),
        AlphaModifierAction::ToggleSubsurfaceSync => toggle_subsurface_sync(app),
        AlphaModifierAction::SetSubsurfaceMapped { mapped } => set_subsurface_mapped(app, mapped),
        AlphaModifierAction::EnsureBare => ensure_bare(app),
        AlphaModifierAction::DestroyBare => destroy_bare(app),
        AlphaModifierAction::GetAlphaSurface {
            target,
            use_extra_mgr,
        } => get_alpha_surface(app, target, use_extra_mgr),
        AlphaModifierAction::SetMultiplier { target, preset } => {
            set_multiplier(app, target, preset)
        }
        AlphaModifierAction::CommitSurface { target } => commit_surface(app, target),
        AlphaModifierAction::DestroyAlpha { target } => destroy_alpha(app, target),
        AlphaModifierAction::DestroyAndRecreateAlpha { target, preset } => {
            destroy_and_recreate_alpha(app, target, preset)
        }
        AlphaModifierAction::Probe { kind } => probes::run_probe(app, kind),
    }
}

fn connect_regular(app: &mut AlphaModifierApp) -> Result<(), Failure> {
    if app.regular.is_some() {
        return Ok(());
    }
    let cli = ConnectedAlphaClient::connect_pair(&mut app.display)?;
    app.regular = Some(cli);
    app.pump_all();
    Ok(())
}

fn disconnect_regular(app: &mut AlphaModifierApp) -> Result<(), Failure> {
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

fn ensure_sandbox_listener(app: &mut AlphaModifierApp) -> Result<(), Failure> {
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
    let sock_path = app.tmp.path().join(format!("alpha-sbx-{seq}.sock"));
    let listener = UnixListener::bind(&sock_path)
        .map_err(|e| Failure::assert("sbx-bind", format!("bind sandbox listener: {e}")))?;
    let (close_read, close_write) = UnixStream::pair()
        .map_err(|e| Failure::assert("close-pair", format!("close_fd pair: {e}")))?;
    let sec_ctx = mgr.create_listener(listener.as_fd(), close_read.as_fd(), &creator.qh, ());
    sec_ctx.set_sandbox_engine("flatpak".to_owned());
    sec_ctx.set_app_id(format!("org.kylver.alpha.{seq}"));
    sec_ctx.set_instance_id(format!("inst-{seq}"));
    sec_ctx.commit();
    sec_ctx.destroy();
    drop(listener);
    drop(close_read);
    app.sandbox_listener = Some((sock_path, close_write));
    app.pump_all();
    Ok(())
}

fn connect_sandboxed(app: &mut AlphaModifierApp) -> Result<(), Failure> {
    if app.sandboxed.is_some() {
        return Ok(());
    }
    ensure_sandbox_listener(app)?;
    let Some((ref sock_path, _)) = app.sandbox_listener else {
        return Ok(());
    };
    let stream = UnixStream::connect(sock_path)
        .map_err(|e| Failure::assert("sbx-connect", format!("connect sandbox listener: {e}")))?;
    let cli = ConnectedAlphaClient::connect_stream(stream)?;
    app.sandboxed = Some(cli);
    app.pump_all();
    Ok(())
}

fn disconnect_sandboxed(app: &mut AlphaModifierApp) -> Result<(), Failure> {
    if let Some(mut cli) = app.sandboxed.take() {
        cli.destroy_all_surfaces();
        drop(cli);
        app.expect_sandboxed_window_count = 0;
        app.pump_all();
    }
    Ok(())
}

fn bind_extra_mgr(app: &mut AlphaModifierApp, sandboxed: bool) -> Result<(), Failure> {
    let cli = if sandboxed {
        app.sandboxed.as_mut()
    } else {
        app.regular.as_mut()
    };
    let Some(cli) = cli else {
        return Ok(());
    };
    let Some((name, version)) = cli.data.alpha_global else {
        return Ok(());
    };
    let proxy = cli.registry.bind(name, version.min(1), &cli.qh, ());
    cli.extra_mgrs.push(proxy);
    app.pump_all();
    Ok(())
}

fn destroy_extra_mgr(app: &mut AlphaModifierApp, sandboxed: bool) -> Result<(), Failure> {
    let cli = if sandboxed {
        app.sandboxed.as_mut()
    } else {
        app.regular.as_mut()
    };
    let Some(cli) = cli else {
        return Ok(());
    };
    if let Some(mgr) = cli.extra_mgrs.pop() {
        mgr.destroy();
        app.pump_all();
    }
    Ok(())
}

fn set_opacity_rule(app: &mut AlphaModifierApp, mode: RuleMode) -> Result<(), Failure> {
    let rule_path = app.rules_dir.join("alpha-opacity-rule.toml");
    match mode {
        RuleMode::None => {
            let _ = fs::remove_file(&rule_path);
        }
        RuleMode::CompositorOpaque => write_rule(
            &rule_path,
            "mode = \"compositor\"\nopacity = 1.0\nunfocused_multiplier = 1.0\nfullscreen_exempt = false\n",
        )?,
        RuleMode::CompositorTranslucent => write_rule(
            &rule_path,
            "mode = \"compositor\"\nopacity = 0.75\nunfocused_multiplier = 1.0\nfullscreen_exempt = false\n",
        )?,
        RuleMode::Native => {
            write_rule(&rule_path, "mode = \"native\"\nfullscreen_exempt = false\n")?
        }
        RuleMode::CompositorOpaqueFullscreenExempt => write_rule(
            &rule_path,
            "mode = \"compositor\"\nopacity = 1.0\nunfocused_multiplier = 1.0\nfullscreen_exempt = true\n",
        )?,
        RuleMode::CompositorTranslucentFullscreenExempt => write_rule(
            &rule_path,
            "mode = \"compositor\"\nopacity = 0.75\nunfocused_multiplier = 1.0\nfullscreen_exempt = true\n",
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
        "[rule]\npriority = 10\n\n[match]\napp_id = {{ mode = \"exact\", value = \"{ALPHA_APP_ID}\" }}\n\n[transparency]\n{trans_body}"
    );
    fs::write(path, body).map_err(|e| Failure::assert("write-rule", format!("write rule: {e}")))
}

fn ensure_toplevel(app: &mut AlphaModifierApp, sandboxed: bool) -> Result<(), Failure> {
    let (app_id, tag) = if sandboxed {
        (SBX_ALPHA_APP_ID, 2)
    } else {
        (ALPHA_APP_ID, 1)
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
        alpha: None,
        model: SurfaceModel::new(true, false),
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

fn destroy_toplevel(app: &mut AlphaModifierApp, sandboxed: bool) -> Result<(), Failure> {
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

fn sync_regular_toplevel_flags(app: &mut AlphaModifierApp) {
    if let Some(win_id) = app.state.find_window_by_app_id(ALPHA_APP_ID) {
        app.regular_toplevel_fullscreen =
            app.state.core.window(win_id).is_some_and(|w| w.fullscreen);
        app.regular_toplevel_focused = app.state.core.focused_window() == Some(win_id);
    } else {
        app.regular_toplevel_fullscreen = false;
        app.regular_toplevel_focused = false;
    }
}

fn toggle_toplevel_fullscreen(app: &mut AlphaModifierApp) -> Result<(), Failure> {
    let Some(win_id) = app.state.find_window_by_app_id(ALPHA_APP_ID) else {
        return Ok(());
    };
    let _ = app.state.focus_window(win_id);
    app.state.dispatch(Action::ToggleFullscreen);
    app.pump_all();
    sync_regular_toplevel_flags(app);
    Ok(())
}

fn toggle_toplevel_focus(app: &mut AlphaModifierApp) -> Result<(), Failure> {
    let Some(win_id) = app.state.find_window_by_app_id(ALPHA_APP_ID) else {
        return Ok(());
    };
    if app.state.core.focused_window() == Some(win_id) {
        if let Some(sbx_id) = app.state.find_window_by_app_id(SBX_ALPHA_APP_ID) {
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

fn ensure_popup(app: &mut AlphaModifierApp) -> Result<(), Failure> {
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
        alpha: None,
        model: SurfaceModel::new(true, false),
    });
    app.pump_all();
    if let Some(p) = app.regular.as_ref().and_then(|c| c.popup.as_ref()) {
        p.wl_surface.attach(Some(&p.buffer.buffer), 0, 0);
        p.wl_surface.commit();
    }
    app.pump_all();
    Ok(())
}

fn destroy_popup(app: &mut AlphaModifierApp) -> Result<(), Failure> {
    if let Some(popup) = app.regular.as_mut().and_then(|c| c.popup.take()) {
        popup.destroy();
        app.pump_all();
    }
    Ok(())
}

fn ensure_layer(app: &mut AlphaModifierApp, overlay: bool) -> Result<(), Failure> {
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
        "tear-alpha-layer".to_owned(),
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
        alpha: None,
        overlay,
        model: SurfaceModel::new(true, false),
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

fn destroy_layer(app: &mut AlphaModifierApp) -> Result<(), Failure> {
    if let Some(layer) = app.regular.as_mut().and_then(|c| c.layer.take()) {
        layer.destroy();
        app.expect_layer_count = 0;
        app.pump_all();
    }
    Ok(())
}

fn ensure_sync_sub(app: &mut AlphaModifierApp, mapped: bool) -> Result<(), Failure> {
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
    if mapped {
        wl_surface.attach(Some(&buffer.buffer), 0, 0);
    }
    wl_surface.commit();
    tl.wl_surface.commit();
    tl.model.committed_factor = tl.model.pending_factor;
    cli.subsurface = Some(TrackedSubsurface {
        wl_surface,
        subsurface,
        buffer,
        alpha: None,
        model: SurfaceModel::new(mapped, true),
    });
    app.pump_all();
    Ok(())
}

fn destroy_sync_sub(app: &mut AlphaModifierApp) -> Result<(), Failure> {
    if let Some(sub) = app.regular.as_mut().and_then(|c| c.subsurface.take()) {
        sub.destroy();
        if let Some(tl) = app.regular.as_mut().and_then(|c| c.toplevel.as_mut()) {
            tl.wl_surface.commit();
            tl.model.committed_factor = tl.model.pending_factor;
        }
        app.pump_all();
    }
    Ok(())
}

fn toggle_subsurface_sync(app: &mut AlphaModifierApp) -> Result<(), Failure> {
    let Some(sub) = app.regular.as_mut().and_then(|c| c.subsurface.as_mut()) else {
        return Ok(());
    };
    if !sub.model.queued_commits.is_empty() {
        return Ok(());
    }
    if sub.model.is_sync_subsurface {
        sub.subsurface.set_desync();
        sub.model.is_sync_subsurface = false;
    } else {
        sub.subsurface.set_sync();
        sub.model.is_sync_subsurface = true;
    }
    app.pump_all();
    Ok(())
}

fn set_subsurface_mapped(app: &mut AlphaModifierApp, mapped: bool) -> Result<(), Failure> {
    let Some(sub) = app.regular.as_mut().and_then(|c| c.subsurface.as_mut()) else {
        return Ok(());
    };
    if mapped {
        sub.wl_surface.attach(Some(&sub.buffer.buffer), 0, 0);
    } else {
        sub.wl_surface.attach(None, 0, 0);
    }
    sub.model.pending_mapped = mapped;
    // Commit immediately so Smithay's commit_sync_surface_tree cannot commit an
    // uncommitted wl_surface.attach during a later parent commit.
    commit_surface(app, SurfaceTarget::RegularSyncSub)
}

fn ensure_bare(app: &mut AlphaModifierApp) -> Result<(), Failure> {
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
        alpha: None,
        model: SurfaceModel::new(true, false),
    });
    app.pump_all();
    Ok(())
}

fn destroy_bare(app: &mut AlphaModifierApp) -> Result<(), Failure> {
    if let Some(bare) = app.regular.as_mut().and_then(|c| c.bare.take()) {
        bare.destroy();
        app.pump_all();
    }
    Ok(())
}

struct TargetRefs<'a> {
    surface: &'a WlSurface,
    alpha: &'a mut Option<WpAlphaModifierSurfaceV1>,
    model: &'a mut SurfaceModel,
}

fn target_refs(cli: &mut ConnectedAlphaClient, target: SurfaceTarget) -> Option<TargetRefs<'_>> {
    match target {
        SurfaceTarget::RegularToplevel | SurfaceTarget::SandboxedToplevel => {
            let tl = cli.toplevel.as_mut()?;
            Some(TargetRefs {
                surface: &tl.wl_surface,
                alpha: &mut tl.alpha,
                model: &mut tl.model,
            })
        }
        SurfaceTarget::RegularPopup => {
            let p = cli.popup.as_mut()?;
            Some(TargetRefs {
                surface: &p.wl_surface,
                alpha: &mut p.alpha,
                model: &mut p.model,
            })
        }
        SurfaceTarget::RegularLayer => {
            let l = cli.layer.as_mut()?;
            Some(TargetRefs {
                surface: &l.wl_surface,
                alpha: &mut l.alpha,
                model: &mut l.model,
            })
        }
        SurfaceTarget::RegularSyncSub => {
            let s = cli.subsurface.as_mut()?;
            Some(TargetRefs {
                surface: &s.wl_surface,
                alpha: &mut s.alpha,
                model: &mut s.model,
            })
        }
        SurfaceTarget::RegularBare => {
            let b = cli.bare.as_mut()?;
            Some(TargetRefs {
                surface: &b.wl_surface,
                alpha: &mut b.alpha,
                model: &mut b.model,
            })
        }
    }
}

fn client_for_target(
    app: &mut AlphaModifierApp,
    target: SurfaceTarget,
) -> Option<&mut ConnectedAlphaClient> {
    if target == SurfaceTarget::SandboxedToplevel {
        app.sandboxed.as_mut()
    } else {
        app.regular.as_mut()
    }
}

fn get_alpha_surface(
    app: &mut AlphaModifierApp,
    target: SurfaceTarget,
    use_extra_mgr: bool,
) -> Result<(), Failure> {
    let Some(cli) = client_for_target(app, target) else {
        return Ok(());
    };
    let mgr = if use_extra_mgr {
        cli.extra_mgrs.last().cloned()
    } else {
        cli.data.alpha_mgr.clone()
    };
    let Some(mgr) = mgr else {
        return Ok(());
    };
    let qh = cli.qh.clone();
    let Some(refs) = target_refs(cli, target) else {
        return Ok(());
    };
    if refs.alpha.is_some() {
        return Ok(());
    }
    let alpha = mgr.get_surface(refs.surface, &qh, ());
    *refs.alpha = Some(alpha);
    refs.model.has_modifier = true;
    app.pump_all();
    Ok(())
}

fn set_multiplier(
    app: &mut AlphaModifierApp,
    target: SurfaceTarget,
    preset: FactorPreset,
) -> Result<(), Failure> {
    let Some(factor) = preset.raw_arg() else {
        return Ok(());
    };
    let Some(cli) = client_for_target(app, target) else {
        return Ok(());
    };
    let Some(refs) = target_refs(cli, target) else {
        return Ok(());
    };
    let Some(alpha) = refs.alpha.as_ref() else {
        return Ok(());
    };
    alpha.set_multiplier(factor);
    refs.model.pending_factor = Some(factor);
    app.pump_all();
    Ok(())
}

fn check_dirty_flag_before_commit(
    app: &mut AlphaModifierApp,
    target: SurfaceTarget,
) -> Result<(bool, bool, bool), Failure> {
    let dh = app.display.handle();
    let Some(cli) = client_for_target(app, target) else {
        return Ok((false, false, false));
    };
    let srv_client = cli.server_client.clone();
    let Some(refs) = target_refs(cli, target) else {
        return Ok((false, false, false));
    };
    let is_sync = refs.model.is_sync_subsurface;
    let expected_alpha_dirty = refs.model.pending_alpha_differs();
    let mapped_dirty = refs.model.pending_mapped != refs.model.committed_mapped;
    if let Some(sc) = srv_client.as_ref()
        && let Ok(srv) = sc.object_from_protocol_id::<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>(
            &dh,
            wayland_client::Proxy::id(refs.surface).protocol_id(),
        )
    {
        let actual_dirty = with_states(&srv, has_pending_alpha_modifier_dirty);
        if actual_dirty != expected_alpha_dirty {
            return Err(Failure::assert(
                "alpha-dirty-flag",
                format!(
                    "{target:?}: expected has_pending_alpha_modifier_dirty={expected_alpha_dirty}, got {actual_dirty} (pending={:?}, committed={:?})",
                    refs.model.pending_factor, refs.model.committed_factor
                ),
            ));
        }
    }
    refs.surface.commit();
    if is_sync {
        refs.model.queued_commits.push(QueuedSubCommit {
            factor: refs.model.pending_factor,
            mapped: refs.model.pending_mapped,
        });
    } else {
        refs.model.committed_factor = refs.model.pending_factor;
        refs.model.committed_mapped = refs.model.pending_mapped;
    }
    Ok((expected_alpha_dirty || mapped_dirty, is_sync, true))
}

fn flush_sync_sub_on_parent_commit(app: &mut AlphaModifierApp) -> bool {
    let Some(sub) = app.regular.as_mut().and_then(|c| c.subsurface.as_mut()) else {
        return false;
    };
    if !sub.model.is_sync_subsurface || sub.model.queued_commits.is_empty() {
        return false;
    }
    let prev_factor = sub.model.committed_factor.unwrap_or(u32::MAX);
    let prev_mapped = sub.model.committed_mapped;
    let any_dirty = sub
        .model
        .queued_commits
        .iter()
        .any(|q| q.factor.unwrap_or(u32::MAX) != prev_factor || q.mapped != prev_mapped);
    if let Some(last) = sub.model.queued_commits.pop() {
        sub.model.queued_commits.clear();
        sub.model.committed_factor = last.factor;
        sub.model.committed_mapped = last.mapped;
    }
    any_dirty
}

fn target_is_visible(app: &AlphaModifierApp, target: SurfaceTarget) -> bool {
    match target {
        SurfaceTarget::RegularBare => false,
        SurfaceTarget::RegularLayer => app
            .regular
            .as_ref()
            .and_then(|c| c.layer.as_ref())
            .is_some_and(|l| l.overlay || !app.regular_toplevel_fullscreen),
        SurfaceTarget::SandboxedToplevel => app
            .state
            .find_window_by_app_id(SBX_ALPHA_APP_ID)
            .is_some_and(|id| app.state.is_window_visible(id)),
        SurfaceTarget::RegularToplevel | SurfaceTarget::RegularPopup => app
            .state
            .find_window_by_app_id(ALPHA_APP_ID)
            .is_some_and(|id| app.state.is_window_visible(id)),
        SurfaceTarget::RegularSyncSub => app
            .state
            .find_window_by_app_id(ALPHA_APP_ID)
            .is_some_and(|id| app.state.is_window_visible(id)),
    }
}

fn commit_surface(app: &mut AlphaModifierApp, target: SurfaceTarget) -> Result<(), Failure> {
    let (dirty_before, is_sync_sub, exists) = check_dirty_flag_before_commit(app, target)?;
    if !exists {
        return Ok(());
    }
    let sub_dirty = if target == SurfaceTarget::RegularToplevel {
        flush_sync_sub_on_parent_commit(app)
    } else {
        false
    };
    let expect_redraw =
        ((dirty_before && !is_sync_sub) || sub_dirty) && target_is_visible(app, target);
    if expect_redraw {
        app.state.needs_redraw = false;
    }
    app.pump_all();
    if expect_redraw && !app.state.needs_redraw {
        return Err(Failure::assert(
            "alpha-commit-redraw",
            format!(
                "commit changing alpha modifier on {target:?} did not set needs_redraw (sub_dirty={sub_dirty})"
            ),
        ));
    }
    Ok(())
}

fn destroy_alpha(app: &mut AlphaModifierApp, target: SurfaceTarget) -> Result<(), Failure> {
    let Some(cli) = client_for_target(app, target) else {
        return Ok(());
    };
    let Some(refs) = target_refs(cli, target) else {
        return Ok(());
    };
    if let Some(alpha) = refs.alpha.take() {
        alpha.destroy();
        refs.model.has_modifier = false;
        refs.model.pending_factor = None;
        app.pump_all();
    }
    Ok(())
}

fn destroy_and_recreate_alpha(
    app: &mut AlphaModifierApp,
    target: SurfaceTarget,
    preset: FactorPreset,
) -> Result<(), Failure> {
    let Some(cli) = client_for_target(app, target) else {
        return Ok(());
    };
    let Some(mgr) = cli.data.alpha_mgr.clone() else {
        return Ok(());
    };
    let qh = cli.qh.clone();
    let Some(refs) = target_refs(cli, target) else {
        return Ok(());
    };
    let Some(old) = refs.alpha.take() else {
        return Ok(());
    };
    old.destroy();
    let next = mgr.get_surface(refs.surface, &qh, ());
    if let Some(factor) = preset.raw_arg() {
        next.set_multiplier(factor);
        refs.model.pending_factor = Some(factor);
    } else {
        refs.model.pending_factor = None;
    }
    *refs.alpha = Some(next);
    refs.model.has_modifier = true;
    app.pump_all();
    Ok(())
}
