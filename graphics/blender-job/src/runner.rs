//! Run headless Blender on a job directory and check what it promised.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::job::write_file;
use crate::{Error, PassSpec};

/// Where Blender lives on macOS.
pub const MACOS_APP: &str = "/Applications/Blender.app/Contents/MacOS/Blender";

/// The line the render kit prints for the runner to read.
const META_PREFIX: &str = "RENDER_META ";

/// One job directory rendered by one collection script.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderRequest {
    /// The job directory holding `job.json` and `render_kit.py`.
    pub dir: PathBuf,
    /// The collection's Blender script.
    pub script: PathBuf,
    /// The job file inside `dir`, relative: `job.json` unless
    /// [`with_job_file`](Self::with_job_file) names another.
    pub job_file: PathBuf,
    /// Files (relative to `dir`) that a successful run must have written.
    pub expected: Vec<PathBuf>,
    /// Extra arguments appended after `--job <dir>/job.json`.
    pub extra_args: Vec<String>,
}

impl RenderRequest {
    pub fn new(
        dir: impl Into<PathBuf>,
        script: impl Into<PathBuf>,
        expected: Vec<PathBuf>,
    ) -> Self {
        Self {
            dir: dir.into(),
            script: script.into(),
            job_file: PathBuf::from("job.json"),
            expected,
            extra_args: Vec::new(),
        }
    }

    /// A request whose expected outputs are the passes' output paths.
    pub fn from_passes<P: PassSpec>(
        dir: impl Into<PathBuf>,
        script: impl Into<PathBuf>,
        passes: &[P],
    ) -> Self {
        Self::new(dir, script, outputs(passes))
    }

    /// Use a named job file inside `dir` instead of `job.json`, for a
    /// generator that keeps several jobs in one directory.
    pub fn with_job_file(mut self, file: impl Into<PathBuf>) -> Self {
        self.job_file = file.into();
        self
    }

    pub fn with_arg(mut self, arg: impl Into<String>) -> Self {
        self.extra_args.push(arg.into());
        self
    }
}

/// The output paths of a pass list, relative to the job directory.
pub fn outputs<P: PassSpec>(passes: &[P]) -> Vec<PathBuf> {
    passes
        .iter()
        .map(|pass| pass.output().to_path_buf())
        .collect()
}

/// How long one pass took, as the render kit timed it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PassTime {
    pub output: String,
    pub engine: String,
    pub samples: u32,
    pub ms: f64,
}

/// What a render run reports: Blender's version, engine and device, per-pass
/// and total times. Written to `render.json` beside the job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderReport {
    /// `bpy.app.version_string`, e.g. `5.2.3 LTS`.
    pub blender: String,
    /// The last engine rendered (`BLENDER_EEVEE`, `CYCLES`).
    pub engine: String,
    /// The Cycles backend chosen, e.g. `METAL`, or `CPU`; absent for EEVEE only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    pub passes: Vec<PassTime>,
    /// Time inside the renders, milliseconds.
    pub total_ms: f64,
    /// Wall time of the whole Blender process, milliseconds; filled by the runner.
    #[serde(default)]
    pub wall_ms: f64,
}

/// A Blender executable, resolved once.
#[derive(Debug, Clone)]
pub struct Blender {
    exe: PathBuf,
}

impl Blender {
    /// Resolve Blender from an explicit path, then `BLENDER`, then the macOS
    /// app, then an executable named `blender` on `PATH`.
    pub fn resolve(explicit: Option<&Path>) -> Result<Self, Error> {
        if let Some(path) = explicit {
            return Self::at(path);
        }
        if let Some(path) = std::env::var_os("BLENDER") {
            return Self::at(PathBuf::from(path));
        }
        if Path::new(MACOS_APP).is_file() {
            return Self::at(MACOS_APP);
        }
        if let Some(found) = search_path() {
            return Ok(Self { exe: found });
        }
        Err(Error::BlenderNotFound(MACOS_APP))
    }

    /// Use the Blender at `exe`, which must be a file.
    pub fn at(exe: impl Into<PathBuf>) -> Result<Self, Error> {
        let exe = exe.into();
        if !exe.is_file() {
            return Err(Error::BlenderMissing(exe));
        }
        Ok(Self { exe })
    }

    pub fn exe(&self) -> &Path {
        &self.exe
    }

    /// Run the collection's render script over a job, with
    /// `-b --factory-startup -P <script> -- --job <dir>/job.json` and any
    /// extra arguments.
    ///
    /// Every file in `expected` is removed before the run, so a stale picture
    /// can never pass as this run's; the run must exit successfully and write
    /// every one of them. The combined output goes to `render.log`, the kit's
    /// `RENDER_META` line is parsed into the report and written to
    /// `render.json`.
    pub fn render(&self, request: &RenderRequest) -> Result<RenderReport, Error> {
        let job = request.dir.join(&request.job_file);
        for relative in &request.expected {
            let path = request.dir.join(relative);
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(Error::Write { path, source });
                }
            }
        }

        let mut command = Command::new(&self.exe);
        command
            .arg("-b")
            .arg("--factory-startup")
            .arg("-P")
            .arg(&request.script)
            .arg("--")
            .arg("--job")
            .arg(&job);
        for arg in &request.extra_args {
            command.arg(arg);
        }

        let started = Instant::now();
        let output = command.output().map_err(|source| Error::Spawn {
            exe: self.exe.clone(),
            source,
        })?;
        let wall_ms = started.elapsed().as_secs_f64() * 1000.0;

        let log_path = request.dir.join("render.log");
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        write_file(&log_path, log.as_bytes())?;

        let tail = tail_lines(&log, 30);
        if !output.status.success() {
            return Err(Error::Failed {
                status: output.status.to_string(),
                job,
                log: log_path,
                tail,
            });
        }

        let missing: Vec<PathBuf> = request
            .expected
            .iter()
            .filter(|relative| !request.dir.join(relative).is_file())
            .cloned()
            .collect();
        if !missing.is_empty() {
            return Err(Error::Missing {
                missing,
                job,
                log: log_path,
                tail,
            });
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let meta = stdout
            .lines()
            .rev()
            .find_map(|line| line.strip_prefix(META_PREFIX))
            .ok_or_else(|| Error::NoMeta {
                job: job.clone(),
                log: log_path.clone(),
            })?;
        let mut report: RenderReport =
            serde_json::from_str(meta).map_err(|source| Error::BadMeta {
                job: job.clone(),
                log: log_path.clone(),
                source,
            })?;
        report.wall_ms = round_ms(wall_ms);

        let mut bytes = serde_json::to_vec_pretty(&report)?;
        bytes.push(b'\n');
        write_file(&request.dir.join("render.json"), &bytes)?;
        Ok(report)
    }
}

fn search_path() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join("blender"))
        .find(|candidate| candidate.is_file())
}

fn tail_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(count);
    lines[start..].join("\n")
}

fn round_ms(ms: f64) -> f64 {
    (ms * 1000.0).round() / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RenderSpec;

    /// Run the shell body as a fake `blender`, in a fresh directory holding a
    /// `job.json` and an empty script.
    #[cfg(unix)]
    fn rig(name: &str, body: &str) -> (PathBuf, Blender, RenderRequest) {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("blender-job-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch dir");
        fs::write(dir.join("job.json"), "{}\n").expect("job file");
        let script = dir.join("render.py");
        fs::write(&script, "# empty\n").expect("script file");
        let exe = dir.join("blender");
        let source = format!(
            "#!/bin/sh\n\
             dir=\n\
             prev=\n\
             for a in \"$@\"; do\n\
             \x20 if [ \"$prev\" = \"--job\" ]; then dir=$(dirname \"$a\"); fi\n\
             \x20 prev=\"$a\"\n\
             done\n\
             {body}\n"
        );
        fs::write(&exe, source).expect("fake blender");
        let mut permissions = fs::metadata(&exe).expect("metadata").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&exe, permissions).expect("chmod");
        let blender = Blender::at(&exe).expect("blender at fake");
        let request = RenderRequest::new(&dir, &script, vec![PathBuf::from("plate.png")]);
        (dir, blender, request)
    }

    #[cfg(unix)]
    const SUCCESS_BODY: &str = r#"
printf 'pixels' > "$dir/plate.png"
echo 'RENDER_META {"blender":"5.2.3 LTS","engine":"BLENDER_EEVEE","passes":[{"output":"plate.png","engine":"BLENDER_EEVEE","samples":16,"ms":12.5}],"total_ms":40.0}'
"#;

    #[test]
    fn a_missing_blender_is_an_error() {
        let missing = std::env::temp_dir().join("blender-job-no-such-blender");
        match Blender::at(&missing) {
            Err(Error::BlenderMissing(path)) => assert_eq!(path, missing),
            other => panic!("expected BlenderMissing, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_successful_render_reports_meta_and_writes_render_json() {
        let (dir, blender, request) = rig("success", SUCCESS_BODY);
        let report = blender.render(&request).expect("render");
        assert_eq!(report.blender, "5.2.3 LTS");
        assert_eq!(report.engine, "BLENDER_EEVEE");
        assert_eq!(report.device, None);
        assert_eq!(report.passes.len(), 1);
        assert_eq!(report.passes[0].output, "plate.png");
        assert_eq!(report.passes[0].samples, 16);
        assert_eq!(report.passes[0].ms, 12.5);
        assert_eq!(report.total_ms, 40.0);
        assert!(report.wall_ms >= 0.0);

        let written = fs::read_to_string(dir.join("render.json")).expect("render.json");
        let back: RenderReport = serde_json::from_str(&written).expect("parse render.json");
        assert_eq!(back, report);
        let log = fs::read_to_string(dir.join("render.log")).expect("render.log");
        assert!(log.contains("RENDER_META"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_named_job_file_is_passed_to_the_script() {
        let body = r#"
printf 'pixels' > "$dir/plate.png"
printf '%s\n' "$@" > "$dir/args.txt"
echo 'RENDER_META {"blender":"5.2.3 LTS","engine":"EEVEE","passes":[],"total_ms":1.0}'
"#;
        let (dir, blender, request) = rig("named-job", body);
        fs::write(dir.join("beauty.json"), "{}\n").expect("named job");
        let request = request.with_job_file("beauty.json");
        blender.render(&request).expect("render");
        let args = fs::read_to_string(dir.join("args.txt")).expect("args.txt");
        let args: Vec<&str> = args.lines().collect();
        let index = args.iter().position(|a| *a == "--job").expect("--job");
        let named = args[index + 1];
        assert!(named.ends_with("beauty.json"), "{named:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn extra_arguments_follow_the_job_argument() {
        let body = r#"
printf 'pixels' > "$dir/plate.png"
printf '%s\n' "$@" > "$dir/args.txt"
echo 'RENDER_META {"blender":"5.2.3 LTS","engine":"EEVEE","passes":[],"total_ms":1.0}'
"#;
        let (dir, blender, request) = rig("args", body);
        let request = request.with_arg("--frames").with_arg("3");
        blender.render(&request).expect("render");
        let args = fs::read_to_string(dir.join("args.txt")).expect("args.txt");
        let args: Vec<&str> = args.lines().collect();
        assert_eq!(args[args.len() - 2], "--frames");
        assert_eq!(args[args.len() - 1], "3");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_stale_output_is_removed_and_a_missing_one_fails() {
        let body = r#"
echo 'RENDER_META {"blender":"5.2.3 LTS","engine":"EEVEE","passes":[],"total_ms":1.0}'
"#;
        let (dir, blender, request) = rig("missing", body);
        fs::write(dir.join("plate.png"), "stale").expect("stale output");
        match blender.render(&request) {
            Err(Error::Missing { missing, .. }) => {
                assert_eq!(missing, vec![PathBuf::from("plate.png")]);
            }
            other => panic!("expected Missing, got {other:?}"),
        }
        assert!(
            !dir.join("plate.png").exists(),
            "the stale file was removed"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_process_reports_its_status_and_log_tail() {
        let body = "echo 'boom from blender' >&2\nexit 3";
        let (dir, blender, request) = rig("failed", body);
        match blender.render(&request) {
            Err(Error::Failed { status, tail, .. }) => {
                assert!(status.contains('3'), "status names the exit code: {status}");
                assert!(tail.contains("boom from blender"), "tail: {tail}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_run_without_meta_fails_even_when_outputs_exist() {
        let body = r#"
printf 'pixels' > "$dir/plate.png"
"#;
        let (dir, blender, request) = rig("no-meta", body);
        match blender.render(&request) {
            Err(Error::NoMeta { .. }) => {}
            other => panic!("expected NoMeta, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn outputs_are_the_passes_output_paths() {
        struct Pass(RenderSpec);
        impl PassSpec for Pass {
            fn render(&self) -> &RenderSpec {
                &self.0
            }
        }
        let passes = [
            Pass(RenderSpec::plate("plate.png", 16, 100)),
            Pass(RenderSpec::data("surface.png", 100)),
        ];
        assert_eq!(
            outputs(&passes),
            vec![PathBuf::from("plate.png"), PathBuf::from("surface.png")]
        );
    }
}
