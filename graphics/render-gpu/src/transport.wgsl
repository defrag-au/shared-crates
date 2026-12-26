// render-core's bounded path walk (`optics.rs`), for opaque surfaces.
//
// The host's shader supplies what the CPU kernel takes as callbacks:
//
//   fn host_surface(point: ShadePoint) -> Opaque
//   fn host_environment(origin: vec3<f32>, dir: vec3<f32>, blur: f32) -> vec3<f32>
//   fn host_direct(point: ShadePoint, normal: vec3<f32>) -> Arriving
//
// The walk is `Budget::default()`: one reflected split. A shader cannot call
// itself, so the split is unrolled: the surface the camera sees, then the one
// its reflection meets, which casts no reflection of its own.
//
// A thin pane (`render_core::Pane`) is here: a surface whose `pane` is over
// zero mirrors that share of the paths that meet it and lets the rest
// straight through. Dielectric boundaries (solid glass) are not here yet; a
// host with one in its scene must not use this path.

const SURFACE_EPS: f32 = 2.0e-4;
/// How many panes one path is followed through: `Budget::default().events`.
const PANES_DEEP: u32 = 12u;
/// `Pane::STEP` and `Pane::SPREAD`.
const PANE_STEP: f32 = 0.618034;
const PANE_SPREAD: f32 = 97.0;
const DULL_FROM: f32 = 0.6;
const DULL_BY: f32 = 0.85;
/// The blur a clear coat's reflection is asked of the environment with.
const COAT_BLUR: f32 = 0.08;

/// `render_core::Opaque`. A zero `shading` is "no normal of the host's own".
/// With `pane` over zero it is a `render_core::Pane` instead: `pane` is its
/// gloss and `roughness` its roughness, and nothing else of it is read.
struct Opaque {
    albedo: vec3<f32>,
    roughness: f32,
    f0: vec3<f32>,
    coat: f32,
    emission: vec3<f32>,
    pane: f32,
    shading: vec3<f32>,
}

fn paint(albedo: vec3<f32>, roughness: f32) -> Opaque {
    return Opaque(albedo, roughness, vec3<f32>(0.04), 0.0, vec3<f32>(0.0), 0.0, vec3<f32>(0.0));
}

/// `Surface::pane`.
fn pane(gloss: f32, roughness: f32) -> Opaque {
    var surface = paint(vec3<f32>(0.0), roughness);
    surface.pane = gloss;
    return surface;
}

/// `Pane::mirrors`.
fn pane_mirrors(gloss: f32, scatter: vec3<f32>, crossing: u32) -> bool {
    return fract(scatter.z * PANE_SPREAD + f32(crossing) * PANE_STEP) < gloss;
}

/// `render_core::Arriving`: all the light arriving at a point, the part of it
/// that is one beam, and where that beam comes from. A host with no such
/// light gives a zero `beam`.
struct Arriving {
    irradiance: vec3<f32>,
    beam: vec3<f32>,
    toward: vec3<f32>,
}

/// `Gloss::SKIM`.
const GLOSS_SKIM: f32 = 1.0e-3;

/// `Gloss::thrown`: the radiance a gloss sends the eye per unit of a beam's
/// irradiance on the surface.
fn gloss_thrown(
    f0: vec3<f32>,
    roughness: f32,
    normal: vec3<f32>,
    toward_eye: vec3<f32>,
    toward_light: vec3<f32>,
) -> vec3<f32> {
    let eye = dot(normal, toward_eye);
    let light = dot(normal, toward_light);
    if eye <= GLOSS_SKIM || light <= GLOSS_SKIM {
        return vec3<f32>(0.0);
    }
    let between = unit(toward_eye + toward_light);
    let facet = dot(normal, between);
    let width = max(roughness, GLOSS_ROUGHNESS[0]);
    let spread = width * width * width * width;
    let lobe = facet * facet * (spread - 1.0) + 1.0;
    let facets = spread / (PI * lobe * lobe);
    let hidden_eye = 0.5 * (sqrt(1.0 + spread * (1.0 - eye * eye) / (eye * eye)) - 1.0);
    let hidden_light = 0.5 * (sqrt(1.0 + spread * (1.0 - light * light) / (light * light)) - 1.0);
    let seen = 1.0 / (1.0 + hidden_eye + hidden_light);
    let meets = clamp(dot(toward_eye, between), 0.0, 1.0);
    let shape = facets * seen / (4.0 * eye * light);
    return gloss_facet(f0, meets) * shape;
}

/// `Gloss::MIRROR`.
const GLOSS_MIRROR: f32 = 0.999;

/// `Gloss::facet`: Fresnel's own formula for a facet `face_on` bright.
fn gloss_facet(face_on: vec3<f32>, cosine: f32) -> vec3<f32> {
    let root = sqrt(clamp(face_on, vec3<f32>(0.0), vec3<f32>(GLOSS_MIRROR)));
    let index = (vec3<f32>(1.0) + root) / (vec3<f32>(1.0) - root);
    let g = sqrt(index * index - 1.0 + cosine * cosine);
    let across = (g - cosine) / (g + cosine);
    let along = (cosine * (g + cosine) - 1.0) / (cosine * (g - cosine) + 1.0);
    return 0.5 * across * across * (vec3<f32>(1.0) + along * along);
}

/// `Gloss::place` over `GLOSS_ROUGHNESS`: the step and how far through it.
fn gloss_row(roughness: f32) -> vec2<f32> {
    var step = 0u;
    while step + 2u < GLOSS_STEPS && GLOSS_ROUGHNESS[step + 1u] < roughness {
        step += 1u;
    }
    let through = (roughness - GLOSS_ROUGHNESS[step])
        / (GLOSS_ROUGHNESS[step + 1u] - GLOSS_ROUGHNESS[step]);
    return vec2<f32>(f32(step), clamp(through, 0.0, 1.0));
}

/// `Gloss::place` over `GLOSS_COSINE`, which falls.
fn gloss_column(cosine: f32) -> vec2<f32> {
    var step = 0u;
    while step + 2u < GLOSS_STEPS && GLOSS_COSINE[step + 1u] >= cosine {
        step += 1u;
    }
    let through = (cosine - GLOSS_COSINE[step]) / (GLOSS_COSINE[step + 1u] - GLOSS_COSINE[step]);
    return vec2<f32>(f32(step), clamp(through, 0.0, 1.0));
}

/// `Gloss::reflectance`: the measured gloss of a rough surface. The tables
/// are `render_core::Gloss`'s, written in ahead of this file.
fn gloss_reflectance(f0: vec3<f32>, roughness: f32, cosine: f32) -> vec3<f32> {
    let row = gloss_row(roughness);
    let column = gloss_column(cosine);
    let near = u32(row.x) * GLOSS_STEPS + u32(column.x);
    let far = near + GLOSS_STEPS;
    let kept = mix(
        mix(GLOSS_KEPT[near], GLOSS_KEPT[near + 1u], column.y),
        mix(GLOSS_KEPT[far], GLOSS_KEPT[far + 1u], column.y),
        row.y,
    );
    let edge = mix(
        mix(GLOSS_EDGE[near], GLOSS_EDGE[near + 1u], column.y),
        mix(GLOSS_EDGE[far], GLOSS_EDGE[far + 1u], column.y),
        row.y,
    );
    let f = f0 + (vec3<f32>(1.0) - f0) * edge;
    return f * kept / (vec3<f32>(1.0) - f * (1.0 - kept));
}

/// The GGX facet `scatter` picks round `normal`.
fn facet(normal: vec3<f32>, roughness: f32, scatter: vec3<f32>) -> vec3<f32> {
    let lean = min(scatter.x, 0.999);
    let alpha = roughness * roughness;
    if lean <= 0.0 || alpha <= 0.0 {
        return normal;
    }
    let tangent_squared = alpha * alpha * lean / (1.0 - lean);
    let cosine = 1.0 / sqrt(1.0 + tangent_squared);
    let sine = sqrt(max(1.0 - cosine * cosine, 0.0));
    let turn = TAU * scatter.y;
    let tangent = perp(normal);
    let bitangent = cross(normal, tangent);
    return unit(normal * cosine + (tangent * cos(turn) + bitangent * sin(turn)) * sine);
}

/// `transport_scattered`, from a camera ray that has already met `hit`.
/// `scatter` is the `Scatter` of this sample.
fn transport(dir: vec3<f32>, hit: Hit, scatter: vec3<f32>) -> vec3<f32> {
    var sum = vec3<f32>(0.0);
    var weight = vec3<f32>(1.0);
    var ray_dir = dir;
    var current = hit;
    var level = 0u;
    var crossings = 0u;
    loop {
        if level >= 2u || crossings >= PANES_DEEP {
            break;
        }
        let point = sample_hit(ray_dir, current);
        var opaque = host_surface(point);
        // A pane is a mirror to this path or it is not there.
        if opaque.pane > 0.0 {
            let mirrors = pane_mirrors(opaque.pane, scatter, crossings);
            crossings++;
            if !mirrors {
                let far_side = point.position - point.geometric * SURFACE_EPS;
                let beyond = trace_within(far_side, ray_dir, FAR);
                if beyond.triangle == MISS {
                    sum += weight * host_environment(far_side, ray_dir, 0.0);
                    break;
                }
                current = beyond;
                continue;
            }
            let roughness = opaque.roughness;
            opaque = paint(vec3<f32>(0.0), roughness);
            opaque.f0 = vec3<f32>(1.0);
        }
        let g = point.geometric;
        var n = point.normal;
        if dot(opaque.shading, opaque.shading) > 0.0 {
            n = unit(opaque.shading);
        }
        if dot(n, g) < 0.0 {
            n = -n;
        }
        let mirror = unit(reflect(ray_dir, n));
        if dot(ray_dir, n) >= 0.0 || dot(mirror, g) <= 0.0 {
            n = g;
        }
        let bounce_origin = point.position + g * SURFACE_EPS;
        let bounce_dir = unit(reflect(ray_dir, n));
        let cosine = clamp(-dot(ray_dir, n), 0.0, 1.0);
        let edge = grazing(cosine);
        let width = clamp(opaque.roughness, 0.0, 1.0);

        // A lobe wide enough to take in the hemisphere is read from the
        // irradiance; a coat is a sharp layer and always looks.
        var dull = 0.0;
        if opaque.coat <= 0.0 {
            dull = ease(DULL_FROM, DULL_BY, width);
        }
        let matte = scatter.z < dull;

        var look_dir = bounce_dir;
        var next = Hit(FAR, MISS, 0.0, 0.0);
        if !matte && level == 0u {
            let scattered = unit(reflect(ray_dir, facet(n, width, scatter)));
            if dot(scattered, g) > 0.0 {
                look_dir = scattered;
            }
            next = trace_within(bounce_origin, look_dir, FAR);
        }
        let blocked = next.triangle != MISS;

        // What this surface sends back is `known`, plus `onward` times the
        // radiance of whatever its reflection met.
        var known = vec3<f32>(0.0);
        var onward = vec3<f32>(0.0);
        var under = 1.0;
        if opaque.coat > 0.0 {
            let layer = opaque.coat * (0.04 + 0.96 * edge);
            if blocked {
                onward += vec3<f32>(layer);
            } else {
                known += host_environment(bounce_origin, bounce_dir, COAT_BLUR) * layer;
            }
            under = 1.0 - layer;
        }
        let fresnel = gloss_reflectance(opaque.f0, width, cosine);
        let arriving = host_direct(point, n);
        let irradiance = arriving.irradiance;
        let diffuse = opaque.albedo * irradiance / PI;
        known += under * (opaque.emission + (vec3<f32>(1.0) - fresnel) * diffuse);
        if matte {
            // All-round light as the hemisphere's average; the one beam by
            // direction.
            let thrown = gloss_thrown(opaque.f0, width, n, -ray_dir, arriving.toward);
            known += under
                * (fresnel * (irradiance - arriving.beam) / PI + arriving.beam * thrown);
        } else if blocked {
            onward += under * fresnel;
        } else {
            known += under * fresnel * host_environment(bounce_origin, bounce_dir, width);
        }

        sum += weight * known;
        if !blocked {
            break;
        }
        weight *= onward;
        ray_dir = look_dir;
        current = next;
        level++;
    }
    return sum;
}
