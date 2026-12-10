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
    }
}
