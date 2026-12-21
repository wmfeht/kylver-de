// SPDX-License-Identifier: MIT

//! Stage B readback and pixel checks for the same output across lock transitions.

use std::{
    ops::Range,
    sync::{Mutex, MutexGuard, PoisonError},
};

use kylver_compositor::{
    backend::scene::{StageBRenderOptions, StageBSceneHost},
    state::KylverState,
};
use kylver_gpu::{MemfdPanelHost, VulkanHostContext, readback_texture_rgba};
use wgpu::{TextureFormat, TextureUsages};

// Match kylver-gpu's test guard: integration tests link kylver-gpu without
// cfg(test), so concurrent Vulkan device teardown and pipeline creation can
// deadlock on NVIDIA drivers (#235, #338).
static GPU_TEST_LOCK: Mutex<()> = Mutex::new(());

pub(super) fn lock_gpu() -> MutexGuard<'static, ()> {
    GPU_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct Renderer {
    scene: StageBSceneHost,
    pub panels: MemfdPanelHost,
    // Keep last so Vulkan resources drop before releasing GPU_TEST_LOCK.
    _gpu_guard: MutexGuard<'static, ()>,
}

pub(super) struct Target {
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    size: (u32, u32),
}

impl Renderer {
    fn build(max_idle_renderers: Option<usize>) -> Self {
        let gpu_guard = lock_gpu();
        let ctx = VulkanHostContext::new_headless_fallback()
            .expect("headless llvmpipe VulkanHostContext");
        let mut panels = MemfdPanelHost::new_internal_texture(ctx);
        if let Some(max) = max_idle_renderers {
            panels.set_max_idle_renderers(max);
        }
        let scene = StageBSceneHost::new(panels.context()).expect("init StageBSceneHost");
        Self {
            scene,
            panels,
            _gpu_guard: gpu_guard,
        }
    }

    pub fn new() -> Self {
        Self::build(None)
    }

    pub fn recycled() -> Self {
        Self::build(Some(1))
    }

    pub fn target(&self, label: &str, size: (u32, u32), extra_usage: TextureUsages) -> Target {
        let texture = self
            .panels
            .context()
            .device()
            .create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: TextureFormat::Rgba8Unorm,
                usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC | extra_usage,
                view_formats: &[],
            });
        Target {
            view: texture.create_view(&wgpu::TextureViewDescriptor::default()),
            texture,
            size,
        }
    }

    pub fn render(&mut self, state: &mut KylverState, target: &Target) -> Frame {
        self.scene
            .render_frame_into_view(
                state,
                &mut self.panels,
                &target.view,
                Some(&target.texture),
                TextureFormat::Rgba8Unorm,
                target.size,
                StageBRenderOptions {
                    include_cursor: false,
                    ..StageBRenderOptions::display()
                },
            )
            .expect("render Stage B frame");
        let (width, height) = target.size;
        let rgba = readback_texture_rgba(self.panels.context(), &target.texture, width, height)
            .expect("readback rendered RGBA pixels");
        Frame {
            rgba,
            size: target.size,
        }
    }
}

pub(super) struct Frame {
    pub rgba: Vec<u8>,
    pub size: (u32, u32),
}

impl Frame {
    fn pixel_at(&self, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y * self.size.0 + x) * 4) as usize;
        let rgba = &self.rgba;
        [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
    }

    pub fn center(&self) -> [u8; 4] {
        self.pixel_at(self.size.0 / 2, self.size.1 / 2)
    }

    pub fn assert_red_window(&self, action: &str) {
        let center = self.center();
        assert!(
            center[0] > 200 && center[1] < 40 && center[2] < 40,
            "unlocked frame must {action} red client window, got {center:?}"
        );
    }

    pub fn assert_black(&self, label: &str) {
        assert!(
            !self.rgba.is_empty(),
            "{label}: pixel buffer must not be empty"
        );
        for (idx, px) in self.rgba.as_chunks::<4>().0.iter().enumerate() {
            assert!(
                px[0] == 0 && px[1] == 0 && px[2] == 0,
                "{label}: expected 100% solid black at pixel {idx}, got {px:?}"
            );
        }
    }

    pub fn assert_cyan_lock(&self) {
        let center = self.center();
        assert!(
            center[0] < 60 && center[1] > 160 && center[2] > 180,
            "locked frame must display cyan Rune lock surface, got {center:?}"
        );
        let leaked_red = self
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] > 180 && px[1] < 50 && px[2] < 50)
            .count();
        assert_eq!(
            leaked_red, 0,
            "background red window must be 0% visible while locked"
        );
    }

    pub fn bright_pixels(&self, xs: Range<u32>, ys: Range<u32>, threshold: u8) -> usize {
        let mut lit = 0;
        for y in ys {
            for x in xs.clone() {
                let px = self.pixel_at(x, y);
                if px[3] > 200 && px[..3].iter().any(|&channel| channel >= threshold) {
                    lit += 1;
                }
            }
        }
        lit
    }
}
