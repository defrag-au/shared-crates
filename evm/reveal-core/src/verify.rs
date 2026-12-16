//! The verifier: every check a collector can run, from published files and
//! chain reads. It reads nothing itself; callers fetch, this judges.

use evm_core::Address;

use crate::{
    ChangeKind, Changelog, CommitLine, Hash32, ImageList, MIN_DELAY_SECS, Manifest, TokenMap,
};

/// A block as the chain reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Block {
    pub number: u64,
    pub timestamp: u64,
    pub hash: Hash32,
}

/// Everything a reveal publishes, plus what the chain says about it.
#[derive(Debug, Clone)]
pub struct Published<'a> {
    /// The contract's owner, and its `provenanceHash()`.
    pub owner: &'a Address,
    pub contract_provenance: Hash32,
    /// The commit transaction: sender, recipient, value in wei, its data as
    /// UTF-8, and the block it landed in.
    pub commit_from: &'a Address,
    pub commit_to: &'a Address,
    pub commit_value: u128,
    pub commit_text: &'a str,
    pub commit_block: Block,
    /// The target block, and whether the chain reports it final.
    pub target: Option<Block>,
    pub target_final: bool,
    /// The files, as published.
    pub manifest_v1: &'a [u8],
    pub manifest_v2: &'a [u8],
    pub changelog: &'a [u8],
    pub images: &'a [u8],
    pub token_map: Option<&'a [u8]>,
}

/// One check's outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: &'static str,
    pub passed: bool,
    pub detail: String,
}

/// Every check, in the order the reveal happened.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub checks: Vec<Check>,
    /// The changelog's rows by kind, for the record's headline.
    pub pending: usize,
    pub fixes: usize,
}

impl Report {
    pub fn passed(&self) -> bool {
        !self.checks.is_empty() && self.checks.iter().all(|c| c.passed)
    }

    fn check(&mut self, name: &'static str, passed: bool, detail: impl Into<String>) {
        self.checks.push(Check {
            name,
            passed,
            detail: detail.into(),
        });
    }
}

/// Runs every check it can. A check that cannot run because an earlier input
/// failed to parse is reported failed with the reason, never skipped silently.
pub fn verify(p: &Published) -> Report {
    let mut r = Report::default();

    let commit = match CommitLine::parse(p.commit_text) {
        Ok(c) => {
            r.check("commit line", true, c.to_string());
            c
        }
        Err(e) => {
            r.check("commit line", false, e.to_string());
            return r;
        }
    };

    let self_tx = p.commit_from == p.owner && p.commit_to == p.owner && p.commit_value == 0;
    r.check(
        "commit sent by the owner to itself",
        self_tx,
        format!(
            "from {} to {} value {} (owner {})",
            p.commit_from, p.commit_to, p.commit_value, p.owner
        ),
    );
    r.check(
        "commit's provenance is the contract's",
        commit.provenance == p.contract_provenance,
        format!(
            "line {} · contract {}",
            commit.provenance, p.contract_provenance
        ),
    );

    let v1 = manifest(
        &mut r,
        "manifest v1",
        p.manifest_v1,
        commit.provenance,
        commit.supply,
    );
    let v2 = manifest(
        &mut r,
        "manifest v2",
        p.manifest_v2,
        commit.final_manifest,
        commit.supply,
    );

    match Changelog::parse(p.changelog) {
        Ok(log) => {
            r.pending = log
                .changes
                .iter()
                .filter(|c| c.kind == ChangeKind::Pending)
                .count();
            r.fixes = log.changes.len() - r.pending;
            let hash = crate::sha256(p.changelog);
            r.check(
                "changelog is the committed one",
                hash == commit.changelog && log.changes.len() == commit.changes as usize,
                format!(
                    "{} rows, {hash} · line says {} rows, {}",
                    log.changes.len(),
                    commit.changes,
                    commit.changelog
                ),
            );
            if let (Some(v1), Some(v2)) = (&v1, &v2) {
                match Changelog::diff(v1, v2) {
                    Ok(diff) => {
                        let listed: Vec<(u32, Hash32, Hash32)> = log
                            .changes
                            .iter()
                            .map(|c| (c.source_id, c.old, c.new))
                            .collect();
                        let actual: Vec<(u32, Hash32, Hash32)> =
                            diff.iter().map(|c| (c.source_id, c.old, c.new)).collect();
                        r.check(
                            "changelog lists exactly what changed",
                            listed == actual,
                            format!(
                                "{} listed, {} differ between v1 and v2",
                                listed.len(),
                                actual.len()
                            ),
                        );
                    }
                    Err(e) => r.check("changelog lists exactly what changed", false, e.to_string()),
                }
            } else {
                r.check(
                    "changelog lists exactly what changed",
                    false,
                    "a manifest did not read",
                );
            }
        }
        Err(e) => r.check("changelog is the committed one", false, e.to_string()),
    }

    let images = match ImageList::parse(p.images) {
        Ok(list) => {
            r.check(
                "image list is the committed one",
                list.hash() == commit.images && list.len() == commit.supply,
                format!(
                    "{} images, {} animations, {} · line says {}",
                    list.len(),
                    list.animations().len(),
                    list.hash(),
                    commit.images
                ),
            );
            Some(list)
        }
        Err(e) => {
            r.check("image list is the committed one", false, e.to_string());
            None
        }
    };

    let Some(target) = p.target else {
        r.check(
            "target block",
            false,
            format!("block {} is not available yet", commit.block),
        );
        return r;
    };
    let delay = target.timestamp.saturating_sub(p.commit_block.timestamp);
    r.check(
        "target block came after the commit",
        target.number == commit.block
            && target.number > p.commit_block.number
            && delay >= MIN_DELAY_SECS,
        format!(
            "commit in {} · target {} mined {delay}s later (at least {MIN_DELAY_SECS}s required)",
            p.commit_block.number, target.number
        ),
    );
    r.check(
        "target block is final",
        p.target_final,
        if p.target_final {
            "final".to_owned()
        } else {
            "not yet final: the seed must wait".to_owned()
        },
    );

    let drawn = TokenMap::draw(&commit, &target.hash);
    match (p.token_map, images) {
        (Some(bytes), Some(images)) => match TokenMap::parse(bytes) {
            Ok((map, shown)) => {
                let images_match = map
                    .sources
                    .iter()
                    .zip(&shown)
                    .all(|(&s, image)| images.image(s) == Some(*image));
                r.check(
                    "token map is the draw",
                    map == drawn && images_match,
                    format!(
                        "{} tokens from {} · {}",
                        map.sources.len(),
                        map.first,
                        if map == drawn {
                            "same order as the draw"
                        } else {
                            "DIFFERS from the draw"
                        }
                    ),
                );
            }
            Err(e) => r.check("token map is the draw", false, e.to_string()),
        },
        (None, _) => r.check("token map is the draw", false, "no token map published"),
        (_, None) => r.check(
            "token map is the draw",
            false,
            "the image list did not read",
        ),
    }
    r
}

fn manifest(
    r: &mut Report,
    name: &'static str,
    bytes: &[u8],
    expected: Hash32,
    supply: u32,
) -> Option<Manifest> {
    match Manifest::parse(bytes) {
        Ok(m) => {
            r.check(
                name,
                m.hash() == expected && m.len() == supply,
                format!(
                    "{} sources, {} · line says {expected}, {supply}",
                    m.len(),
                    m.hash()
                ),
            );
            Some(m)
        }
        Err(e) => {
            r.check(name, false, e.to_string());
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sha256;

    const V1: &str = "source_id\tt\tv\n1\tA\tx\n2\tA\ty\n3\tA\tz\n";
    const V2: &str = "source_id\tt\tv\n1\tA\tx\n2\tA\tY\n3\tA\tz\n";

    struct Fixture {
        owner: Address,
        changelog: String,
        images: String,
        commit: CommitLine,
        target: Block,
        token_map: String,
    }

    fn fixture() -> Fixture {
        let owner = Address::parse("0x7b9a5c8113f85d2d4070706c31c421b485aa97ea").unwrap();
        let v1 = Manifest::parse(V1.as_bytes()).unwrap();
        let v2 = Manifest::parse(V2.as_bytes()).unwrap();
        let mut changes = Changelog::diff(&v1, &v2).unwrap();
        changes[0].reason = "value corrected".into();
        let log = Changelog { changes };
        let changelog = log.render().unwrap();
        let image_hashes: Vec<Hash32> = (1..=3u8).map(|b| sha256(&[b])).collect();
        let images = ImageList::render(&image_hashes);
        let commit = CommitLine {
            chain: 4663,
            contract: Address::parse("0x09d540a877a1bd07e4808e54e9de33e634cd5119").unwrap(),
            supply: 3,
            first: 1,
            provenance: v1.hash(),
            final_manifest: v2.hash(),
            changes: 1,
            changelog: sha256(changelog.as_bytes()),
            images: sha256(images.as_bytes()),
            block: 50_000,
        };
        let target = Block {
            number: 50_000,
            timestamp: 10_000 + MIN_DELAY_SECS,
            hash: sha256(b"target block"),
        };
        let list = ImageList::parse(images.as_bytes()).unwrap();
        let token_map = TokenMap::draw(&commit, &target.hash).render(&list).unwrap();
        Fixture {
            owner,
            changelog,
            images,
            commit,
            target,
            token_map,
        }
    }

    fn published<'a>(f: &'a Fixture, text: &'a str) -> Published<'a> {
        Published {
            owner: &f.owner,
            contract_provenance: f.commit.provenance,
            commit_from: &f.owner,
            commit_to: &f.owner,
            commit_value: 0,
            commit_text: text,
            commit_block: Block {
                number: 10_000,
                timestamp: 10_000,
                hash: sha256(b"commit block"),
            },
            target: Some(f.target),
            target_final: true,
            manifest_v1: V1.as_bytes(),
            manifest_v2: V2.as_bytes(),
            changelog: f.changelog.as_bytes(),
            images: f.images.as_bytes(),
            token_map: Some(f.token_map.as_bytes()),
        }
    }

    fn failed(report: &Report) -> Vec<&'static str> {
        report
            .checks
            .iter()
            .filter(|c| !c.passed)
            .map(|c| c.name)
            .collect()
    }

    #[test]
    fn an_honest_reveal_passes_every_check() {
        let f = fixture();
        let text = f.commit.to_string();
        let report = verify(&published(&f, &text));
        assert!(report.passed(), "failed: {:?}", failed(&report));
        assert_eq!(report.checks.len(), 11);
        assert_eq!((report.pending, report.fixes), (0, 1));
    }

    #[test]
    fn each_kind_of_tampering_fails_its_own_check() {
        let f = fixture();
        let text = f.commit.to_string();

        let mut p = published(&f, &text);
        p.contract_provenance = sha256(b"something else");
        assert_eq!(
            failed(&verify(&p)),
            ["commit's provenance is the contract's"]
        );

        let stranger = Address::parse("0x0000000000000000000000000000000000000001").unwrap();
        let mut p = published(&f, &text);
        p.commit_from = &stranger;
        assert_eq!(failed(&verify(&p)), ["commit sent by the owner to itself"]);

        // A silent change: v2 differs from v1 in a slot the changelog omits.
        let silent = "source_id\tt\tv\n1\tA\tX\n2\tA\tY\n3\tA\tz\n";
        let mut commit = f.commit.clone();
        commit.final_manifest = sha256(silent.as_bytes());
        let silent_text = commit.to_string();
        let mut p = published(&f, &silent_text);
        p.manifest_v2 = silent.as_bytes();
        assert!(failed(&verify(&p)).contains(&"changelog lists exactly what changed"));

        // Art swapped after the commit.
        let mut p = published(&f, &text);
        let other_images = ImageList::render(&[sha256(b"x"), sha256(b"y"), sha256(b"z")]);
        p.images = other_images.as_bytes();
        let fails = failed(&verify(&p));
        assert!(fails.contains(&"image list is the committed one"));
        assert!(fails.contains(&"token map is the draw"));

        // A target block too soon after the commit.
        let mut p = published(&f, &text);
        p.commit_block.timestamp = f.target.timestamp - 60;
        assert_eq!(failed(&verify(&p)), ["target block came after the commit"]);

        // A token map that is not the draw: two tokens swapped.
        let (mut map, _) = TokenMap::parse(f.token_map.as_bytes()).unwrap();
        map.sources.swap(0, 1);
        let list = ImageList::parse(f.images.as_bytes()).unwrap();
        let swapped = map.render(&list).unwrap();
        let mut p = published(&f, &text);
        p.token_map = Some(swapped.as_bytes());
        assert_eq!(failed(&verify(&p)), ["token map is the draw"]);
    }

    #[test]
    fn a_reveal_in_progress_says_what_it_waits_for() {
        let f = fixture();
        let text = f.commit.to_string();
        let mut p = published(&f, &text);
        p.target = None;
        let report = verify(&p);
        assert!(!report.passed());
        assert_eq!(failed(&report), ["target block"]);

        let mut p = published(&f, &text);
        p.target_final = false;
        assert_eq!(failed(&verify(&p)), ["target block is final"]);
    }

    #[test]
    fn an_unreadable_commit_line_stops_the_checks() {
        let f = fixture();
        let report = verify(&published(&f, "not a commit"));
        assert_eq!(failed(&report), ["commit line"]);
        assert_eq!(report.checks.len(), 1);
    }
}
