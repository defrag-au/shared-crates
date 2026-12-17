//! Notices: one matter that touches many tokens, told once.
//!
//! An [`Issue`](crate::Issue) is one token's fault. A notice is for what a group
//! shares — a trait under review, say — so its state is kept in one place and
//! every token it covers points to it. Like the rest of the
//! [`IssueLog`](crate::IssueLog) it is a notice, not evidence.
//!
//! Its history only grows: each [`Update`] says where the matter stood from then
//! on, and the last one is where it stands now. **"Corrected" is never written
//! by hand**; it is read from the record ([`Notice::standing`]).

use serde::{Deserialize, Serialize};

use crate::issues::is_line;
use crate::record::{BaseUri, Collection, Record, Why};
use crate::{Error, Result};

/// The longest a notice's id may be.
pub const MAX_ID: usize = 64;

/// What has been decided about a notice's matter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeStatus {
    /// Being looked into; nothing is decided.
    UnderReview,
    /// The tokens' art will be replaced; the new art is not approved yet.
    Changing,
    /// The new art is approved, waiting for the owner's `setBaseURI`.
    Ready,
    /// Looked into, and nothing will be changed.
    NoChange,
}

impl NoticeStatus {
    pub const ALL: [Self; 4] = [
        Self::UnderReview,
        Self::Changing,
        Self::Ready,
        Self::NoChange,
    ];

    /// The name it is written by.
    pub const fn name(self) -> &'static str {
        match self {
            Self::UnderReview => "under_review",
            Self::Changing => "changing",
            Self::Ready => "ready",
            Self::NoChange => "no_change",
        }
    }
}

impl std::str::FromStr for NoticeStatus {
    type Err = String;

    fn from_str(text: &str) -> std::result::Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|status| status.name() == text)
            .ok_or_else(|| {
                let names = Self::ALL.map(Self::name).join(", ");
                format!("`{text}` is not a notice's status: {names}")
            })
    }
}

/// The trait value a notice's tokens share.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedTrait {
    pub name: String,
    pub value: String,
}

/// One entry in a notice's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    /// Unix seconds.
    pub at: u64,
    /// Where the matter stood from then on.
    pub status: NoticeStatus,
    /// What happened, in one line. Public.
    pub text: String,
}

/// One matter, and every token it covers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Notice {
    /// Its reference, and its anchor on a page: `a-z`, `0-9` and `-`.
    pub id: String,
    /// What it is about, in one line. Public.
    pub title: String,
    /// Every token it covers, ascending.
    pub tokens: Vec<u64>,
    /// What the tokens have in common, if it is a trait.
    #[serde(default, rename = "trait", skip_serializing_if = "Option::is_none")]
    pub shared: Option<SharedTrait>,
    /// Its history, oldest first; never empty.
    pub updates: Vec<Update>,
}

/// Where a notice stands, given the record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeStanding<'a> {
    UnderReview,
    Changing,
    /// Approved; this many of its tokens are corrected on chain so far.
    Ready {
        corrected: usize,
    },
    NoChange,
    /// Every token is corrected; the `setBaseURI` that corrected the last.
    Corrected(&'a BaseUri),
}

impl Notice {
    pub fn covers(&self, token: u64) -> bool {
        self.tokens.binary_search(&token).is_ok()
    }

    /// The newest entry in its history; `None` only for a notice [`check`](Self::check) refuses.
    pub fn latest(&self) -> Option<&Update> {
        self.updates.last()
    }

    /// Where it stands. A token counts as corrected only by a correction made
    /// since the new art was approved: one made for another fault before that
    /// says nothing about this matter.
    pub fn standing<'a>(&self, record: &'a Record) -> NoticeStanding<'a> {
        match self.latest().map(|update| update.status) {
            None | Some(NoticeStatus::UnderReview) => return NoticeStanding::UnderReview,
            Some(NoticeStatus::Changing) => return NoticeStanding::Changing,
            Some(NoticeStatus::NoChange) => return NoticeStanding::NoChange,
            Some(NoticeStatus::Ready) => {}
        }
        // Approval is the first of the closing run of `ready`s: a remark added after
        // the correction must not undo it.
        let approved_at = self
            .updates
            .iter()
            .rev()
            .take_while(|update| update.status == NoticeStatus::Ready)
            .last()
            .map_or(u64::MAX, |update| update.at);
        let fixes: Vec<&BaseUri> = self
            .tokens
            .iter()
            .filter_map(|token| {
                record.base_uris.iter().find(|set| {
                    set.block.timestamp >= approved_at
                        && matches!(&set.why, Why::Correction(fix) if fix.token == *token)
                })
            })
            .collect();
        match fixes.iter().max_by_key(|set| set.block.number) {
            Some(last) if fixes.len() == self.tokens.len() => NoticeStanding::Corrected(last),
            _ => NoticeStanding::Ready {
                corrected: fixes.len(),
            },
        }
    }

    /// Refuses a notice that covers nothing, names a token outside the
    /// collection, says nothing, or whose history is out of order.
    pub fn check(&self, collection: &Collection) -> Result<()> {
        let bad = |why: &str| Err(Error::Invalid(format!("notice `{}`: {why}", self.id)));
        let id_ok = !self.id.is_empty()
            && self.id.len() <= MAX_ID
            && self
                .id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !id_ok {
            return bad("the id must be 1 to 64 of a-z, 0-9 and -");
        }
        if !is_line(&self.title) {
            return bad("the title must be one line of 1 to 400 characters");
        }
        if let Some(shared) = &self.shared
            && !(is_line(&shared.name) && is_line(&shared.value))
        {
            return bad("the trait needs a name and a value");
        }
        if self.tokens.is_empty() {
            return bad("it covers no token");
        }
        if !self.tokens.is_sorted_by(|a, b| a < b) {
            return bad("its tokens must ascend, each once");
        }
        let first = u64::from(collection.first);
        let all = first..first + u64::from(collection.supply);
        if let Some(token) = self.tokens.iter().find(|token| !all.contains(token)) {
            return bad(&format!("{token} is not a token of this collection"));
        }
        if self.updates.is_empty() {
            return bad("it has no history");
        }
        if !self.updates.iter().all(|update| is_line(&update.text)) {
            return bad("each update must be one line of 1 to 400 characters");
        }
        if !self.updates.is_sorted_by_key(|update| update.at) {
            return bad("its updates are out of order");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::issues::tests::record;

    fn update(at: u64, status: NoticeStatus) -> Update {
        Update {
            at,
            status,
            text: "What happened".into(),
        }
    }

    fn notice(updates: Vec<Update>) -> Notice {
        Notice {
            id: "a-shared-trait".into(),
            title: "A trait is under review".into(),
            tokens: vec![3, 5],
            shared: Some(SharedTrait {
                name: "Hat".into(),
                value: "Cone".into(),
            }),
            updates,
        }
    }

    #[test]
    fn a_notice_is_corrected_when_every_token_is() {
        use NoticeStatus::{Changing, Ready, UnderReview};
        let ready = notice(vec![
            update(100, UnderReview),
            update(150, Changing),
            update(200, Ready),
        ]);
        let corrected = |count| NoticeStanding::Ready { corrected: count };
        assert_eq!(ready.standing(&record(&[])), corrected(0));
        assert_eq!(ready.standing(&record(&[(3, 300)])), corrected(1));
        assert_eq!(
            ready.standing(&record(&[(3, 160), (5, 300)])),
            corrected(1),
            "a correction before the approval was for something else"
        );
        let done = record(&[(3, 300), (5, 400)]);
        assert!(matches!(
            ready.standing(&done),
            NoticeStanding::Corrected(set) if set.block.timestamp == 400
        ));

        let mut remarked = ready.clone();
        remarked.updates.push(update(500, Ready));
        assert!(
            matches!(remarked.standing(&done), NoticeStanding::Corrected(_)),
            "a remark afterwards does not undo it"
        );
        let mut reopened = ready;
        reopened.updates.push(update(500, UnderReview));
        assert_eq!(reopened.standing(&done), NoticeStanding::UnderReview);
    }

    #[test]
    fn a_notice_that_does_not_hold_together_is_refused() {
        let collection = record(&[]).collection;
        let good = notice(vec![update(100, NoticeStatus::UnderReview)]);
        good.check(&collection).unwrap();
        type Case = (&'static str, fn(&mut Notice));
        let cases: [Case; 8] = [
            ("an id that is no anchor", |n| n.id = "Not An Id".into()),
            ("no title", |n| n.title = " ".into()),
            ("no tokens", |n| n.tokens.clear()),
            ("a token twice", |n| n.tokens = vec![3, 3]),
            ("no such token", |n| n.tokens = vec![3, 11]),
            ("no history", |n| n.updates.clear()),
            ("an empty update", |n| n.updates[0].text.clear()),
            ("history out of order", |n| {
                n.updates.push(update(99, NoticeStatus::NoChange))
            }),
        ];
        for (why, edit) in cases {
            let mut broken = good.clone();
            edit(&mut broken);
            assert!(broken.check(&collection).is_err(), "{why}");
        }
    }

    #[test]
    fn a_status_is_named_as_it_is_written() {
        for status in NoticeStatus::ALL {
            let written = serde_json::to_string(&status).unwrap();
            assert_eq!(written, format!("\"{}\"", status.name()));
            assert_eq!(status.name().parse(), Ok(status));
        }
    }
}
