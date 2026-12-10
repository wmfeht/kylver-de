//! Single-device Vulkan (`ash`) + `wgpu-hal` + `wgpu` GPU host and Rune panel renderer.

pub mod rune_panel;

pub use rune_panel::RunePanelRenderer;

#[cfg(test)]
mod tests {
    use rune::{Color, Cx, El, el};

    use super::RunePanelRenderer;

    #[derive(Default)]
    struct Counter {
        clicks: u32,
    }

    fn test_view(_: &Counter, _: &mut Cx<Counter>) -> El {
        el().key("btn")
            .w_full()
            .h_full()
            .fill(Color::WHITE)
            .on_press(|s: &mut Counter| s.clicks += 1)
    }

    #[test]
    fn rune_panel_renderer_renders_offscreen_and_handles_clicks() {
        let mut panel = RunePanelRenderer::new(Counter::default(), test_view, 120, 30);
        let rgba = panel.render_if_needed().expect("initial frame must render");
        assert_eq!(rgba.len(), 120 * 30 * 4);
        assert!(rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 200));

        panel.try_click("btn").expect("click test button");
        assert_eq!(panel.inspect_state(|s| s.clicks), 1);

        // Drain any remaining animation/dirty state so we can test raw pointer events directly.
        for _ in 0..8 {
            if panel.render_if_needed().is_none() {
                break;
            }
        }

        // Raw pointer_move -> pointer_down -> pointer_up must flush on_press immediately without
        // waiting for a subsequent render pass or a second click.
        let (cx, cy) = panel.element_center("btn").expect("btn layout rect");
        panel.pointer_move(cx, cy);
        let _ = panel.render_if_needed();
        // Moving within the same hovered element must not re-dirty the panel.
        panel.pointer_move(cx + 1.0, cy);
        assert!(
            panel.render_if_needed().is_none(),
            "same-element pointer motion should not trigger redundant GPU readback"
        );

        panel.pointer_down(cx, cy);
        panel.pointer_up(cx, cy);
        assert_eq!(
            panel.inspect_state(|s| s.clicks),
            2,
            "pointer_up must flush on_press immediately"
        );
    }
}
