use std::fmt;

use sha2::{Digest, Sha256};

use crate::{Error, Result};

/// A 32-byte hash, written `0x` + 64 lower-case hex digits — in JSON too.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(try_from = "String", into = "String")]
pub struct Hash32(pub [u8; 32]);

impl TryFrom<String> for Hash32 {
    type Error = Error;

    fn try_from(text: String) -> Result<Self> {
        Self::parse(&text)
    }
}

impl From<Hash32> for String {
    fn from(hash: Hash32) -> Self {
        hash.to_string()
    }
}

impl Hash32 {
    /// Reads `0x` + 64 hex digits (either case). Without the `0x` it is
    /// refused: the published forms always carry it.
    pub fn parse(text: &str) -> Result<Self> {
        let bad = || Error::Invalid(format!("`{text}` is not 0x + 64 hex digits"));
        let digits = text.strip_prefix("0x").ok_or_else(bad)?;
        if digits.len() != 64 {
            return Err(bad());
        }
        let bytes = evm_core::hex::decode(text).map_err(|_| bad())?;
        Ok(Self(bytes.try_into().map_err(|_| bad())?))
    }

    /// Reads 64 hex digits with no prefix, as a CSV or TSV cell holds them.
    pub fn parse_bare(text: &str) -> Result<Self> {
        if text.starts_with("0x") || text.bytes().any(|b| b.is_ascii_uppercase()) {
            return Err(Error::Invalid(format!(
                "`{text}` should be 64 lower-case hex digits with no 0x"
            )));
        }
        Self::parse(&format!("0x{text}"))
    }

    /// The 64 digits with no prefix.
    pub fn bare(&self) -> String {
        evm_core::hex::encode(&self.0)
    }
}

impl fmt::Display for Hash32 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "0x{}", self.bare())
    }
}

/// `sha256` of `bytes`.
pub fn sha256(bytes: &[u8]) -> Hash32 {
    Hash32(Sha256::digest(bytes).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FIPS 180-2's "abc" example.
    #[test]
    fn sha256_is_the_standard_one() {
        assert_eq!(
            sha256(b"abc").to_string(),
            "0xba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn hashes_parse_in_their_published_forms_only() {
        let h = sha256(b"abc");
        assert_eq!(Hash32::parse(&h.to_string()).unwrap(), h);
        assert_eq!(Hash32::parse_bare(&h.bare()).unwrap(), h);
        assert!(Hash32::parse(&h.bare()).is_err(), "no 0x");
        assert!(Hash32::parse_bare(&h.to_string()).is_err(), "0x in a cell");
        assert!(Hash32::parse_bare(&h.bare().to_uppercase()).is_err());
        assert!(Hash32::parse("0x1234").is_err());
    }
}
