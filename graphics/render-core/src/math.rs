//! Vector and scalar helpers on `[f32; 3]`.
//!
//! Transcendental functions go through `libm` so every target rounds the same
//! way (see `clippy.toml` beside this crate).

pub type V3 = [f32; 3];

pub const PI: f32 = std::f32::consts::PI;
pub const TAU: f32 = std::f32::consts::TAU;

#[inline]
pub fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
pub fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub fn scale(a: V3, s: f32) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}

/// Component-wise product.
#[inline]
pub fn mul(a: V3, b: V3) -> V3 {
    [a[0] * b[0], a[1] * b[1], a[2] * b[2]]
}

#[inline]
pub fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
pub fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
pub fn length(a: V3) -> f32 {
    libm::sqrtf(dot(a, a))
}

#[inline]
pub fn unit(a: V3) -> V3 {
    let l = length(a);
    if l > 0.0 {
        scale(a, 1.0 / l)
    } else {
        [0.0; 3]
    }
}

#[inline]
pub fn mix(a: V3, b: V3, t: f32) -> V3 {
    add(a, scale(sub(b, a), t))
}

#[inline]
pub fn reflect(d: V3, n: V3) -> V3 {
    sub(d, scale(n, 2.0 * dot(n, d)))
}

#[inline]
pub fn saturate(x: f32) -> f32 {
    x.clamp(0.0, 1.0)
}

#[inline]
pub fn fract(x: f32) -> f32 {
    x - libm::floorf(x)
}

/// `0` at `a`, `1` at `b`, eased either side.
#[inline]
pub fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = saturate((x - a) / (b - a));
    t * t * (3.0 - 2.0 * t)
}

/// Schlick's grazing power for a normal-incidence cosine in `[0, 1]`.
#[inline]
pub fn grazing(cos: f32) -> f32 {
    let c = 1.0 - saturate(cos);
    let c2 = c * c;
    c2 * c2 * c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vectors_do_the_arithmetic() {
        let a = [1.0, 2.0, 3.0];
        let b = [4.0, -5.0, 6.0];
        assert_eq!(add(a, b), [5.0, -3.0, 9.0]);
        assert_eq!(sub(a, b), [-3.0, 7.0, -3.0]);
        assert_eq!(dot(a, b), 12.0);
        assert_eq!(cross(a, b), [27.0, 6.0, -13.0]);
        assert!((length([3.0, 4.0, 0.0]) - 5.0).abs() < 1e-6);
        assert_eq!(unit([0.0, 0.0, 0.0]), [0.0, 0.0, 0.0]);
        assert_eq!(mix([0.0; 3], [2.0; 3], 0.25), [0.5; 3]);
    }

    #[test]
    fn reflect_flips_the_normal_component() {
        let d = unit([1.0, -1.0, 0.0]);
        let n = [0.0, 1.0, 0.0];
        let r = reflect(d, n);
        assert!((r[0] - d[0]).abs() < 1e-6 && (r[1] + d[1]).abs() < 1e-6);
    }

    #[test]
    fn grazing_is_zero_at_normal_incidence_and_one_at_grazing() {
        assert_eq!(grazing(1.0), 0.0);
        assert!((grazing(0.0) - 1.0).abs() < 1e-6);
        assert!((grazing(0.5) - 0.5_f32.powi(5)).abs() < 1e-6);
    }
}
