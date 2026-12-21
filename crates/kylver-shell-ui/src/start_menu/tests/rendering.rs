// SPDX-License-Identifier: MIT

mod appearance;
mod footer;
mod layout;
mod shortcuts;
mod swatches;
mod transparency;

use super::*;
use kylver_tokens::SemanticTokens;
use rune::render::Instance;

#[track_caller]
fn presented<S>(rt: &CpuPanelRuntime<S>, key: &str) -> [f32; 4] {
    rt.runtime()
        .presented(key)
        .unwrap_or_else(|| panic!("{key} must be presented"))
        .0
}

fn same_rect(actual: [f32; 4], expected: [f32; 4]) -> bool {
    actual
        .into_iter()
        .zip(expected)
        .all(|(a, b)| (a - b).abs() <= 1.5)
}

fn find_rect_instance(instances: &[Instance], rect: [f32; 4]) -> Option<Instance> {
    instances
        .iter()
        .copied()
        .rfind(|inst| inst.params[1] == 0.0 && same_rect(inst.rect, rect))
}

#[track_caller]
fn painted_rect<S>(rt: &CpuPanelRuntime<S>, key: &str) -> Instance {
    let rect = presented(rt, key);
    find_rect_instance(rt.instances(), rect)
        .unwrap_or_else(|| panic!("expected painted rect for {key}"))
}

// Surfaces may also have a separate border. Inspect the first non-transparent fill.
#[track_caller]
fn filled_rect<S>(rt: &CpuPanelRuntime<S>, key: &str) -> Instance {
    let rect = presented(rt, key);
    rt.instances()
        .iter()
        .copied()
        .find(|inst| inst.params[1] == 0.0 && inst.fill[3] > 0.0 && same_rect(inst.rect, rect))
        .unwrap_or_else(|| panic!("expected filled rect for {key}"))
}

fn is_icon_inside(inst: &Instance, [x, y, w, h]: [f32; 4]) -> bool {
    inst.params[1] != 0.0
        && inst.rect[0] >= x - 1.0
        && inst.rect[1] >= y - 1.0
        && inst.rect[0] + inst.rect[2] <= x + w + 1.0
        && inst.rect[1] + inst.rect[3] <= y + h + 1.0
}

fn approx_rgba(a: [f32; 4], b: [f32; 4], tol: f32) -> bool {
    (a[0] - b[0]).abs() <= tol
        && (a[1] - b[1]).abs() <= tol
        && (a[2] - b[2]).abs() <= tol
        && (a[3] - b[3]).abs() <= tol
}

fn expected_premul(c: rune::Color, srgb: bool) -> [f32; 4] {
    if srgb {
        c.premul_srgb(1.0)
    } else {
        c.premul(1.0)
    }
}

fn render_component(
    mut comp: StartMenu,
    ctx: SurfaceContext,
    dispatcher: ShellDispatcher,
) -> CpuPanelRuntime<ComponentHost> {
    comp.on_context(&ctx);
    let (size, scale) = (ctx.logical_size, ctx.scale);
    let host = ComponentHost::new(Box::new(comp), ctx, dispatcher);
    let mut rt = CpuPanelRuntime::new(
        START_MENU_ID,
        host,
        |host, cx| host.component.view(&host.ctx, cx),
        size,
        scale,
    )
    .expect("component host runtime");
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("initial component frame");
    rt
}

fn render_panel_with_tokens(
    tokens: kylver_tokens::SemanticTokens,
    layout: LauncherLayout,
) -> (
    RunePanelComponent<StartMenuState>,
    kylver_protocol::shm_ring::FrameCommitMeta,
    KylverLook,
) {
    let look = KylverLook::from_tokens(&tokens);
    let state = StartMenuState::new(look.clone(), fixture_launcher(), layout_config(layout));
    let mut panel = StartMenu::from_state(state)
        .with_shell_fonts(crate::bar::status_bar::embedded_shell_fonts())
        .into_rune_panel()
        .expect("create start menu rune panel");
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    panel.set_viewport(VIEWPORT, 1.0);
    panel.set_visible(true);
    panel.cpu_runtime_mut().runtime_mut().settle_all();
    let meta = panel
        .step_frame(0.0, &dispatcher)
        .expect("step frame")
        .expect("commit frame");
    (panel, meta, look)
}
