//! Seaport's fill log, with no runtime: what one order gave and what it got.
//!
//! OpenSea and most of the marketplaces built on it settle through Seaport, a contract
//! deployed at the same address on every chain. Every order it fills emits one
//! `OrderFulfilled`, whatever called it — the marketplace's own page, a sweep router, a
//! smart account's entry point — so a sale is found by the log, never by the transaction's
//! `to`. Observed on Robinhood Chain: TMO: Initiates' trades go through Seaport 1.6 from
//! all three.
//!
//! The log is the order as it executed: an offer (what the offerer gave) and a
//! consideration (what each recipient got). Criteria items — a collection offer, "any token
//! of this contract" — are resolved before the log is written, so a token item here always
//! names its token; [`ItemType`] still reads the criteria codes, as the item they resolve
//! to, rather than refusing a log Seaport may one day write that way.
//!
//! Which side is a sale's price is the caller's: a listing's token is in the offer and its
//! price in the consideration, and an accepted offer's the other way round. See
//! `evm-archive-core`'s `sale` module.

use crate::abi::{self, AbiError, WORD};
use crate::address::Address;
use crate::log::Log;
use crate::uint256::U256;

/// Seaport 1.6's address, the same on every chain.
pub const SEAPORT_1_6: &str = "0x0000000000000068f116a894984e2db1123eb395";

/// Seaport 1.5's address, the same on every chain. Its fill log is 1.6's.
pub const SEAPORT_1_5: &str = "0x00000000000000adc04c56bf30ac9d3c0aaf14dc";

/// The Seaport deployments whose fills are read.
pub const SEAPORTS: [&str; 2] = [SEAPORT_1_6, SEAPORT_1_5];

/// The signature [`ORDER_FULFILLED_TOPIC`] is the keccak of: `SpentItem` is
/// `(uint8,address,uint256,uint256)` and `ReceivedItem` adds its recipient.
pub const ORDER_FULFILLED_SIGNATURE: &str = "OrderFulfilled(bytes32,address,address,address,\
     (uint8,address,uint256,uint256)[],(uint8,address,uint256,uint256,address)[])";

/// `topics[0]` of every Seaport fill.
pub const ORDER_FULFILLED_TOPIC: &str =
    "0x9d9af8e38d66c62e2c12f0225249fd9d721c54b83f48d9352c97c6cacdcb6f31";

/// Words in a `SpentItem`, and in a `ReceivedItem` (which adds its recipient).
const SPENT_WORDS: usize = 4;
const RECEIVED_WORDS: usize = 5;

/// What kind of thing an item moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ItemType {
    /// The chain's own coin.
    Native,
    Erc20,
    Erc721,
    Erc1155,
}

impl ItemType {
    /// Seaport's code: 0–3 as named, 4 and 5 the criteria forms of ERC-721 and ERC-1155,
    /// read as the item they resolve to.
    pub fn from_code(code: u64) -> Option<Self> {
        match code {
            0 => Some(Self::Native),
            1 => Some(Self::Erc20),
            2 | 4 => Some(Self::Erc721),
            3 | 5 => Some(Self::Erc1155),
            _ => None,
        }
    }

    /// A coin or a fungible token: what a price is paid in.
    pub fn is_currency(self) -> bool {
        matches!(self, Self::Native | Self::Erc20)
    }

    /// A token with an id: what is bought and sold.
    pub fn is_token(self) -> bool {
        matches!(self, Self::Erc721 | Self::Erc1155)
    }
}

/// One item of an order: what moved, and how much.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Item {
    pub kind: ItemType,
    /// The token's contract; the zero address for [`ItemType::Native`].
    pub token: Address,
    /// The token id, for an ERC-721 or ERC-1155; zero otherwise.
    pub identifier: U256,
    /// How much: base units of a currency, `1` for an ERC-721.
    pub amount: U256,
    /// Who received it. `None` on the offer side, whose items go to the fill's recipient or
    /// (in a matched pair) to the other order's consideration.
    pub recipient: Option<Address>,
}

/// One order Seaport filled.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OrderFulfilled {
    /// The Seaport deployment that filled it.
    pub seaport: Address,
    /// The order's hash, `0x` hex.
    pub order_hash: String,
    /// Who signed the order: the seller of a listing, the buyer of an offer.
    pub offerer: Address,
    pub zone: Address,
    /// Who the offer went to: the fulfiller, or the zero address in a matched pair.
    pub recipient: Address,
    /// What the offerer gave.
    pub offer: Vec<Item>,
    /// What the order required, and to whom: the offerer's proceeds and every fee.
    pub consideration: Vec<Item>,
}

/// Whether `address` is a Seaport this crate reads.
pub fn is_seaport(address: &Address) -> bool {
    SEAPORTS.contains(&address.as_str())
}

/// Decodes an `OrderFulfilled` log. The caller checks the emitter with [`is_seaport`]: the
/// topic alone does not say the log is Seaport's, since any contract can emit it.
pub fn decode_order_fulfilled(log: &Log) -> Result<OrderFulfilled, AbiError> {
    let Some(first) = log.topics.first() else {
        return Err(AbiError::WrongTopics {
            expected: "3",
            got: 0,
        });
    };
    if first.as_str() != ORDER_FULFILLED_TOPIC {
        return Err(AbiError::WrongEvent {
            expected: "OrderFulfilled",
            got: first.as_str().to_owned(),
        });
    }
    if log.topics.len() != 3 {
        return Err(AbiError::WrongTopics {
            expected: "3",
            got: log.topics.len(),
        });
    }
    let data = log.data.decode()?;
    let order_hash = crate::hex::to_hex(&abi::word_at(&data, 0)?);
    let recipient = abi::address(&abi::word_at(&data, 1)?)?;
    let offer = items(&data, abi::word_usize(&abi::word_at(&data, 2)?)?, SPENT_WORDS)?;
    let consideration = items(
        &data,
        abi::word_usize(&abi::word_at(&data, 3)?)?,
        RECEIVED_WORDS,
    )?;
    Ok(OrderFulfilled {
        seaport: log.address.clone(),
        order_hash,
        offerer: Address::from_topic(log.topics[1].as_str())?,
        zone: Address::from_topic(log.topics[2].as_str())?,
        recipient,
        offer,
        consideration,
    })
}

/// The array of items at byte `offset`: a length word, then each item's words inline (both
/// item types are static tuples).
fn items(data: &[u8], offset: usize, words: usize) -> Result<Vec<Item>, AbiError> {
    if !offset.is_multiple_of(WORD) {
        return Err(AbiError::OutOfRange);
    }
    let start = offset / WORD;
    let count = abi::word_usize(&abi::word_at(data, start)?)?;
    // A length the data cannot hold is refused before anything is allocated for it.
    let needed = start
        .checked_add(1)
        .and_then(|first| count.checked_mul(words)?.checked_add(first))
        .ok_or(AbiError::OutOfRange)?;
    if needed * WORD > data.len() {
        return Err(AbiError::OutOfRange);
    }
    (0..count)
        .map(|index| {
            let at = start + 1 + index * words;
            let code = abi::uint(&abi::word_at(data, at)?)
                .to_u64()
                .and_then(ItemType::from_code)
                .ok_or(AbiError::OutOfRange)?;
            Ok(Item {
                kind: code,
                token: abi::address(&abi::word_at(data, at + 1)?)?,
                identifier: abi::uint(&abi::word_at(data, at + 2)?),
                amount: abi::uint(&abi::word_at(data, at + 3)?),
                recipient: match words {
                    RECEIVED_WORDS => Some(abi::address(&abi::word_at(data, at + 4)?)?),
                    _ => None,
                },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request::Receipt;
    use crate::selector::event_topic;

    #[test]
    fn the_topic_is_its_signatures_keccak() {
        assert_eq!(
            event_topic(ORDER_FULFILLED_SIGNATURE).as_str(),
            ORDER_FULFILLED_TOPIC
        );
    }

    fn receipt(raw: &str) -> Receipt {
        #[derive(serde::Deserialize)]
        struct Envelope {
            result: Receipt,
        }
        serde_json::from_str::<Envelope>(raw).unwrap().result
    }

    fn fills(receipt: &Receipt) -> Vec<OrderFulfilled> {
        receipt
            .logs
            .iter()
            .filter(|log| is_seaport(&log.address))
            .filter(|log| {
                log.topics
                    .first()
                    .is_some_and(|topic| topic.as_str() == ORDER_FULFILLED_TOPIC)
            })
            .map(|log| decode_order_fulfilled(log).unwrap())
            .collect()
    }

    const TMO: &str = "0x0d58589536f442da1c192c89232448c23d8b41bb";
    const WETH: &str = "0x0bd7d308f8e1639fab988df18a8011f41eacad73";
    const ZERO: &str = "0x0000000000000000000000000000000000000000";

    fn wei(raw: &str) -> U256 {
        U256::from_decimal(raw).unwrap()
    }

    /// TMO: Initiates #2272 bought from its listing for ETH (Robinhood Chain, tx
    /// `0x025d466c…`): the seller's order gives the token and asks for the seller's
    /// proceeds, OpenSea's fee and the creator's royalty.
    #[test]
    fn a_listing_gives_the_token_and_asks_for_the_price() {
        let fills = fills(&receipt(include_str!(
            "../tests/fixtures/seaport_listing_eth.json"
        )));
        assert_eq!(fills.len(), 1);
        let fill = &fills[0];
        assert_eq!(fill.seaport.as_str(), SEAPORT_1_6);
        assert_eq!(
            fill.offerer.as_str(),
            "0x128170d42ba7617c4e61ff36a40687f913cdedf7"
        );
        assert_eq!(
            fill.recipient.as_str(),
            "0x46d0aec744c7fc0c376c901a6dafc08f575676bd"
        );
        assert_eq!(fill.offer.len(), 1);
        assert_eq!(fill.offer[0].kind, ItemType::Erc721);
        assert_eq!(fill.offer[0].token.as_str(), TMO);
        assert_eq!(fill.offer[0].identifier, wei("2272"));
        assert_eq!(fill.offer[0].recipient, None);

        let paid: Vec<(ItemType, &str, String)> = fill
            .consideration
            .iter()
            .map(|item| {
                (
                    item.kind,
                    item.token.as_str(),
                    item.amount.to_decimal(),
                )
            })
            .collect();
        assert_eq!(
            paid,
            vec![
                (ItemType::Native, ZERO, "311500000000000000".to_string()),
                (ItemType::Native, ZERO, "3500000000000000".to_string()),
                (ItemType::Native, ZERO, "35000000000000000".to_string()),
            ]
        );
        assert_eq!(
            fill.consideration[0].recipient.as_ref().map(Address::as_str),
            Some("0x128170d42ba7617c4e61ff36a40687f913cdedf7")
        );
    }

    /// TMO: Initiates #993 sold into a WETH offer as a matched pair (tx `0x9686dca3…`):
    /// the bidder's order gives the WETH and asks for the token and the fees; the seller's
    /// own mirror order — zone zero, its offerer its own recipient — gives the token for the
    /// seller's net.
    #[test]
    fn a_matched_offer_is_two_fills_the_bidders_and_the_sellers_mirror() {
        let fills = fills(&receipt(include_str!(
            "../tests/fixtures/seaport_offer_matched.json"
        )));
        assert_eq!(fills.len(), 2);
        let (bid, mirror) = (&fills[0], &fills[1]);

        assert_eq!(
            bid.offerer.as_str(),
            "0x9c48a64311aa85f43b680b204d757790927f8a02"
        );
        assert_eq!(bid.offer.len(), 1);
        assert_eq!(bid.offer[0].kind, ItemType::Erc20);
        assert_eq!(bid.offer[0].token.as_str(), WETH);
        assert_eq!(bid.offer[0].amount, wei("48000000000000000"));
        assert_eq!(bid.consideration[0].kind, ItemType::Erc721);
        assert_eq!(bid.consideration[0].identifier, wei("993"));
        assert_eq!(
            bid.consideration[0].recipient.as_ref().map(Address::as_str),
            Some("0x9c48a64311aa85f43b680b204d757790927f8a02")
        );

        assert_eq!(mirror.offerer, mirror.recipient);
        assert!(mirror.zone.is_zero());
        assert_eq!(mirror.offer[0].kind, ItemType::Erc721);
        assert_eq!(mirror.consideration[0].amount, wei("42720000000000000"));
    }

    #[test]
    fn a_log_that_is_not_a_fill_is_refused() {
        let receipt = receipt(include_str!("../tests/fixtures/seaport_offer_matched.json"));
        // `OrdersMatched`, Seaport's too.
        let matched = &receipt.logs[2];
        assert!(is_seaport(&matched.address));
        assert!(matches!(
            decode_order_fulfilled(matched),
            Err(AbiError::WrongEvent { .. })
        ));
    }

    #[test]
    fn criteria_items_read_as_what_they_resolve_to() {
        assert_eq!(ItemType::from_code(4), Some(ItemType::Erc721));
        assert_eq!(ItemType::from_code(5), Some(ItemType::Erc1155));
        assert_eq!(ItemType::from_code(6), None);
    }
}
