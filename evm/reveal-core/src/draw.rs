//! The seed and the shuffle.

use crate::manifest::{format_error, lines};
use crate::{CommitLine, Error, Hash32, ImageList, Result, sha256};

pub const TOKEN_MAP_HEADER: &str = "token_id\tsource_id\timage_sha256";

/// `sha256(commit line bytes ‖ 0x00 ‖ target block hash)`.
pub fn seed(commit: &CommitLine, block_hash: &Hash32) -> Hash32 {
    let mut bytes = commit.to_string().into_bytes();
    bytes.push(0);
    bytes.extend_from_slice(&block_hash.0);
    sha256(&bytes)
}

/// The stream of draws: `draw(k)` is the first 8 bytes of
/// `sha256(seed ‖ k as u64 big-endian)`, big-endian.
struct Draws {
    seed: Hash32,
    k: u64,
}

impl Draws {
    fn next(&mut self) -> u64 {
        let mut bytes = [0u8; 40];
        bytes[..32].copy_from_slice(&self.seed.0);
        bytes[32..].copy_from_slice(&self.k.to_be_bytes());
        self.k += 1;
        let digest = sha256(&bytes).0;
        u64::from_be_bytes(digest[..8].try_into().expect("8 bytes"))
    }

    /// Uniform in `0..n`: draws at or above the largest multiple of `n` that
    /// fits in 2^64 are thrown away, so no remainder is favoured.
    fn uniform(&mut self, n: u64) -> u64 {
        let limit = (1u128 << 64) - ((1u128 << 64) % u128::from(n));
        loop {
            let x = self.next();
            if u128::from(x) < limit {
                return x % n;
            }
        }
    }
}

/// The source ids `1..=n` shuffled by Fisher–Yates: for `i` from `n − 1` down
/// to 1, swap `perm[i]` with `perm[uniform(i + 1)]`.
pub fn permutation(seed: &Hash32, n: u32) -> Vec<u32> {
    let mut perm: Vec<u32> = (1..=n).collect();
    let mut draws = Draws { seed: *seed, k: 0 };
    for i in (1..perm.len()).rev() {
        let j = draws.uniform(i as u64 + 1) as usize;
        perm.swap(i, j);
    }
    perm
}

/// Which source each token shows: token `first + i` shows `sources[i]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenMap {
    pub first: u32,
    pub sources: Vec<u32>,
}

impl TokenMap {
    /// The map a commit line and its target block's hash produce.
    pub fn draw(commit: &CommitLine, block_hash: &Hash32) -> Self {
        Self {
            first: commit.first,
            sources: permutation(&seed(commit, block_hash), commit.supply),
        }
    }

    /// The source token `token` shows.
    pub fn source(&self, token: u64) -> Option<u32> {
        let i = token.checked_sub(u64::from(self.first))?;
        self.sources.get(usize::try_from(i).ok()?).copied()
    }

    /// `token_map.tsv`: `token_id\tsource_id\timage_sha256`, by token.
    pub fn render(&self, images: &ImageList) -> Result<String> {
        let mut out = format!("{TOKEN_MAP_HEADER}\n");
        for (i, &source) in self.sources.iter().enumerate() {
            let image = images
                .image(source)
                .ok_or_else(|| Error::Invalid(format!("the image list has no source {source}")))?;
            let token = u64::from(self.first) + i as u64;
            out.push_str(&format!("{token}\t{source}\t{}\n", image.bare()));
        }
        Ok(out)
    }

    /// Reads a published `token_map.tsv` back: tokens consecutive from the
    /// first row, each source once.
    pub fn parse(bytes: &[u8]) -> Result<(Self, Vec<Hash32>)> {
        let what = "token map";
        let lines = lines(what, bytes)?;
        let (header, rows) = lines
            .split_first()
            .ok_or_else(|| format_error(what, 1, "the file is empty"))?;
        if *header != TOKEN_MAP_HEADER {
            return Err(format_error(
                what,
                1,
                &format!("the header is not `{TOKEN_MAP_HEADER}`"),
            ));
        }
        let mut first = None;
        let mut sources = Vec::with_capacity(rows.len());
        let mut images = Vec::with_capacity(rows.len());
        for (i, row) in rows.iter().enumerate() {
            let line = i + 2;
            let fields: Vec<&str> = row.split('\t').collect();
            let [token, source, image] = fields.as_slice() else {
                return Err(format_error(what, line, "not three fields"));
            };
            let number = |text: &str| {
                let ok = text == "0" || (!text.starts_with('0') && !text.is_empty());
                ok.then(|| text.parse::<u32>().ok())
                    .flatten()
                    .ok_or_else(|| format_error(what, line, &format!("`{text}` is not a number")))
            };
            let token = number(token)?;
            let start = *first.get_or_insert(token);
            if u64::from(token) != u64::from(start) + i as u64 {
                return Err(format_error(what, line, "tokens are not consecutive"));
            }
            sources.push(number(source)?);
            images.push(
                Hash32::parse_bare(image).map_err(|e| format_error(what, line, &e.to_string()))?,
            );
        }
        let first = first.ok_or_else(|| format_error(what, 2, "no tokens"))?;
        Ok((Self { first, sources }, images))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use evm_core::Address;

    fn commit(supply: u32) -> CommitLine {
        CommitLine {
            chain: 4663,
            contract: Address::parse("0x09d540a877a1bd07e4808e54e9de33e634cd5119").unwrap(),
            supply,
            first: 1,
            provenance: sha256(b"v1"),
            final_manifest: sha256(b"v2"),
            changes: 0,
            changelog: sha256(b"source_id,old_sha256,new_sha256,kind,reason\n"),
            images: sha256(b"images"),
            block: 137_000_000,
        }
    }

    /// The published test vector. Its expected values were computed by a
    /// separate implementation of the specification text — bash with
    /// `sha256sum`, `xxd` and `bc` (2026-12-14) — not by this crate.
    #[test]
    fn the_test_vector_matches_an_independent_implementation() {
        let h = |c: u8| Hash32([c; 32]);
        let line = CommitLine {
            chain: 4663,
            contract: Address::parse("0x09d540a877a1bd07e4808e54e9de33e634cd5119").unwrap(),
            supply: 10,
            first: 1,
            provenance: h(0x11),
            final_manifest: h(0x22),
            changes: 0,
            changelog: h(0x33),
            images: h(0x44),
            block: 137_000_000,
        };
        let s = seed(&line, &h(0x55));
        assert_eq!(
            s.to_string(),
            "0xad646c7e4cafd45df68e56dd9af9abe059c2d8693b8bdf8671414b2f43645666"
        );
        assert_eq!(permutation(&s, 10), [9, 5, 4, 10, 1, 7, 8, 3, 2, 6]);
    }

    #[test]
    fn a_permutation_holds_every_source_once() {
        for n in [1, 2, 3, 10, 6000] {
            let mut perm = permutation(&sha256(b"seed"), n);
            assert_eq!(perm.len(), n as usize);
            perm.sort_unstable();
            assert_eq!(perm, (1..=n).collect::<Vec<_>>());
        }
    }

    #[test]
    fn the_shuffle_is_deterministic_and_seed_sensitive() {
        let a = permutation(&sha256(b"seed"), 6000);
        assert_eq!(a, permutation(&sha256(b"seed"), 6000));
        assert_ne!(a, permutation(&sha256(b"seeds"), 6000));
    }

    /// Every field of the commit line, the art included, feeds the seed.
    #[test]
    fn the_seed_binds_the_whole_commit_line() {
        let hash = sha256(b"block");
        let base = seed(&commit(10), &hash);
        let mut other = commit(10);
        other.images = sha256(b"other art");
        assert_ne!(seed(&other, &hash), base, "the art is in the seed");
        assert_ne!(seed(&commit(10), &sha256(b"other block")), base);
    }

    #[test]
    fn a_token_map_round_trips_and_looks_up_by_token() {
        let images: Vec<Hash32> = (1..=5u8).map(|b| sha256(&[b])).collect();
        let list = ImageList::parse(ImageList::render(&images).as_bytes()).unwrap();
        let map = TokenMap::draw(&commit(5), &sha256(b"block"));
        let text = map.render(&list).unwrap();
        let (back, shown) = TokenMap::parse(text.as_bytes()).unwrap();
        assert_eq!(back, map);
        for (i, source) in map.sources.iter().enumerate() {
            assert_eq!(map.source(1 + i as u64), Some(*source));
            assert_eq!(shown[i], images[*source as usize - 1]);
        }
        assert_eq!(map.source(0), None);
        assert_eq!(map.source(6), None);
    }
}
