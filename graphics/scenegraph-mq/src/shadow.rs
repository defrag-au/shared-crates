//! Shadow maps for spot lamps ([`crate::Shadows`]).
//!
//! A spot's shadow camera looks down its cone from the lamp: a perspective
//! frustum whose half-angle is the cone's, a little widened, on a basis the
//! fragment program rebuilds from the spot's direction alone — so the lit
//! program needs no matrix per spot, only the frustum's tangent
//! ([`SpotFrame`]; the GLSL `spot_shadow` follows the same rule). Each spot
//! draws into one tile of a 2×2 RGBA8 atlas, writing its distance from the
//! lamp over its range, packed into the colour (WebGL1 cannot sample a
//! depth texture). The atlas is drawn once per static geometry fingerprint
//! — the fingerprint covers the lamps — from the resident draws that cast:
//! opaque, lit, not labels.

use macroquad::math::{Mat4, Vec4};
use macroquad::miniquad::{
    BufferLayout, Comparison, PassAction, Pipeline, PipelineParams, RenderPass, RenderingBackend,
    ShaderMeta, ShaderSource, TextureId, UniformBlockLayout, UniformDesc, UniformType,
    VertexAttribute, VertexFormat,
};
use scenegraph::{Vec3, MAX_SPOT_LIGHTS};

/// How much wider than the cone a shadow frustum opens, so the cone's soft
/// edge and the PCF taps around it stay inside the tile.
pub(crate) const FRUSTUM_WIDEN: f32 = 1.08;
/// The widest cone a shadow is drawn for: a perspective frustum degrades as
/// its half-angle nears 90°. A wider spot lights unshadowed.
pub(crate) const MAX_CONE: f32 = 150.0 * std::f32::consts::PI / 180.0;
/// The shadow camera's near plane, world units: what is closer to the lamp
/// than this — its own shade and bulb — casts nothing.
pub(crate) const NEAR: f32 = 0.12;
/// Tiles per side of the atlas: four spots in a 2×2 grid.
pub(crate) const TILES: u32 = 2;

/// A spot's shadow camera: its basis and frustum.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SpotFrame {
    pub pos: Vec3,
    /// Along the cone.
    pub fwd: Vec3,
    pub right: Vec3,
    pub up: Vec3,
    /// The frustum's half-angle, as its tangent.
    pub tan_half: f32,
    pub near: f32,
    pub far: f32,
}

impl SpotFrame {
    /// The frame for a spot at `pos` pointing along `dir`, `cone` wide (full
    /// angle, radians), reaching `range`. `None` for a cone too wide to map
    /// or a degenerate direction or range. The basis takes world +z as its
    /// reference unless the cone is within ~25° of it, then +y — the rule
    /// the fragment program repeats.
    pub fn fit(pos: Vec3, dir: Vec3, cone: f32, range: f32) -> Option<Self> {
        if !(cone > 0.0 && cone <= MAX_CONE) || range <= NEAR || dir.length() < 1e-6 {
            return None;
        }
        let fwd = dir.normalized();
        let reference = if fwd.z.abs() > 0.9 {
            Vec3::new(0.0, 1.0, 0.0)
        } else {
            Vec3::new(0.0, 0.0, 1.0)
        };
        let right = fwd.cross(reference).normalized();
        let up = right.cross(fwd);
        Some(SpotFrame {
            pos,
            fwd,
            right,
            up,
            tan_half: (cone * 0.5).tan() * FRUSTUM_WIDEN,
            near: NEAR,
            far: range,
        })
    }

    /// World → clip for this camera, column-major: x and y over the
    /// frustum's tangent, w the distance along the cone, z its depth over
    /// `near..far`.
    pub fn view_proj(&self) -> Mat4 {
        let (r, u, f) = (self.right, self.up, self.fwd);
        let t = self.tan_half;
        let (n, fa) = (self.near, self.far);
        let a = (fa + n) / (fa - n);
        let b = -2.0 * fa * n / (fa - n);
        // Rows of the matrix acting on (p - pos).
        let row_x = Vec4::new(r.x / t, r.y / t, r.z / t, -r.dot(self.pos) / t);
        let row_y = Vec4::new(u.x / t, u.y / t, u.z / t, -u.dot(self.pos) / t);
        let row_w = Vec4::new(f.x, f.y, f.z, -f.dot(self.pos));
        let row_z = row_w * a + Vec4::new(0.0, 0.0, 0.0, b);
        Mat4::from_cols_array_2d(&[
            [row_x.x, row_y.x, row_z.x, row_w.x],
            [row_x.y, row_y.y, row_z.y, row_w.y],
            [row_x.z, row_y.z, row_z.z, row_w.z],
            [row_x.w, row_y.w, row_z.w, row_w.w],
        ])
    }

    /// Where `p` lands in the tile, `[-1, 1]²` inside the frustum, and its
    /// distance from the lamp over the range — what the fragment program
    /// computes, written out once on the CPU for the tests. `None` behind
    /// the lamp.
    #[cfg(test)]
    pub fn project(&self, p: Vec3) -> Option<([f32; 2], f32)> {
        let d = p - self.pos;
        let z = d.dot(self.fwd);
        if z <= 1e-3 {
            return None;
        }
        let ndc = [
            d.dot(self.right) / (z * self.tan_half),
            d.dot(self.up) / (z * self.tan_half),
        ];
        Some((ndc, d.length() / self.far))
    }
}

/// Spot `index`'s tile in the atlas: its origin in pixels from the bottom
/// left (GL's viewport), for a tile side of `size`.
pub(crate) fn tile_origin(index: usize, size: u32) -> (u32, u32) {
    let i = index as u32;
    ((i % TILES) * size, (i / TILES) * size)
}

/// The shadow pass: world position out, distance from the lamp packed into
/// the colour. Texture alpha and vertex alpha discard as the lit program
/// does, so a cut-out casts its cut-out shape.
pub(crate) const SHADOW_VERTEX: &str = r#"#version 100
attribute vec3 position;
attribute vec2 texcoord;
attribute vec4 color0;
varying highp vec3 world;
varying mediump vec2 uv;
varying lowp float alpha;
uniform mat4 Model;
uniform mat4 Projection;
void main() {
    vec4 at = Model * vec4(position, 1.0);
    gl_Position = Projection * at;
    world = at.xyz;
    uv = texcoord;
    alpha = color0.a / 255.0;
}"#;

/// `Light` = the lamp's position and 1 / range.
pub(crate) const SHADOW_FRAGMENT: &str = r#"#version 100
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
varying highp vec3 world;
varying mediump vec2 uv;
varying lowp float alpha;
uniform sampler2D Texture;
uniform vec4 Light;
void main() {
    if (texture2D(Texture, uv).a * alpha < 0.031) {
        discard;
    }
    float d = clamp(length(world - Light.xyz) * Light.w, 0.0, 0.9999);
    vec4 e = fract(d * vec4(1.0, 255.0, 65025.0, 16581375.0));
    e -= e.yzww * vec4(1.0 / 255.0, 1.0 / 255.0, 1.0 / 255.0, 0.0);
    gl_FragColor = e;
}"#;

fn uniforms() -> Vec<UniformDesc> {
    vec![
        UniformDesc::new("Projection", UniformType::Mat4),
        UniformDesc::new("Model", UniformType::Mat4),
        UniformDesc::new("Light", UniformType::Float4),
    ]
}

/// The shadow pass's raw pipeline: depth-tested, no blending, both faces.
pub(crate) fn build(ctx: &mut dyn RenderingBackend) -> Option<Pipeline> {
    let shader = ctx.new_shader(
        ShaderSource::Glsl {
            vertex: SHADOW_VERTEX,
            fragment: SHADOW_FRAGMENT,
        },
        ShaderMeta {
            uniforms: UniformBlockLayout {
                uniforms: uniforms(),
            },
            images: vec!["Texture".to_string()],
        },
    );
    match shader {
        Ok(shader) => Some(ctx.new_pipeline(
            &[BufferLayout::default()],
            &[
                VertexAttribute::new("position", VertexFormat::Float3),
                VertexAttribute::new("texcoord", VertexFormat::Float2),
                VertexAttribute::new("color0", VertexFormat::Byte4),
                VertexAttribute::new("normal", VertexFormat::Float4),
            ],
            shader,
            PipelineParams {
                depth_test: Comparison::LessOrEqual,
                depth_write: true,
                ..Default::default()
            },
        )),
        Err(e) => {
            macroquad::logging::warn!("scenegraph mq shadow program: {:?}", e);
            None
        }
    }
}

/// One caster: its buffers, its index range and its texture.
pub(crate) struct Caster {
    pub vertices: macroquad::miniquad::BufferId,
    pub indices: macroquad::miniquad::BufferId,
    pub first: i32,
    pub count: i32,
    pub texture: TextureId,
}

/// Draw every spot's tile of the atlas behind `pass` (cleared to "nothing
/// near": white, far depth). `frames[i]` is spot `i`'s camera; a `None`
/// leaves its tile clear.
pub(crate) fn record(
    ctx: &mut dyn RenderingBackend,
    pipeline: &Pipeline,
    pass: RenderPass,
    size: u32,
    frames: &[Option<SpotFrame>; MAX_SPOT_LIGHTS],
    casters: &[Caster],
) {
    ctx.begin_pass(
        Some(pass),
        PassAction::Clear {
            color: Some((1.0, 1.0, 1.0, 1.0)),
            depth: Some(1.0),
            stencil: None,
        },
    );
    ctx.apply_pipeline(pipeline);
    for (index, frame) in frames.iter().enumerate() {
        let Some(frame) = frame else {
            continue;
        };
        let (x, y) = tile_origin(index, size);
        ctx.apply_viewport(x as i32, y as i32, size as i32, size as i32);
        ctx.apply_scissor_rect(x as i32, y as i32, size as i32, size as i32);
        let mut block = Vec::with_capacity(36);
        block.extend_from_slice(&frame.view_proj().to_cols_array());
        block.extend_from_slice(&Mat4::IDENTITY.to_cols_array());
        let p = frame.pos;
        block.extend_from_slice(&[p.x, p.y, p.z, 1.0 / frame.far]);
        ctx.apply_uniforms_from_bytes(
            block.as_ptr() as *const u8,
            std::mem::size_of_val(&block[..]),
        );
        for c in casters {
            ctx.apply_bindings_from_slice(&[c.vertices], c.indices, &[c.texture]);
            ctx.draw(c.first, c.count, 1);
        }
    }
    ctx.end_render_pass();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(x: f32, y: f32, z: f32) -> Vec3 {
        Vec3::new(x, y, z)
    }

    fn pendant() -> SpotFrame {
        SpotFrame::fit(
            v(2.85, 2.6, 6.86),
            v(0.0, 0.0, -1.0),
            42.5_f32.to_radians(),
            9.0,
        )
        .expect("a pendant fits")
    }

    /// The basis is orthonormal and looks along the spot, straight down or
    /// sideways (which takes the other reference axis).
    #[test]
    fn a_spot_frame_is_an_orthonormal_basis_along_the_cone() {
        for dir in [v(0.0, 0.0, -1.0), v(1.0, 0.2, -0.3), v(0.0, 1.0, 0.0)] {
            let f = SpotFrame::fit(v(0.0, 0.0, 3.0), dir, 1.0, 6.0).unwrap();
            let unit = |a: Vec3| (a.length() - 1.0).abs() < 1e-5;
            assert!(unit(f.fwd) && unit(f.right) && unit(f.up), "{dir:?}");
            assert!(f.fwd.dot(f.right).abs() < 1e-5);
            assert!(f.fwd.dot(f.up).abs() < 1e-5);
            assert!(f.right.dot(f.up).abs() < 1e-5);
            assert!((f.fwd.dot(dir.normalized()) - 1.0).abs() < 1e-5);
        }
    }

    /// The cone fits inside the tile with room for its soft edge: the axis
    /// lands at the centre, the cone's rim inside ±1 by the widening, and
    /// the matrix the pass draws with puts a point where the fragment
    /// program will look for it.
    #[test]
    fn the_cone_fits_its_tile_and_the_matrix_agrees_with_the_lookup() {
        let f = pendant();
        let below = f.pos + f.fwd * 4.0;
        let (ndc, depth) = f.project(below).unwrap();
        assert!(ndc[0].abs() < 1e-5 && ndc[1].abs() < 1e-5);
        assert!((depth - 4.0 / 9.0).abs() < 1e-5);

        let half = 42.5_f32.to_radians() * 0.5;
        for k in 0..16 {
            let a = std::f32::consts::TAU * k as f32 / 16.0;
            let edge = f.fwd * half.cos() + (f.right * a.cos() + f.up * a.sin()) * half.sin();
            let p = f.pos + edge * 5.0;
            let (ndc, _) = f.project(p).unwrap();
            let r = (ndc[0] * ndc[0] + ndc[1] * ndc[1]).sqrt();
            assert!(r < 1.0 && r > 0.85, "rim at {r}");

            let clip = f.view_proj() * Vec4::new(p.x, p.y, p.z, 1.0);
            assert!((clip.x / clip.w - ndc[0]).abs() < 1e-4);
            assert!((clip.y / clip.w - ndc[1]).abs() < 1e-4);
            assert!((-1.0..=1.0).contains(&(clip.z / clip.w)));
        }
        // Behind the lamp is outside the frustum, and has no lookup.
        assert!(f.project(f.pos - f.fwd).is_none());
        let clip = f.view_proj() * Vec4::new(f.pos.x, f.pos.y, f.pos.z + 0.05, 1.0);
        assert!(clip.w < 0.0);
    }

    /// Near and far map to the ends of the depth range.
    #[test]
    fn depth_spans_near_to_range() {
        let f = pendant();
        let ndc_z = |dist: f32| {
            let p = f.pos + f.fwd * dist;
            let c = f.view_proj() * Vec4::new(p.x, p.y, p.z, 1.0);
            c.z / c.w
        };
        assert!((ndc_z(NEAR) + 1.0).abs() < 1e-4);
        assert!((ndc_z(9.0) - 1.0).abs() < 1e-4);
        assert!(ndc_z(2.0) < ndc_z(3.0));
    }

    #[test]
    fn a_cone_too_wide_or_a_lamp_without_reach_has_no_frame() {
        let down = v(0.0, 0.0, -1.0);
        assert!(SpotFrame::fit(v(0.0, 0.0, 0.0), down, 170_f32.to_radians(), 6.0).is_none());
        assert!(SpotFrame::fit(v(0.0, 0.0, 0.0), down, 0.0, 6.0).is_none());
        assert!(SpotFrame::fit(v(0.0, 0.0, 0.0), down, 1.0, 0.05).is_none());
        assert!(SpotFrame::fit(v(0.0, 0.0, 0.0), v(0.0, 0.0, 0.0), 1.0, 6.0).is_none());
    }

    /// Four tiles, no overlap, inside a two-tile-square atlas.
    #[test]
    fn tiles_cover_the_atlas_without_overlap() {
        let tiles: Vec<_> = (0..MAX_SPOT_LIGHTS).map(|i| tile_origin(i, 512)).collect();
        assert_eq!(tiles, [(0, 0), (512, 0), (0, 512), (512, 512)]);
    }
}
