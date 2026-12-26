//! Which block a read is against.

use std::fmt;

use serde::de::{self, Deserializer, Visitor};
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};

use crate::hex::{self, HexError};

/// The block a call or a log query is evaluated against.
///
/// A number or one of the tags a node understands. `pending` is deliberately
/// absent: a pending block is not yet mined, so a read against it can see writes
/// that a reorg then undoes, which is the opposite of what a reconcile wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BlockTag {
    /// A specific height.
    Number(u64),
    /// The head of the chain.
    Latest,
    /// Genesis.
    Earliest,
    /// The newest block the node says cannot be reorganised away. On a rollup it is
    /// the node's statement that the batch holding it is settled on the parent chain —
    /// which beats a guessed confirmation count, where the node supports it.
    Finalized,
    /// The newest block the node considers safe from a reorg barring an attack on the
    /// consensus: weaker than [`BlockTag::Finalized`], fresher than it.
    Safe,
}

impl BlockTag {
    /// The `eth_getLogs` / `eth_call` wire value.
    pub fn as_wire(self) -> String {
        match self {
            Self::Number(height) => hex::quantity_string(height),
            Self::Latest => "latest".to_owned(),
            Self::Earliest => "earliest".to_owned(),
            Self::Finalized => "finalized".to_owned(),
            Self::Safe => "safe".to_owned(),
        }
    }

    /// The height, when the tag names one.
    pub fn height(self) -> Option<u64> {
        match self {
            Self::Number(height) => Some(height),
            Self::Latest | Self::Earliest | Self::Finalized | Self::Safe => None,
        }
    }
}

/// The parts of a block header that place it: its height, its identity, the block it
/// builds on, and its own clock.
///
/// The hash and the parent hash are what a follower checks a reorg against — a stored
/// hash that no longer matches the chain's at that height is a block the chain dropped.
/// Hashes are kept as the node's lowercase `0x` hex; nothing here computes one.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockHeader {
    /// The height.
    pub number: crate::hex::Quantity,
    /// The block's own hash.
    pub hash: String,
    /// The hash of the block before it.
    pub parent_hash: String,
    /// Unix seconds, the block's own.
    pub timestamp: crate::hex::Quantity,
}

impl BlockHeader {
    /// The height, as a number.
    pub fn height(&self) -> u64 {
        self.number.get()
    }

    /// The block's time, unix seconds.
    pub fn time(&self) -> u64 {
        self.timestamp.get()
    }
}

impl fmt::Display for BlockTag {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.as_wire())
    }
}

impl From<u64> for BlockTag {
    fn from(height: u64) -> Self {
        Self::Number(height)
    }
}

impl Serialize for BlockTag {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.as_wire())
    }
}

impl<'de> Deserialize<'de> for BlockTag {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct BlockTagVisitor;

        impl Visitor<'_> for BlockTagVisitor {
            type Value = BlockTag;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(
                    "a block number as a hex quantity, or \"latest\"/\"earliest\"/\"finalized\"/\"safe\"",
                )
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<BlockTag, E> {
                match value {
                    "latest" => Ok(BlockTag::Latest),
                    "earliest" => Ok(BlockTag::Earliest),
                    "finalized" => Ok(BlockTag::Finalized),
                    "safe" => Ok(BlockTag::Safe),
                    other => hex::quantity(other)
                        .map(BlockTag::Number)
                        .map_err(|error: HexError| de::Error::custom(error.to_string())),
                }
            }
        }

        deserializer.deserialize_str(BlockTagVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_writes_as_hex_or_as_a_name() {
        assert_eq!(BlockTag::Number(4663).as_wire(), "0x1237");
        assert_eq!(BlockTag::Latest.as_wire(), "latest");
        assert_eq!(BlockTag::Earliest.as_wire(), "earliest");
        assert_eq!(BlockTag::Finalized.as_wire(), "finalized");
        assert_eq!(BlockTag::Safe.as_wire(), "safe");
        assert_eq!(BlockTag::Finalized.height(), None);
    }

    #[test]
    fn a_tag_round_trips_through_its_wire_form() {
        for tag in [
            BlockTag::Number(0),
            BlockTag::Number(19_000_000),
            BlockTag::Latest,
            BlockTag::Earliest,
            BlockTag::Finalized,
            BlockTag::Safe,
        ] {
            let json = serde_json::to_string(&tag).unwrap();
            assert_eq!(serde_json::from_str::<BlockTag>(&json).unwrap(), tag);
        }
    }

    #[test]
    fn a_tag_reads_from_a_bare_json_string() {
        assert_eq!(
            serde_json::from_str::<BlockTag>("\"0x1237\"").unwrap(),
            BlockTag::Number(4663)
        );
        assert_eq!(
            serde_json::from_str::<BlockTag>("\"latest\"").unwrap(),
            BlockTag::Latest
        );
    }

    #[test]
    fn a_header_reads_from_a_full_block_answer() {
        // The shape `eth_getBlockByNumber(n, false)` answers with, trimmed: the
        // fields not modelled are ignored.
        let header: BlockHeader = serde_json::from_str(
            r#"{"number":"0x82b92be","hash":"0xaa","parentHash":"0xbb",
                "timestamp":"0x675c2a10","transactions":["0xcc"],"miner":"0x00"}"#,
        )
        .unwrap();
        assert_eq!(header.height(), 0x82b92be);
        assert_eq!(header.hash, "0xaa");
        assert_eq!(header.parent_hash, "0xbb");
        assert_eq!(header.time(), 0x675c2a10);
    }
}
