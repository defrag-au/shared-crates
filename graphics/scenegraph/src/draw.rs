/// Phase timer for [`FlattenCost`] and a backend's [`crate::perf`] phases.
/// `wasm32-unknown-unknown` has no clock (`Instant::now` panics there, on
/// the first flatten), so phases read 0 in the browser. The cost is a pane
/// metric, never part of a dump.
pub struct Stopwatch(#[cfg(not(target_arch = "wasm32"))] std::time::Instant);

impl Stopwatch {
    #[cfg(not(target_arch = "wasm32"))]
    pub fn start() -> Self {
        Self(std::time::Instant::now())
    }

    #[cfg(target_arch = "wasm32")]
    pub fn start() -> Self {
        Self()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn us(&self) -> u64 {
        self.0.elapsed().as_micros() as u64
    }

    #[cfg(target_arch = "wasm32")]
    pub fn us(&self) -> u64 {
        0
    }
}

use crate::error::Error;
use crate::font::Fonts;
use crate::geom::Geometry;
use crate::images::Images;
use crate::kind::{Kind, Lamp, Prim, Projection};
use crate::material::{Finish, Materials, Shade};
use crate::math::{
    compact_f, lerp_uv, mat4_inverse, mat4_look_at, mat4_mul, mat4_ortho, mat4_perspective,
    ray_triangle, transform_dir, transform_point, unproject, Mat4, NormalXf, Vec3,
};
use crate::scene::Scene;

/// Near and far planes of every projection. Exported because a camera's depth
/// is part of its contract: an orthographic view has to place its eye far
/// enough back that the scene falls inside this range, and it cannot know how
/// far that is without these two numbers.
pub const NEAR: f32 = 0.05;
pub const FAR: f32 = 80.0;

#[derive(Clone, Debug)]
pub struct CameraParams {
    pub eye: Vec3,
    pub at: Vec3,
    pub up: Vec3,
    pub projection: Projection,
    pub name: String,
}

impl CameraParams {
    /// Rest-pose look. Up is +Y, projection is [`Projection::default`].
    pub fn look(name: impl Into<String>, eye: Vec3, at: Vec3) -> Self {
        Self {
            eye,
            at,
            up: Vec3::Y,
            projection: Projection::default(),
            name: name.into(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum WorldLamp {
    Dir {
        dir: Vec3,
    },
    Point {
        pos: Vec3,
        range: f32,
    },
    /// `dir` is the unit direction the cone opens along; `cone` its full
    /// angle, radians.
    Spot {
        pos: Vec3,
        dir: Vec3,
        range: f32,
        cone: f32,
    },
}

impl WorldLamp {
    /// How much of a spot's light reaches a point in direction `to_point`
    /// (unit, from the lamp): 1 inside the cone's core, 0 outside the cone,
    /// smooth over its outer [`crate::SPOT_BLEND`] share. The one falloff
    /// every backend uses.
    pub fn spot_factor(dir: Vec3, cone: f32, to_point: Vec3) -> f32 {
        let (outer, inner) = spot_cosines(cone);
        let c = dir.dot(to_point);
        let t = ((c - outer) / (inner - outer).max(1e-6)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }
}

/// A cone's outer and inner cosines: its edge, and where its soft fall-off
/// begins.
pub fn spot_cosines(cone: f32) -> (f32, f32) {
    let half = cone * 0.5;
    ((half).cos(), (half * (1.0 - crate::SPOT_BLEND)).cos())
}

#[derive(Clone, Debug)]
pub struct LightParams {
    pub lamp: WorldLamp,
    pub color: [u8; 4],
    pub intensity: f32,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct WorldQuad {
    pub name: String,
    pub w: f32,
    pub h: f32,
    pub shade: Shade,
    pub color: [u8; 4],
    pub finish: Finish,
    pub image: Option<String>,
    /// World-space centre.
    pub centre: Vec3,
    /// World-space +X, +Y axes of the quad (unit, already scaled? length = half-extent).
    pub axis_x: Vec3,
    pub axis_y: Vec3,
    pub normal: Vec3,
}

impl WorldQuad {
    pub fn corners(&self) -> [Vec3; 4] {
        let (c, x, y) = (self.centre, self.axis_x, self.axis_y);
        [
            Vec3::new(c.x - x.x - y.x, c.y - x.y - y.y, c.z - x.z - y.z),
            Vec3::new(c.x + x.x - y.x, c.y + x.y - y.y, c.z + x.z - y.z),
            Vec3::new(c.x + x.x + y.x, c.y + x.y + y.y, c.z + x.z + y.z),
            Vec3::new(c.x - x.x + y.x, c.y - x.y + y.y, c.z - x.z + y.z),
        ]
    }

    pub fn colour_f(&self) -> [f32; 4] {
        rgba_f(self.color)
    }
}

#[derive(Clone, Debug)]
pub struct WorldMesh {
    pub name: String,
    pub prim: Prim,
    pub geom: Option<String>,
    pub shade: Shade,
    pub color: [u8; 4],
    pub finish: Finish,
    pub image: Option<String>,
    pub centre: Vec3,
    /// World-space local +X / +Y half-extents (flatten only; not in the dump).
    pub axis_x: Vec3,
    pub axis_y: Vec3,
    /// World-space local +Z. Slab/quad stock: Front vs Back vs Edge.
    pub axis_z: Vec3,
    pub image_back: Option<String>,
    /// First index of rim triangles (print vs stock). Slab only.
    pub rim_index: Option<u32>,
    /// First index of the back-face triangles, if the prim has a separate back.
    pub back_index: Option<u32>,
    /// World pos, normal, uv, rgb tint.
    pub verts: Vec<(Vec3, Vec3, [f32; 2], [f32; 3])>,
    pub indices: Vec<u16>,
    /// Where the surface is worn, per vertex (same order as `verts`):
    /// `[occlusion, edge]`, each 0..1 — how crowded the vertex is (dirt
    /// gathers there) and how exposed a convex edge it sits on (paint wears
    /// there). Empty until [`crate::ao::bake`] fills it; never in a dump. A
    /// backend's look reads it or ignores it.
    pub wear: Vec<[f32; 2]>,
}

impl WorldMesh {
    pub fn colour_f(&self) -> [f32; 4] {
        rgba_f(self.color)
    }
}

#[derive(Clone, Debug)]
pub struct WorldGlyph {
    pub corners: [Vec3; 4],
    pub uv: [[f32; 2]; 4],
    pub atlas: String,
}

#[derive(Clone, Debug)]
pub struct WorldLabel {
    pub name: String,
    pub w: f32,
    pub h: f32,
    pub shade: Shade,
    pub color: [u8; 4],
    pub centre: Vec3,
    pub axis_x: Vec3,
    pub axis_y: Vec3,
    pub normal: Vec3,
    pub glyphs: Vec<WorldGlyph>,
    pub missing: Vec<u32>,
}

impl WorldLabel {
    pub fn colour_f(&self) -> [f32; 4] {
        rgba_f(self.color)
    }

    pub fn corners(&self) -> [Vec3; 4] {
        let (c, x, y) = (self.centre, self.axis_x, self.axis_y);
        [
            Vec3::new(c.x - x.x - y.x, c.y - x.y - y.y, c.z - x.z - y.z),
            Vec3::new(c.x + x.x - y.x, c.y + x.y - y.y, c.z + x.z - y.z),
            Vec3::new(c.x + x.x + y.x, c.y + x.y + y.y, c.z + x.z + y.z),
            Vec3::new(c.x - x.x + y.x, c.y - x.y + y.y, c.z - x.z + y.z),
        ]
    }
}

/// ` rough=` / ` metal=` on a draw dump line, each only off its default.
fn dump_finish(finish: Finish, out: &mut String) {
    if finish.roughness != Finish::DEFAULT.roughness {
        out.push_str(&format!(" rough={}", compact_f(finish.roughness)));
    }
    if finish.metallic != Finish::DEFAULT.metallic {
        out.push_str(&format!(" metal={}", compact_f(finish.metallic)));
    }
}

fn rgba_f(c: [u8; 4]) -> [f32; 4] {
    [
        c[0] as f32 / 255.0,
        c[1] as f32 / 255.0,
        c[2] as f32 / 255.0,
        c[3] as f32 / 255.0,
    ]
}

/// Which surface of the hit node. Not triangle winding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitFace {
    /// Local +Z (card print, quad front).
    Front,
    /// Local −Z (card back).
    Back,
    /// Thickness / rim (slab sides, rounded corners).
    Edge,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit<'a> {
    pub name: &'a str,
    pub t: f32,
    pub point: Vec3,
    pub uv: [f32; 2],
    pub face: HitFace,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FlattenCost {
    pub matrix_us: u64,
    pub prims_us: u64,
    pub labels_us: u64,
}

impl FlattenCost {
    /// Phase times inside one `draw_list_with`. Not part of `draw` dump.
    pub fn dump(&self) -> String {
        format!(
            "cost\nmatrix={} prims={} labels={}\n",
            fmt_us(self.matrix_us),
            fmt_us(self.prims_us),
            fmt_us(self.labels_us),
        )
    }
}

fn fmt_us(us: u64) -> String {
    if us >= 1000 {
        format!("{:.2}ms", us as f32 / 1000.0)
    } else {
        format!("{us}us")
    }
}

#[derive(Clone, Debug)]
pub struct DrawList {
    pub camera: CameraParams,
    pub lights: Vec<LightParams>,
    pub quads: Vec<WorldQuad>,
    pub meshes: Vec<WorldMesh>,
    pub labels: Vec<WorldLabel>,
    pub cost: FlattenCost,
    /// A fingerprint of everything but the camera — lights, quads, meshes,
    /// labels — taken at flatten. Equal fingerprints mean the same geometry,
    /// so a backend can keep it uploaded across frames that only move the
    /// camera. Edit the prims in place and [`DrawList::refingerprint`].
    pub geometry: u64,
}

/// The hasher behind [`DrawList::geometry`]: a multiply-rotate mix, fast over
/// the hundreds of thousands of floats a big list carries. Not stable across
/// versions and not collision-resistant against an adversary — it only has
/// to tell one flatten's geometry from another's.
struct Fingerprint(u64);

impl std::hash::Hasher for Fingerprint {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }

    fn write_u64(&mut self, x: u64) {
        self.0 = (self.0.rotate_left(5) ^ x).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    fn write_u32(&mut self, x: u32) {
        self.write_u64(u64::from(x));
    }
}

impl Fingerprint {
    fn f2(&mut self, a: f32, b: f32) {
        use std::hash::Hasher;
        self.write_u64(u64::from(a.to_bits()) | (u64::from(b.to_bits()) << 32));
    }

    fn v3(&mut self, v: Vec3) {
        use std::hash::Hasher;
        self.f2(v.x, v.y);
        self.write_u32(v.z.to_bits());
    }
}

fn fingerprint(
    lights: &[LightParams],
    quads: &[WorldQuad],
    meshes: &[WorldMesh],
    labels: &[WorldLabel],
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = Fingerprint(0xcbf2_9ce4_8422_2325);
    h.write_usize(lights.len());
    for l in lights {
        match l.lamp {
            WorldLamp::Dir { dir } => {
                h.write_u32(0);
                h.v3(dir);
            }
            WorldLamp::Point { pos, range } => {
                h.write_u32(1);
                h.v3(pos);
                h.write_u32(range.to_bits());
            }
            WorldLamp::Spot {
                pos,
                dir,
                range,
                cone,
            } => {
                h.write_u32(2);
                h.v3(pos);
                h.v3(dir);
                h.f2(range, cone);
            }
        }
        l.color.hash(&mut h);
        h.write_u32(l.intensity.to_bits());
    }
    h.write_usize(quads.len());
    for q in quads {
        q.name.hash(&mut h);
        std::mem::discriminant(&q.shade).hash(&mut h);
        q.color.hash(&mut h);
        h.f2(q.finish.roughness, q.finish.metallic);
        q.image.hash(&mut h);
        h.v3(q.centre);
        h.v3(q.axis_x);
        h.v3(q.axis_y);
        h.v3(q.normal);
    }
    h.write_usize(meshes.len());
    for m in meshes {
        m.name.hash(&mut h);
        std::mem::discriminant(&m.shade).hash(&mut h);
        m.color.hash(&mut h);
        h.f2(m.finish.roughness, m.finish.metallic);
        m.image.hash(&mut h);
        m.image_back.hash(&mut h);
        m.rim_index.hash(&mut h);
        m.back_index.hash(&mut h);
        h.write_usize(m.verts.len());
        for (p, n, uv, rgb) in &m.verts {
            h.v3(*p);
            h.v3(*n);
            h.f2(uv[0], uv[1]);
            h.f2(rgb[0], rgb[1]);
            h.write_u32(rgb[2].to_bits());
        }
        m.indices.hash(&mut h);
        h.write_usize(m.wear.len());
        for w in &m.wear {
            h.f2(w[0], w[1]);
        }
    }
    h.write_usize(labels.len());
    for l in labels {
        l.name.hash(&mut h);
        std::mem::discriminant(&l.shade).hash(&mut h);
        l.color.hash(&mut h);
        h.v3(l.centre);
        h.v3(l.normal);
        h.write_usize(l.glyphs.len());
        for g in &l.glyphs {
            for (c, uv) in g.corners.iter().zip(&g.uv) {
                h.v3(*c);
                h.f2(uv[0], uv[1]);
            }
            g.atlas.hash(&mut h);
        }
    }
    h.finish()
}

/// The tag that marks a node — and everything under it — as dynamic: posed
/// afresh every frame (a billboard turned to the eye, a bubble rising), so a
/// backend keeps it out of the geometry it holds resident and re-sends only
/// it. A tag, not a kind: the node is the same document either way.
pub const DYNAMIC: &str = "dynamic";

/// Which prims a flatten keeps, by [`DYNAMIC`]. Lights are in every layer:
/// the frame is lit as one, whichever layer a backend takes its lamps from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Layer {
    /// Every prim: the whole document.
    #[default]
    All,
    /// What stays put between frames: everything not dynamic.
    Static,
    /// Only the dynamic nodes and their descendants.
    Dynamic,
}

impl Layer {
    fn keeps(self, dynamic: bool) -> bool {
        match self {
            Layer::All => true,
            Layer::Static => !dynamic,
            Layer::Dynamic => dynamic,
        }
    }
}

impl Scene {
    /// Every node that is dynamic: tagged [`DYNAMIC`], or under a node that
    /// is.
    pub fn dynamic_nodes(&self) -> std::collections::HashSet<&str> {
        let mut out = std::collections::HashSet::new();
        if self.tagged(DYNAMIC).next().is_none() {
            return out;
        }
        for n in self.visit_order() {
            let under = n.parent.as_deref().is_some_and(|p| out.contains(p));
            if under || n.tags.iter().any(|t| t == DYNAMIC) {
                out.insert(n.name.as_str());
            }
        }
        out
    }
}

fn camera_of(scene: &Scene) -> Result<CameraParams, Error> {
    let cam_name = scene.active_camera_name().ok_or(Error::NoCamera)?;
    let cam_node = scene.get(cam_name).ok_or(Error::NoCamera)?;
    match &cam_node.kind {
        Kind::Camera {
            eye,
            at,
            up,
            projection,
        } => Ok(CameraParams {
            eye: *eye,
            at: *at,
            up: *up,
            projection: *projection,
            name: cam_node.name.clone(),
        }),
        _ => Err(Error::NoCamera),
    }
}

impl Scene {
    pub fn camera_params(&self) -> Result<CameraParams, Error> {
        camera_of(self)
    }

    /// Write a live view onto the camera node. Inserts `cam` if missing.
    /// Flatten and orbit read this node; the pane owns the values.
    pub fn put_camera(&mut self, cam: &CameraParams) -> Result<(), Error> {
        let name = if cam.name.is_empty() {
            "cam"
        } else {
            cam.name.as_str()
        };
        if let Some(node) = self.get_mut(name) {
            match &mut node.kind {
                Kind::Camera {
                    eye,
                    at,
                    up,
                    projection,
                } => {
                    *eye = cam.eye;
                    *at = cam.at;
                    *up = cam.up;
                    *projection = cam.projection;
                    return Ok(());
                }
                _ => return Err(Error::KindKey(node.kind.of(), "camera")),
            }
        }
        let mut node = crate::node::Node::camera(name, cam.eye, cam.at);
        if let Kind::Camera { up, projection, .. } = &mut node.kind {
            *up = cam.up;
            *projection = cam.projection;
        }
        self.insert(node)?;
        Ok(())
    }

    pub fn draw_list(&self) -> Result<DrawList, Error> {
        self.draw_list_with(&Geometry::new(), &Materials::new(), &mut Fonts::new())
    }

    pub fn draw_list_with(
        &self,
        geometry: &Geometry,
        materials: &Materials,
        fonts: &mut Fonts,
    ) -> Result<DrawList, Error> {
        self.draw_list_layer(geometry, materials, fonts, Layer::All)
    }

    /// [`Self::draw_list_with`] over one [`Layer`]: the static room once,
    /// the few dynamic nodes every frame. Each list's
    /// [`DrawList::geometry`] covers only its own prims, so a pose of the
    /// dynamic nodes leaves the static list's fingerprint — and whatever a
    /// backend keyed by it — alone.
    pub fn draw_list_layer(
        &self,
        geometry: &Geometry,
        materials: &Materials,
        fonts: &mut Fonts,
        layer: Layer,
    ) -> Result<DrawList, Error> {
        let camera = camera_of(self)?;
        let t_matrix = Stopwatch::start();
        let worlds = self.world_matrices()?;
        let matrix_us = t_matrix.us();
        let dynamic = match layer {
            Layer::All => std::collections::HashSet::new(),
            Layer::Static | Layer::Dynamic => self.dynamic_nodes(),
        };
        let kept = |n: &crate::node::Node| {
            matches!(n.kind, Kind::Light { .. }) || layer.keeps(dynamic.contains(n.name.as_str()))
        };

        let mut lights = Vec::new();
        let mut quads = Vec::new();
        let mut meshes = Vec::new();
        let mut labels = Vec::new();
        let t_prims = Stopwatch::start();
        for n in self.nodes() {
            if !kept(n) {
                continue;
            }
            let m = *worlds
                .get(&n.name)
                .ok_or_else(|| Error::UnknownNode(n.name.clone()))?;
            match &n.kind {
                Kind::Light {
                    lamp,
                    color,
                    intensity,
                } => {
                    let world = match lamp {
                        Lamp::Dir { dir } => WorldLamp::Dir {
                            dir: transform_dir(m, *dir),
                        },
                        Lamp::Point { range } => WorldLamp::Point {
                            pos: transform_point(m, Vec3::ZERO),
                            range: *range,
                        },
                        Lamp::Spot { dir, range, cone } => WorldLamp::Spot {
                            pos: transform_point(m, Vec3::ZERO),
                            dir: transform_dir(m, *dir).normalized(),
                            range: *range,
                            cone: *cone,
                        },
                    };
                    lights.push(LightParams {
                        lamp: world,
                        color: *color,
                        intensity: *intensity,
                        name: n.name.clone(),
                    });
                }
                Kind::Quad { w, h, bind } => {
                    let surf = bind.resolve(materials)?;
                    let hx = *w * 0.5;
                    let hy = *h * 0.5;
                    let centre = transform_point(m, Vec3::ZERO);
                    let axis_x = Vec3::new(
                        transform_point(m, Vec3::new(hx, 0.0, 0.0)).x - centre.x,
                        transform_point(m, Vec3::new(hx, 0.0, 0.0)).y - centre.y,
                        transform_point(m, Vec3::new(hx, 0.0, 0.0)).z - centre.z,
                    );
                    let axis_y = Vec3::new(
                        transform_point(m, Vec3::new(0.0, hy, 0.0)).x - centre.x,
                        transform_point(m, Vec3::new(0.0, hy, 0.0)).y - centre.y,
                        transform_point(m, Vec3::new(0.0, hy, 0.0)).z - centre.z,
                    );
                    let normal = axis_x.cross(axis_y).normalized();
                    quads.push(WorldQuad {
                        name: n.name.clone(),
                        w: *w,
                        h: *h,
                        shade: surf.shade,
                        color: surf.color,
                        finish: surf.finish,
                        image: surf.image.clone(),
                        centre,
                        axis_x,
                        axis_y,
                        normal,
                    });
                }
                Kind::Mesh {
                    prim,
                    geom,
                    bind,
                    pose,
                    ..
                } => {
                    let surf = bind.resolve(materials)?;
                    // Stock prims are tessellated once per shape and shared:
                    // a pose moves a mesh, it never changes its local verts.
                    // A model is every part it was authored with, each in
                    // its own surface — unless the node names one (`c=`,
                    // `m=`, `mat=`), which then dresses every part.
                    type Part = (std::sync::Arc<crate::mesh::Tessellation>, crate::Surface);
                    let parts: Vec<Part> = match prim {
                        Prim::Geom => {
                            let key = geom.as_deref().ok_or(Error::MeshNeedsGeom)?;
                            if let Some(blob) = geometry.get(key) {
                                vec![(
                                    std::sync::Arc::new(crate::mesh::Tessellation {
                                        verts: blob.verts.clone(),
                                        indices: blob.indices.clone(),
                                        rim_index: None,
                                        back_index: None,
                                    }),
                                    surf.clone(),
                                )]
                            } else if let Some(model) = geometry.model(key) {
                                let own = !matches!(
                                    bind,
                                    crate::SurfaceBind::Inline(s) if s.is_default()
                                );
                                // Posed: the rig's clip at the node's time,
                                // each part skinned on the CPU.
                                let mats = match pose {
                                    Some(p) => {
                                        let unknown =
                                            || Error::UnknownPose(n.name.clone(), p.clip.clone());
                                        let rig = geometry.rig(key).ok_or_else(unknown)?;
                                        let clip = rig.clip(&p.clip).ok_or_else(unknown)?;
                                        Some(rig.matrices(Some((clip, p.t))))
                                    }
                                    None => None,
                                };
                                model
                                    .iter()
                                    .map(|p| {
                                        let s = if own { surf.clone() } else { p.surface.clone() };
                                        let tess = match (&mats, &p.skin) {
                                            (Some(mats), Some(skin)) => {
                                                std::sync::Arc::new(crate::mesh::Tessellation {
                                                    verts: crate::rig::skin(skin, mats),
                                                    ..(*p.tess).clone()
                                                })
                                            }
                                            _ => p.tess.clone(),
                                        };
                                        (tess, s)
                                    })
                                    .collect()
                            } else {
                                return Err(Error::UnknownGeom(key.to_string()));
                            }
                        }
                        Prim::Box | Prim::Plane | Prim::Sphere | Prim::Slab { .. } => {
                            vec![(crate::mesh::tessellate_shared(*prim), surf.clone())]
                        }
                    };
                    for (tess, surf) in parts {
                        let centre = transform_point(m, Vec3::ZERO);
                        let (hx, hy) = match prim {
                            Prim::Slab { w, h, .. } => (*w * 0.5, *h * 0.5),
                            _ => (0.5, 0.5),
                        };
                        let axis_x = transform_point(m, Vec3::new(hx, 0.0, 0.0)) - centre;
                        let axis_y = transform_point(m, Vec3::new(0.0, hy, 0.0)) - centre;
                        let axis_z = transform_dir(m, Vec3::new(0.0, 0.0, 1.0));
                        // One inverse per mesh, not per vertex.
                        let nxf = NormalXf::of(m);
                        let verts = tess
                            .verts
                            .iter()
                            .map(|v| (transform_point(m, v.pos), nxf.apply(v.nrm), v.uv, v.rgb))
                            .collect();
                        meshes.push(WorldMesh {
                            name: n.name.clone(),
                            prim: *prim,
                            geom: geom.clone(),
                            shade: surf.shade,
                            color: surf.color,
                            finish: surf.finish,
                            image: surf.image.clone(),
                            image_back: surf.image_back.clone(),
                            rim_index: tess.rim_index,
                            back_index: tess.back_index,
                            centre,
                            axis_x,
                            axis_y,
                            axis_z,
                            verts,
                            indices: tess.indices.clone(),
                            wear: Vec::new(),
                        });
                    }
                }
                Kind::Label { .. } | Kind::Group | Kind::Camera { .. } => {}
            }
        }
        let prims_us = t_prims.us();

        let t_labels = Stopwatch::start();
        for n in self.nodes() {
            let Kind::Label {
                font,
                size,
                text,
                bind,
            } = &n.kind
            else {
                continue;
            };
            if !kept(n) {
                continue;
            }
            let m = *worlds
                .get(&n.name)
                .ok_or_else(|| Error::UnknownNode(n.name.clone()))?;
            let surf = bind.resolve(materials)?;
            let layout = fonts.layout(font, *size, text)?;
            let hx = layout.w * 0.5;
            let hy = layout.h * 0.5;
            let centre = transform_point(m, Vec3::ZERO);
            let axis_x = transform_point(m, Vec3::new(hx, 0.0, 0.0)) - centre;
            let axis_y = transform_point(m, Vec3::new(0.0, hy, 0.0)) - centre;
            let normal = axis_x.cross(axis_y).normalized();
            let mut glyphs = Vec::new();
            for g in &layout.glyphs {
                let p0 = transform_point(m, Vec3::new(g.x, g.y, 0.0));
                let p1 = transform_point(m, Vec3::new(g.x + g.w, g.y, 0.0));
                let p2 = transform_point(m, Vec3::new(g.x + g.w, g.y + g.h, 0.0));
                let p3 = transform_point(m, Vec3::new(g.x, g.y + g.h, 0.0));
                glyphs.push(WorldGlyph {
                    corners: [p0, p1, p2, p3],
                    uv: [[g.u0, g.v1], [g.u1, g.v1], [g.u1, g.v0], [g.u0, g.v0]],
                    atlas: g.atlas.clone(),
                });
            }
            labels.push(WorldLabel {
                name: n.name.clone(),
                w: layout.w,
                h: layout.h,
                shade: surf.shade,
                color: surf.color,
                centre,
                axis_x,
                axis_y,
                normal,
                glyphs,
                missing: layout.missing,
            });
        }
        let labels_us = t_labels.us();
        let geometry = fingerprint(&lights, &quads, &meshes, &labels);

        Ok(DrawList {
            camera,
            lights,
            quads,
            meshes,
            labels,
            cost: FlattenCost {
                matrix_us,
                prims_us,
                labels_us,
            },
            geometry,
        })
    }
}

impl DrawList {
    /// Retake [`Self::geometry`] after editing the prims in place.
    pub fn refingerprint(&mut self) {
        self.geometry = fingerprint(&self.lights, &self.quads, &self.meshes, &self.labels);
    }

    /// Keep only `layer`'s prims of a list flattened from `scene` (lights
    /// stay), and retake the fingerprint. For a list already flattened
    /// whole — and perhaps edited in place since, a bake into its vertex
    /// tints — that a backend should hold resident without its dynamic
    /// nodes: the same prims [`Scene::draw_list_layer`] would keep.
    pub fn retain_layer(&mut self, scene: &Scene, layer: Layer) {
        if layer == Layer::All {
            return;
        }
        let dynamic = scene.dynamic_nodes();
        let keep = |name: &str| layer.keeps(dynamic.contains(name));
        self.quads.retain(|q| keep(&q.name));
        self.meshes.retain(|m| keep(&m.name));
        self.labels.retain(|l| keep(&l.name));
        self.refingerprint();
    }

    /// The closest hit across several lists drawn as one frame — a static
    /// list and its dynamic one — as [`Self::hit_ndc_with`] finds it in each.
    pub fn hit_ndc_across<'a>(
        lists: &[&'a DrawList],
        ndc_x: f32,
        ndc_y: f32,
        aspect: f32,
        images: &Images,
    ) -> Option<Hit<'a>> {
        lists
            .iter()
            .filter_map(|l| l.hit_ndc_with(ndc_x, ndc_y, aspect, images))
            .min_by(|a, b| a.t.total_cmp(&b.t))
    }

    /// Walk/orbit only move the camera. World prims stay; retarget view.
    pub fn set_camera_from(&mut self, scene: &Scene) -> Result<(), Error> {
        self.camera = camera_of(scene)?;
        Ok(())
    }

    pub fn set_camera(&mut self, cam: CameraParams) {
        self.camera = cam;
    }

    /// Counts only — flatten/present cost without dumping every prim.
    pub fn census(&self) -> String {
        let mesh_verts: usize = self.meshes.iter().map(|m| m.verts.len()).sum();
        let mesh_idx: usize = self.meshes.iter().map(|m| m.indices.len()).sum();
        let glyphs: usize = self.labels.iter().map(|l| l.glyphs.len()).sum();
        format!(
            "census\nquads={} meshes={} mesh_verts={} mesh_idx={} labels={} glyphs={} lights={}\n",
            self.quads.len(),
            self.meshes.len(),
            mesh_verts,
            mesh_idx,
            self.labels.len(),
            glyphs,
            self.lights.len(),
        )
    }

    /// Tight agent view of what will be drawn — no matrices.
    pub fn dump(&self) -> String {
        let mut out = String::from("draw\n");
        let projection = match self.camera.projection {
            Projection::Perspective { fov } => format!("fov={}", compact_f(fov)),
            Projection::Ortho { span } => format!("span={}", compact_f(span)),
        };
        out.push_str(&format!(
            "cam {} eye={},{},{} at={},{},{} {projection}\n",
            self.camera.name,
            compact_f(self.camera.eye.x),
            compact_f(self.camera.eye.y),
            compact_f(self.camera.eye.z),
            compact_f(self.camera.at.x),
            compact_f(self.camera.at.y),
            compact_f(self.camera.at.z),
        ));
        for l in &self.lights {
            match l.lamp {
                WorldLamp::Dir { dir } => {
                    out.push_str(&format!(
                        "lit {} Dir dir={},{},{} i={}\n",
                        l.name,
                        compact_f(dir.x),
                        compact_f(dir.y),
                        compact_f(dir.z),
                        compact_f(l.intensity),
                    ));
                }
                WorldLamp::Point { pos, range } => {
                    out.push_str(&format!(
                        "lit {} Point at={},{},{} range={} i={}\n",
                        l.name,
                        compact_f(pos.x),
                        compact_f(pos.y),
                        compact_f(pos.z),
                        compact_f(range),
                        compact_f(l.intensity),
                    ));
                }
                WorldLamp::Spot {
                    pos,
                    dir,
                    range,
                    cone,
                } => {
                    out.push_str(&format!(
                        "lit {} Spot at={},{},{} dir={},{},{} range={} cone={} i={}\n",
                        l.name,
                        compact_f(pos.x),
                        compact_f(pos.y),
                        compact_f(pos.z),
                        compact_f(dir.x),
                        compact_f(dir.y),
                        compact_f(dir.z),
                        compact_f(range),
                        compact_f(cone),
                        compact_f(l.intensity),
                    ));
                }
            }
        }
        for q in &self.quads {
            out.push_str(&format!(
                "quad {} {}x{} at={},{},{}",
                q.name,
                compact_f(q.w),
                compact_f(q.h),
                compact_f(q.centre.x),
                compact_f(q.centre.y),
                compact_f(q.centre.z),
            ));
            if let Some(m) = &q.image {
                out.push_str(" m=");
                out.push_str(m);
            }
            if q.shade != Shade::Lambert {
                out.push_str(" sh=");
                out.push_str(q.shade.as_str());
            }
            dump_finish(q.finish, &mut out);
            out.push('\n');
        }
        for mesh in &self.meshes {
            out.push_str(&format!(
                "mesh {} {} at={},{},{}",
                mesh.name,
                mesh.prim.as_str(),
                compact_f(mesh.centre.x),
                compact_f(mesh.centre.y),
                compact_f(mesh.centre.z),
            ));
            if let Some(g) = &mesh.geom {
                out.push_str(" g=");
                out.push_str(g);
            }
            if let Some(m) = &mesh.image {
                out.push_str(" m=");
                out.push_str(m);
            }
            if let Some(m) = &mesh.image_back {
                out.push_str(" mb=");
                out.push_str(m);
            }
            if mesh.shade != Shade::Lambert {
                out.push_str(" sh=");
                out.push_str(mesh.shade.as_str());
            }
            dump_finish(mesh.finish, &mut out);
            out.push('\n');
        }
        for lab in &self.labels {
            out.push_str(&format!(
                "label {} {}x{} at={},{},{} glyphs={}",
                lab.name,
                compact_f(lab.w),
                compact_f(lab.h),
                compact_f(lab.centre.x),
                compact_f(lab.centre.y),
                compact_f(lab.centre.z),
                lab.glyphs.len(),
            ));
            if lab.shade != Shade::Unlit {
                out.push_str(" sh=");
                out.push_str(lab.shade.as_str());
            }
            if !lab.missing.is_empty() {
                out.push_str(" missing=");
                for (i, cp) in lab.missing.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&format!("U+{cp:04X}"));
                }
            }
            out.push('\n');
        }
        out
    }

    pub fn view_proj(&self, aspect: f32) -> Mat4 {
        let view = mat4_look_at(self.camera.eye, self.camera.at, self.camera.up);
        let proj = match self.camera.projection {
            Projection::Perspective { fov } => mat4_perspective(fov, aspect, NEAR, FAR),
            Projection::Ortho { span } => mat4_ortho(span, aspect, NEAR, FAR),
        };
        mat4_mul(proj, view)
    }

    /// Where to aim at `name`: the centre of the bounds of every mesh it
    /// draws (a model's origin is often at its feet, so aiming there hits
    /// the floor), else its world origin (a quad's or label's centre).
    pub fn aim_point(&self, scene: &Scene, name: &str) -> Option<Vec3> {
        let mut lo = Vec3::new(f32::MAX, f32::MAX, f32::MAX);
        let mut hi = Vec3::new(f32::MIN, f32::MIN, f32::MIN);
        let mut any = false;
        for m in self.meshes.iter().filter(|m| m.name == name) {
            for (p, _, _, _) in &m.verts {
                lo = Vec3::new(lo.x.min(p.x), lo.y.min(p.y), lo.z.min(p.z));
                hi = Vec3::new(hi.x.max(p.x), hi.y.max(p.y), hi.z.max(p.z));
                any = true;
            }
        }
        if any {
            return Some((lo + hi) * 0.5);
        }
        let world = scene.world_matrix(name).ok()?;
        Some(transform_point(world, Vec3::ZERO))
    }

    /// Where world point `p` is drawn, as ndc (y up), through
    /// [`Self::view_proj`] — the matrix both backends draw with and
    /// [`Self::hit_ndc`] picks with. `None` behind the eye.
    pub fn project_ndc(&self, p: Vec3, aspect: f32) -> Option<(f32, f32)> {
        let c = crate::math::transform_vec4(self.view_proj(aspect), [p.x, p.y, p.z, 1.0]);
        if c[3] <= 1e-6 {
            return None;
        }
        Some((c[0] / c[3], c[1] / c[3]))
    }

    /// Closest two-sided geometry. Does not sample images — a transparent
    /// PNG still occupies its whole quad/slab. Prefer [`Self::hit_with`]
    /// when pixels are interned (CNFT stacks, punched cards).
    pub fn hit(&self, origin: Vec3, dir: Vec3) -> Option<Hit<'_>> {
        self.hit_filtered(origin, dir, None)
    }

    /// Closest **opaque** hit. Front samples `m=`, back samples `mb=`
    /// only (omitted `mb=` is unprinted stock, not a flipped front).
    /// Rim is solid, labels use the layout bbox. Missing image keys are
    /// opaque so a dump without [`Images`] still picks. Texels at or
    /// below [`ALPHA_CUTOFF`] are skipped so the ray continues.
    pub fn hit_with(&self, origin: Vec3, dir: Vec3, images: &Images) -> Option<Hit<'_>> {
        self.hit_filtered(origin, dir, Some(images))
    }

    fn hit_filtered<'a>(
        &'a self,
        origin: Vec3,
        dir: Vec3,
        images: Option<&Images>,
    ) -> Option<Hit<'a>> {
        let dir = dir.normalized();
        if dir.length() < 1e-8 {
            return None;
        }
        let mut hits: Vec<Hit<'a>> = Vec::new();
        for q in &self.quads {
            let [p0, p1, p2, p3] = q.corners();
            // Same UVs as the wgpu path.
            let corners = [
                (p0, [0.0, 1.0]),
                (p1, [1.0, 1.0]),
                (p2, [1.0, 0.0]),
                (p3, [0.0, 0.0]),
            ];
            for idx in [[0, 1, 2], [0, 2, 3]] {
                let (a, uv0) = corners[idx[0]];
                let (b, uv1) = corners[idx[1]];
                let (c, uv2) = corners[idx[2]];
                if let Some(tri) = ray_triangle(origin, dir, a, b, c) {
                    hits.push(Hit {
                        name: q.name.as_str(),
                        t: tri.t,
                        point: origin + dir * tri.t,
                        uv: lerp_uv(uv0, uv1, uv2, tri.u, tri.v),
                        face: if tri.front {
                            HitFace::Front
                        } else {
                            HitFace::Back
                        },
                    });
                }
            }
        }
        for mesh in &self.meshes {
            for (k, idx) in mesh.indices.as_chunks::<3>().0.iter().enumerate() {
                let start = (k * 3) as u32;
                let (a, _, uv0, _) = mesh.verts[idx[0] as usize];
                let (b, _, uv1, _) = mesh.verts[idx[1] as usize];
                let (c, _, uv2, _) = mesh.verts[idx[2] as usize];
                if let Some(tri) = ray_triangle(origin, dir, a, b, c) {
                    hits.push(Hit {
                        name: mesh.name.as_str(),
                        t: tri.t,
                        point: origin + dir * tri.t,
                        uv: lerp_uv(uv0, uv1, uv2, tri.u, tri.v),
                        face: mesh_face_at(mesh, start, a, b, c),
                    });
                }
            }
        }
        for lab in &self.labels {
            let [p0, p1, p2, p3] = lab.corners();
            let corners = [
                (p0, [0.0, 1.0]),
                (p1, [1.0, 1.0]),
                (p2, [1.0, 0.0]),
                (p3, [0.0, 0.0]),
            ];
            for idx in [[0, 1, 2], [0, 2, 3]] {
                let (a, uv0) = corners[idx[0]];
                let (b, uv1) = corners[idx[1]];
                let (c, uv2) = corners[idx[2]];
                if let Some(tri) = ray_triangle(origin, dir, a, b, c) {
                    hits.push(Hit {
                        name: lab.name.as_str(),
                        t: tri.t,
                        point: origin + dir * tri.t,
                        uv: lerp_uv(uv0, uv1, uv2, tri.u, tri.v),
                        face: if tri.front {
                            HitFace::Front
                        } else {
                            HitFace::Back
                        },
                    });
                }
            }
        }
        hits.sort_by(|a, b| a.t.total_cmp(&b.t));
        hits.into_iter()
            .find(|h| images.is_none_or(|img| self.opaque_at(h, img)))
    }

    fn opaque_at(&self, hit: &Hit<'_>, images: &Images) -> bool {
        if hit.face == HitFace::Edge {
            return true;
        }
        if self.labels.iter().any(|l| l.name == hit.name) {
            return true;
        }
        let key = if let Some(q) = self.quads.iter().find(|q| q.name == hit.name) {
            q.image.as_deref()
        } else if let Some(m) = self.meshes.iter().find(|m| m.name == hit.name) {
            match hit.face {
                HitFace::Back => m.image_back.as_deref(),
                _ => m.image.as_deref(),
            }
        } else {
            return true;
        };
        let Some(key) = key else {
            // No texture: unprinted slab back does not occupy the ray (matches
            // the GPU skipping that batch). Front/edge without m= stay solid.
            return hit.face != HitFace::Back;
        };
        images.alpha_at(key, hit.uv) > ALPHA_CUTOFF
    }

    /// NDC x,y in [-1, 1], y up. Uses the same view-projection as rasterise.
    pub fn hit_ndc(&self, ndc_x: f32, ndc_y: f32, aspect: f32) -> Option<Hit<'_>> {
        self.hit_ndc_filtered(ndc_x, ndc_y, aspect, None)
    }

    pub fn hit_ndc_with(
        &self,
        ndc_x: f32,
        ndc_y: f32,
        aspect: f32,
        images: &Images,
    ) -> Option<Hit<'_>> {
        self.hit_ndc_filtered(ndc_x, ndc_y, aspect, Some(images))
    }

    fn hit_ndc_filtered(
        &self,
        ndc_x: f32,
        ndc_y: f32,
        aspect: f32,
        images: Option<&Images>,
    ) -> Option<Hit<'_>> {
        if aspect <= 0.0 {
            return None;
        }
        let inv = mat4_inverse(self.view_proj(aspect))?;
        // Both projections give a straight line through the clip box, so the
        // ray is the near point to the far point. Unprojecting the eye instead
        // is only right for a perspective camera; an orthographic one has a
        // different ray through every pixel and they are all parallel.
        let near = unproject(inv, Vec3::new(ndc_x, ndc_y, -1.0))?;
        let far = unproject(inv, Vec3::new(ndc_x, ndc_y, 1.0))?;
        self.hit_filtered(near, far - near, images)
    }
}

/// Texels at or below this alpha do not occupy the pick ray (matches GPU discard).
pub const ALPHA_CUTOFF: u8 = 8;

fn mesh_face_at(mesh: &WorldMesh, start: u32, a: Vec3, b: Vec3, c: Vec3) -> HitFace {
    match (mesh.rim_index, mesh.back_index) {
        (_, Some(back)) if start >= back => HitFace::Back,
        (Some(r), _) if start >= r => HitFace::Edge,
        (Some(_), _) => HitFace::Front,
        _ => mesh_face(mesh.prim, a, b, c, mesh.axis_z),
    }
}

fn mesh_face(prim: Prim, a: Vec3, b: Vec3, c: Vec3, axis_z: Vec3) -> HitFace {
    if prim == Prim::Sphere {
        return HitFace::Front;
    }
    let n = (b - a).cross(c - a).normalized();
    let align = n.dot(axis_z);
    if align > 0.5 {
        HitFace::Front
    } else if align < -0.5 {
        HitFace::Back
    } else {
        HitFace::Edge
    }
}

#[cfg(test)]
mod layer_tests {
    use super::*;

    /// A room (a floor quad and a box) with a dynamic group of steam: one
    /// puff tagged on the group, one label under it, and a lamp.
    fn room() -> Scene {
        Scene::from_dump(
            "sg1\n\
             floor Quad 4x4 r=-1.5708,0,0\n\
             crate Mesh Box t=0,0.4,0\n\
             fx Group tag=dynamic\n\
             puff Quad 1x1 p=fx t=0,1,0 c=ffffff80\n\
             orb Mesh Sphere p=fx t=1,1,0\n\
             cam Camera eye=0,2,5 at=0,0.5,0\n\
             sun Light Dir dir=0,-1,0\n",
        )
        .unwrap()
    }

    fn flatten(scene: &Scene, layer: Layer) -> DrawList {
        scene
            .draw_list_layer(
                &Geometry::new(),
                &Materials::new(),
                &mut Fonts::new(),
                layer,
            )
            .unwrap()
    }

    fn names(list: &DrawList) -> Vec<&str> {
        let mut out: Vec<&str> = list
            .quads
            .iter()
            .map(|q| q.name.as_str())
            .chain(list.meshes.iter().map(|m| m.name.as_str()))
            .collect();
        out.sort_unstable();
        out
    }

    #[test]
    fn a_tag_makes_a_node_and_its_children_dynamic() {
        let scene = room();
        let mut dynamic: Vec<&str> = scene.dynamic_nodes().into_iter().collect();
        dynamic.sort_unstable();
        assert_eq!(dynamic, ["fx", "orb", "puff"]);
        assert!(Scene::from_dump("sg1\na Quad 1x1\n")
            .unwrap()
            .dynamic_nodes()
            .is_empty());
    }

    #[test]
    fn layers_partition_the_prims_and_share_the_lights() {
        let scene = room();
        let all = flatten(&scene, Layer::All);
        let still = flatten(&scene, Layer::Static);
        let moving = flatten(&scene, Layer::Dynamic);
        assert_eq!(names(&all), ["crate", "floor", "orb", "puff"]);
        assert_eq!(names(&still), ["crate", "floor"]);
        assert_eq!(names(&moving), ["orb", "puff"]);
        assert_eq!(still.lights.len(), 1);
        assert_eq!(moving.lights.len(), 1);
        // The whole list is the one it always was.
        let whole = scene
            .draw_list_with(&Geometry::new(), &Materials::new(), &mut Fonts::new())
            .unwrap();
        assert_eq!(whole.geometry, all.geometry);
        assert_eq!(whole.dump(), all.dump());
    }

    /// Posing a dynamic node moves the dynamic list's fingerprint and leaves
    /// the static one's: what a backend keeps resident is not re-sent.
    #[test]
    fn the_static_fingerprint_ignores_dynamic_prims() {
        let mut scene = room();
        let still = flatten(&scene, Layer::Static);
        let moving = flatten(&scene, Layer::Dynamic);
        let all = flatten(&scene, Layer::All);
        scene.get_mut("puff").unwrap().xf.t = Vec3::new(0.3, 1.4, 0.1);
        scene.get_mut("fx").unwrap().xf.r = Vec3::new(0.0, 0.7, 0.0);
        assert_eq!(flatten(&scene, Layer::Static).geometry, still.geometry);
        assert_ne!(flatten(&scene, Layer::Dynamic).geometry, moving.geometry);
        assert_ne!(flatten(&scene, Layer::All).geometry, all.geometry);
        // A static edit moves the static fingerprint, as before.
        scene.get_mut("crate").unwrap().xf.t = Vec3::new(0.0, 0.5, 0.0);
        assert_ne!(flatten(&scene, Layer::Static).geometry, still.geometry);
    }

    /// Filtering a whole list is the static flatten, fingerprint and all.
    #[test]
    fn retaining_a_layer_is_flattening_it() {
        let scene = room();
        let mut list = flatten(&scene, Layer::All);
        list.retain_layer(&scene, Layer::Static);
        let still = flatten(&scene, Layer::Static);
        assert_eq!(names(&list), names(&still));
        assert_eq!(list.geometry, still.geometry);
    }

    /// A pick over the static and dynamic lists finds the nearer of the two.
    #[test]
    fn a_pick_across_lists_takes_the_nearest() {
        let scene = Scene::from_dump(
            "sg1\n\
             wall Quad 4x4\n\
             fx Group tag=dynamic\n\
             puff Quad 1x1 p=fx t=0,0,1\n\
             cam Camera eye=0,0,5 at=0,0,0\n",
        )
        .unwrap();
        let still = flatten(&scene, Layer::Static);
        let moving = flatten(&scene, Layer::Dynamic);
        let images = Images::new();
        let hit = DrawList::hit_ndc_across(&[&still, &moving], 0.0, 0.0, 1.0, &images).unwrap();
        assert_eq!(hit.name, "puff");
        let hit = DrawList::hit_ndc_across(&[&still, &moving], 0.5, 0.5, 1.0, &images).unwrap();
        assert_eq!(hit.name, "wall");
    }
}
