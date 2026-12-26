//! A model as parts and placements: each distinct piece of geometry once, in
//! its own frame, and every place it stands.
//!
//! This is what a live renderer instances: a hoop round a pipe is one part
//! however many pipes there are, and a bigger scene is the same parts placed
//! more times. [`Pieces::flatten`] puts every placement back into one mesh, in
//! the order they were placed, for an offline renderer and validators.
//!
//! Labels can come in groups that differ only by whose they are (one window
//! material per building, so each lights on its own). A [`PartKey`] names such
//! a group: a part keeps the group's shared label, the placement carries which
//! member it is, and flattening gives each placement its member's label back.
//! So one part serves every member.

use std::collections::HashMap;
use std::hash::Hash;

use kit_mesh::{Label, Mesh};
use serde::{Deserialize, Serialize};

use crate::{cross, dot, V3};

/// Where a part stands: its local axes in the world, and its origin. Columns,
/// so a local point `p` lands at `x * p.x + y * p.y + z * p.z + t`.
///
/// Not only rigid: a rod part can be one unit long and one wide, stretched to
/// each rod's length and radius.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Affine {
    pub x: V3,
    pub y: V3,
    pub z: V3,
    pub t: V3,
}

impl Affine {
    pub const IDENTITY: Affine = Affine {
        x: [1.0, 0.0, 0.0],
        y: [0.0, 1.0, 0.0],
        z: [0.0, 0.0, 1.0],
        t: [0.0; 3],
    };

    pub fn apply(&self, p: V3) -> V3 {
        let Affine { x, y, z, t } = self;
        [
            x[0] * p[0] + y[0] * p[1] + z[0] * p[2] + t[0],
            x[1] * p[0] + y[1] * p[1] + z[1] * p[2] + t[1],
            x[2] * p[0] + y[2] * p[1] + z[2] * p[2] + t[2],
        ]
    }

    /// The columns that carry a local normal into the world: the inverse
    /// transpose, so a stretched part's normals stay square to its faces.
    /// Not normalised.
    pub fn normals(&self) -> [V3; 3] {
        let Affine { x, y, z, .. } = *self;
        let det = dot(x, cross(y, z));
        let k = if det.abs() < 1e-12 { 0.0 } else { 1.0 / det };
        [cross(y, z), cross(z, x), cross(x, y)].map(|c| [c[0] * k, c[1] * k, c[2] * k])
    }
}

/// A length as a key: two shapes within a tenth of a millimetre are one part.
pub fn key(length: f32) -> i32 {
    (length * 1e4).round() as i32
}

/// What makes a part distinct, beyond its label. Whatever a placement
/// stretches away (a rod's length and radius) belongs out of it, so it does
/// not split parts.
///
/// The label groups default to none.
pub trait PartKey: Copy + Eq + Hash {
    /// The group `label` belongs to: the label its part keeps, and which
    /// member `label` is.
    fn group(_label: Label) -> Option<(Label, usize)> {
        None
    }

    /// The label of member `member` of the group whose part keeps `shared`.
    fn member(_shared: Label, _member: usize) -> Option<Label> {
        None
    }
}

/// One part at one place.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Placement {
    pub part: usize,
    pub at: Affine,
    /// Which member of its part's label group this placement is.
    pub member: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct Pieces<K: PartKey> {
    pub parts: Vec<Mesh>,
    pub placements: Vec<Placement>,
    shared: HashMap<(K, Label), usize>,
}

impl<K: PartKey> Default for Pieces<K> {
    fn default() -> Self {
        Pieces {
            parts: Vec::new(),
            placements: Vec::new(),
            shared: HashMap::new(),
        }
    }
}

impl<K: PartKey> Pieces<K> {
    /// Place the part `key` in `label`, making it with `make` the first time
    /// it is asked for.
    pub fn put(&mut self, key: K, label: Label, at: Affine, make: impl FnOnce(&mut Mesh, Label)) {
        let (label, member) = match K::group(label) {
            Some((shared, member)) => (shared, Some(member)),
            None => (label, None),
        };
        let part = match self.shared.get(&(key, label)) {
            Some(&part) => part,
            None => {
                let mut mesh = Mesh::default();
                make(&mut mesh, label);
                self.parts.push(mesh);
                self.shared.insert((key, label), self.parts.len() - 1);
                self.parts.len() - 1
            }
        };
        self.placements.push(Placement { part, at, member });
    }

    /// A part made for one place only, already in the world: a bent pipe, the
    /// ground. Its labels are kept as they are.
    pub fn unique(&mut self, make: impl FnOnce(&mut Mesh)) {
        let mut mesh = Mesh::default();
        make(&mut mesh);
        self.parts.push(mesh);
        self.placements.push(Placement {
            part: self.parts.len() - 1,
            at: Affine::IDENTITY,
            member: None,
        });
    }

    /// Every placement as one mesh, in the order they were placed.
    pub fn flatten(&self) -> Mesh {
        let mut mesh = Mesh::default();
        for placement in &self.placements {
            let part = &self.parts[placement.part];
            let first = mesh.positions.len() as u32;
            mesh.positions
                .extend(part.positions.iter().map(|p| placement.at.apply(*p)));
            for (triangle, label) in part.triangles.iter().zip(&part.labels) {
                let label = placement
                    .member
                    .and_then(|member| K::member(label, member))
                    .unwrap_or(label);
                mesh.tri(
                    first + triangle[0],
                    first + triangle[1],
                    first + triangle[2],
                    label,
                );
            }
        }
        mesh
    }

    pub fn triangle_count(&self) -> usize {
        self.placements
            .iter()
            .map(|p| self.parts[p.part].triangle_count())
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAMPS: [Label; 3] = ["lamp-0", "lamp-1", "lamp-2"];
    const LAMP: Label = "lamp";

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    enum Key {
        Triangle,
    }

    impl PartKey for Key {
        fn group(label: Label) -> Option<(Label, usize)> {
            LAMPS.iter().position(|l| *l == label).map(|i| (LAMP, i))
        }

        fn member(shared: Label, member: usize) -> Option<Label> {
            (shared == LAMP).then(|| LAMPS[member])
        }
    }

    fn triangle(m: &mut Mesh, label: Label) {
        let [a, b, c] = [[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]].map(|p| m.vert(p));
        m.tri(a, b, c, label);
    }

    #[test]
    fn normals_stay_square_to_a_stretched_face() {
        // A face along local x and y, stretched four times along x and tipped.
        let at = Affine {
            x: [4.0, 0.0, 0.0],
            y: [0.0, 0.6, 0.8],
            z: [0.0, -0.8, 0.6],
            t: [5.0, 0.0, 0.0],
        };
        let [nx, ny, nz] = at.normals();
        let local = [0.0, 0.0, 1.0];
        let n = [0, 1, 2].map(|k| nx[k] * local[0] + ny[k] * local[1] + nz[k] * local[2]);
        // Square to both of the face's edges in the world.
        assert!(dot(n, at.x).abs() < 1e-6 && dot(n, at.y).abs() < 1e-6);
    }

    #[test]
    fn a_grouped_part_is_shared_between_members_and_flattens_to_each_ones() {
        let mut pieces = Pieces::<Key>::default();
        pieces.put(Key::Triangle, LAMPS[0], Affine::IDENTITY, triangle);
        pieces.put(Key::Triangle, LAMPS[2], Affine::IDENTITY, triangle);
        assert_eq!(pieces.parts.len(), 1);
        assert_eq!(pieces.parts[0].labels, vec![LAMP]);
        assert_eq!(pieces.flatten().labels, vec![LAMPS[0], LAMPS[2]]);
    }

    #[test]
    fn a_part_is_made_once_per_key_and_label() {
        let mut pieces = Pieces::<Key>::default();
        let mut made = 0;
        for label in ["a", "a", "b"] {
            pieces.put(Key::Triangle, label, Affine::IDENTITY, |m, l| {
                made += 1;
                triangle(m, l);
            });
        }
        assert_eq!(
            (made, pieces.parts.len(), pieces.placements.len()),
            (2, 2, 3)
        );
        assert_eq!(pieces.triangle_count(), 3);
    }
}
