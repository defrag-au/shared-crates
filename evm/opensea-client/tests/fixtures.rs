//! Parsing tests over captured OpenSea responses.
//!
//! Each fixture under `tests/fixtures/` is the **verbatim body** of one live
//! request, captured from `api.opensea.io`: the original set on 2026-09-27, and
//! `collections_robinhood_page_20261018.json` and `nft_sentience_4860.json` on
//! 2026-10-18. They are promoted to files without editing. These tests therefore
//! assert the API's shape as it really answered, offline and deterministically —
//! no key, no network, nothing to flake.
//!
//! What they cannot tell you is whether OpenSea still answers that way. That is
//! `tests/live.rs`, behind the `live` feature.

use opensea_client::{
    AssetEvent, BestListings, ChainInfo, ChainSlug, CollectionDetails, CollectionEvents,
    CollectionPage, CollectionStats, Contract, NftBatchResponse, NftPage, NftResponse, OffersPage,
    OpenseaClient, OrderType, PaymentToken, TransferType,
};

const CHAINS: &str = include_str!("fixtures/chains.json");
const COLLECTIONS_PAGE: &str = include_str!("fixtures/collections_robinhood_page.json");
const COLLECTIONS_PAGE_20261018: &str =
    include_str!("fixtures/collections_robinhood_page_20261018.json");
const NFT_SENTIENCE: &str = include_str!("fixtures/nft_sentience_4860.json");
const COLLECTION: &str = include_str!("fixtures/collection_heritage_hood.json");
const COLLECTION_STATS: &str = include_str!("fixtures/collection_heritage_hood_stats.json");
const CONTRACT: &str = include_str!("fixtures/contract_stonkbrokers.json");
const NFTS_PAGE: &str = include_str!("fixtures/contract_stonkbrokers_nfts_page.json");
/// Captured 2026-11-29, `?limit=3`.
const BEST_LISTINGS: &str = include_str!("fixtures/best_listings_syndicaterh.json");
/// Captured 2026-12-16 from `/offers/collection/syndicaterh/all?limit=100` (two pages), then
/// cut to four offers — one on a token, one on the collection, one on a trait, and a trait
/// offer for five — with each order's `signature` removed. Every other field is verbatim.
const OFFERS_ALL: &str = include_str!("fixtures/offers_all_syndicaterh.json");
/// Captured 2026-11-29: `?event_type=sale&limit=1`, `?event_type=mint&limit=1`, and
/// `?event_type=sale&event_type=transfer&event_type=listing&after=…&limit=6`.
const EVENTS_SALE: &str = include_str!("fixtures/events_sale_syndicaterh.json");
const EVENTS_MINT: &str = include_str!("fixtures/events_mint_syndicaterh.json");
const EVENTS_MIXED: &str = include_str!("fixtures/events_mixed_syndicaterh.json");
/// Captured 2026-11-29: Robinhood Chain's ETH (the zero address) and WETH.
const PAYMENT_ETH: &str = include_str!("fixtures/payment_token_eth.json");
const PAYMENT_WETH: &str = include_str!("fixtures/payment_token_weth.json");

/// `/collections?chain=…` returns the bare array inside a named envelope, and
/// `chains()` is the only method that unwraps one; the rest are one-to-one with
/// their body. This is that envelope.
#[derive(serde::Deserialize)]
struct ChainEnvelope {
    chains: Vec<ChainInfo>,
}

#[test]
fn chains_parse_and_robinhood_is_named() {
    let envelope: ChainEnvelope = serde_json::from_str(CHAINS).expect("chains.json should parse");

    // The capture carries thirty chains; the count pins the fixture against
    // accidental truncation rather than asserting anything about OpenSea today.
    assert_eq!(envelope.chains.len(), 30);

    let robinhood = envelope
        .chains
        .iter()
        .find(|chain| chain.chain.as_str() == "robinhood")
        .expect("robinhood should be one of the captured chains");
    assert_eq!(robinhood.name, "Robinhood Chain");
    assert_eq!(robinhood.symbol, "ETH");
    assert!(robinhood.supports_swaps);
    assert_eq!(robinhood.block_explorer_url, "https://robin.etherscan.io");

    // A `false` in the capture, so the bool is parsed rather than defaulted.
    let sei = envelope
        .chains
        .iter()
        .find(|chain| chain.chain.as_str() == "sei")
        .expect("sei should be one of the captured chains");
    assert!(!sei.supports_swaps);
}

#[test]
fn chain_slug_is_the_bare_string_on_the_wire() {
    let slug: ChainSlug = serde_json::from_str("\"robinhood\"").expect("a slug should parse");
    assert_eq!(slug, ChainSlug::new("robinhood"));
    assert_eq!(slug.to_string(), "robinhood");

    // The shape a derived nested enum would have written. If this ever parses,
    // the wire form has regressed to something that no longer matches
    // `"chain": "robinhood"`.
    assert!(serde_json::from_str::<ChainSlug>("{\"Robinhood\":null}").is_err());
}

#[test]
fn a_partially_indexed_collection_reports_a_null_description() {
    // The September capture has `"description": ""` on every entry. On
    // 2026-10-18 the live API returned `null` for a collection it had only
    // partially indexed, which failed the whole page while `description` was a
    // `String`. The field is `Option` for that reason.
    let page: CollectionPage =
        serde_json::from_str(COLLECTIONS_PAGE_20261018).expect("the October page should parse");

    let partially_indexed = page
        .collections
        .iter()
        .find(|collection| collection.collection == "future-hookscribe-by-virtuals")
        .expect("the captured page carries the partially indexed collection");

    assert_eq!(partially_indexed.description, None);
    assert_eq!(partially_indexed.image_url, None);
    assert!(!partially_indexed.contracts.is_empty());
}

#[test]
fn a_collections_page_carries_its_next_cursor() {
    let page: CollectionPage =
        serde_json::from_str(COLLECTIONS_PAGE).expect("the page should parse");

    assert_eq!(page.collections.len(), 3);
    assert_eq!(page.collections[0].collection, "the-duck-hoood");

    // The third entry is the one also captured in detail, and it has no twitter
    // handle while its neighbours do — so `Option` is doing real work here.
    let heritage = &page.collections[2];
    assert_eq!(heritage.name, "Heritage Hood");
    assert_eq!(heritage.twitter_username, None);
    assert_eq!(
        page.collections[0].twitter_username.as_deref(),
        Some("KenzoA283019")
    );

    // `banner_image_url` is null on a list entry and a URL in the detail
    // response; `image_url` is populated on both.
    assert_eq!(heritage.banner_image_url, None);
    assert!(heritage.image_url.is_some());

    let cursor = page
        .next
        .expect("a three-item page should offer a next cursor");
    assert!(!cursor.is_empty());
}

#[test]
fn collection_detail_carries_what_the_list_does_not() {
    let detail: CollectionDetails =
        serde_json::from_str(COLLECTION).expect("the collection should parse");

    assert_eq!(detail.summary.collection, "heritage-hood");
    assert_eq!(detail.total_supply, 3306);
    assert_eq!(detail.unique_item_count, 3306);
    assert_eq!(detail.created_date, "2026-09-26");

    assert_eq!(detail.editors.len(), 1);
    assert_eq!(detail.fees.len(), 1);
    assert_eq!(detail.fees[0].fee, 1.0);
    assert!(detail.fees[0].required);

    let listing = &detail.pricing_currencies.listing_currency;
    assert_eq!(listing.symbol, "USDG");
    assert_eq!(listing.decimals, 6);
    // Prices stay text, exactly as sent — including the trailing zeros a float
    // would have dropped.
    assert_eq!(listing.usd_price, "0.999948");
    assert_eq!(detail.pricing_currencies.offer_currency, *listing);

    assert_eq!(
        detail.summary.contracts[0].address,
        "0xbe269fd5a147ca1601bb91ecf86967bee4a02c36"
    );
}

#[test]
fn the_shared_summary_agrees_with_the_detail_response_except_the_banner() {
    // `CollectionDetails` flattens `CollectionSummary`, so the overlap is the
    // part worth checking: the same collection captured by two endpoints must
    // produce equal values for every field they share.
    let page: CollectionPage =
        serde_json::from_str(COLLECTIONS_PAGE).expect("the page should parse");
    let detail: CollectionDetails =
        serde_json::from_str(COLLECTION).expect("the collection should parse");

    let from_list = page
        .collections
        .iter()
        .find(|collection| collection.collection == detail.summary.collection)
        .expect("heritage-hood is in both captures");

    // Exactly one field differs, and it is a property of the API rather than of
    // this parse: the list leaves the banner null and the detail populates it.
    // Asserting the difference rather than ignoring the field keeps the equality
    // below exhaustive — a second divergence would fail it.
    assert_eq!(from_list.banner_image_url, None);
    assert!(detail.summary.banner_image_url.is_some());

    let mut expected = detail.summary.clone();
    expected.banner_image_url = None;
    assert_eq!(*from_list, expected);
}

#[test]
fn stats_parse_into_a_total_and_three_intervals() {
    let stats: CollectionStats =
        serde_json::from_str(COLLECTION_STATS).expect("the stats should parse");

    assert_eq!(stats.total.sales, 3306);
    assert_eq!(stats.total.num_owners, 669);
    assert_eq!(stats.total.volume, 0.0);
    assert_eq!(stats.total.volume_symbol, "ETH");

    // Note the floor is priced in a different currency from the volume: the
    // USDG floor is what a buyer pays today, the ETH volume is what has traded.
    assert_eq!(stats.total.floor_price, Some(0.15));
    assert_eq!(stats.total.floor_price_symbol, "USDG");

    let intervals: Vec<&str> = stats
        .intervals
        .iter()
        .map(|interval| interval.interval.as_str())
        .collect();
    assert_eq!(intervals, vec!["one_day", "seven_day", "thirty_day"]);
}

#[test]
fn a_contract_names_its_collection_and_standard() {
    let contract: Contract = serde_json::from_str(CONTRACT).expect("the contract should parse");

    assert_eq!(
        contract.address,
        "0x539cdd042c2f3d93ebc5be7dfff0c79f3b4fabf0"
    );
    assert_eq!(contract.chain, ChainSlug::new(ChainSlug::ROBINHOOD));
    assert_eq!(contract.contract_standard, "erc721");
    assert_eq!(contract.name.as_deref(), Some("StonkBrokers"));

    // The collection slug here is *not* the slug in the OpenSea URL, which is
    // exactly why the two are separate fields rather than one.
    assert_eq!(contract.collection, "stonkbrokers-434284142");
}

#[test]
fn an_nfts_page_parses_tokens_and_their_traits() {
    let page: NftPage = serde_json::from_str(NFTS_PAGE).expect("the nfts page should parse");

    assert_eq!(page.nfts.len(), 2);

    let broker = &page.nfts[0];
    assert_eq!(broker.identifier, "1672");
    assert_eq!(broker.token_standard, "erc721");
    assert_eq!(broker.name.as_deref(), Some("Stonk Broker #1672"));
    assert_eq!(broker.traits.len(), 12);

    let wallet = broker
        .traits
        .iter()
        .find(|trait_| trait_.trait_type == "Wallet Address")
        .expect("a broker carries its token-bound wallet as a trait");
    assert_eq!(wallet.value, "0xf9facb7bbbe1232dd8013d3e67fbc4e993f8ae9d");

    // Both are null for every token in the capture, and modelled as `Option`
    // because of it.
    assert_eq!(broker.estimated_value_usd, None);
    assert_eq!(broker.decimals, None);

    assert!(page.next.is_some());
}

#[test]
fn a_captured_single_nft_parses_and_prefers_its_ipfs_original() {
    let response: NftResponse =
        serde_json::from_str(NFT_SENTIENCE).expect("the Sentience capture should parse");
    let nft = &response.nft;

    assert_eq!(nft.identifier, "4860");
    assert_eq!(nft.token_standard, "erc721");
    assert_eq!(nft.name.as_deref(), Some("Amsden Taylor"));

    // Three URLs, and the preference picks the original — the IPFS source the
    // IIIF worker fetches, not the marketplace's resized JPEG.
    assert_eq!(
        nft.image(),
        Some("ipfs://bafybeiczgve33eflcmnqch74o5aobheaxodgboimqxxaqni674paxhhb4a/4860.jpg")
    );
    assert!(
        nft.image_url
            .as_deref()
            .is_some_and(|url| url.contains("seadn.io"))
    );
    assert!(nft.display_image_url.is_some());
}

#[test]
fn the_single_nft_capture_names_the_scheme_that_ranked_it() {
    // The batch endpoint is the only way to read a whole page's rarity, and the
    // block is the same one the single-NFT capture carries. Pinned here so a
    // change to the shape fails offline: `openrarity 1.0`, rank 4,866.
    let response: NftResponse =
        serde_json::from_str(NFT_SENTIENCE).expect("the Sentience capture should parse");
    let rarity = response
        .nft
        .rarity
        .as_ref()
        .expect("the capture carries a rarity block");

    assert_eq!(rarity.strategy_id, "openrarity");
    assert_eq!(rarity.strategy_version, "1.0");
    assert_eq!(rarity.rank, Some(4866));
}

#[test]
fn a_batch_response_is_the_detailed_nft_inside_a_nfts_envelope() {
    // No batch capture exists yet, so the envelope is exercised over the real
    // captured body: `POST /nfts/batch` answers `{"nfts":[NftDetailed…]}` and an
    // `NftDetailed` is the single endpoint's object. A caller joins by
    // identifier — OpenSea silently omits tokens it does not hold — so the test
    // also pins that an omitted token is simply absent.
    let response: NftResponse =
        serde_json::from_str(NFT_SENTIENCE).expect("the Sentience capture should parse");
    let nft = serde_json::to_string(&response.nft).expect("the NFT serialises");
    let body = format!("{{\"nfts\":[{nft}]}}");

    let batch: NftBatchResponse = serde_json::from_str(&body).expect("the batch envelope parses");

    assert_eq!(batch.nfts.len(), 1);
    assert_eq!(batch.nfts[0].identifier, "4860");
    assert_eq!(
        batch.nfts[0]
            .rarity
            .as_ref()
            .map(|r| r.strategy_id.as_str()),
        Some("openrarity")
    );
}

#[test]
fn a_bare_nft_object_is_not_a_single_nft_response() {
    // The failure this pins: a bare object deserialises into `NftDetails` with
    // every optional field empty, which reads as "the token states no image"
    // for a token that has one. The envelope is required, so the wrong shape is
    // a decode failure — and a decode failure is upstream, never a miss.
    let response: NftResponse =
        serde_json::from_str(NFT_SENTIENCE).expect("the Sentience capture should parse");
    let bare = serde_json::to_string(&response.nft).expect("the NFT serialises");

    assert!(serde_json::from_str::<NftResponse>(&bare).is_err());
}

#[test]
fn null_image_fields_are_not_an_error() {
    // The detail schema is `["string", "null"]` for every image field. These
    // required fields are the captured token's own values; only the image
    // fields are nulled, so the test asserts null handling rather than a shape.
    let response: NftResponse = serde_json::from_str(
        r#"{"nft":{
            "identifier":"1672",
            "collection":"stonkbrokers-434284142",
            "contract":"0x539cdd042c2f3d93ebc5be7dfff0c79f3b4fabf0",
            "token_standard":"erc721",
            "image_url":null,
            "display_image_url":null,
            "original_image_url":null,
            "opensea_url":"https://opensea.io/assets/robinhood/0x539cdd042c2f3d93ebc5be7dfff0c79f3b4fabf0/1672",
            "updated_at":"2026-09-26T23:54:57.810195",
            "is_disabled":false,
            "is_nsfw":false
        }}"#,
    )
    .expect("explicit nulls should parse");

    assert_eq!(response.nft.image(), None);
}

#[test]
fn best_listings_parse_cheapest_first_with_token_price_and_end() {
    let page: BestListings =
        serde_json::from_str(BEST_LISTINGS).expect("best_listings_syndicaterh.json should parse");

    assert_eq!(page.listings.len(), 3);
    assert!(page.next.is_some());
    let cheapest = &page.listings[0];
    assert_eq!(
        cheapest.order_hash,
        "0x2513cf17008cb85b9cf6d815c326983e7916208b9f9cdc761dcfe21c1f2c8494"
    );
    assert_eq!(cheapest.chain, "robinhood");
    let asset = cheapest
        .asset
        .as_ref()
        .expect("an item listing names its token");
    assert_eq!(asset.identifier, "1947");
    assert_eq!(asset.contract, "0x88a85ef2c2fc428c2d22446572edf8622d6e4a96");
    assert_eq!(cheapest.price.current.currency, "ETH");
    assert_eq!(cheapest.price.current.decimals, 18);
    assert_eq!(cheapest.price.current.value, 53_900_000_000_000_000);
    assert_eq!(cheapest.ends_at(), Some(1_803_720_658));
    assert_eq!(cheapest.status.as_deref(), Some("ACTIVE"));

    // Cheapest first, which is what lets a floor read the head of the page.
    let prices: Vec<u128> = page
        .listings
        .iter()
        .map(|listing| listing.price.current.value)
        .collect();
    assert!(
        prices.windows(2).all(|pair| pair[0] <= pair[1]),
        "{prices:?}"
    );
}

#[test]
fn offers_parse_on_a_token_on_traits_and_on_the_collection() {
    let page: OffersPage =
        serde_json::from_str(OFFERS_ALL).expect("offers_all_syndicaterh.json should parse");
    assert_eq!(page.offers.len(), 4);
    assert!(page.next.is_some());

    let on_token = &page.offers[0];
    assert!(on_token.criteria.is_none());
    assert_eq!(
        on_token
            .asset
            .as_ref()
            .and_then(|asset| asset.identifier.as_deref()),
        Some("1841")
    );
    assert_eq!(
        on_token.offerer(),
        Some("0x72762dd1e5dd6514b8f1117ba0ab83525817163d")
    );
    assert_eq!(on_token.price_per_item.currency, "WETH");
    assert_eq!(on_token.price_per_item.value, 250_000_000_000_000_000);
    assert_eq!(on_token.ends_at(), Some(1_797_917_118));
    // 1% to OpenSea and 10% to the creator, out of 0.25.
    assert_eq!(on_token.net_per_item(), Some(222_500_000_000_000_000));

    let on_collection = &page.offers[1];
    let criteria = on_collection.criteria.as_ref().expect("criteria");
    assert!(criteria.traits.is_none());
    assert_eq!(criteria.encoded_token_ids.as_deref(), Some("*"));
    assert!(
        on_collection
            .asset
            .as_ref()
            .is_some_and(|asset| asset.identifier.is_none())
    );

    let on_trait = &page.offers[2];
    let traits = on_trait
        .criteria
        .as_ref()
        .and_then(|criteria| criteria.traits.as_ref())
        .expect("a trait offer names its traits");
    assert_eq!(traits[0].trait_type, "Class");
    assert_eq!(traits[0].value, "King");

    // An offer for five states its payment and fees for all five; the net is still per token.
    let for_five = &page.offers[3];
    assert_eq!(for_five.remaining_quantity, Some(5));
    assert_eq!(for_five.price_per_item.value, 35_000_000_000_000_000);
    assert_eq!(for_five.net_per_item(), Some(31_150_000_000_000_000));
    assert!(
        for_five
            .criteria
            .as_ref()
            .and_then(|criteria| criteria.encoded_token_ids.as_deref())
            .is_some_and(|ids| ids.starts_with("2:4,"))
    );
}

#[test]
fn a_sale_event_parses_with_its_order_price_and_parties() {
    let page: CollectionEvents = serde_json::from_str(EVENTS_SALE).unwrap();
    let [AssetEvent::Sale(sale)] = page.asset_events.as_slice() else {
        panic!("one sale: {:?}", page.asset_events);
    };
    assert_eq!(sale.event_timestamp, 1_795_946_805);
    assert_eq!(
        sale.transaction.as_deref(),
        Some("0x5a5bae18c0d8098e8f1fb9eb828962b87f6d64c62bf8dd306152d9694a83aaf4")
    );
    assert_eq!(
        sale.order_hash,
        "0xaa412c1ffd6708af6ee966c933c10359052b21ee3400715cc665a30b6afaaee9"
    );
    assert_eq!(sale.payment.quantity, 45_500_000_000_000_000);
    assert_eq!(sale.payment.symbol, "WETH");
    assert_eq!(sale.seller, "0x9651ffeced95a4b56b245f981bbac3223e561eb1");
    assert_eq!(sale.buyer, "0x8288cdb5ff03bba28064e385f43f2faab3ffcbe1");
    assert_eq!(sale.nft.identifier, "515");
    assert_eq!(
        sale.nft.image(),
        Some(
            "https://i2c.seadn.io/robinhood/0x88a85ef2c2fc428c2d22446572edf8622d6e4a96/4a1276460690b811e5de27a9ff65c2/ca4a1276460690b811e5de27a9ff65c2.png"
        )
    );
    assert!(page.next.is_some());
}

#[test]
fn a_mint_is_a_transfer_from_the_minter_not_the_zero_address() {
    let page: CollectionEvents = serde_json::from_str(EVENTS_MINT).unwrap();
    let [AssetEvent::Transfer(mint)] = page.asset_events.as_slice() else {
        panic!("one transfer: {:?}", page.asset_events);
    };
    assert_eq!(mint.transfer_type, TransferType::Mint);
    // Observed: the minter on both sides. A translator must not read this as a movement.
    assert_eq!(mint.from_address, mint.to_address);
    assert_eq!(mint.nft.identifier, "1959");
}

#[test]
fn a_mixed_page_reads_listings_and_transfers_in_order() {
    let page: CollectionEvents = serde_json::from_str(EVENTS_MIXED).unwrap();
    let kinds: Vec<&str> = page
        .asset_events
        .iter()
        .map(|event| match event {
            AssetEvent::Sale(_) => "sale",
            AssetEvent::Transfer(_) => "transfer",
            AssetEvent::Order(order) if order.order_type == OrderType::Listing => "listing",
            AssetEvent::Order(_) => "offer",
            AssetEvent::Other => "other",
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "listing", "listing", "listing", "transfer", "listing", "listing"
        ]
    );
    let AssetEvent::Order(listing) = &page.asset_events[0] else {
        panic!();
    };
    assert_eq!(listing.payment.quantity, 52_780_000_000_000_000);
    assert_eq!(listing.expiration_date, Some(1_803_730_248));
    assert_eq!(listing.asset.as_ref().unwrap().identifier, "1839");
    assert_eq!(listing.maker, "0xc9866f2134db07f4f827dd73811e8bcd7cad5e49");
    // Newest first.
    let times: Vec<u64> = page
        .asset_events
        .iter()
        .filter_map(|event| match event {
            AssetEvent::Order(order) => Some(order.event_timestamp),
            AssetEvent::Transfer(transfer) => Some(transfer.event_timestamp),
            _ => None,
        })
        .collect();
    assert!(times.windows(2).all(|pair| pair[0] >= pair[1]), "{times:?}");
}

#[test]
fn an_event_type_this_crate_does_not_model_is_kept_not_fatal() {
    let page: CollectionEvents = serde_json::from_str(
        r#"{"asset_events":[{"event_type":"trait_offer","whatever":1}],"next":null}"#,
    )
    .unwrap();
    assert_eq!(page.asset_events, vec![AssetEvent::Other]);
}

#[test]
fn a_payment_token_reads_its_usd_price_in_cents() {
    let eth: PaymentToken = serde_json::from_str(PAYMENT_ETH).unwrap();
    let weth: PaymentToken = serde_json::from_str(PAYMENT_WETH).unwrap();
    assert_eq!(eth.symbol, "ETH");
    assert_eq!(eth.address, "0x0000000000000000000000000000000000000000");
    assert_eq!(eth.usd_cents(), Some(163_278));
    assert_eq!(weth.usd_cents(), Some(163_381));
    let mut odd = eth.clone();
    for (price, cents) in [
        ("1632", Some(163_200)),
        ("1632.7", Some(163_270)),
        ("0.0049", Some(0)),
    ] {
        odd.usd_price = price.to_string();
        assert_eq!(odd.usd_cents(), cents, "{price}");
    }
    odd.usd_price = "n/a".to_string();
    assert_eq!(odd.usd_cents(), None);
}

#[test]
fn an_empty_book_is_an_empty_page() {
    let page: BestListings = serde_json::from_str(r#"{"listings":[],"next":null}"#).unwrap();
    assert!(page.listings.is_empty());
    assert!(page.next.is_none());
}

#[test]
fn a_public_client_can_be_built_without_a_key() {
    // Compile-and-construct only: no request is made, so no network is touched.
    let _ = OpenseaClient::without_key();
    let _ = OpenseaClient::new("not-a-real-key");
}
