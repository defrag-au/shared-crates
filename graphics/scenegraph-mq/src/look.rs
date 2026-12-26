//! How this backend finishes a frame beyond what the document says.
//!
//! Everything here is a backend knob (AGENTS.md invariant 9): it never reaches
//! `sg1`, [`DrawList::dump`](scenegraph::DrawList::dump) or `hit`, and the
//! census is the same whatever the look. [`Look::plain`] is exactly the
//! renderer before looks existed — CPU per-vertex Lambert, flat ambient, no
//! fog, no post — so parity with `scenegraph-wgpu` holds for it.
//! [`Look::rich`] is a preview that tries to read like a lit plate:
//!
//! - **Fragment lighting.** The same Lambert as the WGSL (first 4 `Dir`,
//!   first 4 `Point`, `(1 - d/range)²`) evaluated per pixel in GLSL ES 100,
//!   so a point lamp pools on a floor of two triangles.
//! - **Hemisphere ambient.** A sky colour from above and a ground colour from
//!   below, along the camera's up, in place of the flat 0.18.
//! - **Fog.** Linear in distance from the eye, towards one colour, and a
//!   low-lying [`Haze`] that thickens towards the floor.
//! - **Spot shadows.** [`Shadows`]: a shadow map per spot, drawn once per
//!   static geometry.
//! - **Finish.** [`Sheen`]: each surface's own roughness and metalness, and a
//!   made-up room for metals to mirror.
//! - **Wear.** [`Wear`]: grime, bare edges, variation and scuffs on what the
//!   ambient-occlusion bake has marked, by world position.
//! - **Sorted transparency.** A draw with any vertex alpha below 255 goes
//!   after every opaque draw, far to near, without writing depth.
//! - **Post.** Bloom (a soft-knee bright pass, blurred at half resolution),
//!   then exposure, the [`Tone`] curve, contrast, saturation and a vignette,
//!   all in one composite. Optional 4× MSAA on the scene target (not on
//!   WebGL1).

/// Where Lambert is evaluated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lighting {
    /// On the CPU, per vertex, baked into the vertex colour — `plan`.
    Vertex,
    /// In the fragment program, per pixel. Falls back to [`Lighting::Vertex`]
    /// when the program cannot be built (a Metal backend).
    Fragment,
}

/// Ambient light, linear, by surface normal against the camera's up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ambient {
    /// What a face pointing up receives.
    pub sky: [f32; 3],
    /// What a face pointing down receives.
    pub ground: [f32; 3],
}

impl Ambient {
    /// The flat 0.18 both backends use.
    pub const FLAT: Ambient = Ambient {
        sky: [0.18; 3],
        ground: [0.18; 3],
    };
}

/// Distance fog towards one colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fog {
    /// sRGB, 0..1 — usually the clear colour, so the far set dissolves into it.
    pub color: [f32; 3],
    /// Distance from the eye where fog starts, world units.
    pub near: f32,
    /// Distance where it reaches `max`.
    pub far: f32,
    /// The most fog any pixel takes, 0..1.
    pub max: f32,
}

/// Bloom: what glows past `threshold` bleeds into its surroundings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bloom {
    /// Brightness (max channel, sRGB 0..1) where bloom begins.
    pub threshold: f32,
    /// Width of the soft knee below the threshold.
    pub knee: f32,
    /// How much of the blurred glow is added back.
    pub intensity: f32,
    /// Blur radius, as a fraction of the frame's height.
    pub radius: f32,
    pub spread: BloomSpread,
}

/// Which way a [`Bloom`] spreads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BloomSpread {
    /// Across the frame only, twice as far. What every look drew before
    /// [`BloomSpread::Round`]: macroquad puts a queued draw's uniforms back
    /// when it flushes, which undid the turn set for the passes down.
    #[default]
    Across,
    /// Evenly, across and down.
    Round,
}

/// A planar mirror: the scene reflected in one plane, added onto the lit
/// surfaces lying in it — a polished floor. The reflection renders at half
/// resolution, which softens it the way a slightly rough floor would.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mirror {
    /// The plane: points `p` with `dot(p, normal) == offset`.
    pub normal: [f32; 3],
    pub offset: f32,
    /// How far from the plane a surface still counts as lying in it.
    pub band: f32,
    /// How much of the reflection is added, 0..1.
    pub strength: f32,
}

/// Blinn-Phong highlights on lit surfaces, in each light's colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Specular {
    pub strength: f32,
    /// The exponent: higher is a tighter, glossier highlight.
    pub shininess: f32,
}

/// Per-material finish: each lit surface's own [`scenegraph::Finish`] shapes
/// its highlight (a low roughness is a tight bright one, a high one wide and
/// faint; satin, 0.6, is [`Specular`]'s own), a metal's highlight takes the
/// metal's colour and its diffuse dims, and metals mirror a made-up room —
/// the lamps' mean colour overhead, the ambient ground underfoot, by where
/// the eye's ray bounces. No cubemap and no capture. Paint mirrors a little
/// of it at a glancing angle. Without this every surface is the one satin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sheen {
    /// How bright the mirrored room is; 0 leaves only the highlights.
    pub reflection: f32,
}

/// Procedural wear on baked, untextured, opaque lit surfaces: the ones
/// `scenegraph::ao::bake` gave a wear mask (`WorldMesh::wear`), so only a
/// static list, and never glass, a screen, a print or anything unlit. All of
/// it is a function of world position — no texture coordinates needed — so
/// it stays put as the camera moves. Each strength is 0..1; 0 is off.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wear {
    /// Dirt where the bake found the surface crowded (creases, contacts)
    /// and along the foot of what meets the floor: towards `grime_color`,
    /// matt, and no longer metallic.
    pub grime: f32,
    /// sRGB, 0..1.
    pub grime_color: [f32; 3],
    /// Paint knocked off convex edges down to bare metal, and bare metal
    /// rubbed bright there. Shows where the mesh is fine enough to carry
    /// the bake's edge mask (bevels, bolts, flanges, rims).
    pub edges: f32,
    /// Slow variation in tone and in sheen across big faces.
    pub variation: f32,
    /// Pale, dull streaks low on whatever stands on the floor.
    pub scuffs: f32,
    /// The floor's height along the camera's up, world units.
    pub floor: f32,
    /// How high above the floor scuffs reach; grime at the foot reaches a
    /// third of it.
    pub scuff_height: f32,
    /// The size of a patch of `variation`, world units.
    pub patch: f32,
}

/// Translucent lit surfaces read as glass: more opaque where seen edge-on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glass {
    /// The opacity a pane reaches at its silhouette.
    pub edge_alpha: f32,
    /// How quickly it gets there away from facing (higher hugs the edge).
    pub falloff: f32,
}

/// Translucent unlit bodies — a glowing liquid — read as volumes: brighter
/// where they face the eye than at their edges.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glow {
    /// Brightness multiplier at the silhouette.
    pub edge: f32,
    /// Brightness multiplier facing the eye.
    pub centre: f32,
    /// White light the body scatters on top of its own colour, linear, where
    /// it faces the eye: what bubbles and air do to a lit tank. 0 is none.
    /// It reaches as far as the body is opaque, so a wisp takes little.
    pub scatter: f32,
}

/// Shadow maps for the spot lamps: each of the first
/// [`scenegraph::MAX_SPOT_LIGHTS`] spots renders the static list's opaque,
/// lit surfaces once — per geometry fingerprint, which covers the lamps — into
/// one tile of an RGBA8 atlas (distance from the lamp packed into the
/// colour: WebGL1 cannot sample depth), and the fragment program filters
/// that tile with a 3×3 PCF. Translucent, unlit and label draws do not cast,
/// nor does a dynamic list. Only under [`Lighting::Fragment`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shadows {
    /// One spot's tile side, pixels; the atlas is two tiles square.
    pub size: u32,
    /// How far, in world units, a receiver is moved towards its lamp before
    /// it is compared: against acne on lit faces.
    pub bias: f32,
    /// How far a receiver is pushed along its normal, in shadow-map texels
    /// at its distance: against acne on faces the light grazes, without the
    /// depth bias that would lift a shadow off its caster.
    pub normal_bias: f32,
    /// The PCF taps' spacing, in texels: wider is a softer edge.
    pub softness: f32,
}

/// Filmic tone mapping (the ACES fit, [`aces`]) in the composite, after
/// bloom and exposure and before the rest of the grade, so bright pools
/// and bloom roll off instead of clipping. The scene target is RGBA8, so
/// under [`Lighting::Fragment`] the scene is written through a reversible
/// curve (`x / (1 + x)`, undone in the composite) to keep what is brighter
/// than white; darks keep their precision.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tone {
    /// Linear scale into the curve, on top of [`Grade::exposure`]: the fit
    /// maps mid-grey up and crushes the toe, and this is how a look keeps
    /// its brightness across the change.
    pub exposure: f32,
    pub curve: ToneCurve,
}

/// Which film a [`Tone`] develops on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToneCurve {
    /// The ACES fit ([`aces`]), channel by channel: contrasty, and a bright
    /// colour stays saturated until it clips.
    #[default]
    Aces,
    /// Blender's AgX with its Punchy look ([`agx_punchy`]): a bright colour
    /// pales towards white as film does. For a scene judged against a
    /// Blender render.
    AgxPunchy,
}

/// Low-lying haze: fog that thickens towards a floor, on top of [`Fog`].
/// Density falls off exponentially with height above `floor`, and a pixel
/// takes more of it the further the eye looks through it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Haze {
    /// sRGB, 0..1.
    pub color: [f32; 3],
    /// The floor's height along the camera's up, world units.
    pub floor: f32,
    /// Height over which the density falls to 1/e.
    pub height: f32,
    /// Haze per world unit of view distance, at the floor.
    pub density: f32,
    /// The most haze any pixel takes, 0..1.
    pub max: f32,
}

/// The ACES filmic fit (Narkowicz 2015) the composite tone maps with, for
/// one linear channel: 0 stays 0, it rises monotonically, and it saturates
/// at 1.
pub fn aces(x: f32) -> f32 {
    let x = x.max(0.0);
    ((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0.0, 1.0)
}

/// AgX with the Punchy look, for one linear colour, out as display sRGB:
/// Wrensch's fit of Sobotka's curve (a wide-gamut inset, a log2 exposure
/// range, a sigmoid, the look's power and saturation, then the outset).
/// `COMPOSITE_FRAGMENT` spells the same numbers.
pub fn agx_punchy(rgb: [f32; 3]) -> [f32; 3] {
    const MIN_EV: f32 = -12.473_93;
    const MAX_EV: f32 = 4.026_069;
    let [r, g, b] = rgb.map(|c| c.max(0.0));
    let inset = [
        0.842_479 * r + 0.078_433_6 * g + 0.079_223_7 * b,
        0.042_328_2 * r + 0.878_468_6 * g + 0.079_166_1 * b,
        0.042_375_7 * r + 0.078_433_6 * g + 0.879_143 * b,
    ];
    let curved = inset.map(|c| {
        let x = ((c.max(1e-10).log2() - MIN_EV) / (MAX_EV - MIN_EV)).clamp(0.0, 1.0);
        let x2 = x * x;
        let x4 = x2 * x2;
        let y = 15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x
            + 0.4298 * x2
            + 0.1191 * x
            - 0.002_32;
        // Punchy: deeper shadows, then more colour.
        y.max(0.0).powf(1.35)
    });
    let luma = 0.2126 * curved[0] + 0.7152 * curved[1] + 0.0722 * curved[2];
    let [r, g, b] = curved.map(|c| luma + (c - luma) * 1.4);
    [
        1.196_879 * r - 0.098_020_9 * g - 0.099_029_7 * b,
        -0.052_896_9 * r + 1.151_903_1 * g - 0.098_961_2 * b,
        -0.052_971_6 * r - 0.098_043_5 * g + 1.151_073_7 * b,
    ]
    .map(|c| c.clamp(0.0, 1.0))
}

/// The final grade, applied in the composite.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grade {
    /// Linear multiplier before the curve.
    pub exposure: f32,
    /// Around mid-grey, in sRGB; 1 leaves it.
    pub contrast: f32,
    /// 0 is grey, 1 leaves it.
    pub saturation: f32,
    /// How dark the corners go, 0..1.
    pub vignette: f32,
}

impl Grade {
    /// No change.
    pub const NEUTRAL: Grade = Grade {
        exposure: 1.0,
        contrast: 1.0,
        saturation: 1.0,
        vignette: 0.0,
    };
}

/// A frame's finish. See the module docs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub lighting: Lighting,
    /// Point lights the fragment program lights with, up to
    /// [`crate::LOOK_POINT_LIGHTS`]. Vertex lighting always takes the first 4.
    pub point_lights: usize,
    /// Only under [`Lighting::Fragment`], like the five below.
    pub specular: Option<Specular>,
    pub sheen: Option<Sheen>,
    pub wear: Option<Wear>,
    pub glass: Option<Glass>,
    pub glow: Option<Glow>,
    pub ambient: Ambient,
    pub fog: Option<Fog>,
    /// Only under [`Lighting::Fragment`].
    pub mirror: Option<Mirror>,
    /// Only under [`Lighting::Fragment`].
    pub shadows: Option<Shadows>,
    /// Only under [`Lighting::Fragment`].
    pub haze: Option<Haze>,
    pub bloom: Option<Bloom>,
    pub tone: Option<Tone>,
    pub grade: Grade,
    /// Draw translucent draws after opaque ones, far to near, without
    /// writing depth.
    pub sort_translucent: bool,
    /// 4× MSAA on the scene target the post chain renders into. Only used
    /// when there is a post chain; not available on WebGL1.
    pub msaa: bool,
}

impl Look {
    /// The renderer as it was: what `draw_list_to` draws.
    pub const fn plain() -> Self {
        Look {
            lighting: Lighting::Vertex,
            point_lights: 4,
            specular: None,
            sheen: None,
            wear: None,
            glass: None,
            glow: None,
            ambient: Ambient::FLAT,
            fog: None,
            mirror: None,
            shadows: None,
            haze: None,
            bloom: None,
            tone: None,
            grade: Grade::NEUTRAL,
            sort_translucent: false,
            msaa: false,
        }
    }

    /// Every feature on, at values that flatter a dark, lamp-lit interior —
    /// except the mirror, which needs the scene's floor: set
    /// [`Look::mirror`] for one. The haze lies on a floor at height 0 in
    /// the fog's colour; move [`Haze::floor`] to the scene's. `fog` is the
    /// frame's clear colour; `depth` the distance across the set, which
    /// places the fog.
    pub fn rich(fog: [f32; 3], depth: f32) -> Self {
        Look {
            lighting: Lighting::Fragment,
            point_lights: crate::LOOK_POINT_LIGHTS,
            specular: Some(Specular {
                strength: 0.35,
                shininess: 48.0,
            }),
            sheen: Some(Sheen { reflection: 1.0 }),
            // A used working room, not a ruin. The wear lies on a floor at
            // height 0, like the haze: move [`Wear::floor`] to the scene's.
            wear: Some(Wear {
                grime: 0.7,
                grime_color: [0.20, 0.16, 0.12],
                edges: 0.7,
                variation: 0.35,
                scuffs: 0.5,
                floor: 0.0,
                scuff_height: 0.6,
                patch: 1.3,
            }),
            glass: Some(Glass {
                edge_alpha: 0.75,
                falloff: 2.5,
            }),
            glow: Some(Glow {
                edge: 0.40,
                centre: 1.30,
                scatter: 0.0,
            }),
            ambient: Ambient {
                sky: [0.07, 0.08, 0.10],
                ground: [0.02, 0.02, 0.025],
            },
            fog: Some(Fog {
                color: fog,
                near: depth * 0.35,
                far: depth * 1.6,
                max: 0.75,
            }),
            mirror: None,
            shadows: Some(Shadows {
                size: 1024,
                bias: 0.02,
                normal_bias: 1.5,
                softness: 1.0,
            }),
            haze: Some(Haze {
                color: fog,
                floor: 0.0,
                height: 0.6,
                density: 0.35,
                max: 0.4,
            }),
            bloom: Some(Bloom {
                threshold: 0.5,
                knee: 0.25,
                intensity: 1.1,
                radius: 0.014,
                spread: BloomSpread::Across,
            }),
            tone: Some(Tone {
                exposure: 1.05,
                curve: ToneCurve::Aces,
            }),
            grade: Grade {
                exposure: 1.1,
                contrast: 1.0,
                saturation: 1.1,
                vignette: 0.45,
            },
            sort_translucent: true,
            msaa: true,
        }
    }

    /// Whether this look renders through the post chain.
    pub fn has_post(&self) -> bool {
        self.bloom.is_some() || self.tone.is_some() || self.grade != Grade::NEUTRAL
    }
}

impl Default for Look {
    fn default() -> Self {
        Self::plain()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_is_the_renderer_before_looks() {
        let plain = Look::plain();
        assert_eq!(plain.lighting, Lighting::Vertex);
        assert_eq!(plain.ambient, Ambient::FLAT);
        assert!(plain.fog.is_none());
        assert!(!plain.has_post());
        assert!(!plain.sort_translucent);
    }

    #[test]
    fn rich_turns_everything_on() {
        let rich = Look::rich([0.0; 3], 10.0);
        assert_eq!(rich.lighting, Lighting::Fragment);
        assert!(rich.fog.is_some() && rich.has_post() && rich.sort_translucent);
        let fog = rich.fog.unwrap();
        assert!(fog.near < fog.far);
        assert!(rich.shadows.is_some() && rich.tone.is_some() && rich.haze.is_some());
    }

    #[test]
    fn plain_has_no_shadows_tone_or_haze() {
        let plain = Look::plain();
        assert!(plain.shadows.is_none() && plain.tone.is_none() && plain.haze.is_none());
    }

    /// Finish and wear are the rich look's; the plain one has neither.
    #[test]
    fn only_rich_has_sheen_and_wear() {
        let plain = Look::plain();
        assert!(plain.sheen.is_none() && plain.wear.is_none());
        let rich = Look::rich([0.0; 3], 10.0);
        assert!(rich.sheen.is_some());
        let wear = rich.wear.unwrap();
        for strength in [wear.grime, wear.edges, wear.variation, wear.scuffs] {
            assert!(strength > 0.0 && strength <= 1.0, "{strength}");
        }
        assert!(wear.scuff_height > 0.0 && wear.patch > 0.0);
    }

    /// The tone curve's fixed points and shape: black stays black, it never
    /// falls as light rises, it saturates at white rather than clipping
    /// early, and what was white before (1.0) still reads bright.
    #[test]
    fn the_tone_curve_rolls_off_monotonically() {
        assert_eq!(aces(0.0), 0.0);
        assert_eq!(aces(-1.0), 0.0);
        let mut last = 0.0;
        for i in 1..=4000 {
            let x = i as f32 * 0.005;
            let y = aces(x);
            assert!(y >= last, "falls at {x}: {y} < {last}");
            assert!(y <= 1.0);
            last = y;
        }
        assert!(aces(1.0) > 0.75 && aces(1.0) < 0.85, "{}", aces(1.0));
        // Above white it still separates — a pool at 2 is brighter than one
        // at 1, where a clip would make them equal.
        assert!(aces(2.0) - aces(1.0) > 0.05);
        assert!(aces(1000.0) > 0.999);
    }

    /// AgX keeps greys grey, never falls as light rises, and pales a bright
    /// saturated colour where ACES leaves it pure.
    #[test]
    fn agx_is_neutral_monotonic_and_pales_bright_colour() {
        let mut last = 0.0;
        for i in 0..=400 {
            let [r, g, b] = agx_punchy([i as f32 * 0.04; 3]);
            assert!((r - g).abs() < 0.01 && (g - b).abs() < 0.01, "{r} {g} {b}");
            assert!(g >= last - 1e-4, "falls at {i}: {g} < {last}");
            last = g;
        }
        assert!(agx_punchy([0.0; 3])[1] < 0.01 && last > 0.9, "{last}");
        let [r, g, _] = agx_punchy([8.0, 0.0, 0.0]);
        assert!(r > g && g > 0.1, "{r} {g}");
        assert_eq!(aces(0.0), 0.0);
    }

    /// The default film is the one every look had before there were two.
    #[test]
    fn rich_still_develops_on_aces() {
        let tone = Look::rich([0.0; 3], 10.0).tone.unwrap();
        assert_eq!(tone.curve, ToneCurve::Aces);
    }
}
