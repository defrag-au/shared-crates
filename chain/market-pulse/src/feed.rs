//! The feed both ends keep, and the fold a page applies.
//!
//! The host keeps a [`Feed`] to build its snapshot from; a page keeps one inside
//! [`PulseView`] and pushes every delta into it. Because both run the same
//! [`Feed::push`], a page that connected an hour ago and a page that connected a second
//! ago show the same entries.
//!
//! # One sale, one entry
//!
//! OpenSea reports a sale twice: `item_sold`, and the `item_transferred` the sale caused.
//! They carry different envelope ids (one is a market fact, one a movement) but the same
//! token and the same transaction, and a pulse that drew both would show every sale
//! followed by a mysterious transfer. So entries for the same token in the same
//! transaction merge, whichever arrives first:
//!
//! | already in the feed | arriving | becomes |
//! | --- | --- | --- |
//! | transfer | sale | the sale |
//! | sale | transfer | the sale |
//! | mint | sale | the mint, priced |
//! | sale | mint | the mint, priced |
//!
//! The merged entry keeps its place and its id, so a page does not see it jump.

use std::collections::VecDeque;

use chain_events::{AssetType, ChainRef, EventId};
use serde::{Deserialize, Serialize};

use crate::wire::{
    Backfill, BackfillState, CatchUp, CollectionPulse, FeedEntry, FloorPoint, Gap, Liveness,
    PulseDelta, PulseEvent, PulseKind, PulseSnapshot, SalePoint, UsdRate,
};

/// How much of the feed is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedLimits {
    /// Events kept per collection, so one busy collection cannot push a quiet one off
    /// the page.
    pub per_collection: usize,
    /// Entries kept in all.
    pub total: usize,
}

impl Default for FeedLimits {
    fn default() -> Self {
        Self {
            per_collection: 200,
            total: 400,
        }
    }
}

/// What [`Feed::push`] did with an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admitted {
    /// A new entry, at the end.
    Added,
    /// Merged into an existing entry for the same token and transaction, which keeps
    /// this id. A page may want to re-draw that entry.
    Merged { into: EventId },
    /// Already in the feed.
    Duplicate,
}

/// A bounded feed, oldest entry first. Serialisable so a host can keep it across a
/// restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Feed {
    entries: VecDeque<FeedEntry>,
    limits: FeedLimits,
}

impl Feed {
    /// An empty feed.
    pub fn new(limits: FeedLimits) -> Self {
        Self {
            entries: VecDeque::new(),
            limits,
        }
    }

    /// A feed holding `entries`, oldest first, as a snapshot delivers them. Pushed one
    /// by one, so a snapshot from a host with larger limits is trimmed to these.
    pub fn from_entries(entries: Vec<FeedEntry>, limits: FeedLimits) -> Self {
        let mut feed = Self::new(limits);
        for entry in entries {
            match entry {
                FeedEntry::Event(event) => {
                    feed.push(event);
                }
                FeedEntry::Gap(gap) => feed.push_gap(gap),
                FeedEntry::CaughtUp(caught) => feed.push_caught_up(caught),
            }
        }
        feed
    }

    /// Adds an event, merging it with the entry it duplicates if there is one.
    pub fn push(&mut self, event: PulseEvent) -> Admitted {
        if self.position_of(event.id).is_some() {
            return Admitted::Duplicate;
        }
        if let Some(index) = self.companion_of(&event)
            && let FeedEntry::Event(existing) = &mut self.entries[index]
            && let Some(kind) = merge(&existing.kind, &event.kind)
        {
            existing.kind = kind;
            // Either half may be the one that named the picture.
            if existing.image.is_none() {
                existing.image = event.image;
            }
            return Admitted::Merged { into: existing.id };
        }
        let collection = event.collection.clone();
        self.entries.push_back(FeedEntry::Event(event));
        self.trim(&collection);
        Admitted::Added
    }

    /// Records that the host was not hearing the stream for a while.
    pub fn push_gap(&mut self, gap: Gap) {
        self.push_marker(FeedEntry::Gap(gap));
    }

    /// Records a catch-up, after the events it found.
    pub fn push_caught_up(&mut self, caught: CatchUp) {
        self.push_marker(FeedEntry::CaughtUp(caught));
    }

    fn push_marker(&mut self, marker: FeedEntry) {
        self.entries.push_back(marker);
        while self.entries.len() > self.limits.total {
            self.entries.pop_front();
        }
    }

    /// Drops every event of a collection that left the watch set.
    pub fn forget(&mut self, collection: &AssetType) {
        self.entries.retain(|entry| match entry {
            FeedEntry::Event(event) => &event.collection != collection,
            FeedEntry::Gap(_) | FeedEntry::CaughtUp(_) => true,
        });
    }

    /// The entries, oldest first.
    pub fn entries(&self) -> impl DoubleEndedIterator<Item = &FeedEntry> {
        self.entries.iter()
    }

    /// The entries, oldest first, as a snapshot carries them.
    pub fn to_vec(&self) -> Vec<FeedEntry> {
        self.entries.iter().cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn position_of(&self, id: EventId) -> Option<usize> {
        self.entries
            .iter()
            .rposition(|entry| matches!(entry, FeedEntry::Event(event) if event.id == id))
    }

    /// The newest entry for the same token in the same transaction. No transaction, no
    /// companion: two facts that cannot be placed in one transaction are not merged.
    fn companion_of(&self, event: &PulseEvent) -> Option<usize> {
        let tx = event.tx.as_deref()?;
        self.entries.iter().rposition(|entry| {
            matches!(entry, FeedEntry::Event(existing)
                if existing.tx.as_deref() == Some(tx) && existing.token == event.token)
        })
    }

    fn trim(&mut self, collection: &AssetType) {
        let held = self
            .entries
            .iter()
            .filter(
                |entry| matches!(entry, FeedEntry::Event(event) if &event.collection == collection),
            )
            .count();
        if held > self.limits.per_collection
            && let Some(oldest) = self.entries.iter().position(
                |entry| matches!(entry, FeedEntry::Event(event) if &event.collection == collection),
            )
        {
            self.entries.remove(oldest);
        }
        while self.entries.len() > self.limits.total {
            self.entries.pop_front();
        }
    }
}

/// What one fact about a token in a transaction becomes when a second arrives.
fn merge(existing: &PulseKind, arriving: &PulseKind) -> Option<PulseKind> {
    match (existing, arriving) {
        (PulseKind::Transfer, PulseKind::Sale { price }) => Some(PulseKind::Sale {
            price: price.clone(),
        }),
        (PulseKind::Sale { price }, PulseKind::Transfer) => Some(PulseKind::Sale {
            price: price.clone(),
        }),
        (PulseKind::Mint { price: None }, PulseKind::Sale { price })
        | (PulseKind::Sale { price }, PulseKind::Mint { .. }) => Some(PulseKind::Mint {
            price: price.clone(),
        }),
        _ => None,
    }
}

/// What applying a delta changed, so a page knows what to animate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Event(Admitted),
    Stats(AssetType),
    Liveness,
    Gap,
    /// A catch-up's marker joined the feed.
    CaughtUp,
    Watched(AssetType),
    Unwatched(AssetType),
    /// Stats for a collection the page was never told about. Ignored; a resync's
    /// snapshot will carry it.
    UnknownCollection(AssetType),
    /// The USD rates changed: every price shown in dollars may read differently.
    Rates,
    /// A collection's floor series was replaced: an estimate of the stretch before the host
    /// was watching arrived.
    FloorHistory(AssetType),
    /// A collection's background backfill started, is waiting, or finished.
    Backfill(AssetType),
}

/// The pulse as a page holds it: a snapshot with every delta since folded in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulseView {
    chain: Option<ChainRef>,
    collections: Vec<CollectionPulse>,
    feed: Feed,
    live: Liveness,
    rates: Vec<UsdRate>,
    /// Backfills under way or waiting, at most one per collection and kind of work.
    backfills: Vec<Backfill>,
}

impl PulseView {
    /// A view with nothing in it yet.
    pub fn new(limits: FeedLimits) -> Self {
        Self {
            chain: None,
            collections: Vec::new(),
            feed: Feed::new(limits),
            live: Liveness::Starting,
            rates: Vec::new(),
            backfills: Vec::new(),
        }
    }

    /// Replaces everything with a snapshot: on connect, and on every resync.
    pub fn apply_snapshot(&mut self, snapshot: PulseSnapshot) {
        self.chain = Some(snapshot.chain);
        self.collections = snapshot.collections;
        self.feed = Feed::from_entries(snapshot.recent, self.feed.limits);
        self.live = snapshot.live;
        self.rates = snapshot.rates;
        self.backfills = snapshot.backfills;
        self.backfills
            .retain(|backfill| backfill.state != BackfillState::Finished);
    }

    /// The backfill under way or waiting for `collection`, if any.
    pub fn backfill(&self, collection: &AssetType) -> Option<&Backfill> {
        self.backfills
            .iter()
            .find(|backfill| &backfill.collection == collection)
    }

    /// Folds one delta in.
    pub fn apply(&mut self, delta: PulseDelta) -> Change {
        match delta {
            PulseDelta::Event(event) => {
                let point = match &event.kind {
                    PulseKind::Sale { price: Some(price) } => Some(SalePoint {
                        id: event.id,
                        at: event.at,
                        price: price.clone(),
                    }),
                    _ => None,
                };
                let collection = event.collection.clone();
                let admitted = self.feed.push(event);
                if admitted != Admitted::Duplicate
                    && let Some(point) = point
                    && let Some(watched) = self
                        .collections
                        .iter_mut()
                        .find(|watched| watched.collection == collection)
                {
                    watched.history.record_sale(point);
                }
                Change::Event(admitted)
            }
            PulseDelta::Stats { collection, stats } => {
                match self
                    .collections
                    .iter_mut()
                    .find(|watched| watched.collection == collection)
                {
                    Some(watched) => {
                        if let Some(at) = stats.floor_since {
                            watched.history.record_floor(FloorPoint::observed(
                                at,
                                stats.floor.price().cloned(),
                            ));
                        }
                        watched.stats = stats;
                        Change::Stats(collection)
                    }
                    None => Change::UnknownCollection(collection),
                }
            }
            PulseDelta::Liveness(live) => {
                self.live = live;
                Change::Liveness
            }
            PulseDelta::Gap(gap) => {
                self.feed.push_gap(gap);
                Change::Gap
            }
            PulseDelta::CaughtUp(caught) => {
                self.feed.push_caught_up(caught);
                Change::CaughtUp
            }
            PulseDelta::Watched(pulse) => {
                let collection = pulse.collection.clone();
                match self
                    .collections
                    .iter_mut()
                    .find(|watched| watched.collection == collection)
                {
                    Some(watched) => *watched = pulse,
                    None => self.collections.push(pulse),
                }
                Change::Watched(collection)
            }
            PulseDelta::Unwatched(collection) => {
                self.collections
                    .retain(|watched| watched.collection != collection);
                self.feed.forget(&collection);
                self.backfills
                    .retain(|backfill| backfill.collection != collection);
                Change::Unwatched(collection)
            }
            PulseDelta::Rates(rates) => {
                self.rates = rates;
                Change::Rates
            }
            PulseDelta::FloorHistory { collection, floor } => {
                match self
                    .collections
                    .iter_mut()
                    .find(|watched| watched.collection == collection)
                {
                    Some(watched) => {
                        watched.history.floor = floor;
                        Change::FloorHistory(collection)
                    }
                    None => Change::UnknownCollection(collection),
                }
            }
            PulseDelta::Backfill(backfill) => {
                let collection = backfill.collection.clone();
                self.backfills.retain(|held| {
                    !(held.collection == backfill.collection && held.work == backfill.work)
                });
                if backfill.state != BackfillState::Finished {
                    self.backfills.push(backfill);
                }
                Change::Backfill(collection)
            }
        }
    }

    /// Moves every collection's [`History`](crate::History) window to `now` (unix seconds).
    /// A page calls it as time passes — once a second is plenty.
    pub fn prune(&mut self, now: u64) {
        for watched in &mut self.collections {
            watched.history.prune(now);
        }
    }

    /// The USD rates in hand, for [`crate::usd_cents`].
    pub fn rates(&self) -> &[UsdRate] {
        &self.rates
    }

    /// The chain, once a snapshot has arrived.
    pub fn chain(&self) -> Option<ChainRef> {
        self.chain
    }

    pub fn collections(&self) -> &[CollectionPulse] {
        &self.collections
    }

    pub fn collection(&self, collection: &AssetType) -> Option<&CollectionPulse> {
        self.collections
            .iter()
            .find(|watched| &watched.collection == collection)
    }

    pub fn feed(&self) -> &Feed {
        &self.feed
    }

    pub fn liveness(&self) -> Liveness {
        self.live
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{CollectionStats, Floor};
    use chain_events::{Price, TokenRef};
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

    fn initiates() -> AssetType {
        AssetType::new(
            chain(),
            "erc721",
            "0x0d58589536f442da1c192c89232448c23d8b41bb",
        )
        .unwrap()
    }

    fn id(n: u128) -> EventId {
        EventId::try_from(format!("{n:032x}")).unwrap()
    }

    fn event(
        n: u128,
        collection: AssetType,
        token: &str,
        kind: PulseKind,
        tx: Option<&str>,
    ) -> PulseEvent {
        PulseEvent {
            id: id(n),
            token: TokenRef::new(collection.clone(), Some(token)).unwrap(),
            collection,
            kind,
            at: 1_790_000_000 + n as u64,
            tx: tx.map(str::to_string),
            image: None,
        }
    }

    fn sale(wei: u128) -> PulseKind {
        PulseKind::Sale {
            price: Some(Price::native(wei, 18)),
        }
    }

    fn events(feed: &Feed) -> Vec<&PulseEvent> {
        feed.entries()
            .filter_map(|entry| match entry {
                FeedEntry::Event(event) => Some(event),
                FeedEntry::Gap(_) | FeedEntry::CaughtUp(_) => None,
            })
            .collect()
    }

    #[test]
    fn a_sale_and_its_transfer_are_one_entry_whichever_arrives_first() {
        for (first, second) in [
            (PulseKind::Transfer, sale(5)),
            (sale(5), PulseKind::Transfer),
        ] {
            let mut feed = Feed::new(FeedLimits::default());
            assert_eq!(
                feed.push(event(1, syndicate(), "7", first, Some("0xtx"))),
                Admitted::Added
            );
            assert_eq!(
                feed.push(event(2, syndicate(), "7", second, Some("0xtx"))),
                Admitted::Merged { into: id(1) }
            );
            let kept = events(&feed);
            assert_eq!(kept.len(), 1);
            assert_eq!(kept[0].kind, sale(5));
            assert_eq!(kept[0].id, id(1), "the entry keeps its place and id");
        }
    }

    #[test]
    fn a_mint_that_was_a_sale_is_a_priced_mint() {
        let mut feed = Feed::new(FeedLimits::default());
        feed.push(event(
            1,
            syndicate(),
            "7",
            PulseKind::Mint { price: None },
            Some("0xtx"),
        ));
        feed.push(event(2, syndicate(), "7", sale(9), Some("0xtx")));
        assert_eq!(
            events(&feed)[0].kind,
            PulseKind::Mint {
                price: Some(Price::native(9, 18))
            }
        );
    }

    #[test]
    fn different_tokens_or_transactions_do_not_merge() {
        let mut feed = Feed::new(FeedLimits::default());
        feed.push(event(
            1,
            syndicate(),
            "7",
            PulseKind::Transfer,
            Some("0xtx"),
        ));
        assert_eq!(
            feed.push(event(2, syndicate(), "8", sale(5), Some("0xtx"))),
            Admitted::Added
        );
        assert_eq!(
            feed.push(event(3, syndicate(), "7", sale(5), Some("0xother"))),
            Admitted::Added
        );
        // No transaction, nothing to join on.
        assert_eq!(
            feed.push(event(4, syndicate(), "7", sale(5), None)),
            Admitted::Added
        );
        assert_eq!(events(&feed).len(), 4);
    }

    #[test]
    fn two_sales_of_one_token_in_one_transaction_stay_two() {
        let mut feed = Feed::new(FeedLimits::default());
        feed.push(event(1, syndicate(), "7", sale(5), Some("0xtx")));
        assert_eq!(
            feed.push(event(2, syndicate(), "7", sale(6), Some("0xtx"))),
            Admitted::Added
        );
    }

    #[test]
    fn a_repeated_event_is_a_duplicate() {
        let mut feed = Feed::new(FeedLimits::default());
        feed.push(event(1, syndicate(), "7", sale(5), Some("0xtx")));
        assert_eq!(
            feed.push(event(1, syndicate(), "7", sale(5), Some("0xtx"))),
            Admitted::Duplicate
        );
    }

    #[test]
    fn a_busy_collection_cannot_push_a_quiet_one_off_the_feed() {
        let limits = FeedLimits {
            per_collection: 3,
            total: 10,
        };
        let mut feed = Feed::new(limits);
        feed.push(event(0, initiates(), "1", sale(1), None));
        for n in 1..=20 {
            feed.push(event(n, syndicate(), &n.to_string(), sale(1), None));
        }
        let kept = events(&feed);
        assert_eq!(kept.len(), 4);
        assert_eq!(kept[0].collection, initiates());
        // The busy collection keeps its newest three.
        let ids: Vec<EventId> = kept[1..].iter().map(|event| event.id).collect();
        assert_eq!(ids, vec![id(18), id(19), id(20)]);
    }

    #[test]
    fn the_total_bound_drops_the_oldest_entries() {
        let limits = FeedLimits {
            per_collection: 100,
            total: 3,
        };
        let mut feed = Feed::new(limits);
        feed.push_gap(Gap { from: 1, to: 2 });
        for n in 1..=3 {
            feed.push(event(n, syndicate(), &n.to_string(), sale(1), None));
        }
        assert_eq!(feed.len(), 3);
        assert!(
            feed.entries()
                .all(|entry| matches!(entry, FeedEntry::Event(_)))
        );
    }

    fn pulse(collection: AssetType, name: &str) -> CollectionPulse {
        CollectionPulse {
            collection,
            name: name.to_string(),
            stats: CollectionStats::default(),
            history: crate::History::default(),
        }
    }

    fn snapshot() -> PulseSnapshot {
        PulseSnapshot {
            chain: chain(),
            collections: vec![
                pulse(syndicate(), "Syndicate"),
                pulse(initiates(), "TMO: Initiates"),
            ],
            recent: vec![
                FeedEntry::Event(event(
                    1,
                    syndicate(),
                    "7",
                    PulseKind::Transfer,
                    Some("0xtx"),
                )),
                FeedEntry::Gap(Gap { from: 10, to: 20 }),
            ],
            live: Liveness::Live {
                last_frame_at: 1_790_000_100,
            },
            rates: Vec::new(),
            backfills: Vec::new(),
        }
    }

    #[test]
    fn a_backfill_is_shown_while_it_runs_or_waits_and_gone_when_it_finishes() {
        use crate::{BackfillWait, BackfillWork};
        let mut view = PulseView::new(FeedLimits::default());
        view.apply_snapshot(snapshot());
        let backfill = |state| Backfill {
            collection: syndicate(),
            work: BackfillWork::FloorEstimate,
            state,
        };
        assert_eq!(
            view.apply(PulseDelta::Backfill(backfill(BackfillState::Running {
                started_at: 1
            }))),
            Change::Backfill(syndicate())
        );
        assert_eq!(
            view.backfill(&syndicate()).map(|held| held.state),
            Some(BackfillState::Running { started_at: 1 })
        );
        // A later state replaces the earlier one.
        view.apply(PulseDelta::Backfill(backfill(BackfillState::Waiting {
            until: 9,
            reason: BackfillWait::NoFloorYet,
        })));
        assert!(matches!(
            view.backfill(&syndicate()).map(|held| held.state),
            Some(BackfillState::Waiting { .. })
        ));
        view.apply(PulseDelta::Backfill(backfill(BackfillState::Finished)));
        assert_eq!(view.backfill(&syndicate()), None);
        assert_eq!(view.backfill(&initiates()), None);
    }

    #[test]
    fn rates_arrive_with_the_snapshot_and_are_replaced_by_a_delta() {
        let mut view = PulseView::new(FeedLimits::default());
        let mut snap = snapshot();
        let eth = UsdRate {
            currency: chain_events::Currency::Native,
            cents: 163_278,
            at: 1,
        };
        snap.rates = vec![eth.clone()];
        view.apply_snapshot(snap);
        assert_eq!(view.rates(), [eth]);
        let newer = UsdRate {
            currency: chain_events::Currency::Native,
            cents: 170_000,
            at: 2,
        };
        assert_eq!(
            view.apply(PulseDelta::Rates(vec![newer.clone()])),
            Change::Rates
        );
        assert_eq!(view.rates(), [newer]);
    }

    #[test]
    fn a_page_folds_a_snapshot_and_its_deltas_into_what_the_host_holds() {
        let mut host = Feed::new(FeedLimits::default());
        let mut view = PulseView::new(FeedLimits::default());

        let snap = snapshot();
        for entry in snap.recent.clone() {
            match entry {
                FeedEntry::Event(event) => {
                    host.push(event);
                }
                FeedEntry::Gap(gap) => host.push_gap(gap),
                FeedEntry::CaughtUp(caught) => host.push_caught_up(caught),
            }
        }
        view.apply_snapshot(snap);
        assert_eq!(view.chain(), Some(chain()));
        assert_eq!(view.collections().len(), 2);

        let deltas = [
            PulseDelta::Event(event(2, syndicate(), "7", sale(5), Some("0xtx"))),
            PulseDelta::Event(event(
                3,
                initiates(),
                "1",
                PulseKind::Mint { price: None },
                Some("0xm"),
            )),
            PulseDelta::Gap(Gap { from: 30, to: 40 }),
        ];
        for delta in deltas {
            if let PulseDelta::Event(event) = &delta {
                host.push(event.clone());
            }
            if let PulseDelta::Gap(gap) = &delta {
                host.push_gap(*gap);
            }
            view.apply(delta);
        }
        assert_eq!(view.feed().to_vec(), host.to_vec());
        assert_eq!(events(view.feed())[0].kind, sale(5));
    }

    #[test]
    fn a_snapshot_replayed_as_deltas_changes_nothing() {
        // A delta that raced the snapshot it was already in must not double up.
        let mut view = PulseView::new(FeedLimits::default());
        let snap = snapshot();
        view.apply_snapshot(snap.clone());
        let before = view.feed().to_vec();
        for entry in snap.recent {
            if let FeedEntry::Event(event) = entry {
                assert_eq!(
                    view.apply(PulseDelta::Event(event)),
                    Change::Event(Admitted::Duplicate)
                );
            }
        }
        assert_eq!(view.feed().to_vec(), before);
    }

    #[test]
    fn a_page_extends_the_history_from_the_deltas_it_already_gets() {
        let mut view = PulseView::new(FeedLimits::default());
        view.apply_snapshot(snapshot());
        let history = |view: &PulseView| view.collection(&syndicate()).unwrap().history.clone();

        // A priced sale becomes a point; the same sale again, or a transfer, does not.
        let sold = event(2, syndicate(), "7", sale(5), Some("0xtx"));
        view.apply(PulseDelta::Event(sold.clone()));
        view.apply(PulseDelta::Event(sold));
        view.apply(PulseDelta::Event(event(
            4,
            syndicate(),
            "8",
            PulseKind::Transfer,
            Some("0xother"),
        )));
        let sales = history(&view).sales;
        assert_eq!(sales.len(), 1);
        assert_eq!(sales[0].price, Price::native(5, 18));
        assert_eq!(sales[0].at, 1_790_000_002);

        // A stats delta whose floor moved adds a step at `floor_since`; one that did not, none.
        let listed = |wei: u128, since: u64| CollectionStats {
            floor: Floor::Listed {
                price: Price::native(wei, 18),
                token: TokenRef::new(syndicate(), Some("7")).unwrap(),
                source: crate::FloorSource::Stream,
            },
            floor_since: Some(since),
            ..CollectionStats::default()
        };
        for stats in [listed(50, 100), listed(50, 100), listed(40, 200)] {
            view.apply(PulseDelta::Stats {
                collection: syndicate(),
                stats,
            });
        }
        let floor = history(&view).floor;
        assert_eq!(floor.len(), 2);
        assert_eq!(floor[1].at, 200);
        assert_eq!(floor[1].price, Some(Price::native(40, 18)));

        // A day on, the sale has left the window; the floor in force when it opened stays.
        view.prune(1_790_000_002 + crate::HISTORY_SECS + 1);
        let pruned = history(&view);
        assert!(pruned.sales.is_empty());
        assert_eq!(pruned.floor.len(), 1);
        assert_eq!(pruned.floor[0].price, Some(Price::native(40, 18)));
    }

    #[test]
    fn stats_land_on_their_collection_and_unknown_ones_are_ignored() {
        let mut view = PulseView::new(FeedLimits::default());
        view.apply_snapshot(snapshot());
        let stats = CollectionStats {
            sales_1h: 3,
            floor: Floor::Empty,
            ..CollectionStats::default()
        };
        assert_eq!(
            view.apply(PulseDelta::Stats {
                collection: syndicate(),
                stats: stats.clone()
            }),
            Change::Stats(syndicate())
        );
        assert_eq!(view.collection(&syndicate()).unwrap().stats, stats);

        let stranger = AssetType::new(
            chain(),
            "erc721",
            "0x0000000000000000000000000000000000000001",
        )
        .unwrap();
        assert_eq!(
            view.apply(PulseDelta::Stats {
                collection: stranger.clone(),
                stats
            }),
            Change::UnknownCollection(stranger)
        );
    }

    #[test]
    fn an_unwatched_collection_leaves_the_page_and_the_feed() {
        let mut view = PulseView::new(FeedLimits::default());
        view.apply_snapshot(snapshot());
        view.apply(PulseDelta::Unwatched(syndicate()));
        assert!(view.collection(&syndicate()).is_none());
        assert!(events(view.feed()).is_empty());
        // The gap is chain-wide, not the collection's, so it stays.
        assert_eq!(view.feed().len(), 1);
    }

    #[test]
    fn liveness_follows_the_host() {
        let mut view = PulseView::new(FeedLimits::default());
        assert_eq!(view.liveness(), Liveness::Starting);
        let lost = Liveness::Reconnecting {
            since: 5,
            last_frame_at: Some(4),
        };
        view.apply(PulseDelta::Liveness(lost));
        assert_eq!(view.liveness(), lost);
    }
}
