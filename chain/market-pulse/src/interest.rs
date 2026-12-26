//! Interest: a collection's host asking the socket holder to follow the collection.
//!
//! The pulse follows the union of every interest in a collection: the pages watching it, its
//! "always" switch, and **leases** from collection hosts. A host (collection-ownership's
//! per-collection object) holds a lease while someone is looking at the collection, renewing it
//! every [`LEASE_RENEW_SECS`] with a time to live of [`LEASE_TTL_SECS`], and lets it lapse when
//! nobody is — so a host that dies without saying so stops being followed within the TTL.
//!
//! A leased collection need not be one the pulse shows: the pulse looks its stream slug up
//! itself, follows it, and forwards its events to the host's record without drawing them.
//!
//! The design is `cnft.dev-workers/docs/design/robinhood/EVM_MARKET_IN_OWNERSHIP.md`.

use chain_events::AssetType;
use serde::{Deserialize, Serialize};

/// Where a host takes, renews or releases a lease: the socket holder, by service binding,
/// internal key, `POST` an [`Interest`].
pub const INTEREST_PATH: &str = "/internal/interest";

/// How often a host renews a lease it holds, seconds.
pub const LEASE_RENEW_SECS: u64 = 60;

/// The time to live a host asks for: two renewals, so one late or lost renewal does not drop it.
pub const LEASE_TTL_SECS: u64 = 2 * LEASE_RENEW_SECS;

/// The longest lease the holder grants, seconds. A longer ask is cut to this: a host that
/// stops renewing should stop costing a stream subscription soon.
pub const MAX_LEASE_SECS: u64 = 600;

/// The longest holder name accepted.
pub const MAX_HOLDER_LEN: usize = 128;

/// A host's lease on a collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Interest {
    /// The collection to follow, CAIP-19.
    pub collection: AssetType,
    /// Who holds the lease — one name per host, so two hosts interested in one collection hold
    /// a lease each, and one releasing leaves the other's standing.
    pub holder: String,
    /// Seconds from now the lease lasts; `0` releases it.
    pub ttl: u64,
}

impl Interest {
    /// A lease for the usual TTL.
    pub fn renew(collection: AssetType, holder: impl Into<String>) -> Self {
        Self {
            collection,
            holder: holder.into(),
            ttl: LEASE_TTL_SECS,
        }
    }

    /// Lets go of the lease now rather than at its expiry.
    pub fn release(collection: AssetType, holder: impl Into<String>) -> Self {
        Self {
            collection,
            holder: holder.into(),
            ttl: 0,
        }
    }

    /// The TTL the holder grants: the ask, at most [`MAX_LEASE_SECS`].
    pub fn granted_ttl(&self) -> u64 {
        self.ttl.min(MAX_LEASE_SECS)
    }

    /// Why the holder refuses it without looking further, if it does.
    pub fn problem(&self) -> Option<String> {
        let holder = self.holder.trim();
        if holder.is_empty() {
            return Some("a lease needs a holder".to_string());
        }
        if holder.len() > MAX_HOLDER_LEN {
            return Some(format!("a holder name is at most {MAX_HOLDER_LEN} bytes"));
        }
        None
    }
}

/// What the holder did with an [`Interest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterestReply {
    pub collection: AssetType,
    /// When the lease ends, unix seconds; `None` once released.
    pub expires_at: Option<u64>,
    /// The stream slug the holder follows it by.
    pub slug: Option<String>,
    /// Whether the holder's follower is joined to it now. A lease just taken may not be yet: the
    /// follower joins it on its next turn, which the lease brings forward.
    pub following: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn collection() -> AssetType {
        AssetType::from_str("eip155:4663/erc721:0x88a85ef2c2fc428c2d22446572edf8622d6e4a96")
            .unwrap()
    }

    #[test]
    fn a_long_ask_is_cut_and_a_release_is_zero() {
        let mut ask = Interest::renew(collection(), "collection-ownership");
        assert_eq!(ask.granted_ttl(), LEASE_TTL_SECS);
        ask.ttl = 86_400;
        assert_eq!(ask.granted_ttl(), MAX_LEASE_SECS);
        assert_eq!(
            Interest::release(collection(), "collection-ownership").granted_ttl(),
            0
        );
    }

    #[test]
    fn a_lease_needs_a_reasonable_holder() {
        assert!(
            Interest::renew(collection(), "collection-ownership")
                .problem()
                .is_none()
        );
        assert!(Interest::renew(collection(), "  ").problem().is_some());
        assert!(
            Interest::renew(collection(), "x".repeat(MAX_HOLDER_LEN + 1))
                .problem()
                .is_some()
        );
    }

    #[test]
    fn the_wire_is_plain_json() {
        let ask = Interest::renew(collection(), "co");
        let text = serde_json::to_string(&ask).unwrap();
        assert_eq!(
            text,
            r#"{"collection":"eip155:4663/erc721:0x88a85ef2c2fc428c2d22446572edf8622d6e4a96","holder":"co","ttl":120}"#
        );
        assert_eq!(serde_json::from_str::<Interest>(&text).unwrap(), ask);
    }
}
