//! OpenSea's events API, translated into this vocabulary.
//!
//! Enabled by the `opensea-events` feature. The stream has no replay; `/events/collection/{slug}`
//! is the history, so a follower that was not listening catches up from it. That only works if
//! a fact read here and the same fact read from the stream become **the same envelope**: the
//! catch-up and the stream overlap where one hands over to the other, and the merge is by
//! [`EventId`](crate::EventId). So every body here is built exactly as
//! [`crate::opensea`] builds the stream's, from the same helpers, and the tests hold real
//! stream frames and their API counterparts to the same ids.
//!
//! Where the API differs from the stream, the difference is absorbed here:
//!
//! - **A mint** arrives as a `transfer` with `transfer_type: "mint"` whose `from_address` is
//!   the minter, not the zero address the stream writes. It is translated as a transfer from
//!   zero, which is the stream's body.
//! - **A listing** arrives typed `order` with `order_type: "listing"`; offers are skipped (the
//!   pulse does not draw them, and the stream filter does not carry them).
//! - **Times** are unix seconds rather than RFC 3339. Time is not part of an id.
//!
//! Cancellations are not in the events API; a floor is corrected by the best-listings check.

use chains::{AssetType, ChainRef, TokenRef};
use opensea_client::{
    AssetEvent, EventNft, OrderEvent, OrderType, SaleEvent, TransferEvent, TransferType,
};
use opensea_stream::EventType;

use crate::event::{AccountRef, ChainEvent, EventBody, EventSource, TxRef};
use crate::holder::HolderEvent;
use crate::market::{MarketEvent, MarketParty, PartyRole, Side};
use crate::opensea::{TranslateError, check_chain, order_of, price_parts, required_order};

const ZERO_ADDRESS: &str = "0x0000000000000000000000000000000000000000";

/// One event from the API, translated. Empty for what this vocabulary does not carry from
/// here: offers, and event types the client does not model.
pub fn from_opensea_event(
    event: &AssetEvent,
    collection: &AssetType,
    recorded_at: u64,
) -> Result<Vec<ChainEvent>, TranslateError> {
    match event {
        AssetEvent::Sale(sale) => sold(sale, collection, recorded_at),
        AssetEvent::Transfer(movement) => transferred(movement, collection, recorded_at),
        AssetEvent::Order(order) if order.order_type == OrderType::Listing => {
            listed(order, collection, recorded_at)
        }
        AssetEvent::Order(_) | AssetEvent::Other => Ok(Vec::new()),
    }
}

fn sold(
    sale: &SaleEvent,
    collection: &AssetType,
    recorded_at: u64,
) -> Result<Vec<ChainEvent>, TranslateError> {
    let chain = check_chain(collection, &sale.chain)?;
    let asset = asset_of(collection, &sale.nft)?;
    let seller = AccountRef::new(chain, sale.seller.clone());
    let buyer = AccountRef::new(chain, sale.buyer.clone());

    // As the stream's `sold`: the fill, then the movement it implies.
    let market = MarketEvent::Filled {
        order: order_of(&sale.order_hash),
        side: Side::Ask,
        price: Some(price_parts(
            sale.payment.quantity,
            &sale.payment.token_address,
            &sale.payment.symbol,
            sale.payment.decimals,
        )),
        parties: vec![
            MarketParty {
                role: PartyRole::Seller,
                account: seller.clone(),
            },
            MarketParty {
                role: PartyRole::Buyer,
                account: buyer.clone(),
            },
        ],
    };
    let market_discriminator = market.discriminator();
    let movement = HolderEvent::transfer(seller, buyer, sale.quantity);
    let movement_discriminator = movement.discriminator();
    let tx = tx(&sale.transaction);

    Ok(vec![
        draft(
            chain,
            collection,
            EventBody::Market(market),
            sale.event_timestamp,
        )
        .asset(asset.clone())
        .tx_maybe(tx.clone())
        .build(&market_discriminator, recorded_at),
        draft(
            chain,
            collection,
            EventBody::Holder(movement),
            sale.event_timestamp,
        )
        .asset(asset)
        .tx_maybe(tx)
        .build(&movement_discriminator, recorded_at),
    ])
}

fn transferred(
    movement: &TransferEvent,
    collection: &AssetType,
    recorded_at: u64,
) -> Result<Vec<ChainEvent>, TranslateError> {
    let chain = check_chain(collection, &movement.chain)?;
    let asset = asset_of(collection, &movement.nft)?;
    // The stream writes a mint from zero and a burn to zero; the API writes the minter on both
    // sides of a mint. The stream's shape is the body, so the ids agree.
    let (from, to) = match movement.transfer_type {
        TransferType::Mint => (ZERO_ADDRESS, movement.to_address.as_str()),
        TransferType::Burn => (movement.from_address.as_str(), ZERO_ADDRESS),
        TransferType::Transfer | TransferType::Other => {
            (movement.from_address.as_str(), movement.to_address.as_str())
        }
    };
    let body = HolderEvent::transfer(
        AccountRef::new(chain, from),
        AccountRef::new(chain, to),
        movement.quantity,
    );
    let discriminator = body.discriminator();

    Ok(vec![
        draft(
            chain,
            collection,
            EventBody::Holder(body),
            movement.event_timestamp,
        )
        .asset(asset)
        .tx_maybe(tx(&movement.transaction))
        .build(&discriminator, recorded_at),
    ])
}

fn listed(
    order: &OrderEvent,
    collection: &AssetType,
    recorded_at: u64,
) -> Result<Vec<ChainEvent>, TranslateError> {
    let chain = check_chain(collection, &order.chain)?;
    let Some(nft) = &order.asset else {
        // A listing names its item; one that does not is not a fact this can place.
        return Ok(Vec::new());
    };
    let asset = asset_of(collection, nft)?;
    let market = MarketEvent::Placed {
        order: required_order(&order.order_hash, EventType::ItemListed)?,
        side: Side::Ask,
        price: price_parts(
            order.payment.quantity,
            &order.payment.token_address,
            &order.payment.symbol,
            order.payment.decimals,
        ),
        parties: vec![MarketParty {
            role: PartyRole::Seller,
            account: AccountRef::new(chain, order.maker.clone()),
        }],
    };
    let discriminator = market.discriminator();

    Ok(vec![
        draft(
            chain,
            collection,
            EventBody::Market(market),
            order.event_timestamp,
        )
        .asset(asset)
        .build(&discriminator, recorded_at),
    ])
}

fn draft(
    chain: ChainRef,
    collection: &AssetType,
    body: EventBody,
    occurred_at: u64,
) -> crate::event::EventDraft {
    ChainEvent::draft(
        chain,
        collection.clone(),
        body,
        occurred_at,
        EventSource::OpenseaEvents,
    )
}

/// The token an event names, checked against the collection being watched.
fn asset_of(collection: &AssetType, nft: &EventNft) -> Result<TokenRef, TranslateError> {
    if !nft.contract.eq_ignore_ascii_case(collection.reference()) {
        return Err(TranslateError::CollectionMismatch {
            watched: collection.reference().to_owned(),
            payload: nft.contract.clone(),
        });
    }
    TokenRef::new(collection.clone(), Some(&nft.identifier)).map_err(TranslateError::Asset)
}

fn tx(transaction: &Option<String>) -> Option<TxRef> {
    transaction
        .as_ref()
        .filter(|hash| !hash.is_empty())
        .map(|hash| TxRef::new(hash.clone(), 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opensea::from_opensea;
    use opensea_client::{CollectionEvents, EventPayment};
    use opensea_stream::{EventStamp, StreamEvent};

    const ITEM_SOLD: &str =
        include_str!("../../../evm/opensea-stream/tests/fixtures/item_sold.json");
    const ITEM_TRANSFERRED: &str =
        include_str!("../../../evm/opensea-stream/tests/fixtures/item_transferred.json");
    const ITEM_LISTED: &str =
        include_str!("../../../evm/opensea-stream/tests/fixtures/item_listed.json");
    const EVENTS_MIXED: &str =
        include_str!("../../../evm/opensea-client/tests/fixtures/events_mixed_syndicaterh.json");
    const EVENTS_SALE: &str =
        include_str!("../../../evm/opensea-client/tests/fixtures/events_sale_syndicaterh.json");
    const EVENTS_MINT: &str =
        include_str!("../../../evm/opensea-client/tests/fixtures/events_mint_syndicaterh.json");

    /// A real stream frame, translated, with the collection its `nft_id` names.
    fn stream(raw: &str) -> (StreamEvent, Vec<ChainEvent>, AssetType) {
        let event = StreamEvent::from_wire(raw).unwrap().unwrap();
        let stamp = EventStamp::from_wire(raw).unwrap().unwrap();
        let nft_id = match &event {
            StreamEvent::ItemSold(sale) => sale.item.nft_id.clone(),
            StreamEvent::ItemTransferred(movement) => movement.item.nft_id.clone(),
            StreamEvent::ItemListed(listed) => listed.item.nft_id.clone(),
            other => panic!("not a fixture this test reads: {other:?}"),
        };
        let mut parts = nft_id.splitn(3, '/');
        let chain = opensea_stream::chain_ref(parts.next().unwrap()).unwrap();
        let collection = AssetType::new(chain, "erc721", parts.next().unwrap()).unwrap();
        let envelopes = from_opensea(&event, &stamp, &collection, 1).unwrap();
        (event, envelopes, collection)
    }

    fn nft(nft_id: &str) -> EventNft {
        let mut parts = nft_id.splitn(3, '/');
        let collection = parts.next().unwrap().to_string();
        EventNft {
            contract: parts.next().unwrap().to_string(),
            identifier: parts.next().unwrap().to_string(),
            collection,
            image_url: None,
            display_image_url: None,
        }
    }

    fn ids(envelopes: &[ChainEvent]) -> Vec<crate::EventId> {
        envelopes.iter().map(|envelope| envelope.id).collect()
    }

    #[test]
    fn a_sale_from_the_api_is_the_streams_sale_and_its_movement() {
        let (event, from_stream, collection) = stream(ITEM_SOLD);
        let StreamEvent::ItemSold(sale) = event else {
            panic!();
        };
        // The same trade, as the events API states it.
        let api = AssetEvent::Sale(SaleEvent {
            event_timestamp: 1_790_472_889,
            transaction: sale.transaction.as_ref().map(|tx| tx.hash.clone()),
            order_hash: sale.order_hash.clone(),
            chain: sale.chain.clone(),
            payment: EventPayment {
                quantity: sale.sale_price,
                token_address: sale.payment_token.address.clone(),
                decimals: sale.payment_token.decimals,
                symbol: sale.payment_token.symbol.clone(),
            },
            seller: sale.maker.address.clone(),
            buyer: sale.taker.as_ref().unwrap().address.clone(),
            quantity: u64::from(sale.quantity),
            nft: nft(&sale.item.nft_id),
        });
        let from_api = from_opensea_event(&api, &collection, 2).unwrap();
        assert_eq!(from_stream.len(), 2, "the fill and its movement");
        assert_eq!(ids(&from_api), ids(&from_stream));
        // The bodies agree whole, not only their hashes.
        for (api, stream) in from_api.iter().zip(&from_stream) {
            assert_eq!(api.body, stream.body);
            assert_eq!(api.asset, stream.asset);
            assert_eq!(api.tx, stream.tx);
            assert_eq!(api.source, EventSource::OpenseaEvents);
        }
    }

    #[test]
    fn a_transfer_from_the_api_is_the_streams_transfer() {
        let (event, from_stream, collection) = stream(ITEM_TRANSFERRED);
        let StreamEvent::ItemTransferred(movement) = event else {
            panic!();
        };
        let api = AssetEvent::Transfer(TransferEvent {
            event_timestamp: 1_790_472_889,
            transaction: movement.transaction.as_ref().map(|tx| tx.hash.clone()),
            chain: movement.chain.clone(),
            transfer_type: TransferType::Transfer,
            from_address: movement.from_account.address.clone(),
            to_address: movement.to_account.address.clone(),
            quantity: u64::from(movement.quantity),
            nft: nft(&movement.item.nft_id),
        });
        assert_eq!(
            ids(&from_opensea_event(&api, &collection, 2).unwrap()),
            ids(&from_stream)
        );
    }

    #[test]
    fn a_listing_from_the_api_is_the_streams_listing() {
        let (event, from_stream, collection) = stream(ITEM_LISTED);
        let StreamEvent::ItemListed(listed) = event else {
            panic!();
        };
        let api = AssetEvent::Order(OrderEvent {
            event_timestamp: 1_790_472_889,
            order_hash: listed.order_hash.clone(),
            chain: listed.chain.clone(),
            payment: EventPayment {
                quantity: listed.base_price,
                token_address: listed.payment_token.address.clone(),
                decimals: listed.payment_token.decimals,
                symbol: listed.payment_token.symbol.clone(),
            },
            order_type: OrderType::Listing,
            expiration_date: None,
            asset: Some(nft(&listed.item.nft_id)),
            quantity: 1,
            maker: listed.maker.address.clone(),
        });
        let from_api = from_opensea_event(&api, &collection, 2).unwrap();
        assert_eq!(ids(&from_api), ids(&from_stream));
        assert_eq!(from_api[0].body, from_stream[0].body);
    }

    #[test]
    fn an_api_mint_is_the_streams_mint_from_zero() {
        let page: CollectionEvents = serde_json::from_str(EVENTS_MINT).unwrap();
        let collection = AssetType::new(
            opensea_stream::chain_ref("robinhood").unwrap(),
            "erc721",
            "0x88a85ef2c2fc428c2d22446572edf8622d6e4a96",
        )
        .unwrap();
        let from_api = from_opensea_event(&page.asset_events[0], &collection, 2).unwrap();
        let EventBody::Holder(movement) = &from_api[0].body else {
            panic!();
        };
        assert_eq!(movement.kind, crate::HolderKind::Mint);

        // The stream's frame for the same mint: from the zero address.
        let AssetEvent::Transfer(mint) = &page.asset_events[0] else {
            panic!();
        };
        let frame = format!(
            r#"["1",null,"collection:syndicaterh","item_transferred",{{"event_type":"item_transferred","version":1,"sent_at":"2026-11-27T12:40:00.000000Z","payload":{{"chain":"robinhood","collection":{{"slug":"syndicaterh"}},"event_timestamp":"2026-11-27T12:40:00.000000Z","from_account":{{"address":"{ZERO_ADDRESS}"}},"item":{{"nft_id":"robinhood/0x88a85ef2c2fc428c2d22446572edf8622d6e4a96/{id}","permalink":"","chain":{{"name":"robinhood"}},"metadata":{{"name":null,"description":null,"background_color":null,"image_url":null,"animation_url":null,"metadata_url":null,"traits":null}}}},"quantity":1,"to_account":{{"address":"{to}"}},"transaction":{{"hash":"{tx}","timestamp":"1795802400"}}}}}}]"#,
            id = mint.nft.identifier,
            to = mint.to_address,
            tx = mint.transaction.as_deref().unwrap(),
        );
        let (_, from_stream, _) = stream(&frame);
        assert_eq!(ids(&from_api), ids(&from_stream));
    }

    #[test]
    fn a_real_api_page_translates_and_skips_nothing_it_should_carry() {
        let collection = AssetType::new(
            opensea_stream::chain_ref("robinhood").unwrap(),
            "erc721",
            "0x88a85ef2c2fc428c2d22446572edf8622d6e4a96",
        )
        .unwrap();
        let mixed: CollectionEvents = serde_json::from_str(EVENTS_MIXED).unwrap();
        let sale: CollectionEvents = serde_json::from_str(EVENTS_SALE).unwrap();
        let envelopes: Vec<ChainEvent> = mixed
            .asset_events
            .iter()
            .chain(&sale.asset_events)
            .flat_map(|event| from_opensea_event(event, &collection, 2).unwrap())
            .collect();
        // Five listings and a transfer, then a sale and its movement.
        assert_eq!(envelopes.len(), 8);
        assert!(
            envelopes
                .iter()
                .all(|e| e.source == EventSource::OpenseaEvents)
        );
        assert!(envelopes.iter().all(|e| e.asset.is_some()));
    }

    #[test]
    fn an_event_for_another_contract_is_refused_by_name() {
        let page: CollectionEvents = serde_json::from_str(EVENTS_SALE).unwrap();
        let elsewhere = AssetType::new(
            opensea_stream::chain_ref("robinhood").unwrap(),
            "erc721",
            "0x0000000000000000000000000000000000000001",
        )
        .unwrap();
        assert!(matches!(
            from_opensea_event(&page.asset_events[0], &elsewhere, 2),
            Err(TranslateError::CollectionMismatch { .. })
        ));
    }
}
