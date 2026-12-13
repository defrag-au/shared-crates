//! Chain identity — *which* chain, and *which network* on it.
//!
//! The wire form is CAIP-2: `cardano:mainnet`, `eip155:4663`. That is not a new
//! decision — `wallet-core`'s `Network::as_chain_str` already called these "the
//! CAIP-style `chain:network` wire form workers speak", and
//! `cnft.dev-workers/docs/MULTICHAIN_NETWORK_SUPPORT.md` settled the same format
//! in 2026-05. This crate gives that vocabulary one home and one parser.
//!
//! It also carries CAIP-19, which answers the next question down — *which asset*
//! on such a chain ([`AssetType`], [`TokenRef`]). Same reasoning and the same family
//! of standard: one opaque string on the wire, a structure in code.
//!
//! ## Why a nested enum rather than `{ chain, network }`
//!
//! A `Chain` + `Network` pair describes Cardano well and EVM badly, because the
//! second component means different things on each: `cardano:preprod` names one
//! of a closed set of Cardano networks, while `eip155:4663` is a chain id —
//! open, numeric, and with no notion of "mainnet" at all. Sub-variants let each
//! family keep its own shape, and [`ChainRef::family`] then answers the question
//! that genuinely is shared: which *mechanics* apply (address format, signature
//! scheme, monogram).
//!
//! ## Never guess
//!
//! An unknown namespace is an error; an unknown EIP-155 id is a value
//! ([`EvmChain::Id`]). Nothing is ever defaulted to mainnet. `wallet-core`
//! established that rule for Cardano networks and it holds here — a chain we
//! cannot name is a chain we must not claim.
//!
//! ## Relationship to `shared_types::ChainNetwork`
//!
//! Deliberately not a replacement yet. `ChainNetwork` is persisted in D1 and
//! **cannot represent an EIP-155 id**, so this crate is what the UI and the EVM
//! work use now, and the worker-side unification is a separate change with the
//! migration in hand. Until that lands, a lossless conversion belongs at the
//! boundary on the worker side — it cannot live here, because this crate is
//! upstream of it.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

mod asset;

pub use asset::{AssetNamespace, AssetRefError, AssetType, TokenRef};

// ============================================================================
// Family
// ============================================================================

/// The axis that decides *mechanics*, as distinct from identity.
///
/// Two chains can be far apart (chain 4663 and chain 1) and still answer the
/// same way to "how is an address validated, how does a signature look" — both
/// are EVM. Two networks on the *same* chain can answer differently.
///
/// `Ord` because the natural order is the order a reader should meet them in —
/// a wallet cluster keyed by family must not reshuffle between frames, and
/// [`Self::ALL`] is the statement of that order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChainFamily {
    Cardano,
    Evm,
    Solana,
    Tezos,
    Xrpl,
    Midnight,
}

impl ChainFamily {
    pub const ALL: [Self; 6] = [
        Self::Cardano,
        Self::Evm,
        Self::Solana,
        Self::Tezos,
        Self::Xrpl,
        Self::Midnight,
    ];

    /// The CAIP-2 namespace this family's chains are written under.
    pub const fn namespace(self) -> &'static str {
        match self {
            Self::Cardano => "cardano",
            Self::Evm => "eip155",
            Self::Solana => "solana",
            Self::Tezos => "tezos",
            Self::Xrpl => "xrpl",
            Self::Midnight => "midnight",
        }
    }

    /// The family a CAIP-2 namespace names — `eip155` is EVM. Case-insensitive,
    /// like [`ChainRef`]'s namespace match.
    pub fn from_namespace(namespace: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|family| family.namespace().eq_ignore_ascii_case(namespace))
    }

    /// What a reader calls this family — a picker row, a sentence.
    ///
    /// Distinct from [`ChainRef::monogram`], which is a *mark* ("ADA", "EVM")
    /// and belongs in a chip; this is the word beside it. It lives here for the
    /// same reason the monogram does: a call site that invents its own name is a
    /// call site that can disagree with the identity beside it.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Cardano => "Cardano",
            Self::Evm => "EVM",
            Self::Solana => "Solana",
            Self::Tezos => "Tezos",
            Self::Xrpl => "XRPL",
            Self::Midnight => "Midnight",
        }
    }
}

// ============================================================================
// Cardano
// ============================================================================

/// The Cardano networks this workspace speaks to.
///
/// Moved here from `wallet-core`, where it lived as `Network`. It was never
/// wasm-specific — a pure enum inside a wasm-bindgen crate is why
/// `egui-widgets` could not name a chain without turning on its `cardano`
/// feature. `wallet-core` re-exports it under the old name.
///
/// ⚠️ **Serialised lower-case** — `"mainnet"`, `"preprod"`, `"preview"` — which is
/// the CAIP-2 component form [`ChainRef`] writes, so there is one spelling of a
/// network rather than two. This changed on 2026-09-27: the type used to serialise
/// its variant names (`"Mainnet"`, …), because that is what `wallet_core::Network`
/// had always written and `stake_session` persists a session as JSON in localStorage.
/// The **reader** is what makes the change safe — it accepts both casings and the
/// legacy `testnet` spelling — so a session saved before the change still loads. Only
/// a downgrade (new lowercase value, old code) would fail, and that is the direction
/// a reader cannot fix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CardanoNetwork {
    Mainnet,
    Preprod,
    Preview,
}

impl Serialize for CardanoNetwork {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.network_name())
    }
}

/// Reads either case, and `testnet` as preprod.
///
/// Delegates to [`CardanoNetwork::from_chain_str`] rather than matching again: one
/// parser is what stops two from disagreeing, and it takes the same tolerance the
/// chain-qualified form takes — so a stored value's spelling does not depend on which
/// door it came in by.
impl<'de> Deserialize<'de> for CardanoNetwork {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct NetworkVisitor;

        impl serde::de::Visitor<'_> for NetworkVisitor {
            type Value = CardanoNetwork;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a Cardano network: mainnet, preprod or preview")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<CardanoNetwork, E> {
                CardanoNetwork::from_chain_str(value).ok_or_else(|| {
                    serde::de::Error::custom(format!("not a cardano network: {value:?}"))
                })
            }
        }

        deserializer.deserialize_str(NetworkVisitor)
    }
}

impl fmt::Display for CardanoNetwork {
    /// The bare network name — `mainnet`, `preprod`, `preview`. The same string
    /// [`Self::network_name`] returns and the serde form writes.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.network_name())
    }
}

impl CardanoNetwork {
    /// The CIP-19 network id — 1 for mainnet, 0 for testnets.
    ///
    /// Note that preprod and preview share `0`, so this is a protocol field and
    /// not an identity: it cannot tell the two testnets apart.
    pub const fn network_id(self) -> u8 {
        match self {
            Self::Mainnet => 1,
            Self::Preprod | Self::Preview => 0,
        }
    }

    /// The bare network name — `mainnet`, `preprod`, `preview`.
    ///
    /// The serde form, and the half of [`CardanoNetwork::as_chain_str`] that follows
    /// the chain — kept here so the two cannot drift.
    pub const fn network_name(self) -> &'static str {
        match self {
            Self::Mainnet => "mainnet",
            Self::Preprod => "preprod",
            Self::Preview => "preview",
        }
    }

    /// The CAIP-style `chain:network` wire form workers speak.
    ///
    /// This enum existed without it, so five places parsed the string by hand
    /// instead — `expected.contains("mainnet")` in `stake_session`, a
    /// `strip_prefix("cardano:")` in `collection_list`, a full-string match in
    /// `image-core`, and two more. Each was right about a different subset.
    pub const fn as_chain_str(self) -> &'static str {
        match self {
            Self::Mainnet => "cardano:mainnet",
            Self::Preprod => "cardano:preprod",
            Self::Preview => "cardano:preview",
        }
    }

    /// Parse the `chain:network` wire form.
    ///
    /// Tolerant of a bare network name (`"preprod"`) because some callers store
    /// it stripped, and of case because nothing guarantees it. Also tolerant of
    /// `"testnet"`, a legacy spelling for preprod — see the arm below for why that
    /// one is not a guess. `None` for anything else: **deliberately not a mainnet
    /// default**, since guessing mainnet for an unknown string is how a preprod wallet
    /// gets told it is on the wrong network, or worse, how a mainnet check silently
    /// passes.
    ///
    /// Cardano-only. For a whole chain, including EVM, use [`ChainRef`], which
    /// additionally requires the namespace.
    pub fn from_chain_str(s: &str) -> Option<Self> {
        // Lowercase BEFORE stripping: the other order fails on `Cardano:PREPROD`
        // because the prefix no longer matches, and the whole string then fails
        // the arm too. Caught by `case_does_not_matter`.
        let lower = s.to_ascii_lowercase();
        let bare = lower.strip_prefix("cardano:").unwrap_or(&lower);
        match bare {
            "mainnet" => Some(Self::Mainnet),
            "preprod" => Some(Self::Preprod),
            "preview" => Some(Self::Preview),
            // Legacy, and the only tolerated spelling that is not a real Cardano
            // environment. Cardano has mainnet, preprod and preview — a network id of
            // 0 covers both testnets and cannot tell them apart — but this workspace's
            // older `ChainNetwork` accepted `cardano:testnet`, so a persisted value may
            // still say it. It reads as **preprod**, which is the network the sites
            // that wrote it meant. Normalising rather than echoing: a value that comes
            // in as `cardano:testnet` leaves as `cardano:preprod`, so the alias cannot
            // spread by round trip.
            "testnet" => Some(Self::Preprod),
            _ => None,
        }
    }
}

// ============================================================================
// EVM
// ============================================================================

/// An EIP-155 chain.
///
/// Deliberately short. Each named chain is here because its id was **verified
/// against the live chain** — `eth_chainId` on a public RPC — and its name read
/// from the community registry (`ethereum-lists/chains`):
///
/// | variant | id | `eth_chainId` | endpoint asked |
/// |---|---|---|---|
/// | [`Self::Ethereum`] | 1 | `0x1`, 2026-10-29 | `ethereum-rpc.publicnode.com` |
/// | [`Self::Robinhood`] | 4663 | `0x1237` | `rpc.mainnet.chain.robinhood.com` |
///
/// Every other chain is reachable as [`Self::Id`] and parses back unchanged, so
/// naming one later is purely additive — whereas naming one now, from memory,
/// would be writing down a constant nobody has checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EvmChain {
    /// Ethereum Mainnet — `eip155:1`.
    Ethereum,
    /// Robinhood Chain — `eip155:4663`.
    Robinhood,
    /// Any EIP-155 id with no name here. Not an error case: meeting a chain we
    /// have not named yet is normal, and must survive a round trip unaltered.
    Id(u64),
}

impl EvmChain {
    pub const fn chain_id(self) -> u64 {
        match self {
            Self::Ethereum => 1,
            Self::Robinhood => 4663,
            Self::Id(id) => id,
        }
    }

    /// The inverse of [`Self::chain_id`], so parsing a known id yields the named
    /// variant rather than `Id`. Without this, `Id(4663)` and `Robinhood` would
    /// be the same chain with two spellings, and comparing them would fail.
    pub const fn from_chain_id(id: u64) -> Self {
        match id {
            1 => Self::Ethereum,
            4663 => Self::Robinhood,
            other => Self::Id(other),
        }
    }

    /// The chain's name, where it has one — the registry's own.
    pub const fn name(self) -> Option<&'static str> {
        match self {
            Self::Ethereum => Some("Ethereum Mainnet"),
            Self::Robinhood => Some("Robinhood Chain"),
            Self::Id(_) => None,
        }
    }

    /// What a wallet needs to add the chain and a page needs to reach it — its
    /// currency, public RPC endpoints and explorer — where they have been
    /// sourced. `None` is "not written down yet", never a guess: Ethereum has
    /// an id and a name here, but nobody has needed its endpoints.
    pub const fn params(self) -> Option<&'static EvmChainParams> {
        match self {
            Self::Robinhood => Some(&ROBINHOOD),
            Self::Ethereum | Self::Id(_) => None,
        }
    }
}

/// A chain's native currency, as EIP-3085 describes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeCurrency {
    pub name: &'static str,
    pub symbol: &'static str,
    pub decimals: u8,
}

/// The parameters of a named EVM chain: what `wallet_addEthereumChain` is
/// offered, what a page reads the chain through, and where a transaction is
/// shown.
///
/// One copy, so a wallet flow, a signing page and a release tool cannot
/// disagree about which endpoint a chain answers on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvmChainParams {
    pub chain: EvmChain,
    pub currency: NativeCurrency,
    /// Public JSON-RPC endpoints, preferred first.
    pub rpc_urls: &'static [&'static str],
    /// The block explorer's root, no trailing slash.
    pub explorer: &'static str,
}

impl EvmChainParams {
    /// The registry's name for the chain.
    pub const fn name(&self) -> &'static str {
        match self.chain.name() {
            Some(name) => name,
            None => "",
        }
    }

    /// The preferred public endpoint.
    pub const fn rpc_url(&self) -> &'static str {
        self.rpc_urls[0]
    }

    /// A transaction on the explorer.
    pub fn tx_url(&self, hash: &str) -> String {
        format!("{}/tx/{hash}", self.explorer)
    }

    /// An account or a contract on the explorer.
    pub fn address_url(&self, address: &str) -> String {
        format!("{}/address/{address}", self.explorer)
    }
}

/// Robinhood Chain. Every value sourced, not remembered: the name, the native
/// currency and the explorer from the community registry
/// (`ethereum-lists/chains`, `eip155-4663.json`), read 2026-10-29; both RPC
/// endpoints answered `eth_chainId` with `0x1237` that day, and the explorer
/// answered too. Should one stop answering, the registry is where its
/// replacement is found and `eth_chainId` is the check.
const ROBINHOOD: EvmChainParams = EvmChainParams {
    chain: EvmChain::Robinhood,
    currency: NativeCurrency {
        name: "Ether",
        symbol: "ETH",
        decimals: 18,
    },
    rpc_urls: &[
        "https://rpc.mainnet.chain.robinhood.com",
        "https://robinhood-rpc.publicnode.com",
    ],
    explorer: "https://robinhoodchain.blockscout.com",
};

/// The Midnight networks this workspace names.
///
/// The vocabulary is the Midnight wallet SDK's own, verified 2026-11-01 against
/// `packages/abstractions/src/NetworkId.ts` (`mainnet`, `testnet`, `devnet`, `qanet`,
/// `undeployed`, `preview`, `preprod`, `stagenet`). `testnet` is one of them — the
/// earlier note here called it an unverified guess, which was wrong about the facts
/// even though it was right to distrust the source.
///
/// **This enum is deliberately a subset, and refuses the rest.** The SDK types a
/// network id as `WellKnownNetworkId | string`, so a wallet may connect to anything;
/// `ChainRef` is `Copy` and closed for every family, so a network we do not name has
/// nowhere to go. Refusing is the safe direction: an unrecognised reference is an
/// `UnknownReference` error, never a default, because defaulting to `midnight:mainnet`
/// is how a preview wallet's link is filed against the wrong network. Naming another
/// one later is purely additive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MidnightNetwork {
    /// `midnight:mainnet` — the only network this workspace writes links for.
    Mainnet,
    /// `midnight:preview` — the public test network the address-format docs use.
    Preview,
    /// `midnight:testnet`.
    Testnet,
}

impl MidnightNetwork {
    /// The bare network name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mainnet => "mainnet",
            Self::Preview => "preview",
            Self::Testnet => "testnet",
        }
    }

    /// The `chain:network` form.
    pub const fn as_chain_str(self) -> &'static str {
        match self {
            Self::Mainnet => "midnight:mainnet",
            Self::Preview => "midnight:preview",
            Self::Testnet => "midnight:testnet",
        }
    }

    /// Parses a bare or `midnight:`-prefixed network name, case-insensitively.
    pub fn from_chain_str(s: &str) -> Option<Self> {
        let lower = s.to_ascii_lowercase();
        let bare = lower.strip_prefix("midnight:").unwrap_or(&lower);
        match bare {
            "mainnet" => Some(Self::Mainnet),
            "preview" => Some(Self::Preview),
            "testnet" => Some(Self::Testnet),
            _ => None,
        }
    }
}

impl fmt::Display for MidnightNetwork {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The Solana clusters this workspace names.
///
/// CAIP-2 identifies a Solana chain by the **first 32 characters of its genesis
/// hash**, not by a friendly network name. The three references below are the
/// ones the CAIP namespace registry publishes; a cluster that is not one of them
/// is refused rather than given an invented reference.
///
/// The bare names (`mainnet`, `devnet`, `testnet`) are accepted on read because
/// they are what an operator types, and normalised out on write so the CAIP-2
/// form stays the only spelling that round-trips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SolanaNetwork {
    Mainnet,
    Devnet,
    Testnet,
}

impl SolanaNetwork {
    /// The bare cluster name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mainnet => "mainnet",
            Self::Devnet => "devnet",
            Self::Testnet => "testnet",
        }
    }

    /// The CAIP-2 reference — the first 32 characters of the genesis hash.
    pub const fn reference(self) -> &'static str {
        match self {
            Self::Mainnet => "5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp",
            Self::Devnet => "EtWTRABZaYq6iMfeYKouRu166VU2xqa1",
            Self::Testnet => "4uhcVJyU9pJkvQyS88uRDiswHXSCkY3z",
        }
    }

    /// The `chain:reference` form.
    pub const fn as_chain_str(self) -> &'static str {
        match self {
            Self::Mainnet => "solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp",
            Self::Devnet => "solana:EtWTRABZaYq6iMfeYKouRu166VU2xqa1",
            Self::Testnet => "solana:4uhcVJyU9pJkvQyS88uRDiswHXSCkY3z",
        }
    }

    /// Parses a bare name or a `solana:`-prefixed reference.
    ///
    /// The namespace is matched case-insensitively; the reference is not,
    /// because a Solana genesis hash is Base58 and case is part of the value.
    pub fn from_chain_str(s: &str) -> Option<Self> {
        let bare = s
            .split_once(':')
            .filter(|(namespace, _)| namespace.eq_ignore_ascii_case("solana"))
            .map(|(_, reference)| reference)
            .unwrap_or(s);

        match bare {
            "5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp" => Some(Self::Mainnet),
            "EtWTRABZaYq6iMfeYKouRu166VU2xqa1" => Some(Self::Devnet),
            "4uhcVJyU9pJkvQyS88uRDiswHXSCkY3z" => Some(Self::Testnet),
            _ if bare.eq_ignore_ascii_case("mainnet") => Some(Self::Mainnet),
            _ if bare.eq_ignore_ascii_case("devnet") => Some(Self::Devnet),
            _ if bare.eq_ignore_ascii_case("testnet") => Some(Self::Testnet),
            _ => None,
        }
    }
}

impl fmt::Display for SolanaNetwork {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

// ============================================================================
// Tezos
// ============================================================================

/// The Tezos networks this workspace names.
///
/// CAIP-2 identifies a Tezos chain by a `Net…` chain id derived from its genesis
/// block hash, not by the friendly network name. The two references below are the
/// ones the CAIP namespace registry publishes; anything else is refused rather
/// than given an invented reference.
///
/// The aliases (`mainnet`, `ghostnet`) are accepted on read because they are what
/// an operator types, and normalised out on write so the `Net…` form is the only
/// spelling that round-trips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TezosNetwork {
    Mainnet,
    Ghostnet,
}

impl TezosNetwork {
    /// The bare network name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mainnet => "mainnet",
            Self::Ghostnet => "ghostnet",
        }
    }

    /// The CAIP-2 reference — the chain id, not the genesis hash itself.
    pub const fn reference(self) -> &'static str {
        match self {
            Self::Mainnet => "NetXdQprcVkpaWU",
            Self::Ghostnet => "NetXnHfVqm9iesp",
        }
    }

    /// The `tezos:reference` form.
    pub const fn as_chain_str(self) -> &'static str {
        match self {
            Self::Mainnet => "tezos:NetXdQprcVkpaWU",
            Self::Ghostnet => "tezos:NetXnHfVqm9iesp",
        }
    }

    /// Parses a bare alias or a `tezos:`-prefixed reference.
    ///
    /// The namespace is matched case-insensitively; the reference is not, because
    /// a Tezos chain id is Base58 and case is part of the value.
    pub fn from_chain_str(s: &str) -> Option<Self> {
        let bare = s
            .split_once(':')
            .filter(|(namespace, _)| namespace.eq_ignore_ascii_case("tezos"))
            .map(|(_, reference)| reference)
            .unwrap_or(s);

        match bare {
            "NetXdQprcVkpaWU" => Some(Self::Mainnet),
            "NetXnHfVqm9iesp" => Some(Self::Ghostnet),
            _ if bare.eq_ignore_ascii_case("mainnet") => Some(Self::Mainnet),
            _ if bare.eq_ignore_ascii_case("ghostnet") => Some(Self::Ghostnet),
            _ => None,
        }
    }
}

impl fmt::Display for TezosNetwork {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

// ============================================================================
// XRPL
// ============================================================================

/// The XRPL networks this workspace names.
///
/// CAIP-2 identifies an XRPL chain by its numeric **network id**, not by a
/// friendly name: `xrpl:0` is Livenet, `xrpl:1` Testnet and `xrpl:2` Devnet —
/// the ids the CAIP namespace registry publishes. The aliases are accepted on
/// read because they are what an operator types, and normalised out on write so
/// the numeric form is the only spelling that round-trips. `livenet` is the
/// ledger's own name for mainnet, so both read as [`Self::Mainnet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum XrplNetwork {
    Mainnet,
    Testnet,
    Devnet,
}

impl XrplNetwork {
    /// The bare network name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mainnet => "mainnet",
            Self::Testnet => "testnet",
            Self::Devnet => "devnet",
        }
    }

    /// The CAIP-2 reference — the ledger's numeric network id.
    pub const fn reference(self) -> &'static str {
        match self {
            Self::Mainnet => "0",
            Self::Testnet => "1",
            Self::Devnet => "2",
        }
    }

    /// The `xrpl:reference` form.
    pub const fn as_chain_str(self) -> &'static str {
        match self {
            Self::Mainnet => "xrpl:0",
            Self::Testnet => "xrpl:1",
            Self::Devnet => "xrpl:2",
        }
    }

    /// Parses a bare alias, a numeric id, or an `xrpl:`-prefixed reference.
    ///
    /// The namespace is matched case-insensitively; the reference is numeric, so
    /// there is no case to preserve.
    pub fn from_chain_str(s: &str) -> Option<Self> {
        let bare = s
            .split_once(':')
            .filter(|(namespace, _)| namespace.eq_ignore_ascii_case("xrpl"))
            .map(|(_, reference)| reference)
            .unwrap_or(s);

        match bare {
            "0" => Some(Self::Mainnet),
            "1" => Some(Self::Testnet),
            "2" => Some(Self::Devnet),
            _ if bare.eq_ignore_ascii_case("mainnet") || bare.eq_ignore_ascii_case("livenet") => {
                Some(Self::Mainnet)
            }
            _ if bare.eq_ignore_ascii_case("testnet") => Some(Self::Testnet),
            _ if bare.eq_ignore_ascii_case("devnet") => Some(Self::Devnet),
            _ => None,
        }
    }
}

impl fmt::Display for XrplNetwork {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Whether `value` is an XLS-20 NFTokenID: 64 hexadecimal characters.
///
/// The CAIP-19 XRPL profile writes the id upper-case. Reading is case-insensitive
/// because explorers and wallet exports disagree; identity normalises it, so two
/// spellings of one token cannot become two keys.
pub fn is_xrpl_nftoken_id(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

// ============================================================================
// ChainRef
// ============================================================================

/// A chain, as identity.
///
/// Serialises as the CAIP-2 string — `"cardano:mainnet"`, `"eip155:4663"` —
/// rather than as a nested enum, whose derived form would be
/// `{"Evm":{"Robinhood":null}}`. These values are persisted (D1 columns, DO
/// storage, queue payloads), so the wire shape has to be one a database can hold
/// as one column and a human can read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum ChainRef {
    Cardano(CardanoNetwork),
    Evm(EvmChain),
    Solana(SolanaNetwork),
    Tezos(TezosNetwork),
    Xrpl(XrplNetwork),
    Midnight(MidnightNetwork),
}

impl ChainRef {
    /// Which mechanics apply. See [`ChainFamily`].
    pub const fn family(self) -> ChainFamily {
        match self {
            Self::Cardano(_) => ChainFamily::Cardano,
            Self::Evm(_) => ChainFamily::Evm,
            Self::Solana(_) => ChainFamily::Solana,
            Self::Tezos(_) => ChainFamily::Tezos,
            Self::Xrpl(_) => ChainFamily::Xrpl,
            Self::Midnight(_) => ChainFamily::Midnight,
        }
    }

    /// The CAIP-2 namespace half — `cardano`, `eip155`.
    pub const fn namespace(self) -> &'static str {
        self.family().namespace()
    }

    /// The CAIP-2 reference half — a network name, or a chain id in decimal.
    ///
    /// Taken from [`CardanoNetwork::as_chain_str`] rather than written out a
    /// second time, so the two cannot drift.
    pub fn reference(self) -> String {
        match self {
            Self::Cardano(n) => n.as_chain_str().trim_start_matches("cardano:").to_string(),
            Self::Evm(c) => c.chain_id().to_string(),
            Self::Solana(n) => n.reference().to_string(),
            Self::Tezos(n) => n.reference().to_string(),
            Self::Xrpl(n) => n.reference().to_string(),
            Self::Midnight(n) => n.as_str().to_string(),
        }
    }

    /// The CAIP-2 form — the only spelling to persist.
    pub fn as_caip2(self) -> String {
        format!("{}:{}", self.namespace(), self.reference())
    }

    /// The same string as [`ChainRef::as_caip2`], under the name the estate calls it.
    ///
    /// Nearly every call site in `cnft.dev-workers` asked its old `ChainNetwork` for
    /// `as_str()`, and they all want exactly this value — the rendered CAIP-2 form — so
    /// the name is kept rather than reconciled at a hundred sites. It allocates just as
    /// `as_caip2` does; new code in `chains` should prefer `as_caip2`, which says which
    /// form it renders.
    pub fn as_str(&self) -> String {
        self.as_caip2()
    }

    pub const fn is_cardano(self) -> bool {
        matches!(self, Self::Cardano(_))
    }

    /// Whether this is Cardano **mainnet**.
    ///
    /// The question the estate actually asks — "mainnet or testnet" to pick an
    /// address registry or a queue binding — is a Cardano one, so an EVM, Solana,
    /// Tezos, XRPL or Midnight chain answers `false` rather than being given a
    /// network notion it does not have. Cost of being wrong: a non-Cardano chain
    /// would be handed the mainnet registry.
    pub const fn is_mainnet(self) -> bool {
        matches!(self, Self::Cardano(CardanoNetwork::Mainnet))
    }

    /// This chain as a Cardano network, where it is one.
    ///
    /// `None` for an EVM, Solana, Tezos, XRPL or Midnight chain rather than an
    /// invented network — and it keeps all three Cardano networks, which the
    /// `shared_types::ChainNetwork` this replaces could not: its `Testnet`
    /// collapsed preprod and preview together, so nothing downstream could tell
    /// them apart.
    pub const fn cardano_network(self) -> Option<CardanoNetwork> {
        match self {
            Self::Cardano(network) => Some(network),
            Self::Evm(_) | Self::Solana(_) | Self::Tezos(_) | Self::Xrpl(_) | Self::Midnight(_) => {
                None
            }
        }
    }

    /// Cardano mainnet.
    ///
    /// A convenience for the spelling `ChainRef::Cardano(CardanoNetwork::Mainnet)`,
    /// which is what almost every call site means. There is deliberately **no
    /// `cardano_testnet()`**: Cardano has mainnet, preprod and preview, and "testnet"
    /// is not one of them — a network id of `0` covers both testnets and cannot tell
    /// them apart, so a constructor named after it could only pick one silently.
    pub const fn cardano_mainnet() -> Self {
        Self::Cardano(CardanoNetwork::Mainnet)
    }

    /// Cardano preprod.
    pub const fn cardano_preprod() -> Self {
        Self::Cardano(CardanoNetwork::Preprod)
    }

    /// Cardano preview.
    pub const fn cardano_preview() -> Self {
        Self::Cardano(CardanoNetwork::Preview)
    }

    /// The short label for the chain mark — drawn in a chip by the UI.
    ///
    /// Derived here for the same reason [`CardanoNetwork::as_chain_str`] is: a
    /// call site that picks its own string is a call site that can disagree with
    /// the identity beside it.
    pub const fn monogram(self) -> &'static str {
        match self {
            Self::Cardano(_) => "ADA",
            Self::Evm(EvmChain::Ethereum) => "ETH",
            Self::Evm(EvmChain::Robinhood) => "RH",
            Self::Evm(EvmChain::Id(_)) => "EVM",
            Self::Solana(_) => "SOL",
            Self::Tezos(_) => "XTZ",
            Self::Xrpl(_) => "XRP",
            // A placeholder label for a chain nothing here has verified; see
            // `MidnightNetwork`.
            Self::Midnight(_) => "MNT",
        }
    }
}

impl fmt::Display for ChainRef {
    /// The CAIP-2 form — the same text [`ChainRef::as_caip2`] writes, and the same
    /// shape this crate's other types render (`AssetType`, `TokenRef`).
    ///
    /// It was missing, which meant every caller that wanted to print a chain either
    /// reached for `as_caip2` explicitly or formatted the nested enum — the second of
    /// which writes `Evm(Robinhood)` rather than a chain anyone can read.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.as_caip2())
    }
}

impl FromStr for ChainRef {
    type Err = ChainRefError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        let Some((namespace, reference)) = trimmed.split_once(':') else {
            return Err(ChainRefError::NotCaip2(trimmed.to_string()));
        };
        // A third component is CAIP-10 (`namespace:reference:account`), not
        // CAIP-2. An account is not a chain, and reading the first two parts
        // would make one look like the other.
        if reference.contains(':') {
            return Err(ChainRefError::NotCaip2(trimmed.to_string()));
        }
        // The namespace is matched case-insensitively, but the reference is not:
        // Solana's CAIP-2 reference is Base58, where case is part of the value.
        // The per-family parsers below apply their own tolerance.
        if namespace.eq_ignore_ascii_case("cardano") {
            CardanoNetwork::from_chain_str(reference)
                .map(Self::Cardano)
                .ok_or_else(|| ChainRefError::UnknownReference {
                    namespace: "cardano",
                    reference: reference.to_string(),
                })
        } else if namespace.eq_ignore_ascii_case("eip155") {
            reference
                .parse::<u64>()
                .map(|id| Self::Evm(EvmChain::from_chain_id(id)))
                .map_err(|_| ChainRefError::UnknownReference {
                    namespace: "eip155",
                    reference: reference.to_string(),
                })
        } else if namespace.eq_ignore_ascii_case("solana") {
            SolanaNetwork::from_chain_str(reference)
                .map(Self::Solana)
                .ok_or_else(|| ChainRefError::UnknownReference {
                    namespace: "solana",
                    reference: reference.to_string(),
                })
        } else if namespace.eq_ignore_ascii_case("tezos") {
            TezosNetwork::from_chain_str(reference)
                .map(Self::Tezos)
                .ok_or_else(|| ChainRefError::UnknownReference {
                    namespace: "tezos",
                    reference: reference.to_string(),
                })
        } else if namespace.eq_ignore_ascii_case("xrpl") {
            XrplNetwork::from_chain_str(reference)
                .map(Self::Xrpl)
                .ok_or_else(|| ChainRefError::UnknownReference {
                    namespace: "xrpl",
                    reference: reference.to_string(),
                })
        } else if namespace.eq_ignore_ascii_case("midnight") {
            MidnightNetwork::from_chain_str(reference)
                .map(Self::Midnight)
                .ok_or_else(|| ChainRefError::UnknownReference {
                    namespace: "midnight",
                    reference: reference.to_string(),
                })
        } else {
            // One spelling on the way out; the error names the namespace as the
            // caller wrote it, lower-cased, so it cannot become a second identity.
            Err(ChainRefError::UnknownNamespace(
                namespace.to_ascii_lowercase(),
            ))
        }
    }
}

// `serde(try_from = "String", into = "String")` needs these two, and they
// delegate to the one parser above rather than repeating it — two parsers with
// two sets of rules is the drift this codebase keeps having to undo.

impl TryFrom<String> for ChainRef {
    type Error = ChainRefError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<ChainRef> for String {
    fn from(chain: ChainRef) -> Self {
        chain.as_caip2()
    }
}

/// A Cardano network as the chain that carries it.
///
/// Total, where the reverse is not: every Cardano network is a chain, and no EVM
/// chain is a network.
impl From<CardanoNetwork> for ChainRef {
    fn from(network: CardanoNetwork) -> Self {
        Self::Cardano(network)
    }
}

// ============================================================================
// ChainScope
// ============================================================================

/// Where something holds: one chain, or every chain of a family.
///
/// # Why this exists beside `ChainRef`
///
/// Some facts are chain-specific and some are not. A Cardano stake address
/// encodes its network, so a link proven with it holds on exactly one chain.
/// An EVM account is derived from a key alone, so a signature proving control
/// of it holds on *every* EIP-155 chain — naming one chain there would assert
/// something the proof never established.
///
/// CAIP-2 has no wildcard: `namespace:reference` requires the reference, and
/// `eip155:0` would read as a real chain. So the family-wide form is written as
/// the **bare namespace** — `eip155` — which is the CAIP namespace itself and
/// cannot be mistaken for a chain id.
///
/// # Wire form
///
/// | Scope | Written |
/// |---|---|
/// | [`Self::Chain`] | the CAIP-2 string, exactly as [`ChainRef`] writes it |
/// | [`Self::Family`] | the namespace alone — `eip155`, `cardano` |
///
/// So every persisted `ChainRef` string is already a valid `ChainScope`, and
/// existing columns need no rewrite to be read as one.
///
/// [`ChainRef`]'s own parser stays strict and refuses a bare namespace: code
/// that needs a chain must not be handed a family by accident.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum ChainScope {
    /// Holds on every chain of this family.
    Family(ChainFamily),
    /// Holds on exactly this chain.
    Chain(ChainRef),
}

impl ChainScope {
    /// The family either way — the mechanics, which every scope has.
    pub const fn family(self) -> ChainFamily {
        match self {
            Self::Family(family) => family,
            Self::Chain(chain) => chain.family(),
        }
    }

    /// The specific chain, where the scope names one.
    pub const fn chain(self) -> Option<ChainRef> {
        match self {
            Self::Family(_) => None,
            Self::Chain(chain) => Some(chain),
        }
    }

    /// The persisted form. See the type's docs.
    pub fn as_str(self) -> String {
        match self {
            Self::Family(family) => family.namespace().to_string(),
            Self::Chain(chain) => chain.as_caip2(),
        }
    }
}

impl From<ChainRef> for ChainScope {
    fn from(chain: ChainRef) -> Self {
        Self::Chain(chain)
    }
}

impl From<ChainFamily> for ChainScope {
    fn from(family: ChainFamily) -> Self {
        Self::Family(family)
    }
}

impl fmt::Display for ChainScope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.as_str())
    }
}

impl FromStr for ChainScope {
    type Err = ChainRefError;

    /// No colon is a family; anything else goes through [`ChainRef`]'s parser,
    /// so there is one set of rules for a chain rather than two.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.contains(':') {
            return trimmed.parse().map(Self::Chain);
        }
        ChainFamily::from_namespace(trimmed)
            .map(Self::Family)
            .ok_or_else(|| ChainRefError::UnknownNamespace(trimmed.to_ascii_lowercase()))
    }
}

impl TryFrom<String> for ChainScope {
    type Error = ChainRefError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<ChainScope> for String {
    fn from(scope: ChainScope) -> Self {
        scope.as_str()
    }
}

/// Why a string was not a chain.
///
/// Hand-written rather than pulled from `thiserror`, so this crate's only
/// dependency stays `serde` — it is consumed by wasm frontends, macroquad games
/// and workers, and every dep it takes is one all of them take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChainRefError {
    /// Not `namespace:reference` at all — no colon, or a third component.
    NotCaip2(String),
    /// A namespace this crate does not speak.
    UnknownNamespace(String),
    /// A namespace we do speak, with a reference it does not recognise.
    UnknownReference {
        namespace: &'static str,
        reference: String,
    },
}

impl fmt::Display for ChainRefError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotCaip2(s) => write!(f, "not a chain:network reference: {s}"),
            Self::UnknownNamespace(ns) => write!(f, "unknown chain namespace: {ns}"),
            Self::UnknownReference {
                namespace,
                reference,
            } => write!(f, "unknown {namespace} reference: {reference}"),
        }
    }
}

impl std::error::Error for ChainRefError {}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    // ── The Cardano network tests, moved with the type ──────────────────────
    //
    // Assertions are unchanged from `wallet_core`; only the type name follows
    // the move. They live here now because this is where the implementation is.

    #[test]
    fn the_wire_form_round_trips() {
        for n in [
            CardanoNetwork::Mainnet,
            CardanoNetwork::Preprod,
            CardanoNetwork::Preview,
        ] {
            assert_eq!(CardanoNetwork::from_chain_str(n.as_chain_str()), Some(n));
        }
    }

    #[test]
    fn a_bare_network_name_parses_too() {
        // Some callers store the stripped form.
        assert_eq!(
            CardanoNetwork::from_chain_str("preprod"),
            Some(CardanoNetwork::Preprod)
        );
        assert_eq!(
            CardanoNetwork::from_chain_str("mainnet"),
            Some(CardanoNetwork::Mainnet)
        );
    }

    #[test]
    fn case_does_not_matter() {
        assert_eq!(
            CardanoNetwork::from_chain_str("Cardano:PREPROD"),
            Some(CardanoNetwork::Preprod)
        );
    }

    #[test]
    fn an_unknown_network_is_none_and_never_mainnet() {
        // The dangerous default. If this ever returns `Mainnet`, a wrong-network
        // pre-check passes silently and a preprod wallet signs a mainnet
        // challenge.
        assert_eq!(CardanoNetwork::from_chain_str(""), None);
        assert_eq!(CardanoNetwork::from_chain_str("cardano:"), None);
        assert_eq!(CardanoNetwork::from_chain_str("ethereum:1"), None);
        assert_eq!(CardanoNetwork::from_chain_str("sanchonet"), None);
    }

    #[test]
    fn a_cardano_network_renders_its_bare_name() {
        assert_eq!(CardanoNetwork::Mainnet.to_string(), "mainnet");
        assert_eq!(CardanoNetwork::Preprod.to_string(), "preprod");
        assert_eq!(CardanoNetwork::Preview.to_string(), "preview");
    }

    #[test]
    fn only_mainnet_has_network_id_one() {
        assert_eq!(CardanoNetwork::Mainnet.network_id(), 1);
        assert_eq!(CardanoNetwork::Preprod.network_id(), 0);
        assert_eq!(CardanoNetwork::Preview.network_id(), 0);
    }

    #[test]
    fn a_cardano_network_becomes_a_chain_and_back_without_collapsing_two_of_them() {
        for network in [
            CardanoNetwork::Mainnet,
            CardanoNetwork::Preprod,
            CardanoNetwork::Preview,
        ] {
            assert_eq!(ChainRef::from(network).cardano_network(), Some(network));
        }

        // An EVM chain is not a Cardano network, and saying so beats inventing one.
        assert_eq!(ChainRef::Evm(EvmChain::Robinhood).cardano_network(), None);
    }

    #[test]
    fn a_cardano_network_is_written_lower_case_and_the_old_spelling_still_reads() {
        // ⚠️ This test asserted the OPPOSITE until 2026-09-27: `"Preprod"`, because
        // `stake_session` persists a session as JSON in localStorage and that is what
        // it had always written. Settled since: one spelling, the CAIP-2 component
        // form, matching `cardano:preprod`.
        //
        // What makes the change safe is the READER, not the writer — a session saved
        // before it still loads, so only a downgrade would break, and that is the
        // direction a reader cannot fix.
        assert_eq!(
            serde_json::to_string(&CardanoNetwork::Preprod).unwrap(),
            "\"preprod\""
        );
        assert_eq!(
            serde_json::from_str::<CardanoNetwork>("\"Preprod\"").unwrap(),
            CardanoNetwork::Preprod
        );
    }

    // ── ChainRef ────────────────────────────────────────────────────────────

    #[test]
    fn the_caip2_form_round_trips() {
        for chain in [
            ChainRef::Cardano(CardanoNetwork::Mainnet),
            ChainRef::Cardano(CardanoNetwork::Preprod),
            ChainRef::Cardano(CardanoNetwork::Preview),
            ChainRef::Evm(EvmChain::Robinhood),
            ChainRef::Evm(EvmChain::Id(8453)),
            ChainRef::Solana(SolanaNetwork::Mainnet),
            ChainRef::Solana(SolanaNetwork::Devnet),
            ChainRef::Solana(SolanaNetwork::Testnet),
            ChainRef::Tezos(TezosNetwork::Mainnet),
            ChainRef::Tezos(TezosNetwork::Ghostnet),
            ChainRef::Xrpl(XrplNetwork::Mainnet),
            ChainRef::Xrpl(XrplNetwork::Testnet),
            ChainRef::Xrpl(XrplNetwork::Devnet),
            ChainRef::Midnight(MidnightNetwork::Mainnet),
            ChainRef::Midnight(MidnightNetwork::Preview),
            ChainRef::Midnight(MidnightNetwork::Testnet),
        ] {
            let s = chain.as_caip2();
            assert_eq!(
                ChainRef::from_str(&s),
                Ok(chain),
                "round trip failed for {s}"
            );
        }
    }

    #[test]
    fn the_convenience_constructors_name_the_chain_they_say() {
        assert_eq!(ChainRef::cardano_mainnet().as_caip2(), "cardano:mainnet");
        assert_eq!(ChainRef::cardano_preprod().as_caip2(), "cardano:preprod");
        assert_eq!(ChainRef::cardano_preview().as_caip2(), "cardano:preview");
    }

    #[test]
    fn only_cardano_mainnet_is_mainnet() {
        // The question is a Cardano one; a chain with no mainnet/testnet split must
        // not answer `true` and be handed the mainnet registry.
        assert!(ChainRef::cardano_mainnet().is_mainnet());
        assert!(!ChainRef::cardano_preprod().is_mainnet());
        assert!(!ChainRef::cardano_preview().is_mainnet());
        assert!(!ChainRef::Evm(EvmChain::Robinhood).is_mainnet());
        assert!(!ChainRef::Solana(SolanaNetwork::Mainnet).is_mainnet());
        assert!(!ChainRef::Tezos(TezosNetwork::Mainnet).is_mainnet());
        assert!(!ChainRef::Xrpl(XrplNetwork::Mainnet).is_mainnet());
        assert!(!ChainRef::Midnight(MidnightNetwork::Mainnet).is_mainnet());
    }

    #[test]
    fn tezos_uses_its_net_chain_id_and_accepts_the_alias() {
        let mainnet: ChainRef = "tezos:NetXdQprcVkpaWU".parse().expect("parses");
        assert_eq!(mainnet, ChainRef::Tezos(TezosNetwork::Mainnet));
        assert_eq!(mainnet.as_caip2(), "tezos:NetXdQprcVkpaWU");
        assert_eq!(mainnet.family(), ChainFamily::Tezos);
        assert_eq!(mainnet.monogram(), "XTZ");

        // The alias is a read convenience; the write form stays the chain id.
        let alias: ChainRef = "tezos:mainnet".parse().expect("the alias reads");
        assert_eq!(alias.as_caip2(), "tezos:NetXdQprcVkpaWU");

        assert_eq!(
            "tezos:NetXnHfVqm9iesp".parse::<ChainRef>().unwrap(),
            ChainRef::Tezos(TezosNetwork::Ghostnet)
        );
        assert!("tezos:NetXunknown".parse::<ChainRef>().is_err());
    }

    #[test]
    fn display_writes_the_caip2_form_and_not_the_nested_enum() {
        // The gap this closes: `{}` on the derived `Debug` shape writes
        // `Evm(Robinhood)`, which is not a chain anyone can read or parse back.
        assert_eq!(ChainRef::cardano_preprod().to_string(), "cardano:preprod");
        assert_eq!(
            ChainRef::Evm(EvmChain::Robinhood).to_string(),
            "eip155:4663"
        );
    }

    #[test]
    fn a_network_is_written_lower_case_and_read_in_either_case() {
        // One spelling on the way out — the CAIP-2 component form — so a network name
        // does not depend on which type carries it.
        assert_eq!(
            serde_json::to_string(&CardanoNetwork::Preprod).unwrap(),
            "\"preprod\""
        );

        // The tolerance on the way in is what makes that change safe: the PascalCase
        // this type used to write is still accepted, so a session saved before the
        // change still loads.
        assert_eq!(
            serde_json::from_str::<CardanoNetwork>("\"Preprod\"").unwrap(),
            CardanoNetwork::Preprod
        );
        assert_eq!(
            serde_json::from_str::<CardanoNetwork>("\"mainnet\"").unwrap(),
            CardanoNetwork::Mainnet
        );
        // And the legacy spelling, as preprod.
        assert_eq!(
            serde_json::from_str::<CardanoNetwork>("\"testnet\"").unwrap(),
            CardanoNetwork::Preprod
        );
    }

    #[test]
    fn a_network_that_is_not_one_is_refused_rather_than_defaulted() {
        assert!(serde_json::from_str::<CardanoNetwork>("\"stagenet\"").is_err());
    }

    #[test]
    fn the_legacy_testnet_spelling_reads_as_preprod_and_does_not_survive_a_round_trip() {
        // Back-compat for values this workspace's old `ChainNetwork` could write.
        // It normalises: what comes back out is the real environment, so the legacy
        // word cannot propagate by being echoed.
        assert_eq!(
            CardanoNetwork::from_chain_str("cardano:testnet"),
            Some(CardanoNetwork::Preprod)
        );

        let parsed: ChainRef = "cardano:testnet"
            .parse()
            .expect("the legacy spelling reads");
        assert_eq!(parsed, ChainRef::cardano_preprod());
        assert_eq!(parsed.as_caip2(), "cardano:preprod");
    }

    #[test]
    fn robinhood_is_eip155_4663() {
        // Verified against the live chain: `eth_chainId` on
        // `rpc.mainnet.chain.robinhood.com` returns `0x1237`.
        assert_eq!(EvmChain::Robinhood.chain_id(), 4663);
        assert_eq!(
            ChainRef::from_str("eip155:4663").unwrap().as_caip2(),
            "eip155:4663"
        );
    }

    #[test]
    fn robinhoods_parameters_name_the_chain_and_reach_it() {
        let params = EvmChain::Robinhood
            .params()
            .expect("robinhood is written down");
        assert_eq!(params.chain, EvmChain::Robinhood);
        assert_eq!(params.name(), "Robinhood Chain");
        assert_eq!(params.rpc_url(), "https://rpc.mainnet.chain.robinhood.com");
        assert_eq!(params.currency.decimals, 18);
        assert_eq!(
            params.tx_url("0xab"),
            "https://robinhoodchain.blockscout.com/tx/0xab"
        );
        assert!(!params.explorer.ends_with('/'));
    }

    #[test]
    fn a_chain_with_no_sourced_parameters_has_none() {
        assert!(EvmChain::Ethereum.params().is_none());
        assert!(EvmChain::Id(8453).params().is_none());
    }

    #[test]
    fn ethereum_is_eip155_1() {
        // Verified against the live chain: `eth_chainId` on
        // `ethereum-rpc.publicnode.com` returned `0x1` on 2026-10-29.
        assert_eq!(EvmChain::Ethereum.chain_id(), 1);
        assert_eq!(EvmChain::from_chain_id(1), EvmChain::Ethereum);
        assert_eq!(EvmChain::Ethereum.name(), Some("Ethereum Mainnet"));
        let parsed = ChainRef::from_str("eip155:1").unwrap();
        assert_eq!(parsed, ChainRef::Evm(EvmChain::Ethereum));
        assert_eq!(parsed.as_caip2(), "eip155:1", "the wire form is unchanged");
        assert_eq!(parsed.monogram(), "ETH");
        assert_eq!(parsed.family(), ChainFamily::Evm);
    }

    #[test]
    fn a_named_chain_and_its_raw_id_are_one_value_not_two() {
        // Otherwise `Id(4663)` and `Robinhood` would be the same chain with two
        // spellings, and an equality check would quietly fail.
        assert_eq!(EvmChain::from_chain_id(4663), EvmChain::Robinhood);
        assert_eq!(
            ChainRef::from_str("eip155:4663").unwrap(),
            ChainRef::Evm(EvmChain::Robinhood)
        );
    }

    #[test]
    fn an_unnamed_eip155_id_is_representable_and_survives_intact() {
        // Meeting a chain we have not named is normal. It must not error, and it
        // must not be rewritten to a chain we do know.
        let parsed = ChainRef::from_str("eip155:8453").unwrap();
        assert_eq!(parsed, ChainRef::Evm(EvmChain::Id(8453)));
        assert_eq!(parsed.as_caip2(), "eip155:8453");
        assert_eq!(parsed.monogram(), "EVM");
        assert_eq!(parsed.family(), ChainFamily::Evm);
    }

    #[test]
    fn xrpl_uses_its_network_id_and_accepts_the_alias() {
        for network in [
            XrplNetwork::Mainnet,
            XrplNetwork::Testnet,
            XrplNetwork::Devnet,
        ] {
            let chain = ChainRef::Xrpl(network);
            assert_eq!(chain.family(), ChainFamily::Xrpl);
            assert_eq!(chain.namespace(), "xrpl");
            assert_eq!(chain.monogram(), "XRP");
            assert_eq!(chain.as_caip2(), network.as_chain_str());
            assert_eq!(ChainRef::from_str(&chain.as_caip2()), Ok(chain));
        }

        // The aliases are a read convenience; the write form stays the network id.
        for (alias, network) in [
            ("xrpl:mainnet", XrplNetwork::Mainnet),
            ("xrpl:livenet", XrplNetwork::Mainnet),
            ("xrpl:testnet", XrplNetwork::Testnet),
            ("xrpl:devnet", XrplNetwork::Devnet),
        ] {
            let chain: ChainRef = alias.parse().expect("the alias reads");
            assert_eq!(chain, ChainRef::Xrpl(network));
            assert_eq!(chain.as_caip2(), network.as_chain_str());
        }

        assert_eq!(
            serde_json::to_string(&ChainRef::Xrpl(XrplNetwork::Mainnet)).unwrap(),
            "\"xrpl:0\""
        );
        assert!(matches!(
            ChainRef::from_str("xrpl:3"),
            Err(ChainRefError::UnknownReference {
                namespace: "xrpl",
                ..
            })
        ));
    }

    #[test]
    fn an_nftoken_id_is_64_hex_characters_in_either_case() {
        assert!(is_xrpl_nftoken_id(
            "000B00004B50699E253C5098DEFE3A0872A79D129172F4965B974D9E00000004"
        ));
        assert!(is_xrpl_nftoken_id(
            "000b00004b50699e253c5098defe3a0872a79d129172f4965b974d9e00000004"
        ));
        assert!(!is_xrpl_nftoken_id(
            "000B00004B50699E253C5098DEFE3A0872A79D129172F4965B974D9E0000000"
        ));
        assert!(!is_xrpl_nftoken_id(
            "000B00004B50699E253C5098DEFE3A0872A79D129172F4965B974D9E0000000G"
        ));
    }

    #[test]
    fn midnight_is_a_known_namespace_and_round_trips() {
        // The vocabulary is the wallet SDK's `NetworkId` object, checked 2026-11-01 —
        // see `MidnightNetwork`. `testnet` is a real well-known id, and `preview` was
        // missing from the enum until the Discord link work needed a network to name.
        for network in [
            MidnightNetwork::Mainnet,
            MidnightNetwork::Preview,
            MidnightNetwork::Testnet,
        ] {
            let chain = ChainRef::Midnight(network);
            assert_eq!(chain.family(), ChainFamily::Midnight);
            assert_eq!(chain.namespace(), "midnight");
            assert_eq!(chain.monogram(), "MNT");
            assert_eq!(chain.as_caip2(), network.as_chain_str());
            assert_eq!(ChainRef::from_str(&chain.as_caip2()), Ok(chain));
        }

        assert_eq!(
            serde_json::to_string(&ChainRef::Midnight(MidnightNetwork::Mainnet)).unwrap(),
            "\"midnight:mainnet\""
        );

        // A known namespace did not loosen the other two rules: a reference it does
        // not recognise is still refused, and a bare network name is still not a chain.
        assert!(matches!(
            ChainRef::from_str("midnight:stagenet"),
            Err(ChainRefError::UnknownReference {
                namespace: "midnight",
                ..
            })
        ));
        assert!(matches!(
            ChainRef::from_str("testnet"),
            Err(ChainRefError::NotCaip2(_))
        ));
    }

    #[test]
    fn solana_is_a_known_namespace_and_round_trips() {
        // CAIP-2 identifies a Solana chain by the first 32 characters of its
        // genesis hash, so the friendly names are read but never written.
        for network in [
            SolanaNetwork::Mainnet,
            SolanaNetwork::Devnet,
            SolanaNetwork::Testnet,
        ] {
            let chain = ChainRef::Solana(network);
            assert_eq!(chain.family(), ChainFamily::Solana);
            assert_eq!(chain.namespace(), "solana");
            assert_eq!(chain.monogram(), "SOL");
            assert_eq!(chain.as_caip2(), network.as_chain_str());
            assert_eq!(ChainRef::from_str(&chain.as_caip2()), Ok(chain));
        }

        // The friendly name is accepted on read and normalises to the reference.
        assert_eq!(
            ChainRef::from_str("solana:mainnet").unwrap().as_caip2(),
            "solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp"
        );
        assert_eq!(
            serde_json::to_string(&ChainRef::Solana(SolanaNetwork::Mainnet)).unwrap(),
            "\"solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp\""
        );

        // The reference is Base58: case is part of the value, so a lower-cased
        // reference is a different (unknown) chain rather than the same one.
        assert!(matches!(
            ChainRef::from_str("solana:5eykt4usfv8p8njdtrepy1vzqkqzkvdp"),
            Err(ChainRefError::UnknownReference {
                namespace: "solana",
                ..
            })
        ));
    }

    #[test]
    fn an_unknown_namespace_is_an_error_and_never_cardano() {
        // The dangerous default, in its other form: an unrecognised namespace
        // must not fall back to the one chain this workspace knows best.
        // `midnight` was in this list until 2026-09-27, and `solana` until
        // 2026-10-17 — each removed when its namespace was deliberately added.
        for (input, namespace) in [("aptos:mainnet", "aptos"), ("sui:mainnet", "sui")] {
            assert!(
                matches!(
                    ChainRef::from_str(input),
                    Err(ChainRefError::UnknownNamespace(ns)) if ns == namespace
                ),
                "{input} should be an unknown namespace"
            );
        }
    }

    #[test]
    fn a_bare_network_name_is_not_a_chain() {
        // `cardano:mainnet` needs its namespace: `mainnet` alone does not say
        // which chain it is a mainnet *of*, and this crate will not pick one.
        for input in ["mainnet", "preprod", "preview"] {
            assert!(
                matches!(ChainRef::from_str(input), Err(ChainRefError::NotCaip2(_))),
                "{input} should not parse as a chain"
            );
        }
    }

    #[test]
    fn a_known_namespace_with_a_bad_reference_is_an_error() {
        for input in [
            "cardano:",
            "eip155:",
            "cardano:sanchonet",
            "eip155:abc",
            "eip155:-1",
            "solana:",
            "solana:stagenet",
            "xrpl:",
            "xrpl:stagenet",
            "xrpl:-1",
            // CAIP-10, not CAIP-2 — an account is not a chain.
            "eip155:4663:0xe638f58c87258ece6c0eddc46f70327663635c69",
            "cardano:mainnet:stake1u8boef",
            // Whitespace inside is not trimmed away for the reader's benefit.
            "cardano: mainnet",
        ] {
            assert!(
                ChainRef::from_str(input).is_err(),
                "{input} should not parse"
            );
        }
    }

    #[test]
    fn serde_writes_the_caip2_string_and_never_defaults() {
        let chain = ChainRef::Evm(EvmChain::Robinhood);
        assert_eq!(serde_json::to_string(&chain).unwrap(), "\"eip155:4663\"");

        assert_eq!(
            serde_json::from_str::<ChainRef>("\"cardano:preprod\"").unwrap(),
            ChainRef::Cardano(CardanoNetwork::Preprod)
        );

        // The shape a derived nested enum would have written. If this ever
        // parses, the wire format has regressed to something a D1 column cannot
        // hold and a human cannot read.
        assert!(serde_json::from_str::<ChainRef>("{\"Evm\":{\"Robinhood\":null}}").is_err());

        // And it does not quietly accept a chain it cannot read.
        assert!(serde_json::from_str::<ChainRef>("\"cardano:sanchonet\"").is_err());
        assert!(serde_json::from_str::<ChainRef>("\"bitcoin:mainnet\"").is_err());
    }

    #[test]
    fn family_is_the_mechanical_axis_and_distinguishes_the_families() {
        assert_eq!(
            ChainRef::Cardano(CardanoNetwork::Mainnet).family(),
            ChainFamily::Cardano
        );
        assert_eq!(
            ChainRef::Evm(EvmChain::Robinhood).family(),
            ChainFamily::Evm
        );
        assert_eq!(
            ChainRef::Xrpl(XrplNetwork::Mainnet).family(),
            ChainFamily::Xrpl
        );

        // Two chains far apart still share a family; two networks on one chain
        // do too. That is the point of the axis.
        assert_eq!(
            ChainRef::Evm(EvmChain::Robinhood).family(),
            ChainRef::Evm(EvmChain::Id(8453)).family()
        );
        assert_eq!(
            ChainRef::Cardano(CardanoNetwork::Mainnet).family(),
            ChainRef::Cardano(CardanoNetwork::Preview).family()
        );
    }

    #[test]
    fn the_namespace_comes_from_the_family_not_the_variant() {
        assert_eq!(
            ChainRef::Cardano(CardanoNetwork::Preview).namespace(),
            "cardano"
        );
        assert_eq!(ChainRef::Evm(EvmChain::Id(1)).namespace(), "eip155");
        assert_eq!(ChainRef::Xrpl(XrplNetwork::Devnet).namespace(), "xrpl");
        for family in ChainFamily::ALL {
            assert!(!family.namespace().is_empty());
        }
    }

    // ── ChainScope ──────────────────────────────────────────────────────────

    #[test]
    fn every_family_round_trips_through_its_namespace() {
        for family in ChainFamily::ALL {
            assert_eq!(
                ChainFamily::from_namespace(family.namespace()),
                Some(family)
            );
        }
        assert_eq!(
            ChainFamily::from_namespace("EIP155"),
            Some(ChainFamily::Evm)
        );
        assert_eq!(
            ChainFamily::from_namespace("evm"),
            None,
            "the namespace, not the name"
        );
    }

    /// The family-wide form is the bare namespace — no wildcard, no chain 0.
    #[test]
    fn a_family_scope_is_written_as_its_namespace() {
        let scope = ChainScope::Family(ChainFamily::Evm);
        assert_eq!(scope.to_string(), "eip155");
        assert_eq!("eip155".parse::<ChainScope>().unwrap(), scope);
        assert_eq!(scope.chain(), None);
        assert_eq!(scope.family(), ChainFamily::Evm);
    }

    /// Every persisted `ChainRef` string is already a valid scope, so existing
    /// columns read unchanged.
    #[test]
    fn a_chain_scope_is_written_exactly_as_the_chain() {
        for caip2 in [
            "cardano:mainnet",
            "cardano:preprod",
            "eip155:4663",
            "eip155:1",
        ] {
            let scope: ChainScope = caip2.parse().unwrap();
            assert_eq!(scope.to_string(), caip2);
            assert_eq!(scope.chain(), Some(caip2.parse::<ChainRef>().unwrap()));
        }
    }

    /// A scope that names a chain keeps its family.
    #[test]
    fn a_chain_scope_knows_its_family() {
        let scope = ChainScope::from(ChainRef::Evm(EvmChain::Robinhood));
        assert_eq!(scope.family(), ChainFamily::Evm);
    }

    /// `ChainRef` stays strict: code that needs a chain must not be handed a
    /// family by accident.
    #[test]
    fn a_bare_namespace_is_not_a_chain() {
        assert!(ChainRef::from_str("eip155").is_err());
    }

    #[test]
    fn unknown_or_malformed_scopes_are_refused() {
        assert_eq!(
            "bitcoin".parse::<ChainScope>(),
            Err(ChainRefError::UnknownNamespace("bitcoin".to_string()))
        );
        assert!("".parse::<ChainScope>().is_err());
        assert!("eip155:".parse::<ChainScope>().is_err());
        assert!(
            "eip155:1:0xabc".parse::<ChainScope>().is_err(),
            "an account, not a scope"
        );
    }

    #[test]
    fn a_scope_serialises_as_its_string() {
        let scope = ChainScope::Family(ChainFamily::Evm);
        assert_eq!(serde_json::to_string(&scope).unwrap(), "\"eip155\"");
        let back: ChainScope = serde_json::from_str("\"cardano:mainnet\"").unwrap();
        assert_eq!(back, ChainScope::Chain(ChainRef::cardano_mainnet()));
    }
}
