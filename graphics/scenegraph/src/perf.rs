//! The frame meter: what a frame cost, dump-shaped.
//!
//! The `perf` dump AGENTS.md names ("fps from present-to-present wall time,
//! pose/flatten n=/present, flatten `cost`, GPU `submit`") — promoted from
//! the scene-view and scene-play spikes, which each carried a copy — plus
//! what tuning across a change needs: named backend phases, and a rolling
//! window of frame times (p50/p95/max, frames over budget), so a cost a
//! change adds shows as a number rather than a feel.
//!
//! Pure: the caller supplies every time (a frame's wall time from the
//! runtime — macroquad's `get_frame_time` works on wasm, where `Instant`
//! panics — and phase times from [`crate::Stopwatch`]). No I/O.

/// The dump's first line.
pub const VERSION: &str = "perf";

/// How many recent frames the window summarises.
pub const WINDOW: usize = 240;

/// One frame at 60 Hz, µs: frames over this count against the budget.
pub const BUDGET_60HZ_US: u64 = 16_667;

fn fmt_us(us: u64) -> String {
    if us >= 1000 {
        format!("{:.2}ms", us as f32 / 1000.0)
    } else {
        format!("{us}us")
    }
}

fn fmt_fps(fps: f32) -> String {
    if fps <= 0.0 {
        "—".into()
    } else if fps >= 100.0 {
        format!("{fps:.0}")
    } else {
        format!("{fps:.1}")
    }
}

/// A frame meter. Call [`Perf::begin`] at the top of a frame, add what the
/// frame spent, then [`Perf::finish`] with the frame's wall time.
#[derive(Clone, Debug)]
pub struct Perf {
    /// The last finished frame, dump-shaped.
    pub dump: String,
    /// One line for a HUD.
    pub headline: String,
    budget_us: u64,
    pose_us: u64,
    flatten_us: u64,
    flatten_n: u32,
    present_us: u64,
    /// Backend phases this frame, in the order first added.
    phases: Vec<(&'static str, u64)>,
    nodes: usize,
    census: String,
    submit: String,
    cost: String,
    ema_flatten_ms: f32,
    ema_present_ms: f32,
    fps: f32,
    ema_fps: f32,
    /// Recent frame times, µs, oldest first.
    window: std::collections::VecDeque<u64>,
}

impl Default for Perf {
    fn default() -> Self {
        Self::with_budget(BUDGET_60HZ_US)
    }
}

/// The window's summary: frame-time percentiles and the frames over budget.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Window {
    pub frames: usize,
    pub p50_us: u64,
    pub p95_us: u64,
    pub max_us: u64,
    pub over_budget: usize,
}

impl Perf {
    /// A meter whose budget is `budget_us` per frame.
    pub fn with_budget(budget_us: u64) -> Self {
        Self {
            dump: format!("{VERSION}\n"),
            headline: "flatten —".into(),
            budget_us,
            pose_us: 0,
            flatten_us: 0,
            flatten_n: 0,
            present_us: 0,
            phases: Vec::new(),
            nodes: 0,
            census: String::new(),
            submit: String::new(),
            cost: String::new(),
            ema_flatten_ms: 0.0,
            ema_present_ms: 0.0,
            fps: 0.0,
            ema_fps: 0.0,
            window: std::collections::VecDeque::with_capacity(WINDOW),
        }
    }

    pub fn begin(&mut self) {
        self.pose_us = 0;
        self.flatten_us = 0;
        self.flatten_n = 0;
        self.present_us = 0;
        self.phases.clear();
    }

    pub fn add_pose(&mut self, us: u64) {
        self.pose_us += us;
    }

    pub fn add_flatten(&mut self, us: u64) {
        self.flatten_us += us;
        self.flatten_n += 1;
    }

    pub fn add_present(&mut self, us: u64) {
        self.present_us += us;
    }

    /// A named backend phase (`plan`, `mirror`, `scene`, `post`…); repeated
    /// names accumulate.
    pub fn add_phase(&mut self, name: &'static str, us: u64) {
        match self.phases.iter_mut().find(|(n, _)| *n == name) {
            Some((_, total)) => *total += us,
            None => self.phases.push((name, us)),
        }
    }

    /// Flatten's own phase times (`FlattenCost::dump`).
    pub fn set_cost(&mut self, cost: String) {
        self.cost = cost;
    }

    /// Close the frame. `frame_us` is its wall time (present to present);
    /// 0 or an outlier (a first frame, an alt-tab pause) is left out of the
    /// rates and the window.
    pub fn finish(&mut self, frame_us: u64, nodes: usize, census: String, submit: String) {
        self.observe_interval_us(frame_us);
        self.nodes = nodes;
        self.census = census;
        self.submit = submit;
        let f = self.flatten_us as f32 / 1000.0;
        let p = self.present_us as f32 / 1000.0;
        if self.ema_flatten_ms <= 0.0 {
            self.ema_flatten_ms = f;
            self.ema_present_ms = p;
        } else {
            self.ema_flatten_ms = self.ema_flatten_ms * 0.85 + f * 0.15;
            self.ema_present_ms = self.ema_present_ms * 0.85 + p * 0.15;
        }
        self.dump = self.format();
        let w = self.window();
        self.headline = format!(
            "{} fps  p95 {}  over {}/{}  flatten {} n={}  present {}",
            fmt_fps(self.ema_fps),
            fmt_us(w.p95_us),
            w.over_budget,
            w.frames,
            fmt_us(self.flatten_us),
            self.flatten_n,
            fmt_us(self.present_us),
        );
    }

    fn observe_interval_us(&mut self, us: u64) {
        if !(100..5_000_000).contains(&us) {
            return;
        }
        self.fps = 1_000_000.0 / us as f32;
        self.ema_fps = if self.ema_fps <= 0.0 {
            self.fps
        } else {
            self.ema_fps * 0.85 + self.fps * 0.15
        };
        if self.window.len() == WINDOW {
            self.window.pop_front();
        }
        self.window.push_back(us);
    }

    /// The recent frames, summarised.
    pub fn window(&self) -> Window {
        if self.window.is_empty() {
            return Window::default();
        }
        let mut sorted: Vec<u64> = self.window.iter().copied().collect();
        sorted.sort_unstable();
        let at = |q: f32| sorted[((sorted.len() - 1) as f32 * q).round() as usize];
        Window {
            frames: sorted.len(),
            p50_us: at(0.50),
            p95_us: at(0.95),
            max_us: *sorted.last().unwrap(),
            over_budget: sorted.iter().filter(|&&us| us > self.budget_us).count(),
        }
    }

    fn format(&self) -> String {
        let mut out = format!("{VERSION}\n");
        out.push_str(&format!(
            "fps={} ema={}\n",
            fmt_fps(self.fps),
            fmt_fps(self.ema_fps)
        ));
        let w = self.window();
        out.push_str(&format!(
            "window frames={} p50={} p95={} max={} over={} budget={}\n",
            w.frames,
            fmt_us(w.p50_us),
            fmt_us(w.p95_us),
            fmt_us(w.max_us),
            w.over_budget,
            fmt_us(self.budget_us),
        ));
        out.push_str(&format!(
            "pose={} flatten={} n={} present={}\n",
            fmt_us(self.pose_us),
            fmt_us(self.flatten_us),
            self.flatten_n,
            fmt_us(self.present_us),
        ));
        out.push_str(&format!(
            "ema flatten={:.2}ms present={:.2}ms\n",
            self.ema_flatten_ms, self.ema_present_ms
        ));
        if !self.phases.is_empty() {
            out.push_str("phases");
            for (name, us) in &self.phases {
                out.push_str(&format!(" {name}={}", fmt_us(*us)));
            }
            out.push('\n');
        }
        if !self.cost.is_empty() {
            out.push_str(&self.cost);
        }
        out.push_str(&format!("nodes={}\n", self.nodes));
        out.push_str(&self.census);
        out.push_str(&self.submit);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The spikes' dump, still: its lines, in its order, plus the window.
    #[test]
    fn dump_is_perf() {
        let mut p = Perf::default();
        p.begin();
        p.add_flatten(9040);
        p.add_flatten(9100);
        p.add_present(1200);
        p.add_pose(300);
        p.add_phase("plan", 2500);
        p.add_phase("post", 400);
        p.add_phase("plan", 500);
        p.set_cost("cost\nmatrix=0.40ms prims=3.10ms labels=9.40ms\n".into());
        p.finish(
            33_333,
            179,
            "census\nquads=40 meshes=50\n".into(),
            "submit\nquads=18 meshes=22\n".into(),
        );
        let d = p.dump.clone();
        assert!(d.starts_with("perf\n"), "{d}");
        assert!(d.contains("fps=30.0 ema=30.0"), "{d}");
        assert!(d.contains("window frames=1 p50=33.33ms"), "{d}");
        assert!(d.contains("over=1 budget=16.67ms"), "{d}");
        assert!(d.contains("flatten=18.14ms n=2"), "{d}");
        assert!(d.contains("present=1.20ms"), "{d}");
        assert!(d.contains("phases plan=3.00ms post=400us"), "{d}");
        assert!(d.contains("cost\nmatrix=0.40ms"), "{d}");
        assert!(d.contains("nodes=179"), "{d}");
        assert!(d.contains("census\nquads=40"), "{d}");
        assert!(d.contains("submit\nquads=18"), "{d}");
        assert!(p.headline.contains("30.0 fps"), "{}", p.headline);
    }

    /// The window keeps the last `WINDOW` frames, ranks them, and counts the
    /// ones over budget; a pause is left out.
    #[test]
    fn the_window_ranks_recent_frames() {
        let mut p = Perf::default();
        for i in 0..(WINDOW + 10) as u64 {
            p.begin();
            // Mostly 10 ms, every 20th a 40 ms hitch.
            let us = if i % 20 == 0 { 40_000 } else { 10_000 };
            p.finish(us, 0, String::new(), String::new());
        }
        p.begin();
        p.finish(9_000_000, 0, String::new(), String::new());
        let w = p.window();
        assert_eq!(w.frames, WINDOW);
        assert_eq!(w.p50_us, 10_000);
        assert_eq!(w.max_us, 40_000);
        assert_eq!(w.over_budget, WINDOW / 20);
    }
}
