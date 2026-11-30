//! Turning collected tags into what the engine should apply.
//!
//! A story emits tags per beat; the engine accumulates them and, at
//! `outcome:`, produces a [`ResolutionRecord`]. Nothing here touches storage or
//! clocks — the worker applies the record, and dampening/repeat logic stays
//! outside because only the worker knows run history.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::squad::Squad;
use super::tags::{MissionOutcome, Tag, Target};

/// Tags collected from one rendered beat, already parsed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BeatConsequences {
    /// Index of the beat within the run, used for idempotent re-application.
    pub beat: usize,
    pub tags: Vec<Tag>,
}

impl BeatConsequences {
    pub fn new(beat: usize, tags: Vec<Tag>) -> Self {
        Self { beat, tags }
    }

    /// The terminal outcome declared on this beat, if any.
    pub fn outcome(&self) -> Option<MissionOutcome> {
        self.tags.iter().find_map(|t| match t {
            Tag::Outcome(o) => Some(*o),
            _ => None,
        })
    }
}

/// A resolved condition change for one squad slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionDelta {
    /// 1-based slot.
    pub slot: u8,
    /// Positive = worse (strain), negative = better (restore).
    pub steps: i16,
}

/// Everything a run should apply, derived from its collected beats.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ResolutionRecord {
    pub outcome: Option<MissionOutcome>,
    /// Sum of `points:` tags. The tier yield is added by the worker, which
    /// knows the mission tier and this player's repeat count.
    pub points_delta: i32,
    /// Material id → quantity.
    pub materials: BTreeMap<String, u32>,
    pub condition_deltas: Vec<ConditionDelta>,
    pub trophies: Vec<String>,
    /// (slot, event id)
    pub history: Vec<(u8, String)>,
    /// Signed minutes applied to the base cooldown.
    pub cooldown_delta_minutes: i64,
    /// First `public:` line seen; later ones ignored (edit budget, §4.2).
    pub public_line: Option<String>,
    /// Widget flow offered on the result card.
    pub redirect: Option<String>,
    /// Highest beat index folded in, so a resumed run can skip re-application.
    pub applied_through_beat: Option<usize>,
}

impl ResolutionRecord {
    /// Fold a run's beats into a record.
    ///
    /// `rng_pick` resolves [`Target::Random`]; the caller supplies it seeded
    /// from the run so resolution stays reproducible. It receives the number of
    /// candidates and returns an index.
    pub fn from_beats(
        beats: &[BeatConsequences],
        squad: &Squad,
        mut rng_pick: impl FnMut(usize) -> usize,
    ) -> Self {
        let mut rec = Self::default();

        for beat in beats {
            rec.applied_through_beat = Some(beat.beat);

            for tag in &beat.tags {
                match tag {
                    Tag::Outcome(o) => {
                        // First outcome wins; a second is a validation error,
                        // but at runtime we must not let it rewrite history.
                        if rec.outcome.is_none() {
                            rec.outcome = Some(*o);
                        }
                    }
                    Tag::Points(n) => rec.points_delta += n,
                    Tag::Material { id, qty } => {
                        *rec.materials.entry(id.clone()).or_insert(0) += qty;
                    }
                    Tag::Strain { target, steps } => {
                        for slot in resolve_target(target, squad, &mut rng_pick) {
                            rec.condition_deltas.push(ConditionDelta {
                                slot,
                                steps: *steps as i16,
                            });
                        }
                    }
                    Tag::Restore { target, steps } => {
                        for slot in resolve_target(target, squad, &mut rng_pick) {
                            rec.condition_deltas.push(ConditionDelta {
                                slot,
                                steps: -(*steps as i16),
                            });
                        }
                    }
                    Tag::Trophy(id) => {
                        // Idempotent per §4.3.
                        if !rec.trophies.contains(id) {
                            rec.trophies.push(id.clone());
                        }
                    }
                    Tag::History { target, event } => {
                        for slot in resolve_target(target, squad, &mut rng_pick) {
                            let entry = (slot, event.clone());
                            if !rec.history.contains(&entry) {
                                rec.history.push(entry);
                            }
                        }
                    }
                    Tag::Cooldown(mins) => rec.cooldown_delta_minutes += mins,
                    Tag::Public(line) => {
                        if rec.public_line.is_none() {
                            rec.public_line = Some(line.clone());
                        }
                    }
                    Tag::Redirect(flow) => rec.redirect = Some(flow.clone()),
                    // Presentation and reserved tags carry no state.
                    Tag::Speaker(_)
                    | Tag::Mood(_)
                    | Tag::Portrait(_)
                    | Tag::Action(_)
                    | Tag::Unknown(_) => {}
                }
            }
        }

        rec
    }

    /// Net condition change per slot, collapsing multiple deltas.
    pub fn net_condition_steps(&self) -> BTreeMap<u8, i16> {
        let mut net = BTreeMap::new();
        for d in &self.condition_deltas {
            *net.entry(d.slot).or_insert(0) += d.steps;
        }
        net
    }

    /// Total strain steps applied — the authoring budget metric
    /// (`docs/MISSION_ATTRITION_ECONOMY.md` §2.3).
    pub fn total_strain_steps(&self) -> i16 {
        self.condition_deltas
            .iter()
            .filter(|d| d.steps > 0)
            .map(|d| d.steps)
            .sum()
    }
}

/// Resolve a target to 1-based slot numbers. An unresolvable target yields an
/// empty vec — a no-op, per §4.4, not an error.
fn resolve_target(
    target: &Target,
    squad: &Squad,
    rng_pick: &mut impl FnMut(usize) -> usize,
) -> Vec<u8> {
    let present = squad.size();
    if present == 0 {
        return Vec::new();
    }

    match target {
        Target::Member(n) => {
            if (*n as usize) <= present {
                vec![*n]
            } else {
                Vec::new()
            }
        }
        Target::Role(role) => squad
            .first_with_role(role)
            .map(|i| vec![(i + 1) as u8])
            .unwrap_or_default(),
        Target::Random => {
            let idx = rng_pick(present) % present;
            vec![(idx + 1) as u8]
        }
        Target::Weakest => squad
            .members
            .iter()
            .enumerate()
            .min_by_key(|(_, m)| m.power)
            .map(|(i, _)| vec![(i + 1) as u8])
            .unwrap_or_default(),
        Target::Strongest => squad
            .members
            .iter()
            .enumerate()
            .max_by_key(|(_, m)| m.power)
            .map(|(i, _)| vec![(i + 1) as u8])
            .unwrap_or_default(),
        Target::All => (1..=present as u8).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::squad::SquadMember;

    fn squad() -> Squad {
        Squad::new(
            "S",
            vec![
                SquadMember::new("Jane")
                    .with_role("mechanic")
                    .with_power(400),
                SquadMember::new("Bolt")
                    .with_role("scavenger")
                    .with_power(300),
                SquadMember::new("Half")
                    .with_role("scavenger")
                    .with_power(200),
            ],
        )
    }

    fn fold(tags: Vec<Tag>) -> ResolutionRecord {
        ResolutionRecord::from_beats(&[BeatConsequences::new(0, tags)], &squad(), |_| 0)
    }

    #[test]
    fn materials_accumulate() {
        let rec = fold(vec![
            Tag::Material {
                id: "scrap".into(),
                qty: 4,
            },
            Tag::Material {
                id: "scrap".into(),
                qty: 2,
            },
        ]);
        assert_eq!(rec.materials["scrap"], 6);
    }

    #[test]
    fn strain_and_restore_are_signed() {
        let rec = fold(vec![
            Tag::Strain {
                target: Target::Member(1),
                steps: 2,
            },
            Tag::Restore {
                target: Target::Member(1),
                steps: 1,
            },
        ]);
        assert_eq!(rec.net_condition_steps()[&1], 1);
        assert_eq!(rec.total_strain_steps(), 2);
    }

    #[test]
    fn targets_resolve_by_power_and_role() {
        assert_eq!(
            fold(vec![Tag::Strain {
                target: Target::Strongest,
                steps: 1
            }])
            .condition_deltas[0]
                .slot,
            1
        );
        assert_eq!(
            fold(vec![Tag::Strain {
                target: Target::Weakest,
                steps: 1
            }])
            .condition_deltas[0]
                .slot,
            3
        );
        assert_eq!(
            fold(vec![Tag::Strain {
                target: Target::Role("scavenger".into()),
                steps: 1
            }])
            .condition_deltas[0]
                .slot,
            2,
            "role targets take the first matching slot"
        );
    }

    #[test]
    fn unresolvable_target_is_a_no_op() {
        let rec = fold(vec![Tag::Strain {
            target: Target::Role("medic".into()),
            steps: 1,
        }]);
        assert!(rec.condition_deltas.is_empty());

        let rec = fold(vec![Tag::Strain {
            target: Target::Member(5),
            steps: 1,
        }]);
        assert!(
            rec.condition_deltas.is_empty(),
            "slot beyond squad size must not wrap onto another member"
        );
    }

    #[test]
    fn all_hits_every_present_member_only() {
        let rec = fold(vec![Tag::Strain {
            target: Target::All,
            steps: 1,
        }]);
        assert_eq!(rec.condition_deltas.len(), 3);
    }

    #[test]
    fn first_public_line_wins() {
        let rec = fold(vec![
            Tag::Public("reached the reactor".into()),
            Tag::Public("left the reactor".into()),
        ]);
        assert_eq!(rec.public_line.as_deref(), Some("reached the reactor"));
    }

    #[test]
    fn first_outcome_wins_at_runtime() {
        // A second outcome is a validation error, but runtime must not let it
        // rewrite an already-resolved run.
        let rec = fold(vec![
            Tag::Outcome(MissionOutcome::Success),
            Tag::Outcome(MissionOutcome::Failure),
        ]);
        assert_eq!(rec.outcome, Some(MissionOutcome::Success));
    }

    #[test]
    fn trophies_and_history_are_idempotent() {
        let rec = fold(vec![
            Tag::Trophy("reactor".into()),
            Tag::Trophy("reactor".into()),
            Tag::History {
                target: Target::Member(1),
                event: "read_log".into(),
            },
            Tag::History {
                target: Target::Member(1),
                event: "read_log".into(),
            },
        ]);
        assert_eq!(rec.trophies.len(), 1);
        assert_eq!(rec.history.len(), 1);
    }

    #[test]
    fn cooldown_modifiers_sum() {
        let rec = fold(vec![Tag::Cooldown(120), Tag::Cooldown(-30)]);
        assert_eq!(rec.cooldown_delta_minutes, 90);
    }

    #[test]
    fn beat_index_is_tracked_for_resume() {
        let rec = ResolutionRecord::from_beats(
            &[
                BeatConsequences::new(0, vec![Tag::Points(5)]),
                BeatConsequences::new(3, vec![Tag::Points(5)]),
            ],
            &squad(),
            |_| 0,
        );
        assert_eq!(rec.applied_through_beat, Some(3));
        assert_eq!(rec.points_delta, 10);
    }
}
