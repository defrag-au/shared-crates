//! The squad as the contract sees it, and how it becomes injected variables.
//!
//! This is the *engine's* view — four slots, roles, conditions, power. It knows
//! nothing about assets, wallets or leases; the worker builds one of these from
//! an ownership bundle, and `narrative-tools` builds one from a fixture.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::lists::{self, ListValue};
use super::variables::{VarValue, MAX_SQUAD_SLOTS};
use crate::pack::Condition;

/// One member of a squad.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SquadMember {
    pub name: String,
    /// Role id from the pack, or `None` if the member matched no role.
    #[serde(default)]
    pub role: Option<String>,
    /// Primary-axis trait value; `None` for axis-less packs.
    #[serde(default)]
    pub axis: Option<String>,
    #[serde(default)]
    pub condition: Condition,
    #[serde(default)]
    pub power: i32,
    /// Every role this member matches. `role` is the primary label; this is
    /// what `has_*`/`count_*` are computed from, because one asset can satisfy
    /// several roles at once.
    #[serde(default)]
    pub roles: Vec<String>,
    /// Opaque owner handle — the host decides what it means (a Discord user id
    /// in the worker, a fixture label in `narrative-tools`). The engine only
    /// ever *counts distinct values*, for `squad_owner_count`; it never parses
    /// one. That is what keeps this module free of wallets and asset ids while
    /// still supporting posse missions, where one squad spans several owners.
    ///
    /// `None` on every member reads as a single-owner squad, which is the
    /// solo case and the default.
    #[serde(default)]
    pub owner: Option<String>,
}

impl SquadMember {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            role: None,
            axis: None,
            condition: Condition::default(),
            power: 0,
            roles: Vec::new(),
            owner: None,
        }
    }

    pub fn with_role(mut self, role: impl Into<String>) -> Self {
        let role = role.into();
        if !self.roles.contains(&role) {
            self.roles.push(role.clone());
        }
        self.role = Some(role);
        self
    }

    pub fn with_axis(mut self, axis: impl Into<String>) -> Self {
        self.axis = Some(axis.into());
        self
    }

    pub fn with_condition(mut self, condition: Condition) -> Self {
        self.condition = condition;
        self
    }

    pub fn with_power(mut self, power: i32) -> Self {
        self.power = power;
        self
    }

    pub fn with_owner(mut self, owner: impl Into<String>) -> Self {
        self.owner = Some(owner.into());
        self
    }
}

/// A squad committed to a run.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Squad {
    pub name: String,
    pub members: Vec<SquadMember>,
}

impl Squad {
    pub fn new(name: impl Into<String>, members: Vec<SquadMember>) -> Self {
        Self {
            name: name.into(),
            members,
        }
    }

    pub fn size(&self) -> usize {
        self.members.len()
    }

    pub fn power(&self) -> i32 {
        self.members.iter().map(|m| m.power).sum()
    }

    /// Worst condition present, or `Fresh` for an empty squad.
    pub fn worst_condition(&self) -> Condition {
        self.members
            .iter()
            .map(|m| m.condition)
            .max_by_key(|c| c.index())
            .unwrap_or_default()
    }

    /// Members holding a role, counted across *all* their matched roles.
    pub fn count_role(&self, role_id: &str) -> usize {
        self.members
            .iter()
            .filter(|m| m.roles.iter().any(|r| r == role_id))
            .count()
    }

    pub fn has_role(&self, role_id: &str) -> bool {
        self.count_role(role_id) > 0
    }

    /// Distinct primary-axis values present. Zero when the pack has no axis.
    pub fn axis_count(&self) -> usize {
        let mut seen: Vec<&str> = Vec::new();
        for m in &self.members {
            if let Some(a) = m.axis.as_deref() {
                if !seen.contains(&a) {
                    seen.push(a);
                }
            }
        }
        seen.len()
    }

    /// True when every member shares one axis value. False for axis-less packs
    /// and for an empty squad — "uniform" should never gate a branch open on
    /// nothing.
    pub fn is_uniform(&self) -> bool {
        !self.members.is_empty() && self.axis_count() == 1
    }

    /// Distinct owners across the squad — 1 for a solo run, >1 for a posse.
    ///
    /// Members with no owner handle count as one shared owner, so a fixture
    /// squad and a solo run both read 1 rather than 0. An empty squad is 1 for
    /// the same reason `worst_condition` is `Fresh`: a story branching on
    /// "is this a posse?" should get a definite no, not a degenerate zero.
    pub fn owner_count(&self) -> usize {
        if self.members.is_empty() {
            return 1;
        }
        let mut seen: Vec<Option<&str>> = Vec::new();
        for m in &self.members {
            let owner = m.owner.as_deref();
            if !seen.contains(&owner) {
                seen.push(owner);
            }
        }
        seen.len()
    }

    /// First present member matching a role, by slot order.
    pub fn first_with_role(&self, role_id: &str) -> Option<usize> {
        self.members
            .iter()
            .position(|m| m.roles.iter().any(|r| r == role_id))
    }

    /// Build the injected variable set for this squad.
    ///
    /// Returns a map so the caller can merge run context over it; ordering is
    /// stable (BTreeMap) so generated `VAR` blocks and test snapshots don't
    /// churn.
    ///
    /// # Conditions and roles are Ink `LIST`s, not strings
    ///
    /// Contract v2. Strings made typos silent — `{worst_condition ==
    /// "battred"}` compiles and simply never fires, which is how a whole
    /// branch of the reference mission shipped as dead code. List items are
    /// compile-checked and ordered, so `{worst_condition >= battered}` works
    /// and a misspelling fails the build. See [`super::lists`].
    ///
    /// Pack ladder names remain display chrome — the squad card and repair
    /// menu render them via [`crate::pack::Ladder::name_of`]. A story wanting
    /// the flavour word writes it in prose.
    pub fn to_variables(&self, role_ids: &[String]) -> BTreeMap<String, VarValue> {
        let mut vars = BTreeMap::new();
        let conditions = lists::condition_list();
        let roles = lists::role_list(role_ids);

        let condition_value = |c: crate::pack::Condition| {
            VarValue::List(ListValue::single(
                lists::CONDITION_LIST,
                c.as_str(),
                conditions.value_of(c.as_str()).unwrap_or(1),
            ))
        };

        vars.insert("squad_name".into(), VarValue::String(self.name.clone()));
        vars.insert("squad_size".into(), VarValue::Int(self.size() as i32));
        vars.insert("squad_power".into(), VarValue::Int(self.power()));
        vars.insert(
            "worst_condition".into(),
            condition_value(self.worst_condition()),
        );
        // Every role present anywhere in the squad, as one set. Replaces the
        // sixteen `has_<role>` booleans this used to generate: presence IS set
        // membership, and Ink says so natively.
        let squad_roles = match &roles {
            Some(decl) => {
                let mut items: Vec<(String, i32)> = Vec::new();
                for member in &self.members {
                    for role in &member.roles {
                        if items.iter().any(|(id, _)| id == role) {
                            continue;
                        }
                        if let Some(value) = decl.value_of(role) {
                            items.push((role.clone(), value));
                        }
                    }
                }
                // Declaration order, so the injected set matches the LIST.
                items.sort_by_key(|(_, value)| *value);
                ListValue {
                    origin: lists::ROLE_LIST.to_string(),
                    items,
                }
            }
            None => ListValue::empty(lists::ROLE_LIST),
        };
        vars.insert("squad_roles".into(), VarValue::List(squad_roles));

        vars.insert("squad_uniform".into(), VarValue::Bool(self.is_uniform()));
        // Reserved in the contract for posse missions. Injected now that a
        // squad can genuinely span owners — a story may branch on it, and a
        // variable that silently stayed 1 forever would be a trap.
        vars.insert(
            "squad_owner_count".into(),
            VarValue::Int(self.owner_count() as i32),
        );
        vars.insert(
            "squad_axis_count".into(),
            VarValue::Int(self.axis_count() as i32),
        );

        for n in 1..=MAX_SQUAD_SLOTS {
            let member = self.members.get((n - 1) as usize);
            let present = member.is_some();
            vars.insert(format!("member_{n}_present"), VarValue::Bool(present));
            vars.insert(
                format!("member_{n}_name"),
                VarValue::String(member.map(|m| m.name.clone()).unwrap_or_default()),
            );
            // Every role this member matches, not just the primary label —
            // one asset can satisfy several, and `{member_1_role has medic}`
            // should be true for all of them.
            let member_roles = match (&roles, member) {
                (Some(decl), Some(m)) => ListValue {
                    origin: lists::ROLE_LIST.to_string(),
                    items: m
                        .roles
                        .iter()
                        .filter_map(|r| decl.value_of(r).map(|v| (r.clone(), v)))
                        .collect(),
                },
                _ => ListValue::empty(lists::ROLE_LIST),
            };
            vars.insert(format!("member_{n}_role"), VarValue::List(member_roles));

            vars.insert(
                format!("member_{n}_condition"),
                match member {
                    Some(m) => condition_value(m.condition),
                    // An empty slot has no condition — an empty set rather
                    // than a fake `fresh`, so `>= battered` is false and
                    // `== fresh` is also false for a member who isn't there.
                    None => VarValue::List(ListValue::empty(lists::CONDITION_LIST)),
                },
            );
            vars.insert(
                format!("member_{n}_power"),
                VarValue::Int(member.map(|m| m.power).unwrap_or(0)),
            );
        }

        // Counts only — presence lives in `squad_roles`. A set can't express
        // multiplicity, so "two Marauders exchange a look" still needs this.
        for id in role_ids {
            vars.insert(
                format!("count_{id}"),
                VarValue::Int(self.count_role(id) as i32),
            );
        }

        vars
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::Ladder;

    fn squad() -> Squad {
        Squad::new(
            "Test Squad",
            vec![
                SquadMember::new("Rust-Eye Jane")
                    .with_role("mechanic")
                    .with_axis("Mechanic")
                    .with_power(400),
                SquadMember::new("Bolt")
                    .with_role("scavenger")
                    .with_axis("Scavenger")
                    .with_condition(Condition::Bloodied)
                    .with_power(300),
                SquadMember::new("Half-Track")
                    .with_role("scavenger")
                    .with_axis("Scavenger")
                    .with_power(200),
            ],
        )
    }

    #[test]
    fn aggregates() {
        let s = squad();
        assert_eq!(s.size(), 3);
        assert_eq!(s.power(), 900);
        assert_eq!(s.worst_condition(), Condition::Bloodied);
        assert_eq!(s.count_role("scavenger"), 2);
        assert!(s.has_role("mechanic"));
        assert!(!s.has_role("medic"));
        assert_eq!(s.axis_count(), 2);
        assert!(!s.is_uniform());
    }

    #[test]
    fn uniform_requires_members() {
        let empty = Squad::default();
        assert!(!empty.is_uniform(), "empty squad must not read as uniform");

        let one_axis = Squad::new(
            "Clan",
            vec![
                SquadMember::new("A").with_axis("Ironclad"),
                SquadMember::new("B").with_axis("Ironclad"),
            ],
        );
        assert!(one_axis.is_uniform());
    }

    #[test]
    fn axis_less_packs_report_zero() {
        let s = Squad::new(
            "Ug",
            vec![SquadMember::new("Ug"), SquadMember::new("Donut")],
        );
        assert_eq!(s.axis_count(), 0);
        assert!(!s.is_uniform());
    }

    #[test]
    fn a_member_can_satisfy_several_roles() {
        let mut m = SquadMember::new("Jack of all");
        m.roles = vec!["mechanic".into(), "medic".into()];
        let s = Squad::new("S", vec![m]);
        assert!(s.has_role("mechanic"));
        assert!(s.has_role("medic"));
    }

    #[test]
    fn variables_cover_all_slots_and_roles() {
        let roles = vec!["mechanic".to_string(), "scavenger".to_string()];
        let vars = squad().to_variables(&roles);

        assert_eq!(vars["squad_size"], VarValue::Int(3));
        assert_eq!(vars["squad_power"], VarValue::Int(900));
        assert_eq!(vars["count_scavenger"], VarValue::Int(2));
        // Presence is a set, not a boolean per role.
        assert!(!vars.contains_key("has_mechanic"));
        match &vars["squad_roles"] {
            VarValue::List(v) => assert_eq!(
                v.items,
                vec![("mechanic".into(), 1), ("scavenger".into(), 2)],
                "one entry per distinct role, in LIST declaration order"
            ),
            other => panic!("expected a list, got {other:?}"),
        }
        assert_eq!(
            vars["member_1_name"],
            VarValue::String("Rust-Eye Jane".into())
        );
        // Unfilled slots are present-but-empty, never missing. Addressed via
        // the constant so a change to the slot count can't leave this test
        // asserting about a slot that no longer exists.
        let last = MAX_SQUAD_SLOTS;
        assert_eq!(
            vars[&format!("member_{last}_present")],
            VarValue::Bool(false)
        );
        assert_eq!(
            vars[&format!("member_{last}_name")],
            VarValue::String(String::new())
        );
    }

    #[test]
    fn conditions_inject_ordered_list_items_not_strings() {
        // Regression for the v1 bug: conditions were strings, so a typo or a
        // pack rename produced a branch that compiled, validated clean, and
        // never fired. As LIST items they're compile-checked and ordered.
        let vars = squad().to_variables(&[]);
        assert_eq!(
            vars["worst_condition"],
            VarValue::List(ListValue::single(lists::CONDITION_LIST, "bloodied", 2))
        );
        assert_eq!(
            vars["member_2_condition"],
            VarValue::List(ListValue::single(lists::CONDITION_LIST, "bloodied", 2))
        );

        // The pack ladder still exists — for rendering, not comparison.
        let ladder = Ladder {
            fresh: "Nominal".into(),
            bloodied: "Scuffed".into(),
            battered: "Damaged".into(),
            critical: "Failing".into(),
            incapacitated: "Offline".into(),
        };
        assert_eq!(ladder.name_of(Condition::Bloodied), "Scuffed");
    }

    #[test]
    fn member_roles_inject_every_matched_role() {
        let mut jack = SquadMember::new("Jack of all");
        jack.roles = vec!["mechanic".into(), "medic".into()];
        let squad = Squad::new("S", vec![jack]);

        let roles = vec!["mechanic".to_string(), "medic".to_string()];
        let vars = squad.to_variables(&roles);

        // `{member_1_role has medic}` must be true even though `mechanic` is
        // the primary label.
        match &vars["member_1_role"] {
            VarValue::List(v) => {
                assert_eq!(v.items, vec![("mechanic".into(), 1), ("medic".into(), 2)]);
            }
            other => panic!("expected a list, got {other:?}"),
        }
    }

    #[test]
    fn owner_count_distinguishes_solo_from_posse() {
        // Solo: every member stamped with the same handle.
        let solo = Squad::new(
            "solo",
            vec![
                SquadMember::new("A").with_owner("user_1"),
                SquadMember::new("B").with_owner("user_1"),
            ],
        );
        assert_eq!(solo.owner_count(), 1);

        // Posse: two owners contributing to one squad.
        let posse = Squad::new(
            "posse",
            vec![
                SquadMember::new("A").with_owner("user_1"),
                SquadMember::new("B").with_owner("user_2"),
                SquadMember::new("C").with_owner("user_1"),
            ],
        );
        assert_eq!(posse.owner_count(), 2);

        // Fixtures carry no owner at all — still one squad, not zero owners.
        let fixture = Squad::new(
            "fixture",
            vec![SquadMember::new("A"), SquadMember::new("B")],
        );
        assert_eq!(fixture.owner_count(), 1);

        // An empty squad answers "is this a posse?" with a definite no.
        assert_eq!(Squad::default().owner_count(), 1);
    }

    #[test]
    fn owner_count_is_injected_for_stories_to_branch_on() {
        let posse = Squad::new(
            "posse",
            vec![
                SquadMember::new("A").with_owner("user_1"),
                SquadMember::new("B").with_owner("user_2"),
            ],
        );
        assert_eq!(
            posse.to_variables(&[])["squad_owner_count"],
            VarValue::Int(2)
        );
        // The solo default must stay 1, matching the contract's declared
        // default — a story reading 0 here would branch wrongly on every
        // single-player run.
        assert_eq!(
            squad().to_variables(&[])["squad_owner_count"],
            VarValue::Int(1)
        );
    }

    #[test]
    fn empty_slots_get_empty_sets_not_fake_values() {
        // A missing member must not read as `fresh` — `>= battered` false and
        // `== fresh` false are both correct for someone who isn't there.
        let vars = squad().to_variables(&[]);
        assert_eq!(
            vars["member_4_condition"],
            VarValue::List(ListValue::empty(lists::CONDITION_LIST))
        );
        assert_eq!(
            vars["member_4_role"],
            VarValue::List(ListValue::empty(lists::ROLE_LIST))
        );
    }
}
