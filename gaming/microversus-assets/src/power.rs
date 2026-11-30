//! Power calculation for NFT assets based on trait values
//!
//! Power is derived from trait values using an ordered list where
//! earlier values (lower index) represent higher power.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Configuration for power calculation
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PowerConfig {
    /// Trait configurations for power calculation
    /// Key is the trait key (e.g., "rank"), value defines the power scaling
    pub traits: HashMap<String, TraitPowerConfig>,

    /// Base power for all assets (before trait bonuses)
    #[serde(default = "default_base_power")]
    pub base_power: u32,

    /// How much rarity contributes to power (0.0 - 1.0)
    /// 0.0 = rarity ignored, 1.0 = rarity is as important as traits
    #[serde(default = "default_rarity_weight")]
    pub rarity_weight: f32,

    /// Power range from rarity (added based on rarity_weight)
    #[serde(default = "default_rarity_power_range")]
    pub rarity_power_range: (u32, u32),
}

fn default_base_power() -> u32 {
    100
}

fn default_rarity_weight() -> f32 {
    0.2
}

fn default_rarity_power_range() -> (u32, u32) {
    (0, 100)
}

impl Default for PowerConfig {
    fn default() -> Self {
        Self {
            traits: HashMap::new(),
            base_power: default_base_power(),
            rarity_weight: default_rarity_weight(),
            rarity_power_range: default_rarity_power_range(),
        }
    }
}

/// Power scaling configuration for a single trait
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraitPowerConfig {
    /// The actual trait name as it appears in NFT metadata
    pub trait_name: String,

    /// Ordered list of values from highest power to lowest
    /// Position 0 = highest power, last position = lowest power
    pub values: Vec<String>,

    /// Power granted by the highest value
    #[serde(default = "default_max_trait_power")]
    pub max_power: u32,

    /// Power granted by the lowest value
    #[serde(default = "default_min_trait_power")]
    pub min_power: u32,
}

fn default_max_trait_power() -> u32 {
    100
}

fn default_min_trait_power() -> u32 {
    10
}

impl TraitPowerConfig {
    /// Calculate power for a given trait value
    /// Returns None if value is not in the values list
    pub fn power_for_value(&self, value: &str) -> Option<u32> {
        let position = self.values.iter().position(|v| v == value)?;

        if self.values.len() <= 1 {
            return Some(self.max_power);
        }

        // Linear interpolation from max_power (position 0) to min_power (last position)
        let range = self.max_power.saturating_sub(self.min_power);
        let step = range as f32 / (self.values.len() - 1) as f32;
        let power = self.max_power as f32 - (position as f32 * step);

        Some(power.round() as u32)
    }
}

/// Calculator for NFT power based on traits
pub struct PowerCalculator<'a> {
    config: &'a PowerConfig,
}

impl<'a> PowerCalculator<'a> {
    pub fn new(config: &'a PowerConfig) -> Self {
        Self { config }
    }

    /// Calculate total power for an NFT given its traits
    ///
    /// # Arguments
    /// * `traits` - Map of trait name -> trait values (as they appear in NFT metadata)
    /// * `rarity_rank` - Optional rarity rank (lower = rarer = more power)
    /// * `max_rarity_rank` - Maximum rarity rank in the collection (for normalization)
    pub fn calculate(
        &self,
        traits: &HashMap<String, Vec<String>>,
        rarity_rank: Option<u32>,
        max_rarity_rank: u32,
    ) -> u32 {
        let mut total_power = self.config.base_power;

        // Add power from each configured trait
        for trait_config in self.config.traits.values() {
            if let Some(values) = traits.get(&trait_config.trait_name) {
                // Use first matching value (traits can have multiple values)
                for value in values {
                    if let Some(power) = trait_config.power_for_value(value) {
                        total_power += power;
                        break;
                    }
                }
            }
        }

        // Add rarity bonus if configured and provided
        if self.config.rarity_weight > 0.0 {
            if let Some(rank) = rarity_rank {
                let rarity_power = self.calculate_rarity_power(rank, max_rarity_rank);
                total_power += (rarity_power as f32 * self.config.rarity_weight) as u32;
            }
        }

        total_power
    }

    /// Calculate power contribution from rarity rank
    /// Lower rank = rarer = higher power
    fn calculate_rarity_power(&self, rarity_rank: u32, max_rank: u32) -> u32 {
        if max_rank == 0 {
            return self.config.rarity_power_range.0;
        }

        // Normalize: rank 1 = 1.0, rank max = 0.0
        let normalized = 1.0 - ((rarity_rank.saturating_sub(1)) as f32 / max_rank as f32);
        let range = self.config.rarity_power_range.1 - self.config.rarity_power_range.0;

        self.config.rarity_power_range.0 + (normalized * range as f32) as u32
    }
}

/// Builder for creating PowerConfig from tier-style configuration
pub struct PowerConfigBuilder {
    config: PowerConfig,
}

impl PowerConfigBuilder {
    pub fn new() -> Self {
        Self {
            config: PowerConfig::default(),
        }
    }

    /// Set base power
    pub fn base_power(mut self, power: u32) -> Self {
        self.config.base_power = power;
        self
    }

    /// Set rarity weight (0.0 to 1.0)
    pub fn rarity_weight(mut self, weight: f32) -> Self {
        self.config.rarity_weight = weight.clamp(0.0, 1.0);
        self
    }

    /// Set rarity power range
    pub fn rarity_power_range(mut self, min: u32, max: u32) -> Self {
        self.config.rarity_power_range = (min, max);
        self
    }

    /// Add a trait with power scaling
    /// Values should be ordered from highest power to lowest
    pub fn add_trait(
        mut self,
        trait_key: impl Into<String>,
        trait_name: impl Into<String>,
        values: Vec<String>,
        max_power: u32,
        min_power: u32,
    ) -> Self {
        self.config.traits.insert(
            trait_key.into(),
            TraitPowerConfig {
                trait_name: trait_name.into(),
                values,
                max_power,
                min_power,
            },
        );
        self
    }

    /// Build the power config
    pub fn build(self) -> PowerConfig {
        self.config
    }
}

impl Default for PowerConfigBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_config() -> PowerConfig {
        PowerConfigBuilder::new()
            .base_power(100)
            .rarity_weight(0.2)
            .rarity_power_range(0, 100)
            .add_trait(
                "rank",
                "Rank",
                vec![
                    "Legendary".to_string(),
                    "Captain".to_string(),
                    "First Mate".to_string(),
                    "Navigator".to_string(),
                    "Swab".to_string(),
                ],
                100, // Legendary = 100
                20,  // Swab = 20
            )
            .build()
    }

    #[test]
    fn test_trait_power_for_value() {
        let config = TraitPowerConfig {
            trait_name: "Rank".to_string(),
            values: vec![
                "Legendary".to_string(),
                "Captain".to_string(),
                "First Mate".to_string(),
                "Swab".to_string(),
            ],
            max_power: 100,
            min_power: 10,
        };

        assert_eq!(config.power_for_value("Legendary"), Some(100));
        assert_eq!(config.power_for_value("Captain"), Some(70));
        assert_eq!(config.power_for_value("First Mate"), Some(40));
        assert_eq!(config.power_for_value("Swab"), Some(10));
        assert_eq!(config.power_for_value("Unknown"), None);
    }

    #[test]
    fn test_calculate_power() {
        let config = sample_config();
        let calc = PowerCalculator::new(&config);

        let mut traits = HashMap::new();
        traits.insert("Rank".to_string(), vec!["Captain".to_string()]);

        // Base 100 + Captain power (80) + no rarity
        let power = calc.calculate(&traits, None, 100);
        assert_eq!(power, 180); // 100 base + 80 trait

        // With rarity rank 1 (best) out of 100
        let power = calc.calculate(&traits, Some(1), 100);
        // 100 base + 80 trait + (100 rarity * 0.2 weight) = 200
        assert_eq!(power, 200);

        // With rarity rank 100 (worst) out of 100
        let power = calc.calculate(&traits, Some(100), 100);
        // 100 base + 80 trait + (0 rarity * 0.2 weight) = 180
        assert_eq!(power, 180);
    }

    #[test]
    fn test_legendary_vs_swab() {
        let config = sample_config();
        let calc = PowerCalculator::new(&config);

        let mut legendary_traits = HashMap::new();
        legendary_traits.insert("Rank".to_string(), vec!["Legendary".to_string()]);

        let mut swab_traits = HashMap::new();
        swab_traits.insert("Rank".to_string(), vec!["Swab".to_string()]);

        let legendary_power = calc.calculate(&legendary_traits, None, 100);
        let swab_power = calc.calculate(&swab_traits, None, 100);

        // Legendary should be significantly more powerful
        assert!(legendary_power > swab_power);
        assert_eq!(legendary_power, 200); // 100 base + 100 trait
        assert_eq!(swab_power, 120); // 100 base + 20 trait
    }
}
