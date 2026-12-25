//! A wgpu compute backend for [`render_core`].
//!
//! The kernel's mesh is already three flat buffers (nodes, triangles,
//! positions); [`Scene::upload`] hands them to the GPU as they are, and
//! `kernel.wgsl` walks them the way `render_core::Mesh::trace_within` does.
//! The CPU kernel is the reference: [`Tracer`] exists so the walk can be held
//! to it ray for ray before anything is shaded on top of it.
//!
//! GPU arithmetic is not `libm`'s, so the two agree to a tolerance, not to the
//! bit. A ray that grazes an edge can land on either neighbour.

use bytemuck::{Pod, Zeroable};
use render_core::{Frame, Gloss, Hit, Mesh, Ray, Sampling};
use wgpu::util::DeviceExt;

/// The buffers a host hands [`Film::render`] are wgpu's.
pub use wgpu;

/// The mesh walk, shared by every shader in this crate.
const KERNEL: &str = include_str!("kernel.wgsl");
const TRACE: &str = include_str!("trace.wgsl");

/// Invocations in one workgroup of `trace.wgsl`.
const GROUP: u32 = 64;
/// Workgroups along x before a long ray list spills into y. WebGPU's floor
/// for `maxComputeWorkgroupsPerDimension` is 65 535.
const GROUPS_ACROSS: u32 = 32_768;
/// What the shaders use for "no limit" (`FAR` in `kernel.wgsl`).
const FAR: f32 = 1e30;
/// `MISS` in `kernel.wgsl`.
const MISS: u32 = u32::MAX;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no GPU adapter: {0}")]
    Adapter(String),
    #[error("GPU device: {0}")]
    Device(String),
    #[error("reading back from the GPU: {0}")]
    Readback(String),
    #[error("{rays} rays is more than one dispatch can hold ({most})")]
    TooManyRays { rays: usize, most: u64 },
    #[error("the film shader does not compile: {0}")]
    Shader(String),
    #[error("a film needs a pixel, and at least one sample for each")]
    EmptyFilm,
}

/// A device and its queue.
pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
}

impl Gpu {
    /// The default adapter, with every limit it offers (a scene's buffers
    /// outgrow WebGPU's floor quickly).
    pub fn new() -> Result<Self, Error> {
        pollster::block_on(async {
            let instance = wgpu::Instance::default();
            let adapter = instance
                .request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    ..Default::default()
                })
                .await
                .map_err(|e| Error::Adapter(e.to_string()))?;
            let (device, queue) = adapter
                .request_device(&wgpu::DeviceDescriptor {
                    label: Some("render-gpu"),
                    required_limits: adapter.limits(),
                    ..Default::default()
                })
                .await
                .map_err(|e| Error::Device(e.to_string()))?;
            Ok(Self { device, queue })
        })
    }

    /// Share a device the host already owns.
    pub fn from_device(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        Self { device, queue }
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// A read-only storage buffer of four-float rows: what a host's shader
    /// declares as `array<vec4<f32>>`, or as an array of structs made of
    /// them. An empty table is given one zero row, since a binding cannot be
    /// empty.
    pub fn table(&self, label: &str, rows: &[[f32; 4]]) -> wgpu::Buffer {
        self.rows(label, rows, wgpu::BufferUsages::STORAGE)
    }

    /// A uniform buffer of four-float rows: a host shader's struct of
    /// `vec4<f32>` fields, in order.
    pub fn uniform(&self, label: &str, rows: &[[f32; 4]]) -> wgpu::Buffer {
        self.rows(label, rows, wgpu::BufferUsages::UNIFORM)
    }

    fn rows(&self, label: &str, rows: &[[f32; 4]], usage: wgpu::BufferUsages) -> wgpu::Buffer {
        let rows = if rows.is_empty() { &[[0.0; 4]] } else { rows };
        self.device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: bytemuck::cast_slice(rows),
                usage,
            })
    }
}

/// `Node` in `kernel.wgsl`; the same thirty-two bytes as `render_core::Node`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuNode {
    lo: [f32; 3],
    first: u32,
    hi: [f32; 3],
    count: u32,
}

/// `Triangle` in `kernel.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuTriangle {
    vertices: [u32; 3],
    material: u32,
    normals: [[f32; 4]; 3],
    swing: [[f32; 4]; 3],
}

/// `Ray` in `trace.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuRay {
    origin: [f32; 3],
    reach: f32,
    dir: [f32; 3],
    time: f32,
}

/// `Hit` in `kernel.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuHit {
    t: f32,
    triangle: u32,
    u: f32,
    v: f32,
}

/// `Job` in `trace.wgsl`, padded to a uniform's sixteen bytes.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuJob {
    count: u32,
    row: u32,
    pad: [u32; 2],
}

/// A mesh on the GPU: the kernel's three buffers.
pub struct Scene {
    nodes: wgpu::Buffer,
    triangles: wgpu::Buffer,
    positions: wgpu::Buffer,
}

impl Scene {
    /// Upload a mesh as it stands, with how it moves through the shutter if
    /// it does. After a refit, upload it again.
    pub fn upload(gpu: &Gpu, mesh: &Mesh) -> Self {
        let wide = |[x, y, z]: [f32; 3]| [x, y, z, 0.0];
        let still = [[0.0; 3]; 3];
        let nodes: Vec<GpuNode> = mesh
            .nodes()
            .iter()
            .map(|node| GpuNode {
                lo: node.lo,
                first: node.first,
                hi: node.hi,
                count: node.count,
            })
            .collect();
        let triangles: Vec<GpuTriangle> = mesh
            .triangles()
            .iter()
            .enumerate()
            .map(|(index, triangle)| GpuTriangle {
                vertices: triangle.vertices,
                material: triangle.material,
                normals: triangle.normals.map(wide),
                swing: mesh.swing().get(index).unwrap_or(&still).map(wide),
            })
            .collect();
        // Two rows to a vertex: where it is, and how far it drifts.
        let positions: Vec<[f32; 4]> = mesh
            .positions()
            .iter()
            .enumerate()
            .flat_map(|(index, place)| {
                let drift = mesh.drift().get(index).copied().unwrap_or([0.0; 3]);
                [wide(*place), wide(drift)]
            })
            .collect();
        Self {
            nodes: storage(gpu, "nodes", &nodes),
            triangles: storage(gpu, "triangles", &triangles),
            positions: storage(gpu, "positions", &positions),
        }
    }
}

fn storage<T: Pod>(gpu: &Gpu, label: &str, contents: &[T]) -> wgpu::Buffer {
    gpu.device
        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(label),
            contents: bytemuck::cast_slice(contents),
            usage: wgpu::BufferUsages::STORAGE,
        })
}

/// The mesh walk alone: rays in, nearest hits out.
pub struct Tracer {
    pipeline: wgpu::ComputePipeline,
}

impl Tracer {
    pub fn new(gpu: &Gpu) -> Self {
        let source = format!("{KERNEL}\n{TRACE}");
        let module = gpu
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("render-gpu trace"),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
        let pipeline = gpu
            .device
            .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("render-gpu trace"),
                layout: None,
                module: &module,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            });
        Self { pipeline }
    }

    /// The nearest triangle each ray meets before `reach`, in the order the
    /// rays were given: `Mesh::trace_within`, a whole list at a time.
    pub fn trace(
        &self,
        gpu: &Gpu,
        scene: &Scene,
        rays: &[Ray],
        reach: f32,
    ) -> Result<Vec<Option<Hit>>, Error> {
        if rays.is_empty() {
            return Ok(Vec::new());
        }
        let most = u64::from(GROUPS_ACROSS) * u64::from(GROUP) * 65_535;
        let count = u32::try_from(rays.len())
            .ok()
            .filter(|&count| u64::from(count) <= most)
            .ok_or(Error::TooManyRays {
                rays: rays.len(),
                most,
            })?;
        let groups_across = count.div_ceil(GROUP).min(GROUPS_ACROSS);
        let row = groups_across * GROUP;
        let groups_down = count.div_ceil(row);

        let reach = reach.min(FAR);
        let rays: Vec<GpuRay> = rays
            .iter()
            .map(|ray| GpuRay {
                origin: ray.origin,
                reach,
                dir: ray.dir,
                time: ray.time,
            })
            .collect();
        let rays = storage(gpu, "rays", &rays);
        let job = gpu
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("job"),
                contents: bytemuck::bytes_of(&GpuJob {
                    count,
                    row,
                    pad: [0; 2],
                }),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let size = u64::from(count) * size_of::<GpuHit>() as u64;
        let hits = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hits"),
            size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let read = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hits read"),
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let buffers = [
            (0, &scene.nodes),
            (1, &scene.triangles),
            (2, &scene.positions),
            (3, &job),
            (4, &rays),
            (5, &hits),
        ];
        let entries: Vec<wgpu::BindGroupEntry> = buffers
            .iter()
            .map(|(binding, buffer)| wgpu::BindGroupEntry {
                binding: *binding,
                resource: buffer.as_entire_binding(),
            })
            .collect();
        let bind_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("render-gpu trace"),
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &entries,
        });

        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("render-gpu trace"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("render-gpu trace"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(groups_across, groups_down, 1);
        }
        encoder.copy_buffer_to_buffer(&hits, 0, &read, 0, size);
        gpu.queue.submit([encoder.finish()]);

        let slice = read.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| Error::Readback(e.to_string()))?;
        let data = slice
            .get_mapped_range()
            .map_err(|e| Error::Readback(e.to_string()))?;
        let hits: &[GpuHit] = bytemuck::cast_slice(&data);
        Ok(hits
            .iter()
            .map(|hit| {
                (hit.triangle != MISS).then_some(Hit {
                    t: hit.t,
                    triangle: hit.triangle,
                    u: hit.u,
                    v: hit.v,
                })
            })
            .collect())
    }
}

/// `Film` in `film.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuFilm {
    width: u32,
    height: u32,
    first: u32,
    last: u32,
    seed: u32,
    least: u32,
    most: u32,
    noise: f32,
    source: u32,
    target: u32,
    pad: [u32; 2],
}

/// `Pixel` in `film.wgsl`: forty-eight bytes, the count padded to sixteen.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuPixel {
    sum: [f32; 4],
    squares: [f32; 4],
    count: u32,
    pad: [u32; 3],
}

/// `SETTLED` in `film.wgsl`.
const SETTLED: u32 = 0x8000_0000;
/// The side of one workgroup of `film.wgsl`.
const TILE: u32 = 8;
/// About how many pixels one dispatch covers. A frame goes to the GPU a band
/// of rows at a time, so no one command holds the device for long.
const BAND_PIXELS: u32 = 1 << 18;

/// A picture from [`Film::render`], and how much work it took.
pub struct Exposure {
    pub frame: Frame,
    /// Samples taken, over every pixel.
    pub samples: u64,
}

/// The accumulation loop and the path walk, with a host's shading.
///
/// `host` is WGSL giving the four functions `film.wgsl` and `transport.wgsl`
/// name (`host_shade`, `host_surface`, `host_environment`, `host_direct`) and
/// declaring its own bindings in `@group(1)`, numbered from zero with no
/// gaps. It may call anything in `kernel.wgsl` and `transport.wgsl`.
pub struct Film {
    /// The first pass: every pixel, by rows.
    pipeline: wgpu::ComputePipeline,
    /// Every later pass: the pixels the one before left waiting.
    resume: wgpu::ComputePipeline,
}

impl Film {
    pub fn new(gpu: &Gpu, host: &str) -> Result<Self, Error> {
        let source = format!(
            "{KERNEL}\n{}\n{}\n{}\n{host}",
            Gloss::wgsl(),
            include_str!("transport.wgsl"),
            include_str!("film.wgsl")
        );
        let scope = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = gpu
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("render-gpu film"),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
        let entry = |entry_point| {
            gpu.device
                .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some("render-gpu film"),
                    layout: None,
                    module: &module,
                    entry_point: Some(entry_point),
                    compilation_options: Default::default(),
                    cache: None,
                })
        };
        let (pipeline, resume) = (entry("main"), entry("resume"));
        match pollster::block_on(scope.pop()) {
            Some(error) => Err(Error::Shader(error.to_string())),
            None => Ok(Self { pipeline, resume }),
        }
    }

    /// Render a `width` by `height` frame of `scene`, each pixel taking the
    /// samples `sampling` says its grain needs. `host` holds the buffers the
    /// host's shader binds in `@group(1)`, in binding order.
    pub fn render(
        &self,
        gpu: &Gpu,
        scene: &Scene,
        host: &[&wgpu::Buffer],
        (width, height): (u32, u32),
        sampling: Sampling,
        seed: u32,
    ) -> Result<Exposure, Error> {
        if width == 0 || height == 0 || sampling.least == 0 || sampling.most < sampling.least {
            return Err(Error::EmptyFilm);
        }
        let count = u64::from(width) * u64::from(height);
        let size = count * size_of::<GpuPixel>() as u64;
        // A new buffer is all zeroes: no samples, nothing settled.
        let pixels = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pixels"),
            size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let film = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("film"),
            size: size_of::<GpuFilm>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let pixel_count = u32::try_from(count).map_err(|_| Error::EmptyFilm)?;
        // One counter, then two lists a frame long: a pass reads one and
        // writes the other.
        let lists = [1, 1 + pixel_count];
        let waiting = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("waiting"),
            size: (1 + 2 * count) * size_of::<u32>() as u64,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let kernel = [
            &scene.nodes,
            &scene.triangles,
            &scene.positions,
            &film,
            &pixels,
            &waiting,
        ];
        // One dispatch: the film's settings for it, then the pass itself.
        let dispatch = |pipeline: &wgpu::ComputePipeline, settings: GpuFilm, groups: (u32, u32)| {
            gpu.queue
                .write_buffer(&film, 0, bytemuck::bytes_of(&settings));
            let mut encoder = gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("render-gpu film"),
                });
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("render-gpu film"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &bind(gpu, pipeline, 0, &kernel), &[]);
                pass.set_bind_group(1, &bind(gpu, pipeline, 1, host), &[]);
                pass.dispatch_workgroups(groups.0, groups.1, 1);
            }
            gpu.queue.submit([encoder.finish()]);
        };
        let settings = GpuFilm {
            width,
            height,
            first: 0,
            last: 0,
            seed,
            least: sampling.least,
            most: sampling.most,
            noise: sampling.noise,
            source: lists[0],
            target: lists[0],
            pad: [0; 2],
        };

        // The first pass: every pixel, a band of rows per dispatch.
        let band = (BAND_PIXELS / width).max(1).next_multiple_of(TILE);
        for first in (0..height).step_by(band as usize) {
            let rows = band.min(height - first);
            dispatch(
                &self.pipeline,
                GpuFilm { first, ..settings },
                (width.div_ceil(TILE), rows.div_ceil(TILE)),
            );
        }
        // Every later pass: the pixels the last one left waiting.
        let passes = sampling.most.div_ceil(sampling.least);
        for pass in 1..passes {
            let left = read_word(gpu, &waiting)?;
            if left == 0 {
                break;
            }
            gpu.queue
                .write_buffer(&waiting, 0, bytemuck::bytes_of(&0u32));
            let source = lists[(pass as usize + 1) % 2];
            let target = lists[pass as usize % 2];
            for first in (0..left).step_by(BAND_PIXELS as usize) {
                let last = left.min(first + BAND_PIXELS);
                dispatch(
                    &self.resume,
                    GpuFilm {
                        first,
                        last,
                        source,
                        target,
                        ..settings
                    },
                    ((last - first).div_ceil(GROUP), 1),
                );
            }
        }

        let read = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pixels read"),
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("render-gpu film read"),
            });
        encoder.copy_buffer_to_buffer(&pixels, 0, &read, 0, size);
        gpu.queue.submit([encoder.finish()]);
        let slice = read.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| Error::Readback(e.to_string()))?;
        let data = slice
            .get_mapped_range()
            .map_err(|e| Error::Readback(e.to_string()))?;
        let pixels: &[GpuPixel] = bytemuck::cast_slice(&data);

        let mut frame = Frame::new(width, height);
        let mut samples = 0u64;
        for ((pixel, linear), coverage) in pixels
            .iter()
            .zip(&mut frame.linear)
            .zip(&mut frame.coverage)
        {
            let taken = pixel.count & !SETTLED;
            samples += u64::from(taken);
            let inverse = 1.0 / taken as f32;
            *linear = [
                pixel.sum[0] * inverse,
                pixel.sum[1] * inverse,
                pixel.sum[2] * inverse,
            ];
            *coverage = pixel.sum[3] * inverse;
        }
        Ok(Exposure { frame, samples })
    }
}

/// The first word of `buffer`, read back once everything queued has run.
fn read_word(gpu: &Gpu, buffer: &wgpu::Buffer) -> Result<u32, Error> {
    let size = size_of::<u32>() as u64;
    let read = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("word read"),
        size,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("render-gpu word read"),
        });
    encoder.copy_buffer_to_buffer(buffer, 0, &read, 0, size);
    gpu.queue.submit([encoder.finish()]);
    let slice = read.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|e| Error::Readback(e.to_string()))?;
    let data = slice
        .get_mapped_range()
        .map_err(|e| Error::Readback(e.to_string()))?;
    Ok(bytemuck::pod_read_unaligned(&data))
}

/// A host's own compute pass over the mesh: a bake, say, that writes one of
/// the host's tables for the film to read.
///
/// `host` is WGSL with an entry point
/// `@compute @workgroup_size(64) fn main(@builtin(global_invocation_id) id: vec3<u32>)`
/// and its own bindings in `@group(1)`, numbered from zero with no gaps. It
/// may call anything in `kernel.wgsl` and `transport.wgsl`, so it must give
/// the three host functions `transport.wgsl` names, as a film's host does.
/// `pass_index(id)` is which item an invocation is; the host checks it
/// against its own count, since a dispatch is a whole number of workgroups.
pub struct Pass {
    pipeline: wgpu::ComputePipeline,
}

impl Pass {
    pub fn new(gpu: &Gpu, host: &str) -> Result<Self, Error> {
        let row = GROUPS_ACROSS * GROUP;
        let source = format!(
            "{KERNEL}\n{}\n{}\n\
             const PASS_ROW: u32 = {row}u;\n\
             fn pass_index(id: vec3<u32>) -> u32 {{ return id.x + id.y * PASS_ROW; }}\n\
             {host}",
            Gloss::wgsl(),
            include_str!("transport.wgsl"),
        );
        let scope = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = gpu
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("render-gpu pass"),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
        let pipeline = gpu
            .device
            .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("render-gpu pass"),
                layout: None,
                module: &module,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            });
        match pollster::block_on(scope.pop()) {
            Some(error) => Err(Error::Shader(error.to_string())),
            None => Ok(Self { pipeline }),
        }
    }

    /// Run the pass over `count` items. `host` holds the buffers the host's
    /// shader binds in `@group(1)`, in binding order. The work is queued
    /// behind whatever was submitted before it, and ahead of what follows.
    pub fn run(&self, gpu: &Gpu, scene: &Scene, host: &[&wgpu::Buffer], count: u32) {
        if count == 0 {
            return;
        }
        let mesh = [&scene.nodes, &scene.triangles, &scene.positions];
        let mesh_group = bind(gpu, &self.pipeline, 0, &mesh);
        let host_group = bind(gpu, &self.pipeline, 1, host);
        let groups_across = count.div_ceil(GROUP).min(GROUPS_ACROSS);
        let groups_down = count.div_ceil(groups_across * GROUP);
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("render-gpu pass"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("render-gpu pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &mesh_group, &[]);
            pass.set_bind_group(1, &host_group, &[]);
            pass.dispatch_workgroups(groups_across, groups_down, 1);
        }
        gpu.queue.submit([encoder.finish()]);
    }
}

/// Every buffer in `buffers`, whole, bound in order to one of a pipeline's
/// groups.
fn bind(
    gpu: &Gpu,
    pipeline: &wgpu::ComputePipeline,
    group: u32,
    buffers: &[&wgpu::Buffer],
) -> wgpu::BindGroup {
    let entries: Vec<wgpu::BindGroupEntry> = buffers
        .iter()
        .zip(0u32..)
        .map(|(buffer, binding)| wgpu::BindGroupEntry {
            binding,
            resource: buffer.as_entire_binding(),
        })
        .collect();
    gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("render-gpu"),
        layout: &pipeline.get_bind_group_layout(group),
        entries: &entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use render_core::MeshOptions;

    /// A rippled sheet over a flat floor, so rays meet near and far surfaces
    /// and plenty of them graze.
    fn rippled_sheet() -> Mesh {
        const SIDE: usize = 48;
        let mut positions = Vec::new();
        let mut triangles = Vec::new();
        for (layer, lift) in [(0u32, 0.0f32), (1, 1.0)] {
            let base = positions.len() as u32;
            for y in 0..=SIDE {
                for x in 0..=SIDE {
                    let (fx, fy) = (x as f32 / SIDE as f32, y as f32 / SIDE as f32);
                    let ripple = if layer == 1 {
                        0.2 * ((fx * 9.0).sin() * (fy * 7.0).cos())
                    } else {
                        0.0
                    };
                    positions.push([fx * 4.0 - 2.0, fy * 4.0 - 2.0, lift + ripple]);
                }
            }
            for y in 0..SIDE {
                for x in 0..SIDE {
                    // The upper sheet is a checkerboard of holes, so some rays
                    // pass through to the floor.
                    if layer == 1 && (x / 4 + y / 4) % 2 == 0 {
                        continue;
                    }
                    let corner = base + (y * (SIDE + 1) + x) as u32;
                    let across = corner + 1;
                    let up = corner + SIDE as u32 + 1;
                    triangles.push([corner, across, up]);
                    triangles.push([across, up + 1, up]);
                }
            }
        }
        // The floor's triangles come first: material 1 below, 0 above.
        let floor = SIDE * SIDE * 2;
        let materials: Vec<u32> = (0..triangles.len())
            .map(|index| u32::from(index < floor))
            .collect();
        Mesh::build(&positions, &triangles, &materials, MeshOptions::default()).unwrap()
    }

    /// A unit-interval value from a counter, the same on every run.
    fn unit(seed: u32) -> f32 {
        let mut x = seed.wrapping_mul(0x9E37_79B9) ^ 0x85EB_CA6B;
        x ^= x >> 16;
        x = x.wrapping_mul(0x7FEB_352D);
        x ^= x >> 15;
        x = x.wrapping_mul(0x846C_A68B);
        x ^= x >> 16;
        (x >> 8) as f32 / (1u32 << 24) as f32
    }

    fn rays(count: u32) -> Vec<Ray> {
        (0..count)
            .map(|index| {
                let at = |k: u32| unit(index * 6 + k) * 2.0 - 1.0;
                let origin = [at(0) * 3.0, at(1) * 3.0, 2.0 + at(2)];
                let target = [at(3) * 2.5, at(4) * 2.5, at(5) * 0.5];
                let d = [
                    target[0] - origin[0],
                    target[1] - origin[1],
                    target[2] - origin[2],
                ];
                let length = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
                Ray::new(origin, d.map(|k| k / length))
            })
            .collect()
    }

    #[test]
    fn the_gpu_walk_meets_what_the_cpu_walk_meets() {
        let Ok(gpu) = Gpu::new() else {
            eprintln!("skip: no wgpu adapter");
            return;
        };
        let mesh = rippled_sheet();
        let scene = Scene::upload(&gpu, &mesh);
        let rays = rays(20_000);
        let found = Tracer::new(&gpu)
            .trace(&gpu, &scene, &rays, f32::INFINITY)
            .unwrap();
        assert_eq!(found.len(), rays.len());

        let (mut met, mut same_triangle) = (0, 0);
        for (ray, gpu_hit) in rays.iter().zip(&found) {
            match (mesh.trace(*ray), gpu_hit) {
                (None, None) => {}
                (Some(cpu), Some(gpu)) => {
                    met += 1;
                    assert!(
                        (cpu.t - gpu.t).abs() <= 1e-4 * cpu.t.max(1.0),
                        "distance {} on the CPU, {} on the GPU",
                        cpu.t,
                        gpu.t
                    );
                    if cpu.triangle == gpu.triangle {
                        same_triangle += 1;
                        assert!((cpu.u - gpu.u).abs() <= 1e-3 && (cpu.v - gpu.v).abs() <= 1e-3);
                    }
                }
                (cpu, gpu) => panic!("the CPU found {cpu:?} and the GPU found {gpu:?}"),
            }
        }
        // The scene is in view of most rays, and a different triangle at the
        // same distance is a shared edge, which should be rare.
        assert!(met > rays.len() / 2, "only {met} rays met the mesh");
        assert!(
            same_triangle * 1000 >= met * 999,
            "{same_triangle} of {met} hits named the same triangle"
        );
    }

    #[test]
    fn a_reach_cuts_the_gpu_walk_short() {
        let Ok(gpu) = Gpu::new() else {
            eprintln!("skip: no wgpu adapter");
            return;
        };
        let mesh = rippled_sheet();
        let scene = Scene::upload(&gpu, &mesh);
        let down = Ray::new([0.01, 0.02, 5.0], [0.0, 0.0, -1.0]);
        let cpu = mesh.trace(down).unwrap();
        let tracer = Tracer::new(&gpu);
        let short = tracer.trace(&gpu, &scene, &[down], cpu.t - 0.1).unwrap();
        let long = tracer.trace(&gpu, &scene, &[down], cpu.t + 0.1).unwrap();
        assert!(short[0].is_none());
        assert!((long[0].unwrap().t - cpu.t).abs() < 1e-4);
    }

    /// A host for the film test: a sky that brightens upward, one shadowed
    /// sun, a rough sheet over a glossy coated floor. `cpu_shade` below is
    /// the same host on the CPU kernel.
    const HOST: &str = r"
        struct Light { sun: vec4<f32> }
        @group(1) @binding(0) var<uniform> light: Light;

        fn sky(dir: vec3<f32>) -> vec3<f32> {
            let up = clamp(dir.z * 0.5 + 0.5, 0.0, 1.0);
            return mix(vec3<f32>(0.2, 0.25, 0.2), vec3<f32>(0.4, 0.6, 1.0), up);
        }

        fn host_surface(point: ShadePoint) -> Opaque {
            if point.material == 1u {
                var floor = paint(vec3<f32>(0.3, 0.5, 0.3), 0.3);
                floor.coat = 0.5;
                return floor;
            }
            return paint(vec3<f32>(0.6, 0.5, 0.4), 0.7);
        }

        fn host_environment(origin: vec3<f32>, dir: vec3<f32>, blur: f32) -> vec3<f32> {
            return sky(dir);
        }

        fn host_direct(point: ShadePoint, normal: vec3<f32>) -> Arriving {
            var arriving = Arriving(vec3<f32>(0.5), vec3<f32>(0.0), light.sun.xyz);
            let cosine = max(dot(normal, light.sun.xyz), 0.0);
            let origin = point.position + normal * SURFACE_EPS;
            if cosine > 0.0 && !meets(origin, light.sun.xyz, FAR) {
                arriving.beam = vec3<f32>(light.sun.w * cosine);
                arriving.irradiance += arriving.beam;
            }
            return arriving;
        }

        fn host_shade(x: u32, y: u32) -> vec4<f32> {
            let u = (f32(x) + sample_at(0u)) / f32(film.width);
            let v = (f32(y) + sample_at(1u)) / f32(film.height);
            let origin = vec3<f32>(u * 5.0 - 2.5, 2.5 - v * 5.0, 5.0);
            let dir = unit(vec3<f32>(0.1, 0.05, -1.0));
            let hit = trace_within(origin, dir, FAR);
            if hit.triangle == MISS {
                return vec4<f32>(sky(dir), 0.0);
            }
            let scatter = vec3<f32>(sample_at(9u), sample_at(10u), sample_at(11u));
            return vec4<f32>(transport(dir, hit, scatter), 1.0);
        }
    ";

    const SUN: [f32; 4] = [0.48, 0.36, 0.8, 3.0];
    const SIZE: u32 = 96;

    fn cpu_sky(dir: [f32; 3]) -> [f32; 3] {
        let up = (dir[2] * 0.5 + 0.5).clamp(0.0, 1.0);
        let (low, high) = ([0.2, 0.25, 0.2], [0.4, 0.6, 1.0]);
        [0, 1, 2].map(|k| low[k] + (high[k] - low[k]) * up)
    }

    fn cpu_shade(
        mesh: &Mesh,
        x: u32,
        y: u32,
        samples: &render_core::Samples,
    ) -> render_core::Shade {
        use render_core::{Opaque, Shade, Surface, SURFACE_EPS};
        let sun = [SUN[0], SUN[1], SUN[2]];
        let u = (x as f32 + samples.at(0)) / SIZE as f32;
        let v = (y as f32 + samples.at(1)) / SIZE as f32;
        let length = (0.1f32 * 0.1 + 0.05 * 0.05 + 1.0).sqrt();
        let ray = Ray::new(
            [u * 5.0 - 2.5, 2.5 - v * 5.0, 5.0],
            [0.1 / length, 0.05 / length, -1.0 / length],
        );
        let Some(hit) = mesh.trace(ray) else {
            return Shade {
                radiance: cpu_sky(ray.dir),
                coverage: 0.0,
            };
        };
        Shade::hit(render_core::transport_scattered(
            mesh,
            ray,
            Some(hit),
            &|point| {
                if point.material == 1 {
                    Surface::Opaque(Opaque::paint([0.3, 0.5, 0.3], 0.3).with_coat(0.5))
                } else {
                    Surface::paint([0.6, 0.5, 0.4], 0.7)
                }
            },
            &|bounce, _| cpu_sky(bounce.dir),
            &|point, normal| {
                let cosine =
                    (normal[0] * sun[0] + normal[1] * sun[1] + normal[2] * sun[2]).max(0.0);
                let origin = [0, 1, 2].map(|k| point.position[k] + normal[k] * SURFACE_EPS);
                let lit = cosine > 0.0 && mesh.trace(Ray::new(origin, sun)).is_none();
                let beam = [if lit { SUN[3] * cosine } else { 0.0 }; 3];
                render_core::Arriving {
                    irradiance: beam.map(|channel| 0.5 + channel),
                    beam,
                    toward: sun,
                }
            },
            render_core::Budget::default(),
            render_core::Scatter([samples.at(9), samples.at(10), samples.at(11)]),
        ))
    }

    fn cpu_frame(mesh: &Mesh, sampling: Sampling) -> Frame {
        let mut frame = Frame::new(SIZE, SIZE);
        render_core::render_rows_sampled_into(
            &mut frame.linear,
            &mut frame.coverage,
            SIZE,
            0,
            sampling,
            7,
            |x, y, samples| cpu_shade(mesh, x, y, samples),
        );
        frame
    }

    /// The mean difference per channel, and the share of pixels whose worst
    /// channel is more than `step` apart.
    fn apart(a: &Frame, b: &Frame, step: f32) -> (f32, f32) {
        let (mut sum, mut far) = (0.0f64, 0usize);
        for (p, q) in a.linear.iter().zip(&b.linear) {
            let worst = (0..3).map(|k| (p[k] - q[k]).abs()).fold(0.0, f32::max);
            sum += (0..3).map(|k| f64::from((p[k] - q[k]).abs())).sum::<f64>() / 3.0;
            far += usize::from(worst > step);
        }
        let count = a.linear.len() as f64;
        ((sum / count) as f32, (far as f64 / count) as f32)
    }

    #[test]
    fn the_gpu_film_is_the_cpu_film() {
        let Ok(gpu) = Gpu::new() else {
            eprintln!("skip: no wgpu adapter");
            return;
        };
        let mesh = rippled_sheet();
        let scene = Scene::upload(&gpu, &mesh);
        let film = Film::new(&gpu, HOST).unwrap();
        let light = gpu.uniform("light", &[SUN]);
        let sampling = Sampling::fixed(16);
        let shot = film
            .render(&gpu, &scene, &[&light], (SIZE, SIZE), sampling, 7)
            .unwrap();
        assert_eq!(shot.samples, u64::from(SIZE * SIZE) * 16);

        let reference = cpu_frame(&mesh, sampling);
        let brightest = reference
            .linear
            .iter()
            .flatten()
            .fold(0.0f32, |most, value| most.max(*value));
        assert!(brightest > 0.5, "the reference frame is dark: {brightest}");
        // The two agree except where one sample of sixteen fell the other
        // side of an edge or a shadow line.
        let (mean, far) = apart(&shot.frame, &reference, 0.02);
        assert!(mean < 1e-3, "mean difference {mean}");
        assert!(far < 0.01, "{far} of the pixels differ by more than 0.02");
        for (gpu, cpu) in shot.frame.coverage.iter().zip(&reference.coverage) {
            assert!((gpu - cpu).abs() <= 1.0 / 16.0 + 1e-6);
        }
    }

    #[test]
    fn a_settled_gpu_pixel_stops_as_the_cpu_one_does() {
        let Ok(gpu) = Gpu::new() else {
            eprintln!("skip: no wgpu adapter");
            return;
        };
        let mesh = rippled_sheet();
        let scene = Scene::upload(&gpu, &mesh);
        let film = Film::new(&gpu, HOST).unwrap();
        let light = gpu.uniform("light", &[SUN]);
        let sampling = Sampling {
            least: 4,
            most: 32,
            noise: 0.02,
        };
        let shot = film
            .render(&gpu, &scene, &[&light], (SIZE, SIZE), sampling, 7)
            .unwrap();
        let pixels = u64::from(SIZE * SIZE);
        assert!(shot.samples >= pixels * 4);
        assert!(
            shot.samples < pixels * 16,
            "{} samples over {pixels} pixels: nothing settled early",
            shot.samples
        );
        let (mean, _) = apart(&shot.frame, &cpu_frame(&mesh, sampling), 0.02);
        assert!(mean < 3e-3, "mean difference {mean}");
    }

    #[test]
    fn a_host_shader_that_does_not_compile_is_an_error() {
        let Ok(gpu) = Gpu::new() else {
            eprintln!("skip: no wgpu adapter");
            return;
        };
        assert!(matches!(
            Film::new(&gpu, "fn host_shade() -> f32 { return nothing; }"),
            Err(Error::Shader(_))
        ));
    }

    #[test]
    fn a_moving_mesh_is_met_on_the_gpu_where_it_is_at_the_rays_time() {
        let Ok(gpu) = Gpu::new() else {
            eprintln!("skip: no wgpu adapter");
            return;
        };
        let mut mesh = rippled_sheet();
        let opening = mesh.positions().to_vec();
        let closing: Vec<_> = opening.iter().map(|&[x, y, z]| [x, y, z + 0.6]).collect();
        let normals: Vec<_> = mesh.triangles().iter().map(|t| t.normals).collect();
        mesh.refit_moving(
            render_core::Pose {
                positions: &opening,
                normals: &normals,
            },
            render_core::Pose {
                positions: &closing,
                normals: &normals,
            },
        )
        .unwrap();
        let scene = Scene::upload(&gpu, &mesh);
        let rays: Vec<Ray> = rays(4_000)
            .into_iter()
            .zip(0u32..)
            .map(|(ray, index)| ray.at_time(unit(index ^ 0x5EED)))
            .collect();
        let found = Tracer::new(&gpu)
            .trace(&gpu, &scene, &rays, f32::INFINITY)
            .unwrap();
        let mut met = 0;
        for (ray, gpu_hit) in rays.iter().zip(&found) {
            match (mesh.trace(*ray), gpu_hit) {
                (None, None) => {}
                (Some(cpu), Some(gpu)) => {
                    met += 1;
                    assert!(
                        (cpu.t - gpu.t).abs() <= 1e-4 * cpu.t.max(1.0),
                        "at time {}: {} on the CPU, {} on the GPU",
                        ray.time,
                        cpu.t,
                        gpu.t
                    );
                }
                (cpu, gpu) => panic!("the CPU found {cpu:?} and the GPU found {gpu:?}"),
            }
        }
        assert!(met > rays.len() / 2, "only {met} rays met the mesh");
        // The sheet has risen 0.6 by the time the shutter closes, so a ray
        // straight down meets it that much sooner.
        let down = |time: f32| Ray::new([0.26, 0.0, 5.0], [0.0, 0.0, -1.0]).at_time(time);
        let ends = Tracer::new(&gpu)
            .trace(&gpu, &scene, &[down(0.0), down(1.0)], f32::INFINITY)
            .unwrap();
        let (early, late) = (ends[0].unwrap().t, ends[1].unwrap().t);
        assert!(
            early - late > 0.3,
            "{early} as it opens, {late} as it closes"
        );
    }
}
