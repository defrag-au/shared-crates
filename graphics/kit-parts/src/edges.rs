//! The lines a part can show, found the way Blender's Freestyle finds them, so
//! a live renderer can draw ink as geometry rather than guess it from pixels.
//!
//! Freestyle draws borders (an edge with one face), creases (two faces meeting
//! at under [`Line::crease_deg`]), material boundaries, and silhouettes (one
//! face toward the view and one away). The first three do not depend on where
//! the part stands, so they are always drawn. A silhouette does, so every edge
//! that could be one is kept with both its faces' normals, and the renderer
//! decides from the view. An edge between two faces in one plane can never be
//! any of these, and is left out.
//!
//! Material boundaries are found within a part only: two parts meeting are two
//! meshes in a renderer, as [`crate::parts`] makes them.

use std::collections::HashMap;

use kit_mesh::{Label, Mesh};

use crate::{cross, dot, sub, Line, Surface, V3};

/// When an edge is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    /// A border, a crease or a material boundary.
    Always,
    /// Only where one of its faces turns toward the view and the other away.
    Silhouette,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Edge {
    pub a: V3,
    pub b: V3,
    /// The unit normals of the faces either side; a border's one face twice.
    pub faces: [V3; 2],
    pub show: Show,
}

/// Two faces whose normals agree this closely lie in one plane.
const FLAT: f32 = 0.9999;

/// Every edge of `mesh` that can carry a line, in the order its triangles first
/// reach it. Corners within [`Surface::weld_m`] are one corner, as Blender
/// welds them. Triangles labelled in `skip` are left out.
pub fn edges(mesh: &Mesh, surface: &Surface, line: &Line, skip: &[Label]) -> Vec<Edge> {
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

    let mut order: Vec<[u32; 2]> = Vec::new();
    let mut faces: HashMap<[u32; 2], Vec<(V3, Label)>> = HashMap::new();
    for (triangle, label) in mesh.triangles.iter().zip(&mesh.labels) {
        if skip.contains(label) {
            continue;
        }
        let [a, b, c] = triangle.map(|i| ids[i as usize]);
        let n = cross(
            sub(at[b as usize], at[a as usize]),
            sub(at[c as usize], at[a as usize]),
        );
        let length = dot(n, n).sqrt();
        if length < 1e-12 {
            continue;
        }
        let n = n.map(|v| v / length);
        for (i, j) in [(a, b), (b, c), (c, a)] {
            if i == j {
                continue;
            }
            let key = [i.min(j), i.max(j)];
            let around = faces.entry(key).or_default();
            if around.is_empty() {
                order.push(key);
            }
            around.push((n, *label));
        }
    }

    let crease = libm::cosf((180.0 - line.crease_deg).to_radians());
    order
        .into_iter()
        .filter_map(|key| {
            let around = &faces[&key];
            let (a, b) = (at[key[0] as usize], at[key[1] as usize]);
            let (show, pair) = match around[..] {
                [(n, _)] => (Show::Always, [n, n]),
                [(n, l), (m, k)] => {
                    let bend = dot(n, m);
                    if l != k || bend < crease {
                        (Show::Always, [n, m])
                    } else if bend > FLAT {
                        return None;
                    } else {
                        (Show::Silhouette, [n, m])
                    }
                }
                // More than two faces on one edge: where shapes cross.
                _ => (Show::Always, [around[0].0, around[1].0]),
            };
            Some(Edge {
                a,
                b,
                faces: pair,
                show,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kit_mesh::{prism, rect, tube, Frame};

    const SURFACE: Surface = Surface {
        weld_m: 0.0005,
        smooth_deg: 40.0,
    };
    const LINE: Line = Line {
        thickness_px: 1.5,
        crease_deg: 120.0,
    };

    fn cube(label: Label) -> Mesh {
        let mut mesh = Mesh::default();
        let frame = Frame::new([0.0, 0.0], 0.0, 0.0);
        prism(&mut mesh, &rect(1.0, 1.0), frame, -0.5, |_| 0.5, label);
        mesh
    }

    #[test]
    fn a_box_is_its_twelve_creases_and_nothing_else() {
        let edges = edges(&cube("trim"), &SURFACE, &LINE, &[]);
        // Its faces' diagonals lie in a plane and are left out.
        assert_eq!(edges.len(), 12);
        assert!(edges.iter().all(|e| e.show == Show::Always));
    }

    #[test]
    fn a_cylinder_inks_its_rims_always_and_its_sides_by_the_view() {
        let sides = 16;
        let mut mesh = Mesh::default();
        tube(&mut mesh, [0.0; 3], [0.0, 0.0, 2.0], 0.5, sides, "shell");
        let edges = edges(&mesh, &SURFACE, &LINE, &[]);
        let always = edges.iter().filter(|e| e.show == Show::Always).count();
        let silhouette = edges.iter().filter(|e| e.show == Show::Silhouette).count();
        // The two rims are creases; each side seam might be a silhouette; the
        // caps' spokes are flat.
        assert_eq!(always, 2 * sides);
        assert_eq!(silhouette, sides);
    }

    #[test]
    fn a_material_boundary_is_always_inked_even_where_flat() {
        let mut mesh = cube("trim");
        // The box's top: two triangles in one plane, given two materials.
        let top: Vec<usize> = (0..mesh.triangles.len())
            .filter(|f| {
                mesh.triangles[*f]
                    .iter()
                    .all(|i| mesh.positions[*i as usize][2] > 0.4)
            })
            .collect();
        assert_eq!(top.len(), 2);
        mesh.labels[top[0]] = "paint";
        let edges = edges(&mesh, &SURFACE, &LINE, &[]);
        assert_eq!(edges.len(), 13);
    }

    #[test]
    fn skipped_faces_leave_their_neighbours_a_border() {
        let mut mesh = cube("trim");
        let top: Vec<usize> = (0..mesh.triangles.len())
            .filter(|f| {
                mesh.triangles[*f]
                    .iter()
                    .all(|i| mesh.positions[*i as usize][2] > 0.4)
            })
            .collect();
        assert_eq!(top.len(), 2);
        for f in top {
            mesh.labels[f] = "glass";
        }
        let edges = edges(&mesh, &SURFACE, &LINE, &["glass"]);
        let borders = edges.iter().filter(|e| e.faces[0] == e.faces[1]).count();
        assert_eq!(borders, 4);
    }
}
