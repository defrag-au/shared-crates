//! Parts that pass through each other, read from the flattened scene.
//!
//! A generator places things by rule, and a rule nobody wrote is a hose
//! through a terminal's foot or a cabinet across a door frame — found, until
//! now, by somebody looking at a render. [`overlaps`] finds them from the
//! [`DrawList`] alone: every pair of **groups** whose surfaces cross, with how
//! much and where.
//!
//! ## What counts
//!
//! A mesh belongs to a group — by default its name up to the last `/`, so a
//! part drawn in several materials (`cell-0/vat.cradle/metal`,
//! `cell-0/vat.cradle/brass`) is one thing and never clashes with itself. Two
//! triangles of different groups *cross* when each passes through the
//! other's plane inside it; touching (a box standing on a floor, two faces in
//! one plane) is not crossing. A pair's `length` is the total of those
//! crossings' lengths, metres: the seam the two surfaces share.
//!
//! Plenty of crossings are meant — a coupling set into the wall it bolts to.
//! [`Rules::allow`] names those joints, by group pattern (`*` is a wildcard):
//! the list is the scene's intended joints, written down. [`Rules::skip`]
//! drops groups that are not solid at all (decals, effects), and translucent
//! and unlit meshes are left out unless asked for.
//!
//! ## What it cannot see
//!
//! A thing wholly inside another crosses no surface and is not found. Depth
//! is not measured: a flange seated a millimetre in and a pipe run clean
//! through both report the seam they cut, so a shallow, intended seating is
//! an `allow`, not a tolerance. And a group is the unit — two terminals drawn
//! as one part are one group, and cannot be found crossing each other.
//!
//! Pure, deterministic, no clock: a test's check, not a frame's.

use std::collections::HashMap;

use crate::draw::DrawList;
use crate::material::Shade;
use crate::math::Vec3;

/// How [`overlaps`] reads a scene.
#[derive(Clone, Debug)]
pub struct Rules {
    /// Pairs of group patterns that are meant to cross (either order).
    pub allow: Vec<(String, String)>,
    /// Group patterns left out altogether.
    pub skip: Vec<String>,
    /// A pair whose crossings total less than this, metres, is a graze and
    /// is not reported.
    pub min_length: f32,
    /// Count translucent meshes (alpha under 255) as solid.
    pub translucent: bool,
    /// Count unlit meshes as solid.
    pub unlit: bool,
    /// The broad phase's cell, metres: about the size of the scene's
    /// ordinary triangles.
    pub cell: f32,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            allow: Vec::new(),
            skip: Vec::new(),
            min_length: 0.05,
            translucent: false,
            unlit: false,
            cell: 0.25,
        }
    }
}

impl Rules {
    /// Mark the groups matching `a` and `b` as meant to cross.
    pub fn allow(mut self, a: &str, b: &str) -> Self {
        self.allow.push((a.to_string(), b.to_string()));
        self
    }

    /// Leave the groups matching `pattern` out.
    pub fn skip(mut self, pattern: &str) -> Self {
        self.skip.push(pattern.to_string());
        self
    }

    fn allowed(&self, a: &str, b: &str) -> bool {
        self.allow
            .iter()
            .any(|(x, y)| (matches(x, a) && matches(y, b)) || (matches(x, b) && matches(y, a)))
    }
}

/// Two groups whose surfaces cross.
#[derive(Clone, Debug, PartialEq)]
pub struct Overlap {
    /// The two groups, in name order.
    pub a: String,
    pub b: String,
    /// How many triangle pairs cross.
    pub crossings: usize,
    /// The total length of those crossings, metres.
    pub length: f32,
    /// The box round every crossing: where to look.
    pub min: Vec3,
    pub max: Vec3,
}

impl Overlap {
    /// One line: `overlap A x B crossings=N length=L at=x,y,z size=w,d,h`.
    pub fn dump(&self) -> String {
        let (lo, hi) = (self.min, self.max);
        format!(
            "overlap {} x {} crossings={} length={:.2} at={:.2},{:.2},{:.2} size={:.2},{:.2},{:.2}",
            self.a,
            self.b,
            self.crossings,
            self.length,
            (lo.x + hi.x) * 0.5,
            (lo.y + hi.y) * 0.5,
            (lo.z + hi.z) * 0.5,
            hi.x - lo.x,
            hi.y - lo.y,
            hi.z - lo.z,
        )
    }
}

/// A mesh's group: its name up to the last `/` (the whole name without one).
pub fn group_of(name: &str) -> &str {
    name.rsplit_once('/').map_or(name, |(group, _)| group)
}

/// `*` matches any run of characters; anything else matches itself.
pub fn matches(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or("");
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let mut last = first;
    let mut starred = false;
    for part in parts {
        starred = true;
        last = part;
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    if !starred {
        return rest.is_empty();
    }
    // The pattern's tail must end the text (an empty tail is a trailing `*`).
    last.is_empty() || text.ends_with(last)
}

struct Tri {
    v: [Vec3; 3],
    lo: [f32; 3],
    hi: [f32; 3],
    group: u32,
}

/// Every pair of groups in `list` whose surfaces cross, the longest seam
/// first.
pub fn overlaps(list: &DrawList, rules: &Rules) -> Vec<Overlap> {
    let mut groups: Vec<&str> = Vec::new();
    let mut ids: HashMap<&str, u32> = HashMap::new();
    let mut tris: Vec<Tri> = Vec::new();
    for mesh in &list.meshes {
        if (!rules.translucent && mesh.color[3] < 255)
            || (!rules.unlit && mesh.shade == Shade::Unlit)
        {
            continue;
        }
        let name = group_of(&mesh.name);
        if rules.skip.iter().any(|pattern| matches(pattern, name)) {
            continue;
        }
        let group = *ids.entry(name).or_insert_with(|| {
            groups.push(name);
            (groups.len() - 1) as u32
        });
        for idx in mesh.indices.as_chunks::<3>().0 {
            let v = [
                mesh.verts[idx[0] as usize].0,
                mesh.verts[idx[1] as usize].0,
                mesh.verts[idx[2] as usize].0,
            ];
            // A sliver has no plane to cross.
            if (v[1] - v[0]).cross(v[2] - v[0]).length() < 1e-10 {
                continue;
            }
            let mut lo = [f32::INFINITY; 3];
            let mut hi = [f32::NEG_INFINITY; 3];
            for p in v {
                for (axis, value) in p.to_array().into_iter().enumerate() {
                    lo[axis] = lo[axis].min(value);
                    hi[axis] = hi[axis].max(value);
                }
            }
            tris.push(Tri { v, lo, hi, group });
        }
    }

    // Which pairs of groups may be reported at all: decided once.
    let n = groups.len();
    let mut clash = vec![false; n * n];
    for a in 0..n {
        for b in (a + 1)..n {
            let open = !rules.allowed(groups[a], groups[b]);
            clash[a * n + b] = open;
            clash[b * n + a] = open;
        }
    }

    let cell = rules.cell.max(1e-3);
    let at = |x: f32| (x / cell).floor() as i32;
    let mut grid: HashMap<[i32; 3], Vec<u32>> = HashMap::new();
    for (index, tri) in tris.iter().enumerate() {
        for x in at(tri.lo[0])..=at(tri.hi[0]) {
            for y in at(tri.lo[1])..=at(tri.hi[1]) {
                for z in at(tri.lo[2])..=at(tri.hi[2]) {
                    grid.entry([x, y, z]).or_default().push(index as u32);
                }
            }
        }
    }

    struct Found {
        crossings: usize,
        length: f32,
        lo: [f32; 3],
        hi: [f32; 3],
    }
    let mut found: HashMap<(u32, u32), Found> = HashMap::new();
    // Deterministic whatever the map's order: each pair is judged in one
    // cell only, and the sums are over a sorted key at the end.
    let mut cells: Vec<&[i32; 3]> = grid.keys().collect();
    cells.sort_unstable();
    for key in cells {
        let members = &grid[key];
        for (i, &ia) in members.iter().enumerate() {
            let a = &tris[ia as usize];
            for &ib in &members[i + 1..] {
                let b = &tris[ib as usize];
                if a.group == b.group || !clash[a.group as usize * n + b.group as usize] {
                    continue;
                }
                // Boxes apart: no crossing. Boxes together: judge the pair
                // in the one cell that holds their shared box's low corner.
                let mut apart = false;
                let mut home = [0i32; 3];
                for axis in 0..3 {
                    let lo = a.lo[axis].max(b.lo[axis]);
                    apart |= lo > a.hi[axis].min(b.hi[axis]);
                    home[axis] = at(lo);
                }
                if apart || home != *key {
                    continue;
                }
                let Some((p, q)) = crossing(&a.v, &b.v) else {
                    continue;
                };
                let pair = (a.group.min(b.group), a.group.max(b.group));
                let entry = found.entry(pair).or_insert(Found {
                    crossings: 0,
                    length: 0.0,
                    lo: [f32::INFINITY; 3],
                    hi: [f32::NEG_INFINITY; 3],
                });
                entry.crossings += 1;
                entry.length += (q - p).length();
                for end in [p, q] {
                    for (axis, value) in end.to_array().into_iter().enumerate() {
                        entry.lo[axis] = entry.lo[axis].min(value);
                        entry.hi[axis] = entry.hi[axis].max(value);
                    }
                }
            }
        }
    }

    let mut out: Vec<Overlap> = found
        .into_iter()
        .filter(|(_, f)| f.length >= rules.min_length)
        .map(|((a, b), f)| {
            let (a, b) = (groups[a as usize], groups[b as usize]);
            let (a, b) = if a <= b { (a, b) } else { (b, a) };
            Overlap {
                a: a.to_string(),
                b: b.to_string(),
                crossings: f.crossings,
                length: f.length,
                min: Vec3::from_array(f.lo),
                max: Vec3::from_array(f.hi),
            }
        })
        .collect();
    out.sort_by(|x, y| {
        y.length
            .total_cmp(&x.length)
            .then_with(|| (&x.a, &x.b).cmp(&(&y.a, &y.b)))
    });
    out
}

/// How near a plane counts as on it, metres: resting on a surface is not
/// passing through it.
const TOUCH: f32 = 1e-4;

/// Where triangle `a` and triangle `b` cross: the segment both share, or
/// `None` when they miss, only touch, or lie in one plane.
fn crossing(a: &[Vec3; 3], b: &[Vec3; 3]) -> Option<(Vec3, Vec3)> {
    let nb = (b[1] - b[0]).cross(b[2] - b[0]).normalized();
    let da = a.map(|p| snap((p - b[0]).dot(nb)));
    if !straddles(da) {
        return None;
    }
    let na = (a[1] - a[0]).cross(a[2] - a[0]).normalized();
    let db = b.map(|p| snap((p - a[0]).dot(na)));
    if !straddles(db) {
        return None;
    }
    // Both cut the line where the two planes meet; they cross where their
    // cuts along it overlap.
    let line = na.cross(nb);
    if line.length() < 1e-8 {
        return None;
    }
    let (a0, a1) = cut(a, da);
    let (b0, b1) = cut(b, db);
    let along = |p: Vec3| p.dot(line);
    let (a0, a1) = if along(a0) <= along(a1) {
        (a0, a1)
    } else {
        (a1, a0)
    };
    let (b0, b1) = if along(b0) <= along(b1) {
        (b0, b1)
    } else {
        (b1, b0)
    };
    let start = if along(a0) >= along(b0) { a0 } else { b0 };
    let end = if along(a1) <= along(b1) { a1 } else { b1 };
    (along(end) - along(start) > TOUCH * line.length()).then_some((start, end))
}

fn snap(d: f32) -> f32 {
    if d.abs() < TOUCH {
        0.0
    } else {
        d
    }
}

/// Whether a triangle has corners strictly either side of a plane.
fn straddles(d: [f32; 3]) -> bool {
    d.iter().any(|x| *x > 0.0) && d.iter().any(|x| *x < 0.0)
}

/// The two points where a straddling triangle's edges meet the plane its
/// corners are `d` from.
fn cut(t: &[Vec3; 3], d: [f32; 3]) -> (Vec3, Vec3) {
    let mut ends = [t[0]; 2];
    let mut count = 0;
    for (i, j) in [(0, 1), (1, 2), (2, 0)] {
        let (di, dj) = (d[i], d[j]);
        if (di > 0.0 && dj < 0.0) || (di < 0.0 && dj > 0.0) {
            let s = di / (di - dj);
            if count < 2 {
                ends[count] = t[i] + (t[j] - t[i]) * s;
                count += 1;
            }
        } else if di == 0.0 && count < 2 {
            // A corner on the plane is an end of the cut itself.
            ends[count] = t[i];
            count += 1;
        }
    }
    (ends[0], ends[1])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Node, Prim, Scene};

    fn list(nodes: Vec<Node>) -> DrawList {
        let mut scene = Scene::new();
        for node in nodes {
            scene.insert(node).unwrap();
        }
        scene
            .insert(Node::camera("cam", Vec3::new(0.0, 0.0, 9.0), Vec3::ZERO))
            .unwrap();
        scene.draw_list().unwrap()
    }

    fn slab(name: &str, at: Vec3, size: Vec3) -> Node {
        Node::mesh(name, Prim::Box).at(at).scale(size)
    }

    #[test]
    fn two_boxes_run_through_each_other_are_found() {
        let found = overlaps(
            &list(vec![
                slab("a/body", Vec3::ZERO, Vec3::new(2.0, 0.4, 0.4)),
                slab("b/body", Vec3::ZERO, Vec3::new(0.4, 2.0, 0.4)),
            ]),
            &Rules::default(),
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].a.as_str(), found[0].b.as_str()), ("a", "b"));
        assert!(found[0].length > 0.5, "{}", found[0].dump());
        // The seam is round the middle, where they cross.
        assert!(
            found[0].min.x > -0.3 && found[0].max.x < 0.3,
            "{}",
            found[0].dump()
        );
    }

    #[test]
    fn apart_or_only_touching_is_not_an_overlap() {
        // Apart, and then standing exactly on top: faces in one plane.
        for z in [3.0, 0.4] {
            let found = overlaps(
                &list(vec![
                    slab("a/body", Vec3::ZERO, Vec3::new(1.0, 1.0, 0.4)),
                    slab("b/body", Vec3::new(0.0, 0.0, z), Vec3::new(0.5, 0.5, 0.4)),
                ]),
                &Rules::default(),
            );
            assert!(found.is_empty(), "z={z}: {found:?}");
        }
    }

    #[test]
    fn one_group_and_an_allowed_joint_are_left_alone() {
        let crossed = |a: &str, b: &str| {
            list(vec![
                slab(a, Vec3::ZERO, Vec3::new(2.0, 0.4, 0.4)),
                slab(b, Vec3::ZERO, Vec3::new(0.4, 2.0, 0.4)),
            ])
        };
        // Two materials of one part.
        assert!(overlaps(&crossed("vat/metal", "vat/brass"), &Rules::default()).is_empty());
        let joint = crossed("hose-1/tube", "cradle/wall");
        assert_eq!(overlaps(&joint, &Rules::default()).len(), 1);
        let rules = Rules::default().allow("hose-*", "cradle");
        assert!(overlaps(&joint, &rules).is_empty());
        let rules = Rules::default().skip("hose-*");
        assert!(overlaps(&joint, &rules).is_empty());
    }

    #[test]
    fn patterns_match_with_stars() {
        assert!(matches("cell-*/vat.cradle", "cell-2/vat.cradle"));
        assert!(matches("*", "anything"));
        assert!(matches("room.*", "room.floor"));
        assert!(matches("vat", "vat"));
        assert!(!matches("vat", "vat.cradle"));
        assert!(!matches("cell-*/vat.cradle", "cell-2/vat.glass"));
        assert!(!matches("*.floor", "room.floor.x"));
    }

    #[test]
    fn the_answer_does_not_depend_on_the_order_things_were_added() {
        let a = slab("a/body", Vec3::ZERO, Vec3::new(2.0, 0.4, 0.4));
        let b = slab("b/body", Vec3::ZERO, Vec3::new(0.4, 2.0, 0.4));
        let c = slab("c/body", Vec3::new(0.6, 0.0, 0.0), Vec3::new(0.3, 0.3, 2.0));
        let one = overlaps(
            &list(vec![a.clone(), b.clone(), c.clone()]),
            &Rules::default(),
        );
        let two = overlaps(&list(vec![c, b, a]), &Rules::default());
        let lines = |found: &[Overlap]| found.iter().map(Overlap::dump).collect::<Vec<_>>();
        assert_eq!(lines(&one), lines(&two));
    }
}
