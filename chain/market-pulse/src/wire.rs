//! What travels on the pulse socket.
//!
//! The socket speaks ui-flow: [`PulseServerMessage`] carries a [`PulseSnapshot`] on
//! connect and [`PulseDelta`]s after it, and [`PulseClientMessage`] carries the one
//! thing a page ever sends, [`PulseAction::Authenticate`]. One kind of state per
//! socket, so a pulse client never has to decode another feed's events.

use chain_events::{AssetType, ChainRef, EventId, Price, TokenRef};
use serde::{Deserialize, Serialize};
use ui_flow_protocol::{ClientMessage, ServerMessage};

/// Where the pulse host accepts the socket.
pub const PULSE_PATH: &str = "/api/pulse";

/// Where a site's own worker hands its page a token. Public, by necessity.
pub const SITE_TOKEN_PATH: &str = "/api/pulse-token";

/// Where the pulse host issues one. Internal only: reached over a service binding with
/// the fleet's internal key, never from a browser.
pub const INTERNAL_TOKEN_PATH: &str = "/internal/pulse-token";

/// How long an upgraded socket has to present a valid token before it is closed.
pub const AUTH_TIMEOUT_SECS: u64 = 5;

/// Server to page.
pub type PulseServerMessage = ServerMessage<PulseSnapshot, PulseDelta, ()>;

/// Page to server.
pub type PulseClientMessage = ClientMessage<PulseAction>;

/// The one action a page sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PulseAction {
    /// The token the page's own site issued it. Sent as the first action rather than in
    /// the URL, because URLs end up in request logs.
    Authenticate { token: String },
}

/// Everything a page needs to draw the pulse from nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PulseSnapshot {
    /// The chain this pulse follows.
    pub chain: ChainRef,
    /// The collections being watched, with their stats.
    pub collections: Vec<CollectionPulse>,
    /// The feed, oldest first.
    pub recent: Vec<FeedEntry>,
    /// Whether the host is hearing the stream.
    pub live: Liveness,
}

/// One change to the pulse.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PulseDelta {
    /// Something happened.
    Event(PulseEvent),
    /// A collection's stats moved.
    Stats {
        collection: AssetType,
        stats: CollectionStats,
    },
    /// The host's hold on the stream changed.
    Liveness(Liveness),
    /// The host lost the stream for this long, and what happened in it is not on the
    /// pulse. The stream has no replay; this is the honest record of that.
    Gap(Gap),
    /// A collection joined the watch set.
    Watched(CollectionPulse),
    /// A collection left the watch set.
    Unwatched(AssetType),
}

/// One thing that happened, as a pulse draws it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PulseEvent {
    /// The envelope's id, so a delta that repeats a snapshot entry is recognised.
    pub id: EventId,
    /// Which collection.
    pub collection: AssetType,
    /// Which token.
    pub token: TokenRef,
    /// What happened to it.
    pub kind: PulseKind,
    /// Chain time, unix seconds.
    pub at: u64,
    /// The transaction hash, when there was one. Also what joins a sale to the transfer
    /// it implies — see [`crate::Feed`].
    pub tx: Option<String>,
}

/// What happened, carrying exactly what that fact states.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PulseKind {
    /// The token sold. `None` for an in-kind settlement nothing here can price — never
    /// zero, which would read as a free sale.
    Sale { price: Option<Price> },
    /// The token was listed, or re-priced.
    Listing { price: Price },
    /// The token was minted. Priced when the mint was itself a sale.
    Mint { price: Option<Price> },
    /// The token moved without a sale.
    Transfer,
}

/// A stretch of time the host was not hearing the stream, unix seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    pub from: u64,
    pub to: u64,
}

/// One entry in the feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[expect(
    clippy::large_enum_variant,
    reason = "a feed holds a few hundred entries; boxing every event to shrink the rare gap costs more than it saves"
)]
pub enum FeedEntry {
    Event(PulseEvent),
    Gap(Gap),
}

/// A watched collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionPulse {
    pub collection: AssetType,
    /// What a page calls it.
    pub name: String,
    pub stats: CollectionStats,
}

/// A collection's rolling numbers. The host keeps the windows; a page only draws them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionStats {
    pub sales_1h: u32,
    pub sales_24h: u32,
    /// Volume per currency, because a native-coin sale and a wrapped-coin sale do not
    /// sum without a rate nothing here has.
    pub volume_1h: Vec<Price>,
    pub volume_24h: Vec<Price>,
    pub mints_24h: u32,
    pub last_sale: Option<LastSale>,
    pub floor: Floor,
}

/// The most recent sale.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastSale {
    pub price: Option<Price>,
    pub at: u64,
}

/// The lowest active listing, and how the host knows it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[expect(
    clippy::large_enum_variant,
    reason = "one floor per watched collection; the size is irrelevant at that count"
)]
pub enum Floor {
    /// Not established yet: no listing seen and no REST check made.
    #[default]
    Unknown,
    /// Checked, and nothing is listed.
    Empty,
    /// The lowest listing.
    Listed {
        price: Price,
        token: TokenRef,
        source: FloorSource,
    },
}

/// What set the floor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FloorSource {
    /// The stream's listings, cancellations and sales.
    #[default]
    Stream,
    /// A REST check of the best listing, which wins when the two disagree: the stream
    /// can miss a cancellation and leave a phantom floor.
    Rest,
}

/// Whether the host is hearing the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Liveness {
    /// The follower has not connected yet.
    Starting,
    /// Connected, and the last frame or heartbeat reply arrived at `last_frame_at`.
    Live { last_frame_at: u64 },
    /// Lost the stream at `since`, and reconnecting.
    Reconnecting {
        since: u64,
        last_frame_at: Option<u64>,
    },
    /// The feed's switch is off. Sockets are refused while it is.
    Stopped,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn chain() -> ChainRef {
        ChainRef::from_str("eip155:4663").unwrap()
    }

    fn syndicate() -> AssetType {
        AssetType::new(
            chain(),
            "erc721",
            "0x88a85ef2c2fc428c2d22446572edf8622d6e4a96",
        )
        .unwrap()
    }

    fn token() -> TokenRef {
        TokenRef::new(syndicate(), Some("115792089237316195423570985008687907853")).unwrap()
    }

    fn wei() -> Price {
        // Above u64, so the string encoding is what carries it.
        Price::native(340_282_366_920_938_463_463_374_607_431_768_211_455, 18)
    }

    fn snapshot() -> PulseSnapshot {
        PulseSnapshot {
            chain: chain(),
            collections: vec![CollectionPulse {
                collection: syndicate(),
                name: "Syndicate".to_string(),
                stats: CollectionStats {
                    sales_24h: 2,
                    volume_24h: vec![wei()],
                    last_sale: Some(LastSale {
                        price: Some(wei()),
                        at: 1_790_000_000,
                    }),
                    floor: Floor::Listed {
                        price: wei(),
                        token: token(),
                        source: FloorSource::Rest,
                    },
                    ..CollectionStats::default()
                },
            }],
            recent: vec![
                FeedEntry::Event(PulseEvent {
                    id: EventId::try_from("0".repeat(31) + "1").unwrap(),
                    collection: syndicate(),
                    token: token(),
                    kind: PulseKind::Sale { price: Some(wei()) },
                    at: 1_790_000_000,
                    tx: Some("ab".repeat(32)),
                }),
                FeedEntry::Gap(Gap { from: 1, to: 2 }),
            ],
            live: Liveness::Reconnecting {
                since: 5,
                last_frame_at: None,
            },
        }
    }

    #[test]
    fn a_snapshot_survives_the_socket() {
        let message = PulseServerMessage::snapshot(snapshot(), 1, 1_790_000_001);
        let bytes = ui_flow_protocol::encode(&message).unwrap();
        match ui_flow_protocol::decode::<PulseServerMessage>(&bytes).unwrap() {
            PulseServerMessage::Snapshot { state, seq, .. } => {
                assert_eq!(state, snapshot());
                assert_eq!(seq, 1);
            }
            other => panic!("decoded {other:?}"),
        }
    }

    #[test]
    fn every_delta_survives_the_socket() {
        let deltas = vec![
            PulseDelta::Event(match &snapshot().recent[0] {
                FeedEntry::Event(event) => event.clone(),
                FeedEntry::Gap(_) => unreachable!(),
            }),
            PulseDelta::Stats {
                collection: syndicate(),
                stats: CollectionStats::default(),
            },
            PulseDelta::Liveness(Liveness::Live { last_frame_at: 9 }),
            PulseDelta::Liveness(Liveness::Stopped),
            PulseDelta::Gap(Gap { from: 3, to: 4 }),
            PulseDelta::Watched(snapshot().collections[0].clone()),
            PulseDelta::Unwatched(syndicate()),
        ];
        let message = PulseServerMessage::deltas(deltas.clone(), 7, 1);
        let bytes = ui_flow_protocol::encode(&message).unwrap();
        match ui_flow_protocol::decode::<PulseServerMessage>(&bytes).unwrap() {
            PulseServerMessage::Deltas { deltas: back, .. } => assert_eq!(back, deltas),
            other => panic!("decoded {other:?}"),
        }
    }

    #[test]
    fn prices_of_every_size_survive_the_socket() {
        // A real listing is a fraction of an ETH, inside the safe-integer range — the path
        // a test built only on a wei-scale price above u64 never takes. Zero and the
        // boundaries either side of 2^53 too.
        for wei in [
            0,
            1_000_000_000_000_000,
            9_007_199_254_740_991,
            9_007_199_254_740_992,
            u128::from(u64::MAX) + 1,
        ] {
            let price = Price::native(wei, 18);
            let deltas = vec![
                PulseDelta::Event(PulseEvent {
                    id: EventId::try_from("0".repeat(31) + "2").unwrap(),
                    collection: syndicate(),
                    token: token(),
                    kind: PulseKind::Listing {
                        price: price.clone(),
                    },
                    at: 1,
                    tx: None,
                }),
                PulseDelta::Stats {
                    collection: syndicate(),
                    stats: CollectionStats {
                        volume_24h: vec![price.clone()],
                        last_sale: Some(LastSale {
                            price: Some(price.clone()),
                            at: 1,
                        }),
                        ..CollectionStats::default()
                    },
                },
            ];
            let bytes = ui_flow_protocol::encode(&PulseServerMessage::deltas(deltas.clone(), 1, 1))
                .unwrap();
            match ui_flow_protocol::decode::<PulseServerMessage>(&bytes) {
                Ok(PulseServerMessage::Deltas { deltas: back, .. }) => {
                    assert_eq!(back, deltas, "{wei}")
                }
                other => panic!("{wei}: decoded {other:?}"),
            }
        }
    }

    #[test]
    fn the_token_travels_as_the_first_action() {
        let message = PulseClientMessage::action(
            ui_flow_protocol::OpId::from_raw(1),
            PulseAction::Authenticate {
                token: "claims.tag".to_string(),
            },
        );
        let bytes = ui_flow_protocol::encode(&message).unwrap();
        match ui_flow_protocol::decode::<PulseClientMessage>(&bytes).unwrap() {
            PulseClientMessage::Action { action, .. } => assert_eq!(
                action,
                PulseAction::Authenticate {
                    token: "claims.tag".to_string()
                }
            ),
            other => panic!("decoded {other:?}"),
        }
    }
}
