//! A chain event into a pulse event, or the reason it does not belong on a pulse.
//!
//! The host translates every envelope its follower produces, so this is where the pulse
//! decides what is worth drawing. A refusal is a named [`Skipped`] rather than `None`, so
//! the host can count what it dropped by kind and a new event family cannot vanish
//! without a match arm saying so.

use chain_events::{ChainEvent, EventBody, HolderKind, MarketEvent};

use crate::wire::{PulseEvent, PulseKind};

/// Why an event is not on the pulse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Skipped {
    /// The event names no token, so a page has nothing to draw it against.
    NoAsset,
    /// Supply was destroyed. Not hype.
    Burn,
    /// A trait or image change: collection-ownership's, not the pulse's.
    Metadata,
    /// A contract-level change.
    Admin,
    /// An offer. Measured as the bulk of a busy collection's volume, and noise on a page.
    Bid,
    /// A listing was withdrawn. The floor's business, which the host folds from the
    /// envelope itself; not a feed entry.
    Withdrawal,
    /// An order stopped being valid, for a reason the source does not state.
    Invalidated,
    /// An order became valid again.
    Reopened,
}

/// Translates one envelope.
pub fn pulse_event(event: &ChainEvent) -> Result<PulseEvent, Skipped> {
    let kind = kind(&event.body)?;
    let token = event.asset.clone().ok_or(Skipped::NoAsset)?;
    Ok(PulseEvent {
        id: event.id,
        collection: event.collection.clone(),
        token,
        kind,
        at: event.occurred_at,
        tx: event.tx.as_ref().map(|tx| tx.hash.clone()),
        // The envelope carries no picture; the book attaches one it was told about.
        image: None,
    })
}

fn kind(body: &EventBody) -> Result<PulseKind, Skipped> {
    match body {
        EventBody::Holder(movement) => match movement.kind {
            HolderKind::Mint => Ok(PulseKind::Mint { price: None }),
            HolderKind::Transfer => Ok(PulseKind::Transfer),
            HolderKind::Burn => Err(Skipped::Burn),
        },
        EventBody::Market(fact) => match fact {
            MarketEvent::Placed { side, price, .. } => match side.scope() {
                None => Ok(PulseKind::Listing {
                    price: price.clone(),
                }),
                Some(_) => Err(Skipped::Bid),
            },
            // Only Cardano states a re-price; on a pulse it is a listing at a new price.
            MarketEvent::Updated { price, .. } => Ok(PulseKind::Listing {
                price: price.clone(),
            }),
            // An accepted bid is a sale as much as a taken ask is.
            MarketEvent::Filled { price, .. } => Ok(PulseKind::Sale {
                price: price.clone(),
            }),
            MarketEvent::Cancelled { .. } => Err(Skipped::Withdrawal),
            MarketEvent::Invalidated { .. } => Err(Skipped::Invalidated),
            MarketEvent::Reopened { .. } => Err(Skipped::Reopened),
        },
        EventBody::Asset(_) => Err(Skipped::Metadata),
        EventBody::Admin(_) => Err(Skipped::Admin),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chain_events::{
        AccountRef, AssetType, ChainRef, EventSource, HolderEvent, MarketParty, OfferScope, Order,
        OrderRef, PartyRole, Price, Side, TokenRef, TxRef,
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

    fn token() -> TokenRef {
        TokenRef::new(collection(), Some("42")).unwrap()
    }

    fn envelope(body: EventBody) -> ChainEvent {
        ChainEvent::draft(
            chain(),
            collection(),
            body,
            1_790_000_000,
            EventSource::OpenseaStream,
        )
        .asset(token())
        .tx(TxRef::new("ab".repeat(32), 0))
        .build("d", 1_790_000_001)
    }

    fn account(address: &str) -> AccountRef {
        AccountRef::new(chain(), address)
    }

    fn eth(wei: u128) -> Price {
        Price::native(wei, 18)
    }

    #[test]
    fn a_sale_keeps_its_price_token_time_and_transaction() {
        let event = envelope(EventBody::Market(MarketEvent::Filled {
            order: Order::Unknown,
            side: Side::Ask,
            price: Some(eth(5)),
            parties: vec![MarketParty {
                role: PartyRole::Buyer,
                account: account("0x00000000000000000000000000000000000000bb"),
            }],
        }));
        let pulse = pulse_event(&event).unwrap();
        assert_eq!(
            pulse.kind,
            PulseKind::Sale {
                price: Some(eth(5))
            }
        );
        assert_eq!(pulse.id, event.id);
        assert_eq!(pulse.token, token());
        assert_eq!(pulse.at, 1_790_000_000);
        assert_eq!(pulse.tx.as_deref(), Some("ab".repeat(32).as_str()));
    }

    #[test]
    fn an_accepted_bid_is_a_sale() {
        let event = envelope(EventBody::Market(MarketEvent::Filled {
            order: Order::Unknown,
            side: Side::Bid(OfferScope::Collection),
            price: Some(eth(3)),
            parties: Vec::new(),
        }));
        assert!(matches!(
            pulse_event(&event).unwrap().kind,
            PulseKind::Sale { .. }
        ));
    }

    #[test]
    fn a_zero_address_transfer_is_a_mint_and_a_burn_is_skipped() {
        let zero = "0x0000000000000000000000000000000000000000";
        let holder = "0x00000000000000000000000000000000000000aa";
        let mint = envelope(EventBody::Holder(HolderEvent::transfer(
            account(zero),
            account(holder),
            1,
        )));
        assert_eq!(
            pulse_event(&mint).unwrap().kind,
            PulseKind::Mint { price: None }
        );
        let burn = envelope(EventBody::Holder(HolderEvent::transfer(
            account(holder),
            account(zero),
            1,
        )));
        assert_eq!(pulse_event(&burn), Err(Skipped::Burn));
    }

    #[test]
    fn a_listing_is_drawn_and_an_offer_is_not() {
        let listing = envelope(EventBody::Market(MarketEvent::Placed {
            order: OrderRef::new("0xorder"),
            side: Side::Ask,
            price: eth(7),
            parties: Vec::new(),
        }));
        assert_eq!(
            pulse_event(&listing).unwrap().kind,
            PulseKind::Listing { price: eth(7) }
        );
        let offer = envelope(EventBody::Market(MarketEvent::Placed {
            order: OrderRef::new("0xoffer"),
            side: Side::Bid(OfferScope::Item),
            price: eth(1),
            parties: Vec::new(),
        }));
        assert_eq!(pulse_event(&offer), Err(Skipped::Bid));
    }

    #[test]
    fn order_endings_other_than_a_sale_are_the_floors_business() {
        let cancelled = envelope(EventBody::Market(MarketEvent::Cancelled {
            order: Order::Named(OrderRef::new("0xorder")),
            side: None,
            price: None,
            parties: Vec::new(),
        }));
        assert_eq!(pulse_event(&cancelled), Err(Skipped::Withdrawal));
        let invalidated = envelope(EventBody::Market(MarketEvent::Invalidated {
            order: OrderRef::new("0xorder"),
        }));
        assert_eq!(pulse_event(&invalidated), Err(Skipped::Invalidated));
    }

    #[test]
    fn an_event_with_no_token_has_nothing_to_draw_against() {
        let event = ChainEvent::draft(
            chain(),
            collection(),
            EventBody::Holder(HolderEvent::new(HolderKind::Transfer)),
            1,
            EventSource::OpenseaStream,
        )
        .build("d", 1);
        assert_eq!(pulse_event(&event), Err(Skipped::NoAsset));
    }
}
