// SPDX-License-Identifier: MIT

//! Offscreen Stage B rendering and RGBA pixel probes.

use std::ops::Range;

use kylver_compositor::backend::scene::{StageBFrameReport, StageBRenderOptions, StageBSceneHost};
use kylver_gpu::{GpuError, MemfdPanelHost, VulkanHostContext, readback_texture_rgba};

use super::clients::Server;

pub(super) const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

// The pointer starts at the output center, where some tests sample colors.
pub(super) const DISPLAY_WITHOUT_CURSOR: StageBRenderOptions = StageBRenderOptions {
    include_cursor: false,
    ..StageBRenderOptions::display()
};

pub(super) struct Gpu {
    pub scene: StageBSceneHost,
    pub panels: MemfdPanelHost,
}

// Keep the render target independent of the hosts so GPU recovery can drop the
// view and texture, in that order, before resetting the device.
pub(super) struct Target {
    view: wgpu::TextureView,
    pub texture: wgpu::Texture,
    pub size: (u32, u32),
}

impl Gpu {
    pub fn new() -> Self {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let panels = MemfdPanelHost::new_internal_texture(ctx);
        let scene = StageBSceneHost::new(panels.context()).expect("init StageBSceneHost");
        Self { scene, panels }
    }

    pub fn target(&self, size: (u32, u32)) -> Target {
        let texture = self
            .panels
            .context()
            .device()
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("stage-b-e2e-target"),
                size: wgpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Target {
            view,
            texture,
            size,
        }
    }

    pub fn render(
        &mut self,
        server: &mut Server,
        target: &Target,
        options: StageBRenderOptions,
    ) -> Result<StageBFrameReport, GpuError> {
        self.scene.render_frame_into_view(
            &mut server.state,
            &mut self.panels,
            &target.view,
            Some(&target.texture),
            FORMAT,
            target.size,
            options,
        )
    }

    pub fn read(&self, target: &Target) -> Result<Vec<u8>, GpuError> {
        let (width, height) = target.size;
        readback_texture_rgba(self.panels.context(), &target.texture, width, height)
    }
}

pub(super) fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

pub(super) fn count_pixels(
    pixels: &[u8],
    width: u32,
    (cols, rows): (Range<u32>, Range<u32>),
    matches: impl Fn([u8; 4]) -> bool,
) -> u32 {
    let mut count = 0;
    for y in rows {
        for x in cols.clone() {
            if matches(pixel_at(pixels, width, x, y)) {
                count += 1;
            }
        }
    }
    count
}

pub(super) fn bright_ssd([r, g, b, _]: [u8; 4]) -> bool {
    u16::from(r) + u16::from(g) + u16::from(b) > 340
}
