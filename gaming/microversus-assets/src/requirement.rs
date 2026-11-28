//! Requirement types - define what NFTs are needed to satisfy a condition

use crate::{TraitCondition, TraitMatcher};
use serde::{Deserialize, Serialize};

/// A requirement: a quantity of NFTs that must match all conditions
///
/// For compound requirements (NFT must have multiple traits), include
/// multiple conditions. All conditions are ANDed together.
///
/// Example: "2 NFTs where Rank=Captain AND Faction=Blackbeard"
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Requirement {
    /// All conditions that must be true for an NFT to count
    pub conditions: Vec<TraitCondition>,

    /// How many NFTs must match
    pub qty: u32,
}

impl Requirement {
    /// Create a simple single-trait requirement
    pub fn single(trait_key: impl Into<String>, matcher: TraitMatcher, qty: u32) -> Self {
        Self {
            conditions: vec![TraitCondition {
                trait_key: trait_key.into(),
                matcher,
            }],
            qty,
        }
    }

    /// Create a requirement for an exact trait value
    pub fn exact(trait_key: impl Into<String>, value: impl Into<String>, qty: u32) -> Self {
        Self::single(trait_key, TraitMatcher::exact(value), qty)
    }

    /// Create a wildcard requirement (any value of this trait)
    pub fn any(trait_key: impl Into<String>, qty: u32) -> Self {
        Self::single(trait_key, TraitMatcher::Any, qty)
    }

    /// Create a compound requirement with multiple conditions
    pub fn compound(conditions: Vec<TraitCondition>, qty: u32) -> Self {
        Self { conditions, qty }
    }

    /// Get a human-readable description of this requirement
    pub fn description(&self) -> String {
        if self.conditions.is_empty() {
            return format!("{}x any NFT", self.qty);
        }

        let cond_desc: Vec<String> = self
            .conditions
            .iter()
            .map(|c| format!("{}={}", c.trait_key, c.matcher.description()))
            .collect();

        if self.conditions.len() == 1 {
            format!("{}x {}", self.qty, cond_desc[0])
        } else {
            format!("{}x ({})", self.qty, cond_desc.join(" AND "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_trait_condition_serde() {
        let json = r#"{"trait":"rank","match_type":"exact","value":"Captain"}"#;
        let cond: TraitCondition = serde_json::from_str(json).unwrap();
        assert_eq!(cond.trait_key, "rank");
        assert_eq!(cond.matcher, TraitMatcher::exact("Captain"));
    }

    #[test]
    fn test_requirement_serde() {
        let json = r#"{
            "conditions": [
                {"trait":"rank","match_type":"exact","value":"Captain"}
            ],
            "qty": 2
        }"#;
        let req: Requirement = serde_json::from_str(json).unwrap();
        assert_eq!(req.conditions.len(), 1);
        assert_eq!(req.qty, 2);
    }

    #[test]
    fn test_compound_requirement_serde() {
        let json = r#"{
            "conditions": [
                {"trait":"rank","match_type":"exact","value":"Captain"},
                {"trait":"faction","match_type":"exact","value":"Blackbeard"}
            ],
            "qty": 2
        }"#;
        let req: Requirement = serde_json::from_str(json).unwrap();
        assert_eq!(req.conditions.len(), 2);
        assert_eq!(req.conditions[0].trait_key, "rank");
        assert_eq!(req.conditions[1].trait_key, "faction");
    }

    #[test]
    fn test_description_single() {
        let req = Requirement::exact("rank", "Captain", 3);
        assert_eq!(req.description(), "3x rank=Captain");
    }

    #[test]
    fn test_description_compound() {
        let req = Requirement::compound(
            vec![
                TraitCondition::exact("rank", "Captain"),
                TraitCondition::exact("faction", "Blackbeard"),
            ],
            2,
        );
        assert_eq!(
            req.description(),
            "2x (rank=Captain AND faction=Blackbeard)"
        );
    }
}
