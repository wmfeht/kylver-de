// SPDX-License-Identifier: MIT

mod appearance;
mod hover;

use super::*;
use kylver_protocol::ipc::WindowSummary;

use model::Target;
use rune::Key;

fn window(id: u64) -> WindowSummary {
    WindowSummary {
        id,
        app_id: "Editor".into(),
        title: format!("Document {id}"),
        workspace_id: 2,
        output_name: "DP-1".into(),
        ..Default::default()
    }
}

fn fixture(windows: Vec<WindowSummary>) -> Dock {
    fixture_with_catalog(windows, Catalog::from_apps(Vec::new(), None))
}

fn fixture_with_catalog(windows: Vec<WindowSummary>, catalog: Catalog) -> Dock {
    let out = OutputSummary {
        active_workspace: 2,
        name: "DP-1".into(),
        ..Default::default()
    };
    let snapshot = CompositorSnapshot {
        windows,
        ..Default::default()
    };
    let items = model::items(&snapshot, &out, &catalog);
    let mut dock = Dock::new(Rc::new(RefCell::new(catalog)), Rc::default());
    dock.width = 800.;
    dock.height = 432.;
    dock.refresh(2, items);
    dock
}

fn point(dock: &Dock, index: usize) -> (f32, f32) {
    let l = dock.layout();
    (l.item_x(index) + l.slot / 2., l.shelf.y + 24.)
}

#[test]
fn grouping_and_restore_stay_on_one_workspace() {
    let mut d = fixture(vec![
        WindowSummary {
            focused: true,
            ..window(1)
        },
        WindowSummary {
            minimized: true,
            ..window(2)
        },
        WindowSummary {
            minimized: true,
            workspace_id: 3,
            ..window(3)
        },
        WindowSummary {
            stashed: true,
            ..window(4)
        },
        WindowSummary {
            output_name: "HDMI-A-1".into(),
            ..window(5)
        },
    ]);
    assert_eq!(d.items.len(), 4);
    assert_eq!(d.items[1].target, Target::App("Editor".into()));
    assert!(d.items[1].running && d.items[1].focused);
    assert_eq!(d.items[1].primary, Action::Focus(1));
    assert_eq!(d.items[2].target, Target::Window(2));
    assert_eq!(d.layout().rule, Some(2));
    let p = point(&d, 2);
    d.button(p, PointerButton::Primary, true);
    assert_eq!(
        d.button(p, PointerButton::Primary, false),
        Some(Action::Focus(2))
    );
}

#[test]
fn activation_cycles_all_visible_windows_then_restores_the_latest() {
    for (focused, expected) in [(1, 2), (2, 3), (3, 1)] {
        let windows = (1..=4)
            .map(|id| WindowSummary {
                focused: id == focused,
                minimized: id == 4,
                ..window(id)
            })
            .collect();
        assert_eq!(fixture(windows).items[1].primary, Action::Focus(expected));
    }
    let hidden = (1..=3)
        .map(|id| WindowSummary {
            minimized: true,
            ..window(id)
        })
        .collect();
    assert_eq!(fixture(hidden).items[1].primary, Action::Focus(3));
}

#[test]
fn workspace_change_cancels_old_press() {
    let mut dock = fixture(vec![window(1)]);
    let p = point(&dock, 1);
    dock.button(p, PointerButton::Primary, true);
    dock.refresh(3, fixture(vec![window(2)]).items);
    assert_eq!(dock.button(p, PointerButton::Primary, false), None);
}

#[test]
fn menu_keeps_last_row_accessible_and_escape_is_safe() {
    let mut dock = fixture((1..30).map(window).collect());
    dock.height = 200.;
    let p = point(&dock, 1);
    dock.button(p, PointerButton::Secondary, true);
    dock.key(&Key::Up);
    assert!(dock.menu.as_ref().expect("open menu").first > 0);
    assert_eq!(dock.key(&Key::Escape), None);
    assert!(dock.menu.is_none());
    dock.button(p, PointerButton::Secondary, true);
    dock.key(&Key::Down);
    assert_eq!(dock.key(&Key::Enter), Some(Action::Focus(1)));
}

#[test]
fn overflow_never_clips_a_slot_and_reaches_trash() {
    let mut dock = fixture(
        (1..30)
            .map(|id| WindowSummary {
                minimized: true,
                ..window(id)
            })
            .collect(),
    );
    dock.width = 240.;
    dock.scroll(50);
    let layout = dock.layout();
    assert!(layout.shelf.x >= 8.);
    assert_eq!(layout.range.1, dock.items.len());
    let p = point(&dock, layout.range.1 - 1);
    dock.button(p, PointerButton::Primary, true);
    assert_eq!(
        dock.button(p, PointerButton::Primary, false),
        Some(Action::Trash)
    );
}

#[test]
fn menu_and_shelf_produce_memfd_frames_across_scales() {
    for (scale, roundness) in [(1., 0.), (1.25, 0.6), (2., 2.)] {
        let mut dock = fixture(vec![window(1)]);
        Rc::make_mut(&mut dock.look).roundness = roundness;
        let p = point(&dock, 1);
        let mut panel = CpuPanelRuntime::new("dock:test", dock, view::view, (800., 432.), scale)
            .expect("create panel");
        let frame = panel
            .step_frame(0., Default::default())
            .expect("render shelf")
            .expect("shelf frame");
        assert!(frame.instance_count > 0);
        panel.on_frame_done(frame.slot_idx, frame.frame_seq);
        panel.update_state(|d, _| {
            d.button(p, PointerButton::Secondary, true);
            true
        });
        let menu = panel
            .step_frame(0.016, Default::default())
            .expect("render menu")
            .expect("menu frame");
        assert!(menu.instance_count > frame.instance_count);
        assert!(menu.atlas_dirty_y_end > 0);
    }
}

fn render_dock(dock: Dock) -> image::RgbaImage {
    let mut panel = dock
        .runtime("dock:test".into())
        .expect("create themed panel");
    panel.set_viewport((800., 432.), 1.);
    panel
        .step_frame(0., Default::default())
        .expect("render dock")
        .expect("dock frame");
    rasterize(&panel)
}

fn rasterize(panel: &CpuPanelRuntime<Dock>) -> image::RgbaImage {
    let rt = panel.runtime();
    let el = rt
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("dock-shelf"))
        .expect("shelf");
    assert_eq!(el.rect[1], 360.);
    assert_eq!(el.rect[3], 64.);
    assert_eq!(el.rect, el.visible);
    let scene = rune::render::cpu_boot::Scene::new(
        &rt.instances,
        &rt.text.atlas,
        &rt.images,
        (800, 432),
        [0.18, 0.23, 0.32, 1.],
    )
    .fade_stops(rt.fade_stops())
    .srgb_blend(rt.srgb_blend())
    .font_smoothing(rt.font_smoothing())
    .degraded(true);
    let mut buf = vec![0; 800 * 432 * 4];
    let mut target = rune::render::cpu_boot::Target::new(&mut buf, 800, 432);
    let _ = rune::render::cpu_boot::paint(&scene, &mut target, 1).expect("rasterize dock");
    for pixel in buf.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    image::RgbaImage::from_raw(800, 432, buf).expect("dock pixels")
}

fn sample_windows() -> Vec<WindowSummary> {
    vec![
        WindowSummary {
            focused: true,
            title: "Project notes".into(),
            app_id: "firefox".into(),
            ..window(1)
        },
        WindowSummary {
            title: "Writing — Report".into(),
            app_id: "firefox".into(),
            ..window(2)
        },
        WindowSummary {
            app_id: "com.mitchellh.ghostty".into(),
            ..window(3)
        },
        WindowSummary {
            minimized: true,
            app_id: "chromium".into(),
            ..window(4)
        },
    ]
}

#[test]
fn rendered_shelf_matches_hit_region_in_both_themes() {
    let dir = std::env::var_os("KYLVER_DOCK_SNAP_DIR").map(std::path::PathBuf::from);
    for (name, tokens) in [
        ("light", kylver_tokens::kylver_light()),
        ("dark", kylver_tokens::kylver_dark()),
    ] {
        let mut dock = if dir.is_some() {
            fixture_with_catalog(sample_windows(), Catalog::load())
        } else {
            fixture(sample_windows())
        };
        dock.look = DockTheme::from_tokens(&tokens).0;
        let idx = dock
            .items
            .iter()
            .position(|i| i.focused)
            .expect("focused app");
        dock.button(point(&dock, idx), PointerButton::Secondary, true);
        dock.key(&Key::Down);
        let image = render_dock(dock);
        assert_ne!(image.get_pixel(400, 365), image.get_pixel(0, 0));
        if let Some(path) = &dir {
            image
                .save(path.join(format!("{name}.png")))
                .expect("save dock");
            let mut dock = fixture_with_catalog(sample_windows(), Catalog::load());
            let mut tokens = tokens;
            tokens.transparency.enabled = Some(true);
            tokens.transparency.surface_opacity = 0.72;
            dock.look = DockTheme::from_tokens(&tokens).0;
            let (x, y) = point(&dock, idx);
            dock.motion(x, y);
            render_dock(dock)
                .save(path.join(format!("{name}-hover.png")))
                .expect("save tooltip");
        }
    }
}

#[test]
fn drag_preview_and_release_use_the_same_pin_boundary() {
    let mut dock = fixture(sample_windows());
    dock.items[1].pinned = true;
    dock.items[2].pinned = true;
    let p = point(&dock, 1);
    dock.button(p, PointerButton::Primary, true);
    let (x, y) = point(&dock, 2);
    dock.motion(x - 4., y);
    assert_eq!(dock.drop_after(), Some(false));
    dock.motion(x + 4., y);
    assert_eq!(dock.drop_after(), Some(true));
    let action = dock.button((x + 4., y), PointerButton::Primary, false);
    assert_eq!(
        action,
        Some(Action::Move(
            "firefox".into(),
            "com.mitchellh.ghostty".into(),
            true
        ))
    );
    assert_eq!(dock.drop_after(), None);
}

#[test]
fn menu_actions_are_legible_across_bundled_palettes() {
    for tokens in kylver_tokens::bundled_presets() {
        let look = KylverLook::from_tokens(&tokens);
        for preferred in [look.text_strong, look.text_danger] {
            let ink = view::menu_ink(&look, preferred);
            for bg in [look.bg_overlay, look.bg_elevated] {
                let ratio = crate::linear_contrast_ratio(ink, bg);
                assert!(ratio >= 4.5, "{}: {ratio}", tokens.name);
            }
        }
    }
}
