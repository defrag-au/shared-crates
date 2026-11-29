//! The host's side: everything a pulse host keeps, and the deltas each change produces.
//!
//! A pulse host is a thin shell around one [`PulseBook`]: it feeds it envelopes as the
//! follower produces them, calls [`PulseBook::restat`] on its alarm so the rolling
//! windows move with nothing happening, sends the deltas each call returns, and writes
//! the book to storage. The book serialises whole, so a restarted host loses nothing it
//! had written.
//!
//! # Rolling windows
//!
//! Sales and mints are kept as ticks for 24 hours and counted against the caller's
//! `now`. Each tick carries its envelope id, so an envelope delivered twice — a replay, a
//! reconnect — is counted once.
//!
//! # The stream floor
//!
//! The lowest live ask, folded from the order lifecycle:
//!
//! - `Placed` (an ask) opens an order and `Updated` re-prices it;
//! - `Invalidated` parks it — the source does not say it was withdrawn — and `Reopened`
//!   brings it back at the terms it had;
//! - `Cancelled` and a `Filled` naming the order close it;
//! - any sale, transfer or burn of a token closes every ask on that token, because its
//!   owner changed and the old owner's listings cannot be filled.
//!
//! Only asks in the chain's native coin set the floor: an ask in another currency does
//! not compare without a rate. The stream cannot prove an empty book, so a book with no
//! asks reports [`Floor::Unknown`], not [`Floor::Empty`] — that takes a REST check.
//!
//! # The REST check
//!
//! The stream has no replay, so a missed cancellation leaves a phantom floor. A host
//! periodically asks the marketplace for the cheapest live listing and hands the answer to
//! [`PulseBook::check_floor`], and **REST wins**:
//!
//! - a listing drops every native ask cheaper than it — those are phantoms — and joins the
//!   book carrying its expiry, so the floor reads [`FloorSource::Rest`] until the stream
//!   says something newer about it;
//! - an empty answer drops every native ask and marks the book *checked empty*, so it reads
//!   [`Floor::Empty`] — and keeps reading it while the stream accounts for every change,
//!   until a gap means it may not have.
//!
//! Envelopes carry no listing expiry, so a stream ask lingers until the token moves or a
//! REST check clears it; an ask the REST check supplied lapses at its own end.

use std::collections::VecDeque;

use chain_events::{
    AssetType, ChainEvent, ChainRef, Currency, EventBody, EventId, HolderKind, MarketEvent, Order,
    Price, Side, TokenRef,
};
use serde::{Deserialize, Serialize};

use crate::feed::{Admitted, Feed, FeedLimits};
use crate::translate::pulse_event;
use crate::wire::{
    CollectionPulse, CollectionStats, Floor, FloorSource, Gap, LastSale, Liveness, PulseDelta,
    PulseSnapshot,
};

const HOUR_SECS: u64 = 60 * 60;
const DAY_SECS: u64 = 24 * HOUR_SECS;

/// Live asks kept per collection. Past it, the dearest are dropped: they are the ones
/// furthest from the floor.
const MAX_ASKS: usize = 5_000;

/// A collection the host is asked to watch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Watch {
    pub collection: AssetType,
    pub name: String,
}

/// What a REST check of a collection's cheapest native listing found.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "one per collection per floor check, passed by value once; boxing buys nothing"
)]
pub enum RestFloor {
    /// Nothing is listed in the chain's native coin.
    Empty,
    /// The cheapest native listing.
    Listed {
        order: String,
        token: TokenRef,
        price: Price,
        /// When it lapses, unix seconds, where the marketplace says.
        ends_at: Option<u64>,
    },
}

/// What an ingest did, for the host's logs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IngestReport {
    /// New feed entries.
    pub added: u32,
    /// Merged into an entry already in the feed.
    pub merged: u32,
    /// Already in the feed.
    pub duplicates: u32,
    /// Folded into stats or the floor but not drawn (offers, withdrawals, metadata …).
    pub skipped: u32,
    /// For a collection the book is not watching: ignored entirely.
    pub unwatched: u32,
}

/// Everything a pulse host keeps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PulseBook {
    chain: ChainRef,
    collections: Vec<CollectionBook>,
    feed: Feed,
    live: Liveness,
}

impl PulseBook {
    /// An empty book for `chain`, watching nothing.
    pub fn new(chain: ChainRef, limits: FeedLimits) -> Self {
        Self {
            chain,
            collections: Vec::new(),
            feed: Feed::new(limits),
            live: Liveness::Starting,
        }
    }

    pub fn chain(&self) -> ChainRef {
        self.chain
    }

    /// Whether `collection` is being watched.
    pub fn watches(&self, collection: &AssetType) -> bool {
        self.book(collection).is_some()
    }

    /// Makes the watch set `watch`, in that order: collections not in it leave (with
    /// their feed entries), new ones join, and a renamed one is announced again.
    /// Collections on another chain are ignored.
    pub fn set_watch(&mut self, watch: Vec<Watch>) -> Vec<PulseDelta> {
        let chain = self.chain;
        let watch: Vec<Watch> = watch
            .into_iter()
            .filter(|wanted| wanted.collection.chain() == chain)
            .collect();
        let mut deltas = Vec::new();

        let mut kept = Vec::new();
        for book in std::mem::take(&mut self.collections) {
            if watch
                .iter()
                .any(|wanted| wanted.collection == book.collection)
            {
                kept.push(book);
            } else {
                self.feed.forget(&book.collection);
                deltas.push(PulseDelta::Unwatched(book.collection));
            }
        }

        for wanted in watch {
            if self
                .collections
                .iter()
                .any(|book| book.collection == wanted.collection)
            {
                continue; // listed twice
            }
            match kept
                .iter()
                .position(|book| book.collection == wanted.collection)
            {
                Some(index) => {
                    let mut book = kept.swap_remove(index);
                    if book.name != wanted.name {
                        book.name = wanted.name;
                        deltas.push(PulseDelta::Watched(book.pulse()));
                    }
                    self.collections.push(book);
                }
                None => {
                    let book = CollectionBook::new(wanted);
                    deltas.push(PulseDelta::Watched(book.pulse()));
                    self.collections.push(book);
                }
            }
        }
        deltas
    }

    /// Folds a batch of envelopes in. Returns the deltas to send — each new or merged
    /// event, then the stats that moved — and what was done with each envelope.
    pub fn ingest(&mut self, events: &[ChainEvent], now: u64) -> (Vec<PulseDelta>, IngestReport) {
        let mut deltas = Vec::new();
        let mut report = IngestReport::default();
        for event in events {
            let Some(book) = self.book_mut(&event.collection) else {
                report.unwatched += 1;
                continue;
            };
            book.observe(event);
            match pulse_event(event) {
                Ok(pulse) => match self.feed.push(pulse.clone()) {
                    // The raw event, merged or not: the page runs the same merge.
                    Admitted::Added => {
                        report.added += 1;
                        deltas.push(PulseDelta::Event(pulse));
                    }
                    Admitted::Merged { .. } => {
                        report.merged += 1;
                        deltas.push(PulseDelta::Event(pulse));
                    }
                    Admitted::Duplicate => report.duplicates += 1,
                },
                Err(_) => report.skipped += 1,
            }
        }
        deltas.extend(self.restat(now));
        (deltas, report)
    }

    /// Moves the rolling windows to `now`. A delta for every collection whose stats
    /// changed since they were last sent.
    pub fn restat(&mut self, now: u64) -> Vec<PulseDelta> {
        self.collections
            .iter_mut()
            .filter_map(|book| book.restat(now))
            .collect()
    }

    /// The host's hold on the stream. A delta only when it changed.
    pub fn set_liveness(&mut self, live: Liveness) -> Option<PulseDelta> {
        (self.live != live).then(|| {
            self.live = live;
            PulseDelta::Liveness(live)
        })
    }

    pub fn liveness(&self) -> Liveness {
        self.live
    }

    /// Records a stretch the host was not hearing the stream. A book checked empty is no
    /// longer vouched for: something may have been listed in the gap.
    pub fn gap(&mut self, gap: Gap) -> PulseDelta {
        self.feed.push_gap(gap);
        for book in &mut self.collections {
            book.emptiness = Emptiness::Unproven;
        }
        PulseDelta::Gap(gap)
    }

    /// Applies a REST check of `collection`'s floor — see the module docs for why REST
    /// wins. A delta when the collection's stats changed; `None` for a collection the book
    /// does not watch.
    pub fn check_floor(
        &mut self,
        collection: &AssetType,
        found: RestFloor,
        now: u64,
    ) -> Option<PulseDelta> {
        let book = self.book_mut(collection)?;
        book.apply_rest(found);
        book.restat(now)
    }

    /// What a newly connected page is sent.
    pub fn snapshot(&self) -> PulseSnapshot {
        PulseSnapshot {
            chain: self.chain,
            collections: self.collections.iter().map(CollectionBook::pulse).collect(),
            recent: self.feed.to_vec(),
            live: self.live,
        }
    }

    fn book(&self, collection: &AssetType) -> Option<&CollectionBook> {
        self.collections
            .iter()
            .find(|book| &book.collection == collection)
    }

    fn book_mut(&mut self, collection: &AssetType) -> Option<&mut CollectionBook> {
        self.collections
            .iter_mut()
            .find(|book| &book.collection == collection)
    }
}

/// One counted sale or mint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Tick {
    id: EventId,
    at: u64,
    price: Option<Price>,
}

/// One live ask.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Ask {
    order: String,
    token: TokenRef,
    price: Price,
    /// Which feed told the book about it.
    #[serde(default)]
    source: FloorSource,
    /// When it lapses, unix seconds. Only a REST check says.
    #[serde(default)]
    ends_at: Option<u64>,
}

impl Ask {
    fn is_native(&self) -> bool {
        self.price.currency == Currency::Native
    }

    fn is_live(&self, now: u64) -> bool {
        self.ends_at.is_none_or(|end| end > now)
    }
}

/// Whether a book with no asks is known to be empty.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
enum Emptiness {
    /// Nothing proves it: the stream cannot.
    #[default]
    Unproven,
    /// A REST check found nothing, and the stream has been heard throughout since.
    Checked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CollectionBook {
    collection: AssetType,
    name: String,
    sales: VecDeque<Tick>,
    mints: VecDeque<Tick>,
    last_sale: Option<LastSale>,
    asks: Vec<Ask>,
    /// Invalidated asks, kept so a `Reopened` can bring them back at their terms.
    parked: Vec<Ask>,
    #[serde(default)]
    emptiness: Emptiness,
    /// The stats last sent, so only a change produces a delta.
    published: CollectionStats,
}

impl CollectionBook {
    fn new(watch: Watch) -> Self {
        Self {
            collection: watch.collection,
            name: watch.name,
            sales: VecDeque::new(),
            mints: VecDeque::new(),
            last_sale: None,
            asks: Vec::new(),
            parked: Vec::new(),
            emptiness: Emptiness::Unproven,
            published: CollectionStats::default(),
        }
    }

    fn apply_rest(&mut self, found: RestFloor) {
        match found {
            RestFloor::Empty => {
                self.asks.retain(|ask| !ask.is_native());
                self.emptiness = Emptiness::Checked;
            }
            RestFloor::Listed {
                order,
                token,
                price,
                ends_at,
            } => {
                let floor = price.amount;
                self.asks
                    .retain(|ask| !(ask.is_native() && ask.price.amount < floor));
                self.close_order(&order);
                self.asks.push(Ask {
                    order,
                    token,
                    price,
                    source: FloorSource::Rest,
                    ends_at,
                });
                self.bound_asks();
            }
        }
    }

    fn pulse(&self) -> CollectionPulse {
        CollectionPulse {
            collection: self.collection.clone(),
            name: self.name.clone(),
            stats: self.published.clone(),
        }
    }

    fn observe(&mut self, event: &ChainEvent) {
        let token = event.asset.as_ref();
        match &event.body {
            EventBody::Holder(movement) => {
                if movement.kind == HolderKind::Mint {
                    record(&mut self.mints, event.id, event.occurred_at, None);
                }
                if let Some(token) = token {
                    self.close_token(token);
                }
            }
            EventBody::Market(fact) => self.observe_market(fact, event, token),
            EventBody::Asset(_) | EventBody::Admin(_) => {}
        }
    }

    fn observe_market(&mut self, fact: &MarketEvent, event: &ChainEvent, token: Option<&TokenRef>) {
        match fact {
            MarketEvent::Placed {
                order,
                side: Side::Ask,
                price,
                ..
            } => {
                let Some(token) = token else { return };
                self.close_order(&order.id);
                self.asks.push(Ask {
                    order: order.id.clone(),
                    token: token.clone(),
                    price: price.clone(),
                    source: FloorSource::Stream,
                    ends_at: None,
                });
                self.bound_asks();
            }
            MarketEvent::Placed { .. } => {}
            MarketEvent::Updated { order, price } => {
                if let Some(ask) = self.asks.iter_mut().find(|ask| ask.order == order.id) {
                    ask.price = price.clone();
                    ask.source = FloorSource::Stream;
                }
            }
            MarketEvent::Invalidated { order } => {
                if let Some(index) = self.asks.iter().position(|ask| ask.order == order.id) {
                    let ask = self.asks.swap_remove(index);
                    self.parked.push(ask);
                    if self.parked.len() > MAX_ASKS {
                        self.parked.remove(0);
                    }
                }
            }
            MarketEvent::Reopened { order } => {
                if let Some(index) = self.parked.iter().position(|ask| ask.order == order.id) {
                    let ask = self.parked.swap_remove(index);
                    self.asks.push(ask);
                    self.bound_asks();
                }
            }
            MarketEvent::Cancelled { order, .. } => {
                if let Order::Named(order) = order {
                    self.close_order(&order.id);
                }
            }
            MarketEvent::Filled { order, price, .. } => {
                if record(&mut self.sales, event.id, event.occurred_at, price.clone())
                    && self
                        .last_sale
                        .as_ref()
                        .is_none_or(|last| last.at <= event.occurred_at)
                {
                    self.last_sale = Some(LastSale {
                        price: price.clone(),
                        at: event.occurred_at,
                    });
                }
                if let Order::Named(order) = order {
                    self.close_order(&order.id);
                }
                if let Some(token) = token {
                    self.close_token(token);
                }
            }
        }
    }

    fn close_order(&mut self, order: &str) {
        self.asks.retain(|ask| ask.order != order);
        self.parked.retain(|ask| ask.order != order);
    }

    fn close_token(&mut self, token: &TokenRef) {
        self.asks.retain(|ask| &ask.token != token);
        self.parked.retain(|ask| &ask.token != token);
    }

    fn bound_asks(&mut self) {
        if self.asks.len() > MAX_ASKS {
            self.asks.sort_by_key(|ask| ask.price.amount);
            self.asks.truncate(MAX_ASKS);
        }
    }

    fn floor(&self, now: u64) -> Floor {
        let lowest = self
            .asks
            .iter()
            .filter(|ask| ask.is_native() && ask.is_live(now))
            .min_by_key(|ask| ask.price.amount);
        match (lowest, self.emptiness) {
            (Some(ask), _) => Floor::Listed {
                price: ask.price.clone(),
                token: ask.token.clone(),
                source: ask.source,
            },
            (None, Emptiness::Checked) => Floor::Empty,
            (None, Emptiness::Unproven) => Floor::Unknown,
        }
    }

    fn restat(&mut self, now: u64) -> Option<PulseDelta> {
        let day_ago = now.saturating_sub(DAY_SECS);
        let hour_ago = now.saturating_sub(HOUR_SECS);
        self.sales.retain(|tick| tick.at >= day_ago);
        self.mints.retain(|tick| tick.at >= day_ago);
        self.asks.retain(|ask| ask.is_live(now));
        self.parked.retain(|ask| ask.is_live(now));

        let last_hour: Vec<&Tick> = self
            .sales
            .iter()
            .filter(|tick| tick.at >= hour_ago)
            .collect();
        let stats = CollectionStats {
            sales_1h: count(last_hour.len()),
            sales_24h: count(self.sales.len()),
            volume_1h: volume(last_hour.iter().copied()),
            volume_24h: volume(self.sales.iter()),
            mints_24h: count(self.mints.len()),
            last_sale: self.last_sale.clone(),
            floor: self.floor(now),
        };
        (stats != self.published).then(|| {
            self.published = stats.clone();
            PulseDelta::Stats {
                collection: self.collection.clone(),
                stats,
            }
        })
    }
}

/// Adds a tick unless its envelope was already counted. Whether it was added.
fn record(ticks: &mut VecDeque<Tick>, id: EventId, at: u64, price: Option<Price>) -> bool {
    if ticks.iter().any(|tick| tick.id == id) {
        return false;
    }
    ticks.push_back(Tick { id, at, price });
    true
}

fn count(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

/// Priced ticks summed per currency, in the order each currency first appears.
fn volume<'a>(ticks: impl Iterator<Item = &'a Tick>) -> Vec<Price> {
    let mut totals: Vec<Price> = Vec::new();
    for price in ticks.filter_map(|tick| tick.price.as_ref()) {
        match totals
            .iter_mut()
            .find(|total| total.currency == price.currency && total.decimals == price.decimals)
        {
            Some(total) => total.amount = total.amount.saturating_add(price.amount),
            None => totals.push(price.clone()),
        }
    }
    totals
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{FeedEntry, PulseKind};
    use chain_events::{AccountRef, EventSource, HolderEvent, OfferScope, OrderRef, TxRef};
    use std::str::FromStr;

    const NOW: u64 = 1_790_000_000;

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

    fn initiates() -> AssetType {
        AssetType::new(
            chain(),
            "erc721",
            "0x0d58589536f442da1c192c89232448c23d8b41bb",
        )
        .unwrap()
    }

    fn token(id: &str) -> TokenRef {
        TokenRef::new(syndicate(), Some(id)).unwrap()
    }

    fn eth(wei: u128) -> Price {
        Price::native(wei, 18)
    }

    fn account(n: u8) -> AccountRef {
        AccountRef::new(chain(), format!("0x{n:040x}"))
    }

    fn envelope(
        body: EventBody,
        token_id: &str,
        at: u64,
        tx: &str,
        discriminator: &str,
    ) -> ChainEvent {
        ChainEvent::draft(chain(), syndicate(), body, at, EventSource::OpenseaStream)
            .asset(token(token_id))
            .tx(TxRef::new(tx, 0))
            .build(discriminator, at)
    }

    fn sold(token_id: &str, wei: u128, at: u64, tx: &str) -> ChainEvent {
        envelope(
            EventBody::Market(MarketEvent::Filled {
                order: Order::Unknown,
                side: Side::Ask,
                price: Some(eth(wei)),
                parties: Vec::new(),
            }),
            token_id,
            at,
            tx,
            "sale",
        )
    }

    fn transferred(token_id: &str, at: u64, tx: &str) -> ChainEvent {
        envelope(
            EventBody::Holder(HolderEvent::transfer(account(1), account(2), 1)),
            token_id,
            at,
            tx,
            "move",
        )
    }

    fn listed(token_id: &str, order: &str, wei: u128) -> ChainEvent {
        envelope(
            EventBody::Market(MarketEvent::Placed {
                order: OrderRef::new(order),
                side: Side::Ask,
                price: eth(wei),
                parties: Vec::new(),
            }),
            token_id,
            NOW,
            &format!("list-{order}"),
            order,
        )
    }

    fn market(fact: MarketEvent, token_id: &str, discriminator: &str) -> ChainEvent {
        envelope(
            EventBody::Market(fact),
            token_id,
            NOW,
            &format!("m-{discriminator}"),
            discriminator,
        )
    }

    fn book() -> PulseBook {
        let mut book = PulseBook::new(chain(), FeedLimits::default());
        book.set_watch(vec![
            Watch {
                collection: syndicate(),
                name: "Syndicate".to_string(),
            },
            Watch {
                collection: initiates(),
                name: "TMO: Initiates".to_string(),
            },
        ]);
        book
    }

    fn stats(book: &PulseBook) -> CollectionStats {
        book.snapshot()
            .collections
            .into_iter()
            .find(|pulse| pulse.collection == syndicate())
            .unwrap()
            .stats
    }

    #[test]
    fn a_sale_is_one_feed_entry_and_one_counted_sale_with_its_transfer() {
        let mut book = book();
        let (deltas, report) = book.ingest(
            &[sold("7", 5, NOW, "0xtx"), transferred("7", NOW, "0xtx")],
            NOW,
        );
        assert_eq!((report.added, report.merged), (1, 1));
        assert_eq!(book.snapshot().recent.len(), 1);
        let stats = stats(&book);
        assert_eq!((stats.sales_1h, stats.sales_24h), (1, 1));
        assert_eq!(stats.volume_24h, vec![eth(5)]);
        assert_eq!(stats.last_sale.unwrap().price, Some(eth(5)));
        // Two event deltas and one stats delta.
        assert_eq!(deltas.len(), 3);
        assert!(matches!(deltas[2], PulseDelta::Stats { .. }));
    }

    #[test]
    fn a_redelivered_batch_counts_nothing_twice() {
        let mut book = book();
        let batch = [sold("7", 5, NOW, "0xtx")];
        book.ingest(&batch, NOW);
        let (deltas, report) = book.ingest(&batch, NOW);
        assert_eq!(report.duplicates, 1);
        assert!(deltas.is_empty(), "{deltas:?}");
        assert_eq!(stats(&book).sales_24h, 1);
    }

    #[test]
    fn the_windows_move_with_the_clock_alone() {
        let mut book = book();
        book.ingest(
            &[
                sold("7", 5, NOW - 2 * HOUR_SECS, "0xa"),
                sold("8", 3, NOW, "0xb"),
            ],
            NOW,
        );
        let stats_now = stats(&book);
        assert_eq!((stats_now.sales_1h, stats_now.sales_24h), (1, 2));
        assert_eq!(stats_now.volume_1h, vec![eth(3)]);
        assert_eq!(stats_now.volume_24h, vec![eth(8)]);

        assert!(book.restat(NOW).is_empty(), "nothing moved");
        let later = book.restat(NOW + DAY_SECS - HOUR_SECS);
        assert_eq!(later.len(), 1);
        assert_eq!(stats(&book).sales_24h, 1);
        assert_eq!(stats(&book).sales_1h, 0);
    }

    #[test]
    fn volume_is_kept_per_currency() {
        let mut book = book();
        let weth = Price::contract(4, "0xweth", "WETH", 18);
        let in_weth = envelope(
            EventBody::Market(MarketEvent::Filled {
                order: Order::Unknown,
                side: Side::Bid(OfferScope::Collection),
                price: Some(weth.clone()),
                parties: Vec::new(),
            }),
            "9",
            NOW,
            "0xc",
            "weth",
        );
        book.ingest(
            &[sold("7", 5, NOW, "0xa"), in_weth, sold("8", 1, NOW, "0xb")],
            NOW,
        );
        assert_eq!(stats(&book).volume_24h, vec![eth(6), weth]);
    }

    #[test]
    fn the_floor_is_the_lowest_native_ask_and_follows_the_lifecycle() {
        let mut book = book();
        book.ingest(
            &[
                listed("1", "a", 50),
                listed("2", "b", 30),
                listed("3", "c", 40),
            ],
            NOW,
        );
        let floor_of = |book: &PulseBook| match stats(book).floor {
            Floor::Listed {
                price,
                token,
                source,
            } => {
                assert_eq!(source, FloorSource::Stream);
                Some((price.amount, token.token_id().unwrap().to_string()))
            }
            Floor::Unknown => None,
            Floor::Empty => panic!("the stream cannot prove an empty book"),
        };
        assert_eq!(floor_of(&book), Some((30, "2".into())));

        // Invalidated parks it; reopened brings it back.
        book.ingest(
            &[market(
                MarketEvent::Invalidated {
                    order: OrderRef::new("b"),
                },
                "2",
                "inv",
            )],
            NOW,
        );
        assert_eq!(floor_of(&book), Some((40, "3".into())));
        book.ingest(
            &[market(
                MarketEvent::Reopened {
                    order: OrderRef::new("b"),
                },
                "2",
                "re",
            )],
            NOW,
        );
        assert_eq!(floor_of(&book), Some((30, "2".into())));

        // A sale of the token closes its ask, whichever order was taken.
        book.ingest(&[sold("2", 30, NOW, "0xs")], NOW);
        assert_eq!(floor_of(&book), Some((40, "3".into())));

        // A re-price moves it; a cancellation closes it.
        book.ingest(
            &[market(
                MarketEvent::Updated {
                    order: OrderRef::new("a"),
                    price: eth(10),
                },
                "1",
                "up",
            )],
            NOW,
        );
        assert_eq!(floor_of(&book), Some((10, "1".into())));
        book.ingest(
            &[market(
                MarketEvent::Cancelled {
                    order: Order::Named(OrderRef::new("a")),
                    side: None,
                    price: None,
                    parties: Vec::new(),
                },
                "1",
                "cx",
            )],
            NOW,
        );
        assert_eq!(floor_of(&book), Some((40, "3".into())));

        // A transfer of the last listed token leaves a book the stream cannot vouch for.
        book.ingest(&[transferred("3", NOW, "0xt")], NOW);
        assert_eq!(floor_of(&book), None);
    }

    #[test]
    fn an_ask_in_another_currency_does_not_set_the_floor() {
        let mut book = book();
        let weth_listing = market(
            MarketEvent::Placed {
                order: OrderRef::new("w"),
                side: Side::Ask,
                price: Price::contract(1, "0xweth", "WETH", 18),
                parties: Vec::new(),
            },
            "4",
            "w",
        );
        book.ingest(&[weth_listing], NOW);
        assert_eq!(stats(&book).floor, Floor::Unknown);
    }

    #[test]
    fn an_unwatched_collection_is_ignored_entirely() {
        let mut book = PulseBook::new(chain(), FeedLimits::default());
        let (deltas, report) = book.ingest(&[sold("7", 5, NOW, "0xtx")], NOW);
        assert_eq!(report.unwatched, 1);
        assert!(deltas.is_empty());
    }

    #[test]
    fn the_watch_set_announces_joins_renames_and_leaves() {
        let mut book = book();
        book.ingest(&[sold("7", 5, NOW, "0xtx")], NOW);

        let deltas = book.set_watch(vec![Watch {
            collection: initiates(),
            name: "Initiates".to_string(),
        }]);
        assert_eq!(deltas.len(), 2, "{deltas:?}");
        assert!(matches!(&deltas[0], PulseDelta::Unwatched(c) if *c == syndicate()));
        assert!(matches!(&deltas[1], PulseDelta::Watched(p) if p.name == "Initiates"));
        assert!(
            book.snapshot().recent.is_empty(),
            "the leaver's feed went with it"
        );

        // Unchanged: nothing to say.
        assert!(
            book.set_watch(vec![Watch {
                collection: initiates(),
                name: "Initiates".to_string(),
            }])
            .is_empty()
        );

        // Another chain's collection is not this book's.
        let base = ChainRef::from_str("eip155:8453").unwrap();
        let elsewhere =
            AssetType::new(base, "erc721", "0x0000000000000000000000000000000000000001").unwrap();
        book.set_watch(vec![Watch {
            collection: elsewhere.clone(),
            name: "Elsewhere".to_string(),
        }]);
        assert!(!book.watches(&elsewhere));
    }

    #[test]
    fn liveness_is_a_delta_only_when_it_changes_and_a_gap_lands_in_the_feed() {
        let mut book = book();
        let live = Liveness::Live { last_frame_at: NOW };
        assert_eq!(book.set_liveness(live), Some(PulseDelta::Liveness(live)));
        assert_eq!(book.set_liveness(live), None);
        book.gap(Gap {
            from: NOW,
            to: NOW + 9,
        });
        assert_eq!(
            book.snapshot().recent,
            vec![FeedEntry::Gap(Gap {
                from: NOW,
                to: NOW + 9
            })]
        );
    }

    #[test]
    fn a_mint_is_counted_and_drawn() {
        let mut book = book();
        let mint = envelope(
            EventBody::Holder(HolderEvent::transfer(
                AccountRef::new(chain(), "0x0000000000000000000000000000000000000000"),
                account(2),
                1,
            )),
            "11",
            NOW,
            "0xm",
            "mint",
        );
        book.ingest(&[mint], NOW);
        assert_eq!(stats(&book).mints_24h, 1);
        assert!(matches!(
            &book.snapshot().recent[0],
            FeedEntry::Event(event) if event.kind == PulseKind::Mint { price: None }
        ));
    }

    fn rest_listed(token_id: &str, order: &str, wei: u128, ends_at: Option<u64>) -> RestFloor {
        RestFloor::Listed {
            order: order.to_string(),
            token: token(token_id),
            price: eth(wei),
            ends_at,
        }
    }

    #[test]
    fn a_rest_listing_corrects_a_phantom_floor() {
        let mut book = book();
        // `a` at 10 is a phantom: its cancellation was missed.
        book.ingest(&[listed("1", "a", 10), listed("2", "b", 40)], NOW);
        let delta = book.check_floor(&syndicate(), rest_listed("3", "r", 30, None), NOW);
        assert!(matches!(delta, Some(PulseDelta::Stats { .. })));
        match stats(&book).floor {
            Floor::Listed {
                price,
                token,
                source,
            } => {
                assert_eq!(price, eth(30));
                assert_eq!(token.token_id(), Some("3"));
                assert_eq!(source, FloorSource::Rest);
            }
            other => panic!("{other:?}"),
        }
        // The dearer stream ask survives: REST only says nothing is cheaper than 30.
        book.check_floor(&syndicate(), rest_listed("2", "b", 40, None), NOW);
        match stats(&book).floor {
            Floor::Listed { price, .. } => assert_eq!(price, eth(40)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_stream_listing_under_the_rest_floor_takes_over() {
        let mut book = book();
        book.check_floor(&syndicate(), rest_listed("3", "r", 30, None), NOW);
        book.ingest(&[listed("4", "s", 20)], NOW);
        match stats(&book).floor {
            Floor::Listed { price, source, .. } => {
                assert_eq!(price, eth(20));
                assert_eq!(source, FloorSource::Stream);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_empty_rest_answer_proves_an_empty_book_until_a_gap() {
        let mut book = book();
        book.ingest(&[listed("1", "a", 10)], NOW);
        book.check_floor(&syndicate(), RestFloor::Empty, NOW);
        assert_eq!(stats(&book).floor, Floor::Empty);

        // The stream accounts for what happens next: a listing, then its cancellation.
        book.ingest(&[listed("2", "b", 50)], NOW);
        assert!(matches!(stats(&book).floor, Floor::Listed { .. }));
        book.ingest(
            &[market(
                MarketEvent::Cancelled {
                    order: Order::Named(OrderRef::new("b")),
                    side: None,
                    price: None,
                    parties: Vec::new(),
                },
                "2",
                "cx",
            )],
            NOW,
        );
        assert_eq!(stats(&book).floor, Floor::Empty);

        // A gap: something may have been listed while the stream was away.
        book.gap(Gap {
            from: NOW,
            to: NOW + 60,
        });
        book.restat(NOW + 60);
        assert_eq!(stats(&book).floor, Floor::Unknown);
    }

    #[test]
    fn a_rest_ask_lapses_at_its_own_end() {
        let mut book = book();
        book.check_floor(&syndicate(), rest_listed("3", "r", 30, Some(NOW + 10)), NOW);
        assert!(matches!(stats(&book).floor, Floor::Listed { .. }));
        assert!(
            book.restat(NOW + 10).len() == 1,
            "the lapse is a stats change"
        );
        assert_eq!(stats(&book).floor, Floor::Unknown);
    }

    #[test]
    fn a_rest_check_of_an_unwatched_collection_is_ignored() {
        let mut book = PulseBook::new(chain(), FeedLimits::default());
        assert_eq!(book.check_floor(&syndicate(), RestFloor::Empty, NOW), None);
    }

    #[test]
    fn a_book_written_before_floor_sources_still_reads() {
        // Persisted before `source`, `ends_at` and `emptiness` existed: the defaults fill in.
        let mut book = book();
        book.ingest(&[listed("1", "a", 10)], NOW);
        let mut json: serde_json::Value = serde_json::to_value(&book).unwrap();
        for collection in json["collections"].as_array_mut().unwrap() {
            collection.as_object_mut().unwrap().remove("emptiness");
            for ask in collection["asks"].as_array_mut().unwrap() {
                let ask = ask.as_object_mut().unwrap();
                ask.remove("source");
                ask.remove("ends_at");
            }
        }
        let back: PulseBook = serde_json::from_value(json).unwrap();
        assert_eq!(back, book);
    }

    #[test]
    fn the_book_survives_storage_unchanged() {
        let mut book = book();
        book.ingest(&[listed("1", "a", 50), sold("7", 5, NOW, "0xtx")], NOW);
        let json = serde_json::to_string(&book).unwrap();
        let back: PulseBook = serde_json::from_str(&json).unwrap();
        assert_eq!(back, book);
    }
}
