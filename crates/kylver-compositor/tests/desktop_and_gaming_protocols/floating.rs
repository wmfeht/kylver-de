// SPDX-License-Identifier: MIT

//! Client-initiated resize, stale commits and compositor-controlled geometry.

use super::fixture::{Desktop, Toplevel};
use kylver_core::{Action, Rect, Size, WindowId};

pub(super) fn self_resize(layout_id: &str) {
    let mut desktop = Desktop::with_layout(layout_id);
    let win = desktop.app.titled("self-resize");
    desktop.commit(&win);
    let id = desktop.find_window_by_title("self-resize");
    if layout_id == "kylver.dwindle" {
        desktop.state.dispatch(Action::ToggleFloating { id });
        desktop.pump();
    }

    let initial = desktop
        .app
        .last_configure(&win)
        .expect("initial floating configure");
    desktop.attach(&win, initial);
    let insets = desktop.insets(id);
    let window = FloatingWindow {
        win,
        id,
        layout_id,
        extra_w: insets.left + insets.right,
        extra_h: insets.top + insets.bottom,
    };

    window.grow(&mut desktop);
    window.shrink(&mut desktop);
    let resized = window.resize_with_delayed_ack(&mut desktop);
    window.commit_during_grab(&mut desktop, resized);
    window.commit_maximized_then_fullscreen(&mut desktop);
}

struct FloatingWindow<'a> {
    win: Toplevel,
    id: WindowId,
    layout_id: &'a str,
    extra_w: f32,
    extra_h: f32,
}

impl FloatingWindow<'_> {
    fn grow(&self, desktop: &mut Desktop) {
        let layout_id = self.layout_id;
        desktop.attach(&self.win, (1368, 797));
        let grown = desktop.state.core.window(self.id).expect("grown");
        assert_eq!(grown.committed_size, Size::new(1368, 797));
        let rect = grown.desired_pose.rect;
        assert_eq!(
            rect.width,
            1368.0 + self.extra_w,
            "{layout_id}: floating frame width must grow to 1368 + chrome"
        );
        assert_eq!(
            rect.height,
            797.0 + self.extra_h,
            "{layout_id}: floating frame height must grow to 797 + chrome"
        );
        assert!(
            rect.x >= 0.0
                && rect.x + rect.width <= 1600.0
                && rect.y >= 0.0
                && rect.y + rect.height <= 900.0,
            "{layout_id}: grown floating frame must stay clamped inside output: {rect:?}"
        );
        assert_eq!(
            desktop.app.last_configure(&self.win),
            Some((1368, 797)),
            "{layout_id}: configure must follow self-grown 1368x797 size"
        );
    }

    fn shrink(&self, desktop: &mut Desktop) {
        let layout_id = self.layout_id;
        desktop.attach(&self.win, (300, 200));
        let shrunk = desktop.state.core.window(self.id).expect("shrunk");
        assert_eq!(shrunk.committed_size, Size::new(300, 200));
        assert_eq!(
            shrunk.desired_pose.rect.width,
            300.0 + self.extra_w,
            "{layout_id}: floating frame width must shrink to 300 + chrome"
        );
        assert_eq!(
            shrunk.desired_pose.rect.height,
            200.0 + self.extra_h,
            "{layout_id}: floating frame height must shrink to 200 + chrome"
        );
        assert_eq!(
            desktop.app.last_configure(&self.win),
            Some((300, 200)),
            "{layout_id}: configure must follow self-shrunk 300x200 size"
        );
        if layout_id == "kylver.floating" {
            assert!(
                !shrunk.floating,
                "self-resize in kylver.floating must not force win.floating = true"
            );
        }
    }

    fn resize_with_delayed_ack(&self, desktop: &mut Desktop) -> Rect {
        desktop.app.client.defer_ack = true;
        desktop.state.dispatch(Action::ResizeFocused {
            dx: 200.0,
            dy: 100.0,
        });
        desktop.pump();
        let frame = desktop.frame(self.id);
        assert_eq!(frame.width, 500.0 + self.extra_w);
        assert_eq!(frame.height, 300.0 + self.extra_h);

        desktop.attach(&self.win, (300, 200));
        assert_eq!(
            desktop.frame(self.id),
            frame,
            "{}: stale unacked commit must not revert compositor ResizeFocused frame",
            self.layout_id
        );

        desktop.app.resume_acks(&self.win);
        desktop.attach(&self.win, (500, 300));
        assert_eq!(desktop.frame(self.id), frame);
        frame
    }

    fn commit_during_grab(&self, desktop: &mut Desktop, frame: Rect) {
        desktop.drag_bottom_right(self.id, frame, (120.0, 80.0));
        let grab_rect = desktop.frame(self.id);
        assert_eq!(grab_rect.width, 620.0 + self.extra_w);
        assert_eq!(grab_rect.height, 380.0 + self.extra_h);
        desktop.attach(&self.win, (500, 300));
        assert_eq!(
            desktop.frame(self.id),
            grab_rect,
            "{}: active interactive resize grab must win over client commit",
            self.layout_id
        );
        desktop.state.dispatch(Action::EndGrab);
        desktop.attach(&self.win, (620, 380));
    }

    fn commit_maximized_then_fullscreen(&self, desktop: &mut Desktop) {
        desktop.state.dispatch(Action::SetMaximized {
            id: self.id,
            maximized: true,
        });
        desktop.pump();
        let max_rect = desktop.frame(self.id);
        desktop.attach(&self.win, (400, 300));
        assert_eq!(
            desktop.frame(self.id),
            max_rect,
            "{}: maximized floating window must not re-frame on client commit",
            self.layout_id
        );

        desktop.state.dispatch(Action::SetFullscreen {
            id: self.id,
            fullscreen: true,
        });
        desktop.pump();
        let fs_rect = desktop.frame(self.id);
        desktop.attach(&self.win, (400, 300));
        assert_eq!(
            desktop.frame(self.id),
            fs_rect,
            "{}: fullscreen floating window must not re-frame on client commit",
            self.layout_id
        );
    }
}
