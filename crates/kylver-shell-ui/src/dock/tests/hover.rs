// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::launcher::load_desktop_apps_from;

fn icon_fixture(tokens: &SemanticTokens) -> (Dock, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("icon fixture");
    let icon = dir.path().join("editor.png");
    image::RgbaImage::from_pixel(96, 96, image::Rgba([200, 30, 10, 255]))
        .save(&icon)
        .expect("icon");
    std::fs::write(
        dir.path().join("Editor.desktop"),
        "[Desktop Entry]\nType=Application\nName=Editor\nExec=true\nIcon=editor\n",
    )
    .expect("entry");
    let mut apps = load_desktop_apps_from(&[dir.path().to_owned()], None);
    apps[0].icon_path = Some(icon);
    let mut dock = fixture_with_catalog(vec![window(1)], Catalog::from_apps(apps, None));
    dock.look = DockTheme::from_tokens(tokens).0;
    (dock, dir)
}

#[test]
fn hovering_and_leaving_retains_icon_pixels_and_subtle_highlight() {
    for mut tokens in [kylver_tokens::kylver_dark(), kylver_tokens::kylver_light()] {
        tokens.surface.elevated = kylver_tokens::Rgba {
            r: 1.,
            g: 1.,
            b: 1.,
            a: 1.,
        };
        tokens.transparency.enabled = Some(false);
        let (dock, _dir) = icon_fixture(&tokens);
        let (x, y) = point(&dock, 1);
        let mut panel = dock.runtime("dock:test".into()).expect("create dock");
        panel.set_viewport((800., 432.), 1.);
        let mut initial = None;
        for hovered in [false, true, false, true, false] {
            panel.update_state(|d, _| {
                d.motion(if hovered { x } else { 0. }, y);
                true
            });
            let frame = panel
                .step_frame(0.016, Default::default())
                .expect("draw")
                .expect("frame");
            let image = rasterize(&panel);
            let center = image.get_pixel(x as u32, y as u32);
            assert!(
                center[0] > 175 && center[1] < 60 && center[2] < 40,
                "icon: {center:?}"
            );
            let edge = image.get_pixel(x as u32, 366);
            let rest = initial.get_or_insert(*edge);
            assert!(
                edge.0.iter().zip(rest.0).all(|(a, b)| a.abs_diff(b) <= 38),
                "hover={hovered}: edge {edge:?}, at rest {rest:?}"
            );
            panel.on_frame_done(frame.slot_idx, frame.frame_seq);
        }
    }
}
