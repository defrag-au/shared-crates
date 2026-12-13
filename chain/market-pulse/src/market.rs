//! One collection's market: the rules a collection's record runs — the rolling windows, the
//! floor book, the REST check and the floor estimate — and the [`CollectionPulse`] it reports.
//!
//! A [`CollectionMarket`] is kept by the collection's own host (collection-ownership's
//! per-collection object), fed the collection's envelopes by whoever holds the marketplace
//! socket (the pulse, as a [`crate::MarketBatch`]). It keeps no feed: that is the pulse's, for
//! its pages ([`crate::PulseBook`]).
//!
//! # Rolling windows
//!
//! Sales and mints are kept as ticks for 24 hours and counted against the caller's `now`. Each
//! tick carries its envelope id, so an envelope delivered twice — a replay, a reconnect, a
//! resent batch — is counted once.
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
//! Only asks in the chain's native coin set the floor: an ask in another currency does not
//! compare without a rate. The stream cannot prove an empty book, so a book with no asks
//! reports [`Floor::Unknown`], not [`Floor::Empty`] — that takes a REST check.
//!
//! # The REST check
//!
//! The stream has no replay, so a missed cancellation leaves a phantom floor. The host
//! periodically asks the marketplace for the cheapest live listing and hands the answer to
//! [`CollectionMarket::check_floor`], and **REST wins**:
//!
//! - a listing drops every native ask cheaper than it — those are phantoms — and joins the
//!   book carrying its expiry, so the floor reads [`FloorSource::Rest`] until the stream says
//!   something newer about it;
//! - an empty answer drops every native ask and marks the book *checked empty*, so it reads
//!   [`Floor::Empty`] — and keeps reading it while the stream accounts for every change, until
//!   a gap means it may not have.
//!
//! Envelopes carry no listing expiry, so a stream ask lingers until the token moves or a REST
//! check clears it; an ask the REST check supplied lapses at its own end.
//!
//! # The full pass
//!
//! The floor check only clears phantoms cheaper than the real floor, and the stream is only
//! heard while a host follows the collection — so a listing cancelled, re-priced or expired
//! while nobody watched stays in the book above the floor indefinitely. (Syndicate's book,
//! measured against OpenSea: 65 such phantoms in 354, four of them under the real floor.)
//!
//! The host walks the marketplace's whole book from time to time
//! ([`CollectionMarket::ingest_rest_listings`], page by page), which adds and re-prices; every
//! ask carries when anything last said it was live. A walk that reached the end of the book
//! then calls [`CollectionMarket::sweep_unseen`], which closes every ask not seen since the
//! walk began: the walk did not name it, and nor has the stream since. An ask placed while the
//! walk was out is newer than it, and stays.

use std::collections::VecDeque;

use chain_events::{
    AssetType, ChainEvent, Currency, EventBody, EventId, HolderKind, MarketEvent, Order, Price,
    Side, TokenRef,
};
use serde::{Deserialize, Serialize};

use crate::wire::{
    CollectionPulse, CollectionStats, Floor, FloorPoint, FloorSource, FloorTrace, History,
    LastSale, MAX_HISTORY_POINTS, PulseDelta, SalePoint,
};

const HOUR_SECS: u64 = 60 * 60;
const DAY_SECS: u64 = 24 * HOUR_SECS;

/// Live asks kept. Past it, the dearest are dropped: they are the ones furthest from the floor.
const MAX_ASKS: usize = 5_000;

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

/// One listing from a marketplace REST page, for [`CollectionMarket::ingest_rest_listings`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestListing {
    pub order: String,
    pub token: TokenRef,
    pub price: Price,
    /// When it lapses, unix seconds, where the marketplace says.
    pub ends_at: Option<u64>,
}

/// What [`CollectionMarket::sweep_unseen`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct Swept {
    /// Asks closed: listed when the pass began, and not named by it.
    pub closed: u32,
    /// The stats, when the sweep moved them (a phantom floor gone, most often).
    pub stats: Option<PulseDelta>,
}

/// A live ask as a reader maps it — the ownership worker's browse book.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveAsk {
    pub order: String,
    pub token: TokenRef,
    pub price: Price,
    pub source: FloorSource,
    pub ends_at: Option<u64>,
}

/// Why [`CollectionMarket::estimate_floor`] did nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstimateError {
    /// The floor now is not established, so nothing anchors the estimate: try after the
    /// floor check.
    NoFloorYet,
}

impl std::fmt::Display for EstimateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoFloorYet => "no floor yet to anchor an estimate",
        })
    }
}

/// What [`CollectionMarket::ingest`] did with a batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketIngest {
    /// Envelopes folded in.
    pub applied: u32,
    /// Envelopes for another collection: ignored.
    pub foreign: u32,
    /// The stats, when they changed.
    pub stats: Option<PulseDelta>,
}

/// One collection's market. Stored whole (JSON, a few KB to a few hundred: the asks dominate).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionMarket {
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
    /// Each change of the native floor's price over the last day. Absent from a book written
    /// before floor history.
    #[serde(default)]
    floor_history: Vec<FloorPoint>,
    /// Whether the stretch before the host watched still wants an estimate. A book written
    /// before estimates wants one.
    #[serde(default)]
    estimate: Estimate,
    /// The stats last reported, so only a change produces a delta.
    published: CollectionStats,
}

impl CollectionMarket {
    /// An empty market for `collection`, called `name` on a page.
    pub fn new(collection: AssetType, name: String) -> Self {
        Self {
            collection,
            name,
            sales: VecDeque::new(),
            mints: VecDeque::new(),
            last_sale: None,
            asks: Vec::new(),
            parked: Vec::new(),
            emptiness: Emptiness::Unproven,
            floor_history: Vec::new(),
            estimate: Estimate::Wanted,
            published: CollectionStats::default(),
        }
    }

    pub fn collection(&self) -> &AssetType {
        &self.collection
    }

    /// Renames it. Takes effect in the next [`Self::pulse`].
    pub fn set_name(&mut self, name: String) {
        self.name = name;
    }

    /// Folds envelopes in — stream frames and catch-up pages alike, any order, any number of
    /// times — then moves the windows to `now`. Envelopes for another collection are ignored.
    pub fn ingest(&mut self, events: &[ChainEvent], now: u64) -> MarketIngest {
        let mut applied = 0u32;
        let mut foreign = 0u32;
        for event in events {
            if event.collection == self.collection {
                self.observe(event);
                applied += 1;
            } else {
                foreign += 1;
            }
        }
        MarketIngest {
            applied,
            foreign,
            stats: self.restat(now),
        }
    }

    /// The socket holder was not hearing the stream for a while: a book checked empty is no
    /// longer vouched for — something may have been listed in the gap.
    pub fn gap(&mut self) {
        self.emptiness = Emptiness::Unproven;
    }

    /// Applies a REST check of the floor — see the module docs for why REST wins. The stats
    /// when they changed.
    pub fn check_floor(&mut self, found: RestFloor, now: u64) -> Option<PulseDelta> {
        self.apply_rest(found, now);
        self.restat(now)
    }

    /// Whether the floor before the host watched still wants an estimate, and the floor at
    /// `now` is established — an estimate has nothing to anchor on without one, so a host does
    /// not spend the read until it is.
    pub fn estimate_wanted(&self, now: u64) -> bool {
        self.estimate == Estimate::Wanted && self.floor(now) != Floor::Unknown
    }

    /// Every live ask at `now`: the stream's and the REST checks', in book order.
    ///
    /// The book is bounded ([`MAX_ASKS`], cheapest kept); a reader that needs the
    /// whole market pages the marketplace itself.
    pub fn live_asks(&self, now: u64) -> Vec<LiveAsk> {
        self.asks
            .iter()
            .filter(|ask| ask.is_live(now))
            .map(|ask| LiveAsk {
                order: ask.order.clone(),
                token: ask.token.clone(),
                price: ask.price.clone(),
                source: ask.source,
                ends_at: ask.ends_at,
            })
            .collect()
    }

    /// Merges a page of marketplace listings into the book, read at `now`.
    ///
    /// Adds what the book does not hold and replaces an order it does (its price
    /// or expiry moved), and marks every ask the page names as seen at `now`.
    /// Nothing is removed: one page is not a statement about what is absent. A
    /// pass that walked the whole book is, and says so with
    /// [`Self::sweep_unseen`].
    ///
    /// Returns how many asks were added or changed.
    pub fn ingest_rest_listings(&mut self, listings: &[RestListing], now: u64) -> u32 {
        let mut touched = 0;
        for listing in listings {
            let ask = Ask {
                order: listing.order.clone(),
                token: listing.token.clone(),
                price: listing.price.clone(),
                source: FloorSource::Rest,
                ends_at: listing.ends_at,
                seen_at: now,
            };
            match self.asks.iter_mut().find(|held| held.order == ask.order) {
                Some(held) if !held.same_terms(&ask) => {
                    *held = ask;
                    touched += 1;
                }
                Some(held) => held.seen_at = held.seen_at.max(now),
                None => {
                    self.asks.push(ask);
                    touched += 1;
                }
            }
        }
        self.bound_asks();
        touched
    }

    /// Closes what a complete REST pass, begun at `pass_started`, did not name.
    ///
    /// The stream has no replay: a listing cancelled, re-priced away or expired
    /// while nobody followed the collection is never closed by it, and the floor
    /// check only clears what is cheaper than the real floor. A pass that walked
    /// the marketplace's whole book is the one statement of what is absent, so an
    /// ask it did not name — and that nothing has said is live since the pass
    /// began — is gone. An ask the stream placed or re-priced while the pass was
    /// out is newer than the pass and stays.
    ///
    /// Only for a pass that reached the end of the book: one cut short (a page
    /// cap, a failure) has not seen everything, and must not sweep.
    ///
    /// A pass that leaves no native ask has found the book empty, as a REST check
    /// finding nothing does. The stats move to `now`, as after a floor check.
    pub fn sweep_unseen(&mut self, pass_started: u64, now: u64) -> Swept {
        let before = self.asks.len() + self.parked.len();
        self.asks.retain(|ask| ask.seen_at >= pass_started);
        self.parked.retain(|ask| ask.seen_at >= pass_started);
        if !self.asks.iter().any(Ask::is_native) {
            self.emptiness = Emptiness::Checked;
        }
        let closed =
            u32::try_from(before - self.asks.len() - self.parked.len()).unwrap_or(u32::MAX);
        Swept {
            closed,
            stats: self.restat(now),
        }
    }

    /// Estimates the floor over the stretch before the host recorded one, from the
    /// marketplace's listing and sale history (`history`: its envelopes, any order), and
    /// returns the whole floor series.
    ///
    /// The history is replayed through the same ask rules the stream uses — a listing opens an
    /// ask, a sale or transfer of the token closes its asks — and the lowest native ask after
    /// each event is a step. **The history has no cancellations**, so a cancelled listing would
    /// read as live for ever and drag the estimate low. The floor held now is the anchor: an ask
    /// the replay still holds at the end that is cheaper than the real floor cannot be live, so
    /// it is taken as cancelled (when, the history cannot say) and replayed out entirely. With
    /// an empty book now, every survivor is.
    ///
    /// The estimate fills only the stretch before the first observed step, and is marked
    /// [`FloorTrace::Estimated`]. Done once.
    pub fn estimate_floor(
        &mut self,
        history: &[ChainEvent],
        now: u64,
    ) -> Result<PulseDelta, EstimateError> {
        let collection = self.collection.clone();
        let threshold = match self.floor(now) {
            Floor::Listed { price, .. } => price.amount,
            Floor::Empty => u128::MAX,
            Floor::Unknown => return Err(EstimateError::NoFloorYet),
        };
        let mut events: Vec<&ChainEvent> = history
            .iter()
            .filter(|event| event.collection == collection)
            .collect();
        events.sort_by_key(|event| event.occurred_at);

        let (_, survivors) = replay(&collection, &events, &[]);
        let phantoms: Vec<String> = survivors
            .iter()
            .filter(|ask| ask.is_native() && ask.price.amount < threshold)
            .map(|ask| ask.order.clone())
            .collect();
        let (estimated, _) = replay(&collection, &events, &phantoms);

        let observed_from = self
            .floor_history
            .iter()
            .find(|step| step.trace == FloorTrace::Observed)
            .map_or(now, |step| step.at);
        let mut merged = History::default();
        for step in estimated.into_iter().filter(|step| step.at < observed_from) {
            merged.record_floor(step);
        }
        for step in self
            .floor_history
            .iter()
            .filter(|step| step.trace == FloorTrace::Observed)
        {
            merged.record_floor(step.clone());
        }
        merged.prune(now);
        self.floor_history = merged.floor;
        self.estimate = Estimate::Done;
        Ok(PulseDelta::FloorHistory {
            collection,
            floor: self.floor_history.clone(),
        })
    }

    /// The collection as a page is sent it: stats as last restated, and the day's history.
    pub fn pulse(&self) -> CollectionPulse {
        CollectionPulse {
            collection: self.collection.clone(),
            name: self.name.clone(),
            stats: self.published.clone(),
            history: self.history(),
        }
    }

    /// Moves the windows to `now`. The stats when they changed since last reported.
    pub fn restat(&mut self, now: u64) -> Option<PulseDelta> {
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
        let floor = self.floor(now);
        let mut steps = History {
            sales: Vec::new(),
            floor: std::mem::take(&mut self.floor_history),
        };
        steps.record_floor(FloorPoint::observed(now, floor.price().cloned()));
        steps.prune(now);
        self.floor_history = steps.floor;
        let stats = CollectionStats {
            sales_1h: count(last_hour.len()),
            sales_24h: count(self.sales.len()),
            volume_1h: volume(last_hour.iter().copied()),
            volume_24h: volume(self.sales.iter()),
            mints_24h: count(self.mints.len()),
            last_sale: self.last_sale.clone(),
            floor,
            floor_since: self.floor_history.last().map(|step| step.at),
        };
        (stats != self.published).then(|| {
            self.published = stats.clone();
            PulseDelta::Stats {
                collection: self.collection.clone(),
                stats,
            }
        })
    }

    /// The last day as points: the priced sale ticks, and the floor steps.
    fn history(&self) -> History {
        let mut sales: Vec<SalePoint> = self
            .sales
            .iter()
            .filter_map(|tick| {
                Some(SalePoint {
                    id: tick.id,
                    at: tick.at,
                    price: tick.price.clone()?,
                })
            })
            .collect();
        sales.sort_by_key(|sale| sale.at);
        let excess = sales.len().saturating_sub(MAX_HISTORY_POINTS);
        sales.drain(..excess);
        History {
            sales,
            floor: self.floor_history.clone(),
        }
    }

    fn apply_rest(&mut self, found: RestFloor, now: u64) {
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
                    seen_at: now,
                });
                self.bound_asks();
            }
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
                    seen_at: event.occurred_at,
                });
                self.bound_asks();
            }
            MarketEvent::Placed { .. } => {}
            MarketEvent::Updated { order, price } => {
                if let Some(ask) = self.asks.iter_mut().find(|ask| ask.order == order.id) {
                    ask.price = price.clone();
                    ask.source = FloorSource::Stream;
                    ask.seen_at = ask.seen_at.max(event.occurred_at);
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
}

/// Whether the floor before the host watched still wants an estimate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Estimate {
    #[default]
    Wanted,
    Done,
}

/// The floor steps `events` (sorted) produce for `collection`, skipping the listings of the
/// orders in `skip`; and the asks still standing at the end.
fn replay(
    collection: &AssetType,
    events: &[&ChainEvent],
    skip: &[String],
) -> (Vec<FloorPoint>, Vec<Ask>) {
    let mut scratch = CollectionMarket::new(collection.clone(), String::new());
    let mut steps = History::default();
    for event in events {
        if let EventBody::Market(MarketEvent::Placed {
            order,
            side: Side::Ask,
            ..
        }) = &event.body
            && skip.contains(&order.id)
        {
            continue;
        }
        scratch.observe(event);
        let price = scratch.floor(event.occurred_at).price().cloned();
        steps.record_floor(FloorPoint::estimated(event.occurred_at, price));
    }
    (steps.floor, scratch.asks)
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
    /// When anything last said it was live, unix seconds: the stream placing or re-pricing
    /// it, a REST page or check naming it. What [`CollectionMarket::sweep_unseen`] reads
    /// to tell an ask a full pass missed from one placed while the pass was out. Zero in a
    /// book written before the sweep, so its first full pass sweeps what it does not name.
    #[serde(default)]
    seen_at: u64,
}

impl Ask {
    /// Whether two asks state the same terms — everything but when they were seen.
    fn same_terms(&self, other: &Ask) -> bool {
        self.order == other.order
            && self.token == other.token
            && self.price == other.price
            && self.source == other.source
            && self.ends_at == other.ends_at
    }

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
pub(crate) mod tests {
    use super::*;
    use chain_events::{
        AccountRef, ChainRef, EventSource, HolderEvent, OfferScope, OrderRef, TxRef,
    };
    use std::str::FromStr;

    pub(crate) const NOW: u64 = 1_790_000_000;

    pub(crate) fn chain() -> ChainRef {
        ChainRef::from_str("eip155:4663").unwrap()
    }

    pub(crate) fn syndicate() -> AssetType {
        AssetType::new(
            chain(),
            "erc721",
            "0x88a85ef2c2fc428c2d22446572edf8622d6e4a96",
        )
        .unwrap()
    }

    pub(crate) fn initiates() -> AssetType {
        AssetType::new(
            chain(),
            "erc721",
            "0x0d58589536f442da1c192c89232448c23d8b41bb",
        )
        .unwrap()
    }

    pub(crate) fn token(id: &str) -> TokenRef {
        TokenRef::new(syndicate(), Some(id)).unwrap()
    }

    pub(crate) fn eth(wei: u128) -> Price {
        Price::native(wei, 18)
    }

    fn account(n: u8) -> AccountRef {
        AccountRef::new(chain(), format!("0x{n:040x}"))
    }

    pub(crate) fn envelope(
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

    pub(crate) fn sold(token_id: &str, wei: u128, at: u64, tx: &str) -> ChainEvent {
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

    pub(crate) fn transferred(token_id: &str, at: u64, tx: &str) -> ChainEvent {
        envelope(
            EventBody::Holder(HolderEvent::transfer(account(1), account(2), 1)),
            token_id,
            at,
            tx,
            "move",
        )
    }

    pub(crate) fn minted(token_id: &str, at: u64) -> ChainEvent {
        envelope(
            EventBody::Holder(HolderEvent::transfer(
                AccountRef::new(chain(), "0x0000000000000000000000000000000000000000"),
                account(2),
                1,
            )),
            token_id,
            at,
            "0xm",
            "mint",
        )
    }

    pub(crate) fn listed(token_id: &str, order: &str, wei: u128) -> ChainEvent {
        listed_at(token_id, order, wei, NOW)
    }

    fn listed_at(token_id: &str, order: &str, wei: u128, at: u64) -> ChainEvent {
        envelope(
            EventBody::Market(MarketEvent::Placed {
                order: OrderRef::new(order),
                side: Side::Ask,
                price: eth(wei),
                parties: Vec::new(),
            }),
            token_id,
            at,
            &format!("list-{order}"),
            order,
        )
    }

    fn market_event(fact: MarketEvent, token_id: &str, discriminator: &str) -> ChainEvent {
        envelope(
            EventBody::Market(fact),
            token_id,
            NOW,
            &format!("m-{discriminator}"),
            discriminator,
        )
    }

    fn market() -> CollectionMarket {
        CollectionMarket::new(syndicate(), "Syndicate".to_string())
    }

    fn stats(market: &CollectionMarket) -> CollectionStats {
        market.pulse().stats
    }

    fn rest_listed(token_id: &str, order: &str, wei: u128, ends_at: Option<u64>) -> RestFloor {
        RestFloor::Listed {
            order: order.to_string(),
            token: token(token_id),
            price: eth(wei),
            ends_at,
        }
    }

    fn rest_listing(token_id: &str, order: &str, wei: u128, ends_at: Option<u64>) -> RestListing {
        RestListing {
            order: order.to_string(),
            token: token(token_id),
            price: eth(wei),
            ends_at,
        }
    }

    #[test]
    fn rest_listings_add_to_the_book_and_a_later_page_replaces_their_order() {
        let mut market = market();
        let first = rest_listing("7", "0xaa", 1_000, None);
        assert_eq!(
            market.ingest_rest_listings(std::slice::from_ref(&first), NOW),
            1
        );
        assert_eq!(market.live_asks(NOW).len(), 1);
        assert_eq!(
            market.ingest_rest_listings(&[first], NOW),
            0,
            "the same order is not touched twice"
        );

        let repriced = rest_listing("7", "0xaa", 2_000, Some(NOW + 60));
        assert_eq!(market.ingest_rest_listings(&[repriced], NOW), 1);
        let asks = market.live_asks(NOW);
        assert_eq!(asks[0].price, eth(2_000));
        assert_eq!(asks[0].ends_at, Some(NOW + 60));
        assert_eq!(asks[0].source, FloorSource::Rest);
    }

    #[test]
    fn live_asks_skip_a_rest_listing_that_has_lapsed() {
        let mut market = market();
        market.ingest_rest_listings(&[rest_listing("7", "0xaa", 1_000, Some(NOW - 1))], NOW);
        assert!(market.live_asks(NOW).is_empty());
    }

    #[test]
    fn a_complete_pass_closes_what_it_did_not_name_and_keeps_what_is_newer() {
        // Syndicate's case: listings cancelled while nobody followed the collection
        // linger as phantoms, the cheapest of them a false floor. A complete pass
        // that does not name them closes them; one the stream placed while the pass
        // was out stays.
        let mut market = market();
        market.ingest_rest_listings(
            &[
                rest_listing("1", "0xphantom", 500, None),
                rest_listing("2", "0xkept", 1_000, None),
            ],
            NOW - 3_600,
        );
        let started = NOW;
        market.ingest_rest_listings(&[rest_listing("2", "0xkept", 1_000, None)], started);
        market.ingest(&[listed_at("3", "0xnew", 800, started + 5)], started + 5);

        let swept = market.sweep_unseen(started, started + 10);
        assert_eq!(swept.closed, 1);
        assert!(swept.stats.is_some(), "the floor moved, so the stats did");
        let mut orders: Vec<String> = market
            .live_asks(NOW)
            .into_iter()
            .map(|ask| ask.order)
            .collect();
        orders.sort();
        assert_eq!(orders, ["0xkept", "0xnew"]);
        assert!(
            matches!(stats(&market).floor, Floor::Listed { ref price, .. } if *price == eth(800)),
            "the phantom no longer sets the floor"
        );
    }

    #[test]
    fn a_complete_pass_that_names_nothing_finds_the_book_empty() {
        let mut market = market();
        market.ingest_rest_listings(&[rest_listing("1", "0xgone", 500, None)], NOW - 60);
        assert_eq!(market.sweep_unseen(NOW, NOW).closed, 1);
        assert_eq!(stats(&market).floor, Floor::Empty);
    }

    #[test]
    fn a_sale_and_its_transfer_count_one_sale_and_a_resend_counts_nothing() {
        let mut market = market();
        let batch = [sold("7", 5, NOW, "0xtx"), transferred("7", NOW, "0xtx")];
        let first = market.ingest(&batch, NOW);
        assert_eq!((first.applied, first.foreign), (2, 0));
        assert!(matches!(first.stats, Some(PulseDelta::Stats { .. })));
        let stats_now = stats(&market);
        assert_eq!((stats_now.sales_1h, stats_now.sales_24h), (1, 1));
        assert_eq!(stats_now.volume_24h, vec![eth(5)]);
        assert_eq!(stats_now.last_sale.unwrap().price, Some(eth(5)));

        assert_eq!(
            market.ingest(&batch, NOW).stats,
            None,
            "a resend moves nothing"
        );
        assert_eq!(stats(&market).sales_24h, 1);
    }

    #[test]
    fn another_collection_s_envelopes_are_ignored() {
        let mut market = market();
        let mut elsewhere = listed("9", "ask-x", 1);
        elsewhere.collection = initiates();
        let ingest = market.ingest(&[elsewhere], NOW);
        assert_eq!((ingest.applied, ingest.foreign), (0, 1));
        assert_eq!(stats(&market).floor, Floor::Unknown);
    }

    #[test]
    fn the_windows_move_with_the_clock_alone() {
        let mut market = market();
        market.ingest(
            &[
                sold("7", 5, NOW - 2 * HOUR_SECS, "0xa"),
                sold("8", 3, NOW, "0xb"),
            ],
            NOW,
        );
        let stats_now = stats(&market);
        assert_eq!((stats_now.sales_1h, stats_now.sales_24h), (1, 2));
        assert_eq!(stats_now.volume_1h, vec![eth(3)]);
        assert_eq!(stats_now.volume_24h, vec![eth(8)]);

        assert!(market.restat(NOW).is_none(), "nothing moved");
        assert!(market.restat(NOW + DAY_SECS - HOUR_SECS).is_some());
        assert_eq!(stats(&market).sales_24h, 1);
        assert_eq!(stats(&market).sales_1h, 0);
    }

    #[test]
    fn volume_is_kept_per_currency() {
        let mut market = market();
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
        market.ingest(
            &[sold("7", 5, NOW, "0xa"), in_weth, sold("8", 1, NOW, "0xb")],
            NOW,
        );
        assert_eq!(stats(&market).volume_24h, vec![eth(6), weth]);
    }

    #[test]
    fn a_mint_is_counted() {
        let mut market = market();
        market.ingest(&[minted("11", NOW)], NOW);
        assert_eq!(stats(&market).mints_24h, 1);
    }

    #[test]
    fn the_floor_is_the_lowest_native_ask_and_follows_the_lifecycle() {
        let mut market = market();
        market.ingest(
            &[
                listed("1", "a", 50),
                listed("2", "b", 30),
                listed("3", "c", 40),
            ],
            NOW,
        );
        let floor_of = |market: &CollectionMarket| match stats(market).floor {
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
        assert_eq!(floor_of(&market), Some((30, "2".into())));

        // Invalidated parks it; reopened brings it back.
        market.ingest(
            &[market_event(
                MarketEvent::Invalidated {
                    order: OrderRef::new("b"),
                },
                "2",
                "inv",
            )],
            NOW,
        );
        assert_eq!(floor_of(&market), Some((40, "3".into())));
        market.ingest(
            &[market_event(
                MarketEvent::Reopened {
                    order: OrderRef::new("b"),
                },
                "2",
                "re",
            )],
            NOW,
        );
        assert_eq!(floor_of(&market), Some((30, "2".into())));

        // A sale of the token closes its ask, whichever order was taken.
        market.ingest(&[sold("2", 30, NOW, "0xs")], NOW);
        assert_eq!(floor_of(&market), Some((40, "3".into())));

        // A re-price moves it; a cancellation closes it.
        market.ingest(
            &[market_event(
                MarketEvent::Updated {
                    order: OrderRef::new("a"),
                    price: eth(10),
                },
                "1",
                "up",
            )],
            NOW,
        );
        assert_eq!(floor_of(&market), Some((10, "1".into())));
        market.ingest(
            &[market_event(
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
        assert_eq!(floor_of(&market), Some((40, "3".into())));

        // A transfer of the last listed token leaves a book the stream cannot vouch for.
        market.ingest(&[transferred("3", NOW, "0xt")], NOW);
        assert_eq!(floor_of(&market), None);
    }

    #[test]
    fn an_ask_in_another_currency_does_not_set_the_floor() {
        let mut market = market();
        let weth_listing = market_event(
            MarketEvent::Placed {
                order: OrderRef::new("w"),
                side: Side::Ask,
                price: Price::contract(1, "0xweth", "WETH", 18),
                parties: Vec::new(),
            },
            "4",
            "w",
        );
        market.ingest(&[weth_listing], NOW);
        assert_eq!(stats(&market).floor, Floor::Unknown);
    }

    #[test]
    fn the_floor_before_watching_is_estimated_and_anchored_on_the_floor_now() {
        let mut market = market();
        assert!(!market.estimate_wanted(NOW), "nothing to anchor on yet");
        assert_eq!(
            market.estimate_floor(&[], NOW),
            Err(EstimateError::NoFloorYet)
        );
        // The floor now, from REST: 50.
        market.check_floor(rest_listed("3", "c", 50, None), NOW);
        assert!(market.estimate_wanted(NOW));

        let history = [
            // Listed at 30 and cancelled at some point: the history cannot say, but it is
            // cheaper than the floor now and still standing at the end, so it is a phantom.
            listed_at("1", "a", 30, NOW - 5_000),
            listed_at("2", "b", 40, NOW - 4_000),
            sold("2", 40, NOW - 3_000, "0xs"),
            listed_at("3", "c", 50, NOW - 2_000),
        ];
        let delta = market.estimate_floor(&history, NOW).unwrap();
        let PulseDelta::FloorHistory { floor, .. } = delta else {
            panic!("a floor history");
        };
        let steps: Vec<(u64, Option<Price>, FloorTrace)> = floor
            .iter()
            .map(|step| (step.at, step.price.clone(), step.trace))
            .collect();
        assert_eq!(
            steps,
            [
                (NOW - 4_000, Some(eth(40)), FloorTrace::Estimated),
                (NOW - 3_000, None, FloorTrace::Estimated),
                (NOW - 2_000, Some(eth(50)), FloorTrace::Estimated),
                // The observation takes over, at the same price.
                (NOW, Some(eth(50)), FloorTrace::Observed),
            ]
        );
        // Once; the pulse carries it.
        assert!(!market.estimate_wanted(NOW));
        assert_eq!(market.pulse().history.floor, floor);
    }

    #[test]
    fn the_pulse_carries_the_day_s_sales_and_floor_steps() {
        let mut market = market();
        market.ingest(
            &[
                sold("1", 30, NOW - 600, "0xa"),
                transferred("1", NOW - 600, "0xa"),
                sold("2", 20, NOW - 1_200, "0xb"),
            ],
            NOW - 500,
        );
        market.ingest(&[listed("3", "a", 50)], NOW - 400);
        market.ingest(&[listed("4", "b", 45)], NOW - 300);
        // Re-stating with nothing new adds no step.
        market.restat(NOW - 200);
        // The floor token sells: the next ask is the floor again.
        market.ingest(&[sold("4", 45, NOW - 100, "0xc")], NOW - 100);

        let pulse = market.pulse();
        let sales: Vec<(u64, Price)> = pulse
            .history
            .sales
            .iter()
            .map(|sale| (sale.at, sale.price.clone()))
            .collect();
        assert_eq!(
            sales,
            [
                (NOW - 1_200, eth(20)),
                (NOW - 600, eth(30)),
                (NOW - 100, eth(45))
            ]
        );
        let steps: Vec<(u64, Option<Price>)> = pulse
            .history
            .floor
            .iter()
            .map(|step| (step.at, step.price.clone()))
            .collect();
        assert_eq!(
            steps,
            [
                (NOW - 400, Some(eth(50))),
                (NOW - 300, Some(eth(45))),
                (NOW - 100, Some(eth(50)))
            ]
        );
        assert_eq!(pulse.stats.floor_since, Some(NOW - 100));
    }

    #[test]
    fn floor_steps_older_than_a_day_go_but_the_one_in_force_stays() {
        let mut market = market();
        market.ingest(&[listed("1", "a", 50)], NOW);
        market.ingest(&[listed("2", "b", 40)], NOW + 10);
        market.restat(NOW + DAY_SECS + 20);
        let floor = market.pulse().history.floor;
        assert_eq!(floor.len(), 1);
        assert_eq!(floor[0].price, Some(eth(40)));
    }

    #[test]
    fn a_rest_listing_corrects_a_phantom_floor() {
        let mut market = market();
        // `a` at 10 is a phantom: its cancellation was missed.
        market.ingest(&[listed("1", "a", 10), listed("2", "b", 40)], NOW);
        let delta = market.check_floor(rest_listed("3", "r", 30, None), NOW);
        assert!(matches!(delta, Some(PulseDelta::Stats { .. })));
        match stats(&market).floor {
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
        market.check_floor(rest_listed("2", "b", 40, None), NOW);
        match stats(&market).floor {
            Floor::Listed { price, .. } => assert_eq!(price, eth(40)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_stream_listing_under_the_rest_floor_takes_over() {
        let mut market = market();
        market.check_floor(rest_listed("3", "r", 30, None), NOW);
        market.ingest(&[listed("4", "s", 20)], NOW);
        match stats(&market).floor {
            Floor::Listed { price, source, .. } => {
                assert_eq!(price, eth(20));
                assert_eq!(source, FloorSource::Stream);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_empty_rest_answer_proves_an_empty_book_until_a_gap() {
        let mut market = market();
        market.ingest(&[listed("1", "a", 10)], NOW);
        market.check_floor(RestFloor::Empty, NOW);
        assert_eq!(stats(&market).floor, Floor::Empty);

        // The stream accounts for what happens next: a listing, then its cancellation.
        market.ingest(&[listed("2", "b", 50)], NOW);
        assert!(matches!(stats(&market).floor, Floor::Listed { .. }));
        market.ingest(
            &[market_event(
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
        assert_eq!(stats(&market).floor, Floor::Empty);

        // A gap: something may have been listed while the stream was away.
        market.gap();
        market.restat(NOW + 60);
        assert_eq!(stats(&market).floor, Floor::Unknown);
    }

    #[test]
    fn a_rest_ask_lapses_at_its_own_end() {
        let mut market = market();
        market.check_floor(rest_listed("3", "r", 30, Some(NOW + 10)), NOW);
        assert!(matches!(stats(&market).floor, Floor::Listed { .. }));
        assert!(
            market.restat(NOW + 10).is_some(),
            "the lapse is a stats change"
        );
        assert_eq!(stats(&market).floor, Floor::Unknown);
    }

    #[test]
    fn a_market_written_before_floor_sources_still_reads() {
        // Persisted before `source`, `ends_at` and `emptiness` existed: the defaults fill in.
        let mut market = market();
        market.ingest(&[listed("1", "a", 10)], NOW);
        let mut json: serde_json::Value = serde_json::to_value(&market).unwrap();
        let object = json.as_object_mut().unwrap();
        object.remove("emptiness");
        for ask in object["asks"].as_array_mut().unwrap() {
            let ask = ask.as_object_mut().unwrap();
            ask.remove("source");
            ask.remove("ends_at");
        }
        let back: CollectionMarket = serde_json::from_value(json).unwrap();
        assert_eq!(back, market);
    }

    #[test]
    fn a_market_survives_storage_unchanged() {
        let mut market = market();
        market.ingest(&[listed("1", "a", 50), sold("7", 5, NOW, "0xtx")], NOW);
        let json = serde_json::to_string(&market).unwrap();
        let back: CollectionMarket = serde_json::from_str(&json).unwrap();
        assert_eq!(back, market);
    }
}
