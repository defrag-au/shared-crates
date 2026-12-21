//! Typed OpenSea API v2 client.
//!
//! Requests go through [`http_client`], which selects reqwest on native and the
//! worker/gloo path on wasm32. Nothing here names a runtime, so the same client
//! compiles for a Cloudflare Worker and for a native service.
//!
//! ## The key is passed in, never read from the environment
//!
//! [`OpenseaClient::new`] writes the key into the `X-API-KEY` header. Sourcing it
//! is the caller's job — `worker_utils::secrets` in a Worker, a CLI flag in a
//! tool. This crate has no notion of an environment, which is also what lets its
//! tests run offline.
//!
//! **The key is a server-side credential.** The crate will compile for a
//! browser, because `http-client` does — but a frontend that calls OpenSea
//! directly publishes the key to every visitor. Keep the calls worker-side.
//!
//! ## Errors keep their reason
//!
//! OpenSea explains a refusal in the body — `{"errors":["Missing an API Key,
//! which is required for this request."]}` — and `http-client`'s plain `get`
//! discards it, because it calls `error_for_status` and only the status survives.
//! Every call here goes through `request_text_with_details` and branches on the
//! status itself, so [`OpenseaError::Api`] carries the sentence rather than just
//! "400".
//!
//! ## Only observed endpoints are modelled
//!
//! The types in [`types`] are copied from captured responses, one fixture per
//! endpoint per shape. Endpoints not modelled yet — offers, events, other listing views,
//! account NFTs — are reachable through the [`OpenseaClient::get_json`] escape
//! hatch with your own type, which is how a shape gets added here: capture it,
//! model it, and add the fixture.
//!
//! ## Authentication, as observed
//!
//! Without a key, `/chains`, `/collections` and `/collections/{slug}` answer on
//! this API. Pagination, `/stats`, `/chain/{chain}/contract/{address}` and the
//! NFT pages answer `401`. [`OpenseaClient::without_key`] exists for that public
//! subset — it is not a way to avoid the key for the rest.

mod accounts;
mod drops;
mod offers;
mod types;

pub use accounts::*;
pub use drops::*;
pub use offers::*;
pub use types::*;

use std::time::Duration;

use http_client::{HttpClient, HttpMethod};
use serde::de::DeserializeOwned;

/// The API root. Version is part of the path on OpenSea v2.
pub const BASE_URL: &str = "https://api.opensea.io/api/v2";

/// Anything that can go wrong talking to OpenSea.
#[derive(Debug, thiserror::Error)]
pub enum OpenseaError {
    /// The request never got a response, or the transport failed.
    #[error(transparent)]
    Http(#[from] http_client::HttpError),
    /// OpenSea answered non-2xx, other than a rate limit. `errors` is its own
    /// `{"errors":[…]}` text, so the caller sees the reason and not just a code.
    #[error("OpenSea returned {status}: {}", .errors.join("; "))]
    Api { status: u16, errors: Vec<String> },
    /// OpenSea answered 429. `retry_after_seconds` is its `retry-after` header,
    /// absent when it did not send one.
    #[error("OpenSea rate limited this request (retry-after: {retry_after_seconds:?} seconds)")]
    RateLimited { retry_after_seconds: Option<u64> },
    /// A 2xx body that did not match the modelled shape — usually a field whose
    /// type is not what the capture showed.
    #[error("could not decode the OpenSea response: {0}")]
    Decode(#[from] serde_json::Error),
}

/// An OpenSea v2 client. Cheap to clone: the underlying HTTP client is shared.
#[derive(Clone)]
pub struct OpenseaClient {
    client: HttpClient,
}

impl OpenseaClient {
    /// Authenticate with an API key, sent as `X-API-KEY`.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            client: HttpClient::new().with_header("X-API-KEY", &api_key.into()),
        }
    }

    /// No key. Only the unauthenticated subset answers — see the crate docs.
    pub fn without_key() -> Self {
        Self {
            client: HttpClient::new(),
        }
    }

    /// Bound every request, body included. Unbounded by default, which is a bad
    /// default in a Worker: `fetch` has no timeout of its own.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.client = self.client.with_timeout(timeout);
        self
    }

    /// `GET /chains` — the chains OpenSea indexes, as slugs.
    pub async fn chains(&self) -> Result<Vec<ChainInfo>, OpenseaError> {
        let list: ChainList = self.get_json("/chains").await?;
        Ok(list.chains)
    }

    /// `GET /collections?chain=…` — one page of a chain's collections.
    ///
    /// `cursor` is the `next` of the previous page, passed back unchanged; the
    /// client encodes it. `None` starts from the first page.
    pub async fn collections_page(
        &self,
        chain: &ChainSlug,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<CollectionPage, OpenseaError> {
        let mut path = format!("/collections?chain={}", encode_query_value(chain.as_str()));
        if let Some(limit) = limit {
            path.push_str(&format!("&limit={limit}"));
        }
        if let Some(cursor) = cursor {
            path.push_str(&format!("&next={}", encode_query_value(cursor)));
        }
        self.get_json(&path).await
    }

    /// `GET /collections/{slug}` — detail, including supply, fees and the
    /// currencies the collection prices in.
    pub async fn collection(&self, slug: &str) -> Result<CollectionDetails, OpenseaError> {
        self.get_json(&format!("/collections/{}", encode_query_value(slug)))
            .await
    }

    /// `GET /collections/{slug}/stats` — lifetime totals and the day/week/month
    /// buckets.
    pub async fn collection_stats(&self, slug: &str) -> Result<CollectionStats, OpenseaError> {
        self.get_json(&format!("/collections/{}/stats", encode_query_value(slug)))
            .await
    }

    /// `GET /chain/{chain}/contract/{address}` — which collection a contract
    /// belongs to, its standard, and its name.
    pub async fn contract(
        &self,
        chain: &ChainSlug,
        address: &str,
    ) -> Result<Contract, OpenseaError> {
        self.get_json(&format!(
            "/chain/{}/contract/{}",
            encode_query_value(chain.as_str()),
            encode_query_value(address)
        ))
        .await
    }

    /// `GET /chain/{chain}/contract/{address}/nfts` — one page of a contract's
    /// tokens, traits included.
    pub async fn contract_nfts_page(
        &self,
        chain: &ChainSlug,
        address: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<NftPage, OpenseaError> {
        let mut path = format!(
            "/chain/{}/contract/{}/nfts?limit={}",
            encode_query_value(chain.as_str()),
            encode_query_value(address),
            limit.unwrap_or(50)
        );
        if let Some(cursor) = cursor {
            path.push_str(&format!("&next={}", encode_query_value(cursor)));
        }
        self.get_json(&path).await
    }

    /// `GET /chain/{chain}/contract/{address}/nfts/{identifier}` — one token.
    ///
    /// Returns the `nft` object: the endpoint's `{"nft": …}` envelope is
    /// unwrapped here, the same way [`Self::chains`] unwraps its list.
    pub async fn get_nft(
        &self,
        chain: &ChainSlug,
        address: &str,
        identifier: &str,
    ) -> Result<NftDetails, OpenseaError> {
        let response: NftResponse = self
            .get_json(&nft_path(chain.as_str(), address, identifier))
            .await?;
        Ok(response.nft)
    }

    /// `GET /listings/collection/{slug}/best` — the cheapest live listings, cheapest
    /// first. `limit` defaults to 10 here; a floor check wants a handful, not a book.
    pub async fn best_listings(
        &self,
        slug: &str,
        limit: Option<u32>,
    ) -> Result<BestListings, OpenseaError> {
        self.best_listings_page(slug, limit, None).await
    }

    /// The same endpoint, one page at `cursor` — the previous page's `next`, passed back
    /// unchanged. A browse book pages until `next` is absent; a floor check reads one page.
    pub async fn best_listings_page(
        &self,
        slug: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<BestListings, OpenseaError> {
        let mut path = format!(
            "/listings/collection/{}/best?limit={}",
            encode_query_value(slug),
            limit.unwrap_or(10)
        );
        if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
            path.push_str(&format!("&next={}", encode_query_value(cursor)));
        }
        self.get_json(&path).await
    }

    /// `GET /offers/collection/{slug}/all` — one page of the collection's live offers,
    /// highest first: on one token, on traits and on the whole collection. `limit` is at
    /// most 100; `cursor` is the previous page's `next`, passed back unchanged.
    pub async fn collection_offers_page(
        &self,
        slug: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<OffersPage, OpenseaError> {
        let mut path = format!(
            "/offers/collection/{}/all?limit={}",
            encode_query_value(slug),
            limit.unwrap_or(100).min(100)
        );
        if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
            path.push_str(&format!("&next={}", encode_query_value(cursor)));
        }
        self.get_json(&path).await
    }

    /// `GET /offers/collection/{slug}/traits` — one page of the live offers on one trait,
    /// highest first. The whole of that trait's offers, however long the collection's book:
    /// what [`collection_offers_page`](Self::collection_offers_page) cannot promise once a
    /// reader stops paging it.
    pub async fn trait_offers_page(
        &self,
        slug: &str,
        trait_type: &str,
        value: &str,
        cursor: Option<&str>,
    ) -> Result<OffersPage, OpenseaError> {
        let mut path = format!(
            "/offers/collection/{}/traits?type={}&value={}&limit=100",
            encode_query_value(slug),
            encode_query_value(trait_type),
            encode_query_value(value),
        );
        if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
            path.push_str(&format!("&next={}", encode_query_value(cursor)));
        }
        self.get_json(&path).await
    }

    /// `GET /offers/collection/{slug}` — one page of the live offers on the whole
    /// collection (any token), and none on a trait or a single token.
    pub async fn collection_wide_offers_page(
        &self,
        slug: &str,
        cursor: Option<&str>,
    ) -> Result<OffersPage, OpenseaError> {
        let mut path = format!("/offers/collection/{}?limit=100", encode_query_value(slug));
        if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
            path.push_str(&format!("&next={}", encode_query_value(cursor)));
        }
        self.get_json(&path).await
    }

    /// `GET /events/collection/{slug}` — one page of events of `kinds`, newest first, after
    /// `after` (unix seconds) when given; `cursor` is the previous page's `next`.
    pub async fn collection_events(
        &self,
        slug: &str,
        kinds: &[EventKind],
        after: Option<u64>,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<CollectionEvents, OpenseaError> {
        let mut path = format!(
            "/events/collection/{}?limit={}",
            encode_query_value(slug),
            limit.unwrap_or(50)
        );
        for kind in kinds {
            path.push_str(&format!("&event_type={}", kind.as_str()));
        }
        if let Some(after) = after {
            path.push_str(&format!("&after={after}"));
        }
        if let Some(cursor) = cursor {
            path.push_str(&format!("&next={}", encode_query_value(cursor)));
        }
        self.get_json(&path).await
    }

    /// `GET /chain/{chain}/payment_token/{address}` — a currency, with its USD price. The
    /// chain's native coin is the zero address.
    pub async fn payment_token(
        &self,
        chain: &ChainSlug,
        address: &str,
    ) -> Result<PaymentToken, OpenseaError> {
        self.get_json(&format!(
            "/chain/{}/payment_token/{}",
            encode_query_value(chain.as_str()),
            encode_query_value(address)
        ))
        .await
    }

    /// `POST /nfts/batch` — up to a page of tokens in one request.
    ///
    /// The only endpoint that carries rarity for a whole page: a collection's
    /// NFT list has no `rarity` on any entry (verified in the fixture), while
    /// every `NftDetailed` here does. Tokens OpenSea does not hold are omitted
    /// from the answer, so a caller joins the result by identifier.
    pub async fn nfts_batch(
        &self,
        identifiers: &[NftIdentifier<'_>],
    ) -> Result<Vec<NftDetails>, OpenseaError> {
        let url = format!("{BASE_URL}/nfts/batch");
        let body = NftBatchRequest { identifiers };
        let response = self
            .client
            .request_text_with_details(HttpMethod::POST, &url, Some(&body))
            .await?;

        if !(200..300).contains(&response.status_code) {
            if response.status_code == 429 {
                return Err(OpenseaError::RateLimited {
                    retry_after_seconds: response.retry_after_seconds(),
                });
            }
            return Err(OpenseaError::Api {
                status: response.status_code,
                errors: parse_errors(&response.data),
            });
        }

        let batch: NftBatchResponse = serde_json::from_str(&response.data)?;
        Ok(batch.nfts)
    }

    /// The escape hatch: any `/api/v2` path, with your own type, using this
    /// client's key, timeouts and error handling.
    ///
    /// This is how an endpoint gets adopted — call it with a candidate type,
    /// confirm the shape against the live answer, then move it into [`types`]
    /// with a fixture. `path` is relative to [`BASE_URL`] and includes its own
    /// query string.
    pub async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T, OpenseaError> {
        let url = format!("{BASE_URL}{path}");
        let response = self
            .client
            .request_text_with_details::<()>(HttpMethod::GET, &url, None)
            .await?;
        decode(response)
    }
}

/// A response decoded into `T`, or the error it carries: a rate limit with its
/// `retry-after`, or OpenSea's own reasons for a refusal.
fn decode<T: DeserializeOwned>(
    response: http_client::ResponseDetails<String>,
) -> Result<T, OpenseaError> {
    if !(200..300).contains(&response.status_code) {
        if response.status_code == 429 {
            return Err(OpenseaError::RateLimited {
                retry_after_seconds: response.retry_after_seconds(),
            });
        }
        return Err(OpenseaError::Api {
            status: response.status_code,
            errors: parse_errors(&response.data),
        });
    }
    Ok(serde_json::from_str(&response.data)?)
}

/// The path of one token. Percent-encoded per segment: an ERC-1155 id is not
/// required to be numeric, and an id carrying `/` must stay one segment.
fn nft_path(chain: &str, address: &str, identifier: &str) -> String {
    format!(
        "/chain/{}/contract/{}/nfts/{}",
        encode_query_value(chain),
        encode_query_value(address),
        encode_query_value(identifier)
    )
}

/// The reason a request was refused: OpenSea's `{"errors":[…]}` when the body is
/// that shape, and the body itself when it is not — a 502 from an intermediary is
/// HTML, and losing it turns a diagnosable failure into "nonzero exit".
fn parse_errors(body: &str) -> Vec<String> {
    if body.trim().is_empty() {
        return vec!["no response body".to_owned()];
    }
    match serde_json::from_str::<ApiErrorBody>(body) {
        Ok(parsed) => parsed.errors,
        Err(_) => vec![body.chars().take(400).collect()],
    }
}

/// Percent-encode one URL segment or query value, leaving the unreserved set
/// alone.
///
/// `next` cursors are base64: the captures happen to be alphanumeric, but `+`,
/// `/` and `=` are legal in base64 and mean something else in a query string, so
/// they are encoded rather than trusted.
fn encode_query_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char);
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreserved_characters_pass_through_unchanged() {
        // The shape of a real cursor and a real contract address: nothing to encode.
        assert_eq!(
            encode_query_value("WyIyMDI2LTA5LTI2VDIzOjM4OjMyWiJd"),
            "WyIyMDI2LTA5LTI2VDIzOjM4OjMyWiJd"
        );
        assert_eq!(
            encode_query_value("0x539cdd042c2f3d93ebc5be7dfff0c79f3b4fabf0"),
            "0x539cdd042c2f3d93ebc5be7dfff0c79f3b4fabf0"
        );
        assert_eq!(encode_query_value("heritage-hood"), "heritage-hood");
    }

    #[test]
    fn base64_padding_and_plus_are_encoded() {
        // `+` would decode as a space and `=` would end the value early.
        assert_eq!(encode_query_value("a+b/c=="), "a%2Bb%2Fc%3D%3D");
    }

    #[test]
    fn an_nft_path_is_encoded_per_segment() {
        assert_eq!(
            nft_path(
                "ethereum",
                "0xf08acc2f16ddf2f5d047fcc4d39a6c528a9645af",
                "4860"
            ),
            "/chain/ethereum/contract/0xf08acc2f16ddf2f5d047fcc4d39a6c528a9645af/nfts/4860"
        );

        // A slash in an identifier must not become a path separator.
        assert_eq!(
            nft_path("base", "0xabc", "a/b+c"),
            "/chain/base/contract/0xabc/nfts/a%2Fb%2Bc"
        );
    }

    #[test]
    fn a_json_error_body_yields_its_messages() {
        let errors = parse_errors(r#"{"errors":["Missing an API Key","and another"]}"#);
        assert_eq!(errors, vec!["Missing an API Key", "and another"]);
    }

    #[test]
    fn a_non_json_error_body_is_kept_as_text() {
        assert_eq!(parse_errors("<html>502</html>"), vec!["<html>502</html>"]);
    }

    #[test]
    fn an_empty_error_body_says_so() {
        assert_eq!(parse_errors("   "), vec!["no response body"]);
    }
}
