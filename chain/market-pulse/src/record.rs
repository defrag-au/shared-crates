//! The collection's record: what the socket holder sends a collection's own host, and the
//! durable sales that host keeps beyond the book's day.
//!
//! The pulse holds the one marketplace socket per chain; each collection's market is kept by
//! that collection's own object (collection-ownership's per-collection Durable Object), which
//! runs a [`crate::CollectionMarket`]. The pulse forwards each collection's envelopes as a
//! [`MarketBatch`] and is answered with a [`MarketBatchReply`] carrying the collection's
//! [`CollectionPulse`], which it relays to its own pages.
//!
//! Delivery is at least once: envelopes carry their [`EventId`], the book counts each once and
//! a [`SaleRecord`] is keyed by it, so a resent batch changes nothing.
//!
//! The design is `cnft.dev-workers/docs/design/robinhood/EVM_MARKET_IN_OWNERSHIP.md`.

use chain_events::{
    ChainEvent, EventBody, EventId, MarketEvent, MarketParty, PartyRole, Price, TokenRef,
};
use serde::{Deserialize, Serialize};

use crate::wire::{CollectionPulse, Gap};

/// Where the socket holder sends a collection's envelopes: collection-ownership, by service
/// binding, internal key, `?collection=<CAIP-19>`.
pub const MARKET_BATCH_PATH: &str = "/internal/evm-market-batch";

/// Where a collection's [`CollectionPulse`] is read: the same, `GET`.
pub const MARKET_PULSE_PATH: &str = "/internal/evm-market-pulse";

/// Where the socket holder asks for a collection it watches to be tracked: `POST`,
/// `?collection=<CAIP-19>&name=<display name>`. Idempotent — an already-tracked collection is
/// left as it is, except that a placeholder label takes the name. Every collection the holder
/// watches is onboarded, so each has exactly one record and it is the host's.
pub const MARKET_ONBOARD_PATH: &str = "/internal/evm-market-onboard";

/// One collection's envelopes, as the socket holder forwards them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketBatch {
    /// Stream frames and catch-up pages alike, any order.
    pub envelopes: Vec<ChainEvent>,
    /// Stretches the holder was not hearing the stream since its last batch: a floor checked
    /// empty is no longer vouched for.
    #[serde(default)]
    pub gaps: Vec<Gap>,
    /// Present while the holder is following the collection on the stream. A batch that says
    /// so — sent at least every minute while following, with no envelopes if nothing happened —
    /// is what keeps the host checking the floor; one that does not, or silence for
    /// [`FOLLOW_LAPSE_SECS`], lets it stop.
    #[serde(default)]
    pub following: Option<Following>,
}

/// The holder is following the collection on the marketplace stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Following {
    /// The marketplace's slug for it — what its REST routes (best listings, the events
    /// history) are addressed by. The holder resolved it; the host has no other way to.
    pub slug: String,
}

/// How long after the last [`Following`] batch a host stops treating the collection as
/// followed, seconds: a few of the holder's minute-apart batches missed.
pub const FOLLOW_LAPSE_SECS: u64 = 180;

/// What the collection's host did with a [`MarketBatch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketBatchReply {
    /// Envelopes folded into the book.
    pub applied: u32,
    /// Sales recorded for the first time; a resent one is not counted.
    pub sales_recorded: u32,
    /// The collection as it stands after the batch.
    pub pulse: CollectionPulse,
}

/// A sale, as a collection's host keeps it past the book's day: what windows longer than a
/// day, a sales chart and the latest-sales and top-buyer lists read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaleRecord {
    /// The envelope's id: the record's key, so a resend is recognised.
    pub id: EventId,
    pub token: TokenRef,
    /// Chain time, unix seconds.
    pub at: u64,
    /// `None` for an in-kind settlement nothing here can price.
    pub price: Option<Price>,
    /// The account that received the token, where the source names it.
    pub buyer: Option<String>,
    /// The account that gave it up, where the source names it.
    pub seller: Option<String>,
    /// The transaction hash.
    pub tx: Option<String>,
}

/// The sale `event` records, if it is one: a fill of either side naming a token. A fill of a
/// bid (an accepted offer) is as much a sale as a fill of an ask; the book counts both.
pub fn sale_record(event: &ChainEvent) -> Option<SaleRecord> {
    let EventBody::Market(MarketEvent::Filled { price, parties, .. }) = &event.body else {
        return None;
    };
    let party = |role: PartyRole| {
        parties
            .iter()
            .find(|party: &&MarketParty| party.role == role)
            .map(|party| party.account.address.clone())
    };
    Some(SaleRecord {
        id: event.id,
        token: event.asset.clone()?,
        at: event.occurred_at,
        price: price.clone(),
        buyer: party(PartyRole::Buyer),
        seller: party(PartyRole::Seller),
        tx: event.tx.as_ref().map(|tx| tx.hash.clone()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chain_events::{
        AccountRef, AssetType, ChainRef, EventSource, HolderEvent, OfferScope, Order, Side, TxRef,
    };
    use std::str::FromStr;

    fn chain() -> ChainRef {
        ChainRef::from_str("eip155:4663").unwrap()
    }

    fn collection() -> AssetType {
        AssetType::new(
            chain(),
            "erc721",
            "0x88a85ef2c2fc428c2d22446572edf8622d6e4a96",
        )
        .unwrap()
    }

    fn envelope(body: EventBody) -> ChainEvent {
        ChainEvent::draft(
            chain(),
            collection(),
            body,
            1_790_000_000,
            EventSource::OpenseaStream,
        )
        .asset(TokenRef::new(collection(), Some("7")).unwrap())
        .tx(TxRef::new("0xabc", 0))
        .build("sale", 1_790_000_000)
    }

    fn account(n: u8) -> AccountRef {
        AccountRef::new(chain(), format!("0x{n:040x}"))
    }

    #[test]
    fn a_fill_is_a_sale_with_both_sides() {
        let event = envelope(EventBody::Market(MarketEvent::Filled {
            order: Order::Unknown,
            side: Side::Ask,
            price: Some(Price::native(5, 18)),
            parties: vec![
                MarketParty {
                    role: PartyRole::Seller,
                    account: account(1),
                },
                MarketParty {
                    role: PartyRole::Buyer,
                    account: account(2),
                },
            ],
        }));
        let sale = sale_record(&event).expect("a sale");
        assert_eq!(sale.id, event.id);
        assert_eq!(sale.price, Some(Price::native(5, 18)));
        assert_eq!(sale.seller.as_deref(), Some(account(1).address.as_str()));
        assert_eq!(sale.buyer.as_deref(), Some(account(2).address.as_str()));
        assert_eq!(sale.tx.as_deref(), Some("0xabc"));
    }

    #[test]
    fn a_movement_is_not_a_sale() {
        let event = envelope(EventBody::Holder(HolderEvent::transfer(
            account(1),
            account(2),
            1,
        )));
        assert_eq!(sale_record(&event), None);
    }

    #[test]
    fn a_batch_survives_json() {
        let batch = MarketBatch {
            envelopes: vec![envelope(EventBody::Market(MarketEvent::Filled {
                order: Order::Unknown,
                side: Side::Bid(OfferScope::Item),
                price: None,
                parties: Vec::new(),
            }))],
            gaps: vec![Gap { from: 1, to: 2 }],
            following: Some(Following {
                slug: "syndicaterh".to_string(),
            }),
        };
        let json = serde_json::to_string(&batch).unwrap();
        assert_eq!(serde_json::from_str::<MarketBatch>(&json).unwrap(), batch);
        // A batch from before `following` reads as not following.
        let older: MarketBatch = serde_json::from_str(r#"{"envelopes":[]}"#).unwrap();
        assert_eq!(older.following, None);
    }
}
