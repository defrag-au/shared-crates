//! How much of the light arriving at a rough surface its gloss reflects.
//!
//! A smooth surface reflects by Fresnel alone. A rough one does not: its
//! facets shadow each other, so part of a reflection never leaves, and what
//! bounces between facets is tinted again each time. The figures here are
//! Blender's (Cycles' Principled shader, multiscatter GGX), read off a floor
//! under a sky of even radiance, where what a camera sees is the reflectance
//! itself. `unify-space/crates/base-gen/scripts/gloss_probe.py` takes the
//! readings; the test below holds this model to them.
//!
//! Two tables over roughness and view angle carry it:
//!
//! - [`Gloss::KEPT`]: the share of one reflection that leaves the surface.
//! - [`Gloss::EDGE`]: how far the reflectance has risen from its face-on
//!   figure toward 1, the edge-on brightening every surface has.
//!
//! With `f = f0 + (1 - f0) * edge`, the reflectance is
//! `f * kept / (1 - f * (1 - kept))`: the first reflection, then the lost
//! share reflected again and again. A surface with `f0 = 1` reflects
//! everything at any roughness, as Blender's does.

use crate::math::{add, dot, saturate, unit, PI, V3};

/// The measured reflectance model. See the module's notes.
pub struct Gloss;

impl Gloss {
    /// How many roughnesses and view angles the tables hold.
    pub const STEPS: usize = 7;

    /// The roughnesses read, a row of each table apiece.
    pub const ROUGHNESS: [f32; Self::STEPS] = [0.08, 0.3, 0.45, 0.6, 0.75, 0.9, 0.95];

    /// The cosine between view and normal for each column: 90, 60, 40, 25,
    /// 15, 8 and 4 degrees above the surface.
    pub const COSINE: [f32; Self::STEPS] = [
        1.0, 0.866_03, 0.642_79, 0.422_62, 0.258_82, 0.139_17, 0.069_76,
    ];

    /// The share of one reflection that leaves the surface.
    pub const KEPT: [[f32; Self::STEPS]; Self::STEPS] = [
        [1.0000, 0.9915, 0.9730, 0.9515, 0.9995, 1.0000, 1.0000],
        [0.9930, 0.9840, 0.9565, 0.9265, 0.9170, 0.9130, 0.9305],
        [0.9455, 0.9340, 0.8960, 0.8520, 0.8330, 0.8545, 0.9030],
        [0.8270, 0.8140, 0.7805, 0.7645, 0.7830, 0.8290, 0.8815],
        [0.6415, 0.6380, 0.6435, 0.6685, 0.7140, 0.7770, 0.8405],
        [0.4530, 0.4675, 0.4995, 0.5495, 0.6155, 0.6980, 0.7860],
        [0.3945, 0.4190, 0.4540, 0.5070, 0.5775, 0.6695, 0.7630],
    ];

    /// How far the reflectance has risen from `f0` toward 1.
    pub const EDGE: [[f32; Self::STEPS]; Self::STEPS] = [
        [0.0000, 0.0020, 0.0200, 0.0895, 0.2220, 0.4425, 0.6565],
        [0.0000, 0.0025, 0.0215, 0.0845, 0.1870, 0.2915, 0.3500],
        [0.0005, 0.0035, 0.0210, 0.0660, 0.1240, 0.1755, 0.2045],
        [0.0010, 0.0040, 0.0175, 0.0445, 0.0755, 0.1040, 0.1220],
        [0.0010, 0.0040, 0.0130, 0.0295, 0.0485, 0.0670, 0.0795],
        [0.0000, 0.0025, 0.0095, 0.0215, 0.0350, 0.0485, 0.0570],
        [0.0000, 0.0015, 0.0085, 0.0200, 0.0325, 0.0445, 0.0525],
    ];

    /// The gloss reflectance of a surface `f0` bright face-on and `roughness`
    /// rough, seen at `cosine` to its normal. Outside what was read (rougher
    /// than 0.95, smoother than 0.08, under 4 degrees) it holds the nearest
    /// reading.
    pub fn reflectance(f0: V3, roughness: f32, cosine: f32) -> V3 {
        let kept = Self::read(&Self::KEPT, roughness, cosine);
        let edge = Self::read(&Self::EDGE, roughness, cosine);
        f0.map(|face_on| {
            let f = face_on + (1.0 - face_on) * edge;
            f * kept / (1.0 - f * (1.0 - kept))
        })
    }

    /// The radiance a gloss sends toward the eye for each unit of irradiance
    /// one beam lays on the surface: where [`Gloss::reflectance`] is what the
    /// gloss returns of light from all round, this is which way it throws
    /// light from one direction. It is the microfacet formula itself (GGX
    /// facets, Smith shadowing, Fresnel at the facet), which Blender's
    /// readings under one sun (`gloss_probe.py -- <dir> lit`) sit 1 to 7%
    /// above, the excess being light that bounced between facets.
    pub fn thrown(f0: V3, roughness: f32, normal: V3, toward_eye: V3, toward_light: V3) -> V3 {
        let eye = dot(normal, toward_eye);
        let light = dot(normal, toward_light);
        if eye <= Self::SKIM || light <= Self::SKIM {
            return [0.0; 3];
        }
        let half = unit(add(toward_eye, toward_light));
        let facet = dot(normal, half);
        let width = roughness.max(Self::ROUGHNESS[0]);
        let spread = width * width * width * width;
        let lobe = facet * facet * (spread - 1.0) + 1.0;
        let facets = spread / (PI * lobe * lobe);
        let hidden = |cosine: f32| {
            let tangent = (1.0 - cosine * cosine) / (cosine * cosine);
            0.5 * (libm::sqrtf(1.0 + spread * tangent) - 1.0)
        };
        let seen = 1.0 / (1.0 + hidden(eye) + hidden(light));
        let meets = saturate(dot(toward_eye, half));
        let shape = facets * seen / (4.0 * eye * light);
        f0.map(|face_on| Self::facet(face_on, meets) * shape)
    }

    /// What one facet `face_on` bright reflects of light meeting it at
    /// `cosine`: Fresnel's own formula for unpolarised light, the index of
    /// refraction being the one that gives `face_on`. Schlick's short form
    /// runs up to a fifth under it between 50 and 75 degrees, which is where
    /// most of a rough surface's facets meet the sun.
    fn facet(face_on: f32, cosine: f32) -> f32 {
        let root = libm::sqrtf(face_on.clamp(0.0, Self::MIRROR));
        let index = (1.0 + root) / (1.0 - root);
        let g = libm::sqrtf(index * index - 1.0 + cosine * cosine);
        let across = (g - cosine) / (g + cosine);
        let along = (cosine * (g + cosine) - 1.0) / (cosine * (g - cosine) + 1.0);
        0.5 * across * across * (1.0 + along * along)
    }

    /// The face-on reflectance past which a facet is taken as a mirror.
    const MIRROR: f32 = 0.999;

    /// The cosine under which a beam or a view is taken as edge-on.
    const SKIM: f32 = 1.0e-3;

    /// `table` at `roughness` and `cosine`, between its four nearest readings.
    fn read(table: &[[f32; Self::STEPS]; Self::STEPS], roughness: f32, cosine: f32) -> f32 {
        let (row, down) = Self::place(&Self::ROUGHNESS, roughness, true);
        let (column, along) = Self::place(&Self::COSINE, cosine, false);
        let near = table[row][column] + (table[row][column + 1] - table[row][column]) * along;
        let far =
            table[row + 1][column] + (table[row + 1][column + 1] - table[row + 1][column]) * along;
        near + (far - near) * down
    }

    /// The tables as WGSL constants, for a shader that evaluates this model
    /// itself (`render-gpu`'s `transport.wgsl`). Written out from the tables
    /// above so the two cannot drift apart.
    pub fn wgsl() -> String {
        let steps = Self::STEPS;
        let cells = steps * steps;
        let row = |marks: &[f32]| {
            marks
                .iter()
                .map(|mark| format!("{mark:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let roughness = row(&Self::ROUGHNESS);
        let cosine = row(&Self::COSINE);
        let kept = row(Self::KEPT.as_flattened());
        let edge = row(Self::EDGE.as_flattened());
        format!(
            "const GLOSS_STEPS: u32 = {steps}u;\n\
             const GLOSS_ROUGHNESS: array<f32, {steps}> = array<f32, {steps}>({roughness});\n\
             const GLOSS_COSINE: array<f32, {steps}> = array<f32, {steps}>({cosine});\n\
             const GLOSS_KEPT: array<f32, {cells}> = array<f32, {cells}>({kept});\n\
             const GLOSS_EDGE: array<f32, {cells}> = array<f32, {cells}>({edge});\n"
        )
    }

    /// The step of `marks` holding `value` and how far through it, `marks`
    /// either `rising` or falling.
    fn place(marks: &[f32; Self::STEPS], value: f32, rising: bool) -> (usize, f32) {
        let mut step = 0;
        while step + 2 < Self::STEPS && ((marks[step + 1] < value) == rising) {
            step += 1;
        }
        let through = (value - marks[step]) / (marks[step + 1] - marks[step]);
        (step, through.clamp(0.0, 1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A non-metal over a black base (`f0` 0.04): rows are [`Gloss::ROUGHNESS`],
    /// columns [`Gloss::COSINE`]. From `gloss_probe.py`, Blender 5.2.3.
    const NON_METAL: [[f32; 7]; 7] = [
        [
            0.04000, 0.04153, 0.05770, 0.12056, 0.25280, 0.46183, 0.66514,
        ],
        [
            0.03975, 0.04173, 0.05815, 0.11324, 0.20500, 0.30041, 0.35921,
        ],
        [
            0.03835, 0.04062, 0.05425, 0.08944, 0.13613, 0.18367, 0.21836,
        ],
        [
            0.03409, 0.03601, 0.04485, 0.06447, 0.09030, 0.11883, 0.14119,
        ],
        [
            0.02666, 0.02838, 0.03440, 0.04674, 0.06341, 0.08302, 0.09958,
        ],
        [
            0.01847, 0.02026, 0.02517, 0.03427, 0.04664, 0.06202, 0.07601,
        ],
        [
            0.01602, 0.01781, 0.02247, 0.03090, 0.04239, 0.05693, 0.07045,
        ],
    ];

    /// A metal whose base colour is 0.5, the same rows and columns.
    const HALF_METAL: [[f32; 7]; 7] = [
        [
            0.49999, 0.50001, 0.50292, 0.53212, 0.61165, 0.73506, 0.84381,
        ],
        [
            0.49779, 0.49749, 0.49989, 0.52303, 0.57255, 0.62474, 0.65898,
        ],
        [
            0.48663, 0.48471, 0.48308, 0.49270, 0.51661, 0.54925, 0.57757,
        ],
        [
            0.45356, 0.45031, 0.44766, 0.45578, 0.47658, 0.50510, 0.52957,
        ],
        [
            0.39169, 0.39230, 0.39822, 0.41491, 0.43997, 0.47043, 0.49675,
        ],
        [
            0.31320, 0.32037, 0.33735, 0.36448, 0.39740, 0.43528, 0.46841,
        ],
        [
            0.28659, 0.29543, 0.31532, 0.34564, 0.38161, 0.42281, 0.45902,
        ],
    ];

    #[test]
    fn the_gloss_is_what_blender_reflects_at_every_reading() {
        for (row, &roughness) in Gloss::ROUGHNESS.iter().enumerate() {
            for (column, &cosine) in Gloss::COSINE.iter().enumerate() {
                let ours = Gloss::reflectance([0.04, 0.5, 1.0], roughness, cosine);
                let read = [NON_METAL[row][column], HALF_METAL[row][column], 1.0];
                for k in 0..3 {
                    let off = (ours[k] / read[k] - 1.0).abs();
                    assert!(
                        off < 0.03,
                        "roughness {roughness} cosine {cosine}: {ours:?} for {read:?}"
                    );
                }
            }
        }
    }

    /// The view's elevation above the floor for each of a [`LIT`] row's five
    /// readings, in degrees.
    const LIT_ELEVATIONS: [f32; 5] = [60.0, 40.0, 25.0, 15.0, 8.0];

    /// A non-metal over a black base under one sun of irradiance 1 and a black
    /// sky: roughness, the sun's elevation, the camera's bearing from the
    /// sun's (0 has the sun behind the camera, 180 looks into it), then the
    /// radiance read at each of [`LIT_ELEVATIONS`]. From `gloss_probe.py lit`.
    const LIT: [(f32, f32, f32, [f32; 5]); 18] = [
        (
            0.95,
            60.0,
            0.0,
            [0.003826, 0.004125, 0.004618, 0.005163, 0.005706],
        ),
        (
            0.95,
            60.0,
            90.0,
            [0.004040, 0.004507, 0.005235, 0.006067, 0.006927],
        ),
        (
            0.95,
            60.0,
            180.0,
            [0.004437, 0.005567, 0.007460, 0.009843, 0.012516],
        ),
        (
            0.95,
            36.0,
            0.0,
            [0.002918, 0.003211, 0.003725, 0.004318, 0.004937],
        ),
        (
            0.95,
            36.0,
            90.0,
            [0.003216, 0.003668, 0.004387, 0.005232, 0.006136],
        ),
        (
            0.95,
            36.0,
            180.0,
            [0.004103, 0.006460, 0.011000, 0.017428, 0.025380],
        ),
        (
            0.95,
            15.0,
            0.0,
            [0.001606, 0.001852, 0.002339, 0.002999, 0.003837],
        ),
        (
            0.95,
            15.0,
            90.0,
            [0.001887, 0.002237, 0.002856, 0.003698, 0.004776],
        ),
        (
            0.95,
            15.0,
            180.0,
            [0.003062, 0.006484, 0.014380, 0.027898, 0.048353],
        ),
        (
            0.6,
            60.0,
            0.0,
            [0.003935, 0.002593, 0.002409, 0.002651, 0.003065],
        ),
        (
            0.6,
            60.0,
            90.0,
            [0.007413, 0.004827, 0.004204, 0.004451, 0.005054],
        ),
        (
            0.6,
            60.0,
            180.0,
            [0.029310, 0.029198, 0.026872, 0.028664, 0.032916],
        ),
        (
            0.6,
            36.0,
            0.0,
            [0.001682, 0.001322, 0.001391, 0.001653, 0.002018],
        ),
        (
            0.6,
            36.0,
            90.0,
            [0.003082, 0.002326, 0.002239, 0.002524, 0.002995],
        ),
        (
            0.6,
            36.0,
            180.0,
            [0.019156, 0.053719, 0.095919, 0.134895, 0.176019],
        ),
        (
            0.6,
            15.0,
            0.0,
            [0.000792, 0.000715, 0.000840, 0.001092, 0.001456],
        ),
        (
            0.6,
            15.0,
            90.0,
            [0.001330, 0.001119, 0.001195, 0.001472, 0.001912],
        ),
        (
            0.6,
            15.0,
            180.0,
            [0.008562, 0.042007, 0.156144, 0.364270, 0.651710],
        ),
    ];

    #[test]
    fn one_sun_is_thrown_the_way_blender_throws_it() {
        let normal = [0.0, 0.0, 1.0];
        for (roughness, sun, turn, read) in LIT {
            let (s, t) = (sun.to_radians(), turn.to_radians());
            let (sun_rise, sun_run) = (libm::sinf(s), libm::cosf(s));
            let light = [0.0, sun_run, sun_rise];
            for (elevation, read) in LIT_ELEVATIONS.into_iter().zip(read) {
                let e = elevation.to_radians();
                let (rise, run) = (libm::sinf(e), libm::cosf(e));
                let eye = [run * libm::sinf(t), run * libm::cosf(t), rise];
                // The sun's irradiance is 1 across its beam, so `sin(sun)` on
                // the floor.
                let ours = Gloss::thrown([0.04; 3], roughness, normal, eye, light)[0] * sun_rise;
                // Never over what Blender reads, and under it by no more than
                // the light it bounces between facets: 1 to 7%, by the view
                // alone.
                let against = ours / read;
                assert!(
                    (0.93..1.0).contains(&against),
                    "roughness {roughness} sun {sun} turn {turn} view {elevation}: {against}"
                );
                // An even spread, which this replaces, is nowhere near.
                let even = Gloss::reflectance([0.04; 3], roughness, rise)[0] * sun_rise / PI;
                if turn == 180.0 && elevation <= 15.0 && sun <= 36.0 {
                    assert!(even / read < 0.5, "{even} for {read}");
                }
            }
        }
    }

    #[test]
    fn the_gloss_holds_its_nearest_reading_outside_what_was_read() {
        let rough = Gloss::reflectance([0.04; 3], 1.0, 1.0);
        assert!((rough[0] - Gloss::reflectance([0.04; 3], 0.95, 1.0)[0]).abs() < 1e-6);
        let skim = Gloss::reflectance([0.04; 3], 0.3, 0.0);
        assert!((skim[0] - Gloss::reflectance([0.04; 3], 0.3, Gloss::COSINE[6])[0]).abs() < 1e-6);
        // Between two readings it lies between them.
        let between = Gloss::reflectance([0.04; 3], 0.675, 1.0)[0];
        assert!(
            between < NON_METAL[3][0] && between > NON_METAL[4][0],
            "{between}"
        );
    }
}
