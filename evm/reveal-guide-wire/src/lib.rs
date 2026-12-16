//! What a reveal's CLI and its guide say to each other.
//!
//! A `reveal/v1` reveal ([`reveal_core`]) is run from a CLI, where the art is, and watched from
//! a guide: a worker that checks everything it is told against the files and the chain, and
//! turns the owner's signatures into work items on a page. The CLI drives; the guide is told.
//! This crate is the telling, so neither side keeps its own copy of it:
//!
//! - **[`DropConfig`]**: the drop, as the CLI configures the guide with it;
//! - **[`CliPrepared`]**: the CLI's prepared commit, which opens the owner's window to sign;
//! - **[`Report`]**: a sent commit's transaction, for the guide to judge from the chain;
//! - **[`Viewer`]**: who a wallet is to a reveal, worked out by [`DropConfig::viewer`];
//! - **[`Reveal`]** and [`route`]: where the guide answers, and to which header;
//! - **the timings** both hold to: [`MIN_LEAD_SECS`], [`SIGN_WINDOW_SECS`], [`RATE_SPAN`].
//!
//! The reveal's files travel under the names [`reveal_core::RecordFile::name`] gives them.

use evm_core::Address;
use reveal_core::record::{Collection, RecordFile};
use serde::{Deserialize, Serialize};

/// The least lead between preparing a commit and its target block, and the default: time for
/// the owner to sign ([`SIGN_WINDOW_SECS`]) and the least delay the specification asks between
/// the commit and the draw ([`reveal_core::MIN_DELAY_SECS`]), with room to spare.
pub const MIN_LEAD_SECS: u64 = 2 * 3_600;

/// How long the owner has to send a prepared commit. Sent later, the target could fall under
/// [`reveal_core::MIN_DELAY_SECS`] after it: it is prepared again.
pub const SIGN_WINDOW_SECS: u64 = 45 * 60;

/// Blocks back over which the chain's block rate is measured.
pub const RATE_SPAN: u64 = 200_000;

/// The header the operator's token travels in, on every [`Reveal::internal`] route.
pub const TOKEN_HEADER: &str = "X-Debug-Token";

/// A drop, as its builder configures the guide: `PUT` to [`route::CONFIG`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DropConfig {
    pub collection: Collection,
    /// How far ahead of preparation the target block is aimed, seconds.
    pub lead_secs: u64,
    /// The announced reveal, unix seconds: the traits are computable from the target block on,
    /// and the guide says how far ahead of this that is.
    #[serde(default)]
    pub reveal_at: Option<u64>,
    /// The metadata base the reveal's `setBaseURI` will set (`ipfs://…/`), once uploaded.
    #[serde(default)]
    pub base_uri: Option<String>,
    /// The team: wallets that sign in to the guide as builders. The founder is never
    /// configured: it is whoever the contract's `owner()` is.
    #[serde(default)]
    pub builders: Vec<Address>,
}

/// Who a wallet is to a reveal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Viewer {
    /// The contract's owner: the one whose signatures the reveal needs.
    Founder,
    /// A wallet on the team's list.
    Builder,
}

impl DropConfig {
    /// Who `address` is to this reveal, or `None` for a stranger. `chain_owner` is the
    /// contract's `owner()` as read from the chain; the configured owner stands in only until
    /// the chain has been read. A wallet on the team list is a builder; an owner who is also
    /// listed is the founder.
    pub fn viewer(&self, chain_owner: Option<&Address>, address: &Address) -> Option<Viewer> {
        let owner = chain_owner.unwrap_or(&self.collection.owner);
        match (owner == address, self.builders.contains(address)) {
            (true, _) => Some(Viewer::Founder),
            (false, true) => Some(Viewer::Builder),
            (false, false) => None,
        }
    }

    /// Refuses a configuration no reveal can run from.
    pub fn check(&self) -> Result<(), String> {
        if self.collection.supply == 0 {
            return Err("the supply is 0".into());
        }
        if self.lead_secs < MIN_LEAD_SECS {
            return Err(format!(
                "the lead is {} min; the least is {} min",
                self.lead_secs / 60,
                MIN_LEAD_SECS / 60
            ));
        }
        Ok(())
    }
}

/// The CLI's prepared commit — `[prepared]` in its `reveal.state.toml` — and the body of a
/// `POST` to [`route::PREPARED`]. The guide re-derives the line from the uploaded files and
/// refuses one that differs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CliPrepared {
    /// Unix seconds.
    pub at: u64,
    /// The commit line, as the owner's transaction will carry it.
    pub line: String,
    /// The latest block when it was prepared, and the chain's measured rate.
    pub at_block: u64,
    pub blocks_per_hour: u64,
    /// Send it no later than this block.
    pub sign_by: u64,
}

/// A sent commit's transaction: `POST` to [`route::COMMIT`]. The guide judges it from the
/// chain; it is never taken on trust.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub tx: String,
}

/// The last segment of each route under a [`Reveal`].
pub mod route {
    /// `PUT` (internal): a [`DropConfig`](super::DropConfig).
    pub const CONFIG: &str = "config";
    /// `PUT`/`GET` (internal) `files/{name}`: a reveal file's bytes, under its published name.
    pub const FILES: &str = "files";
    /// `POST` (internal): a [`CliPrepared`](super::CliPrepared).
    pub const PREPARED: &str = "prepared";
    /// `POST`: a [`Report`](super::Report). Internal for the CLI; on the page's API for a
    /// signed-in wallet.
    pub const COMMIT: &str = "commit";
    /// `POST` (internal): drop a prepared commit that was never sent.
    pub const FORGET_PREPARED: &str = "forget-prepared";
    /// `GET` (internal): the guide and everything it keeps.
    pub const STATUS: &str = "status";
}

/// One reveal on a guide: a chain and a contract. The guide answers only the canonical,
/// lower-case address, which [`Address`] is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reveal {
    pub chain: u64,
    pub contract: Address,
}

impl Reveal {
    /// The reveal a collection is.
    pub fn of(collection: &Collection) -> Self {
        Self {
            chain: collection.chain,
            contract: collection.contract.clone(),
        }
    }

    /// `r/{chain}/{contract}`: the reveal's place under every prefix.
    fn place(&self) -> String {
        format!("r/{}/{}", self.chain, self.contract)
    }

    /// The operator's routes, behind [`TOKEN_HEADER`]: `/internal/r/{chain}/{contract}`.
    pub fn internal(&self) -> String {
        format!("/internal/{}", self.place())
    }

    /// The page's routes, behind a wallet's session: `/api/r/{chain}/{contract}`.
    pub fn api(&self) -> String {
        format!("/api/{}", self.place())
    }

    /// The page itself: `/r/{chain}/{contract}`.
    pub fn page(&self) -> String {
        format!("/{}", self.place())
    }

    /// An internal route: `{internal}/{tail}`, `tail` from [`route`].
    pub fn internal_route(&self, tail: &str) -> String {
        format!("{}/{tail}", self.internal())
    }

    /// Where `file` is uploaded and read back.
    pub fn file(&self, file: RecordFile) -> String {
        format!("{}/{}/{}", self.internal(), route::FILES, file.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: &str = "0x7b9a5c8113f85d2d4070706c31c421b485aa97ea";
    const CONTRACT: &str = "0x09d540a877a1bd07e4808e54e9de33e634cd5119";

    fn address(raw: &str) -> Address {
        Address::parse(raw).expect("an address")
    }

    fn config() -> DropConfig {
        DropConfig {
            collection: Collection {
                name: "Example".into(),
                chain: 4663,
                contract: address(CONTRACT),
                owner: address(OWNER),
                supply: 6_000,
                first: 1,
            },
            lead_secs: MIN_LEAD_SECS,
            reveal_at: None,
            base_uri: None,
            builders: vec![address("0x00000000000000000000000000000000000000b1")],
        }
    }

    #[test]
    fn the_chains_owner_is_the_founder_and_the_team_list_the_builders() {
        let c = config();
        let team = address("0x00000000000000000000000000000000000000b1");
        let stranger = address("0x00000000000000000000000000000000000000c1");
        // Before the chain is read, the configured owner stands in.
        assert_eq!(c.viewer(None, &address(OWNER)), Some(Viewer::Founder));
        assert_eq!(c.viewer(None, &team), Some(Viewer::Builder));
        assert_eq!(c.viewer(None, &stranger), None);
        // Once it is, the chain's owner is the founder and the configured one is nobody.
        let moved = address("0x00000000000000000000000000000000000000d1");
        assert_eq!(c.viewer(Some(&moved), &moved), Some(Viewer::Founder));
        assert_eq!(c.viewer(Some(&moved), &address(OWNER)), None);
        // An owner who is also on the list is the founder.
        assert_eq!(c.viewer(Some(&team), &team), Some(Viewer::Founder));
    }

    /// A team list written by hand carries checksummed, mixed-case addresses; a wallet reports
    /// its own in lower case. They are the same wallet.
    #[test]
    fn a_checksummed_builder_is_the_wallet_that_signs_in_lower_case() {
        let json = r#"{
            "collection": {"name": "Example", "chain": 4663,
                "contract": "0x09D540a877a1bd07e4808e54e9de33e634cd5119",
                "owner": "0x7B9A5C8113F85d2d4070706c31c421b485aa97ea",
                "supply": 6000, "first": 1},
            "lead_secs": 21600,
            "builders": ["0xB72C80E37C80FA19B9731e4f3b93393B54595F1e"]
        }"#;
        let c: DropConfig = serde_json::from_str(json).unwrap();
        let wallet = address("0xb72c80e37c80fa19b9731e4f3b93393b54595f1e");
        assert_eq!(c.viewer(None, &wallet), Some(Viewer::Builder));
        assert_eq!(c.reveal_at, None);
        assert_eq!(c.base_uri, None);
    }

    #[test]
    fn a_config_is_refused_without_a_supply_or_with_too_short_a_lead() {
        assert_eq!(config().check(), Ok(()));
        let mut none = config();
        none.collection.supply = 0;
        assert!(none.check().is_err());
        let mut short = config();
        short.lead_secs = MIN_LEAD_SECS - 1;
        assert!(short.check().is_err());
    }

    #[test]
    fn a_reveal_is_addressed_by_its_lower_case_contract() {
        let reveal = Reveal {
            chain: 4663,
            contract: address("0x09D540a877a1bd07e4808e54e9de33e634cd5119"),
        };
        assert_eq!(reveal.page(), format!("/r/4663/{CONTRACT}"));
        assert_eq!(reveal.api(), format!("/api/r/4663/{CONTRACT}"));
        assert_eq!(
            reveal.internal_route(route::PREPARED),
            format!("/internal/r/4663/{CONTRACT}/prepared")
        );
        assert_eq!(
            reveal.file(RecordFile::Images),
            format!("/internal/r/4663/{CONTRACT}/files/images.tsv")
        );
    }

    /// The prepared commit is also a table in the CLI's state file: a field one side does not
    /// know is a refusal, not a silent drop.
    #[test]
    fn a_prepared_commit_refuses_a_field_it_does_not_know() {
        let known = r#"{"at":1,"line":"reveal/v1 …","at_block":2,"blocks_per_hour":3,"sign_by":4}"#;
        assert!(serde_json::from_str::<CliPrepared>(known).is_ok());
        let extra = r#"{"at":1,"line":"x","at_block":2,"blocks_per_hour":3,"sign_by":4,"by":"cli"}"#;
        assert!(serde_json::from_str::<CliPrepared>(extra).is_err());
    }
}
