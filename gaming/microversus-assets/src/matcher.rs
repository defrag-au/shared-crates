//! Trait matching logic - determines how to match NFT trait values

use serde::{Deserialize, Serialize};

/// Defines how to match a trait value
///
/// This is the core matching logic that supports three modes:
/// - `Any`: Matches any value (wildcard)
/// - `Exact`: Matches exactly one specific value
/// - `AnyOf`: Matches any value from a set
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "match_type", rename_all = "snake_case")]
pub enum TraitMatcher {
    /// Matches any value of this trait
    Any,

    /// Matches exactly one specific value
    Exact { value: String },

    /// Matches any value from a set of allowed values
    AnyOf { values: Vec<String> },
}

impl TraitMatcher {
    /// Create an exact matcher
    pub fn exact(value: impl Into<String>) -> Self {
        Self::Exact {
            value: value.into(),
        }
    }

    /// Create an any-of matcher
    pub fn any_of(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::AnyOf {
            values: values.into_iter().map(|v| v.into()).collect(),
        }
    }

    /// Check if a given value matches this matcher
    pub fn matches(&self, value: &str) -> bool {
        match self {
            TraitMatcher::Any => true,
            TraitMatcher::Exact { value: v } => value == v,
            TraitMatcher::AnyOf { values } => values.iter().any(|v| v == value),
        }
    }

    /// Get a human-readable description of what this matcher accepts
    pub fn description(&self) -> String {
        match self {
            TraitMatcher::Any => "any".to_string(),
            TraitMatcher::Exact { value } => value.clone(),
            TraitMatcher::AnyOf { values } => {
                if values.len() <= 3 {
                    values.join(" or ")
                } else {
                    format!("{} or {} others", values[0], values.len() - 1)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_any_matcher() {
        let matcher = TraitMatcher::Any;
        assert!(matcher.matches("anything"));
        assert!(matcher.matches(""));
        assert!(matcher.matches("Captain"));
    }

    #[test]
    fn test_exact_matcher() {
        let matcher = TraitMatcher::exact("Captain");
        assert!(matcher.matches("Captain"));
        assert!(!matcher.matches("captain")); // Case sensitive
        assert!(!matcher.matches("First Mate"));
    }

    #[test]
    fn test_any_of_matcher() {
        let matcher = TraitMatcher::any_of(["Captain", "First Mate", "Navigator"]);
        assert!(matcher.matches("Captain"));
        assert!(matcher.matches("First Mate"));
        assert!(matcher.matches("Navigator"));
        assert!(!matcher.matches("Swab"));
    }

    #[test]
    fn test_serde_any() {
        let json = r#"{"match_type":"any"}"#;
        let matcher: TraitMatcher = serde_json::from_str(json).unwrap();
        assert_eq!(matcher, TraitMatcher::Any);
    }

    #[test]
    fn test_serde_exact() {
        let json = r#"{"match_type":"exact","value":"Captain"}"#;
        let matcher: TraitMatcher = serde_json::from_str(json).unwrap();
        assert_eq!(matcher, TraitMatcher::exact("Captain"));
    }

    #[test]
    fn test_serde_any_of() {
        let json = r#"{"match_type":"any_of","values":["A","B","C"]}"#;
        let matcher: TraitMatcher = serde_json::from_str(json).unwrap();
        assert_eq!(matcher, TraitMatcher::any_of(["A", "B", "C"]));
    }
}
