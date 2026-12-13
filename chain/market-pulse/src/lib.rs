//! A chain's market pulse: real sales, listings and mints, streamed onto a page as they
//! happen.
//!
//! One pulse host per chain (a Durable Object that also holds the marketplace socket)
//! keeps a short feed and per-collection stats, and serves them over a ui-flow socket:
//! a [`PulseSnapshot`] on connect, then [`PulseDelta`]s. Pages connect to it directly,
//! cross-origin, and present a short-lived [`token`] as their first action.
//!
//! This crate is everything the host and a page must agree on, and nothing either one
//! does alone:
//!
//! - [`wire`]: the snapshot, the deltas, the one client action, and the socket's
//!   message types.
//! - [`feed`]: the bounded feed both ends keep, with the merge rule that turns a sale's
//!   separate transfer into one entry, and [`PulseView`], the fold a page applies.
//! - [`translate`]: a [`chain_events::ChainEvent`] into a [`PulseEvent`], or the named
//!   reason it does not belong on a pulse.
//! - [`token`]: the access token's claims, issuing and verification.
//! - [`book`]: the pulse host's side — [`PulseBook`] holds the watch set, the feed, and what
//!   each collection's record last reported, and turns each change into the deltas to send.
//! - [`market`]: one collection's record — [`CollectionMarket`] holds the rolling windows, the
//!   stream floor, the REST check and the floor estimate. Kept by the collection's own host.
//! - [`record`]: what the pulse and a collection's host send each other.
//! - [`interest`]: a collection's host leasing the pulse's attention while someone looks.
//!
//! # Honesty rules
//!
//! - **The pulse is a showcase; the ledger is the record.** The stream it is fed from
//!   has no replay, so a reconnect is shown as a [`Gap`] in the feed rather than
//!   papered over.
//! - **A quiet feed is not a quiet market.** [`Liveness`] says whether the host is
//!   hearing the stream at all, so a page only says "live" when it is.
//! - **A floor has a source.** [`Floor`] separates "never established" from "nothing is
//!   listed", and says whether the stream or a REST check set it.
//!
//! The design is `cnft.dev-workers/docs/design/robinhood/MARKET_PULSE.md`.

pub mod book;
pub mod feed;
pub mod interest;
pub mod market;
pub mod record;
pub mod token;
pub mod translate;
pub mod wire;

pub use book::{BookHead, CollectionPart, IngestReport, PulseBook, Watch};
pub use feed::{Admitted, Change, Feed, FeedLimits, PulseView};
pub use interest::{
    INTEREST_PATH, Interest, InterestReply, LEASE_RENEW_SECS, LEASE_TTL_SECS, MAX_LEASE_SECS,
};
pub use market::{
    CollectionMarket, EstimateError, LiveAsk, MarketIngest, RestFloor, RestListing, Swept,
};
pub use record::{
    FOLLOW_LAPSE_SECS, Following, MARKET_BATCH_PATH, MARKET_ONBOARD_PATH, MARKET_PULSE_PATH,
    MarketBatch, MarketBatchReply, SaleRecord, sale_record,
};
pub use token::{
    Audience, CLAIMS_VERSION, Collections, IssueError, KeyError, KeyRing, MAX_TOKEN_SECS,
    PUBLIC_TOKEN_SECS, PulseClaims, PulseTicket, Scope, TokenError, TokenGrant, TokenKey,
    TokenRequest, issue, origin_matches, verify,
};
pub use translate::{Skipped, pulse_event};
pub use wire::{
    AUTH_TIMEOUT_SECS, Backfill, BackfillState, BackfillWait, BackfillWork, CatchUp,
    CollectionPulse, CollectionStats, FeedEntry, Floor, FloorPoint, FloorSource, FloorTrace, Gap,
    HISTORY_SECS, History, INTERNAL_TOKEN_PATH, LastSale, Liveness, MAX_HISTORY_POINTS, PULSE_PATH,
    PulseAction, PulseClientMessage, PulseDelta, PulseEvent, PulseKind, PulseServerMessage,
    PulseSnapshot, SITE_TOKEN_PATH, SalePoint, UsdRate, is_native_unit, usd_cents,
};

// The identities and price the wire is written in, re-exported so a page names them
// without taking `chain-events` as a dependency of its own.
pub use chain_events::{AssetType, ChainRef, Currency, EventId, Price, TokenRef};
