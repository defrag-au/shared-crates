// render-core's bounded path walk (`optics.rs`), for opaque surfaces.
//
// The host's shader supplies what the CPU kernel takes as callbacks:
//
//   fn host_surface(point: ShadePoint) -> Opaque
//   fn host_environment(origin: vec3<f32>, dir: vec3<f32>, blur: f32) -> vec3<f32>
//   fn host_direct(point: ShadePoint, normal: vec3<f32>) -> vec3<f32>
//
// The walk is `Budget::default()`: one reflected split. A shader cannot call
// itself, so the split is unrolled: the surface the camera sees, then the one
// its reflection meets, which casts no reflection of its own.
//
// Dielectric boundaries (glass) are not here yet; a host with one in its
// scene must not use this path.

const SURFACE_EPS: f32 = 2.0e-4;
const DULL_FROM: f32 = 0.6;
const DULL_BY: f32 = 0.85;
/// The blur a clear coat's reflection is asked of the environment with.
const COAT_BLUR: f32 = 0.08;

/// `render_core::Opaque`. A zero `shading` is "no normal of the host's own".
struct Opaque {
    albedo: vec3<f32>,
    roughness: f32,
    f0: vec3<f32>,
    coat: f32,
    emission: vec3<f32>,
    shading: vec3<f32>,
}

fn paint(albedo: vec3<f32>, roughness: f32) -> Opaque {
    return Opaque(albedo, roughness, vec3<f32>(0.04), 0.0, vec3<f32>(0.0), vec3<f32>(0.0));
}

/// The grazing limit of a rough surface's reflectance.
fn grazing_reflectance(f0: vec3<f32>, roughness: f32) -> vec3<f32> {
    return max(f0, vec3<f32>(1.0 - roughness));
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
    for (var level = 0u; level < 2u; level++) {
        let point = sample_hit(ray_dir, current);
        let opaque = host_surface(point);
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
        let edge = grazing(clamp(-dot(ray_dir, n), 0.0, 1.0));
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
        let fresnel = mix(opaque.f0, grazing_reflectance(opaque.f0, width), edge);
        let irradiance = host_direct(point, n);
        let diffuse = opaque.albedo * irradiance / PI;
        known += under * (opaque.emission + (vec3<f32>(1.0) - fresnel) * diffuse);
        if matte {
            known += under * fresnel * irradiance / PI;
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
    }
    return sum;
}
