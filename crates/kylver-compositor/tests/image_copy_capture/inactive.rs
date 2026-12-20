// SPDX-License-Identifier: MIT

//! Inactive-workspace callback and damage checks on the same pair of windows.
use super::*;
use kylver_core::WindowId;

pub(super) fn switch_away(state: &mut KylverState) -> (WindowId, WindowId, (u32, u32)) {
    let [win_a, win_b] = ["inactive-cast-target", "inactive-uncaptured-sibling"].map(|title| {
        *state
            .windows
            .keys()
            .find(|&&id| state.core.window(id).is_some_and(|w| w.title == title))
            .expect("mapped test window")
    });
    // SetFloatingRect takes outer dimensions. Leave room for decorations so the next
    // 100×80 buffer commit tests content damage alone, without triggering a resize.
    let insets = kylver_compositor::ssd_input::floating_window_ssd_insets(
        state,
        win_a,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let rect = insets.outer_rect(Rect::new(20.0, 40.0, 100.0, 80.0));
    let (width, height) = (rect.width.round() as u32, rect.height.round() as u32);
    state.dispatch(Action::SetFloatingRect { id: win_a, rect });
    state.dispatch(Action::SetFloatingRect {
        id: win_b,
        rect: Rect::new(130.0, 20.0, 100.0, 80.0),
    });

    // Switch to workspace 2 and settle animations so workspace 1 is genuinely inactive.
    state.dispatch(Action::SwitchWorkspace(2));
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 1.0, false);
    assert!(!state.is_window_visible(win_a));
    assert!(!state.is_window_visible(win_b));
    let _ = state.take_needs_redraw();
    (win_a, win_b, (width, height))
}

pub(super) struct Windows<'a> {
    pub(super) app: &'a mut ConnectedPeer,
    pub(super) app_qh: &'a QueueHandle<CaptureClient>,
    pub(super) surf_a: &'a wl_surface::WlSurface,
    pub(super) buf_blue: &'a wl_buffer::WlBuffer,
    pub(super) slot_a: usize,
    pub(super) slot_b: usize,
    pub(super) win_a: WindowId,
    pub(super) win_b: WindowId,
}

impl Windows<'_> {
    pub(super) fn check_screencast(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        (width, height): (u32, u32),
    ) {
        // 2. Connect a capture client and start an `ext-image-copy-capture-v1` toplevel session on A.
        let mut cap = ConnectedPeer::connect(display, state, Arc::new(ClientState::default()));
        let cap_qh = cap.queue.handle();
        let handle_a = cap.foreign_handle("inactive-cast-target", "foreign handle for win_a");
        let src_a = cap
            .state
            .toplevel_source_mgr
            .clone()
            .expect("toplevel_source_mgr")
            .create_source(&handle_a, &cap_qh, ());
        let (sess_slot, session) = cap.session(&src_a, &cap_qh, "copy_mgr");
        cap.pump(display, state);
        assert_eq!(cap.state.sessions[sess_slot].sizes, vec![(width, height)]);

        self.check_exemption(display, state);
        // 3. Deliver continuous frames through Stage B wgpu offscreen capture while on workspace 2.
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext (llvmpipe)");
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene_host =
            StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
        let cap_shm = cap.state.shm.clone().expect("cap shm");
        let (mut cap_file, _cap_pool, cap_buf) =
            create_shm_buffer(&cap_shm, &cap_qh, (width, height), [0; 4]);

        // Frame 1: captures initial GREEN content of window A.
        let f1_slot = cap.state.alloc_frame();
        let f1 = session.create_frame(&cap_qh, f1_slot);
        f1.attach_buffer(&cap_buf);
        f1.capture();
        cap.pump(display, state);
        assert!(state.has_due_image_copy_captures());
        state.process_wgpu_captures(&mut scene_host, &mut panel_host, None, false);
        cap.pump(display, state);
        assert!(cap.state.frames[f1_slot].ready);
        let p1 = read_shm_pixel(&mut cap_file, width, width / 2, height / 2);
        assert!(
            p1[1] > 200 && p1[0] < 40 && p1[2] < 40 && p1[3] == 255,
            "frame 1 must capture GREEN pixels from inactive-workspace window A; got BGRA={p1:?}"
        );
        f1.destroy();
        cap.pump(display, state);

        // Frame 2: parked waiting for damage on window A.
        let f2_slot = cap.state.alloc_frame();
        let f2 = session.create_frame(&cap_qh, f2_slot);
        f2.attach_buffer(&cap_buf);
        f2.capture();
        cap.pump(display, state);
        assert!(!state.has_due_image_copy_captures());
        let _ = state.take_needs_redraw();

        self.commit_blue(display, state);
        state.process_wgpu_captures(&mut scene_host, &mut panel_host, None, false);
        state.send_visible_frame_callbacks();
        cap.pump(display, state);
        self.app.pump(display, state);
        assert!(cap.state.frames[f2_slot].ready);
        self.check_blue_frame(&mut cap_file, width, height);
        f2.destroy();
        cap.pump(display, state);

        // 4. Destroying the toplevel capture session immediately resumes 1 FPS throttling for window A.
        session.destroy();
        src_a.destroy();
        cap.pump(display, state);
        self.check_throttling_resumes(display, state);
    }

    fn check_exemption(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        // Window A is now immediately exempted from 1 FPS throttling while sibling B stays throttled!
        assert!(state.is_window_actively_captured(self.win_a));
        assert!(!state.is_window_actively_captured(self.win_b));
        assert!(state.has_visible_pending_frame_callbacks());
        assert!(state.has_inactive_pending_frame_callbacks());

        state.send_visible_frame_callbacks();
        self.app.pump(display, state);
        assert_eq!(
            self.app.state.frame_done_counts[self.slot_a], 1,
            "captured inactive window must receive active-rate frame callback"
        );
        assert_eq!(
            self.app.state.frame_done_counts[self.slot_b], 0,
            "uncaptured inactive sibling must remain throttled"
        );
    }

    fn commit_blue(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        // Window A commits a fresh BLUE frame + frame callback on inactive workspace 1.
        let _cb_a1 = self.surf_a.frame(self.app_qh, self.slot_a);
        self.surf_a.attach(Some(self.buf_blue), 0, 0);
        self.surf_a.damage_buffer(0, 0, 100, 80);
        self.surf_a.commit();
        self.app.pump(display, state);
        assert!(
            !state.take_needs_redraw(),
            "committing on an inactive captured window must not force an unnecessary active-workspace scanout redraw"
        );
        assert!(
            state.has_due_image_copy_captures(),
            "committing on captured inactive window must wake due toplevel capture immediately"
        );
        assert!(state.has_visible_pending_frame_callbacks());
    }

    fn check_blue_frame(&self, cap_file: &mut File, width: u32, height: u32) {
        let p2 = read_shm_pixel(cap_file, width, width / 2, height / 2);
        assert!(
            p2[0] > 200 && p2[1] < 40 && p2[2] < 40 && p2[3] == 255,
            "frame 2 must capture updated BLUE pixels from inactive-workspace window A; got BGRA={p2:?}"
        );
        assert_eq!(
            self.app.state.frame_done_counts[self.slot_a], 2,
            "captured inactive window must continue receiving active-rate frame callbacks"
        );
        assert_eq!(
            self.app.state.frame_done_counts[self.slot_b], 0,
            "uncaptured sibling on inactive workspace must remain throttled"
        );
    }

    fn check_throttling_resumes(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) {
        assert!(!state.is_window_actively_captured(self.win_a));

        let _cb_a2 = self.surf_a.frame(self.app_qh, self.slot_a);
        self.surf_a.commit();
        self.app.pump(display, state);
        assert!(!state.has_visible_pending_frame_callbacks());
        assert!(state.has_inactive_pending_frame_callbacks());
        state.send_visible_frame_callbacks();
        self.app.pump(display, state);
        assert_eq!(
            self.app.state.frame_done_counts[self.slot_a], 2,
            "destroying toplevel capture session must immediately resume inactive-workspace throttling"
        );

        // Only the throttled inactive pass delivers callbacks to A and B now.
        state.send_inactive_frame_callbacks();
        self.app.pump(display, state);
        assert_eq!(self.app.state.frame_done_counts[self.slot_a], 3);
        assert_eq!(self.app.state.frame_done_counts[self.slot_b], 1);
    }
}
