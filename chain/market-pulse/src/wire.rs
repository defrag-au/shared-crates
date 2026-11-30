//! What travels on the pulse socket.
//!
//! The socket speaks ui-flow: [`PulseServerMessage`] carries a [`PulseSnapshot`] on
//! connect and [`PulseDelta`]s after it, and [`PulseClientMessage`] carries the one
//! thing a page ever sends, [`PulseAction::Authenticate`]. One kind of state per
//! socket, so a pulse client never has to decode another feed's events.

use chain_events::{AssetType, ChainRef, Currency, EventId, Price, TokenRef};

use crate::token::Collections;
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
    /// Which of the pulse's collections the page wants — narrowed to its token's scope, never
    /// widened by it. The host answers with a snapshot of just those, and follows a collection
    /// only while some page wants it. Admitted pages start wanting everything.
    Follow { collections: Collections },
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
    /// What each currency the pulse has seen is worth in US dollars, for showing a price in
    /// both. Absent from a host that predates rates; empty until the host has fetched them.
    #[serde(default)]
    pub rates: Vec<UsdRate>,
    /// History the host is rebuilding in the background right now, per collection: so a page
    /// that connects mid-way says so too. Absent from a host that predates it.
    #[serde(default)]
    pub backfills: Vec<Backfill>,
}

/// History the host is rebuilding beside the live stream, for one collection, and where it
/// stands. Sent as [`PulseDelta::Backfill`] when it starts, rests and finishes; the snapshot
/// carries the ones not yet finished.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backfill {
    pub collection: AssetType,
    pub work: BackfillWork,
    pub state: BackfillState,
}

/// What is being rebuilt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackfillWork {
    /// The floor before the host watched, replayed from the marketplace's listing and sale
    /// history ([`FloorTrace::Estimated`]).
    FloorEstimate,
}

/// Where a backfill stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackfillState {
    /// Reading and replaying, since `started_at` (unix seconds).
    Running { started_at: u64 },
    /// Could not finish; tried again from `until` (unix seconds).
    Waiting { until: u64, reason: BackfillWait },
    /// Done: its result has been sent ([`PulseDelta::FloorHistory`]).
    Finished,
}

/// Why a backfill is waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackfillWait {
    /// Nothing anchors it yet: the floor now is not established.
    NoFloorYet,
    /// The marketplace could not be read.
    Unreachable,
}

/// What one whole unit of a currency is worth in US dollars, in cents, and when that was read.
///
/// Integer cents rather than a float: a rate is multiplied into wei-scale amounts, and the
/// page shows dollars and cents. A pulse shows a converted price as an approximation — the
/// rate is the marketplace's, refreshed every few minutes, not the price at the trade.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsdRate {
    pub currency: Currency,
    /// Cents per whole unit (`163278` is $1,632.78 an ETH).
    pub cents: u64,
    /// When the rate was read, unix seconds.
    pub at: u64,
}

impl UsdRate {
    /// Whether this rate is for `currency`. A contract currency matches by address, in any
    /// case: two payloads may spell one token's address differently, and its ticker is a label.
    pub fn prices(&self, currency: &Currency) -> bool {
        match (&self.currency, currency) {
            (Currency::Native, Currency::Native) => true,
            (Currency::Contract { address: a, .. }, Currency::Contract { address: b, .. }) => {
                a.eq_ignore_ascii_case(b)
            }
            (Currency::Asset(a), Currency::Asset(b)) => a == b,
            _ => false,
        }
    }
}

/// `price` in US cents, at the first rate in `rates` that prices its currency; `None` when no
/// rate does. Rounded down.
pub fn usd_cents(price: &Price, rates: &[UsdRate]) -> Option<u128> {
    let rate = rates.iter().find(|rate| rate.prices(&price.currency))?;
    let scale = 10u128.checked_pow(u32::from(price.decimals))?;
    price
        .amount
        .checked_mul(u128::from(rate.cents))
        .map(|scaled| scaled / scale)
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
    /// The USD rates changed: every rate, replacing the last set.
    Rates(Vec<UsdRate>),
    /// A catch-up finished: its marker goes in the feed, after the events it found — newest
    /// first, it heads the history it introduces.
    CaughtUp(CatchUp),
    /// A collection's floor series, whole, replacing what the page holds: sent when the host
    /// rebuilt the stretch before it was watching ([`FloorTrace::Estimated`]).
    FloorHistory {
        collection: AssetType,
        floor: Vec<FloorPoint>,
    },
    /// A background backfill started, is waiting, or finished.
    Backfill(Backfill),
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
    /// The token's picture on the marketplace's CDN, when its source named one. A page falls
    /// back to its own image service without it.
    #[serde(default)]
    pub image: Option<String>,
}

/// The canonical wrapped form of each chain's native coin: `(CAIP-2, contract)`. Wrapped ETH
/// is ETH, redeemable one for one, so a price in it is in the native unit — it plots on the
/// native axis and sums into native volume. Matched by **address**: a symbol is a label any
/// token can claim.
const WRAPPED_NATIVE: [(&str, &str); 2] = [
    // Robinhood Chain: OpenSea's payment token, `ethPrice` 1.0 (captured 2026-11-29).
    ("eip155:4663", "0x0bd7d308f8e1639fab988df18a8011f41eacad73"),
    ("eip155:1", "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2"),
];

/// Whether `currency` is `chain`'s native coin or its canonical wrapped form.
pub fn is_native_unit(chain: ChainRef, currency: &Currency) -> bool {
    match currency {
        Currency::Native => true,
        Currency::Contract { address, .. } => {
            let chain = chain.as_caip2();
            WRAPPED_NATIVE.iter().any(|(wrapped_chain, wrapped)| {
                *wrapped_chain == chain && wrapped.eq_ignore_ascii_case(address)
            })
        }
        Currency::Asset(_) => false,
    }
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

/// A catch-up the host made before its stream took over: the stretch it read back over, unix
/// seconds, and what it found. Shown in the feed after the caught-up events — above them,
/// newest first — so a page can tell history it was handed from events it watched arrive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatchUp {
    pub from: u64,
    pub to: u64,
    /// Events the catch-up added to the feed.
    pub events: u32,
    /// Of those, sales.
    pub sales: u32,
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
    CaughtUp(CatchUp),
}

/// A watched collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionPulse {
    pub collection: AssetType,
    /// What a page calls it.
    pub name: String,
    pub stats: CollectionStats,
    /// The last day's sales and floor, for charting. Absent from a host that predates it.
    #[serde(default)]
    pub history: History,
}

/// How far back a [`History`] reaches: the pulse's longest window.
pub const HISTORY_SECS: u64 = 24 * 60 * 60;

/// Points kept per series. A phone-width chart has fewer pixels than this; a mint hour has
/// more sales, and the newest are the ones kept.
pub const MAX_HISTORY_POINTS: usize = 300;

/// A collection's last day as points: every priced sale, and the floor as a step series.
///
/// The host sends it whole in the snapshot (and with `Watched`); after that a page extends it
/// from the deltas it already gets — [`History::record_sale`] for a priced sale event,
/// [`History::record_floor`] for a stats delta whose floor moved — and calls
/// [`History::prune`] as time passes. No delta carries history of its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct History {
    /// Priced sales, oldest first.
    pub sales: Vec<SalePoint>,
    /// Each change of the native floor, oldest first: the floor was `price` from `at` until
    /// the next point. The first point may predate the window — it is the floor the window
    /// opened on.
    pub floor: Vec<FloorPoint>,
}

/// One priced sale.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SalePoint {
    /// The sale's event id, so a delta repeating a snapshot point is recognised.
    pub id: EventId,
    /// Chain time, unix seconds.
    pub at: u64,
    pub price: Price,
}

/// The native floor from `at` (unix seconds, host time) on. `None`: no floor — nothing
/// listed, or not established.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FloorPoint {
    pub at: u64,
    pub price: Option<Price>,
    /// How the host knows it. Absent from a host that predates estimates: observed.
    #[serde(default)]
    pub trace: FloorTrace,
}

impl FloorPoint {
    /// A step the host held as it happened.
    pub fn observed(at: u64, price: Option<Price>) -> Self {
        Self {
            at,
            price,
            trace: FloorTrace::Observed,
        }
    }

    /// A step rebuilt afterwards.
    pub fn estimated(at: u64, price: Option<Price>) -> Self {
        Self {
            at,
            price,
            trace: FloorTrace::Estimated,
        }
    }
}

/// How a floor step is known.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FloorTrace {
    /// The host held the floor then: the stream's asks and the REST check.
    #[default]
    Observed,
    /// Rebuilt afterwards by replaying the marketplace's listing and sale history — which has
    /// no cancellations, so it can read low. A page draws it as an estimate.
    Estimated,
}

impl History {
    /// Adds a sale in time order, unless its id is already held. Whether it was added.
    pub fn record_sale(&mut self, point: SalePoint) -> bool {
        if self.sales.iter().any(|held| held.id == point.id) {
            return false;
        }
        let at = self.sales.partition_point(|held| held.at <= point.at);
        self.sales.insert(at, point);
        if self.sales.len() > MAX_HISTORY_POINTS {
            self.sales.remove(0);
        }
        true
    }

    /// Adds a floor step, unless the floor is unchanged or the step is older than the last.
    /// Whether it was added.
    pub fn record_floor(&mut self, point: FloorPoint) -> bool {
        match self.floor.last() {
            // The same price is a step only where an estimate hands over to an observation.
            Some(last)
                if (last.price == point.price && last.trace == point.trace)
                    || last.at > point.at =>
            {
                false
            }
            None if point.price.is_none() => false,
            _ => {
                self.floor.push(point);
                if self.floor.len() > MAX_HISTORY_POINTS {
                    self.floor.remove(0);
                }
                true
            }
        }
    }

    /// Drops what has left the window at `now`: sales older than a day, and floor steps
    /// superseded before the window opened (the one in force when it opened is kept).
    pub fn prune(&mut self, now: u64) {
        let opened = now.saturating_sub(HISTORY_SECS);
        self.sales.retain(|sale| sale.at >= opened);
        let superseded = self
            .floor
            .iter()
            .skip(1)
            .take_while(|step| step.at <= opened)
            .count();
        self.floor.drain(..superseded);
    }

    /// The floor in force at `at`, by the steps held.
    pub fn floor_at(&self, at: u64) -> Option<&Price> {
        self.floor
            .iter()
            .take_while(|step| step.at <= at)
            .last()
            .and_then(|step| step.price.as_ref())
    }
}

impl Floor {
    /// The listed price, if any.
    pub fn price(&self) -> Option<&Price> {
        match self {
            Floor::Listed { price, .. } => Some(price),
            Floor::Unknown | Floor::Empty => None,
        }
    }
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
    /// When the floor's price last changed, unix seconds (host time): where a page puts the
    /// step this stats delta adds to [`History::floor`].
    #[serde(default)]
    pub floor_since: Option<u64>,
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
    /// Connected, and reading back what was missed since `since` (unix seconds) before the
    /// stream takes over.
    CatchingUp { since: u64 },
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
                    floor_since: Some(1_789_999_000),
                    ..CollectionStats::default()
                },
                history: History {
                    sales: vec![SalePoint {
                        id: EventId::try_from("0".repeat(31) + "1").unwrap(),
                        at: 1_790_000_000,
                        price: wei(),
                    }],
                    floor: vec![
                        FloorPoint::estimated(1_789_990_000, None),
                        FloorPoint::observed(1_789_999_000, Some(wei())),
                    ],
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
                    image: Some("https://i2c.seadn.io/robinhood/0x88a8/ab/cd.png".to_string()),
                }),
                FeedEntry::Gap(Gap { from: 1, to: 2 }),
            ],
            live: Liveness::Reconnecting {
                since: 5,
                last_frame_at: None,
            },
            rates: vec![eth_rate(), weth_rate()],
            backfills: vec![Backfill {
                collection: syndicate(),
                work: BackfillWork::FloorEstimate,
                state: BackfillState::Waiting {
                    until: 9,
                    reason: BackfillWait::NoFloorYet,
                },
            }],
        }
    }

    fn eth_rate() -> UsdRate {
        UsdRate {
            currency: Currency::Native,
            cents: 163_278,
            at: 1_790_000_000,
        }
    }

    fn weth_rate() -> UsdRate {
        UsdRate {
            currency: Currency::Contract {
                address: "0x0bd7d308f8e1639fab988df18a8011f41eacad73".to_string(),
                symbol: "WETH".to_string(),
            },
            cents: 163_381,
            at: 1_790_000_000,
        }
    }

    #[test]
    fn a_price_converts_at_its_own_currencys_rate() {
        let rates = [eth_rate(), weth_rate()];
        // 0.0539 ETH at $1,632.78 is $88.00 (rounded down to the cent).
        assert_eq!(
            usd_cents(&Price::native(53_900_000_000_000_000, 18), &rates),
            Some(8_800)
        );
        // WETH at its own rate, matched by address whatever its case.
        let weth = Price::contract(
            1_000_000_000_000_000_000,
            "0x0BD7D308F8E1639FAB988DF18A8011F41EACAD73",
            "WETH",
            18,
        );
        assert_eq!(usd_cents(&weth, &rates), Some(163_381));
        // No rate, no dollars: never a guess from another currency's.
        let other = Price::contract(1, "0xusdg", "USDG", 6);
        assert_eq!(usd_cents(&other, &rates), None);
        assert_eq!(usd_cents(&Price::native(1, 18), &[]), None);
    }

    #[test]
    fn a_snapshot_from_a_host_without_rates_still_reads() {
        // A host deployed before rates existed sends no `rates` at all.
        #[derive(Serialize)]
        struct Old {
            chain: ChainRef,
            collections: Vec<CollectionPulse>,
            recent: Vec<FeedEntry>,
            live: Liveness,
        }
        let old = Old {
            chain: chain(),
            collections: Vec::new(),
            recent: Vec::new(),
            live: Liveness::Starting,
        };
        let bytes = ui_flow_protocol::encode(&old).unwrap();
        let back: PulseSnapshot = ui_flow_protocol::decode(&bytes).unwrap();
        assert!(back.rates.is_empty());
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
                FeedEntry::Gap(_) | FeedEntry::CaughtUp(_) => unreachable!(),
            }),
            PulseDelta::Stats {
                collection: syndicate(),
                stats: CollectionStats::default(),
            },
            PulseDelta::Liveness(Liveness::Live { last_frame_at: 9 }),
            PulseDelta::Liveness(Liveness::Stopped),
            PulseDelta::Liveness(Liveness::CatchingUp { since: 7 }),
            PulseDelta::CaughtUp(CatchUp {
                from: 1,
                to: 9,
                events: 30,
                sales: 4,
            }),
            PulseDelta::Gap(Gap { from: 3, to: 4 }),
            PulseDelta::Watched(snapshot().collections[0].clone()),
            PulseDelta::Unwatched(syndicate()),
            PulseDelta::Rates(vec![eth_rate(), weth_rate()]),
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
                    image: None,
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

    fn sale_point(n: u8, at: u64, wei: u128) -> SalePoint {
        SalePoint {
            id: EventId::try_from(format!("{n:032x}")).unwrap(),
            at,
            price: Price::native(wei, 18),
        }
    }

    #[test]
    fn sales_land_in_time_order_once_each_and_keep_the_newest() {
        let mut history = History::default();
        assert!(history.record_sale(sale_point(1, 300, 3)));
        assert!(history.record_sale(sale_point(2, 100, 1)));
        assert!(!history.record_sale(sale_point(1, 300, 3)));
        assert!(history.record_sale(sale_point(3, 200, 2)));
        let at: Vec<u64> = history.sales.iter().map(|sale| sale.at).collect();
        assert_eq!(at, [100, 200, 300]);
    }

    #[test]
    fn a_full_series_drops_its_oldest_point() {
        let mut history = History::default();
        for n in 0..MAX_HISTORY_POINTS {
            history.record_sale(SalePoint {
                id: EventId::try_from(format!("{n:032x}")).unwrap(),
                at: 1_000 + n as u64,
                price: Price::native(1, 18),
            });
        }
        assert!(history.record_sale(SalePoint {
            id: EventId::try_from("f".repeat(32)).unwrap(),
            at: 5_000,
            price: Price::native(9, 18),
        }));
        assert_eq!(history.sales.len(), MAX_HISTORY_POINTS);
        assert_eq!(history.sales[0].at, 1_001);
        assert_eq!(history.sales.last().unwrap().at, 5_000);
    }

    #[test]
    fn wrapped_eth_is_the_native_unit_by_address_not_by_name() {
        let weth = |address: &str| Price::contract(1, address, "WETH", 18).currency;
        assert!(is_native_unit(chain(), &Currency::Native));
        assert!(is_native_unit(
            chain(),
            &weth("0x0BD7D308F8E1639FAB988DF18A8011F41EACAD73")
        ));
        // A token calling itself WETH is not WETH.
        assert!(!is_native_unit(
            chain(),
            &weth("0x0000000000000000000000000000000000000001")
        ));
        // Mainnet's WETH is not Robinhood Chain's.
        assert!(!is_native_unit(
            chain(),
            &weth("0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2")
        ));
    }

    #[test]
    fn the_floor_is_a_step_only_when_its_price_changes() {
        let mut history = History::default();
        // No floor to begin with is not a step.
        let five = || Some(Price::native(5, 18));
        assert!(!history.record_floor(FloorPoint::observed(1, None)));
        assert!(history.record_floor(FloorPoint::observed(10, five())));
        assert!(!history.record_floor(FloorPoint::observed(20, five())));
        // An older step than the last cannot rewrite it.
        assert!(!history.record_floor(FloorPoint::observed(5, Some(Price::native(4, 18)))));
        assert!(history.record_floor(FloorPoint::observed(30, None)));
        assert_eq!(history.floor_at(15), five().as_ref());
        assert_eq!(history.floor_at(35), None);
        assert_eq!(history.floor_at(5), None);
    }

    #[test]
    fn an_observation_takes_over_from_an_estimate_even_at_the_same_price() {
        let mut history = History::default();
        let five = || Some(Price::native(5, 18));
        assert!(history.record_floor(FloorPoint::estimated(10, five())));
        assert!(history.record_floor(FloorPoint::observed(20, five())));
        assert_eq!(history.floor.len(), 2);
        assert_eq!(history.floor[1].trace, FloorTrace::Observed);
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

    #[test]
    fn a_page_says_which_collections_it_wants() {
        let follow = PulseAction::Follow {
            collections: Collections::Only(vec![syndicate()]),
        };
        let message =
            PulseClientMessage::action(ui_flow_protocol::OpId::from_raw(2), follow.clone());
        let bytes = ui_flow_protocol::encode(&message).unwrap();
        match ui_flow_protocol::decode::<PulseClientMessage>(&bytes).unwrap() {
            PulseClientMessage::Action { action, .. } => assert_eq!(action, follow),
            other => panic!("decoded {other:?}"),
        }
    }
}
