//! The shared contract between a Rust generator and the headless Blender
//! script that renders its job.
//!
//! Every plate job shares the same mechanics: a mesh welded and smoothed by an
//! angle, a camera, a sun and a sky, ink lines, and a list of passes whose
//! engine, samples, colour transform, depth, alpha, filter and freestyle are
//! named in the job itself. This crate owns those mechanics — as typed Rust
//! data ([`RenderSpec`] and friends), as one embedded Python module written
//! beside every `job.json` ([`KIT_SOURCE`]), and as the runner that invokes
//! Blender and checks every pass the job promised ([`Blender`]).
//!
//! What it does not own is the meaning of a scene: a generator's materials,
//! its lamps and its per-pass wiring stay in that generator's script. The seam
//! is [`RenderSpec`]: everything a pass's render needs, decided in Rust and
//! testable without Blender.

mod job;
mod runner;

pub use job::{
    write_job, write_job_as, Alpha, Border, Camera, Depth, Engine, Filter, Ink, InkStyle, PassSpec,
    RenderSpec, Surface, View, KIT_FILE, KIT_SOURCE,
};
pub use runner::{outputs, Blender, PassTime, RenderReport, RenderRequest, MACOS_APP};

use std::path::PathBuf;

/// What can go wrong writing a job or running Blender.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("writing {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("serialising a job: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Blender is not at {0}")]
    BlenderMissing(PathBuf),
    #[error("Blender not found: pass --blender, set BLENDER, or install it at {0}")]
    BlenderNotFound(&'static str),
    #[error("running {exe}: {source}")]
    Spawn {
        exe: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("Blender exited {status} for {job}; see {log}\n{tail}")]
    Failed {
        status: String,
        job: PathBuf,
        log: PathBuf,
        tail: String,
    },
    #[error("Blender did not write {missing:?} for {job}; see {log}\n{tail}")]
    Missing {
        missing: Vec<PathBuf>,
        job: PathBuf,
        log: PathBuf,
        tail: String,
    },
    #[error("the render script printed no RENDER_META line for {job}; see {log}")]
    NoMeta { job: PathBuf, log: PathBuf },
    #[error("the RENDER_META line for {job} is unreadable: {source}; see {log}")]
    BadMeta {
        job: PathBuf,
        log: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}
