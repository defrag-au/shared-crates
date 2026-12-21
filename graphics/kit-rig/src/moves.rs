//! Rigid moves: turns and shifts, and putting one after another.

use kit_parts::parts::Affine;
use kit_parts::V3;

pub const X: V3 = [1.0, 0.0, 0.0];
pub const Y: V3 = [0.0, 1.0, 0.0];
pub const Z: V3 = [0.0, 0.0, 1.0];

pub fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

pub fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub fn mul(a: V3, k: f32) -> V3 {
    [a[0] * k, a[1] * k, a[2] * k]
}

pub fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub fn length(a: V3) -> f32 {
    libm::sqrtf(dot(a, a))
}

/// `a` at length 1, or `a` itself if it has no length.
pub fn unit(a: V3) -> V3 {
    let l = length(a);
    if l < 1e-12 {
        a
    } else {
        mul(a, 1.0 / l)
    }
}

/// `outer` after `inner`.
pub fn then(outer: Affine, inner: Affine) -> Affine {
    let turned = |v: V3| sub(outer.apply(v), outer.t);
    Affine {
        x: turned(inner.x),
        y: turned(inner.y),
        z: turned(inner.z),
        t: outer.apply(inner.t),
    }
}

pub fn shift(by: V3) -> Affine {
    Affine {
        t: by,
        ..Affine::IDENTITY
    }
}

/// A turn of `angle` about the line through `pivot` along `axis`.
pub fn about(pivot: V3, axis: V3, angle: f32) -> Affine {
    let k = unit(axis);
    let (sin, cos) = libm::sincosf(angle);
    let turned = |v: V3| {
        add(
            add(mul(v, cos), mul(cross(k, v), sin)),
            mul(k, dot(k, v) * (1.0 - cos)),
        )
    };
    Affine {
        x: turned(X),
        y: turned(Y),
        z: turned(Z),
        t: sub(pivot, turned(pivot)),
    }
}

/// The shortest turn about `pivot` that points `from` along `to`.
pub fn aim(pivot: V3, from: V3, to: V3) -> Affine {
    let (from, to) = (unit(from), unit(to));
    let axis = cross(from, to);
    let sin = length(axis);
    if sin < 1e-6 {
        return Affine::IDENTITY;
    }
    about(pivot, axis, libm::atan2f(sin, dot(from, to)))
}

/// What undoes a rigid move.
pub fn undone(m: Affine) -> Affine {
    let (x, y, z) = (
        [m.x[0], m.y[0], m.z[0]],
        [m.x[1], m.y[1], m.z[1]],
        [m.x[2], m.y[2], m.z[2]],
    );
    let back = Affine {
        x,
        y,
        z,
        t: [0.0; 3],
    };
    Affine {
        t: mul(back.apply(m.t), -1.0),
        ..back
    }
}

/// Whether `m` only turns and carries: nothing stretched, sheared or turned
/// inside out.
pub fn rigid(m: &Affine) -> bool {
    let (x, y, z) = (m.x, m.y, m.z);
    [dot(x, x), dot(y, y), dot(z, z), dot(cross(x, y), z)]
        .iter()
        .all(|d| (d - 1.0).abs() < 1e-3)
        && [dot(x, y), dot(y, z), dot(z, x)]
            .iter()
            .all(|d| d.abs() < 1e-3)
}

/// A point or a way, mirrored in the plane y = 0.
pub fn flipped(p: V3) -> V3 {
    [p[0], -p[1], p[2]]
}
