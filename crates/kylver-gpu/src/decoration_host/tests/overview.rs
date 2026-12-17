// SPDX-License-Identifier: MIT

use std::collections::HashSet;

use kylver_core::WindowId;
use rune::render::Instance;
use rune::text::Atlas;

use super::{
    DecorationDrawOutput, DecorationRenderHost, DecorationSurfaceId, PanelRenderOutput,
    VulkanHostContext, count_bright_pixels,
};

pub(super) struct OverviewScene<'a> {
    pub(super) ctx: &'a VulkanHostContext,
    pub(super) atlas: &'a Atlas,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) instances: &'a [Instance],
}

type OverviewRender = fn(
    &mut DecorationRenderHost,
    &VulkanHostContext,
    u64,
    u32,
    u32,
    &[Instance],
    &Atlas,
) -> Result<DecorationDrawOutput, crate::GpuError>;

impl OverviewScene<'_> {
    fn render(
        &self,
        host: &mut DecorationRenderHost,
        render: OverviewRender,
        key: u64,
    ) -> Result<DecorationDrawOutput, crate::GpuError> {
        render(
            host,
            self.ctx,
            key,
            self.width,
            self.height,
            self.instances,
            self.atlas,
        )
    }

    fn bright_pixels(
        &self,
        host: &DecorationRenderHost,
        meta: &DecorationDrawOutput,
        message: &str,
    ) -> usize {
        let rgba = host
            .output(meta.surface_id)
            .and_then(PanelRenderOutput::as_pixels)
            .expect(message);
        count_bright_pixels(rgba, meta.target_width, self.width, self.height)
    }
}

pub(super) struct Hud {
    render: OverviewRender,
    key: u64,
    id: DecorationSurfaceId,
    count: u64,
    name: &'static str,
    render_msg: &'static str,
    pixels_msg: &'static str,
    hit_msg: &'static str,
}

impl Hud {
    pub(super) const FILTER: Self = Self {
        render: DecorationRenderHost::render_overview_filter_bar,
        key: 0xF001,
        id: DecorationSurfaceId::OverviewFilterBar,
        count: 1,
        name: "filter bar",
        render_msg: "render overview filter bar",
        pixels_msg: "filter bar offscreen pixels",
        hit_msg: "filter bar cache hit",
    };
    pub(super) const EMPTY: Self = Self {
        render: DecorationRenderHost::render_overview_empty_state,
        key: 0xE001,
        id: DecorationSurfaceId::OverviewEmptyState,
        count: 2,
        name: "empty state",
        render_msg: "render overview empty state",
        pixels_msg: "empty state offscreen pixels",
        hit_msg: "empty state cache hit",
    };

    pub(super) fn check_cache(
        &self,
        host: &mut DecorationRenderHost,
        scene: &OverviewScene<'_>,
    ) -> usize {
        let meta = scene
            .render(host, self.render, self.key)
            .expect(self.render_msg);
        assert!(meta.rendered);
        assert_eq!(meta.surface_id, self.id);
        if self.id == DecorationSurfaceId::OverviewFilterBar {
            check_filter_size(&meta, scene);
        }
        assert_eq!(host.render_count(), self.count);
        let lit = scene.bright_pixels(host, &meta, self.pixels_msg);
        assert!(
            lit > 30,
            "expected bright glyph pixels in overview {}, got {lit}",
            self.name
        );
        let hit = scene
            .render(host, self.render, self.key)
            .expect(self.hit_msg);
        check_reuse(hit, meta);
        assert_eq!(host.render_count(), self.count);
        lit
    }
}

fn check_reuse(hit: DecorationDrawOutput, first: DecorationDrawOutput) {
    assert!(!hit.rendered);
    assert_eq!(hit.target_generation, first.target_generation);
}

fn check_filter_size(filter_meta: &DecorationDrawOutput, scene: &OverviewScene<'_>) {
    assert_eq!(filter_meta.content_width, scene.width);
    assert_eq!(filter_meta.content_height, scene.height);
}

pub(super) fn prune_label_keep_huds(
    host: &mut DecorationRenderHost,
    scene: &OverviewScene<'_>,
    win: WindowId,
) {
    // 3. Also render a WindowLabel, then call prune_windows with an EMPTY live set:
    //    WindowLabel must be evicted, while BOTH singleton overview HUDs are preserved!
    let _ = host
        .render_window_label(
            scene.ctx,
            win,
            0x5555,
            scene.width,
            scene.height,
            scene.instances,
            scene.atlas,
        )
        .expect("render window label");
    assert_eq!(host.window_surface_count(), 3);

    let empty_live: HashSet<WindowId> = HashSet::new();
    let pruned = host.prune_windows(&empty_live);
    assert_eq!(
        pruned,
        vec![DecorationSurfaceId::WindowLabel { window_id: win }]
    );
    assert_eq!(host.window_surface_count(), 2);
    check_huds_present(host);
}

fn check_huds_present(host: &DecorationRenderHost) {
    for id in [
        DecorationSurfaceId::OverviewFilterBar,
        DecorationSurfaceId::OverviewEmptyState,
    ] {
        assert!(host.output(id).is_some());
    }
}

pub(super) fn clear_huds_keep_label(
    host: &mut DecorationRenderHost,
    scene: &OverviewScene<'_>,
    win: WindowId,
) {
    // 4. Re-add WindowLabel, then call clear_overview_huds: removes only the two HUDs and
    //    preserves per-window surfaces; a second call is an empty no-op.
    let _ = host
        .render_window_label(
            scene.ctx,
            win,
            0x5555,
            scene.width,
            scene.height,
            scene.instances,
            scene.atlas,
        )
        .expect("re-render window label");
    let cleared_huds = host.clear_overview_huds();
    assert_eq!(
        cleared_huds,
        vec![
            DecorationSurfaceId::OverviewFilterBar,
            DecorationSurfaceId::OverviewEmptyState,
        ]
    );
    check_huds_absent(host);
    assert!(
        host.output(DecorationSurfaceId::WindowLabel { window_id: win })
            .is_some()
    );
    assert!(host.clear_overview_huds().is_empty());
}

fn check_huds_absent(host: &DecorationRenderHost) {
    assert!(
        host.output(DecorationSurfaceId::OverviewFilterBar)
            .is_none()
    );
    assert!(
        host.output(DecorationSurfaceId::OverviewEmptyState)
            .is_none()
    );
}

pub(super) fn reset_filter(
    host: &mut DecorationRenderHost,
    scene: &OverviewScene<'_>,
    filter_lit: usize,
) {
    // 5. Re-render overview HUDs, then verify handle_gpu_reset and switch_to_offscreen drop
    //    them and subsequent offscreen renders re-upload glyphs identically.
    let _ = scene
        .render(
            host,
            DecorationRenderHost::render_overview_filter_bar,
            0xF001,
        )
        .expect("re-render filter bar");
    host.handle_gpu_reset(scene.ctx).expect("gpu reset");
    assert!(
        host.output(DecorationSurfaceId::OverviewFilterBar)
            .is_none()
    );

    let after_reset = scene
        .render(
            host,
            DecorationRenderHost::render_overview_filter_bar,
            0xF001,
        )
        .expect("render filter bar after reset");
    assert!(after_reset.rendered);
    let rgba_after_reset = host
        .output(DecorationSurfaceId::OverviewFilterBar)
        .and_then(PanelRenderOutput::as_pixels)
        .expect("pixels after reset");
    assert_eq!(
        count_bright_pixels(
            rgba_after_reset,
            after_reset.target_width,
            scene.width,
            scene.height
        ),
        filter_lit,
        "overview filter bar glyphs must render identically after GPU reset"
    );
}

pub(super) fn switch_empty_offscreen(
    host: &mut DecorationRenderHost,
    scene: &OverviewScene<'_>,
    empty_lit: usize,
) {
    host.switch_to_offscreen();
    assert!(!host.prefers_dmabuf());
    check_huds_absent(host);
    let after_offscreen = scene
        .render(
            host,
            DecorationRenderHost::render_overview_empty_state,
            0xE001,
        )
        .expect("render empty state after switch_to_offscreen");
    assert!(after_offscreen.rendered);
    let rgba_after_offscreen = host
        .output(DecorationSurfaceId::OverviewEmptyState)
        .and_then(PanelRenderOutput::as_pixels)
        .expect("empty state offscreen pixels after switch");
    assert_eq!(
        count_bright_pixels(
            rgba_after_offscreen,
            after_offscreen.target_width,
            scene.width,
            scene.height
        ),
        empty_lit,
        "overview empty state glyphs must render identically after switch_to_offscreen"
    );
}

pub(super) fn check_headers(host: &mut DecorationRenderHost, scene: &OverviewScene<'_>) {
    let render = DecorationRenderHost::render_overview_section_header;
    let hdr = scene
        .render(host, render, 0x5EC1)
        .expect("render section header");
    assert!(hdr.rendered);
    assert_eq!(
        hdr.surface_id,
        DecorationSurfaceId::OverviewSectionHeader(0x5EC1)
    );
    let hit = scene
        .render(host, render, 0x5EC1)
        .expect("section header cache hit");
    assert!(!hit.rendered);
    assert_eq!(host.render_count(), 1);
    let _ = scene
        .render(host, render, 0x5EC2)
        .expect("render second section header");
}

pub(super) fn check_cards(host: &mut DecorationRenderHost, scene: &OverviewScene<'_>) {
    struct CardCase {
        render: OverviewRender,
        key: u64,
        second: u64,
        id: DecorationSurfaceId,
        first_msg: &'static str,
        hit_msg: &'static str,
        second_msg: &'static str,
    }
    let cards = [
        CardCase {
            render: DecorationRenderHost::render_overview_card_frame,
            key: 0xCA01,
            second: 0xCA02,
            id: DecorationSurfaceId::OverviewCardFrame(0xCA01),
            first_msg: "render card frame",
            hit_msg: "reuse card frame",
            second_msg: "render second card frame",
        },
        CardCase {
            render: DecorationRenderHost::render_overview_ghost_card,
            key: 0x6057_0001,
            second: 0x6057_0002,
            id: DecorationSurfaceId::OverviewGhostCard(0x6057_0001),
            first_msg: "render ghost card",
            hit_msg: "reuse ghost card",
            second_msg: "render second ghost card",
        },
    ];
    for case in cards {
        let card = scene
            .render(host, case.render, case.key)
            .expect(case.first_msg);
        assert!(card.rendered);
        assert_eq!(card.surface_id, case.id);
        let hit = scene
            .render(host, case.render, case.key)
            .expect(case.hit_msg);
        check_reuse(hit, card);
        let _ = scene
            .render(host, case.render, case.second)
            .expect(case.second_msg);
    }
    assert_eq!(host.window_surface_count(), 6);
}

pub(super) fn prune_variants(host: &mut DecorationRenderHost) {
    // 3. prune_overview_surfaces drops only unreferenced section headers, card frames, and
    //    ghost cards.
    let keep_headers: HashSet<u64> = [0x5EC1].into_iter().collect();
    let keep_cards: HashSet<u64> = [0xCA01].into_iter().collect();
    let keep_ghosts: HashSet<u64> = [0x6057_0001].into_iter().collect();
    let pruned = host.prune_overview_surfaces(&keep_headers, &keep_cards, &keep_ghosts);
    check_pruned_variants(&pruned);
    assert_eq!(host.window_surface_count(), 3);
    check_retained_variants(host);
}

fn check_retained_variants(host: &DecorationRenderHost) {
    assert!(
        host.output(DecorationSurfaceId::OverviewSectionHeader(0x5EC1))
            .is_some()
    );
    assert!(
        host.output(DecorationSurfaceId::OverviewCardFrame(0xCA01))
            .is_some()
    );
    assert!(
        host.output(DecorationSurfaceId::OverviewGhostCard(0x6057_0001))
            .is_some()
    );
}

pub(super) fn clear_variants(host: &mut DecorationRenderHost, scene: &OverviewScene<'_>) {
    // 4. clear_overview_huds drops ALL overview surfaces (headers, card frames, ghost cards,
    //    filter/empty) so closing overview leaks zero VRAM while preserving normal per-window
    //    surfaces.
    let win = WindowId(99);
    let _ = host
        .render_window_label(
            scene.ctx,
            win,
            0x9999,
            scene.width,
            scene.height,
            scene.instances,
            scene.atlas,
        )
        .expect("render normal window label");
    let cleared = host.clear_overview_huds();
    check_cleared_variants(&cleared);
    assert_eq!(host.window_surface_count(), 1);
    assert!(
        host.output(DecorationSurfaceId::WindowLabel { window_id: win })
            .is_some()
    );
}

fn check_pruned_variants(pruned: &[DecorationSurfaceId]) {
    assert_eq!(pruned.len(), 3);
    assert!(pruned.contains(&DecorationSurfaceId::OverviewSectionHeader(0x5EC2)));
    assert!(pruned.contains(&DecorationSurfaceId::OverviewCardFrame(0xCA02)));
    assert!(pruned.contains(&DecorationSurfaceId::OverviewGhostCard(0x6057_0002)));
}

fn check_cleared_variants(cleared: &[DecorationSurfaceId]) {
    assert_eq!(cleared.len(), 3);
    assert!(cleared.contains(&DecorationSurfaceId::OverviewSectionHeader(0x5EC1)));
    assert!(cleared.contains(&DecorationSurfaceId::OverviewCardFrame(0xCA01)));
    assert!(cleared.contains(&DecorationSurfaceId::OverviewGhostCard(0x6057_0001)));
}
