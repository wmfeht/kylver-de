// SPDX-License-Identifier: MIT

use super::*;

struct Desktop {
    scene: StageBSceneHost,
    panel: MemfdPanelHost,
    state: KylverState,
}

#[derive(Debug, PartialEq)]
struct Work {
    syncs: u64,
    renders: u64,
    patches: usize,
    targets: usize,
    views: usize,
    revisions: usize,
}

impl Desktop {
    fn frame(&mut self) -> bool {
        let now = self.state.last_tick + Duration::from_millis(16);
        let animating = self.state.tick_animations_at(now);
        self.scene.sync_window_decorations(
            self.panel.context(),
            self.panel.context_generation(),
            &mut self.state,
        );
        animating
    }

    fn stress(&mut self, ids: [WindowId; 2]) {
        for id in ids.into_iter().cycle().take(20) {
            self.state.dispatch(Action::CycleWorkspaceLayout);
            assert_ne!(self.state.core.active_layout_id(), "kylver.master");
            self.frame();
            for action in [
                Action::SetWorkspaceLayout("kylver.master".into()),
                Action::ResizeMaster { delta: 0.1 },
                Action::ToggleFloating { id },
                Action::ToggleFloating { id },
                Action::ResizeMaster { delta: -0.1 },
            ] {
                self.state.dispatch(action);
                self.frame();
            }
        }
        assert_eq!(self.state.core.active_layout_id(), "kylver.master");
        assert!(self.state.layout_registry.is_plugin_loaded());
        assert!(self.state.reconciler.is_animating());
        assert_eq!(self.state.windows.len(), 2);
    }

    // Read the actual border/inner-glow texture selected by the scene. Counting
    // renders alone would also count a stale focus color drawn at a new size.
    fn border(&self, id: WindowId) -> [u8; 4] {
        let (_, overlay) = self.scene.window_decoration_surface_ids(id);
        let texture = self
            .scene
            .decoration_host
            .sampleable_view(overlay.expect("overlay"))
            .expect("border view")
            .texture();
        let pixels = readback_texture_rgba(
            self.panel.context(),
            texture,
            texture.width(),
            texture.height(),
        )
        .expect("read back border");
        // The nine-slice margin changes when a glow appears. Sample the most opaque
        // pixel through the straight top edge, independent of patch dimensions.
        let width = texture.width() as usize;
        let (rgba, _) = pixels.as_chunks::<4>();
        let pixel = rgba
            .iter()
            .skip(width / 2)
            .step_by(width)
            .take(texture.height() as usize / 2)
            .max_by_key(|p| p[3])
            .expect("top edge");
        assert_ne!(pixel[3], 0);
        *pixel
    }

    fn switch(
        &mut self,
        (focused, idle): ([u8; 4], [u8; 4]),
        settled: bool,
        elapsed: &mut Duration,
    ) {
        let old = self.state.core.focused_window().expect("old focus");
        let new = *self
            .state
            .windows
            .keys()
            .find(|&&id| id != old)
            .expect("other window");
        let _ = self.state.take_needs_redraw();
        let start = Instant::now();
        self.state.dispatch(Action::FocusNext);
        *elapsed += start.elapsed();
        assert_eq!(self.state.core.focused_window(), Some(new));
        assert!(self.state.take_needs_redraw());
        for frame in 1..=3 {
            let start = Instant::now();
            if settled {
                assert!(!self.frame());
            } else {
                let _ = self.frame();
            }
            *elapsed += start.elapsed();
            if frame == 1 {
                assert_eq!(self.border(new), focused);
                assert_eq!(self.border(old), idle);
            }
        }
        if settled {
            assert!(!self.state.ssd_engine.is_window_transitioning(new, true));
        }
    }

    fn rapid_focus(&mut self, colors: ([u8; 4], [u8; 4]), settled: bool) -> Work {
        let before = self.scene.decoration_host.render_count();
        let syncs = self.scene.deco_sync_full_runs;
        let mut elapsed = Duration::ZERO;
        for _ in 0..16 {
            self.switch(colors, settled, &mut elapsed);
        }
        let host = &self.scene.decoration_host;
        let work = Work {
            syncs: self.scene.deco_sync_full_runs - syncs,
            renders: host.render_count() - before,
            patches: host.patch_cache_len(),
            targets: host.window_surface_count(),
            views: self.scene.deco_view_ids.len(),
            revisions: self.scene.deco_content_revs.len(),
        };
        eprintln!("{work:?} dispatch+ticks+sync={elapsed:?}");
        work
    }

    fn settle(&mut self) {
        assert!((0..120).any(|_| !self.frame()), "animation must finish");
        assert!(!self.state.decorations_dirty);
        let syncs = self.scene.deco_sync_full_runs;
        assert!(!self.frame());
        assert_eq!(self.scene.deco_sync_full_runs, syncs);
    }
}

#[test]
fn master_rapid_focus_after_layout_stress() {
    let _gpu = scene_gpu_guard();
    let (panel, scene) = init_headless_host_pair().expect("headless fallback");
    let mut display = Display::new().expect("display");
    let mut state = make_bordered_master_layout_state(&display, "master-rapid-focus");
    let mut clients = [0, 1].map(|_| {
        let (conn, mut queue, mut client) = connect_basic_xdg_client(&mut display, &mut state);
        let window =
            spawn_retained_shm_window((&mut display, &mut state), (&conn, &mut queue, &mut client));
        (conn, queue, client, window)
    });
    let ids: [WindowId; 2] = state.core.window_order().try_into().expect("two clients");
    assert_eq!(state.decoration_registry.active_id(), "kylver.default");
    assert!(state.decoration_registry.is_plugin_loaded());
    let mut desktop = Desktop {
        scene,
        panel,
        state,
    };
    desktop
        .scene
        .sync_surface_buffers(desktop.panel.context(), &mut desktop.state);
    desktop.settle();
    let focused = desktop.state.core.focused_window().expect("initial focus");
    let idle = ids.into_iter().find(|&id| id != focused).expect("idle");
    let colors = (desktop.border(focused), desktop.border(idle));
    assert_ne!(colors.0, colors.1);
    let fresh = desktop.rapid_focus(colors, true);
    assert_eq!(fresh.syncs, 16);
    assert_eq!(fresh.renders, 0);
    let mut stress_baseline: Option<Work> = None;
    for _ in 0..3 {
        desktop.stress(ids);
        // `ToggleFloating` inside `stress` lifts shadows via `window_style_bridge`, so settle the
        // floating shadow spring before measuring focus-only render work.
        let _ = (0..120).any(|_| {
            let now = desktop.state.last_tick + Duration::from_millis(16);
            desktop.state.tick_animations_at(now);
            desktop.scene.sync_window_decorations(
                desktop.panel.context(),
                desktop.panel.context_generation(),
                &mut desktop.state,
            );
            !desktop.state.ssd_engine.is_animating()
        });
        let after_stress = desktop.rapid_focus(colors, false);
        assert_eq!(after_stress.renders, 0);
        assert_eq!(after_stress.patches, fresh.patches);
        if let Some(expected) = &stress_baseline {
            assert_eq!(&after_stress, expected);
        } else {
            stress_baseline = Some(after_stress);
        }
        for (conn, queue, client, _) in &mut clients {
            pump_wayland_client((&mut display, &mut desktop.state), (conn, queue, client), 4);
        }
    }
    desktop.settle();
    let final_work = desktop.rapid_focus(colors, true);
    assert_eq!(final_work.renders, 0);
    assert_eq!(final_work.patches, fresh.patches);
    assert_eq!(Some(final_work), stress_baseline);
}
