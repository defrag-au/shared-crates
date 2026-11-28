//! Points yield, cooldown, dampening and progression gates.
//!
//! Defaults are `docs/MISSION_ATTRITION_ECONOMY.md`; every value is a pack
//! override. The *structure* is engine and shouldn't vary between packs.

use serde::{Deserialize, Serialize};

use crate::contract::MissionOutcome;

/// Yield for one tier, by outcome.
#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
pub struct TierYield {
    pub success: i32,
    pub partial: i32,
    pub failure: i32,
}

impl TierYield {
    pub fn for_outcome(&self, outcome: MissionOutcome) -> i32 {
        match outcome {
            MissionOutcome::Success => self.success,
            MissionOutcome::Partial => self.partial,
            MissionOutcome::Failure => self.failure,
        }
    }
}

/// Per-tier yields. Tiers are 1-based and currently 1..=3.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct YieldTable {
    pub t1: TierYield,
    pub t2: TierYield,
    pub t3: TierYield,
}

impl Default for YieldTable {
    fn default() -> Self {
        Self {
            t1: TierYield {
                success: 30,
                partial: 15,
                failure: 5,
            },
            t2: TierYield {
                success: 60,
                partial: 30,
                failure: 10,
            },
            t3: TierYield {
                success: 100,
                partial: 50,
                failure: 15,
            },
        }
    }
}

impl YieldTable {
    pub fn tier(&self, tier: u8) -> TierYield {
        match tier {
            1 => self.t1,
            2 => self.t2,
            _ => self.t3,
        }
    }
}

/// Base cooldowns per tier, in hours.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct CooldownTable {
    pub t1_hours: u32,
    pub t2_hours: u32,
    pub t3_hours: u32,
    /// Points per hour skipped. Must keep skipping worse than waiting.
    pub skip_per_hour: u32,
    /// Story `cooldown:` modifiers clamp to this multiple of base.
    pub modifier_clamp: (f32, f32),
}

impl Default for CooldownTable {
    fn default() -> Self {
        Self {
            t1_hours: 6,
            t2_hours: 8,
            t3_hours: 12,
            skip_per_hour: 10,
            modifier_clamp: (0.5, 2.0),
        }
    }
}

impl CooldownTable {
    pub fn base_minutes(&self, tier: u8) -> i64 {
        60 * match tier {
            1 => self.t1_hours,
            2 => self.t2_hours,
            _ => self.t3_hours,
        } as i64
    }

    /// Apply a story's signed modifier, clamped so a story can't zero a
    /// cooldown or make one punitive.
    pub fn effective_minutes(&self, tier: u8, modifier_minutes: i64) -> i64 {
        let base = self.base_minutes(tier);
        let lo = (base as f32 * self.modifier_clamp.0).round() as i64;
        let hi = (base as f32 * self.modifier_clamp.1).round() as i64;
        (base + modifier_minutes).clamp(lo, hi)
    }
}

/// XP weights and level gates.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct XpWeights {
    pub t1: f32,
    pub t2: f32,
    pub t3: f32,
    /// Multiplier applied when the run failed.
    pub failure_mult: f32,
}

impl Default for XpWeights {
    fn default() -> Self {
        Self {
            t1: 1.0,
            t2: 2.0,
            t3: 4.0,
            failure_mult: 0.5,
        }
    }
}

impl XpWeights {
    pub fn award(&self, tier: u8, outcome: MissionOutcome) -> f32 {
        let base = match tier {
            1 => self.t1,
            2 => self.t2,
            _ => self.t3,
        };
        if outcome == MissionOutcome::Failure {
            base * self.failure_mult
        } else {
            base
        }
    }
}

/// One progression gate.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LevelGate {
    pub level: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tiers: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub squad_size: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub squads: Option<u8>,
}

/// `economy.toml`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct EconomyConfig {
    #[serde(rename = "yield")]
    pub yields: YieldTable,
    pub cooldown: CooldownTable,
    /// Multipliers for the 1st, 2nd, 3rd+ run of the same offer.
    pub repeat_dampening: Vec<f32>,
    pub xp: XpWeights,
    pub gates: Vec<LevelGate>,
}

impl Default for EconomyConfig {
    fn default() -> Self {
        Self {
            yields: YieldTable::default(),
            cooldown: CooldownTable::default(),
            repeat_dampening: vec![1.0, 0.75, 0.5],
            xp: XpWeights::default(),
            gates: vec![
                LevelGate {
                    level: 1,
                    tiers: Some(vec![1]),
                    squad_size: Some(3),
                    squads: Some(1),
                },
                LevelGate {
                    level: 3,
                    tiers: Some(vec![1, 2]),
                    squad_size: None,
                    squads: None,
                },
                LevelGate {
                    level: 5,
                    tiers: None,
                    squad_size: Some(4),
                    squads: None,
                },
                LevelGate {
                    level: 8,
                    tiers: Some(vec![1, 2, 3]),
                    squad_size: Some(5),
                    squads: None,
                },
                LevelGate {
                    level: 12,
                    tiers: None,
                    squad_size: Some(6),
                    squads: None,
                },
            ],
        }
    }
}

impl EconomyConfig {
    /// Dampening multiplier for the Nth run (0-based) of the same offer.
    pub fn dampening(&self, prior_runs: usize) -> f32 {
        if self.repeat_dampening.is_empty() {
            return 1.0;
        }
        let idx = prior_runs.min(self.repeat_dampening.len() - 1);
        self.repeat_dampening[idx]
    }

    /// Points a run yields: tier yield, dampened, plus story deltas.
    ///
    /// Story deltas are *not* dampened — a bribe paid costs the same on the
    /// third run — and the total floors at zero, since balances never go
    /// negative (§3.1).
    pub fn points_for_run(
        &self,
        tier: u8,
        outcome: MissionOutcome,
        prior_runs: usize,
        story_delta: i32,
    ) -> i32 {
        let base = self.yields.tier(tier).for_outcome(outcome) as f32;
        let dampened = (base * self.dampening(prior_runs)).round() as i32;
        (dampened + story_delta).max(0)
    }

    /// Highest tier unlocked at a level.
    pub fn tiers_at_level(&self, level: u32) -> Vec<u8> {
        self.gates
            .iter()
            .filter(|g| g.level <= level)
            .filter_map(|g| g.tiers.clone())
            .next_back()
            .unwrap_or_else(|| vec![1])
    }

    /// Max squad size at a level.
    pub fn squad_size_at_level(&self, level: u32) -> u8 {
        self.gates
            .iter()
            .filter(|g| g.level <= level)
            .filter_map(|g| g.squad_size)
            .next_back()
            .unwrap_or(3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documented_t2_arithmetic_holds() {
        // §3.2: a T2 success yields 60 before repair.
        let e = EconomyConfig::default();
        assert_eq!(e.points_for_run(2, MissionOutcome::Success, 0, 0), 60);
        assert_eq!(e.points_for_run(2, MissionOutcome::Partial, 0, 0), 30);
        assert_eq!(e.points_for_run(2, MissionOutcome::Failure, 0, 0), 10);
    }

    #[test]
    fn failure_never_yields_negative() {
        let e = EconomyConfig::default();
        // A large story penalty must not push the run negative.
        assert_eq!(e.points_for_run(1, MissionOutcome::Failure, 0, -100), 0);
    }

    #[test]
    fn dampening_applies_to_tier_yield_not_story_deltas() {
        let e = EconomyConfig::default();
        assert_eq!(e.points_for_run(2, MissionOutcome::Success, 0, 0), 60);
        assert_eq!(e.points_for_run(2, MissionOutcome::Success, 1, 0), 45);
        assert_eq!(e.points_for_run(2, MissionOutcome::Success, 2, 0), 30);
        // Beyond the table, the last multiplier holds.
        assert_eq!(e.points_for_run(2, MissionOutcome::Success, 9, 0), 30);
        // Story delta rides on top undampened.
        assert_eq!(e.points_for_run(2, MissionOutcome::Success, 1, 10), 55);
    }

    #[test]
    fn skipping_a_cooldown_costs_more_than_a_run_earns() {
        // §1 rule 2 — the invariant that keeps cooldown meaningful.
        let e = EconomyConfig::default();
        for tier in 1..=3u8 {
            let hours = e.cooldown.base_minutes(tier) / 60;
            let skip_cost = hours as i32 * e.cooldown.skip_per_hour as i32;
            let best_yield = e.yields.tier(tier).success;
            assert!(
                skip_cost > best_yield,
                "tier {tier}: skip {skip_cost} must exceed yield {best_yield}"
            );
        }
    }

    #[test]
    fn cooldown_modifiers_are_clamped() {
        let c = CooldownTable::default();
        let base = c.base_minutes(2); // 480
        assert_eq!(c.effective_minutes(2, 60), base + 60);
        // A story can't zero a cooldown.
        assert_eq!(c.effective_minutes(2, -10_000), base / 2);
        // Nor make it punitive.
        assert_eq!(c.effective_minutes(2, 10_000), base * 2);
    }

    #[test]
    fn level_gates_take_the_highest_applicable() {
        let e = EconomyConfig::default();
        assert_eq!(e.tiers_at_level(1), vec![1]);
        assert_eq!(e.tiers_at_level(3), vec![1, 2]);
        assert_eq!(e.tiers_at_level(7), vec![1, 2]);
        assert_eq!(e.tiers_at_level(8), vec![1, 2, 3]);
        assert_eq!(e.squad_size_at_level(1), 3);
        assert_eq!(e.squad_size_at_level(5), 4);
        assert_eq!(e.squad_size_at_level(12), 6);
    }

    #[test]
    fn failed_runs_earn_reduced_xp() {
        let xp = XpWeights::default();
        assert_eq!(xp.award(2, MissionOutcome::Success), 2.0);
        assert_eq!(xp.award(2, MissionOutcome::Failure), 1.0);
        assert_eq!(xp.award(2, MissionOutcome::Partial), 2.0);
    }
}
