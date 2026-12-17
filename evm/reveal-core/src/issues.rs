//! The issue log: tokens reported as wrong after the reveal, and where each
//! stands.
//!
//! It is a notice, not evidence. Nothing in a reveal's proof rests on it, so it
//! is kept apart from the [`Record`], which holds only what can be re-checked.
//! What it adds is openness about what is still in flight: a token can be listed
//! here before any art changes, and the correction itself is then a
//! [`Why::Correction`] in the record.
//!
//! **"Corrected" is never written by hand.** An issue says only what people
//! decide: it was reported, its new art is approved, or no change will be made.
//! Whether it has been corrected is read from the record ([`Issue::standing`]),
//! so the log cannot claim a fix the chain does not show.

use serde::{Deserialize, Serialize};

use crate::notices::Notice;
use crate::record::{BaseUri, Collection, Record, Why};
use crate::{Error, Result};

/// The longest a problem or a note may be, in characters.
pub const MAX_TEXT: usize = 400;

/// The log's own format.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum IssueSchema {
    #[default]
    #[serde(rename = "reveal-issues/v1")]
    V1,
}

/// What has been decided about an issue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueStatus {
    /// Reported, and not yet fixed.
    #[default]
    Open,
    /// The corrected art is approved, waiting for the owner's `setBaseURI`.
    Ready,
    /// Looked at, and no change will be made; the note says why.
    Declined,
}

/// One reported problem with one token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Issue {
    pub token: u64,
    /// When it was logged, Unix seconds.
    pub reported_at: u64,
    #[serde(default)]
    pub status: IssueStatus,
    /// What is wrong, in one line. Public.
    pub problem: String,
    /// What was decided, in one line. Public; a declined issue needs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Where an issue stands, given the record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing<'a> {
    Open,
    Ready,
    Declined,
    /// The `setBaseURI` that corrected it.
    Corrected(&'a BaseUri),
}

impl Issue {
    /// Where it stands: corrected once its fix was approved and the record holds
    /// a correction to its token made since it was reported.
    pub fn standing<'a>(&self, record: &'a Record) -> Standing<'a> {
        match self.status {
            IssueStatus::Open => Standing::Open,
            IssueStatus::Declined => Standing::Declined,
            IssueStatus::Ready => record
                .base_uris
                .iter()
                .find(|set| {
                    set.block.timestamp >= self.reported_at
                        && matches!(&set.why, Why::Correction(fix) if fix.token == self.token)
                })
                .map_or(Standing::Ready, Standing::Corrected),
        }
    }
}

/// Every issue reported since the reveal, oldest first, and the notices that
/// cover many tokens at once.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssueLog {
    pub schema: IssueSchema,
    #[serde(default)]
    pub issues: Vec<Issue>,
    /// Left out when there is none, so a log without one is the log it always was.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<Notice>,
}

impl IssueLog {
    /// Refuses a log that names a token outside the collection, says nothing, or
    /// repeats itself.
    pub fn check(&self, collection: &Collection) -> Result<()> {
        let first = u64::from(collection.first);
        let tokens = first..first + u64::from(collection.supply);
        for (i, issue) in self.issues.iter().enumerate() {
            let bad = |why: &str| {
                Err(Error::Invalid(format!(
                    "issue {} (token {}): {why}",
                    i + 1,
                    issue.token
                )))
            };
            if !tokens.contains(&issue.token) {
                return bad("not a token of this collection");
            }
            if !is_line(&issue.problem) {
                return bad("the problem must be one line of 1 to 400 characters");
            }
            if issue.note.as_deref().is_some_and(|note| !is_line(note)) {
                return bad("the note must be one line of 1 to 400 characters");
            }
            if issue.status == IssueStatus::Declined && issue.note.is_none() {
                return bad("a declined issue needs a note saying why");
            }
            if self.issues[..i]
                .iter()
                .any(|other| other.token == issue.token && other.problem == issue.problem)
            {
                return bad("the same problem is already logged");
            }
        }
        for (i, notice) in self.notices.iter().enumerate() {
            notice.check(collection)?;
            if self.notices[..i].iter().any(|other| other.id == notice.id) {
                return Err(Error::Invalid(format!(
                    "notice `{}`: the id is used twice",
                    notice.id
                )));
            }
        }
        Ok(())
    }

    /// The notices that cover `token`.
    pub fn notices_of(&self, token: u64) -> impl Iterator<Item = &Notice> {
        self.notices
            .iter()
            .filter(move |notice| notice.covers(token))
    }

    /// The issues reported against `token`.
    pub fn of(&self, token: u64) -> impl Iterator<Item = &Issue> {
        self.issues.iter().filter(move |issue| issue.token == token)
    }
}

pub(crate) fn is_line(text: &str) -> bool {
    !text.trim().is_empty() && text.chars().count() <= MAX_TEXT && !text.contains(['\n', '\r'])
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::record::{Correction, FileRef, Method, Schema};
    use crate::{Block, Location, sha256};
    use evm_core::{Address, TxHash};

    fn file(what: &str) -> FileRef {
        FileRef {
            sha256: sha256(what.as_bytes()),
            at: Vec::new(),
        }
    }

    /// Only the parts an issue reads: the collection and the base URIs.
    pub(crate) fn record(corrections: &[(u64, u64)]) -> Record {
        Record {
            schema: Schema::V1,
            method: Method::RevealV1,
            collection: Collection {
                name: "A test drop".into(),
                chain: 4663,
                contract: Address::parse("0x09d540a877a1bd07e4808e54e9de33e634cd5119").unwrap(),
                owner: Address::parse("0x7b9a5c8113f85d2d4070706c31c421b485aa97ea").unwrap(),
                supply: 10,
                first: 1,
            },
            committed: file("v1"),
            changes: None,
            commit: None,
            target: None,
            draw: None,
            base_uris: corrections
                .iter()
                .map(|&(token, timestamp)| BaseUri {
                    tx: TxHash::parse(&sha256(b"tx").to_string()).unwrap(),
                    block: Block {
                        number: timestamp,
                        timestamp,
                        hash: sha256(b"block"),
                    },
                    at: Location::parse(
                        "ipfs://bafkreig77vqcdozl2wyk6z3cscaj5q5fggi53aoh64fewkdiri3cdauyn4",
                    )
                    .unwrap(),
                    why: Why::Correction(Correction {
                        token,
                        source: 1,
                        reason: "layering".into(),
                        old: file("old"),
                        new: file("new"),
                    }),
                })
                .collect(),
        }
    }

    fn issue(token: u64, status: IssueStatus) -> Issue {
        Issue {
            token,
            reported_at: 100,
            status,
            problem: "A layer is out of order".into(),
            note: None,
        }
    }

    fn log(issues: Vec<Issue>) -> IssueLog {
        IssueLog {
            schema: IssueSchema::V1,
            issues,
            notices: Vec::new(),
        }
    }

    #[test]
    fn corrected_is_read_from_the_record() {
        let fixed = record(&[(3, 200)]);
        assert!(matches!(
            issue(3, IssueStatus::Ready).standing(&fixed),
            Standing::Corrected(set) if set.block.timestamp == 200
        ));
        let cases = [
            (issue(3, IssueStatus::Ready), record(&[]), "no correction"),
            (
                issue(3, IssueStatus::Ready),
                record(&[(4, 200)]),
                "another token's",
            ),
            (
                issue(3, IssueStatus::Ready),
                record(&[(3, 99)]),
                "made before this was reported",
            ),
        ];
        for (issue, record, why) in &cases {
            assert_eq!(issue.standing(record), Standing::Ready, "{why}");
        }
        assert_eq!(
            issue(3, IssueStatus::Open).standing(&fixed),
            Standing::Open,
            "a second problem, not yet fixed, is not closed by the first one's correction"
        );
    }

    #[test]
    fn a_log_names_real_tokens_and_says_something_once() {
        let collection = record(&[]).collection;
        let check = |issues| log(issues).check(&collection);
        assert!(
            check(vec![
                issue(1, IssueStatus::Open),
                issue(10, IssueStatus::Open)
            ])
            .is_ok()
        );
        assert!(check(vec![issue(0, IssueStatus::Open)]).is_err());
        assert!(check(vec![issue(11, IssueStatus::Open)]).is_err());
        assert!(
            check(vec![
                issue(1, IssueStatus::Open),
                issue(1, IssueStatus::Ready)
            ])
            .is_err()
        );

        let mut blank = issue(1, IssueStatus::Open);
        blank.problem = " ".into();
        assert!(check(vec![blank]).is_err());
        let mut broken = issue(1, IssueStatus::Open);
        broken.problem = "two\nlines".into();
        assert!(check(vec![broken]).is_err());

        let mut declined = issue(1, IssueStatus::Declined);
        assert!(check(vec![declined.clone()]).is_err(), "no reason given");
        declined.note = Some("As the artist drew it".into());
        assert!(check(vec![declined]).is_ok());
    }
}
