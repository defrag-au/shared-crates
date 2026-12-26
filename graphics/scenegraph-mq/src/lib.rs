//! macroquad / miniquad backend — draws a [`DrawList`], nothing else.
//!
//! Two steps. [`plan`] is pure (no GL context): the exact meshes this backend
//! submits, with lighting baked into vertex colour. [`Renderer`] resolves the
//! plan's texture keys to cached GPU textures and calls `draw_mesh` with this
//! backend's programs. `Shade` is document data; the programs live here, as
//! WGSL lives in `scenegraph-wgpu`. The document never contains GLSL.
//!
//! Parity with the wgpu backend, and where it is approximate:
//!
//! - **Projection** is [`DrawList::view_proj`], the same matrix `hit` uses
//!   ([`view_proj_glam`]). Picks land where pixels are drawn.
//! - **Triangles** per texture key match `scenegraph_wgpu::census` exactly
//!   (pinned by the tests below). An unprinted slab back (no `mb=`) is skipped by both,
//!   as `hit_with` skips it.
//! - **Lambert** is the WGSL model (ambient 0.18, first 4 `Dir`, first 4
//!   `Point`, `(1 - d/range)²` falloff) evaluated per vertex on the CPU in
//!   linear light, then encoded to sRGB into the vertex colour. Exact for
//!   flat faces under `Dir` lights; `Point` lights and curved meshes are
//!   per-vertex here and per-fragment on wgpu. Unlit colour is untouched.
//! - **Texture × colour** multiplies in sRGB space (no sRGB target on
//!   WebGL1), where wgpu multiplies in linear. Untextured surfaces are
//!   exact; textured Lambert is slightly darker in the mid-tones.
//! - **Alpha cutoff**: texels with alpha < 0.031 are discarded, as the WGSL
//!   does, so raster holes match [`scenegraph::ALPHA_CUTOFF`] picking. Blending is
//!   in sRGB space; target alpha accumulates towards opaque.
//! - **MSDF** labels take the median of RGB with a fixed smoothing band
//!   ([`MSDF_BAND`]): GLSL ES 100 has no `fwidth` without
//!   `OES_standard_derivatives`, so edges are softer when a label is tiny on
//!   screen and crisper when it is large.
//! - No mipmaps: textures are linear-filtered at one level.
//!
//! If the GLSL programs cannot be built (a Metal backend), drawing falls back
//! to macroquad's default material: no discard, and labels draw as raw atlas.
//!
//! All of the above is [`Look::plain`], what [`Renderer::draw_list_to`]
//! draws. [`Renderer::draw_list_look`] takes a [`Look`] — fragment lighting,
//! hemisphere ambient, fog, sorted transparency, bloom and a grade — as
//! backend knobs: the plan's census is the same whatever the look.

mod look;
mod resident;
mod rooms;
mod shadow;

pub use look::{
    aces, agx_punchy, Ambient, Bloom, BloomSpread, Fog, Glass, Glow, Grade, Haze, Lighting, Look,
    Mirror, Shadows, Sheen, Specular, Tone, ToneCurve, Wear,
};
pub use rooms::{Clip, Room};
use rooms::{RoomCache, View, Window};

use std::collections::HashMap;

use macroquad::camera::{pop_camera_state, push_camera_state, set_camera, Camera};
use macroquad::color::Color;
use macroquad::material::{gl_use_default_material, gl_use_material, load_material};
use macroquad::material::{Material, MaterialParams};
use macroquad::math::{vec2, vec3, Mat4 as GMat4, Vec4};
use macroquad::miniquad::{
    BlendFactor, BlendState, BlendValue, Comparison, Equation, PipelineParams, ShaderSource,
    TextureWrap, UniformDesc, UniformType,
};
use macroquad::models::{draw_mesh, Mesh, Vertex};
use macroquad::texture::{
    render_target_ex, FilterMode, RenderPass, RenderTarget, RenderTargetParams, Texture2D,
};
use macroquad::window::{
    clear_background, get_internal_gl, screen_dpi_scale, screen_height, screen_width,
};

use scenegraph::{
    DrawList, Finish, Fonts, Geometry, Images, Materials, Scene, Shade, SubmitCensus, Vec3,
    WorldLamp, WorldMesh, MAX_DIR_LIGHTS, MAX_POINT_LIGHTS, MAX_SPOT_LIGHTS,
};

/// MSDF smoothing band in distance units (atlas range is 0..1 around 0.5).
pub const MSDF_BAND: f32 = 0.08;
/// Same constant as the WGSL `base.a < 0.031` discard.
pub const DISCARD_ALPHA: f32 = 0.031;
/// Under macroquad's per-draw-call capacity (10000 verts, 5000 indices), so a
/// large mesh is split rather than silently clamped.
const MAX_DRAW_INDICES: usize = 4800;
const AMBIENT: f32 = 0.18;

/// One mesh the backend submits.
#[derive(Clone, Debug)]
pub struct PlanDraw {
    /// Node name in the draw list.
    pub name: String,
    /// Image key (`m=` / `mb=`), or the font key's atlas when `sdf`. None is
    /// untextured.
    pub key: Option<String>,
    /// MSDF glyph program.
    pub sdf: bool,
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u16>,
}

/// What [`Renderer`] will submit for a [`DrawList`]. Pure.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub draws: Vec<PlanDraw>,
    pub quads: u32,
    pub meshes: u32,
    pub labels: u32,
}

impl Plan {
    pub fn census(&self) -> SubmitCensus {
        let mut c = SubmitCensus::new();
        for d in &self.draws {
            c.add(d.key.as_deref(), d.sdf, d.indices.len() as u32);
        }
        c.quads = self.quads;
        c.meshes = self.meshes;
        c.labels = self.labels;
        c
    }
}

/// [`DrawList::view_proj`] as glam, column for column. Draw and pick share it.
pub fn view_proj_glam(list: &DrawList, aspect: f32) -> GMat4 {
    GMat4::from_cols_array_2d(&list.view_proj(aspect))
}

/// World point → NDC through [`view_proj_glam`]. `None` behind the eye.
pub fn project_ndc(list: &DrawList, aspect: f32, p: Vec3) -> Option<(f32, f32)> {
    let c = view_proj_glam(list, aspect) * Vec4::new(p.x, p.y, p.z, 1.0);
    if c.w <= 1e-8 {
        return None;
    }
    Some((c.x / c.w, c.y / c.w))
}

/// Build the submission for `list`. Needs no GL context.
pub fn plan(list: &DrawList, fonts: &Fonts) -> Plan {
    plan_with(list, fonts, Lighting::Vertex)
}

/// [`plan`] for a lighting mode. Under [`Lighting::Fragment`] a quad's or
/// mesh's vertex colour is its unlit colour (base × tint) and its normal's
/// `w` is 1 where the fragment program should light it — Lambert — and 0
/// where not. Labels are always lit here, per vertex: the MSDF program has
/// no lights. The census does not depend on the mode.
pub fn plan_with(list: &DrawList, _fonts: &Fonts, lighting: Lighting) -> Plan {
    let lights = Lights::of(list);
    // The colour a vertex carries, and whether the fragment program lights it.
    let paint = |color: [u8; 4], tint: [f32; 3], n: Vec3, at: Vec3, shade: Shade| match lighting {
        Lighting::Vertex => (lights.shade(color, tint, n, at, shade), false),
        Lighting::Fragment => (
            lights.shade(color, tint, n, at, Shade::Unlit),
            shade != Shade::Unlit,
        ),
    };
    let mut out = Plan::default();
    for q in &list.quads {
        out.quads += 1;
        let (color, lit) = paint(q.color, [1.0; 3], q.normal, q.centre, q.shade);
        let lit = lit_code(lit, q.finish, false);
        let [p0, p1, p2, p3] = q.corners();
        let verts = [
            vertex_lit(p0, [0.0, 1.0], color, q.normal, lit),
            vertex_lit(p1, [1.0, 1.0], color, q.normal, lit),
            vertex_lit(p2, [1.0, 0.0], color, q.normal, lit),
            vertex_lit(p3, [0.0, 0.0], color, q.normal, lit),
        ];
        push(
            &mut out.draws,
            &q.name,
            q.image.clone(),
            false,
            &verts,
            &[0, 1, 2, 0, 2, 3],
        );
    }
    for mesh in &list.meshes {
        out.meshes += 1;
        // A baked, untextured mesh sends its wear where its (unused) texture
        // coordinates would go; the fragment program is told by `lit_code`.
        let worn = lighting == Lighting::Fragment
            && mesh.wear.len() == mesh.verts.len()
            && mesh.image.is_none()
            && mesh.image_back.is_none();
        let verts: Vec<Vertex> = mesh
            .verts
            .iter()
            .enumerate()
            .map(|(i, (p, n, uv, rgb))| {
                let (c, lit) = paint(mesh.color, *rgb, *n, *p, mesh.shade);
                let uv = if worn && lit { mesh.wear[i] } else { *uv };
                vertex_lit(*p, uv, c, *n, lit_code(lit, mesh.finish, worn))
            })
            .collect();
        for (key, range) in mesh_ranges(mesh) {
            push(
                &mut out.draws,
                &mesh.name,
                key,
                false,
                &verts,
                &mesh.indices[range],
            );
        }
    }
    for lab in &list.labels {
        out.labels += 1;
        let color = lights.shade(lab.color, [1.0; 3], lab.normal, lab.centre, lab.shade);
        for g in &lab.glyphs {
            let verts = [
                vertex(g.corners[0], g.uv[0], color, lab.normal),
                vertex(g.corners[1], g.uv[1], color, lab.normal),
                vertex(g.corners[2], g.uv[2], color, lab.normal),
                vertex(g.corners[3], g.uv[3], color, lab.normal),
            ];
            push(
                &mut out.draws,
                &lab.name,
                Some(g.atlas.clone()),
                true,
                &verts,
                &[0, 1, 2, 0, 2, 3],
            );
        }
    }
    out
}

/// Index ranges and their texture: print, stock rim, back print. An
/// unprinted back (no `mb=`) is not drawn — same as wgpu and `hit_with`.
fn mesh_ranges(mesh: &WorldMesh) -> Vec<(Option<String>, std::ops::Range<usize>)> {
    let total = mesh.indices.len();
    let rim = mesh
        .rim_index
        .map(|i| i as usize)
        .filter(|&i| i > 0 && i < total);
    let back = mesh
        .back_index
        .map(|i| i as usize)
        .filter(|&i| i > 0 && i < total);
    match (rim, back) {
        (Some(r), Some(b)) if r <= b => {
            let mut v = vec![(mesh.image.clone(), 0..r), (None, r..b)];
            if mesh.image_back.is_some() {
                v.push((mesh.image_back.clone(), b..total));
            }
            v
        }
        (Some(r), None) => vec![(mesh.image.clone(), 0..r), (None, r..total)],
        (None, Some(b)) if mesh.image_back.is_some() => vec![
            (mesh.image.clone(), 0..b),
            (mesh.image_back.clone(), b..total),
        ],
        _ => vec![(mesh.image.clone(), 0..total)],
    }
}

/// Append a draw with only the vertices its indices use, split under the
/// per-draw-call capacity on whole triangles.
fn push(
    draws: &mut Vec<PlanDraw>,
    name: &str,
    key: Option<String>,
    sdf: bool,
    verts: &[Vertex],
    indices: &[u16],
) {
    // A flat table, not a map: indices are dense in 0..verts.len(). Same
    // first-seen order as before, so the same draws come out.
    const UNSEEN: u16 = u16::MAX;
    let mut remap = vec![UNSEEN; verts.len()];
    for chunk in indices.chunks(MAX_DRAW_INDICES) {
        remap.fill(UNSEEN);
        let mut vertices = Vec::new();
        let mut local = Vec::with_capacity(chunk.len());
        for &i in chunk {
            let slot = &mut remap[i as usize];
            if *slot == UNSEEN {
                vertices.push(verts[i as usize]);
                *slot = (vertices.len() - 1) as u16;
            }
            local.push(*slot);
        }
        draws.push(PlanDraw {
            name: name.to_string(),
            key: key.clone(),
            sdf,
            vertices,
            indices: local,
        });
    }
}

fn vertex(p: Vec3, uv: [f32; 2], color: [u8; 4], n: Vec3) -> Vertex {
    vertex_lit(p, uv, color, n, 0.0)
}

/// A vertex whose normal's `w` tells the fragment program to light it.
fn vertex_lit(p: Vec3, uv: [f32; 2], color: [u8; 4], n: Vec3, lit: f32) -> Vertex {
    Vertex {
        position: vec3(p.x, p.y, p.z),
        uv: vec2(uv[0], uv[1]),
        color,
        normal: Vec4::new(n.x, n.y, n.z, lit),
    }
}

/// The first 4 Dir and first 4 Point lamps, in linear light × intensity.
/// Dir lamps hold the unit vector *towards* the light, normalised once.
/// A spot lamp, linear colour × intensity.
#[derive(Clone, Copy)]
struct Spot {
    pos: Vec3,
    dir: Vec3,
    range: f32,
    cone: f32,
    rgb: [f32; 3],
}

struct Lights {
    dirs: Vec<(Vec3, [f32; 3])>,
    points: Vec<(Vec3, f32, [f32; 3])>,
    spots: Vec<Spot>,
    /// The last base colour made linear: one mesh shades many vertices with
    /// the same colour and tint, and `powf` per channel per vertex was most of
    /// plan's time.
    lin: std::cell::Cell<Option<([u32; 3], [f32; 3])>>,
}

impl Lights {
    /// The lights both backends light with: the first 4 of each kind.
    fn of(list: &DrawList) -> Self {
        Self::of_up_to(list, MAX_POINT_LIGHTS)
    }

    /// The first 4 `Dir` lamps and the first `max_points` `Point` lamps.
    fn of_up_to(list: &DrawList, max_points: usize) -> Self {
        let mut dirs = Vec::new();
        let mut points = Vec::new();
        let mut spots = Vec::new();
        for l in &list.lights {
            let rgb = [
                srgb_to_lin(l.color[0] as f32 / 255.0) * l.intensity,
                srgb_to_lin(l.color[1] as f32 / 255.0) * l.intensity,
                srgb_to_lin(l.color[2] as f32 / 255.0) * l.intensity,
            ];
            match l.lamp {
                WorldLamp::Dir { dir } if dirs.len() < MAX_DIR_LIGHTS => {
                    dirs.push((Vec3::new(-dir.x, -dir.y, -dir.z).normalized(), rgb))
                }
                WorldLamp::Point { pos, range } if points.len() < max_points => {
                    points.push((pos, range, rgb))
                }
                WorldLamp::Spot {
                    pos,
                    dir,
                    range,
                    cone,
                } if spots.len() < MAX_SPOT_LIGHTS => spots.push(Spot {
                    pos,
                    dir,
                    range,
                    cone,
                    rgb,
                }),
                _ => {}
            }
        }
        Self {
            dirs,
            points,
            spots,
            lin: std::cell::Cell::new(None),
        }
    }

    /// Each spot's shadow camera, in spot order; `None` past the spots and
    /// for a spot too wide to map.
    fn shadow_frames(&self) -> [Option<shadow::SpotFrame>; MAX_SPOT_LIGHTS] {
        let mut out = [None; MAX_SPOT_LIGHTS];
        for (slot, s) in out.iter_mut().zip(&self.spots) {
            *slot = shadow::SpotFrame::fit(s.pos, s.dir, s.cone, s.range);
        }
        out
    }

    /// `base` in linear light, remembered for the next vertex of the same
    /// colour.
    fn linear(&self, base: [f32; 3]) -> [f32; 3] {
        let key = base.map(f32::to_bits);
        if let Some((k, lin)) = self.lin.get() {
            if k == key {
                return lin;
            }
        }
        let lin = base.map(srgb_to_lin);
        self.lin.set(Some((key, lin)));
        lin
    }

    /// Vertex colour: `color` × per-vertex `tint`, lit if Lambert.
    fn shade(&self, color: [u8; 4], tint: [f32; 3], n: Vec3, world: Vec3, shade: Shade) -> [u8; 4] {
        let base = [
            color[0] as f32 / 255.0 * tint[0],
            color[1] as f32 / 255.0 * tint[1],
            color[2] as f32 / 255.0 * tint[2],
        ];
        if shade == Shade::Unlit {
            return [
                unit_u8(base[0]),
                unit_u8(base[1]),
                unit_u8(base[2]),
                color[3],
            ];
        }
        let n = n.normalized();
        let mut acc = [AMBIENT; 3];
        for (l, rgb) in &self.dirs {
            let k = n.dot(*l).max(0.0);
            for c in 0..3 {
                acc[c] += rgb[c] * k;
            }
        }
        for (pos, range, rgb) in &self.points {
            let to_l = *pos - world;
            let dist = to_l.length();
            let ldir = to_l * (1.0 / dist.max(1e-4));
            let att = (1.0 - dist / range.max(1e-4)).clamp(0.0, 1.0);
            let k = n.dot(ldir).max(0.0) * att * att;
            for c in 0..3 {
                acc[c] += rgb[c] * k;
            }
        }
        for s in &self.spots {
            let to_l = s.pos - world;
            let dist = to_l.length();
            let ldir = to_l * (1.0 / dist.max(1e-4));
            let att = (1.0 - dist / s.range.max(1e-4)).clamp(0.0, 1.0);
            let cone = WorldLamp::spot_factor(s.dir, s.cone, ldir * -1.0);
            let k = n.dot(ldir).max(0.0) * att * att * cone;
            for c in 0..3 {
                acc[c] += s.rgb[c] * k;
            }
        }
        let lin = self.linear(base);
        let lit = |c: usize| unit_u8(lin_to_srgb(lin[c] * acc[c]));
        [lit(0), lit(1), lit(2), color[3]]
    }
}

fn srgb_to_lin(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn lin_to_srgb(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x <= 0.003_130_8 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

fn unit_u8(x: f32) -> u8 {
    (x.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Camera whose matrix is the draw list's own view-projection.
struct ListCamera {
    matrix: GMat4,
    pass: Option<RenderPass>,
}

impl Camera for ListCamera {
    fn matrix(&self) -> GMat4 {
        self.matrix
    }

    fn depth_enabled(&self) -> bool {
        true
    }

    fn render_pass(&self) -> Option<RenderPass> {
        self.pass.clone()
    }

    fn viewport(&self) -> Option<(i32, i32, i32, i32)> {
        None
    }
}

const VERTEX: &str = r#"#version 100
attribute vec3 position;
attribute vec2 texcoord;
attribute vec4 color0;
varying lowp vec4 color;
varying mediump vec2 uv;
uniform mat4 Model;
uniform mat4 Projection;
void main() {
    gl_Position = Projection * Model * vec4(position, 1.0);
    color = color0 / 255.0;
    uv = texcoord;
}"#;

const MESH_FRAGMENT: &str = r#"#version 100
precision mediump float;
varying lowp vec4 color;
varying mediump vec2 uv;
uniform sampler2D Texture;
void main() {
    vec4 base = texture2D(Texture, uv) * color;
    if (base.a < 0.031) {
        discard;
    }
    gl_FragColor = base;
}"#;

const MSDF_FRAGMENT: &str = r#"#version 100
precision mediump float;
varying lowp vec4 color;
varying mediump vec2 uv;
uniform sampler2D Texture;
float median3(float a, float b, float c) {
    return max(min(a, b), min(max(a, b), c));
}
void main() {
    vec3 s = texture2D(Texture, uv).rgb;
    float sd = median3(s.r, s.g, s.b) - 0.5;
    float fill = clamp(sd / 0.08 + 0.5, 0.0, 1.0);
    if (fill < 0.01) {
        discard;
    }
    gl_FragColor = vec4(color.rgb, color.a * fill);
}"#;

/// The fragment-lit program's vertex stage: the world point and normal go
/// through to the fragment, and the normal's `w` is the lit flag.
const LIT_VERTEX: &str = r#"#version 100
attribute vec3 position;
attribute vec2 texcoord;
attribute vec4 color0;
attribute vec4 normal;
varying lowp vec4 color;
varying mediump vec2 uv;
varying highp vec3 world;
varying mediump vec3 nrm;
varying mediump float lit;
varying mediump vec3 fin;
uniform mat4 Model;
uniform mat4 Projection;
void main() {
    vec4 at = Model * vec4(position, 1.0);
    gl_Position = Projection * at;
    color = color0 / 255.0;
    uv = texcoord;
    world = at.xyz;
    nrm = normal.xyz;
    // `lit_code`: 0 is unlit, 1 lit; past 1, roughness in thirtieths
    // counted round from 18 (satin), + 32 x metalness in thirtieths, + 1024
    // where `texcoord` is the vertex's wear. Taken apart here, where
    // floats are highp and these whole numbers exact.
    float code = max(normal.w - 1.0, 0.0);
    float worn = floor((code + 0.5) / 1024.0);
    code -= worn * 1024.0;
    float metal = floor((code + 0.5) / 32.0);
    float rough = mod(code - metal * 32.0 + 18.0, 32.0);
    fin = vec3(rough / 30.0, metal / 30.0, worn);
    lit = min(normal.w, 1.0);
}"#;

/// Lambert per pixel — the WGSL model, with the ambient a sky/ground blend
/// along `Up` — then fog by distance from `Eye`. Loops run to the constant
/// [`MAX_DIR_LIGHTS`] / [`MAX_POINT_LIGHTS`] (GLSL ES 100 needs constant
/// bounds) and skip past `Counts`.
const LIT_FRAGMENT: &str = r#"#version 100
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
varying lowp vec4 color;
varying mediump vec2 uv;
varying highp vec3 world;
varying mediump vec3 nrm;
varying mediump float lit;
varying mediump vec3 fin;
uniform sampler2D Texture;
uniform vec4 Dirs[4];
uniform vec4 DirColors[4];
uniform vec4 Points[8];
uniform vec4 PointColors[8];
uniform vec4 Spots[4];
uniform vec4 SpotDirs[4];
uniform vec4 SpotColors[4];
uniform vec4 Counts;
uniform vec4 Spec;
uniform vec4 Glass;
uniform vec4 Glow;
uniform vec4 Sky;
uniform vec4 Ground;
uniform vec4 Up;
uniform vec4 Eye;
uniform vec4 FogColor;
uniform vec4 FogRange;
uniform vec4 Mirror;
uniform vec4 MirrorParams;
uniform vec4 Resolution;
uniform vec4 ShadowSpots[4];
uniform vec4 Shadow;
uniform vec4 Tone;
uniform vec4 Haze;
uniform vec4 HazeColor;
uniform vec4 Sheen;
uniform vec4 EnvHigh;
uniform vec4 EnvLow;
uniform vec4 Wear;
uniform vec4 WearColor;
uniform vec4 WearFloor;
uniform sampler2D Reflection;
uniform sampler2D ShadowMap;
uniform sampler2D Grain;
// Noise by world position, four independent values in 0..1, one feature
// per unit of `p`: the surfaces carry no texture coordinates, so wear is a
// function of where a pixel is in the room. `Grain` is a small repeating
// square of random texels (`grain_pixels`), read bilinearly; the third axis
// leans into the other two (`lean`), so a wall of any heading still sees
// two dimensions of it. One fetch — eight hashes a value cost a frame 2 ms.
vec4 grain4(vec3 p, vec2 lean) {
    return texture2D(Grain, (p.xy + p.z * lean) / 64.0);
}
vec3 to_lin(vec3 c) {
    return mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(0.04045, c));
}
vec3 to_srgb(vec3 x) {
    x = clamp(x, 0.0, 1.0);
    return mix(x * 12.92, 1.055 * pow(x, vec3(1.0 / 2.4)) - 0.055, step(0.0031308, x));
}
float unpack_depth(vec4 c) {
    return dot(c, vec4(1.0, 1.0 / 255.0, 1.0 / 65025.0, 1.0 / 16581375.0));
}
// How much of spot `fi`'s light reaches `p` (facing `n`), 0..1, from its
// tile of the shadow atlas. The basis is `shadow::SpotFrame::fit`'s: world
// +z as reference unless the cone is near it, then +y. `Shadow` = PCF tap
// spacing (atlas uv), 1 / tile side, depth bias (world), normal bias
// (texels).
float spot_shadow(vec3 p, vec3 n, vec3 pos, vec3 fwd, float range, float tan_half, float fi) {
    vec3 refv = abs(fwd.z) > 0.9 ? vec3(0.0, 1.0, 0.0) : vec3(0.0, 0.0, 1.0);
    vec3 r = normalize(cross(fwd, refv));
    vec3 u = cross(r, fwd);
    // A shadow-map texel's width in the world at this distance: the
    // receiver steps that far along its normal, times the normal bias.
    float texel = 2.0 * max(dot(p - pos, fwd), 0.0) * tan_half * Shadow.y;
    vec3 d = p + n * (texel * Shadow.w) - pos;
    float z = dot(d, fwd);
    if (z <= 1e-3) {
        return 1.0;
    }
    vec2 ndc = vec2(dot(d, r), dot(d, u)) / (z * tan_half);
    if (abs(ndc.x) >= 1.0 || abs(ndc.y) >= 1.0) {
        return 1.0;
    }
    float depth = (length(d) - Shadow.z) / range;
    vec2 tile = vec2(mod(fi, 2.0), floor(fi * 0.5)) * 0.5;
    vec2 centre = tile + (ndc * 0.5 + 0.5) * 0.5;
    float inset = Shadow.y * 0.5;
    vec2 lo = tile + vec2(inset);
    vec2 hi = tile + vec2(0.5 - inset);
    float seen = 0.0;
    for (int x = -1; x <= 1; x++) {
        for (int y = -1; y <= 1; y++) {
            vec2 at = clamp(centre + vec2(float(x), float(y)) * Shadow.x, lo, hi);
            seen += step(depth, unpack_depth(texture2D(ShadowMap, at)));
        }
    }
    return seen / 9.0;
}
void main() {
    float above = dot(world, Mirror.xyz) - Mirror.w;
    // The reflected pass keeps only what stands above the mirror.
    if (MirrorParams.z > 0.5 && above < MirrorParams.y) {
        discard;
    }
    vec4 base = texture2D(Texture, uv) * color;
    if (base.a < 0.031) {
        discard;
    }
    vec3 rgb = to_lin(base.rgb);
    float alpha = base.a;
    vec3 n = normalize(nrm);
    vec3 v = normalize(Eye.xyz - world);
    // How squarely the surface faces the eye, either side of it.
    float facing = abs(dot(n, v));
    if (lit > 0.5) {
        // A back face is lit from its own side.
        if (dot(n, v) < 0.0) {
            n = -n;
        }
        // The finish: `fin` is the material's roughness and metalness;
        // `Sheen.y` off, every surface is the look's one satin.
        float rough = Sheen.y > 0.5 ? fin.x : 0.6;
        float metal = Sheen.y > 0.5 ? fin.y : 0.0;
        // How much the wear changed the roughness: the mirror reads it.
        float roughened = 0.0;
        // What crowds the surface (baked occlusion): reflections dim there.
        float crowded = 0.0;
        // Wear, where the vertex carries it (`fin.z`: `uv` is then the
        // bake's occlusion and convex-edge masks, not a texture's).
        // Not in the reflected pass: the mirror is half the size and soft,
        // and would not show it.
        if (fin.z > 0.5 && MirrorParams.z < 0.5 && Wear.x + Wear.y + Wear.z + Wear.w > 0.0) {
            float rough0 = rough;
            float up_n = dot(n, Up.xyz);
            float height = dot(world, Up.xyz) - WearFloor.x;
            // Patches a stride across, and grain a hand across.
            float patch = 0.65 * grain4(world * WearFloor.z, vec2(0.37, 0.71)).r
                + 0.35 * grain4(world * WearFloor.z * 2.7, vec2(-0.53, 0.29)).g;
            float grain = grain4(world * WearFloor.z * 11.0, vec2(0.61, -0.43)).b;
            // Large, slow variation in tone and in sheen.
            rgb *= 1.0 + Wear.z * ((patch - 0.5) * 1.1 + (grain - 0.5) * 0.3);
            rough += Wear.z * ((patch - 0.5) * 0.9 + (grain - 0.5) * 0.4);
            // Scuffs: low on whatever stands on the floor, streaked along
            // it, paler and duller than the paint.
            if (Wear.w > 0.0) {
                float low = 1.0 - smoothstep(0.0, WearFloor.y, height);
                float streak =
                    grain4(world * 9.0 + Up.xyz * (height * 24.0), vec2(0.37, 0.71)).a;
                float scuff = low * (1.0 - abs(up_n)) * Wear.w
                    * smoothstep(0.55, 0.75, streak * 0.8 + grain * 0.3);
                rgb = mix(rgb, rgb * 1.6 + 0.02, scuff);
                rough = mix(rough, 0.9, scuff);
            }
            // Bare edges: paint knocked off a convex edge shows the metal
            // under it; bare metal is rubbed bright there. Not on rubber.
            float edge = smoothstep(0.5, 0.85, uv.y + (grain - 0.5) * 0.7)
                * Wear.y * (1.0 - smoothstep(0.75, 0.9, rough0));
            vec3 bare = mix(vec3(0.33, 0.34, 0.36), rgb * 1.7, metal);
            rgb = mix(rgb, bare, edge);
            rough = mix(rough, 0.32, edge);
            metal = max(metal, edge);
            // Grime: in the creases the bake found crowded, and along the
            // foot of what meets the floor. Brown, matt, and not metal.
            crowded = uv.x;
            float foot = exp(-max(height, 0.0) / (WearFloor.y * 0.4))
                * (1.0 - smoothstep(0.3, 0.8, up_n));
            // The occlusion is broad on a big face (it is per vertex), so
            // only its deep end soils, broken up by the noise.
            float grime = smoothstep(0.35, 0.95,
                uv.x + (grain - 0.5) * 0.45 + (patch - 0.5) * 0.5);
            grime = clamp((grime + foot * (0.3 + 1.1 * grain * patch * 2.0)) * Wear.x, 0.0, 1.0);
            rgb = mix(rgb, WearColor.rgb, grime * 0.8);
            rough = mix(rough, 0.95, grime);
            metal *= 1.0 - 0.8 * grime;
            rough = clamp(rough, 0.04, 1.0);
            roughened = rough - rough0;
        }
        // Satin (0.6) keeps the look's own highlight; glossier is tighter
        // and stronger, rougher wider and fainter.
        float shin = Spec.y * exp2((0.6 - rough) * 6.0);
        vec3 acc = mix(Ground.rgb, Sky.rgb, 0.5 + 0.5 * dot(n, Up.xyz));
        vec3 spec = vec3(0.0);
        for (int i = 0; i < 4; i++) {
            if (float(i) < Counts.x) {
                vec3 l = Dirs[i].xyz;
                acc += DirColors[i].rgb * max(dot(n, l), 0.0);
                spec += DirColors[i].rgb * pow(max(dot(n, normalize(l + v)), 0.0), shin);
            }
        }
        for (int i = 0; i < 8; i++) {
            if (float(i) < Counts.y) {
                vec3 to_l = Points[i].xyz - world;
                float dist = length(to_l);
                vec3 ldir = to_l / max(dist, 1e-4);
                float att = clamp(1.0 - dist / max(Points[i].w, 1e-4), 0.0, 1.0);
                acc += PointColors[i].rgb * max(dot(n, ldir), 0.0) * att * att;
                spec += PointColors[i].rgb * att * att
                    * pow(max(dot(n, normalize(ldir + v)), 0.0), shin);
            }
        }
        // Spots: a point lamp masked to its cone — `Spots[i]` is position
        // and range, `SpotDirs[i]` the cone's direction (xyz) and the outer
        // and inner cosines packed as w = outer, colour's a = inner.
        for (int i = 0; i < 4; i++) {
            if (float(i) < Counts.z) {
                vec3 to_l = Spots[i].xyz - world;
                float dist = length(to_l);
                vec3 ldir = to_l / max(dist, 1e-4);
                float att = clamp(1.0 - dist / max(Spots[i].w, 1e-4), 0.0, 1.0);
                float c = dot(SpotDirs[i].xyz, -ldir);
                float cone = smoothstep(SpotDirs[i].w, SpotColors[i].a, c);
                float k = att * att * cone;
                float facing_l = dot(n, ldir);
                // `ShadowSpots[i].x` is the shadow frustum's tangent; 0 is
                // no shadow map for this spot.
                if (k > 0.0 && facing_l > 0.0 && ShadowSpots[i].x > 0.0) {
                    k *= spot_shadow(world, n, Spots[i].xyz, SpotDirs[i].xyz, Spots[i].w,
                        ShadowSpots[i].x, float(i));
                }
                acc += SpotColors[i].rgb * max(facing_l, 0.0) * k;
                spec += SpotColors[i].rgb * k
                    * pow(max(dot(n, normalize(ldir + v)), 0.0), shin);
            }
        }
        // Blinn-Phong highlights over the diffuse, in the light's colour —
        // or, on a metal, in the metal's: its hue at full value. A metal has
        // little diffuse (its colour, lifted towards its hue so a dark
        // steel still gleams); what it shows instead is the room, a made-up one:
        // `EnvLow` under the horizon and `EnvHigh` (the lamps) over it, by
        // where the eye's ray bounces, blurred by roughness, with a slow
        // mottle so a curved part shows the room turn. Paint mirrors a
        // little of it too, at a glancing angle.
        vec3 hue = rgb / max(max(rgb.r, max(rgb.g, rgb.b)), 1e-3);
        vec3 tint = mix(vec3(1.0), mix(rgb, hue, 0.4), metal);
        // A wider lobe is a fainter one (the same light, spread), and a
        // tighter one brighter — by half as much, to keep a polished floor
        // from burning.
        float gloss = (shin + 2.0) / (Spec.y + 2.0);
        gloss = gloss > 1.0 ? sqrt(gloss) : gloss;
        vec3 mirrored = vec3(0.0);
        if (Sheen.y > 0.5) {
            vec3 r = reflect(-v, n);
            float rise = dot(r, Up.xyz);
            float smooth_ = 1.0 - rough;
            vec3 env = mix(EnvLow.rgb, EnvHigh.rgb,
                smoothstep(-0.2 - rough * 0.6, 0.3 + rough * 0.6, rise));
            env *= 1.0 + smooth_ * 0.7 * (r.x * r.y + r.y * r.z - r.z * r.x);
            float glance = 1.0 - facing;
            glance *= glance;
            vec3 share = mix(vec3((0.02 + 0.3 * glance) * smooth_ * smooth_),
                tint * (0.4 + 0.6 * glance) * (1.0 - 0.55 * rough), metal);
            mirrored = env * share * Sheen.x * (1.0 - 0.85 * crowded);
        }
        rgb = rgb * acc * (1.0 - 0.65 * metal)
            + spec * Spec.x * gloss * (1.0 + 1.5 * metal) * tint + mirrored;
        // Glass: more opaque, and darker, where it is seen edge-on.
        if (Glass.z > 0.5 && alpha < 0.999) {
            float edge = pow(1.0 - facing, Glass.y);
            alpha = mix(alpha, Glass.x, edge);
        }
        // A surface lying in the mirror's plane, facing out of it, shows the
        // reflected pass at its own pixel.
        if (MirrorParams.w > 0.5 && abs(above) < MirrorParams.y
            && dot(n, Mirror.xyz) > 0.9) {
            vec3 seen = to_lin(texture2D(Reflection, gl_FragCoord.xy / Resolution.xy).rgb);
            if (Tone.x > 0.5) {
                seen = seen / max(1.0 - seen, 1.0 / 255.0);
            }
            // Where wear has dulled the floor it mirrors less, and more
            // where it is worn smooth.
            rgb += seen * MirrorParams.x * clamp(1.0 - 3.0 * roughened, 0.0, 1.6);
        }
    } else if (Glow.z > 0.5 && alpha < 0.999) {
        // A glowing translucent body — a tank's liquid — brightest where it
        // faces the eye, darker at its edges, so it reads as a volume.
        // Squared: most of a cylinder faces the eye, so a linear ramp only
        // darkened a sliver at each side.
        float square = facing * facing * facing;
        rgb = rgb * mix(Glow.x, Glow.y, square) + Glow.w * square * alpha * alpha;
    }
    if (FogRange.z > 0.5) {
        float d = length(world - Eye.xyz);
        float f = clamp((d - FogRange.x) / max(FogRange.y - FogRange.x, 1e-4), 0.0, 1.0);
        rgb = mix(rgb, FogColor.rgb, f * FogColor.a);
    }
    // Low-lying haze: density `Haze.z` at the floor (`Haze.x` along `Up`),
    // falling off over `Haze.y`, integrated along the view ray; at most
    // `Haze.w` of it.
    if (Haze.w > 0.0) {
        float hp = max(dot(world, Up.xyz) - Haze.x, 0.0);
        float he = max(dot(Eye.xyz, Up.xyz) - Haze.x, 0.0);
        float ep = exp(-hp / Haze.y);
        float ee = exp(-he / Haze.y);
        float dh = hp - he;
        float mean = abs(dh) > 1e-3 ? (ee - ep) * Haze.y / dh : ep;
        float tau = Haze.z * mean * length(world - Eye.xyz);
        rgb = mix(rgb, HazeColor.rgb, (1.0 - exp(-tau)) * Haze.w);
    }
    // Under tone mapping the target keeps what is brighter than white
    // through a reversible curve, undone in the composite.
    if (Tone.x > 0.5) {
        rgb = max(rgb, vec3(0.0));
        rgb = rgb / (1.0 + rgb);
    }
    gl_FragColor = vec4(to_srgb(rgb), alpha);
}"#;

/// The MSDF program in a look's frame: the plain one, plus the scene
/// target's reversible curve when the look tone maps (`Encode.x`).
const MSDF_LOOK_FRAGMENT: &str = r#"#version 100
precision mediump float;
varying lowp vec4 color;
varying mediump vec2 uv;
uniform sampler2D Texture;
uniform vec4 Encode;
float median3(float a, float b, float c) {
    return max(min(a, b), min(max(a, b), c));
}
vec3 to_lin(vec3 c) {
    return mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(0.04045, c));
}
vec3 to_srgb(vec3 x) {
    x = clamp(x, 0.0, 1.0);
    return mix(x * 12.92, 1.055 * pow(x, vec3(1.0 / 2.4)) - 0.055, step(0.0031308, x));
}
void main() {
    vec3 s = texture2D(Texture, uv).rgb;
    float sd = median3(s.r, s.g, s.b) - 0.5;
    float fill = clamp(sd / 0.08 + 0.5, 0.0, 1.0);
    if (fill < 0.01) {
        discard;
    }
    vec3 rgb = color.rgb;
    if (Encode.x > 0.5) {
        vec3 l = to_lin(rgb);
        rgb = to_srgb(l / (1.0 + l));
    }
    gl_FragColor = vec4(rgb, color.a * fill);
}"#;

fn msdf_look_uniforms() -> Vec<UniformDesc> {
    vec![float4("Encode")]
}

/// The scene target's reversible curve under tone mapping, for one sRGB
/// channel: what the lit program writes for it (`x / (1 + x)` in linear).
fn encode_srgb(c: f32) -> f32 {
    let l = srgb_to_lin(c);
    lin_to_srgb(l / (1.0 + l))
}

/// The point lights the fragment program takes: a rich look lights from
/// more lamps than the plain one's [`MAX_POINT_LIGHTS`].
pub const LOOK_POINT_LIGHTS: usize = 8;

/// Every post pass draws one quad over the frame in NDC.
const POST_VERTEX: &str = r#"#version 100
attribute vec3 position;
attribute vec2 texcoord;
varying mediump vec2 uv;
uniform mat4 Model;
uniform mat4 Projection;
void main() {
    gl_Position = Projection * Model * vec4(position, 1.0);
    uv = texcoord;
}"#;

/// Bloom's bright pass with a soft knee: `Params` = threshold, knee, and
/// (z) whether the scene target holds the tone-mapped look's reversible
/// curve — then the pass reads past white and writes through the curve.
const BRIGHT_FRAGMENT: &str = r#"#version 100
precision mediump float;
varying mediump vec2 uv;
uniform sampler2D Texture;
uniform vec4 Params;
vec3 to_lin(vec3 c) {
    return mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(0.04045, c));
}
vec3 to_srgb(vec3 x) {
    x = clamp(x, 0.0, 1.0);
    return mix(x * 12.92, 1.055 * pow(x, vec3(1.0 / 2.4)) - 0.055, step(0.0031308, x));
}
void main() {
    vec3 c = texture2D(Texture, uv).rgb;
    if (Params.z > 0.5) {
        vec3 lin = to_lin(c);
        lin = lin / max(1.0 - lin, 1.0 / 255.0);
        c = pow(lin, vec3(1.0 / 2.2));
    }
    float l = max(c.r, max(c.g, c.b));
    float k = max(Params.y, 1e-4);
    float soft = clamp(l - Params.x + k, 0.0, 2.0 * k);
    soft = soft * soft / (4.0 * k);
    float w = max(soft, l - Params.x) / max(l, 1e-4);
    c *= w;
    if (Params.z > 0.5) {
        vec3 lin = pow(c, vec3(2.2));
        c = to_srgb(lin / (1.0 + lin));
    }
    gl_FragColor = vec4(c, 1.0);
}"#;

/// A separable 9-tap Gaussian along `Step` (one tap's offset in uv).
const BLUR_FRAGMENT: &str = r#"#version 100
precision mediump float;
varying mediump vec2 uv;
uniform sampler2D Texture;
uniform vec4 Step;
void main() {
    vec3 c = texture2D(Texture, uv).rgb * 0.2270270;
    c += texture2D(Texture, uv + Step.xy * 1.0).rgb * 0.1945946;
    c += texture2D(Texture, uv - Step.xy * 1.0).rgb * 0.1945946;
    c += texture2D(Texture, uv + Step.xy * 2.0).rgb * 0.1216216;
    c += texture2D(Texture, uv - Step.xy * 2.0).rgb * 0.1216216;
    c += texture2D(Texture, uv + Step.xy * 3.0).rgb * 0.0540540;
    c += texture2D(Texture, uv - Step.xy * 3.0).rgb * 0.0540540;
    c += texture2D(Texture, uv + Step.xy * 4.0).rgb * 0.0162162;
    c += texture2D(Texture, uv - Step.xy * 4.0).rgb * 0.0162162;
    gl_FragColor = vec4(c, 1.0);
}"#;

/// The frame plus its bloom, graded: `BloomParams.x` intensity; `Grade` =
/// exposure, contrast, saturation, vignette; `Tone` = whether the targets
/// hold the reversible curve (x), whether to tone map (y) and the curve's
/// own exposure (z), and the curve itself (w: 0 ACES, 1 AgX Punchy).
const COMPOSITE_FRAGMENT: &str = r#"#version 100
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
varying mediump vec2 uv;
uniform sampler2D Texture;
uniform sampler2D Bloom;
uniform vec4 BloomParams;
uniform vec4 Grade;
uniform vec4 Tone;
vec3 to_lin(vec3 c) {
    return mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(0.04045, c));
}
vec3 to_srgb(vec3 x) {
    x = clamp(x, 0.0, 1.0);
    return mix(x * 12.92, 1.055 * pow(x, vec3(1.0 / 2.4)) - 0.055, step(0.0031308, x));
}
// `look::agx_punchy`: linear in, display sRGB out.
vec3 agx_punchy(vec3 c) {
    c = mat3(0.842479, 0.0423282, 0.0423757,
             0.0784336, 0.8784686, 0.0784336,
             0.0792237, 0.0791661, 0.879143) * max(c, vec3(0.0));
    vec3 x = clamp((log2(max(c, vec3(1e-5))) + 12.47393) / 16.5, 0.0, 1.0);
    vec3 x2 = x * x;
    vec3 x4 = x2 * x2;
    c = 15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x
        + 0.4298 * x2 + 0.1191 * x - 0.00232;
    c = pow(max(c, vec3(0.0)), vec3(1.35));
    c = mix(vec3(dot(c, vec3(0.2126, 0.7152, 0.0722))), c, 1.4);
    c = mat3(1.196879, -0.0528969, -0.0529716,
             -0.0980209, 1.1519031, -0.0980435,
             -0.0990297, -0.0989612, 1.1510737) * c;
    return clamp(c, 0.0, 1.0);
}
void main() {
    vec4 frame = texture2D(Texture, uv);
    vec3 c = to_lin(frame.rgb);
    vec3 glow =to_lin(texture2D(Bloom, uv).rgb);
    if (Tone.x > 0.5) {
        c = c / max(1.0 - c, 1.0 / 255.0);
        glow = glow / max(1.0 - glow, 1.0 / 255.0);
    }
    c += glow * BloomParams.x;
    c *= Grade.x;
    vec3 s;
    if (Tone.y > 0.5 && Tone.w > 0.5) {
        s = agx_punchy(min(c * Tone.z, vec3(64.0)));
    } else {
        if (Tone.y > 0.5) {
            // The ACES fit (`look::aces`).
            // Capped first: past 64 the curve is 1, and mediump overflows.
            c = min(c * Tone.z, vec3(64.0));
            c = clamp((c * (2.51 * c + 0.03)) / (c * (2.43 * c + 0.59) + 0.14), 0.0, 1.0);
        }
        s = to_srgb(c);
    }
    s = (s - 0.5) * Grade.y + 0.5;
    float luma = dot(s, vec3(0.2126, 0.7152, 0.0722));
    s = mix(vec3(luma), s, Grade.z);
    float d = length(uv - 0.5) * 1.41421;
    s *= 1.0 - Grade.w * smoothstep(0.35, 1.0, d);
    gl_FragColor = vec4(clamp(s, 0.0, 1.0), frame.a);
}"#;

fn pipeline() -> PipelineParams {
    PipelineParams {
        color_blend: Some(BlendState::new(
            Equation::Add,
            BlendFactor::Value(BlendValue::SourceAlpha),
            BlendFactor::OneMinusValue(BlendValue::SourceAlpha),
        )),
        // Target alpha accumulates towards opaque instead of wearing down.
        alpha_blend: Some(BlendState::new(
            Equation::Add,
            BlendFactor::One,
            BlendFactor::OneMinusValue(BlendValue::SourceAlpha),
        )),
        depth_test: Comparison::LessOrEqual,
        depth_write: true,
        ..Default::default()
    }
}

fn program(fragment: &str) -> Option<Material> {
    program_with(VERTEX, fragment, pipeline(), Vec::new(), Vec::new())
}

/// The pipeline for translucent draws. It would test depth without writing
/// it, but miniquad's GL backend reads `depth_write: false` as "no depth
/// test at all" (it disables `GL_DEPTH_TEST` and never sets the depth mask),
/// so a translucent draw would show through the opaque things in front of
/// it. It writes depth instead, and [`Renderer::submit_look`]'s far-to-near
/// order — by each draw's nearest bounding-sphere point, so a pane enclosing
/// a liquid draws after the liquid — keeps what is behind it visible.
fn translucent_pipeline() -> PipelineParams {
    pipeline()
}

/// A post pass: no blending, no depth.
fn post_pipeline() -> PipelineParams {
    PipelineParams {
        depth_test: Comparison::Always,
        depth_write: false,
        ..Default::default()
    }
}

fn float4(name: &str) -> UniformDesc {
    UniformDesc::new(name, UniformType::Float4)
}

fn lit_uniforms() -> Vec<UniformDesc> {
    vec![
        float4("Dirs").array(MAX_DIR_LIGHTS),
        float4("DirColors").array(MAX_DIR_LIGHTS),
        float4("Points").array(LOOK_POINT_LIGHTS),
        float4("PointColors").array(LOOK_POINT_LIGHTS),
        float4("Spots").array(MAX_SPOT_LIGHTS),
        float4("SpotDirs").array(MAX_SPOT_LIGHTS),
        float4("SpotColors").array(MAX_SPOT_LIGHTS),
        float4("ShadowSpots").array(MAX_SPOT_LIGHTS),
        float4("Counts"),
        float4("Sky"),
        float4("Ground"),
        float4("Up"),
        float4("Eye"),
        float4("FogColor"),
        float4("FogRange"),
        float4("Mirror"),
        float4("MirrorParams"),
        float4("Resolution"),
        float4("Spec"),
        float4("Glass"),
        float4("Glow"),
        float4("Shadow"),
        float4("Tone"),
        float4("Haze"),
        float4("HazeColor"),
        float4("Sheen"),
        float4("EnvHigh"),
        float4("EnvLow"),
        float4("Wear"),
        float4("WearColor"),
        float4("WearFloor"),
    ]
}

/// Which pass a lit draw belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pass {
    /// The frame itself; samples the reflection when there is a mirror.
    Main,
    /// The scene reflected in the mirror, clipped to what stands above it.
    Mirror,
}

/// The reflection in the plane `dot(p, n) = d`, as a matrix.
fn reflection(n: [f32; 3], d: f32) -> GMat4 {
    let [x, y, z] = n;
    GMat4::from_cols_array(&[
        1.0 - 2.0 * x * x,
        -2.0 * x * y,
        -2.0 * x * z,
        0.0,
        -2.0 * x * y,
        1.0 - 2.0 * y * y,
        -2.0 * y * z,
        0.0,
        -2.0 * x * z,
        -2.0 * y * z,
        1.0 - 2.0 * z * z,
        0.0,
        2.0 * d * x,
        2.0 * d * y,
        2.0 * d * z,
        1.0,
    ])
}

fn program_with(
    vertex: &str,
    fragment: &str,
    pipeline_params: PipelineParams,
    uniforms: Vec<UniformDesc>,
    textures: Vec<String>,
) -> Option<Material> {
    let built = load_material(
        ShaderSource::Glsl { vertex, fragment },
        MaterialParams {
            pipeline_params,
            uniforms,
            textures,
        },
    );
    match built {
        Ok(m) => Some(m),
        Err(e) => {
            // Positional: miniquad's log macros print a lone literal verbatim.
            macroquad::logging::warn!("scenegraph mq program: {:?}", e);
            None
        }
    }
}

/// Where image keys resolve: interned pixels (cached here) or textures the
/// caller already uploaded (the free [`draw_list`]).
#[derive(Clone, Copy)]
enum Source<'a> {
    Images(&'a Images),
    Uploaded(&'a HashMap<String, Texture2D>),
}

struct CachedImage {
    tex: Texture2D,
    w: u32,
    h: u32,
    bytes: usize,
}

struct Programs {
    mesh: Option<Material>,
    msdf: Option<Material>,
}

/// The programs a [`Look`] uses beyond the plain two, built on first use.
/// Each is `None` where it would not build (a Metal backend), and the look
/// falls back past it.
struct LookPrograms {
    lit: Option<Material>,
    lit_translucent: Option<Material>,
    /// The lit program again, for the reflected pass: macroquad binds a
    /// program's extra textures when it flushes, so the pass that renders
    /// the reflection cannot share a program with the pass that samples it.
    mirror: Option<Material>,
    mirror_translucent: Option<Material>,
    mesh_translucent: Option<Material>,
    /// Labels in a look's frame: the MSDF program with the tone-mapped
    /// target's curve.
    msdf: Option<Material>,
    bright: Option<Material>,
    blur: Option<Material>,
    composite: Option<Material>,
    /// The wear's noise, bound to every lit program as `Grain`. Held here
    /// because a material keeps only a texture's id: dropped, the texture
    /// is deleted under the programs that sample it.
    _grain: Texture2D,
}

impl LookPrograms {
    fn build() -> Self {
        let post = |fragment: &str, uniforms: Vec<UniformDesc>, textures: Vec<String>| {
            program_with(POST_VERTEX, fragment, post_pipeline(), uniforms, textures)
        };
        // The wear's noise: one repeating texture, bound to every lit
        // program once, here.
        let grain = Texture2D::from_rgba8(GRAIN_SIDE, GRAIN_SIDE, &grain_pixels());
        grain.set_filter(FilterMode::Linear);
        // SAFETY: macroquad's own context on the render thread, as
        // everywhere a look is built.
        unsafe { get_internal_gl() }.quad_context.texture_set_wrap(
            grain.raw_miniquad_id(),
            TextureWrap::Repeat,
            TextureWrap::Repeat,
        );
        let lit = |pipeline: PipelineParams, reflection: bool| {
            let mut textures = vec!["ShadowMap".to_string(), "Grain".to_string()];
            if reflection {
                textures.insert(0, "Reflection".to_string());
            }
            let material =
                program_with(LIT_VERTEX, LIT_FRAGMENT, pipeline, lit_uniforms(), textures)?;
            material.set_texture("Grain", grain.clone());
            Some(material)
        };
        LookPrograms {
            lit: lit(pipeline(), true),
            lit_translucent: lit(translucent_pipeline(), true),
            mirror: lit(pipeline(), false),
            mirror_translucent: lit(translucent_pipeline(), false),
            mesh_translucent: program_with(
                VERTEX,
                MESH_FRAGMENT,
                translucent_pipeline(),
                Vec::new(),
                Vec::new(),
            ),
            msdf: program_with(
                VERTEX,
                MSDF_LOOK_FRAGMENT,
                pipeline(),
                msdf_look_uniforms(),
                Vec::new(),
            ),
            bright: post(BRIGHT_FRAGMENT, vec![float4("Params")], Vec::new()),
            blur: post(BLUR_FRAGMENT, vec![float4("Step")], Vec::new()),
            composite: post(
                COMPOSITE_FRAGMENT,
                vec![float4("BloomParams"), float4("Grade"), float4("Tone")],
                vec!["Bloom".to_string()],
            ),
            _grain: grain,
        }
    }
}

/// A half-size target with depth, for a room's reflection in its mirror.
fn reflection_target(w: u32, h: u32) -> RenderTarget {
    let target = render_target_ex(
        (w / 2).max(1),
        (h / 2).max(1),
        RenderTargetParams {
            sample_count: 1,
            depth: true,
        },
    );
    target.texture.set_filter(FilterMode::Linear);
    target
}

/// The targets a look draws through, at one frame size: the scene (with
/// depth, optionally multisampled) and two half-size ping-pong targets for
/// the bloom.
#[derive(Clone)]
struct PostTargets {
    w: u32,
    h: u32,
    msaa: bool,
    scene: RenderTarget,
    half_a: RenderTarget,
    half_b: RenderTarget,
}

impl PostTargets {
    fn new(w: u32, h: u32, msaa: bool) -> Self {
        let scene = render_target_ex(
            w,
            h,
            RenderTargetParams {
                sample_count: if msaa { 4 } else { 1 },
                depth: true,
            },
        );
        scene.texture.set_filter(FilterMode::Linear);
        let half = || {
            let t = render_target_ex(
                (w / 2).max(1),
                (h / 2).max(1),
                RenderTargetParams::default(),
            );
            t.texture.set_filter(FilterMode::Linear);
            t
        };
        PostTargets {
            w,
            h,
            msaa,
            scene,
            half_a: half(),
            half_b: half(),
        }
    }
}

/// Camera for a post pass: positions are already NDC.
struct NdcCamera {
    pass: Option<RenderPass>,
}

impl Camera for NdcCamera {
    fn matrix(&self) -> GMat4 {
        GMat4::IDENTITY
    }

    fn depth_enabled(&self) -> bool {
        false
    }

    fn render_pass(&self) -> Option<RenderPass> {
        self.pass.clone()
    }

    fn viewport(&self) -> Option<(i32, i32, i32, i32)> {
        None
    }
}

/// Draw `src` over all of `dst` (the window when `None`) through `material`.
/// NDC in, NDC out, so a target's orientation carries through unchanged.
fn post_pass(material: &Material, src: &Texture2D, dst: Option<&RenderTarget>) {
    set_camera(&NdcCamera {
        pass: dst.map(|t| t.render_pass.clone()),
    });
    gl_use_material(material);
    let corner = |x: f32, y: f32| Vertex {
        position: vec3(x, y, 0.0),
        uv: vec2((x + 1.0) * 0.5, (y + 1.0) * 0.5),
        color: [255; 4],
        normal: Vec4::ZERO,
    };
    draw_mesh(&Mesh {
        vertices: vec![
            corner(-1.0, -1.0),
            corner(1.0, -1.0),
            corner(1.0, 1.0),
            corner(-1.0, 1.0),
        ],
        indices: vec![0, 1, 2, 0, 2, 3],
        texture: Some(src.clone()),
    });
    gl_use_default_material();
}

/// What a look frame's lit passes need to know beyond the list and look:
/// the frame's size in pixels (what the main pass's `gl_FragCoord` divides
/// by to find its pixel in the reflection), whether the spot shadow atlas
/// is drawn, and whether the scene target holds the tone-mapped look's
/// reversible curve.
#[derive(Clone, Copy, Debug)]
struct TargetState {
    size: (u32, u32),
    shadows: bool,
    encode: bool,
}

/// The fragment program's uniform values for one pass: written to a
/// macroquad [`Material`] by [`LitValues::set_on`], or packed for a raw
/// miniquad pipeline by [`LitValues::pack`] — one source for both.
struct LitValues {
    dirs: [Vec4; MAX_DIR_LIGHTS],
    dir_colors: [Vec4; MAX_DIR_LIGHTS],
    points: [Vec4; LOOK_POINT_LIGHTS],
    point_colors: [Vec4; LOOK_POINT_LIGHTS],
    spots: [Vec4; MAX_SPOT_LIGHTS],
    spot_dirs: [Vec4; MAX_SPOT_LIGHTS],
    spot_colors: [Vec4; MAX_SPOT_LIGHTS],
    shadow_spots: [Vec4; MAX_SPOT_LIGHTS],
    counts: Vec4,
    sky: Vec4,
    ground: Vec4,
    up: Vec4,
    eye: Vec4,
    fog_color: Vec4,
    fog_range: Vec4,
    mirror: Vec4,
    mirror_params: Vec4,
    resolution: Vec4,
    spec: Vec4,
    glass: Vec4,
    glow: Vec4,
    shadow: Vec4,
    tone: Vec4,
    haze: Vec4,
    haze_color: Vec4,
    /// Reflection strength, and 1 where finishes are on.
    sheen: Vec4,
    /// The made-up room a metal mirrors: over and under the horizon.
    env_high: Vec4,
    env_low: Vec4,
    /// Grime, edges, variation, scuffs: each one's strength.
    wear: Vec4,
    /// Grime's colour, linear.
    wear_color: Vec4,
    /// The floor's height along up, how high scuffs reach, the patches'
    /// frequency.
    wear_floor: Vec4,
}

impl LitValues {
    /// All zeros: a block of the right shape, for layout tests.
    #[cfg(test)]
    fn empty() -> Self {
        LitValues {
            dirs: [Vec4::ZERO; MAX_DIR_LIGHTS],
            dir_colors: [Vec4::ZERO; MAX_DIR_LIGHTS],
            points: [Vec4::ZERO; LOOK_POINT_LIGHTS],
            point_colors: [Vec4::ZERO; LOOK_POINT_LIGHTS],
            spots: [Vec4::ZERO; MAX_SPOT_LIGHTS],
            spot_dirs: [Vec4::ZERO; MAX_SPOT_LIGHTS],
            spot_colors: [Vec4::ZERO; MAX_SPOT_LIGHTS],
            shadow_spots: [Vec4::ZERO; MAX_SPOT_LIGHTS],
            counts: Vec4::ZERO,
            sky: Vec4::ZERO,
            ground: Vec4::ZERO,
            up: Vec4::ZERO,
            eye: Vec4::ZERO,
            fog_color: Vec4::ZERO,
            fog_range: Vec4::ZERO,
            mirror: Vec4::ZERO,
            mirror_params: Vec4::ZERO,
            resolution: Vec4::ZERO,
            spec: Vec4::ZERO,
            glass: Vec4::ZERO,
            glow: Vec4::ZERO,
            shadow: Vec4::ZERO,
            tone: Vec4::ZERO,
            haze: Vec4::ZERO,
            haze_color: Vec4::ZERO,
            sheen: Vec4::ZERO,
            env_high: Vec4::ZERO,
            env_low: Vec4::ZERO,
            wear: Vec4::ZERO,
            wear_color: Vec4::ZERO,
            wear_floor: Vec4::ZERO,
        }
    }

    fn set_on(&self, material: &Material) {
        material.set_uniform_array("Dirs", &self.dirs[..]);
        material.set_uniform_array("DirColors", &self.dir_colors[..]);
        material.set_uniform_array("Points", &self.points[..]);
        material.set_uniform_array("PointColors", &self.point_colors[..]);
        material.set_uniform_array("Spots", &self.spots[..]);
        material.set_uniform_array("SpotDirs", &self.spot_dirs[..]);
        material.set_uniform_array("SpotColors", &self.spot_colors[..]);
        material.set_uniform_array("ShadowSpots", &self.shadow_spots[..]);
        for (name, value) in self.singles() {
            material.set_uniform(name, value);
        }
    }

    /// The single `vec4`s, in [`lit_uniforms`] order.
    fn singles(&self) -> [(&'static str, Vec4); 23] {
        [
            ("Counts", self.counts),
            ("Sky", self.sky),
            ("Ground", self.ground),
            ("Up", self.up),
            ("Eye", self.eye),
            ("FogColor", self.fog_color),
            ("FogRange", self.fog_range),
            ("Mirror", self.mirror),
            ("MirrorParams", self.mirror_params),
            ("Resolution", self.resolution),
            ("Spec", self.spec),
            ("Glass", self.glass),
            ("Glow", self.glow),
            ("Shadow", self.shadow),
            ("Tone", self.tone),
            ("Haze", self.haze),
            ("HazeColor", self.haze_color),
            ("Sheen", self.sheen),
            ("EnvHigh", self.env_high),
            ("EnvLow", self.env_low),
            ("Wear", self.wear),
            ("WearColor", self.wear_color),
            ("WearFloor", self.wear_floor),
        ]
    }

    /// Append the values in [`lit_uniforms`] order, as miniquad's GL backend
    /// reads a uniform block: each declared uniform in turn, arrays whole.
    fn pack(&self, out: &mut Vec<f32>) {
        let arrays: [&[Vec4]; 8] = [
            &self.dirs,
            &self.dir_colors,
            &self.points,
            &self.point_colors,
            &self.spots,
            &self.spot_dirs,
            &self.spot_colors,
            &self.shadow_spots,
        ];
        for array in arrays {
            for v in array {
                push_vec4(out, *v);
            }
        }
        for (_, v) in self.singles() {
            push_vec4(out, v);
        }
    }

    fn of(lights: &Lights, list: &DrawList, look: &Look, pass: Pass, target: &TargetState) -> Self {
        let size = target.size;
        let (mirror, mirror_params) = match look.mirror {
            Some(m) => {
                let n = Vec3::new(m.normal[0], m.normal[1], m.normal[2]).normalized();
                let (clip, reflect) = match pass {
                    Pass::Mirror => (1.0, 0.0),
                    Pass::Main => (0.0, 1.0),
                };
                (
                    Vec4::new(n.x, n.y, n.z, m.offset),
                    Vec4::new(m.strength, m.band, clip, reflect),
                )
            }
            None => (Vec4::ZERO, Vec4::ZERO),
        };
        let resolution = Vec4::new(size.0 as f32, size.1 as f32, 0.0, 0.0);
        let on = |enabled: bool| if enabled { 1.0 } else { 0.0 };
        let mut dirs = [Vec4::ZERO; MAX_DIR_LIGHTS];
        let mut dir_colors = [Vec4::ZERO; MAX_DIR_LIGHTS];
        for (i, (towards, rgb)) in lights.dirs.iter().enumerate() {
            dirs[i] = Vec4::new(towards.x, towards.y, towards.z, 0.0);
            dir_colors[i] = Vec4::new(rgb[0], rgb[1], rgb[2], 0.0);
        }
        let mut points = [Vec4::ZERO; LOOK_POINT_LIGHTS];
        let mut point_colors = [Vec4::ZERO; LOOK_POINT_LIGHTS];
        for (i, (pos, range, rgb)) in lights.points.iter().enumerate() {
            points[i] = Vec4::new(pos.x, pos.y, pos.z, *range);
            point_colors[i] = Vec4::new(rgb[0], rgb[1], rgb[2], 0.0);
        }
        let mut spots = [Vec4::ZERO; MAX_SPOT_LIGHTS];
        let mut spot_dirs = [Vec4::ZERO; MAX_SPOT_LIGHTS];
        let mut spot_colors = [Vec4::ZERO; MAX_SPOT_LIGHTS];
        for (i, s) in lights.spots.iter().enumerate() {
            let (outer, inner) = scenegraph::spot_cosines(s.cone);
            spots[i] = Vec4::new(s.pos.x, s.pos.y, s.pos.z, s.range);
            spot_dirs[i] = Vec4::new(s.dir.x, s.dir.y, s.dir.z, outer);
            spot_colors[i] = Vec4::new(s.rgb[0], s.rgb[1], s.rgb[2], inner);
        }
        // Each spot's shadow frustum tangent where its tile is drawn (0: none),
        // and the lookup's constants.
        let mut shadow_spots = [Vec4::ZERO; MAX_SPOT_LIGHTS];
        let shadow = match (look.shadows, target.shadows) {
            (Some(sh), true) => {
                for (slot, frame) in shadow_spots.iter_mut().zip(lights.shadow_frames()) {
                    if let Some(f) = frame {
                        *slot = Vec4::new(f.tan_half, 0.0, 0.0, 0.0);
                    }
                }
                let tile = sh.size.max(1) as f32;
                let atlas_texel = 1.0 / (tile * shadow::TILES as f32);
                Vec4::new(
                    sh.softness * atlas_texel,
                    1.0 / tile,
                    sh.bias,
                    sh.normal_bias,
                )
            }
            _ => Vec4::ZERO,
        };
        let tone = Vec4::new(on(target.encode), 0.0, 0.0, 0.0);
        let (haze, haze_color) = match look.haze {
            Some(h) => (
                Vec4::new(h.floor, h.height.max(1e-3), h.density, h.max),
                Vec4::new(
                    srgb_to_lin(h.color[0]),
                    srgb_to_lin(h.color[1]),
                    srgb_to_lin(h.color[2]),
                    0.0,
                ),
            ),
            None => (Vec4::ZERO, Vec4::ZERO),
        };
        let counts = Vec4::new(
            lights.dirs.len() as f32,
            lights.points.len() as f32,
            lights.spots.len() as f32,
            0.0,
        );
        let [sr, sg, sb] = look.ambient.sky;
        let [gr, gg, gb] = look.ambient.ground;
        let up = list.camera.up.normalized();
        let eye = list.camera.eye;
        let (fog_color, fog_range) = match look.fog {
            Some(fog) => (
                Vec4::new(
                    srgb_to_lin(fog.color[0]),
                    srgb_to_lin(fog.color[1]),
                    srgb_to_lin(fog.color[2]),
                    fog.max,
                ),
                Vec4::new(fog.near, fog.far, 1.0, 0.0),
            ),
            None => (Vec4::ZERO, Vec4::ZERO),
        };
        let spec = look.specular.unwrap_or(Specular {
            strength: 0.0,
            shininess: 1.0,
        });
        let glass = look.glass;
        let glow = look.glow;
        let (sheen, env_high, env_low) = match look.sheen {
            Some(s) => {
                let (high, low) = room(lights, &look.ambient);
                (
                    Vec4::new(s.reflection, 1.0, 0.0, 0.0),
                    Vec4::new(high[0], high[1], high[2], 0.0),
                    Vec4::new(low[0], low[1], low[2], 0.0),
                )
            }
            None => (Vec4::ZERO, Vec4::ZERO, Vec4::ZERO),
        };
        let (wear, wear_color, wear_floor) = match look.wear {
            Some(w) => (
                Vec4::new(w.grime, w.edges, w.variation, w.scuffs),
                Vec4::new(
                    srgb_to_lin(w.grime_color[0]),
                    srgb_to_lin(w.grime_color[1]),
                    srgb_to_lin(w.grime_color[2]),
                    0.0,
                ),
                Vec4::new(
                    w.floor,
                    w.scuff_height.max(1e-3),
                    1.0 / w.patch.max(1e-3),
                    0.0,
                ),
            ),
            None => (Vec4::ZERO, Vec4::ZERO, Vec4::ZERO),
        };
        LitValues {
            dirs,
            dir_colors,
            points,
            point_colors,
            spots,
            spot_dirs,
            spot_colors,
            shadow_spots,
            counts,
            sky: Vec4::new(sr, sg, sb, 0.0),
            ground: Vec4::new(gr, gg, gb, 0.0),
            up: Vec4::new(up.x, up.y, up.z, 0.0),
            eye: Vec4::new(eye.x, eye.y, eye.z, 0.0),
            fog_color,
            fog_range,
            mirror,
            mirror_params,
            resolution,
            spec: Vec4::new(spec.strength, spec.shininess.max(1.0), 0.0, 0.0),
            glass: Vec4::new(
                glass.map_or(0.0, |g| g.edge_alpha),
                glass.map_or(1.0, |g| g.falloff),
                on(glass.is_some()),
                0.0,
            ),
            glow: Vec4::new(
                glow.map_or(1.0, |g| g.edge),
                glow.map_or(1.0, |g| g.centre),
                on(glow.is_some()),
                glow.map_or(0.0, |g| g.scatter),
            ),
            shadow,
            tone,
            haze,
            haze_color,
            sheen,
            env_high,
            env_low,
            wear,
            wear_color,
            wear_floor,
        }
    }
}

/// The room a metal mirrors under [`Sheen`], linear: what is over the
/// horizon and what is under it. Nothing is captured — it is made up from
/// what lights the scene: overhead, the lamps (their mean colour's hue, as
/// a ceiling full of them would average) over the ambient sky; underfoot, the
/// ambient ground and a little of the lamps coming back off the floor.
fn room(lights: &Lights, ambient: &Ambient) -> ([f32; 3], [f32; 3]) {
    let lamps = lights
        .dirs
        .iter()
        .map(|(_, rgb)| *rgb)
        .chain(lights.points.iter().map(|(_, _, rgb)| *rgb))
        .chain(lights.spots.iter().map(|s| s.rgb));
    let mut mean = [0.0f32; 3];
    let mut n = 0.0f32;
    for rgb in lamps {
        for c in 0..3 {
            mean[c] += rgb[c];
        }
        n += 1.0;
    }
    // The lamps' colour, not their power: an intensity is tuned to what a
    // lamp throws on a floor metres away, which says nothing of how bright
    // the lamp itself looks in a mirror.
    let peak = mean[0].max(mean[1]).max(mean[2]);
    let hue = mean.map(|c| if n > 0.0 && peak > 0.0 { c / peak } else { 0.0 });
    let high = [0, 1, 2].map(|c| ambient.sky[c] * 2.0 + hue[c] * ROOM_LAMPS);
    let low = [0, 1, 2].map(|c| ambient.ground[c] * 2.0 + hue[c] * ROOM_LAMPS * 0.12);
    (high, low)
}

/// How bright the lamps make the made-up room's ceiling, linear.
const ROOM_LAMPS: f32 = 0.3;

/// The side of the wear's noise texture (`Grain`), texels. A power of two:
/// WebGL1 repeats nothing else. `LIT_FRAGMENT` divides by the same number.
const GRAIN_SIDE: u16 = 64;

/// The wear's noise: [`GRAIN_SIDE`]² RGBA texels, every channel of every
/// texel its own number, the same on every run and every machine (a
/// splitmix-style hash of the texel's index, no clock and no RNG state).
/// Read bilinearly with wrap-around it is value noise with one feature per
/// texel, in four independent channels.
fn grain_pixels() -> Vec<u8> {
    let texels = usize::from(GRAIN_SIDE) * usize::from(GRAIN_SIDE);
    (0..texels * 4)
        .map(|i| {
            let mut x = (i as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            ((x ^ (x >> 31)) >> 56) as u8
        })
        .collect()
}

/// A fragment-lit vertex's `normal.w`: 0 is unlit, 1 lit — and past 1 it
/// carries the surface's finish: roughness in thirtieths, counted round from
/// the default's 18 (so a surface that names no finish is still exactly 1),
/// plus 32 × metalness in thirtieths, plus 1024 where the vertex's `uv` is its
/// wear (`WorldMesh::wear`) rather than a texture coordinate. A whole number
/// under 2¹², so it is exact in a float, and the vertex stage takes it apart
/// again ([`unpack_lit`] is that stage, for tests).
fn lit_code(lit: bool, finish: Finish, worn: bool) -> f32 {
    if !lit {
        return 0.0;
    }
    let step = |v: f32| (if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) } * 30.0).round();
    let rough = (step(finish.roughness) - FINISH_ZERO + 32.0) % 32.0;
    1.0 + rough + 32.0 * step(finish.metallic) + if worn { 1024.0 } else { 0.0 }
}

/// [`Finish::DEFAULT`]'s roughness, in thirtieths: where [`lit_code`]
/// counts roughness from. `LIT_VERTEX` spells the same number.
const FINISH_ZERO: f32 = 18.0;

/// What `LIT_VERTEX` reads back from [`lit_code`]: lit, roughness,
/// metalness, worn.
#[cfg(test)]
fn unpack_lit(w: f32) -> (bool, f32, f32, bool) {
    let mut code = (w - 1.0).max(0.0);
    let worn = ((code + 0.5) / 1024.0).floor();
    code -= worn * 1024.0;
    let metal = ((code + 0.5) / 32.0).floor();
    let rough = (code - metal * 32.0 + FINISH_ZERO) % 32.0;
    (w.min(1.0) > 0.5, rough / 30.0, metal / 30.0, worn > 0.5)
}

/// A `vec4` uniform, as miniquad reads a uniform block: floats in sequence.
/// `f32`s rather than bytes, so the block is float-aligned where miniquad
/// casts the pointer.
fn push_vec4(out: &mut Vec<f32>, v: Vec4) {
    out.extend_from_slice(&v.to_array());
}

/// A draw whose vertices are not all opaque.
fn translucent(draw: &PlanDraw) -> bool {
    draw.vertices.iter().any(|v| v.color[3] < 255)
}

/// How far the nearest point of a node's bounding box (over every draw
/// `push` split it into) is from `eye`. Sorting translucent draws far to
/// near by this puts a shell after what it encloses — a vat's pane after its
/// liquid, since the pane's box contains the liquid's wherever the eye
/// stands beside it — where centroids tie them and bounding spheres of
/// different heights order them either way. It is per node, not per draw:
/// a big mesh's chunks would each sort on a box of their own.
fn distance_from(draws: &[&PlanDraw], eye: Vec3) -> f32 {
    box_gap(bounds(draws.iter().copied()), eye)
}

/// The bounding box over some draws' vertices, `(lo, hi)`.
fn bounds<'a>(draws: impl Iterator<Item = &'a PlanDraw>) -> ([f32; 3], [f32; 3]) {
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for v in draws.flat_map(|d| d.vertices.iter()) {
        let p = v.position.to_array();
        for axis in 0..3 {
            lo[axis] = lo[axis].min(p[axis]);
            hi[axis] = hi[axis].max(p[axis]);
        }
    }
    (lo, hi)
}

/// How far a box's nearest point is from `eye` (0 inside it).
fn box_gap((lo, hi): ([f32; 3], [f32; 3]), eye: Vec3) -> f32 {
    let e = [eye.x, eye.y, eye.z];
    let gap = |axis: usize| (lo[axis] - e[axis]).max(e[axis] - hi[axis]).max(0.0);
    Vec3::new(gap(0), gap(1), gap(2)).length()
}

/// The order a look submits draws in: opaque ones in plan order, then the
/// see-through ones (`clear[i]`) far to near by their node's `distance`,
/// a node's draws together, in plan order. Each entry is `(index, clear)`.
fn draw_order<'a>(
    names: &[&'a str],
    clear: &[bool],
    mut distance: impl FnMut(&'a str) -> f32,
) -> Vec<(usize, bool)> {
    let (opaque, mut see_through): (Vec<_>, Vec<_>) = (0..names.len())
        .map(|i| (i, clear[i]))
        .partition(|(_, t)| !t);
    let mut keys: HashMap<&str, f32> = HashMap::new();
    for (index, _) in &see_through {
        let name = names[*index];
        if !keys.contains_key(name) {
            keys.insert(name, distance(name));
        }
    }
    see_through.sort_by(|a, b| {
        let ka = keys[names[a.0]];
        let kb = keys[names[b.0]];
        kb.total_cmp(&ka).then(a.0.cmp(&b.0))
    });
    opaque.into_iter().chain(see_through).collect()
}

/// Where a look's frame draws its geometry from.
enum FrameGeometry {
    /// [`Renderer`]'s resident buffers, and — when `dynamic` — its streamed
    /// ones, sorted in with them.
    Resident { dynamic: bool },
    /// This frame's plan (the dynamic list's draws, then the static one's),
    /// through macroquad's batch.
    Batched(Plan),
}

impl Plan {
    /// A dynamic list's plan and its static list's as one frame's: the
    /// dynamic opaque draws, the static plan, then the dynamic translucent
    /// draws ([`Renderer::draw_layers_look`] says why).
    fn layered(dynamic: Plan, still: Plan) -> Plan {
        let (clear, opaque): (Vec<_>, Vec<_>) = dynamic.draws.into_iter().partition(translucent);
        Plan {
            draws: opaque.into_iter().chain(still.draws).chain(clear).collect(),
            quads: dynamic.quads + still.quads,
            meshes: dynamic.meshes + still.meshes,
            labels: dynamic.labels + still.labels,
        }
    }
}

/// What every scene pass of one look frame shares.
struct Frame<'a> {
    images: &'a Images,
    fonts: &'a Fonts,
    lighting: Lighting,
}

/// A room's draw calls in one pass, and what they are lit by.
struct RoomCalls {
    opaque: Vec<resident::Call>,
    sorted: Vec<resident::Call>,
    /// The programs' whole uniform blocks.
    lit: Vec<f32>,
    msdf: Vec<f32>,
    reflection: macroquad::miniquad::TextureId,
    shadows: macroquad::miniquad::TextureId,
    window: Window,
}

impl RoomCalls {
    fn segment<'a>(&'a self, room: usize, calls: &'a [resident::Call]) -> resident::Segment<'a> {
        resident::Segment {
            room,
            calls,
            lit: &self.lit,
            msdf: &self.msdf,
            reflection: self.reflection,
            shadows: self.shadows,
            window: self.window,
        }
    }
}

/// The spot shadow atlas ([`Shadows`]) and what it was drawn from.
struct ShadowAtlas {
    target: RenderTarget,
    /// One tile's side, pixels.
    size: u32,
    /// The [`DrawList::geometry`] it was drawn from (which covers the lamps).
    geometry: u64,
    /// Bound for a caster without a texture.
    white: Texture2D,
}

impl ShadowAtlas {
    fn new(size: u32) -> Self {
        let side = size * shadow::TILES;
        let target = render_target_ex(
            side,
            side,
            RenderTargetParams {
                sample_count: 1,
                depth: true,
            },
        );
        // Packed distances do not interpolate.
        target.texture.set_filter(FilterMode::Nearest);
        ShadowAtlas {
            target,
            size,
            geometry: 0,
            white: Texture2D::from_rgba8(1, 1, &[255; 4]),
        }
    }
}

/// What a room's spot shadow atlas is to this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AtlasState {
    /// None: the look casts no shadows, or nothing here can.
    Off,
    /// Drawn by an earlier frame, and still this list's.
    Held,
    /// Drawn this frame.
    Baked,
}

/// The last time the shadow atlas was drawn: what went into it and the CPU
/// it took to record (the GPU's share lands in that frame's wall time).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShadowBake {
    /// Spots with a tile.
    pub spots: u32,
    /// Draws that cast, and their triangles; each is drawn once per spot.
    pub casters: u32,
    pub tris: u32,
    /// One tile's side, pixels.
    pub size: u32,
    /// CPU µs to record it, including a temporary upload under `batched`.
    pub us: u64,
}

/// GPU-side caches across frames: image textures, font atlases, programs.
/// Create once; [`Renderer::new`] makes no GL calls.
#[derive(Default)]
pub struct Renderer {
    images: HashMap<String, CachedImage>,
    /// Atlas texture and the glyph count it was uploaded at.
    atlases: HashMap<String, (Texture2D, usize)>,
    programs: Option<Programs>,
    look_programs: Option<LookPrograms>,
    post: Option<PostTargets>,
    last: SubmitStats,
    /// The raw pipelines for resident geometry: `None` until first tried,
    /// `Some(None)` where they would not build.
    resident_programs: Option<Option<resident::Programs>>,
    /// What each room of the last look frame keeps, by [`Room::id`].
    rooms: HashMap<u64, RoomCache>,
    /// This frame's GL draw calls and indices so far, over its passes.
    calls: u32,
    drawn_indices: u32,
    /// The shadow pass's raw pipeline: `None` until first tried, `Some(None)`
    /// where it would not build.
    shadow_program: Option<Option<macroquad::miniquad::Pipeline>>,
    /// Draw a fragment-lit look through macroquad's batch, re-uploading the
    /// geometry every pass, instead of from resident buffers — for comparing
    /// the two, in pictures and in `--bench` numbers.
    pub batched: bool,
}

/// What a look's frame submitted (`Renderer::last_stats`), dump-shaped like
/// the wgpu backend's `submit`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubmitStats {
    pub draws: u32,
    pub verts: u32,
    pub indices: u32,
    /// Draws drawn sorted, after the opaque ones.
    pub translucent: u32,
    /// Scene passes recorded: 1, or 2 with the mirror's reflection.
    pub passes: u32,
    /// CPU phases, µs, in order (`plan`, `mirror`, `scene`, `post`).
    pub phases: Vec<(&'static str, u64)>,
    /// The geometry was drawn from GPU-resident buffers rather than
    /// re-uploaded through macroquad's batch.
    pub resident: bool,
    /// Draws uploaded this frame: the whole plan when the geometry changed
    /// (or every frame through the batch), else 0 — plus the dynamic set's
    /// draws whenever it changed.
    pub uploaded: u32,
    /// Vertices uploaded this frame, by the same rule.
    pub uploaded_verts: u32,
    /// Of `draws` and `verts`, the dynamic list's
    /// ([`Renderer::draw_layers_look`]): what streams when it moves.
    pub dynamic: u32,
    pub dynamic_verts: u32,
    /// GL draw calls issued over every scene pass, and the indices they
    /// drew: neighbouring draws share a call, and a pass leaves out what it
    /// cannot see. 0 through macroquad's batch, which makes its own.
    pub calls: u32,
    pub drawn_indices: u32,
    /// The frame's size in pixels: the scene target's.
    pub frame: (u32, u32),
    /// The spot shadow atlas's last drawing, while the look has shadows.
    pub shadow: Option<ShadowBake>,
}

impl SubmitStats {
    fn of(plan: &Plan) -> Self {
        let verts = plan.draws.iter().map(|d| d.vertices.len() as u32).sum();
        SubmitStats {
            draws: plan.draws.len() as u32,
            verts,
            indices: plan.draws.iter().map(|d| d.indices.len() as u32).sum(),
            translucent: plan.draws.iter().filter(|d| translucent(d)).count() as u32,
            passes: 1,
            phases: Vec::new(),
            resident: false,
            uploaded: plan.draws.len() as u32,
            uploaded_verts: verts,
            dynamic: 0,
            dynamic_verts: 0,
            calls: 0,
            drawn_indices: 0,
            frame: (0, 0),
            shadow: None,
        }
    }

    /// Count another room of the same frame in with these.
    fn gather(&mut self, room: &SubmitStats) {
        self.draws += room.draws;
        self.verts += room.verts;
        self.indices += room.indices;
        self.translucent += room.translucent;
        self.uploaded += room.uploaded;
        self.uploaded_verts += room.uploaded_verts;
        self.dynamic += room.dynamic;
        self.dynamic_verts += room.dynamic_verts;
        self.resident &= room.resident;
    }

    /// These stats with a dynamic set's drawn in as well.
    fn with_dynamic(mut self, dynamic: &SubmitStats) -> Self {
        self.draws += dynamic.draws;
        self.verts += dynamic.verts;
        self.indices += dynamic.indices;
        self.translucent += dynamic.translucent;
        self.dynamic = dynamic.draws;
        self.dynamic_verts = dynamic.verts;
        self
    }

    /// The `submit` section of a [`scenegraph::Perf`] dump. Every pass
    /// draws the whole plan; `geo=rebuild` re-uploads it on each,
    /// `geo=resident` only when `uploaded` says so. `dynamic=` is the
    /// dynamic list's share of the draws, `dynamic_verts=` of the vertices.
    /// `frame=` is the scene target's size. From resident buffers an `issued`
    /// line follows: the GL draw calls made over every pass and the indices
    /// they drew, after joining and culling. With shadows a `shadow` line
    /// follows: the atlas's last drawing (`spots= casters= tris= size=` and
    /// the CPU `us=` to record it).
    pub fn dump(&self) -> String {
        let mut out = format!(
            "submit\ndraws={} verts={} idx={} translucent={} passes={} frame={}x{} geo={} \
             uploaded={} uploaded_verts={} dynamic={} dynamic_verts={}\n",
            self.draws,
            self.verts,
            self.indices,
            self.translucent,
            self.passes,
            self.frame.0,
            self.frame.1,
            if self.resident { "resident" } else { "rebuild" },
            self.uploaded,
            self.uploaded_verts,
            self.dynamic,
            self.dynamic_verts,
        );
        if self.calls > 0 {
            out.push_str(&format!(
                "issued calls={} idx={}\n",
                self.calls, self.drawn_indices
            ));
        }
        if let Some(s) = &self.shadow {
            out.push_str(&format!(
                "shadow spots={} casters={} tris={} size={} us={}\n",
                s.spots, s.casters, s.tris, s.size, s.us
            ));
        }
        out
    }
}

impl Renderer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Draw `list` into `target` (or the window) with its own camera, at
    /// `aspect` (target width / height). Clears colour and depth first when
    /// `clear` is given. The camera state is saved and restored. A target
    /// needs a depth attachment (`render_target_ex` with `depth: true` and
    /// `sample_count: 0` for WebGL1) and draws upright with `flip_y: true`.
    pub fn draw_list_to(
        &mut self,
        list: &DrawList,
        images: &Images,
        fonts: &Fonts,
        target: Option<&RenderTarget>,
        aspect: f32,
        clear: Option<Color>,
    ) {
        let plan = plan(list, fonts);
        self.draw_plan_to(&plan, list, images, fonts, target, aspect, clear);
    }

    /// [`Self::draw_list_to`] with a plan already built (for a census).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_plan_to(
        &mut self,
        plan: &Plan,
        list: &DrawList,
        images: &Images,
        fonts: &Fonts,
        target: Option<&RenderTarget>,
        aspect: f32,
        clear: Option<Color>,
    ) {
        push_camera_state();
        set_camera(&ListCamera {
            matrix: view_proj_glam(list, aspect),
            pass: target.map(|t| t.render_pass.clone()),
        });
        if let Some(c) = clear {
            clear_background(c);
        }
        self.submit(plan, fonts, Source::Images(images));
        pop_camera_state();
    }

    /// Draw `list` with a [`Look`]. [`Look::plain`] is exactly
    /// [`Self::draw_list_to`]. A look with post renders into its own target
    /// at the frame's size (the target's, or the window's) and composites
    /// into `target`; `clear` clears that scene target.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_list_look(
        &mut self,
        list: &DrawList,
        images: &Images,
        fonts: &Fonts,
        target: Option<&RenderTarget>,
        aspect: f32,
        clear: Option<Color>,
        look: &Look,
    ) {
        self.draw_layers_look(list, None, images, fonts, target, aspect, clear, look);
    }

    /// [`Self::draw_list_look`] of a static list and a dynamic one drawn as
    /// one frame (`Scene::draw_list_layer`). The static list stays resident,
    /// re-uploaded only when its fingerprint changes; the dynamic one is
    /// planned every frame and streamed whenever its own fingerprint moves.
    /// The sequence is the dynamic opaque draws, the static plan, then the
    /// dynamic translucent draws. Opaque dynamic first: where two surfaces
    /// tie in depth the later wins, and a dynamic quad (a screen in its
    /// bezel) keeps the place a whole list gives it, quads before meshes.
    /// Translucent dynamic last: a look that does not sort draws them in
    /// sequence, writing depth, so they go after what they are seen over.
    /// A look that sorts takes the translucent draws of both lists far to
    /// near together. The frame is lit by the static list's lamps and seen
    /// through its camera.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_layers_look(
        &mut self,
        list: &DrawList,
        dynamic: Option<&DrawList>,
        images: &Images,
        fonts: &Fonts,
        target: Option<&RenderTarget>,
        aspect: f32,
        clear: Option<Color>,
        look: &Look,
    ) {
        if *look == Look::plain() {
            match dynamic {
                None => self.draw_list_to(list, images, fonts, target, aspect, clear),
                Some(dynamic) => {
                    let plan = Plan::layered(plan(dynamic, fonts), plan(list, fonts));
                    self.draw_plan_to(&plan, list, images, fonts, target, aspect, clear);
                }
            }
            return;
        }
        let room = Room {
            id: 0,
            list,
            dynamic,
            look,
            portal: None,
        };
        self.draw_rooms_look(&[room], images, fonts, target, aspect, clear, look, None);
    }

    /// Draw several lists as one frame, each lit by its own lamps and look
    /// ([`Room`]), under one `look` for what a frame has one of. Every
    /// room's opaque draws go first, then the translucent ones, a room at a
    /// time in the order given: list the far rooms first. `clip` narrows the
    /// depths the frame sees; every room's camera must be the one eye, in
    /// the room's own coordinates. Where the fragment programs do not build
    /// the rooms draw one after another, without their portals.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_rooms_look(
        &mut self,
        rooms: &[Room<'_>],
        images: &Images,
        fonts: &Fonts,
        target: Option<&RenderTarget>,
        aspect: f32,
        clear: Option<Color>,
        look: &Look,
        clip: Option<Clip>,
    ) {
        let programs = self.look_programs.get_or_insert_with(LookPrograms::build);
        let lighting = match (look.lighting, &programs.lit, &programs.lit_translucent) {
            (Lighting::Fragment, Some(_), Some(_)) => Lighting::Fragment,
            _ => Lighting::Vertex,
        };
        let mirrors = lighting == Lighting::Fragment
            && programs.mirror.is_some()
            && programs.mirror_translucent.is_some();
        let post = match (&programs.bright, &programs.blur, &programs.composite) {
            (Some(b), Some(l), Some(c)) if look.has_post() => {
                Some((b.clone(), l.clone(), c.clone()))
            }
            _ => None,
        };
        // The window's size in pixels, not points: on a high-DPI window
        // `screen_width` is points, and a scene target that size was
        // upscaled onto the window — half the resolution, every edge soft
        // and crawling as the view moved.
        let (w, h) = match target {
            Some(t) => (t.texture.width() as u32, t.texture.height() as u32),
            None => {
                let dpi = screen_dpi_scale();
                (
                    (screen_width() * dpi).round() as u32,
                    (screen_height() * dpi).round() as u32,
                )
            }
        };
        // The scene target keeps light past white for the tone curve: only
        // where the composite will undo it, and only what the fragment
        // programs write.
        let encode = lighting == Lighting::Fragment && look.tone.is_some() && post.is_some();
        if let Some(m) = &programs.msdf {
            m.set_uniform(
                "Encode",
                Vec4::new(if encode { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0),
            );
        }
        // What a clear writes into a target the composite decodes.
        let clear = match (clear, encode) {
            (Some(c), true) => Some(Color::new(
                encode_srgb(c.r),
                encode_srgb(c.g),
                encode_srgb(c.b),
                c.a,
            )),
            (c, _) => c,
        };
        let clock = scenegraph::Stopwatch::start();
        let mut phases: Vec<(&'static str, u64)> = Vec::new();
        // macroquad records draws and flushes them when the pass changes, so
        // without a flush here the scene's vertex upload and GL calls land in
        // whichever phase switches pass next (`post`, measured: 10–15 ms that
        // were the scene's). Flushing at each mark is the flush the pass
        // change would do anyway, moved to the boundary, so each phase owns
        // its own submit.
        let mark = |name: &'static str, phases: &mut Vec<(&'static str, u64)>| {
            // SAFETY: flushes macroquad's own pending batches on its own
            // context, on the render thread, between draws — no GL state is
            // held across it.
            unsafe { get_internal_gl() }.flush();
            let now = clock.us();
            let before: u64 = phases.iter().map(|(_, us)| us).sum();
            phases.push((name, now.saturating_sub(before)));
        };
        // What each room kept from the last frame it was in; a room this one
        // leaves out lets its buffers go.
        let mut held = std::mem::take(&mut self.rooms);
        let mut views: Vec<View> = rooms
            .iter()
            .map(|room| {
                let matrix = rooms::view_proj(room.list, aspect, clip);
                View {
                    room: *room,
                    cache: held.remove(&room.id).unwrap_or_default(),
                    lights: (lighting == Lighting::Fragment).then(|| {
                        Lights::of_up_to(room.list, room.look.point_lights.min(LOOK_POINT_LIGHTS))
                    }),
                    geometry: FrameGeometry::Batched(Plan::default()),
                    matrix,
                    window: Window::of(room.portal, &matrix, (w, h)),
                    target: TargetState {
                        size: (w, h),
                        shadows: false,
                        encode,
                    },
                    seen: None,
                }
            })
            .collect();
        for cache in held.into_values() {
            // SAFETY: macroquad's own context, on the render thread, between
            // passes, with no other borrow of it held.
            cache.release(unsafe { get_internal_gl() }.quad_context);
        }
        self.calls = 0;
        self.drawn_indices = 0;
        // Fragment-lit geometry draws from resident buffers, re-uploaded only
        // when the list's geometry changes; otherwise (vertex lighting, a
        // backend the raw programs will not build on, or `batched`) the plan
        // goes through macroquad's batch, re-uploaded every pass.
        let mut stats = SubmitStats::of(&Plan::default());
        stats.resident = true;
        stats.frame = (w, h);
        let visible = |view: &View| view.window != Window::Hidden;
        for view in views.iter_mut().filter(|v| visible(v)) {
            stats.gather(&self.ensure_geometry(view, fonts, lighting));
        }
        mark("plan", &mut phases);
        // The spot shadow atlases: each drawn when its static list's geometry
        // (and so its lamps) changes, reused every other frame.
        let mut any_baked = false;
        for view in views.iter_mut().filter(|v| visible(v)) {
            let atlas = self.ensure_shadows(view, fonts, images);
            view.target.shadows = atlas != AtlasState::Off;
            any_baked |= atlas == AtlasState::Baked;
            if view.target.shadows && stats.shadow.is_none() {
                stats.shadow = view.cache.shadow_bake.clone();
            }
        }
        if any_baked {
            mark("shadow", &mut phases);
        }
        let frame = Frame {
            images,
            fonts,
            lighting,
        };

        push_camera_state();
        let mut any_mirrored = false;
        for view in views.iter_mut().filter(|v| mirrors && visible(v)) {
            let Some(m) = view.room.look.mirror else {
                view.cache.reflection = None;
                continue;
            };
            // The room in the mirror, seen from the same eye: everything
            // above the plane, reflected through it.
            let reflection_target = match view.cache.reflection.take() {
                Some((t, size)) if size == (w, h) => t,
                _ => reflection_target(w, h),
            };
            let mirrored_matrix = view.matrix * reflection(m.normal, m.offset);
            set_camera(&ListCamera {
                matrix: mirrored_matrix,
                pass: Some(reflection_target.render_pass.clone()),
            });
            clear_background(clear.unwrap_or(Color::new(0.0, 0.0, 0.0, 0.0)));
            self.scene_pass(
                std::slice::from_mut(view),
                &frame,
                Pass::Mirror,
                Some(&reflection_target),
            );
            view.seen = Some(reflection_target.texture.clone());
            view.cache.reflection = Some((reflection_target, (w, h)));
            stats.passes += 1;
            any_mirrored = true;
        }
        if any_mirrored {
            mark("mirror", &mut phases);
        }

        let targets = post.is_some().then(|| match &self.post {
            Some(t) if t.w == w && t.h == h && t.msaa == look.msaa => t.clone(),
            _ => {
                let fresh = PostTargets::new(w, h, look.msaa);
                self.post = Some(fresh.clone());
                fresh
            }
        });
        // The rooms' one target: the post chain's, or the caller's.
        let into = targets.as_ref().map(|t| &t.scene).or(target);
        set_camera(&ListCamera {
            matrix: views.first().map_or(GMat4::IDENTITY, |v| v.matrix),
            pass: into.map(|t| t.render_pass.clone()),
        });
        match (clear, &targets) {
            (Some(c), _) => clear_background(c),
            (None, Some(_)) => clear_background(Color::new(0.0, 0.0, 0.0, 0.0)),
            (None, None) => {}
        }
        self.scene_pass(&mut views, &frame, Pass::Main, into);
        mark("scene", &mut phases);
        self.rooms = views.into_iter().map(|v| (v.room.id, v.cache)).collect();

        let (Some((bright, blur, composite)), Some(targets)) = (post, targets) else {
            pop_camera_state();
            stats.calls = self.calls;
            stats.drawn_indices = self.drawn_indices;
            stats.phases = phases;
            self.last = stats;
            return;
        };

        let intensity = match look.bloom {
            Some(b) => {
                let decode = if encode { 1.0 } else { 0.0 };
                bright.set_uniform("Params", Vec4::new(b.threshold, b.knee, decode, 0.0));
                post_pass(&bright, &targets.scene.texture, Some(&targets.half_a));
                // Nine taps reach four steps each way: a step is a quarter of
                // the radius, in half-resolution pixels.
                let (hw, hh) = ((w / 2).max(1) as f32, (h / 2).max(1) as f32);
                let step = (b.radius * hh / 4.0).max(0.5);
                // Issue the queued pass before turning the next one.
                let settle = || match b.spread {
                    BloomSpread::Across => {}
                    // SAFETY: macroquad's own context on the render thread,
                    // with no other borrow of it held.
                    BloomSpread::Round => unsafe { get_internal_gl() }.flush(),
                };
                for _ in 0..2 {
                    settle();
                    blur.set_uniform("Step", Vec4::new(step / hw, 0.0, 0.0, 0.0));
                    post_pass(&blur, &targets.half_a.texture, Some(&targets.half_b));
                    settle();
                    blur.set_uniform("Step", Vec4::new(0.0, step / hh, 0.0, 0.0));
                    post_pass(&blur, &targets.half_b.texture, Some(&targets.half_a));
                }
                b.intensity
            }
            None => 0.0,
        };
        composite.set_uniform("BloomParams", Vec4::new(intensity, 0.0, 0.0, 0.0));
        let g = look.grade;
        composite.set_uniform(
            "Grade",
            Vec4::new(g.exposure, g.contrast, g.saturation, g.vignette),
        );
        composite.set_uniform(
            "Tone",
            Vec4::new(
                if encode { 1.0 } else { 0.0 },
                if look.tone.is_some() { 1.0 } else { 0.0 },
                look.tone.map_or(1.0, |t| t.exposure),
                match look.tone.map(|t| t.curve) {
                    Some(ToneCurve::AgxPunchy) => 1.0,
                    Some(ToneCurve::Aces) | None => 0.0,
                },
            ),
        );
        composite.set_texture("Bloom", targets.half_a.texture.clone());
        post_pass(&composite, &targets.scene.texture, target);
        mark("post", &mut phases);
        pop_camera_state();
        stats.calls = self.calls;
        stats.drawn_indices = self.drawn_indices;
        stats.phases = phases;
        self.last = stats;
    }

    /// What the last [`Self::draw_list_look`] submitted and what its CPU
    /// phases cost. Each phase is flushed at its end, so a phase's time is
    /// the CPU's share of it: building the plan, then uploading and issuing
    /// each pass's draws. GPU execution is asynchronous and shows up only in
    /// the frame's wall time (the swap waits on it).
    pub fn last_stats(&self) -> &SubmitStats {
        &self.last
    }

    /// Ready a room's geometry to draw from, and say what it submits.
    fn ensure_geometry(
        &mut self,
        view: &mut View,
        fonts: &Fonts,
        lighting: Lighting,
    ) -> SubmitStats {
        let (list, dynamic) = (view.room.list, view.room.dynamic);
        view.cache.sorted_fresh = false;
        let uploaded = match view.lights {
            Some(_) => self.ensure_resident(&mut view.cache, list, fonts),
            None => None,
        };
        if let (Some((draws, verts)), Some(resident)) = (uploaded, &view.cache.resident) {
            let mut stats = resident.stats.clone();
            stats.uploaded = draws;
            stats.uploaded_verts = verts;
            if let Some(dynamic) = dynamic {
                let streamed = view.cache.streamed.get_or_insert_with(Default::default);
                let sent = Self::ensure_streamed(streamed, dynamic, fonts);
                stats = stats.with_dynamic(&streamed.stats);
                if sent > 0 {
                    stats.uploaded += streamed.stats.draws;
                    stats.uploaded_verts += sent;
                }
            }
            view.geometry = FrameGeometry::Resident {
                dynamic: dynamic.is_some(),
            };
            return stats;
        }
        let mut plan = plan_with(list, fonts, lighting);
        let mut stats = SubmitStats::of(&plan);
        if let Some(dynamic) = dynamic {
            let moving = plan_with(dynamic, fonts, lighting);
            let of = SubmitStats::of(&moving);
            plan = Plan::layered(moving, plan);
            stats = SubmitStats::of(&plan);
            stats.dynamic = of.draws;
            stats.dynamic_verts = of.verts;
        }
        view.geometry = FrameGeometry::Batched(plan);
        stats
    }

    /// Stream `dynamic`'s fragment-lit plan, unless the pages already hold
    /// its geometry. The vertices sent (0 when they did). Call after
    /// [`Self::ensure_resident`] said resident drawing is on.
    fn ensure_streamed(
        streamed: &mut resident::Streamed,
        dynamic: &DrawList,
        fonts: &Fonts,
    ) -> u32 {
        if streamed.geometry == Some(dynamic.geometry) {
            return 0;
        }
        let plan = plan_with(dynamic, fonts, Lighting::Fragment);
        // SAFETY: macroquad's own context, on the render thread, between
        // passes, with no other borrow of it held.
        let gl = unsafe { get_internal_gl() };
        streamed.upload(gl.quad_context, dynamic.geometry, &plan)
    }

    /// Keep `list`'s fragment-lit plan resident. `Some((draws, vertices))`
    /// uploaded — 0 when the geometry was already up — or `None` where
    /// resident drawing is off (`batched`) or its programs would not build.
    fn ensure_resident(
        &mut self,
        cache: &mut RoomCache,
        list: &DrawList,
        fonts: &Fonts,
    ) -> Option<(u32, u32)> {
        if self.batched {
            return None;
        }
        // SAFETY (each `get_internal_gl` here): macroquad's own context, on
        // the render thread, with nothing pending — the caller is between
        // passes and holds no other borrow of it.
        let programs = self.resident_programs.get_or_insert_with(|| {
            resident::Programs::build(unsafe { get_internal_gl() }.quad_context)
        });
        programs.as_ref()?;
        if cache
            .resident
            .as_ref()
            .is_some_and(|r| r.geometry == list.geometry)
        {
            return Some((0, 0));
        }
        let plan = plan_with(list, fonts, Lighting::Fragment);
        let gl = unsafe { get_internal_gl() };
        if let Some(old) = cache.resident.take() {
            old.release(gl.quad_context);
        }
        let fresh = resident::Resident::upload(gl.quad_context, list.geometry, &plan);
        let uploaded = (fresh.draws.len() as u32, fresh.stats.verts);
        cache.resident = Some(fresh);
        Some(uploaded)
    }

    /// Keep the spot shadow atlas drawn for `list`: redrawn only when the
    /// list's geometry fingerprint (which covers its lamps) or the tile size
    /// changes. The casters are the resident draws that cast; under `batched`
    /// the static plan is uploaded for the drawing and released after it.
    fn ensure_shadows(&mut self, view: &mut View, fonts: &Fonts, images: &Images) -> AtlasState {
        let (list, cache) = (view.room.list, &mut view.cache);
        let (Some(sh), Some(lights)) = (view.room.look.shadows, &view.lights) else {
            return AtlasState::Off;
        };
        let frames = lights.shadow_frames();
        if frames.iter().all(Option::is_none) {
            return AtlasState::Off;
        }
        let size = sh.size.clamp(64, 2048);
        if cache
            .shadows
            .as_ref()
            .is_some_and(|a| a.geometry == list.geometry && a.size == size)
        {
            return AtlasState::Held;
        }
        // SAFETY (each `get_internal_gl` here): macroquad's own context, on
        // the render thread, between passes, with no other borrow of it held.
        let pipeline = *self
            .shadow_program
            .get_or_insert_with(|| shadow::build(unsafe { get_internal_gl() }.quad_context));
        let Some(pipeline) = pipeline else {
            return AtlasState::Off;
        };
        let clock = scenegraph::Stopwatch::start();
        let mut atlas = match cache.shadows.take() {
            Some(a) if a.size == size => a,
            _ => ShadowAtlas::new(size),
        };
        let held = cache
            .resident
            .as_ref()
            .is_some_and(|r| r.geometry == list.geometry);
        let temporary = (!held).then(|| {
            let plan = plan_with(list, fonts, Lighting::Fragment);
            resident::Resident::upload(
                unsafe { get_internal_gl() }.quad_context,
                list.geometry,
                &plan,
            )
        });
        let source = match &temporary {
            Some(t) => t,
            None => cache.resident.as_ref().expect("held"),
        };
        let casting: Vec<(Option<String>, shadow::Caster)> = source
            .draws
            .iter()
            .filter(|d| d.casts)
            .map(|d| {
                (
                    d.key.clone(),
                    shadow::Caster {
                        vertices: d.vertices,
                        indices: d.indices,
                        first: d.first,
                        count: d.count,
                        texture: atlas.white.raw_miniquad_id(),
                    },
                )
            })
            .collect();
        let casters: Vec<shadow::Caster> = casting
            .into_iter()
            .map(|(key, mut c)| {
                if let Some(t) = key.and_then(|k| self.image_texture(&k, images)) {
                    c.texture = t.raw_miniquad_id();
                }
                c
            })
            .collect();
        let mut gl = unsafe { get_internal_gl() };
        gl.flush();
        shadow::record(
            gl.quad_context,
            &pipeline,
            atlas.target.render_pass.raw_miniquad_id(),
            size,
            &frames,
            &casters,
        );
        if let Some(t) = temporary {
            t.release(gl.quad_context);
        }
        atlas.geometry = list.geometry;
        cache.shadow_bake = Some(ShadowBake {
            spots: frames.iter().flatten().count() as u32,
            casters: casters.len() as u32,
            tris: casters.iter().map(|c| c.count as u32 / 3).sum(),
            size,
            us: clock.us(),
        });
        cache.shadows = Some(atlas);
        AtlasState::Baked
    }

    /// One scene pass — a room's reflection or the whole frame — into
    /// `target` (the window when `None`), which the caller has set as the
    /// camera's pass and cleared. Rooms on resident buffers go in one raw
    /// pass, every room's opaque calls before any room's sorted ones.
    fn scene_pass(
        &mut self,
        views: &mut [View],
        frame: &Frame<'_>,
        pass: Pass,
        target: Option<&RenderTarget>,
    ) {
        let mut ready: Vec<RoomCalls> = Vec::new();
        for view in views.iter_mut().filter(|v| v.window != Window::Hidden) {
            match &view.geometry {
                FrameGeometry::Batched(_) => self.submit_view(view, frame, pass, target),
                FrameGeometry::Resident { .. } => {
                    ready.extend(self.room_calls(view, frame, pass));
                }
            }
        }
        let Some(Some(programs)) = self.resident_programs else {
            return;
        };
        if ready.is_empty() {
            return;
        }
        let segments: Vec<resident::Segment> = ready
            .iter()
            .enumerate()
            .map(|(room, r)| r.segment(room, &r.opaque))
            .chain(
                ready
                    .iter()
                    .enumerate()
                    .map(|(room, r)| r.segment(room, &r.sorted)),
            )
            .filter(|s| !s.calls.is_empty())
            .collect();
        // SAFETY: macroquad's own context on the render thread. The flush
        // records anything macroquad still holds for this pass (its clear
        // is immediate) so the raw draws land after it.
        let mut gl = unsafe { get_internal_gl() };
        gl.flush();
        resident::record(
            gl.quad_context,
            &programs,
            target.map(|t| t.render_pass.raw_miniquad_id()),
            &segments,
        );
        for call in segments.iter().flat_map(|s| s.calls) {
            self.calls += 1;
            self.drawn_indices += call.count as u32;
        }
    }

    /// A room's pass through macroquad's batch, flushed before the next
    /// room changes the programs' lamps.
    fn submit_view(
        &mut self,
        view: &View,
        frame: &Frame<'_>,
        pass: Pass,
        target: Option<&RenderTarget>,
    ) {
        let FrameGeometry::Batched(plan) = &view.geometry else {
            return;
        };
        let (list, look) = (view.room.list, view.room.look);
        if let (Some(lights), Some(programs)) = (&view.lights, &self.look_programs) {
            let materials = match pass {
                Pass::Main => [&programs.lit, &programs.lit_translucent],
                Pass::Mirror => [&programs.mirror, &programs.mirror_translucent],
            };
            for material in materials.into_iter().flatten() {
                LitValues::of(lights, list, look, pass, &view.target).set_on(material);
                if let Some(atlas) = view.cache.shadows.as_ref().filter(|_| view.target.shadows) {
                    material.set_texture("ShadowMap", atlas.target.texture.clone());
                }
                if let (Pass::Main, Some(seen)) = (pass, &view.seen) {
                    material.set_texture("Reflection", seen.clone());
                }
            }
        }
        let matrix = match (pass, look.mirror) {
            (Pass::Mirror, Some(m)) => view.matrix * reflection(m.normal, m.offset),
            _ => view.matrix,
        };
        set_camera(&ListCamera {
            matrix,
            pass: target.map(|t| t.render_pass.clone()),
        });
        self.submit_look(
            plan,
            frame.fonts,
            frame.images,
            frame.lighting,
            look,
            list.camera.eye,
            pass,
        );
        // SAFETY: flushes macroquad's own pending batches on its own
        // context, on the render thread.
        unsafe { get_internal_gl() }.flush();
    }

    /// The draw calls a room on resident buffers makes in a pass, and the
    /// uniforms they are lit by.
    fn room_calls(&mut self, view: &mut View, frame: &Frame<'_>, pass: Pass) -> Option<RoomCalls> {
        // Resident geometry is only uploaded for fragment lighting.
        let lights = view.lights.as_ref()?;
        let Some(Some(programs)) = self.resident_programs else {
            return None;
        };
        let (list, look) = (view.room.list, view.room.look);
        let matrix = match (pass, look.mirror) {
            (Pass::Mirror, Some(m)) => view.matrix * reflection(m.normal, m.offset),
            _ => view.matrix,
        };
        let eye = list.camera.eye;
        let RoomCache {
            resident,
            streamed,
            sorted,
            sorted_fresh,
            shadows,
            ..
        } = &mut view.cache;
        let resident = resident.as_ref()?;
        let streamed = streamed
            .as_ref()
            .filter(|_| matches!(view.geometry, FrameGeometry::Resident { dynamic: true }));
        // One sequence to order, as `Plan::layered` lays it out: dynamic
        // opaque, static, dynamic translucent.
        let moving = || streamed.iter().flat_map(|s| s.draws.iter());
        let draws: Vec<&resident::Draw> = moving()
            .filter(|d| !d.translucent)
            .chain(resident.draws.iter())
            .chain(moving().filter(|d| d.translucent))
            .collect();
        let sorts = |d: &resident::Draw| look.sort_translucent && !d.sdf && d.translucent;
        // The sorted draws go out once a frame, with its first pass: both
        // passes sort from the same eye.
        if !*sorted_fresh {
            let names: Vec<&str> = draws.iter().map(|d| d.name.as_str()).collect();
            let clear: Vec<bool> = draws.iter().map(|d| sorts(d)).collect();
            let bounds = |name: &str| {
                resident
                    .boxes
                    .get(name)
                    .or_else(|| streamed.and_then(|s| s.boxes.get(name)))
                    .copied()
            };
            let order = draw_order(&names, &clear, |name| {
                bounds(name).map_or(0.0, |b| box_gap(b, eye))
            });
            let see_through: Vec<(&resident::Draw, _)> = order
                .into_iter()
                .filter(|&(_, clear)| clear)
                .map(|(index, _)| {
                    let d = draws[index];
                    (d, self.draw_texture(d, frame, programs.white))
                })
                .collect();
            // SAFETY: macroquad's own context on the render thread,
            // between passes, with no other borrow of it held.
            let gl = unsafe { get_internal_gl() };
            sorted.upload(gl.quad_context, &see_through);
            *sorted_fresh = true;
        }
        // What a pass cannot show is left out of it: anything wholly past a
        // side of the view and, from the reflection, anything the program
        // clips for standing no higher than the mirror — and labels (see
        // `submit_look`). Textures resolve here, before the raw pass opens:
        // a first sight of a key uploads it through macroquad.
        let hidden = |d: &resident::Draw| {
            let clipped = match (pass, look.mirror) {
                (Pass::Mirror, Some(m)) => {
                    d.sdf || resident::reach(&d.bounds, m.normal) - m.offset < m.band
                }
                _ => false,
            };
            clipped || resident::outside(&d.bounds, &matrix)
        };
        let mut calls: Vec<resident::Call> = Vec::new();
        for d in draws.iter().filter(|d| !sorts(d) && !hidden(d)) {
            let call = resident::Call {
                sdf: d.sdf,
                vertices: d.vertices,
                indices: d.indices,
                texture: self.draw_texture(d, frame, programs.white),
                first: d.first,
                count: d.count,
            };
            resident::join(&mut calls, call);
        }
        let mut lit = resident::camera_block(matrix);
        LitValues::of(lights, list, look, pass, &view.target).pack(&mut lit);
        let mut msdf = resident::camera_block(matrix);
        let encode = if view.target.encode { 1.0 } else { 0.0 };
        msdf.extend_from_slice(&[encode, 0.0, 0.0, 0.0]);
        Some(RoomCalls {
            opaque: calls,
            sorted: sorted.calls.clone(),
            lit,
            msdf,
            reflection: match (pass, &view.seen) {
                (Pass::Main, Some(t)) => t.raw_miniquad_id(),
                _ => programs.white,
            },
            shadows: match (shadows, view.target.shadows) {
                (Some(a), true) => a.target.texture.raw_miniquad_id(),
                _ => programs.white,
            },
            window: match pass {
                Pass::Main => view.window,
                Pass::Mirror => view.window.halved(),
            },
        })
    }

    /// The texture a resident or streamed draw samples, `white` for none.
    fn draw_texture(
        &mut self,
        d: &resident::Draw,
        frame: &Frame<'_>,
        white: macroquad::miniquad::TextureId,
    ) -> macroquad::miniquad::TextureId {
        let texture = match (&d.key, d.sdf) {
            (Some(k), true) => self.atlas_texture(k, frame.fonts),
            (Some(k), false) => self.image_texture(k, frame.images),
            (None, _) => None,
        };
        texture.map_or(white, |t| t.raw_miniquad_id())
    }

    /// Submit a plan under a look: opaque draws in plan order, then — when
    /// the look sorts — translucent ones far to near, without depth writes.
    /// The mirror pass draws through the mirror's own programs.
    #[allow(clippy::too_many_arguments)]
    fn submit_look(
        &mut self,
        plan: &Plan,
        fonts: &Fonts,
        images: &Images,
        lighting: Lighting,
        look: &Look,
        eye: Vec3,
        pass: Pass,
    ) {
        let programs = self.programs.get_or_insert_with(|| Programs {
            mesh: program(MESH_FRAGMENT),
            msdf: program(MSDF_FRAGMENT),
        });
        let mesh = programs.mesh.clone();
        // Labels draw through the look's MSDF program, which follows the
        // tone-mapped target's curve; the plain one where it did not build.
        let msdf = self
            .look_programs
            .as_ref()
            .and_then(|p| p.msdf.clone())
            .or(programs.msdf.clone());
        let (lit, lit_translucent, mesh_translucent) = match (&self.look_programs, pass) {
            (Some(p), Pass::Main) => (
                p.lit.clone(),
                p.lit_translucent.clone(),
                p.mesh_translucent.clone(),
            ),
            (Some(p), Pass::Mirror) => (
                p.mirror.clone(),
                p.mirror_translucent.clone(),
                p.mesh_translucent.clone(),
            ),
            (None, _) => (None, None, None),
        };

        let names: Vec<&str> = plan.draws.iter().map(|d| d.name.as_str()).collect();
        let clear: Vec<bool> = plan
            .draws
            .iter()
            .map(|d| look.sort_translucent && !d.sdf && translucent(d))
            .collect();
        // One key per node, over all of its draws.
        let order = draw_order(&names, &clear, |name| {
            let draws: Vec<&PlanDraw> = plan.draws.iter().filter(|d| d.name == name).collect();
            distance_from(&draws, eye)
        });

        let mut current: Option<Option<Material>> = None;
        for (index, see_through) in order {
            let d = &plan.draws[index];
            // Labels stay out of the reflection: the MSDF program has no
            // mirror clip, so a label landed in the reflection wherever its
            // flipped quad fell, as backwards text on the floor.
            if d.sdf && pass == Pass::Mirror {
                continue;
            }
            let material = match (d.sdf, see_through, lighting) {
                (true, _, _) => msdf.clone(),
                (false, false, Lighting::Fragment) => lit.clone(),
                (false, true, Lighting::Fragment) => lit_translucent.clone(),
                (false, false, Lighting::Vertex) => mesh.clone(),
                (false, true, Lighting::Vertex) => mesh_translucent.clone().or(mesh.clone()),
            };
            if current.as_ref() != Some(&material) {
                match &material {
                    Some(m) => gl_use_material(m),
                    None => gl_use_default_material(),
                }
                current = Some(material);
            }
            let texture = match (&d.key, d.sdf) {
                (Some(k), true) => self.atlas_texture(k, fonts),
                (Some(k), false) => self.image_texture(k, images),
                (None, _) => None,
            };
            draw_mesh(&Mesh {
                vertices: d.vertices.clone(),
                indices: d.indices.clone(),
                texture,
            });
        }
        gl_use_default_material();
    }

    /// Texture for an image key, uploaded once per key + size.
    fn image_texture(&mut self, key: &str, images: &Images) -> Option<Texture2D> {
        let Some(img) = images.get(key) else {
            self.images.remove(key);
            return None;
        };
        let fresh = self
            .images
            .get(key)
            .is_some_and(|c| c.w == img.width && c.h == img.height && c.bytes == img.pixels.len());
        if !fresh {
            let tex = Texture2D::from_rgba8(img.width as u16, img.height as u16, &img.pixels);
            tex.set_filter(FilterMode::Linear);
            self.images.insert(
                key.to_string(),
                CachedImage {
                    tex,
                    w: img.width,
                    h: img.height,
                    bytes: img.pixels.len(),
                },
            );
        }
        self.images.get(key).map(|c| c.tex.clone())
    }

    /// Atlas texture for a font key; re-uploaded only when glyphs were packed.
    fn atlas_texture(&mut self, key: &str, fonts: &Fonts) -> Option<Texture2D> {
        let rev = fonts.glyph_count(key)?;
        if let Some((tex, at)) = self.atlases.get(key) {
            if *at == rev {
                return Some(tex.clone());
            }
            let img = fonts.atlas(key)?;
            tex.update_from_bytes(img.width, img.height, &img.pixels);
            let tex = tex.clone();
            self.atlases.insert(key.to_string(), (tex.clone(), rev));
            return Some(tex);
        }
        let img = fonts.atlas(key)?;
        let tex = Texture2D::from_rgba8(img.width as u16, img.height as u16, &img.pixels);
        tex.set_filter(FilterMode::Linear);
        self.atlases.insert(key.to_string(), (tex.clone(), rev));
        Some(tex)
    }

    fn submit(&mut self, plan: &Plan, fonts: &Fonts, images: Source<'_>) {
        let programs = self.programs.get_or_insert_with(|| Programs {
            mesh: program(MESH_FRAGMENT),
            msdf: program(MSDF_FRAGMENT),
        });
        let (mesh_prog, msdf_prog) = (programs.mesh.clone(), programs.msdf.clone());
        let mut current: Option<bool> = None;
        for d in &plan.draws {
            if current != Some(d.sdf) {
                match if d.sdf { &msdf_prog } else { &mesh_prog } {
                    Some(m) => gl_use_material(m),
                    None => gl_use_default_material(),
                }
                current = Some(d.sdf);
            }
            let texture = match (&d.key, d.sdf) {
                (Some(k), true) => self.atlas_texture(k, fonts),
                (Some(k), false) => match images {
                    Source::Images(i) => self.image_texture(k, i),
                    Source::Uploaded(map) => map.get(k).cloned(),
                },
                (None, _) => None,
            };
            draw_mesh(&Mesh {
                vertices: d.vertices.clone(),
                indices: d.indices.clone(),
                texture,
            });
        }
        gl_use_default_material();
    }
}

/// One-off draw of a scene to the window. Builds a throwaway [`Renderer`];
/// a client that draws every frame should hold one.
pub fn draw(scene: &Scene, images: &HashMap<String, Texture2D>) {
    draw_with(
        scene,
        images,
        &Geometry::new(),
        &Materials::new(),
        &mut Fonts::new(),
    );
}

pub fn draw_with(
    scene: &Scene,
    images: &HashMap<String, Texture2D>,
    geom: &Geometry,
    materials: &Materials,
    fonts: &mut Fonts,
) {
    let Ok(list) = scene.draw_list_with(geom, materials, fonts) else {
        return;
    };
    draw_list(&list, images, fonts);
}

/// Draw `list` to the window with textures the caller already uploaded.
pub fn draw_list(list: &DrawList, images: &HashMap<String, Texture2D>, fonts: &Fonts) {
    let aspect = screen_width() / screen_height().max(1.0);
    let plan = plan(list, fonts);
    let mut r = Renderer::new();
    set_camera(&ListCamera {
        matrix: view_proj_glam(list, aspect),
        pass: None,
    });
    r.submit(&plan, fonts, Source::Uploaded(images));
    macroquad::camera::set_default_camera();
}

/// What this backend submits against what `scenegraph-wgpu` submits for
/// the same lists (a dev-dependency: no macroquad build links wgpu).
#[cfg(test)]
mod parity_tests {
    use super::*;

    fn noto() -> Fonts {
        let mut f = Fonts::new();
        f.insert("ibm", scenegraph::NOTO_SANS_BOLD, Vec::new())
            .unwrap();
        f
    }

    fn goldens() -> Vec<(&'static str, DrawList, Fonts)> {
        let mut geom = Geometry::new();
        geom.insert_tet("tet").unwrap();
        let cases: [(&str, &str, Option<&str>); 4] = [
            (
                "room",
                include_str!("../../scenegraph/tests/golden/room.sg1"),
                None,
            ),
            (
                "cards",
                include_str!("../../scenegraph/tests/golden/cards.sg1"),
                Some(include_str!("../../scenegraph/tests/golden/surfaces.mt1")),
            ),
            (
                "table",
                include_str!("../../scenegraph/tests/golden/table.sg1"),
                Some(include_str!("../../scenegraph/tests/golden/table.mt1")),
            ),
            (
                "gallery",
                include_str!("../../scenegraph/tests/golden/gallery.sg1"),
                Some(include_str!("../../scenegraph/tests/golden/gallery.mt1")),
            ),
        ];
        cases
            .into_iter()
            .map(|(name, sg, mt)| {
                let scene = Scene::from_dump(sg).unwrap();
                let mats = mt
                    .map(|m| Materials::from_dump(m).unwrap())
                    .unwrap_or_default();
                let mut fonts = noto();
                let list = scene.draw_list_with(&geom, &mats, &mut fonts).unwrap();
                (name, list, fonts)
            })
            .chain(yard())
            .collect()
    }

    /// A yard of the four Khronos models, textured and not, posed and not,
    /// through the same comparison as the hand-written goldens.
    fn yard() -> Option<(&'static str, DrawList, Fonts)> {
        macro_rules! glb {
            ($key:literal, $file:literal) => {
                (
                    $key,
                    include_bytes!(concat!(
                        "../../scenegraph/tests/fixtures/khronos/Models/",
                        $file,
                        "/",
                        $file,
                        ".glb"
                    ))
                    .as_slice(),
                )
            };
        }
        let mut geom = Geometry::new();
        let mut images = Images::new();
        for (key, bytes) in [
            glb!("crate", "BoxTextured"),
            glb!("duck", "Duck"),
            glb!("fox", "Fox"),
            glb!("truck", "CesiumMilkTruck"),
        ] {
            let model = scenegraph::model_from_gltf(key, bytes).unwrap();
            images.absorb(geom.insert_imported(key, model).unwrap());
        }
        let scene =
            Scene::from_dump(include_str!("../../scenegraph/tests/golden/yard.sg1")).unwrap();
        let mut fonts = noto();
        let list = scene
            .draw_list_with(&geom, &Materials::new(), &mut fonts)
            .unwrap();
        // Every textured part names an image the import brought.
        for m in &list.meshes {
            if let Some(k) = &m.image {
                assert!(images.get(k).is_some(), "{k}");
            }
        }
        Some(("yard", list, fonts))
    }

    #[test]
    fn mq_submits_what_wgpu_submits() {
        for (name, list, fonts) in goldens() {
            let mq = plan(&list, &fonts).census().dump();
            let wgpu = scenegraph_wgpu::census(&list).dump();
            assert_eq!(mq, wgpu, "{name}\nmq:\n{mq}\nwgpu:\n{wgpu}");
            assert!(mq.contains("tris="), "{name}: {mq}");
            if name == "table" {
                // Labels (MSDF) and printed slabs are both in the comparison.
                assert!(mq.contains("key=ibm sdf=1"), "{mq}");
                assert!(
                    mq.contains("sdf=0") && !mq.contains("draw key=- sdf=0 tris=0"),
                    "{mq}"
                );
                assert!(mq.lines().count() > 4, "{mq}");
            }
            if name == "yard" {
                // Each model's texture is drawn under its `KEY/NAME`; the
                // floor and the truck's two flat parts share key `-`.
                for line in [
                    "draw key=- sdf=0 tris=346",
                    "draw key=crate/img0 sdf=0 tris=12",
                    "draw key=duck/img0 sdf=0 tris=4212",
                    "draw key=fox/img0 sdf=0 tris=576",
                    "draw key=truck/CesiumMilkTruck.jpg sdf=0 tris=3280",
                ] {
                    assert!(mq.lines().any(|l| l == line), "{line}\n{mq}");
                }
            }
        }
    }

    #[test]
    fn view_proj_is_the_pick_matrix() {
        for (name, list, _) in goldens() {
            for aspect in [1.0_f32, 16.0 / 9.0, 0.5] {
                let ours = list.view_proj(aspect);
                let glam = view_proj_glam(&list, aspect).to_cols_array_2d();
                for c in 0..4 {
                    for r in 0..4 {
                        assert!(
                            (ours[c][r] - glam[c][r]).abs() < 1e-6,
                            "{name} aspect={aspect} [{c}][{r}]"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_pick_projects_back_to_its_pixel() {
        let picks = [
            ("room", 0.0, 0.0),
            ("cards", -0.3, 0.1),
            ("table", 0.0, -0.4),
        ];
        let golden = goldens();
        let mut hits = 0;
        for (name, x, y) in picks {
            let (_, list, _) = golden.iter().find(|(n, _, _)| *n == name).unwrap();
            for aspect in [1.0_f32, 16.0 / 9.0] {
                let Some(hit) = list.hit_ndc(x, y, aspect) else {
                    continue;
                };
                hits += 1;
                let (px, py) = project_ndc(list, aspect, hit.point).unwrap();
                assert!(
                    (px - x).abs() < 1e-4 && (py - y).abs() < 1e-4,
                    "{name} {} {:?}: picked at {x},{y}, drawn at {px},{py}",
                    hit.name,
                    hit.face
                );
            }
        }
        assert!(hits >= 4, "expected picks to land, got {hits}");
    }

    #[test]
    fn unlit_colour_is_untouched_and_lambert_is_lit() {
        let src = "sg1\nu Quad 1x1 sh=Unlit c=336699\nl Quad 1x1 c=336699 t=2,0,0\n\
                   cam Camera eye=0,0,4 at=0,0,0\nsun Light Dir dir=0,0,-1\n";
        let list = Scene::from_dump(src).unwrap().draw_list().unwrap();
        let p = plan(&list, &Fonts::new());
        let colour = |n: &str| p.draws.iter().find(|d| d.name == n).unwrap().vertices[0].color;
        assert_eq!(colour("u"), [0x33, 0x66, 0x99, 255]);
        let lit = colour("l");
        // Facing the light head-on: ambient 0.18 + 1.0 brightens past base.
        assert!(lit[2] > 0x99, "{lit:?}");
    }

    /// Fragment lighting leaves the vertex colour unlit and flags the lit
    /// surfaces in the normal's `w`; vertex lighting bakes the light in and
    /// flags nothing. The census does not depend on the mode.
    #[test]
    fn fragment_planning_defers_the_light_to_the_program() {
        let src = "sg1\nu Quad 1x1 sh=Unlit c=336699\nl Quad 1x1 c=336699 t=2,0,0\n\
                   cam Camera eye=0,0,4 at=0,0,0\nsun Light Dir dir=0,0,-1\n";
        let list = Scene::from_dump(src).unwrap().draw_list().unwrap();
        let fonts = Fonts::new();
        let vertex = plan_with(&list, &fonts, Lighting::Vertex);
        let fragment = plan_with(&list, &fonts, Lighting::Fragment);
        let first = |p: &Plan, n: &str| p.draws.iter().find(|d| d.name == n).unwrap().vertices[0];
        assert_eq!(first(&fragment, "l").color, [0x33, 0x66, 0x99, 255]);
        assert_eq!(first(&fragment, "l").normal.w, 1.0);
        assert_eq!(first(&fragment, "u").normal.w, 0.0);
        assert_ne!(first(&vertex, "l").color, [0x33, 0x66, 0x99, 255]);
        assert_eq!(first(&vertex, "l").normal.w, 0.0);
        assert_eq!(vertex.census().dump(), fragment.census().dump());
    }

    /// The finish rides in the lit flag and comes back out as the vertex
    /// stage reads it: every thirtieth of both numbers, worn or not, and a
    /// surface with no finish of its own is the plain flag.
    #[test]
    fn the_lit_code_carries_a_finish_and_reads_back() {
        assert_eq!(lit_code(true, Finish::DEFAULT, false), 1.0);
        assert_eq!(lit_code(false, Finish::new(0.2, 1.0), true), 0.0);
        for r in 0..=30 {
            for m in 0..=30 {
                for worn in [false, true] {
                    let finish = Finish::new(r as f32 / 30.0, m as f32 / 30.0);
                    let w = lit_code(true, finish, worn);
                    assert!((1.0..4096.0).contains(&w) && w.fract() == 0.0, "{w}");
                    let (lit, rough, metal, back) = unpack_lit(w);
                    assert!(lit);
                    assert!((rough - finish.roughness).abs() < 1e-5, "{r}: {rough}");
                    assert!((metal - finish.metallic).abs() < 1e-5, "{m}: {metal}");
                    assert_eq!(back, worn);
                }
            }
        }
        // Between steps it rounds to the nearest; out of range it clamps.
        let (_, rough, metal, _) = unpack_lit(lit_code(true, Finish::new(0.349, 0.02), false));
        assert!((rough - 0.3333).abs() < 1e-3 && (metal - 0.0333).abs() < 1e-3);
        assert_eq!(unpack_lit(0.0), (false, 0.6, 0.0, false));
    }

    /// Under fragment lighting a baked, untextured mesh sends its wear where
    /// its texture coordinates would go, and says so in the lit code; an
    /// unbaked or a textured one keeps its coordinates. Vertex lighting — the
    /// plain look — carries none of it.
    #[test]
    fn a_baked_mesh_plans_its_wear_and_finish() {
        let src = "sg1\nbox Mesh Box rough=0.3 metal=1\nprint Mesh Slab 1x1 m=art t=3,0,0\n\
                   floor Mesh Plane t=0,-0.5,0 s=4,1,4\n\
                   cam Camera eye=0,0,4 at=0,0,0\nsun Light Dir dir=0,0,-1\n";
        let mut list = Scene::from_dump(src).unwrap().draw_list().unwrap();
        let fonts = Fonts::new();
        let first = |p: &Plan, n: &str| p.draws.iter().find(|d| d.name == n).unwrap().vertices[0];

        let unbaked = plan_with(&list, &fonts, Lighting::Fragment);
        let (lit, rough, metal, worn) = unpack_lit(first(&unbaked, "box").normal.w);
        assert!(lit && !worn);
        assert!((rough - 0.3).abs() < 1e-5 && (metal - 1.0).abs() < 1e-5);

        let plain_before = plan_with(&list, &fonts, Lighting::Vertex);
        scenegraph::ao::bake(&mut list, &scenegraph::ao::AoParams::default());
        for m in &mut list.meshes {
            if m.name == "box" {
                m.wear = vec![[0.25, 0.75]; m.verts.len()];
            }
        }
        let baked = plan_with(&list, &fonts, Lighting::Fragment);
        let v = first(&baked, "box");
        let (_, rough, _, worn) = unpack_lit(v.normal.w);
        assert!(worn && (rough - 0.3).abs() < 1e-5);
        assert_eq!(v.uv.to_array(), [0.25, 0.75]);
        // The print keeps its texture coordinates: its wear is not sent.
        let print = list.meshes.iter().find(|m| m.name == "print").unwrap();
        assert_eq!(print.wear.len(), print.verts.len());
        let v = first(&baked, "print");
        assert!(!unpack_lit(v.normal.w).3);
        assert_eq!(v.uv.to_array(), print.verts[0].2);

        // The plain look's plan has no finish and no wear in it: only the
        // bake's darkening (the tint) differs from before the bake.
        let plain = plan_with(&list, &fonts, Lighting::Vertex);
        for (a, b) in plain.draws.iter().zip(&plain_before.draws) {
            for (va, vb) in a.vertices.iter().zip(&b.vertices) {
                assert_eq!(va.normal.w, 0.0);
                assert_eq!(va.uv, vb.uv);
            }
        }
        assert_eq!(plain.census().dump(), baked.census().dump());
    }

    /// The wear's noise is the same texture every time, a power of two a
    /// side (WebGL1 repeats nothing else), and even: each channel averages
    /// mid-grey and uses the whole range, and no two channels are the same.
    #[test]
    fn the_grain_is_fixed_even_noise() {
        let pixels = grain_pixels();
        assert_eq!(pixels, grain_pixels());
        assert!(GRAIN_SIDE.is_power_of_two());
        let texels = usize::from(GRAIN_SIDE) * usize::from(GRAIN_SIDE);
        assert_eq!(pixels.len(), texels * 4);
        for channel in 0..4 {
            let values = || pixels.iter().skip(channel).step_by(4);
            let mean = values().map(|&v| f64::from(v)).sum::<f64>() / texels as f64;
            assert!((mean - 127.5).abs() < 4.0, "channel {channel} mean {mean}");
            assert!(*values().min().unwrap() < 8 && *values().max().unwrap() > 247);
        }
        let differ = pixels.chunks(4).filter(|p| p[0] != p[1]).count();
        assert!(differ > texels * 9 / 10);
    }

    /// The made-up room a metal mirrors is brighter overhead than underfoot
    /// and takes the lamps' colour; with no lamps it is the ambient alone.
    #[test]
    fn the_mirrored_room_is_made_from_the_lamps() {
        let src = "sg1\nq Quad 1x1\ncam Camera eye=0,0,4 at=0,0,0\n\
                   warm Light Point c=ff8040 t=0,2,0\n";
        let list = Scene::from_dump(src).unwrap().draw_list().unwrap();
        let ambient = Ambient {
            sky: [0.07, 0.08, 0.10],
            ground: [0.02, 0.02, 0.025],
        };
        let (high, low) = room(&Lights::of(&list), &ambient);
        assert!(high.iter().zip(&low).all(|(h, l)| h > l));
        assert!(
            high[0] > high[2],
            "a warm lamp makes a warm ceiling: {high:?}"
        );
        let dark = Scene::from_dump("sg1\nq Quad 1x1\ncam Camera eye=0,0,4 at=0,0,0\n")
            .unwrap()
            .draw_list()
            .unwrap();
        let (high, low) = room(&Lights::of(&dark), &ambient);
        assert_eq!(high, ambient.sky.map(|c| c * 2.0));
        assert_eq!(low, ambient.ground.map(|c| c * 2.0));
    }

    /// A pane enclosing a liquid sorts after it, far to near, whatever their
    /// heights: the pane's box is nearer the eye beside them.
    #[test]
    fn an_enclosing_shell_sorts_after_what_it_encloses() {
        let ring = |name: &str, radius: f32, top: f32| PlanDraw {
            name: name.into(),
            key: None,
            sdf: false,
            vertices: (0..16)
                .flat_map(|i| {
                    let a = std::f32::consts::TAU * i as f32 / 16.0;
                    let (s, c) = a.sin_cos();
                    [0.0, top].map(|z| {
                        vertex(
                            Vec3::new(radius * c, radius * s, z),
                            [0.0; 2],
                            [255; 4],
                            Vec3::new(c, s, 0.0),
                        )
                    })
                })
                .collect(),
            indices: Vec::new(),
        };
        let eye = Vec3::new(0.0, -6.0, 1.5);
        let liquid = ring("liquid", 0.56, 3.6);
        let pane = ring("pane", 0.59, 3.4);
        assert!(distance_from(&[&pane], eye) < distance_from(&[&liquid], eye));
    }

    /// A static and a dynamic list drawn as one frame: their plans join —
    /// dynamic opaque, static, dynamic translucent — the stats count the
    /// dynamic share, and a sorting look puts a dynamic translucent draw
    /// between the static ones by distance, not after them.
    #[test]
    fn a_dynamic_list_joins_the_static_frame() {
        let src = "sg1\n\
                   near Quad 1x1 c=ffffff80 t=0,0,2\n\
                   far Quad 1x1 c=ffffff80 t=0,0,-2\n\
                   wall Quad 4x4 t=0,0,-3\n\
                   fx Group tag=dynamic\n\
                   puff Quad 1x1 p=fx c=ffffff80\n\
                   screen Quad 1x1 p=fx t=1,0,-2.5\n\
                   cam Camera eye=0,0,5 at=0,0,0\n";
        let scene = Scene::from_dump(src).unwrap();
        let layer = |layer| {
            scene
                .draw_list_layer(
                    &Geometry::new(),
                    &Materials::new(),
                    &mut Fonts::new(),
                    layer,
                )
                .unwrap()
        };
        let fonts = Fonts::new();
        let still = plan_with(
            &layer(scenegraph::Layer::Static),
            &fonts,
            Lighting::Fragment,
        );
        let moving = plan_with(
            &layer(scenegraph::Layer::Dynamic),
            &fonts,
            Lighting::Fragment,
        );
        let whole = plan_with(&layer(scenegraph::Layer::All), &fonts, Lighting::Fragment);
        let stats = SubmitStats::of(&still).with_dynamic(&SubmitStats::of(&moving));
        let joined = Plan::layered(moving, still);
        assert_eq!(joined.census().dump(), whole.census().dump());
        assert_eq!((stats.draws, stats.dynamic, stats.dynamic_verts), (5, 2, 8));
        assert_eq!(stats.translucent, 3);
        assert!(
            stats.dump().contains(" dynamic=2 dynamic_verts=8\n"),
            "{}",
            stats.dump()
        );

        let names: Vec<&str> = joined.draws.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["screen", "near", "far", "wall", "puff"]);
        let clear: Vec<bool> = joined.draws.iter().map(translucent).collect();
        let eye = Vec3::new(0.0, 0.0, 5.0);
        let order: Vec<&str> = draw_order(&names, &clear, |name| {
            let draws: Vec<&PlanDraw> = joined.draws.iter().filter(|d| d.name == name).collect();
            distance_from(&draws, eye)
        })
        .into_iter()
        .map(|(i, _)| names[i])
        .collect();
        assert_eq!(order, ["screen", "wall", "far", "puff", "near"]);
    }

    #[test]
    fn big_meshes_split_under_draw_call_capacity() {
        let src = "sg1\nball Mesh Sphere s=2,2,2\ncam Camera eye=0,0,4 at=0,0,0\n";
        let list = Scene::from_dump(src).unwrap().draw_list().unwrap();
        let p = plan(&list, &Fonts::new());
        assert!(p.draws.iter().all(|d| d.indices.len() <= MAX_DRAW_INDICES));
        assert!(p
            .draws
            .iter()
            .all(|d| d.indices.iter().all(|&i| (i as usize) < d.vertices.len())));
    }
}
