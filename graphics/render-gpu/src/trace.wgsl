// One ray in, one hit out: the mesh walk on its own, so it can be held to
// `render_core::Mesh::trace_within` ray for ray.

struct Ray {
    origin: vec3<f32>,
    reach: f32,
    dir: vec3<f32>,
    time: f32,
}

struct Job {
    /// Rays in the buffer; invocations past it do nothing.
    count: u32,
    /// Invocations along x, so a long list can spill into y.
    row: u32,
}

@group(0) @binding(0) var<storage, read> nodes: array<Node>;
@group(0) @binding(1) var<storage, read> triangles: array<Triangle>;
@group(0) @binding(2) var<storage, read> positions: array<vec4<f32>>;
@group(0) @binding(3) var<uniform> job: Job;
@group(0) @binding(4) var<storage, read> rays: array<Ray>;
@group(0) @binding(5) var<storage, read_write> hits: array<Hit>;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let index = id.x + id.y * job.row;
    if index >= job.count {
        return;
    }
    let ray = rays[index];
    ray_time = ray.time;
    hits[index] = trace_within(ray.origin, ray.dir, ray.reach);
}
