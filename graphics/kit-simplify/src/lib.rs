//! A `kit-mesh` mesh with fewer triangles.
//!
//! A model built for a still render carries far more triangles than a live
//! view can draw or needs. [`simplify`] collapses edges (baby_shark's
//! quadric-error decimation) until the next collapse would move the surface
//! more than a [`Detail`] allows.
//!
//! A decimator knows nothing of labels, so a mesh is simplified a label at
//! a time: every triangle keeps its label, and the border between two
//! surfaces is left where it is as long as each is closed on its own. A
//! surface that is open has its boundary kept as built. One the decimator
//! cannot take (it is not a manifold: an edge shared by three triangles,
//! say) is left exactly as built and named in what comes back, never
//! dropped.
//!
//! **Native only.** baby_shark depends on wasm-bindgen on the web, which a
//! macroquad page cannot load: simplify ahead of time and ship the result.

#[cfg(target_arch = "wasm32")]
compile_error!(
    "kit-simplify is a native bake step: baby_shark links wasm-bindgen on wasm32. \
     Simplify ahead of time and load the result."
);

use std::collections::HashMap;

use baby_shark::decimation::{ConstantErrorDecimationCriteria, EdgeDecimator};
use baby_shark::exports::nalgebra::Vector3;
use baby_shark::mesh::corner_table::{CornerTableF, VertexId};
use kit_mesh::{Label, Mesh};

/// How far a mesh is simplified.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Detail {
    /// The most a collapse may cost and still be made: the decimator's
    /// quadric error, the root of the summed squares of how far the new
    /// corner is from the planes of the faces it stands for. A length, in
    /// the mesh's units.
    ///
    /// This is the only limit: baby_shark's least-faces setting does not
    /// hold (0.3.12 carries on collapsing past it), so it is not offered.
    pub error: f32,
}

/// One label's surface, before and after.
#[derive(Debug, Clone, PartialEq)]
pub struct Surface {
    pub label: Label,
    pub built: usize,
    pub now: usize,
    /// Left exactly as built: the decimator could not take it.
    pub kept: bool,
}

/// A simplified mesh, and what became of each of its surfaces.
#[derive(Debug, Clone)]
pub struct Simplified {
    pub mesh: Mesh,
    pub surfaces: Vec<Surface>,
}

/// `mesh` with fewer triangles, a label at a time.
pub fn simplify(mesh: &Mesh, detail: &Detail) -> Simplified {
    let mut order: Vec<Label> = Vec::new();
    for label in &mesh.labels {
        if !order.contains(label) {
            order.push(label);
        }
    }
    let mut out = Mesh::default();
    let mut surfaces = Vec::with_capacity(order.len());
    for label in order {
        let built: Vec<[u32; 3]> = mesh
            .triangles
            .iter()
            .zip(&mesh.labels)
            .filter(|(_, own)| **own == label)
            .map(|(triangle, _)| *triangle)
            .collect();
        let corner = |index: u32| mesh.positions[index as usize];
        let soup = built
            .iter()
            .flat_map(|triangle| triangle.map(|index| Vector3::from(corner(index))));
        // Corners at the same place are one corner to the decimator; a
        // surface it cannot make sense of comes back empty.
        let mut table = CornerTableF::from_triangles_soup(soup);
        let taken = table.count_faces() == built.len();
        if taken {
            let mut decimator = EdgeDecimator::new()
                .decimation_criteria(ConstantErrorDecimationCriteria::new(detail.error))
                .keep_boundary(true);
            decimator.decimate(&mut table);
        }
        let before = out.triangles.len();
        if taken {
            // One corner in the output per corner the decimator left, so
            // neighbouring triangles share theirs.
            let mut corners: HashMap<VertexId, u32> = HashMap::new();
            for face in table.faces() {
                let (a, b, c) = table.face_vertices(face);
                let [a, b, c] = [a, b, c].map(|vertex| {
                    *corners.entry(vertex).or_insert_with(|| {
                        let p = table.vertex_position(vertex);
                        out.vert([p.x, p.y, p.z])
                    })
                });
                out.tri(a, b, c, label);
            }
        } else {
            for triangle in &built {
                let [a, b, c] = triangle.map(|index| out.vert(corner(index)));
                out.tri(a, b, c, label);
            }
        }
        surfaces.push(Surface {
            label,
            built: built.len(),
            now: out.triangles.len() - before,
            kept: !taken,
        });
    }
    Simplified {
        mesh: out,
        surfaces,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ball of `rings` by `around` quads, radius 1, labelled `label`.
    fn ball(mesh: &mut Mesh, centre: [f32; 3], rings: u32, around: u32, label: Label) {
        let first = mesh.positions.len() as u32;
        let top = mesh.vert([centre[0], centre[1], centre[2] + 1.0]);
        for ring in 1..rings {
            let down = std::f32::consts::PI * ring as f32 / rings as f32;
            for k in 0..around {
                let round = std::f32::consts::TAU * k as f32 / around as f32;
                mesh.vert([
                    centre[0] + down.sin() * round.cos(),
                    centre[1] + down.sin() * round.sin(),
                    centre[2] + down.cos(),
                ]);
            }
        }
        let bottom = mesh.vert([centre[0], centre[1], centre[2] - 1.0]);
        let at = |ring: u32, k: u32| first + 1 + (ring - 1) * around + k % around;
        for k in 0..around {
            mesh.tri(top, at(1, k), at(1, k + 1), label);
            mesh.tri(bottom, at(rings - 1, k + 1), at(rings - 1, k), label);
            for ring in 1..rings - 1 {
                mesh.tri(at(ring, k), at(ring + 1, k), at(ring + 1, k + 1), label);
                mesh.tri(at(ring, k), at(ring + 1, k + 1), at(ring, k + 1), label);
            }
        }
    }

    fn far(p: [f32; 3], centre: [f32; 3]) -> f32 {
        (0..3)
            .map(|k| (p[k] - centre[k]).powi(2))
            .sum::<f32>()
            .sqrt()
    }

    /// A fine ball comes back much lighter and still a ball, each surface
    /// keeps its own label, and a smaller error leaves more of it.
    #[test]
    fn a_ball_is_lighter_and_still_a_ball() {
        let mut mesh = Mesh::default();
        ball(&mut mesh, [0.0; 3], 48, 96, "shell");
        ball(&mut mesh, [5.0, 0.0, 0.0], 48, 96, "trim");
        let built = mesh.triangles.len() / 2;
        let simplified = simplify(&mesh, &Detail { error: 0.01 });
        assert_eq!(simplified.surfaces.len(), 2);
        for (surface, centre) in simplified.surfaces.iter().zip([[0.0; 3], [5.0, 0.0, 0.0]]) {
            assert!(!surface.kept);
            assert_eq!(surface.built, built);
            assert!(
                surface.now < built / 4 && surface.now >= 64,
                "{} of {built} triangles left",
                surface.now
            );
            // Every corner of this label's triangles is still on its ball.
            for (triangle, label) in simplified
                .mesh
                .triangles
                .iter()
                .zip(&simplified.mesh.labels)
            {
                if *label != surface.label {
                    continue;
                }
                for index in triangle {
                    let radius = far(simplified.mesh.positions[*index as usize], centre);
                    assert!((radius - 1.0).abs() < 0.03, "a corner is at {radius}");
                }
            }
        }
        let finer = simplify(&mesh, &Detail { error: 0.002 });
        for (fine, coarse) in finer.surfaces.iter().zip(&simplified.surfaces) {
            assert!(
                fine.now > coarse.now && fine.now < built,
                "{} triangles at the finer detail, {} at the coarser",
                fine.now,
                coarse.now
            );
        }
    }

    /// A surface the decimator cannot take is left exactly as built, and
    /// said to be.
    #[test]
    fn what_it_cannot_take_is_kept_as_built() {
        // Three triangles on one edge: not a manifold.
        let mut mesh = Mesh::default();
        let (a, b) = (mesh.vert([0.0; 3]), mesh.vert([0.0, 0.0, 1.0]));
        for tip in [[1.0, 0.0, 0.5], [-1.0, 1.0, 0.5], [-1.0, -1.0, 0.5]] {
            let c = mesh.vert(tip);
            mesh.tri(a, b, c, "fan");
        }
        let simplified = simplify(&mesh, &Detail { error: 1.0 });
        assert_eq!(
            simplified.surfaces,
            vec![Surface {
                label: "fan",
                built: 3,
                now: 3,
                kept: true,
            }]
        );
        assert_eq!(simplified.mesh.triangles.len(), 3);
    }
}
