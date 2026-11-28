//! Test squads a story is validated against.
//!
//! Shipped *with* the pack so authors iterate in Inky against the same shapes
//! the validator uses (`docs/MISSION_INK_CONTRACT.md` §8). The interesting
//! fixtures are the awkward ones — a solo squad, a squad with no roles — since
//! those are where a story quietly becomes unwinnable.

use serde::{Deserialize, Serialize};

use super::attrition::Condition;
use crate::contract::{Squad, SquadMember};

/// One named squad shape.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Fixture {
    pub id: String,

    /// One entry per member; empty string means "matches no role".
    #[serde(default)]
    pub roles: Vec<String>,

    /// Primary-axis value per member, positionally aligned with `roles`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub axis: Vec<String>,

    /// Power per member; defaults to `default_power` when short.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub power: Vec<i32>,

    /// Condition applied to every member unless `conditions` overrides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worst_condition: Option<String>,

    /// Per-member conditions, positionally aligned with `roles`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<String>,

    #[serde(default = "default_power")]
    pub default_power: i32,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

fn default_power() -> i32 {
    300
}

impl Fixture {
    /// Build the squad this fixture describes.
    ///
    /// `worst_condition` is applied to the *first* member rather than all of
    /// them: a fixture called "wounded" should exercise a mixed squad, which
    /// is the realistic case, and applying it to everyone would also change
    /// `squad_size`-independent branches in ways the author didn't ask for.
    pub fn to_squad(&self) -> Squad {
        let members = self
            .roles
            .iter()
            .enumerate()
            .map(|(i, role)| {
                let mut member = SquadMember::new(format!("Fixture {}", i + 1));

                if !role.is_empty() {
                    member = member.with_role(role.clone());
                }
                if let Some(axis) = self.axis.get(i) {
                    if !axis.is_empty() {
                        member = member.with_axis(axis.clone());
                    }
                }
                member =
                    member.with_power(self.power.get(i).copied().unwrap_or(self.default_power));

                let condition = self
                    .conditions
                    .get(i)
                    .and_then(|c| Condition::parse(c))
                    .or_else(|| {
                        if i == 0 {
                            self.worst_condition.as_deref().and_then(Condition::parse)
                        } else {
                            None
                        }
                    })
                    .unwrap_or_default();

                member.with_condition(condition)
            })
            .collect();

        Squad::new(
            self.name.clone().unwrap_or_else(|| self.id.clone()),
            members,
        )
    }
}

/// `fixtures.toml`.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct FixtureConfig {
    #[serde(default, rename = "fixture")]
    pub fixtures: Vec<Fixture>,
}

impl FixtureConfig {
    pub fn get(&self, id: &str) -> Option<&Fixture> {
        self.fixtures.iter().find(|f| f.id == id)
    }

    pub fn ids(&self) -> Vec<&str> {
        self.fixtures.iter().map(|f| f.id.as_str()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_a_squad_with_roles_and_power() {
        let f = Fixture {
            id: "full".into(),
            roles: vec!["mechanic".into(), "scavenger".into(), "scavenger".into()],
            axis: vec![],
            power: vec![400, 300, 200],
            worst_condition: None,
            conditions: vec![],
            default_power: 300,
            name: None,
        };
        let squad = f.to_squad();
        assert_eq!(squad.size(), 3);
        assert_eq!(squad.power(), 900);
        assert!(squad.has_role("mechanic"));
        assert_eq!(squad.count_role("scavenger"), 2);
    }

    #[test]
    fn empty_role_means_no_role() {
        let f = Fixture {
            id: "no_roles".into(),
            roles: vec![String::new(), String::new()],
            axis: vec![],
            power: vec![],
            worst_condition: None,
            conditions: vec![],
            default_power: 300,
            name: None,
        };
        let squad = f.to_squad();
        assert_eq!(squad.size(), 2);
        assert!(!squad.has_role("mechanic"));
        assert_eq!(squad.power(), 600, "default_power fills the gap");
    }

    #[test]
    fn worst_condition_applies_to_one_member_not_all() {
        let f = Fixture {
            id: "wounded".into(),
            roles: vec!["mechanic".into(), "scavenger".into()],
            axis: vec![],
            power: vec![],
            worst_condition: Some("battered".into()),
            conditions: vec![],
            default_power: 300,
            name: None,
        };
        let squad = f.to_squad();
        assert_eq!(squad.worst_condition(), Condition::Battered);
        assert_eq!(
            squad.members[1].condition,
            Condition::Fresh,
            "a mixed squad is the realistic wounded case"
        );
    }

    #[test]
    fn per_member_conditions_win() {
        let f = Fixture {
            id: "mixed".into(),
            roles: vec!["a".into(), "b".into()],
            axis: vec![],
            power: vec![],
            worst_condition: Some("bloodied".into()),
            conditions: vec!["fresh".into(), "critical".into()],
            default_power: 300,
            name: None,
        };
        let squad = f.to_squad();
        assert_eq!(squad.members[0].condition, Condition::Fresh);
        assert_eq!(squad.members[1].condition, Condition::Critical);
    }

    #[test]
    fn axis_values_carry_through() {
        let f = Fixture {
            id: "clan".into(),
            roles: vec!["a".into(), "b".into()],
            axis: vec!["Ironclad".into(), "Ironclad".into()],
            power: vec![],
            worst_condition: None,
            conditions: vec![],
            default_power: 300,
            name: None,
        };
        assert!(f.to_squad().is_uniform());
    }

    #[test]
    fn parses_from_toml() {
        let config: FixtureConfig = toml::from_str(
            r#"
[[fixture]]
id = "solo"
roles = ["scavenger"]

[[fixture]]
id = "wounded"
roles = ["mechanic", "scavenger"]
worst_condition = "battered"
"#,
        )
        .unwrap();
        assert_eq!(config.ids(), vec!["solo", "wounded"]);
        assert_eq!(config.get("solo").unwrap().to_squad().size(), 1);
    }
}
