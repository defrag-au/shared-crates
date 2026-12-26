//! Whether a mesh is a closed solid, and what is wrong with it when it is not.
//!
//! `kit-mesh`'s emitters leave each band its own vertices, so a mesh is only a
//! surface once its corners are welded ([`Surface::weld_m`], as [`crate::surface`]
//! and [`crate::edges`] weld them). On the welded surface every triangle has three
//! directed edges, and an edge between two corners is one of:
//!
//! ```text
//! once each way            ─▶ sound: two faces meet, wound alike
//! once, one way only       ─▶ boundary: a hole's rim, an open end
//! twice the same way       ─▶ flipped: two faces meet, wound against each other
//! more than twice in all   ─▶ non-manifold: shapes touching along an edge
//! ```
//!
//! A mesh with only sound edges is closed: no directed edge appears twice and
//! every one is matched by its reverse. That is the whole test a slicer, a
//! boolean or a volume needs, and a generator can assert it of each part it
//! makes ([`crate::parts::Pieces::parts`]) rather than find out in Blender.

use std::collections::HashMap;

use kit_mesh::Mesh;

use crate::{Surface, V3};

/// What [`solid`] found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Solid {
    /// Triangles on the welded surface.
    pub triangles: usize,
    /// Triangles the weld collapsed to a line or a point, left out of the rest.
    pub degenerate: usize,
    /// Edges with a face on one side only.
    pub boundary_edges: usize,
    /// Edges whose two faces are wound against each other.
    pub flipped_edges: usize,
    /// Edges more than two faces meet at.
    pub non_manifold_edges: usize,
    /// Separate shells: sets of triangles joined through shared corners.
    pub components: usize,
    /// The enclosed volume, positive for faces wound outward. Only a closed
    /// mesh has one; of an open mesh this is a number, not a volume.
    pub volume: f32,
}

impl Solid {
    /// Every edge is sound, and there is something to enclose.
    pub fn closed(&self) -> bool {
        self.triangles > 0
            && self.boundary_edges == 0
            && self.flipped_edges == 0
            && self.non_manifold_edges == 0
    }
}

/// Weld `mesh` and report on it as a solid.
pub fn solid(mesh: &Mesh, surface: &Surface) -> Solid {
    let cell = surface.weld_m.max(1e-6);
    let mut welded: HashMap<[i64; 3], u32> = HashMap::new();
    let mut at: Vec<V3> = Vec::new();
    let ids: Vec<u32> = mesh
        .positions
        .iter()
        .map(|p| {
            *welded
                .entry(p.map(|v| (v / cell).round() as i64))
                .or_insert_with(|| {
                    at.push(*p);
                    at.len() as u32 - 1
                })
        })
        .collect();

    // Each edge by its lower corner first: how many faces run it that way,
    // and how many the other.
    let mut edges: HashMap<[u32; 2], [u32; 2]> = HashMap::new();
    let mut shells = Shells::new(at.len());
    let (mut triangles, mut degenerate) = (0, 0);
    let mut six_volumes = 0.0f64;
    for triangle in &mesh.triangles {
        let [a, b, c] = triangle.map(|i| ids[i as usize]);
        if a == b || b == c || c == a {
            degenerate += 1;
            continue;
        }
        triangles += 1;
        for (i, j) in [(a, b), (b, c), (c, a)] {
            let ways = edges.entry([i.min(j), i.max(j)]).or_default();
            ways[usize::from(i > j)] += 1;
        }
        shells.join(a, b);
        shells.join(a, c);
        // The tetrahedron from the origin to this face, six times over.
        let [p, q, r] = [a, b, c].map(|i| at[i as usize].map(f64::from));
        six_volumes += p[0] * (q[1] * r[2] - q[2] * r[1])
            + p[1] * (q[2] * r[0] - q[0] * r[2])
            + p[2] * (q[0] * r[1] - q[1] * r[0]);
    }

    let mut found = Solid {
        triangles,
        degenerate,
        boundary_edges: 0,
        flipped_edges: 0,
        non_manifold_edges: 0,
        components: shells.count(edges.keys().flatten().copied()),
        volume: (six_volumes / 6.0) as f32,
    };
    for ways in edges.values() {
        match ways {
            [1, 1] => {}
            [1, 0] | [0, 1] => found.boundary_edges += 1,
            [2, 0] | [0, 2] => found.flipped_edges += 1,
            _ => found.non_manifold_edges += 1,
        }
    }
    found
}

/// Corners joined into shells: a union-find.
struct Shells {
    parent: Vec<u32>,
}

impl Shells {
    fn new(corners: usize) -> Self {
        Shells {
            parent: (0..corners as u32).collect(),
        }
    }

    fn root(&mut self, mut i: u32) -> u32 {
        while self.parent[i as usize] != i {
            let up = self.parent[i as usize];
            self.parent[i as usize] = self.parent[up as usize];
            i = up;
        }
        i
    }

    fn join(&mut self, a: u32, b: u32) {
        let (a, b) = (self.root(a), self.root(b));
        self.parent[a as usize] = b;
    }

    /// How many shells the corners in `used` are in.
    fn count(&mut self, used: impl Iterator<Item = u32>) -> usize {
        let mut roots: Vec<u32> = used.map(|i| self.root(i)).collect();
        roots.sort_unstable();
        roots.dedup();
        roots.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kit_mesh::{frustum, lathe, prism, rect, sweep, torus, tube, Frame, Label};
    use std::f32::consts::PI;

    const SURFACE: Surface = Surface {
        weld_m: 0.0005,
        smooth_deg: 40.0,
    };

    fn cube_at(mesh: &mut Mesh, origin: [f32; 2], label: Label) {
        let frame = Frame::new(origin, 0.0, 0.0);
        prism(mesh, &rect(1.0, 1.0), frame, 0.0, |_| 1.0, label);
    }

    fn made(make: impl FnOnce(&mut Mesh)) -> Solid {
        let mut mesh = Mesh::default();
        make(&mut mesh);
        solid(&mesh, &SURFACE)
    }

    #[track_caller]
    fn assert_one_closed_solid(found: Solid) {
        assert!(found.closed(), "{found:?}");
        assert_eq!(found.components, 1, "{found:?}");
        assert!(found.volume > 0.0, "wound inward: {found:?}");
    }

    #[test]
    fn a_box_is_one_closed_solid_of_its_volume() {
        let found = made(|m| cube_at(m, [0.0, 0.0], "x"));
        assert_one_closed_solid(found);
        assert_eq!(found.triangles, 12);
        assert!((found.volume - 1.0).abs() < 1e-5, "{found:?}");
    }

    #[test]
    fn a_tube_encloses_its_polygons_prism() {
        let sides = 16;
        let found = made(|m| tube(m, [0.0; 3], [0.0, 0.0, 2.0], 0.5, sides, "x"));
        assert_one_closed_solid(found);
        let polygon = 0.5 * sides as f32 * 0.25 * libm::sinf(2.0 * PI / sides as f32);
        assert!((found.volume - polygon * 2.0).abs() < 1e-4, "{found:?}");
    }

    #[test]
    fn a_notched_plan_encloses_its_own_area_and_no_more() {
        // An L of area 3, two high: a cap fanned across the notch would still
        // close, but enclose the wrong volume.
        let l = [
            [0.0, 0.0],
            [2.0, 0.0],
            [2.0, 1.0],
            [1.0, 1.0],
            [1.0, 2.0],
            [0.0, 2.0],
        ];
        let found = made(|m| prism(m, &l, Frame::new([0.0, 0.0], 0.0, 0.0), 0.0, |_| 2.0, "x"));
        assert_one_closed_solid(found);
        assert!((found.volume - 6.0).abs() < 1e-4, "{found:?}");
    }

    #[test]
    fn every_emitter_that_should_close_does() {
        assert_one_closed_solid(made(|m| {
            frustum(m, [1.0, 2.0, 0.5], [2.0, 4.0, 3.0], 0.8, 0.3, 12, "x")
        }));
        assert_one_closed_solid(made(|m| {
            frustum(m, [0.0; 3], [0.0, 0.0, 1.0], 0.5, 0.0, 8, "x")
        }));
        assert_one_closed_solid(made(|m| {
            frustum(m, [0.0; 3], [0.0, 0.0, 1.0], 0.0, 0.5, 8, "x")
        }));
        assert_one_closed_solid(made(|m| {
            torus(
                m,
                [3.0, -1.0, 2.0],
                [1.0, 1.0, 0.5],
                2.0,
                0.25,
                [24, 8],
                "x",
            )
        }));
        assert_one_closed_solid(made(|m| {
            let path = [
                [0.0, 0.0, 3.0],
                [0.0, 0.0, 2.0],
                [0.4, 0.1, 1.1],
                [0.9, 0.2, 0.5],
            ];
            sweep(m, &path, 0.12, 8, "x")
        }));
        // A profile from the axis, out, and back to it.
        assert_one_closed_solid(made(|m| {
            let profile = [[0.0, 0.0], [1.0, 0.0], [1.0, 0.5], [0.4, 1.2], [0.0, 1.2]];
            lathe(m, &profile, 12, Frame::new([0.0, 0.0], 0.0, 0.0), "x")
        }));
    }

    #[test]
    fn a_lathe_that_does_not_return_to_its_axis_is_open() {
        let found = made(|m| {
            let profile = [[0.0, 0.0], [1.0, 0.0], [1.0, 0.5]];
            lathe(m, &profile, 12, Frame::new([0.0, 0.0], 0.0, 0.0), "x")
        });
        assert!(!found.closed());
        // The rim of its open top.
        assert_eq!(found.boundary_edges, 12);
        assert_eq!(found.non_manifold_edges, 0);
    }

    #[test]
    fn a_missing_face_leaves_its_rim_as_boundary() {
        let mut mesh = Mesh::default();
        cube_at(&mut mesh, [0.0, 0.0], "x");
        // The top's two triangles.
        let keep: Vec<usize> = (0..mesh.triangles.len())
            .filter(|f| {
                !mesh.triangles[*f]
                    .iter()
                    .all(|i| mesh.positions[*i as usize][2] > 0.9)
            })
            .collect();
        mesh.triangles = keep.iter().map(|f| mesh.triangles[*f]).collect();
        mesh.labels = keep.iter().map(|f| mesh.labels[*f]).collect();
        let found = solid(&mesh, &SURFACE);
        assert!(!found.closed());
        assert_eq!(found.boundary_edges, 4);
    }

    #[test]
    fn a_face_wound_backwards_is_flipped_not_open() {
        let mut mesh = Mesh::default();
        cube_at(&mut mesh, [0.0, 0.0], "x");
        mesh.triangles[0].swap(1, 2);
        let found = solid(&mesh, &SURFACE);
        assert!(!found.closed());
        assert_eq!(found.flipped_edges, 3);
        assert_eq!(found.boundary_edges, 0);
    }

    #[test]
    fn two_boxes_apart_are_two_shells_and_still_closed() {
        let found = made(|m| {
            cube_at(m, [0.0, 0.0], "x");
            cube_at(m, [3.0, 0.0], "x");
        });
        assert!(found.closed());
        assert_eq!(found.components, 2);
        assert!((found.volume - 2.0).abs() < 1e-5);
    }

    #[test]
    fn two_boxes_touching_along_an_edge_are_non_manifold() {
        let found = made(|m| {
            cube_at(m, [0.0, 0.0], "x");
            cube_at(m, [1.0, 1.0], "x");
        });
        assert!(!found.closed());
        assert_eq!(found.non_manifold_edges, 1);
        assert_eq!(found.components, 1);
    }

    #[test]
    fn nothing_is_not_a_solid() {
        let found = solid(&Mesh::default(), &SURFACE);
        assert!(!found.closed());
        assert_eq!(found.components, 0);
    }

    #[test]
    fn a_triangle_the_weld_collapses_is_left_out() {
        let mut mesh = Mesh::default();
        cube_at(&mut mesh, [0.0, 0.0], "x");
        let a = mesh.vert([0.5, 0.5, 0.0]);
        let b = mesh.vert([0.5, 0.5, 0.0001]);
        let c = mesh.vert([-0.5, 0.5, 0.0]);
        mesh.tri(a, b, c, "x");
        let found = solid(&mesh, &SURFACE);
        assert_eq!(found.degenerate, 1);
        assert!(found.closed(), "{found:?}");
    }
}
