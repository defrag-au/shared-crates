//! Creator Studio drops: reading a drop and its saved items, uploading item
//! media, and replacing one item.
//!
//! These calls act for a wallet, not just a key. They need an access token
//! with the `write:drops` scope as well as the API key: exchange a scoped
//! token (a personal access token made under OpenSea's Settings → Developer)
//! with [`OpenseaClient::exchange_scoped_token`], then call
//! [`OpenseaClient::with_access_token`].
//!
//! Who may do what is OpenSea's call, and only partly documented: publishing
//! must be sent from the contract's on-chain owner, while which wallets may
//! edit items is not stated. A refusal comes back as [`OpenseaError::Api`]
//! with OpenSea's reason.
//!
//! The wire types are taken from OpenSea's published API reference (the
//! OpenAPI schema on docs.opensea.io), not yet from captured responses; the
//! crate's other types are captures. Fields are kept to the ones a caller
//! here uses.

use std::collections::BTreeMap;

use http_client::{HttpClient, HttpMethod};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{encode_query_value, parse_errors, OpenseaClient, OpenseaError, BASE_URL};

/// `POST /auth/tokens/exchange` request.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TokenExchangeRequest<'a> {
    subject_token: &'a str,
    subject_token_type: &'static str,
}

/// A short-lived access token, from [`OpenseaClient::exchange_scoped_token`].
/// Sent as `Authorization: Bearer`; never log it.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessToken {
    pub access_token: String,
    /// Lifetime in seconds, when OpenSea reports one.
    pub expires_in: Option<i64>,
    /// Space-delimited scopes on the minted token, when present.
    pub scope: Option<String>,
}

impl std::fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccessToken")
            .field("access_token", &"<redacted>")
            .field("expires_in", &self.expires_in)
            .field("scope", &self.scope)
            .finish()
    }
}

/// `GET /drops/{slug}`: a published drop.
#[derive(Debug, Clone, Deserialize)]
pub struct DropDetails {
    pub chain: String,
    pub collection_slug: String,
    pub contract_address: String,
    pub drop_type: String,
    pub is_minting: bool,
    pub max_supply: Option<String>,
    pub total_supply: Option<String>,
    pub stages: Vec<DropStage>,
}

/// One mint stage of a drop.
#[derive(Debug, Clone, Deserialize)]
pub struct DropStage {
    pub uuid: String,
    pub stage_type: String,
    pub label: Option<String>,
    pub start_time: String,
    pub end_time: String,
    /// Wei, as a decimal string.
    pub price: Option<String>,
    pub max_per_wallet: String,
}

/// `GET /drops/{slug}/items`: one page of the items saved to a drop.
#[derive(Debug, Clone, Deserialize)]
pub struct DropItemPage {
    pub items: Vec<DropItem>,
    /// The cursor for the next page; `None` on the last.
    pub next: Option<String>,
}

/// An item saved to a drop.
#[derive(Debug, Clone, Deserialize)]
pub struct DropItem {
    pub token_id: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub external_url: Option<String>,
    pub image_url: String,
    pub animation_url: Option<String>,
    /// The reference to this item's stored image, which an update sends back
    /// to keep it.
    pub media_token: String,
    pub attributes: Vec<DropItemAttribute>,
}

/// One trait of a drop item, as the item list returns it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DropItemAttribute {
    #[serde(rename = "traitType")]
    pub trait_type: String,
    pub value: String,
}

/// `POST /drops/{slug}/items/media` request.
#[derive(Debug, Serialize)]
struct UploadMediaRequest<'a> {
    filenames: &'a [&'a str],
}

/// Where to put one file, and the token to use for it afterwards. The URL and
/// the fields are short-lived credentials: never log them.
#[derive(Clone, Deserialize)]
pub struct UploadContext {
    method: String,
    url: String,
    fields: BTreeMap<String, String>,
    /// The file's reference for the next OpenSea call, valid once storage has
    /// accepted the bytes.
    pub token: String,
}

impl std::fmt::Debug for UploadContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UploadContext")
            .field("method", &self.method)
            .field("url", &"<redacted>")
            .field("fields", &self.fields.keys().collect::<Vec<_>>())
            .field("token", &self.token)
            .finish()
    }
}

/// `PATCH /drops/{slug}/items/{token_id}` request: the whole item as it
/// should be. `media_token` and `name` are required; an omitted
/// `animation_url` leaves the stored one alone.
#[derive(Debug, Clone, Serialize)]
pub struct UpdateDropItem {
    pub media_token: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub animation_url: Option<String>,
    pub traits: Vec<DropItemTrait>,
}

/// One trait in an item update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DropItemTrait {
    pub trait_type: String,
    pub value: String,
}

impl UpdateDropItem {
    /// `item` as it stands, with its animation set to `animation_url` (its
    /// image kept: the stored `media_token` is sent back).
    pub fn with_animation(item: &DropItem, animation_url: impl Into<String>) -> Self {
        Self {
            animation_url: Some(animation_url.into()),
            ..Self::with_new_image(item, item.media_token.clone())
        }
    }

    /// `item` as it stands, with its image replaced by `media_token`.
    pub fn with_new_image(item: &DropItem, media_token: impl Into<String>) -> Self {
        Self {
            media_token: media_token.into(),
            name: item.name.clone().unwrap_or_default(),
            description: item.description.clone(),
            external_url: item.external_url.clone(),
            animation_url: None,
            traits: item
                .attributes
                .iter()
                .map(|attribute| DropItemTrait {
                    trait_type: attribute.trait_type.clone(),
                    value: attribute.value.clone(),
                })
                .collect(),
        }
    }
}

impl OpenseaClient {
    /// `POST /auth/tokens/exchange`: a scoped token for a short-lived access
    /// token. OpenSea answers every unusable scoped token with the same 403.
    pub async fn exchange_scoped_token(
        &self,
        scoped_token: &str,
    ) -> Result<AccessToken, OpenseaError> {
        self.send_json(
            HttpMethod::POST,
            "/auth/tokens/exchange",
            Some(&TokenExchangeRequest {
                subject_token: scoped_token,
                subject_token_type: "ACCESS_TOKEN",
            }),
        )
        .await
    }

    /// This client, acting for the wallet `token` belongs to.
    pub fn with_access_token(mut self, token: &AccessToken) -> Self {
        self.client = self
            .client
            .with_header("Authorization", &format!("Bearer {}", token.access_token));
        self
    }

    /// `GET /drops/{slug}`: a published drop, its supply and stages.
    pub async fn drop_details(&self, slug: &str) -> Result<DropDetails, OpenseaError> {
        self.get_json(&format!("/drops/{}", encode_query_value(slug)))
            .await
    }

    /// `GET /drops/{slug}/items`: one page of the drop's saved items, drafts
    /// included. Owner or editor only. `limit` is 1–100.
    pub async fn drop_items_page(
        &self,
        slug: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<DropItemPage, OpenseaError> {
        let mut path = format!(
            "/drops/{}/items?limit={}",
            encode_query_value(slug),
            limit.unwrap_or(100)
        );
        if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
            path.push_str(&format!("&next={}", encode_query_value(cursor)));
        }
        self.get_json(&path).await
    }

    /// Every saved item of the drop, page by page.
    pub async fn drop_items(&self, slug: &str) -> Result<Vec<DropItem>, OpenseaError> {
        let mut items = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = self
                .drop_items_page(slug, Some(100), cursor.as_deref())
                .await?;
            items.extend(page.items);
            match page.next.filter(|next| !next.is_empty()) {
                Some(next) => cursor = Some(next),
                None => return Ok(items),
            }
        }
    }

    /// `POST /drops/{slug}/items/media`: one upload context per file name
    /// (1–50 of them). Upload each with [`Self::upload_to_storage`].
    pub async fn drop_media_uploads(
        &self,
        slug: &str,
        filenames: &[&str],
    ) -> Result<Vec<UploadContext>, OpenseaError> {
        self.send_json(
            HttpMethod::POST,
            &format!("/drops/{}/items/media", encode_query_value(slug)),
            Some(&UploadMediaRequest { filenames }),
        )
        .await
    }

    /// Put `bytes` where `context` says. Storage is not OpenSea's API: it gets
    /// none of this client's headers, only the signed fields, then the file.
    pub async fn upload_to_storage(
        &self,
        context: &UploadContext,
        file_name: &str,
        bytes: &[u8],
    ) -> Result<(), OpenseaError> {
        if context.method != "POST" {
            return Err(OpenseaError::Api {
                status: 0,
                errors: vec![format!(
                    "upload method {} is not supported (only POST)",
                    context.method
                )],
            });
        }
        let mut form = Multipart::default();
        for (name, value) in &context.fields {
            form.text(name, value);
        }
        form.file("file", file_name, bytes);
        let (content_type, body) = form.finish();
        let response = HttpClient::new()
            .post_bytes(&context.url, &content_type, &body)
            .await?;
        if !(200..300).contains(&response.status_code) {
            // Storage's own error page: kept short, and it names no credential
            // of ours (the signed fields went in the request, not the answer).
            return Err(OpenseaError::Api {
                status: response.status_code,
                errors: vec![response.body.chars().take(400).collect()],
            });
        }
        Ok(())
    }

    /// `PATCH /drops/{slug}/items/{token_id}`. On a revealed SeaDrop drop
    /// OpenSea rebuilds the metadata on IPFS and saves the new base URI to the
    /// draft; nothing changes on chain until the owner publishes.
    pub async fn update_drop_item(
        &self,
        slug: &str,
        token_id: &str,
        update: &UpdateDropItem,
    ) -> Result<DropItem, OpenseaError> {
        self.send_json(
            HttpMethod::PATCH,
            &format!(
                "/drops/{}/items/{}",
                encode_query_value(slug),
                encode_query_value(token_id)
            ),
            Some(update),
        )
        .await
    }

    /// A request with a JSON body, through the same error handling as
    /// [`Self::get_json`].
    async fn send_json<B: Serialize, T: DeserializeOwned>(
        &self,
        method: HttpMethod,
        path: &str,
        body: Option<&B>,
    ) -> Result<T, OpenseaError> {
        let url = format!("{BASE_URL}{path}");
        let response = self
            .client
            .request_text_with_details(method, &url, body)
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
        Ok(serde_json::from_str(&response.data)?)
    }
}

/// A `multipart/form-data` body, built by hand so it goes through
/// `post_bytes` on every target. The same construction as the `pinata`
/// crate's.
#[derive(Default)]
struct Multipart {
    parts: Vec<(String, Vec<u8>)>,
}

impl Multipart {
    fn text(&mut self, name: &str, value: &str) {
        self.parts.push((
            format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n"),
            value.as_bytes().to_vec(),
        ));
    }

    fn file(&mut self, name: &str, file_name: &str, bytes: &[u8]) {
        self.parts.push((
            format!(
                "Content-Disposition: form-data; name=\"{name}\"; filename=\"{file_name}\"\r\n\
                 Content-Type: application/octet-stream\r\n\r\n"
            ),
            bytes.to_vec(),
        ));
    }

    /// The content type (with its boundary) and the body. The boundary is
    /// one that appears in no part.
    fn finish(self) -> (String, Vec<u8>) {
        let boundary = (0u64..)
            .map(|n| format!("defrag-opensea-form-{n:016x}"))
            .find(|boundary| {
                !self.parts.iter().any(|(head, bytes)| {
                    head.contains(boundary.as_str())
                        || bytes
                            .windows(boundary.len())
                            .any(|window| window == boundary.as_bytes())
                })
            })
            .unwrap_or_default();
        let mut body = Vec::new();
        for (head, bytes) in &self.parts {
            body.extend_from_slice(format!("--{boundary}\r\n{head}").as_bytes());
            body.extend_from_slice(bytes);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        (format!("multipart/form-data; boundary={boundary}"), body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The item list's shape, from the published schema's required fields.
    #[test]
    fn an_item_page_decodes_with_its_camel_case_traits() {
        let page: DropItemPage = serde_json::from_str(
            r#"{"items":[{"token_id":"76","name":"Lab #076","description":null,
                "external_url":null,"image_url":"https://example.com/76.png",
                "animation_url":null,"media_token":"m-76","chain":"robinhood",
                "contract_address":"0x0","contract_standard":"erc721",
                "attributes":[{"traitType":"Bay","value":"Line"}]}],"next":null}"#,
        )
        .unwrap();
        assert_eq!(page.items[0].token_id, "76");
        assert_eq!(
            page.items[0].attributes,
            vec![DropItemAttribute {
                trait_type: "Bay".into(),
                value: "Line".into()
            }]
        );
        assert!(page.next.is_none());
    }

    /// An update keeps the item's name, text and traits, swaps the image,
    /// and leaves the animation alone by leaving it out.
    #[test]
    fn an_image_swap_keeps_everything_else() {
        let item = DropItem {
            token_id: "76".into(),
            name: Some("Lab #076".into()),
            description: Some("A lab".into()),
            external_url: None,
            image_url: "https://example.com/old.png".into(),
            animation_url: None,
            media_token: "old".into(),
            attributes: vec![DropItemAttribute {
                trait_type: "Fluid".into(),
                value: "Cyan + Purple".into(),
            }],
        };
        let body = serde_json::to_string(&UpdateDropItem::with_new_image(&item, "new")).unwrap();
        assert_eq!(
            body,
            r#"{"media_token":"new","name":"Lab #076","description":"A lab","traits":[{"trait_type":"Fluid","value":"Cyan + Purple"}]}"#
        );
    }

    /// Setting the animation sends the stored image back unchanged, with
    /// the name, text and traits.
    #[test]
    fn an_animation_keeps_the_stored_image() {
        let item = DropItem {
            token_id: "1".into(),
            name: Some("Lab #001".into()),
            description: None,
            external_url: None,
            image_url: "https://example.com/1.png".into(),
            animation_url: None,
            media_token: "kept".into(),
            attributes: vec![DropItemAttribute {
                trait_type: "Bay".into(),
                value: "Line".into(),
            }],
        };
        let body =
            serde_json::to_string(&UpdateDropItem::with_animation(&item, "ipfs://bafyloop"))
                .unwrap();
        assert_eq!(
            body,
            r#"{"media_token":"kept","name":"Lab #001","animation_url":"ipfs://bafyloop","traits":[{"trait_type":"Bay","value":"Line"}]}"#
        );
    }

    /// Neither secret reaches a log line through `Debug`.
    #[test]
    fn credentials_are_redacted_in_debug() {
        let token: AccessToken =
            serde_json::from_str(r#"{"accessToken":"sekret-token","expiresIn":900}"#).unwrap();
        assert!(!format!("{token:?}").contains("sekret"));
        let context: UploadContext = serde_json::from_str(
            r#"{"method":"POST","url":"https://storage.example/sekret","fields":{"policy":"sekret-policy"},"token":"t"}"#,
        )
        .unwrap();
        let shown = format!("{context:?}");
        assert!(!shown.contains("sekret"), "{shown}");
    }

    #[test]
    fn a_form_puts_the_signed_fields_before_the_file() {
        let mut form = Multipart::default();
        form.text("key", "uploads/76.png");
        form.file("file", "76.png", b"png bytes");
        let (content_type, body) = form.finish();
        let boundary = content_type.split("boundary=").nth(1).unwrap();
        let body = String::from_utf8(body).unwrap();
        let key = body.find("name=\"key\"").unwrap();
        let file = body.find("name=\"file\"").unwrap();
        assert!(key < file);
        assert!(body.ends_with(&format!("--{boundary}--\r\n")));
    }
}
