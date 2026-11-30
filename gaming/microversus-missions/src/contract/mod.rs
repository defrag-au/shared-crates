//! The Ink authoring contract (`docs/MISSION_INK_CONTRACT.md`).
//!
//! The wire between an authored story and the engine: what gets injected, what
//! tags mean, what a run resolves to, and how randomness is seeded.

mod lists;
mod resolution;
mod seed;
mod squad;
mod tags;
mod variables;

pub use lists::{
    all_lists, condition_list, role_list, ListDecl, ListValue, CONDITION_LIST, ROLE_LIST,
};
pub use resolution::{BeatConsequences, ConditionDelta, ResolutionRecord};
pub use seed::{run_seed, RunRng};
pub use squad::{Squad, SquadMember};
pub use tags::{MissionOutcome, Tag, TagParseError, Target};
pub use variables::{
    ink_var_block, is_engine_variable, looks_like_engine_variable, mission_variables, probe_list,
    role_variables, MissionVariableDef, VarSource, VarType, VarValue, MAX_SQUAD_SLOTS,
};
