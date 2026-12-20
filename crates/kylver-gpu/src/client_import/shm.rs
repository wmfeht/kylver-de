// SPDX-License-Identifier: MIT

use super::{
    ClientBufferId, ClientFormatInfo, Entry, GpuError, ImportedClientTexture, ShmPixelFormat,
    ShmTextureCache, VulkanHostContext, validate_dimensions,
};

pub(super) struct ShmUpload<'a> {
    width: u32,
    height: u32,
    stride: u32,
    format: ShmPixelFormat,
    pixels: &'a [u8],
}

struct ShmTextureSpec {
    width: u32,
    height: u32,
    format: ClientFormatInfo,
}

impl ShmTextureCache {
    pub(super) fn prepare_upload(
        &mut self,
        ctx: &VulkanHostContext,
        id: ClientBufferId,
        upload: &ShmUpload<'_>,
    ) -> Result<(&mut ImportedClientTexture, bool), GpuError> {
        let spec = upload.validate(ctx)?;
        Ok(self.ensure_shm_texture(ctx, id, &spec))
    }

    fn ensure_shm_texture(
        &mut self,
        ctx: &VulkanHostContext,
        id: ClientBufferId,
        spec: &ShmTextureSpec,
    ) -> (&mut ImportedClientTexture, bool) {
        match self.entries.entry(id) {
            Entry::Occupied(mut occupied) => {
                let existing = occupied.get();
                if spec.matches(existing) {
                    (occupied.into_mut(), false)
                } else {
                    let tex = spec.create(ctx, self.next_generation);
                    self.next_generation = self.next_generation.wrapping_add(1).max(1);
                    occupied.insert(tex);
                    (occupied.into_mut(), true)
                }
            }
            Entry::Vacant(vacant) => {
                let tex = spec.create(ctx, self.next_generation);
                self.next_generation = self.next_generation.wrapping_add(1).max(1);
                (vacant.insert(tex), true)
            }
        }
    }
}

impl ShmTextureSpec {
    fn matches(&self, existing: &ImportedClientTexture) -> bool {
        existing.width == self.width
            && existing.height == self.height
            && existing.format == self.format
    }

    /// Creates a `wgpu::Texture` + `wgpu::TextureView` for `wl_shm` CPU uploads.
    fn create(&self, ctx: &VulkanHostContext, generation: u64) -> ImportedClientTexture {
        let Self {
            width,
            height,
            format,
        } = *self;
        let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-client-shm"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: format.wgpu_format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        ImportedClientTexture {
            view,
            texture,
            width,
            height,
            format,
            is_dmabuf: false,
            raw_image: None,
            generation,
            upload_revision: 1,
        }
    }
}

impl<'a> ShmUpload<'a> {
    pub(super) fn write_damage(
        &self,
        ctx: &VulkanHostContext,
        entry: &mut ImportedClientTexture,
        damage: &[(u32, u32, u32, u32)],
    ) {
        let Self { width, height, .. } = *self;
        let mut uploaded_any = false;
        for &(rx, ry, rw, rh) in damage {
            let x0 = rx.min(width);
            let y0 = ry.min(height);
            let x1 = rx.saturating_add(rw).min(width);
            let y1 = ry.saturating_add(rh).min(height);
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            self.write(ctx.queue(), entry, (x0, y0, x1 - x0, y1 - y0));
            uploaded_any = true;
        }
        if uploaded_any {
            entry.upload_revision = entry.upload_revision.wrapping_add(1).max(1);
        }
    }

    pub(super) fn new(
        (width, height): (u32, u32),
        stride: u32,
        format: ShmPixelFormat,
        pixels: &'a [u8],
    ) -> Self {
        Self {
            width,
            height,
            stride,
            format,
            pixels,
        }
    }
    pub(super) fn write_full(&self, queue: &wgpu::Queue, entry: &mut ImportedClientTexture) {
        self.write(queue, entry, (0, 0, self.width, self.height));
        entry.upload_revision = entry.upload_revision.wrapping_add(1).max(1);
    }

    /// Validates a `wl_shm` upload request before touching `wgpu`.
    fn validate(&self, ctx: &VulkanHostContext) -> Result<ShmTextureSpec, GpuError> {
        let Self {
            width,
            height,
            stride,
            format,
            pixels,
        } = *self;
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let max_dim = ctx.device().limits().max_texture_dimension_2d;
        validate_dimensions(width, height, max_dim)?;

        let format_info = format.to_client_format();
        let row_bytes = width
            .checked_mul(format_info.bytes_per_pixel)
            .ok_or_else(|| GpuError::DmabufImport("SHM row byte size overflow".to_owned()))?;
        if stride < row_bytes {
            return Err(GpuError::DmabufImport(format!(
                "SHM stride {stride} is smaller than width * bpp ({row_bytes})"
            )));
        }

        let required_bytes = usize::try_from(height - 1)
            .ok()
            .and_then(|rows| usize::try_from(stride).ok()?.checked_mul(rows))
            .and_then(|prefix| usize::try_from(row_bytes).ok()?.checked_add(prefix))
            .ok_or_else(|| GpuError::DmabufImport("SHM buffer byte length overflow".to_owned()))?;

        if pixels.len() < required_bytes {
            return Err(GpuError::DmabufImport(format!(
                "SHM pixel slice length {} is smaller than required {} bytes ({width}x{height}, stride {stride})",
                pixels.len(),
                required_bytes
            )));
        }

        Ok(ShmTextureSpec {
            width,
            height,
            format: format_info,
        })
    }

    /// Uploads a sub-rectangle `(x, y, width, height)` of `pixels` into `texture` via
    /// `wgpu::Queue::write_texture`, slicing only the damaged byte span and preserving arbitrary row
    /// strides directly.
    fn write(
        &self,
        queue: &wgpu::Queue,
        entry: &ImportedClientTexture,
        (x, y, width, height): (u32, u32, u32, u32),
    ) {
        let texture = entry.texture();
        let bytes_per_pixel = entry.format.bytes_per_pixel;
        let Self { pixels, stride, .. } = *self;
        if width == 0 || height == 0 {
            return;
        }
        let stride_usize = stride as usize;
        let bpp_usize = bytes_per_pixel as usize;
        let start = (y as usize) * stride_usize + (x as usize) * bpp_usize;
        let subrect_bytes = ((height - 1) as usize) * stride_usize + (width as usize) * bpp_usize;
        let subrect = &pixels[start..start + subrect_bytes];
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            subrect,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: (height > 1).then_some(stride),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    }
}
