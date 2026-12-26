//! Alchemy's Transfers API (`alchemy_getAssetTransfers`) as a source of ERC-721
//! `Transfer`s, for one contract or several at once.
//!
//! Why not `eth_getLogs` on Alchemy: its free tier caps that call at ten blocks,
//! a few seconds of Robinhood Chain. The Transfers API takes any block range and
//! pages by count instead, so one call covers a replay window. And why not the
//! keyless public node: a Worker shares Cloudflare's outbound addresses with
//! every other tenant, and the node rate-limits by address — on 2026-12-13 every
//! Robinhood collection on dev was refused for over an hour.
//!
//! What comes back is mapped onto the reader's own [`Transfer`], so everything
//! after the read — ordering, folding, a cursor — is the caller's unchanged.
//!
//! Pure: the request, the answer, and the rule for a partial page. The call is
//! the caller's, through [`EvmRpcClient::call`](crate::EvmRpcClient::call) with
//! [`METHOD`] and [`Params::new`].
//!
//! # Limits, as documented and as not
//!
//! - `maxCount` defaults to `0x3e8` (1,000), which is what [`MAX_COUNT`] asks for.
//! - The API cannot ride in a JSON-RPC batch: Alchemy lists it among the methods a
//!   batch refuses. One call is one HTTP request.
//! - `contractAddresses` has **no documented length limit** (checked 2026-12-18).
//!   [`MAX_CONTRACTS`] is a conservative chunk, not Alchemy's number: raise it
//!   when a larger list has been seen to work.
//! - 120 compute units a call, against 20 for a block header.

use serde::{Deserialize, Serialize};

use crate::{Address, Transfer, U256};

/// The method.
pub const METHOD: &str = "alchemy_getAssetTransfers";

/// The most transfers one call returns — the API's own default and ceiling.
pub const MAX_COUNT: u64 = 1_000;

/// Contracts named in one call. Not a documented limit — see the module docs.
pub const MAX_CONTRACTS: usize = 50;

/// The request's one parameter object.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Params {
    from_block: String,
    to_block: String,
    contract_addresses: Vec<String>,
    category: [&'static str; 1],
    order: &'static str,
    /// An NFT transfer carries no value, and the default `true` is for value
    /// transfers; stated so an API change to how it treats `null` cannot drop
    /// them.
    exclude_zero_value: bool,
    max_count: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    page_key: Option<String>,
}

impl Params {
    /// `contracts`' ERC-721 transfers in blocks `from..=to`, oldest first.
    ///
    /// At most [`MAX_CONTRACTS`] contracts: chunk a longer list into several calls.
    pub fn new(contracts: &[Address], from: u64, to: u64) -> [Self; 1] {
        [Self {
            from_block: format!("{from:#x}"),
            to_block: format!("{to:#x}"),
            contract_addresses: contracts.iter().map(|c| c.as_str().to_owned()).collect(),
            category: ["erc721"],
            order: "asc",
            exclude_zero_value: false,
            max_count: format!("{MAX_COUNT:#x}"),
            page_key: None,
        }]
    }

    /// The same request, continuing from a previous answer's `pageKey`.
    pub fn after(contracts: &[Address], from: u64, to: u64, page_key: &str) -> [Self; 1] {
        let [mut params] = Self::new(contracts, from, to);
        params.page_key = Some(page_key.to_owned());
        [params]
    }
}

/// One page of the answer. `page_key` is set when there were more transfers
/// than the page holds.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub transfers: Vec<AssetTransfer>,
    #[serde(default)]
    pub page_key: Option<String>,
}

/// The contract a transfer was emitted by, as the API states it.
#[derive(Debug, Deserialize)]
pub struct RawContract {
    /// Present for every token transfer; `null` only for native-value ones, which
    /// the `erc721` category never returns.
    #[serde(default)]
    pub address: Option<String>,
}

/// One transfer as the API states it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetTransfer {
    block_num: String,
    /// `<tx hash>:log:<log index>` — where the log index comes from.
    unique_id: String,
    hash: String,
    from: String,
    /// `null` on some burns.
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    erc721_token_id: Option<String>,
    /// The newer spelling of the token id, for every NFT category.
    #[serde(default)]
    token_id: Option<String>,
    raw_contract: RawContract,
}

/// Why a transfer in the answer could not be read.
#[derive(Debug, PartialEq, Eq)]
pub struct Unreadable(pub String);

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{METHOD}: {}", self.0)
    }
}

impl std::error::Error for Unreadable {}

impl AssetTransfer {
    /// As the reader's [`Transfer`], from the contract the answer names.
    ///
    /// The contract comes from `rawContract.address`, not from the request: a call
    /// naming several contracts is answered in one list, and the row is the only
    /// thing that says whose it is.
    pub fn to_transfer(&self) -> Result<Transfer, Unreadable> {
        let bad = |what: &str| Unreadable(format!("{what} in transfer {}", self.unique_id));
        let block = u64::from_str_radix(self.block_num.trim_start_matches("0x"), 16)
            .map_err(|_| bad("blockNum"))?;
        let log_index = self
            .unique_id
            .rsplit_once(":log:")
            .and_then(|(_, index)| index.parse::<u64>().ok())
            .ok_or_else(|| bad("uniqueId"))?;
        let token = self
            .erc721_token_id
            .as_deref()
            .or(self.token_id.as_deref())
            .ok_or_else(|| bad("no token id"))?;
        let contract = self
            .raw_contract
            .address
            .as_deref()
            .ok_or_else(|| bad("no rawContract.address"))?;
        Ok(Transfer {
            contract: Address::parse(contract).map_err(|_| bad("rawContract.address"))?,
            from: Address::parse(&self.from).map_err(|_| bad("from"))?,
            to: Address::parse(self.to.as_deref().unwrap_or(Address::ZERO))
                .map_err(|_| bad("to"))?,
            token_id: U256::decode_word(token).map_err(|_| bad("token id"))?,
            transaction: Some(self.hash.clone()),
            block: Some(block),
            log_index: Some(log_index),
        })
    }
}

/// How much of an answer to apply, and the last block it covers.
///
/// A whole answer covers the window: all of it, through `to`. A partial one
/// (`more`) stops somewhere inside a block, and a cursor is a block number —
/// so apply everything before the last block it reached and read that block
/// again next time. An answer whose transfers are all in one block cannot be cut
/// that way; it is applied whole, and a block of more than a page of transfers
/// is the one case that could miss some. A caller that follows `pageKey` for a
/// few pages before applying this narrows that to a block of more than all of
/// them.
///
/// `transfers` in chain order, all within `from..=to`.
pub fn applicable(transfers: &[Transfer], more: bool, from: u64, to: u64) -> (usize, u64) {
    if !more {
        return (transfers.len(), to);
    }
    let Some(last) = transfers.last().and_then(|t| t.block) else {
        return (transfers.len(), to);
    };
    if last <= from {
        return (transfers.len(), last);
    }
    let before = transfers
        .iter()
        .take_while(|t| t.block.is_some_and(|block| block < last))
        .count();
    (before, last - 1)
}

/// Sort transfers into the order the chain applied them: block, then log index.
///
/// The API answers in order already (`order: "asc"`); sorting is what makes that a
/// guarantee rather than an assumption, and what merges the answers of several
/// chunked calls into one sequence.
pub fn in_chain_order(transfers: &mut [Transfer]) {
    transfers.sort_by_key(|t| (t.block, t.log_index));
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTRACT: &str = "0x88a85ef2c2fc428c2d22446572edf8622d6e4a96";
    const OTHER: &str = "0x0d58589536f442da1c192c89232448c23d8b41bb";

    fn contract() -> Address {
        Address::parse(CONTRACT).unwrap()
    }

    /// Token 84's move on 2026-12-13, in the API's shape.
    const ANSWER: &str = r#"{
        "transfers": [{
            "blockNum": "0x82b92be",
            "uniqueId": "0xa946f3a3cba24c40af660fe89ba0bbebc1577ac13d758a61d7daeb8c2ca11134:log:3",
            "hash": "0xa946f3a3cba24c40af660fe89ba0bbebc1577ac13d758a61d7daeb8c2ca11134",
            "from": "0xaef1652d49ee64f3a25236b9aafe5c61a99f0fc3",
            "to": "0xe85c6013708d8d5924f63cbac7eb19b877adc3c0",
            "value": null,
            "erc721TokenId": "0x0000000000000000000000000000000000000000000000000000000000000054",
            "tokenId": "0x0000000000000000000000000000000000000000000000000000000000000054",
            "asset": null,
            "category": "erc721",
            "rawContract": {"value": null, "address": "0x88a85ef2c2fc428c2d22446572edf8622d6e4a96", "decimal": null}
        }]
    }"#;

    #[test]
    fn the_request_names_the_contracts_the_span_and_the_category() {
        let json = serde_json::to_string(&Params::new(&[contract()], 0x10, 0x20)).unwrap();
        assert_eq!(
            json,
            format!(
                r#"[{{"fromBlock":"0x10","toBlock":"0x20","contractAddresses":["{CONTRACT}"],"category":["erc721"],"order":"asc","excludeZeroValue":false,"maxCount":"0x3e8"}}]"#
            )
        );
    }

    #[test]
    fn a_continued_request_carries_the_page_key() {
        let other = Address::parse(OTHER).unwrap();
        let json =
            serde_json::to_string(&Params::after(&[contract(), other], 1, 2, "abc")).unwrap();
        assert!(json.contains(&format!(r#""contractAddresses":["{CONTRACT}","{OTHER}"]"#)));
        assert!(json.ends_with(r#""pageKey":"abc"}]"#));
    }

    #[test]
    fn a_transfer_reads_as_the_readers_own() {
        let page: Page = serde_json::from_str(ANSWER).unwrap();
        assert!(page.page_key.is_none());
        let t = page.transfers[0].to_transfer().unwrap();
        assert_eq!(t.contract, contract());
        assert_eq!(t.token_id.to_decimal(), "84");
        assert_eq!(t.to.as_str(), "0xe85c6013708d8d5924f63cbac7eb19b877adc3c0");
        assert_eq!(t.block, Some(0x82b92be));
        assert_eq!(t.log_index, Some(3));
        assert_eq!(
            t.transaction.as_deref(),
            Some("0xa946f3a3cba24c40af660fe89ba0bbebc1577ac13d758a61d7daeb8c2ca11134")
        );
    }

    #[test]
    fn a_burn_with_no_receiver_is_a_burn() {
        let burn: AssetTransfer = serde_json::from_str(&format!(
            r#"{{"blockNum":"0x1","uniqueId":"0xab:log:0","hash":"0xab",
                "from":"0xaef1652d49ee64f3a25236b9aafe5c61a99f0fc3","to":null,"tokenId":"0x7",
                "rawContract":{{"address":"{CONTRACT}"}}}}"#
        ))
        .unwrap();
        assert!(burn.to_transfer().unwrap().is_burn());
    }

    #[test]
    fn a_transfer_with_no_contract_is_unreadable_not_guessed() {
        let row: AssetTransfer = serde_json::from_str(
            r#"{"blockNum":"0x1","uniqueId":"0xab:log:0","hash":"0xab",
                "from":"0xaef1652d49ee64f3a25236b9aafe5c61a99f0fc3","to":null,"tokenId":"0x7",
                "rawContract":{"address":null}}"#,
        )
        .unwrap();
        assert!(row.to_transfer().is_err());
    }

    fn at(block: u64) -> Transfer {
        let page: Page = serde_json::from_str(ANSWER).unwrap();
        let mut t = page.transfers[0].to_transfer().unwrap();
        t.block = Some(block);
        t
    }

    #[test]
    fn a_whole_answer_covers_the_window() {
        assert_eq!(applicable(&[at(12), at(15)], false, 10, 20), (2, 20));
        assert_eq!(applicable(&[], false, 10, 20), (0, 20));
    }

    #[test]
    fn a_partial_answer_stops_before_the_block_it_cut() {
        let page = [at(11), at(12), at(14), at(14)];
        assert_eq!(applicable(&page, true, 10, 20), (2, 13));
    }

    #[test]
    fn a_partial_answer_inside_one_block_is_applied_whole() {
        let page = [at(10), at(10)];
        assert_eq!(applicable(&page, true, 10, 20), (2, 10));
    }

    #[test]
    fn chain_order_is_block_then_log_index() {
        let mut a = at(5);
        a.log_index = Some(2);
        let mut b = at(5);
        b.log_index = Some(1);
        let mut transfers = vec![at(9), a, b];
        in_chain_order(&mut transfers);
        let order: Vec<_> = transfers.iter().map(|t| (t.block, t.log_index)).collect();
        assert_eq!(
            order,
            [(Some(5), Some(1)), (Some(5), Some(2)), (Some(9), Some(3))]
        );
    }
}
