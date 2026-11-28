//! The injected variable vocabulary (`docs/MISSION_INK_CONTRACT.md` §3).
//!
//! Mirrors the shape `bot-narrative`'s `STORY_VARIABLES` uses for widget
//! narratives: a static registry plus per-story probing, so a story only pays
//! for what it declares. Missions add two things that registry doesn't need —
//! four fixed member slots, and role variables generated from the content pack.

use serde::{Deserialize, Serialize};

use super::lists::{ListValue, CONDITION_LIST, ROLE_LIST};

/// Fixed member slots exposed to Ink. Ink has no list-of-records, so a squad
/// is flattened into `member_1..member_4`. A pack's `max_squad_size` must be
/// ≤ this.
///
/// **Four is a design ceiling, not a technical one.** Every mission — solo and
/// collaborative — takes at most four assets, which keeps the summary card a
/// fixed canvas (the squad strip can be anchored rather than sized to fit) and
/// keeps a story's branching legible: an author writing for six slots is
/// writing conditions nobody can hold in their head.
///
/// Raising it is a contract change, not a config tweak: the generated Ink
/// preamble declares one VAR block per slot and the validator asserts it
/// matches this constant, so every published story must be recompiled in
/// lockstep.
pub const MAX_SQUAD_SLOTS: u8 = 4;

/// Type of an injected variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VarType {
    String,
    Int,
    Bool,
    /// An Ink `LIST` value — see [`super::lists`] for why comparable domains
    /// use these rather than strings.
    List,
}

/// A value to inject into a story.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum VarValue {
    String(String),
    Int(i32),
    Bool(bool),
    List(ListValue),
}

impl VarValue {
    pub fn var_type(&self) -> VarType {
        match self {
            Self::String(_) => VarType::String,
            Self::Int(_) => VarType::Int,
            Self::Bool(_) => VarType::Bool,
            Self::List(_) => VarType::List,
        }
    }

    /// Render as an Ink literal, for generated `VAR` blocks.
    pub fn to_ink_literal(&self) -> String {
        match self {
            Self::String(s) => format!("\"{s}\""),
            Self::Int(i) => i.to_string(),
            Self::Bool(b) => b.to_string(),
            // `()` is Ink's empty-list literal; a set with items is `(a, b)`.
            Self::List(v) => {
                if v.is_empty() {
                    "()".to_string()
                } else {
                    format!(
                        "({})",
                        v.items
                            .iter()
                            .map(|(n, _)| n.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
            }
        }
    }

    /// Convert to a bladeink value for injection.
    ///
    /// Lives here rather than in the walk module so the worker and the CLI
    /// share one conversion — a list built differently on either side would
    /// reintroduce exactly the drift this crate exists to prevent.
    #[cfg(feature = "walk")]
    pub fn to_ink_value(&self) -> bladeink::value_type::ValueType {
        use bladeink::{ink_list::InkList, ink_list_item::InkListItem, value_type::ValueType};

        match self {
            Self::String(s) => ValueType::new(s.as_str()),
            Self::Int(i) => ValueType::new(*i),
            Self::Bool(b) => ValueType::new(*b),
            Self::List(v) => {
                let mut list = InkList::new();
                for (name, value) in &v.items {
                    let item = InkListItem::from_full_name(&format!("{}.{name}", v.origin));
                    // `union` is the only public way to accumulate items;
                    // folding single-element lists is equivalent to inserting.
                    list = list.union(&InkList::from_single_element((item, *value)));
                }
                ValueType::List(list)
            }
        }
    }
}

/// Where a variable's value comes from — drives lazy fetching in the worker,
/// exactly as `VariableSource` does for widget narratives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VarSource {
    /// Run/session context the engine already holds.
    Run,
    /// Derived from the squad's assets (needs an ownership fetch).
    Squad,
    /// Reserved for a future feature; injected as its default for now.
    Reserved,
}

/// A contract variable definition.
#[derive(Debug, Clone, PartialEq)]
pub struct MissionVariableDef {
    pub name: String,
    pub var_type: VarType,
    pub source: VarSource,
    pub description: &'static str,
    pub default: VarValue,
}

impl MissionVariableDef {
    fn new(
        name: impl Into<String>,
        var_type: VarType,
        source: VarSource,
        description: &'static str,
        default: VarValue,
    ) -> Self {
        Self {
            name: name.into(),
            var_type,
            source,
            description,
            default,
        }
    }
}

/// Every variable the contract defines, excluding pack-generated role vars.
///
/// Built rather than `const` because the member slots are generated; keeping
/// them in a loop is what stops slot 4 quietly differing from slot 1.
pub fn mission_variables() -> Vec<MissionVariableDef> {
    use VarSource::*;
    use VarType::{Bool, Int};

    let mut vars = vec![
        // ── §3.1 run context ────────────────────────────────────────────
        MissionVariableDef::new(
            "contract_version",
            Int,
            Run,
            "Ink contract version; must equal CONTRACT_VERSION",
            VarValue::Int(crate::CONTRACT_VERSION),
        ),
        MissionVariableDef::new(
            "run_seed",
            Int,
            Run,
            "Seed for SEED_RANDOM; derived from (run_id, mission_id)",
            VarValue::Int(0),
        ),
        MissionVariableDef::new(
            "collection",
            VarType::String,
            Run,
            "Content pack id",
            VarValue::String("unknown".into()),
        ),
        MissionVariableDef::new(
            "mission_id",
            VarType::String,
            Run,
            "This mission's id in the pack",
            VarValue::String("unknown".into()),
        ),
        MissionVariableDef::new(
            "operator_name",
            VarType::String,
            Run,
            "Player display name",
            VarValue::String("Operator".into()),
        ),
        MissionVariableDef::new(
            "operator_level",
            Int,
            Run,
            "Progression level",
            VarValue::Int(1),
        ),
        MissionVariableDef::new(
            "missions_completed",
            Int,
            Run,
            "Lifetime completed missions for this collection",
            VarValue::Int(0),
        ),
        MissionVariableDef::new(
            "mission_runs",
            Int,
            Run,
            "Times this player has run this mission",
            VarValue::Int(0),
        ),
        // ── §3.2 squad aggregates ───────────────────────────────────────
        MissionVariableDef::new(
            "squad_name",
            VarType::String,
            Squad,
            "Squad display name",
            VarValue::String("Squad".into()),
        ),
        MissionVariableDef::new(
            "squad_size",
            Int,
            Squad,
            "Present members",
            VarValue::Int(1),
        ),
        MissionVariableDef::new(
            "squad_power",
            Int,
            Squad,
            "Sum of member power",
            VarValue::Int(0),
        ),
        MissionVariableDef::new(
            "worst_condition",
            VarType::List,
            Squad,
            "Lowest condition on the ladder among members; compare with >= <",
            VarValue::List(ListValue::single(CONDITION_LIST, "fresh", 1)),
        ),
        MissionVariableDef::new(
            "squad_roles",
            VarType::List,
            Squad,
            "Every role present in the squad; test with `has` / `?`",
            VarValue::List(ListValue::empty(ROLE_LIST)),
        ),
        MissionVariableDef::new(
            "squad_uniform",
            Bool,
            Squad,
            "All members share one primary-axis value (false for axis-less packs)",
            VarValue::Bool(false),
        ),
        MissionVariableDef::new(
            "squad_axis_count",
            Int,
            Squad,
            "Distinct primary-axis values present (0 for axis-less packs)",
            VarValue::Int(0),
        ),
        // ── §3.5 reserved ───────────────────────────────────────────────
        MissionVariableDef::new(
            "squad_owner_count",
            Int,
            Reserved,
            "Distinct owners of squad assets; >1 for posse missions (v2)",
            VarValue::Int(1),
        ),
        MissionVariableDef::new(
            "goal_active",
            Bool,
            Reserved,
            "This run counts toward a collective goal (v1.5)",
            VarValue::Bool(false),
        ),
        MissionVariableDef::new(
            "goal_progress",
            Int,
            Reserved,
            "Collective goal progress percentage (v1.5)",
            VarValue::Int(0),
        ),
    ];

    // ── §3.3 member slots ───────────────────────────────────────────────
    for n in 1..=MAX_SQUAD_SLOTS {
        vars.push(MissionVariableDef::new(
            format!("member_{n}_present"),
            Bool,
            Squad,
            "Slot is filled",
            VarValue::Bool(false),
        ));
        vars.push(MissionVariableDef::new(
            format!("member_{n}_name"),
            VarType::String,
            Squad,
            "Member display name",
            VarValue::String(String::new()),
        ));
        vars.push(MissionVariableDef::new(
            format!("member_{n}_role"),
            VarType::List,
            Squad,
            "Roles this member matches; test with `has`",
            VarValue::List(ListValue::empty(ROLE_LIST)),
        ));
        vars.push(MissionVariableDef::new(
            format!("member_{n}_condition"),
            VarType::List,
            Squad,
            "Condition ladder position; compare with >= <",
            VarValue::List(ListValue::empty(CONDITION_LIST)),
        ));
        vars.push(MissionVariableDef::new(
            format!("member_{n}_power"),
            Int,
            Squad,
            "Member power",
            VarValue::Int(0),
        ));
    }

    vars
}

/// Per-role variables generated for a pack: `count_<role>` only.
///
/// Presence is **not** generated per role. Sixteen `has_anarchist` /
/// `has_enforcer` / … booleans were both an eyesore and the wrong shape: role
/// presence is set membership, which Ink expresses natively on the `Role` list.
/// One `squad_roles` variable replaces all of them:
///
/// ```ink
/// {squad_roles has enforcer: … }              // one role
/// {squad_roles ? (enforcer, hacker): … }       // both roles
/// ```
///
/// Counts stay generated because a *set* cannot express multiplicity — "two
/// Marauders exchange a look" needs `count_marauder`, and there is no list
/// operator for it.
///
/// A string-argument helper (`has_trait("role", "Enforcer")`) was considered
/// and rejected: measured against inklecate, a typo'd list item is a compile
/// error while a typo'd string argument compiles and silently returns false —
/// reintroducing exactly the failure contract v2 exists to prevent.
pub fn role_variables(role_ids: &[String]) -> Vec<MissionVariableDef> {
    role_ids
        .iter()
        .map(|id| {
            MissionVariableDef::new(
                format!("count_{id}"),
                VarType::Int,
                VarSource::Squad,
                "Members with this role",
                VarValue::Int(0),
            )
        })
        .collect()
}

/// Every variable name the engine can supply for a pack — the probe list.
pub fn probe_list(role_ids: &[String]) -> Vec<MissionVariableDef> {
    let mut all = mission_variables();
    all.extend(role_variables(role_ids));
    all
}

/// True if a name is a contract or pack-generated variable. Anything else is
/// author-local scratch and the engine must leave it alone (§2).
pub fn is_engine_variable(name: &str, role_ids: &[String]) -> bool {
    probe_list(role_ids).iter().any(|v| v.name == name)
}

/// True if a name *looks* like it belongs to the engine even though it isn't
/// in this pack's probe list — e.g. `has_wizard` when no `wizard` role exists,
/// or `member_9_name`.
///
/// Used by the validator to tell "you typo'd a role" (error) from "this is my
/// own scratch variable" (fine). Without it, `has_wizrd` would silently be
/// treated as author-local and never fire.
pub fn looks_like_engine_variable(name: &str) -> bool {
    // `has_` is kept even though the engine no longer generates `has_<role>`:
    // stories written against the old shape must be flagged, not silently
    // treated as author-local scratch.
    name.starts_with("has_")
        || name.starts_with("count_")
        || (name.starts_with("member_")
            && name
                .strip_prefix("member_")
                .and_then(|rest| rest.split_once('_'))
                .is_some_and(|(n, _)| n.parse::<u8>().is_ok()))
}

/// Render the full generated preamble for a pack: `LIST` declarations then
/// `VAR` declarations.
///
/// **Generated, not hand-written.** Ink numbers list items positionally, so a
/// story that declared them in a different order would take injected values
/// that mean something else — a silent failure of exactly the kind lists were
/// adopted to remove. Authors copy this block; the validator asserts the
/// compiled story's `listDefs` match it.
pub fn ink_var_block(role_ids: &[String]) -> String {
    let mut out = String::new();

    for list in super::lists::all_lists(role_ids) {
        out.push_str(&list.to_ink());
        out.push('\n');
    }
    if !out.is_empty() {
        out.push('\n');
    }

    out.push_str(
        &probe_list(role_ids)
            .iter()
            .map(|v| {
                format!(
                    "VAR {} = {}  // {}",
                    v.name,
                    v.default.to_ink_literal(),
                    v.description
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roles() -> Vec<String> {
        vec!["mechanic".to_string(), "scavenger".to_string()]
    }

    #[test]
    fn every_member_slot_has_the_same_shape() {
        let vars = mission_variables();
        for n in 1..=MAX_SQUAD_SLOTS {
            for suffix in ["present", "name", "role", "condition", "power"] {
                let name = format!("member_{n}_{suffix}");
                assert!(
                    vars.iter().any(|v| v.name == name),
                    "missing {name} — slots must be uniform"
                );
            }
        }
    }

    #[test]
    fn member_axis_was_removed_in_v2() {
        // A raw axis string had no safe comparison: `member_1_axis ==
        // "Ironclad"` is exactly the silent-typo shape lists were adopted to
        // remove. A pack that wants axis comparisons derives roles from the
        // axis instead (`roles.toml [derive] from_axis`), which gives
        // compile-checked `has_ironclad` / `member_1_role has ironclad`.
        let vars = mission_variables();
        assert!(!vars.iter().any(|v| v.name.ends_with("_axis")));
        // Squad-level axis facts survive as bool/int — nothing to mistype.
        assert!(vars.iter().any(|v| v.name == "squad_uniform"));
        assert!(vars.iter().any(|v| v.name == "squad_axis_count"));
    }

    #[test]
    fn generated_block_declares_lists_before_vars() {
        let block = ink_var_block(&roles());
        let list_line = block.find("LIST Condition").expect("condition list");
        let var_line = block.find("VAR contract_version").expect("vars");
        assert!(
            list_line < var_line,
            "LIST declarations must precede the VARs that default to them"
        );
        assert!(block.contains("LIST Role = mechanic, scavenger"));
        assert!(block.contains("VAR worst_condition = (fresh)"));
        assert!(block.contains("VAR member_1_role = ()"));
    }

    #[test]
    fn only_counts_are_generated_per_role() {
        let vars = role_variables(&roles());
        let names: Vec<_> = vars.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, vec!["count_mechanic", "count_scavenger"]);

        // Presence is `squad_roles has <role>`, not a boolean per role — one
        // variable instead of one per role, and compile-checked.
        assert!(
            !names.iter().any(|n| n.starts_with("has_")),
            "has_<role> booleans were replaced by the squad_roles set"
        );
        assert!(mission_variables().iter().any(|v| v.name == "squad_roles"));
    }

    #[test]
    fn author_local_variables_are_not_engine_variables() {
        assert!(is_engine_variable("squad_size", &roles()));
        assert!(is_engine_variable("squad_roles", &roles()));
        assert!(is_engine_variable("count_mechanic", &roles()));
        assert!(!is_engine_variable("panel_open", &roles()));
        assert!(!is_engine_variable("took_the_long_way", &roles()));
    }

    #[test]
    fn typo_d_role_vars_are_distinguishable_from_scratch() {
        // The validator needs to reject has_wizrd rather than assume scratch.
        assert!(looks_like_engine_variable("has_wizrd"));
        assert!(looks_like_engine_variable("member_9_name"));
        assert!(!looks_like_engine_variable("panel_open"));
        assert!(!looks_like_engine_variable("member_of_the_crew"));
    }

    #[test]
    fn contract_version_default_matches_the_crate() {
        let vars = mission_variables();
        let v = vars.iter().find(|v| v.name == "contract_version").unwrap();
        assert_eq!(v.default, VarValue::Int(crate::CONTRACT_VERSION));
    }

    #[test]
    fn ink_block_is_valid_declaration_syntax() {
        let block = ink_var_block(&roles());
        assert!(block.contains("VAR squad_size = 1"));
        assert!(block.contains("VAR squad_roles = ()"));
        assert!(block.contains("VAR count_mechanic = 0"));
        assert!(block.contains("VAR member_1_name = \"\""));
    }
}
