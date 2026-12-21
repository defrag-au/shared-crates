//! The rig language: one direction a line, read top to bottom.
//!
//! ```text
//! // Comments run from `//` to the end of the line.
//! bone   pelvis
//!   slide  x      along x                         // metres
//!   slide  z      along z            stop -0.4..0.2
//!   turn   turn   about hips axis z  stop -180d..180d
//! bone   pod on pelvis
//!   turn   pod.nod about neck axis y stop -0.4..0.45
//! bone   thigh.left on pelvis
//!   turn   hip.left about hip axis -y stop -1.3..1.3
//! strut  ram.left  pin thigh.left ram.high  aim shin.left ram.low
//! sole   foot.left heel.in
//! guard  glove.left hand.left palm margin 0.05 out of pod centre middle radii 0.9,0.9,0.9,0.7
//! chain  leg.left hip.left knee.left ankle.left toes toes.left knuckle bend behind
//! touch  thumb.left palm.left                     // soft on soft
//! sink   0.012
//! mirror .left .right
//!
//! gait   walk stride 1.5 period 1.5 duty 0.62 lift 0.34 rolloff 0.42 0.3 crouch 0.07 bob 0.035 forward x up z
//!   step   leg.left  0
//!   step   leg.right 0.5
//!   sway   swing.left 0.34 lead 0.0955
//!   sway   elbow.left 0.22 lead 0.0955 half
//!
//! pose   fist   first.near 1.3 first.far 1.25 thumb.near 1.0
//! pose   salute fist.left swing.right 2.4
//! ```
//!
//! A strut is carried to its pin and turned the shortest way to point at
//! its aim, as seen from the bone it is pinned to; `strut ram on pelvis pin
//! …` has it roll with another bone instead.
//!
//! A `turn` or `slide` belongs to the `bone` above it; a bone's joints
//! apply in the order written, the first outermost. A channel named twice
//! works both joints (`times -1` to work one backwards). A point is `x,y,z`
//! or a name the model gives; a way is `x`, `-y`, `x,y,z`, a name the model
//! gives, `a->b` between two points, or `cross <way> <way>`. A number is
//! radians or metres; `90d` is degrees.
//!
//! No bone may pass through another (`solid::Body`), but for two fastened
//! at a joint and built into each other, and any two a `touch` line names:
//! the rig's whole list of what is allowed, each one written down. A
//! `touch` naming more than two allows any two of them, and one before
//! `mirror` is given to the other side too.
//!
//! `mirror .left .right` gives everything named `….left` a twin `….right`
//! across the plane y = 0, so the same value poses both sides alike. In a
//! pose a name without its side sets both (`swing 0.3`), and a pose's name
//! with a side takes that side of it (`fist.left`). A later item overrides
//! an earlier one.
//!
//! Everything is checked as it is read: a name nothing declares, a stop the
//! wrong way round, a pose past a stop, a bone used before it exists. The
//! error names the line.

use std::collections::BTreeMap;

use kit_parts::V3;

use crate::moves::{cross, flipped, mul, sub, X, Y, Z};
use crate::skeleton::{
    Bend, Bone, Carry, Chain, Channel, Drive, Gait, Guard, Joint, Pose, Skeleton, Sole, Step, Sway,
    Wave,
};

/// A script that would not read, and where.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("line {line}: {message}")]
pub struct ScriptError {
    pub line: usize,
    pub message: String,
}

/// What the model says about itself: where its joints are and which way
/// they turn, by name.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Anchors {
    pub points: BTreeMap<String, V3>,
    pub ways: BTreeMap<String, V3>,
    /// Sizes: a thickness, a radius.
    pub sizes: BTreeMap<String, f32>,
}

/// Some channels' values: a pose's worth, or part of one.
pub type Partial = BTreeMap<usize, f32>;

/// A rig as written: the skeleton, the walks it knows and the poses it
/// names.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Rig {
    pub skeleton: Skeleton,
    pub gaits: BTreeMap<String, Gait>,
    pub poses: BTreeMap<String, Partial>,
    /// The suffixes of a mirrored pair, if the rig has one.
    pub sides: Option<(String, String)>,
}

/// The words of a line, and which line.
#[derive(Debug, Clone)]
pub struct Words<'a> {
    pub line: usize,
    words: Vec<&'a str>,
    at: usize,
}

/// The nearest of `known` to `name`, if any is near.
fn nearest<'a>(name: &str, known: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    fn apart(a: &str, b: &str) -> usize {
        let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
        let mut row: Vec<usize> = (0..=b.len()).collect();
        for (i, ca) in a.iter().enumerate() {
            let mut last = row[0];
            row[0] = i + 1;
            for (j, cb) in b.iter().enumerate() {
                let next = (last + usize::from(ca != cb))
                    .min(row[j] + 1)
                    .min(row[j + 1] + 1);
                last = row[j + 1];
                row[j + 1] = next;
            }
        }
        row[b.len()]
    }
    known
        .map(|k| (apart(name, k), k))
        .filter(|(d, _)| *d <= name.len().max(3) / 3)
        .min()
        .map(|(_, k)| k)
}

/// "no <what> `name`", with the nearest known name if one is near.
pub fn unknown<'a>(what: &str, name: &str, known: impl Iterator<Item = &'a str>) -> String {
    match nearest(name, known) {
        Some(near) => format!("no {what} `{name}` (did you mean `{near}`?)"),
        None => format!("no {what} `{name}`"),
    }
}

impl<'a> Words<'a> {
    /// The lines of `src` that say anything, comments dropped.
    pub fn lines(src: &'a str) -> impl Iterator<Item = Words<'a>> {
        src.lines().enumerate().filter_map(|(k, text)| {
            let text = text.split("//").next().unwrap_or("");
            let words: Vec<&str> = text.split_whitespace().collect();
            (!words.is_empty()).then_some(Words {
                line: k + 1,
                words,
                at: 0,
            })
        })
    }

    pub fn err<T>(&self, message: impl Into<String>) -> Result<T, ScriptError> {
        Err(ScriptError {
            line: self.line,
            message: message.into(),
        })
    }

    pub fn peek(&self) -> Option<&'a str> {
        self.words.get(self.at).copied()
    }

    pub fn done(&self) -> bool {
        self.at >= self.words.len()
    }

    /// The next word, which is `what`.
    pub fn word(&mut self, what: &str) -> Result<&'a str, ScriptError> {
        match self.peek() {
            Some(word) => {
                self.at += 1;
                Ok(word)
            }
            None => self.err(format!("expected {what}")),
        }
    }

    /// Take the next word if it is `word`.
    pub fn take(&mut self, word: &str) -> bool {
        let found = self.peek() == Some(word);
        if found {
            self.at += 1;
        }
        found
    }

    /// The next word, which must be `word`.
    pub fn expect(&mut self, word: &str) -> Result<(), ScriptError> {
        if self.take(word) {
            Ok(())
        } else {
            match self.peek() {
                Some(found) => self.err(format!("expected `{word}`, found `{found}`")),
                None => self.err(format!("expected `{word}`")),
            }
        }
    }

    /// Nothing may follow.
    pub fn end(&self) -> Result<(), ScriptError> {
        match self.peek() {
            Some(word) => self.err(format!("did not expect `{word}`")),
            None => Ok(()),
        }
    }

    /// A number: radians or metres, or degrees with a `d`.
    pub fn number_of(word: &str) -> Option<f32> {
        let (digits, scale) = match word.strip_suffix('d') {
            Some(degrees) => (degrees, std::f32::consts::PI / 180.0),
            None => (word, 1.0),
        };
        let starts = digits.chars().next()?;
        if !(starts.is_ascii_digit() || matches!(starts, '-' | '+' | '.')) {
            return None;
        }
        digits
            .parse::<f32>()
            .ok()
            .filter(|n| n.is_finite())
            .map(|n| n * scale)
    }

    pub fn number(&mut self, what: &str) -> Result<f32, ScriptError> {
        let word = self.word(what)?;
        match Self::number_of(word) {
            Some(n) => Ok(n),
            None => self.err(format!("expected {what}, found `{word}`")),
        }
    }

    /// A size: a number, or one the model names.
    pub fn size_of(word: &str, anchors: &Anchors) -> Option<f32> {
        Self::number_of(word).or_else(|| anchors.sizes.get(word).copied())
    }

    pub fn size(&mut self, anchors: &Anchors, what: &str) -> Result<f32, ScriptError> {
        let word = self.word(what)?;
        match Self::size_of(word, anchors) {
            Some(n) => Ok(n),
            None => self.err(unknown(
                "size",
                word,
                anchors.sizes.keys().map(String::as_str),
            )),
        }
    }

    /// Whether the word after the next is a number: `name 0.3`.
    pub fn number_follows(&self) -> bool {
        self.words
            .get(self.at + 1)
            .is_some_and(|w| Self::number_of(w).is_some())
    }

    /// `a..b`, low then high.
    pub fn range(&mut self, what: &str) -> Result<[f32; 2], ScriptError> {
        let word = self.word(what)?;
        let ends = word
            .split_once("..")
            .and_then(|(a, b)| Some([Self::number_of(a)?, Self::number_of(b)?]));
        match ends {
            Some([low, high]) if low <= high => Ok([low, high]),
            Some(_) => self.err(format!("`{word}` runs backwards")),
            None => self.err(format!("expected {what} as `low..high`, found `{word}`")),
        }
    }

    /// `x,y,z`.
    pub fn triple_of(word: &str) -> Option<V3> {
        let mut parts = word.split(',').map(Self::number_of);
        let triple = [parts.next()??, parts.next()??, parts.next()??];
        parts.next().is_none().then_some(triple)
    }

    /// A point: `x,y,z`, or one the model names.
    pub fn point(&mut self, anchors: &Anchors) -> Result<V3, ScriptError> {
        let word = self.word("a point")?;
        if let Some(p) = Self::triple_of(word) {
            return Ok(p);
        }
        match anchors.points.get(word) {
            Some(p) => Ok(*p),
            None => self.err(unknown(
                "point",
                word,
                anchors.points.keys().map(String::as_str),
            )),
        }
    }

    /// A way: an axis, `x,y,z`, one the model names, `a->b`, or `cross`
    /// of two.
    pub fn way(&mut self, anchors: &Anchors) -> Result<V3, ScriptError> {
        let word = self.word("a way")?;
        let axis = |name: &str| match name {
            "x" => Some(X),
            "y" => Some(Y),
            "z" => Some(Z),
            _ => None,
        };
        if word == "cross" {
            let (a, b) = (self.way(anchors)?, self.way(anchors)?);
            return Ok(cross(a, b));
        }
        if let Some(way) = axis(word) {
            return Ok(way);
        }
        if let Some(way) = word.strip_prefix('-').and_then(axis) {
            return Ok(mul(way, -1.0));
        }
        if let Some(way) = Self::triple_of(word) {
            return Ok(way);
        }
        if let Some((from, to)) = word.split_once("->") {
            let find =
                |name: &str| Self::triple_of(name).or_else(|| anchors.points.get(name).copied());
            return match (find(from), find(to)) {
                (Some(a), Some(b)) => Ok(sub(b, a)),
                (None, _) => self.err(unknown(
                    "point",
                    from,
                    anchors.points.keys().map(String::as_str),
                )),
                (_, None) => self.err(unknown(
                    "point",
                    to,
                    anchors.points.keys().map(String::as_str),
                )),
            };
        }
        match anchors.ways.get(word) {
            Some(way) => Ok(*way),
            None => self.err(unknown(
                "way",
                word,
                anchors.ways.keys().map(String::as_str),
            )),
        }
    }
}

/// What the lines under a heading belong to.
enum Under {
    Nothing,
    Bone(usize),
    Gait(String),
}

impl Rig {
    /// Read a rig, against what the model says of itself.
    pub fn parse(src: &str, anchors: &Anchors) -> Result<Rig, ScriptError> {
        let mut rig = Rig::default();
        let mut under = Under::Nothing;
        for mut w in Words::lines(src) {
            let head = w.word("a direction")?;
            match head {
                "bone" => {
                    let name = w.word("the bone's name")?;
                    rig.fresh_bone(&w, name)?;
                    let parent = if w.take("on") {
                        Some(rig.bone(&mut w)?)
                    } else {
                        None
                    };
                    rig.skeleton.bones.push(Bone {
                        name: name.to_string(),
                        parent,
                        carry: Carry::Joints(Vec::new()),
                    });
                    under = Under::Bone(rig.skeleton.bones.len() - 1);
                }
                "turn" | "slide" => {
                    let Under::Bone(bone) = under else {
                        return w.err(format!("`{head}` belongs under a `bone`"));
                    };
                    let name = w.word("the channel's name")?;
                    let joint = if head == "turn" {
                        w.expect("about")?;
                        let pivot = w.point(anchors)?;
                        w.expect("axis")?;
                        let axis = w.way(anchors)?;
                        if crate::moves::length(axis) < 1e-6 {
                            return w.err("the axis has no length");
                        }
                        Joint::Turn { pivot, axis }
                    } else {
                        w.expect("along")?;
                        Joint::Slide {
                            along: crate::moves::unit(w.way(anchors)?),
                        }
                    };
                    let (mut stop, mut by) = (None, 1.0);
                    while !w.done() {
                        if w.take("stop") {
                            stop = Some(w.range("the stops")?);
                        } else if w.take("times") {
                            by = w.number("a factor")?;
                        } else {
                            w.end()?;
                        }
                    }
                    let channel = match (rig.skeleton.channel(name), stop) {
                        (Some(k), None) => k,
                        (Some(_), Some(_)) => {
                            return w.err(format!("`{name}` already has its stops"));
                        }
                        (None, stop) => {
                            rig.skeleton.channels.push(Channel {
                                name: name.to_string(),
                                stop: stop.unwrap_or([f32::NEG_INFINITY, f32::INFINITY]),
                            });
                            rig.skeleton.channels.len() - 1
                        }
                    };
                    let Carry::Joints(drives) = &mut rig.skeleton.bones[bone].carry else {
                        return w.err("a strut has no joints");
                    };
                    drives.push(Drive { channel, by, joint });
                }
                "strut" => {
                    let name = w.word("the strut's name")?;
                    rig.fresh_bone(&w, name)?;
                    let parent = if w.take("on") {
                        Some(rig.bone(&mut w)?)
                    } else {
                        None
                    };
                    w.expect("pin")?;
                    let pin = (rig.bone(&mut w)?, w.point(anchors)?);
                    w.expect("aim")?;
                    let aim = (rig.bone(&mut w)?, w.point(anchors)?);
                    w.end()?;
                    rig.skeleton.bones.push(Bone {
                        name: name.to_string(),
                        parent,
                        carry: Carry::Strut { pin, aim },
                    });
                    under = Under::Nothing;
                }
                "sole" => {
                    let bone = rig.bone(&mut w)?;
                    let at = w.point(anchors)?;
                    w.end()?;
                    rig.skeleton.soles.push(Sole { bone, at });
                }
                "guard" => {
                    let name = w.word("the guard's name")?.to_string();
                    let bone = rig.bone(&mut w)?;
                    let at = w.point(anchors)?;
                    w.expect("margin")?;
                    let margin = w.size(anchors, "a margin")?;
                    w.expect("out")?;
                    w.expect("of")?;
                    let out_of = rig.bone(&mut w)?;
                    w.expect("centre")?;
                    let centre = w.point(anchors)?;
                    w.expect("radii")?;
                    let word = w.word("radii as x,y,up,down")?;
                    let radii: Vec<f32> = word
                        .split(',')
                        .filter_map(|r| Words::size_of(r, anchors))
                        .collect();
                    let Ok(radii) = <[f32; 4]>::try_from(radii) else {
                        return w.err(format!("expected radii as x,y,up,down, found `{word}`"));
                    };
                    if radii.iter().any(|r| *r <= 0.0) {
                        return w.err("a radius must be more than nothing");
                    }
                    w.end()?;
                    rig.skeleton.guards.push(Guard {
                        name,
                        bone,
                        at,
                        margin,
                        out_of,
                        centre,
                        radii,
                    });
                }
                "chain" => {
                    let name = w.word("the chain's name")?.to_string();
                    let hinges = [
                        rig.channel(&mut w)?,
                        rig.channel(&mut w)?,
                        rig.channel(&mut w)?,
                    ];
                    let (mut toes, mut bend, mut ahead) = (None, Bend::Behind, X);
                    while !w.done() {
                        if w.take("toes") {
                            toes = Some((rig.channel(&mut w)?, w.point(anchors)?));
                        } else if w.take("bend") {
                            bend = match w.word("`behind` or `ahead`")? {
                                "behind" => Bend::Behind,
                                "ahead" => Bend::Ahead,
                                other => {
                                    return w.err(format!(
                                        "expected `behind` or `ahead`, found `{other}`"
                                    ));
                                }
                            };
                        } else if w.take("ahead") {
                            ahead = w.way(anchors)?;
                        } else {
                            w.end()?;
                        }
                    }
                    let mut pivots = [[0.0; 3]; 3];
                    let mut way = None;
                    for (k, hinge) in hinges.into_iter().enumerate() {
                        let Some((pivot, axis)) = rig.hinge(hinge) else {
                            return w.err(format!(
                                "`{}` turns nothing, so it is no hinge",
                                rig.skeleton.channels[hinge].name
                            ));
                        };
                        pivots[k] = pivot;
                        way.get_or_insert(axis);
                    }
                    rig.skeleton.chains.push(Chain {
                        name,
                        hinges,
                        pivots,
                        axis: way.unwrap_or(Y),
                        ahead,
                        bend,
                        toes,
                    });
                    // Reaching for where it is built must leave it as built:
                    // if not, its middle hinge is built on the other side.
                    let chain = rig.skeleton.chains.len() - 1;
                    match rig.skeleton.reach(chain, [0.0; 2], 0.0) {
                        Ok(angles) if angles.iter().all(|a| a.abs() < 1e-3) => {}
                        Ok(_) => {
                            return w.err(
                                "the chain is built bent the other way: say `bend ahead` or `bend behind`",
                            );
                        }
                        Err(fault) => return w.err(format!("as built, {fault}")),
                    }
                }
                "touch" => {
                    // Two bones, or a group: any two of it.
                    let mut group = vec![rig.bone(&mut w)?, rig.bone(&mut w)?];
                    while !w.done() {
                        group.push(rig.bone(&mut w)?);
                    }
                    let mut any = false;
                    for (k, &a) in group.iter().enumerate() {
                        for &b in &group[k + 1..] {
                            if a == b {
                                return w.err("a bone cannot touch itself");
                            }
                            let pair = (a.min(b), a.max(b));
                            if !rig.skeleton.touches.contains(&pair) {
                                rig.skeleton.touches.push(pair);
                                any = true;
                            }
                        }
                    }
                    if !any {
                        return w.err("these are already allowed to touch");
                    }
                }
                "sink" => {
                    rig.skeleton.sink = w.number("a depth")?;
                    w.end()?;
                }
                "mirror" => {
                    let (left, right) = (w.word("a suffix")?, w.word("a suffix")?);
                    w.end()?;
                    if rig.sides.is_some() {
                        return w.err("the rig is already mirrored");
                    }
                    rig.mirror(left, right);
                    rig.sides = Some((left.to_string(), right.to_string()));
                    under = Under::Nothing;
                }
                "gait" => {
                    let name = w.word("the gait's name")?.to_string();
                    let mut figures: BTreeMap<&str, f32> = BTreeMap::new();
                    let mut roll_off = [0.0; 2];
                    let (mut forward, mut up) = (None, None);
                    while !w.done() {
                        let key = w.word("a setting")?;
                        match key {
                            "stride" | "period" | "duty" | "lift" | "crouch" | "bob" => {
                                figures.insert(key, w.number(key)?);
                            }
                            "rolloff" => {
                                roll_off = [w.number("an angle")?, w.number("a share")?];
                            }
                            "forward" => forward = Some(rig.channel(&mut w)?),
                            "up" => up = Some(rig.channel(&mut w)?),
                            other => return w.err(format!("a gait has no `{other}`")),
                        }
                    }
                    let figure = |key: &str| match figures.get(key) {
                        Some(n) => Ok(*n),
                        None => w.err(format!("the gait needs its `{key}`")),
                    };
                    let (stride, period, duty) =
                        (figure("stride")?, figure("period")?, figure("duty")?);
                    if period <= 0.0 || !(0.05..=0.95).contains(&duty) {
                        return w
                            .err("a gait's period is more than nothing, its duty 0.05 to 0.95");
                    }
                    if !(roll_off[1] > 0.0 && roll_off[1] <= 1.0) {
                        return w.err("a gait's `rolloff` is an angle and a share of 0 to 1");
                    }
                    let (Some(forward), Some(up)) = (forward, up) else {
                        return w.err("the gait needs its `forward` and `up` channels");
                    };
                    let gait = Gait {
                        name: name.clone(),
                        stride,
                        period,
                        duty,
                        lift: figure("lift")?,
                        roll_off,
                        crouch: figures.get("crouch").copied().unwrap_or(0.0),
                        bob: figures.get("bob").copied().unwrap_or(0.0),
                        forward,
                        up,
                        steps: Vec::new(),
                        sways: Vec::new(),
                    };
                    rig.gaits.insert(name.clone(), gait);
                    under = Under::Gait(name);
                }
                "step" | "sway" => {
                    let Under::Gait(name) = &under else {
                        return w.err(format!("`{head}` belongs under a `gait`"));
                    };
                    if head == "step" {
                        let chain = w.word("a chain")?;
                        let Some(chain) = rig.skeleton.chain(chain) else {
                            return w.err(unknown(
                                "chain",
                                chain,
                                rig.skeleton.chains.iter().map(|c| c.name.as_str()),
                            ));
                        };
                        let lead = w.number("a lead")?;
                        w.end()?;
                        if let Some(gait) = rig.gaits.get_mut(name) {
                            gait.steps.push(Step { chain, lead });
                        }
                    } else {
                        let channel = rig.channel(&mut w)?;
                        let amount = w.number("an amount")?;
                        let (mut beats, mut lead, mut wave) = (1.0, 0.0, Wave::Sine);
                        while !w.done() {
                            if w.take("beats") {
                                beats = w.number("beats")?;
                            } else if w.take("lead") {
                                lead = w.number("a lead")?;
                            } else if w.take("half") {
                                wave = Wave::Half;
                            } else if w.take("hold") {
                                wave = Wave::Hold;
                            } else {
                                w.end()?;
                            }
                        }
                        if let Some(gait) = rig.gaits.get_mut(name) {
                            gait.sways.push(Sway {
                                channel,
                                amount,
                                beats,
                                lead,
                                wave,
                            });
                        }
                    }
                }
                "pose" => {
                    let name = w.word("the pose's name")?.to_string();
                    if rig.poses.contains_key(&name) {
                        return w.err(format!("there is already a pose `{name}`"));
                    }
                    if rig.skeleton.channel(&name).is_some() {
                        return w.err(format!("`{name}` is a channel, so it cannot name a pose"));
                    }
                    let partial = rig.items(&mut w)?;
                    rig.poses.insert(name, partial);
                    under = Under::Nothing;
                }
                other => return w.err(format!("no direction `{other}`")),
            }
        }
        Ok(rig)
    }

    fn fresh_bone(&self, w: &Words, name: &str) -> Result<(), ScriptError> {
        match self.skeleton.bone(name) {
            Some(_) => w.err(format!("there is already a bone `{name}`")),
            None => Ok(()),
        }
    }

    /// The next word, a bone already declared.
    pub fn bone(&self, w: &mut Words) -> Result<usize, ScriptError> {
        let name = w.word("a bone")?;
        match self.skeleton.bone(name) {
            Some(bone) => Ok(bone),
            None => w.err(unknown(
                "bone",
                name,
                self.skeleton.bones.iter().map(|b| b.name.as_str()),
            )),
        }
    }

    /// The next word, a channel already declared.
    pub fn channel(&self, w: &mut Words) -> Result<usize, ScriptError> {
        let name = w.word("a channel")?;
        match self.skeleton.channel(name) {
            Some(channel) => Ok(channel),
            None => w.err(unknown(
                "channel",
                name,
                self.skeleton.channels.iter().map(|c| c.name.as_str()),
            )),
        }
    }

    /// Where the first hinge `channel` turns is, and the way it turns for
    /// more of the channel.
    fn hinge(&self, channel: usize) -> Option<(V3, V3)> {
        self.skeleton.bones.iter().find_map(|bone| {
            let Carry::Joints(drives) = &bone.carry else {
                return None;
            };
            drives.iter().find_map(|d| match d.joint {
                Joint::Turn { pivot, axis } if d.channel == channel => {
                    Some((pivot, mul(axis, d.by)))
                }
                _ => None,
            })
        })
    }

    /// Give everything named `…left` a twin `…right` across y = 0.
    fn mirror(&mut self, left: &str, right: &str) {
        let twin = |name: &str| name.strip_suffix(left).map(|stem| format!("{stem}{right}"));
        let sk = &mut self.skeleton;
        let mut channels: BTreeMap<usize, usize> = BTreeMap::new();
        for k in 0..sk.channels.len() {
            if let Some(name) = twin(&sk.channels[k].name) {
                channels.insert(k, sk.channels.len());
                sk.channels.push(Channel {
                    name,
                    stop: sk.channels[k].stop,
                });
            }
        }
        let mut bones: BTreeMap<usize, usize> = BTreeMap::new();
        for k in 0..sk.bones.len() {
            let Some(name) = twin(&sk.bones[k].name) else {
                continue;
            };
            let other = |bone: usize| bones.get(&bone).copied().unwrap_or(bone);
            let carry = match &sk.bones[k].carry {
                Carry::Joints(drives) => Carry::Joints(
                    drives
                        .iter()
                        .map(|d| match d.joint {
                            // A turn seen in a mirror goes the other way
                            // round the mirrored axis.
                            Joint::Turn { pivot, axis } => Drive {
                                channel: channels.get(&d.channel).copied().unwrap_or(d.channel),
                                by: -d.by,
                                joint: Joint::Turn {
                                    pivot: flipped(pivot),
                                    axis: flipped(axis),
                                },
                            },
                            Joint::Slide { along } => Drive {
                                channel: channels.get(&d.channel).copied().unwrap_or(d.channel),
                                by: d.by,
                                joint: Joint::Slide {
                                    along: flipped(along),
                                },
                            },
                        })
                        .collect(),
                ),
                Carry::Strut { pin, aim } => Carry::Strut {
                    pin: (other(pin.0), flipped(pin.1)),
                    aim: (other(aim.0), flipped(aim.1)),
                },
            };
            let parent = sk.bones[k].parent.map(other);
            bones.insert(k, sk.bones.len());
            sk.bones.push(Bone {
                name,
                parent,
                carry,
            });
        }
        for k in 0..sk.soles.len() {
            let sole = sk.soles[k];
            if let Some(&bone) = bones.get(&sole.bone) {
                sk.soles.push(Sole {
                    bone,
                    at: flipped(sole.at),
                });
            }
        }
        for k in 0..sk.guards.len() {
            let guard = sk.guards[k].clone();
            if let (Some(name), Some(&bone)) = (twin(&guard.name), bones.get(&guard.bone)) {
                // What it is kept out of is its own twin, or the one thing
                // in the middle, which is its own mirror image.
                let out_of = bones.get(&guard.out_of).copied();
                sk.guards.push(Guard {
                    name,
                    bone,
                    at: flipped(guard.at),
                    out_of: out_of.unwrap_or(guard.out_of),
                    centre: flipped(guard.centre),
                    ..guard
                });
            }
        }
        for k in 0..sk.touches.len() {
            // Each side's own, or the one thing in the middle.
            let other = |bone: usize| bones.get(&bone).copied().unwrap_or(bone);
            let (a, b) = (other(sk.touches[k].0), other(sk.touches[k].1));
            let pair = (a.min(b), a.max(b));
            if !sk.touches.contains(&pair) {
                sk.touches.push(pair);
            }
        }
        for k in 0..sk.chains.len() {
            let chain = sk.chains[k].clone();
            if let Some(name) = twin(&chain.name) {
                let other = |c: usize| channels.get(&c).copied().unwrap_or(c);
                sk.chains.push(Chain {
                    name,
                    hinges: chain.hinges.map(other),
                    pivots: chain.pivots.map(flipped),
                    // Mirrored, and turned backwards: the same way again.
                    axis: mul(flipped(chain.axis), -1.0),
                    ahead: flipped(chain.ahead),
                    toes: chain.toes.map(|(c, at)| (other(c), flipped(at))),
                    ..chain
                });
            }
        }
    }

    /// The rest of a line as a pose's items: `channel value` pairs and
    /// poses' names, a later one over an earlier.
    pub fn items(&self, w: &mut Words) -> Result<Partial, ScriptError> {
        let mut out = Partial::new();
        while !w.done() {
            let follows = w.number_follows();
            let name = w.word("a channel or a pose")?;
            if follows {
                let value = w.number("a value")?;
                let channels = self.sided(name);
                if channels.is_empty() {
                    return w.err(unknown(
                        "channel",
                        name,
                        self.skeleton.channels.iter().map(|c| c.name.as_str()),
                    ));
                }
                for channel in channels {
                    let c = &self.skeleton.channels[channel];
                    if value < c.stop[0] - 1e-4 || value > c.stop[1] + 1e-4 {
                        return w.err(format!(
                            "`{}` at {value:.2} is past its stops, {:.2} to {:.2}",
                            c.name, c.stop[0], c.stop[1]
                        ));
                    }
                    out.insert(channel, value);
                }
            } else {
                match self.named(name) {
                    Some(partial) => out.extend(partial),
                    None => {
                        return w.err(unknown("pose", name, self.poses.keys().map(String::as_str)));
                    }
                }
            }
        }
        Ok(out)
    }

    /// The channels `name` means: itself, or both of its sides.
    fn sided(&self, name: &str) -> Vec<usize> {
        if let Some(channel) = self.skeleton.channel(name) {
            return vec![channel];
        }
        let Some((left, right)) = &self.sides else {
            return Vec::new();
        };
        [left, right]
            .into_iter()
            .filter_map(|side| self.skeleton.channel(&format!("{name}{side}")))
            .collect()
    }

    /// The pose `name` means: one by that name, or one side of one.
    pub fn named(&self, name: &str) -> Option<Partial> {
        if let Some(partial) = self.poses.get(name) {
            return Some(partial.clone());
        }
        let (left, right) = self.sides.as_ref()?;
        [left, right].into_iter().find_map(|side| {
            let whole = self.poses.get(name.strip_suffix(side.as_str())?)?;
            Some(
                whole
                    .iter()
                    .filter(|(channel, _)| {
                        self.skeleton.channels[**channel]
                            .name
                            .ends_with(side.as_str())
                    })
                    .map(|(channel, value)| (*channel, *value))
                    .collect(),
            )
        })
    }

    /// `partial` over the model as built.
    pub fn pose(&self, partial: &Partial) -> Pose {
        let mut pose = self.skeleton.rest();
        for (channel, value) in partial {
            pose.0[*channel] = *value;
        }
        pose
    }
}
