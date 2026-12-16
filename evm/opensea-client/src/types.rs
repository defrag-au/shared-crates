//! Wire types for the OpenSea v2 responses this client reads.
//!
//! Every field below is taken from a **captured response**, not from
//! documentation: the files in `tests/fixtures/` are the verbatim bodies of the
//! requests named on each type, and `tests/fixtures.rs` asserts against them. A
//! field absent from every capture is absent here rather than guessed at.
//!
//! `Option` marks two different things, and the doc comment on each field says
//! which: a field whose `null` appears in a capture, and a field that is
//! non-null in every capture but has a real absent case (an unlisted collection
//! has no floor price; a contract can be unnamed). The second group is `Option`
//! deliberately, so one odd item cannot fail a page of thousands.

use serde::{Deserialize, Serialize};

/// An OpenSea chain slug — `"robinhood"`, `"ethereum"`, `"base"`.
///
/// A newtype over the slug rather than an enum, because the set is open: the
/// live `/chains` answer carries thirty of them and OpenSea adds more. It is the
/// same call `chains::EvmChain` makes with its `Id` variant for an EIP-155 id it
/// has not named yet.
///
/// Serialised as the bare string — `"chain": "robinhood"` — not as a nested
/// struct, which is the shape a derived single-field enum would have written.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ChainSlug(String);

impl ChainSlug {
    /// `robinhood` — Robinhood Chain, chain id 4663. Verified live: this slug is
    /// what the chain's own collections are indexed under.
    pub const ROBINHOOD: &'static str = "robinhood";
    /// `ethereum`.
    pub const ETHEREUM: &'static str = "ethereum";

    pub fn new(slug: impl Into<String>) -> Self {
        Self(slug.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for ChainSlug {
    fn from(slug: &str) -> Self {
        Self(slug.to_owned())
    }
}

impl From<String> for ChainSlug {
    fn from(slug: String) -> Self {
        Self(slug)
    }
}

impl std::fmt::Display for ChainSlug {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

// ============================================================================
// GET /chains
// ============================================================================

/// One entry of `GET /chains` — fixture `chains.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainInfo {
    pub chain: ChainSlug,
    pub name: String,
    pub symbol: String,
    pub supports_swaps: bool,
    pub block_explorer: String,
    pub block_explorer_url: String,
}

/// The `{"chains": […]}` envelope. [`crate::OpenseaClient::chains`] returns the
/// vector directly; this exists so the wire shape has a name.
#[derive(Debug, Deserialize)]
pub(crate) struct ChainList {
    pub chains: Vec<ChainInfo>,
}

// ============================================================================
// GET /collections, GET /collections/{slug}
// ============================================================================

/// A contract address paired with the chain it lives on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractRef {
    pub address: String,
    pub chain: ChainSlug,
}

/// A collection as `GET /collections` returns it — fixture
/// `collections_robinhood_page.json`.
///
/// This is also the shared half of [`CollectionDetails`], which composes it with
/// `#[serde(flatten)]`: the detail response is this shape plus more, and both
/// captures agree on every field here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionSummary {
    /// The slug — `"heritage-hood"` — which is the key every other endpoint takes.
    pub collection: String,
    pub name: String,
    /// Empty string in the September captures, `null` on a collection OpenSea
    /// has only partially indexed (observed 2026-10-18). `Option` covers both.
    pub description: Option<String>,
    pub image_url: Option<String>,
    /// `null` in every list entry captured, while the detail response for the
    /// same collection carries a URL — the two endpoints genuinely differ here,
    /// so a caller who needs the banner has to take the detail response.
    pub banner_image_url: Option<String>,
    pub owner: String,
    pub safelist_status: String,
    /// Empty string in the captures, never absent.
    pub category: String,
    pub is_disabled: bool,
    pub is_nsfw: bool,
    pub trait_offers_enabled: bool,
    pub collection_offers_enabled: bool,
    pub opensea_url: String,
    /// Empty string in the captures, never absent.
    pub project_url: String,
    /// Empty string in the captures, never absent.
    pub wiki_url: String,
    /// Empty string in the captures, never absent.
    pub discord_url: String,
    /// Empty string in the captures, never absent.
    pub telegram_url: String,
    pub twitter_username: Option<String>,
    /// Empty string in the captures, never absent.
    pub instagram_username: String,
    pub contracts: Vec<ContractRef>,
}

/// One page of `GET /collections?chain=…`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionPage {
    pub collections: Vec<CollectionSummary>,
    /// The cursor for the following page, or `None` on the last one. Pass it to
    /// [`crate::OpenseaClient::collections_page`] unchanged; the client encodes it.
    pub next: Option<String>,
}

/// A fee OpenSea records for a collection, as a percentage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollectionFee {
    /// Percent, not a fraction: the capture carries `1.0` for a 1% fee.
    pub fee: f64,
    pub recipient: String,
    pub required: bool,
}

/// The currency a collection's listings or offers are denominated in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PricingCurrency {
    /// `"USDG"` on Robinhood Chain.
    pub symbol: String,
    pub address: String,
    pub chain: ChainSlug,
    pub image: String,
    /// `"Global Dollar"`.
    pub name: String,
    /// Token decimals — `6` for USDG.
    pub decimals: u32,
    /// A decimal **string**, as OpenSea sends prices. Kept as text rather than
    /// parsed to `f64` so the crate does not choose a precision on your behalf.
    pub eth_price: String,
    /// A decimal string, on the same reasoning as [`Self::eth_price`].
    pub usd_price: String,
}

/// The listing and offer currencies of a collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PricingCurrencies {
    pub listing_currency: PricingCurrency,
    pub offer_currency: PricingCurrency,
}

/// `GET /collections/{slug}` — fixture `collection_heritage_hood.json`.
///
/// The fields [`CollectionSummary`] does not carry are the ones only this
/// endpoint returns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollectionDetails {
    #[serde(flatten)]
    pub summary: CollectionSummary,
    pub editors: Vec<String>,
    pub fees: Vec<CollectionFee>,
    #[serde(with = "wasm_safe_serde::u64_required")]
    pub total_supply: u64,
    #[serde(with = "wasm_safe_serde::u64_required")]
    pub unique_item_count: u64,
    /// `"2026-09-26"` — a date, not a timestamp.
    pub created_date: String,
    pub pricing_currencies: PricingCurrencies,
}

// ============================================================================
// GET /collections/{slug}/stats
// ============================================================================

/// `GET /collections/{slug}/stats` — fixture
/// `collection_heritage_hood_stats.json`.
///
/// The two-level shape is OpenSea's: a lifetime `total` and a fixed set of
/// `intervals` (one day, seven day, thirty day).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollectionStats {
    pub total: StatsTotal,
    pub intervals: Vec<StatsInterval>,
}

/// Lifetime figures for a collection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatsTotal {
    /// Denominated in [`Self::volume_symbol`] — ETH in the capture.
    pub volume: f64,
    pub volume_symbol: String,
    #[serde(with = "wasm_safe_serde::u64_required")]
    pub sales: u64,
    #[serde(with = "wasm_safe_serde::u64_required")]
    pub num_owners: u64,
    /// Not `null` in the captures; `Option` because a collection with no listings
    /// has no floor, and that must not fail a whole census.
    pub floor_price: Option<f64>,
    /// `"USDG"` in the capture — note this can differ from
    /// [`Self::volume_symbol`], because the two measure different things.
    pub floor_price_symbol: String,
}

/// One bucket of the `intervals` array.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatsInterval {
    /// `"one_day"`, `"seven_day"`, `"thirty_day"` in the captures. A `String`
    /// rather than an enum because the set is not closed by anything verified here.
    pub interval: String,
    pub volume: f64,
    pub volume_symbol: String,
    #[serde(with = "wasm_safe_serde::u64_required")]
    pub sales: u64,
}

// ============================================================================
// GET /chain/{chain}/contract/{address}
// ============================================================================

/// `GET /chain/{chain}/contract/{address}` — fixture `contract_stonkbrokers.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contract {
    pub address: String,
    pub chain: ChainSlug,
    /// The slug of the collection this contract belongs to. It is *not* always the
    /// human-readable slug: the capture gives `stonkbrokers-434284142` for a
    /// contract whose OpenSea URL slug is `stonkbrokers`.
    pub collection: String,
    /// `"erc721"` or `"erc1155"` — lowercase, as the API sends it.
    pub contract_standard: String,
    /// `Some("StonkBrokers")` in the capture. `Option` because a contract can be
    /// unnamed, and one of those should not fail a page of thousands.
    pub name: Option<String>,
}

// ============================================================================
// GET /chain/{chain}/contract/{address}/nfts
// ============================================================================

/// One trait of an NFT, as OpenSea indexes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trait {
    pub trait_type: String,
    pub display_type: Option<String>,
    pub max_value: Option<String>,
    /// Always a string in the capture, including for the numeric-looking values.
    pub value: String,
}

/// The rarity block of an `NftDetailed` — fixture `nft_sentience_4860.json`.
///
/// `strategy_id` + `strategy_version` name **whose** ranking this is, which is
/// the whole reason to read the block: `openrarity` `1.0` is OpenRarity's own
/// scheme, and anything else is a scheme we must attribute to OpenSea rather
/// than to us. `rank` is `null` for a token OpenSea has not scored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rarity {
    /// 1 is rarest. `null` when this token has no rank under the collection's
    /// strategy.
    #[serde(default)]
    pub rank: Option<i64>,
    /// `"openrarity"`, observed. Kept a string: the set is OpenSea's to extend.
    pub strategy_id: String,
    /// `"1.0"`, observed.
    pub strategy_version: String,
}

/// One NFT of `GET /chain/{chain}/contract/{address}/nfts` — fixture
/// `contract_stonkbrokers_nfts_page.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Nft {
    /// A string, not an integer: token ids here are big and not always numeric.
    pub identifier: String,
    pub collection: String,
    pub contract: String,
    pub token_standard: String,
    /// Present in the capture. `Option` because unnamed tokens are ordinary.
    pub name: Option<String>,
    pub description: String,
    pub image_url: String,
    pub display_image_url: String,
    pub display_animation_url: Option<String>,
    pub metadata_url: Option<String>,
    pub opensea_url: String,
    /// `"2026-09-26T23:54:57.810195"` — naive local time, no offset, as sent.
    pub updated_at: String,
    pub is_disabled: bool,
    pub is_nsfw: bool,
    pub original_image_url: Option<String>,
    pub original_animation_url: Option<String>,
    pub traits: Vec<Trait>,
    /// `null` for every token in the capture.
    pub estimated_value_usd: Option<f64>,
    /// `null` for every token in the capture; an ERC-721 has no decimals.
    pub decimals: Option<u32>,
}

/// One page of `GET /chain/{chain}/contract/{address}/nfts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NftPage {
    pub nfts: Vec<Nft>,
    /// The cursor for the following page, or `None` on the last one.
    pub next: Option<String>,
}

// ============================================================================
// GET /chain/{chain}/contract/{address}/nfts/{identifier}
// ============================================================================

/// The `nft` object of `GET /chain/{chain}/contract/{address}/nfts/{identifier}`.
///
/// The single-NFT endpoint is **not** the list shape:
///
/// - the body is enveloped — `{"nft": { … }}`, see [`NftResponse`] — where a page
///   entry is bare;
/// - every image field is nullable, including `image_url`, which is a plain
///   `String` on a list entry;
/// - it carries ownership, rarity and agent fields the list does not.
///
/// The field set here is the subset this crate's consumers read. It is typed
/// from the published `NftDetailed` schema (OpenAPI 2.0.0) rather than a capture:
/// the list capture predates this endpoint, and a live lookup on 2026-10-18
/// confirmed the envelope and a resolvable image. A capture should replace this
/// as the fixture when one is taken.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NftDetails {
    /// A string, not an integer: token ids here are big and not always numeric.
    pub identifier: String,
    pub collection: String,
    pub contract: String,
    pub token_standard: String,
    /// `required` by the schema; the value may be `null`.
    #[serde(default)]
    pub name: Option<String>,
    /// `required` by the schema; the value may be `null`.
    #[serde(default)]
    pub description: Option<String>,
    /// The cached image. Nullable here even though the list capture always has it.
    #[serde(default)]
    pub image_url: Option<String>,
    #[serde(default)]
    pub display_image_url: Option<String>,
    #[serde(default)]
    pub original_image_url: Option<String>,
    #[serde(default)]
    pub display_animation_url: Option<String>,
    #[serde(default)]
    pub metadata_url: Option<String>,
    pub opensea_url: String,
    pub updated_at: String,
    pub is_disabled: bool,
    pub is_nsfw: bool,
    /// The complete trait set. Absent and empty mean the same thing.
    #[serde(default)]
    pub traits: Vec<Trait>,
    /// OpenSea's own rarity block. Absent on the list endpoint, present on this
    /// one and on the batch response; `None` where OpenSea has not scored the
    /// token.
    #[serde(default)]
    pub rarity: Option<Rarity>,
}

impl NftDetails {
    /// The image to render: `original_image_url`, then `display_image_url`, then
    /// `image_url`.
    ///
    /// IIIF wants the largest source, and the marketplace's original is it. The
    /// same fallback the list shape uses, applied here because the single
    /// endpoint is the one that can answer for a token whose cached variants
    /// OpenSea has not filled in. A blank string is not an image.
    pub fn image(&self) -> Option<&str> {
        [
            self.original_image_url.as_deref(),
            self.display_image_url.as_deref(),
            self.image_url.as_deref(),
        ]
        .into_iter()
        .flatten()
        .find(|uri| !uri.trim().is_empty())
    }
}

/// The 200 body of `GET …/nfts/{identifier}`.
///
/// The envelope is **required**, not defaulted: a bare NFT object deserialises
/// into `NftDetails` with every optional field empty, which would report "no
/// image" for a token that has one. Requiring `nft` makes the wrong shape a
/// decode failure, and a decode failure is an upstream error, never a miss.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NftResponse {
    pub nft: NftDetails,
}

// ============================================================================
// POST /nfts/batch
// ============================================================================

/// One identifier of `POST /nfts/batch` — chain, contract, token id.
///
/// Borrowed because the caller builds a batch per page and the strings come
/// from its own rows; a batch is not a value worth owning twice.
#[derive(Debug, Clone, Serialize)]
pub struct NftIdentifier<'a> {
    pub chain: &'a str,
    pub contract_address: &'a str,
    pub token_id: &'a str,
}

/// The request body: `{"identifiers":[…]}`.
#[derive(Debug, Clone, Serialize)]
pub struct NftBatchRequest<'a> {
    pub identifiers: &'a [NftIdentifier<'a>],
}

/// The 200 body of `POST /nfts/batch`.
///
/// Tokens OpenSea does not have are **silently omitted**, so the response is a
/// subset of what was asked for and a caller must key it by identifier rather
/// than by position.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NftBatchResponse {
    pub nfts: Vec<NftDetails>,
}

// ============================================================================
// GET /listings/collection/{slug}/best
// ============================================================================

/// `GET /listings/collection/{slug}/best` — fixture `best_listings_syndicaterh.json`.
///
/// The collection's cheapest live listings, cheapest first. Modelled narrowly: what a floor
/// needs (the order, the token, the price, when it lapses), not the whole Seaport order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BestListings {
    pub listings: Vec<Listing>,
    /// The cursor for the next page; absent on the last.
    #[serde(default)]
    pub next: Option<String>,
}

/// One live listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    pub order_hash: String,
    /// OpenSea's chain slug — `"robinhood"` in the capture.
    pub chain: String,
    /// The token listed. `Option` because the capture shows it on every listing but a
    /// criteria listing would name none, and that must not fail a whole page.
    #[serde(default)]
    pub asset: Option<ListingAsset>,
    pub price: ListingPrice,
    /// `"ACTIVE"` in the capture.
    #[serde(default)]
    pub status: Option<String>,
    /// The Seaport order, kept to the one field read here: when it lapses.
    #[serde(default)]
    pub protocol_data: Option<ListingProtocolData>,
}

impl Listing {
    /// When the listing lapses, unix seconds — the order's `endTime`.
    pub fn ends_at(&self) -> Option<u64> {
        self.protocol_data
            .as_ref()?
            .parameters
            .end_time
            .as_deref()?
            .parse()
            .ok()
    }
}

/// The token a listing offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListingAsset {
    /// The token id, as a decimal string.
    pub identifier: String,
    /// The contract, lower-case hex.
    pub contract: String,
}

/// What a listing asks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListingPrice {
    pub current: ListingAmount,
}

/// An amount in a currency's smallest unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListingAmount {
    /// `"ETH"` in the capture — the chain's native coin on Robinhood.
    pub currency: String,
    pub decimals: u8,
    /// A decimal string on the wire: wei-scale.
    #[serde(with = "wasm_safe_serde::u128_required")]
    pub value: u128,
}

/// The part of the Seaport order a floor reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListingProtocolData {
    pub parameters: ListingParameters,
}

/// The order's parameters, narrowed to its end.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListingParameters {
    /// Unix seconds, as a string.
    #[serde(rename = "endTime", default)]
    pub end_time: Option<String>,
}

// ============================================================================
// GET /offers/collection/{slug}/all
// ============================================================================

/// `GET /offers/collection/{slug}/all` — fixture `offers_all_syndicaterh.json`.
///
/// Every live offer on a collection, highest first: offers on one token, on a set of traits
/// and on the whole collection, in one list. Verified 2026-12-16 against Syndicate on
/// Robinhood: 120 offers across two pages of 100 (61 on a token, 51 on the collection, 8 on
/// traits), all in WETH.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OffersPage {
    pub offers: Vec<Offer>,
    /// The cursor for the next page; absent on the last.
    #[serde(default)]
    pub next: Option<String>,
}

/// One live offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub order_hash: String,
    /// OpenSea's chain slug — `"robinhood"` in the capture.
    pub chain: String,
    /// The token an offer on one token names. A trait or collection offer carries the
    /// contract with a null `identifier`.
    #[serde(default)]
    pub asset: Option<OfferAsset>,
    /// What a trait or collection offer covers; `null` on an offer for one token.
    #[serde(default)]
    pub criteria: Option<OfferCriteria>,
    /// How many tokens the offer will still buy.
    #[serde(default)]
    pub remaining_quantity: Option<u32>,
    /// What the offer pays per token, before the fees taken from it.
    pub price_per_item: ListingAmount,
    /// `"ACTIVE"` in the capture.
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub protocol_data: Option<OfferProtocolData>,
}

/// The token an offer is for, when it is for one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferAsset {
    /// The token id, as a decimal string; null on a trait or collection offer.
    #[serde(default)]
    pub identifier: Option<String>,
    /// The contract, lower-case hex.
    pub contract: String,
}

/// What a trait or collection offer covers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferCriteria {
    /// The traits every covered token carries; null on a collection offer.
    #[serde(default)]
    pub traits: Option<Vec<OfferTrait>>,
    /// The covered token ids: `"*"` for the whole collection, otherwise a comma-separated
    /// list in which an entry may be a `first:last` range. OpenSea resolves a trait offer to
    /// its tokens here, so a reader never has to match traits itself.
    #[serde(default)]
    pub encoded_token_ids: Option<String>,
}

/// One trait a trait offer asks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferTrait {
    #[serde(rename = "type")]
    pub trait_type: String,
    pub value: String,
}

/// The Seaport order behind an offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferProtocolData {
    pub parameters: OfferParameters,
}

/// The order's parameters, narrowed to who offers, what, and the fees taken from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferParameters {
    /// The wallet the offer is from, lower-case hex.
    pub offerer: String,
    /// What the offerer gives: the payment, once, for every token the offer will buy.
    #[serde(default)]
    pub offer: Vec<SeaportItem>,
    /// What must be paid out of it: the tokens to the offerer, and the marketplace and
    /// creator fees as payment-token items.
    #[serde(default)]
    pub consideration: Vec<SeaportItem>,
    /// Unix seconds, as a string.
    #[serde(rename = "endTime", default)]
    pub end_time: Option<String>,
}

/// One Seaport offer or consideration item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeaportItem {
    /// Seaport's item type: 0 native, 1 ERC-20, 2 ERC-721, 4 ERC-721 by criteria.
    #[serde(rename = "itemType")]
    pub item_type: u8,
    pub token: String,
    #[serde(rename = "startAmount", with = "wasm_safe_serde::u128_required")]
    pub start_amount: u128,
}

impl SeaportItem {
    /// Whether this item is a payment (the native coin or an ERC-20) rather than a token.
    pub fn is_payment(&self) -> bool {
        matches!(self.item_type, 0 | 1)
    }
}

impl Offer {
    /// The wallet the offer is from, lower-case hex.
    pub fn offerer(&self) -> Option<&str> {
        Some(self.protocol_data.as_ref()?.parameters.offerer.as_str())
    }

    /// When the offer lapses, unix seconds — the order's `endTime`.
    pub fn ends_at(&self) -> Option<u64> {
        self.protocol_data
            .as_ref()?
            .parameters
            .end_time
            .as_deref()?
            .parse()
            .ok()
    }

    /// What a seller receives per token after the fees the order takes from the payment,
    /// in the payment's smallest unit.
    ///
    /// The fees are the consideration's payment items; they are stated for the whole order,
    /// so they are taken in proportion: `per_item × (1 − fees ÷ offered)`. `None` when the
    /// order is not readable that way, in which case a reader shows the gross price.
    pub fn net_per_item(&self) -> Option<u128> {
        let parameters = &self.protocol_data.as_ref()?.parameters;
        let offered: u128 = parameters
            .offer
            .iter()
            .filter(|item| item.is_payment())
            .map(|item| item.start_amount)
            .sum();
        if offered == 0 {
            return None;
        }
        let fees: u128 = parameters
            .consideration
            .iter()
            .filter(|item| item.is_payment())
            .map(|item| item.start_amount)
            .sum();
        let kept = offered.checked_sub(fees)?;
        let per_item = self.price_per_item.value;
        // per_item × kept ÷ offered without overflowing: both factors are wei-scale, so
        // divide first and add back the remainder's share.
        let whole = per_item / offered * kept;
        let part = (per_item % offered).checked_mul(kept)? / offered;
        Some(whole + part)
    }
}

// ============================================================================
// GET /events/collection/{slug}
// ============================================================================

/// The event types `/events/collection/{slug}` filters on (`event_type=`, repeatable).
///
/// Verified 2026-11-29: the API names these and refuses others (`cancel`, `order`) by
/// listing these. A listing comes back typed `order` (see [`AssetEvent::Order`]), and a mint
/// as a `transfer` with `transfer_type: "mint"` — the filter names are not the response tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    Sale,
    Transfer,
    Mint,
    Listing,
    Offer,
    TraitOffer,
    CollectionOffer,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::Sale => "sale",
            EventKind::Transfer => "transfer",
            EventKind::Mint => "mint",
            EventKind::Listing => "listing",
            EventKind::Offer => "offer",
            EventKind::TraitOffer => "trait_offer",
            EventKind::CollectionOffer => "collection_offer",
        }
    }
}

/// `GET /events/collection/{slug}` — fixtures `events_*_syndicaterh.json`. Newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionEvents {
    pub asset_events: Vec<AssetEvent>,
    /// The cursor for the next (older) page; absent on the last.
    #[serde(default)]
    pub next: Option<String>,
}

/// One event, tagged by `event_type`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event_type", rename_all = "snake_case")]
pub enum AssetEvent {
    Sale(SaleEvent),
    /// A movement, a mint or a burn — [`TransferEvent::transfer_type`] says which.
    Transfer(TransferEvent),
    /// A listing or an offer — [`OrderEvent::order_type`] says which.
    Order(OrderEvent),
    /// A type this crate does not model. Kept rather than failing the page.
    #[serde(other)]
    Other,
}

impl AssetEvent {
    /// The token the event is about, when it is about one.
    pub fn nft(&self) -> Option<&EventNft> {
        match self {
            Self::Sale(sale) => Some(&sale.nft),
            Self::Transfer(transfer) => Some(&transfer.nft),
            Self::Order(order) => order.asset.as_ref(),
            Self::Other => None,
        }
    }
}

/// A sale.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaleEvent {
    /// Unix seconds.
    pub event_timestamp: u64,
    /// The settling transaction's hash.
    #[serde(default)]
    pub transaction: Option<String>,
    /// The order taken. Empty is possible, as on the stream.
    #[serde(default)]
    pub order_hash: String,
    pub chain: String,
    pub payment: EventPayment,
    pub seller: String,
    pub buyer: String,
    #[serde(default = "one")]
    pub quantity: u64,
    pub nft: EventNft,
}

/// A movement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferEvent {
    pub event_timestamp: u64,
    #[serde(default)]
    pub transaction: Option<String>,
    pub chain: String,
    #[serde(default)]
    pub transfer_type: TransferType,
    /// On a mint this is the minter, the same as `to_address` — not the zero address the
    /// stream writes (observed 2026-11-29).
    pub from_address: String,
    pub to_address: String,
    #[serde(default = "one")]
    pub quantity: u64,
    pub nft: EventNft,
}

/// What kind of movement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferType {
    #[default]
    Transfer,
    Mint,
    Burn,
    #[serde(other)]
    Other,
}

/// A listing or an offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderEvent {
    pub event_timestamp: u64,
    pub order_hash: String,
    pub chain: String,
    pub payment: EventPayment,
    pub order_type: OrderType,
    /// When the order lapses, unix seconds.
    #[serde(default)]
    pub expiration_date: Option<u64>,
    /// The item, on an item order. Absent on a collection or trait offer.
    #[serde(default)]
    pub asset: Option<EventNft>,
    #[serde(default = "one")]
    pub quantity: u64,
    pub maker: String,
}

/// Which kind of order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderType {
    Listing,
    #[serde(other)]
    Offer,
}

/// What an event settled for or asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventPayment {
    /// In the token's smallest unit, a decimal string on the wire.
    #[serde(with = "wasm_safe_serde::u128_required")]
    pub quantity: u128,
    /// The zero address for the chain's native coin.
    pub token_address: String,
    pub decimals: u8,
    pub symbol: String,
}

/// The token an event is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventNft {
    pub identifier: String,
    pub collection: String,
    pub contract: String,
    /// The image on OpenSea's CDN; null while OpenSea has not indexed it.
    #[serde(default)]
    pub image_url: Option<String>,
    /// The image OpenSea displays, when it differs from `image_url`.
    #[serde(default)]
    pub display_image_url: Option<String>,
}

impl EventNft {
    /// The picture to show: the displayed image, else the image.
    pub fn image(&self) -> Option<&str> {
        [&self.display_image_url, &self.image_url]
            .into_iter()
            .find_map(|url| url.as_deref().filter(|url| !url.is_empty()))
    }
}

fn one() -> u64 {
    1
}

// ============================================================================
// GET /chain/{chain}/payment_token/{address}
// ============================================================================

/// `GET /chain/{chain}/payment_token/{address}` — fixtures `payment_token_{eth,weth}.json`.
/// The native coin is the zero address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaymentToken {
    pub symbol: String,
    pub address: String,
    pub chain: String,
    pub decimals: u8,
    /// One whole token in USD, as a decimal string (`"1632.78"`).
    #[serde(rename = "usdPrice")]
    pub usd_price: String,
    /// One whole token in ETH, as a decimal string.
    #[serde(rename = "ethPrice")]
    pub eth_price: String,
}

impl PaymentToken {
    /// One whole token in US cents, rounded down; `None` for a price that is not a decimal.
    pub fn usd_cents(&self) -> Option<u64> {
        let (whole, fraction) = self
            .usd_price
            .trim()
            .split_once('.')
            .unwrap_or((self.usd_price.trim(), ""));
        let whole: u64 = whole.parse().ok()?;
        let cents = match fraction.len() {
            0 => 0,
            1 => fraction.parse::<u64>().ok()? * 10,
            _ => fraction[..2].parse::<u64>().ok()?,
        };
        whole.checked_mul(100)?.checked_add(cents)
    }
}

// ============================================================================
// Errors
// ============================================================================

/// The body OpenSea sends with a refusal: `{"errors":["…"]}`.
#[derive(Debug, Deserialize)]
pub(crate) struct ApiErrorBody {
    pub errors: Vec<String>,
}
