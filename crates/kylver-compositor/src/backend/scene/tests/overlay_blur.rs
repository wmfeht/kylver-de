// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use kylver_tokens::{SemanticTokens, ThemeStore};

use super::backdrop_blur::render_no_cursor_frame;
use super::*;

struct OverlaySpec<'a> {
    key: &'a str,
    role: PanelRole,
    layer: PanelLayer,
    geom: (i32, i32, u32, u32),
}

fn setup_overlay_test_state(
    output_size: (u32, u32),
) -> (
    Display<KylverState>,
    KylverState,
    Connection,
    EventQueue<MockShellClient>,
    MockShellClient,
) {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut tokens = SemanticTokens::dark_default();
    tokens.transparency.frosted_glass = true;
    tokens.transparency.surface_opacity = 0.72;
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-overlay-blur-test".to_owned(),
        Size::new(output_size.0 as i32, output_size.1 as i32),
        true,
        None,
        None,
        None,
        ThemeStore::new(tokens),
    )
    .expect("init KylverState");
    let (conn, queue, client) = connect_mock_shell(&mut display, &mut state);
    (display, state, conn, queue, client)
}

fn create_overlay_panel(
    server: (&mut Display<KylverState>, &mut KylverState),
    shell: (
        &Connection,
        &mut EventQueue<MockShellClient>,
        &mut MockShellClient,
    ),
    spec: OverlaySpec<'_>,
) -> (WlSurface, KylverShellPanelV1) {
    let (display, state) = server;
    let (conn, queue, client) = shell;
    let qh = queue.handle();
    let comp = client.compositor.as_ref().expect("wl_compositor");
    let mgr = client.manager.as_ref().expect("shell manager");
    let surface = comp.create_surface(&qh, ());
    let panel = mgr.create_panel(
        &surface,
        None,
        spec.role,
        spec.layer,
        spec.key.to_owned(),
        &qh,
        (),
    );
    panel.set_geometry(spec.geom.0, spec.geom.1, spec.geom.2, spec.geom.3);
    panel.set_visible(1);
    surface.commit();
    pump_wayland_client((display, state), (conn, queue, client), 3);
    (surface, panel)
}

fn commit_input_region(
    server: (&mut Display<KylverState>, &mut KylverState),
    shell: (
        &Connection,
        &mut EventQueue<MockShellClient>,
        &mut MockShellClient,
    ),
    surface: &WlSurface,
    rects: Option<&[(i32, i32, i32, i32)]>,
) {
    let (display, state) = server;
    let (conn, queue, client) = shell;
    let qh = queue.handle();
    let comp = client.compositor.clone().expect("wl_compositor");
    if let Some(list) = rects {
        let region = comp.create_region(&qh, ());
        for &(x, y, w, h) in list {
            region.add(x, y, w, h);
        }
        surface.set_input_region(Some(&region));
        surface.commit();
        region.destroy();
    } else {
        surface.set_input_region(None);
        surface.commit();
    }
    pump_wayland_client((display, state), (conn, queue, client), 3);
}

fn build_spec_for_key(
    state: &KylverState,
    key: &str,
    glass: PanelGlassSpec,
    output_size: (u32, u32),
) -> super::panels::PanelDrawSpec {
    let rec = state
        .shell
        .panels()
        .find(|p| p.panel_key == key)
        .expect("mounted panel");
    let tokens = state.theme_store.snapshot().tokens.clone();
    build_panel_draw_spec(rec, glass, &tokens, output_size)
}

#[test]
fn notifications_toast_single_and_multiple_cards_blur_only_card_rects_not_monitor() {
    let output_size = (3840, 2160);
    let (mut display, mut state, conn, mut queue, mut client) =
        setup_overlay_test_state(output_size);
    let (surface, _panel) = create_overlay_panel(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        OverlaySpec {
            key: "notifications-toast",
            role: PanelRole::Notification,
            layer: PanelLayer::Overlay,
            geom: (0, 0, 3840, 2160),
        },
    );
    let glass = PanelGlassSpec {
        blur_px: 14,
        opacity_u8: 236,
    };
    let expected_radius = state.theme_store.snapshot().tokens.scaled_radius(12.0);

    // 1. Unset input_region on full-output notification overlay must produce zero blur regions.
    let unset = build_spec_for_key(&state, "notifications-toast", glass, output_size);
    assert!(
        unset.blur_regions.is_empty(),
        "full-output toast panel without input_region must never blur the monitor"
    );

    // 2. Explicitly empty input_region (zero active toasts) produces zero blur regions.
    commit_input_region(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        &surface,
        Some(&[]),
    );
    let empty = build_spec_for_key(&state, "notifications-toast", glass, output_size);
    assert!(empty.blur_regions.is_empty());

    // 3. Single toast card blurs strictly behind that card with rounded corners + shadow, and
    //    committing the updated input_region marks the compositor for redraw.
    state.needs_redraw = false;
    commit_input_region(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        &surface,
        Some(&[(3440, 48, 380, 96)]),
    );
    assert!(
        state.needs_redraw,
        "updating input_region on visible notification panel must schedule redraw"
    );
    let single = build_spec_for_key(&state, "notifications-toast", glass, output_size);
    assert_eq!(single.blur_regions.len(), 1);
    assert_eq!(
        single.blur_regions[0].rect,
        Rect::new(3440.0, 48.0, 380.0, 96.0)
    );
    assert_eq!(single.blur_regions[0].corner_radii_px, [expected_radius; 4]);
    assert_eq!(single.blur_regions[0].blur_px, 14);
    assert!(single.blur_regions[0].shadow_radius_px > 0.0);

    // 4. Two stacked toast cards with a 10px gap produce two distinct rounded blur regions.
    commit_input_region(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        &surface,
        Some(&[(3440, 48, 380, 96), (3440, 154, 380, 110)]),
    );
    let multi = build_spec_for_key(&state, "notifications-toast", glass, output_size);
    assert_eq!(multi.blur_regions.len(), 2);
    assert_eq!(
        multi.blur_regions[0].rect,
        Rect::new(3440.0, 48.0, 380.0, 96.0)
    );
    assert_eq!(
        multi.blur_regions[1].rect,
        Rect::new(3440.0, 154.0, 380.0, 110.0)
    );
    assert_eq!(multi.blur_regions[0].corner_radii_px, [expected_radius; 4]);
    assert_eq!(multi.blur_regions[1].corner_radii_px, [expected_radius; 4]);
    assert!(multi.blur_regions[0].shadow_radius_px > 0.0);
    assert!(multi.blur_regions[1].shadow_radius_px > 0.0);
}

#[test]
fn full_output_overlays_without_chrome_region_never_blur_monitor() {
    let output_size = (3840, 2160);
    let (mut display, mut state, conn, mut queue, mut client) =
        setup_overlay_test_state(output_size);
    let glass = PanelGlassSpec {
        blur_px: 18,
        opacity_u8: 235,
    };

    let cases = [
        ("luau-panel", PanelRole::Panel, PanelLayer::Top),
        ("luau-modal", PanelRole::Modal, PanelLayer::Overlay),
        ("launcher", PanelRole::Launcher, PanelLayer::Overlay),
        ("luau-hud", PanelRole::Hud, PanelLayer::Overlay),
        (
            CAPTURE_OVERLAY_PANEL_KEY,
            PanelRole::Modal,
            PanelLayer::Overlay,
        ),
        (
            crate::capture::CAPTURE_HUD_PANEL_KEY,
            PanelRole::Hud,
            PanelLayer::Overlay,
        ),
    ];

    for (key, role, layer) in cases {
        let (surface, _panel) = create_overlay_panel(
            (&mut display, &mut state),
            (&conn, &mut queue, &mut client),
            OverlaySpec {
                key,
                role,
                layer,
                geom: (0, 0, 3840, 2160),
            },
        );
        let unset = build_spec_for_key(&state, key, glass, output_size);
        assert!(
            unset.blur_regions.is_empty(),
            "{key} without custom blur rect or bounded input region must emit zero blur regions"
        );

        // Even an explicit full-output input_region acts as a click-catcher, never a fullscreen blur.
        commit_input_region(
            (&mut display, &mut state),
            (&conn, &mut queue, &mut client),
            &surface,
            Some(&[(0, 0, 3840, 2160)]),
        );
        let full_input = build_spec_for_key(&state, key, glass, output_size);
        assert!(
            full_input.blur_regions.is_empty(),
            "{key} with full-output input_region must still emit zero blur regions"
        );
    }
}

#[test]
fn dock_keeps_shelf_blur_without_a_second_shadow() {
    let output_size = (1280, 720);
    let (mut display, mut state, conn, mut queue, mut client) =
        setup_overlay_test_state(output_size);
    let key = "dock:DP-1";
    let (_surface, panel) = create_overlay_panel(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        OverlaySpec {
            key,
            role: PanelRole::Panel,
            layer: PanelLayer::Top,
            geom: (0, 288, 1280, 432),
        },
    );
    panel.set_blur_rect(400, 360, 480, 64, 14);
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        3,
    );
    let glass = PanelGlassSpec {
        blur_px: 14,
        opacity_u8: 153,
    };
    let draw = build_spec_for_key(&state, key, glass, output_size);
    let [shelf] = draw.blur_regions.as_slice() else {
        panic!("expected one shelf")
    };
    assert_eq!(
        (shelf.blur_px, shelf.opacity_u8),
        (glass.blur_px, glass.opacity_u8)
    );
    assert_eq!((shelf.shadow_radius_px, shelf.shadow_color[3]), (0., 0.));
}

#[test]
fn full_output_overlays_with_custom_blur_rect_blur_only_card_with_radius_and_shadow() {
    let output_size = (3840, 2160);
    let (mut display, mut state, conn, mut queue, mut client) =
        setup_overlay_test_state(output_size);
    let glass = PanelGlassSpec {
        blur_px: 16,
        opacity_u8: 232,
    };

    let cases = [
        (
            "luau-panel",
            PanelRole::Panel,
            PanelLayer::Top,
            (3440, 40, 360, 420, 12),
        ),
        (
            "luau-modal",
            PanelRole::Modal,
            PanelLayer::Overlay,
            (1620, 820, 600, 520, 12),
        ),
        (
            "launcher",
            PanelRole::Launcher,
            PanelLayer::Overlay,
            (1530, 700, 780, 760, 12),
        ),
    ];

    for (key, role, layer, (cx, cy, cw, ch, cr)) in cases {
        let (_surface, panel) = create_overlay_panel(
            (&mut display, &mut state),
            (&conn, &mut queue, &mut client),
            OverlaySpec {
                key,
                role,
                layer,
                geom: (0, 0, 3840, 2160),
            },
        );
        panel.set_blur_rect(cx, cy, cw, ch, cr);
        pump_wayland_client(
            (&mut display, &mut state),
            (&conn, &mut queue, &mut client),
            3,
        );

        let draw = build_spec_for_key(&state, key, glass, output_size);
        assert_eq!(draw.blur_regions.len(), 1, "{key} card blur region");
        assert_eq!(
            draw.blur_regions[0].rect,
            Rect::new(cx as f32, cy as f32, cw as f32, ch as f32)
        );
        assert_eq!(draw.blur_regions[0].corner_radii_px, [cr as f32; 4]);
        assert_eq!(draw.blur_regions[0].blur_px, 16);
        assert!(draw.blur_regions[0].shadow_radius_px > 0.0);

        // Clearing custom blur rect removes backdrop blur immediately without blurring monitor.
        panel.set_blur_rect(0, 0, 0, 0, 0);
        pump_wayland_client(
            (&mut display, &mut state),
            (&conn, &mut queue, &mut client),
            3,
        );
        let cleared = build_spec_for_key(&state, key, glass, output_size);
        assert!(
            cleared.blur_regions.is_empty(),
            "clearing {key} blur_rect must drop back to zero blur regions"
        );
    }
}

fn sync_and_submit_shell_frame(state: &mut KylverState, panel_host: &mut MemfdPanelHost) {
    let mut encoder = panel_host
        .context()
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let mut deferred = Vec::new();
    super::panels::sync_shell_panel_records(state, panel_host, &mut encoder, &mut deferred)
        .expect("sync initial frame");
    panel_host.context().queue().submit([encoder.finish()]);
    state.shell.flush_frame_dones();
}

fn default_panel_filter(
    state: &KylverState,
    output_size: (u32, u32),
) -> super::panels::PanelOutputFilter<'_> {
    let output_id = state.core.focused_output();
    super::panels::PanelOutputFilter {
        output_id,
        core_output: state.core.output(output_id),
        multi_output: false,
        has_fullscreen: false,
        exclude_capture_ui: false,
        isolating_window: false,
        logical_output_size: output_size,
    }
}

fn attach_and_commit_luau_panel(
    panel: &KylverShellPanelV1,
    ring: &kylver_protocol::shm_ring::ShmRingWriter,
    seq: u32,
) {
    if seq == 1 {
        panel.attach_ring(ring.as_fd(), ring.byte_size_u32());
        panel.set_blur_rect(900, 38, 360, 280, 12);
    }
    panel.commit_frame(
        seq % 2,
        seq,
        0,
        0,
        0,
        rune::text::ATLAS_SIZE,
        64,
        16,
        232,
        0,
    );
}

fn visible_draw_count(
    state: &KylverState,
    panel_host: &MemfdPanelHost,
    tokens: &SemanticTokens,
    output_size: (u32, u32),
) -> usize {
    super::panels::collect_visible_panel_draws_for_output(
        state,
        panel_host,
        tokens,
        &default_panel_filter(state, output_size),
    )
    .len()
}

fn setup_luau_panel_fixture(
    output_size: (u32, u32),
) -> (
    Display<KylverState>,
    KylverState,
    Connection,
    EventQueue<MockShellClient>,
    MockShellClient,
    KylverShellPanelV1,
    kylver_protocol::shm_ring::ShmRingWriter,
) {
    use crate::shell_protocol::LUAU_PANEL_KEY;
    use kylver_protocol::shm_ring::{RingLayout, ShmRingWriter};
    let (mut display, mut state, conn, mut queue, mut client) =
        setup_overlay_test_state(output_size);
    let (_surface, panel) = create_overlay_panel(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        OverlaySpec {
            key: LUAU_PANEL_KEY,
            role: PanelRole::Panel,
            layer: PanelLayer::Top,
            geom: (0, 0, output_size.0, output_size.1),
        },
    );
    let layout = RingLayout::new(16, rune::text::ATLAS_SIZE, 64).expect("ring layout");
    let ring = ShmRingWriter::create("luau-panel-stale-test", layout).expect("shm ring");
    (display, state, conn, queue, client, panel, ring)
}

struct RenderedLuauPanel {
    display: Display<KylverState>,
    state: KylverState,
    conn: Connection,
    queue: EventQueue<MockShellClient>,
    client: MockShellClient,
    panel: KylverShellPanelV1,
    ring: kylver_protocol::shm_ring::ShmRingWriter,
    panel_host: MemfdPanelHost,
    tokens: SemanticTokens,
    panel_id: PanelId,
    output_size: (u32, u32),
}

impl RenderedLuauPanel {
    fn mount(output_size: (u32, u32)) -> Self {
        let (mut display, mut state, conn, mut queue, mut client, panel, ring) =
            setup_luau_panel_fixture(output_size);
        let ctx = VulkanHostContext::new_headless_fallback().expect("headless VulkanHostContext");
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let tokens = SemanticTokens::dark_default();
        attach_and_commit_luau_panel(&panel, &ring, 1);
        pump_wayland_client(
            (&mut display, &mut state),
            (&conn, &mut queue, &mut client),
            3,
        );
        let panel_id = state
            .shell
            .panels()
            .find(|p| p.panel_key == crate::shell_protocol::LUAU_PANEL_KEY)
            .expect("luau-panel record")
            .id;
        sync_and_submit_shell_frame(&mut state, &mut panel_host);
        assert_eq!(
            visible_draw_count(&state, &panel_host, &tokens, output_size),
            1
        );
        Self {
            display,
            state,
            conn,
            queue,
            client,
            panel,
            ring,
            panel_host,
            tokens,
            panel_id,
            output_size,
        }
    }

    fn pump(&mut self) {
        pump_wayland_client(
            (&mut self.display, &mut self.state),
            (&self.conn, &mut self.queue, &mut self.client),
            3,
        );
    }

    fn record(&self) -> &crate::shell_protocol::ShellPanelRecord {
        self.state.shell.panel(self.panel_id).expect("panel")
    }

    fn draws(&self) -> usize {
        visible_draw_count(
            &self.state,
            &self.panel_host,
            &self.tokens,
            self.output_size,
        )
    }

    fn blockers(&self, caps: &OutputScanoutCaps) -> usize {
        super::scanout::collect_panel_blockers_for_focused(&self.state, caps).len()
    }

    fn assert_hidden(&self, caps: &OutputScanoutCaps, expect_blocker: usize) {
        assert!(self.record().freshness.is_awaiting());
        assert_eq!(self.draws(), 0);
        assert_eq!(self.blockers(caps), expect_blocker);
    }
}

#[test]
fn luau_panel_skips_stale_buffer_and_blur_after_hide_until_fresh_commit() {
    let output_size = (1280, 720);
    let mut fx = RenderedLuauPanel::mount(output_size);
    let caps = super::lock_and_ime::unscaled_scanout_caps(output_size);

    fx.panel.set_visible(0);
    fx.panel.set_visible(1);
    fx.pump();
    assert_eq!(fx.record().custom_blur_rect, None);
    fx.assert_hidden(&caps, 0);

    for seq in [2_u32, 3] {
        if seq == 3 {
            fx.panel.set_visible(0);
        }
        attach_and_commit_luau_panel(&fx.panel, &fx.ring, seq);
        if seq == 3 {
            fx.panel.set_visible(1);
        }
        fx.pump();
        fx.assert_hidden(&caps, 1);

        let rev_before = fx.state.structural_revision;
        sync_and_submit_shell_frame(&mut fx.state, &mut fx.panel_host);
        assert!(fx.state.structural_revision > rev_before);
        assert!(!fx.record().freshness.is_awaiting());
        assert_eq!(fx.draws(), 1);
    }
}

#[test]
fn luau_panel_pre_hide_pending_commit_does_not_clear_awaiting_commit() {
    let output_size = (1280, 720);
    let mut fx = RenderedLuauPanel::mount(output_size);
    let caps = super::lock_and_ime::unscaled_scanout_caps(output_size);

    attach_and_commit_luau_panel(&fx.panel, &fx.ring, 2);
    fx.panel.set_visible(0);
    fx.pump();
    assert!(fx.record().pending_commit.is_some());
    assert!(fx.record().freshness.is_awaiting_new());

    sync_and_submit_shell_frame(&mut fx.state, &mut fx.panel_host);
    assert!(fx.record().freshness.is_awaiting_new());

    fx.panel.set_visible(1);
    fx.pump();
    assert!(fx.record().freshness.is_awaiting_new());
    fx.assert_hidden(&caps, 0);

    attach_and_commit_luau_panel(&fx.panel, &fx.ring, 3);
    fx.pump();
    assert!(!fx.record().freshness.is_awaiting_new());
    fx.assert_hidden(&caps, 1);

    sync_and_submit_shell_frame(&mut fx.state, &mut fx.panel_host);
    assert!(!fx.record().freshness.is_awaiting());
    assert_eq!(fx.draws(), 1);
}

#[test]
fn luau_panel_pending_fresh_reverts_on_rehide_and_ring_replace() {
    let mut fx = RenderedLuauPanel::mount((1280, 720));

    fx.panel.set_visible(0);
    attach_and_commit_luau_panel(&fx.panel, &fx.ring, 2);
    fx.pump();
    assert!(fx.record().freshness.is_awaiting() && !fx.record().freshness.is_awaiting_new());

    fx.panel
        .attach_ring(fx.ring.as_fd(), fx.ring.byte_size_u32());
    fx.pump();
    assert!(fx.record().freshness.is_awaiting_new());

    attach_and_commit_luau_panel(&fx.panel, &fx.ring, 3);
    fx.pump();
    assert!(!fx.record().freshness.is_awaiting_new());

    fx.panel.set_visible(0);
    fx.pump();
    assert!(fx.record().freshness.is_awaiting_new());
    sync_and_submit_shell_frame(&mut fx.state, &mut fx.panel_host);
    assert!(fx.record().freshness.is_awaiting_new());
}

fn assert_single_panel_blur_rect(
    fx: &RenderedLuauPanel,
    expected: crate::shell_protocol::PanelBlurRect,
) {
    let draws = super::panels::collect_visible_panel_draws_for_output(
        &fx.state,
        &fx.panel_host,
        &fx.tokens,
        &default_panel_filter(&fx.state, fx.output_size),
    );
    let actual_draw = draws.first().and_then(|d| {
        d.blur_regions
            .first()
            .map(|r| (draws.len(), d.blur_regions.len(), r.rect.x, r.rect.width))
    });
    assert_eq!(
        (fx.record().custom_blur_rect, actual_draw),
        (
            Some(expected),
            Some((1, 1, expected.x as f32, expected.width as f32))
        )
    );
}

#[test]
fn luau_panel_switch_clears_previous_blur_and_waits_for_new_encoded_frame() {
    let output_size = (1280, 720);
    let mut fx = RenderedLuauPanel::mount(output_size);
    let caps = super::lock_and_ime::unscaled_scanout_caps(output_size);

    assert_single_panel_blur_rect(
        &fx,
        crate::shell_protocol::PanelBlurRect {
            x: 900,
            y: 38,
            width: 360,
            height: 280,
            corner_radius_px: 12,
        },
    );

    fx.panel.set_visible(0);
    fx.panel.set_blur_rect(120, 38, 280, 220, 10);
    fx.panel.set_visible(1);
    fx.pump();
    assert!(fx.record().freshness.is_awaiting_new());
    fx.assert_hidden(&caps, 0);

    attach_and_commit_luau_panel(&fx.panel, &fx.ring, 2);
    fx.pump();
    assert!(!fx.record().freshness.is_awaiting_new());
    fx.assert_hidden(&caps, 1);

    sync_and_submit_shell_frame(&mut fx.state, &mut fx.panel_host);
    assert!(!fx.record().freshness.is_awaiting());
    assert_single_panel_blur_rect(
        &fx,
        crate::shell_protocol::PanelBlurRect {
            x: 120,
            y: 38,
            width: 280,
            height: 220,
            corner_radius_px: 10,
        },
    );
}

#[test]
fn sub_output_tooltip_and_bar_preserve_bounded_blur_regions() {
    let output_size = (3840, 2160);
    let (mut display, mut state, conn, mut queue, mut client) =
        setup_overlay_test_state(output_size);
    let glass = PanelGlassSpec {
        blur_px: 14,
        opacity_u8: 230,
    };

    let (_tip_surf, tip_panel) = create_overlay_panel(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        OverlaySpec {
            key: "bar-tooltip",
            role: PanelRole::Hud,
            layer: PanelLayer::Overlay,
            geom: (120, 36, 160, 28),
        },
    );
    let tip_default = build_spec_for_key(&state, "bar-tooltip", glass, output_size);
    assert_eq!(tip_default.blur_regions.len(), 1);
    assert_eq!(
        tip_default.blur_regions[0].rect,
        Rect::new(120.0, 36.0, 160.0, 28.0)
    );
    assert!(
        tip_default.blur_regions[0]
            .corner_radii_px
            .iter()
            .all(|&r| r > 0.0)
    );
    assert!(tip_default.blur_regions[0].shadow_radius_px > 0.0);

    tip_panel.set_blur_rect(0, 0, 160, 28, 6);
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        3,
    );
    let tip_custom = build_spec_for_key(&state, "bar-tooltip", glass, output_size);
    assert_eq!(tip_custom.blur_regions.len(), 1);
    assert_eq!(tip_custom.blur_regions[0].corner_radii_px, [6.0; 4]);

    let (bar_surf, _bar_panel) = create_overlay_panel(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        OverlaySpec {
            key: "bar:HDMI-A-1",
            role: PanelRole::Bar,
            layer: PanelLayer::Bar,
            geom: (0, 0, 3840, 76),
        },
    );
    commit_input_region(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        &bar_surf,
        Some(&[]),
    );
    let bar_empty = build_spec_for_key(&state, "bar:HDMI-A-1", glass, output_size);
    assert!(
        bar_empty.blur_regions.is_empty(),
        "empty explicit bar input_region must emit zero blur regions"
    );
}

fn setup_multi_toast_e2e(
    dims: (u32, u32),
) -> (
    Display<KylverState>,
    KylverState,
    Connection,
    EventQueue<MockShellClient>,
    MockShellClient,
    MountedMockPanel,
    MountedMockPanel,
) {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut tokens = SemanticTokens::dark_default();
    tokens.surface.base = Rgba::from_rgb8(240, 20, 20);
    tokens.transparency.frosted_glass = true;
    tokens.transparency.surface_opacity = 0.72;
    tokens.effects.shadow_blur = 0.0;

    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-multi-toast-blur-e2e".to_owned(),
        Size::new(dims.0 as i32, dims.1 as i32),
        true,
        None,
        None,
        None,
        ThemeStore::new(tokens),
    )
    .expect("init KylverState");

    let (conn, queue, client) = connect_mock_shell(&mut display, &mut state);
    let qh = queue.handle();
    let underlay = mount_mock_shell_panel(
        (&mut display, &mut state),
        (&conn, &qh, &client),
        MockPanelSpec {
            panel_key: "sharp-green-underlay",
            layer: PanelLayer::Bottom,
            role: PanelRole::Panel,
            geom: (160, 0, 160, 240),
            bg: Color {
                r: 0.0,
                g: 0.92,
                b: 0.0,
                a: 1.0,
            },
            label: "",
            glass: PanelGlassSpec::default(),
        },
    );
    let toast = mount_mock_shell_panel(
        (&mut display, &mut state),
        (&conn, &qh, &client),
        MockPanelSpec {
            panel_key: "notifications-toast",
            layer: PanelLayer::Overlay,
            role: PanelRole::Notification,
            geom: (0, 0, dims.0, dims.1),
            bg: Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            },
            label: "",
            glass: PanelGlassSpec {
                blur_px: 12,
                opacity_u8: 0,
            },
        },
    );
    (display, state, conn, queue, client, underlay, toast)
}

fn assert_sharp_red_green_seam(rgba: &[u8], width: u32, y: u32, label: &str) {
    let left = pixel_at(rgba, width, 159, y);
    let right = pixel_at(rgba, width, 160, y);
    assert!(
        left[0] > 200 && left[1] < 40,
        "{label} left of seam must stay sharp red, got {left:?}"
    );
    assert!(
        right[1] > 200 && right[0] < 40,
        "{label} right of seam must stay sharp green, got {right:?}"
    );
}

#[test]
fn multi_toast_notification_panel_blurs_only_toast_cards_leaving_desktop_sharp() {
    let _gpu = scene_gpu_guard();
    let dims = (320_u32, 240_u32);
    let (mut display, mut state, conn, mut queue, mut client, _underlay, toast) =
        setup_multi_toast_e2e(dims);

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let (tex, view) = create_offscreen_target(
        panel_host.context(),
        dims.0,
        dims.1,
        wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
    );

    commit_input_region(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        &toast._surface,
        Some(&[(120, 20, 160, 56), (120, 100, 160, 56)]),
    );
    let (rep_two, rgba_two) = render_no_cursor_frame(
        (&mut scene_host, &mut state, &mut panel_host),
        (&tex, &view, dims),
        None,
    );
    assert_eq!(rep_two.blur_stats.backdrop_cache_misses, 2);
    assert_eq!(scene_host.backdrop_blur.cached_backdrop_count(), 2);
    assert!(
        rep_two.blur_stats.blur_coverage_ratio() < 0.75,
        "two toast cards must not trigger fullscreen blur, got coverage {}",
        rep_two.blur_stats.blur_coverage_ratio()
    );

    let card1_seam = pixel_at(&rgba_two, dims.0, 160, 48);
    assert!(card1_seam[0] > 50 && card1_seam[1] > 50);
    let card2_seam = pixel_at(&rgba_two, dims.0, 160, 128);
    assert!(card2_seam[0] > 50 && card2_seam[1] > 50);
    assert_sharp_red_green_seam(&rgba_two, dims.0, 200, "desktop");
    assert_sharp_red_green_seam(&rgba_two, dims.0, 88, "gap between toast cards");

    commit_input_region(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        &toast._surface,
        Some(&[(120, 20, 160, 56)]),
    );
    let (rep_one, _) = render_no_cursor_frame(
        (&mut scene_host, &mut state, &mut panel_host),
        (&tex, &view, dims),
        None,
    );
    assert_eq!(scene_host.backdrop_blur.cached_backdrop_count(), 1);
    assert_eq!(rep_one.blur_stats.backdrop_cache_hits, 1);

    commit_input_region(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        &toast._surface,
        Some(&[]),
    );
    let (rep_none, _) = render_no_cursor_frame(
        (&mut scene_host, &mut state, &mut panel_host),
        (&tex, &view, dims),
        None,
    );
    assert_eq!(scene_host.backdrop_blur.cached_backdrop_count(), 0);
    assert_eq!(rep_none.blur_stats.blur_passes_executed, 0);
}

#[test]
fn full_output_custom_blur_rect_suppressed_on_non_bar_and_square_on_fullscreen_bar() {
    let output_size = (1920, 1080);
    let (mut display, mut state, conn, mut queue, mut client) =
        setup_overlay_test_state(output_size);
    let glass = PanelGlassSpec {
        blur_px: 18,
        opacity_u8: 235,
    };

    let (_modal_surf, modal_panel) = create_overlay_panel(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        OverlaySpec {
            key: "luau-modal",
            role: PanelRole::Modal,
            layer: PanelLayer::Overlay,
            geom: (0, 0, 1920, 1080),
        },
    );
    modal_panel.set_blur_rect(0, 0, 1920, 1080, 14);
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        3,
    );
    let modal_draw = build_spec_for_key(&state, "luau-modal", glass, output_size);
    assert!(
        modal_draw.blur_regions.is_empty(),
        "full-output custom blur_rect on non-bar overlay must be suppressed"
    );

    let (_bar_surf, bar_panel) = create_overlay_panel(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        OverlaySpec {
            key: "bar:fullscreen-test",
            role: PanelRole::Bar,
            layer: PanelLayer::Bar,
            geom: (0, 0, 1920, 1080),
        },
    );
    bar_panel.set_blur_rect(0, 0, 1920, 1080, 14);
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        3,
    );
    let bar_draw = build_spec_for_key(&state, "bar:fullscreen-test", glass, output_size);
    assert_eq!(bar_draw.blur_regions.len(), 1);
    assert_eq!(
        bar_draw.blur_regions[0].corner_radii_px, [0.0; 4],
        "fullscreen panel blur region must force corner_radii_px = [0.0; 4] even with override"
    );
}

#[test]
fn fractional_scale_one_pixel_delta_still_suppresses_full_output_overlay_blur() {
    let output_size = (1098, 617);
    let (mut display, mut state, conn, mut queue, mut client) =
        setup_overlay_test_state(output_size);
    let glass = PanelGlassSpec {
        blur_px: 16,
        opacity_u8: 232,
    };

    let (surface, panel) = create_overlay_panel(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        OverlaySpec {
            key: "luau-modal",
            role: PanelRole::Modal,
            layer: PanelLayer::Overlay,
            geom: (0, 0, 1097, 616),
        },
    );
    let unset = build_spec_for_key(&state, "luau-modal", glass, output_size);
    assert!(
        unset.blur_regions.is_empty(),
        "1px fractional-scale rounding delta must still suppress unset full-output overlay blur"
    );

    commit_input_region(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        &surface,
        Some(&[(0, 0, 1097, 616)]),
    );
    let explicit_input = build_spec_for_key(&state, "luau-modal", glass, output_size);
    assert!(
        explicit_input.blur_regions.is_empty(),
        "1px fractional-scale rounding delta must still suppress full-output input_region blur"
    );

    panel.set_blur_rect(0, 0, 1097, 616, 12);
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        3,
    );
    let custom = build_spec_for_key(&state, "luau-modal", glass, output_size);
    assert!(
        custom.blur_regions.is_empty(),
        "1px fractional-scale rounding delta must still suppress full-output custom blur_rect"
    );
}

#[test]
fn sibling_panel_blur_regions_with_shadow_share_single_flush_and_stay_decoupled() {
    let _gpu = scene_gpu_guard();
    let dims = (320_u32, 240_u32);
    let (mut display, mut state, conn, mut queue, mut client, _underlay, toast) =
        setup_multi_toast_e2e(dims);
    {
        let mut tokens = state.theme_store.snapshot().tokens.clone();
        tokens.effects.shadow_blur = 16.0;
        let _ = state.theme_store.replace(tokens);
    }

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let (tex, view) = create_offscreen_target(
        panel_host.context(),
        dims.0,
        dims.1,
        wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
    );

    // Sibling cards positioned closely enough that card 0's shadow halo overlaps card 1.
    commit_input_region(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        &toast._surface,
        Some(&[(120, 20, 160, 56), (120, 84, 160, 56)]),
    );
    let (rep_two, _) = render_no_cursor_frame(
        (&mut scene_host, &mut state, &mut panel_host),
        (&tex, &view, dims),
        None,
    );
    assert_eq!(rep_two.blur_stats.backdrop_cache_misses, 2);
    assert_eq!(
        rep_two.scene_passes_encoded, 2,
        "sibling blur regions on one panel must share a single pre-panel flush and one final pass"
    );

    // Moving sibling 0 while sibling 1 stays fixed must keep sibling 1 as a cache hit.
    commit_input_region(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        &toast._surface,
        Some(&[(116, 16, 160, 56), (120, 84, 160, 56)]),
    );
    let (rep_moved, _) = render_no_cursor_frame(
        (&mut scene_host, &mut state, &mut panel_host),
        (&tex, &view, dims),
        None,
    );
    assert_eq!(
        rep_moved.blur_stats.backdrop_cache_misses, 1,
        "only the moved sibling should miss the backdrop cache"
    );
    assert_eq!(
        rep_moved.blur_stats.backdrop_cache_hits, 1,
        "unchanged sibling must remain a cache hit without coupling to sibling 0"
    );
    assert_eq!(rep_moved.scene_passes_encoded, 2);
}
