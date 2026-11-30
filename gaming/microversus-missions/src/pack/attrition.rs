//! The condition ladder and its per-pack vocabulary.
//!
//! Five canonical steps (`docs/MISSION_ATTRITION_ECONOMY.md` §2.1), matching
//! the existing `CombatCondition` shape. The engine only ever reasons about
//! positions; packs supply the words, which is what lets Toolheads say
//! *Damaged* and Ug say *Grumpy* over identical mechanics.

use serde::{Deserialize, Serialize};

/// A position on the condition ladder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Condition {
    #[default]
    Fresh,
    Bloodied,
    Battered,
    Critical,
    Incapacitated,
}

impl Condition {
    pub const ALL: [Condition; 5] = [
        Condition::Fresh,
        Condition::Bloodied,
        Condition::Battered,
        Condition::Critical,
        Condition::Incapacitated,
    ];

    /// 0 (Fresh) … 4 (Incapacitated).
    pub fn index(self) -> u8 {
        match self {
            Self::Fresh => 0,
            Self::Bloodied => 1,
            Self::Battered => 2,
            Self::Critical => 3,
            Self::Incapacitated => 4,
        }
    }

    pub fn from_index(i: i16) -> Self {
        match i.clamp(0, 4) {
            0 => Self::Fresh,
            1 => Self::Bloodied,
            2 => Self::Battered,
            3 => Self::Critical,
            _ => Self::Incapacitated,
        }
    }

    /// Canonical id, as used in fixtures and story comparisons against
    /// canonical (rather than pack) names.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Bloodied => "bloodied",
            Self::Battered => "battered",
            Self::Critical => "critical",
            Self::Incapacitated => "incapacitated",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|c| c.as_str().eq_ignore_ascii_case(raw))
    }

    /// Apply signed steps; positive is worse. Saturates at both ends.
    pub fn shifted(self, steps: i16) -> Self {
        Self::from_index(self.index() as i16 + steps)
    }

    /// Incapacitated assets can't be sent on a mission.
    pub fn can_deploy(self) -> bool {
        self != Self::Incapacitated
    }
}

/// Per-pack display names for each ladder position.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Ladder {
    pub fresh: String,
    pub bloodied: String,
    pub battered: String,
    pub critical: String,
    pub incapacitated: String,
}

impl Default for Ladder {
    fn default() -> Self {
        Self {
            fresh: "fresh".into(),
            bloodied: "bloodied".into(),
            battered: "battered".into(),
            critical: "critical".into(),
            incapacitated: "incapacitated".into(),
        }
    }
}

impl Ladder {
    pub fn name_of(&self, condition: Condition) -> &str {
        match condition {
            Condition::Fresh => &self.fresh,
            Condition::Bloodied => &self.bloodied,
            Condition::Battered => &self.battered,
            Condition::Critical => &self.critical,
            Condition::Incapacitated => &self.incapacitated,
        }
    }

    /// Every name a story may legitimately compare against — used by the
    /// validator to catch `{worst_condition == "wrecked"}` when the pack has
    /// no such word.
    pub fn names(&self) -> Vec<&str> {
        vec![
            &self.fresh,
            &self.bloodied,
            &self.battered,
            &self.critical,
            &self.incapacitated,
        ]
    }
}

/// Points cost to climb one step, by the step being left behind.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct RepairCosts {
    pub bloodied: u32,
    pub battered: u32,
    pub critical: u32,
    pub incapacitated: u32,
}

impl Default for RepairCosts {
    fn default() -> Self {
        // docs/MISSION_ATTRITION_ECONOMY.md §2.4
        Self {
            bloodied: 20,
            battered: 30,
            critical: 45,
            incapacitated: 60,
        }
    }
}

impl RepairCosts {
    /// Cost of one step up from `from`. `Fresh` is already the top.
    pub fn step_cost(&self, from: Condition) -> Option<u32> {
        match from {
            Condition::Fresh => None,
            Condition::Bloodied => Some(self.bloodied),
            Condition::Battered => Some(self.battered),
            Condition::Critical => Some(self.critical),
            Condition::Incapacitated => Some(self.incapacitated),
        }
    }

    /// Total to restore all the way to Fresh.
    pub fn full_repair(&self, from: Condition) -> u32 {
        let mut total = 0;
        let mut current = from;
        while let Some(cost) = self.step_cost(current) {
            total += cost;
            current = current.shifted(-1);
        }
        total
    }
}

/// `attrition.toml`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct AttritionConfig {
    /// Hours per free step of recovery. The floor that prevents deadlock.
    pub time_heal_hours: u32,
    pub ladder: Ladder,
    pub repair: RepairCosts,
}

impl Default for AttritionConfig {
    fn default() -> Self {
        Self {
            time_heal_hours: 24,
            ladder: Ladder::default(),
            repair: RepairCosts::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shifting_saturates_at_both_ends() {
        assert_eq!(Condition::Fresh.shifted(-1), Condition::Fresh);
        assert_eq!(
            Condition::Incapacitated.shifted(3),
            Condition::Incapacitated
        );
        assert_eq!(Condition::Fresh.shifted(2), Condition::Battered);
        assert_eq!(Condition::Critical.shifted(-2), Condition::Bloodied);
    }

    #[test]
    fn only_incapacitated_blocks_deployment() {
        assert!(Condition::Critical.can_deploy());
        assert!(!Condition::Incapacitated.can_deploy());
    }

    #[test]
    fn ordering_follows_severity() {
        assert!(Condition::Fresh < Condition::Incapacitated);
        let worst = [Condition::Fresh, Condition::Battered, Condition::Bloodied]
            .into_iter()
            .max()
            .unwrap();
        assert_eq!(worst, Condition::Battered);
    }

    #[test]
    fn full_repair_matches_the_documented_total() {
        // §2.4: Incapacitated → Fresh costs 155 at defaults.
        assert_eq!(
            RepairCosts::default().full_repair(Condition::Incapacitated),
            155
        );
        assert_eq!(RepairCosts::default().full_repair(Condition::Fresh), 0);
        assert_eq!(RepairCosts::default().full_repair(Condition::Bloodied), 20);
    }

    #[test]
    fn escalation_holds() {
        // The behavioural lever: later repair must never be cheaper.
        let r = RepairCosts::default();
        assert!(r.bloodied < r.battered);
        assert!(r.battered < r.critical);
        assert!(r.critical < r.incapacitated);
    }

    #[test]
    fn pack_vocabulary_renames_without_changing_mechanics() {
        let ladder = Ladder {
            fresh: "Nominal".into(),
            bloodied: "Scuffed".into(),
            battered: "Damaged".into(),
            critical: "Failing".into(),
            incapacitated: "Offline".into(),
        };
        assert_eq!(ladder.name_of(Condition::Battered), "Damaged");
        assert!(ladder.names().contains(&"Offline"));
    }

    #[test]
    fn canonical_names_round_trip() {
        for c in Condition::ALL {
            assert_eq!(Condition::parse(c.as_str()), Some(c));
        }
        assert_eq!(Condition::parse("FRESH"), Some(Condition::Fresh));
        assert_eq!(Condition::parse("wrecked"), None);
    }
}
