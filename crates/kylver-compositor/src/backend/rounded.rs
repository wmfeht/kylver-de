//! Stage A GLES2 anti-aliased rounded-corner clipping for Wayland client surfaces and resize
//! crossfade textures, matching Rune's circular and continuous (squircle) corner curves.

use smithay::{
    backend::renderer::{
        Renderer, Texture,
        element::{Element, Id, Kind, RenderElement, UnderlyingStorage},
        gles::{
            GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName,
            UniformType,
        },
        utils::{
            Buffer as SmithayBuffer, CommitCounter, DamageSet, OpaqueRegions,
            RendererSurfaceStateUserData, import_surface,
        },
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Buffer as BufferCoord, Physical, Point, Rectangle, Scale, Size, Transform},
    wayland::{
        compositor::{TraversalAction, with_surface_tree_downward},
        single_pixel_buffer::get_single_pixel_buffer,
    },
};
use tracing::warn;

const ROUNDED_CORNER_FRAG: &str = r#"
#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

precision highp float;

#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
uniform mat3 tex_matrix;
uniform vec2 u_dest_in_clip;
uniform vec2 u_clip_size;
uniform vec4 u_radii;
uniform vec4 u_tint;

varying vec2 v_coords;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

float sd_rounded(vec2 p, vec2 half_sz, vec4 radii) {
    float r_top = (p.x > 0.0) ? radii.y : radii.x;
    float r_bot = (p.x > 0.0) ? radii.z : radii.w;
    float r_signed = (p.y > 0.0) ? r_bot : r_top;
    float r = min(abs(r_signed), min(half_sz.x, half_sz.y));
    vec2 q = abs(p) - half_sz + vec2(r);
    if (r_signed < 0.0 && r > 0.0) {
        vec2 m = max(q, vec2(0.0)) / max(r, 0.0001);
        float lp = pow(pow(m.x, 3.2) + pow(m.y, 3.2), 1.0 / 3.2) * r;
        return min(max(q.x, q.y), 0.0) + lp - r;
    }
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2(0.0))) - r;
}

vec2 dest_px_from_uv(vec2 uv) {
    // Invert the 2D affine upper-left 2x2 + translation in `tex_matrix`.
    // GLSL mat3 is column-major: col0 = tex_matrix[0].xy, col1 = tex_matrix[1].xy, trans = tex_matrix[2].xy.
    // Normalize by the max matrix element before computing `det` so 4K/8K `wp_viewport`-cropped
    // subsurfaces (where raw `a * d` can drop below 1e-8) never underflow or discard.
    vec2 t = uv - tex_matrix[2].xy;
    float a = tex_matrix[0].x;
    float b = tex_matrix[1].x;
    float c = tex_matrix[0].y;
    float d = tex_matrix[1].y;
    float scale = max(max(abs(a), abs(b)), max(abs(c), abs(d)));
    if (scale < 1e-12) {
        return u_clip_size * 0.5 - u_dest_in_clip;
    }
    float inv_s = 1.0 / scale;
    a *= inv_s;
    b *= inv_s;
    c *= inv_s;
    d *= inv_s;
    float det = a * d - b * c;
    if (abs(det) < 1e-12) {
        return u_clip_size * 0.5 - u_dest_in_clip;
    }
    return (vec2(d * t.x - b * t.y, -c * t.x + a * t.y) * inv_s) / det;
}

void main() {
    vec4 color = texture2D(tex, v_coords);

#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0) * u_tint * alpha;
#else
    color = color * u_tint * alpha;
#endif

    vec2 dest_px = dest_px_from_uv(v_coords);
    vec2 clip_px = dest_px + u_dest_in_clip;
    vec2 half_sz = u_clip_size * 0.5;
    float d = sd_rounded(clip_px - half_sz, half_sz, u_radii);
    float cov = clamp(0.5 - d, 0.0, 1.0);
    if (cov <= 0.001) {
        discard;
    }
    color = color * cov;

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif

    gl_FragColor = color;
}
"#;

/// Compiles the GLES2 rounded-corner texture clipping shader on `renderer`.
///
/// # Errors
/// Returns [`GlesError`] if shader compilation or program linking fails on the active GL context.
pub fn compile_rounded_corner_shader(
    renderer: &mut GlesRenderer,
) -> Result<GlesTexProgram, GlesError> {
    renderer.compile_custom_texture_shader(
        ROUNDED_CORNER_FRAG,
        &[
            UniformName::new("u_dest_in_clip", UniformType::_2f),
            UniformName::new("u_clip_size", UniformType::_2f),
            UniformName::new("u_radii", UniformType::_4f),
            UniformName::new("u_tint", UniformType::_4f),
        ],
    )
}

/// A `GlesTexture` render element clipped smoothly to a window's rounded `clip_rect`.
#[derive(Debug)]
pub struct RoundedTextureElement {
    id: Id,
    commit: CommitCounter,
    buffer: Option<SmithayBuffer>,
    texture: GlesTexture,
    tint: [f32; 4],
    src: Rectangle<f64, BufferCoord>,
    dst: Rectangle<i32, Physical>,
    transform: Transform,
    alpha: f32,
    kind: Kind,
    clip_rect: Rectangle<i32, Physical>,
    signed_radii: [f32; 4],
    program: GlesTexProgram,
}

impl RoundedTextureElement {
    /// Creates a new [`RoundedTextureElement`] clipped to `clip_rect` with per-corner `radii`
    /// (`continuous == true` uses Rune's continuous squircle corner curve).
    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors explicit Smithay texture/src/dst/clip/program geometry"
    )]
    pub fn new(
        id: Id,
        commit: CommitCounter,
        buffer: Option<SmithayBuffer>,
        texture: GlesTexture,
        tint: [f32; 4],
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        transform: Transform,
        alpha: f32,
        kind: Kind,
        clip_rect: Rectangle<i32, Physical>,
        radii: [f32; 4],
        continuous: bool,
        program: GlesTexProgram,
    ) -> Self {
        let signed_radii = if continuous {
            radii.map(|r| if r > 0.0 { -r } else { 0.0 })
        } else {
            radii
        };
        Self {
            id,
            commit,
            buffer,
            texture,
            tint,
            src,
            dst,
            transform,
            alpha,
            kind,
            clip_rect,
            signed_radii,
            program,
        }
    }

    /// Returns the retained Wayland [`SmithayBuffer`] backing this rounded surface element, if it
    /// originated from a client `wl_buffer`, so the compositor can hold it alive until the GPU
    /// composite pass completes.
    #[must_use]
    pub const fn wayland_buffer(&self) -> Option<&SmithayBuffer> {
        self.buffer.as_ref()
    }
}

impl Element for RoundedTextureElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn location(&self, _scale: Scale<f64>) -> Point<i32, Physical> {
        self.dst.loc
    }

    fn src(&self) -> Rectangle<f64, BufferCoord> {
        self.src
    }

    fn transform(&self) -> Transform {
        self.transform
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.dst
    }

    fn damage_since(
        &self,
        _scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        if commit == Some(self.commit) {
            DamageSet::default()
        } else {
            DamageSet::from_slice(&[Rectangle::from_size(self.dst.size)])
        }
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        // Conservatively omit rounded corner cutouts from opaque regions so DRM damage/occlusion
        // culling always composites underlay shadows/glow behind the 4 corners cleanly.
        OpaqueRegions::default()
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }

    fn kind(&self) -> Kind {
        self.kind
    }
}

impl RenderElement<GlesRenderer> for RoundedTextureElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        let dest_in_clip_x = (dst.loc.x - self.clip_rect.loc.x) as f32;
        let dest_in_clip_y = (dst.loc.y - self.clip_rect.loc.y) as f32;
        let uniforms = [
            Uniform::new("u_dest_in_clip", (dest_in_clip_x, dest_in_clip_y)),
            Uniform::new(
                "u_clip_size",
                (
                    self.clip_rect.size.w.max(1) as f32,
                    self.clip_rect.size.h.max(1) as f32,
                ),
            ),
            Uniform::new(
                "u_radii",
                (
                    self.signed_radii[0],
                    self.signed_radii[1],
                    self.signed_radii[2],
                    self.signed_radii[3],
                ),
            ),
            Uniform::new(
                "u_tint",
                (self.tint[0], self.tint[1], self.tint[2], self.tint[3]),
            ),
        ];

        frame.render_texture_from_to(
            &self.texture,
            src,
            dst,
            damage,
            opaque_regions,
            self.transform,
            self.alpha,
            Some(&self.program),
            &uniforms,
        )
    }

    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

/// Builds rounded-corner [`RoundedTextureElement`]s for every mapped surface in a Wayland surface
/// tree cropped to `clip_rect`, including `wp_single_pixel_buffer_v1` solid subsurfaces (sampled
/// through `solid_white_tex` tinted by `u_tint`).
///
/// Returns `None` only if a mapped surface cannot be backed by either a GLES texture or
/// `solid_white_tex`, allowing the caller to fall back cleanly to standard elements.
#[expect(
    clippy::too_many_arguments,
    reason = "surface tree walk requires renderer, origin, scale, clip_rect, radii, alpha, white texture, and shader program"
)]
pub fn build_rounded_surface_tree(
    renderer: &mut GlesRenderer,
    surface: &WlSurface,
    origin: Point<i32, Physical>,
    pose_scale: f64,
    alpha: f32,
    clip_rect: Rectangle<i32, Physical>,
    radii: [f32; 4],
    continuous: bool,
    solid_white_tex: Option<&GlesTexture>,
    program: &GlesTexProgram,
) -> Option<Vec<RoundedTextureElement>> {
    let ctx_id = renderer.context_id();
    let mut elements = Vec::new();
    let mut all_supported = true;
    let start_loc = Point::<f64, Physical>::from((f64::from(origin.x), f64::from(origin.y)));

    with_surface_tree_downward(
        surface,
        start_loc,
        |_, states, location| {
            let mut location = *location;
            if let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>()
                && let Ok(guard) = data.lock()
                && let Some(view) = guard.view()
            {
                location.x += f64::from(view.offset.x) * pose_scale;
                location.y += f64::from(view.offset.y) * pose_scale;
                return TraversalAction::DoChildren(location);
            }
            TraversalAction::SkipChildren
        },
        |surf, states, location| {
            let mut loc = *location;
            let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() else {
                return;
            };
            let Some(view) = data.lock().ok().and_then(|g| g.view()) else {
                return;
            };
            loc.x += f64::from(view.offset.x) * pose_scale;
            loc.y += f64::from(view.offset.y) * pose_scale;

            if let Err(err) = import_surface(renderer, states) {
                warn!("failed to import surface for rounded rendering: {err}");
                return;
            }

            let Ok(rs) = data.lock() else {
                return;
            };
            let Some(buffer) = rs.buffer().cloned() else {
                return;
            };

            let commit = rs.current_commit();
            let (texture, tint, is_solid, buf_scale, buf_transform, buf_dims) =
                if let Some(tex) = rs.texture::<GlesTexture>(ctx_id.clone()).cloned() {
                    let scale = f64::from(rs.buffer_scale().max(1));
                    let transform = rs.buffer_transform();
                    let dims = rs.buffer_size().unwrap_or_else(|| {
                        let sz = tex.size();
                        Size::from((sz.w, sz.h))
                    });
                    (tex, [1.0, 1.0, 1.0, 1.0], false, scale, transform, dims)
                } else if let Ok(spb) = get_single_pixel_buffer(&buffer)
                    && let Some(white) = solid_white_tex
                {
                    (
                        white.clone(),
                        spb.rgba32f(),
                        true,
                        1.0,
                        Transform::Normal,
                        Size::from((1, 1)),
                    )
                } else {
                    all_supported = false;
                    return;
                };
            drop(rs);

            let dst_x = loc.x.round() as i32;
            let dst_y = loc.y.round() as i32;
            let dst_w = (f64::from(view.dst.w) * pose_scale).round() as i32;
            let dst_h = (f64::from(view.dst.h) * pose_scale).round() as i32;
            if dst_w <= 0 || dst_h <= 0 {
                return;
            }
            let full_dst =
                Rectangle::<i32, Physical>::new((dst_x, dst_y).into(), (dst_w, dst_h).into());
            let Some(cropped_dst) = full_dst.intersection(clip_rect) else {
                return;
            };
            if cropped_dst.size.w <= 0 || cropped_dst.size.h <= 0 {
                return;
            }

            let buf_src = if is_solid {
                Rectangle::from_size((1.0, 1.0).into())
            } else {
                let full_src_logical = view.src;
                let frac_x =
                    f64::from(cropped_dst.loc.x - full_dst.loc.x) / f64::from(full_dst.size.w);
                let frac_y =
                    f64::from(cropped_dst.loc.y - full_dst.loc.y) / f64::from(full_dst.size.h);
                let frac_w = f64::from(cropped_dst.size.w) / f64::from(full_dst.size.w);
                let frac_h = f64::from(cropped_dst.size.h) / f64::from(full_dst.size.h);

                let cropped_src_logical = Rectangle::new(
                    (
                        full_src_logical.loc.x + full_src_logical.size.w * frac_x,
                        full_src_logical.loc.y + full_src_logical.size.h * frac_y,
                    )
                        .into(),
                    (
                        full_src_logical.size.w * frac_w,
                        full_src_logical.size.h * frac_h,
                    )
                        .into(),
                );
                cropped_src_logical.to_buffer(buf_scale, buf_transform, &buf_dims.to_f64())
            };

            elements.push(RoundedTextureElement::new(
                Id::from_wayland_resource(surf),
                commit,
                Some(buffer),
                texture,
                tint,
                buf_src,
                cropped_dst,
                buf_transform,
                alpha,
                Kind::Unspecified,
                clip_rect,
                radii,
                continuous,
                program.clone(),
            ));
        },
        |_, _, _| true,
    );

    all_supported.then_some(elements)
}
