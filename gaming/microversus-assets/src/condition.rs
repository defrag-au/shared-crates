//! Trait conditions - define requirements on NFT traits

use crate::TraitMatcher;
use serde::{Deserialize, Serialize};

/// A single condition on one trait
///
/// For example: "Pirate Rank must be Captain"
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraitCondition {
    /// The trait key (references [traits] table in config)
    #[serde(rename = "trait")]
    pub trait_key: String,

    /// How to match the trait value
    #[serde(flatten)]
    pub matcher: TraitMatcher,
}

impl TraitCondition {
    /// Create an exact match condition
    pub fn exact(trait_key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            trait_key: trait_key.into(),
            matcher: TraitMatcher::exact(value),
        }
    }

    /// Create an any match condition (wildcard)
    pub fn any(trait_key: impl Into<String>) -> Self {
        Self {
            trait_key: trait_key.into(),
            matcher: TraitMatcher::Any,
        }
    }

    /// Create an any-of match condition
    pub fn any_of(
        trait_key: impl Into<String>,
        values: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            trait_key: trait_key.into(),
            matcher: TraitMatcher::any_of(values),
        }
    }

    /// Check if this condition matches the given trait value
    pub fn matches(&self, value: &str) -> bool {
        self.matcher.matches(value)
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
    fn test_condition_matches() {
        let cond = TraitCondition::exact("rank", "Captain");
        assert!(cond.matches("Captain"));
        assert!(!cond.matches("Swab"));
    }

    #[test]
    fn test_any_condition() {
        let cond = TraitCondition::any("rank");
        assert!(cond.matches("Captain"));
        assert!(cond.matches("Swab"));
        assert!(cond.matches("anything"));
    }
}
