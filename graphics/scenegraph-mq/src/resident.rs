//! GPU-resident geometry for a look's fragment-lit frame.
//!
//! macroquad's `draw_mesh` copies every vertex into one shared batch buffer
//! and re-uploads it on every flush, so a draw list re-crossed to the GPU
//! whole on every pass of every frame — measured on a lab-gen room (244k
//! vertices, a mirror pass and the scene pass) as 10–15 ms of the frame, for
//! geometry that only changes when the scene is re-flattened. Here each
//! plan draw is uploaded once into its own immutable vertex and index buffer,
//! keyed by [`scenegraph::DrawList::geometry`], and a frame only sets
//! uniforms and issues draws through raw miniquad pipelines built from the
//! same shader sources the macroquad materials use.
//!
//! The order, programs and uniforms are the look's own (`draw_order`,
//! `LitValues`), so the picture is the macroquad path's; only how the
//! vertices reach the GPU changes.

use std::collections::HashMap;

use macroquad::miniquad::{
    BufferId, BufferLayout, BufferSource, BufferType, BufferUsage, FilterMode, MipmapFilterMode,
    PassAction, Pipeline, RenderPass, RenderingBackend, ShaderMeta, ShaderSource, TextureId,
    TextureWrap, UniformBlockLayout, UniformDesc, UniformType, VertexAttribute, VertexFormat,
};

use super::{lit_uniforms, msdf_look_uniforms, pipeline, Plan, SubmitStats};
use super::{LIT_FRAGMENT, LIT_VERTEX, MSDF_LOOK_FRAGMENT, VERTEX};

/// The raw pipelines: the fragment-lit program (opaque and translucent share
/// one pipeline — see `translucent_pipeline`) and the MSDF label program.
#[derive(Clone, Copy)]
pub(crate) struct Programs {
    pub lit: Pipeline,
    pub msdf: Pipeline,
    /// Bound where a program samples nothing: an untextured draw, and the
    /// reflection slot outside the main pass.
    pub white: TextureId,
    /// The wear's noise (`super::grain_pixels`), repeating.
    pub grain: TextureId,
}

/// The vertex layout macroquad's own pipelines use, so a [`super::Vertex`]
/// slice uploads as is.
fn attributes() -> [VertexAttribute; 4] {
    [
        VertexAttribute::new("position", VertexFormat::Float3),
        VertexAttribute::new("texcoord", VertexFormat::Float2),
        VertexAttribute::new("color0", VertexFormat::Byte4),
        VertexAttribute::new("normal", VertexFormat::Float4),
    ]
}

/// Every program's leading uniforms, as macroquad declares them.
fn camera_uniforms() -> Vec<UniformDesc> {
    vec![
        UniformDesc::new("Projection", UniformType::Mat4),
        UniformDesc::new("Model", UniformType::Mat4),
    ]
}

impl Programs {
    /// `None` where a program will not build (a non-GL backend): the look
    /// falls back to the macroquad path.
    pub fn build(ctx: &mut dyn RenderingBackend) -> Option<Self> {
        let mut make = |vertex: &str, fragment: &str, images: &[&str], extra: Vec<UniformDesc>| {
            let mut uniforms = camera_uniforms();
            uniforms.extend(extra);
            let shader = ctx.new_shader(
                ShaderSource::Glsl { vertex, fragment },
                ShaderMeta {
                    uniforms: UniformBlockLayout { uniforms },
                    images: images.iter().map(|s| s.to_string()).collect(),
                },
            );
            match shader {
                Ok(shader) => Some(ctx.new_pipeline(
                    &[BufferLayout::default()],
                    &attributes(),
                    shader,
                    pipeline(),
                )),
                Err(e) => {
                    macroquad::logging::warn!("scenegraph mq resident program: {:?}", e);
                    None
                }
            }
        };
        let lit = make(
            LIT_VERTEX,
            LIT_FRAGMENT,
            &["Texture", "Reflection", "ShadowMap", "Grain"],
            lit_uniforms(),
        )?;
        let msdf = make(
            VERTEX,
            MSDF_LOOK_FRAGMENT,
            &["Texture"],
            msdf_look_uniforms(),
        )?;
        let white = ctx.new_texture_from_rgba8(1, 1, &[255; 4]);
        let grain = ctx.new_texture_from_rgba8(
            super::GRAIN_SIDE,
            super::GRAIN_SIDE,
            &super::grain_pixels(),
        );
        ctx.texture_set_filter(grain, FilterMode::Linear, MipmapFilterMode::None);
        ctx.texture_set_wrap(grain, TextureWrap::Repeat, TextureWrap::Repeat);
        Some(Programs {
            lit,
            msdf,
            white,
            grain,
        })
    }
}

/// One plan draw, on the GPU: `count` indices from `first` of its buffers.
pub(crate) struct Draw {
    pub name: String,
    pub key: Option<String>,
    pub sdf: bool,
    pub translucent: bool,
    /// Casts a spot's shadow: opaque, lit, not a label.
    pub casts: bool,
    pub vertices: BufferId,
    pub indices: BufferId,
    pub first: i32,
    pub count: i32,
    /// This draw's own bounding box, for leaving it out of a pass that
    /// cannot see it.
    pub bounds: Bounds,
    /// A translucent draw's indices as its page holds them, for writing the
    /// frame's sorted ones out back to back. Empty for an opaque draw.
    pub sorted_by_frame: Vec<u16>,
}

impl Draw {
    /// `d` as it was placed: at `first` of a page's `buffers`, whose
    /// `indices` are given.
    fn placed(
        d: &super::PlanDraw,
        (vertices, indices): (BufferId, BufferId),
        first: i32,
        page: &[u16],
    ) -> Self {
        let translucent = super::translucent(d);
        let range = first as usize..first as usize + d.indices.len();
        Draw {
            name: d.name.clone(),
            key: d.key.clone(),
            sdf: d.sdf,
            translucent,
            casts: casts(d),
            vertices,
            indices,
            first,
            count: d.indices.len() as i32,
            bounds: super::bounds(std::iter::once(d)),
            sorted_by_frame: if translucent {
                page[range].to_vec()
            } else {
                Vec::new()
            },
        }
    }
}

/// One GL draw call: a run of plan draws that follow each other in the
/// frame's order, share a program, a vertex page and a texture, and whose
/// indices lie back to back. One call draws its triangles in index order, so
/// a run's picture is its draws' one after another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Call {
    pub sdf: bool,
    pub vertices: BufferId,
    pub indices: BufferId,
    pub texture: TextureId,
    pub first: i32,
    pub count: i32,
}

/// Append a call, or lengthen the last one when this continues it.
pub(crate) fn join(calls: &mut Vec<Call>, next: Call) {
    if next.count == 0 {
        return;
    }
    if let Some(last) = calls.last_mut() {
        let same = last.sdf == next.sdf
            && last.vertices == next.vertices
            && last.indices == next.indices
            && last.texture == next.texture;
        if same && last.first + last.count == next.first {
            last.count += next.count;
            return;
        }
    }
    calls.push(next);
}

/// A frame's sorted translucent draws, one index stream in drawing order:
/// draws that follow each other and share a page and a texture are one call,
/// whatever order the sort put them in.
#[derive(Default)]
pub(crate) struct Sorted {
    /// The stream's buffer and how many indices it holds.
    buffer: Option<(BufferId, usize)>,
    stream: Vec<u16>,
    pub calls: Vec<Call>,
}

impl Sorted {
    /// Write out `draws`, in drawing order, each with its texture.
    pub fn upload(&mut self, ctx: &mut dyn RenderingBackend, draws: &[(&Draw, TextureId)]) {
        self.stream.clear();
        self.calls.clear();
        let total: usize = draws.iter().map(|(d, _)| d.sorted_by_frame.len()).sum();
        if total == 0 {
            return;
        }
        let buffer = match self.buffer {
            Some((buffer, room)) if room >= total => buffer,
            old => {
                if let Some((old, _)) = old {
                    ctx.delete_buffer(old);
                }
                let room = total.next_power_of_two().max(2048);
                let buffer = ctx.new_buffer(
                    BufferType::IndexBuffer,
                    BufferUsage::Stream,
                    BufferSource::empty::<u16>(room),
                );
                self.buffer = Some((buffer, room));
                buffer
            }
        };
        for (d, texture) in draws {
            join(
                &mut self.calls,
                Call {
                    sdf: d.sdf,
                    vertices: d.vertices,
                    indices: buffer,
                    texture: *texture,
                    first: self.stream.len() as i32,
                    count: d.sorted_by_frame.len() as i32,
                },
            );
            self.stream.extend_from_slice(&d.sorted_by_frame);
        }
        ctx.buffer_update(buffer, BufferSource::slice(&self.stream));
    }

    pub fn release(self, ctx: &mut dyn RenderingBackend) {
        if let Some((buffer, _)) = self.buffer {
            ctx.delete_buffer(buffer);
        }
    }
}

/// Whether a box is wholly past one side of `matrix`'s view, so nothing in
/// it lands on a pixel. Each side is a half-space of clip coordinates, which
/// stays true of a box reaching behind the eye. The sides are taken a little
/// wide: a wrong "outside" would drop an edge pixel, a wrong "inside" costs
/// a draw.
pub(crate) fn outside((lo, hi): &Bounds, matrix: &macroquad::math::Mat4) -> bool {
    const WIDE: f32 = 1.01;
    let corners: [macroquad::math::Vec4; 8] = std::array::from_fn(|i| {
        let pick = |axis: usize| {
            if i >> axis & 1 == 0 {
                lo[axis]
            } else {
                hi[axis]
            }
        };
        *matrix * macroquad::math::vec4(pick(0), pick(1), pick(2), 1.0)
    });
    corners.iter().all(|c| c.x < -WIDE * c.w)
        || corners.iter().all(|c| c.x > WIDE * c.w)
        || corners.iter().all(|c| c.y < -WIDE * c.w)
        || corners.iter().all(|c| c.y > WIDE * c.w)
}

/// The furthest a box reaches along `normal`.
pub(crate) fn reach((lo, hi): &Bounds, normal: [f32; 3]) -> f32 {
    (0..3)
        .map(|axis| (lo[axis] * normal[axis]).max(hi[axis] * normal[axis]))
        .sum()
}

/// Whether a plan draw casts shadows: opaque, lit (the fragment plan's
/// normal `w`), and not a label.
fn casts(d: &super::PlanDraw) -> bool {
    !d.sdf && !super::translucent(d) && d.vertices.iter().any(|v| v.normal.w > 0.5)
}

/// A node's bounding box, `(lo, hi)`, for the translucent sort.
pub(crate) type Bounds = ([f32; 3], [f32; 3]);

/// Each node's bounding box over all of its draws.
fn node_boxes(plan: &Plan) -> HashMap<String, Bounds> {
    let mut boxes: HashMap<String, Bounds> = HashMap::new();
    for d in &plan.draws {
        let (lo, hi) = super::bounds(std::iter::once(d));
        match boxes.get_mut(&d.name) {
            Some((blo, bhi)) => {
                for axis in 0..3 {
                    blo[axis] = blo[axis].min(lo[axis]);
                    bhi[axis] = bhi[axis].max(hi[axis]);
                }
            }
            None => {
                boxes.insert(d.name.clone(), (lo, hi));
            }
        }
    }
    boxes
}

/// A draw list's plan, uploaded, its draws packed into as few pages as the
/// `u16` indices allow so that neighbours can share a draw call ([`join`]).
pub(crate) struct Resident {
    /// The [`scenegraph::DrawList::geometry`] it was uploaded from.
    pub geometry: u64,
    pages: Vec<(BufferId, BufferId)>,
    pub draws: Vec<Draw>,
    /// Each node's bounding box over all of its draws, for the translucent
    /// sort.
    pub boxes: HashMap<String, Bounds>,
    /// What one pass submits (`phases` and `passes` are the frame's).
    pub stats: SubmitStats,
}

impl Resident {
    pub fn upload(ctx: &mut dyn RenderingBackend, geometry: u64, plan: &Plan) -> Self {
        let boxes = node_boxes(plan);
        let (packed, placed) = pack(&plan.draws, PAGE_VERTICES);
        let pages: Vec<(BufferId, BufferId)> = packed
            .iter()
            .map(|(vertices, indices)| {
                (
                    ctx.new_buffer(
                        BufferType::VertexBuffer,
                        BufferUsage::Immutable,
                        BufferSource::slice(vertices),
                    ),
                    ctx.new_buffer(
                        BufferType::IndexBuffer,
                        BufferUsage::Immutable,
                        BufferSource::slice(indices),
                    ),
                )
            })
            .collect();
        let draws = placed
            .into_iter()
            .zip(&plan.draws)
            .map(|((page, first), d)| Draw::placed(d, pages[page], first, &packed[page].1))
            .collect();
        let mut stats = SubmitStats::of(plan);
        stats.resident = true;
        Resident {
            geometry,
            pages,
            draws,
            boxes,
            stats,
        }
    }

    pub fn release(self, ctx: &mut dyn RenderingBackend) {
        for (vertices, indices) in self.pages {
            ctx.delete_buffer(vertices);
            ctx.delete_buffer(indices);
        }
    }
}

/// The most vertices one page holds: its indices are `u16`, and the last
/// of those is WebGL 2's primitive restart.
const PAGE_VERTICES: usize = u16::MAX as usize;

/// One pair of streamed buffers and what they can hold.
struct Page {
    vertices: BufferId,
    indices: BufferId,
    vertex_room: usize,
    index_room: usize,
}

/// A dynamic list's plan, re-sent whenever its geometry changes — every
/// frame, for anything that moves — into streamed buffers that persist
/// across frames and only grow. The draws are packed into as few pages as
/// the `u16` indices allow (each draw's indices rebased onto its page), so
/// a frame's upload is one `glBufferSubData` per page per buffer, not a
/// buffer per draw.
#[derive(Default)]
pub(crate) struct Streamed {
    /// The [`scenegraph::DrawList::geometry`] the pages hold, if any.
    pub geometry: Option<u64>,
    pages: Vec<Page>,
    pub draws: Vec<Draw>,
    pub boxes: HashMap<String, Bounds>,
    /// What the dynamic set adds to a pass.
    pub stats: SubmitStats,
}

impl Streamed {
    /// Send `plan` (planned from the list fingerprinted `geometry`). The
    /// vertices sent, or 0 when the pages already hold it.
    pub fn upload(&mut self, ctx: &mut dyn RenderingBackend, geometry: u64, plan: &Plan) -> u32 {
        if self.geometry == Some(geometry) {
            return 0;
        }
        let (packed, placed) = pack(&plan.draws, PAGE_VERTICES);
        // Grow a page's buffers when its data outgrows them; else overwrite.
        for (index, (vertices, indices)) in packed.iter().enumerate() {
            let grow = self
                .pages
                .get(index)
                .is_none_or(|p| p.vertex_room < vertices.len() || p.index_room < indices.len());
            if grow {
                let vertex_room = vertices.len().next_power_of_two().max(1024);
                let index_room = indices.len().next_power_of_two().max(2048);
                let page = Page {
                    vertices: ctx.new_buffer(
                        BufferType::VertexBuffer,
                        BufferUsage::Stream,
                        BufferSource::empty::<super::Vertex>(vertex_room),
                    ),
                    indices: ctx.new_buffer(
                        BufferType::IndexBuffer,
                        BufferUsage::Stream,
                        BufferSource::empty::<u16>(index_room),
                    ),
                    vertex_room,
                    index_room,
                };
                match self.pages.get_mut(index) {
                    Some(old) => {
                        ctx.delete_buffer(old.vertices);
                        ctx.delete_buffer(old.indices);
                        *old = page;
                    }
                    None => self.pages.push(page),
                }
            }
            let page = &self.pages[index];
            ctx.buffer_update(page.vertices, BufferSource::slice(vertices));
            ctx.buffer_update(page.indices, BufferSource::slice(indices));
        }
        self.draws = placed
            .into_iter()
            .zip(&plan.draws)
            .map(|((page, first), d)| {
                let at = &self.pages[page];
                Draw::placed(d, (at.vertices, at.indices), first, &packed[page].1)
            })
            .collect();
        self.boxes = node_boxes(plan);
        self.stats = SubmitStats::of(plan);
        self.geometry = Some(geometry);
        packed.iter().map(|(v, _)| v.len() as u32).sum()
    }

    pub fn release(self, ctx: &mut dyn RenderingBackend) {
        for page in self.pages {
            ctx.delete_buffer(page.vertices);
            ctx.delete_buffer(page.indices);
        }
    }
}

/// A page's vertices and its indices, rebased onto them.
type Packed = (Vec<super::Vertex>, Vec<u16>);

/// Pack draws onto pages of at most `room` vertices, in order, each draw
/// onto the current page while it fits. Each draw's place: its page and its
/// first index there.
fn pack(draws: &[super::PlanDraw], room: usize) -> (Vec<Packed>, Vec<(usize, i32)>) {
    let mut pages: Vec<Packed> = Vec::new();
    let mut placed = Vec::with_capacity(draws.len());
    for d in draws {
        let fits = pages
            .last()
            .is_some_and(|(v, _)| v.len() + d.vertices.len() <= room);
        if !fits {
            pages.push((Vec::new(), Vec::new()));
        }
        let page = pages.len() - 1;
        let (vertices, indices) = pages.last_mut().expect("a page");
        let base = vertices.len() as u16;
        placed.push((page, indices.len() as i32));
        vertices.extend_from_slice(&d.vertices);
        indices.extend(d.indices.iter().map(|&i| base + i));
    }
    (pages, placed)
}

/// Some of a room's calls in one pass. `lit` and `msdf` are the programs'
/// whole uniform blocks; `reflection` and `shadows` (the spot shadow atlas)
/// are bound beside the lit program's texture; nothing is drawn outside
/// `window`.
#[derive(Clone, Copy)]
pub(crate) struct Segment<'a> {
    /// Which room of the pass: neighbours of one room share its uniforms.
    pub room: usize,
    pub calls: &'a [Call],
    pub lit: &'a [f32],
    pub msdf: &'a [f32],
    pub reflection: TextureId,
    pub shadows: TextureId,
    pub window: super::Window,
}

/// Record one pass: `segments` in order, into `pass` (the window when
/// `None`), which the caller has already cleared.
pub(crate) fn record(
    ctx: &mut dyn RenderingBackend,
    programs: &Programs,
    pass: Option<RenderPass>,
    segments: &[Segment],
) {
    let (w, h) = match pass {
        Some(p) => ctx.texture_size(ctx.render_pass_texture(p)),
        None => {
            let (w, h) = macroquad::miniquad::window::screen_size();
            (w as u32, h as u32)
        }
    };
    match pass {
        Some(p) => ctx.begin_pass(Some(p), PassAction::Nothing),
        None => ctx.begin_default_pass(PassAction::Nothing),
    }
    ctx.apply_viewport(0, 0, w as i32, h as i32);
    ctx.apply_scissor_rect(0, 0, w as i32, h as i32);
    // GL keeps a program's uniforms, so each block goes up once, when its
    // program is first applied for a room — not per draw. `sent` is whose
    // block each program holds.
    let mut current: Option<bool> = None;
    let mut sent: [Option<usize>; 2] = [None; 2];
    for s in segments {
        match s.window {
            super::Window::Hidden => continue,
            super::Window::Whole => ctx.apply_scissor_rect(0, 0, w as i32, h as i32),
            super::Window::Rect([x, y, w, h]) => ctx.apply_scissor_rect(x, y, w, h),
        }
        for d in s.calls {
            let (program, block, slot) = if d.sdf {
                (&programs.msdf, s.msdf, 1)
            } else {
                (&programs.lit, s.lit, 0)
            };
            if current != Some(d.sdf) {
                ctx.apply_pipeline(program);
                current = Some(d.sdf);
            }
            if sent[slot] != Some(s.room) {
                ctx.apply_uniforms_from_bytes(
                    block.as_ptr() as *const u8,
                    std::mem::size_of_val(block),
                );
                sent[slot] = Some(s.room);
            }
            if d.sdf {
                ctx.apply_bindings_from_slice(&[d.vertices], d.indices, &[d.texture]);
            } else {
                ctx.apply_bindings_from_slice(
                    &[d.vertices],
                    d.indices,
                    &[d.texture, s.reflection, s.shadows, programs.grain],
                );
            }
            ctx.draw(d.first, d.count, 1);
        }
    }
    // A clear keeps to the scissor, so the next pass must not inherit one.
    ctx.apply_scissor_rect(0, 0, w as i32, h as i32);
    ctx.end_render_pass();
}

/// A uniform block's leading camera uniforms: the pass's view-projection
/// and an identity model (plan vertices are already in world space).
pub(crate) fn camera_block(projection: macroquad::math::Mat4) -> Vec<f32> {
    let mut out = Vec::with_capacity(32 + 4 * 64);
    out.extend_from_slice(&projection.to_cols_array());
    out.extend_from_slice(&macroquad::math::Mat4::IDENTITY.to_cols_array());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tri(name: &str, x: f32) -> super::super::PlanDraw {
        let v = |dx: f32, dy: f32| super::super::Vertex {
            position: macroquad::math::vec3(x + dx, dy, 0.0),
            uv: macroquad::math::vec2(0.0, 0.0),
            color: [255; 4],
            normal: macroquad::math::Vec4::ZERO,
        };
        super::super::PlanDraw {
            name: name.into(),
            key: None,
            sdf: false,
            vertices: vec![v(0.0, 0.0), v(1.0, 0.0), v(0.0, 1.0)],
            indices: vec![0, 1, 2],
        }
    }

    /// Streamed draws share pages: each draw's indices are rebased onto its
    /// page and still name its own vertices, and no page outgrows its room.
    #[test]
    fn packing_rebases_each_draw_onto_its_page() {
        let draws: Vec<_> = (0..5).map(|i| tri(&format!("d{i}"), i as f32)).collect();
        let (pages, placed) = pack(&draws, 7);
        // Two triangles (6 vertices) fit a page of 7; the third starts one.
        assert_eq!(pages.len(), 3);
        assert_eq!(placed, [(0, 0), (0, 3), (1, 0), (1, 3), (2, 0)]);
        for ((page, first), d) in placed.iter().zip(&draws) {
            let (vertices, indices) = &pages[*page];
            assert!(vertices.len() <= 7);
            let first = *first as usize;
            for (k, &i) in indices[first..first + 3].iter().enumerate() {
                assert_eq!(
                    vertices[i as usize].position,
                    d.vertices[d.indices[k] as usize].position
                );
            }
        }
    }

    /// Two draws share a call only when the second carries straight on from
    /// the first in the same state.
    #[test]
    fn only_a_continuation_joins_a_call() {
        use macroquad::miniquad::RawId;
        // SAFETY: a `BufferId` is one `usize`, for which zero is a value; it
        // has no constructor without a GL context, and is only compared.
        let page: BufferId = unsafe { std::mem::zeroed() };
        let call = |first, count, sdf, texture| Call {
            sdf,
            vertices: page,
            indices: page,
            texture: TextureId::from_raw_id(RawId::OpenGl(texture)),
            first,
            count,
        };
        let mut calls = Vec::new();
        join(&mut calls, call(0, 6, false, 1));
        join(&mut calls, call(6, 3, false, 1));
        assert_eq!(calls, [call(0, 9, false, 1)]);
        // A gap, a step back, another program and another texture each start
        // a call; an empty draw starts none.
        join(&mut calls, call(12, 3, false, 1));
        join(&mut calls, call(3, 3, false, 1));
        join(&mut calls, call(6, 3, true, 1));
        join(&mut calls, call(9, 3, true, 2));
        join(&mut calls, call(99, 0, false, 1));
        assert_eq!(calls.len(), 5);
    }

    /// A box is left out only when it is wholly past one side, including one
    /// that reaches behind the eye and one that surrounds the view.
    #[test]
    fn only_a_box_past_a_side_is_outside() {
        use macroquad::math::{vec3, Mat4};
        let m = Mat4::perspective_rh_gl(1.0, 1.0, 0.1, 100.0)
            * Mat4::look_at_rh(
                vec3(0.0, 0.0, 0.0),
                vec3(0.0, 0.0, -1.0),
                vec3(0.0, 1.0, 0.0),
            );
        assert!(!outside(&([-1.0, -1.0, -6.0], [1.0, 1.0, -5.0]), &m));
        assert!(outside(&([20.0, -1.0, -6.0], [22.0, 1.0, -5.0]), &m));
        assert!(outside(&([-1.0, 20.0, -6.0], [1.0, 22.0, -5.0]), &m));
        // A floor running under and behind the eye, and a room around it.
        assert!(!outside(&([-9.0, -2.0, -50.0], [9.0, -1.9, 50.0]), &m));
        assert!(!outside(&([-50.0; 3], [50.0; 3]), &m));
    }

    #[test]
    fn a_box_reaches_to_its_furthest_corner() {
        let b = ([-1.0, 2.0, -3.0], [4.0, 5.0, 6.0]);
        assert_eq!(reach(&b, [0.0, 0.0, 1.0]), 6.0);
        assert_eq!(reach(&b, [0.0, -1.0, 0.0]), -2.0);
    }

    /// The lit block packs to exactly what the program declares, in floats:
    /// a short block would trip miniquad's layout assert at draw time, a
    /// long or shuffled one would light the scene with the wrong numbers.
    #[test]
    fn the_lit_block_matches_its_declared_layout() {
        let mut declared = camera_uniforms();
        declared.extend(lit_uniforms());
        let floats: usize = declared
            .iter()
            .map(|u| {
                let per = match u.uniform_type {
                    UniformType::Mat4 => 16,
                    UniformType::Float4 => 4,
                    other => panic!("unexpected uniform type {other:?}"),
                };
                per * u.array_count
            })
            .sum();
        let values = super::super::LitValues::empty();
        let mut block = camera_block(macroquad::math::Mat4::IDENTITY);
        values.pack(&mut block);
        assert_eq!(block.len(), floats);
        // The singles follow the arrays in declared order.
        let names: Vec<&str> = values.singles().iter().map(|(n, _)| *n).collect();
        let declared_singles: Vec<&str> = declared
            .iter()
            .filter(|u| u.array_count == 1 && matches!(u.uniform_type, UniformType::Float4))
            .map(|u| u.name.as_str())
            .collect();
        assert_eq!(names, declared_singles);
    }

    /// The look's label block is the camera and one `Encode` vec4, which is
    /// what `Renderer::scene_pass` sends.
    #[test]
    fn the_label_block_matches_its_declared_layout() {
        let declared = msdf_look_uniforms();
        assert_eq!(declared.len(), 1);
        assert!(matches!(declared[0].uniform_type, UniformType::Float4));
        assert_eq!(camera_block(macroquad::math::Mat4::IDENTITY).len(), 32);
    }
}
