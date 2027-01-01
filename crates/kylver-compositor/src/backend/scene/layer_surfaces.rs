// SPDX-License-Identifier: MIT

use kylver_core::{LayerLevel, OutputId, Rect};
use kylver_gpu::{OutputScanoutCaps, OverlayBlocker, OverlayBlockerKind, SceneItem, SceneQuad};
use smithay::{
    desktop::{PopupKind, PopupManager},
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{IsAlive, Logical, Point},
};

use crate::{
    layer_shell::LayerSurfaceRecord,
    state::{KylverState, resolve_committed_surface_size},
};

use super::{
    backdrop::PlannedPanelBackdrop,
    hdr_resolve::{
        OutputHdrFrameState, build_surface_scene_item, is_10bit_resolved_buffer,
        surface_desc_is_hdr,
    },
    output_viewport::OutputSceneViewport,
    quads::{
        collect_surface_tree_back_to_front, resolve_surface_logical_draw_size, screen_pose,
        snap_coord_to_physical_grid,
    },
    render_backdrop::PanelLayerPlanCtx,
    scanout::logical_to_physical_scanout_rect,
    types::{ResolvedSurfaceBuffer, SyncedSurfaceBuffers},
};

pub(super) const NON_OVERLAY_LAYER_LEVELS: &[LayerLevel] =
    &[LayerLevel::Background, LayerLevel::Bottom, LayerLevel::Top];

pub(super) const OVERLAY_LAYER_LEVELS: &[LayerLevel] = &[LayerLevel::Overlay];

pub(super) struct LayerEmitCtx<'a> {
    pub(super) state: &'a KylverState,
    pub(super) synced: &'a SyncedSurfaceBuffers,
    pub(super) viewport: &'a OutputSceneViewport,
    pub(super) hdr_ctx: &'a OutputHdrFrameState,
    pub(super) px_per_logical: (f32, f32),
    pub(super) isolating_window: bool,
    pub(super) has_fullscreen: bool,
    pub(super) overview_active: bool,
    pub(super) show_top_chrome: bool,
    pub(super) client_blur_px: u32,
}

impl LayerEmitCtx<'_> {
    pub(super) fn should_emit_layers(&self) -> bool {
        !self.isolating_window && !self.state.core.is_locked()
    }

    pub(super) fn top_chrome_placement(&self) -> (bool, bool) {
        top_chrome_placement(
            self.isolating_window || self.state.core.is_locked(),
            self.has_fullscreen,
            self.overview_active,
            self.show_top_chrome,
        )
    }
}

pub(super) const fn top_chrome_placement(
    isolating_or_locked: bool,
    has_fullscreen: bool,
    overview_active: bool,
    show_top_chrome: bool,
) -> (bool, bool) {
    let eligible = !isolating_or_locked && !has_fullscreen;
    let behind_overview = eligible && overview_active && !show_top_chrome;
    let above_stage = eligible && (!overview_active || show_top_chrome);
    (behind_overview, above_stage)
}

pub(super) const fn uses_tier2_window_backdrop(floating: bool, has_layer_underlay: bool) -> bool {
    floating || has_layer_underlay
}

pub(super) const fn layer_popup_origin(
    record: &LayerSurfaceRecord,
    popup_loc: Point<i32, Logical>,
    popup_geo_loc: Point<i32, Logical>,
) -> (i32, i32) {
    (
        record
            .geometry
            .x
            .saturating_add(popup_loc.x)
            .saturating_sub(popup_geo_loc.x),
        record
            .geometry
            .y
            .saturating_add(popup_loc.y)
            .saturating_sub(popup_geo_loc.y),
    )
}

pub(super) fn snapped_surface_draw_rect(
    origin: (f32, f32),
    sub_offset: Point<i32, Logical>,
    resolved: &ResolvedSurfaceBuffer,
    px_per_logical: (f32, f32),
) -> Rect {
    let local_x = snap_coord_to_physical_grid(origin.0, px_per_logical.0);
    let local_y = snap_coord_to_physical_grid(origin.1, px_per_logical.1);
    let (eff_w, eff_h, _, _) = resolve_surface_logical_draw_size(resolved, px_per_logical, true);
    Rect::new(
        local_x + sub_offset.x as f32,
        local_y + sub_offset.y as f32,
        eff_w,
        eff_h,
    )
}

pub(super) fn collect_layer_popups_back_to_front(
    record: &LayerSurfaceRecord,
) -> Vec<(PopupKind, Point<i32, Logical>)> {
    // PopupManager yields children before parents; reverse so parents draw behind submenus.
    let mut popups: Vec<_> = PopupManager::popups_for_surface(&record.wl_surface).collect();
    popups.reverse();
    popups
}

fn emit_snapped_surface_tree(
    items: &mut Vec<SceneItem<'_>>,
    ctx: &LayerEmitCtx<'_>,
    root: &WlSurface,
    origin: (f32, f32),
    backdrop_ctx: &PanelLayerPlanCtx<'_>,
    planned_backdrops: &mut Vec<PlannedPanelBackdrop>,
) {
    for (surf, sub_offset) in collect_surface_tree_back_to_front(root, (0, 0)) {
        let Some(resolved) = ctx.synced.get(&surf) else {
            continue;
        };
        let draw_rect = snapped_surface_draw_rect(origin, sub_offset, resolved, ctx.px_per_logical);
        let alpha = crate::alpha_modifier::surface_alpha_multiplier(&surf);
        if alpha > 0.01 {
            let plans = super::client_blur::rect_surface_client_blur_plans(
                &surf,
                resolved,
                draw_rect,
                ctx.client_blur_px,
            );
            super::client_blur::push_planned_client_backdrops(
                backdrop_ctx,
                &plans,
                items,
                planned_backdrops,
            );
        }
        let mut quad = SceneQuad::new(screen_pose(draw_rect, alpha));
        quad.uv_rect = resolved.src_uv;
        let is_10bit = is_10bit_resolved_buffer(resolved);
        let color = ctx
            .hdr_ctx
            .surface_color_and_icc(ctx.state, None, &surf, is_10bit);
        quad.color_uniforms = color.uniforms;
        quad.icc_digest = color.icc_digest;
        let is_hdr = surface_desc_is_hdr(&surf);
        items.push(build_surface_scene_item(resolved, quad, is_hdr));
    }
}

pub(super) fn emit_layer_level(
    items: &mut Vec<SceneItem<'_>>,
    ctx: &LayerEmitCtx<'_>,
    layer: LayerLevel,
    backdrop_ctx: &PanelLayerPlanCtx<'_>,
    planned_backdrops: &mut Vec<PlannedPanelBackdrop>,
) {
    if !ctx.should_emit_layers() {
        return;
    }
    let output_id = ctx.viewport.scene_output_id;
    for record in ctx
        .state
        .layer_shell
        .mapped_surfaces_for_output_and_layer(output_id, layer)
    {
        if !record.wl_surface.alive() {
            continue;
        }
        emit_snapped_surface_tree(
            items,
            ctx,
            &record.wl_surface,
            (record.geometry.x as f32, record.geometry.y as f32),
            backdrop_ctx,
            planned_backdrops,
        );
    }
}

pub(super) fn emit_layer_popups_for_layers(
    items: &mut Vec<SceneItem<'_>>,
    ctx: &LayerEmitCtx<'_>,
    layers: &[LayerLevel],
    backdrop_ctx: &PanelLayerPlanCtx<'_>,
    planned_backdrops: &mut Vec<PlannedPanelBackdrop>,
) {
    if !ctx.should_emit_layers() {
        return;
    }
    let output_id = ctx.viewport.scene_output_id;
    for &layer in layers {
        for record in ctx
            .state
            .layer_shell
            .mapped_surfaces_for_output_and_layer(output_id, layer)
        {
            if !record.wl_surface.alive() {
                continue;
            }
            for (popup, popup_loc) in collect_layer_popups_back_to_front(record) {
                let popup_wl = popup.wl_surface();
                if !popup_wl.alive() {
                    continue;
                }
                let origin = layer_popup_origin(record, popup_loc, popup.geometry().loc);
                emit_snapped_surface_tree(
                    items,
                    ctx,
                    popup_wl,
                    (origin.0 as f32, origin.1 as f32),
                    backdrop_ctx,
                    planned_backdrops,
                );
            }
        }
    }
}

pub(crate) const fn layer_surface_blocks_scanout(layer: LayerLevel, has_fullscreen: bool) -> bool {
    match layer {
        LayerLevel::Background | LayerLevel::Bottom => false,
        LayerLevel::Top => !has_fullscreen,
        LayerLevel::Overlay => true,
    }
}

fn union_rect_opt(acc: &mut Option<Rect>, rect: Rect) {
    *acc = Some(match *acc {
        None => rect,
        Some(prev) => {
            let x0 = prev.x.min(rect.x);
            let y0 = prev.y.min(rect.y);
            let x1 = (prev.x + prev.width).max(rect.x + rect.width);
            let y1 = (prev.y + prev.height).max(rect.y + rect.height);
            Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
        }
    });
}

pub(crate) fn layer_tree_logical_bounds(
    state: &KylverState,
    root: &WlSurface,
    origin: (i32, i32),
    fallback_size: (i32, i32),
) -> Option<Rect> {
    let root_id = root.id();
    let mut bounds = None;
    for (surf, loc) in collect_surface_tree_back_to_front(root, origin) {
        let fallback = (surf.id() == root_id).then_some(fallback_size);
        let size = resolve_committed_surface_size(&surf, state.track_renderer_buffers, None)
            .map(|sz| (sz.width, sz.height))
            .or(fallback);
        if let Some((w, h)) = size
            && w > 0
            && h > 0
        {
            union_rect_opt(
                &mut bounds,
                Rect::new(loc.x as f32, loc.y as f32, w as f32, h as f32),
            );
        }
    }
    bounds
}

fn layer_tree_blocker_opacity(state: &KylverState, root: &WlSurface) -> u8 {
    let mut any_mapped = false;
    let mut any_visible = false;
    let mut min_alpha = 1.0_f32;
    for (surf, _) in collect_surface_tree_back_to_front(root, (0, 0)) {
        let has_size = resolve_committed_surface_size(&surf, state.track_renderer_buffers, None)
            .is_some_and(|sz| sz.width > 0 && sz.height > 0);
        if !has_size {
            continue;
        }
        any_mapped = true;
        let alpha = crate::alpha_modifier::surface_alpha_multiplier(&surf);
        if alpha > 0.0 {
            any_visible = true;
        }
        min_alpha = min_alpha.min(alpha);
    }
    if !any_mapped || !any_visible {
        0
    } else if min_alpha >= 1.0 {
        u8::MAX
    } else {
        ((min_alpha * 255.0).floor() as u8).clamp(1, 254)
    }
}

fn push_layer_blocker(
    bounds: Option<Rect>,
    opacity_u8: u8,
    caps: &OutputScanoutCaps,
    blockers: &mut Vec<OverlayBlocker>,
) {
    if let Some(rect) = bounds {
        blockers.push(OverlayBlocker {
            kind: OverlayBlockerKind::ShellPanel,
            rect: logical_to_physical_scanout_rect(rect, caps),
            visible: true,
            blur_px: 0,
            opacity_u8,
        });
    }
}

pub(crate) fn push_layer_surface_blockers(
    state: &KylverState,
    output_id: OutputId,
    has_fullscreen: bool,
    caps: &OutputScanoutCaps,
    blockers: &mut Vec<OverlayBlocker>,
) {
    if state.core.is_locked() {
        return;
    }
    for record in state.layer_shell.mapped_surfaces_for_output(output_id) {
        if !record.wl_surface.alive() {
            continue;
        }
        if layer_surface_blocks_scanout(record.current.layer, has_fullscreen) {
            let bounds = layer_tree_logical_bounds(
                state,
                &record.wl_surface,
                (record.geometry.x, record.geometry.y),
                (record.geometry.width.max(0), record.geometry.height.max(0)),
            );
            let opacity_u8 = layer_tree_blocker_opacity(state, &record.wl_surface);
            push_layer_blocker(bounds, opacity_u8, caps, blockers);
        }
        let popups_block = record.current.layer == LayerLevel::Overlay || !has_fullscreen;
        if !popups_block {
            continue;
        }
        for (popup, popup_loc) in PopupManager::popups_for_surface(&record.wl_surface) {
            let popup_wl = popup.wl_surface();
            if !popup_wl.alive() {
                continue;
            }
            let popup_geo = popup.geometry();
            let origin = layer_popup_origin(record, popup_loc, popup_geo.loc);
            let bounds = layer_tree_logical_bounds(
                state,
                popup_wl,
                origin,
                (popup_geo.size.w.max(0), popup_geo.size.h.max(0)),
            );
            let opacity_u8 = layer_tree_blocker_opacity(state, popup_wl);
            push_layer_blocker(bounds, opacity_u8, caps, blockers);
        }
    }
}

#[cfg(test)]
pub(crate) mod test_helpers {
    use std::{
        ffi::CString,
        fs::File,
        os::{
            fd::AsFd,
            unix::{
                io::{OwnedFd, RawFd},
                net::UnixStream,
            },
        },
        sync::{Arc, Mutex},
    };

    use kylver_core::{Action, OutputId, Size};
    use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
    use smithay::reexports::{
        wayland_protocols_wlr::layer_shell::v1::server::{
            zwlr_layer_shell_v1::ZwlrLayerShellV1, zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        },
        wayland_server::{Display, Resource},
    };
    use wayland_client::{
        Connection, EventQueue, Proxy, QueueHandle,
        backend::{
            Backend, ObjectData, ObjectId as ClientObjectId,
            protocol::{Argument, Message},
        },
        delegate_noop,
        protocol::{
            wl_buffer, wl_callback, wl_compositor, wl_output, wl_registry, wl_shm, wl_shm_pool,
            wl_subcompositor, wl_subsurface, wl_surface,
        },
    };
    use wayland_protocols::xdg::shell::client::{
        xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
    };

    use crate::state::{ClientState, KylverState};

    #[derive(Default)]
    pub(crate) struct LayerLog {
        pub(crate) configures: Vec<(u32, u32, u32)>,
    }

    struct NoopData;
    impl ObjectData for NoopData {
        fn event(
            self: Arc<Self>,
            _: &Backend,
            _: Message<ClientObjectId, OwnedFd>,
        ) -> Option<Arc<dyn ObjectData>> {
            None
        }
        fn destroyed(&self, _: ClientObjectId) {}
    }

    struct LayerData(Arc<Mutex<LayerLog>>);
    impl ObjectData for LayerData {
        fn event(
            self: Arc<Self>,
            _: &Backend,
            msg: Message<ClientObjectId, OwnedFd>,
        ) -> Option<Arc<dyn ObjectData>> {
            if msg.opcode == 0
                && let [Argument::Uint(serial), Argument::Uint(w), Argument::Uint(h)] =
                    msg.args.as_slice()
            {
                self.0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .configures
                    .push((*serial, *w, *h));
            }
            None
        }
        fn destroyed(&self, _: ClientObjectId) {}
    }

    #[derive(Default)]
    pub(crate) struct TestGlobals {
        pub(crate) compositor: Option<wl_compositor::WlCompositor>,
        pub(crate) subcompositor: Option<wl_subcompositor::WlSubcompositor>,
        pub(crate) shm: Option<wl_shm::WlShm>,
        pub(crate) wm_base: Option<xdg_wm_base::XdgWmBase>,
        pub(crate) outputs: Vec<wl_output::WlOutput>,
        pub(crate) layer_shell_global: Option<(u32, u32)>,
        pub(crate) registry: Option<wl_registry::WlRegistry>,
        pub(crate) last_xdg_serial: Option<u32>,
    }

    impl wayland_client::Dispatch<wl_registry::WlRegistry, ()> for TestGlobals {
        fn event(
            state: &mut Self,
            reg: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            (): &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                    }
                    "wl_subcompositor" => {
                        state.subcompositor = Some(reg.bind(name, version.min(1), qh, ()));
                    }
                    "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
                    "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
                    "wl_output" => state.outputs.push(reg.bind(name, version.min(4), qh, ())),
                    "zwlr_layer_shell_v1" => state.layer_shell_global = Some((name, version)),
                    _ => {}
                }
            }
        }
    }

    impl wayland_client::Dispatch<xdg_wm_base::XdgWmBase, ()> for TestGlobals {
        fn event(
            _: &mut Self,
            wm: &xdg_wm_base::XdgWmBase,
            event: xdg_wm_base::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm.pong(serial);
            }
        }
    }

    impl wayland_client::Dispatch<xdg_surface::XdgSurface, ()> for TestGlobals {
        fn event(
            state: &mut Self,
            xdg: &xdg_surface::XdgSurface,
            event: xdg_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                state.last_xdg_serial = Some(serial);
                xdg.ack_configure(serial);
            }
        }
    }

    delegate_noop!(TestGlobals: ignore wl_compositor::WlCompositor);
    delegate_noop!(TestGlobals: ignore wl_subcompositor::WlSubcompositor);
    delegate_noop!(TestGlobals: ignore wl_subsurface::WlSubsurface);
    delegate_noop!(TestGlobals: ignore wl_shm::WlShm);
    delegate_noop!(TestGlobals: ignore wl_shm_pool::WlShmPool);
    delegate_noop!(TestGlobals: ignore wl_buffer::WlBuffer);
    delegate_noop!(TestGlobals: ignore wl_surface::WlSurface);
    delegate_noop!(TestGlobals: ignore wl_output::WlOutput);
    delegate_noop!(TestGlobals: ignore wl_callback::WlCallback);
    delegate_noop!(TestGlobals: ignore xdg_positioner::XdgPositioner);
    delegate_noop!(TestGlobals: ignore xdg_popup::XdgPopup);
    delegate_noop!(TestGlobals: ignore xdg_toplevel::XdgToplevel);

    struct HeldWaylandObjects {
        _surface: wl_surface::WlSurface,
        _subsurface: Option<wl_subsurface::WlSubsurface>,
        xdg_surface: Option<xdg_surface::XdgSurface>,
        xdg_popup: Option<xdg_popup::XdgPopup>,
        _xdg_toplevel: Option<xdg_toplevel::XdgToplevel>,
    }

    pub(crate) struct TestLayerClient {
        _server_client: smithay::reexports::wayland_server::Client,
        pub(crate) conn: Connection,
        pub(crate) queue: EventQueue<TestGlobals>,
        pub(crate) globals: TestGlobals,
        layer_shell: ClientObjectId,
        buffers: Vec<(File, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer)>,
        held_objects: Vec<HeldWaylandObjects>,
    }

    pub(crate) fn make_state(size: Size) -> (Display<KylverState>, KylverState) {
        let display = Display::new().expect("display");
        let state = KylverState::new(
            display.handle(),
            "kylver-layer-scene-test".to_owned(),
            size,
            false,
            None,
            None,
            None,
        )
        .expect("state");
        (display, state)
    }

    impl TestLayerClient {
        pub(crate) fn connect(display: &mut Display<KylverState>, state: &mut KylverState) -> Self {
            let (server_stream, client_stream) = UnixStream::pair().expect("socket pair");
            let server_client = display
                .handle()
                .insert_client(server_stream, Arc::new(ClientState::default()))
                .expect("insert client");
            let conn = Connection::from_socket(client_stream).expect("conn");
            let queue = conn.new_event_queue::<TestGlobals>();
            let qh = queue.handle();
            let registry = conn.display().get_registry(&qh, ());
            let globals = TestGlobals {
                registry: Some(registry),
                ..TestGlobals::default()
            };
            let mut client = Self {
                _server_client: server_client,
                conn,
                queue,
                globals,
                layer_shell: ClientObjectId::null(),
                buffers: Vec::new(),
                held_objects: Vec::new(),
            };
            client.pump(display, state);
            let (global_name, max_ver) = client
                .globals
                .layer_shell_global
                .expect("zwlr_layer_shell_v1 global");
            let ver = max_ver.min(5);
            let reg = client.globals.registry.as_ref().expect("registry");
            client.layer_shell = client
                .conn
                .backend()
                .send_request(
                    Message {
                        sender_id: reg.id(),
                        opcode: 0,
                        args: vec![
                            Argument::Uint(global_name),
                            Argument::Str(Some(Box::new(
                                CString::new("zwlr_layer_shell_v1").expect("cstr"),
                            ))),
                            Argument::Uint(ver),
                            Argument::NewId(ClientObjectId::null()),
                        ]
                        .into(),
                    },
                    Some(Arc::new(NoopData)),
                    Some((ZwlrLayerShellV1::interface(), ver)),
                )
                .expect("bind zwlr_layer_shell_v1");
            client.pump(display, state);
            client
        }

        pub(crate) fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
            for _ in 0..8 {
                let _ = self.conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                let _ = self.queue.dispatch_pending(&mut self.globals);
                if let Some(guard) = self.conn.prepare_read() {
                    let _ = guard.read();
                }
                let _ = self.queue.dispatch_pending(&mut self.globals);
            }
        }

        pub(crate) fn make_shm_buffer(&mut self, w: i32, h: i32) -> wl_buffer::WlBuffer {
            let stride = w * 4;
            let len = (stride * h) as usize;
            let fd = memfd_create(
                "kylver-layer-scene-test",
                MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
            )
            .expect("memfd");
            let file = File::from(fd);
            file.set_len(len as u64).expect("set_len");
            let _ = fcntl_add_seals(&file, SealFlags::SHRINK);
            let qh = self.queue.handle();
            let pool = self.globals.shm.as_ref().expect("shm").create_pool(
                file.as_fd(),
                len as i32,
                &qh,
                (),
            );
            let buf = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, &qh, ());
            self.buffers.push((file, pool, buf.clone()));
            buf
        }

        fn send_ls(
            &self,
            id: &ClientObjectId,
            opcode: u16,
            args: Vec<Argument<ClientObjectId, RawFd>>,
        ) {
            let _ = self.conn.backend().send_request(
                Message {
                    sender_id: id.clone(),
                    opcode,
                    args: args.into(),
                },
                None,
                None,
            );
        }

        pub(crate) fn create_mapped_layer(
            &mut self,
            display: &mut Display<KylverState>,
            state: &mut KylverState,
            layer: u32,
            namespace: &str,
            size: (u32, u32),
            keyboard_interactivity: u32,
        ) -> (
            wl_surface::WlSurface,
            ClientObjectId,
            kylver_core::LayerSurfaceId,
        ) {
            let qh = self.queue.handle();
            let surf = self
                .globals
                .compositor
                .as_ref()
                .expect("compositor")
                .create_surface(&qh, ());
            let log = Arc::new(Mutex::new(LayerLog::default()));
            let ls_id = self
                .conn
                .backend()
                .send_request(
                    Message {
                        sender_id: self.layer_shell.clone(),
                        opcode: 0,
                        args: vec![
                            Argument::NewId(ClientObjectId::null()),
                            Argument::Object(surf.id()),
                            Argument::Object(ClientObjectId::null()),
                            Argument::Uint(layer),
                            Argument::Str(Some(Box::new(CString::new(namespace).expect("cstr")))),
                        ]
                        .into(),
                    },
                    Some(Arc::new(LayerData(Arc::clone(&log)))),
                    Some((ZwlrLayerSurfaceV1::interface(), 5)),
                )
                .expect("get_layer_surface");
            self.send_ls(
                &ls_id,
                0,
                vec![Argument::Uint(size.0), Argument::Uint(size.1)],
            );
            self.send_ls(&ls_id, 4, vec![Argument::Uint(keyboard_interactivity)]);
            surf.commit();
            self.pump(display, state);
            let serial = log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .configures
                .last()
                .map(|c| c.0)
                .expect("initial configure");
            self.send_ls(&ls_id, 6, vec![Argument::Uint(serial)]);
            let buf = self.make_shm_buffer(size.0 as i32, size.1 as i32);
            surf.attach(Some(&buf), 0, 0);
            surf.commit();
            self.pump(display, state);
            let rec_id = state
                .layer_shell
                .all_mapped_records()
                .find(|r| r.namespace == namespace)
                .map(|r| r.id)
                .expect("mapped layer record");
            self.held_objects.push(HeldWaylandObjects {
                _surface: surf.clone(),
                _subsurface: None,
                xdg_surface: None,
                xdg_popup: None,
                _xdg_toplevel: None,
            });
            (surf, ls_id, rec_id)
        }

        pub(crate) fn add_subsurface(
            &mut self,
            display: &mut Display<KylverState>,
            state: &mut KylverState,
            parent: &wl_surface::WlSurface,
            pos: (i32, i32),
            size: (i32, i32),
        ) -> wl_surface::WlSurface {
            let qh = self.queue.handle();
            let sub_wl = self
                .globals
                .compositor
                .as_ref()
                .expect("compositor")
                .create_surface(&qh, ());
            let sub = self
                .globals
                .subcompositor
                .as_ref()
                .expect("subcompositor")
                .get_subsurface(&sub_wl, parent, &qh, ());
            sub.set_position(pos.0, pos.1);
            let buf = self.make_shm_buffer(size.0, size.1);
            sub_wl.attach(Some(&buf), 0, 0);
            sub_wl.commit();
            parent.commit();
            self.pump(display, state);
            self.held_objects.push(HeldWaylandObjects {
                _surface: sub_wl.clone(),
                _subsurface: Some(sub),
                xdg_surface: None,
                xdg_popup: None,
                _xdg_toplevel: None,
            });
            sub_wl
        }

        pub(crate) fn add_layer_popup(
            &mut self,
            display: &mut Display<KylverState>,
            state: &mut KylverState,
            layer_surface_id: &ClientObjectId,
            anchor_rect: (i32, i32, i32, i32),
            size: (i32, i32),
            offset: (i32, i32),
        ) -> (wl_surface::WlSurface, xdg_popup::XdgPopup) {
            let qh = self.queue.handle();
            let wm = self.globals.wm_base.as_ref().expect("xdg_wm_base").clone();
            let surf = self
                .globals
                .compositor
                .as_ref()
                .expect("compositor")
                .create_surface(&qh, ());
            let xdg = wm.get_xdg_surface(&surf, &qh, ());
            let pos = wm.create_positioner(&qh, ());
            pos.set_size(size.0, size.1);
            pos.set_anchor_rect(anchor_rect.0, anchor_rect.1, anchor_rect.2, anchor_rect.3);
            pos.set_offset(offset.0, offset.1);
            let popup = xdg.get_popup(None, &pos, &qh, ());
            self.send_ls(layer_surface_id, 5, vec![Argument::Object(popup.id())]);
            surf.commit();
            self.pump(display, state);
            let buf = self.make_shm_buffer(size.0, size.1);
            surf.attach(Some(&buf), 0, 0);
            surf.commit();
            self.pump(display, state);
            self.held_objects.push(HeldWaylandObjects {
                _surface: surf.clone(),
                _subsurface: None,
                xdg_surface: Some(xdg),
                xdg_popup: Some(popup.clone()),
                _xdg_toplevel: None,
            });
            (surf, popup)
        }

        pub(crate) fn add_nested_popup(
            &mut self,
            display: &mut Display<KylverState>,
            state: &mut KylverState,
            parent_popup: &xdg_popup::XdgPopup,
            size: (i32, i32),
        ) -> wl_surface::WlSurface {
            let qh = self.queue.handle();
            let wm = self.globals.wm_base.as_ref().expect("xdg_wm_base").clone();
            let surf = self
                .globals
                .compositor
                .as_ref()
                .expect("compositor")
                .create_surface(&qh, ());
            let xdg = wm.get_xdg_surface(&surf, &qh, ());
            let pos = wm.create_positioner(&qh, ());
            pos.set_size(size.0, size.1);
            pos.set_anchor_rect(0, 0, 10, 10);
            let parent_xdg = self
                .held_objects
                .iter()
                .find_map(|obj| {
                    (obj.xdg_popup.as_ref().map(Proxy::id) == Some(parent_popup.id()))
                        .then(|| obj.xdg_surface.clone())
                })
                .flatten();
            let popup = xdg.get_popup(parent_xdg.as_ref(), &pos, &qh, ());
            surf.commit();
            self.pump(display, state);
            let buf = self.make_shm_buffer(size.0, size.1);
            surf.attach(Some(&buf), 0, 0);
            surf.commit();
            self.pump(display, state);
            self.held_objects.push(HeldWaylandObjects {
                _surface: surf.clone(),
                _subsurface: None,
                xdg_surface: Some(xdg),
                xdg_popup: Some(popup),
                _xdg_toplevel: None,
            });
            surf
        }

        pub(crate) fn request_frame(&self, surf: &wl_surface::WlSurface) {
            let qh = self.queue.handle();
            let _ = surf.frame(&qh, ());
            surf.commit();
        }

        pub(crate) fn create_fullscreen_window(
            &mut self,
            display: &mut Display<KylverState>,
            state: &mut KylverState,
            output_id: OutputId,
        ) {
            let qh = self.queue.handle();
            let wm = self.globals.wm_base.as_ref().expect("xdg_wm_base").clone();
            let surf = self
                .globals
                .compositor
                .as_ref()
                .expect("compositor")
                .create_surface(&qh, ());
            let xdg = wm.get_xdg_surface(&surf, &qh, ());
            let toplevel = xdg.get_toplevel(&qh, ());
            toplevel.set_title("fullscreen-app".to_owned());
            surf.commit();
            self.pump(display, state);
            let buf = self.make_shm_buffer(640, 480);
            surf.attach(Some(&buf), 0, 0);
            surf.commit();
            self.pump(display, state);
            let win_id = *state.windows.keys().next().expect("mapped window");
            state.dispatch(Action::FocusWindow { id: win_id });
            state.dispatch(Action::MoveWindowToOutput {
                window: win_id,
                output: output_id,
            });
            state.dispatch(Action::ToggleFullscreen);
            assert!(state.core.has_fullscreen_on_output(output_id));
            self.held_objects.push(HeldWaylandObjects {
                _surface: surf,
                _subsurface: None,
                xdg_surface: Some(xdg),
                xdg_popup: None,
                _xdg_toplevel: Some(toplevel),
            });
        }
    }

    pub(crate) fn layer_record_wl_id(
        state: &KylverState,
        id: kylver_core::LayerSurfaceId,
    ) -> smithay::reexports::wayland_server::backend::ObjectId {
        state.layer_shell.record(id).expect("layer").wl_surface.id()
    }
}

#[cfg(test)]
mod tests {
    use super::test_helpers::*;
    use super::*;
    use crate::backend::scene::{
        hdr_helpers::compute_scene_hdr_peak_nits_for_output,
        hdr_resolve::OutputHdrFrameState,
        types::{OutputRenderTargetSpec, SyncedSurfaceBuffers},
    };
    use kylver_core::Size;
    use kylver_gpu::OutputTargetEncoding;
    use smithay::wayland::compositor::with_states;

    #[test]
    fn top_chrome_placement_truth_table_prevents_double_emission_and_guards_isolation() {
        assert_eq!(
            top_chrome_placement(true, false, false, true),
            (false, false)
        );
        assert_eq!(
            top_chrome_placement(true, false, true, false),
            (false, false)
        );
        assert_eq!(
            top_chrome_placement(false, true, false, true),
            (false, false)
        );
        assert_eq!(
            top_chrome_placement(false, true, true, false),
            (false, false)
        );
        assert_eq!(
            top_chrome_placement(false, false, false, true),
            (false, true)
        );
        assert_eq!(
            top_chrome_placement(false, false, false, false),
            (false, true)
        );
        assert_eq!(
            top_chrome_placement(false, false, true, true),
            (false, true)
        );
        assert_eq!(
            top_chrome_placement(false, false, true, false),
            (true, false)
        );
    }

    #[test]
    fn uses_tier2_window_backdrop_routes_tiled_windows_when_underlay_mapped() {
        assert!(!uses_tier2_window_backdrop(false, false));
        assert!(uses_tier2_window_backdrop(true, false));
        assert!(uses_tier2_window_backdrop(false, true));
        assert!(uses_tier2_window_backdrop(true, true));
    }

    #[test]
    fn layer_surface_hdr_peak_nits_tracks_visible_layers_and_respects_isolation_and_lock() {
        let (mut display, mut state) = make_state(Size::new(1280, 720));
        let out_id = state.core.focused_output();
        if let Some(out) = state.outputs.get_mut(out_id) {
            out.info.hdr_enabled = true;
        }
        let mut client = TestLayerClient::connect(&mut display, &mut state);
        let (_, _, top_id) =
            client.create_mapped_layer(&mut display, &mut state, 2, "hdr-top", (200, 40), 0);
        let top_wl = state
            .layer_shell
            .record(top_id)
            .expect("top")
            .wl_surface
            .clone();
        let (_, _, ov_id) =
            client.create_mapped_layer(&mut display, &mut state, 3, "hdr-ov", (200, 40), 0);
        let ov_wl = state
            .layer_shell
            .record(ov_id)
            .expect("ov")
            .wl_surface
            .clone();

        let pq_desc = |nits: u32| crate::color_management::SurfaceColorDescription {
            primaries: crate::color_management::SurfacePrimaries::Bt2020,
            transfer: crate::color_management::SurfaceTransferFunction::St2084Pq,
            max_lum_nits: nits as f32,
            target_max_lum_nits: nits as f32,
            max_cll_nits: Some(nits),
            ..crate::color_management::SurfaceColorDescription::default_sdr(false)
        };
        with_states(&top_wl, |states| {
            states
                .cached_state
                .get::<crate::color_management::ColorManagementSurfaceCachedState>()
                .current()
                .description = Some(pq_desc(900));
        });

        let spec = OutputRenderTargetSpec {
            output_id: out_id,
            logical_rect: Rect::new(0.0, 0.0, 1280.0, 720.0),
            physical_size: (1280, 720),
            scale: 1.0,
            transform: kylver_gpu::OutputTransform::Normal,
            mirror_source: None,
            target_encoding: OutputTargetEncoding::HdrPqScanout,
            hdr_swap_rb: false,
            color_matrix: None,
        };
        let hdr_ctx = OutputHdrFrameState::resolve(&state, spec, false);

        let peak_visible = compute_scene_hdr_peak_nits_for_output(&state, &hdr_ctx, out_id, None);
        assert!((peak_visible - 900.0_f32.min(hdr_ctx.effective_peak_nits)).abs() < 1e-3);

        let peak_isolated = compute_scene_hdr_peak_nits_for_output(
            &state,
            &hdr_ctx,
            out_id,
            Some(kylver_core::WindowId(999)),
        );
        assert!((peak_isolated - hdr_ctx.capture_sdr_white_nits).abs() < 1e-3);

        client.create_fullscreen_window(&mut display, &mut state, out_id);
        let peak_occluded_top =
            compute_scene_hdr_peak_nits_for_output(&state, &hdr_ctx, out_id, None);
        assert!((peak_occluded_top - hdr_ctx.capture_sdr_white_nits).abs() < 1e-3);

        with_states(&ov_wl, |states| {
            states
                .cached_state
                .get::<crate::color_management::ColorManagementSurfaceCachedState>()
                .current()
                .description = Some(pq_desc(750));
        });
        let peak_overlay = compute_scene_hdr_peak_nits_for_output(&state, &hdr_ctx, out_id, None);
        assert!((peak_overlay - 750.0_f32.min(hdr_ctx.effective_peak_nits)).abs() < 1e-3);

        state.dispatch(kylver_core::Action::LockSession);
        let peak_locked = compute_scene_hdr_peak_nits_for_output(&state, &hdr_ctx, out_id, None);
        assert!((peak_locked - hdr_ctx.capture_sdr_white_nits).abs() < 1e-3);
    }

    #[test]
    fn layer_popups_iterate_parent_before_child() {
        let (mut display, mut state) = make_state(Size::new(1280, 720));
        let mut client = TestLayerClient::connect(&mut display, &mut state);
        let (_, ls_id, rec_id) =
            client.create_mapped_layer(&mut display, &mut state, 2, "menu-bar", (1280, 32), 0);
        let (_parent_wl, parent_popup) = client.add_layer_popup(
            &mut display,
            &mut state,
            &ls_id,
            (0, 0, 100, 32),
            (120, 80),
            (0, 0),
        );
        let _child_wl = client.add_nested_popup(&mut display, &mut state, &parent_popup, (100, 60));

        let record = state.layer_shell.record(rec_id).expect("record");
        let ordered = collect_layer_popups_back_to_front(record);
        assert_eq!(ordered.len(), 2);
        let parent_id = PopupManager::popups_for_surface(&record.wl_surface)
            .last()
            .expect("parent")
            .0
            .wl_surface()
            .id();
        assert_eq!(ordered[0].0.wl_surface().id(), parent_id);
        assert_ne!(ordered[1].0.wl_surface().id(), parent_id);
    }

    #[test]
    fn snapped_surface_draw_rect_uses_physical_grid_alignment() {
        let resolved = ResolvedSurfaceBuffer {
            texture_key: kylver_gpu::SceneTextureKey::ShmBuffer(kylver_gpu::ClientBufferId(1)),
            buffer_id: Some(kylver_gpu::ClientBufferId(1)),
            buffer_size: (125, 40),
            surface_size: (100, 32),
            src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
            commit: None,
            is_dmabuf: false,
            dmabuf_format: None,
            buffer_transform: kylver_gpu::OutputTransform::Normal,
            is_opaque: false,
            single_pixel_u32: None,
            held_buffer: None,
        };
        let rect = snapped_surface_draw_rect((10.3, 20.1), (2, 3).into(), &resolved, (1.25, 1.25));
        assert!((rect.x - 12.4).abs() < 1e-3);
        assert!((rect.y - 23.0).abs() < 1e-3);
        assert!((rect.width - 100.0).abs() < 1e-3);
        assert!((rect.height - 32.0).abs() < 1e-3);
        let _ = SyncedSurfaceBuffers::default();
    }

    #[test]
    fn layer_tree_blocker_opacity_ignores_unmapped_surfaces() {
        let (mut display, mut state) = make_state(Size::new(1280, 720));
        let mut client = TestLayerClient::connect(&mut display, &mut state);
        let (_client_wl, _ls_id, rec_id) =
            client.create_mapped_layer(&mut display, &mut state, 2, "unmapped-child", (100, 32), 0);
        let root_wl = state
            .layer_shell
            .record(rec_id)
            .expect("record")
            .wl_surface
            .clone();
        assert_eq!(layer_tree_blocker_opacity(&state, &root_wl), u8::MAX);
        with_states(&root_wl, |states| {
            states
                .cached_state
                .get::<crate::alpha_modifier::AlphaModifierCachedState>()
                .current()
                .multiplier = Some(0);
        });
        assert_eq!(layer_tree_blocker_opacity(&state, &root_wl), 0);
    }
}
