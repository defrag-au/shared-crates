//! The pulse host's side: the watch set, the feed, liveness and rates — and, per watched
//! collection, what the collection's record last reported.
//!
//! A pulse host is a thin shell around one [`PulseBook`]: it feeds it envelopes as the follower
//! produces them, relays each collection's [`CollectionPulse`] as its record reports it
//! ([`PulseBook::record`]), sends the deltas each call returns, and writes the book to storage.
//!
//! **The book keeps no market of its own.** A collection's windows, floor and history are its
//! record's — a [`crate::CollectionMarket`] kept by the collection's own host, which the pulse
//! forwards the collection's envelopes to. The book holds the last [`CollectionPulse`] that host
//! answered with, and turns each new one into the `Stats` and `FloorHistory` deltas a page
//! needs. What a page scrolls — the feed — is the book's own.

use std::collections::VecDeque;

use chain_events::{AssetType, ChainEvent, ChainRef, Currency, TokenRef};
use serde::{Deserialize, Serialize};

use crate::feed::{Admitted, Feed, FeedLimits};
use crate::translate::pulse_event;
use crate::wire::{
    CatchUp, CollectionPulse, FeedEntry, FloorPoint, Gap, History, Liveness, PulseDelta, PulseKind,
    PulseSnapshot, UsdRate,
};

/// A collection the host is asked to watch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Watch {
    pub collection: AssetType,
    pub name: String,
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
    /// Not drawn (offers, withdrawals, metadata …). Still the record's to fold.
    pub skipped: u32,
    /// For a collection the book is not watching: ignored entirely.
    pub unwatched: u32,
}

/// Everything a pulse host keeps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PulseBook {
    chain: ChainRef,
    collections: Vec<Relayed>,
    feed: Feed,
    live: Liveness,
    /// The USD rates last fetched.
    #[serde(default)]
    rates: Vec<UsdRate>,
    /// Pictures the host was told about, newest last, for the events it ingests next. Not
    /// stored: an event keeps its picture in the feed once it has one.
    #[serde(skip)]
    images: VecDeque<(TokenRef, String)>,
}

/// A watched collection, as its record last reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Relayed {
    /// Named as the watch set names it; stats and history as the record last sent them.
    pulse: CollectionPulse,
    /// When the record last answered for it, unix seconds. `None`: never — its stats are the
    /// empty ones a page reads as "not known yet".
    #[serde(default)]
    recorded_at: Option<u64>,
}

impl Relayed {
    fn new(watch: Watch) -> Self {
        Self {
            pulse: CollectionPulse {
                collection: watch.collection,
                name: watch.name,
                stats: Default::default(),
                history: History::default(),
            },
            recorded_at: None,
        }
    }
}

/// Pictures held for events yet to be ingested.
const MAX_IMAGES: usize = 500;

impl PulseBook {
    /// An empty book for `chain`, watching nothing.
    pub fn new(chain: ChainRef, limits: FeedLimits) -> Self {
        Self {
            chain,
            collections: Vec::new(),
            feed: Feed::new(limits),
            live: Liveness::Starting,
            rates: Vec::new(),
            images: VecDeque::new(),
        }
    }

    /// Tells the book what tokens look like — the marketplace's picture URLs from the raw
    /// events the envelopes were translated from. The events [`Self::ingest`] builds next carry
    /// them. A newer URL for a token replaces the older.
    pub fn note_images(&mut self, images: impl IntoIterator<Item = (TokenRef, String)>) {
        for (token, url) in images {
            if url.is_empty() {
                continue;
            }
            self.images.retain(|(held, _)| held != &token);
            self.images.push_back((token, url));
        }
        while self.images.len() > MAX_IMAGES {
            self.images.pop_front();
        }
    }

    fn image_of(&self, token: &TokenRef) -> Option<String> {
        self.images
            .iter()
            .rev()
            .find(|(held, _)| held == token)
            .map(|(_, url)| url.clone())
    }

    /// Every currency a page may be shown a price in — the chain's native coin always, then
    /// each contract currency the feed or a record names — so a host knows which rates to fetch.
    pub fn currencies(&self) -> Vec<Currency> {
        let mut seen = vec![Currency::Native];
        let mut note = |currency: &Currency| {
            if !seen.contains(currency) {
                seen.push(currency.clone());
            }
        };
        for entry in self.feed.entries() {
            if let FeedEntry::Event(event) = entry {
                let price = match &event.kind {
                    PulseKind::Sale { price } | PulseKind::Mint { price } => price.as_ref(),
                    PulseKind::Listing { price } => Some(price),
                    PulseKind::Transfer => None,
                };
                if let Some(price) = price {
                    note(&price.currency);
                }
            }
        }
        for relayed in &self.collections {
            let stats = &relayed.pulse.stats;
            for price in stats.volume_24h.iter().chain(stats.floor.price()) {
                note(&price.currency);
            }
            if let Some(price) = stats
                .last_sale
                .as_ref()
                .and_then(|sale| sale.price.as_ref())
            {
                note(&price.currency);
            }
        }
        seen
    }

    /// Replaces the USD rates. A delta only when they changed.
    pub fn set_rates(&mut self, rates: Vec<UsdRate>) -> Option<PulseDelta> {
        (self.rates != rates).then(|| {
            self.rates = rates.clone();
            PulseDelta::Rates(rates)
        })
    }

    pub fn rates(&self) -> &[UsdRate] {
        &self.rates
    }

    /// The book as a host stores it: the parts every collection shares, and each collection
    /// on its own — so the stored size grows by a row per collection rather than one blob
    /// growing past a row's limit.
    pub fn to_parts(&self) -> (BookHead, Vec<CollectionPart>) {
        (
            BookHead {
                chain: self.chain,
                feed: self.feed.clone(),
                live: self.live,
                rates: self.rates.clone(),
            },
            self.collections
                .iter()
                .cloned()
                .map(CollectionPart)
                .collect(),
        )
    }

    /// A book from its stored parts, its collections in the order given.
    pub fn from_parts(head: BookHead, parts: Vec<CollectionPart>) -> Self {
        Self {
            chain: head.chain,
            collections: parts.into_iter().map(|part| part.0).collect(),
            feed: head.feed,
            live: head.live,
            rates: head.rates,
            images: VecDeque::new(),
        }
    }

    pub fn chain(&self) -> ChainRef {
        self.chain
    }

    /// Whether `collection` is being watched.
    pub fn watches(&self, collection: &AssetType) -> bool {
        self.relayed(collection).is_some()
    }

    /// Makes the watch set `watch`, in that order: collections not in it leave (with their feed
    /// entries), new ones join, and a renamed one is announced again. Collections on another
    /// chain are ignored.
    pub fn set_watch(&mut self, watch: Vec<Watch>) -> Vec<PulseDelta> {
        let chain = self.chain;
        let watch: Vec<Watch> = watch
            .into_iter()
            .filter(|wanted| wanted.collection.chain() == chain)
            .collect();
        let mut deltas = Vec::new();

        let mut kept = Vec::new();
        for relayed in std::mem::take(&mut self.collections) {
            let collection = &relayed.pulse.collection;
            if watch.iter().any(|wanted| &wanted.collection == collection) {
                kept.push(relayed);
            } else {
                self.feed.forget(collection);
                deltas.push(PulseDelta::Unwatched(relayed.pulse.collection));
            }
        }

        for wanted in watch {
            if self.watches(&wanted.collection) {
                continue; // listed twice
            }
            match kept
                .iter()
                .position(|relayed| relayed.pulse.collection == wanted.collection)
            {
                Some(index) => {
                    let mut relayed = kept.swap_remove(index);
                    if relayed.pulse.name != wanted.name {
                        relayed.pulse.name = wanted.name;
                        deltas.push(PulseDelta::Watched(relayed.pulse.clone()));
                    }
                    self.collections.push(relayed);
                }
                None => {
                    let relayed = Relayed::new(wanted);
                    deltas.push(PulseDelta::Watched(relayed.pulse.clone()));
                    self.collections.push(relayed);
                }
            }
        }
        deltas
    }

    /// Puts a batch of envelopes on the feed. Returns the deltas to send — each new or merged
    /// event — and what was done with each envelope. The stats are not the feed's: they come
    /// back from the record ([`Self::record`]).
    pub fn ingest(&mut self, events: &[ChainEvent]) -> (Vec<PulseDelta>, IngestReport) {
        let mut deltas = Vec::new();
        let mut report = IngestReport::default();
        for event in events {
            if !self.watches(&event.collection) {
                report.unwatched += 1;
                continue;
            }
            let pulse = pulse_event(event).map(|mut pulse| {
                pulse.image = self.image_of(&pulse.token);
                pulse
            });
            match pulse {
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
        (deltas, report)
    }

    /// Relays what `pulse.collection`'s record reported at `now`: the deltas that bring a page
    /// from what it was last sent to this. Nothing for a collection the book does not watch, or
    /// a report that changes nothing.
    ///
    /// A page extends its floor series itself from each `Stats` delta (an observed step at
    /// `floor_since`). Where the record's series is not what that would make — an estimate
    /// filled in, steps the page never saw — the whole series goes first, as `FloorHistory`.
    /// The name stays the watch set's.
    pub fn record(&mut self, pulse: CollectionPulse, now: u64) -> Vec<PulseDelta> {
        let Some(relayed) = self
            .collections
            .iter_mut()
            .find(|relayed| relayed.pulse.collection == pulse.collection)
        else {
            return Vec::new();
        };
        relayed.recorded_at = Some(now);
        let held = &mut relayed.pulse;
        let mut deltas = Vec::new();

        let mut expected = held.history.clone();
        if let Some(at) = pulse.stats.floor_since {
            expected.record_floor(FloorPoint::observed(at, pulse.stats.floor.price().cloned()));
        }
        expected.prune(now);
        let mut reported = pulse.history.clone();
        reported.prune(now);
        if expected.floor != reported.floor {
            deltas.push(PulseDelta::FloorHistory {
                collection: pulse.collection.clone(),
                floor: reported.floor.clone(),
            });
        }
        if held.stats != pulse.stats {
            deltas.push(PulseDelta::Stats {
                collection: pulse.collection.clone(),
                stats: pulse.stats.clone(),
            });
        }
        held.stats = pulse.stats;
        held.history = reported;
        deltas
    }

    /// The watched collections whose record has not answered within `max_age` seconds of
    /// `now` — or ever: the ones worth asking again.
    pub fn stale(&self, now: u64, max_age: u64) -> Vec<AssetType> {
        self.collections
            .iter()
            .filter(|relayed| {
                relayed
                    .recorded_at
                    .is_none_or(|at| now.saturating_sub(at) >= max_age)
            })
            .map(|relayed| relayed.pulse.collection.clone())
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

    /// Records a stretch the host was not hearing the stream. (The records are told too, by the
    /// host: a floor checked empty is no longer vouched for.)
    pub fn gap(&mut self, gap: Gap) -> PulseDelta {
        self.feed.push_gap(gap);
        PulseDelta::Gap(gap)
    }

    /// Puts a catch-up's envelopes on the feed, then marks it with what they held — after them,
    /// so newest first the marker heads the history. Returns the deltas to send: the events,
    /// then the marker. No marker for a catch-up that found nothing new.
    pub fn catch_up(
        &mut self,
        envelopes: &[ChainEvent],
        from: u64,
        now: u64,
    ) -> (Vec<PulseDelta>, IngestReport) {
        let (mut deltas, report) = self.ingest(envelopes);
        let sales = deltas
            .iter()
            .filter(|delta| {
                matches!(delta, PulseDelta::Event(event) if matches!(event.kind, PulseKind::Sale { .. }))
            })
            .count();
        let events = report.added + report.merged;
        if events > 0 {
            let caught = CatchUp {
                from,
                to: now,
                events,
                sales: u32::try_from(sales).unwrap_or(u32::MAX),
            };
            self.feed.push_caught_up(caught);
            deltas.push(PulseDelta::CaughtUp(caught));
        }
        (deltas, report)
    }

    /// What a newly connected page is sent: each collection as its record last reported it.
    ///
    /// Backfills are the host's, not the book's: it adds the ones under way.
    pub fn snapshot(&self) -> PulseSnapshot {
        PulseSnapshot {
            chain: self.chain,
            collections: self
                .collections
                .iter()
                .map(|relayed| relayed.pulse.clone())
                .collect(),
            recent: self.feed.to_vec(),
            live: self.live,
            rates: self.rates.clone(),
            backfills: Vec::new(),
        }
    }

    fn relayed(&self, collection: &AssetType) -> Option<&Relayed> {
        self.collections
            .iter()
            .find(|relayed| &relayed.pulse.collection == collection)
    }
}

/// The parts of a stored book every collection shares: see [`PulseBook::to_parts`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookHead {
    chain: ChainRef,
    feed: Feed,
    live: Liveness,
    #[serde(default)]
    rates: Vec<UsdRate>,
}

/// One collection's part of a stored book. Opaque: a host stores and returns it whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionPart(Relayed);

impl CollectionPart {
    /// Which collection — the key a host stores the part under.
    pub fn collection(&self) -> &AssetType {
        &self.0.pulse.collection
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::market::tests::{
        NOW, chain, eth, initiates, listed, minted, sold, syndicate, token, transferred,
    };
    use crate::{CollectionMarket, CollectionStats, Floor, FloorTrace};
    use chain_events::{EventBody, MarketEvent, Order, Price, Side};
    use std::str::FromStr;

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

    fn pulse_of(book: &PulseBook) -> CollectionPulse {
        book.snapshot()
            .collections
            .into_iter()
            .find(|pulse| pulse.collection == syndicate())
            .unwrap()
    }

    #[test]
    fn a_sale_is_one_feed_entry_with_its_transfer() {
        let mut book = book();
        let (deltas, report) =
            book.ingest(&[sold("7", 5, NOW, "0xtx"), transferred("7", NOW, "0xtx")]);
        assert_eq!((report.added, report.merged), (1, 1));
        assert_eq!(book.snapshot().recent.len(), 1);
        assert_eq!(
            deltas.len(),
            2,
            "two event deltas and no stats: those are the record's"
        );
        assert_eq!(pulse_of(&book).stats, CollectionStats::default());
    }

    #[test]
    fn a_redelivered_batch_draws_nothing_twice() {
        let mut book = book();
        let batch = [sold("7", 5, NOW, "0xtx")];
        book.ingest(&batch);
        let (deltas, report) = book.ingest(&batch);
        assert_eq!(report.duplicates, 1);
        assert!(deltas.is_empty(), "{deltas:?}");
    }

    #[test]
    fn an_unwatched_collection_is_ignored_entirely() {
        let mut book = PulseBook::new(chain(), FeedLimits::default());
        let (deltas, report) = book.ingest(&[sold("7", 5, NOW, "0xtx")]);
        assert_eq!(report.unwatched, 1);
        assert!(deltas.is_empty());
    }

    #[test]
    fn a_mint_is_drawn() {
        let mut book = book();
        book.ingest(&[minted("11", NOW)]);
        assert!(matches!(
            &book.snapshot().recent[0],
            FeedEntry::Event(event) if event.kind == PulseKind::Mint { price: None }
        ));
    }

    /// The record's report is relayed: its stats as a delta, its series whole only where a
    /// page could not have made it from the stats alone.
    #[test]
    fn a_record_s_report_is_relayed_as_the_deltas_a_page_needs() {
        let mut book = book();
        let mut record = CollectionMarket::new(syndicate(), "Syndicate (record)".to_string());

        record.ingest(&[sold("7", 5, NOW, "0xa"), listed("1", "a", 50)], NOW);
        let deltas = book.record(record.pulse(), NOW);
        assert_eq!(deltas.len(), 1, "{deltas:?}");
        assert!(matches!(&deltas[0], PulseDelta::Stats { stats, .. } if stats.sales_24h == 1));
        let held = pulse_of(&book);
        assert_eq!(held.name, "Syndicate", "the watch set names it");
        assert_eq!(held.stats, record.pulse().stats);
        assert_eq!(held.history, record.pulse().history);

        // The same report again: nothing to say.
        assert!(book.record(record.pulse(), NOW).is_empty());

        // A floor move a page follows from the stats alone: stats only.
        record.ingest(&[listed("2", "b", 40)], NOW + 10);
        let deltas = book.record(record.pulse(), NOW + 10);
        assert!(
            matches!(deltas.as_slice(), [PulseDelta::Stats { .. }]),
            "{deltas:?}"
        );

        // An estimate rewrites the series before it: the whole series, then nothing else.
        let history = [envelope_listed_at("3", "c", 45, NOW - 5_000)];
        record.estimate_floor(&history, NOW + 20).unwrap();
        let deltas = book.record(record.pulse(), NOW + 20);
        match deltas.as_slice() {
            [PulseDelta::FloorHistory { floor, .. }] => {
                assert_eq!(floor[0].trace, FloorTrace::Estimated);
            }
            other => panic!("{other:?}"),
        }

        // A report for a collection the book does not watch is not relayed.
        let elsewhere = CollectionMarket::new(
            AssetType::new(
                chain(),
                "erc721",
                "0x0000000000000000000000000000000000000009",
            )
            .unwrap(),
            "Elsewhere".to_string(),
        );
        assert!(book.record(elsewhere.pulse(), NOW).is_empty());
    }

    fn envelope_listed_at(token_id: &str, order: &str, wei: u128, at: u64) -> ChainEvent {
        crate::market::tests::envelope(
            EventBody::Market(MarketEvent::Placed {
                order: chain_events::OrderRef::new(order),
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

    #[test]
    fn a_collection_is_stale_until_its_record_answers_and_again_after_a_while() {
        let mut book = book();
        assert_eq!(book.stale(NOW, 60), [syndicate(), initiates()]);
        let record = CollectionMarket::new(syndicate(), "Syndicate".to_string());
        book.record(record.pulse(), NOW);
        assert_eq!(book.stale(NOW + 59, 60), [initiates()]);
        assert_eq!(book.stale(NOW + 60, 60), [syndicate(), initiates()]);
    }

    #[test]
    fn the_watch_set_announces_joins_renames_and_leaves() {
        let mut book = book();
        book.ingest(&[sold("7", 5, NOW, "0xtx")]);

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
    fn a_catch_up_lands_its_events_then_a_marker_that_counts_them() {
        let mut book = book();
        let (deltas, _) = book.catch_up(
            &[
                sold("7", 5, NOW - 600, "0xa"),
                transferred("7", NOW - 600, "0xa"),
                transferred("8", NOW - 300, "0xb"),
            ],
            NOW - 3_600,
            NOW,
        );
        let caught = CatchUp {
            from: NOW - 3_600,
            to: NOW,
            events: 3,
            sales: 1,
        };
        assert_eq!(deltas.last(), Some(&PulseDelta::CaughtUp(caught)));
        // Newest first, the marker heads the history it introduces.
        assert_eq!(
            book.snapshot().recent.last(),
            Some(&FeedEntry::CaughtUp(caught))
        );

        // A catch-up that finds nothing new leaves no marker.
        let (deltas, _) = book.catch_up(&[sold("7", 5, NOW - 600, "0xa")], NOW - 60, NOW);
        assert!(!deltas.iter().any(|d| matches!(d, PulseDelta::CaughtUp(_))));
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
    fn an_event_carries_the_picture_the_host_noted_for_its_token() {
        let mut book = book();
        book.note_images([
            (token("1"), "https://i2c.seadn.io/old.png".to_string()),
            (token("1"), "https://i2c.seadn.io/one.png".to_string()),
            (token("9"), String::new()),
        ]);
        let (deltas, _) = book.ingest(&[sold("1", 30, NOW, "0xa"), sold("2", 20, NOW, "0xb")]);
        let images: Vec<Option<&str>> = deltas
            .iter()
            .filter_map(|delta| match delta {
                PulseDelta::Event(event) => Some(event.image.as_deref()),
                _ => None,
            })
            .collect();
        // The newer URL wins; a token nobody pictured has none.
        assert_eq!(images, [Some("https://i2c.seadn.io/one.png"), None]);
        // The transfer half arrives without one and merges into the pictured sale.
        book.ingest(&[transferred("1", NOW, "0xa")]);
        let FeedEntry::Event(entry) = book.snapshot().recent[0].clone() else {
            panic!("an event first");
        };
        assert_eq!(entry.image.as_deref(), Some("https://i2c.seadn.io/one.png"));
    }

    #[test]
    fn the_book_knows_which_currencies_need_a_rate() {
        let mut book = book();
        let weth = Price::contract(5, "0xweth", "WETH", 18);
        let in_weth = crate::market::tests::envelope(
            EventBody::Market(MarketEvent::Filled {
                order: Order::Unknown,
                side: Side::Ask,
                price: Some(weth.clone()),
                parties: Vec::new(),
            }),
            "9",
            NOW,
            "0xw",
            "weth",
        );
        book.ingest(&[sold("7", 5, NOW, "0xa"), in_weth]);
        // Native always, and the contract currency a sale named.
        assert_eq!(book.currencies(), vec![Currency::Native, weth.currency]);
    }

    #[test]
    fn rates_are_a_delta_only_when_they_change_and_ride_the_snapshot() {
        let mut book = book();
        let rates = vec![UsdRate {
            currency: Currency::Native,
            cents: 163_278,
            at: NOW,
        }];
        assert_eq!(
            book.set_rates(rates.clone()),
            Some(PulseDelta::Rates(rates.clone()))
        );
        assert_eq!(book.set_rates(rates.clone()), None);
        assert_eq!(book.snapshot().rates, rates);
    }

    #[test]
    fn the_book_survives_being_stored_in_parts() {
        let mut book = book();
        book.ingest(&[listed("1", "a", 50), sold("7", 5, NOW, "0xtx")]);
        let mut record = CollectionMarket::new(syndicate(), "Syndicate".to_string());
        record.ingest(&[listed("1", "a", 50)], NOW);
        book.record(record.pulse(), NOW);
        assert!(matches!(pulse_of(&book).stats.floor, Floor::Listed { .. }));

        let (head, parts) = book.to_parts();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].collection(), &syndicate());
        // Each part on its own, as a host stores them.
        let head: BookHead = serde_json::from_str(&serde_json::to_string(&head).unwrap()).unwrap();
        let parts: Vec<CollectionPart> = parts
            .iter()
            .map(|part| serde_json::from_str(&serde_json::to_string(part).unwrap()).unwrap())
            .collect();
        assert_eq!(PulseBook::from_parts(head, parts), book);
    }
}
