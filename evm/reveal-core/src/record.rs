//! The public record: one JSON document saying where a reveal's evidence is.
//!
//! The record is an index, not evidence. Every value in it is either a pointer
//! to the chain (a transaction, a block) or the `sha256` of a published file,
//! so a reader re-checks it rather than trusting it. It holds **inputs only**:
//! anything that can be worked out from other values — the seed, the target
//! block's number, the change count, a base URI's text — is a method here
//! ([`Record::seed`], [`Record::phase`]), never a stored field that could
//! drift from what it was worked out from.
//!
//! It grows with the reveal, and its [`Phase`] is read from which parts are
//! present: the committed manifest; then the changelog; the commit; the target
//! block; the draw's files; and every `setBaseURI` since, the reveal first.
//! [`Record::check`] refuses a record whose parts disagree with each other or
//! arrive out of order. It does not read the chain: that is [`crate::verify`].
//!
//! **Storage is not the proof.** A file is its `sha256`; where it can be
//! fetched (`storage_core`'s [`Location`]: IPFS or Arweave) is a list that can grow, so moving
//! the art to new storage adds a location and a [`Why::Move`] entry, and every
//! hash stays as it was.
//!
//! Its files are published under fixed names by role ([`RecordFile`]), beside
//! the record.

use evm_core::{Address, TxHash};
use serde::{Deserialize, Serialize};
use storage_core::Location;

use crate::{Block, CommitLine, Error, Hash32, Result, VERSION, seed};

/// The record's own format, versioned apart from the reveal it describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Schema {
    #[serde(rename = "reveal-record/v1")]
    V1,
}

/// The specification the reveal followed: the commit line's first word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Method {
    /// `reveal/v1`, whose shuffle is `fair-draw/v1`.
    #[serde(rename = "reveal/v1")]
    RevealV1,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RevealV1 => VERSION,
        }
    }
}

/// The collection the reveal is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Collection {
    pub name: String,
    pub chain: u64,
    pub contract: Address,
    /// The account that sets the provenance hash, sends the commit and sets
    /// the base URI.
    pub owner: Address,
    pub supply: u32,
    /// The first token id; tokens run `first..first + supply`.
    pub first: u32,
}

/// A published file of the record, by its role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordFile {
    /// `v1`: the manifest whose hash is the contract's `provenanceHash`.
    CommittedManifest,
    Changelog,
    /// `v2`: the final manifest.
    FinalManifest,
    Images,
    TokenMap,
}

impl RecordFile {
    pub const ALL: [Self; 5] = [
        Self::CommittedManifest,
        Self::Changelog,
        Self::FinalManifest,
        Self::Images,
        Self::TokenMap,
    ];

    /// The name the file is published under, beside the record.
    pub const fn name(self) -> &'static str {
        match self {
            Self::CommittedManifest => "manifest-v1.tsv",
            Self::Changelog => "changes.csv",
            Self::FinalManifest => "manifest-v2.tsv",
            Self::Images => "images.tsv",
            Self::TokenMap => "token_map.tsv",
        }
    }
}

/// A published file: its hash, which is what the proof rests on, and every
/// place it can be fetched from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRef {
    pub sha256: Hash32,
    pub at: Vec<Location>,
}

/// The commit transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commit {
    /// Its data, byte for byte.
    pub line: CommitLine,
    pub tx: TxHash,
    /// The block it landed in.
    pub block: Block,
}

/// The draw's outputs, published once the target block is final.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draw {
    pub final_manifest: FileRef,
    pub images: FileRef,
    pub token_map: FileRef,
}

/// One `setBaseURI` the owner sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseUri {
    pub tx: TxHash,
    pub block: Block,
    /// The metadata folder it points at; the URI is [`Location::base_uri`].
    pub at: Location,
    pub why: Why,
}

/// Why the base URI was set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Why {
    /// The reveal: the first, and only the first.
    Reveal,
    /// One token's image replaced. Its place in the draw does not change.
    Correction(Correction),
    /// The same metadata and images, stored somewhere new. Every token's
    /// bytes are the same before and after.
    Move,
}

/// A token whose image changed after the reveal, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Correction {
    pub token: u64,
    pub source: u32,
    pub reason: String,
    pub old: FileRef,
    pub new: FileRef,
}

/// How far the reveal has got, read from which parts of the record exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// The manifest is on the contract; nothing since.
    Locked,
    /// The changelog is published; the commit is not sent.
    Finalised,
    /// The commit is on chain; the target block is not recorded yet.
    Committed,
    /// The target block is recorded, so the seed exists.
    Seeded,
    /// The draw's files are published; the base URI is not set.
    Drawn,
    /// The base URI is set.
    Revealed,
}

/// The public record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub schema: Schema,
    pub method: Method,
    pub collection: Collection,
    /// `v1`, whose hash is the contract's `provenanceHash`.
    pub committed: FileRef,
    pub changes: Option<FileRef>,
    pub commit: Option<Commit>,
    /// The block whose hash seeds the shuffle.
    pub target: Option<Block>,
    pub draw: Option<Draw>,
    /// Every `setBaseURI`, oldest first; the reveal is the first.
    pub base_uris: Vec<BaseUri>,
}

impl Record {
    pub fn phase(&self) -> Phase {
        if !self.base_uris.is_empty() {
            Phase::Revealed
        } else if self.draw.is_some() {
            Phase::Drawn
        } else if self.target.is_some() {
            Phase::Seeded
        } else if self.commit.is_some() {
            Phase::Committed
        } else if self.changes.is_some() {
            Phase::Finalised
        } else {
            Phase::Locked
        }
    }

    /// The seed, once the commit and the target block are both recorded.
    pub fn seed(&self) -> Option<Hash32> {
        let commit = self.commit.as_ref()?;
        let target = self.target.as_ref()?;
        Some(seed(&commit.line, &target.hash))
    }

    /// The published file in `role`, if the record has reached it.
    pub fn file(&self, role: RecordFile) -> Option<&FileRef> {
        match role {
            RecordFile::CommittedManifest => Some(&self.committed),
            RecordFile::Changelog => self.changes.as_ref(),
            RecordFile::FinalManifest => self.draw.as_ref().map(|d| &d.final_manifest),
            RecordFile::Images => self.draw.as_ref().map(|d| &d.images),
            RecordFile::TokenMap => self.draw.as_ref().map(|d| &d.token_map),
        }
    }

    /// Refuses a record whose parts disagree with each other or arrive out of
    /// order. Says nothing about the chain: [`crate::verify`] reads that.
    pub fn check(&self) -> Result<()> {
        let bad = |why: String| Err(Error::Invalid(format!("record: {why}")));
        let c = &self.collection;
        if c.supply == 0 {
            return bad("the supply is 0".into());
        }

        // Each part needs the one before it.
        if self.commit.is_some() && self.changes.is_none() {
            return bad("a commit with no changelog".into());
        }
        if self.target.is_some() && self.commit.is_none() {
            return bad("a target block with no commit".into());
        }
        if self.draw.is_some() && self.target.is_none() {
            return bad("a draw with no target block".into());
        }
        if !self.base_uris.is_empty() && self.draw.is_none() {
            return bad("a base URI with no draw".into());
        }

        let Some(commit) = &self.commit else {
            return Ok(());
        };
        let line = &commit.line;
        let same = [
            ("chain", line.chain == c.chain),
            ("contract", line.contract == c.contract),
            ("supply", line.supply == c.supply),
            ("first", line.first == c.first),
            ("provenance", line.provenance == self.committed.sha256),
            (
                "changelog",
                self.changes
                    .as_ref()
                    .is_some_and(|f| f.sha256 == line.changelog),
            ),
        ];
        if let Some((field, _)) = same.iter().find(|(_, ok)| !ok) {
            return bad(format!("the commit line's `{field}` is not the record's"));
        }

        let Some(target) = &self.target else {
            return Ok(());
        };
        if target.number != line.block {
            return bad(format!(
                "the target block is {}, the commit line names {}",
                target.number, line.block
            ));
        }
        if target.number <= commit.block.number {
            return bad("the target block is not after the commit's".into());
        }

        let Some(draw) = &self.draw else {
            return Ok(());
        };
        if draw.final_manifest.sha256 != line.final_manifest {
            return bad("the final manifest is not the one the commit line names".into());
        }
        if draw.images.sha256 != line.images {
            return bad("the image list is not the one the commit line names".into());
        }

        let mut last = target.number;
        for (i, set) in self.base_uris.iter().enumerate() {
            let first = i == 0;
            match &set.why {
                Why::Reveal if !first => return bad("a second reveal".into()),
                Why::Reveal => {}
                _ if first => return bad("the first base URI is not the reveal".into()),
                Why::Correction(fix) => {
                    if !line.tokens().contains(&fix.token) {
                        return bad(format!("correction to token {}, not a token", fix.token));
                    }
                    if fix.source == 0 || fix.source > c.supply {
                        return bad(format!("correction names source {}", fix.source));
                    }
                    if fix.old.sha256 == fix.new.sha256 {
                        return bad(format!("correction to token {} changes nothing", fix.token));
                    }
                }
                Why::Move => {}
            }
            let after = if first {
                set.block.number > last
            } else {
                set.block.number >= last
            };
            if !after {
                return bad(format!(
                    "base URI {} (block {}) is out of order",
                    i + 1,
                    set.block.number
                ));
            }
            last = set.block.number;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sha256;
    use storage_core::{ArweaveId, Cid};

    /// What `ipfs add` (kubo 0.43.1) gives "Hello, World!", from
    /// `storage_core::ipfs`'s pinned vectors.
    const CID_V1: &str = "bafkreig77vqcdozl2wyk6z3cscaj5q5fggi53aoh64fewkdiri3cdauyn4";
    const CID_V0: &str = "QmZoBFCYa4gJRYhpKuVWXon461apqQYKb7FUqS2h9HPM3e";
    /// Shape only: 43 base64url characters, made up. No real upload has it.
    const AR_SHAPE: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJ0123-_Z";

    fn file(what: &str) -> FileRef {
        FileRef {
            sha256: sha256(what.as_bytes()),
            at: vec![Location::Ipfs(Cid::parse(CID_V1).unwrap())],
        }
    }

    fn tx(what: &str) -> TxHash {
        TxHash::parse(&sha256(what.as_bytes()).to_string()).unwrap()
    }

    fn block(number: u64) -> Block {
        Block {
            number,
            timestamp: 1_765_000_000 + number - 137_000_000,
            hash: sha256(&number.to_be_bytes()),
        }
    }

    fn contract() -> Address {
        Address::parse("0x09d540a877a1bd07e4808e54e9de33e634cd5119").unwrap()
    }

    /// A record that has reached the reveal and one correction.
    fn revealed() -> Record {
        let committed = file("v1");
        let changes = file("changes");
        let draw = Draw {
            final_manifest: file("v2"),
            images: file("images"),
            token_map: file("token map"),
        };
        let line = CommitLine {
            chain: 4663,
            contract: contract(),
            supply: 6000,
            first: 1,
            provenance: committed.sha256,
            final_manifest: draw.final_manifest.sha256,
            changes: 1,
            changelog: changes.sha256,
            images: draw.images.sha256,
            block: 137_100_000,
        };
        Record {
            schema: Schema::V1,
            method: Method::RevealV1,
            collection: Collection {
                name: "A test drop".into(),
                chain: 4663,
                contract: contract(),
                owner: Address::parse("0x7b9a5c8113f85d2d4070706c31c421b485aa97ea").unwrap(),
                supply: 6000,
                first: 1,
            },
            committed,
            changes: Some(changes),
            commit: Some(Commit {
                line,
                tx: tx("commit"),
                block: block(137_000_000),
            }),
            target: Some(block(137_100_000)),
            draw: Some(draw),
            base_uris: vec![
                BaseUri {
                    tx: tx("reveal"),
                    block: block(137_200_000),
                    at: Location::Ipfs(Cid::parse(CID_V0).unwrap()),
                    why: Why::Reveal,
                },
                BaseUri {
                    tx: tx("correction"),
                    block: block(137_300_000),
                    at: Location::Arweave(ArweaveId::parse(AR_SHAPE).unwrap()),
                    why: Why::Correction(Correction {
                        token: 42,
                        source: 7,
                        reason: "the hat was the wrong colour".into(),
                        old: file("old image"),
                        new: file("new image"),
                    }),
                },
            ],
        }
    }

    #[test]
    fn a_full_record_checks_and_round_trips() {
        let record = revealed();
        record.check().unwrap();
        assert_eq!(record.phase(), Phase::Revealed);
        let json = serde_json::to_string_pretty(&record).unwrap();
        let back: Record = serde_json::from_str(&json).unwrap();
        assert_eq!(back, record);
    }

    #[test]
    fn the_json_reads_as_published_text() {
        let record = revealed();
        let json = serde_json::to_string(&record).unwrap();
        assert!(json.contains(r#""schema":"reveal-record/v1""#), "{json}");
        assert!(json.contains(&format!(r#""method":"{VERSION}""#)), "{json}");
        let commit = record.commit.as_ref().unwrap();
        assert!(
            json.contains(&format!(r#""line":"{}""#, commit.line)),
            "{json}"
        );
        assert!(json.contains(&format!(r#""sha256":"{}""#, record.committed.sha256)));
        assert!(
            json.contains(&format!(r#""at":["ipfs://{CID_V1}"]"#)),
            "{json}"
        );
        assert!(
            json.contains(&format!(r#""at":"ar://{AR_SHAPE}""#)),
            "{json}"
        );
        assert!(
            json.contains(r#""why":{"kind":"correction","token":42"#),
            "{json}"
        );
        assert!(json.contains(r#""why":{"kind":"reveal"}"#), "{json}");
    }

    #[test]
    fn the_seed_is_worked_out_not_stored() {
        let record = revealed();
        let commit = record.commit.as_ref().unwrap();
        let target = record.target.as_ref().unwrap();
        assert_eq!(record.seed(), Some(seed(&commit.line, &target.hash)));
        let mut early = record.clone();
        early.target = None;
        assert_eq!(early.seed(), None);
    }

    #[test]
    fn the_phase_follows_what_is_present() {
        let mut record = revealed();
        let mut phases = vec![record.phase()];
        record.base_uris.clear();
        phases.push(record.phase());
        record.draw = None;
        phases.push(record.phase());
        record.target = None;
        phases.push(record.phase());
        record.commit = None;
        phases.push(record.phase());
        record.changes = None;
        phases.push(record.phase());
        assert_eq!(
            phases,
            [
                Phase::Revealed,
                Phase::Drawn,
                Phase::Seeded,
                Phase::Committed,
                Phase::Finalised,
                Phase::Locked
            ]
        );
        record.check().unwrap();
    }

    #[test]
    fn parts_out_of_order_are_refused() {
        let mut no_target = revealed();
        no_target.target = None;
        assert!(no_target.check().is_err(), "a draw with no target");

        let mut no_draw = revealed();
        no_draw.draw = None;
        assert!(no_draw.check().is_err(), "a base URI with no draw");

        let mut no_changes = revealed();
        no_changes.changes = None;
        assert!(no_changes.check().is_err(), "a commit with no changelog");
    }

    #[test]
    fn parts_that_disagree_are_refused() {
        let mut wrong_target = revealed();
        wrong_target.target = Some(block(137_100_001));
        assert!(wrong_target.check().is_err(), "not the line's block");

        let mut wrong_provenance = revealed();
        wrong_provenance.committed = file("another v1");
        assert!(wrong_provenance.check().is_err(), "not the line's v1");

        let mut wrong_images = revealed();
        wrong_images.draw.as_mut().unwrap().images = file("other images");
        assert!(wrong_images.check().is_err(), "not the line's images");

        let mut wrong_supply = revealed();
        wrong_supply.collection.supply = 5999;
        assert!(wrong_supply.check().is_err(), "not the line's supply");
    }

    #[test]
    fn the_reveal_comes_first_once_and_after_the_target() {
        let mut twice = revealed();
        twice.base_uris[1].why = Why::Reveal;
        assert!(twice.check().is_err(), "a second reveal");

        let mut fix_first = revealed();
        fix_first.base_uris.remove(0);
        assert!(fix_first.check().is_err(), "a correction before the reveal");

        let mut early = revealed();
        early.base_uris[0].block = block(137_100_000);
        assert!(early.check().is_err(), "a reveal in the target block");

        let mut backwards = revealed();
        backwards.base_uris[1].block = block(137_150_000);
        assert!(
            backwards.check().is_err(),
            "a correction before the reveal's block"
        );
    }

    #[test]
    fn corrections_must_name_a_token_and_change_it() {
        let fix = |edit: fn(&mut Correction)| {
            let mut record = revealed();
            if let Why::Correction(c) = &mut record.base_uris[1].why {
                edit(c);
            }
            record.check()
        };
        assert!(fix(|c| c.token = 6001).is_err(), "past the last token");
        assert!(fix(|c| c.token = 0).is_err(), "before the first token");
        assert!(fix(|c| c.source = 0).is_err(), "no source 0");
        assert!(fix(|c| c.new = c.old.clone()).is_err(), "no change");
    }

    #[test]
    fn a_commit_line_in_json_must_be_canonical() {
        let record = revealed();
        let json = serde_json::to_string(&record).unwrap();
        let line = record.commit.unwrap().line.to_string();
        let loose = json.replace(&line, &line.replace(" supply=", "  supply="));
        assert_ne!(loose, json);
        assert!(serde_json::from_str::<Record>(&loose).is_err());
    }

    #[test]
    fn every_record_file_has_its_own_name() {
        let names: std::collections::BTreeSet<_> =
            RecordFile::ALL.iter().map(|f| f.name()).collect();
        assert_eq!(names.len(), RecordFile::ALL.len());
        let record = revealed();
        for role in RecordFile::ALL {
            assert!(record.file(role).is_some(), "{}", role.name());
        }
    }
}
