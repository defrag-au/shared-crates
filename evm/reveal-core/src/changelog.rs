//! The changelog: every source that changed between the manifest committed
//! before the mint (`v1`) and the final one (`v2`).

use crate::manifest::{format_error, lines, source_id};
use crate::{Error, Hash32, Manifest, Result, sha256};

pub const CHANGELOG_HEADER: &str = "source_id,old_sha256,new_sha256,kind,reason";

/// Why a source changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// Its art arrived: the slot was known to be unfinished when `v1` was set.
    Pending,
    /// Anything else: a clash found, a trait corrected. Reported apart.
    Fix,
}

impl ChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ChangeKind::Pending => "pending",
            ChangeKind::Fix => "fix",
        }
    }
}

/// One changed source: its slot digest in `v1` and in `v2`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub source_id: u32,
    pub old: Hash32,
    pub new: Hash32,
    pub kind: ChangeKind,
    /// Free text: commas allowed, no line break.
    pub reason: String,
}

/// `changes.csv`: UTF-8, `\n`, a final newline, the header, then one row per
/// changed source in ascending order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changelog {
    pub changes: Vec<Change>,
}

impl Changelog {
    /// The sources whose rows differ between `v1` and `v2`, each still to be
    /// given its kind and reason (returned as `Fix` with no reason).
    pub fn diff(v1: &Manifest, v2: &Manifest) -> Result<Vec<Change>> {
        if v1.len() != v2.len() {
            return Err(Error::Invalid(format!(
                "the manifests hold {} and {} sources; a changelog cannot add or drop one",
                v1.len(),
                v2.len()
            )));
        }
        Ok((1..=v1.len())
            .filter_map(|id| {
                let old = v1.slot_digest(id)?;
                let new = v2.slot_digest(id)?;
                (old != new).then(|| Change {
                    source_id: id,
                    old,
                    new,
                    kind: ChangeKind::Fix,
                    reason: String::new(),
                })
            })
            .collect())
    }

    /// The exact bytes whose hash goes in the commit line. Refuses a reason
    /// with a line break, and rows out of order.
    pub fn render(&self) -> Result<String> {
        let mut out = format!("{CHANGELOG_HEADER}\n");
        let mut last = 0;
        for c in &self.changes {
            if c.source_id <= last {
                return Err(Error::Invalid(format!(
                    "changelog rows must ascend: {} after {last}",
                    c.source_id
                )));
            }
            if c.reason.contains(['\n', '\r']) {
                return Err(Error::Invalid(format!(
                    "source {}'s reason holds a line break",
                    c.source_id
                )));
            }
            last = c.source_id;
            out.push_str(&format!(
                "{},{},{},{},{}\n",
                c.source_id,
                c.old.bare(),
                c.new.bare(),
                c.kind.as_str(),
                c.reason
            ));
        }
        Ok(out)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let what = "changelog";
        let lines = lines(what, bytes)?;
        let (header, rows) = lines
            .split_first()
            .ok_or_else(|| format_error(what, 1, "the file is empty"))?;
        if *header != CHANGELOG_HEADER {
            return Err(format_error(
                what,
                1,
                &format!("the header is not `{CHANGELOG_HEADER}`"),
            ));
        }
        let mut changes = Vec::with_capacity(rows.len());
        let mut last = 0;
        for (i, row) in rows.iter().enumerate() {
            let line = i + 2;
            let mut fields = row.splitn(5, ',');
            let mut next = |name: &str| {
                fields
                    .next()
                    .ok_or_else(|| format_error(what, line, &format!("no {name}")))
            };
            let id = source_id(what, line, next("source_id")?)?;
            let hash = |text: &str| {
                Hash32::parse_bare(text).map_err(|e| format_error(what, line, &e.to_string()))
            };
            let old = hash(next("old_sha256")?)?;
            let new = hash(next("new_sha256")?)?;
            let kind = match next("kind")? {
                "pending" => ChangeKind::Pending,
                "fix" => ChangeKind::Fix,
                other => return Err(format_error(what, line, &format!("kind `{other}`"))),
            };
            let reason = next("reason")?.to_owned();
            if id <= last {
                return Err(format_error(
                    what,
                    line,
                    &format!("source {id} does not ascend"),
                ));
            }
            if old == new {
                return Err(format_error(what, line, "old and new are the same"));
            }
            last = id;
            changes.push(Change {
                source_id: id,
                old,
                new,
                kind,
                reason,
            });
        }
        Ok(Self { changes })
    }

    /// `sha256` of the rendered bytes.
    pub fn hash(&self) -> Result<Hash32> {
        Ok(sha256(self.render()?.as_bytes()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(text: &str) -> Manifest {
        Manifest::parse(text.as_bytes()).unwrap()
    }

    #[test]
    fn the_diff_lists_exactly_the_changed_sources() {
        let v1 = manifest("source_id\tt\tv\n1\tA\tx\n2\tA\ty\n3\tA\tz\n");
        let v2 = manifest("source_id\tt\tv\n1\tA\tx\n2\tA\tY\n2\tB\tnew\n3\tA\tz\n");
        let changes = Changelog::diff(&v1, &v2).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].source_id, 2);
        assert_eq!(changes[0].old, sha256(b"2\tA\ty\n"));
        assert_eq!(changes[0].new, sha256(b"2\tA\tY\n2\tB\tnew\n"));

        let shorter = manifest("source_id\tt\tv\n1\tA\tx\n");
        assert!(Changelog::diff(&v1, &shorter).is_err());
    }

    #[test]
    fn a_changelog_round_trips_with_commas_in_the_reason() {
        let log = Changelog {
            changes: vec![
                Change {
                    source_id: 7,
                    old: sha256(b"a"),
                    new: sha256(b"b"),
                    kind: ChangeKind::Fix,
                    reason: "jacket clashed with the helmet, swapped helmet".into(),
                },
                Change {
                    source_id: 31,
                    old: sha256(b"c"),
                    new: sha256(b"d"),
                    kind: ChangeKind::Pending,
                    reason: "1/1 delivered".into(),
                },
            ],
        };
        let text = log.render().unwrap();
        assert!(text.starts_with("source_id,old_sha256,new_sha256,kind,reason\n7,"));
        assert_eq!(Changelog::parse(text.as_bytes()).unwrap(), log);
        assert_eq!(log.hash().unwrap(), sha256(text.as_bytes()));
    }

    #[test]
    fn an_empty_changelog_is_the_header_alone() {
        let log = Changelog { changes: vec![] };
        assert_eq!(log.render().unwrap(), format!("{CHANGELOG_HEADER}\n"));
        assert_eq!(
            Changelog::parse(log.render().unwrap().as_bytes()).unwrap(),
            log
        );
    }

    #[test]
    fn a_changelog_refuses_disorder_and_non_changes() {
        let row = |id: u32, old: &[u8], new: &[u8]| {
            format!("{id},{},{},fix,r\n", sha256(old).bare(), sha256(new).bare())
        };
        let head = format!("{CHANGELOG_HEADER}\n");
        let out_of_order = format!("{head}{}{}", row(5, b"a", b"b"), row(3, b"a", b"b"));
        let unchanged = format!("{head}{}", row(5, b"a", b"a"));
        let bad_kind = format!(
            "{head}5,{},{},maybe,r\n",
            sha256(b"a").bare(),
            sha256(b"b").bare()
        );
        for text in [out_of_order, unchanged, bad_kind] {
            assert!(
                Changelog::parse(text.as_bytes()).is_err(),
                "accepted:\n{text}"
            );
        }
        let line_break = Changelog {
            changes: vec![Change {
                source_id: 1,
                old: sha256(b"a"),
                new: sha256(b"b"),
                kind: ChangeKind::Fix,
                reason: "two\nlines".into(),
            }],
        };
        assert!(line_break.render().is_err());
    }
}
