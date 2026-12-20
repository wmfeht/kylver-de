// SPDX-License-Identifier: MIT

//! Floating resize while the client still displays the pre-grab buffer.

use super::fixture::{Desktop, Toplevel};
use kylver_compositor::state::{ContentResizeAnchor, KylverState};
use kylver_core::{Action, Rect, ResizeEdges, WindowId};

struct SlowClient {
    window: Toplevel,
    id: WindowId,
    initial_size: (i32, i32),
}

impl SlowClient {
    fn map(desktop: &mut Desktop, title: &str) -> Self {
        let window = desktop.app.titled(title);
        desktop.commit(&window);
        let id = desktop.find_window_by_title(title);
        let initial_size = desktop
            .app
            .last_configure(&window)
            .expect("initial configure");
        desktop.attach(&window, initial_size);
        Self {
            window,
            id,
            initial_size,
        }
    }

    fn start_drag(&self, desktop: &mut Desktop, frame: Rect, edges: ResizeEdges) -> (f32, f32) {
        desktop.app.client.defer_ack = true;
        let pointer = (frame.x + 2.0, frame.y + 2.0);
        desktop.state.dispatch(Action::BeginResize {
            window: self.id,
            pointer,
            edges: Some(edges),
        });
        pointer
    }

    fn commit_resize(&self, desktop: &mut Desktop) {
        let new_cfg = desktop
            .app
            .last_configure(&self.window)
            .expect("resized configure");
        desktop.app.resume_acks(&self.window);
        desktop.attach(&self.window, new_cfg);
    }
}

pub(super) fn retain_until_commit() {
    let cases = [
        AnchorCase {
            label: "TOP_LEFT",
            edges: ResizeEdges::TOP_LEFT,
            delta: (-150.0, -100.0),
            anchor: ContentResizeAnchor {
                anchor_right: true,
                anchor_bottom: true,
            },
            offset: (150.0, 100.0),
        },
        AnchorCase {
            label: "TOP",
            edges: ResizeEdges::TOP,
            delta: (0.0, -100.0),
            anchor: ContentResizeAnchor {
                anchor_right: false,
                anchor_bottom: true,
            },
            offset: (0.0, 100.0),
        },
        AnchorCase {
            label: "LEFT",
            edges: ResizeEdges::LEFT,
            delta: (-150.0, 0.0),
            anchor: ContentResizeAnchor {
                anchor_right: true,
                anchor_bottom: false,
            },
            offset: (150.0, 0.0),
        },
        AnchorCase {
            label: "BOTTOM_RIGHT",
            edges: ResizeEdges::BOTTOM_RIGHT,
            delta: (150.0, 100.0),
            anchor: ContentResizeAnchor {
                anchor_right: false,
                anchor_bottom: false,
            },
            offset: (0.0, 0.0),
        },
    ];

    for case in cases {
        case.check_drag();
    }
}

struct AnchorCase {
    label: &'static str,
    edges: ResizeEdges,
    delta: (f32, f32),
    anchor: ContentResizeAnchor,
    offset: (f32, f32),
}

impl AnchorCase {
    fn check_drag(&self) {
        let label = self.label;
        let (dx, dy) = self.delta;
        let mut desktop = Desktop::with_layout("kylver.floating");
        let client = SlowClient::map(&mut desktop, &format!("anchor-{label}"));
        let win_id = client.id;
        let insets = desktop.insets(win_id);
        let start_frame = desktop.frame(win_id);
        let start_content = insets.content_rect(start_frame);
        let start_ptr = client.start_drag(&mut desktop, start_frame, self.edges);
        desktop.state.dispatch(Action::UpdateGrab {
            pointer: (start_ptr.0 + dx, start_ptr.1 + dy),
        });
        desktop.pump();

        let mid_content = insets.content_rect(desktop.frame(win_id));
        assert_eq!(
            desktop.state.content_resize_anchor(win_id),
            self.anchor,
            "{label}: unexpected ContentResizeAnchor during grab"
        );
        let (off_x, off_y) = desktop
            .state
            .resize_anchor_offset_for_window(win_id, mid_content);
        let (exp_off_x, exp_off_y) = self.offset;
        assert!(
            (off_x - exp_off_x).abs() <= 0.5 && (off_y - exp_off_y).abs() <= 0.5,
            "{label}: expected anchor offset ({exp_off_x}, {exp_off_y}), got ({off_x}, {off_y})"
        );
        let origin = (mid_content.x + off_x, mid_content.y + off_y);
        self.assert_fixed_edges(start_content, origin, client.initial_size);

        // EndGrab BEFORE client commits must retain anchor until the matching commit arrives.
        desktop.state.dispatch(Action::EndGrab);
        desktop.pump();
        assert_eq!(
            desktop.state.content_resize_anchor(win_id),
            self.anchor,
            "{label}: anchor must persist after EndGrab until client commits new size"
        );

        client.commit_resize(&mut desktop);
        assert_eq!(
            desktop.state.content_resize_anchor(win_id),
            ContentResizeAnchor::default(),
            "{label}: anchor must clear once client commits resized buffer"
        );
        assert_eq!(
            desktop
                .state
                .resize_anchor_offset_for_window(win_id, mid_content),
            (0.0, 0.0)
        );
    }

    fn assert_fixed_edges(
        &self,
        start_content: Rect,
        (placed_left, placed_top): (f32, f32),
        init_cfg: (i32, i32),
    ) {
        let label = self.label;
        let edges = self.edges;
        let start_right = start_content.x + start_content.width;
        let start_bottom = start_content.y + start_content.height;
        let placed_right = placed_left + init_cfg.0 as f32;
        let placed_bottom = placed_top + init_cfg.1 as f32;
        if edges.left {
            assert!(
                (placed_right - start_right).abs() <= 0.5,
                "{label}: fixed right edge must stay at {start_right}, got {placed_right}"
            );
        } else {
            assert!(
                (placed_left - start_content.x).abs() <= 0.5,
                "{label}: fixed left edge must stay at {}, got {placed_left}",
                start_content.x
            );
        }
        if edges.top {
            assert!(
                (placed_bottom - start_bottom).abs() <= 0.5,
                "{label}: fixed bottom edge must stay at {start_bottom}, got {placed_bottom}"
            );
        } else {
            assert!(
                (placed_top - start_content.y).abs() <= 0.5,
                "{label}: fixed top edge must stay at {}, got {placed_top}",
                start_content.y
            );
        }
    }
}

pub(super) fn clear_on_transition() {
    type AnchorTransition = (&'static str, fn(&mut KylverState, WindowId));
    let transition_cases: &[AnchorTransition] = &[
        ("ToggleMaximize", |s, _| s.dispatch(Action::ToggleMaximize)),
        ("ToggleFullscreen", |s, _| {
            s.dispatch(Action::ToggleFullscreen);
        }),
        ("ToggleFloating", |s, id| {
            s.dispatch(Action::ToggleFloating { id });
        }),
        ("ToggleFocusedFloating", |s, _| {
            s.dispatch(Action::ToggleFocusedFloating);
        }),
        ("ResizeFocused", |s, _| {
            s.dispatch(Action::ResizeFocused { dx: 40.0, dy: 20.0 });
        }),
        ("SetFloatingRect", |s, id| {
            s.dispatch(Action::SetFloatingRect {
                id,
                rect: Rect::new(100.0, 100.0, 600.0, 400.0),
            });
        }),
        ("StashFocused", |s, _| s.dispatch(Action::StashFocused)),
        ("StashWindow", |s, id| s.dispatch(Action::StashWindow(id))),
        ("SetWorkspaceLayout", |s, _| {
            s.dispatch(Action::SetWorkspaceLayout("kylver.dwindle".to_owned()));
        }),
        ("CycleWorkspaceLayout", |s, _| {
            s.dispatch(Action::CycleWorkspaceLayout);
        }),
    ];

    for (label, transition) in transition_cases {
        let mut desktop = Desktop::with_layout("kylver.floating");
        let client = SlowClient::map(&mut desktop, &format!("clear-anchor-{label}"));
        let win_id = client.id;
        let start_frame = desktop.frame(win_id);
        let start_ptr = client.start_drag(&mut desktop, start_frame, ResizeEdges::TOP_LEFT);
        desktop.state.dispatch(Action::UpdateGrab {
            pointer: (start_ptr.0 - 120.0, start_ptr.1 - 80.0),
        });
        desktop.state.dispatch(Action::EndGrab);
        desktop.pump();
        assert_eq!(
            desktop.state.content_resize_anchor(win_id),
            ContentResizeAnchor {
                anchor_right: true,
                anchor_bottom: true,
            },
            "{label}: expected retained TOP_LEFT anchor before transition"
        );

        transition(&mut desktop.state, win_id);
        assert_eq!(
            desktop.state.content_resize_anchor(win_id),
            ContentResizeAnchor::default(),
            "{label}: transition must clear stale pending resize anchor"
        );
    }
}
