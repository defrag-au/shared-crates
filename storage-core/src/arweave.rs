//! Arweave: content addressed by its upload's id.

use std::fmt;

use crate::{Error, Result};

/// An Arweave transaction (or bundled data item) id: 43 characters of
/// unpadded base64url, the encoding of 32 bytes.
///
/// Unlike a [`crate::Cid`] it is not worked out from the content — it is the
/// hash of the uploader's signature — so it cannot be re-derived from the
/// bytes. What is fetched from it is checked by the content's own hash.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ArweaveId(String);

impl ArweaveId {
    pub fn parse(text: &str) -> Result<Self> {
        let base64url = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
        if text.len() == 43 && text.bytes().all(base64url) {
            Ok(Self(text.to_string()))
        } else {
            Err(Error(format!(
                "`{text}` is not an Arweave id (43 characters of base64url)"
            )))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ArweaveId {
    type Error = Error;

    fn try_from(text: String) -> Result<Self> {
        Self::parse(&text)
    }
}

impl From<ArweaveId> for String {
    fn from(id: ArweaveId) -> Self {
        id.0
    }
}

impl fmt::Display for ArweaveId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shape only: 43 base64url characters, made up. No real upload has it.
    const AR_SHAPE: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJ0123-_Z";

    #[test]
    fn only_43_base64url_characters_parse() {
        assert_eq!(ArweaveId::parse(AR_SHAPE).unwrap().as_str(), AR_SHAPE);
        for bad in [
            &AR_SHAPE[..42],
            &format!("{AR_SHAPE}A"),
            &format!("{}=", &AR_SHAPE[..42]),
            &format!("{}+", &AR_SHAPE[..42]),
            &format!("{}/", &AR_SHAPE[..42]),
            "",
        ] {
            assert!(ArweaveId::parse(bad).is_err(), "accepted: {bad}");
        }
    }
}
