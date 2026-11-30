//! Role definitions: trait predicates over an asset's decoded traits.
//!
//! Lifted from `tools/asset-tools/src/roles.rs` so the missions worker and the
//! validator evaluate roles with the same code as the bake does
//! (`docs/MISSION_CONTENT_PACK.md` D3). `asset-tools` now re-uses this module
//! rather than carrying its own copy.
//!
//! Roles are the mission requirement atom. A pack may derive one role per value
//! of its primary axis (`role`, `Faction`, …) and/or hand-write composite
//! predicates; packs with no axis at all (Ug vs Donut) use composites only.

use std::collections::HashMap;

use microversus_assets::TraitCondition;
use serde::{Deserialize, Serialize};

/// A role's trait predicate.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RoleDefinition {
    /// Unique id. Snake_case — it becomes `has_<id>` / `count_<id>` in Ink.
    pub id: String,

    /// Display name.
    pub name: String,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Badge colour for UI display (hex, e.g. `#c45c5c`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,

    /// Trait conditions that must ALL match.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub required: HashMap<String, TraitValue>,

    /// Trait conditions where at least ONE must match, if non-empty.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub any_of: HashMap<String, TraitValue>,
}

impl RoleDefinition {
    /// Does an asset's traits satisfy this role?
    pub fn matches(&self, traits: &HashMap<String, Vec<String>>) -> bool {
        let required_ok = self.required.iter().all(|(trait_name, allowed)| {
            traits.get(trait_name).is_some_and(|values| {
                let condition = allowed.to_condition(trait_name);
                values.iter().any(|v| condition.matches(v))
            })
        });

        if !required_ok {
            return false;
        }

        if self.any_of.is_empty() {
            return true;
        }

        self.any_of.iter().any(|(trait_name, allowed)| {
            traits.get(trait_name).is_some_and(|values| {
                let condition = allowed.to_condition(trait_name);
                values.iter().any(|v| condition.matches(v))
            })
        })
    }
}

/// A trait value in config — one string or several (OR within that trait).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum TraitValue {
    Single(String),
    Multiple(Vec<String>),
}

impl TraitValue {
    pub fn to_condition(&self, trait_name: &str) -> TraitCondition {
        match self {
            TraitValue::Single(v) => TraitCondition::exact(trait_name, v),
            TraitValue::Multiple(vs) => TraitCondition::any_of(trait_name, vs.iter().cloned()),
        }
    }
}

/// A matched role with its display properties.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoleMatch {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

/// How a pack derives roles from its primary axis, if it has one.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct RoleDerivation {
    /// Generate one role per distinct value of the pack's `primary_axis`.
    #[serde(default)]
    pub from_axis: bool,

    /// The axis values, verbatim from the collection's trait schema
    /// (`GET /api/trait-schema/:policy_id` on collection-ownership).
    ///
    /// Declared in the pack rather than fetched at runtime for three reasons:
    /// a pack is a content artifact and should be self-describing, the
    /// validator can check stories against it offline, and a mission must not
    /// fail because a trait service was slow. Refresh with
    /// `narrative-tools mission sync-traits`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,

    /// Axis values to skip (e.g. a placeholder faction).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
}

/// The `roles.toml` file.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct RolesConfig {
    #[serde(default)]
    pub derive: RoleDerivation,

    #[serde(default, rename = "role")]
    pub roles: Vec<RoleDefinition>,
}

impl RolesConfig {
    /// Roles an asset qualifies for.
    pub fn matching_roles(&self, traits: &HashMap<String, Vec<String>>) -> Vec<RoleMatch> {
        self.roles
            .iter()
            .filter(|role| role.matches(traits))
            .map(|role| RoleMatch {
                id: role.id.clone(),
                color: role.color.clone(),
            })
            .collect()
    }

    /// All role ids, in declaration order — the probe list for Ink variables.
    pub fn role_ids(&self) -> Vec<String> {
        self.roles.iter().map(|r| r.id.clone()).collect()
    }

    /// Expand `[derive] from_axis` against the axis values seen in a
    /// collection, appending any not already hand-declared.
    ///
    /// Called once at pack load with the axis values from the bake/trait
    /// schema. Hand-written composites win on id collision — an author who
    /// writes `[[role]] id = "mechanic"` means that predicate, not the
    /// derived one.
    pub fn expand_from_axis(&mut self, axis_key: &str, axis_values: &[String]) {
        if !self.derive.from_axis {
            return;
        }

        for value in axis_values {
            if self.derive.exclude.iter().any(|e| e == value) {
                continue;
            }
            let id = slugify(value);
            if id.is_empty() || self.roles.iter().any(|r| r.id == id) {
                continue;
            }
            self.roles.push(RoleDefinition {
                id,
                name: value.clone(),
                description: Some(format!("Derived from {axis_key} = {value}")),
                color: None,
                required: HashMap::from([(
                    axis_key.to_string(),
                    TraitValue::Single(value.clone()),
                )]),
                any_of: HashMap::new(),
            });
        }
    }
}

/// `"Iron Clad"` → `"iron_clad"`. Ink variable names are snake_case, and
/// `has_Iron Clad` is not a legal identifier.
pub fn slugify(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut last_underscore = false;
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            out.extend(ch.to_lowercase());
            last_underscore = false;
        } else if !last_underscore && !out.is_empty() {
            out.push('_');
            last_underscore = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn traits(pairs: &[(&str, &str)]) -> HashMap<String, Vec<String>> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), vec![v.to_string()]))
            .collect()
    }

    // ── Parity with the tests this module carried in asset-tools ─────────

    #[test]
    fn required_only() {
        let role = RoleDefinition {
            id: "cook".into(),
            name: "Cook".into(),
            description: None,
            color: None,
            required: HashMap::from([("Rank".into(), TraitValue::Single("Cook".into()))]),
            any_of: HashMap::new(),
        };
        assert!(role.matches(&traits(&[("Rank", "Cook")])));
        assert!(!role.matches(&traits(&[("Rank", "Swab")])));
    }

    #[test]
    fn required_plus_any_of() {
        let role = RoleDefinition {
            id: "doctor".into(),
            name: "Doctor".into(),
            description: None,
            color: None,
            required: HashMap::from([("Rank".into(), TraitValue::Single("Cook".into()))]),
            any_of: HashMap::from([
                (
                    "Eyes".into(),
                    TraitValue::Multiple(vec!["Sewn".into(), "Coin".into()]),
                ),
                ("Mouth".into(), TraitValue::Single("Sewn".into())),
            ]),
        };

        assert!(role.matches(&traits(&[("Rank", "Cook"), ("Eyes", "Sewn")])));
        assert!(!role.matches(&traits(&[("Rank", "Cook"), ("Eyes", "Blue")])));
        // Fails `required` even though any_of matches.
        assert!(!role.matches(&traits(&[("Rank", "Swab"), ("Eyes", "Sewn")])));
    }

    #[test]
    fn missing_trait_fails_required() {
        let role = RoleDefinition {
            id: "x".into(),
            name: "X".into(),
            description: None,
            color: None,
            required: HashMap::from([("Rank".into(), TraitValue::Single("Cook".into()))]),
            any_of: HashMap::new(),
        };
        assert!(!role.matches(&traits(&[("Eyes", "Sewn")])));
    }

    // ── Axis derivation ─────────────────────────────────────────────────

    #[test]
    fn derives_one_role_per_axis_value() {
        let mut config = RolesConfig {
            derive: RoleDerivation {
                from_axis: true,
                values: vec![],
                exclude: vec!["????".into()],
            },
            roles: vec![],
        };
        config.expand_from_axis(
            "Faction",
            &["Iron Clad".into(), "Rustborn".into(), "????".into()],
        );

        let ids = config.role_ids();
        assert_eq!(ids, vec!["iron_clad", "rustborn"]);
        assert!(config.roles[0].matches(&traits(&[("Faction", "Iron Clad")])));
    }

    #[test]
    fn derivation_is_off_by_default() {
        let mut config = RolesConfig::default();
        config.expand_from_axis("role", &["Mechanic".into()]);
        assert!(config.roles.is_empty(), "axis-less packs derive nothing");
    }

    #[test]
    fn hand_written_roles_win_on_collision() {
        let mut config = RolesConfig {
            derive: RoleDerivation {
                from_axis: true,
                values: vec![],
                exclude: vec![],
            },
            roles: vec![RoleDefinition {
                id: "mechanic".into(),
                name: "Field Mechanic".into(),
                description: None,
                color: None,
                required: HashMap::from([("role".into(), TraitValue::Single("Mechanic".into()))]),
                any_of: HashMap::from([("kit".into(), TraitValue::Single("Toolbelt".into()))]),
            }],
        };
        config.expand_from_axis("role", &["Mechanic".into()]);

        assert_eq!(config.roles.len(), 1);
        assert_eq!(config.roles[0].name, "Field Mechanic");
        // The composite predicate survived — a plain Mechanic no longer matches.
        assert!(!config.roles[0].matches(&traits(&[("role", "Mechanic")])));
    }

    #[test]
    fn slugify_produces_legal_ink_identifiers() {
        assert_eq!(slugify("Iron Clad"), "iron_clad");
        assert_eq!(slugify("Ug-vs-Donut"), "ug_vs_donut");
        assert_eq!(slugify("  Spaced  Out  "), "spaced_out");
        assert_eq!(slugify("????"), "");
    }

    #[test]
    fn multi_value_traits_match_any_value() {
        let role = RoleDefinition {
            id: "scav".into(),
            name: "Scavenger".into(),
            description: None,
            color: None,
            required: HashMap::from([("role".into(), TraitValue::Single("Scavenger".into()))]),
            any_of: HashMap::new(),
        };
        let mut t = HashMap::new();
        t.insert(
            "role".to_string(),
            vec!["Mechanic".to_string(), "Scavenger".to_string()],
        );
        assert!(role.matches(&t));
    }
}
