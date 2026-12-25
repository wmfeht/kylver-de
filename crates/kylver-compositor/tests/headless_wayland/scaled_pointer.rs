// SPDX-License-Identifier: MIT

use super::*;

fn pattern(session: &Session) -> wl_buffer::WlBuffer {
    let mut file = tempfile::tempfile().expect("shm");
    for red in [10, 20, 30, 10, 20, 30, 40, 50, 60, 40, 50, 60] {
        file.write_all(&[0, 0, red, 255, 0, 0, red, 255])
            .expect("write");
    }
    let shm = session.state.shm.as_ref().expect("wl_shm");
    let pool = shm.create_pool(file.as_fd(), 96, &session.qh, ());
    let buffer = pool.create_buffer(0, 6, 4, 24, wl_shm::Format::Argb8888, &session.qh, ());
    pool.destroy();
    buffer
}

fn capture(target: &mut Target<'_>, session: &mut Session) -> image::RgbaImage {
    session.sync("commit");
    target.handle.advance_animations(1500).expect("settle");
    session.sync("settled");
    target.refresh();
    let (frame, pixels) = target
        .handle
        .capture_window(target.window, target.revision)
        .expect("capture")
        .expect("pixels");
    assert_eq!(frame, target.frame);
    pixels
}

fn click(target: &Target<'_>, frame: u64, point: [u32; 2]) -> Option<bool> {
    target
        .handle
        .click_window_pixel(target.window, target.revision, false, frame, point)
        .expect("click")
}

fn check_click(
    target: &Target<'_>,
    session: &mut Session,
    surface: &wl_surface::WlSurface,
    point: [u32; 2],
    local: (f64, f64),
) {
    session.state.pointer_buttons.clear();
    session.state.pointer_press_local = None;
    assert_eq!(click(target, target.frame, point), Some(true), "{point:?}");
    session.sync("click");
    assert_eq!(session.state.pointer_entered_surface, Some(surface.id()));
    assert_eq!(session.state.pointer_press_local, Some(local));
    assert_eq!(
        session.state.pointer_buttons,
        [(LEFT, Pressed), (LEFT, Released)]
    );
}

fn offset_child(
    session: &Session,
    parent: &wl_surface::WlSurface,
) -> (wl_surface::WlSurface, wl_subsurface::WlSubsurface) {
    let child = session
        .state
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&session.qh, ());
    let sub = session
        .state
        .subcompositor
        .as_ref()
        .expect("subcompositor")
        .get_subsurface(&child, parent, &session.qh, ());
    sub.set_position(1, 1);
    (child, sub)
}

fn viewport(session: &Session, surface: &wl_surface::WlSurface) -> WpViewport {
    session
        .state
        .viewporter
        .as_ref()
        .expect("wp_viewporter")
        .get_viewport(surface, &session.qh, ())
}

#[test]
fn buffer_scale_and_rotation_change_capture_and_invalidate_clicks() {
    mapped(|mut target, session, win| {
        let buffer = pattern(session);
        win.surface.set_buffer_scale(2);
        win.surface.attach(Some(&buffer), 0, 0);
        win.surface.commit();
        let original = capture(&mut target, session);
        assert_eq!(original.dimensions(), (3, 2));
        assert_eq!(original.get_pixel(2, 0).0, [30, 0, 0, 255]);

        let previous = target.frame;
        win.surface.set_buffer_transform(wl_output::Transform::_90);
        win.surface.commit();
        let turned = capture(&mut target, session);
        assert_eq!(turned.dimensions(), (2, 3));
        let red: Vec<_> = turned.pixels().map(|p| p[0]).collect();
        assert_eq!(red, [40, 10, 50, 20, 60, 30]);
        assert_eq!(click(&target, previous, [1, 1]), None);
        assert_eq!(click(&target, target.frame, [2, 0]), Some(false));
        assert_untouched(session);
        check_click(&target, session, &win.surface, [0, 2], (0.5, 2.5));

        let previous = target.frame;
        win.surface.set_buffer_scale(1);
        win.surface.commit();
        let full = capture(&mut target, session);
        assert_eq!(full.dimensions(), (4, 6));
        assert_eq!(full.get_pixel(3, 5).0, [30, 0, 0, 255]);
        session.state.pointer_buttons.clear();
        assert_eq!(click(&target, previous, [1, 1]), None);
        session.sync("stale scale");
        assert!(session.state.pointer_buttons.is_empty());
        check_click(&target, session, &win.surface, [3, 5], (3.5, 5.5));
        buffer.destroy();
    });
}

#[test]
fn scaled_flipped_child_receives_clicks_only_inside_its_visible_pixels() {
    mapped(|mut target, session, win| {
        let buffer = pattern(session);
        let (child, sub) = offset_child(session, &win.surface);
        child.set_buffer_scale(2);
        child.set_buffer_transform(wl_output::Transform::Flipped90);
        child.attach(Some(&buffer), 0, 0);
        child.commit();
        win.surface.commit();
        let pixels = capture(&mut target, session);
        assert_eq!(pixels.dimensions(), (4, 4));
        assert_eq!(pixels.get_pixel(1, 1).0, [10, 0, 0, 255]);
        assert_eq!(pixels.get_pixel(2, 1).0, [40, 0, 0, 255]);
        assert_eq!(pixels.get_pixel(3, 1).0, [255; 4]);
        check_click(&target, session, &child, [2, 1], (1.5, 0.5));
        target.refresh();
        check_click(&target, session, &win.surface, [3, 1], (3.5, 1.5));
        sub.destroy();
        child.destroy();
        buffer.destroy();
    });
}

#[test]
fn fractional_viewport_crop_and_destination_only_resize_invalidate_old_clicks() {
    mapped(|mut target, session, win| {
        let buffer = pattern(session);
        let view = viewport(session, &win.surface);
        view.set_source(1.5, 1.0, 2.5, 2.0);
        view.set_destination(5, 2);
        win.surface.attach(Some(&buffer), 0, 0);
        win.surface.commit();
        let crop = capture(&mut target, session);
        assert_eq!(crop.dimensions(), (5, 2));
        let red: Vec<_> = crop.pixels().map(|p| p[0]).collect();
        assert_eq!(red, [10, 20, 20, 20, 20, 40, 50, 50, 50, 50]);

        let previous = target.frame;
        view.set_destination(10, 6);
        win.surface.commit();
        let stretched = capture(&mut target, session);
        assert_eq!(stretched.dimensions(), (10, 6));
        assert_eq!(stretched.get_pixel(9, 5).0, [50, 0, 0, 255]);
        assert_eq!(click(&target, previous, [1, 1]), None);
        assert_eq!(click(&target, target.frame, [10, 5]), Some(false));
        assert_untouched(session);
        check_click(&target, session, &win.surface, [9, 5], (9.5, 5.5));
        view.destroy();
        buffer.destroy();
    });
}

#[test]
fn scaled_child_viewport_routes_visible_pixels_and_exposes_the_parent_beside_it() {
    mapped(|mut target, session, win| {
        let buffer = pattern(session);
        let (child, sub) = offset_child(session, &win.surface);
        let view = viewport(session, &child);
        child.set_buffer_scale(2);
        view.set_source(0.0, 0.0, 2.0, 2.0);
        view.set_destination(2, 3);
        child.attach(Some(&buffer), 0, 0);
        child.commit();
        win.surface.commit();
        let initial = capture(&mut target, session);
        assert_eq!(initial.get_pixel(1, 1).0, [10, 0, 0, 255]);

        let previous = target.frame;
        view.set_source(1.0, 0.0, 2.0, 2.0);
        child.commit();
        win.surface.commit();
        let pixels = capture(&mut target, session);
        assert_eq!(pixels.dimensions(), (4, 4));
        assert_eq!(pixels.get_pixel(1, 1).0, [20, 0, 0, 255]);
        assert_eq!(pixels.get_pixel(2, 3).0, [60, 0, 0, 255]);
        assert_eq!(pixels.get_pixel(3, 1).0, [255; 4]);
        assert_eq!(click(&target, previous, [2, 3]), None);
        assert_untouched(session);
        check_click(&target, session, &child, [2, 3], (1.5, 2.5));
        target.refresh();
        check_click(&target, session, &win.surface, [3, 1], (3.5, 1.5));
        view.destroy();
        sub.destroy();
        child.destroy();
        buffer.destroy();
    });
}
