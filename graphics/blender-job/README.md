# blender-job

The shared contract between a Rust generator and the headless Blender script
that renders its job.

Every plate job has the same mechanics: a mesh welded and smoothed by an angle,
a camera, a sun and a sky, ink lines, and a list of passes whose engine,
samples, colour transform, depth, alpha, filter and freestyle are named in the
job. This crate owns those mechanics — as typed Rust data, as one embedded
Python module written beside every `job.json`, and as the runner that invokes
Blender and checks every pass the job promised.

What it does **not** own is the meaning of a scene: a generator's materials,
its lamps and its per-pass wiring stay in that generator's script. The seam is
`RenderSpec`: everything a pass's render needs, decided in Rust and testable
without Blender.

## What a job shares

| Rust type | JSON | Meaning |
| --- | --- | --- |
| `Surface` | `surface: {weld, smooth_deg}` | how the OBJ from `kit-mesh` is welded and smoothed by angle |
| `Camera` | `camera: {kind: "ortho" \| "perspective", …}` | where the camera stands and how big its frame is |
| `Ink` | `ink: {colour, thickness_px, crease_deg}` | how the scene's plates are inked |
| `RenderSpec` | one pass's `render: {…}` block | engine, samples, view, depth, alpha, filter, ink, border, denoise, output, percent |

`RenderSpec` is the heart of it. The per-pass rules the render scripts used to
derive from a pass's name — *data passes are Raw, one sample and an exact
filter; the beauty pass is Cycles under a film transform; the plate is EEVEE,
Standard, with ink* — live in the Rust constructors (`plate`, `data`, `beauty`,
`with_*`) where a test can assert them.

## Emitting a job

```rust
#[derive(Serialize)]
struct MyJob {
    schema: &'static str,
    mesh: PathBuf,
    surface: Surface,
    camera: Camera,
    ink: Ink,
    passes: Vec<Pass>,
}

let job = MyJob {
    schema: "hodlcroft-example/1",
    mesh: PathBuf::from("mesh.obj"),
    surface: Surface { weld: 0.00005, smooth_deg: 40.0 },
    camera: Camera::ortho([0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 2.0, [1024, 1024]),
    ink: Ink { colour: "#000000".into(), thickness_px: 4.0, crease_deg: 120.0 },
    passes: vec![
        Pass::Plate(RenderSpec::plate("plate.png", 32, 100)
            .with_ink(InkStyle::new("#000000", 4.0))),
        Pass::Surface(RenderSpec::data("surface.png", 100)),
    ],
};

blender_job::write_job(&dir, &job)?;   // job.json + render_kit.py
```

`write_job` writes the embedded `render_kit.py` beside `job.json`, so the job
directory is self-contained: it can be rendered again with the kit that
emitted it. A generator that keeps several jobs in one directory writes each
with `write_job_as(&dir, "beauty.json", &job)` and names it to the runner
with `RenderRequest::with_job_file("beauty.json")`.

## Rendering a job

```rust
let blender = Blender::resolve(cli.blender.as_deref())?;   // --blender, BLENDER, macOS app, PATH
let request = RenderRequest::from_passes(&dir, script, &job.passes);
let report = blender.render(&request)?;                    // RenderReport
```

`render` removes every expected output before running, invokes

```
blender -b --factory-startup -P <script> -- --job <dir>/job.json <extra args>
```

writes the combined output to `render.log`, and fails unless the process exited
successfully, every expected output exists, and the script printed its
`RENDER_META` line. The report (`blender` version, engine, Cycles device,
per-pass and total times) is written to `render.json`.

The output-exists check matters: Blender exits 0 when a Python exception
escapes a `-P` script, so a missing file is the only reliable signal that a
pass did not render.

## The render kit

A collection's `render.py` imports `render_kit` from the job directory and
supplies only its own meaning. `render_kit.py` is emitted beside `job.json`, so
put the job's directory on `sys.path` first:

```python
import sys
from pathlib import Path

_ARGS = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
if "--job" in _ARGS:
    sys.path.insert(0, str(Path(_ARGS[_ARGS.index("--job") + 1]).resolve().parent))
    sys.dont_write_bytecode = True

from render_kit import Job, Stage, linear, brightness, banded, emit, over

job = Job.from_argv(schema="hodlcroft-example/1")
stage = Stage(job)                 # factory settings, PNG, no dither
objects = stage.mesh()             # OBJ import, weld, smooth by job.surface
stage.camera()                     # ortho or perspective; sets the canvas
stage.sun(direction, angle_deg, energy)
stage.world(colour, strength); stage.set_world(strength=...)     # per pass
stage.lines()                      # Freestyle lineset from job.ink

# collection-specific materials (using the cel helpers), lamps, glass, wiring...

for pass in job.passes:
    # ... per-pass wiring from the pass's own fields ...
    stage.render(pass["render"])   # every setting comes from the render block

stage.meta()                       # the RENDER_META line the Rust runner reads
```

`Stage.render(spec, before=...)` applies the whole `RenderSpec`: engine
selection (EEVEE availability, Cycles add-on and GPU backend), samples, view
transform and look, bit depth, transparency, filter width, Freestyle colour and
thickness, border, canvas percentage and output path. `before(scene, spec)` is
for collection wiring that must run after those settings are applied.

What stays out of the kit on purpose: material node graphs, lamps' shapes and
placement, glass and lens shaders, layer roles, animation. Those are the
collection's script.

## Migration checklist (per generator)

1. Bump the generator's schema and swap its `Camera` / `Surface` / `Ink` /
   pass render fields for the shared types.
2. Replace its `render()` with `Blender::resolve` + `RenderRequest::from_passes`
   and its `emit`'s job write with `write_job`.
3. Replace the setup block in `scripts/render.py` with the kit calls, keeping
   only its material/lamp/wiring code.
4. Render one fixture job the old way and the new way and compare the PNGs
   before deleting the old code.

## Tests

`cargo test -p blender-job` runs without Blender: the shared types round-trip,
the emitted kit is byte-identical to the embedded source, and the runner is
exercised against a fake `blender` script for success, missing output, failed
status and missing metadata.
