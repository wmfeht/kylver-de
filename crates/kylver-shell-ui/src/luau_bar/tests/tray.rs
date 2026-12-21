// SPDX-License-Identifier: MIT

//! Exercise the bundled drawer through the same pointer and frame path as the shell.
use super::*;
use crate::bar::status_bar::embedded_shell_fonts;
use kylver_services::KylverCompositorSnapshot;
use kylver_shell_core::RunePanelComponent;
use rune::Pick;
use serde_json::json;

mod membership;

const CHEVRON: &str = "luau-bar:kylver.tray:tray-chevron";
const DRAWER: &str = "luau-bar:kylver.tray:tray-drawer";
const ITEM: &str = "luau-bar:kylver.tray:tray-item:audio";
const POWER: &str = "luau-bar:kylver.power:power_bar_btn";
const PULSE: &str = "luau-bar:kylver.indicators:indicator.screen_recording.mic_pulse";

struct Tray {
    bar: RunePanelComponent<StatusBarState>,
    ctx: SurfaceContext,
    axis: usize,
}

fn composer() -> LuauBarExtensions {
    let bundled = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
    let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge));
    for id in ["kylver.tray", "kylver.power", "kylver.indicators"] {
        mgr.load_extension_dir(&bundled.join(id), ManifestSource::Bundled)
            .expect("load bar extension");
    }
    mgr.deliver_event("capture.changed", json!({"status": {"recording": true}}));
    mgr.deliver_event(
        "tray.changed",
        json!({"items": [
            {"id":"network", "icon_name":"wifi"},
            {"id":"audio", "icon_name":"volume"}
        ]}),
    );
    LuauBarExtensions::new(
        Arc::new(Mutex::new(mgr)),
        Arc::new(BarAnchorRegistry::new()),
        ShellDispatcher::noop(),
    )
}

impl Tray {
    fn new(edge: BarEdge, animations: bool) -> Self {
        Self::on_output(&composer(), "DP-1", edge, animations)
    }

    fn on_output(
        extensions: &LuauBarExtensions,
        name: &str,
        edge: BarEdge,
        animations: bool,
    ) -> Self {
        let mut snap = ServiceHub::offline().snapshot();
        snap.compositor = KylverCompositorSnapshot::preview_demo();
        snap.theme.tokens.motion.animations_enabled = animations;
        snap.config.bar.position = edge;
        snap.config.bar.layout = Some(BarLayoutConfig {
            right: vec![
                "kylver.indicators".into(),
                "kylver.power".into(),
                "kylver.tray".into(),
            ],
            ..Default::default()
        });
        let size = if edge.is_vertical() {
            (36.0, 1200.0)
        } else {
            (1200.0, 36.0)
        };
        let output = OutputInfo::new(1, name, 1200.0, 1200.0, 1.0, 60_000);
        let ctx = SurfaceContext::new(
            bar_panel_id(name),
            Arc::new(snap),
            Some(output.clone()),
            size,
            1.0,
            true,
        );
        let bar = StatusBar::for_output(&output)
            .with_zone_indicators(extensions.zone_indicators_hook())
            .with_shell_fonts(embedded_shell_fonts())
            .into_rune_component(ctx.clone())
            .expect("mount tray bar");
        let mut tray = Self {
            bar,
            ctx,
            axis: usize::from(edge.is_vertical()),
        };
        tray.settle();
        tray
    }

    fn step(&mut self) {
        self.bar
            .step_frame(1.0 / 60.0, &ShellDispatcher::noop())
            .expect("bar frame")
            .expect("scheduled frame");
    }

    fn settle(&mut self) {
        self.settle_checking(|_| {});
    }

    fn settle_checking(&mut self, check: impl Fn(&Self)) {
        for _ in 0..120 {
            if !self.bar.needs_frame() {
                return;
            }
            self.step();
            check(self);
        }
        panic!("tray did not settle");
    }

    fn hover(&mut self, key: &str) {
        let (x, y) = self
            .bar
            .cpu_runtime()
            .runtime()
            .find(key)
            .expect("hover target");
        self.bar.on_pointer_move(x, y);
    }

    fn presented(&self, key: &str) -> ([f32; 4], f32) {
        self.bar
            .cpu_runtime()
            .runtime()
            .presented(key)
            .unwrap_or_else(|| panic!("missing {key}"))
    }

    fn drawer(&self) -> (f32, f32) {
        let (rect, alpha) = self.presented(DRAWER);
        (rect[self.axis + 2], alpha)
    }

    fn hits(&self, key: &str) -> bool {
        let ([x, y, w, h], _) = self.presented(key);
        self.bar
            .cpu_runtime()
            .runtime()
            .element_at_with(x + w / 2.0, y + h / 2.0, Pick::new().interactive(true))
            .is_some_and(|hit| hit.key() == Some(key))
    }

    fn check_sibling(&self) {
        self.check_power();
        let (drawer, _) = self.presented(DRAWER);
        if drawer[self.axis + 2] > 0.0 {
            let [x, y, w, h] = drawer;
            let rt = self.bar.cpu_runtime().runtime();
            let hit = rt.element_at_with(x + w / 2.0, y + h / 2.0, Pick::new().interactive(true));
            assert!(hit.is_none(), "click through fading drawer");
        }
    }

    fn check_power(&self) {
        let (power, _) = self.presented(POWER);
        let (drawer, _) = self.presented(DRAWER);
        let end = power[self.axis] + power[self.axis + 2];
        assert!(
            end <= drawer[self.axis],
            "Power {power:?} overlaps drawer {drawer:?}"
        );
        assert!(self.hits(POWER), "missed Power at {power:?}");
    }

    fn check_progress(&mut self, opening: bool) {
        let axis = self.axis;
        let chevron = self.presented(CHEVRON);
        let (start, mut opacity) = self.presented(DRAWER);
        let mut size = start[axis + 2];
        let end = start[axis] + size;
        let mut position = self.presented(ITEM).0[axis];
        for _ in 0..6 {
            self.step();
            let (rect, alpha) = self.presented(DRAWER);
            let (icon, fade) = self.presented(ITEM);
            let next = rect[axis + 2];
            assert_eq!(self.presented(CHEVRON), chevron);
            assert!(
                (rect[axis] + next - end).abs() < 0.1,
                "drawer detached from chevron"
            );
            assert!(
                alpha > 0.0 && alpha < 1.0,
                "drawer snapped: {rect:?}, {alpha}"
            );
            assert_eq!(fade, alpha);
            if opening {
                assert!(next > size, "drawer did not expand");
                assert!(alpha > opacity, "icons did not fade in");
                assert!(icon[axis] < position, "icons did not slide out");
            } else {
                assert!(next < size, "drawer did not collapse");
                assert!(alpha < opacity, "icons did not fade out");
                assert!(icon[axis] > position, "icons did not slide back");
                assert!(!self.hits(ITEM), "fading item still receives input");
            }
            (size, opacity, position) = (next, alpha, icon[axis]);
        }
        self.settle();
    }
}

fn check_motion(edge: BarEdge) {
    let mut tray = Tray::new(edge, true);
    assert_eq!(tray.drawer(), (0.0, 0.0));
    tray.hover(CHEVRON);
    tray.check_progress(true);
    let (full, opacity) = tray.drawer();
    assert!(full > 48.0 && opacity == 1.0);
    assert!(tray.hits(ITEM));
    tray.hover(ITEM);
    tray.settle();
    assert_eq!(tray.drawer(), (full, 1.0));
    tray.bar.on_pointer_leave();
    tray.check_progress(false);
    assert_eq!(tray.drawer(), (0.0, 0.0));
    assert!(!tray.hits(ITEM));
}

#[test]
fn horizontal_tray_drawer_springs_both_ways() {
    check_motion(BarEdge::Top);
}

#[test]
fn vertical_tray_drawer_springs_both_ways() {
    check_motion(BarEdge::Right);
}

#[test]
fn preceding_button_stays_clear_until_drawer_is_gone() {
    for edge in [BarEdge::Top, BarEdge::Right] {
        let mut tray = Tray::new(edge, true);
        let closed = tray.presented(POWER);
        tray.hover(CHEVRON);
        tray.settle();
        let open = tray.presented(POWER);
        assert_ne!(open, closed);
        tray.bar.on_pointer_leave();
        tray.settle_checking(|t| {
            t.check_sibling();
            assert!(!t.hits(ITEM));
            if t.drawer().0 > 0.0 {
                assert_eq!(t.presented(POWER), open);
            }
        });
        assert_eq!(tray.drawer(), (0.0, 0.0));
        assert_eq!(tray.presented(POWER), closed);
    }
}

#[test]
fn delayed_leave_on_first_monitor_does_not_close_second_drawer() {
    let shared = composer();
    let mut first = Tray::on_output(&shared, "DP-1", BarEdge::Top, true);
    let mut second = Tray::on_output(&shared, "DP-2", BarEdge::Right, true);
    first.hover(CHEVRON);
    first.settle();
    second.hover(CHEVRON);
    second.settle();
    first.bar.on_pointer_leave();
    first.settle();
    second.bar.on_context(&second.ctx);
    second.settle();
    assert_eq!(first.drawer(), (0.0, 0.0));
    assert!(second.hits(ITEM));
}

#[test]
fn reentering_during_collapse_reverses_in_place() {
    let mut tray = Tray::new(BarEdge::Right, true);
    tray.hover(CHEVRON);
    tray.settle();
    let full = tray.drawer();
    let power = tray.presented(POWER);
    tray.bar.on_pointer_move(10.0, 400.0);
    for _ in 0..4 {
        tray.step();
        assert_eq!(tray.presented(POWER), power);
    }
    let (size, alpha) = tray.drawer();
    assert!(size > 0.0 && size < full.0);
    tray.hover(CHEVRON);
    tray.step();
    let (resumed, fade) = tray.drawer();
    assert!((resumed - size).abs() < full.0 * 0.2);
    assert!((fade - alpha).abs() < 0.2);
    tray.settle_checking(|t| assert_eq!(t.presented(POWER), power));
    assert_eq!(tray.drawer(), full);
    assert_eq!(tray.presented(POWER), power);
    tray.bar.on_pointer_leave();
    tray.settle();
    assert_ne!(tray.presented(POWER), power);
}

#[test]
fn reduced_motion_lands_drawer_on_first_frame() {
    for edge in [BarEdge::Top, BarEdge::Left] {
        let mut tray = Tray::new(edge, false);
        let closed = tray.presented(POWER);
        tray.hover(CHEVRON);
        tray.step();
        let (full, opacity) = tray.drawer();
        assert!(full > 48.0 && opacity == 1.0);
        assert!(tray.hits(ITEM));
        let item = tray.presented(ITEM);
        tray.settle();
        assert_eq!(tray.drawer(), (full, 1.0));
        assert_eq!(tray.presented(ITEM), item);
        tray.bar.on_pointer_leave();
        tray.step();
        assert_eq!(tray.drawer(), (0.0, 0.0));
        assert_eq!(tray.presented(POWER), closed);
        assert!(!tray.hits(ITEM));
    }
}

#[test]
fn ordinary_bar_updates_with_tray_stay_instant() {
    let mut tray = Tray::new(BarEdge::Top, true);
    tray.hover(CHEVRON);
    tray.settle();
    let power = tray.presented(POWER);
    let pulse = tray.presented(PULSE);
    let title = tray.presented("bar-active-window");
    let snap = Arc::make_mut(&mut tray.ctx.snapshot);
    let mut raw = snap.compositor.raw().clone();
    raw.outputs[0].active_workspace += 1;
    raw.outputs[0].workspaces[0].active = false;
    raw.outputs[0].workspaces[1].active = true;
    raw.windows[0].workspace_id = raw.outputs[0].active_workspace;
    raw.windows[0].title = "Updated title".to_owned();
    snap.compositor = KylverCompositorSnapshot::from_protocol(raw);
    snap.clock.time_seconds = "13:45:59".to_owned();
    tray.bar.on_context(&tray.ctx);
    tray.step();
    assert_eq!(tray.presented(POWER), power);
    assert_eq!(tray.presented(PULSE), pulse);
    assert!(tray.hits(ITEM));
    assert_ne!(tray.presented("bar-active-window"), title);
    // Workspace colours may animate, but no geometry should move after the commit.
    let geometry = |t: &Tray| {
        t.bar
            .cpu_runtime()
            .runtime()
            .elements()
            .into_iter()
            .map(|node| (node.path, node.rect))
            .collect::<Vec<_>>()
    };
    let first = geometry(&tray);
    tray.settle_checking(|t| {
        assert_eq!(t.presented(POWER), power);
        assert_eq!(t.presented(PULSE), pulse);
        assert_eq!(first, geometry(t));
    });
}
