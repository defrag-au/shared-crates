//! The shared job types: what every generator's job says about its mesh,
//! camera, ink and passes.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Error;

/// The shared Blender module written beside every `job.json`.
pub const KIT_FILE: &str = "render_kit.py";

/// The kit's source, embedded so an emitted job directory is self-contained: a
/// job can be rendered again with the kit that emitted it.
pub const KIT_SOURCE: &str = include_str!("../python/render_kit.py");

/// How a mesh from `kit-mesh` becomes a surface in Blender. The emitters leave
/// every band its own vertices, so the renderer welds, then smooths by angle.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Surface {
    /// Corners closer than this (scene units) are one corner.
    pub weld: f32,
    /// Faces meeting at less than this are smoothed across.
    pub smooth_deg: f32,
}

/// Where the camera stands and how big its frame is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Camera {
    /// The plate camera: flat-on, filling `canvas`.
    Ortho {
        /// The world point the camera is aimed at.
        target: [f32; 3],
        /// From the target toward the camera.
        toward: [f32; 3],
        distance: f32,
        clip_end: f32,
        /// The frame's larger side, world units.
        ortho_scale: f32,
        canvas: [u32; 2],
    },
    /// A lens on a 36 mm sensor: an eye, a target, a lens shift (fractions of
    /// the frame) and an optional depth of field.
    Perspective {
        eye: [f32; 3],
        target: [f32; 3],
        lens_mm: f32,
        shift: [f32; 2],
        focus_m: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fstop: Option<f32>,
        canvas: [u32; 2],
    },
}

impl Camera {
    /// The plate camera with the standoff generators use today: 300 units
    /// from the target, clipping at 1000.
    pub fn ortho(target: [f32; 3], toward: [f32; 3], ortho_scale: f32, canvas: [u32; 2]) -> Self {
        Self::Ortho {
            target,
            toward,
            distance: 300.0,
            clip_end: 1000.0,
            ortho_scale,
            canvas,
        }
    }

    pub fn canvas(&self) -> [u32; 2] {
        match self {
            Self::Ortho { canvas, .. } | Self::Perspective { canvas, .. } => *canvas,
        }
    }
}

/// How ink is drawn on the scene's plates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ink {
    /// sRGB hex, e.g. `#000000`.
    pub colour: String,
    /// At the full canvas.
    pub thickness_px: f32,
    /// Two faces meeting at under this are a crease and get a line (180 is flat).
    pub crease_deg: f32,
}

/// Freestyle ink for one pass: presence draws ink, absence draws none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InkStyle {
    pub colour: String,
    /// At the full canvas; scaled by the pass's `percent`.
    pub thickness_px: f32,
}

impl InkStyle {
    pub fn new(colour: impl Into<String>, thickness_px: f32) -> Self {
        Self {
            colour: colour.into(),
            thickness_px,
        }
    }
}

/// Which Blender engine draws the pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Eevee,
    Cycles,
}

/// The colour transform a pass is written through.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum View {
    /// sRGB display transform (`Standard`).
    Standard,
    /// No view transform: the values are data (`Raw`).
    Raw,
    /// A filmic view transform, its look and an exposure offset in stops.
    Film {
        transform: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        look: Option<String>,
        #[serde(default)]
        exposure: f32,
    },
}

impl View {
    /// A filmic view transform and optional look, e.g. `AgX` and
    /// `AgX - Medium High Contrast`.
    pub fn film(transform: impl Into<String>, look: Option<&str>) -> Self {
        Self::Film {
            transform: transform.into(),
            look: look.map(str::to_owned),
            exposure: 0.0,
        }
    }
}

/// The bit depth a pass's PNG is written at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Depth {
    Eight,
    Sixteen,
}

impl Depth {
    pub fn bits(self) -> u8 {
        match self {
            Self::Eight => 8,
            Self::Sixteen => 16,
        }
    }
}

/// Whether a pass is written over a transparent background.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Alpha {
    Opaque,
    Transparent,
}

/// The pixel filter width a pass is rendered through.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Filter {
    /// Zero width: a pixel is never a blend of two places.
    Exact,
    /// Blender's default width.
    Default,
    /// An explicit width in pixels.
    Width(f32),
}

/// A box of the canvas as Blender takes a render border: shares of the canvas
/// width and height, up from its bottom left.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Border {
    pub min_x: f32,
    pub max_x: f32,
    pub min_y: f32,
    pub max_y: f32,
}

/// Everything that decides how one pass is rendered. Every field the render
/// scripts used to derive from a pass's name lives here, decided in Rust.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenderSpec {
    /// Output file, relative to the job directory.
    pub output: PathBuf,
    /// Canvas percentage: 100 is the camera's canvas.
    pub percent: u32,
    pub engine: Engine,
    /// TAA samples for EEVEE, path-trace samples for Cycles.
    pub samples: u32,
    pub view: View,
    pub depth: Depth,
    pub alpha: Alpha,
    pub filter: Filter,
    /// Freestyle ink; `None` draws none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ink: Option<InkStyle>,
    /// A canvas region to render instead of the whole frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border: Option<Border>,
    /// Cycles denoising; EEVEE ignores it.
    #[serde(default)]
    pub denoise: bool,
}

impl RenderSpec {
    /// An EEVEE cel plate: Standard view, 8-bit over transparent alpha, the
    /// default filter and no ink. Add `.with_ink(..)`, `.with_depth(..)` to
    /// say what differs.
    pub fn plate(output: impl Into<PathBuf>, samples: u32, percent: u32) -> Self {
        Self {
            output: output.into(),
            percent,
            engine: Engine::Eevee,
            samples,
            view: View::Standard,
            depth: Depth::Eight,
            alpha: Alpha::Transparent,
            filter: Filter::Default,
            ink: None,
            border: None,
            denoise: false,
        }
    }

    /// A data plate: Raw view, one sample, the exact filter and opaque RGB. A
    /// pixel is a value, never a blended picture.
    pub fn data(output: impl Into<PathBuf>, percent: u32) -> Self {
        Self {
            output: output.into(),
            percent,
            engine: Engine::Eevee,
            samples: 1,
            view: View::Raw,
            depth: Depth::Eight,
            alpha: Alpha::Opaque,
            filter: Filter::Exact,
            ink: None,
            border: None,
            denoise: false,
        }
    }

    /// A path-traced render: Cycles under `view`, denoised, over alpha.
    pub fn beauty(output: impl Into<PathBuf>, samples: u32, percent: u32, view: View) -> Self {
        Self {
            output: output.into(),
            percent,
            engine: Engine::Cycles,
            samples,
            view,
            depth: Depth::Eight,
            alpha: Alpha::Transparent,
            filter: Filter::Default,
            ink: None,
            border: None,
            denoise: true,
        }
    }

    pub fn with_percent(mut self, percent: u32) -> Self {
        self.percent = percent;
        self
    }

    pub fn with_samples(mut self, samples: u32) -> Self {
        self.samples = samples;
        self
    }

    pub fn with_view(mut self, view: View) -> Self {
        self.view = view;
        self
    }

    pub fn with_depth(mut self, depth: Depth) -> Self {
        self.depth = depth;
        self
    }

    pub fn with_alpha(mut self, alpha: Alpha) -> Self {
        self.alpha = alpha;
        self
    }

    pub fn with_filter(mut self, filter: Filter) -> Self {
        self.filter = filter;
        self
    }

    pub fn with_ink(mut self, ink: InkStyle) -> Self {
        self.ink = Some(ink);
        self
    }

    pub fn with_border(mut self, border: Border) -> Self {
        self.border = Some(border);
        self
    }

    pub fn with_denoise(mut self, denoise: bool) -> Self {
        self.denoise = denoise;
        self
    }
}

/// What a generator's pass gives the runner and the render script.
pub trait PassSpec {
    fn render(&self) -> &RenderSpec;

    fn output(&self) -> &Path {
        &self.render().output
    }
}

/// Write `job.json` (pretty, with a trailing newline) and the embedded
/// [`KIT_FILE`] beside it in `dir`, creating the directory if needed.
pub fn write_job<T: Serialize + ?Sized>(dir: &Path, job: &T) -> Result<PathBuf, Error> {
    write_job_as(dir, "job.json", job)
}

/// Write a named job file such as `beauty.json` (pretty, with a trailing
/// newline) and the embedded [`KIT_FILE`] beside it in `dir`, creating the
/// directory if needed. For a generator that keeps several jobs in one
/// directory; [`RenderRequest::with_job_file`](crate::RenderRequest::with_job_file)
/// names it to the runner.
pub fn write_job_as<T: Serialize + ?Sized>(
    dir: &Path,
    file: &str,
    job: &T,
) -> Result<PathBuf, Error> {
    fs::create_dir_all(dir).map_err(|source| Error::Write {
        path: dir.to_path_buf(),
        source,
    })?;
    let mut bytes = serde_json::to_vec_pretty(job)?;
    bytes.push(b'\n');
    let path = dir.join(file);
    write_file(&path, &bytes)?;
    write_file(&dir.join(KIT_FILE), KIT_SOURCE.as_bytes())?;
    Ok(path)
}

pub(crate) fn write_file(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    fs::write(path, bytes).map_err(|source| Error::Write {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plate_is_eevee_standard_over_alpha_without_ink() {
        let spec = RenderSpec::plate("plate.png", 64, 100);
        assert_eq!(spec.engine, Engine::Eevee);
        assert_eq!(spec.view, View::Standard);
        assert_eq!(spec.depth, Depth::Eight);
        assert_eq!(spec.alpha, Alpha::Transparent);
        assert_eq!(spec.filter, Filter::Default);
        assert!(spec.ink.is_none());
    }

    #[test]
    fn data_is_raw_one_sample_exact_and_opaque() {
        let spec = RenderSpec::data("surface.png", 100).with_depth(Depth::Sixteen);
        assert_eq!(spec.engine, Engine::Eevee);
        assert_eq!(spec.samples, 1);
        assert_eq!(spec.view, View::Raw);
        assert_eq!(spec.depth, Depth::Sixteen);
        assert_eq!(spec.alpha, Alpha::Opaque);
        assert_eq!(spec.filter, Filter::Exact);
    }

    #[test]
    fn beauty_is_cycles_film_denoised_over_alpha() {
        let spec = RenderSpec::beauty(
            "beauty.png",
            128,
            100,
            View::film("AgX", Some("AgX - Medium High Contrast")),
        );
        assert_eq!(spec.engine, Engine::Cycles);
        assert_eq!(spec.alpha, Alpha::Transparent);
        assert!(spec.denoise);
        match &spec.view {
            View::Film {
                transform, look, ..
            } => {
                assert_eq!(transform, "AgX");
                assert_eq!(look.as_deref(), Some("AgX - Medium High Contrast"));
            }
            other => panic!("expected a film view, got {other:?}"),
        }
    }

    #[test]
    fn a_plate_serialises_with_the_keys_the_kit_reads() {
        let spec = RenderSpec::plate("plate.png", 64, 100).with_ink(InkStyle::new("#000000", 2.0));
        let text = serde_json::to_string(&spec).expect("serialise");
        assert_eq!(
            text,
            concat!(
                r##"{"output":"plate.png","percent":100,"engine":"eevee","samples":64,"##,
                r##""view":"standard","depth":"eight","alpha":"transparent","filter":"default","##,
                r##""ink":{"colour":"#000000","thickness_px":2.0},"denoise":false}"##
            )
        );
        let back: RenderSpec = serde_json::from_str(&text).expect("parse");
        assert_eq!(back, spec);
    }

    #[test]
    fn camera_round_trips_both_kinds() {
        let ortho = Camera::ortho([0.0, 0.0, 1.0], [0.0, -1.0, 0.0], 2.0, [1024, 1024]);
        let text = serde_json::to_string(&ortho).expect("serialise");
        let back: Camera = serde_json::from_str(&text).expect("parse");
        assert_eq!(back, ortho);
        assert_eq!(ortho.canvas(), [1024, 1024]);

        let perspective = Camera::Perspective {
            eye: [1.0, 2.0, 3.0],
            target: [0.0, 0.0, 0.0],
            lens_mm: 50.0,
            shift: [0.0, 0.0],
            focus_m: 3.7,
            fstop: Some(2.8),
            canvas: [512, 512],
        };
        let text = serde_json::to_string(&perspective).expect("serialise");
        let back: Camera = serde_json::from_str(&text).expect("parse");
        assert_eq!(back, perspective);
    }

    #[test]
    fn surface_uses_weld_not_weld_m() {
        let surface = Surface {
            weld: 0.001,
            smooth_deg: 40.0,
        };
        let text = serde_json::to_string(&surface).expect("serialise");
        assert_eq!(text, r#"{"weld":0.001,"smooth_deg":40.0}"#);
    }

    #[test]
    fn write_job_writes_the_job_and_the_embedded_kit() {
        #[derive(Serialize)]
        struct Fixture<'a> {
            schema: &'a str,
            surface: Surface,
        }
        let dir = scratch("write-job");
        let job = Fixture {
            schema: "test/1",
            surface: Surface {
                weld: 0.001,
                smooth_deg: 40.0,
            },
        };
        let path = write_job(&dir, &job).expect("write");
        assert_eq!(path, dir.join("job.json"));
        let job_text = fs::read_to_string(&path).expect("read job");
        assert!(job_text.ends_with('\n'));
        assert_eq!(
            job_text,
            r#"{
  "schema": "test/1",
  "surface": {
    "weld": 0.001,
    "smooth_deg": 40.0
  }
}
"#
        );
        let kit = fs::read_to_string(dir.join(KIT_FILE)).expect("read kit");
        assert_eq!(kit, KIT_SOURCE);
        assert!(kit.contains("RENDER_META"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_job_as_writes_the_named_file_and_the_kit() {
        #[derive(Serialize)]
        struct Fixture {
            schema: &'static str,
        }
        let dir = scratch("write-named-job");
        let path = write_job_as(&dir, "beauty.json", &Fixture { schema: "test/1" }).expect("write");
        assert_eq!(path, dir.join("beauty.json"));
        assert!(path.is_file());
        assert!(!dir.join("job.json").exists());
        assert_eq!(
            fs::read_to_string(dir.join(KIT_FILE)).expect("read kit"),
            KIT_SOURCE
        );
        let _ = fs::remove_dir_all(&dir);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("blender-job-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }
}
