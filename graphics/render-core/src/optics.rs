//! The surface model and the bounded path walk.
//!
//! Transport is deliberately not a general path tracer: one transmitted chain
//! and at most [`Budget::reflections`] reflected splits, each surface shaded
//! from the host's `direct` and `environment` callbacks. A ray starts in
//! [`Medium::AIR`] and the host's material callback decides opaque vs
//! dielectric at every hit.

use crate::gloss::Gloss;
use crate::math::{
    add, cross, dot, grazing, mul, reflect, saturate, scale, smoothstep, sub, unit, PI, TAU, V3,
};
use crate::mesh::{Hit, Mesh, Ray, ShadePoint};

/// How far off a surface a secondary ray starts, in scene units.
pub const SURFACE_EPS: f32 = 2.0e-4;

/// The roughness at which a reflection lobe starts being read from the
/// surface's irradiance instead of being looked along, and the roughness by
/// which every sample is. At 0.6 the GGX lobe's half-width is about 30°; by
/// 0.85 it is past 60° and what it gathers is the hemisphere.
const DULL_FROM: f32 = 0.6;
const DULL_BY: f32 = 0.85;

/// A uniform medium: its index of refraction and absorption per scene unit
/// (Beer–Lambert, per RGB channel).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Medium {
    pub ior: f32,
    pub absorption: V3,
}

impl Medium {
    pub const AIR: Self = Self {
        ior: 1.0,
        absorption: [0.0; 3],
    };

    pub const fn glass(ior: f32) -> Self {
        Self {
            ior,
            absorption: [0.0; 3],
        }
    }

    /// The share of light left after `distance` in this medium.
    #[inline]
    pub fn transmit(&self, distance: f32) -> V3 {
        if self.absorption[0] == 0.0 && self.absorption[1] == 0.0 && self.absorption[2] == 0.0 {
            [1.0; 3]
        } else {
            [
                libm::expf(-self.absorption[0] * distance),
                libm::expf(-self.absorption[1] * distance),
                libm::expf(-self.absorption[2] * distance),
            ]
        }
    }
}

/// A dielectric boundary: the medium inside the solid and the medium outside.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Boundary {
    pub inside: Medium,
    pub outside: Medium,
}

/// A thin clear pane: a sheet with no thickness that light crosses without
/// bending. A share `gloss` of what meets it is mirrored, in a lobe
/// `roughness` wide, and the rest goes straight on. Each path takes one or
/// the other, so the pane costs a path nothing to cross.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pane {
    pub gloss: f32,
    pub roughness: f32,
}

impl Pane {
    /// How far the pick moves from one pane crossed to the next, so a path
    /// through several does not take the same side of each: the golden
    /// ratio's fraction.
    const STEP: f32 = 0.618_034;
    /// What spreads the scatter's third point before it picks, so the pick
    /// is not the one that says whether a rough surface looks.
    const SPREAD: f32 = 97.0;

    /// Whether the path of `scatter` is mirrored by the `crossing`th pane it
    /// meets, counted from 0.
    #[inline]
    pub fn mirrors(&self, scatter: Scatter, crossing: u32) -> bool {
        let at = scatter.0[2] * Self::SPREAD + crossing as f32 * Self::STEP;
        at - libm::floorf(at) < self.gloss
    }

    /// The share of light that crosses.
    #[inline]
    pub fn clear(&self) -> f32 {
        1.0 - self.gloss
    }
}

/// The opaque surface model: diffuse albedo, normal-incidence specular
/// reflectance, roughness (also the width of the environment reflection), an
/// optional thin clear layer, an optional shading-normal override from the
/// host (bump/bevel) and additive emission.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Opaque {
    pub albedo: V3,
    pub f0: V3,
    pub roughness: f32,
    pub coat: f32,
    pub normal: Option<V3>,
    pub emission: V3,
}

impl Opaque {
    /// Painted or matt: 4% Fresnel, no coat, no emission.
    pub fn paint(albedo: V3, roughness: f32) -> Self {
        Self {
            albedo,
            f0: [0.04; 3],
            roughness,
            coat: 0.0,
            normal: None,
            emission: [0.0; 3],
        }
    }

    /// Bare metal: no diffuse, specular tinted by `f0`.
    pub fn metal(f0: V3, roughness: f32) -> Self {
        Self {
            albedo: [0.0; 3],
            f0,
            roughness,
            coat: 0.0,
            normal: None,
            emission: [0.0; 3],
        }
    }

    pub fn with_coat(mut self, coat: f32) -> Self {
        self.coat = coat;
        self
    }

    pub fn with_normal(mut self, normal: V3) -> Self {
        self.normal = Some(normal);
        self
    }

    pub fn with_emission(mut self, emission: V3) -> Self {
        self.emission = emission;
        self
    }
}

/// What a host's material callback returns at a hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Surface {
    Opaque(Opaque),
    Boundary(Boundary),
    Pane(Pane),
}

impl Surface {
    pub fn pane(gloss: f32, roughness: f32) -> Self {
        Self::Pane(Pane { gloss, roughness })
    }

    pub fn paint(albedo: V3, roughness: f32) -> Self {
        Self::Opaque(Opaque::paint(albedo, roughness))
    }

    pub fn metal(f0: V3, roughness: f32) -> Self {
        Self::Opaque(Opaque::metal(f0, roughness))
    }

    pub fn boundary(inside: Medium) -> Self {
        Self::Boundary(Boundary {
            inside,
            outside: Medium::AIR,
        })
    }

    pub fn with_coat(self, coat: f32) -> Self {
        match self {
            Self::Opaque(opaque) => Self::Opaque(opaque.with_coat(coat)),
            other => other,
        }
    }

    pub fn with_normal(self, normal: V3) -> Self {
        match self {
            Self::Opaque(opaque) => Self::Opaque(opaque.with_normal(normal)),
            other => other,
        }
    }

    pub fn with_emission(self, emission: V3) -> Self {
        match self {
            Self::Opaque(opaque) => Self::Opaque(opaque.with_emission(emission)),
            other => other,
        }
    }

    pub fn with_roughness(self, roughness: f32) -> Self {
        match self {
            Self::Opaque(mut opaque) => {
                opaque.roughness = roughness;
                Self::Opaque(opaque)
            }
            other => other,
        }
    }
}

/// How far a path may run: `events` counts hits along every branch and
/// `reflections` how many reflected branches may be opened (0..=2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub events: u8,
    pub reflections: u8,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            events: 12,
            reflections: 1,
        }
    }
}

impl Budget {
    pub fn new(events: u8, reflections: u8) -> Self {
        assert!(
            (1..=64).contains(&events),
            "budget.events must be between 1 and 64"
        );
        assert!(
            reflections <= 2,
            "budget.reflections must be between 0 and 2"
        );
        Self {
            events,
            reflections,
        }
    }
}

/// The light arriving at a surface point, as a host's `direct` gives it.
///
/// `irradiance` is all of it. `beam` is the part of that which comes from one
/// direction, `toward` (a sun, say, already shadowed and already scaled by its
/// cosine), which a rough gloss throws by direction where it spreads the rest
/// evenly. A host with no such light gives a bare irradiance: a `V3` converts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Arriving {
    pub irradiance: V3,
    pub beam: V3,
    pub toward: V3,
}

impl From<V3> for Arriving {
    fn from(irradiance: V3) -> Self {
        Self {
            irradiance,
            beam: [0.0; 3],
            toward: [0.0, 0.0, 1.0],
        }
    }
}

/// Trace `ray` and transport its radiance.
///
/// `material` decides the surface at each hit; `environment` returns radiance
/// along a ray (with a blur width, 0 for sharp); `direct` returns *irradiance*
/// at a point for a shading normal — the diffuse term divides by pi — bare or
/// as an [`Arriving`] that names the one beam in it. The result is linear
/// radiance.
pub fn transport<M, E, D, L>(
    mesh: &Mesh,
    ray: Ray,
    material: &M,
    environment: &E,
    direct: &D,
    budget: Budget,
) -> V3
where
    M: Fn(&ShadePoint) -> Surface,
    E: Fn(Ray, f32) -> V3,
    D: Fn(&ShadePoint, V3) -> L,
    L: Into<Arriving>,
{
    let hit = mesh.trace(ray);
    transport_from_hit(mesh, ray, hit, material, environment, direct, budget)
}

/// As [`transport`], with the primary hit already traced (the host needs it
/// anyway to know whether the camera ray covered the pixel).
pub fn transport_from_hit<M, E, D, L>(
    mesh: &Mesh,
    ray: Ray,
    hit: Option<Hit>,
    material: &M,
    environment: &E,
    direct: &D,
    budget: Budget,
) -> V3
where
    M: Fn(&ShadePoint) -> Surface,
    E: Fn(Ray, f32) -> V3,
    D: Fn(&ShadePoint, V3) -> L,
    L: Into<Arriving>,
{
    transport_scattered(
        mesh,
        ray,
        hit,
        material,
        environment,
        direct,
        budget,
        Scatter::MIRROR,
    )
}

/// Where in a rough surface's reflection lobe this sample looks: three points
/// in `[0, 1)` from the host's [`crate::Samples`]. The first two place the
/// facet. The third decides, on a surface rough enough for its lobe to take
/// in the hemisphere, whether this sample looks along the lobe at all or reads
/// it from the surface's irradiance. Averaged over a pixel's samples, a rough
/// surface then shows a blurred picture of what stands in front of it.
/// [`Scatter::MIRROR`] is the lobe's centre and always looks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scatter(pub [f32; 3]);

impl Scatter {
    pub const MIRROR: Self = Self([0.0, 0.0, 1.0]);
}

/// As [`transport_from_hit`], with each opaque surface's reflection looking
/// along a direction drawn from its roughness lobe by `scatter`. Only what
/// the reflection *meets* is scattered; where it meets nothing, the host's
/// `environment` is still asked about the mirror direction with the blur
/// width, so a host's analytic lights stay free of sampling noise.
#[allow(clippy::too_many_arguments)]
pub fn transport_scattered<M, E, D, L>(
    mesh: &Mesh,
    ray: Ray,
    hit: Option<Hit>,
    material: &M,
    environment: &E,
    direct: &D,
    budget: Budget,
    scatter: Scatter,
) -> V3
where
    M: Fn(&ShadePoint) -> Surface,
    E: Fn(Ray, f32) -> V3,
    D: Fn(&ShadePoint, V3) -> L,
    L: Into<Arriving>,
{
    assert!(
        (1..=64).contains(&budget.events),
        "budget.events must be between 1 and 64"
    );
    assert!(
        budget.reflections <= 2,
        "budget.reflections must be between 0 and 2"
    );
    let walker = Walker {
        mesh,
        material,
        environment,
        direct,
        scatter,
    };
    walker.walk(
        ray,
        hit,
        i32::from(budget.events),
        budget.reflections,
        [1.0; 3],
        Medium::AIR,
    )
}

struct Split {
    transmitted: V3,
    reflection: f32,
}

/// Unpolarised dielectric interface; `n` faces the incoming ray.
fn dielectric(direction: V3, normal: V3, from: f32, to: f32) -> Split {
    if from == to {
        return Split {
            transmitted: direction,
            reflection: 0.0,
        };
    }
    let ci = saturate(-dot(direction, normal));
    let eta = from / to;
    let k = 1.0 - eta * eta * (1.0 - ci * ci);
    if k <= 0.0 {
        return Split {
            transmitted: [0.0; 3],
            reflection: 1.0,
        };
    }
    let ct = libm::sqrtf(k);
    let rs = (from * ci - to * ct) / (from * ci + to * ct);
    let rp = (from * ct - to * ci) / (from * ct + to * ci);
    let reflection = saturate(0.5 * (rs * rs + rp * rp));
    let transmitted = unit(add(scale(direction, eta), scale(normal, eta * ci - ct)));
    Split {
        transmitted,
        reflection,
    }
}

/// The microfacet normal `scatter` picks round `normal` on a surface of
/// `roughness`: a GGX facet for `alpha = roughness²`. The first point is how
/// far it leans, the second which way; a zero lean is `normal` itself.
fn facet(normal: V3, roughness: f32, scatter: Scatter) -> V3 {
    let lean = scatter.0[0].min(0.999);
    let alpha = roughness * roughness;
    if lean <= 0.0 || alpha <= 0.0 {
        return normal;
    }
    let tangent_squared = alpha * alpha * lean / (1.0 - lean);
    let cosine = 1.0 / libm::sqrtf(1.0 + tangent_squared);
    let sine = libm::sqrtf((1.0 - cosine * cosine).max(0.0));
    let turn = TAU * scatter.0[1];
    let tangent = if normal[2].abs() < 0.95 {
        unit([-normal[1], normal[0], 0.0])
    } else {
        unit([0.0, -normal[2], normal[1]])
    };
    let bitangent = cross(normal, tangent);
    unit(add(
        scale(normal, cosine),
        scale(
            add(
                scale(tangent, libm::cosf(turn)),
                scale(bitangent, libm::sinf(turn)),
            ),
            sine,
        ),
    ))
}

struct Walker<'a, M, E, D> {
    mesh: &'a Mesh,
    material: &'a M,
    environment: &'a E,
    direct: &'a D,
    scatter: Scatter,
}

impl<M, E, D, L> Walker<'_, M, E, D>
where
    M: Fn(&ShadePoint) -> Surface,
    E: Fn(Ray, f32) -> V3,
    D: Fn(&ShadePoint, V3) -> L,
    L: Into<Arriving>,
{
    fn walk(
        &self,
        mut ray: Ray,
        mut hit: Option<Hit>,
        mut events: i32,
        splits: u8,
        mut weight: V3,
        mut medium: Medium,
    ) -> V3 {
        let mut sum = [0.0f32; 3];
        let mut crossings = 0u32;
        while events > 0 {
            events -= 1;
            let current = match hit.take() {
                Some(hit) => hit,
                None => match self.mesh.trace(ray) {
                    Some(hit) => hit,
                    None => return add(sum, mul(weight, (self.environment)(ray, 0.0))),
                },
            };
            let point = self.mesh.sample(ray, current);
            weight = mul(weight, medium.transmit(current.t));
            // A pane is a mirror to this path or it is not there.
            let surface = match (self.material)(&point) {
                Surface::Pane(pane) => {
                    let mirrors = pane.mirrors(self.scatter, crossings);
                    crossings += 1;
                    if !mirrors {
                        ray = ray.onward(
                            sub(point.position, scale(point.geometric, SURFACE_EPS)),
                            ray.dir,
                        );
                        continue;
                    }
                    Surface::metal([1.0; 3], pane.roughness)
                }
                solid => solid,
            };
            match surface {
                Surface::Pane(_) => unreachable!("a pane is a mirror or is crossed"),
                Surface::Boundary(boundary) => {
                    let (from, to) = if point.entering {
                        (boundary.outside, boundary.inside)
                    } else {
                        (boundary.inside, boundary.outside)
                    };
                    let g = point.geometric;
                    let n = point.normal;
                    let mut split = dielectric(ray.dir, n, from.ior, to.ior);
                    if dot(split.transmitted, g) > 0.0 {
                        split = dielectric(ray.dir, g, from.ior, to.ior);
                    }
                    let bounce = ray.onward(
                        add(point.position, scale(g, SURFACE_EPS)),
                        reflect(ray.dir, n),
                    );
                    if split.reflection >= 1.0 {
                        ray = bounce;
                        medium = from;
                        continue;
                    }
                    if splits > 0 && events > 0 && split.reflection > 0.0005 {
                        let reflected = self.walk(
                            bounce,
                            None,
                            events,
                            splits - 1,
                            scale(weight, split.reflection),
                            from,
                        );
                        sum = add(sum, reflected);
                    }
                    weight = scale(weight, 1.0 - split.reflection);
                    medium = to;
                    ray = ray.onward(
                        sub(point.position, scale(g, SURFACE_EPS)),
                        split.transmitted,
                    );
                }
                Surface::Opaque(opaque) => {
                    let g = point.geometric;
                    let mut n = opaque.normal.map(unit).unwrap_or(point.normal);
                    if dot(n, g) < 0.0 {
                        n = scale(n, -1.0);
                    }
                    let mirror = unit(reflect(ray.dir, n));
                    if dot(ray.dir, n) >= 0.0 || dot(mirror, g) <= 0.0 {
                        n = g;
                    }
                    let bounce = ray.onward(
                        add(point.position, scale(g, SURFACE_EPS)),
                        unit(reflect(ray.dir, n)),
                    );
                    let cosine = saturate(-dot(ray.dir, n));
                    let edge = grazing(cosine);
                    let width = saturate(opaque.roughness);
                    // What the reflection meets, looking along this sample's
                    // direction in the roughness lobe. Geometry in the way
                    // blocks the lobe whatever its width, so a blocked
                    // reflection is the radiance of what it hit, not the
                    // open environment behind it.
                    //
                    // A lobe wide enough to take in most of the hemisphere
                    // sees what a matte surface sees, and the host has already
                    // gathered that as irradiance. Such a sample reads the
                    // lobe from the irradiance and casts nothing. Between
                    // the two roughness marks the choice is made per sample,
                    // by the scatter's third point, so the two readings
                    // blend across a surface with no seam. A coat is a
                    // sharp layer and always looks.
                    let dull = if opaque.coat > 0.0 {
                        0.0
                    } else {
                        smoothstep(DULL_FROM, DULL_BY, width)
                    };
                    let matte = self.scatter.0[2] < dull;
                    let blocked = if !matte && splits > 0 && events > 0 {
                        let scattered = unit(reflect(ray.dir, facet(n, width, self.scatter)));
                        let look = if dot(scattered, g) > 0.0 {
                            bounce.onward(bounce.origin, scattered)
                        } else {
                            bounce
                        };
                        self.mesh.trace(look).map(|next| {
                            self.walk(look, Some(next), events, splits - 1, [1.0; 3], medium)
                        })
                    } else {
                        None
                    };
                    if opaque.coat > 0.0 {
                        let layer = opaque.coat * (0.04 + 0.96 * edge);
                        let seen = blocked.unwrap_or_else(|| (self.environment)(bounce, 0.08));
                        sum = add(sum, scale(mul(weight, seen), layer));
                        weight = scale(weight, 1.0 - layer);
                    }
                    sum = add(sum, mul(weight, opaque.emission));
                    let fresnel = Gloss::reflectance(opaque.f0, width, cosine);
                    let Arriving {
                        irradiance,
                        beam,
                        toward,
                    } = (self.direct)(&point, n).into();
                    // A wide lobe reads the light that arrives from all round
                    // as the hemisphere's average, but one beam it throws by
                    // direction: little back the way it came, much onward.
                    let gloss = if matte {
                        let thrown =
                            Gloss::thrown(opaque.f0, width, n, scale(ray.dir, -1.0), toward);
                        add(
                            mul(fresnel, scale(sub(irradiance, beam), 1.0 / PI)),
                            mul(beam, thrown),
                        )
                    } else {
                        mul(
                            fresnel,
                            blocked.unwrap_or_else(|| (self.environment)(bounce, width)),
                        )
                    };
                    let diffuse = scale(mul(opaque.albedo, irradiance), 1.0 / PI);
                    let tint = sub([1.0; 3], fresnel);
                    let lit = add(mul(tint, diffuse), gloss);
                    return add(sum, mul(weight, lit));
                }
            }
        }
        sum
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::MeshOptions;

    fn plane() -> Mesh {
        let positions = vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
        ];
        let triangles = vec![[0, 1, 2], [0, 2, 3]];
        Mesh::build(
            &positions,
            &triangles,
            &[0, 0],
            MeshOptions {
                weld: 0.0,
                smooth_deg: 0.0,
            },
        )
        .unwrap()
    }

    fn downward() -> Ray {
        Ray::new([0.25, 0.25, 2.0], [0.0, 0.0, -1.0])
    }

    fn shade_plane(surface: Surface, environment: V3, irradiance: V3) -> V3 {
        let mesh = plane();
        let ray = downward();
        transport(
            &mesh,
            ray,
            &|_point| surface,
            &|_ray, _blur| environment,
            &|_point, _normal| irradiance,
            Budget::default(),
        )
    }

    #[test]
    fn diffuse_is_albedo_times_irradiance_over_pi() {
        let surface = Surface::Opaque(Opaque {
            f0: [0.0; 3],
            ..Opaque::paint([0.5; 3], 1.0)
        });
        let out = shade_plane(surface, [0.0; 3], [PI; 3]);
        assert!(
            (out[0] - 0.5).abs() < 1e-5
                && (out[1] - 0.5).abs() < 1e-5
                && (out[2] - 0.5).abs() < 1e-5
        );
    }

    #[test]
    fn a_metal_reflects_the_environment_at_normal_incidence() {
        // A smooth metal reflects its own colour face-on.
        let surface = Surface::metal([0.25, 0.5, 0.75], 0.08);
        let out = shade_plane(surface, [1.0; 3], [0.0; 3]);
        assert!((out[0] - 0.25).abs() < 1e-5);
        assert!((out[1] - 0.5).abs() < 1e-5);
        assert!((out[2] - 0.75).abs() < 1e-5);
        // A rough one reflects less, unless it reflects everything: at
        // roughness 0.75 Blender reads 0.39169 off a 0.5 metal and 1.00003
        // off a white one (`gloss.rs`).
        let surface = Surface::metal([0.5, 1.0, 1.0], 0.75);
        let out = shade_plane(surface, [1.0; 3], [0.0; 3]);
        assert!((out[0] / 0.39169 - 1.0).abs() < 0.03, "{out:?}");
        assert!((out[1] - 1.0).abs() < 1e-5, "{out:?}");
    }

    #[test]
    fn emission_is_added_whatever_the_lighting() {
        let surface = Surface::paint([0.0; 3], 1.0).with_emission([0.1, 0.2, 0.3]);
        let out = shade_plane(surface, [0.0; 3], [0.0; 3]);
        assert!((out[0] - 0.1).abs() < 1e-5);
        assert!((out[1] - 0.2).abs() < 1e-5);
        assert!((out[2] - 0.3).abs() < 1e-5);
    }

    #[test]
    fn a_clear_coat_reflects_four_percent_at_normal_incidence() {
        // Isolate the coat from the base dielectric by zeroing f0.
        let surface = Surface::Opaque(Opaque {
            f0: [0.0; 3],
            ..Opaque::paint([0.0; 3], 1.0).with_coat(1.0)
        });
        let out = shade_plane(surface, [1.0; 3], [0.0; 3]);
        assert!((out[0] - 0.04).abs() < 1e-5, "{out:?}");
    }

    #[test]
    fn a_pane_mirrors_its_gloss_and_lets_the_rest_straight_through() {
        let mesh = plane();
        let ray = Ray::new([0.4, 0.4, 1.0], unit([0.3, 0.0, -1.0]));
        // Bright above the pane and dark below it: a mirrored path sees 1, a
        // crossing one 0 — and only if it has not been bent.
        let sky = |ray: Ray, _blur: f32| {
            if ray.dir[2] > 0.0 {
                [1.0; 3]
            } else {
                assert!((ray.dir[0] / ray.dir[2] + 0.3).abs() < 1e-5, "{ray:?}");
                [0.0; 3]
            }
        };
        let paths = 1000;
        let mut sum = 0.0;
        for path in 0..paths {
            let scatter = Scatter([0.0, 0.0, (path as f32 + 0.5) / paths as f32]);
            sum += transport_scattered(
                &mesh,
                ray,
                None,
                &|_point| Surface::pane(0.25, 0.0),
                &sky,
                &|_point, _normal| [0.0; 3],
                Budget::default(),
                scatter,
            )[0];
        }
        let mirrored = sum / paths as f32;
        assert!((mirrored - 0.25).abs() < 0.01, "{mirrored}");
    }

    #[test]
    fn a_glass_slab_transmits_with_fresnel_and_absorption() {
        let positions = vec![
            // front, raw normal +z
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
            // back, raw normal -z
            [0.0, 0.0, -1.0],
            [0.0, 1.0, -1.0],
            [1.0, 1.0, -1.0],
            [1.0, 0.0, -1.0],
        ];
        let triangles = vec![[0, 1, 2], [0, 2, 3], [4, 5, 6], [4, 6, 7]];
        let mesh = Mesh::build(
            &positions,
            &triangles,
            &[1, 1, 1, 1],
            MeshOptions {
                weld: 0.0,
                smooth_deg: 0.0,
            },
        )
        .unwrap();
        let ray = Ray::new([0.4, 0.4, 1.0], [0.0, 0.0, -1.0]);
        let glass = Medium {
            ior: 1.5,
            absorption: [1.0, 0.0, 0.0],
        };
        let out = transport(
            &mesh,
            ray,
            &|_point| Surface::boundary(glass),
            &|ray, _blur| {
                if ray.dir[2] < -0.9 {
                    [1.0, 0.0, 0.0]
                } else {
                    [0.0; 3]
                }
            },
            &|_point, _normal| [0.0; 3],
            Budget::default(),
        );
        // Two 4% Fresnel reflections and one metre of red absorption.
        let expected = 0.96 * 0.96 * libm::expf(-1.0);
        assert!(
            (out[0] - expected).abs() < 0.005,
            "{} vs {expected}",
            out[0]
        );
        assert!(out[1] == 0.0 && out[2] == 0.0);
    }

    #[test]
    fn a_ray_that_misses_returns_the_environment() {
        let mesh = plane();
        let ray = Ray::new([2.0, 2.0, 2.0], [0.0, 0.0, -1.0]);
        let out = transport(
            &mesh,
            ray,
            &|_point| Surface::paint([1.0; 3], 1.0),
            &|_ray, _blur| [0.4, 0.5, 0.6],
            &|_point, _normal| [0.0; 3],
            Budget::default(),
        );
        assert_eq!(out, [0.4, 0.5, 0.6]);
    }

    #[test]
    fn a_rough_surface_does_not_mirror_the_environment_edge_on() {
        let mesh = plane();
        // About six degrees above the surface.
        let skim = Ray::new([0.0, 0.25, 0.05], unit([1.0, 0.0, -0.1]));
        let reflectance = |surface: Surface| {
            transport(
                &mesh,
                skim,
                &|_point| surface,
                &|_ray, _blur| [1.0; 3],
                &|_point, _normal| [0.0; 3],
                Budget::default(),
            )
        };
        let smooth = reflectance(Surface::paint([0.0; 3], 0.0));
        let rough = reflectance(Surface::paint([0.0; 3], 1.0));
        assert!(smooth[0] > 0.5, "{smooth:?}");
        // Blender reads 0.05693 off the roughest non-metal at 8 degrees and
        // 0.07045 at 4 (`gloss.rs`); this view lies between them.
        assert!(rough[0] > 0.05693 && rough[0] < 0.07045, "{rough:?}");
        // A 0.5 metal reads 0.42281 and 0.45902 there: roughness takes it
        // below its face-on colour. A white one reflects everything.
        let metal = reflectance(Surface::metal([0.5, 1.0, 1.0], 1.0));
        assert!(
            metal[0] > 0.42281 * 0.97 && metal[0] < 0.45902 * 1.03,
            "{metal:?}"
        );
        assert!((metal[1] - 1.0).abs() < 1e-5, "{metal:?}");
    }

    #[test]
    fn a_reflection_is_cast_at_the_time_of_the_ray_it_follows() {
        let mesh = plane();
        let seen = std::cell::Cell::new(-1.0f32);
        transport(
            &mesh,
            downward().at_time(0.6),
            &|_point| Surface::metal([1.0; 3], 0.0),
            &|bounce, _blur| {
                seen.set(bounce.time);
                [0.0; 3]
            },
            &|_point, _normal| [0.0; 3],
            Budget::default(),
        );
        assert_eq!(seen.get(), 0.6);
    }

    #[test]
    fn a_blocked_reflection_shows_what_blocks_it_not_the_environment() {
        // A floor (material 0) under a ceiling (material 1) that faces it.
        let positions = vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 1.0, 1.0],
            [1.0, 1.0, 1.0],
            [1.0, 0.0, 1.0],
        ];
        let triangles = vec![[0, 1, 2], [0, 2, 3], [4, 5, 6], [4, 6, 7]];
        let mesh = Mesh::build(
            &positions,
            &triangles,
            &[0, 0, 1, 1],
            MeshOptions {
                weld: 0.0,
                smooth_deg: 0.0,
            },
        )
        .unwrap();
        let ray = Ray::new([0.25, 0.25, 0.5], [0.0, 0.0, -1.0]);
        for roughness in [0.1, 0.9] {
            let out = transport(
                &mesh,
                ray,
                &|point| {
                    if point.material == 0 {
                        Surface::metal([1.0; 3], roughness)
                    } else {
                        Surface::Opaque(Opaque {
                            f0: [0.0; 3],
                            ..Opaque::paint([0.0; 3], 1.0).with_emission([0.0, 1.0, 0.0])
                        })
                    }
                },
                &|_ray, _blur| [1.0, 0.0, 0.0],
                &|_point, _normal| [0.0; 3],
                Budget::default(),
            );
            assert!(
                out[0] < 1e-5 && (out[1] - 1.0).abs() < 1e-5,
                "{roughness}: {out:?}"
            );
        }
    }

    #[test]
    fn a_scattered_facet_leans_by_roughness_and_not_at_all_for_a_mirror() {
        let normal = unit([0.2, -0.3, 0.9]);
        assert_eq!(facet(normal, 0.8, Scatter::MIRROR), normal);
        assert_eq!(facet(normal, 0.0, Scatter([0.7, 0.3, 1.0])), normal);
        let lean = |roughness: f32| {
            let leaned = facet(normal, roughness, Scatter([0.5, 0.3, 1.0]));
            assert!((dot(leaned, leaned) - 1.0).abs() < 1e-5);
            dot(leaned, normal)
        };
        // At the lobe's median the facet leans by atan(alpha).
        assert!((lean(0.5) - libm::cosf(libm::atanf(0.25))).abs() < 1e-5);
        assert!(lean(0.9) < lean(0.5) && lean(0.5) < lean(0.1));
    }

    #[test]
    fn a_wide_lobe_is_read_from_the_irradiance_and_a_tight_one_is_looked_along() {
        let mesh = plane();
        let ray = downward();
        let irradiance = [PI, 2.0 * PI, 0.0];
        let seen = |roughness: f32, choice: f32| {
            let looked = std::cell::Cell::new(false);
            let out = transport_scattered(
                &mesh,
                ray,
                mesh.trace(ray),
                &|_point| Surface::metal([1.0; 3], roughness),
                &|_ray, _blur| {
                    looked.set(true);
                    [0.0, 0.0, 1.0]
                },
                &|_point, _normal| irradiance,
                Budget::default(),
                Scatter([0.5, 0.3, choice]),
            );
            (out, looked.get())
        };
        // Fully rough: every sample reads the lobe as the matte radiance of
        // a white surface under that irradiance, and asks the host nothing.
        let (out, looked) = seen(1.0, 0.99);
        assert!(!looked);
        assert!((out[0] - 1.0).abs() < 1e-5 && (out[1] - 2.0).abs() < 1e-5 && out[2] < 1e-5);
        // Tight: every sample looks, whatever the choice point says.
        let (out, looked) = seen(0.3, 0.0);
        assert!(looked);
        assert!(out[0] < 1e-5 && (out[2] - 1.0).abs() < 1e-5, "{out:?}");
        // Between the marks the choice point decides, and more samples read
        // the irradiance as the surface roughens.
        assert!(!seen(0.7, 0.05).1 && seen(0.7, 0.9).1);
        assert!(seen(0.62, 0.05).1 && !seen(0.8, 0.5).1);
        // A coat is a sharp layer over any base, so it always looks.
        let looked = std::cell::Cell::new(false);
        transport_scattered(
            &mesh,
            ray,
            mesh.trace(ray),
            &|_point| Surface::Opaque(Opaque::paint([0.5; 3], 1.0).with_coat(1.0)),
            &|_ray, _blur| {
                looked.set(true);
                [0.0; 3]
            },
            &|_point, _normal| irradiance,
            Budget::default(),
            Scatter([0.5, 0.3, 0.0]),
        );
        assert!(looked.get());
    }

    #[test]
    fn the_shading_normal_override_is_used_for_direct_light() {
        let mesh = plane();
        let ray = downward();
        let tilted = unit([0.3, 0.0, 1.0]);
        let surface = Surface::paint([1.0; 3], 1.0).with_normal(tilted);
        let seen = std::cell::Cell::new([0.0f32; 3]);
        transport(
            &mesh,
            ray,
            &|_point| surface,
            &|_ray, _blur| [0.0; 3],
            &|_point, normal| {
                seen.set(normal);
                [0.0; 3]
            },
            Budget::default(),
        );
        let seen = seen.get();
        assert!((seen[0] - tilted[0]).abs() < 1e-5 && (seen[2] - tilted[2]).abs() < 1e-5);
    }
}
