//! A triangle mesh with weld, smooth-by-angle normals and a flat SAH BVH.
//!
//! The layout is deliberately plain: positions in one `Vec`, triangles in one
//! `Vec` reordered into leaf order, and a `Vec` of 32-byte [`Node`]s whose
//! children follow their parent (`first` and `first + 1`). There is nothing
//! pointer-shaped in it, so the same vectors can be uploaded to a GPU later
//! without repacking the scene.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::math::{add, cross, dot, length, scale, sub, unit, V3};

/// A ray with a unit or unnormalised direction; distances are in scene units
/// along `dir`.
///
/// `time` is when in the shutter's opening the ray is cast: 0 as it opens, 1
/// as it closes. A mesh that moves across the shutter (see
/// [`Mesh::refit_moving`]) is met where it is at that time; a still mesh
/// ignores it. Every ray of one sample carries the same time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ray {
    pub origin: V3,
    pub dir: V3,
    pub time: f32,
}

impl Ray {
    /// A ray cast as the shutter opens.
    pub fn new(origin: V3, dir: V3) -> Self {
        Self {
            origin,
            dir,
            time: 0.0,
        }
    }

    /// This ray cast at `time` instead.
    pub fn at_time(mut self, time: f32) -> Self {
        self.time = time;
        self
    }

    /// A ray that follows from this one, at the same time.
    pub fn onward(&self, origin: V3, dir: V3) -> Self {
        Self {
            origin,
            dir,
            time: self.time,
        }
    }

    #[inline]
    pub fn at(&self, t: f32) -> V3 {
        add(self.origin, scale(self.dir, t))
    }
}

/// Where a ray met a triangle: distance along the ray and the barycentric
/// weights of its second and third corners.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub t: f32,
    pub triangle: u32,
    pub u: f32,
    pub v: f32,
}

/// A shading point handed to the host's `material` and `direct` callbacks.
///
/// `geometric` and `normal` both face the side the ray came from.
/// `barycentric` holds the weights of the triangle's corners in
/// [`Triangle::vertices`] order, so a host can interpolate its own per-vertex
/// or per-corner data (baked occlusion, edge wear, object ids).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadePoint {
    pub position: V3,
    pub normal: V3,
    pub geometric: V3,
    pub material: u32,
    /// True when the ray crossed the triangle's winding-side face.
    pub entering: bool,
    pub t: f32,
    pub triangle: u32,
    pub barycentric: [f32; 3],
}

/// How a raw mesh is prepared: corners closer than `weld` are one corner, and
/// faces meeting at under `smooth_deg` degrees share a normal.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MeshOptions {
    pub weld: f32,
    pub smooth_deg: f32,
}

/// How long a prepared mesh's edges may be: none longer than `longest`, but
/// on triangles of the materials `whole` marks, which are left as they are
/// given unless they share an edge with one that is not.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span<'a> {
    pub longest: f32,
    /// By material id; an id past its end is not whole.
    pub whole: &'a [bool],
}

impl Span<'_> {
    /// Halve every edge that is too long, and again, until none is. A new
    /// vertex's normal on each triangle is the blend of that triangle's
    /// normals at the edge's ends, so the surface shades as it did.
    fn halve(self, positions: &mut Vec<V3>, triangles: &mut Vec<Triangle>) {
        let edge = |a: u32, b: u32| (a.min(b), a.max(b));
        loop {
            let mut long = BTreeSet::new();
            for triangle in triangles.iter() {
                if self
                    .whole
                    .get(triangle.material as usize)
                    .copied()
                    .unwrap_or(false)
                {
                    continue;
                }
                for corner in 0..3 {
                    let (a, b) = (
                        triangle.vertices[corner],
                        triangle.vertices[(corner + 1) % 3],
                    );
                    let reach = length(sub(positions[a as usize], positions[b as usize]));
                    if reach > self.longest {
                        long.insert(edge(a, b));
                    }
                }
            }
            if long.is_empty() {
                return;
            }
            let mut middles: BTreeMap<(u32, u32), u32> = BTreeMap::new();
            let mut halved = Vec::with_capacity(triangles.len() * 2);
            for triangle in triangles.iter() {
                // A corner: its vertex and its normal on this triangle.
                let corner = |at: usize| (triangle.vertices[at], triangle.normals[at]);
                let mut middle = [None; 3];
                for (at, slot) in middle.iter_mut().enumerate() {
                    let ((a, a_normal), (b, b_normal)) = (corner(at), corner((at + 1) % 3));
                    if !long.contains(&edge(a, b)) {
                        continue;
                    }
                    let vertex = *middles.entry(edge(a, b)).or_insert_with(|| {
                        positions.push(scale(
                            add(positions[a as usize], positions[b as usize]),
                            0.5,
                        ));
                        positions.len() as u32 - 1
                    });
                    let blend = unit(add(a_normal, b_normal));
                    let normal = if length(blend) > 0.5 { blend } else { a_normal };
                    *slot = Some((vertex, normal));
                }
                let (a, b, c) = (corner(0), corner(1), corner(2));
                let pieces: &[[(u32, V3); 3]] = match middle {
                    [None, None, None] => &[[a, b, c]],
                    [Some(ab), None, None] => &[[a, ab, c], [ab, b, c]],
                    [None, Some(bc), None] => &[[a, b, bc], [a, bc, c]],
                    [None, None, Some(ca)] => &[[a, b, ca], [ca, b, c]],
                    [Some(ab), Some(bc), None] => &[[ab, b, bc], [a, ab, bc], [a, bc, c]],
                    [None, Some(bc), Some(ca)] => &[[ca, bc, c], [a, b, bc], [a, bc, ca]],
                    [Some(ab), None, Some(ca)] => &[[a, ab, ca], [ab, b, c], [ab, c, ca]],
                    [Some(ab), Some(bc), Some(ca)] => {
                        &[[a, ab, ca], [ab, b, bc], [ca, bc, c], [ab, bc, ca]]
                    }
                };
                halved.extend(pieces.iter().map(|piece| Triangle {
                    vertices: piece.map(|(vertex, _)| vertex),
                    normals: piece.map(|(_, normal)| normal),
                    material: triangle.material,
                }));
            }
            *triangles = halved;
        }
    }
}

/// A flat BVH node, 32 bytes: two corners, a child or triangle offset, and a
/// count. `count == 0` is an interior node whose children are `first` and
/// `first + 1`; otherwise it is a leaf over triangles `first..first + count`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Node {
    pub lo: V3,
    pub first: u32,
    pub hi: V3,
    pub count: u32,
}

/// One triangle in BVH order, with its material id and one shading normal per
/// corner (welding may leave a corner smooth on one face and flat on another).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Triangle {
    pub vertices: [u32; 3],
    pub normals: [V3; 3],
    pub material: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MeshError {
    NoTriangles,
    MaterialCount {
        triangles: usize,
        materials: usize,
    },
    IndexOutOfRange {
        triangle: usize,
        vertex: u32,
        vertices: usize,
    },
    PositionCount {
        mesh: usize,
        given: usize,
    },
    GroupCount {
        vertices: usize,
        groups: usize,
    },
    NormalCount {
        triangles: usize,
        given: usize,
    },
}

impl std::fmt::Display for MeshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MeshError::NoTriangles => {
                write!(f, "a mesh needs at least one non-degenerate triangle")
            }
            MeshError::MaterialCount {
                triangles,
                materials,
            } => write!(
                f,
                "{triangles} triangles but {materials} material ids: one id per triangle"
            ),
            MeshError::IndexOutOfRange {
                triangle,
                vertex,
                vertices,
            } => write!(
                f,
                "triangle {triangle} uses vertex {vertex}, but there are {vertices} vertices"
            ),
            MeshError::PositionCount { mesh, given } => write!(
                f,
                "the mesh has {mesh} vertices but {given} positions were given"
            ),
            MeshError::GroupCount { vertices, groups } => write!(
                f,
                "{vertices} vertices were given but {groups} groups for them"
            ),
            MeshError::NormalCount { triangles, given } => write!(
                f,
                "the mesh has {triangles} triangles but normals for {given} were given"
            ),
        }
    }
}

impl std::error::Error for MeshError {}

/// The largest number of triangles in a leaf.
const MAX_LEAF: usize = 4;
/// A cap on BVH depth, so traversal can use a fixed stack.
const MAX_DEPTH: u32 = 48;
/// Traversal stack slots; depth ≤ `MAX_DEPTH` means at most `MAX_DEPTH + 1`
/// pending nodes.
const STACK: usize = 64;
const BINS: usize = 12;

#[derive(Clone, Debug, PartialEq)]
pub struct Mesh {
    positions: Vec<V3>,
    triangles: Vec<Triangle>,
    nodes: Vec<Node>,
    /// How far each vertex travels while the shutter is open: where it is as
    /// the shutter closes, less `positions`. Empty for a still mesh.
    drift: Vec<V3>,
    /// How each triangle's corner normals change across the shutter, in the
    /// order of `triangles`. Empty for a still mesh.
    swing: Vec<[V3; 3]>,
}

/// A mesh's vertices and its triangles' corner normals at one instant, the
/// normals in the order of [`Mesh::triangles`].
#[derive(Clone, Copy, Debug)]
pub struct Pose<'a> {
    pub positions: &'a [V3],
    pub normals: &'a [[V3; 3]],
}

impl Mesh {
    /// Weld, smooth and build the BVH from an indexed raw mesh. `materials`
    /// has one id per triangle; ids are opaque to the kernel.
    pub fn build(
        positions: &[V3],
        triangles: &[[u32; 3]],
        materials: &[u32],
        options: MeshOptions,
    ) -> Result<Self, MeshError> {
        Self::prepare(positions, triangles, materials, None, options).map(|(mesh, _)| mesh)
    }

    /// As [`Mesh::build`], for a mesh made of parts that move apart: `groups`
    /// names each given vertex's part, and only corners of one part are
    /// welded, so two parts that touch stay two. Also returns where each
    /// given vertex went, which a host needs to move a part's vertices
    /// through [`Mesh::refit_posed`].
    pub fn build_grouped(
        positions: &[V3],
        triangles: &[[u32; 3]],
        materials: &[u32],
        groups: &[u32],
        options: MeshOptions,
    ) -> Result<(Self, Vec<u32>), MeshError> {
        if groups.len() != positions.len() {
            return Err(MeshError::GroupCount {
                vertices: positions.len(),
                groups: groups.len(),
            });
        }
        Self::prepare(positions, triangles, materials, Some(groups), options)
    }

    /// As [`Mesh::build`] or, with `groups`, [`Mesh::build_grouped`], and
    /// then every edge longer than `span` asks is halved until none is: the
    /// same surface and the same shading in more triangles, for a host that
    /// keeps something at each vertex and blends it between them. The
    /// vertices this adds come after the welded ones.
    pub fn build_spanned(
        positions: &[V3],
        triangles: &[[u32; 3]],
        materials: &[u32],
        groups: Option<&[u32]>,
        options: MeshOptions,
        span: Span,
    ) -> Result<(Self, Vec<u32>), MeshError> {
        if let Some(groups) = groups {
            if groups.len() != positions.len() {
                return Err(MeshError::GroupCount {
                    vertices: positions.len(),
                    groups: groups.len(),
                });
            }
        }
        Self::prepare_spanned(positions, triangles, materials, groups, options, Some(span))
    }

    fn prepare(
        positions: &[V3],
        triangles: &[[u32; 3]],
        materials: &[u32],
        groups: Option<&[u32]>,
        options: MeshOptions,
    ) -> Result<(Self, Vec<u32>), MeshError> {
        Self::prepare_spanned(positions, triangles, materials, groups, options, None)
    }

    fn prepare_spanned(
        positions: &[V3],
        triangles: &[[u32; 3]],
        materials: &[u32],
        groups: Option<&[u32]>,
        options: MeshOptions,
        span: Option<Span>,
    ) -> Result<(Self, Vec<u32>), MeshError> {
        if triangles.is_empty() {
            return Err(MeshError::NoTriangles);
        }
        if materials.len() != triangles.len() {
            return Err(MeshError::MaterialCount {
                triangles: triangles.len(),
                materials: materials.len(),
            });
        }
        for (t, tri) in triangles.iter().enumerate() {
            for &vertex in tri {
                if vertex as usize >= positions.len() {
                    return Err(MeshError::IndexOutOfRange {
                        triangle: t,
                        vertex,
                        vertices: positions.len(),
                    });
                }
            }
        }

        let (welded, remap) = weld_positions(positions, groups, options.weld);

        struct Face {
            vertices: [u32; 3],
            normal: V3,
            material: u32,
        }
        let mut faces = Vec::with_capacity(triangles.len());
        for (tri, &material) in triangles.iter().zip(materials) {
            let vertices = [
                remap[tri[0] as usize],
                remap[tri[1] as usize],
                remap[tri[2] as usize],
            ];
            let a = welded[vertices[0] as usize];
            let b = welded[vertices[1] as usize];
            let c = welded[vertices[2] as usize];
            let normal = cross(sub(b, a), sub(c, a));
            let area = length(normal);
            if area <= 0.0 || !area.is_finite() {
                continue;
            }
            faces.push(Face {
                vertices,
                normal: scale(normal, 1.0 / area),
                material,
            });
        }
        if faces.is_empty() {
            return Err(MeshError::NoTriangles);
        }

        let mut incident: Vec<Vec<u32>> = vec![Vec::new(); welded.len()];
        for (index, face) in faces.iter().enumerate() {
            for &vertex in &face.vertices {
                incident[vertex as usize].push(index as u32);
            }
        }
        let cos_limit = if options.smooth_deg >= 180.0 {
            -2.0
        } else {
            libm::cosf(options.smooth_deg.to_radians())
        };
        let mut prepared = Vec::with_capacity(faces.len());
        for (index, face) in faces.iter().enumerate() {
            let mut normals = [[0.0f32; 3]; 3];
            for (corner, &vertex) in face.vertices.iter().enumerate() {
                let mut sum = [0.0f32; 3];
                for &other in &incident[vertex as usize] {
                    let neighbour = &faces[other as usize];
                    if other as usize == index || dot(neighbour.normal, face.normal) >= cos_limit {
                        sum = add(sum, neighbour.normal);
                    }
                }
                let smoothed = unit(sum);
                normals[corner] = if length(smoothed) > 0.5 {
                    smoothed
                } else {
                    face.normal
                };
            }
            prepared.push(Triangle {
                vertices: face.vertices,
                normals,
                material: face.material,
            });
        }

        let mut welded = welded;
        if let Some(span) = span {
            span.halve(&mut welded, &mut prepared);
        }
        let (triangles, nodes) = build_bvh(&welded, prepared);
        Ok((
            Self {
                positions: welded,
                triangles,
                nodes,
                drift: Vec::new(),
                swing: Vec::new(),
            },
            remap,
        ))
    }

    pub fn positions(&self) -> &[V3] {
        &self.positions
    }

    pub fn triangles(&self) -> &[Triangle] {
        &self.triangles
    }

    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    pub fn triangle_count(&self) -> usize {
        self.triangles.len()
    }

    pub fn vertex_count(&self) -> usize {
        self.positions.len()
    }

    /// The root bounds, if the mesh built.
    pub fn bounds(&self) -> Option<(V3, V3)> {
        self.nodes.first().map(|node| (node.lo, node.hi))
    }

    /// The material id of a triangle hit.
    pub fn triangle_material(&self, triangle: u32) -> u32 {
        self.triangles[triangle as usize].material
    }

    /// As [`Mesh::refit`], for parts that turn as they move: `normals` are
    /// every triangle's corner normals in its new pose, in the order of
    /// [`Mesh::triangles`], which a refit never changes.
    pub fn refit_posed(&mut self, positions: &[V3], normals: &[[V3; 3]]) -> Result<(), MeshError> {
        if normals.len() != self.triangles.len() {
            return Err(MeshError::NormalCount {
                triangles: self.triangles.len(),
                given: normals.len(),
            });
        }
        self.refit(positions)?;
        for (triangle, posed) in self.triangles.iter_mut().zip(normals) {
            triangle.normals = *posed;
        }
        Ok(())
    }

    /// Move every vertex (same count, same order) and refit the BVH bounds
    /// without reordering triangles. Corner normals stay as baked.
    pub fn refit(&mut self, positions: &[V3]) -> Result<(), MeshError> {
        if positions.len() != self.positions.len() {
            return Err(MeshError::PositionCount {
                mesh: self.positions.len(),
                given: positions.len(),
            });
        }
        self.positions.copy_from_slice(positions);
        self.drift.clear();
        self.swing.clear();
        self.fit();
        Ok(())
    }

    /// Pose a mesh that moves while the shutter is open: where it is as the
    /// shutter opens and as it closes. A ray then meets each triangle where
    /// it is at the ray's [`Ray::time`], every vertex going straight from the
    /// one place to the other, and the BVH bounds hold the whole sweep. The
    /// mesh reports the opening pose as its positions and normals. Any other
    /// refit makes it still again.
    pub fn refit_moving(&mut self, opening: Pose, closing: Pose) -> Result<(), MeshError> {
        for pose in [opening, closing] {
            if pose.positions.len() != self.positions.len() {
                return Err(MeshError::PositionCount {
                    mesh: self.positions.len(),
                    given: pose.positions.len(),
                });
            }
            if pose.normals.len() != self.triangles.len() {
                return Err(MeshError::NormalCount {
                    triangles: self.triangles.len(),
                    given: pose.normals.len(),
                });
            }
        }
        self.positions.copy_from_slice(opening.positions);
        self.drift = closing
            .positions
            .iter()
            .zip(opening.positions)
            .map(|(end, start)| sub(*end, *start))
            .collect();
        self.swing = closing
            .normals
            .iter()
            .zip(opening.normals)
            .map(|(end, start)| [0, 1, 2].map(|corner| sub(end[corner], start[corner])))
            .collect();
        for (triangle, posed) in self.triangles.iter_mut().zip(opening.normals) {
            triangle.normals = *posed;
        }
        self.fit();
        Ok(())
    }

    /// Whether the mesh moves while the shutter is open.
    pub fn is_moving(&self) -> bool {
        !self.drift.is_empty()
    }

    /// How far each vertex travels while the shutter is open, in the order
    /// of [`Mesh::positions`]. Empty when the mesh is still.
    pub fn drift(&self) -> &[V3] {
        &self.drift
    }

    /// How each triangle's corner normals change while the shutter is open,
    /// in the order of [`Mesh::triangles`]. Empty when the mesh is still.
    pub fn swing(&self) -> &[[V3; 3]] {
        &self.swing
    }

    /// Where vertex `vertex` is at `time` across the shutter.
    #[inline]
    fn place(&self, vertex: u32, time: f32) -> V3 {
        let start = self.positions[vertex as usize];
        match self.drift.get(vertex as usize) {
            Some(drift) => add(start, scale(*drift, time)),
            None => start,
        }
    }

    /// Fit every node's bounds to where its triangles are, across the whole
    /// shutter if the mesh moves.
    fn fit(&mut self) {
        for index in (0..self.nodes.len()).rev() {
            let node = self.nodes[index];
            if node.count > 0 {
                let mut lo = [f32::INFINITY; 3];
                let mut hi = [f32::NEG_INFINITY; 3];
                for t in node.first..node.first + node.count {
                    for &vertex in &self.triangles[t as usize].vertices {
                        // A vertex goes straight from one end to the other,
                        // so its two ends bound it.
                        for p in [self.place(vertex, 0.0), self.place(vertex, 1.0)] {
                            for k in 0..3 {
                                if p[k] < lo[k] {
                                    lo[k] = p[k];
                                }
                                if p[k] > hi[k] {
                                    hi[k] = p[k];
                                }
                            }
                        }
                    }
                }
                self.nodes[index].lo = lo;
                self.nodes[index].hi = hi;
            } else {
                let left = self.nodes[node.first as usize];
                let right = self.nodes[(node.first + 1) as usize];
                self.nodes[index].lo = [
                    left.lo[0].min(right.lo[0]),
                    left.lo[1].min(right.lo[1]),
                    left.lo[2].min(right.lo[2]),
                ];
                self.nodes[index].hi = [
                    left.hi[0].max(right.hi[0]),
                    left.hi[1].max(right.hi[1]),
                    left.hi[2].max(right.hi[2]),
                ];
            }
        }
    }

    /// The nearest hit along `ray`, if any.
    pub fn trace(&self, ray: Ray) -> Option<Hit> {
        self.trace_within(ray, f32::INFINITY)
    }

    /// The nearest hit with `0 < t < t_max`.
    pub fn trace_within(&self, ray: Ray, t_max: f32) -> Option<Hit> {
        if self.nodes.is_empty() {
            return None;
        }
        let inv = [
            inverse_direction(ray.dir[0]),
            inverse_direction(ray.dir[1]),
            inverse_direction(ray.dir[2]),
        ];
        slab(&self.nodes[0], ray.origin, inv, t_max)?;
        let mut best = t_max;
        let mut result = None;
        let mut stack = [0u32; STACK];
        let mut top = 1usize;
        stack[0] = 0;
        while top > 0 {
            top -= 1;
            let node = self.nodes[stack[top] as usize];
            if node.count > 0 {
                let end = node.first + node.count;
                for triangle in node.first..end {
                    let corners = self.triangles[triangle as usize]
                        .vertices
                        .map(|vertex| self.place(vertex, ray.time));
                    if let Some((t, u, v)) = intersect_triangle(corners, ray, best) {
                        best = t;
                        result = Some(Hit { t, triangle, u, v });
                    }
                }
            } else {
                let left = node.first as usize;
                let right = left + 1;
                let hit_left = slab(&self.nodes[left], ray.origin, inv, best);
                let hit_right = slab(&self.nodes[right], ray.origin, inv, best);
                match (hit_left, hit_right) {
                    (Some(tl), Some(tr)) => {
                        let (near, far) = if tl <= tr {
                            (left, right)
                        } else {
                            (right, left)
                        };
                        debug_assert!(top + 2 <= STACK);
                        stack[top] = far as u32;
                        stack[top + 1] = near as u32;
                        top += 2;
                    }
                    (Some(_), None) => {
                        stack[top] = left as u32;
                        top += 1;
                    }
                    (None, Some(_)) => {
                        stack[top] = right as u32;
                        top += 1;
                    }
                    (None, None) => {}
                }
            }
        }
        result
    }

    /// Resolve a hit into positions, normals and material.
    pub fn sample(&self, ray: Ray, hit: Hit) -> ShadePoint {
        let triangle = &self.triangles[hit.triangle as usize];
        let [a, b, c] = triangle.vertices.map(|vertex| self.place(vertex, ray.time));
        let corner_normals = match self.swing.get(hit.triangle as usize) {
            Some(swing) => [0, 1, 2]
                .map(|corner| add(triangle.normals[corner], scale(swing[corner], ray.time))),
            None => triangle.normals,
        };
        let w = 1.0 - hit.u - hit.v;
        let position = add(add(scale(a, w), scale(b, hit.u)), scale(c, hit.v));
        let raw = cross(sub(b, a), sub(c, a));
        let raw_unit = unit(raw);
        let entering = dot(ray.dir, raw_unit) < 0.0;
        let geometric = if entering {
            raw_unit
        } else {
            scale(raw_unit, -1.0)
        };
        let interpolated = add(
            add(scale(corner_normals[0], w), scale(corner_normals[1], hit.u)),
            scale(corner_normals[2], hit.v),
        );
        let mut normal = unit(interpolated);
        if dot(normal, geometric) < 0.0 {
            normal = scale(normal, -1.0);
        }
        if length(normal) < 0.5 {
            normal = geometric;
        }
        ShadePoint {
            position,
            normal,
            geometric,
            material: triangle.material,
            entering,
            t: hit.t,
            triangle: hit.triangle,
            barycentric: [w, hit.u, hit.v],
        }
    }

    /// Where on the smooth surface `point` stands, at `time` in the shutter:
    /// the place to cast a ray toward a light from.
    ///
    /// A triangle's shading normals describe a curved surface that bulges
    /// out past the flat triangle. A light ray cast from the flat point
    /// while shaded by the curved normal meets the neighbouring facets near
    /// the terminator, and the shadow's edge follows the triangles. Each
    /// corner's normal gives a tangent plane; the point is raised onto each
    /// and the three are blended as the hit was (Hanika, "Hacking the Shadow
    /// Terminator", 2021). A point is only ever raised, never sunk.
    pub fn lit_from(&self, point: &ShadePoint, time: f32) -> V3 {
        let triangle = &self.triangles[point.triangle as usize];
        let side = if point.entering { 1.0 } else { -1.0 };
        let mut raised = [0.0; 3];
        for corner in 0..3 {
            let at = self.place(triangle.vertices[corner], time);
            let swing = self
                .swing
                .get(point.triangle as usize)
                .map_or([0.0; 3], |swing| scale(swing[corner], time));
            let normal = scale(unit(add(triangle.normals[corner], swing)), side);
            let under = dot(sub(point.position, at), normal).min(0.0);
            let onto = sub(point.position, scale(normal, under));
            raised = add(raised, scale(onto, point.barycentric[corner]));
        }
        raised
    }
}

/// Offset a ray's origin off the surface along the side the ray came from.
#[inline]
fn inverse_direction(d: f32) -> f32 {
    if d.abs() > 1e-18 {
        1.0 / d
    } else {
        f32::INFINITY.copysign(d)
    }
}

#[inline]
fn slab(node: &Node, origin: V3, inv: V3, limit: f32) -> Option<f32> {
    let tx1 = (node.lo[0] - origin[0]) * inv[0];
    let tx2 = (node.hi[0] - origin[0]) * inv[0];
    let ty1 = (node.lo[1] - origin[1]) * inv[1];
    let ty2 = (node.hi[1] - origin[1]) * inv[1];
    let tz1 = (node.lo[2] - origin[2]) * inv[2];
    let tz2 = (node.hi[2] - origin[2]) * inv[2];
    // `f32::min`/`max` ignore a NaN operand, which is what a zero direction
    // component on a slab plane produces.
    let enter = tx1.min(tx2).max(ty1.min(ty2)).max(tz1.min(tz2)).max(0.0);
    let exit = tx1.max(tx2).min(ty1.max(ty2)).min(tz1.max(tz2));
    if exit >= enter && enter < limit {
        Some(enter)
    } else {
        None
    }
}

#[inline]
fn intersect_triangle([a, b, c]: [V3; 3], ray: Ray, t_max: f32) -> Option<(f32, f32, f32)> {
    let e1 = sub(b, a);
    let e2 = sub(c, a);
    let pv = cross(ray.dir, e2);
    let det = dot(e1, pv);
    if det.abs() < 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    let tv = sub(ray.origin, a);
    let u = dot(tv, pv) * inv;
    if u < 0.0 || u > 1.0 {
        return None;
    }
    let qv = cross(tv, e1);
    let v = dot(ray.dir, qv) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = dot(e2, qv) * inv;
    if t > 0.0 && t < t_max {
        Some((t, u, v))
    } else {
        None
    }
}

/// Corners of one group closer than `weld` become one corner. With no
/// `groups`, every vertex is in the same one.
fn weld_positions(positions: &[V3], groups: Option<&[u32]>, weld: f32) -> (Vec<V3>, Vec<u32>) {
    if weld.is_nan() || weld <= 0.0 || positions.is_empty() {
        return (
            positions.to_vec(),
            (0..positions.len() as u32).collect::<Vec<_>>(),
        );
    }
    let cell = weld;
    let tolerance = weld * weld;
    let mut grid: HashMap<(u32, i32, i32, i32), Vec<u32>> = HashMap::new();
    let mut welded: Vec<V3> = Vec::with_capacity(positions.len());
    let mut remap = Vec::with_capacity(positions.len());
    for (index, &p) in positions.iter().enumerate() {
        let group = groups.map_or(0, |groups| groups[index]);
        let cx = libm::floorf(p[0] / cell) as i32;
        let cy = libm::floorf(p[1] / cell) as i32;
        let cz = libm::floorf(p[2] / cell) as i32;
        let mut found = None;
        'search: for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if let Some(bucket) = grid.get(&(group, cx + dx, cy + dy, cz + dz)) {
                        for &id in bucket {
                            let q = welded[id as usize];
                            let d = sub(p, q);
                            if dot(d, d) <= tolerance {
                                found = Some(id);
                                break 'search;
                            }
                        }
                    }
                }
            }
        }
        let id = match found {
            Some(id) => id,
            None => {
                let id = welded.len() as u32;
                welded.push(p);
                grid.entry((group, cx, cy, cz)).or_default().push(id);
                id
            }
        };
        remap.push(id);
    }
    (welded, remap)
}

#[derive(Clone, Copy)]
struct Aabb {
    lo: V3,
    hi: V3,
}

impl Aabb {
    fn empty() -> Self {
        Self {
            lo: [f32::INFINITY; 3],
            hi: [f32::NEG_INFINITY; 3],
        }
    }

    fn grow_point(&mut self, p: V3) {
        for k in 0..3 {
            if p[k] < self.lo[k] {
                self.lo[k] = p[k];
            }
            if p[k] > self.hi[k] {
                self.hi[k] = p[k];
            }
        }
    }

    fn grow_box(&mut self, other: &Aabb) {
        for k in 0..3 {
            if other.lo[k] < self.lo[k] {
                self.lo[k] = other.lo[k];
            }
            if other.hi[k] > self.hi[k] {
                self.hi[k] = other.hi[k];
            }
        }
    }

    fn area(&self) -> f32 {
        let d = sub(self.hi, self.lo);
        2.0 * (d[0] * d[1] + d[1] * d[2] + d[2] * d[0])
    }

    fn centroid(&self) -> V3 {
        scale(add(self.lo, self.hi), 0.5)
    }
}

struct Builder<'a> {
    bounds: &'a [Aabb],
    centroids: &'a [V3],
    nodes: Vec<Node>,
}

impl Builder<'_> {
    fn build_node(&mut self, index: usize, order: &mut [u32], base: usize, depth: u32) {
        let len = order.len();
        let mut bounds = Aabb::empty();
        let mut cmin = [f32::INFINITY; 3];
        let mut cmax = [f32::NEG_INFINITY; 3];
        for &i in order.iter() {
            let b = self.bounds[i as usize];
            bounds.grow_box(&b);
            let c = self.centroids[i as usize];
            for k in 0..3 {
                if c[k] < cmin[k] {
                    cmin[k] = c[k];
                }
                if c[k] > cmax[k] {
                    cmax[k] = c[k];
                }
            }
        }
        if len <= MAX_LEAF || depth >= MAX_DEPTH {
            self.nodes[index] = Node {
                lo: bounds.lo,
                first: base as u32,
                hi: bounds.hi,
                count: len as u32,
            };
            return;
        }

        let (axis, plane) = choose_split(self, order, cmin, cmax);
        let mut left_end = 0usize;
        let mut right_end = len;
        while left_end < right_end {
            if self.centroids[order[left_end] as usize][axis] <= plane {
                left_end += 1;
            } else {
                right_end -= 1;
                order.swap(left_end, right_end);
            }
        }
        let mut mid = left_end;
        if mid == 0 || mid == len {
            order.sort_by(|&a, &b| {
                self.centroids[a as usize][axis]
                    .total_cmp(&self.centroids[b as usize][axis])
                    .then(a.cmp(&b))
            });
            mid = len / 2;
        }
        let left_index = self.nodes.len();
        self.nodes.push(Node::default());
        self.nodes.push(Node::default());
        self.nodes[index] = Node {
            lo: bounds.lo,
            first: left_index as u32,
            hi: bounds.hi,
            count: 0,
        };
        let (left, right) = order.split_at_mut(mid);
        self.build_node(left_index, left, base, depth + 1);
        self.build_node(left_index + 1, right, base + mid, depth + 1);
    }
}

fn choose_split(builder: &Builder<'_>, order: &[u32], cmin: V3, cmax: V3) -> (usize, f32) {
    let mut widest = 0usize;
    let mut widest_extent = -1.0f32;
    for axis in 0..3 {
        let extent = cmax[axis] - cmin[axis];
        if extent > widest_extent {
            widest_extent = extent;
            widest = axis;
        }
    }
    let mut best_cost = f32::INFINITY;
    let mut best_axis = widest;
    let mut best_plane = cmin[widest];
    for axis in 0..3 {
        let extent = cmax[axis] - cmin[axis];
        if extent <= 0.0 || extent.is_nan() {
            continue;
        }
        let mut counts = [0usize; BINS];
        let mut lo = [[f32::INFINITY; 3]; BINS];
        let mut hi = [[f32::NEG_INFINITY; 3]; BINS];
        let inverse = BINS as f32 / extent;
        for &i in order {
            let c = builder.centroids[i as usize][axis];
            let bin = (((c - cmin[axis]) * inverse) as usize).min(BINS - 1);
            counts[bin] += 1;
            let b = builder.bounds[i as usize];
            for k in 0..3 {
                if b.lo[k] < lo[bin][k] {
                    lo[bin][k] = b.lo[k];
                }
                if b.hi[k] > hi[bin][k] {
                    hi[bin][k] = b.hi[k];
                }
            }
        }
        let mut left_count = [0usize; BINS];
        let mut left_area = [0.0f32; BINS];
        let mut acc = Aabb::empty();
        let mut count = 0usize;
        for bin in 0..BINS {
            count += counts[bin];
            left_count[bin] = count;
            if counts[bin] > 0 {
                let mut b = Aabb::empty();
                b.lo = lo[bin];
                b.hi = hi[bin];
                acc.grow_box(&b);
            }
            left_area[bin] = if count > 0 { acc.area() } else { 0.0 };
        }
        let mut right_count = 0usize;
        let mut acc_right = Aabb::empty();
        for bin in (1..BINS).rev() {
            right_count += counts[bin];
            if counts[bin] > 0 {
                let mut b = Aabb::empty();
                b.lo = lo[bin];
                b.hi = hi[bin];
                acc_right.grow_box(&b);
            }
            if left_count[bin - 1] == 0 || right_count == 0 {
                continue;
            }
            let cost = left_area[bin - 1] * left_count[bin - 1] as f32
                + acc_right.area() * right_count as f32;
            if cost < best_cost {
                best_cost = cost;
                best_axis = axis;
                best_plane = cmin[axis] + extent * (bin as f32 / BINS as f32);
            }
        }
    }
    (best_axis, best_plane)
}

fn build_bvh(positions: &[V3], triangles: Vec<Triangle>) -> (Vec<Triangle>, Vec<Node>) {
    let mut bounds = Vec::with_capacity(triangles.len());
    let mut centroids = Vec::with_capacity(triangles.len());
    for triangle in &triangles {
        let mut aabb = Aabb::empty();
        for &vertex in &triangle.vertices {
            aabb.grow_point(positions[vertex as usize]);
        }
        bounds.push(aabb);
        centroids.push(aabb.centroid());
    }
    let mut order: Vec<u32> = (0..triangles.len() as u32).collect();
    let mut builder = Builder {
        bounds: &bounds,
        centroids: &centroids,
        nodes: vec![Node::default()],
    };
    builder.build_node(0, &mut order, 0, 0);
    let reordered: Vec<Triangle> = order.iter().map(|&i| triangles[i as usize]).collect();
    (reordered, builder.nodes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::hash32;

    fn quad(z: f32) -> (Vec<V3>, Vec<[u32; 3]>, Vec<u32>) {
        (
            vec![[0.0, 0.0, z], [1.0, 0.0, z], [1.0, 1.0, z], [0.0, 1.0, z]],
            vec![[0, 1, 2], [0, 2, 3]],
            vec![7, 7],
        )
    }

    /// A spanned mesh has no long edge left, covers what it covered, and
    /// shades as it did; a material marked whole is left as it was given.
    #[test]
    fn spanning_halves_long_edges_and_keeps_the_surface_and_its_shading() {
        let positions = vec![
            [1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, -1.0],
        ];
        let triangles = vec![
            [0, 2, 4],
            [2, 1, 4],
            [1, 3, 4],
            [3, 0, 4],
            [2, 0, 5],
            [1, 2, 5],
            [3, 1, 5],
            [0, 3, 5],
        ];
        let smooth = MeshOptions {
            weld: 1e-5,
            smooth_deg: 180.0,
        };
        let area = |mesh: &Mesh| -> f32 {
            mesh.triangles()
                .iter()
                .map(|triangle| {
                    let [a, b, c] = triangle
                        .vertices
                        .map(|vertex| mesh.positions()[vertex as usize]);
                    length(cross(sub(b, a), sub(c, a))) / 2.0
                })
                .sum()
        };
        let plain = Mesh::build(&positions, &triangles, &[0; 8], smooth).unwrap();
        let span = Span {
            longest: 0.4,
            whole: &[],
        };
        let (spanned, went) =
            Mesh::build_spanned(&positions, &triangles, &[0; 8], None, smooth, span).unwrap();

        assert_eq!(went.len(), positions.len());
        assert_eq!(&spanned.positions()[..6], plain.positions());
        assert!(spanned.triangle_count() > plain.triangle_count());
        for triangle in spanned.triangles() {
            for corner in 0..3 {
                let a = spanned.positions()[triangle.vertices[corner] as usize];
                let b = spanned.positions()[triangle.vertices[(corner + 1) % 3] as usize];
                let reach = length(sub(a, b));
                assert!(reach <= 0.4, "an edge is {reach} long");
            }
        }
        assert!((area(&spanned) - area(&plain)).abs() < 1e-4);

        for index in 0..64u32 {
            let from = unit([
                hash32(index) as f32 / u32::MAX as f32 - 0.5,
                hash32(index ^ 0x9e37_79b9) as f32 / u32::MAX as f32 - 0.5,
                hash32(index ^ 0x85eb_ca6b) as f32 / u32::MAX as f32 - 0.5,
            ]);
            let ray = Ray::new(scale(from, 3.0), scale(from, -1.0));
            let was = plain.sample(ray, plain.trace(ray).unwrap());
            let is = spanned.sample(ray, spanned.trace(ray).unwrap());
            assert!(length(sub(was.position, is.position)) < 1e-4);
            let together = dot(unit(was.normal), unit(is.normal));
            assert!(together > 0.995, "the normals are {together} together");
        }

        let (flat, corners, materials) = quad(0.0);
        let kept = Span {
            longest: 0.4,
            whole: &[false; 7].iter().copied().chain([true]).collect::<Vec<_>>(),
        };
        let (whole, _) =
            Mesh::build_spanned(&flat, &corners, &materials, None, smooth, kept).unwrap();
        assert_eq!(whole.triangle_count(), 2);
    }

    /// A light ray starts from the curved surface the shading normals
    /// describe: out past the flat face of a smoothed solid, no farther than
    /// its corners, and nowhere else on a flat one.
    #[test]
    fn a_light_ray_starts_on_the_smooth_surface_not_the_flat_face() {
        let positions = vec![
            [1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, -1.0],
        ];
        let triangles = vec![
            [0, 2, 4],
            [2, 1, 4],
            [1, 3, 4],
            [3, 0, 4],
            [2, 0, 5],
            [1, 2, 5],
            [3, 1, 5],
            [0, 3, 5],
        ];
        let smooth = MeshOptions {
            weld: 1e-5,
            smooth_deg: 180.0,
        };
        let mesh = Mesh::build(&positions, &triangles, &[0; 8], smooth).unwrap();
        let toward = unit([-1.0, -1.0, -1.0]);
        let ray = Ray::new([2.0, 2.0, 2.0], toward);
        let point = mesh.sample(ray, mesh.trace(ray).unwrap());
        let flat = length(point.position);
        let raised = length(mesh.lit_from(&point, 0.0));
        assert!((flat - 1.0 / 3.0_f32.sqrt()).abs() < 1e-4, "{flat}");
        assert!(
            raised > flat + 0.1 && raised <= 1.0,
            "{flat} raised to {raised}"
        );

        // From inside, the face curves away from the ray: nothing to raise.
        let out = Ray::new([0.0; 3], scale(toward, -1.0));
        let inside = mesh.sample(out, mesh.trace(out).unwrap());
        assert!(!inside.entering);
        assert!(length(sub(mesh.lit_from(&inside, 0.0), inside.position)) < 1e-6);

        let (positions, triangles, materials) = quad(0.0);
        let flat = Mesh::build(&positions, &triangles, &materials, smooth).unwrap();
        let down = Ray::new([0.3, 0.6, 1.0], [0.0, 0.0, -1.0]);
        let on = flat.sample(down, flat.trace(down).unwrap());
        assert!(length(sub(flat.lit_from(&on, 0.0), on.position)) < 1e-6);
    }

    #[test]
    fn rejects_bad_inputs() {
        assert_eq!(
            Mesh::build(&[], &[], &[], MeshOptions::default()),
            Err(MeshError::NoTriangles)
        );
        let (positions, triangles, _) = quad(0.0);
        assert_eq!(
            Mesh::build(&positions, &triangles, &[0], MeshOptions::default()),
            Err(MeshError::MaterialCount {
                triangles: 2,
                materials: 1
            })
        );
        assert_eq!(
            Mesh::build(&positions, &[[0, 1, 9]], &[0], MeshOptions::default()),
            Err(MeshError::IndexOutOfRange {
                triangle: 0,
                vertex: 9,
                vertices: 4
            })
        );
    }

    #[test]
    fn a_ray_meets_the_quad_and_reads_its_material() {
        let (positions, triangles, materials) = quad(0.0);
        let mesh = Mesh::build(
            &positions,
            &triangles,
            &materials,
            MeshOptions {
                weld: 0.0,
                smooth_deg: 0.0,
            },
        )
        .unwrap();
        let ray = Ray::new([0.25, 0.25, 2.0], unit([0.0, 0.0, -1.0]));
        let hit = mesh.trace(ray).expect("hits the quad");
        assert!((hit.t - 2.0).abs() < 1e-5);
        let point = mesh.sample(ray, hit);
        assert_eq!(point.material, 7);
        assert!((point.position[2]).abs() < 1e-5);
        assert!(point.normal[2] > 0.99);
        assert!(point.geometric[2] > 0.99);
        assert!(point.entering);
    }

    #[test]
    fn weld_merges_coincident_corners_and_splitting_has_its_own_normals() {
        // Two quads hinged on a shared edge, at 90 degrees.
        let positions = vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
            // duplicate the hinge vertices for the second band, as kit-mesh emits them
            [1.0, 0.0, 0.0],
            [1.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            [1.0, 1.0, 0.0],
        ];
        let triangles = vec![[0, 1, 2], [0, 2, 3], [4, 5, 6], [4, 6, 7]];
        let materials = vec![0, 0, 1, 1];
        let welded = Mesh::build(
            &positions,
            &triangles,
            &materials,
            MeshOptions {
                weld: 1e-4,
                smooth_deg: 0.0,
            },
        )
        .unwrap();
        assert_eq!(welded.vertex_count(), 6);
        for triangle in welded.triangles() {
            for corner in 0..3 {
                let face = unit(cross(
                    sub(
                        welded.positions()[triangle.vertices[1] as usize],
                        welded.positions()[triangle.vertices[0] as usize],
                    ),
                    sub(
                        welded.positions()[triangle.vertices[2] as usize],
                        welded.positions()[triangle.vertices[0] as usize],
                    ),
                ));
                assert!(dot(triangle.normals[corner], face) > 0.999);
            }
        }
        let smooth = Mesh::build(
            &positions,
            &triangles,
            &materials,
            MeshOptions {
                weld: 1e-4,
                smooth_deg: 180.0,
            },
        )
        .unwrap();
        // The hinge corners now average the two faces, so neither is axis-aligned.
        let hinge = smooth
            .triangles()
            .iter()
            .flat_map(|t| t.normals)
            .find(|n| n[0].abs() > 0.1 && n[2].abs() > 0.1)
            .expect("a smoothed hinge normal");
        assert!((length(hinge) - 1.0).abs() < 1e-5);
    }

    fn wavy_grid() -> Mesh {
        let n = 6usize;
        let mut positions = Vec::new();
        for y in 0..=n {
            for x in 0..=n {
                let jitter =
                    (hash32((x * 31 + y * 17) as u32) as f32 / u32::MAX as f32 - 0.5) * 0.2;
                positions.push([x as f32 * 0.2, y as f32 * 0.2, jitter]);
            }
        }
        let mut triangles = Vec::new();
        let mut materials = Vec::new();
        for y in 0..n {
            for x in 0..n {
                let a = (y * (n + 1) + x) as u32;
                let b = a + 1;
                let c = a + (n + 1) as u32;
                let d = c + 1;
                triangles.push([a, b, d]);
                triangles.push([a, d, c]);
                materials.push(((x + y) % 3) as u32);
                materials.push(((x + y) % 3) as u32);
            }
        }
        Mesh::build(
            &positions,
            &triangles,
            &materials,
            MeshOptions {
                weld: 0.0,
                smooth_deg: 40.0,
            },
        )
        .unwrap()
    }

    fn brute_force(mesh: &Mesh, ray: Ray, t_max: f32) -> Option<Hit> {
        let mut best: Option<Hit> = None;
        for (index, triangle) in mesh.triangles().iter().enumerate() {
            let limit = best.map_or(t_max, |hit| hit.t);
            if let Some((t, u, v)) = intersect_triangle(
                triangle
                    .vertices
                    .map(|vertex| mesh.positions()[vertex as usize]),
                ray,
                limit,
            ) {
                best = Some(Hit {
                    t,
                    triangle: index as u32,
                    u,
                    v,
                });
            }
        }
        best
    }

    #[test]
    fn the_bvh_agrees_with_brute_force_and_survives_a_refit() {
        let mut mesh = wavy_grid();
        for i in 0..400u32 {
            let h = hash32(i + 99);
            let ox = (h & 0xffff) as f32 / 65535.0 * 1.6 - 0.3;
            let oy = (h >> 16) as f32 / 65535.0 * 1.6 - 0.3;
            let dx = ((hash32(h) & 0xffff) as f32 / 65535.0 - 0.5) * 0.8;
            let dy = ((hash32(h.wrapping_add(7)) & 0xffff) as f32 / 65535.0 - 0.5) * 0.8;
            let ray = Ray::new([ox, oy, 3.0], unit([dx, dy, -1.0]));
            let fast = mesh.trace(ray);
            let slow = brute_force(&mesh, ray, f32::INFINITY);
            match (fast, slow) {
                (None, None) => {}
                (Some(a), Some(b)) => {
                    assert_eq!(a.triangle, b.triangle, "ray {i}");
                    assert!((a.t - b.t).abs() < 1e-4, "ray {i}: {} vs {}", a.t, b.t);
                    assert!((a.u - b.u).abs() < 1e-4 && (a.v - b.v).abs() < 1e-4);
                }
                other => panic!("ray {i}: bvh and brute force disagree: {other:?}"),
            }
        }
        // Raise the whole surface and check the refit finds the new height.
        let moved: Vec<V3> = mesh
            .positions()
            .iter()
            .map(|p| [p[0], p[1], p[2] + 1.0])
            .collect();
        mesh.refit(&moved).unwrap();
        let ray = Ray::new([0.5, 0.5, 3.0], unit([0.0, 0.0, -1.0]));
        let hit = mesh.trace(ray).expect("the raised grid is still hit");
        let point = mesh.sample(ray, hit);
        assert!(point.position[2] > 0.8, "{}", point.position[2]);
    }

    #[test]
    fn refit_checks_the_vertex_count() {
        let mut mesh = wavy_grid();
        assert!(matches!(
            mesh.refit(&[[0.0; 3]; 2]),
            Err(MeshError::PositionCount { .. })
        ));
    }

    /// Two quads on the same four corners, as two parts that touch.
    fn two_quads_in_one_place() -> (Vec<V3>, Vec<[u32; 3]>, Vec<u32>, Vec<u32>) {
        let (mut positions, mut triangles, mut materials) = quad(0.0);
        let (more, faces, _) = quad(0.0);
        let first = positions.len() as u32;
        positions.extend(more);
        triangles.extend(faces.iter().map(|t| t.map(|vertex| vertex + first)));
        materials.extend([1, 1]);
        let groups = (0..positions.len() as u32)
            .map(|vertex| u32::from(vertex >= first))
            .collect();
        (positions, triangles, materials, groups)
    }

    #[test]
    fn parts_that_touch_are_welded_within_themselves_only() {
        let (positions, triangles, materials, groups) = two_quads_in_one_place();
        let options = MeshOptions {
            weld: 1e-3,
            smooth_deg: 0.0,
        };
        // Ungrouped, the second quad's corners are the first's.
        let one = Mesh::build(&positions, &triangles, &materials, options).unwrap();
        assert_eq!(one.vertex_count(), 4);
        // Grouped, each part keeps its own, and the map says where each went.
        let (two, map) =
            Mesh::build_grouped(&positions, &triangles, &materials, &groups, options).unwrap();
        assert_eq!(two.vertex_count(), 8);
        assert_eq!(map.len(), positions.len());
        for (given, &went) in map.iter().enumerate() {
            assert_eq!(two.positions()[went as usize], positions[given]);
        }
        let (lower, upper) = map.split_at(4);
        assert!(lower.iter().all(|vertex| !upper.contains(vertex)));
        assert!(matches!(
            Mesh::build_grouped(&positions, &triangles, &materials, &groups[..3], options),
            Err(MeshError::GroupCount { .. })
        ));
    }

    #[test]
    fn a_moving_mesh_is_met_where_it_is_at_the_rays_time() {
        let (positions, triangles, materials) = quad(0.0);
        let mut mesh =
            Mesh::build(&positions, &triangles, &materials, MeshOptions::default()).unwrap();
        // Across the shutter the quad rises two units and its normals tip
        // from +Z onto +X.
        let opening = mesh.positions().to_vec();
        let closing: Vec<V3> = opening.iter().map(|p| [p[0], p[1], p[2] + 2.0]).collect();
        let up = vec![[[0.0, 0.0, 1.0]; 3]; mesh.triangle_count()];
        let across = vec![[[1.0, 0.0, 0.0]; 3]; mesh.triangle_count()];
        mesh.refit_moving(
            Pose {
                positions: &opening,
                normals: &up,
            },
            Pose {
                positions: &closing,
                normals: &across,
            },
        )
        .unwrap();
        assert!(mesh.is_moving());
        // The mesh reports its opening pose, and its bounds hold the sweep.
        assert_eq!(mesh.positions(), opening.as_slice());
        let (lo, hi) = mesh.bounds().unwrap();
        assert_eq!((lo[2], hi[2]), (0.0, 2.0));
        let down = Ray::new([0.5, 0.5, 5.0], unit([0.0, 0.0, -1.0]));
        for (time, height) in [(0.0, 0.0), (0.25, 0.5), (1.0, 2.0)] {
            let ray = down.at_time(time);
            let hit = mesh.trace(ray).unwrap();
            assert!((hit.t - (5.0 - height)).abs() < 1e-4, "{time}: {}", hit.t);
            let point = mesh.sample(ray, hit);
            assert!((point.position[2] - height).abs() < 1e-4);
        }
        // Halfway, the normal is halfway between the two.
        let ray = down.at_time(0.5);
        let point = mesh.sample(ray, mesh.trace(ray).unwrap());
        assert!((point.normal[0].abs() - point.normal[2].abs()).abs() < 1e-5);
        // A ray under the opening quad meets it only once it has not yet
        // risen past the ray's origin.
        let low = Ray::new([0.5, 0.5, 1.0], unit([0.0, 0.0, -1.0]));
        assert!(mesh.trace(low.at_time(0.0)).is_some());
        assert!(mesh.trace(low.at_time(1.0)).is_none());
        // A ray that follows from another is cast at the same time.
        assert_eq!(low.at_time(0.7).onward([0.0; 3], [1.0, 0.0, 0.0]).time, 0.7);
        // Any other refit makes it still again.
        mesh.refit(&opening).unwrap();
        assert!(!mesh.is_moving());
        assert!((mesh.trace(down.at_time(1.0)).unwrap().t - 5.0).abs() < 1e-4);
        assert!(matches!(
            mesh.refit_moving(
                Pose {
                    positions: &opening,
                    normals: &up,
                },
                Pose {
                    positions: &closing[..1],
                    normals: &across,
                },
            ),
            Err(MeshError::PositionCount { .. })
        ));
    }

    #[test]
    fn a_posed_refit_moves_one_part_and_turns_its_normals() {
        let (positions, triangles, materials, groups) = two_quads_in_one_place();
        let (mut mesh, map) = Mesh::build_grouped(
            &positions,
            &triangles,
            &materials,
            &groups,
            MeshOptions::default(),
        )
        .unwrap();
        // Lift the second part two units and tip its normals onto +X.
        let mut posed = mesh.positions().to_vec();
        for (given, &went) in map.iter().enumerate() {
            if groups[given] == 1 {
                posed[went as usize][2] += 2.0;
            }
        }
        let normals: Vec<[V3; 3]> = mesh
            .triangles()
            .iter()
            .map(|triangle| {
                if triangle.material == 1 {
                    [[1.0, 0.0, 0.0]; 3]
                } else {
                    triangle.normals
                }
            })
            .collect();
        mesh.refit_posed(&posed, &normals).unwrap();
        let ray = Ray::new([0.5, 0.5, 5.0], unit([0.0, 0.0, -1.0]));
        let hit = mesh.trace(ray).unwrap();
        assert!((hit.t - 3.0).abs() < 1e-4);
        assert_eq!(mesh.triangle_material(hit.triangle), 1);
        let point = mesh.sample(ray, hit);
        assert!(
            (point.normal[0].abs() - 1.0).abs() < 1e-5,
            "{:?}",
            point.normal
        );
        // The part left behind is still where it was.
        let under = Ray::new([0.5, 0.5, 1.0], unit([0.0, 0.0, -1.0]));
        let below = mesh.trace(under).unwrap();
        assert!((below.t - 1.0).abs() < 1e-4);
        // `quad` gives its faces material 7.
        assert_eq!(mesh.triangle_material(below.triangle), 7);
        assert!(matches!(
            mesh.refit_posed(&posed, &normals[..1]),
            Err(MeshError::NormalCount { .. })
        ));
    }

    #[test]
    fn trace_within_respects_the_limit() {
        let (positions, triangles, materials) = quad(0.0);
        let mesh = Mesh::build(&positions, &triangles, &materials, MeshOptions::default()).unwrap();
        let ray = Ray::new([0.5, 0.5, 5.0], unit([0.0, 0.0, -1.0]));
        assert!(mesh.trace_within(ray, 4.9).is_none());
        assert!((mesh.trace_within(ray, 5.1).unwrap().t - 5.0).abs() < 1e-4);
    }

    #[test]
    fn the_mesh_bounds_contain_every_vertex() {
        let mesh = wavy_grid();
        let (lo, hi) = mesh.bounds().unwrap();
        for p in mesh.positions() {
            for k in 0..3 {
                assert!(p[k] >= lo[k] && p[k] <= hi[k]);
            }
        }
    }
}
