//! A `kit-mesh` model as a real-time renderer wants it.
//!
//! - [`parts`]: each distinct piece of geometry once, in its own frame, and
//!   every place it stands, so a renderer can instance it. [`Pieces::flatten`]
//!   gives back the one mesh an offline renderer and validators read.
//! - [`surface`]: every triangle corner with the normal Blender gives it after
//!   welding and smoothing by angle.
//! - [`edges`]: the lines a part can show, found the way Blender's Freestyle
//!   finds them, so ink can be drawn as geometry.
//! - [`solid`]: whether a mesh is a closed solid once welded, and its boundary,
//!   flipped and non-manifold edges, shells and volume when a generator wants
//!   to assert it.
//!
//! Pure: no renderer, no I/O, no wasm-bindgen, so a generator, a desktop
//! viewer and a web build share it. Trigonometry goes through `libm`, as in
//! `kit-mesh`, so every target draws the same lines; `clippy.toml` beside
//! this crate refuses `f32`'s own.

pub mod edges;
pub mod parts;
pub mod solid;
pub mod surface;

use serde::{Deserialize, Serialize};

pub use edges::{edges, Edge, Show};
pub use parts::{key, Affine, PartKey, Pieces, Placement};
pub use solid::{solid, Solid};
pub use surface::{corners, Corner};

pub type V3 = [f32; 3];

/// How ink is drawn, whoever draws it: Blender's Freestyle, or a live
/// renderer's line geometry.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Line {
    /// At the full canvas.
    pub thickness_px: f32,
    /// Two faces meeting at under this, between them, are a crease and get a
    /// line (180 is flat).
    pub crease_deg: f32,
}

/// How a mesh from `kit-mesh` becomes a surface: its emitters leave every band
/// with its own vertices, so a renderer welds and then smooths by angle.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Surface {
    /// Corners closer than this are one corner.
    pub weld_m: f32,
    /// Faces meeting at under this are smoothed across.
    pub smooth_deg: f32,
}

pub(crate) fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub(crate) fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub(crate) fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
