//! A deterministic NFT reveal: the specification, and the code that both
//! performs it and verifies it.
//!
//! # The promise
//!
//! Nobody — the team included — chooses which token gets which art. Everything
//! the team controls is fixed on chain before the randomness exists, and the
//! randomness is the hash of a block that had not been mined when it was fixed.
//! Anyone can repeat every step from public data and get the same answer.
//!
//! # The specification, `reveal/v1`
//!
//! **Sources.** The collection is N *sources* (one finished token each), with
//! ids `1..=N`. Their order carries no meaning: the shuffle decides placement.
//!
//! **The manifest** ([`Manifest`]) describes the sources as UTF-8 TSV with `\n`
//! line endings and a final newline: one header line whose first field is
//! `source_id`, then rows whose first field is a source id. Ids ascend and every
//! id `1..=N` has at least one row. A drop chooses what the rows say (traits,
//! image hashes); the specification fixes only the framing. A source's *slot
//! digest* is `sha256` of its rows, each with its `\n`. The manifest's hash is
//! `0x` + `sha256` of the file's bytes.
//!
//! **Lock 1, before the mint.** The owner sets the contract's provenance hash
//! to the hash of the manifest as it stands (`v1`). Art can still be unfinished.
//!
//! **The changelog** ([`Changelog`]): every source whose rows differ between
//! `v1` and the final manifest `v2`, one CSV row each — `source_id,old,new,
//! kind,reason`, slot digests old and new, kind `pending` (art arriving for a
//! slot that was known to be unfinished) or `fix` (anything else).
//!
//! **The images** ([`ImageList`]): TSV `source_id\tsha256`, one row per
//! source, the `sha256` of the exact image bytes that will be published. A drop
//! where some sources also publish an animation (a token's `animation_url`
//! beside its still image) adds a third column, header
//! `source_id\tsha256\tanimation_sha256`: the `sha256` of the exact animation
//! bytes, empty for a source without one. With no animation the third column is
//! left out, so a drop of stills always has the two-column file.
//!
//! **Lock 2, after the mint** ([`CommitLine`]): the owner sends a
//! transaction to their own address whose data is one UTF-8 line:
//!
//! ```text
//! reveal/v1 chain=4663 contract=0x… supply=6000 first=1 provenance=0x… final=0x… changes=12 changelog=0x… images=0x… block=137000000
//! ```
//!
//! It fixes the final manifest, the changelog, the final art (animations
//! included), and the target
//! block. Nothing changes after it. The target block must be mined at least
//! [`MIN_DELAY_SECS`] after the commit's own block.
//!
//! **The seed** ([`seed`]): once the target block is final,
//! `sha256(commit line bytes ‖ 0x00 ‖ target block hash)`.
//!
//! **The shuffle** ([`permutation`]): `fair-draw/v1`'s permutation of the
//! source ids `1..=N` from the seed — a SHA-256 counter stream, rejection
//! sampling, Fisher–Yates, specified in full in the `fair-draw` crate. Token
//! `first + i` shows source `perm[i]` ([`TokenMap`]). `reveal/v1` is bound to
//! `fair-draw/v1`: a different draw algorithm would be a new reveal version.
//!
//! Only SHA-256 is needed, so the whole reveal can be re-implemented from this
//! page in any language.
//!
//! # The public record
//!
//! A reveal publishes one JSON index of its evidence, [`Record`]
//! (`reveal-record/v1`): the collection, each published file's `sha256` and
//! where it can be fetched (IPFS or Arweave), the commit transaction, the
//! target block, and every `setBaseURI` since the reveal. It stores inputs
//! only; the seed and the phase are worked out from them. See [`record`].
//!
//! Beside it, and no part of the proof, a drop may publish its [`IssueLog`]
//! (`reveal-issues/v1`): tokens reported as wrong since the reveal ([`issues`]),
//! and notices about a matter many tokens share ([`notices`]).

mod changelog;
mod commit;
mod draw;
mod hash;
pub mod issues;
mod manifest;
pub mod notices;
pub mod record;
mod verify;

pub use changelog::{CHANGELOG_HEADER, Change, ChangeKind, Changelog};
pub use commit::{CommitLine, MIN_DELAY_SECS, VERSION};
pub use draw::{TOKEN_MAP_HEADER, TokenMap, permutation, seed};
pub use hash::{Hash32, sha256};
pub use issues::{Issue, IssueLog, IssueSchema, IssueStatus, Standing};
pub use manifest::{ANIMATED_IMAGES_HEADER, IMAGES_HEADER, ImageList, Manifest};
pub use notices::{Notice, NoticeStanding, NoticeStatus, SharedTrait, Update};
pub use record::{Phase, Record, RecordFile};
/// Where the record's files live: re-exported so a reader of the record needs
/// no second import to name a location.
pub use storage_core::{ArweaveId, Cid, Location};
pub use verify::{Block, Check, Published, Report, verify};

/// Why a published file or value is not what the specification says.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("{what}, line {line}: {problem}")]
    Format {
        what: &'static str,
        line: usize,
        problem: String,
    },
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, Error>;
