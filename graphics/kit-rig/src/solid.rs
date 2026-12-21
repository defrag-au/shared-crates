//! Whether a pose puts one bone through another.
//!
//! A [`Body`] is each bone's surface as a triangle mesh, as it is built. In
//! a pose, two bones [`Fault::Through`] each other if their surfaces cross
//! anywhere. Two kinds of pair are spared, and no other. Two bones fastened
//! to each other whose surfaces cross as built: a limb's joint sits inside
//! its neighbour by design, and stays there however it turns. And two the
//! rig names in a `touch` line: what its author has said may meet, such as
//! one soft finger on another. Any other two bones must be clear of each
//! other in every pose, the one they are built in included.
//!
//! The surfaces are tested exactly, triangle against triangle (`parry3d`),
//! so a hollow or a recess counts as the space it is. A bone wholly inside
//! another's shell crosses no surface and is not found here: that is what a
//! skeleton's guards are for.

use std::collections::{BTreeMap, BTreeSet};

use kit_parts::parts::Affine;
use kit_parts::V3;
use parry3d::bounding_volume::BoundingVolume;
use parry3d::math::{Mat3, Pose, Rot3, Vec3};
use parry3d::query::intersection_test;
use parry3d::shape::TriMesh;

use crate::skeleton::{self, Carry, Fault, Skeleton};

/// One channel's change that parts two bones a pose puts through each
/// other: the smallest there is, as a share of what its stops allow.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Remedy {
    pub channel: usize,
    /// What the pose has it at, and the nearest value that is clear.
    pub from: f32,
    pub to: f32,
    /// Its twin on the other side, where the two were at one value and
    /// were moved together: what a pose that names neither side sets.
    pub twin: Option<usize>,
}

/// How a [`Remedy`] is looked for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Search {
    /// How many steps a channel's whole travel is walked in.
    pub steps: u32,
    /// How many times the step that finds a clear value is halved.
    pub halvings: u32,
    /// What a found value is rounded to, away from the clash: what a
    /// script's author would write.
    pub round: f32,
}

impl Search {
    pub const FINE: Search = Search {
        steps: 64,
        halvings: 8,
        round: 0.01,
    };
}

/// Why a body could not be made.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BodyError {
    #[error("the skeleton has no bone `{0}`")]
    NoBone(String),
    #[error("`{bone}`'s surface is not a mesh: {why}")]
    NotAMesh { bone: String, why: String },
}

/// Every bone's surface, and the pairs that cross as built.
#[derive(Clone)]
pub struct Body {
    /// A bone's surface, in the skeleton's order; `None` where it has none.
    surfaces: Vec<Option<TriMesh>>,
    spared: BTreeSet<(usize, usize)>,
}

fn pose(at: &Affine) -> Pose {
    let turn = Mat3::from_cols(Vec3::from(at.x), Vec3::from(at.y), Vec3::from(at.z));
    Pose::from_parts(Vec3::from(at.t), Rot3::from_mat3(&turn))
}

/// The bones a bone is fastened to: its parent, or the two a strut spans.
fn holds(sk: &Skeleton, bone: usize) -> Vec<usize> {
    match &sk.bones[bone].carry {
        Carry::Joints(_) => sk.bones[bone].parent.into_iter().collect(),
        Carry::Strut { pin, aim } => vec![pin.0, aim.0],
    }
}

/// Whether `a` and `b` are fastened to each other: one hangs from the
/// other at a joint, or they are the two halves of one ram.
fn fastened(sk: &Skeleton, a: usize, b: usize) -> bool {
    let (of_a, of_b) = (holds(sk, a), holds(sk, b));
    let ram = |one: &[usize], other: &[usize]| {
        one.len() == 2 && other.len() == 2 && one.iter().all(|bone| other.contains(bone))
    };
    of_a.contains(&b) || of_b.contains(&a) || ram(&of_a, &of_b)
}

impl Body {
    /// A body for `sk` from each bone's meshes, by the bone's name: their
    /// corners, and triangles of three corners each. A bone given several
    /// meshes has all of them for its surface; one given none has no
    /// surface and passes through anything.
    pub fn new(
        sk: &Skeleton,
        meshes: impl IntoIterator<Item = (String, Vec<V3>, Vec<[u32; 3]>)>,
    ) -> Result<Body, BodyError> {
        let mut joined: BTreeMap<usize, (Vec<Vec3>, Vec<[u32; 3]>)> = BTreeMap::new();
        for (name, corners, triangles) in meshes {
            let bone = sk.bone(&name).ok_or(BodyError::NoBone(name))?;
            let (all, faces) = joined.entry(bone).or_default();
            let first = all.len() as u32;
            all.extend(corners.into_iter().map(Vec3::from));
            faces.extend(
                triangles
                    .into_iter()
                    .map(|t| t.map(|corner| first + corner)),
            );
        }
        let mut surfaces = vec![None; sk.bones.len()];
        for (bone, (corners, triangles)) in joined {
            let mesh = TriMesh::new(corners, triangles).map_err(|e| BodyError::NotAMesh {
                bone: sk.bones[bone].name.clone(),
                why: e.to_string(),
            })?;
            surfaces[bone] = Some(mesh);
        }
        let mut body = Body {
            surfaces,
            spared: BTreeSet::new(),
        };
        body.spared = body
            .crossing(&vec![Affine::IDENTITY; sk.bones.len()])
            .into_iter()
            .filter(|(a, b)| fastened(sk, *a, *b))
            .chain(sk.touches.iter().copied())
            .collect();
        Ok(body)
    }

    /// The pairs of bones whose surfaces cross with each bone moved by
    /// `moves`, the lower first; spared pairs are not looked at.
    fn crossing(&self, moves: &[Affine]) -> BTreeSet<(usize, usize)> {
        let placed: Vec<_> = self
            .surfaces
            .iter()
            .zip(moves)
            .map(|(surface, at)| {
                let surface = surface.as_ref()?;
                let at = pose(at);
                Some((surface, at, surface.aabb(&at)))
            })
            .collect();
        let mut found = BTreeSet::new();
        for (a, first) in placed.iter().enumerate() {
            let Some((mesh_a, at_a, box_a)) = first else {
                continue;
            };
            for (b, second) in placed.iter().enumerate().skip(a + 1) {
                let Some((mesh_b, at_b, box_b)) = second else {
                    continue;
                };
                if self.spared.contains(&(a, b)) || !box_a.intersects(box_b) {
                    continue;
                }
                // A pair the test cannot answer is not one that crosses.
                if intersection_test(at_a, *mesh_a, at_b, *mesh_b).is_ok_and(|r| r.intersecting) {
                    found.insert((a, b));
                }
            }
        }
        found
    }

    /// Each pair of bones that `moves` puts through each other.
    pub fn through(&self, sk: &Skeleton, moves: &[Affine]) -> Vec<Fault> {
        self.crossing(moves)
            .into_iter()
            .map(|(a, b)| Fault::Through {
                a: sk.bones[a].name.clone(),
                b: sk.bones[b].name.clone(),
            })
            .collect()
    }

    /// The nearest change to one channel that parts bones `a` and `b`,
    /// which `pose` puts through each other. A channel is tried if it
    /// moves one of the two and not the other, is not in `held`, and has
    /// both its stops. A value is clear if the two no longer cross, no
    /// other pair starts to, and the skeleton finds no new fault in it.
    /// `None` if no one channel can part them.
    pub fn remedy(
        &self,
        sk: &Skeleton,
        pose: &skeleton::Pose,
        (a, b): (usize, usize),
        held: &BTreeSet<usize>,
        search: Search,
    ) -> Option<Remedy> {
        let pair = (a.min(b), a.max(b));
        let crossed = self.crossing(&sk.moves(pose));
        let alone = BTreeMap::new();
        self.nearest(sk, pose, &[pair], (held, &alone), search, |now| {
            !now.contains(&pair) && now.is_subset(&crossed)
        })
    }

    /// As [`Body::remedy`], for everything `pose` puts through anything:
    /// the nearest change to one channel that leaves no two bones crossing.
    /// `None` if nothing crosses, or no one channel parts all that does.
    /// A channel in `twins` whose twin is at the same value is moved with
    /// it: both arms of a pose that bends both.
    pub fn remedy_all(
        &self,
        sk: &Skeleton,
        pose: &skeleton::Pose,
        held: &BTreeSet<usize>,
        twins: &BTreeMap<usize, usize>,
        search: Search,
    ) -> Option<Remedy> {
        let crossed: Vec<_> = self.crossing(&sk.moves(pose)).into_iter().collect();
        self.nearest(
            sk,
            pose,
            &crossed,
            (held, twins),
            search,
            BTreeSet::is_empty,
        )
    }

    /// The nearest change to one channel that makes what crosses `parted`:
    /// a channel that moves one of some pair in `pairs` and not the other.
    fn nearest(
        &self,
        sk: &Skeleton,
        pose: &skeleton::Pose,
        pairs: &[(usize, usize)],
        (held, twins): (&BTreeSet<usize>, &BTreeMap<usize, usize>),
        search: Search,
        parted: impl Fn(&BTreeSet<(usize, usize)>) -> bool,
    ) -> Option<Remedy> {
        let faulty = sk.faults(pose);
        let clear = |(channel, twin): (usize, Option<usize>), value: f32| {
            let mut trial = pose.clone();
            trial.0[channel] = value;
            if let Some(twin) = twin {
                trial.0[twin] = value;
            }
            if sk.faults(&trial).iter().any(|f| !faulty.contains(f)) {
                return false;
            }
            parted(&self.crossing(&sk.moves(&trial)))
        };
        let tried: BTreeSet<usize> = pairs
            .iter()
            .flat_map(|&(a, b)| {
                let (of_a, of_b) = (sk.drivers(a), sk.drivers(b));
                of_a.symmetric_difference(&of_b)
                    .copied()
                    .collect::<Vec<_>>()
            })
            .collect();
        let mut best: Option<(f32, Remedy)> = None;
        for channel in tried {
            let [low, high] = sk.channels[channel].stop;
            if held.contains(&channel) || !(high - low).is_finite() || high <= low {
                continue;
            }
            let from = pose.0[channel];
            let twin = twins
                .get(&channel)
                .copied()
                .filter(|twin| !held.contains(twin) && (pose.0[*twin] - from).abs() < 1e-4);
            let channel = (channel, twin);
            let step = (high - low) / search.steps as f32;
            // Outward a step at a time, both ways at once: the first clear
            // value is the nearest, to within a step.
            let found = (1..=search.steps)
                .flat_map(|k| [1.0, -1.0].map(|way| (way, from + way * step * k as f32)))
                .filter(|(_, value)| (low..=high).contains(value))
                .find(|(_, value)| clear(channel, *value));
            let Some((way, mut good)) = found else {
                continue;
            };
            let mut bad = good - way * step;
            for _ in 0..search.halvings {
                let mid = 0.5 * (good + bad);
                if clear(channel, mid) {
                    good = mid;
                } else {
                    bad = mid;
                }
            }
            let parts = good / search.round;
            let round = if way > 0.0 {
                parts.ceil()
            } else {
                parts.floor()
            } * search.round;
            let to = if (low..=high).contains(&round) && clear(channel, round) {
                round
            } else {
                good
            };
            let share = (to - from).abs() / (high - low);
            if best.is_none_or(|(least, _)| share < least) {
                let (channel, twin) = channel;
                best = Some((
                    share,
                    Remedy {
                        channel,
                        from,
                        to,
                        twin,
                    },
                ));
            }
        }
        best.map(|(_, remedy)| remedy)
    }

    /// How many pairs are spared: fastened bones that cross as built, and
    /// what the rig says may touch.
    pub fn spared(&self) -> usize {
        self.spared.len()
    }
}
