//! Where published content lives, and how it is addressed.
//!
//! One crate for every kind of storage a drop publishes to, so a record can
//! say "this file is at these places" without caring which network each is:
//!
//! - [`ipfs`] — a [`Cid`], and [`ipfs::file_cid`], the CID `ipfs add` gives a
//!   file, worked out from its bytes alone. A CID is the content's own
//!   address: anyone can re-derive it.
//! - [`arweave`] — an [`ArweaveId`]. An Arweave id comes from the uploader's
//!   signature, not the content, so it cannot be re-derived from the bytes;
//!   what is fetched from it is checked by the content's own hash.
//! - [`Location`] — either, written as the URI a contract or a metadata file
//!   carries: `ipfs://<cid>` or `ar://<id>`.
//!
//! Pure: no node, no gateway, no I/O. Gateways are the reader's choice.

use std::fmt;

pub mod arweave;
pub mod ipfs;

pub use arweave::ArweaveId;
pub use ipfs::Cid;

/// Why a piece of text is not the address it claims to be.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Error(pub String);

pub type Result<T> = std::result::Result<T, Error>;

/// Where something can be fetched, written as its URI: `ipfs://<cid>` or
/// `ar://<id>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Location {
    Ipfs(Cid),
    Arweave(ArweaveId),
}

impl Location {
    pub fn parse(text: &str) -> Result<Self> {
        if let Some(cid) = text.strip_prefix("ipfs://") {
            Ok(Self::Ipfs(Cid::parse(cid)?))
        } else if let Some(id) = text.strip_prefix("ar://") {
            Ok(Self::Arweave(ArweaveId::parse(id)?))
        } else {
            Err(Error(format!(
                "`{text}` is neither `ipfs://<cid>` nor `ar://<id>`"
            )))
        }
    }

    /// The base URI a folder here is set on a contract as: the location with
    /// a trailing `/`, so `tokenURI(t)` is it followed by `t`.
    pub fn base_uri(&self) -> String {
        format!("{self}/")
    }
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ipfs(cid) => write!(f, "ipfs://{cid}"),
            Self::Arweave(id) => write!(f, "ar://{id}"),
        }
    }
}

impl TryFrom<String> for Location {
    type Error = Error;

    fn try_from(text: String) -> Result<Self> {
        Self::parse(&text)
    }
}

impl From<Location> for String {
    fn from(location: Location) -> Self {
        location.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `ipfs add` (kubo 0.43.1) gives "Hello, World!" — the
    /// `ipfs` module's pinned vectors.
    const CID_V1: &str = "bafkreig77vqcdozl2wyk6z3cscaj5q5fggi53aoh64fewkdiri3cdauyn4";
    const CID_V0: &str = "QmZoBFCYa4gJRYhpKuVWXon461apqQYKb7FUqS2h9HPM3e";
    /// Shape only: 43 base64url characters, made up. No real upload has it.
    const AR_SHAPE: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJ0123-_Z";

    #[test]
    fn locations_read_and_write_as_uris() {
        for text in [
            format!("ipfs://{CID_V1}"),
            format!("ipfs://{CID_V0}"),
            format!("ar://{AR_SHAPE}"),
        ] {
            let location = Location::parse(&text).unwrap();
            assert_eq!(location.to_string(), text);
            assert_eq!(location.base_uri(), format!("{text}/"));
        }
    }

    #[test]
    fn other_addresses_are_refused() {
        let refused = [
            format!("https://ipfs.io/ipfs/{CID_V1}"),
            format!("ipfs://{}", CID_V1.to_uppercase()),
            format!("ipfs://{}", &CID_V1[..58]),
            format!("ipfs://{CID_V1}/"),
            format!("ipfs://{}0", &CID_V0[..45]),
            format!("ar://{}", &AR_SHAPE[..42]),
            format!("ar://{}=", &AR_SHAPE[..42]),
            format!("ar://{CID_V1}"),
            "ipfs://".to_string(),
        ];
        for text in refused {
            assert!(Location::parse(&text).is_err(), "accepted: {text}");
        }
    }

    #[test]
    fn a_location_in_json_is_its_uri() {
        let location = Location::parse(&format!("ipfs://{CID_V1}")).unwrap();
        let json = serde_json::to_string(&location).unwrap();
        assert_eq!(json, format!("\"ipfs://{CID_V1}\""));
        assert_eq!(serde_json::from_str::<Location>(&json).unwrap(), location);
        assert!(serde_json::from_str::<Location>("\"ipfs://nope\"").is_err());
    }
}
