// render-core's mesh walk, over the same flat buffers the CPU kernel holds.
//
// Everything here follows `render-core/src/mesh.rs` line for line, so a
// change there is a change here.

// The mesh, as `Scene::upload` lays it out: the first three bindings of
// group 0 in every shader of this crate.
@group(0) @binding(0) var<storage, read> nodes: array<Node>;
@group(0) @binding(1) var<storage, read> triangles: array<Triangle>;
/// Two rows to a vertex: where it is as the shutter opens, and how far it
/// drifts while it is open (`Mesh::drift`).
@group(0) @binding(2) var<storage, read> positions: array<vec4<f32>>;

/// `render_core::Node`, byte for byte.
struct Node {
    lo: vec3<f32>,
    first: u32,
    hi: vec3<f32>,
    count: u32,
}

/// `render_core::Triangle`, with each corner normal padded to sixteen bytes.
struct Triangle {
    vertices: vec3<u32>,
    material: u32,
    n0: vec3<f32>,
    n1: vec3<f32>,
    n2: vec3<f32>,
    /// `Mesh::swing`: how each corner normal changes across the shutter.
    s0: vec3<f32>,
    s1: vec3<f32>,
    s2: vec3<f32>,
}

/// When in the shutter's opening the rays being cast are, 0 to 1:
/// `Ray::time`. A host with a moving mesh sets it once for each sample,
/// since every ray of a sample is cast at the sample's moment.
var<private> ray_time: f32;

/// `Mesh::place`: where a vertex is at `ray_time`.
///
/// (Laying each triangle's corners out together, so a triangle test reads
/// one place and not three, was tried and measured: no faster on the walker.)
fn place(vertex: u32) -> vec3<f32> {
    return positions[2u * vertex].xyz + positions[2u * vertex + 1u].xyz * ray_time;
}

/// `render_core::Hit`. `triangle == MISS` when the ray met nothing.
struct Hit {
    t: f32,
    triangle: u32,
    u: f32,
    v: f32,
}

const STACK: u32 = 64u;
const MISS: u32 = 0xffffffffu;
/// Stands in for infinity. WGSL has no infinity literal, and a shader compiler
/// is free to assume one never appears, so the slab test must not lean on one.
const FAR: f32 = 1e30;

fn inverse_direction(d: f32) -> f32 {
    if abs(d) > 1e-18 {
        return 1.0 / d;
    }
    return select(FAR, -FAR, d < 0.0);
}

/// Where the ray enters the node's box, or -1 if it does not before `limit`.
fn slab(node: u32, origin: vec3<f32>, inv: vec3<f32>, limit: f32) -> f32 {
    let lo = (nodes[node].lo - origin) * inv;
    let hi = (nodes[node].hi - origin) * inv;
    let near = min(lo, hi);
    let far = max(lo, hi);
    let enter = max(max(near.x, near.y), max(near.z, 0.0));
    let exit = min(far.x, min(far.y, far.z));
    if exit >= enter && enter < limit {
        return enter;
    }
    return -1.0;
}

/// Distance and the weights of the second and third corners, or t = -1.
fn intersect_triangle(
    a: vec3<f32>,
    b: vec3<f32>,
    c: vec3<f32>,
    origin: vec3<f32>,
    dir: vec3<f32>,
    limit: f32,
) -> vec3<f32> {
    let none = vec3<f32>(-1.0, 0.0, 0.0);
    let e1 = b - a;
    let e2 = c - a;
    let pv = cross(dir, e2);
    let det = dot(e1, pv);
    if abs(det) < 1e-12 {
        return none;
    }
    let inv = 1.0 / det;
    let tv = origin - a;
    let u = dot(tv, pv) * inv;
    if u < 0.0 || u > 1.0 {
        return none;
    }
    let qv = cross(tv, e1);
    let v = dot(dir, qv) * inv;
    if v < 0.0 || u + v > 1.0 {
        return none;
    }
    let t = dot(e2, qv) * inv;
    if t > 0.0 && t < limit {
        return vec3<f32>(t, u, v);
    }
    return none;
}

/// The nearest triangle the ray meets before `reach`.
fn trace_within(origin: vec3<f32>, dir: vec3<f32>, reach: f32) -> Hit {
    var hit = Hit(reach, MISS, 0.0, 0.0);
    let inv = vec3<f32>(
        inverse_direction(dir.x),
        inverse_direction(dir.y),
        inverse_direction(dir.z),
    );
    if slab(0u, origin, inv, reach) < 0.0 {
        return hit;
    }
    var stack: array<u32, STACK>;
    var top = 1u;
    stack[0] = 0u;
    while top > 0u {
        top -= 1u;
        let node = nodes[stack[top]];
        if node.count > 0u {
            let end = node.first + node.count;
            for (var index = node.first; index < end; index++) {
                let corners = triangles[index].vertices;
                let found = intersect_triangle(
                    place(corners.x),
                    place(corners.y),
                    place(corners.z),
                    origin,
                    dir,
                    hit.t,
                );
                if found.x > 0.0 {
                    hit = Hit(found.x, index, found.y, found.z);
                }
            }
        } else {
            let left = node.first;
            let right = left + 1u;
            let enter_left = slab(left, origin, inv, hit.t);
            let enter_right = slab(right, origin, inv, hit.t);
            if enter_left >= 0.0 && enter_right >= 0.0 {
                // The nearer child is walked first, so it goes on last.
                let left_first = enter_left <= enter_right;
                stack[top] = select(left, right, left_first);
                stack[top + 1u] = select(right, left, left_first);
                top += 2u;
            } else if enter_left >= 0.0 {
                stack[top] = left;
                top += 1u;
            } else if enter_right >= 0.0 {
                stack[top] = right;
                top += 1u;
            }
        }
    }
    return hit;
}

/// Whether the ray meets anything before `reach`. The same answer as
/// `trace_within(..).triangle != MISS`, found without looking for the nearest.
fn meets(origin: vec3<f32>, dir: vec3<f32>, reach: f32) -> bool {
    let inv = vec3<f32>(
        inverse_direction(dir.x),
        inverse_direction(dir.y),
        inverse_direction(dir.z),
    );
    if slab(0u, origin, inv, reach) < 0.0 {
        return false;
    }
    var stack: array<u32, STACK>;
    var top = 1u;
    stack[0] = 0u;
    while top > 0u {
        top -= 1u;
        let node = nodes[stack[top]];
        if node.count > 0u {
            let end = node.first + node.count;
            for (var index = node.first; index < end; index++) {
                let corners = triangles[index].vertices;
                let found = intersect_triangle(
                    place(corners.x),
                    place(corners.y),
                    place(corners.z),
                    origin,
                    dir,
                    reach,
                );
                if found.x > 0.0 {
                    return true;
                }
            }
        } else {
            let left = node.first;
            if slab(left, origin, inv, reach) >= 0.0 {
                stack[top] = left;
                top += 1u;
            }
            if slab(left + 1u, origin, inv, reach) >= 0.0 {
                stack[top] = left + 1u;
                top += 1u;
            }
        }
    }
    return false;
}

// ---- `render-core/src/math.rs` ----

const PI: f32 = 3.14159265358979;
const TAU: f32 = 6.28318530717959;

/// `math::unit`: a zero vector stays zero, where `normalize` is undefined.
fn unit(v: vec3<f32>) -> vec3<f32> {
    let l = length(v);
    if l > 0.0 {
        return v / l;
    }
    return vec3<f32>(0.0);
}

/// `math::smoothstep`. Not the builtin, which is undefined when the edges
/// are given high-then-low, as the hosts' ramps give them.
fn ease(a: f32, b: f32, x: f32) -> f32 {
    let t = clamp((x - a) / (b - a), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

/// `math::grazing`: Schlick's power for a normal-incidence cosine.
fn grazing(cosine: f32) -> f32 {
    let c = 1.0 - clamp(cosine, 0.0, 1.0);
    let c2 = c * c;
    return c2 * c2 * c;
}

/// A unit vector square to `v`, the one the kernel and its hosts all use.
fn perp(v: vec3<f32>) -> vec3<f32> {
    if abs(v.z) < 0.95 {
        return unit(vec3<f32>(-v.y, v.x, 0.0));
    }
    return unit(vec3<f32>(0.0, -v.z, v.y));
}

// ---- `Mesh::sample` ----

/// `render_core::ShadePoint`. `barycentric` holds the weights of the
/// triangle's corners in order.
struct ShadePoint {
    position: vec3<f32>,
    t: f32,
    normal: vec3<f32>,
    material: u32,
    geometric: vec3<f32>,
    triangle: u32,
    barycentric: vec3<f32>,
    entering: bool,
}

fn sample_hit(dir: vec3<f32>, hit: Hit) -> ShadePoint {
    let triangle = triangles[hit.triangle];
    let a = place(triangle.vertices.x);
    let b = place(triangle.vertices.y);
    let c = place(triangle.vertices.z);
    let n0 = triangle.n0 + triangle.s0 * ray_time;
    let n1 = triangle.n1 + triangle.s1 * ray_time;
    let n2 = triangle.n2 + triangle.s2 * ray_time;
    let w = 1.0 - hit.u - hit.v;
    var point: ShadePoint;
    point.position = a * w + b * hit.u + c * hit.v;
    let raw = unit(cross(b - a, c - a));
    point.entering = dot(dir, raw) < 0.0;
    point.geometric = select(-raw, raw, point.entering);
    var normal = unit(n0 * w + n1 * hit.u + n2 * hit.v);
    if dot(normal, point.geometric) < 0.0 {
        normal = -normal;
    }
    if length(normal) < 0.5 {
        normal = point.geometric;
    }
    point.normal = normal;
    point.material = triangle.material;
    point.t = hit.t;
    point.triangle = hit.triangle;
    point.barycentric = vec3<f32>(w, hit.u, hit.v);
    return point;
}

/// `Mesh::lit_from`, at the moment `ray_time` holds.
fn lit_from(point: ShadePoint) -> vec3<f32> {
    let triangle = triangles[point.triangle];
    let side = select(-1.0, 1.0, point.entering);
    let at = array<vec3<f32>, 3>(
        place(triangle.vertices.x),
        place(triangle.vertices.y),
        place(triangle.vertices.z),
    );
    let normals = array<vec3<f32>, 3>(
        unit(triangle.n0 + triangle.s0 * ray_time) * side,
        unit(triangle.n1 + triangle.s1 * ray_time) * side,
        unit(triangle.n2 + triangle.s2 * ray_time) * side,
    );
    var raised = vec3<f32>(0.0);
    for (var corner = 0u; corner < 3u; corner += 1u) {
        let under = min(dot(point.position - at[corner], normals[corner]), 0.0);
        raised += (point.position - normals[corner] * under) * point.barycentric[corner];
    }
    return raised;
}

// ---- `render-core/src/sample.rs` ----

const STRIDES: array<f32, 16> = array<f32, 16>(
    0.7548777, 0.5698403, 0.41421356, 0.7320508,
    0.23606798, 0.6457513, 0.32471796, 0.618034,
    0.14159265, 0.7182818, 0.30277564, 0.7958315,
    0.4494897, 0.5176381, 0.5772156, 0.27182818,
);

/// `sample::hash32`: MurmurHash3's finaliser.
fn hash32(value: u32) -> u32 {
    var h = value;
    h ^= h >> 16u;
    h *= 0x85ebca6bu;
    h ^= h >> 13u;
    h *= 0xc2b2ae35u;
    return h ^ (h >> 16u);
}

/// The top 24 bits of a hash as a float in [0, 1).
fn unit_float(h: u32) -> f32 {
    return f32(h >> 8u) * (1.0 / 16777216.0);
}

/// The pixel and step whose sample points `sample_at` hands out. The film
/// loop sets them before it asks the host to shade.
var<private> sample_pixel: u32;
var<private> sample_step: u32;

/// `Samples::at`: a point in [0, 1) for `dimension` at this pixel and step.
fn sample_at(dimension: u32) -> f32 {
    let salt = 0x9e3779b9u * (dimension + 1u);
    let offset = unit_float(hash32(sample_pixel ^ salt));
    var strides = STRIDES;
    return fract(offset + (f32(sample_step) + 0.5) * strides[dimension]);
}
