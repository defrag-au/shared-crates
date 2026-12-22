"""The shared render kit for hodlcroft Blender plate jobs.

Emitted beside job.json by the Rust `blender-job` crate (KIT_VERSION ties it to
the crate that wrote it). A collection's render.py imports this and supplies
the scene's meaning only — its materials, lamps and per-pass wiring. The kit
owns the mechanics every plate job shares:

  * reading job.json and checking the shared blocks are present;
  * importing the mesh and welding and smoothing it by the job's `surface`;
  * the camera (orthographic or perspective), the sun, the sky and the ink lines;
  * the render settings one pass's `render` block names;
  * the RENDER_META line the Rust runner reads back.

A change to a number that affects a picture belongs in the Rust job, not here.

    job = Job.from_argv(schema="hodlcroft-mugz/8")
    stage = Stage(job)
    objects = stage.mesh()
    stage.camera()
    stage.sun(job.data["sun"]["direction"], job.data["sun"]["angle_deg"], job.data["shading"]["sun"])
    stage.world(strength=job.data["shading"]["sky"])
    stage.lines()

    # ... collection-specific materials and per-pass wiring ...

    for spec in job.passes:
        stage.render(spec["render"])
    stage.meta()
"""
import json
import math
import sys
import time
from pathlib import Path

import bmesh
import bpy
from mathutils import Vector

KIT_VERSION = 2

META_PREFIX = "RENDER_META "


def job_arg(argv=None):
    """`--job DIR/job.json` from `blender -b -P script.py -- --job DIR/job.json`."""
    argv = list(sys.argv if argv is None else argv)
    if "--" in argv:
        argv = argv[argv.index("--") + 1 :]
    for index, arg in enumerate(argv):
        if arg == "--job" and index + 1 < len(argv):
            return Path(argv[index + 1]).resolve()
    raise SystemExit("render_kit: pass --job DIR/job.json after --")


class Job:
    """A loaded job.json: the blocks every plate job shares, plus its data."""

    def __init__(self, path, schema=None):
        path = Path(path).resolve()
        self.path = path
        self.dir = path.parent
        self.data = json.loads(path.read_text())
        got = self.data.get("schema")
        if schema is not None and got != schema:
            raise SystemExit(f"unknown job schema {got!r}; this script reads {schema!r}")
        for key in ("mesh", "surface", "camera", "passes"):
            if key not in self.data:
                raise SystemExit(f"{path}: the job has no `{key}` block")
        self.mesh = self.dir / self.data["mesh"]
        if not self.mesh.is_file():
            raise SystemExit(f"{path}: the job's mesh {self.mesh} is missing")
        self.surface = self.data["surface"]
        self.camera_spec = self.data["camera"]
        self.passes = self.data["passes"]
        self.ink = self.data.get("ink")

    @classmethod
    def load(cls, path, schema=None):
        return cls(path, schema)

    @classmethod
    def from_argv(cls, schema=None):
        return cls(job_arg(), schema)


class Stage:
    """One Blender scene built from a Job: shared mechanics, no scene meaning."""

    def __init__(self, job):
        self.job = job
        bpy.ops.wm.read_factory_settings(use_empty=True)
        self.scene = bpy.context.scene
        self.scene.render.image_settings.file_format = "PNG"
        # No dither: it nudges a surface number to its neighbour's, and flat
        # cel tones need none.
        self.scene.render.dither_intensity = 0.0
        self._filter = self.scene.render.filter_size
        self._objects = []
        self._lines = None
        self._world = None
        self._sun = None
        self._cycles_ready = False
        self._device = None
        self._last_engine = None
        self._passes = []
        self._started = time.perf_counter()

    def mesh(self, weld=None, smooth_deg=None):
        """Import the job's mesh, weld its seams and smooth the round parts.

        kit-mesh leaves each band its own vertices, so the renderer welds, then
        smooths by angle: round things come out round and boxes stay square.
        """
        objects = import_obj(self.job.mesh)
        surface = self.job.surface
        weld = float(surface["weld"] if weld is None else weld)
        smooth_deg = float(surface["smooth_deg"] if smooth_deg is None else smooth_deg)
        weld_and_smooth(objects, weld, smooth_deg)
        self._objects = objects
        return objects

    def camera(self, camera=None):
        """Place the job's camera (or a given `Camera` block) and set the canvas."""
        spec = self.job.camera_spec if camera is None else camera
        bpy.ops.object.camera_add()
        cam = bpy.context.object
        kind = spec["kind"]
        if kind == "ortho":
            toward = Vector(spec["toward"]).normalized()
            cam.location = Vector(spec["target"]) + toward * float(spec["distance"])
            cam.rotation_euler = toward.to_track_quat("Z", "Y").to_euler()
            cam.data.type = "ORTHO"
            cam.data.ortho_scale = float(spec["ortho_scale"])
            cam.data.clip_end = float(spec["clip_end"])
        elif kind == "perspective":
            eye = Vector(spec["eye"])
            target = Vector(spec["target"])
            cam.location = eye
            cam.rotation_euler = (target - eye).to_track_quat("-Z", "Y").to_euler()
            cam.data.type = "PERSP"
            cam.data.lens = float(spec["lens_mm"])
            cam.data.shift_x, cam.data.shift_y = (float(v) for v in spec["shift"])
            if spec.get("fstop") is not None:
                cam.data.dof.use_dof = True
                cam.data.dof.focus_distance = float(spec["focus_m"])
                cam.data.dof.aperture_fstop = float(spec["fstop"])
        else:
            raise SystemExit(f"unknown camera kind {kind!r}")
        self.scene.camera = cam
        self.scene.render.resolution_x, self.scene.render.resolution_y = spec["canvas"]
        return cam

    def sun(self, direction, angle_deg, energy):
        """A white sun: it picks a cel tone and adds no colour."""
        bpy.ops.object.light_add(type="SUN")
        sun = bpy.context.object
        sun.data.energy = float(energy)
        sun.data.color = (1.0, 1.0, 1.0)
        sun.data.angle = math.radians(float(angle_deg))
        aim_sun(sun, direction)
        self._sun = sun
        return sun

    def aim_sun(self, direction):
        if self._sun is None:
            raise SystemExit("render_kit: call stage.sun() before aim_sun()")
        aim_sun(self._sun, direction)

    def world(self, colour=(1.0, 1.0, 1.0), strength=1.0):
        world = bpy.data.worlds.new("sky")
        world.use_nodes = True
        self.scene.world = world
        self._world = world
        set_world(world, colour, strength)
        return world

    def set_world(self, colour=None, strength=None):
        if self._world is None:
            raise SystemExit("render_kit: call stage.world() before set_world()")
        set_world(self._world, colour, strength)

    def lines(self, ink=None):
        """The Freestyle lineset for the job's ink; its crease angle is the job's."""
        ink = self.job.ink if ink is None else ink
        if ink is None:
            raise SystemExit("the job has no `ink` block to draw lines from")
        layer = bpy.context.view_layer
        lineset = layer.freestyle_settings.linesets.new("ink")
        lineset.select_silhouette = True
        lineset.select_border = True
        lineset.select_crease = True
        lineset.select_material_boundary = True
        layer.freestyle_settings.crease_angle = math.radians(float(ink["crease_deg"]))
        self._lines = lineset
        return lineset

    def _set_engine(self, engine):
        scene = self.scene
        if engine == "eevee":
            name = eevee_engine(scene)
            if name is None:
                raise SystemExit("this Blender has no EEVEE engine")
            scene.render.engine = name
        elif engine == "cycles":
            try:
                bpy.ops.preferences.addon_enable(module="cycles")
            except Exception:
                pass
            scene.render.engine = "CYCLES"
            if not self._cycles_ready:
                self._device = configure_cycles(scene)
                self._cycles_ready = True
        else:
            raise SystemExit(f"unknown engine {engine!r}")

    def render(self, spec, before=None):
        """Apply one pass's `render` block and render its still.

        Every setting comes from the spec: engine, samples, view transform,
        depth, alpha, filter, ink, border and canvas percentage. `before`, if
        given, runs after the settings are applied and before the render, for
        collection wiring that depends on them.
        """
        scene = self.scene
        started = time.perf_counter()
        self._set_engine(spec["engine"])
        if spec["engine"] == "cycles":
            scene.cycles.samples = int(spec["samples"])
            scene.cycles.use_denoising = bool(spec.get("denoise"))
        else:
            scene.eevee.taa_render_samples = int(spec["samples"])
        apply_view(scene, spec["view"])
        scene.render.image_settings.color_depth = str(depth_bits(spec["depth"]))
        transparent = spec["alpha"] == "transparent"
        scene.render.film_transparent = transparent
        scene.render.image_settings.color_mode = "RGBA" if transparent else "RGB"
        scene.render.filter_size = pixel_filter(spec["filter"], self._filter)

        ink = spec.get("ink")
        scene.render.use_freestyle = ink is not None
        if ink is not None:
            if self._lines is None:
                raise SystemExit(
                    "a pass asks for ink but no lineset was made (call stage.lines())"
                )
            self._lines.linestyle.color = linear(ink["colour"])
            scene.render.line_thickness = float(ink["thickness_px"]) * int(spec["percent"]) / 100.0

        border = spec.get("border")
        scene.render.use_border = border is not None
        scene.render.use_crop_to_border = border is not None
        if border is not None:
            scene.render.border_min_x = float(border["min_x"])
            scene.render.border_max_x = float(border["max_x"])
            scene.render.border_min_y = float(border["min_y"])
            scene.render.border_max_y = float(border["max_y"])

        scene.render.resolution_percentage = int(spec["percent"])
        out = self.job.dir / spec["output"]
        out.parent.mkdir(parents=True, exist_ok=True)
        scene.render.filepath = str(out)
        if before is not None:
            before(scene, spec)
        bpy.ops.render.render(write_still=True)
        ms = (time.perf_counter() - started) * 1000.0
        self._last_engine = scene.render.engine
        self._passes.append(
            {
                "output": str(spec["output"]),
                "engine": scene.render.engine,
                "samples": int(spec["samples"]),
                "ms": round(ms, 3),
            }
        )
        return out

    def meta(self):
        """Print the RENDER_META line the Rust runner reads, and return it."""
        return emit_meta(
            bpy.app.version_string,
            self._last_engine or self.scene.render.engine,
            self._passes,
            round((time.perf_counter() - self._started) * 1000.0, 3),
            self._device,
        )


def emit_meta(blender, engine, passes, total_ms, device=None):
    """Print the RENDER_META line the Rust runner reads, and return it.

    A script that does not use `Stage` calls this once after rendering; the
    runner parses this line into its report and `render.json`.
    """
    report = {
        "blender": blender,
        "engine": engine,
        "passes": passes,
        "total_ms": total_ms,
    }
    if device is not None:
        report["device"] = device
    print(META_PREFIX + json.dumps(report, separators=(",", ":")), flush=True)
    return report


def linear(hex_colour):
    """An sRGB hex colour (#rrggbb) as the linear triple Blender paints with."""
    h = hex_colour.lstrip("#")
    if len(h) != 6:
        raise SystemExit(f"`{hex_colour}` is not a six-digit hex colour")
    v = [int(h[i : i + 2], 16) / 255.0 for i in (0, 2, 4)]
    return tuple(c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4 for c in v)


def import_obj(path):
    """Import one OBJ (kit-mesh writes Z-up) and return its new mesh objects."""
    before = set(bpy.data.objects)
    bpy.ops.wm.obj_import(filepath=str(path), forward_axis="Y", up_axis="Z")
    objects = [ob for ob in bpy.data.objects if ob not in before and ob.type == "MESH"]
    if not objects:
        raise SystemExit(f"{path} imported nothing")
    return objects


def weld_and_smooth(objects, weld, smooth_deg):
    """Weld each object's seams, then smooth by angle.

    kit-mesh leaves each band its own vertices: the renderer welds, then
    smooths what is round and leaves what is square. For a script that places
    its own camera and lights instead of using `Stage`.
    """
    limit = math.radians(smooth_deg)
    for ob in objects:
        bm = bmesh.new()
        bm.from_mesh(ob.data)
        bmesh.ops.remove_doubles(bm, verts=bm.verts, dist=weld)
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
        for edge in bm.edges:
            faces = edge.link_faces
            edge.smooth = len(faces) == 2 and faces[0].normal.angle(faces[1].normal, 0.0) < limit
        for face in bm.faces:
            face.smooth = True
        bm.to_mesh(ob.data)
        bm.free()


def aim_sun(sun, direction):
    """Point a sun down `direction` (the way the light travels)."""
    sun.rotation_euler = (
        Vector(direction).normalized().to_track_quat("-Z", "Y").to_euler()
    )


def set_world(world, colour=None, strength=None):
    """Set the world's flat background colour and/or strength."""
    background = world.node_tree.nodes["Background"]
    if colour is not None:
        background.inputs["Color"].default_value = (*colour, 1.0)
    if strength is not None:
        background.inputs["Strength"].default_value = float(strength)


def brightness(nodes, links):
    """How brightly a white surface here is lit (Shader to RGB): the cel measure."""
    white = nodes.new("ShaderNodeBsdfDiffuse")
    white.inputs["Color"].default_value = (1.0, 1.0, 1.0, 1.0)
    seen = nodes.new("ShaderNodeShaderToRGB")
    grey = nodes.new("ShaderNodeRGBToBW")
    links.new(white.outputs[0], seen.inputs[0])
    links.new(seen.outputs[0], grey.inputs[0])
    return grey.outputs[0]


def banded(nodes, links, lit, tones, steps):
    """The tone `tones` (shadow/mid/light hex) gives a measured brightness."""
    ramp = nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.interpolation = "CONSTANT"
    stops = ramp.color_ramp.elements
    stops[0].position = 0.0
    stops[0].color = (*linear(tones["shadow"]), 1.0)
    stops[1].position = float(steps[0])
    stops[1].color = (*linear(tones["mid"]), 1.0)
    top = stops.new(float(steps[1]))
    top.color = (*linear(tones["light"]), 1.0)
    links.new(lit, ramp.inputs["Fac"])
    return ramp.outputs["Color"]


def emit(nodes, links, colour):
    """A shader that is exactly `colour`: an emission node, lit by nothing."""
    flat = nodes.new("ShaderNodeEmission")
    if isinstance(colour, tuple):
        flat.inputs["Color"].default_value = colour
    else:
        links.new(colour, flat.inputs["Color"])
    return flat.outputs[0]


def over(nodes, links, lit, range_):
    """A measured brightness as a 0..1 data value over `range_`, as emission."""
    scaled = nodes.new("ShaderNodeMath")
    scaled.operation = "DIVIDE"
    scaled.use_clamp = True
    links.new(lit, scaled.inputs[0])
    scaled.inputs[1].default_value = float(range_)
    return emit(nodes, links, scaled.outputs[0])


def eevee_engine(scene):
    """The EEVEE engine identifier this Blender carries, or None."""
    prop = scene.render.bl_rna.properties.get("engine")
    available = [item.identifier for item in prop.enum_items] if prop else []
    for name in ("BLENDER_EEVEE", "BLENDER_EEVEE_NEXT"):
        if name in available:
            return name
    return None


def configure_cycles(scene):
    """Cycles' first GPU backend (Metal, OptiX, CUDA, HIP, oneAPI), else CPU.

    A factory-settings run starts with no compute device chosen, so Cycles
    renders on the CPU even where a backend exists. Returns the chosen device.
    """
    try:
        preferences = bpy.context.preferences.addons["cycles"].preferences
    except Exception:
        scene.cycles.device = "CPU"
        return "CPU"
    for backend in ("METAL", "OPTIX", "CUDA", "HIP", "ONEAPI"):
        try:
            preferences.compute_device_type = backend
        except Exception:
            continue
        preferences.get_devices()
        devices = [d for d in preferences.devices if d.type == backend]
        if devices:
            for device in preferences.devices:
                device.use = device.type == backend
            scene.cycles.device = "GPU"
            print(f"render_kit: cycles on {backend}: {', '.join(d.name for d in devices)}")
            return backend
    scene.cycles.device = "CPU"
    return "CPU"


def apply_view(scene, view):
    """The colour transform a pass's view names: Standard, Raw or a film transform."""
    if view == "standard":
        scene.view_settings.view_transform = "Standard"
        scene.view_settings.look = "None"
        scene.view_settings.exposure = 0.0
    elif view == "raw":
        scene.view_settings.view_transform = "Raw"
        scene.view_settings.look = "None"
        scene.view_settings.exposure = 0.0
    elif isinstance(view, dict) and "film" in view:
        film = view["film"]
        scene.view_settings.view_transform = film["transform"]
        scene.view_settings.look = film.get("look") or "None"
        scene.view_settings.exposure = float(film.get("exposure", 0.0))
    else:
        raise SystemExit(f"unknown view {view!r}")


def pixel_filter(filter_spec, default):
    """The pixel filter width a pass's `filter` names."""
    if filter_spec == "exact":
        return 0.0
    if filter_spec == "default":
        return default
    if isinstance(filter_spec, dict) and "width" in filter_spec:
        return float(filter_spec["width"])
    raise SystemExit(f"unknown filter {filter_spec!r}")


def depth_bits(depth):
    """The PNG bit depth a pass's `depth` names."""
    if depth == "eight":
        return 8
    if depth == "sixteen":
        return 16
    raise SystemExit(f"unknown depth {depth!r}")
