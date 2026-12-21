//! A minimal mesh with a material label per face.
//!
//! The emitters are the whole kernel: extrude a plan ([`prism`]), revolve a
//! profile ([`lathe`]), run a cylinder or a cone between two points ([`tube`],
//! [`frustum`]), sweep a pipe along a path ([`sweep`]), ring an axis
//! ([`torus`]), place a quad. A part render and a compound render stand on the
//! same crate so the building designed in isolation and the one that ships are
//! emitted by the same code.
//!
//! Trigonometry goes through `libm`, never `f32`'s own `sin`/`cos`/`atan2`:
//! those call the platform's maths library, which rounds differently on
//! macOS, Linux and wasm, so one model came out a hair different on each, and
//! a generator that branches on what it built grew a different scene. `libm`
//! is the same bits everywhere. `clippy.toml` beside this crate refuses the
//! `f32` methods.

use std::f32::consts::TAU;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub type Label = &'static str;

/// Where a part sits: a plan-view origin, a height, and a yaw.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub origin: [f32; 2],
    pub z: f32,
    pub yaw: f32,
}

impl Frame {
    pub fn new(origin: [f32; 2], z: f32, yaw_deg: f32) -> Self {
        Self {
            origin,
            z,
            yaw: yaw_deg.to_radians(),
        }
    }

    pub fn place(&self, local: [f32; 3]) -> [f32; 3] {
        let (sin, cos) = libm::sincosf(self.yaw);
        [
            self.origin[0] + local[0] * cos - local[1] * sin,
            self.origin[1] + local[0] * sin + local[1] * cos,
            self.z + local[2],
        ]
    }

    /// A child frame at a plan offset in this frame's local space, same yaw.
    pub fn at(&self, offset: [f32; 2]) -> Self {
        let p = self.place([offset[0], offset[1], 0.0]);
        Self {
            origin: [p[0], p[1]],
            z: self.z,
            yaw: self.yaw,
        }
    }

    /// A frame at `from` whose local +x runs toward `to`, and the run's length.
    pub fn along(from: [f32; 2], to: [f32; 2], z: f32) -> (Self, f32) {
        let dx = to[0] - from[0];
        let dy = to[1] - from[1];
        (
            Self {
                origin: from,
                z,
                yaw: libm::atan2f(dy, dx),
            },
            (dx * dx + dy * dy).sqrt(),
        )
    }
}

#[derive(Debug, Clone, Default)]
pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    pub triangles: Vec<[u32; 3]>,
    pub labels: Vec<Label>,
}

impl Mesh {
    pub fn vert(&mut self, position: [f32; 3]) -> u32 {
        let index = self.positions.len() as u32;
        self.positions.push(position);
        index
    }

    pub fn tri(&mut self, a: u32, b: u32, c: u32, label: Label) {
        self.triangles.push([a, b, c]);
        self.labels.push(label);
    }

    pub fn quad(&mut self, a: u32, b: u32, c: u32, d: u32, label: Label) {
        self.tri(a, b, c, label);
        self.tri(a, c, d, label);
    }

    pub fn triangle_count(&self) -> usize {
        self.triangles.len()
    }
}

/// A centred rectangle, counter-clockwise.
pub fn rect(width: f32, depth: f32) -> Vec<[f32; 2]> {
    let (hw, hd) = (width * 0.5, depth * 0.5);
    vec![[hw, -hd], [hw, hd], [-hw, hd], [-hw, -hd]]
}

/// Extrude a closed plan from `z0` to a top that varies with plan position.
///
/// The varying top is what makes this a roof rather than a box: pass a closure
/// that slopes, and a shed's single pitch is one call.
///
/// The plan may be any simple polygon, wound counter-clockwise: a convex one is
/// capped as a fan from its first corner, and one with a notch (an L, a U) by
/// clipping ears, so no cap triangle lies across the notch.
pub fn prism(
    mesh: &mut Mesh,
    plan: &[[f32; 2]],
    frame: Frame,
    z0: f32,
    top: impl Fn([f32; 2]) -> f32,
    label: Label,
) {
    let n = plan.len();
    if n < 3 {
        return;
    }
    let low = mesh.positions.len() as u32;
    for p in plan {
        mesh.vert(frame.place([p[0], p[1], z0]));
    }
    let high = mesh.positions.len() as u32;
    for p in plan {
        mesh.vert(frame.place([p[0], p[1], top(*p)]));
    }
    for i in 0..n {
        let j = (i + 1) % n;
        let (li, lj) = (low + i as u32, low + j as u32);
        let (hi, hj) = (high + i as u32, high + j as u32);
        mesh.quad(li, lj, hj, hi, label);
    }
    for [a, b, c] in cap(plan).map(|corner| corner.map(|i| i as u32)) {
        mesh.tri(high + a, high + b, high + c, label);
        mesh.tri(low + a, low + c, low + b, label);
    }
}

/// How far the path `a`, `b`, `c` turns at `b`: positive to the left.
fn turn(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
    (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0])
}

/// A plan's cap as triangles of its own corners, wound as the plan is.
///
/// ```text
/// every corner turns one way ─▶ a fan from the first corner
/// a corner turns back        ─▶ ears clipped in plan order, the last three a fan
/// ```
fn cap(plan: &[[f32; 2]]) -> impl Iterator<Item = [usize; 3]> {
    let n = plan.len();
    let turns: Vec<f32> = (0..n)
        .map(|i| turn(plan[(i + n - 1) % n], plan[i], plan[(i + 1) % n]))
        .collect();
    let convex = turns.iter().all(|t| *t >= 0.0) || turns.iter().all(|t| *t <= 0.0);
    let mut left: Vec<usize> = (0..n).collect();
    let mut ears: Vec<[usize; 3]> = Vec::new();
    if !convex {
        // Which way the plan as a whole winds: the sign of twice its area.
        let area: f32 = (0..n)
            .map(|i| {
                let (p, q) = (plan[i], plan[(i + 1) % n]);
                p[0] * q[1] - q[0] * p[1]
            })
            .sum();
        let way = if area < 0.0 { -1.0 } else { 1.0 };
        while left.len() > 3 {
            let m = left.len();
            // An ear: a corner turning the plan's way with no other corner in it
            // or on its rim (a notch's corner on the cut would be left outside).
            let ear = (0..m).find(|&i| {
                let [a, b, c] = [left[(i + m - 1) % m], left[i], left[(i + 1) % m]];
                way * turn(plan[a], plan[b], plan[c]) > 0.0
                    && !left.iter().any(|&p| {
                        p != a
                            && p != b
                            && p != c
                            && way * turn(plan[a], plan[b], plan[p]) >= 0.0
                            && way * turn(plan[b], plan[c], plan[p]) >= 0.0
                            && way * turn(plan[c], plan[a], plan[p]) >= 0.0
                    })
            });
            // A plan that crosses itself has none: what is left is fanned.
            let Some(i) = ear else { break };
            ears.push([left[(i + m - 1) % m], left[i], left[(i + 1) % m]]);
            left.remove(i);
        }
    }
    let fan: Vec<[usize; 3]> = (1..left.len().saturating_sub(1))
        .map(|i| [left[0], left[i], left[i + 1]])
        .collect();
    ears.into_iter().chain(fan)
}

/// Revolve a profile of `[radius, z]` around the frame's vertical.
pub fn lathe(mesh: &mut Mesh, profile: &[[f32; 2]], segments: usize, frame: Frame, label: Label) {
    if profile.len() < 2 || segments < 3 {
        return;
    }
    for pair in profile.windows(2) {
        let (ra, za) = (pair[0][0], pair[0][1]);
        let (rb, zb) = (pair[1][0], pair[1][1]);
        if ra < 1e-6 && rb < 1e-6 {
            continue;
        }
        let step = TAU / segments as f32;
        let ring = |mesh: &mut Mesh, radius: f32, z: f32| -> u32 {
            let first = mesh.positions.len() as u32;
            for i in 0..segments {
                let t = step * i as f32;
                mesh.vert(frame.place([radius * libm::cosf(t), radius * libm::sinf(t), z]));
            }
            first
        };
        if ra < 1e-6 {
            let axis = mesh.vert(frame.place([0.0, 0.0, za]));
            let upper = ring(mesh, rb, zb);
            for i in 0..segments {
                let j = (i + 1) % segments;
                mesh.tri(axis, upper + j as u32, upper + i as u32, label);
            }
        } else if rb < 1e-6 {
            let lower = ring(mesh, ra, za);
            let axis = mesh.vert(frame.place([0.0, 0.0, zb]));
            for i in 0..segments {
                let j = (i + 1) % segments;
                mesh.tri(lower + i as u32, lower + j as u32, axis, label);
            }
        } else {
            let lower = ring(mesh, ra, za);
            let upper = ring(mesh, rb, zb);
            for i in 0..segments {
                let j = (i + 1) % segments;
                let (li, lj) = (lower + i as u32, lower + j as u32);
                let (ui, uj) = (upper + i as u32, upper + j as u32);
                mesh.quad(li, lj, uj, ui, label);
            }
        }
    }
}

/// A capped cylinder between two points — legs, rails, exhausts.
pub fn tube(mesh: &mut Mesh, a: [f32; 3], b: [f32; 3], radius: f32, segments: usize, label: Label) {
    let axis = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let length = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
    if length < 1e-6 || radius <= 0.0 || segments < 3 {
        return;
    }
    let (u, v) = ring_axes([axis[0] / length, axis[1] / length, axis[2] / length]);
    let step = TAU / segments as f32;
    let ring = |mesh: &mut Mesh, at: [f32; 3]| -> u32 {
        let first = mesh.positions.len() as u32;
        for i in 0..segments {
            let t = step * i as f32;
            let (s, c) = libm::sincosf(t);
            mesh.vert([
                at[0] + radius * (c * u[0] + s * v[0]),
                at[1] + radius * (c * u[1] + s * v[1]),
                at[2] + radius * (c * u[2] + s * v[2]),
            ]);
        }
        first
    };
    let start = ring(mesh, a);
    let end = ring(mesh, b);
    for i in 0..segments {
        let j = (i + 1) % segments;
        let (si, sj) = (start + i as u32, start + j as u32);
        let (ei, ej) = (end + i as u32, end + j as u32);
        mesh.quad(si, sj, ej, ei, label);
    }
    let start_axis = mesh.vert(a);
    let end_axis = mesh.vert(b);
    for i in 0..segments {
        let j = (i + 1) % segments;
        let (si, sj) = (start + i as u32, start + j as u32);
        let (ei, ej) = (end + i as u32, end + j as u32);
        mesh.tri(start_axis, sj, si, label);
        mesh.tri(end_axis, ei, ej, label);
    }
}

/// Two unit vectors square to `w` and to each other: the plane a ring is drawn
/// in when its axis is `w`.
fn ring_axes(w: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let helper = if w[2].abs() > 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 0.0, 1.0]
    };
    let u = normalise(cross(w, helper));
    (u, cross(w, u))
}

/// A capped cone between two points, a radius at each: a funnel, a dish, a
/// nose. A radius of zero closes that end to a point. Unlike [`lathe`], the
/// axis may lie in any direction.
pub fn frustum(
    mesh: &mut Mesh,
    a: [f32; 3],
    b: [f32; 3],
    radius_a: f32,
    radius_b: f32,
    segments: usize,
    label: Label,
) {
    let axis = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let length = dot(axis, axis).sqrt();
    if length < 1e-6 || radius_a < 0.0 || radius_b < 0.0 || segments < 3 {
        return;
    }
    if radius_a < 1e-6 && radius_b < 1e-6 {
        return;
    }
    let (u, v) = ring_axes([axis[0] / length, axis[1] / length, axis[2] / length]);
    let step = TAU / segments as f32;
    let ring = |mesh: &mut Mesh, at: [f32; 3], radius: f32| -> u32 {
        let first = mesh.positions.len() as u32;
        for i in 0..segments {
            let (s, c) = libm::sincosf(step * i as f32);
            mesh.vert([
                at[0] + radius * (c * u[0] + s * v[0]),
                at[1] + radius * (c * u[1] + s * v[1]),
                at[2] + radius * (c * u[2] + s * v[2]),
            ]);
        }
        first
    };
    let start_axis = mesh.vert(a);
    let end_axis = mesh.vert(b);
    // A closed end is its axis point; the side then fans to it and needs no cap.
    let start = (radius_a >= 1e-6).then(|| ring(mesh, a, radius_a));
    let end = (radius_b >= 1e-6).then(|| ring(mesh, b, radius_b));
    for i in 0..segments {
        let (i, j) = (i as u32, ((i + 1) % segments) as u32);
        match (start, end) {
            (Some(s), Some(e)) => {
                mesh.quad(s + i, s + j, e + j, e + i, label);
                mesh.tri(start_axis, s + j, s + i, label);
                mesh.tri(end_axis, e + i, e + j, label);
            }
            (Some(s), None) => {
                mesh.tri(s + i, s + j, end_axis, label);
                mesh.tri(start_axis, s + j, s + i, label);
            }
            (None, Some(e)) => {
                mesh.tri(start_axis, e + j, e + i, label);
                mesh.tri(end_axis, e + i, e + j, label);
            }
            (None, None) => {}
        }
    }
}

/// A ring of round section about `centre`, square to `axis`: a hoop round a
/// pipe, a rim on the ground, a band on a tank. `segments` counts the steps
/// round the ring, then round its section.
pub fn torus(
    mesh: &mut Mesh,
    centre: [f32; 3],
    axis: [f32; 3],
    major: f32,
    minor: f32,
    segments: [usize; 2],
    label: Label,
) {
    let [major_segments, minor_segments] = segments;
    if dot(axis, axis) < 1e-12
        || major <= 0.0
        || minor <= 0.0
        || major_segments < 3
        || minor_segments < 3
    {
        return;
    }
    let w = normalise(axis);
    let (u, v) = ring_axes(w);
    let first = mesh.positions.len() as u32;
    for i in 0..major_segments {
        let (s, c) = libm::sincosf(TAU * i as f32 / major_segments as f32);
        let out = [
            c * u[0] + s * v[0],
            c * u[1] + s * v[1],
            c * u[2] + s * v[2],
        ];
        for j in 0..minor_segments {
            let (ms, mc) = libm::sincosf(TAU * j as f32 / minor_segments as f32);
            let reach = major + minor * mc;
            mesh.vert([
                centre[0] + out[0] * reach + w[0] * minor * ms,
                centre[1] + out[1] * reach + w[1] * minor * ms,
                centre[2] + out[2] * reach + w[2] * minor * ms,
            ]);
        }
    }
    let at = |i: usize, j: usize| -> u32 {
        first + ((i % major_segments) * minor_segments + j % minor_segments) as u32
    };
    for i in 0..major_segments {
        for j in 0..minor_segments {
            mesh.quad(
                at(i, j),
                at(i + 1, j),
                at(i + 1, j + 1),
                at(i, j + 1),
                label,
            );
        }
    }
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalise(a: [f32; 3]) -> [f32; 3] {
    let len = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt().max(1e-9);
    [a[0] / len, a[1] / len, a[2] / len]
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Sweep a capped circular tube along a path — pipework, cable runs, anything
/// whose shape is a curve rather than two endpoints.
///
/// The path's samples are the resolution: hand it a curve's own points and the
/// tube is as smooth as the curve, with no joint or ball where the direction
/// changes. Rings are carried by rotation-minimising frames — each is the
/// previous one turned by the smallest rotation that follows the tangent — so a
/// bend never twists the section and offsets stay put along a long run.
pub fn sweep(mesh: &mut Mesh, path: &[[f32; 3]], radius: f32, segments: usize, label: Label) {
    let path = without_repeats(path);
    if path.len() < 2 || radius <= 0.0 || segments < 3 {
        return;
    }

    let tangents = tangents(&path);
    let mut normal = perpendicular(tangents[0]);
    let step = TAU / segments as f32;
    let mut rings = Vec::with_capacity(path.len());
    for (i, at) in path.iter().enumerate() {
        if i > 0 {
            normal = transport(normal, tangents[i - 1], tangents[i]);
        }
        let binormal = normalise(cross(tangents[i], normal));
        let first = mesh.positions.len() as u32;
        for j in 0..segments {
            let angle = step * j as f32;
            let (s, c) = libm::sincosf(angle);
            mesh.vert([
                at[0] + radius * (c * normal[0] + s * binormal[0]),
                at[1] + radius * (c * normal[1] + s * binormal[1]),
                at[2] + radius * (c * normal[2] + s * binormal[2]),
            ]);
        }
        rings.push(first);
    }

    for pair in rings.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        for j in 0..segments {
            let k = (j + 1) % segments;
            mesh.quad(
                a + j as u32,
                a + k as u32,
                b + k as u32,
                b + j as u32,
                label,
            );
        }
    }

    let start_axis = mesh.vert(path[0]);
    let end_axis = mesh.vert(*path.last().expect("checked"));
    let (first, last) = (rings[0], *rings.last().expect("checked"));
    for j in 0..segments {
        let k = (j + 1) % segments;
        mesh.tri(start_axis, first + k as u32, first + j as u32, label);
        mesh.tri(end_axis, last + j as u32, last + k as u32, label);
    }
}

fn without_repeats(path: &[[f32; 3]]) -> Vec<[f32; 3]> {
    let mut out: Vec<[f32; 3]> = Vec::with_capacity(path.len());
    for point in path {
        if out.last().is_none_or(|last| distance(*last, *point) > 1e-6) {
            out.push(*point);
        }
    }
    out
}

/// The path's direction at each point: the central difference inside, the
/// forward and backward difference at the ends.
fn tangents(path: &[[f32; 3]]) -> Vec<[f32; 3]> {
    (0..path.len())
        .map(|i| {
            let a = path[i.saturating_sub(1)];
            let b = path[(i + 1).min(path.len() - 1)];
            normalise([b[0] - a[0], b[1] - a[1], b[2] - a[2]])
        })
        .collect()
}

fn perpendicular(t: [f32; 3]) -> [f32; 3] {
    let helper = if t[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    normalise(cross(t, helper))
}

/// Turn `normal` by the smallest rotation taking `from` to `to`, and put it
/// back square to `to`. Called twice for a straight run, this is the identity.
fn transport(normal: [f32; 3], from: [f32; 3], to: [f32; 3]) -> [f32; 3] {
    let axis = cross(from, to);
    let sin = (dot(axis, axis)).sqrt();
    let cos = dot(from, to);
    let turned = if sin < 1e-5 {
        normal
    } else {
        rotate(normal, normalise(axis), libm::atan2f(sin, cos))
    };
    normalise([
        turned[0] - to[0] * dot(turned, to),
        turned[1] - to[1] * dot(turned, to),
        turned[2] - to[2] * dot(turned, to),
    ])
}

fn rotate(v: [f32; 3], axis: [f32; 3], angle: f32) -> [f32; 3] {
    let (sin, cos) = libm::sincosf(angle);
    let kxv = cross(axis, v);
    let kdv = dot(axis, v);
    [
        v[0] * cos + kxv[0] * sin + axis[0] * kdv * (1.0 - cos),
        v[1] * cos + kxv[1] * sin + axis[1] * kdv * (1.0 - cos),
        v[2] * cos + kxv[2] * sin + axis[2] * kdv * (1.0 - cos),
    ]
}

/// Write `{stem}.obj` and `{stem}.mtl`, one `usemtl` group per label.
///
/// Every label a face uses must appear in `colours`; a missing one is an error
/// rather than a silently untextured face.
pub fn write_obj(
    mesh: &Mesh,
    dir: &Path,
    stem: &str,
    colours: &[(&str, [f32; 3])],
) -> io::Result<PathBuf> {
    let mut order: Vec<Label> = Vec::new();
    for label in &mesh.labels {
        if !order.contains(label) {
            order.push(label);
        }
    }
    for label in &order {
        if !colours.iter().any(|(name, _)| name == label) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("no colour for material `{label}`"),
            ));
        }
    }

    let mtl_name = format!("{stem}.mtl");
    let obj_path = dir.join(format!("{stem}.obj"));
    let mut mtl = String::from("# compound-gen materials\n");
    for (name, [r, g, b]) in colours {
        mtl.push_str(&format!("\nnewmtl {name}\nKd {r:.4} {g:.4} {b:.4}\n"));
    }
    let mut obj = String::from("# compound-gen scene\n");
    obj.push_str(&format!("mtllib {mtl_name}\n"));
    for p in &mesh.positions {
        obj.push_str(&format!("v {:.4} {:.4} {:.4}\n", p[0], p[1], p[2]));
    }
    for label in &order {
        obj.push_str(&format!("usemtl {label}\n"));
        for (tri, face) in mesh.triangles.iter().zip(&mesh.labels) {
            if face != label {
                continue;
            }
            obj.push_str(&format!("f {} {} {}\n", tri[0] + 1, tri[1] + 1, tri[2] + 1));
        }
    }
    fs::write(dir.join(&mtl_name), mtl)?;
    fs::write(&obj_path, obj)?;
    Ok(obj_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATH: [[f32; 3]; 4] = [
        [0.0, 0.0, 3.0],
        [0.0, 0.0, 2.0],
        [0.4, 0.1, 1.1],
        [0.9, 0.2, 0.5],
    ];

    #[test]
    fn a_sweep_follows_its_path_at_its_radius() {
        let mut mesh = Mesh::default();
        sweep(&mut mesh, &PATH, 0.12, 8, "pipe");
        for (i, point) in PATH.iter().enumerate() {
            for j in 0..8 {
                let v = mesh.positions[i * 8 + j];
                let r = distance(v, *point);
                assert!((r - 0.12).abs() < 1e-4, "ring {i} vertex {j} at {r}");
            }
        }
        // Three runs of eight quads, and an eight-triangle cap at each end.
        assert_eq!(mesh.triangle_count(), 3 * 8 * 2 + 2 * 8);
    }

    #[test]
    fn every_ring_is_square_to_the_path() {
        let mut mesh = Mesh::default();
        sweep(&mut mesh, &PATH, 0.1, 8, "pipe");
        let tangents = tangents(&PATH);
        for (i, point) in PATH.iter().enumerate() {
            for j in 0..8 {
                let v = mesh.positions[i * 8 + j];
                let radial = [v[0] - point[0], v[1] - point[1], v[2] - point[2]];
                assert!(
                    dot(radial, tangents[i]).abs() < 1e-4,
                    "ring {i} vertex {j} is not square to the path"
                );
            }
        }
    }

    #[test]
    fn a_repeated_point_does_not_make_a_segment() {
        let path = [[0.0, 0.0, 0.0], [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]];
        let mut mesh = Mesh::default();
        sweep(&mut mesh, &path, 0.1, 6, "pipe");
        assert_eq!(mesh.triangle_count(), 6 * 2 + 2 * 6);
    }

    #[test]
    fn a_frustum_keeps_each_radius_at_its_own_end() {
        let (a, b) = ([1.0, 2.0, 0.5], [2.0, 4.0, 3.0]);
        let mut mesh = Mesh::default();
        frustum(&mut mesh, a, b, 0.8, 0.3, 12, "cone");
        // Two axis points, then a ring of twelve at each end.
        for i in 0..12 {
            assert!((distance(mesh.positions[2 + i], a) - 0.8).abs() < 1e-4);
            assert!((distance(mesh.positions[14 + i], b) - 0.3).abs() < 1e-4);
        }
        // Twelve side quads and a twelve-triangle cap at each end.
        assert_eq!(mesh.triangle_count(), 12 * 2 + 2 * 12);
    }

    #[test]
    fn a_frustum_closed_to_a_point_has_no_cap_there() {
        let mut mesh = Mesh::default();
        frustum(&mut mesh, [0.0; 3], [0.0, 0.0, 1.0], 0.5, 0.0, 8, "nose");
        // Eight side triangles to the point and an eight-triangle base.
        assert_eq!(mesh.triangle_count(), 8 + 8);
        let mut none = Mesh::default();
        frustum(&mut none, [0.0; 3], [0.0, 0.0, 1.0], 0.0, 0.0, 8, "nose");
        assert_eq!(none.positions.len(), 0);
    }

    #[test]
    fn a_torus_stays_within_its_two_radii_of_the_axis() {
        let centre = [3.0, -1.0, 2.0];
        let axis = normalise([1.0, 1.0, 0.5]);
        let mut mesh = Mesh::default();
        torus(&mut mesh, centre, axis, 2.0, 0.25, [24, 8], "hoop");
        assert_eq!(mesh.triangle_count(), 24 * 8 * 2);
        for p in &mesh.positions {
            let d = [p[0] - centre[0], p[1] - centre[1], p[2] - centre[2]];
            let along = dot(d, axis);
            let out = (dot(d, d) - along * along).sqrt();
            // Every vertex lies on the section's circle about the ring.
            let section = ((out - 2.0).powi(2) + along * along).sqrt();
            assert!((section - 0.25).abs() < 1e-4, "vertex {p:?} at {section}");
        }
    }

    /// The area of a cap's triangles, signed by their winding seen from above.
    fn cap_area(plan: &[[f32; 2]]) -> Vec<f32> {
        cap(plan)
            .map(|[a, b, c]| 0.5 * turn(plan[a], plan[b], plan[c]))
            .collect()
    }

    #[test]
    fn a_convex_plan_is_capped_as_a_fan_from_its_first_corner() {
        let fan: Vec<[usize; 3]> = cap(&rect(2.0, 1.0)).collect();
        assert_eq!(fan, vec![[0, 1, 2], [0, 2, 3]]);
        // Wound the other way, it is the same fan: its faces follow the plan.
        let clockwise: Vec<[f32; 2]> = rect(2.0, 1.0).into_iter().rev().collect();
        assert_eq!(cap(&clockwise).collect::<Vec<_>>(), fan);
    }

    #[test]
    fn a_notched_plan_is_capped_inside_its_outline() {
        // An L: a 2 by 2 square with its top-right 1 by 1 taken out.
        let l = [
            [0.0, 0.0],
            [2.0, 0.0],
            [2.0, 1.0],
            [1.0, 1.0],
            [1.0, 2.0],
            [0.0, 2.0],
        ];
        let areas = cap_area(&l);
        assert_eq!(areas.len(), 4);
        // Every triangle wound as the plan, and together exactly the L: a fan
        // from the first corner would lay one across the notch.
        assert!(areas.iter().all(|a| *a > 0.0), "{areas:?}");
        assert!((areas.iter().sum::<f32>() - 3.0).abs() < 1e-5, "{areas:?}");

        let clockwise: Vec<[f32; 2]> = l.into_iter().rev().collect();
        let areas = cap_area(&clockwise);
        assert!(areas.iter().all(|a| *a < 0.0), "{areas:?}");
        assert!((areas.iter().sum::<f32>() + 3.0).abs() < 1e-5, "{areas:?}");
    }

    #[test]
    fn a_prism_stands_its_plan_between_its_floor_and_its_top() {
        let mut mesh = Mesh::default();
        let frame = Frame::new([10.0, 20.0], 1.0, 90.0);
        // A single pitch: the top rises with local x.
        prism(
            &mut mesh,
            &rect(2.0, 1.0),
            frame,
            0.5,
            |p| 2.0 + p[0],
            "roof",
        );
        // Four sides of two triangles, and two caps of two.
        assert_eq!(mesh.triangle_count(), 4 * 2 + 2 * 2);
        assert_eq!(mesh.labels.len(), mesh.triangle_count());
        // Turned a quarter: local +x is world +y. The floor first, then the top.
        let floor = mesh.positions[0];
        let top = mesh.positions[4];
        for (got, want) in floor.iter().zip([10.5, 21.0, 1.5]) {
            assert!((got - want).abs() < 1e-4, "{floor:?}");
        }
        for (got, want) in top.iter().zip([10.5, 21.0, 4.0]) {
            assert!((got - want).abs() < 1e-4, "{top:?}");
        }
        let mut none = Mesh::default();
        prism(
            &mut none,
            &[[0.0, 0.0], [1.0, 0.0]],
            frame,
            0.0,
            |_| 1.0,
            "x",
        );
        assert_eq!(none.positions.len(), 0);
    }

    #[test]
    fn a_lathe_rings_each_band_at_its_profiles_radius() {
        let profile = [[0.0, 0.0], [1.0, 0.0], [0.5, 2.0], [0.0, 2.0]];
        let frame = Frame::new([3.0, 4.0], 1.0, 0.0);
        let mut mesh = Mesh::default();
        lathe(&mut mesh, &profile, 8, frame, "tank");
        // A fan to the axis at each end, and a band of quads between.
        assert_eq!(mesh.triangle_count(), 8 + 8 * 2 + 8);
        for p in &mesh.positions {
            let out = ((p[0] - 3.0).powi(2) + (p[1] - 4.0).powi(2)).sqrt();
            let want = match p[2] {
                z if (z - 1.0).abs() < 1e-5 => [0.0, 1.0],
                z if (z - 3.0).abs() < 1e-5 => [0.0, 0.5],
                z => panic!("a ring at {z}"),
            };
            assert!(
                want.iter().any(|r| (out - r).abs() < 1e-4),
                "{p:?} is {out} from the axis"
            );
        }
        let mut none = Mesh::default();
        lathe(&mut none, &profile, 2, frame, "tank");
        lathe(&mut none, &profile[..1], 8, frame, "tank");
        assert_eq!(none.positions.len(), 0);
    }

    #[test]
    fn a_tube_keeps_its_radius_about_its_axis_whichever_way_it_runs() {
        for b in [[0.0, 0.0, 2.0], [2.0, 0.0, 0.0], [1.0, -2.0, 0.5]] {
            let a = [0.5, 0.5, 0.5];
            let mut mesh = Mesh::default();
            tube(&mut mesh, a, b, 0.25, 10, "leg");
            // Ten side quads and a ten-triangle cap at each end.
            assert_eq!(mesh.triangle_count(), 10 * 2 + 2 * 10);
            // A ring of ten at each end, then the two axis points.
            for i in 0..10 {
                assert!((distance(mesh.positions[i], a) - 0.25).abs() < 1e-4);
                assert!((distance(mesh.positions[10 + i], b) - 0.25).abs() < 1e-4);
            }
            assert_eq!(mesh.positions[20], a);
            assert_eq!(mesh.positions[21], b);
        }
        let mut none = Mesh::default();
        tube(&mut none, [0.0; 3], [0.0; 3], 0.25, 10, "leg");
        tube(&mut none, [0.0; 3], [0.0, 0.0, 1.0], 0.25, 2, "leg");
        assert_eq!(none.positions.len(), 0);
    }

    #[test]
    fn a_degenerate_sweep_draws_nothing() {
        let mut mesh = Mesh::default();
        sweep(&mut mesh, &[[0.0, 0.0, 0.0]], 0.1, 8, "pipe");
        sweep(
            &mut mesh,
            &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
            0.0,
            8,
            "pipe",
        );
        assert_eq!(mesh.positions.len(), 0);
    }
}
