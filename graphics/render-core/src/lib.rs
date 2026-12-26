//! A small, deterministic CPU transport kernel for our generated scenes.
//!
//! The kernel knows geometry, a surface model, sampling and a bounded path
//! walk — nothing about a scene format, materials, cameras, lights or colour
//! management. A host supplies those:
//!
//! - [`Mesh`]: a welded, smooth-by-angle triangle mesh with a flat SAH BVH,
//!   plus [`Mesh::refit`] for animation. Triangles carry a material id and
//!   their corner normals; the node, triangle and position arrays are flat so
//!   the same data can be uploaded to a GPU later.
//! - [`Samples`]: a pure function of (pixel, step) to a point in `[0, 1)^16`,
//!   so a frame is identical whatever the worker split and a loop does not
//!   boil.
//! - [`Surface`]: opaque albedo + f0 + roughness + coat, or a dielectric
//!   [`Boundary`] between two [`Medium`]s, plus an optional shading-normal
//!   override and emission.
//! - [`transport`]: one transmitted chain and at most `budget.reflections`
//!   reflected splits. The host's `material`, `environment` and `direct`
//!   callbacks carry the scene; the kernel returns linear radiance.
//! - [`Frame`] and [`render_rows_into`]: rectangular linear accumulation over
//!   a row band the host schedules.
//!
//! Pure: no I/O, no clock, no threads and no `wasm-bindgen`, so the same crate
//! compiles for `wasm32-unknown-unknown`; a host decides threads or backend.
//!
//! Trigonometry goes through `libm` (see `clippy.toml` beside this crate), so
//! coordinates and directions come out the same bits on every target.

mod gloss;
mod math;
mod mesh;
mod optics;
mod render;
mod sample;

pub use gloss::Gloss;
pub use math::{
    add, cross, dot, fract, grazing, length, mix, mul, reflect, saturate, scale, smoothstep, sub,
    unit, PI, TAU, V3,
};
pub use mesh::{Hit, Mesh, MeshError, MeshOptions, Node, Pose, Ray, ShadePoint, Span, Triangle};
pub use optics::{
    transport, transport_from_hit, transport_scattered, Arriving, Boundary, Budget, Medium, Opaque,
    Pane, Scatter, Surface, SURFACE_EPS,
};
pub use render::{render_rows_into, render_rows_sampled_into, Frame, Sampling, Shade};
pub use sample::{hash32, Samples, DIMENSIONS};

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole pipeline on one plane: a frame of constant-shade pixels
    /// rendered in two bands equals one rendered whole, and the pre-traced
    /// entry point agrees with the self-tracing one.
    #[test]
    fn frame_and_transport_work_end_to_end_and_split_the_same_way() {
        let positions = vec![
            [-1.0, -1.0, 0.0],
            [1.0, -1.0, 0.0],
            [1.0, 1.0, 0.0],
            [-1.0, 1.0, 0.0],
        ];
        let mesh = Mesh::build(
            &positions,
            &[[0, 1, 2], [0, 2, 3]],
            &[0, 0],
            MeshOptions {
                weld: 0.0,
                smooth_deg: 0.0,
            },
        )
        .unwrap();
        let material = |_: &ShadePoint| Surface::paint([0.5, 0.25, 0.125], 1.0);
        let environment = |_: Ray, _: f32| [0.0; 3];
        let direct = |_: &ShadePoint, _: V3| [PI; 3];
        let budget = Budget::new(8, 1);

        let shade = |x: u32, y: u32, samples: &Samples| {
            let origin = [
                x as f32 / 8.0 * 0.5 - 0.25,
                y as f32 / 8.0 * 0.5 - 0.25,
                1.0,
            ];
            let ray = Ray::new(origin, [0.0, 0.0, -1.0]);
            let hit = mesh.trace(ray);
            let radiance =
                transport_from_hit(&mesh, ray, hit, &material, &environment, &direct, budget);
            let _ = samples;
            Shade::hit(radiance)
        };

        let mut whole = Frame::new(8, 8);
        whole.render_rows(0..8, 4, 5, shade);
        let mut split = Frame::new(8, 8);
        split.render_rows(0..3, 4, 5, shade);
        split.render_rows(3..8, 4, 5, shade);
        assert_eq!(whole.linear, split.linear);
        assert_eq!(whole.coverage, split.coverage);

        let ray = Ray::new([0.0, 0.0, 1.0], [0.0, 0.0, -1.0]);
        let once = transport(&mesh, ray, &material, &environment, &direct, budget);
        let twice = transport_from_hit(
            &mesh,
            ray,
            mesh.trace(ray),
            &material,
            &environment,
            &direct,
            budget,
        );
        assert_eq!(once, twice);
        // A surface this rough reflects 1.6% face-on (Blender's reading,
        // 0.01602: see `gloss.rs`), which leaves 98.4% for the diffuse term.
        assert!((once[0] - 0.4920).abs() < 5e-4 && (once[1] - 0.2460).abs() < 5e-4);
        assert_eq!(whole.coverage[0], 1.0);
    }
}
