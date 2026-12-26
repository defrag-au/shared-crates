//! Making and cancelling offers: `POST /offers/build`, `POST /offers` and the order cancel.
//!
//! An offer is a Seaport order its maker signs; these calls only carry it. The builder answers
//! the part of the order OpenSea decides — the criteria item (which tokens may fill it, as a
//! merkle root over the trait's tokens), the zone and its hash — and the caller adds the
//! payment, the fees, the times and the counter, has the wallet sign, and posts the result.
//!
//! Shapes were captured from live calls on Robinhood Chain (December 2026): the builder takes
//! `criteria.traits` as a list, and a criteria without traits is a collection offer.

use serde::{Deserialize, Serialize};

use crate::{BASE_URL, OfferTrait, OpenseaClient, OpenseaError};

/// What a new offer may be filled with: any token in the collection, or those carrying every
/// one of `traits`. (A read offer's criteria are [`crate::OfferCriteria`].)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewOfferCriteria {
    pub collection: CollectionRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traits: Option<Vec<OfferTrait>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionRef {
    pub slug: String,
}

#[derive(Serialize)]
struct BuildOfferRequest<'a> {
    offerer: &'a str,
    quantity: u32,
    criteria: &'a NewOfferCriteria,
    protocol_address: &'a str,
}

/// `POST /offers/build` — the part of an offer's order OpenSea decides.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuiltOffer {
    pub partial_parameters: PartialParameters,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartialParameters {
    /// One item: the collection, narrowed to the criteria, `startAmount` the quantity asked.
    pub consideration: Vec<BuiltItem>,
    pub zone: String,
    pub zone_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuiltItem {
    pub item_type: u8,
    pub token: String,
    pub identifier_or_criteria: String,
    pub start_amount: String,
    pub end_amount: String,
    pub recipient: String,
}

#[derive(Serialize)]
struct PostOfferRequest<'a, P: Serialize> {
    criteria: &'a NewOfferCriteria,
    protocol_data: ProtocolData<'a, P>,
    protocol_address: &'a str,
}

#[derive(Serialize)]
struct ProtocolData<'a, P: Serialize> {
    parameters: &'a P,
    signature: &'a str,
}

/// `POST /offers` — the offer as OpenSea took it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PostedOffer {
    pub order_hash: String,
}

#[derive(Serialize)]
struct PostItemOfferRequest<'a, P: Serialize> {
    parameters: &'a P,
    signature: &'a str,
    protocol_address: &'a str,
}

/// `POST /orders/{chain}/seaport/offers` — the item offer as OpenSea took it. The reference
/// puts `order_hash` at the top; the orders endpoints have also answered it under `order`, so
/// either is read.
#[derive(Deserialize)]
struct PostedItemOffer {
    #[serde(default)]
    order_hash: Option<String>,
    #[serde(default)]
    order: Option<PostedOffer>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CancelRequest<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    offerer_signature: Option<&'a str>,
}

/// On whose say-so an order is cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelBy<'a> {
    /// The maker's EIP-712 signature over the order hash, in the order's Seaport domain.
    Signature(&'a str),
    /// A wallet JWT for the maker's account with the `write:orders` scope (see
    /// [`OpenseaClient::exchange_token`]): no signature is asked for.
    Wallet(&'a str),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExchangeRequest<'a> {
    subject_token: &'a str,
    subject_token_type: &'static str,
}

/// `POST /auth/tokens/exchange` — a wallet JWT minted from a scoped token.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WalletToken {
    /// Sent as `Authorization: Bearer`. A credential: never logged.
    pub access_token: String,
    /// Its lifetime in seconds, when OpenSea says (about twelve hours).
    #[serde(default)]
    pub expires_in: Option<u64>,
    /// The scopes the scoped token was made with.
    #[serde(default)]
    pub token_scopes: Vec<String>,
}

// Hand-written so a `{:?}` in a log line cannot print the token.
impl std::fmt::Debug for WalletToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WalletToken")
            .field("access_token", &"…")
            .field("expires_in", &self.expires_in)
            .field("token_scopes", &self.token_scopes)
            .finish()
    }
}

impl OpenseaClient {
    /// `POST /offers/build` — the criteria item and zone for an offer from `offerer` on
    /// `criteria`, for `quantity` tokens, on the Seaport at `protocol_address`.
    pub async fn build_offer(
        &self,
        offerer: &str,
        quantity: u32,
        criteria: &NewOfferCriteria,
        protocol_address: &str,
    ) -> Result<BuiltOffer, OpenseaError> {
        let body = BuildOfferRequest {
            offerer,
            quantity,
            criteria,
            protocol_address,
        };
        self.post_json("/offers/build", &body).await
    }

    /// `POST /offers` — post a collection or trait offer: `parameters` is the Seaport order,
    /// `signature` its maker's signature over it.
    pub async fn post_offer<P: Serialize>(
        &self,
        criteria: &NewOfferCriteria,
        parameters: &P,
        signature: &str,
        protocol_address: &str,
    ) -> Result<PostedOffer, OpenseaError> {
        let body = PostOfferRequest {
            criteria,
            protocol_data: ProtocolData {
                parameters,
                signature,
            },
            protocol_address,
        };
        self.post_json("/offers", &body).await
    }

    /// `POST /orders/{chain}/seaport/offers` — post an item offer: an offer on one token,
    /// which the criteria endpoints do not take. `parameters` is the Seaport order (its first
    /// consideration item the token itself, as an ERC-721 with the token's id), `signature`
    /// its maker's. Live item offers on Robinhood Chain (December 2026) carry the same zone,
    /// conduit and fee items as a trait offer, a zero zone hash, and order type 2.
    pub async fn post_item_offer<P: Serialize>(
        &self,
        chain: &str,
        parameters: &P,
        signature: &str,
        protocol_address: &str,
    ) -> Result<PostedOffer, OpenseaError> {
        let body = PostItemOfferRequest {
            parameters,
            signature,
            protocol_address,
        };
        let path = format!("/orders/{chain}/seaport/offers");
        let posted: PostedItemOffer = self.post_json(&path, &body).await?;
        match posted
            .order_hash
            .or(posted.order.map(|order| order.order_hash))
        {
            Some(order_hash) => Ok(PostedOffer { order_hash }),
            None => Err(OpenseaError::Decode(serde::de::Error::custom(
                "the item offer was taken with no order hash",
            ))),
        }
    }

    /// Cancel an order without gas: OpenSea's zone stops honouring it. `by` is what
    /// authorises it: the maker's signature, or a wallet JWT for the maker's account.
    pub async fn cancel_order(
        &self,
        chain: &str,
        protocol_address: &str,
        order_hash: &str,
        by: CancelBy<'_>,
    ) -> Result<(), OpenseaError> {
        let path = format!("/orders/chain/{chain}/protocol/{protocol_address}/{order_hash}/cancel");
        let (client, offerer_signature) = match by {
            CancelBy::Signature(signature) => (self.client.clone(), Some(signature)),
            CancelBy::Wallet(jwt) => (
                self.client
                    .clone()
                    .with_header("Authorization", &format!("Bearer {jwt}")),
                None,
            ),
        };
        let body = CancelRequest { offerer_signature };
        post_with::<_, serde::de::IgnoredAny>(&client, &path, &body)
            .await
            .map(|_| ())
    }

    /// `POST /auth/tokens/exchange` — a wallet JWT for the account `scoped_token` (a personal
    /// access token) was made on, carrying that token's scopes. Needs no API key and no
    /// signature; the JWT lasts about twelve hours.
    pub async fn exchange_token(&self, scoped_token: &str) -> Result<WalletToken, OpenseaError> {
        let body = ExchangeRequest {
            subject_token: scoped_token,
            subject_token_type: "ACCESS_TOKEN",
        };
        self.post_json("/auth/tokens/exchange", &body).await
    }

    /// `POST` `body` as JSON to an `/api/v2` path, the answer decoded into `T`, with this
    /// client's error handling.
    pub async fn post_json<B: Serialize, T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, OpenseaError> {
        post_with(&self.client, path, body).await
    }
}

/// [`OpenseaClient::post_json`] through `client`: the client's own, or one carrying a
/// request's extra header.
async fn post_with<B: Serialize, T: serde::de::DeserializeOwned>(
    client: &http_client::HttpClient,
    path: &str,
    body: &B,
) -> Result<T, OpenseaError> {
    let url = format!("{BASE_URL}{path}");
    let response = client
        .request_text_with_details(http_client::HttpMethod::POST, &url, Some(body))
        .await?;
    crate::decode(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The builder's answer for a Head: Octopus offer of two on Syndicate, as captured.
    #[test]
    fn a_built_offer_decodes() {
        let body = r#"{"partialParameters":{"consideration":[{"itemType":4,"token":"0x88a85ef2c2fc428c2d22446572edf8622d6e4a96","identifierOrCriteria":"69054849693371140542456450813738125473942895467695829871636849784060141435445","startAmount":"2","endAmount":"2","recipient":"0xaef1652d49ee64f3a25236b9aafe5c61a99f0fc3"}],"zone":"0x000056f7000000ece9003ca63978907a00ffd100","zoneHash":"0x0000000000000000000000000000000000000000000000000000000000000000"},"criteria":{"collection":{"slug":"syndicaterh"},"contract":null,"trait":null,"traits":[{"type":"Head","value":"Octopus"}],"numericTraits":null},"encodedTokenIds":""}"#;
        let built: BuiltOffer = serde_json::from_str(body).unwrap();
        let item = &built.partial_parameters.consideration[0];
        assert_eq!(item.item_type, 4);
        assert_eq!(item.start_amount, "2");
        assert_eq!(
            built.partial_parameters.zone,
            "0x000056f7000000ece9003ca63978907a00ffd100"
        );
    }

    #[test]
    fn a_posted_item_offer_is_read_with_its_hash_at_the_top_or_under_order() {
        let top: PostedItemOffer =
            serde_json::from_str(r#"{"order_hash":"0xab","chain":"robinhood"}"#).unwrap();
        assert_eq!(top.order_hash.as_deref(), Some("0xab"));
        let nested: PostedItemOffer =
            serde_json::from_str(r#"{"order":{"order_hash":"0xcd","side":"bid"}}"#).unwrap();
        assert_eq!(nested.order.map(|o| o.order_hash).as_deref(), Some("0xcd"));
    }

    #[test]
    fn criteria_name_traits_only_when_there_are_some() {
        let collection = NewOfferCriteria {
            collection: CollectionRef {
                slug: "syndicaterh".into(),
            },
            traits: None,
        };
        assert_eq!(
            serde_json::to_string(&collection).unwrap(),
            r#"{"collection":{"slug":"syndicaterh"}}"#
        );
        let traits = NewOfferCriteria {
            traits: Some(vec![OfferTrait {
                trait_type: "Head".into(),
                value: "Octopus".into(),
            }]),
            ..collection
        };
        assert_eq!(
            serde_json::to_string(&traits).unwrap(),
            r#"{"collection":{"slug":"syndicaterh"},"traits":[{"type":"Head","value":"Octopus"}]}"#
        );
    }
}
