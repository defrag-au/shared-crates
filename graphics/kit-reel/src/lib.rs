//! A film of a rigged model, written as a script.
//!
//! ```text
//! // Comments run from `//` to the end of the line.
//! fps      24
//! canvas   1280x720
//! length   22.8                 // seconds
//! lens     85 f5.6              // millimetres, and the aperture
//! shutter  0.4                  // the share of a frame's time it is open
//! stage    sun 36 55            // whatever the set it is filmed on asks for
//!
//! pose     asleep  z -0.3 pod.nod 0.3 brow 0.32
//! pose     hail    swing.right 1.75 lift.right 0.6 open.right
//!
//! key      0.0   asleep         // in this pose at this time
//! key      0.5   asleep         // still in it: a hold
//! key      1.8                  // as built
//! key      6.4   hail twist.right 0.3
//!
//! plant    leg.left leg.right forward x up z
//! walk     12..17.6 gait walk cycles 3 ready 0.55 pace 0.22
//! spring   aerial.fore against pod.nod sways 1.5 dies 0.14 thrown 2 most 0.55
//!
//! follow   x
//! shot     0.0   bearing -30->-24 above 10->8 frame 2.7->2.4 height 1.55->1.7
//! shot     2.3   bearing -12->-20 above 5->6 frame 1.55 height 2.05 lead 0.4
//! ```
//!
//! Between two keys the model eases from one pose to the next; a key's
//! items are a pose's (`kit_rig::script`), laid over the model as built.
//! `pose` names one for this film, beside the rig's own.
//!
//! `plant` keeps chains' feet where they stand whenever the body moves:
//! lower `z` in a pose and the legs fold under it. A `walk` takes the body
//! and the legs from its start to its end: it gets ready (sinking onto one
//! foot), walks its cycles getting up to pace and slowing over `pace` of
//! the way, and comes to rest that far on. What its gait sways (arms, a
//! head) it takes over from the keys as it gets ready and hands back as it
//! comes to rest; everything else stays the keys' throughout, so a model
//! can wave as it walks.
//!
//! A `spring` is a channel thrown by others' turning: an aerial on a body.
//! It sways `sways` times a second, dies away at `dies` (1 is at once), is
//! thrown `thrown` hard, and leans no more than `most`.
//!
//! A `shot` starts at its time and runs to the next, where the film cuts.
//! It looks at a point `height` up and `lead` ahead of the model, from
//! `bearing` degrees round from straight ahead of it and `above` degrees
//! over level, far enough off to frame `frame` metres above and below that
//! point. Every figure is one held or `from->to`, eased over the shot
//! (`ease linear` for an even glide). `follow` names the channel that
//! carries the model along, so the camera keeps up with it.
//!
//! [`Reel::load`] reads a script against a rig and plays it through once,
//! so everything wrong with it is found before a frame is drawn: a name
//! nothing declares, a pose past a stop, a foot under the ground, a leg
//! out of reach, a bone that jumps between frames. Each is reported with
//! the line of the key or walk it happens under. [`Film::at`] is then the
//! pose at any instant, and [`Reel::frames`] every frame's moves and
//! camera, as its shutter opens and as it closes.

use std::collections::{BTreeMap, BTreeSet};

use kit_parts::parts::Affine;
use kit_parts::V3;
use kit_rig::moves::{length, mul, rigid, sub, unit};
use kit_rig::script::unknown;
use kit_rig::{Body, Carry, Fault, Joint, Partial, Pose, Remedy, Rig, ScriptError, Search, Words};

/// A pose held at a time.
#[derive(Debug, Clone, PartialEq)]
pub struct Key {
    pub line: usize,
    pub at: f32,
    pub pose: Partial,
}

/// A walk from one time to another.
#[derive(Debug, Clone, PartialEq)]
pub struct Walk {
    pub line: usize,
    pub span: [f32; 2],
    pub gait: String,
    /// How many cycles of its legs it takes.
    pub cycles: f32,
    /// How long it takes to get ready, and again to come to rest, seconds.
    pub ready: f32,
    /// The share of the walking spent getting up to pace, and again
    /// slowing.
    pub pace: f32,
}

/// A channel thrown by others' turning.
#[derive(Debug, Clone, PartialEq)]
pub struct Spring {
    pub channel: usize,
    pub against: Vec<usize>,
    pub sways: f32,
    pub dies: f32,
    pub thrown: f32,
    pub most: f32,
}

/// The chains whose feet stay where they stand, and the channels that
/// carry the body ahead and up over them.
#[derive(Debug, Clone, PartialEq)]
pub struct Plant {
    pub chains: Vec<usize>,
    pub forward: usize,
    pub up: usize,
}

/// One camera position. Degrees and metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub bearing: f32,
    pub above: f32,
    pub frame: f32,
    pub height: f32,
    pub lead: f32,
}

impl View {
    fn blend(self, to: View, t: f32) -> View {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        View {
            bearing: mix(self.bearing, to.bearing),
            above: mix(self.above, to.above),
            frame: mix(self.frame, to.frame),
            height: mix(self.height, to.height),
            lead: mix(self.lead, to.lead),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ease {
    Smooth,
    Linear,
}

/// A shot: it glides from its first view to its last until the next shot
/// starts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shot {
    pub line: usize,
    pub start: f32,
    pub from: View,
    pub to: View,
    pub ease: Ease,
}

/// Where the camera is: it looks at `target` from `distance` away along
/// `toward` (which points from the target to the camera).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub target: V3,
    pub toward: V3,
    pub distance: f32,
    pub focal_mm: f32,
    pub fstop: f32,
    /// Half the height it frames at its target, metres.
    pub frame: f32,
}

/// One frame of the film: every bone's move and the camera as its shutter
/// opens, and as it closes (in the same shot, even on the frame before a
/// cut).
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    /// Its number in the whole film.
    pub number: u32,
    pub at: f32,
    pub moves: Vec<Affine>,
    pub camera: Camera,
    pub moves_closing: Vec<Affine>,
    pub camera_closing: Camera,
}

/// A film as written.
#[derive(Debug, Clone, PartialEq)]
pub struct Reel {
    /// The rig it was read against, with this film's own poses added.
    pub rig: Rig,
    pub fps: u32,
    pub canvas: [u32; 2],
    /// Seconds.
    pub length: f32,
    pub focal_mm: f32,
    pub fstop: f32,
    pub shutter: f32,
    /// How many times a frame the springs are worked out.
    pub fine: u32,
    pub keys: Vec<Key>,
    pub walks: Vec<Walk>,
    pub springs: Vec<Spring>,
    pub plant: Option<Plant>,
    pub shots: Vec<Shot>,
    /// The channel that carries the model along, and the way it goes.
    pub follow: Option<(usize, V3)>,
    /// What the set asks for, by name: the line it is on and its figures.
    pub stage: BTreeMap<String, (usize, Vec<f32>)>,
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 0 to 1 over 0 to 1: getting up to pace over the first `share`, steady,
/// then slowing over the last.
fn paced(u: f32, share: f32) -> f32 {
    let u = u.clamp(0.0, 1.0);
    if share <= 0.0 {
        return u;
    }
    let top = 1.0 / (1.0 - share);
    if u < share {
        top * u * u / (2.0 * share)
    } else if u <= 1.0 - share {
        top * (u - share / 2.0)
    } else {
        1.0 - top * (1.0 - u) * (1.0 - u) / (2.0 * share)
    }
}

/// `a` or `a->b`.
fn glide(w: &mut Words, what: &str) -> Result<[f32; 2], ScriptError> {
    let word = w.word(what)?;
    let ends = match word.split_once("->") {
        Some((a, b)) => Words::number_of(a).zip(Words::number_of(b)),
        None => Words::number_of(word).map(|a| (a, a)),
    };
    match ends {
        Some((a, b)) => Ok([a, b]),
        None => w.err(format!(
            "expected {what} as a number or `from->to`, found `{word}`"
        )),
    }
}

impl Reel {
    /// Read a film against the rig it poses. Names and stops are checked
    /// here; [`Reel::load`] also plays it through.
    pub fn parse(src: &str, rig: &Rig) -> Result<Reel, ScriptError> {
        let mut reel = Reel {
            rig: rig.clone(),
            fps: 24,
            canvas: [1280, 720],
            length: 0.0,
            focal_mm: 50.0,
            fstop: 5.6,
            shutter: 0.5,
            fine: 8,
            keys: Vec::new(),
            walks: Vec::new(),
            springs: Vec::new(),
            plant: None,
            shots: Vec::new(),
            follow: None,
            stage: BTreeMap::new(),
        };
        let mut last = 0;
        for mut w in Words::lines(src) {
            last = w.line;
            let head = w.word("a direction")?;
            match head {
                "fps" | "fine" => {
                    let n = w.number(head)?;
                    if n < 1.0 || n.fract() != 0.0 {
                        return w.err(format!("`{head}` is a whole number, 1 or more"));
                    }
                    if head == "fps" {
                        reel.fps = n as u32;
                    } else {
                        reel.fine = n as u32;
                    }
                    w.end()?;
                }
                "canvas" => {
                    let word = w.word("a size as 1280x720")?;
                    let size = word
                        .split_once('x')
                        .and_then(|(a, b)| Some([a.parse::<u32>().ok()?, b.parse::<u32>().ok()?]));
                    match size {
                        Some(size) if size[0] > 0 && size[1] > 0 => reel.canvas = size,
                        _ => return w.err(format!("expected a size as 1280x720, found `{word}`")),
                    }
                    w.end()?;
                }
                "length" => {
                    reel.length = w.number("seconds")?;
                    w.end()?;
                }
                "lens" => {
                    reel.focal_mm = w.number("millimetres")?;
                    if let Some(word) = w.peek() {
                        match word.strip_prefix('f').and_then(Words::number_of) {
                            Some(f) if f > 0.0 => reel.fstop = f,
                            _ => {
                                return w
                                    .err(format!("expected an aperture as f5.6, found `{word}`"))
                            }
                        }
                        w.word("an aperture")?;
                    }
                    if reel.focal_mm <= 0.0 {
                        return w.err("a lens is longer than nothing");
                    }
                    w.end()?;
                }
                "shutter" => {
                    reel.shutter = w.number("a share of a frame")?;
                    if !(0.0..=1.0).contains(&reel.shutter) {
                        return w.err("the shutter is open for 0 to 1 of a frame");
                    }
                    w.end()?;
                }
                "stage" => {
                    let name = w.word("a setting's name")?.to_string();
                    let mut figures = Vec::new();
                    while !w.done() {
                        figures.push(w.number("a figure")?);
                    }
                    if reel.stage.insert(name.clone(), (w.line, figures)).is_some() {
                        return w.err(format!("the stage's `{name}` is already set"));
                    }
                }
                "pose" => {
                    let name = w.word("the pose's name")?.to_string();
                    if reel.rig.poses.contains_key(&name) {
                        return w.err(format!("there is already a pose `{name}`"));
                    }
                    if reel.rig.skeleton.channel(&name).is_some() {
                        return w.err(format!("`{name}` is a channel, so it cannot name a pose"));
                    }
                    let partial = reel.rig.items(&mut w)?;
                    reel.rig.poses.insert(name, partial);
                }
                "key" => {
                    let at = w.number("a time")?;
                    if reel.keys.last().is_some_and(|k| k.at >= at) {
                        return w.err("a key comes after the one before it");
                    }
                    let pose = reel.rig.items(&mut w)?;
                    reel.keys.push(Key {
                        line: w.line,
                        at,
                        pose,
                    });
                }
                "plant" => {
                    let mut plant = Plant {
                        chains: Vec::new(),
                        forward: usize::MAX,
                        up: usize::MAX,
                    };
                    while !w.done() {
                        if w.take("forward") {
                            plant.forward = reel.rig.channel(&mut w)?;
                        } else if w.take("up") {
                            plant.up = reel.rig.channel(&mut w)?;
                        } else {
                            let name = w.word("a chain")?;
                            match reel.rig.skeleton.chain(name) {
                                Some(chain) => plant.chains.push(chain),
                                None => {
                                    return w.err(unknown(
                                        "chain",
                                        name,
                                        reel.rig.skeleton.chains.iter().map(|c| c.name.as_str()),
                                    ));
                                }
                            }
                        }
                    }
                    if plant.forward == usize::MAX || plant.up == usize::MAX {
                        return w.err("`plant` needs its `forward` and `up` channels");
                    }
                    reel.plant = Some(plant);
                }
                "walk" => {
                    let span = w.range("when it walks")?;
                    w.expect("gait")?;
                    let gait = w.word("a gait")?.to_string();
                    if !reel.rig.gaits.contains_key(&gait) {
                        return w.err(unknown(
                            "gait",
                            &gait,
                            reel.rig.gaits.keys().map(String::as_str),
                        ));
                    }
                    let (mut cycles, mut ready, mut pace) = (1.0, 0.5, 0.2);
                    while !w.done() {
                        let key = w.word("a setting")?;
                        let slot = match key {
                            "cycles" => &mut cycles,
                            "ready" => &mut ready,
                            "pace" => &mut pace,
                            other => return w.err(format!("a walk has no `{other}`")),
                        };
                        *slot = w.number(key)?;
                    }
                    if cycles <= 0.0 || ready <= 0.0 || !(0.0..0.5).contains(&pace) {
                        return w.err(
                            "a walk's cycles and ready are more than nothing, its pace 0 to 0.5",
                        );
                    }
                    if span[1] - span[0] <= 2.0 * ready {
                        return w.err(
                            "the walk is no longer than its getting ready and coming to rest",
                        );
                    }
                    if reel
                        .walks
                        .last()
                        .is_some_and(|before| before.span[1] > span[0])
                    {
                        return w.err("a walk starts after the one before it ends");
                    }
                    reel.walks.push(Walk {
                        line: w.line,
                        span,
                        gait,
                        cycles,
                        ready,
                        pace,
                    });
                }
                "spring" => {
                    let channel = reel.rig.channel(&mut w)?;
                    w.expect("against")?;
                    let mut spring = Spring {
                        channel,
                        against: Vec::new(),
                        sways: 1.0,
                        dies: 0.2,
                        thrown: 1.0,
                        most: f32::INFINITY,
                    };
                    while !w.done() {
                        let slot = match w.peek() {
                            Some("sways") => &mut spring.sways,
                            Some("dies") => &mut spring.dies,
                            Some("thrown") => &mut spring.thrown,
                            Some("most") => &mut spring.most,
                            _ => {
                                spring.against.push(reel.rig.channel(&mut w)?);
                                continue;
                            }
                        };
                        let key = w.word("a setting")?;
                        *slot = w.number(key)?;
                    }
                    if spring.against.is_empty() {
                        return w.err("a spring is thrown by at least one channel");
                    }
                    if spring.sways <= 0.0 || spring.dies < 0.0 || spring.most <= 0.0 {
                        return w
                            .err("a spring sways and leans more than nothing, and does not grow");
                    }
                    reel.springs.push(spring);
                }
                "follow" => {
                    let channel = reel.rig.channel(&mut w)?;
                    w.end()?;
                    let along = reel.rig.skeleton.bones.iter().find_map(|bone| {
                        let kit_rig::Carry::Joints(drives) = &bone.carry else {
                            return None;
                        };
                        drives.iter().find_map(|d| match d.joint {
                            Joint::Slide { along } if d.channel == channel => {
                                Some(mul(along, d.by))
                            }
                            _ => None,
                        })
                    });
                    match along {
                        Some(along) => reel.follow = Some((channel, along)),
                        None => return w.err("the camera can follow a channel that slides a bone"),
                    }
                }
                "shot" => {
                    let start = w.number("a time")?;
                    if reel.shots.last().is_some_and(|s| s.start >= start) {
                        return w.err("a shot starts after the one before it");
                    }
                    let mut ends: BTreeMap<&str, [f32; 2]> = BTreeMap::new();
                    let mut ease = Ease::Smooth;
                    while !w.done() {
                        let key = w.word("a setting")?;
                        match key {
                            "bearing" | "above" | "frame" | "height" | "lead" => {
                                ends.insert(key, glide(&mut w, key)?);
                            }
                            "ease" => {
                                ease = match w.word("`smooth` or `linear`")? {
                                    "smooth" => Ease::Smooth,
                                    "linear" => Ease::Linear,
                                    other => {
                                        return w.err(format!(
                                            "expected `smooth` or `linear`, found `{other}`"
                                        ));
                                    }
                                };
                            }
                            other => return w.err(format!("a shot has no `{other}`")),
                        }
                    }
                    let Some(frame) = ends.get("frame").copied() else {
                        return w.err("a shot needs its `frame`: how much it shows");
                    };
                    if frame[0] <= 0.0 || frame[1] <= 0.0 {
                        return w.err("a shot frames more than nothing");
                    }
                    let end = |key: &str, k: usize| ends.get(key).map_or(0.0, |e| e[k]);
                    let view = |k: usize| View {
                        bearing: end("bearing", k),
                        above: end("above", k),
                        frame: frame[k],
                        height: end("height", k),
                        lead: end("lead", k),
                    };
                    reel.shots.push(Shot {
                        line: w.line,
                        start,
                        from: view(0),
                        to: view(1),
                        ease,
                    });
                }
                other => return w.err(format!("no direction `{other}`")),
            }
        }
        let whole = |message: &str| ScriptError {
            line: last,
            message: message.to_string(),
        };
        if reel.length <= 0.0 {
            return Err(whole("the film needs its `length`"));
        }
        match reel.shots.first() {
            Some(first) if first.start <= 0.0 => {}
            _ => return Err(whole("the film needs a `shot` from its start, at 0")),
        }
        if let Some(walk) = reel.walks.iter().find(|walk| walk.span[1] > reel.length) {
            return Err(ScriptError {
                line: walk.line,
                message: "the walk runs past the film's end".to_string(),
            });
        }
        Ok(reel)
    }

    /// The pose the keys give at `t`, before anything is planted or
    /// thrown.
    fn keyed(&self, t: f32) -> Pose {
        let after = self.keys.iter().position(|key| key.at > t);
        match after {
            Some(0) => self.rig.pose(&self.keys[0].pose),
            None => match self.keys.last() {
                Some(key) => self.rig.pose(&key.pose),
                None => self.rig.skeleton.rest(),
            },
            Some(k) => {
                let (from, to) = (&self.keys[k - 1], &self.keys[k]);
                let share = smooth((t - from.at) / (to.at - from.at));
                self.rig
                    .pose(&from.pose)
                    .blend(&self.rig.pose(&to.pose), share)
            }
        }
    }

    /// The pose at `t`, before the springs are thrown.
    fn steady(&self, t: f32) -> Result<Pose, Fault> {
        let sk = &self.rig.skeleton;
        // How far the walks before now have carried it, by channel.
        let mut on: BTreeMap<usize, f32> = BTreeMap::new();
        for walk in &self.walks {
            let gait = &self.rig.gaits[&walk.gait];
            let [start, end] = walk.span;
            let far = gait.stride * walk.cycles;
            if t >= end {
                *on.entry(gait.forward).or_default() += far;
                continue;
            }
            if t <= start {
                continue;
            }
            // How far into the walk's own way of moving it is: 0 standing,
            // 1 walking.
            let (walking, share) = if t < start + walk.ready {
                let share = smooth((t - start) / walk.ready);
                (gait.ready(sk, share)?, share)
            } else if t > end - walk.ready {
                let share = smooth((end - t) / walk.ready);
                let mut pose = gait.ready(sk, share)?;
                pose.0[gait.forward] = far;
                (pose, share)
            } else {
                // The walk's own clock: wherever it is, a planted foot
                // stays put.
                let u = (t - start - walk.ready) / (end - start - 2.0 * walk.ready);
                let gone = far * paced(u, walk.pace);
                let mut pose = gait.after(sk, gait.poised() + gone / gait.stride)?;
                pose.0[gait.forward] -= gait.stride * gait.poised();
                (pose, 1.0)
            };
            // The walk takes the body and the legs outright. What it only
            // sways it takes over from the keys as it gets ready and hands
            // back as it comes to rest; everything else stays the keys'.
            let mut pose = self.keyed(t);
            for sway in &gait.sways {
                pose.0[sway.channel] =
                    walking.0[sway.channel] + pose.0[sway.channel] * (1.0 - share);
            }
            let legs = gait.steps.iter().flat_map(|step| {
                let chain = &sk.chains[step.chain];
                chain
                    .hinges
                    .into_iter()
                    .chain(chain.toes.map(|(channel, _)| channel))
            });
            for channel in legs.chain([gait.forward, gait.up]) {
                pose.0[channel] = walking.0[channel];
            }
            for (channel, far) in on {
                pose.0[channel] += far;
            }
            return Ok(pose);
        }
        let mut pose = self.keyed(t);
        if let Some(plant) = &self.plant {
            let ankle = [-pose.0[plant.forward], -pose.0[plant.up]];
            for &chain in &plant.chains {
                let toes = sk.chains[chain]
                    .toes
                    .map_or(0.0, |(channel, _)| pose.0[channel]);
                sk.plant(&mut pose, chain, ankle, 0.0, toes)?;
            }
        }
        for (channel, far) in on {
            pose.0[channel] += far;
        }
        Ok(pose)
    }

    /// The line that says what the model does at `t`: the walk it is in,
    /// or the key before.
    fn line_at(&self, t: f32) -> usize {
        if let Some(walk) = self
            .walks
            .iter()
            .find(|walk| walk.span[0] < t && t < walk.span[1])
        {
            return walk.line;
        }
        self.keys
            .iter()
            .rev()
            .find(|key| key.at <= t)
            .or(self.keys.first())
            .map_or(1, |key| key.line)
    }

    fn wrong(&self, t: f32, message: String) -> ScriptError {
        ScriptError {
            line: self.line_at(t),
            message: format!("at {t:.2} s {message}"),
        }
    }

    /// The channels the film sets for itself at `t`, which no key can: a
    /// planted leg's hinges and whatever carries the body over it, a sprung
    /// follower, and what a walk under way swings.
    fn held(&self, t: f32) -> BTreeSet<usize> {
        let sk = &self.rig.skeleton;
        let mut held = BTreeSet::new();
        for &chain in self.plant.iter().flat_map(|plant| &plant.chains) {
            let chain = &sk.chains[chain];
            held.extend(chain.hinges);
            held.extend(chain.toes.map(|(channel, _)| channel));
            let top = sk.bones.iter().position(|bone| {
                matches!(&bone.carry, Carry::Joints(drives)
                    if drives.iter().any(|drive| drive.channel == chain.hinges[0]))
            });
            held.extend(top.into_iter().flat_map(|bone| sk.drivers(bone)));
        }
        held.extend(self.springs.iter().map(|spring| spring.channel));
        for walk in &self.walks {
            if (walk.span[0]..=walk.span[1]).contains(&t) {
                let gait = &self.rig.gaits[&walk.gait];
                held.extend(gait.sways.iter().map(|sway| sway.channel));
            }
        }
        held
    }

    /// What to say after a clash that starts at `t`: the one channel a key
    /// could change least to clear it, where there is one. A clash mostly
    /// starts part way to a key, where a hair's change would do, and one
    /// pair of bones often hands over to another as it goes on. So it is
    /// followed for as long as anything is through anything, and the
    /// channel is spoken of where it has gone furthest, the value its key
    /// gave it, with what leaves nothing crossing there. Failing that, it
    /// is what parts the first two at `t`.
    fn remedy(&self, body: &Body, film: &Film, t: f32, fault: &Fault) -> String {
        let sk = &self.rig.skeleton;
        let Fault::Through { a, b } = fault else {
            return String::new();
        };
        let (Some(a), Some(b)) = (sk.bone(a), sk.bone(b)) else {
            return String::new();
        };
        let name = |channel: usize| &sk.channels[channel].name;
        let Some(first) = body.remedy(sk, &film.at(t), (a, b), &self.held(t), Search::FINE) else {
            return ": no one joint a key sets would part them".to_string();
        };
        let away = (first.from - first.to).signum();
        let step = 1.0 / self.fps as f32;
        let mut worst = (t, first.from);
        for frame in 1.. {
            let then = t + step * frame as f32;
            let pose = film.at(then);
            if then > self.length || body.through(sk, &sk.moves(&pose)).is_empty() {
                break;
            }
            if (pose.0[first.channel] - worst.1) * away > 0.0 {
                worst = (then, pose.0[first.channel]);
            }
        }
        // A channel and the one a mirrored rig gives the other side.
        let twins: BTreeMap<usize, usize> = (self.rig.sides.iter())
            .flat_map(|(one, other)| [(one, other), (other, one)])
            .flat_map(|(one, other)| {
                sk.channels.iter().enumerate().filter_map(move |(k, c)| {
                    let twin = format!("{}{other}", c.name.strip_suffix(one.as_str())?);
                    Some((k, sk.channel(&twin)?))
                })
            })
            .collect();
        let whole = body.remedy_all(
            sk,
            &film.at(worst.0),
            &self.held(worst.0),
            &twins,
            Search::FINE,
        );
        // Both sides at once are spoken of as a pose sets them: by the
        // name without a side.
        let both = |remedy: &Remedy| {
            let sided = name(remedy.channel);
            let side = (self.rig.sides.iter())
                .flat_map(|(one, other)| [one, other])
                .find(|side| remedy.twin.is_some() && sided.ends_with(side.as_str()));
            side.map_or(sided.as_str(), |side| &sided[..sided.len() - side.len()])
                .to_string()
        };
        match whole {
            Some(remedy) if worst.0 > t => format!(
                ": `{}` is {:.2} by {:.2} s, and {:.2} would clear it",
                both(&remedy),
                remedy.from,
                worst.0,
                remedy.to
            ),
            Some(remedy) => format!(
                ": `{}` is {:.2} here, and {:.2} would clear it",
                both(&remedy),
                remedy.from,
                remedy.to
            ),
            None => format!(
                ": `{}` is {:.2} here, and {:.2} would part them",
                name(first.channel),
                first.from,
                first.to
            ),
        }
    }

    /// Read a film and play it through, so that everything wrong with it is
    /// found now: see the crate's own words.
    pub fn load(src: &str, rig: &Rig) -> Result<(Reel, Film), ScriptError> {
        Self::checked(src, rig, None)
    }

    /// As [`Reel::load`], and with the model's surfaces to hand: a frame
    /// that puts one bone through another is refused too.
    pub fn load_clad(src: &str, rig: &Rig, body: &Body) -> Result<(Reel, Film), ScriptError> {
        Self::checked(src, rig, Some(body))
    }

    fn checked(src: &str, rig: &Rig, body: Option<&Body>) -> Result<(Reel, Film), ScriptError> {
        let reel = Reel::parse(src, rig)?;
        let film = Film::new(&reel)?;
        let sk = &reel.rig.skeleton;
        let step = 1.0 / reel.fps as f32;
        // A frame is cut into eight: a bone that moves smoothly spreads its
        // path over them, even braking to a stop or turning back; one that
        // jumps makes nearly all of it in one.
        const PARTS: usize = 8;
        const PROBE: V3 = [0.6, 0.9, 1.5];
        for number in 0..reel.count() {
            let t = number as f32 * step;
            let pose = film.at(t);
            if let Some(fault) = sk.faults(&pose).into_iter().next() {
                return Err(reel.wrong(t, fault.to_string()));
            }
            let moves = sk.moves(&pose);
            if let Some(k) = moves.iter().position(|m| !rigid(m)) {
                return Err(reel.wrong(
                    t,
                    format!("`{}` is stretched or turned inside out", sk.bones[k].name),
                ));
            }
            if let Some(fault) = body.and_then(|body| body.through(sk, &moves).into_iter().next()) {
                let remedy =
                    body.map_or_else(String::new, |body| reel.remedy(body, &film, t, &fault));
                return Err(reel.wrong(t, format!("{fault}{remedy}")));
            }
            let mut before = moves;
            let mut hops = vec![Vec::with_capacity(PARTS); sk.bones.len()];
            for part in 1..=PARTS {
                let now = sk.moves(&film.at(t + step * part as f32 / PARTS as f32));
                for (k, hop) in hops.iter_mut().enumerate() {
                    hop.push(length(sub(now[k].apply(PROBE), before[k].apply(PROBE))));
                }
                before = now;
            }
            for (k, hops) in hops.iter().enumerate() {
                let path: f32 = hops.iter().sum();
                let most = hops.iter().copied().fold(0.0, f32::max);
                if path >= 0.03 && most >= 0.5 * path {
                    return Err(reel.wrong(
                        t,
                        format!(
                            "`{}` jumps: {most:.3} m of the frame's {path:.3} m at once",
                            sk.bones[k].name
                        ),
                    ));
                }
            }
        }
        Ok((reel, film))
    }

    /// How many frames the film has.
    pub fn count(&self) -> u32 {
        (self.length * self.fps as f32).round() as u32
    }

    /// Which shot the film is in at `t`.
    pub fn shot_at(&self, t: f32) -> usize {
        self.shots
            .iter()
            .rposition(|shot| shot.start <= t)
            .unwrap_or(0)
    }

    /// Shot `k`'s camera at `t`, on the model as `pose` has it. A time just
    /// past the shot's end is still its own glide, carried on: what a
    /// frame's shutter sees as it closes, even on the frame before a cut.
    pub fn camera(&self, k: usize, t: f32, pose: &Pose) -> Camera {
        let shot = self.shots[k];
        let end = self.shots.get(k + 1).map_or(self.length, |next| next.start);
        let u = (t - shot.start) / (end - shot.start);
        let v = shot.from.blend(
            shot.to,
            match shot.ease {
                Ease::Smooth => smooth(u),
                Ease::Linear => u,
            },
        );
        let (on, along) = match self.follow {
            Some((channel, along)) => (pose.0[channel], unit(along)),
            None => (0.0, kit_rig::moves::X),
        };
        let ahead = mul(along, on + v.lead);
        let (sin, cos) = libm::sincosf(v.bearing.to_radians());
        let (up, level) = libm::sincosf(v.above.to_radians());
        Camera {
            target: [ahead[0], ahead[1], ahead[2] + v.height],
            toward: [level * cos, level * sin, up],
            // A 36 mm sensor, upright: half of it is 18.
            distance: v.frame * self.focal_mm / 18.0,
            focal_mm: self.focal_mm,
            fstop: self.fstop,
            frame: v.frame,
        }
    }

    /// The camera at `t`.
    pub fn camera_at(&self, film: &Film, t: f32) -> Camera {
        self.camera(self.shot_at(t), t, &film.at(t))
    }

    /// Every `every`-th frame of the film.
    pub fn frames(&self, film: &Film, every: u32) -> Vec<Frame> {
        let sk = &self.rig.skeleton;
        (0..self.count())
            .step_by(every.max(1) as usize)
            .map(|number| {
                let at = number as f32 / self.fps as f32;
                let shut = at + self.shutter / self.fps as f32;
                let (pose, closing) = (film.at(at), film.at(shut));
                let shot = self.shot_at(at);
                Frame {
                    number,
                    at,
                    moves: sk.moves(&pose),
                    camera: self.camera(shot, at, &pose),
                    moves_closing: sk.moves(&closing),
                    camera_closing: self.camera(shot, shut, &closing),
                }
            })
            .collect()
    }

    /// A stage setting of exactly `N` figures, if the script gives it.
    pub fn staged<const N: usize>(&self, name: &str) -> Result<Option<[f32; N]>, ScriptError> {
        let Some((line, figures)) = self.stage.get(name) else {
            return Ok(None);
        };
        match <[f32; N]>::try_from(figures.clone()) {
            Ok(figures) => Ok(Some(figures)),
            Err(_) => Err(ScriptError {
                line: *line,
                message: format!("the stage's `{name}` takes {N} figures"),
            }),
        }
    }
}

/// The whole film's poses, worked out once from its start: a spring is a
/// sprung mass, so where it is depends on everything before.
#[derive(Debug, Clone, PartialEq)]
pub struct Film {
    /// A pose every `step` seconds.
    poses: Vec<Pose>,
    step: f32,
}

impl Film {
    /// A pose with a fault in getting to it (a leg out of reach) refuses
    /// the film.
    pub fn new(reel: &Reel) -> Result<Film, ScriptError> {
        let step = 1.0 / (reel.fps * reel.fine) as f32;
        let count = (reel.length / step).ceil() as usize + reel.fine as usize + 1;
        let mut poses = Vec::with_capacity(count);
        let first = reel
            .steady(0.0)
            .map_err(|f| reel.wrong(0.0, f.to_string()))?;
        // Each spring: what throws it a step ago and how fast that was
        // changing; its own lean, and how fast.
        let mut state: Vec<(Vec<f32>, Vec<f32>, f32, f32)> = reel
            .springs
            .iter()
            .map(|s| {
                let was: Vec<f32> = s.against.iter().map(|c| first.0[*c]).collect();
                let rates = vec![0.0; was.len()];
                (was, rates, 0.0, 0.0)
            })
            .collect();
        for k in 0..count {
            let t = k as f32 * step;
            let mut now = reel.steady(t).map_err(|f| reel.wrong(t, f.to_string()))?;
            for (spring, (was, rates, lean, swaying)) in reel.springs.iter().zip(&mut state) {
                let mut drive = 0.0;
                for (j, channel) in spring.against.iter().enumerate() {
                    let rate = (now.0[*channel] - was[j]) / step;
                    drive -= (rate - rates[j]) / step;
                    rates[j] = rate;
                    was[j] = now.0[*channel];
                }
                let stiff = std::f32::consts::TAU * spring.sways;
                *swaying += step
                    * (spring.thrown * drive
                        - stiff * stiff * *lean
                        - 2.0 * spring.dies * stiff * *swaying);
                *lean += step * *swaying;
                // It eases up to its most, and never stops dead against it.
                let value = now.0[spring.channel] + *lean;
                now.0[spring.channel] = if spring.most.is_finite() {
                    spring.most * libm::tanhf(value / spring.most)
                } else {
                    value
                };
            }
            poses.push(now);
        }
        Ok(Film { poses, step })
    }

    /// The pose at `t`.
    pub fn at(&self, t: f32) -> Pose {
        let along = (t / self.step).max(0.0);
        let k = (along as usize).min(self.poses.len() - 2);
        self.poses[k].blend(&self.poses[k + 1], (along - k as f32).min(1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kit_rig::Anchors;

    const RIG: &str = "
        bone   body
          slide  x along x
          slide  z along z stop -0.5..0.5
        bone   head on body
          turn   look about 0,0,1.6 axis z stop -1..1
        bone   whip on head
          turn   whip about 0,0,1.8 axis y stop -1..1
        bone   thigh.left on body
          turn   hip.left about 0,0.2,1.0 axis -y stop -1.5..1.5
        bone   shin.left on thigh.left
          turn   knee.left about -0.1,0.2,0.55 axis -y stop -2..2
        bone   foot.left on shin.left
          turn   ankle.left about 0,0.2,0.1 axis -y stop -2..2
        sole   foot.left -0.1,0.2,0
        sole   foot.left 0.2,0.2,0
        chain  leg.left hip.left knee.left ankle.left
        sink   0.01
        mirror .left .right
        gait   walk stride 0.8 period 1 duty 0.6 lift 0.15 rolloff 0 0.3 crouch 0.05 bob 0.02 forward x up z
          step   leg.left 0
          step   leg.right 0.5
        pose   left look 0.8
    ";

    const FILM: &str = "
        fps 24
        length 8
        lens 85 f4
        stage sun 30 50
        pose crouch z -0.2 look -0.5
        key 0 crouch
        key 1
        key 2 left
        plant leg.left leg.right forward x up z
        walk 3..7 gait walk cycles 3 ready 0.5
        spring whip against look sways 2 dies 0.2 thrown 1 most 0.5
        follow x
        shot 0 bearing -30->-20 above 10 frame 2 height 1
        shot 3 bearing -80 frame 2.5 height 1 lead 0.3
    ";

    fn rig() -> Rig {
        Rig::parse(RIG, &Anchors::default()).expect("the rig reads")
    }

    #[test]
    fn a_film_reads_and_plays() {
        let (reel, film) = Reel::load(FILM, &rig()).expect("the film reads");
        let sk = &reel.rig.skeleton;
        assert_eq!(reel.count(), 192);
        assert_eq!(reel.staged::<2>("sun").unwrap(), Some([30.0, 50.0]));
        assert!(reel.staged::<3>("sun").is_err());
        // Crouched at the start with its feet where they stand.
        let foot = sk.bone("foot.left").unwrap();
        let ankle = sk.chains[0].pivots[2];
        let start = film.at(0.0);
        assert!((start.0[sk.channel("z").unwrap()] + 0.2).abs() < 1e-5);
        let at = sk.moves(&start)[foot].apply(ankle);
        assert!(length(sub(at, ankle)) < 1e-4, "the foot moved to {at:?}");
        // The walk carries it three strides on, and it stays there.
        let x = sk.channel("x").unwrap();
        assert!((film.at(7.5).0[x] - 2.4).abs() < 1e-4);
        // The camera keeps up, and cuts at 3.
        let (early, late) = (reel.camera_at(&film, 2.9), reel.camera_at(&film, 7.5));
        assert!(early.target[0].abs() < 1e-4);
        assert!((late.target[0] - 2.7).abs() < 1e-4);
        assert_eq!(reel.shot_at(2.99), 0);
        assert_eq!(reel.shot_at(3.0), 1);
        let frames = reel.frames(&film, 4);
        assert_eq!(frames.len(), 48);
        assert_eq!(frames[1].number, 4);
        assert_eq!(frames[0].moves.len(), sk.bones.len());
    }

    /// A planted foot in a film's walk stays where it landed, however the
    /// walk is paced.
    #[test]
    fn a_walk_in_a_film_does_not_slide() {
        let (reel, film) = Reel::load(FILM, &rig()).unwrap();
        let sk = &reel.rig.skeleton;
        let gait = &reel.rig.gaits["walk"];
        let foot = sk.bone("foot.left").unwrap();
        let ankle = sk.chains[0].pivots[2];
        let mut planted: Option<V3> = None;
        let mut held = 0;
        for k in 0..800 {
            let t = 3.5 + k as f32 * 0.00375;
            let at = sk.moves(&film.at(t))[foot].apply(ankle);
            // On the ground: as low as it stands.
            if (at[2] - ankle[2] - 0.0).abs() < 0.08 && at[2] <= ankle[2] + 1e-3 {
                if let Some(was) = planted {
                    assert!(length(sub(at, was)) < 3e-3, "slid at {t}");
                    held += 1;
                } else {
                    planted = Some(at);
                }
            } else {
                planted = None;
            }
        }
        assert!(held > 100, "the foot was never down ({held})");
        assert!(gait.speed() > 0.0);
    }

    #[test]
    fn a_spring_is_thrown_and_settles() {
        let (reel, film) = Reel::load(FILM, &rig()).unwrap();
        let whip = reel.rig.skeleton.channel("whip").unwrap();
        let most = (0..200)
            .map(|k| film.at(k as f32 * 0.015).0[whip].abs())
            .fold(0.0, f32::max);
        assert!(most > 0.01 && most <= 0.5, "thrown {most}");
        assert!(film.at(7.9).0[whip].abs() < 0.02);
    }

    /// A box from one corner to the other, as a mesh.
    fn block(name: &str, low: V3, high: V3) -> (String, Vec<V3>, Vec<[u32; 3]>) {
        let corners = (0..8)
            .map(|k| [0, 1, 2].map(|axis| [low, high][k >> axis & 1][axis]))
            .collect();
        let faces = [
            [0, 2, 1],
            [1, 2, 3],
            [4, 5, 6],
            [5, 7, 6],
            [0, 1, 4],
            [1, 5, 4],
            [2, 6, 3],
            [3, 6, 7],
            [0, 4, 2],
            [2, 4, 6],
            [1, 3, 5],
            [3, 7, 5],
        ];
        (name.to_string(), corners, faces.to_vec())
    }

    /// A head turned until its visor is in a post on the body is refused,
    /// and told how far it may turn; a film that turns it that far plays.
    #[test]
    fn a_clash_says_what_would_clear_it() {
        let rig = rig();
        let body = Body::new(
            &rig.skeleton,
            [
                block("head", [0.1, -0.05, 1.5], [0.3, 0.05, 1.7]),
                block("body", [0.1, 0.15, 1.4], [0.2, 0.3, 1.8]),
            ],
        )
        .expect("the body is made");
        let e = Reel::load_clad(FILM, &rig, &body).unwrap_err();
        let line = FILM.lines().position(|l| l.contains("key 1")).unwrap() + 1;
        assert_eq!(e.line, line, "{e}");
        assert!(e.message.contains("`body` passes through `head`"), "{e}");
        let (_, said) = e.message.split_once(": `look` is ").expect("a remedy");
        // It is told of the turn its key asks for, not of the instant the
        // visor first meets the post on the way there.
        let (from, rest) = said.split_once(" by 2.00 s, and ").expect("where it is");
        let (to, _) = rest.split_once(" would clear it").expect("where to");
        let (from, to): (f32, f32) = (from.parse().unwrap(), to.parse().unwrap());
        assert_eq!(from, 0.8, "{e}");
        assert!(0.0 < to && to < from, "{e}");

        let turned = Rig::parse(
            &RIG.replace("look 0.8", &format!("look {to}")),
            &Anchors::default(),
        )
        .expect("the rig reads");
        Reel::load_clad(FILM, &turned, &body).expect("the film plays");
    }

    /// What is wrong with a film is found as it is read, with its line.
    #[test]
    fn mistakes_are_caught_as_it_loads() {
        let rig = rig();
        let fails = |from: &str, to: &str| {
            assert!(FILM.contains(from), "the film has no `{from}`");
            Reel::load(&FILM.replace(from, to), &rig).unwrap_err()
        };
        let line = |text: &str| FILM.lines().position(|l| l.contains(text)).unwrap() + 1;
        let e = fails("key 2 left", "key 2 lefft");
        assert_eq!(e.line, line("key 2 left"));
        assert!(e.message.contains("did you mean `left`"), "{e}");
        let e = fails("key 1\n", "key 0\n");
        assert!(e.message.contains("after the one before"), "{e}");
        let e = fails("gait walk cycles", "gait stroll cycles");
        assert!(e.message.contains("no gait `stroll`"), "{e}");
        let e = fails("shot 0 bearing", "shot 0.5 bearing");
        assert!(e.message.contains("from its start"), "{e}");
        let e = fails("length 8", "length 6");
        assert!(e.message.contains("past the film's end"), "{e}");
        // Found by playing it: a body lifted off its planted feet, on the
        // way from the key before.
        let e = fails("key 1\n", "key 1 z 0.4\n");
        assert_eq!(e.line, line("key 0 crouch"));
        assert!(e.message.contains("reach"), "{e}");
        // A pose that changes in no time is a jump.
        let e = fails("key 2 left", "key 1.001 left");
        assert!(e.message.contains("jumps"), "{e}");
    }
}
