//! A mesh as a surface to shade: every triangle corner with the normal Blender
//! would give it.
//!
//! `kit-mesh` leaves each band its own vertices. Blender (as a render script
//! sets it up) welds corners closer than [`Surface::weld_m`], then smooths
//! across an edge only where the two faces meet at under
//! [`Surface::smooth_deg`]. This does the same in Rust, so a real-time renderer
//! shades a model as Blender does: a dome's tone bands curve round it, a box's
//! faces stay flat.

use std::collections::HashMap;

use kit_mesh::{Label, Mesh};

use crate::{cross, dot, sub, Surface, V3};

/// One triangle corner, ready for a GPU.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Corner {
    pub position: V3,
    pub normal: V3,
}

fn unit(a: V3) -> V3 {
    let length = dot(a, a).sqrt();
    if length > 0.0 {
        a.map(|v| v / length)
    } else {
        [0.0, 0.0, 1.0]
    }
}

/// Every triangle's three corners, in triangle order, with smoothed normals,
/// and the triangle's label. Triangles labelled in `skip` are left out.
pub fn corners(mesh: &Mesh, surface: &Surface, skip: &[Label]) -> Vec<([Corner; 3], Label)> {
    // Weld: corners within `weld_m` share a key.
    let cell = surface.weld_m.max(1e-6);
    let key = |p: V3| p.map(|v| (v / cell).round() as i64);
    let mut welded: HashMap<[i64; 3], u32> = HashMap::new();
    let ids: Vec<u32> = mesh
        .positions
        .iter()
        .map(|p| {
            let next = welded.len() as u32;
            *welded.entry(key(*p)).or_insert(next)
        })
        .collect();

    // Each face's normal (area-weighted, as its cross product) and the faces
    // that meet at each welded point.
    let faces: Vec<V3> = mesh
        .triangles
        .iter()
        .map(|[a, b, c]| {
            let p = |i: &u32| mesh.positions[*i as usize];
            cross(sub(p(b), p(a)), sub(p(c), p(a)))
        })
        .collect();
    let mut around: Vec<Vec<usize>> = vec![Vec::new(); welded.len()];
    for (face, triangle) in mesh.triangles.iter().enumerate() {
        for corner in triangle {
            around[ids[*corner as usize] as usize].push(face);
        }
    }

    let limit = libm::cosf(surface.smooth_deg.to_radians());
    mesh.triangles
        .iter()
        .zip(&mesh.labels)
        .enumerate()
        .filter(|(_, (_, label))| !skip.contains(label))
        .map(|(face, (triangle, label))| {
            let own = unit(faces[face]);
            let corners = triangle.map(|corner| {
                let mut sum = [0.0f32; 3];
                for other in &around[ids[corner as usize] as usize] {
                    if dot(unit(faces[*other]), own) >= limit {
                        let n = faces[*other];
                        sum = [sum[0] + n[0], sum[1] + n[1], sum[2] + n[2]];
                    }
                }
                Corner {
                    position: mesh.positions[corner as usize],
                    normal: unit(sum),
                }
            });
            (corners, *label)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SURFACE: Surface = Surface {
        weld_m: 0.0005,
        smooth_deg: 40.0,
    };

    /// Two faces sharing an edge, folded by `fold` degrees, each with its own
    /// vertices along that edge, as kit-mesh leaves them.
    fn folded(fold: f32) -> Mesh {
        let mut mesh = Mesh::default();
        let (s, c) = libm::sincosf(fold.to_radians());
        let a = mesh.vert([0.0, 0.0, 0.0]);
        let b = mesh.vert([0.0, 1.0, 0.0]);
        let p = mesh.vert([-1.0, 0.0, 0.0]);
        mesh.tri(a, b, p, "x");
        let a2 = mesh.vert([0.0, 0.0, 0.0]);
        let b2 = mesh.vert([0.0, 1.0, 0.0]);
        let q = mesh.vert([c, 0.0, s]);
        mesh.tri(b2, a2, q, "x");
        mesh
    }

    #[test]
    fn a_gentle_fold_is_smoothed_and_a_sharp_one_is_not() {
        let gentle = corners(&folded(20.0), &SURFACE, &[]);
        // The shared edge's corners lean the same way on both faces.
        let left = gentle[0].0[0].normal;
        let right = gentle[1].0[1].normal;
        assert!(dot(left, right) > 0.999, "{left:?} {right:?}");

        let sharp = corners(&folded(90.0), &SURFACE, &[]);
        let left = sharp[0].0[0].normal;
        let right = sharp[1].0[1].normal;
        assert!(dot(left, right) < 0.1, "{left:?} {right:?}");
    }

    #[test]
    fn skipped_labels_are_left_out() {
        let mut mesh = folded(20.0);
        mesh.labels[1] = "glass";
        assert_eq!(corners(&mesh, &SURFACE, &["glass"]).len(), 1);
    }
}
