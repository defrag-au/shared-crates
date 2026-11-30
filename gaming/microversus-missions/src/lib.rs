//! Mission engine: the Ink authoring contract, content packs, and story
//! validation.
//!
//! Pure logic with no platform dependencies — consumed by the missions worker
//! (Cloudflare) and by `narrative-tools` (CLI). Sharing this crate between the
//! two is what stops the contract drifting between authoring and execution:
//! the validator and the runtime parse tags with the same code.
//!
//! # Layout
//!
//! - [`contract`] — the wire between an authored story and the engine:
//!   injected variables, consequence tags, the resolution record, seeding.
//! - [`pack`] — a collection's content pack: roles, missions, economy,
//!   attrition, fixtures.
//! - `walk` / `validate` (feature `walk`) — exhaustive story walking and the
//!   authoring-time checks built on it.
//!
//! # What does NOT belong here
//!
//! Clocks, RNG sources, storage, HTTP, and anything that could reach a payout
//! path. Time and identity are supplied by the caller; see the crate-level note
//! in `Cargo.toml`.
//!
//! Design: `docs/MISSION_INK_CONTRACT.md`, `docs/MISSION_CONTENT_PACK.md`,
//! `docs/MISSION_ATTRITION_ECONOMY.md`.

pub mod contract;
pub mod pack;

#[cfg(feature = "walk")]
pub mod validate;
#[cfg(feature = "walk")]
pub mod walk;

pub use contract::{
    BeatConsequences, MissionOutcome, ResolutionRecord, Tag, TagParseError, Target,
};
pub use pack::{ContentPack, PackError, SquadRequirement};

/// Contract version this crate implements. A story declaring anything else is
/// rejected at validation — see `docs/MISSION_INK_CONTRACT.md` §3.1.
pub const CONTRACT_VERSION: i32 = 2;
