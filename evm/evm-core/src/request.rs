//! What a wallet or a node is asked to call or send, and what comes back about
//! a transaction once it is sent.
//!
//! The same [`TransactionRequest`] is `eth_call`'s first parameter and
//! `eth_sendTransaction`'s only one, so a dry run and the real send are the
//! same object with nothing to drift between them.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::address::Address;
use crate::hex::{self, HexError, Quantity};
use crate::log::{HexData, Log};
use crate::uint256::{U256, U256Error};

/// An amount of the chain's native currency in wei, written as a JSON-RPC
/// quantity (`0x…`, minimal) — not [`U256`]'s decimal serde, which is the
/// token-id spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Wei(pub U256);

impl Wei {
    pub const ZERO: Self = Self(U256::ZERO);
}

impl TryFrom<String> for Wei {
    type Error = U256Error;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        U256::decode_word(&raw).map(Self)
    }
}

impl From<Wei> for String {
    fn from(wei: Wei) -> Self {
        wei.0.to_quantity()
    }
}

/// A call or a transaction: who sends it, to which contract, with what data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransactionRequest {
    /// The sender. Required to send; on a call, it is who the contract sees as
    /// `msg.sender` — which is what makes a dry run of an owner-only call mean
    /// anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Address>,
    pub to: Address,
    pub data: HexData,
    /// Absent is zero; written only when there is some.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Wei>,
}

impl TransactionRequest {
    /// A read of `to`: no sender, no value.
    pub fn read(to: Address, data: HexData) -> Self {
        Self {
            from: None,
            to,
            data,
            value: None,
        }
    }

    /// The same request, sent by `from`.
    pub fn from(mut self, from: Address) -> Self {
        self.from = Some(from);
        self
    }
}

/// Why a string was not a transaction hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TxHashError {
    Hex(HexError),
    WrongLength(usize),
}

impl fmt::Display for TxHashError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hex(error) => write!(formatter, "{error}"),
            Self::WrongLength(length) => {
                write!(formatter, "a transaction hash is 32 bytes, got {length}")
            }
        }
    }
}

impl std::error::Error for TxHashError {}

/// A transaction hash: 32 bytes, lower-case, `0x`-prefixed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TxHash(String);

impl TxHash {
    /// Reads a hash as a wallet or a node writes it, in either case. A wallet's
    /// answer may arrive JSON-quoted; the quotes are not the hash's.
    pub fn parse(raw: &str) -> Result<Self, TxHashError> {
        let trimmed = raw.trim().trim_matches('"');
        let bytes = hex::decode(trimmed).map_err(TxHashError::Hex)?;
        if bytes.len() != 32 {
            return Err(TxHashError::WrongLength(bytes.len()));
        }
        Ok(Self(hex::to_hex(&bytes)))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TxHash {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl TryFrom<String> for TxHash {
    type Error = TxHashError;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        Self::parse(&raw)
    }
}

impl From<TxHash> for String {
    fn from(hash: TxHash) -> Self {
        hash.0
    }
}

/// What `eth_getTransactionReceipt` says about a mined transaction. `null`
/// (not yet mined) is the caller's `Option`, not a value here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub transaction_hash: TxHash,
    #[serde(default)]
    pub block_number: Option<Quantity>,
    /// `0x1` success, `0x0` reverted. Absent only before Byzantium.
    #[serde(default)]
    pub status: Option<Quantity>,
    /// What the transaction emitted — an ERC-721 transfer's `Transfer` logs,
    /// read straight from here rather than from a block-range log query. Empty
    /// where an answer leaves them out (a wallet's batch-status receipt may).
    #[serde(default)]
    pub logs: Vec<Log>,
}

/// How a mined transaction ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptStatus {
    Succeeded,
    Reverted,
    /// No status field: a pre-Byzantium receipt, which cannot say.
    Unknown,
}

impl Receipt {
    pub fn outcome(&self) -> ReceiptStatus {
        match self.status.map(Quantity::get) {
            Some(1) => ReceiptStatus::Succeeded,
            Some(0) => ReceiptStatus::Reverted,
            _ => ReceiptStatus::Unknown,
        }
    }

    pub fn block(&self) -> Option<u64> {
        self.block_number.map(Quantity::get)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTRACT: &str = "0x09d540a877a1bd07e4808e54e9de33e634cd5119";
    const OWNER: &str = "0x7b9a5c8113f85d2d4070706c31c421b485aa97ea";

    #[test]
    fn a_send_is_written_as_eip_1193_takes_it() {
        let request = TransactionRequest::read(
            Address::parse(CONTRACT).unwrap(),
            HexData::new("0x18160ddd").unwrap(),
        )
        .from(Address::parse(OWNER).unwrap());
        assert_eq!(
            serde_json::to_string(&request).unwrap(),
            format!(r#"{{"from":"{OWNER}","to":"{CONTRACT}","data":"0x18160ddd"}}"#)
        );

        let paying = TransactionRequest {
            value: Some(Wei(U256::from_u64(4663))),
            ..request
        };
        assert!(
            serde_json::to_string(&paying)
                .unwrap()
                .ends_with(r#""value":"0x1237"}"#)
        );
    }

    #[test]
    fn a_read_has_no_sender_on_the_wire() {
        let request = TransactionRequest::read(
            Address::parse(CONTRACT).unwrap(),
            HexData::new("0x18160ddd").unwrap(),
        );
        assert!(!serde_json::to_string(&request).unwrap().contains("from"));
    }

    #[test]
    fn a_hash_is_normalised_and_its_length_checked() {
        let upper = format!("\"0x{}\"", "AB".repeat(32));
        assert_eq!(
            TxHash::parse(&upper).unwrap().as_str(),
            format!("0x{}", "ab".repeat(32))
        );
        assert_eq!(
            TxHash::parse("0xabcd").unwrap_err(),
            TxHashError::WrongLength(2)
        );
    }

    #[test]
    fn a_receipt_says_how_it_ended() {
        let hash = format!("0x{}", "22".repeat(32));
        let mined: Receipt = serde_json::from_str(&format!(
            r#"{{"transactionHash":"{hash}","blockNumber":"0x10","status":"0x1","logs":[]}}"#
        ))
        .unwrap();
        assert_eq!(mined.outcome(), ReceiptStatus::Succeeded);
        assert_eq!(mined.block(), Some(16));

        let reverted: Receipt =
            serde_json::from_str(&format!(r#"{{"transactionHash":"{hash}","status":"0x0"}}"#))
                .unwrap();
        assert_eq!(reverted.outcome(), ReceiptStatus::Reverted);
    }
}
