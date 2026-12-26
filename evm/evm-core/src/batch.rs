//! EIP-5792 — several calls handed to the wallet at once (`wallet_sendCalls`),
//! what it says it can do with them (`wallet_getCapabilities`), and how they
//! went (`wallet_getCallsStatus`). Values only: the requests as they are sent,
//! the answers as they are read.
//!
//! A wallet that batches atomically sends every call in one transaction — on
//! an externally owned account, through an EIP-7702 delegation — under one
//! approval. One that supports the method without atomicity still asks once
//! and sends them one after another itself. One that does not know the method
//! refuses it, and the caller falls back to a transaction per call.
//!
//! The calls run as the sending account either way: a contract sees
//! `msg.sender` as the account, exactly as it would for a transaction the
//! account sent itself.
//!
//! Answers are read in both spellings wallets have shipped: the final spec's
//! numeric status codes and `atomic` capability, and the drafts' `"PENDING"` /
//! `"CONFIRMED"` and `atomicBatch: { supported }`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::address::Address;
use crate::log::HexData;
use crate::request::{Receipt, TransactionRequest, TxHash, Wei};

/// The version of `wallet_sendCalls` this crate writes.
pub const VERSION: &str = "2.0.0";

/// One call in a batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Call {
    pub to: Address,
    pub data: HexData,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Wei>,
}

impl From<&TransactionRequest> for Call {
    fn from(request: &TransactionRequest) -> Self {
        Self {
            to: request.to.clone(),
            data: request.data.clone(),
            value: request.value,
        }
    }
}

/// `wallet_sendCalls`'s one parameter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SendCalls {
    pub version: &'static str,
    pub from: Address,
    /// EIP-155, as `0x…` hex.
    pub chain_id: String,
    /// `false`: a wallet that cannot batch atomically may still send them in
    /// turn under one approval, rather than refusing.
    pub atomic_required: bool,
    pub calls: Vec<Call>,
}

impl SendCalls {
    /// `requests`, sent by `from` on `chain_id`, atomically where the wallet
    /// can and in turn where it cannot.
    pub fn new(from: Address, chain_id: u64, requests: &[TransactionRequest]) -> Self {
        Self {
            version: VERSION,
            from,
            chain_id: chain_hex(chain_id),
            atomic_required: false,
            calls: requests.iter().map(Call::from).collect(),
        }
    }
}

/// A chain id as EIP-5792 and EIP-1193 write it.
pub fn chain_hex(chain_id: u64) -> String {
    format!("0x{chain_id:x}")
}

/// `wallet_sendCalls`'s answer: the batch's id, for its status. The final spec
/// answers `{ id }`; drafts answered the bare string.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum Sent {
    Object { id: String },
    Bare(String),
}

impl Sent {
    pub fn id(&self) -> &str {
        match self {
            Sent::Object { id } | Sent::Bare(id) => id,
        }
    }
}

/// What a wallet can do with a batch on one chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Batching {
    /// Every call in one transaction, under one approval.
    Atomic,
    /// One approval; the wallet sends the calls in turn.
    InTurn,
    /// The wallet does not take batches: a transaction, and an approval, per
    /// call.
    Unsupported,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChainCapabilities {
    #[serde(default)]
    atomic: Option<Atomic>,
    /// The drafts' spelling.
    #[serde(default)]
    atomic_batch: Option<AtomicBatch>,
}

#[derive(Debug, Clone, Deserialize)]
struct Atomic {
    #[serde(default)]
    status: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct AtomicBatch {
    #[serde(default)]
    supported: bool,
}

/// One entry of the answer: a chain's capabilities, or anything else a wallet
/// put beside them, which is no reason to refuse the rest.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum Entry {
    Chain(ChainCapabilities),
    Other(serde::de::IgnoredAny),
}

/// `wallet_getCapabilities`'s answer, keyed by chain.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(transparent)]
pub struct Capabilities(BTreeMap<String, Entry>);

impl Capabilities {
    /// How the wallet would carry a batch on `chain_id`. A wallet that answers
    /// at all takes `wallet_sendCalls`, so the least it does is
    /// [`Batching::InTurn`]; atomic where it says so for the chain, or for
    /// every chain (`0x0`).
    ///
    /// `"ready"` counts as atomic: the account is not delegated yet, and the
    /// wallet will ask to upgrade it as part of the batch.
    pub fn batching(&self, chain_id: u64) -> Batching {
        let atomic = self
            .0
            .iter()
            .filter(|(chain, _)| parse_chain(chain).is_some_and(|id| id == chain_id || id == 0))
            .any(|(_, entry)| matches!(entry, Entry::Chain(caps) if caps.atomic()));
        match atomic {
            true => Batching::Atomic,
            false => Batching::InTurn,
        }
    }
}

impl ChainCapabilities {
    fn atomic(&self) -> bool {
        let current = self
            .atomic
            .as_ref()
            .is_some_and(|a| matches!(a.status.as_deref(), Some("supported" | "ready")));
        let draft = self.atomic_batch.as_ref().is_some_and(|a| a.supported);
        current || draft
    }
}

fn parse_chain(hex: &str) -> Option<u64> {
    let digits = hex.strip_prefix("0x").or_else(|| hex.strip_prefix("0X"))?;
    u64::from_str_radix(digits, 16).ok()
}

/// Where a batch is, by `wallet_getCallsStatus`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchStatus {
    /// Not yet on chain (100).
    Pending,
    /// On chain, and every call succeeded (200).
    Confirmed,
    /// Never reached the chain (400): nothing moved.
    FailedOffchain,
    /// On chain, and every call reverted (500): nothing moved.
    Reverted,
    /// On chain, and some calls reverted (600): some moved.
    PartiallyReverted,
    /// A code the spec does not define.
    Other(u16),
}

impl BatchStatus {
    pub fn of(code: u16) -> Self {
        match code {
            100..=199 => BatchStatus::Pending,
            200..=299 => BatchStatus::Confirmed,
            400..=499 => BatchStatus::FailedOffchain,
            500..=599 => BatchStatus::Reverted,
            600..=699 => BatchStatus::PartiallyReverted,
            other => BatchStatus::Other(other),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum RawStatus {
    Code(u16),
    /// The drafts: `"PENDING"` or `"CONFIRMED"`.
    Word(String),
}

/// `wallet_getCallsStatus`'s answer.
#[derive(Debug, Clone, Deserialize)]
pub struct CallsStatus {
    status: RawStatus,
    #[serde(default)]
    receipts: Option<Vec<Receipt>>,
}

impl CallsStatus {
    pub fn status(&self) -> BatchStatus {
        match &self.status {
            RawStatus::Code(code) => BatchStatus::of(*code),
            RawStatus::Word(word) if word.eq_ignore_ascii_case("CONFIRMED") => {
                BatchStatus::Confirmed
            }
            RawStatus::Word(_) => BatchStatus::Pending,
        }
    }

    pub fn receipts(&self) -> &[Receipt] {
        self.receipts.as_deref().unwrap_or_default()
    }

    /// The transactions the batch went in, each once: one when it was atomic,
    /// one per call when the wallet sent them in turn.
    pub fn transactions(&self) -> Vec<TxHash> {
        let mut hashes: Vec<TxHash> = Vec::new();
        for receipt in self.receipts() {
            if !hashes.contains(&receipt.transaction_hash) {
                hashes.push(receipt.transaction_hash.clone());
            }
        }
        hashes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::erc721;
    use crate::uint256::U256;

    const HOLDER: &str = "0x61040e143a77f165ba44543af4a079f2c809d14b";
    const VAULT: &str = "0x7b9a5c8113f85d2d4070706c31c421b485aa97ea";
    const CONTRACT: &str = "0x23708e501cbeaa92f45183197c673fdabf993484";
    const TX: &str = "0x8f3c1d2e4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";

    fn address(raw: &str) -> Address {
        Address::parse(raw).unwrap()
    }

    #[test]
    fn a_batch_is_written_as_the_spec_reads_it() {
        let transfers: Vec<TransactionRequest> = [1u64, 2]
            .iter()
            .map(|id| {
                erc721::transfer(
                    4663,
                    &address(CONTRACT),
                    &address(HOLDER),
                    &address(VAULT),
                    &U256::from_u64(*id),
                    "token",
                )
                .request
            })
            .collect();
        let json = serde_json::to_value(SendCalls::new(address(HOLDER), 4663, &transfers)).unwrap();
        assert_eq!(json["version"], "2.0.0");
        assert_eq!(json["chainId"], "0x1237");
        assert_eq!(json["from"], HOLDER);
        assert_eq!(json["atomicRequired"], false);
        assert_eq!(json["calls"].as_array().unwrap().len(), 2);
        assert_eq!(json["calls"][0]["to"], CONTRACT);
        assert!(
            json["calls"][0].get("value").is_none(),
            "no value is written as none"
        );
        assert!(
            json["calls"][0]["data"]
                .as_str()
                .unwrap()
                .starts_with("0x42842e0e")
        );
    }

    #[test]
    fn the_id_is_read_in_either_spelling() {
        let current: Sent = serde_json::from_str(r#"{"id":"0xabc","capabilities":{}}"#).unwrap();
        let draft: Sent = serde_json::from_str(r#""0xabc""#).unwrap();
        assert_eq!(current.id(), "0xabc");
        assert_eq!(draft.id(), "0xabc");
    }

    #[test]
    fn a_chain_batches_atomically_only_where_the_wallet_says_so() {
        let caps: Capabilities = serde_json::from_str(
            r#"{"0x1237":{"atomic":{"status":"ready"}},"0x1":{"atomic":{"status":"unsupported"}}}"#,
        )
        .unwrap();
        assert_eq!(caps.batching(4663), Batching::Atomic);
        assert_eq!(caps.batching(1), Batching::InTurn);
        // Not named: the wallet still takes the method.
        assert_eq!(caps.batching(8453), Batching::InTurn);
    }

    #[test]
    fn every_chain_and_the_drafts_spelling_are_read() {
        let all: Capabilities =
            serde_json::from_str(r#"{"0x0":{"atomic":{"status":"supported"}}}"#).unwrap();
        assert_eq!(all.batching(4663), Batching::Atomic);
        let draft: Capabilities =
            serde_json::from_str(r#"{"0x1237":{"atomicBatch":{"supported":true}}}"#).unwrap();
        assert_eq!(draft.batching(4663), Batching::Atomic);
        let none: Capabilities = serde_json::from_str("{}").unwrap();
        assert_eq!(none.batching(4663), Batching::InTurn);
        // Whatever else a wallet puts in its answer does not spoil it.
        let noisy: Capabilities = serde_json::from_str(
            r#"{"0x1237":{"atomic":{"status":"supported"},"paymasterService":{"supported":false}},
                "version":"2.0.0","0x1":{"atomic":{}}}"#,
        )
        .unwrap();
        assert_eq!(noisy.batching(4663), Batching::Atomic);
        assert_eq!(noisy.batching(1), Batching::InTurn);
    }

    #[test]
    fn a_status_is_read_from_its_code_or_its_word() {
        let confirmed: CallsStatus = serde_json::from_str(&format!(
            r#"{{"version":"2.0.0","id":"0xabc","chainId":"0x1237","status":200,"atomic":true,
                "receipts":[{{"transactionHash":"{TX}","status":"0x1","blockNumber":"0x10"}}]}}"#
        ))
        .unwrap();
        assert_eq!(confirmed.status(), BatchStatus::Confirmed);
        assert_eq!(confirmed.transactions(), [TxHash::parse(TX).unwrap()]);
        let pending: CallsStatus = serde_json::from_str(r#"{"status":100}"#).unwrap();
        assert_eq!(pending.status(), BatchStatus::Pending);
        assert!(pending.transactions().is_empty());
        let draft: CallsStatus = serde_json::from_str(r#"{"status":"PENDING"}"#).unwrap();
        assert_eq!(draft.status(), BatchStatus::Pending);
        let partial: CallsStatus = serde_json::from_str(r#"{"status":600,"receipts":[]}"#).unwrap();
        assert_eq!(partial.status(), BatchStatus::PartiallyReverted);
    }

    #[test]
    fn one_transaction_carrying_several_calls_is_one_hash() {
        let status: CallsStatus = serde_json::from_str(&format!(
            r#"{{"status":200,"receipts":[
                {{"transactionHash":"{TX}","status":"0x1"}},
                {{"transactionHash":"{TX}","status":"0x1"}}]}}"#
        ))
        .unwrap();
        assert_eq!(status.transactions().len(), 1);
    }
}
