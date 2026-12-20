// SPDX-License-Identifier: MIT

//! Exercise all three protocols on one surface, ending with the fatal duplicate request.
use super::{
    PresentationRecord,
    fixture::{Desktop, Toplevel},
};
use kylver_compositor::presentation::{
    CLOCK_MONOTONIC_ID, PendingPresentationFeedbacks, compose_presentation_flags,
    compute_presentation_refresh, mode_frame_interval, surface_content_type,
    surface_presentation_hint, surface_wants_async_flip,
};
use kylver_core::{Action, OutputId, Size};
use smithay::reexports::wayland_protocols::wp::{
    content_type::v1::server::wp_content_type_v1 as server_ct,
    presentation_time::server::wp_presentation_feedback as server_pres_fb,
    tearing_control::v1::server::{
        wp_tearing_control_manager_v1 as server_tearing_mgr,
        wp_tearing_control_v1 as server_tearing,
    },
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use std::time::Duration;
use wayland_client::Proxy;
use wayland_protocols::wp::{
    content_type::v1::client::{
        wp_content_type_manager_v1::WpContentTypeManagerV1, wp_content_type_v1,
    },
    presentation_time::client::{
        wp_presentation::WpPresentation, wp_presentation_feedback::WpPresentationFeedback,
    },
    tearing_control::v1::client::{
        wp_tearing_control_manager_v1::WpTearingControlManagerV1, wp_tearing_control_v1,
    },
};

pub(super) fn wire_round_trips() {
    let mut desktop = Desktop::new(Size::new(1920, 1080));
    assert_eq!(
        desktop.app.client.presentation_clock_id,
        Some(CLOCK_MONOTONIC_ID),
        "wp_presentation must advertise CLOCK_MONOTONIC by default"
    );
    let pres = desktop
        .app
        .client
        .presentation
        .clone()
        .expect("wp_presentation");
    let tearing_mgr = desktop
        .app
        .client
        .tearing_mgr
        .clone()
        .expect("wp_tearing_control_manager_v1");
    let ct_mgr = desktop
        .app
        .client
        .content_type_mgr
        .clone()
        .expect("wp_content_type_manager_v1");

    let win = desktop.app.toplevel();
    desktop.commit(&win);

    let win_id = *desktop
        .state
        .windows
        .keys()
        .next()
        .expect("window registered");
    let output_id = desktop.state.core.focused_output();
    let surface = GameSurface {
        win,
        server_surface: desktop.server_surface(win_id),
        output_id,
    };
    surface.present_frame(&mut desktop, &pres);
    surface.discard_frame(&mut desktop, &pres);
    surface.change_content(&mut desktop, &ct_mgr);
    surface.toggle_tearing(&mut desktop, &tearing_mgr);
}

struct GameSurface {
    win: Toplevel,
    server_surface: WlSurface,
    output_id: OutputId,
}

impl GameSurface {
    fn request_feedback(
        &self,
        desktop: &mut Desktop,
        pres: &WpPresentation,
    ) -> (usize, WpPresentationFeedback) {
        let records = &mut desktop.app.client.feedbacks;
        let slot = records.len();
        records.push(PresentationRecord::default());
        let feedback = pres.feedback(&self.win.surface, &desktop.app.queue.handle(), slot);
        desktop.commit(&self.win);
        (slot, feedback)
    }

    fn present_frame(&self, desktop: &mut Desktop, pres: &WpPresentation) {
        // Deliver direct scanout and hardware VBlank metadata.
        let (fb_slot, _feedback) = self.request_feedback(desktop, pres);
        let batch = PendingPresentationFeedbacks::collect_for_output(
            &desktop.state,
            self.output_id,
            None,
            true,
            true,
            false,
        );
        assert_eq!(
            batch.len(),
            1,
            "committed presentation feedback must be drained"
        );
        let ts = Duration::new(1234, 567_890_123);
        let interval = mode_frame_interval(144_000);
        let refresh = compute_presentation_refresh(interval, false);
        let expected_flags = compose_presentation_flags(true, true, false);
        let smithay_out = desktop
            .state
            .primary_output()
            .expect("primary output")
            .wl_output
            .clone();
        batch.deliver_with_flags(&smithay_out, ts, refresh, 42, expected_flags);
        desktop.pump();

        assert_scanout(&desktop.app.client.feedbacks[fb_slot], interval);
    }

    fn discard_frame(&self, desktop: &mut Desktop, pres: &WpPresentation) {
        // Dropping an undelivered `PendingPresentationFeedbacks` batch emits `discarded`.
        let (fb_drop_slot, _feedback) = self.request_feedback(desktop, pres);
        let dropped_batch = PendingPresentationFeedbacks::collect_for_output(
            &desktop.state,
            self.output_id,
            None,
            true,
            false,
            false,
        );
        assert_eq!(dropped_batch.len(), 1);
        drop(dropped_batch);
        desktop.pump();
        assert!(
            desktop.app.client.feedbacks[fb_drop_slot].discarded,
            "dropped presentation batch must deliver wp_presentation_feedback::discarded"
        );
    }

    fn change_content(&self, desktop: &mut Desktop, ct_mgr: &WpContentTypeManagerV1) {
        assert_eq!(
            surface_content_type(&self.server_surface),
            server_ct::Type::None
        );
        let ct =
            ct_mgr.get_surface_content_type(&self.win.surface, &desktop.app.queue.handle(), ());
        ct.set_content_type(wp_content_type_v1::Type::Game);
        desktop.pump();
        assert_eq!(
            surface_content_type(&self.server_surface),
            server_ct::Type::None,
            "wp_content_type_v1 must be double-buffered until wl_surface::commit"
        );
        desktop.commit(&self.win);
        assert_eq!(
            surface_content_type(&self.server_surface),
            server_ct::Type::Game
        );

        desktop.state.dispatch(Action::ToggleFullscreen);
        assert_eq!(
            desktop.state.active_fullscreen_content_type(self.output_id),
            server_ct::Type::Game
        );
        ct.set_content_type(wp_content_type_v1::Type::Video);
        desktop.commit(&self.win);
        assert_eq!(
            desktop.state.active_fullscreen_content_type(self.output_id),
            server_ct::Type::Video
        );
        ct.destroy();
        desktop.commit(&self.win);
        assert_eq!(
            surface_content_type(&self.server_surface),
            server_ct::Type::None
        );
    }

    fn toggle_tearing(&self, desktop: &mut Desktop, tearing_mgr: &WpTearingControlManagerV1) {
        assert_eq!(
            surface_presentation_hint(&self.server_surface),
            server_tearing::PresentationHint::Vsync
        );
        assert!(!surface_wants_async_flip(&self.server_surface));

        let tc1 =
            tearing_mgr.get_tearing_control(&self.win.surface, &desktop.app.queue.handle(), ());
        tc1.set_presentation_hint(wp_tearing_control_v1::PresentationHint::Async);
        desktop.pump();
        assert!(
            !surface_wants_async_flip(&self.server_surface),
            "wp_tearing_control_v1 hint must be double-buffered until wl_surface::commit"
        );
        desktop.commit(&self.win);
        assert_eq!(
            surface_presentation_hint(&self.server_surface),
            server_tearing::PresentationHint::Async
        );
        assert!(surface_wants_async_flip(&self.server_surface));

        // Explicit `set_presentation_hint(Vsync)` is also double-buffered and reverts on commit.
        tc1.set_presentation_hint(wp_tearing_control_v1::PresentationHint::Vsync);
        desktop.pump();
        assert!(
            surface_wants_async_flip(&self.server_surface),
            "reverting to Vsync must stay double-buffered until wl_surface::commit"
        );
        desktop.commit(&self.win);
        assert_eq!(
            surface_presentation_hint(&self.server_surface),
            server_tearing::PresentationHint::Vsync
        );
        assert!(!surface_wants_async_flip(&self.server_surface));

        // Re-enable Async, then destroy + commit reverts cleanly to Vsync, and re-attaching succeeds.
        tc1.set_presentation_hint(wp_tearing_control_v1::PresentationHint::Async);
        desktop.commit(&self.win);
        assert!(surface_wants_async_flip(&self.server_surface));

        tc1.destroy();
        desktop.commit(&self.win);
        assert!(!surface_wants_async_flip(&self.server_surface));

        let tc2 =
            tearing_mgr.get_tearing_control(&self.win.surface, &desktop.app.queue.handle(), ());
        tc2.set_presentation_hint(wp_tearing_control_v1::PresentationHint::Async);
        desktop.commit(&self.win);
        assert!(surface_wants_async_flip(&self.server_surface));
        assert!(desktop.app.conn.protocol_error().is_none());

        // Creating a second `wp_tearing_control_v1` on the same surface raises `tearing_control_exists`.
        let _tc_dup =
            tearing_mgr.get_tearing_control(&self.win.surface, &desktop.app.queue.handle(), ());
        desktop.pump();
        let err = desktop.app.conn.protocol_error().expect(
            "duplicate wp_tearing_control_v1 must trigger tearing_control_exists protocol error",
        );
        assert_eq!(
            err.code,
            server_tearing_mgr::Error::TearingControlExists as u32
        );
        assert_eq!(err.object_interface, "wp_tearing_control_manager_v1");
        let _ = tc2.id();
    }
}

fn assert_scanout(rec1: &PresentationRecord, interval: Duration) {
    assert_eq!(rec1.sync_outputs, 1);
    assert!(!rec1.discarded);
    let (sec_hi, sec_lo, nsec, refresh_ns, seq_hi, seq_lo, flags_bits) =
        rec1.presented.expect("presented event must be delivered");
    assert_timestamp(sec_hi, sec_lo, nsec);
    assert_eq!(
        u64::from(refresh_ns),
        u64::try_from(interval.as_nanos()).expect("interval fits u64")
    );
    assert_eq!((u64::from(seq_hi) << 32) | u64::from(seq_lo), 42);
    assert_eq!(
        flags_bits,
        (server_pres_fb::Kind::HwClock
            | server_pres_fb::Kind::HwCompletion
            | server_pres_fb::Kind::Vsync
            | server_pres_fb::Kind::ZeroCopy)
            .bits()
    );
}

fn assert_timestamp(sec_hi: u32, sec_lo: u32, nsec: u32) {
    assert_eq!((u64::from(sec_hi) << 32) | u64::from(sec_lo), 1234);
    assert_eq!(nsec, 567_890_123);
}
