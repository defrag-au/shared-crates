//! The commit line: the one transaction that fixes everything before the
//! randomness exists.

use std::fmt;

use evm_core::Address;

use crate::{Error, Hash32, Result};

/// The specification's version, and the commit line's first word.
pub const VERSION: &str = "reveal/v1";

/// The least time, in seconds, between the commit's block and the target
/// block. An hour leaves no one able to know the target's hash at commit time.
pub const MIN_DELAY_SECS: u64 = 3_600;

/// The commit transaction's data, field by field. Its text form
/// ([`fmt::Display`]) is byte-exact: the seed hashes it. In JSON it is that
/// text, read back through [`CommitLine::parse`], so a serialised line is
/// always the one the transaction carries and never a look-alike.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CommitLine {
    pub chain: u64,
    pub contract: Address,
    /// N: the sources, and the tokens.
    pub supply: u32,
    /// The first token id; tokens run `first..first + supply`.
    pub first: u32,
    /// `v1`: the manifest hash set on the contract before the mint.
    pub provenance: Hash32,
    /// `v2`: the final manifest's hash.
    pub final_manifest: Hash32,
    /// The changelog's row count.
    pub changes: u32,
    pub changelog: Hash32,
    /// The image list's hash: the final art.
    pub images: Hash32,
    /// The target block, whose hash seeds the shuffle.
    pub block: u64,
}

impl fmt::Display for CommitLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{VERSION} chain={} contract={} supply={} first={} provenance={} final={} changes={} changelog={} images={} block={}",
            self.chain,
            self.contract,
            self.supply,
            self.first,
            self.provenance,
            self.final_manifest,
            self.changes,
            self.changelog,
            self.images,
            self.block
        )
    }
}

impl TryFrom<String> for CommitLine {
    type Error = Error;

    fn try_from(text: String) -> Result<Self> {
        Self::parse(&text)
    }
}

impl From<CommitLine> for String {
    fn from(line: CommitLine) -> Self {
        line.to_string()
    }
}

impl CommitLine {
    /// Reads a commit line, accepting only the exact form [`fmt::Display`]
    /// writes: one parse, one meaning.
    pub fn parse(text: &str) -> Result<Self> {
        let bad = |why: &str| Error::Invalid(format!("commit line: {why}"));
        let mut words = text.split(' ');
        if words.next() != Some(VERSION) {
            return Err(bad(&format!("does not start with `{VERSION}`")));
        }
        let mut field = |key: &str| -> Result<&str> {
            let word = words.next().ok_or_else(|| bad(&format!("no `{key}=`")))?;
            word.strip_prefix(key)
                .and_then(|w| w.strip_prefix('='))
                .ok_or_else(|| bad(&format!("expected `{key}=`, found `{word}`")))
        };
        let number = |key: &str, text: &str| -> Result<u64> {
            let canonical = text == "0"
                || (!text.is_empty()
                    && !text.starts_with('0')
                    && text.bytes().all(|b| b.is_ascii_digit()));
            canonical
                .then(|| text.parse::<u64>().ok())
                .flatten()
                .ok_or_else(|| bad(&format!("`{key}={text}` is not a decimal number")))
        };
        let small = |key: &str, text: &str| -> Result<u32> {
            u32::try_from(number(key, text)?).map_err(|_| bad(&format!("`{key}` is too large")))
        };
        let hash =
            |key: &str, text: &str| Hash32::parse(text).map_err(|e| bad(&format!("`{key}`: {e}")));

        let chain = number("chain", field("chain")?)?;
        let contract_text = field("contract")?;
        let contract = Address::parse(contract_text).map_err(|e| bad(&format!("contract: {e}")))?;
        let line = Self {
            chain,
            contract,
            supply: small("supply", field("supply")?)?,
            first: small("first", field("first")?)?,
            provenance: hash("provenance", field("provenance")?)?,
            final_manifest: hash("final", field("final")?)?,
            changes: small("changes", field("changes")?)?,
            changelog: hash("changelog", field("changelog")?)?,
            images: hash("images", field("images")?)?,
            block: number("block", field("block")?)?,
        };
        if words.next().is_some() {
            return Err(bad("words after `block=`"));
        }
        if line.to_string() != text {
            return Err(bad("not in canonical form (case, spacing or padding)"));
        }
        if line.supply == 0 {
            return Err(bad("supply is 0"));
        }
        Ok(line)
    }

    /// The tokens, `first..first + supply`.
    pub fn tokens(&self) -> std::ops::Range<u64> {
        let first = u64::from(self.first);
        first..first + u64::from(self.supply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sha256;

    fn line() -> CommitLine {
        CommitLine {
            chain: 4663,
            contract: Address::parse("0x09d540a877a1bd07e4808e54e9de33e634cd5119").unwrap(),
            supply: 6000,
            first: 1,
            provenance: sha256(b"v1"),
            final_manifest: sha256(b"v2"),
            changes: 3,
            changelog: sha256(b"changes"),
            images: sha256(b"images"),
            block: 137_000_000,
        }
    }

    #[test]
    fn the_line_reads_as_written() {
        let text = line().to_string();
        assert!(text.starts_with(
            "reveal/v1 chain=4663 contract=0x09d540a877a1bd07e4808e54e9de33e634cd5119 supply=6000 first=1 provenance=0x"
        ));
        assert!(text.ends_with(" block=137000000"));
        assert_eq!(CommitLine::parse(&text).unwrap(), line());
    }

    #[test]
    fn only_the_canonical_form_parses() {
        let text = line().to_string();
        let variants = [
            text.replace("reveal/v1", "reveal/v2"),
            text.replace("chain=4663", "chain=04663"),
            text.replace(" supply", "  supply"),
            format!("{text} "),
            format!("{text}\n"),
            text.replace(
                "0x09d540a877a1bd07e4808e54e9de33e634cd5119",
                "0x09D540A877A1BD07E4808E54E9DE33E634CD5119",
            ),
            text.replace(" first=1", ""),
            text.replace("supply=6000 first=1", "first=1 supply=6000"),
            format!("{text} extra=1"),
            text.replace("supply=6000", "supply=0"),
        ];
        for v in variants {
            assert!(CommitLine::parse(&v).is_err(), "accepted: {v}");
        }
    }

    #[test]
    fn tokens_run_from_first() {
        assert_eq!(line().tokens(), 1..6001);
    }
}
