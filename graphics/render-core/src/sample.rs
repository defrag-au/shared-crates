//! Deterministic per-pixel, per-step sample points.
//!
//! A point is a pure function of `(pixel, step, dimension)`: no state, no
//! thread-local RNG, no texture. Every pixel gets its own Cranley–Patterson
//! shift of an additive sequence, so a frame is the same bits whatever the
//! worker count and residual grain sits still in screen space across a loop.

use crate::math::fract;

/// The number of independent dimensions [`Samples::at`] provides. A host needs
/// two for the frame jitter, two for the lens aperture, two for the sun and two
/// per area light; sixteen covers our jobs.
pub const DIMENSIONS: usize = 16;

/// Additive recurrence strides: the first pair is the R2 sequence, the rest
/// are fractional parts of common irrationals. Any fixed, mutually irrational
/// set that is not correlated works; these are easy to check by eye.
const STRIDES: [f32; DIMENSIONS] = [
    0.754_877_7,  // 1 / plastic constant
    0.569_840_3,  // (1 / plastic constant)^2
    0.414_213_56, // sqrt(2) - 1
    0.732_050_8,  // sqrt(3) - 1
    0.236_067_98, // sqrt(5) - 2
    0.645_751_3,  // sqrt(7) - 2
    0.324_717_96, // plastic constant - 1
    0.618_034,    // golden ratio - 1
    0.141_592_65, // pi - 3
    0.718_281_8,  // e - 2
    0.302_775_64, // (sqrt(13) - 3) / 2
    0.795_831_5,  // sqrt(23) - 4
    0.449_489_7,  // sqrt(6) - 2
    0.517_638_1,  // 2 sin(15 deg)
    0.577_215_6,  // Euler-Mascheroni
    0.271_828_18, // e / 10
];

/// A 32-bit integer mixer (MurmurHash3's finaliser).
#[inline]
pub fn hash32(mut h: u32) -> u32 {
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^ (h >> 16)
}

#[inline]
fn unit_float(h: u32) -> f32 {
    // The top 24 bits fill an f32 mantissa exactly, so this is in [0, 1).
    (h >> 8) as f32 * (1.0 / 16_777_216.0)
}

/// One sample index at one pixel: `step` is the sample within the pixel and
/// `pixel` is already a hash of the pixel's index and the frame's seed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Samples {
    pixel: u32,
    step: u32,
}

impl Samples {
    #[inline]
    pub fn new(pixel: u32, step: u32) -> Self {
        Self { pixel, step }
    }

    /// A point in `[0, 1)` for `dimension` at this step.
    #[inline]
    pub fn at(&self, dimension: usize) -> f32 {
        let stride = STRIDES[dimension];
        let salt = 0x9e37_79b9u32.wrapping_mul(dimension as u32 + 1);
        let offset = unit_float(hash32(self.pixel ^ salt));
        fract(offset + (self.step as f32 + 0.5) * stride)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_are_in_range_and_repeat_for_the_same_index() {
        for pixel in [0, 1, 7, 1_000_003, u32::MAX] {
            let a = Samples::new(pixel, 3);
            let b = Samples::new(pixel, 3);
            for dim in 0..DIMENSIONS {
                let v = a.at(dim);
                assert!((0.0..1.0).contains(&v), "pixel {pixel} dim {dim}: {v}");
                assert_eq!(v, b.at(dim));
            }
        }
    }

    #[test]
    fn steps_and_dimensions_differ() {
        let s = Samples::new(42, 0);
        let next = Samples::new(42, 1);
        assert_ne!(s.at(0), next.at(0));
        assert_ne!(s.at(0), s.at(1));
        assert_ne!(Samples::new(43, 0).at(0), s.at(0));
    }

    #[test]
    fn the_first_dimension_fills_the_unit_interval_roughly_uniformly() {
        let mut bands = [0usize; 10];
        for pixel in 0..10_000u32 {
            let v = Samples::new(hash32(pixel), 0).at(0);
            bands[(v * 10.0) as usize] += 1;
        }
        for (k, count) in bands.iter().enumerate() {
            assert!((850..1150).contains(count), "band {k}: {count}");
        }
    }
}
