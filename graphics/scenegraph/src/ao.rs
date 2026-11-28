//! Baked ambient occlusion: darken mesh vertices where geometry crowds them.
//!
//! A static scene is flattened once, so its contact shadows can be baked once
//! on the CPU and carried in the vertex tint (`WorldMesh::verts[i].3`) that
//! every backend already multiplies in. [`bake`] voxelises the opaque lit
//! geometry into a coarse occupancy grid, then marches a fixed set of
//! cosine-distributed hemisphere rays from each receiving vertex through it:
//! the occlusion is the mean of `1 - hit_distance / radius` over the rays that
//! hit. Pure, single-threaded and deterministic — the same list and params give
//! bit-identical tints.
//!
//! Per-vertex AO needs vertices where the shading changes. A floor slab is two
//! triangles, so it cannot carry a wall-junction gradient. Opt in with
//! [`AoParams::max_edge`] (off by default) to split receiver triangles whose
//! long edges need it first. Splits are marked per edge, keyed by endpoint
//! positions, and every triangle splits the marked edges it carries, so two
//! triangles sharing an edge (even across a hard edge with separate
//! vertices) split it the same way and no T-junction opens.
//!
//! Translucent meshes (alpha below 255: glass, fluid) neither occlude nor
//! receive, and unlit prims (screens, FX, posters) are left untouched and do
//! not occlude. Quads occlude but cannot receive: they carry no vertices.

use std::collections::HashMap;

use crate::draw::{DrawList, Stopwatch, WorldMesh};
use crate::material::Shade;
use crate::math::Vec3;

/// How [`bake`] darkens. Distances are in scene units (metres).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AoParams {
    /// How dark a fully enclosed vertex goes: the tint is scaled by
    /// `1 - strength * occlusion`. 0 leaves the list untouched.
    pub strength: f32,
    /// How far a ray looks for an occluder. A hit at the vertex counts fully,
    /// one at `radius` not at all.
    pub radius: f32,
    /// The voxel edge. Grown by the bake when the scene would need more than
    /// [`Self::max_cells`].
    pub cell: f32,
    /// Cap on the occupancy grid's cell count (one bit each).
    pub max_cells: usize,
    /// Hemisphere rays per vertex.
    pub rays: u32,
    /// Split receiver triangles with an edge longer than this before baking,
    /// where the occlusion varies across them, so large flat faces carry the
    /// gradient. 0 (the default) turns splitting off, so the bake changes
    /// tints only and never vertex or index counts; a split roughly doubles a
    /// lab's vertices and triples its indices. The parameters below it only
    /// matter when it is on.
    pub max_edge: f32,
    /// Triangles with an edge longer than this are split regardless: their
    /// probes are too far apart to see a small occluder between them.
    pub coarse_edge: f32,
    /// A triangle whose probed occlusion spans more than this is split.
    pub refine: f32,
    /// Triangles narrower than this (height over their longest edge) never
    /// ask for a split: thin pipes and rails, whose sides run metres long
    /// and would multiply the vertex count for little gradient.
    pub min_width: f32,
    /// A mesh with at most this much surface (m²) splits every long edge
    /// rather than probing for where it shows: even, so no streaks.
    pub uniform_area: f32,
    /// Neighbour-relaxation passes over each mesh's occlusion, to take out
    /// the voxel grid's stepping. 0 keeps the raw per-vertex values.
    pub smooth: u32,
    /// Shapes the falloff: occlusion is raised to this power before
    /// `strength` applies. Above 1 keeps the darkening to tight contacts.
    pub contrast: f32,
    /// How far from a convex crease a surface still counts as its edge, for
    /// the wear mask (`WorldMesh::wear[i][1]`): 1 on the crease, 0 this far
    /// from it. 0 leaves the edge mask at zero.
    pub edge_band: f32,
    /// The least angle between two faces, degrees, for the edge they share
    /// to be a crease: below it the surface is taken as curved, not edged.
    pub edge_angle: f32,
}

impl Default for AoParams {
    fn default() -> Self {
        Self {
            strength: 0.80,
            radius: 0.60,
            cell: 0.05,
            max_cells: 48_000_000,
            rays: 24,
            max_edge: 0.0,
            coarse_edge: 0.6,
            refine: 0.12,
            min_width: 0.06,
            uniform_area: 40.0,
            smooth: 3,
            contrast: 1.35,
            edge_band: 0.015,
            edge_angle: 40.0,
        }
    }
}

/// What one [`bake`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AoReport {
    /// Receiving vertices darkened (after splitting).
    pub vertices: usize,
    /// Vertices the split added.
    pub added_vertices: usize,
    /// Triangles voxelised as occluders (quads count as two).
    pub occluder_tris: usize,
    /// Occupancy grid dimensions and the cell edge used.
    pub grid: [usize; 3],
    pub cell: f32,
    /// Mean occlusion over the receivers, before `strength`.
    pub mean: f32,
    /// Wall time, microseconds (0 on wasm, which has no clock): the whole
    /// bake, then its phases — collecting and voxelising the occluders,
    /// splitting receivers, ray-marching their vertices.
    pub us: u64,
    pub grid_us: u64,
    pub refine_us: u64,
    pub shade_us: u64,
    /// Convex crease edges found for the wear mask, and what finding them
    /// and marking the vertices near them cost.
    pub creases: usize,
    pub edge_us: u64,
}

impl AoReport {
    pub fn dump(&self) -> String {
        let [x, y, z] = self.grid;
        format!(
            "ao\nverts={} added={} occluder_tris={} grid={x}x{y}x{z} cell={:.3} mean={:.3} \
             creases={}\nus={} grid={} refine={} shade={} edge={}\n",
            self.vertices,
            self.added_vertices,
            self.occluder_tris,
            self.cell,
            self.mean,
            self.creases,
            self.us,
            self.grid_us,
            self.refine_us,
            self.shade_us,
            self.edge_us,
        )
    }
}

fn occludes(shade: Shade, color: [u8; 4]) -> bool {
    shade == Shade::Lambert && color[3] == 255
}

/// Bake occlusion into `list`'s mesh tints and refingerprint it.
pub fn bake(list: &mut DrawList, params: &AoParams) -> AoReport {
    let clock = Stopwatch::start();
    let mut report = AoReport::default();
    if params.strength <= 0.0 || params.radius <= 0.0 || params.rays == 0 {
        return report;
    }

    // Occluder triangles, from the geometry as flattened (before any split:
    // the split does not move the surface).
    let mut tris: Vec<[Vec3; 3]> = Vec::new();
    for m in list.meshes.iter().filter(|m| occludes(m.shade, m.color)) {
        for t in m.indices.as_chunks::<3>().0 {
            tris.push([
                m.verts[t[0] as usize].0,
                m.verts[t[1] as usize].0,
                m.verts[t[2] as usize].0,
            ]);
        }
    }
    for q in list.quads.iter().filter(|q| occludes(q.shade, q.color)) {
        let c = q.corners();
        tris.push([c[0], c[1], c[2]]);
        tris.push([c[0], c[2], c[3]]);
    }
    report.occluder_tris = tris.len();
    if tris.is_empty() {
        return report;
    }

    let grid = Grid::build(&tris, params);
    report.grid = grid.dim;
    report.cell = grid.cell;
    report.grid_us = clock.us();

    let refining = Stopwatch::start();
    if params.max_edge > 0.0 {
        let probe = hemisphere(PROBE_RAYS);
        for m in list
            .meshes
            .iter_mut()
            .filter(|m| occludes(m.shade, m.color))
        {
            report.added_vertices += refine(m, &grid, &probe, params);
        }
    }
    report.refine_us = refining.us();

    let shading = Stopwatch::start();
    let dirs = hemisphere(params.rays);
    let mut total = 0.0f64;
    for m in list
        .meshes
        .iter_mut()
        .filter(|m| occludes(m.shade, m.color))
    {
        let mut occ: Vec<f32> = m
            .verts
            .iter()
            .map(|v| grid.occlusion(v.0, v.1, &dirs, params.radius))
            .collect();
        reach(&mut occ, &m.verts, &m.indices, params.radius);
        smooth(&mut occ, &m.indices, params.smooth);
        m.wear.clear();
        m.wear.reserve(m.verts.len());
        for (v, &o) in m.verts.iter_mut().zip(&occ) {
            total += f64::from(o);
            let k = 1.0 - params.strength * o.powf(params.contrast);
            let k = k.clamp(0.0, 1.0);
            v.3 = [v.3[0] * k, v.3[1] * k, v.3[2] * k];
            // The occlusion itself, beside the darkening: a look can soil a
            // crowded corner, not only shade it.
            m.wear.push([o.clamp(0.0, 1.0), 0.0]);
        }
        report.vertices += m.verts.len();
    }
    if report.vertices > 0 {
        report.mean = (total / report.vertices as f64) as f32;
    }
    report.shade_us = shading.us();

    let edging = Stopwatch::start();
    if params.edge_band > 0.0 {
        let creases = Creases::find(
            list.meshes.iter().filter(|m| occludes(m.shade, m.color)),
            params.edge_band,
            params.edge_angle,
        );
        report.creases = creases.segments.len();
        for m in list
            .meshes
            .iter_mut()
            .filter(|m| occludes(m.shade, m.color))
        {
            let edge = edge_mask(&creases, &m.verts, &m.indices);
            for (w, e) in m.wear.iter_mut().zip(edge) {
                w[1] = e;
            }
        }
    }
    report.edge_us = edging.us();
    list.refingerprint();
    report.us = clock.us();
    report
}

/// `n` unit directions in the +Z hemisphere, cosine-distributed on a
/// Fibonacci spiral: each ray carries equal weight.
fn hemisphere(n: u32) -> Vec<Vec3> {
    let golden = std::f32::consts::PI * (3.0 - 5.0f32.sqrt());
    (0..n)
        .map(|i| {
            let u = (i as f32 + 0.5) / n as f32;
            let r = u.sqrt();
            let phi = i as f32 * golden;
            Vec3::new(r * phi.cos(), r * phi.sin(), (1.0 - u).sqrt())
        })
        .collect()
}

/// An orthonormal tangent and bitangent for unit `n` (Duff et al. 2017).
fn basis(n: Vec3) -> (Vec3, Vec3) {
    let sign = if n.z >= 0.0 { 1.0 } else { -1.0 };
    let a = -1.0 / (sign + n.z);
    let b = n.x * n.y * a;
    (
        Vec3::new(1.0 + sign * n.x * n.x * a, sign * b, -sign * n.x),
        Vec3::new(b, sign + n.y * n.y * a, -n.y),
    )
}

/// One bit per cell: is any occluder surface in it.
struct Grid {
    min: Vec3,
    cell: f32,
    inv: f32,
    dim: [usize; 3],
    bits: Vec<u64>,
}

impl Grid {
    fn build(tris: &[[Vec3; 3]], params: &AoParams) -> Self {
        let mut lo = Vec3::new(f32::MAX, f32::MAX, f32::MAX);
        let mut hi = Vec3::new(f32::MIN, f32::MIN, f32::MIN);
        for p in tris.iter().flatten() {
            lo = Vec3::new(lo.x.min(p.x), lo.y.min(p.y), lo.z.min(p.z));
            hi = Vec3::new(hi.x.max(p.x), hi.y.max(p.y), hi.z.max(p.z));
        }
        let mut cell = params.cell.max(1e-3);
        let pad = Vec3::new(cell, cell, cell);
        let (lo, hi) = (lo - pad, hi + pad);
        let ext = hi - lo;
        let dims = |cell: f32| {
            [
                (ext.x / cell).ceil() as usize + 1,
                (ext.y / cell).ceil() as usize + 1,
                (ext.z / cell).ceil() as usize + 1,
            ]
        };
        let mut dim = dims(cell);
        while dim[0] * dim[1] * dim[2] > params.max_cells.max(1) {
            cell *= 1.25;
            dim = dims(cell);
        }
        let mut grid = Grid {
            min: lo,
            cell,
            inv: 1.0 / cell,
            dim,
            bits: vec![0; (dim[0] * dim[1] * dim[2]).div_ceil(64)],
        };
        // Sample each triangle at under half a cell along both edges from its
        // first corner, plus its third edge, so a surface leaves no hole a
        // ray could slip through.
        let step = cell * 0.5;
        for &[p0, p1, p2] in tris {
            // From the corner between the longest and shortest edges, so a
            // sliver (a pipe's side, metres by centimetres) costs its length
            // in samples, not its length squared.
            let l = [
                (p1 - p0).dot(p1 - p0),
                (p2 - p1).dot(p2 - p1),
                (p0 - p2).dot(p0 - p2),
            ];
            // Edge e runs from corner e to corner e + 1; the corner opposite
            // edge e is e + 2. Start at the corner not opposite either the
            // longest or the shortest: the one opposite the middle edge.
            let mut order = [0usize, 1, 2];
            order.sort_by(|&i, &j| l[i].total_cmp(&l[j]));
            let corners = [p0, p1, p2];
            let o = (order[1] + 2) % 3;
            let (a, b, c) = (corners[o], corners[(o + 1) % 3], corners[(o + 2) % 3]);
            let (ab, ac) = (b - a, c - a);
            let nu = ((ab.length() / step).ceil() as usize).max(1);
            let nv = ((ac.length() / step).ceil() as usize).max(1);
            for i in 0..=nu {
                let u = i as f32 / nu as f32;
                let jmax = ((1.0 - u) * nv as f32).floor() as usize;
                for j in 0..=jmax {
                    let v = j as f32 / nv as f32;
                    grid.set(a + ab * u + ac * v);
                }
            }
            let bc = c - b;
            let nw = ((bc.length() / step).ceil() as usize).max(1);
            for k in 0..=nw {
                grid.set(b + bc * (k as f32 / nw as f32));
            }
        }
        grid
    }

    fn index(&self, p: Vec3) -> Option<usize> {
        let x = ((p.x - self.min.x) * self.inv).floor();
        let y = ((p.y - self.min.y) * self.inv).floor();
        let z = ((p.z - self.min.z) * self.inv).floor();
        if x < 0.0 || y < 0.0 || z < 0.0 {
            return None;
        }
        let (x, y, z) = (x as usize, y as usize, z as usize);
        if x >= self.dim[0] || y >= self.dim[1] || z >= self.dim[2] {
            return None;
        }
        Some((z * self.dim[1] + y) * self.dim[0] + x)
    }

    fn set(&mut self, p: Vec3) {
        if let Some(i) = self.index(p) {
            self.bits[i >> 6] |= 1 << (i & 63);
        }
    }

    fn get(&self, p: Vec3) -> bool {
        self.index(p)
            .is_some_and(|i| self.bits[i >> 6] & (1 << (i & 63)) != 0)
    }

    /// Mean `1 - d / radius` over `dirs` (hemisphere about `normal`), 0 for
    /// a ray that reaches `radius` clear.
    fn occlusion(&self, pos: Vec3, normal: Vec3, dirs: &[Vec3], radius: f32) -> f32 {
        let len = normal.length();
        // NaN normals fail this too.
        if len.is_nan() || len <= 1e-6 {
            return 0.0;
        }
        let n = normal * (1.0 / len);
        let (t, b) = basis(n);
        // Lift off the vertex's own voxels: a surface's cells reach at most
        // a cell's diagonal from it.
        let lift = self.cell * 1.5;
        let start = pos + n * lift;
        let step = self.cell * 0.75;
        let steps = (radius / step).ceil() as usize;
        let mut sum = 0.0;
        for d in dirs {
            let dir = t * d.x + b * d.y + n * d.z;
            for s in 0..steps {
                let along = s as f32 * step;
                if self.get(start + dir * along) {
                    let dist = (along + lift * d.z).min(radius);
                    sum += 1.0 - dist / radius;
                    break;
                }
            }
        }
        sum / dirs.len() as f32
    }
}

/// Scale each vertex's occlusion by how much of its triangles the darkening
/// can actually cover: `radius` over the mean length of its edges, at most
/// one. A vertex is shaded by interpolation across every triangle it
/// touches, so a floor-slab corner at the wall foot, read at full strength,
/// would shade metres of open floor; its contact shadow reaches only
/// `radius`. Small parts (edges under `radius`) keep their full value.
fn reach(occ: &mut [f32], verts: &[Vert], indices: &[u16], radius: f32) {
    let mut sum = vec![0.0f32; occ.len()];
    let mut count = vec![0u32; occ.len()];
    for t in indices.as_chunks::<3>().0 {
        for e in 0..3 {
            let (a, b) = (t[e] as usize, t[(e + 1) % 3] as usize);
            let l = (verts[b].0 - verts[a].0).length();
            sum[a] += l;
            count[a] += 1;
            sum[b] += l;
            count[b] += 1;
        }
    }
    for ((o, &s), &c) in occ.iter_mut().zip(&sum).zip(&count) {
        if c > 0 && s > 0.0 {
            *o *= (radius * c as f32 / s).min(1.0);
        }
    }
}

/// Relax each vertex's occlusion halfway towards the mean of its edge
/// neighbours, `passes` times. The voxel grid is coarse, so a ray's first
/// hit jumps a cell at a time and neighbouring vertices (a cylinder's
/// columns) read it a step apart; this takes that aliasing out. Neighbours
/// are by index, so a hard edge (separate vertices) keeps its two sides.
fn smooth(occ: &mut [f32], indices: &[u16], passes: u32) {
    if passes == 0 {
        return;
    }
    let mut sum = vec![0.0f32; occ.len()];
    let mut count = vec![0u32; occ.len()];
    for _ in 0..passes {
        sum.fill(0.0);
        count.fill(0);
        for t in indices.as_chunks::<3>().0 {
            for e in 0..3 {
                let (a, b) = (t[e] as usize, t[(e + 1) % 3] as usize);
                sum[a] += occ[b];
                count[a] += 1;
                sum[b] += occ[a];
                count[b] += 1;
            }
        }
        for ((o, &s), &c) in occ.iter_mut().zip(&sum).zip(&count) {
            if c > 0 {
                *o = 0.5 * *o + 0.5 * s / c as f32;
            }
        }
    }
}

/// The convex crease edges of a set of meshes, in a hash grid, for
/// [`edge_mask`]: where a surface turns a corner outwards, which is where
/// paint is knocked off it.
///
/// An edge is found by its endpoint positions across every mesh at once, so
/// a hard edge (separate vertices) and an edge between two materials (two
/// meshes) are both seen. It is a crease when its two faces meet at
/// `edge_angle` or more, and convex when each lies behind the other's plane.
/// An edge with one face (an open border) is not one: nothing says which way
/// it turns.
struct Creases {
    band: f32,
    /// Grid cells are three bands wide and a segment is entered at points a
    /// band apart, so any segment within a band of a point has an entry
    /// within half a cell of it: a query reads the 8 cells around the point.
    inv: f32,
    cells: HashMap<[i32; 3], Vec<u32>, QuickBuild>,
    segments: Vec<(Vec3, Vec3)>,
}

/// The first face seen on an edge: its unit normal and its third corner.
struct EdgeFace {
    normal: Vec3,
    opposite: Vec3,
    /// Faces seen on the edge so far.
    faces: u8,
}

/// How far above the true wear at a triangle's centre its vertices may put
/// it before [`edge_mask`] scales them back.
const EDGE_SLACK: f32 = 0.15;

impl Creases {
    fn find<'a>(meshes: impl Iterator<Item = &'a WorldMesh>, band: f32, angle_deg: f32) -> Self {
        let crease = angle_deg.to_radians().cos();
        let mut edges: HashMap<([u32; 3], [u32; 3]), EdgeFace, QuickBuild> = HashMap::default();
        let mut out = Creases {
            band,
            inv: 1.0 / (band * 3.0),
            cells: HashMap::default(),
            segments: Vec::new(),
        };
        for m in meshes {
            for t in m.indices.as_chunks::<3>().0 {
                let p = [t[0], t[1], t[2]].map(|i| m.verts[i as usize].0);
                let n = (p[1] - p[0]).cross(p[2] - p[0]);
                let area = n.length();
                if area.is_nan() || area <= 1e-12 {
                    continue;
                }
                let n = n * (1.0 / area);
                for e in 0..3 {
                    let (a, b, c) = (p[e], p[(e + 1) % 3], p[(e + 2) % 3]);
                    match edges.entry(edge_key(a, b)) {
                        std::collections::hash_map::Entry::Vacant(slot) => {
                            slot.insert(EdgeFace {
                                normal: n,
                                opposite: c,
                                faces: 1,
                            });
                        }
                        std::collections::hash_map::Entry::Occupied(mut slot) => {
                            let first = slot.get_mut();
                            first.faces = first.faces.saturating_add(1);
                            // Only a two-faced edge: a third face makes it a
                            // junction, which has no one dihedral.
                            if first.faces != 2 {
                                continue;
                            }
                            let sharp = first.normal.dot(n) < crease;
                            // Convex: each face's far corner is behind the
                            // other face.
                            let scale = (c - a).length().max(1e-6);
                            let behind = first.normal.dot(c - a) < -1e-4 * scale
                                && n.dot(first.opposite - a) < 0.0;
                            if sharp && behind {
                                out.insert(a, b);
                            }
                        }
                    }
                }
            }
        }
        out
    }

    fn cell(&self, p: Vec3, offset: f32) -> [i32; 3] {
        [
            (p.x * self.inv + offset).floor() as i32,
            (p.y * self.inv + offset).floor() as i32,
            (p.z * self.inv + offset).floor() as i32,
        ]
    }

    fn insert(&mut self, a: Vec3, b: Vec3) {
        let id = self.segments.len() as u32;
        self.segments.push((a, b));
        let steps = (((b - a).length() / self.band).ceil() as usize).max(1);
        let mut last = None;
        for i in 0..=steps {
            let cell = self.cell(a + (b - a) * (i as f32 / steps as f32), 0.0);
            if last != Some(cell) {
                self.cells.entry(cell).or_default().push(id);
                last = Some(cell);
            }
        }
    }

    /// 1 on a crease, falling to 0 a band from the nearest.
    fn nearness(&self, p: Vec3) -> f32 {
        if self.segments.is_empty() {
            return 0.0;
        }
        // The 8 cells whose centres are nearest: everything within half a
        // cell of `p` is in one of them.
        let lo = self.cell(p, -0.5);
        let mut best = self.band * self.band;
        for dz in 0..2 {
            for dy in 0..2 {
                for dx in 0..2 {
                    let Some(ids) = self.cells.get(&[lo[0] + dx, lo[1] + dy, lo[2] + dz]) else {
                        continue;
                    };
                    for &id in ids {
                        let (a, b) = self.segments[id as usize];
                        let ab = b - a;
                        let u = ((p - a).dot(ab) / ab.dot(ab).max(1e-12)).clamp(0.0, 1.0);
                        let d = p - (a + ab * u);
                        best = best.min(d.dot(d));
                    }
                }
            }
        }
        1.0 - best.sqrt() / self.band
    }
}

/// Each vertex's edge wear, 0..1: how near it is to a convex crease, scaled
/// back where its triangles could not carry that honestly. A vertex value is
/// read by interpolation across every triangle the vertex is in, so a box
/// face of two triangles — every corner on an edge — would read worn all
/// over. Each triangle's centre is checked against the truth there, and
/// where the vertices overstate it (by more than [`EDGE_SLACK`]) they are
/// scaled down to what the centre allows. A bevel strip, a bolt head or a
/// narrow flange keeps its wear; a wall panel's corners lose theirs. Edge
/// wear shows where the mesh is fine enough to draw it.
fn edge_mask(creases: &Creases, verts: &[Vert], indices: &[u16]) -> Vec<f32> {
    let mut edge: Vec<f32> = verts.iter().map(|v| creases.nearness(v.0)).collect();
    let mut keep = vec![1.0f32; edge.len()];
    for t in indices.as_chunks::<3>().0 {
        let [i0, i1, i2] = [t[0], t[1], t[2]].map(usize::from);
        let claimed = (edge[i0] + edge[i1] + edge[i2]) / 3.0;
        if claimed <= EDGE_SLACK {
            continue;
        }
        let centre = (verts[i0].0 + verts[i1].0 + verts[i2].0) * (1.0 / 3.0);
        let allowed = creases.nearness(centre) + EDGE_SLACK;
        if claimed > allowed {
            let k = allowed / claimed;
            for i in [i0, i1, i2] {
                keep[i] = keep[i].min(k);
            }
        }
    }
    for (e, k) in edge.iter_mut().zip(keep) {
        *e *= k;
    }
    edge
}

/// Rays per refinement probe: a probe only has to see that occlusion changes
/// across a triangle, not how much.
const PROBE_RAYS: u32 = 12;

/// Metres between probes along an edge [`varies`] tests.
const PROBE_SPACING: f32 = 0.2;

type Vert = (Vec3, Vec3, [f32; 2], [f32; 3]);

/// A multiply-rotate hasher for the refinement's edge sets: SipHash was a
/// third of the split's time. Membership only — nothing iterates these sets,
/// so the bake's output does not depend on the hash.
#[derive(Default)]
struct Quick(u64);

impl std::hash::Hasher for Quick {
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
}

type QuickBuild = std::hash::BuildHasherDefault<Quick>;
type EdgeSet = std::collections::HashSet<([u32; 3], [u32; 3]), QuickBuild>;

/// An edge by its endpoint positions, in either order: two triangles that
/// share an edge across a hard crease (separate vertices, same positions)
/// share its key.
fn edge_key(a: Vec3, b: Vec3) -> ([u32; 3], [u32; 3]) {
    let (ka, kb) = (
        a.to_array().map(f32::to_bits),
        b.to_array().map(f32::to_bits),
    );
    if ka <= kb {
        (ka, kb)
    } else {
        (kb, ka)
    }
}

/// Would the edge `a`–`b`, shaded by interpolating its ends, miss the
/// occlusion along it by more than `params.refine`? Probed every
/// [`PROBE_SPACING`] with interpolated normals; the ends come from (and go
/// into) `ends`, by vertex index. Along the edge, not across its triangles:
/// a gradient the ends already carry needs no vertex, so a wall shaded
/// evenly darker towards the floor is left whole.
fn varies(
    grid: &Grid,
    probe: &[Vec3],
    (ia, a): (u16, &Vert),
    (ib, b): (u16, &Vert),
    ends: &mut [f32],
    params: &AoParams,
) -> bool {
    let len = (b.0 - a.0).length();
    let n = ((len / PROBE_SPACING).ceil() as usize).max(2);
    let at = |u: f32| {
        let p = a.0 * (1.0 - u) + b.0 * u;
        let normal = a.1 * (1.0 - u) + b.1 * u;
        grid.occlusion(p, normal, probe, params.radius)
    };
    let mut end = |i: u16, u: f32| {
        let slot = &mut ends[i as usize];
        if slot.is_nan() {
            *slot = at(u);
        }
        *slot
    };
    let (oa, ob) = (end(ia, 0.0), end(ib, 1.0));
    for i in 1..n {
        let u = i as f32 / n as f32;
        if (at(u) - (oa * (1.0 - u) + ob * u)).abs() > params.refine {
            return true;
        }
    }
    false
}

/// Split receiver triangles at their edge midpoints where it shows: an edge
/// over `coarse_edge`, or over `max_edge` with occlusion that [`varies`]
/// along it, is marked; then every triangle splits the marked edges it
/// carries (1, 2 or 3 of them), so the mesh stays conforming. Repeated until
/// nothing is marked, keeping each index section (`rim_index`, `back_index`)
/// in order. Stops before a pass that would overflow `u16` indices. Returns
/// the vertices added.
fn refine(mesh: &mut WorldMesh, grid: &Grid, probe: &[Vec3], params: &AoParams) -> usize {
    let start = mesh.verts.len();
    let limit = params.max_edge * params.max_edge;
    let coarse = params.coarse_edge * params.coarse_edge;
    // Edges probed and found even: an unsplit edge stays even, so it is not
    // probed again on a later pass.
    let mut even = EdgeSet::default();
    // A small mesh splits evenly: probing it edge by edge leaves its long
    // faces split in some columns and not their neighbours, which shades as
    // streaks. Only a big one (the floor, the wall) is worth the probes.
    let area: f32 = mesh
        .indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| {
            let [p0, p1, p2] = [t[0], t[1], t[2]].map(|i| mesh.verts[i as usize].0);
            (p1 - p0).cross(p2 - p0).length() * 0.5
        })
        .sum();
    let uniform = area <= params.uniform_area;
    // Each vertex's probed occlusion, shared by every edge that ends there
    // (NaN until probed). A split only appends vertices, so it stays valid.
    let mut ends: Vec<f32> = Vec::new();
    for _pass in 0..24 {
        ends.resize(mesh.verts.len(), f32::NAN);
        let mut marked = EdgeSet::default();
        for t in mesh.indices.as_chunks::<3>().0 {
            let [p0, p1, p2] = [t[0], t[1], t[2]].map(|i| mesh.verts[i as usize].0);
            let longest = (p1 - p0)
                .dot(p1 - p0)
                .max((p2 - p1).dot(p2 - p1))
                .max((p0 - p2).dot(p0 - p2));
            // Only a fat triangle asks for a split: a skinny one (a pipe's
            // side, a rail) already has vertices across the way its shading
            // changes, and splitting it along its length costs the most
            // vertices for the least gradient. It still takes the splits its
            // fat neighbours mark. A big fat triangle splits regardless: its
            // edge probes are too far apart to see a small occluder inside.
            let width = (p1 - p0).cross(p2 - p0).length() / longest.sqrt().max(1e-6);
            if width <= params.min_width {
                continue;
            }
            let fat = uniform || longest > coarse;
            for e in 0..3 {
                let (a, b) = (
                    &mesh.verts[t[e] as usize],
                    &mesh.verts[t[(e + 1) % 3] as usize],
                );
                let d = b.0 - a.0;
                let l = d.dot(d);
                if l <= limit {
                    continue;
                }
                let key = edge_key(a.0, b.0);
                if marked.contains(&key) {
                    continue;
                }
                if fat {
                    marked.insert(key);
                } else if even.contains(&key) {
                    continue;
                } else if varies(
                    grid,
                    probe,
                    (t[e], a),
                    (t[(e + 1) % 3], b),
                    &mut ends,
                    params,
                ) {
                    marked.insert(key);
                } else {
                    even.insert(key);
                }
            }
        }
        if marked.is_empty() {
            break;
        }
        let long = |verts: &[Vert], a: u16, b: u16| {
            marked.contains(&edge_key(verts[a as usize].0, verts[b as usize].0))
        };

        let mut verts = mesh.verts.clone();
        let mut mid: HashMap<(u16, u16), u16, QuickBuild> = HashMap::default();
        let mut overflow = false;
        let mut midpoint =
            |verts: &mut Vec<(Vec3, Vec3, [f32; 2], [f32; 3])>, a: u16, b: u16| -> u16 {
                let key = (a.min(b), a.max(b));
                if let Some(&m) = mid.get(&key) {
                    return m;
                }
                if verts.len() >= u16::MAX as usize {
                    overflow = true;
                    return a;
                }
                let (va, vb) = (verts[key.0 as usize], verts[key.1 as usize]);
                let n = va.1 + vb.1;
                let nl = n.length();
                let n = if nl > 1e-6 { n * (1.0 / nl) } else { va.1 };
                let m = verts.len() as u16;
                verts.push((
                    (va.0 + vb.0) * 0.5,
                    n,
                    [(va.2[0] + vb.2[0]) * 0.5, (va.2[1] + vb.2[1]) * 0.5],
                    [
                        (va.3[0] + vb.3[0]) * 0.5,
                        (va.3[1] + vb.3[1]) * 0.5,
                        (va.3[2] + vb.3[2]) * 0.5,
                    ],
                ));
                mid.insert(key, m);
                m
            };

        let total = mesh.indices.len() as u32;
        let mut cuts = vec![0u32, total];
        cuts.extend(mesh.rim_index.filter(|&i| i <= total));
        cuts.extend(mesh.back_index.filter(|&i| i <= total));
        cuts.sort_unstable();
        cuts.dedup();
        let mut indices = Vec::with_capacity(mesh.indices.len() * 2);
        let mut new_start: HashMap<u32, u32> = HashMap::new();
        for w in cuts.windows(2) {
            new_start.insert(w[0], indices.len() as u32);
            for t in mesh.indices[w[0] as usize..w[1] as usize]
                .as_chunks::<3>()
                .0
            {
                let (i0, i1, i2) = (t[0], t[1], t[2]);
                let s = [
                    long(&verts, i0, i1),
                    long(&verts, i1, i2),
                    long(&verts, i2, i0),
                ];
                match s {
                    [false, false, false] => indices.extend([i0, i1, i2]),
                    [true, true, true] => {
                        let m0 = midpoint(&mut verts, i0, i1);
                        let m1 = midpoint(&mut verts, i1, i2);
                        let m2 = midpoint(&mut verts, i2, i0);
                        indices.extend([i0, m0, m2, m0, i1, m1, m2, m1, i2, m0, m1, m2]);
                    }
                    [true, false, false] | [false, true, false] | [false, false, true] => {
                        let (a, b, c) = if s[0] {
                            (i0, i1, i2)
                        } else if s[1] {
                            (i1, i2, i0)
                        } else {
                            (i2, i0, i1)
                        };
                        let m = midpoint(&mut verts, a, b);
                        indices.extend([a, m, c, m, b, c]);
                    }
                    _ => {
                        // Two long edges, meeting at `b`; (c, a) stays.
                        let (a, b, c) = if !s[2] {
                            (i0, i1, i2)
                        } else if !s[0] {
                            (i1, i2, i0)
                        } else {
                            (i2, i0, i1)
                        };
                        let mab = midpoint(&mut verts, a, b);
                        let mbc = midpoint(&mut verts, b, c);
                        indices.extend([mab, b, mbc, a, mab, mbc, a, mbc, c]);
                    }
                }
            }
        }
        new_start.insert(total, indices.len() as u32);
        if overflow {
            break;
        }
        mesh.rim_index = mesh
            .rim_index
            .map(|i| new_start.get(&i).copied().unwrap_or(i));
        mesh.back_index = mesh
            .back_index
            .map(|i| new_start.get(&i).copied().unwrap_or(i));
        mesh.verts = verts;
        mesh.indices = indices;
    }
    mesh.verts.len() - start
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::{CameraParams, FlattenCost};
    use crate::kind::Prim;

    /// A `n`×`n` grid of quads spanning `origin + u*[0,1] + v*[0,1]`, facing
    /// `normal`.
    fn sheet(name: &str, origin: Vec3, u: Vec3, v: Vec3, n: usize, color: [u8; 4]) -> WorldMesh {
        let normal = u.cross(v).normalized();
        let mut verts = Vec::new();
        for j in 0..=n {
            for i in 0..=n {
                let (fu, fv) = (i as f32 / n as f32, j as f32 / n as f32);
                verts.push((origin + u * fu + v * fv, normal, [fu, fv], [1.0; 3]));
            }
        }
        let mut indices = Vec::new();
        let row = (n + 1) as u16;
        for j in 0..n as u16 {
            for i in 0..n as u16 {
                let a = j * row + i;
                indices.extend([a, a + 1, a + row + 1, a, a + row + 1, a + row]);
            }
        }
        WorldMesh {
            name: name.into(),
            prim: Prim::Geom,
            geom: None,
            shade: Shade::Lambert,
            color,
            finish: crate::material::Finish::DEFAULT,
            image: None,
            centre: origin,
            axis_x: u,
            axis_y: v,
            axis_z: normal,
            image_back: None,
            rim_index: None,
            back_index: None,
            verts,
            indices,
            wear: Vec::new(),
        }
    }

    /// The wear at the vertex of `mesh` nearest `at`: `[occlusion, edge]`.
    fn wear_at(list: &DrawList, mesh: &str, at: Vec3) -> [f32; 2] {
        let m = list.meshes.iter().find(|m| m.name == mesh).unwrap();
        let (i, _) = m
            .verts
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                let (da, db) = (a.0 - at, b.0 - at);
                da.dot(da).total_cmp(&db.dot(db))
            })
            .unwrap();
        m.wear[i]
    }

    /// The top (+z) and one side (+x) of a 1 m block: they meet in a convex
    /// edge along `x = 1, z = 1`. Each sheet is `n` quads a side.
    fn ridge(n: usize) -> DrawList {
        let x = Vec3::new(1.0, 0.0, 0.0);
        let y = Vec3::new(0.0, 1.0, 0.0);
        let z = Vec3::new(0.0, 0.0, 1.0);
        let grey = [200, 200, 200, 255];
        list(vec![
            sheet("top", z, x, y, n, grey),
            sheet("side", x, y, z, n, grey),
        ])
    }

    /// The bake keeps the occlusion it darkened by, per vertex, beside the
    /// tint: high in the corner's crease, nothing out on the open floor.
    #[test]
    fn the_bake_records_occlusion_beside_the_tint() {
        let mut l = corner();
        bake(&mut l, &no_split());
        for m in &l.meshes {
            assert_eq!(m.wear.len(), m.verts.len());
        }
        let crease = wear_at(&l, "floor", Vec3::new(0.0, 1.0, 0.0))[0];
        let open = wear_at(&l, "floor", Vec3::new(1.9, 1.0, 0.0))[0];
        assert!(crease > 0.25, "crease {crease}");
        assert!(open < 0.02, "open {open}");
    }

    /// A convex edge marks the vertices on it and fades over the band; a
    /// concave one (the floor meeting the wall) marks nothing.
    #[test]
    fn a_convex_edge_wears_and_a_concave_one_does_not() {
        let mut l = ridge(100);
        let banded = AoParams {
            edge_band: 0.03,
            ..no_split()
        };
        bake(&mut l, &banded);
        let on = wear_at(&l, "top", Vec3::new(1.0, 0.5, 1.0))[1];
        let near = wear_at(&l, "top", Vec3::new(0.98, 0.5, 1.0))[1];
        let far = wear_at(&l, "top", Vec3::new(0.9, 0.5, 1.0))[1];
        assert!(on > 0.95, "on the edge {on}");
        assert!(near > 0.2 && near < on, "2 cm in {near}");
        assert_eq!(far, 0.0);
        assert!(wear_at(&l, "side", Vec3::new(1.0, 0.5, 1.0))[1] > 0.95);

        let mut l = corner();
        bake(&mut l, &no_split());
        for m in &l.meshes {
            assert!(m.wear.iter().all(|w| w[1] == 0.0), "{} is edged", m.name);
        }
    }

    /// A face too coarse to draw a band — two triangles, every corner on an
    /// edge or near one — is not painted worn all over: its vertices are
    /// scaled back until the middle of each triangle reads no more than the
    /// slack over the truth there (none, half a metre from the edge).
    #[test]
    fn a_coarse_face_does_not_wear_all_over() {
        let mut l = ridge(1);
        bake(&mut l, &no_split());
        for m in &l.meshes {
            for t in m.indices.as_chunks::<3>().0 {
                let centre = t.iter().map(|&i| m.wear[i as usize][1]).sum::<f32>() / 3.0;
                assert!(centre <= EDGE_SLACK + 1e-4, "{} wears {centre}", m.name);
            }
        }
    }

    /// No band, no edge mask — and the occlusion is still recorded.
    #[test]
    fn a_zero_band_leaves_the_edge_mask_empty() {
        let mut l = ridge(20);
        let report = bake(
            &mut l,
            &AoParams {
                edge_band: 0.0,
                ..no_split()
            },
        );
        assert_eq!(report.creases, 0);
        for m in &l.meshes {
            assert_eq!(m.wear.len(), m.verts.len());
            assert!(m.wear.iter().all(|w| w[1] == 0.0));
        }
    }

    fn list(meshes: Vec<WorldMesh>) -> DrawList {
        let mut l = DrawList {
            camera: CameraParams::look("cam", Vec3::new(0.0, -5.0, 2.0), Vec3::ZERO),
            lights: Vec::new(),
            quads: Vec::new(),
            meshes,
            labels: Vec::new(),
            cost: FlattenCost::default(),
            geometry: 0,
        };
        l.refingerprint();
        l
    }

    /// A 2 m floor (z up) with a wall standing on its x = 0 edge.
    fn corner() -> DrawList {
        let x = Vec3::new(1.0, 0.0, 0.0);
        let y = Vec3::new(0.0, 1.0, 0.0);
        let z = Vec3::new(0.0, 0.0, 1.0);
        list(vec![
            sheet(
                "floor",
                Vec3::ZERO,
                x * 2.0,
                y * 2.0,
                40,
                [200, 200, 200, 255],
            ),
            sheet(
                "wall",
                Vec3::ZERO,
                y * 2.0,
                z * 2.0,
                40,
                [200, 200, 200, 255],
            ),
        ])
    }

    fn tint_at(list: &DrawList, mesh: &str, at: Vec3) -> f32 {
        let m = list.meshes.iter().find(|m| m.name == mesh).unwrap();
        m.verts
            .iter()
            .min_by(|a, b| {
                let (da, db) = (a.0 - at, b.0 - at);
                da.dot(da).total_cmp(&db.dot(db))
            })
            .unwrap()
            .3[0]
    }

    fn no_split() -> AoParams {
        AoParams {
            max_edge: 0.0,
            ..AoParams::default()
        }
    }

    /// Splitting on, probing every mesh (none counts as small).
    fn split() -> AoParams {
        AoParams {
            max_edge: 0.2,
            uniform_area: 0.0,
            ..AoParams::default()
        }
    }

    #[test]
    fn an_inside_corner_is_darker_than_an_open_plane() {
        let mut l = corner();
        let report = bake(&mut l, &no_split());
        let corner = tint_at(&l, "floor", Vec3::new(0.05, 1.0, 0.0));
        let open = tint_at(&l, "floor", Vec3::new(1.6, 1.0, 0.0));
        assert!(corner < open - 0.2, "corner {corner} open {open}");
        assert!(open > 0.97, "open plane stays lit: {open}");
        assert!(
            report.vertices > 0 && report.mean > 0.0,
            "{}",
            report.dump()
        );
    }

    #[test]
    fn translucent_and_unlit_meshes_are_untouched_and_do_not_occlude() {
        let x = Vec3::new(1.0, 0.0, 0.0);
        let y = Vec3::new(0.0, 1.0, 0.0);
        let z = Vec3::new(0.0, 0.0, 1.0);
        let mut glass = sheet(
            "glass",
            Vec3::ZERO,
            y * 2.0,
            z * 2.0,
            10,
            [200, 220, 255, 120],
        );
        glass.verts[0].3 = [0.5, 0.6, 0.7];
        let mut screen = sheet(
            "screen",
            Vec3::new(2.0, 0.0, 0.0),
            z * 2.0,
            y * 2.0,
            10,
            [0, 255, 0, 255],
        );
        screen.shade = Shade::Unlit;
        let before_glass = glass.verts.clone();
        let before_screen = screen.verts.clone();
        let mut l = list(vec![
            sheet(
                "floor",
                Vec3::ZERO,
                x * 2.0,
                y * 2.0,
                40,
                [200, 200, 200, 255],
            ),
            glass,
            screen,
        ]);
        bake(&mut l, &no_split());
        assert_eq!(l.meshes[1].verts, before_glass);
        assert_eq!(l.meshes[2].verts, before_screen);
        // Neither stands in the floor's light.
        let edge = tint_at(&l, "floor", Vec3::new(0.05, 1.0, 0.0));
        let far = tint_at(&l, "floor", Vec3::new(1.95, 1.0, 0.0));
        assert!(edge > 0.99 && far > 0.99, "edge {edge} far {far}");
    }

    #[test]
    fn the_bake_is_deterministic_and_refingerprints() {
        for params in [AoParams::default(), split()] {
            let mut a = corner();
            let mut b = corner();
            let before = a.geometry;
            bake(&mut a, &params);
            bake(&mut b, &params);
            assert_ne!(a.geometry, before);
            assert_eq!(a.geometry, b.geometry);
            for (ma, mb) in a.meshes.iter().zip(&b.meshes) {
                assert_eq!(ma.indices, mb.indices);
                assert_eq!(ma.verts.len(), mb.verts.len());
                for (va, vb) in ma.verts.iter().zip(&mb.verts) {
                    assert_eq!(va.3.map(f32::to_bits), vb.3.map(f32::to_bits));
                    assert_eq!(va.0, vb.0);
                }
            }
        }
    }

    #[test]
    fn the_default_bake_changes_tints_only() {
        let mut l = corner();
        let before = l.clone();
        let report = bake(&mut l, &AoParams::default());
        assert_eq!(report.added_vertices, 0);
        for (a, b) in l.meshes.iter().zip(&before.meshes) {
            assert_eq!(a.indices, b.indices);
            assert_eq!(a.verts.len(), b.verts.len());
            for (va, vb) in a.verts.iter().zip(&b.verts) {
                assert_eq!((va.0, va.1, va.2), (vb.0, vb.1, vb.2));
            }
        }
    }

    #[test]
    fn zero_strength_changes_nothing() {
        let mut l = corner();
        let before = l.clone();
        let params = AoParams {
            strength: 0.0,
            ..AoParams::default()
        };
        bake(&mut l, &params);
        assert_eq!(l.geometry, before.geometry);
        for (a, b) in l.meshes.iter().zip(&before.meshes) {
            assert_eq!(a.verts, b.verts);
            assert_eq!(a.indices, b.indices);
        }
    }

    #[test]
    fn a_two_triangle_floor_is_split_to_carry_the_corner() {
        let x = Vec3::new(1.0, 0.0, 0.0);
        let y = Vec3::new(0.0, 1.0, 0.0);
        let z = Vec3::new(0.0, 0.0, 1.0);
        let mut l = list(vec![
            sheet(
                "floor",
                Vec3::ZERO,
                x * 2.0,
                y * 2.0,
                1,
                [200, 200, 200, 255],
            ),
            sheet(
                "wall",
                Vec3::ZERO,
                y * 2.0,
                z * 2.0,
                1,
                [200, 200, 200, 255],
            ),
        ]);
        let report = bake(&mut l, &split());
        assert!(report.added_vertices > 0, "{}", report.dump());
        let floor = &l.meshes[0];
        // Dense where the wall shades the floor, sparse out in the open.
        let near = floor.verts.iter().filter(|v| v.0.x < 0.5).count();
        let far = floor.verts.iter().filter(|v| v.0.x > 1.5).count();
        assert!(near > 2 * far, "near the wall {near}, in the open {far}");
        // The split keeps the area: a 2 m square.
        let area: f32 = floor
            .indices
            .as_chunks::<3>()
            .0
            .iter()
            .map(|t| {
                let [a, b, c] = [t[0], t[1], t[2]].map(|i| floor.verts[i as usize].0);
                (b - a).cross(c - a).length() * 0.5
            })
            .sum();
        assert!((area - 4.0).abs() < 1e-3, "{area}");
        let corner = tint_at(&l, "floor", Vec3::new(0.0, 1.0, 0.0));
        let open = tint_at(&l, "floor", Vec3::new(1.5, 1.0, 0.0));
        assert!(corner < open - 0.2, "corner {corner} open {open}");
    }
}
