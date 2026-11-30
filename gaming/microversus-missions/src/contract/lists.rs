//! Ink `LIST` types the engine injects.
//!
//! # Why lists rather than strings
//!
//! Contract v1 injected conditions and roles as strings, so a story compared
//! `{worst_condition == "battered"}`. That has two failure modes, both silent:
//!
//! 1. **Typos compile.** `"battred"` is a valid string; the branch just never
//!    fires. This shipped — the Toolheads pack renames `battered` to
//!    "Damaged", so the reference mission's guard compared against the wrong
//!    vocabulary and its whole turn-back branch was dead code that validated
//!    clean.
//! 2. **No ordering.** "Battered or worse" means enumerating every variant,
//!    and forgetting one is normal and invisible.
//!
//! Ink `LIST`s fix both: a misspelled item is a **compile error**, and lists
//! are ordered so `{worst_condition >= battered}` works. Verified against
//! inklecate and bladeink — see `docs/MISSION_INK_CONTRACT.md` §3.6.
//!
//! # The coupling this introduces
//!
//! Ink numbers list items positionally from 1. The engine injects values by
//! position, so a story that declares the items in a different order would
//! break injection — trading one silent failure for another. Two things
//! prevent that: the declarations are **generated** (`mission vars`), and the
//! validator asserts a story's `listDefs` match the engine's order exactly.

use serde::{Deserialize, Serialize};

/// Ink list name for the condition ladder.
pub const CONDITION_LIST: &str = "Condition";
/// Ink list name for pack roles.
pub const ROLE_LIST: &str = "Role";

/// A list value to inject: an origin plus the items that are *set*.
///
/// Ink list variables hold a set, so this carries zero or more items —
/// an empty set for "no role", one for a condition, several for a member
/// matching multiple roles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListValue {
    /// List name as declared in Ink, e.g. `Condition`.
    pub origin: String,
    /// `(item name, 1-based positional value)`, in declaration order.
    pub items: Vec<(String, i32)>,
}

impl ListValue {
    pub fn empty(origin: impl Into<String>) -> Self {
        Self {
            origin: origin.into(),
            items: Vec::new(),
        }
    }

    pub fn single(origin: impl Into<String>, name: impl Into<String>, value: i32) -> Self {
        Self {
            origin: origin.into(),
            items: vec![(name.into(), value)],
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// `Origin.item` full names, as Ink addresses them.
    pub fn full_names(&self) -> Vec<String> {
        self.items
            .iter()
            .map(|(name, _)| format!("{}.{name}", self.origin))
            .collect()
    }
}

/// A list the engine declares for a pack: name plus items in canonical order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListDecl {
    pub name: String,
    /// Item names, in the order that fixes their 1-based values.
    pub items: Vec<String>,
}

impl ListDecl {
    /// 1-based value of an item, or `None` if it isn't in the list.
    pub fn value_of(&self, item: &str) -> Option<i32> {
        self.items
            .iter()
            .position(|i| i == item)
            .map(|p| (p + 1) as i32)
    }

    /// The Ink declaration line.
    pub fn to_ink(&self) -> String {
        format!("LIST {} = {}", self.name, self.items.join(", "))
    }
}

/// The condition ladder as an Ink list. Order is canonical and must not
/// change — it defines the ordinal comparisons stories rely on.
pub fn condition_list() -> ListDecl {
    ListDecl {
        name: CONDITION_LIST.to_string(),
        items: super::super::pack::Condition::ALL
            .iter()
            .map(|c| c.as_str().to_string())
            .collect(),
    }
}

/// A pack's roles as an Ink list, in the pack's declaration order.
///
/// Returns `None` when the pack declares no roles — an empty `LIST` is a
/// compile error in Ink, so the declaration must be omitted entirely.
pub fn role_list(role_ids: &[String]) -> Option<ListDecl> {
    if role_ids.is_empty() {
        return None;
    }
    Some(ListDecl {
        name: ROLE_LIST.to_string(),
        items: role_ids.to_vec(),
    })
}

/// Every list the engine declares for a pack.
pub fn all_lists(role_ids: &[String]) -> Vec<ListDecl> {
    let mut lists = vec![condition_list()];
    lists.extend(role_list(role_ids));
    lists
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::Condition;

    #[test]
    fn condition_values_are_one_based_and_ordered() {
        let list = condition_list();
        assert_eq!(list.value_of("fresh"), Some(1));
        assert_eq!(list.value_of("battered"), Some(3));
        assert_eq!(list.value_of("incapacitated"), Some(5));
        assert_eq!(list.value_of("wrecked"), None);
    }

    #[test]
    fn condition_list_order_matches_the_enum() {
        // The ordinal comparisons in every story depend on this alignment.
        let list = condition_list();
        for c in Condition::ALL {
            assert_eq!(
                list.value_of(c.as_str()),
                Some(c.index() as i32 + 1),
                "{} is misaligned between the enum and the Ink list",
                c.as_str()
            );
        }
    }

    #[test]
    fn declaration_renders_as_valid_ink() {
        assert_eq!(
            condition_list().to_ink(),
            "LIST Condition = fresh, bloodied, battered, critical, incapacitated"
        );
    }

    #[test]
    fn empty_role_set_declares_no_list() {
        // `LIST Role = ` doesn't compile, so an axis-less pack with no
        // composite roles must omit the declaration entirely.
        assert!(role_list(&[]).is_none());
        assert_eq!(all_lists(&[]).len(), 1);
    }

    #[test]
    fn role_list_follows_pack_order() {
        let list = role_list(&["mechanic".into(), "scavenger".into()]).unwrap();
        assert_eq!(list.value_of("mechanic"), Some(1));
        assert_eq!(list.value_of("scavenger"), Some(2));
    }

    #[test]
    fn list_values_carry_full_names() {
        let v = ListValue::single(CONDITION_LIST, "battered", 3);
        assert_eq!(v.full_names(), vec!["Condition.battered"]);
        assert!(ListValue::empty(ROLE_LIST).is_empty());
    }
}
