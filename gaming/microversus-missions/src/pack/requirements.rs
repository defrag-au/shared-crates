//! Squad-scope requirements — hard gates on deploying a squad.
//!
//! Per-role predicates say what an *asset* is; these say what a *squad* must
//! be (`docs/MISSION_CONTENT_PACK.md` D3). The gap was surfaced by the faction
//! axis, where "all one faction" isn't expressible per-placement.
//!
//! Guidance for authors lives in the design doc: prefer *soft* gating in Ink
//! (`{squad_uniform}` branches) over hard gates here. Hard gates are for
//! structural facts — "this is a three-person job" — not for flavour.

use serde::{Deserialize, Serialize};

use crate::contract::Squad;

/// A constraint over a whole squad.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SquadRequirement {
    MinSize {
        value: u8,
    },
    MaxSize {
        value: u8,
    },
    MinPower {
        value: i32,
    },
    MinRole {
        role: String,
        count: u8,
    },
    MaxRole {
        role: String,
        count: u8,
    },
    /// All members share one primary-axis value.
    Uniform,
    /// At least N distinct axis values represented.
    MinDistinctAxis {
        value: u8,
    },
    /// No more than N members of any one axis value.
    MaxPerAxisValue {
        value: u8,
    },
}

impl SquadRequirement {
    /// Is this requirement satisfied? Returns `Ok(())` or a player-facing
    /// reason, so the deploy button can say *why* it's disabled rather than
    /// just being grey.
    pub fn check(&self, squad: &Squad) -> Result<(), String> {
        match self {
            Self::MinSize { value } => {
                let size = squad.size() as u8;
                if size >= *value {
                    Ok(())
                } else {
                    Err(format!("Needs at least {value} members (you have {size})"))
                }
            }
            Self::MaxSize { value } => {
                let size = squad.size() as u8;
                if size <= *value {
                    Ok(())
                } else {
                    Err(format!("Takes at most {value} members (you have {size})"))
                }
            }
            Self::MinPower { value } => {
                let power = squad.power();
                if power >= *value {
                    Ok(())
                } else {
                    Err(format!("Needs {value} power (you have {power})"))
                }
            }
            Self::MinRole { role, count } => {
                let have = squad.count_role(role) as u8;
                if have >= *count {
                    Ok(())
                } else {
                    Err(format!("Needs {count}× {role} (you have {have})"))
                }
            }
            Self::MaxRole { role, count } => {
                let have = squad.count_role(role) as u8;
                if have <= *count {
                    Ok(())
                } else {
                    Err(format!("Takes at most {count}× {role} (you have {have})"))
                }
            }
            Self::Uniform => {
                if squad.is_uniform() {
                    Ok(())
                } else {
                    Err("All members must share the same allegiance".to_string())
                }
            }
            Self::MinDistinctAxis { value } => {
                let have = squad.axis_count() as u8;
                if have >= *value {
                    Ok(())
                } else {
                    Err(format!(
                        "Needs {value} different allegiances (you have {have})"
                    ))
                }
            }
            Self::MaxPerAxisValue { value } => {
                let mut counts: Vec<(&str, u8)> = Vec::new();
                for m in &squad.members {
                    if let Some(axis) = m.axis.as_deref() {
                        match counts.iter_mut().find(|(a, _)| *a == axis) {
                            Some((_, n)) => *n += 1,
                            None => counts.push((axis, 1)),
                        }
                    }
                }
                match counts.iter().find(|(_, n)| n > value) {
                    Some((axis, n)) => Err(format!("At most {value} from {axis} (you have {n})")),
                    None => Ok(()),
                }
            }
        }
    }

    /// Role ids this requirement references, so the validator can check them
    /// against the pack.
    pub fn referenced_roles(&self) -> Option<&str> {
        match self {
            Self::MinRole { role, .. } | Self::MaxRole { role, .. } => Some(role),
            _ => None,
        }
    }

    /// True if this requirement can only ever be satisfied by a pack with a
    /// primary axis. Checked at pack load so an axis-less pack declaring
    /// `uniform` fails loudly rather than silently gating everything shut.
    pub fn needs_axis(&self) -> bool {
        matches!(
            self,
            Self::Uniform | Self::MinDistinctAxis { .. } | Self::MaxPerAxisValue { .. }
        )
    }
}

/// Check every requirement, collecting all failures rather than the first —
/// a player fixing one gate shouldn't discover the next only on retry.
pub fn check_all(requirements: &[SquadRequirement], squad: &Squad) -> Vec<String> {
    requirements
        .iter()
        .filter_map(|r| r.check(squad).err())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::SquadMember;

    fn squad() -> Squad {
        Squad::new(
            "S",
            vec![
                SquadMember::new("A")
                    .with_role("mechanic")
                    .with_axis("Ironclad")
                    .with_power(400),
                SquadMember::new("B")
                    .with_role("scavenger")
                    .with_axis("Ironclad")
                    .with_power(300),
            ],
        )
    }

    #[test]
    fn size_and_power_gates() {
        let s = squad();
        assert!(SquadRequirement::MinSize { value: 2 }.check(&s).is_ok());
        assert!(SquadRequirement::MinSize { value: 3 }.check(&s).is_err());
        assert!(SquadRequirement::MaxSize { value: 2 }.check(&s).is_ok());
        assert!(SquadRequirement::MinPower { value: 700 }.check(&s).is_ok());
        assert!(SquadRequirement::MinPower { value: 701 }.check(&s).is_err());
    }

    #[test]
    fn role_gates() {
        let s = squad();
        assert!(SquadRequirement::MinRole {
            role: "mechanic".into(),
            count: 1
        }
        .check(&s)
        .is_ok());
        assert!(SquadRequirement::MinRole {
            role: "medic".into(),
            count: 1
        }
        .check(&s)
        .is_err());
        assert!(SquadRequirement::MaxRole {
            role: "mechanic".into(),
            count: 0
        }
        .check(&s)
        .is_err());
    }

    #[test]
    fn axis_gates() {
        let s = squad();
        assert!(SquadRequirement::Uniform.check(&s).is_ok());
        assert!(SquadRequirement::MaxPerAxisValue { value: 2 }
            .check(&s)
            .is_ok());
        assert!(SquadRequirement::MaxPerAxisValue { value: 1 }
            .check(&s)
            .is_err());
        assert!(SquadRequirement::MinDistinctAxis { value: 2 }
            .check(&s)
            .is_err());
    }

    #[test]
    fn axis_requirements_are_flagged_for_axis_less_packs() {
        assert!(SquadRequirement::Uniform.needs_axis());
        assert!(SquadRequirement::MinDistinctAxis { value: 2 }.needs_axis());
        assert!(!SquadRequirement::MinSize { value: 2 }.needs_axis());
    }

    #[test]
    fn failure_messages_say_what_is_missing() {
        let s = squad();
        let err = SquadRequirement::MinRole {
            role: "medic".into(),
            count: 2,
        }
        .check(&s)
        .unwrap_err();
        assert!(err.contains("medic"), "{err}");
        assert!(err.contains('2'), "{err}");
    }

    #[test]
    fn all_failures_are_reported_together() {
        let s = squad();
        let failures = check_all(
            &[
                SquadRequirement::MinSize { value: 5 },
                SquadRequirement::MinPower { value: 9999 },
                SquadRequirement::MinSize { value: 1 },
            ],
            &s,
        );
        assert_eq!(failures.len(), 2, "a player should see every unmet gate");
    }
}
