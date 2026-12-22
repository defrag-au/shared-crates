//! A linear frame and the row-band accumulation loop.
//!
//! The host owns the threads: [`render_rows_into`] fills one contiguous band
//! of rows and never touches anything else, so a native host can hand bands to
//! scoped threads and a wasm host calls it once for all rows. Determinism does
//! not depend on the split: a pixel's samples depend only on its own index and
//! step.

use std::ops::Range;

use crate::math::V3;
use crate::sample::{hash32, Samples};

/// What one sample of a pixel produced.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shade {
    /// Linear radiance, or zero for a miss with transparent film.
    pub radiance: V3,
    /// How much of this sample the primary ray covered: 1 for a hit, 0 for a
    /// miss. Averaged per pixel into [`Frame::coverage`].
    pub coverage: f32,
}

impl Shade {
    /// A primary ray that hit geometry.
    pub fn hit(radiance: V3) -> Self {
        Self {
            radiance,
            coverage: 1.0,
        }
    }

    /// A primary ray that hit nothing.
    pub fn miss() -> Self {
        Self {
            radiance: [0.0; 3],
            coverage: 0.0,
        }
    }
}

/// A rectangular linear image: averaged radiance and coverage per pixel, row
/// major, top row first.
#[derive(Clone, Debug)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub linear: Vec<V3>,
    pub coverage: Vec<f32>,
}

impl Frame {
    pub fn new(width: u32, height: u32) -> Self {
        assert!(width > 0 && height > 0, "frame must have a pixel");
        let count = width as usize * height as usize;
        Self {
            width,
            height,
            linear: vec![[0.0; 3]; count],
            coverage: vec![0.0; count],
        }
    }

    /// Render `rows` (clamped to the frame) at `spp` samples per pixel, calling
    /// `shade` for each sample. Pixels outside the rows are untouched.
    pub fn render_rows<F>(&mut self, rows: Range<u32>, spp: u32, seed: u32, shade: F)
    where
        F: FnMut(u32, u32, &Samples) -> Shade,
    {
        let y0 = rows.start.min(self.height);
        let y1 = rows.end.min(self.height);
        if y0 >= y1 {
            return;
        }
        let width = self.width as usize;
        let start = y0 as usize * width;
        let end = y1 as usize * width;
        render_rows_into(
            &mut self.linear[start..end],
            &mut self.coverage[start..end],
            self.width,
            y0,
            spp,
            seed,
            shade,
        );
    }
}

/// Render a contiguous band of complete rows into slices of a [`Frame`].
///
/// `linear` and `coverage` are row-major from `first_row` downward, both the
/// same length and a whole number of `width`-pixel rows; `coverage` is the
/// matching slice of the frame's coverage buffer. Each pixel is overwritten
/// with its average over `spp` samples.
pub fn render_rows_into<F>(
    linear: &mut [V3],
    coverage: &mut [f32],
    width: u32,
    first_row: u32,
    spp: u32,
    seed: u32,
    shade: F,
) where
    F: FnMut(u32, u32, &Samples) -> Shade,
{
    assert!(spp > 0, "a frame needs at least one sample per pixel");
    render_rows_sampled_into(
        linear,
        coverage,
        width,
        first_row,
        Sampling::fixed(spp),
        seed,
        shade,
    );
}

/// How many samples a pixel takes: at least `least`, then more in steps of
/// `least` until its grain is under `noise` or it has taken `most`.
///
/// Grain is the standard error of the pixel's mean, per channel, as a share
/// of that channel's brightness. Below [`Sampling::SHADOW`] the share is of
/// that floor instead, so a near-black pixel is not chased for grain no
/// display shows. Coverage is judged the same way against full coverage, so
/// an edge keeps sampling until its alpha is settled too.
///
/// A pixel's samples are a prefix of one fixed sequence, so the picture stays
/// a pure function of the scene: no pixel's count depends on a neighbour, a
/// thread or the order of work.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sampling {
    pub least: u32,
    pub most: u32,
    pub noise: f32,
}

impl Sampling {
    /// Linear radiance below which grain is measured against this floor.
    pub const SHADOW: f32 = 0.02;

    /// Every pixel takes exactly `spp` samples.
    pub fn fixed(spp: u32) -> Self {
        Self {
            least: spp,
            most: spp,
            noise: 0.0,
        }
    }

    /// Whether a pixel with these running sums over `count` samples is settled.
    fn settled(&self, count: u32, sum: [f32; 4], squares: [f32; 4]) -> bool {
        if count < 2 {
            return false;
        }
        let n = count as f32;
        (0..4).all(|channel| {
            let mean = sum[channel] / n;
            let spread = (squares[channel] - sum[channel] * mean).max(0.0);
            let error = libm::sqrtf(spread / (n * (n - 1.0)));
            // Coverage is a share already; its floor is full coverage.
            let floor = if channel == 3 { 1.0 } else { Self::SHADOW };
            error <= self.noise * mean.max(floor)
        })
    }
}

/// As [`render_rows_into`], with each pixel taking as many samples as
/// `sampling` says its grain needs.
pub fn render_rows_sampled_into<F>(
    linear: &mut [V3],
    coverage: &mut [f32],
    width: u32,
    first_row: u32,
    sampling: Sampling,
    seed: u32,
    mut shade: F,
) where
    F: FnMut(u32, u32, &Samples) -> Shade,
{
    assert!(
        sampling.least > 0,
        "a frame needs at least one sample per pixel"
    );
    assert!(
        sampling.most >= sampling.least,
        "a pixel's most samples cannot be under its least"
    );
    assert!(width > 0, "a frame needs at least one pixel per row");
    assert_eq!(
        linear.len(),
        coverage.len(),
        "linear and coverage bands must have the same length"
    );
    let width = width as usize;
    assert_eq!(
        linear.len() % width,
        0,
        "a band must be a whole number of rows"
    );
    for (row, (linear_row, coverage_row)) in linear
        .chunks_mut(width)
        .zip(coverage.chunks_mut(width))
        .enumerate()
    {
        let y = first_row + row as u32;
        for (column, (out_linear, out_coverage)) in linear_row
            .iter_mut()
            .zip(coverage_row.iter_mut())
            .enumerate()
        {
            let x = column as u32;
            let pixel_seed = hash32((y * width as u32 + x) ^ seed);
            // Radiance in the first three, coverage in the fourth.
            let mut sum = [0.0f32; 4];
            let mut squares = [0.0f32; 4];
            let mut count = 0u32;
            while count < sampling.most {
                let samples = Samples::new(pixel_seed, count);
                let shaded = shade(x, y, &samples);
                debug_assert!(
                    shaded.radiance.iter().all(|c| c.is_finite()),
                    "non-finite radiance at ({x}, {y})"
                );
                let values = [
                    shaded.radiance[0],
                    shaded.radiance[1],
                    shaded.radiance[2],
                    shaded.coverage,
                ];
                for channel in 0..4 {
                    sum[channel] += values[channel];
                    squares[channel] += values[channel] * values[channel];
                }
                count += 1;
                if count < sampling.most
                    && count.is_multiple_of(sampling.least)
                    && sampling.settled(count, sum, squares)
                {
                    break;
                }
            }
            let inverse = 1.0 / count as f32;
            *out_linear = [sum[0] * inverse, sum[1] * inverse, sum[2] * inverse];
            *out_coverage = sum[3] * inverse;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shade whose value depends on the sample point, so a wrong sample
    /// sequence shows up as a wrong pixel.
    fn dot_shade(x: u32, y: u32, samples: &Samples) -> Shade {
        let v = samples.at(0) * 0.5 + samples.at(1) * 0.25;
        Shade::hit([v, x as f32 * 0.01, y as f32 * 0.01])
    }

    #[test]
    fn rendering_row_bands_equals_rendering_the_whole_frame() {
        let (width, height) = (7u32, 5u32);
        let mut whole = Frame::new(width, height);
        whole.render_rows(0..height, 8, 3, dot_shade);
        let mut split = Frame::new(width, height);
        split.render_rows(0..2, 8, 3, dot_shade);
        split.render_rows(2..5, 8, 3, dot_shade);
        assert_eq!(whole.linear, split.linear);
        assert_eq!(whole.coverage, split.coverage);
    }

    #[test]
    fn bands_can_be_rendered_in_parallel_into_disjoint_slices() {
        let (width, height) = (4u32, 4u32);
        let mut whole = Frame::new(width, height);
        whole.render_rows(0..height, 4, 0, dot_shade);
        let mut banded = Frame::new(width, height);
        let row = width as usize;
        let (lo, hi) = banded.linear.split_at_mut(2 * row);
        let (clo, chi) = banded.coverage.split_at_mut(2 * row);
        std::thread::scope(|scope| {
            scope.spawn(move || render_rows_into(lo, clo, width, 0, 4, 0, dot_shade));
            scope.spawn(move || render_rows_into(hi, chi, width, 2, 4, 0, dot_shade));
        });
        assert_eq!(whole.linear, banded.linear);
        assert_eq!(whole.coverage, banded.coverage);
    }

    #[test]
    fn coverage_is_averaged_and_misses_are_zero() {
        let mut frame = Frame::new(2, 1);
        frame.render_rows(0..1, 4, 0, |x, _, _| {
            if x == 0 {
                Shade::hit([1.0, 2.0, 3.0])
            } else {
                Shade::miss()
            }
        });
        assert_eq!(frame.linear[0], [1.0, 2.0, 3.0]);
        assert_eq!(frame.coverage[0], 1.0);
        assert_eq!(frame.linear[1], [0.0; 3]);
        assert_eq!(frame.coverage[1], 0.0);
    }

    #[test]
    fn a_settled_pixel_stops_early_and_a_grainy_one_runs_to_the_limit() {
        let sampling = Sampling {
            least: 4,
            most: 32,
            noise: 0.02,
        };
        let mut taken = [0u32; 3];
        let mut frame = Frame::new(3, 1);
        render_rows_sampled_into(
            &mut frame.linear,
            &mut frame.coverage,
            3,
            0,
            sampling,
            0,
            |x, _, samples| {
                taken[x as usize] += 1;
                match x {
                    // Flat: nothing to settle.
                    0 => Shade::hit([0.5; 3]),
                    // Half the samples are lit, so the grain stays high.
                    1 => Shade::hit([if samples.at(0) < 0.5 { 1.0 } else { 0.0 }; 3]),
                    // An edge: flat radiance but unsettled coverage.
                    _ if samples.at(0) < 0.5 => Shade::hit([0.0; 3]),
                    _ => Shade::miss(),
                }
            },
        );
        assert_eq!(taken, [4, 32, 32]);
        assert_eq!(frame.linear[0], [0.5; 3]);
        assert!((frame.linear[1][0] - 0.5).abs() < 0.05);
        assert!((frame.coverage[2] - 0.5).abs() < 0.05);
    }

    #[test]
    fn grain_in_deep_shadow_is_judged_against_the_shadow_floor() {
        // The same relative grain, once in mid-tones and once near black.
        let count = |level: f32| {
            let mut taken = 0u32;
            let mut frame = Frame::new(1, 1);
            render_rows_sampled_into(
                &mut frame.linear,
                &mut frame.coverage,
                1,
                0,
                Sampling {
                    least: 4,
                    most: 64,
                    noise: 0.02,
                },
                0,
                |_, _, samples| {
                    taken += 1;
                    Shade::hit([level * (0.5 + samples.at(0)); 3])
                },
            );
            taken
        };
        assert!(count(0.0005) < count(0.5));
    }

    #[test]
    fn fixed_sampling_takes_every_sample() {
        let mut taken = 0u32;
        let mut frame = Frame::new(1, 1);
        frame.render_rows(0..1, 16, 0, |_, _, _| {
            taken += 1;
            Shade::hit([0.5; 3])
        });
        assert_eq!(taken, 16);
    }

    #[test]
    fn the_seed_changes_the_samples() {
        let mut a = Frame::new(1, 1);
        a.render_rows(0..1, 1, 0, dot_shade);
        let mut b = Frame::new(1, 1);
        b.render_rows(0..1, 1, 1, dot_shade);
        assert_ne!(a.linear[0], b.linear[0]);
    }
}
