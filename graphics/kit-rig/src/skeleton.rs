//! A skeleton as data, and where its bones go in a pose.

use std::collections::BTreeSet;
use std::f32::consts::{PI, TAU};

use kit_parts::parts::Affine;
use kit_parts::V3;

use crate::moves::{about, aim, cross, dot, length, mul, shift, sub, then, undone, unit};

/// One number a pose sets: an angle in radians or a distance in metres, zero
/// as the model is built, kept between its stops.
#[derive(Debug, Clone, PartialEq)]
pub struct Channel {
    pub name: String,
    pub stop: [f32; 2],
}

/// How a bone moves on the one above it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Joint {
    /// A turn about the line through `pivot` along `axis`.
    Turn { pivot: V3, axis: V3 },
    /// A slide along `along`.
    Slide { along: V3 },
}

/// A joint and the channel that works it: the joint goes `by` times the
/// channel's value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Drive {
    pub channel: usize,
    pub by: f32,
    pub joint: Joint,
}

/// What carries a bone.
#[derive(Debug, Clone, PartialEq)]
pub enum Carry {
    /// Its parent's move, then each joint's in turn, the first outermost.
    Joints(Vec<Drive>),
    /// Pinned to one bone, carried by it, and pointed at a point on another:
    /// one half of a ram, or a tie rod. `pin` and `aim` are (bone, point as
    /// built).
    Strut { pin: (usize, V3), aim: (usize, V3) },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bone {
    pub name: String,
    pub parent: Option<usize>,
    pub carry: Carry,
}

/// A point on a bone that stays above the ground.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sole {
    pub bone: usize,
    pub at: V3,
}

/// A point on one bone that stays out of a rounded volume on another: a
/// hand out of a hull.
#[derive(Debug, Clone, PartialEq)]
pub struct Guard {
    pub name: String,
    pub bone: usize,
    pub at: V3,
    /// How much room the point takes, metres.
    pub margin: f32,
    pub out_of: usize,
    pub centre: V3,
    /// The volume's reach along x and y, up, and down.
    pub radii: [f32; 4],
}

/// The side a chain's middle hinge keeps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bend {
    Behind,
    Ahead,
}

/// Three hinges in a row, all turning the same way: a leg. [`Skeleton::reach`]
/// solves it for where its last hinge should be.
#[derive(Debug, Clone, PartialEq)]
pub struct Chain {
    pub name: String,
    /// The channels of its three hinges, from the top.
    pub hinges: [usize; 3],
    /// Where those hinges are, as built.
    pub pivots: [V3; 3],
    /// The way they turn: an angle about it is one counted from `ahead`
    /// toward up.
    pub axis: V3,
    pub ahead: V3,
    pub bend: Bend,
    /// What its foot rolls off as it leaves the ground: the channel that
    /// turns its toes, and where their knuckle is.
    pub toes: Option<(usize, V3)>,
}

/// Every channel's value. Zero is the model as built.
#[derive(Debug, Clone, PartialEq)]
pub struct Pose(pub Vec<f32>);

impl Pose {
    /// Part way from this to `to`.
    pub fn blend(&self, to: &Pose, t: f32) -> Pose {
        Pose(
            self.0
                .iter()
                .zip(&to.0)
                .map(|(a, b)| a + (b - a) * t)
                .collect(),
        )
    }
}

/// What is wrong with a pose.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum Fault {
    #[error("`{channel}` is at {value:.2}, outside {low:.2} to {high:.2}", low = range[0], high = range[1])]
    Beyond {
        channel: String,
        value: f32,
        range: [f32; 2],
    },
    #[error("`{chain}` is asked to reach {far:.2} m, outside {low:.2} to {high:.2}", low = range[0], high = range[1])]
    OutOfReach {
        chain: String,
        far: f32,
        range: [f32; 2],
    },
    #[error("`{bone}` is {by:.3} m under the ground")]
    Sunk { bone: String, by: f32 },
    #[error("`{guard}` is broken: the point is inside")]
    Inside { guard: String },
    /// Found by a [`crate::Body`], not by the skeleton alone.
    #[error("`{a}` passes through `{b}`")]
    Through { a: String, b: String },
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Skeleton {
    pub channels: Vec<Channel>,
    /// A bone's parent, and the bones a strut hangs between, come before it.
    pub bones: Vec<Bone>,
    pub soles: Vec<Sole>,
    pub guards: Vec<Guard>,
    pub chains: Vec<Chain>,
    /// Pairs of bones allowed to pass through each other, the lower first:
    /// what the rig says may touch, beyond bones fastened at a joint.
    pub touches: Vec<(usize, usize)>,
    /// How far a sole may be under the ground before it is a fault, metres.
    pub sink: f32,
}

fn wrap(angle: f32) -> f32 {
    let turned = (angle + PI).rem_euclid(TAU) - PI;
    if turned <= -PI {
        turned + TAU
    } else {
        turned
    }
}

impl Skeleton {
    pub fn channel(&self, name: &str) -> Option<usize> {
        self.channels.iter().position(|c| c.name == name)
    }

    pub fn bone(&self, name: &str) -> Option<usize> {
        self.bones.iter().position(|b| b.name == name)
    }

    pub fn chain(&self, name: &str) -> Option<usize> {
        self.chains.iter().position(|c| c.name == name)
    }

    /// The channels that move `bone`: its own joints', those of every bone
    /// it hangs from, and for a strut those of the two it spans.
    pub fn drivers(&self, bone: usize) -> BTreeSet<usize> {
        let mut found = BTreeSet::new();
        let mut waiting = vec![bone];
        while let Some(bone) = waiting.pop() {
            match &self.bones[bone].carry {
                Carry::Joints(drives) => {
                    found.extend(drives.iter().map(|drive| drive.channel));
                    waiting.extend(self.bones[bone].parent);
                }
                Carry::Strut { pin, aim } => waiting.extend([pin.0, aim.0]),
            }
        }
        found
    }

    /// The model as built.
    pub fn rest(&self) -> Pose {
        Pose(vec![0.0; self.channels.len()])
    }

    /// Where every bone goes in `pose`: a move from where it is built, in
    /// the bones' order.
    pub fn moves(&self, pose: &Pose) -> Vec<Affine> {
        let mut out: Vec<Affine> = Vec::with_capacity(self.bones.len());
        for bone in &self.bones {
            let at = match &bone.carry {
                Carry::Joints(drives) => {
                    let mut own = Affine::IDENTITY;
                    for drive in drives.iter().rev() {
                        let value = pose.0[drive.channel] * drive.by;
                        let step = match drive.joint {
                            Joint::Turn { pivot, axis } => about(pivot, axis, value),
                            Joint::Slide { along } => shift(mul(along, value)),
                        };
                        own = then(step, own);
                    }
                    match bone.parent {
                        Some(parent) => then(out[parent], own),
                        None => own,
                    }
                }
                Carry::Strut { pin, aim: to } => {
                    // Seen from the bone it rolls with (its parent, or the
                    // one it is pinned to): carried to its pin, and turned
                    // on it the shortest way to point at its aim.
                    let frame = out[bone.parent.unwrap_or(pin.0)];
                    let back = undone(frame);
                    let pinned = back.apply(out[pin.0].apply(pin.1));
                    let aimed = back.apply(out[to.0].apply(to.1));
                    then(
                        frame,
                        then(
                            shift(sub(pinned, pin.1)),
                            aim(pin.1, sub(to.1, pin.1), sub(aimed, pinned)),
                        ),
                    )
                }
            };
            out.push(at);
        }
        out
    }

    /// Everything wrong with `pose`: a channel past its stop, a sole under
    /// the ground, a guarded point inside what it is kept out of.
    pub fn faults(&self, pose: &Pose) -> Vec<Fault> {
        let mut found = Vec::new();
        for (channel, &value) in self.channels.iter().zip(&pose.0) {
            let range = channel.stop;
            if value < range[0] - 1e-4 || value > range[1] + 1e-4 {
                found.push(Fault::Beyond {
                    channel: channel.name.clone(),
                    value,
                    range,
                });
            }
        }
        let placed = self.moves(pose);
        for sole in &self.soles {
            let z = placed[sole.bone].apply(sole.at)[2];
            if z < -self.sink {
                found.push(Fault::Sunk {
                    bone: self.bones[sole.bone].name.clone(),
                    by: -z,
                });
            }
        }
        for guard in &self.guards {
            // In the frame of what it is kept out of, as that is built.
            let p = undone(placed[guard.out_of]).apply(placed[guard.bone].apply(guard.at));
            let nearer = sub(p, mul(unit(sub(p, guard.centre)), guard.margin));
            let from = sub(nearer, guard.centre);
            let far = length(from);
            let n = unit(from);
            let [rx, ry, up, down] = guard.radii;
            let rz = if n[2] >= 0.0 { up } else { down };
            let skin = 1.0
                / libm::sqrtf(
                    n[0] * n[0] / (rx * rx) + n[1] * n[1] / (ry * ry) + n[2] * n[2] / (rz * rz),
                );
            if far < 1e-6 || far <= skin {
                found.push(Fault::Inside {
                    guard: guard.name.clone(),
                });
            }
        }
        found
    }

    /// A chain's plane: the ways ahead and up, square to its hinges.
    fn plane(chain: &Chain) -> [V3; 2] {
        let k = unit(chain.axis);
        let ahead = unit(sub(chain.ahead, mul(k, dot(k, chain.ahead))));
        [ahead, cross(k, ahead)]
    }

    /// The hinge angles that put `chain`'s last hinge `ankle` (ahead, up)
    /// from where it is built, with what hangs from it pitched `pitch` from
    /// how it is built (toes up is more).
    pub fn reach(&self, chain: usize, ankle: [f32; 2], pitch: f32) -> Result<[f32; 3], Fault> {
        let chain = &self.chains[chain];
        let [u, v] = Self::plane(chain);
        let flat = |p: V3| [dot(p, u), dot(p, v)];
        let [h, k, a] = chain.pivots.map(flat);
        let thigh = libm::hypotf(k[0] - h[0], k[1] - h[1]);
        let shin = libm::hypotf(a[0] - k[0], a[1] - k[1]);
        let to = [a[0] + ankle[0] - h[0], a[1] + ankle[1] - h[1]];
        let far = libm::hypotf(to[0], to[1]);
        let range = [(thigh - shin).abs() + 0.02, thigh + shin - 0.02];
        if far < range[0] || far > range[1] {
            return Err(Fault::OutOfReach {
                chain: chain.name.clone(),
                far,
                range,
            });
        }
        let line = libm::atan2f(to[1], to[0]);
        let open = libm::acosf(
            ((thigh * thigh + far * far - shin * shin) / (2.0 * thigh * far)).clamp(-1.0, 1.0),
        );
        let thigh_way = match chain.bend {
            Bend::Behind => line - open,
            Bend::Ahead => line + open,
        };
        let (sin, cos) = libm::sincosf(thigh_way);
        let knee = [thigh * cos, thigh * sin];
        let shin_way = libm::atan2f(to[1] - knee[1], to[0] - knee[0]);
        let thigh_built = libm::atan2f(k[1] - h[1], k[0] - h[0]);
        let shin_built = libm::atan2f(a[1] - k[1], a[0] - k[0]);
        let hip = wrap(thigh_way - thigh_built);
        let knee = wrap(shin_way - shin_built - hip);
        Ok([hip, knee, pitch - hip - knee])
    }

    /// Where `chain`'s last hinge goes when a foot that would have it at
    /// `ankle` pitches by `pitch` about its toes' knuckle, which stays put:
    /// a foot rolling off its toes. A chain with no toes does not roll.
    pub fn rolled(&self, chain: usize, ankle: [f32; 2], pitch: f32) -> [f32; 2] {
        let chain = &self.chains[chain];
        let Some((_, knuckle)) = chain.toes else {
            return ankle;
        };
        let [u, v] = Self::plane(chain);
        let from = sub(knuckle, chain.pivots[2]);
        let out = [dot(from, u), dot(from, v)];
        let (sin, cos) = libm::sincosf(pitch);
        [
            ankle[0] + out[0] - (out[0] * cos - out[1] * sin),
            ankle[1] + out[1] - (out[0] * sin + out[1] * cos),
        ]
    }

    /// Set `chain`'s hinges in `pose` to reach `ankle` at `pitch`, its toes
    /// turned `toes`.
    pub fn plant(
        &self,
        pose: &mut Pose,
        chain: usize,
        ankle: [f32; 2],
        pitch: f32,
        toes: f32,
    ) -> Result<(), Fault> {
        let angles = self.reach(chain, ankle, pitch)?;
        let c = &self.chains[chain];
        for (channel, angle) in c.hinges.into_iter().zip(angles) {
            pose.0[channel] = angle;
        }
        if let Some((channel, _)) = c.toes {
            pose.0[channel] = toes;
        }
        Ok(())
    }
}

// ── a walk ──────────────────────────────────────────────────────────────────

/// One leg's part in a walk: its chain, and how far into the cycle it is
/// when the walk starts (0 lands as the walk starts, 0.5 half a cycle on).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    pub chain: usize,
    pub lead: f32,
}

/// The shape a sway takes over its wave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wave {
    Sine,
    /// A sine's upper half, and still for the lower.
    Half,
    /// The amount, held.
    Hold,
}

/// A channel that swings with the walk: an arm against a leg, a body over
/// its planted foot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sway {
    pub channel: usize,
    pub amount: f32,
    /// Waves a cycle, and how far into its wave it is as the walk starts.
    pub beats: f32,
    pub lead: f32,
    pub wave: Wave,
}

/// A walk on planted feet: each foot stays where it lands, rolls off its
/// toes, and swings forward to land at the ground's own pace.
#[derive(Debug, Clone, PartialEq)]
pub struct Gait {
    pub name: String,
    /// How far it goes in one cycle of its legs, metres, and how long that
    /// takes, seconds.
    pub stride: f32,
    pub period: f32,
    /// The share of a cycle a foot is on the ground.
    pub duty: f32,
    /// How high a foot lifts in its swing.
    pub lift: f32,
    /// How far its heel has pitched up by the time it leaves the ground,
    /// radians, and the share of its time on the ground that takes.
    pub roll_off: [f32; 2],
    /// How far the body rides below its built height, and how far it bobs.
    pub crouch: f32,
    pub bob: f32,
    /// The channels that carry the body ahead and up.
    pub forward: usize,
    pub up: usize,
    pub steps: Vec<Step>,
    pub sways: Vec<Sway>,
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Gait {
    /// How fast it goes, metres a second.
    pub fn speed(&self) -> f32 {
        self.stride / self.period
    }

    /// Where a foot's last hinge should be at `phase` of its cycle (0 as it
    /// lands) with the body `drop` below its built height: (ahead, up), its
    /// pitch, and its toes' turn.
    fn foot(&self, sk: &Skeleton, chain: usize, phase: f32, drop: f32) -> ([f32; 2], f32, f32) {
        let half = self.stride * self.duty * 0.5;
        let [off, share] = self.roll_off;
        if phase < self.duty {
            // Planted: carried back under the body, rolling off at the end.
            let u = phase / self.duty;
            let pitch = -off * smooth((u - (1.0 - share)) / share);
            let flat = [half * (1.0 - 2.0 * u), drop];
            (sk.rolled(chain, flat, pitch), pitch, -pitch)
        } else {
            // Swung forward: lifted, its toes dropping level as it goes.
            let v = (phase - self.duty) / (1.0 - self.duty);
            let pitch = -off * (1.0 - smooth(v / 0.5));
            let left = sk.rolled(chain, [-half, drop], -off);
            // It leaves the ground and comes back to it at the ground's own
            // pace under the body, so it neither scuffs nor stops dead: it
            // reaches a little ahead and is drawn back as it lands.
            let pace = -2.0 * half * (1.0 - self.duty) / self.duty;
            let (v2, v3) = (v * v, v * v * v);
            let along = half * (6.0 * v2 - 4.0 * v3 - 1.0) + pace * (2.0 * v3 - 3.0 * v2 + v);
            // Up quickly, to clear its own toes, and down with no speed
            // left as it lands.
            let rise = libm::sinf(PI * v);
            let lifted = self.lift * if v < 0.5 { rise } else { rise * rise };
            let carry = 1.0 - smooth(v / 0.3);
            let ankle = [
                along + (left[0] + half) * carry,
                drop + lifted + (left[1] - drop) * carry,
            ];
            (ankle, pitch, -pitch * carry)
        }
    }

    /// The point in a cycle at which it can start or stop from standing: its
    /// first foot flat under it, half way through its time on the ground.
    /// For two legs half a cycle apart, the other is then at the top of its
    /// swing, straight above where it stands.
    pub fn poised(&self) -> f32 {
        self.duty * 0.5
    }

    /// `cycles` into walking from where the model is built, however fast: a
    /// planted foot stays where it is at any pace. The body is
    /// `stride * cycles` on.
    pub fn after(&self, sk: &Skeleton, cycles: f32) -> Result<Pose, Fault> {
        let cycle = cycles.rem_euclid(1.0);
        // Lowest as each foot takes the weight, twice a cycle.
        let drop = self.crouch + self.bob * libm::cosf(2.0 * TAU * cycle);
        let mut pose = sk.rest();
        pose.0[self.forward] = self.stride * cycles;
        pose.0[self.up] = -drop;
        for step in &self.steps {
            let phase = (cycle + step.lead).rem_euclid(1.0);
            let (ankle, pitch, toes) = self.foot(sk, step.chain, phase, drop);
            sk.plant(&mut pose, step.chain, ankle, pitch, toes)?;
        }
        for sway in &self.sways {
            let wave = libm::sinf(TAU * (sway.beats * cycle + sway.lead));
            pose.0[sway.channel] = sway.amount
                * match sway.wave {
                    Wave::Sine => wave,
                    Wave::Half => wave.max(0.0),
                    Wave::Hold => 1.0,
                };
        }
        Ok(pose)
    }

    /// From standing as built (`share` 0) to [`Gait::poised`] (1): the body
    /// sinks and each foot goes straight to where it is poised. For two
    /// legs half a cycle apart neither foot moves along the ground.
    pub fn ready(&self, sk: &Skeleton, share: f32) -> Result<Pose, Fault> {
        let poised = self.after(sk, self.poised())?;
        let drop = -poised.0[self.up];
        let mut pose = sk.rest().blend(&poised, share);
        pose.0[self.forward] = 0.0;
        for step in &self.steps {
            let phase = (self.poised() + step.lead).rem_euclid(1.0);
            let (ankle, pitch, toes) = self.foot(sk, step.chain, phase, drop);
            sk.plant(
                &mut pose,
                step.chain,
                [ankle[0] * share, ankle[1] * share],
                pitch * share,
                toes * share,
            )?;
        }
        Ok(pose)
    }
}
