//! The JSON-RPC transport.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use http_client::{HttpClient, HttpMethod};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::abi::AbiError;
use crate::address::Address;
use crate::block::{BlockHeader, BlockTag};
use crate::hex::{HexError, Quantity};
use crate::log::{HexData, Log, LogFilter};
use evm_core::{Receipt, TransactionRequest, TxHash};

/// The `params` an argument-less method takes — the empty array, not `null`.
///
/// A tuple struct with no fields serialises as `[]`; a unit struct would serialise
/// as `null`, and `"params": null` is not what `eth_chainId` is called with. The
/// difference is invisible until a strict node refuses it, so it has a test.
#[derive(Debug, Clone, Copy, Serialize)]
struct NoParams();

/// The parameters of an `eth_call`.
#[derive(Debug, Serialize)]
struct CallRequest<'a> {
    to: &'a Address,
    data: &'a HexData,
}

/// The one header field [`EvmRpcClient::block_timestamp`] reads.
#[derive(Debug, Deserialize)]
struct TimestampOnly {
    timestamp: Quantity,
}

/// Headers per JSON-RPC batch in [`EvmRpcClient::block_headers`]. Alchemy allows 1,000
/// requests in one HTTP batch; a fifth of that keeps one answer a few hundred KiB, and a
/// refused batch costs one retry of 200 reads rather than of 1,000.
pub const HEADERS_PER_BATCH: usize = 200;

/// One JSON-RPC request.
#[derive(Debug, Serialize)]
struct RpcRequest<'a, P> {
    jsonrpc: &'a str,
    id: u64,
    method: &'a str,
    params: P,
}

/// The part of a JSON-RPC response this crate inspects before the body.
///
/// Read separately from the result so the result type does not have to be
/// `Default`: `#[serde(default)]` on a generic field makes serde demand
/// `R: Default`, and defaulting a result is exactly the wrong move — a missing
/// result is an error, not a zero.
#[derive(Debug, Deserialize)]
struct RpcBody {
    #[serde(default)]
    error: Option<RpcFailure>,
}

/// A JSON-RPC response's result. Always present on success — JSON-RPC 2.0 says a
/// response carries either a result or an error — and `null` when the call
/// succeeded with no data.
#[derive(Debug, Deserialize)]
struct RpcResult<R> {
    result: Option<R>,
}

/// A node's own reason for refusing.
///
/// `data` is deliberately not modelled: it is a revert blob on one node, a string on
/// another, and an object on a third, and there is nothing this crate could do with
/// it beyond passing it through. The code and the message are what a caller can act
/// on.
#[derive(Debug, Deserialize)]
struct RpcFailure {
    code: i64,
    message: String,
}

/// Anything that can go wrong reading the chain.
#[derive(Debug, thiserror::Error)]
pub enum RpcError {
    /// The request never got a response, or the transport failed.
    #[error(transparent)]
    Http(#[from] http_client::HttpError),
    /// The node answered non-2xx — a gateway or a rate limit, rather than a
    /// JSON-RPC error, which arrives with status 200 and an `error` object.
    #[error("the node answered {status}: {body}")]
    Transport { status: u16, body: String },
    /// A 2xx body that is not the JSON-RPC shape.
    #[error("could not decode the json-rpc response: {0}")]
    Decode(#[from] serde_json::Error),
    /// The node reported an error in its own envelope — `execution reverted` and
    /// the like.
    #[error("json-rpc error {code}: {message}")]
    Rpc { code: i64, message: String },
    /// Neither a result nor an error. Not a shape a node should send.
    #[error("the json-rpc response carried neither a result nor an error")]
    Empty,
    /// A batch whose response left a request unanswered. Never read as [`RpcError::Empty`]:
    /// a node that dropped a request has not said the result is `null`.
    #[error("the batch of {asked} got no answer to request {missing}")]
    Unanswered { asked: usize, missing: usize },
    /// The result was well-formed JSON of the wrong shape for the call — an
    /// `ownerOf` that did not return an address.
    #[error(transparent)]
    Abi(#[from] AbiError),
    /// A hex field that did not decode.
    #[error(transparent)]
    Hex(#[from] HexError),
}

/// One answer in a batch response.
#[derive(Debug, Deserialize)]
struct BatchItem {
    id: u64,
    #[serde(default)]
    result: Option<serde_json::Value>,
    #[serde(default)]
    error: Option<RpcFailure>,
}

/// Several requests sent as one HTTP request: one unit against a rate limit that counts
/// requests, and one moment on the chain rather than several.
///
/// ```ignore
/// let mut batch = Batch::new();
/// let head = batch.add::<_, Quantity>("eth_blockNumber", NoParams())?;
/// let mut answers = client.send(&batch).await?;
/// let head = answers.take(head)?;
/// ```
#[derive(Debug, Default, Clone)]
pub struct Batch {
    calls: Vec<(String, serde_json::Value)>,
}

/// Where a batch's answer to one request will be, and the type it is read as.
#[derive(Debug)]
pub struct Slot<R> {
    index: usize,
    reads: std::marker::PhantomData<fn() -> R>,
}

// By hand: a derive would ask `R: Copy`, and a slot is an index whatever it reads.
impl<R> Clone for Slot<R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<R> Copy for Slot<R> {}

impl Batch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a request. Its answer is taken from the [`Answers`] with the slot returned.
    pub fn add<P: Serialize, R>(&mut self, method: &str, params: P) -> Result<Slot<R>, RpcError> {
        let params = serde_json::to_value(params)?;
        self.calls.push((method.to_owned(), params));
        Ok(Slot {
            index: self.calls.len() - 1,
            reads: std::marker::PhantomData,
        })
    }

    pub fn len(&self) -> usize {
        self.calls.len()
    }

    pub fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }
}

/// A batch's answers, each taken once with the [`Slot`] its request was given.
#[derive(Debug)]
pub struct Answers {
    items: Vec<Option<Result<serde_json::Value, RpcError>>>,
}

impl Answers {
    /// The answer to one request, as [`EvmRpcClient::call`] would have given it: the node's
    /// error is [`RpcError::Rpc`], its `null` is [`RpcError::Empty`].
    ///
    /// # Panics
    ///
    /// If the slot is from another batch and out of range, or its answer was already taken.
    pub fn take<R: DeserializeOwned>(&mut self, slot: Slot<R>) -> Result<R, RpcError> {
        let value = self.items[slot.index]
            .take()
            .expect("a batch answer is taken once")?;
        Ok(serde_json::from_value(value)?)
    }
}

/// Reads a batch response body into answers in the order the requests were added, whatever
/// order the node answered in. `first_id` is the id the first request was sent with.
fn parse_batch(body: &str, first_id: u64, asked: usize) -> Result<Answers, RpcError> {
    let items: Vec<BatchItem> = match serde_json::from_str(body) {
        Ok(items) => items,
        // A node that refuses the whole batch answers with one error object, not an array.
        Err(not_an_array) => {
            return Err(match serde_json::from_str::<RpcBody>(body) {
                Ok(RpcBody {
                    error: Some(failure),
                }) => RpcError::Rpc {
                    code: failure.code,
                    message: failure.message,
                },
                _ => RpcError::Decode(not_an_array),
            });
        }
    };
    let mut answers: Vec<Option<Result<serde_json::Value, RpcError>>> =
        (0..asked).map(|_| None).collect();
    for item in items {
        let Some(slot) = item
            .id
            .checked_sub(first_id)
            .and_then(|i| usize::try_from(i).ok())
            .and_then(|i| answers.get_mut(i))
        else {
            continue;
        };
        *slot = Some(match (item.error, item.result) {
            (Some(failure), _) => Err(RpcError::Rpc {
                code: failure.code,
                message: failure.message,
            }),
            (None, Some(value)) => Ok(value),
            (None, None) => Err(RpcError::Empty),
        });
    }
    if let Some(missing) = answers.iter().position(Option::is_none) {
        return Err(RpcError::Unanswered { asked, missing });
    }
    Ok(Answers { items: answers })
}

/// A JSON-RPC client for one EVM node.
///
/// Cheap to clone: the HTTP client and the request counter are shared.
#[derive(Clone)]
pub struct EvmRpcClient {
    http: HttpClient,
    url: Arc<str>,
    next_id: Arc<AtomicU64>,
}

impl EvmRpcClient {
    /// A client for one endpoint.
    ///
    /// The URL is passed in rather than read from the environment, for the same
    /// reason the OpenSea key is: sourcing a credential or an endpoint is the
    /// caller's job, and this crate having no notion of an environment is what lets
    /// its tests run offline.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            http: HttpClient::new(),
            url: Arc::from(url.into()),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Bound every request, body included. Unbounded by default.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.http = self.http.with_timeout(timeout);
        self
    }

    /// A header on every request — a bearer token for a private endpoint.
    pub fn with_header(mut self, key: &str, value: &str) -> Self {
        self.http = self.http.with_header(key, value);
        self
    }

    /// The endpoint this client reads.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// `eth_chainId` — which chain this endpoint is, which is how a reader proves
    /// it is pointed at the chain it thinks it is.
    pub async fn chain_id(&self) -> Result<u64, RpcError> {
        let quantity: Quantity = self.call("eth_chainId", NoParams()).await?;
        Ok(quantity.get())
    }

    /// `eth_chainId` as a chain identity.
    ///
    /// Infallible on purpose: any `u64` is an EIP-155 id, so there is no unknown
    /// case to report — a chain this crate has not named reads as
    /// [`chains::EvmChain::Id`] and survives intact.
    pub async fn chain(&self) -> Result<chains::ChainRef, RpcError> {
        let id = self.chain_id().await?;
        Ok(chains::ChainRef::Evm(chains::EvmChain::from_chain_id(id)))
    }

    /// `eth_blockNumber` — the head, which is the upper bound of a log scan.
    pub async fn block_number(&self) -> Result<u64, RpcError> {
        let quantity: Quantity = self.call("eth_blockNumber", NoParams()).await?;
        Ok(quantity.get())
    }

    /// `eth_getBlockByNumber`'s `timestamp` — chain time, unix seconds.
    ///
    /// One field of the header is modelled, not the whole block: a caller that
    /// needs to order an off-chain event against on-chain logs wants the clock,
    /// and deserialising transactions and receipts it will not read is both
    /// slower and a wider compatibility surface.
    pub async fn block_timestamp(&self, block: u64) -> Result<u64, RpcError> {
        let header: TimestampOnly = self
            .call("eth_getBlockByNumber", (Quantity::from(block), false))
            .await?;
        Ok(header.timestamp.get())
    }

    /// One block's header — by height or by tag (`latest`, `finalized`, `safe`).
    ///
    /// A tag the node does not support is its own [`RpcError::Rpc`], which is how a
    /// caller learns that `finalized` means nothing on this chain and falls back to a
    /// confirmation depth it states.
    pub async fn block_header(&self, block: BlockTag) -> Result<BlockHeader, RpcError> {
        self.call("eth_getBlockByNumber", (block, false)).await
    }

    /// The headers of `blocks`, in the order asked, as [`HEADERS_PER_BATCH`]-sized
    /// JSON-RPC batches — one HTTP request per batch, so a page's worth of distinct
    /// blocks costs a request or two rather than one each.
    ///
    /// A block the node has no header for (`null`) fails the whole read as
    /// [`RpcError::Empty`]: a caller asking for the time of a block a log sits in has
    /// no use for a partial answer.
    pub async fn block_headers(&self, blocks: &[u64]) -> Result<Vec<BlockHeader>, RpcError> {
        let mut headers = Vec::with_capacity(blocks.len());
        for chunk in blocks.chunks(HEADERS_PER_BATCH) {
            let mut batch = Batch::new();
            let slots = chunk
                .iter()
                .map(|&block| {
                    batch.add::<_, BlockHeader>(
                        "eth_getBlockByNumber",
                        (BlockTag::Number(block), false),
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            let mut answers = self.send(&batch).await?;
            for slot in slots {
                headers.push(answers.take(slot)?);
            }
        }
        Ok(headers)
    }

    /// `eth_call` against one block.
    pub async fn eth_call(
        &self,
        to: &Address,
        data: &HexData,
        block: BlockTag,
    ) -> Result<HexData, RpcError> {
        let request = CallRequest { to, data };
        self.call("eth_call", (request, block)).await
    }

    /// `eth_call` of a whole request — with its sender, so a dry run of an
    /// owner-only call is evaluated as the owner. A revert is [`RpcError::Rpc`].
    pub async fn simulate(
        &self,
        request: &TransactionRequest,
        block: BlockTag,
    ) -> Result<HexData, RpcError> {
        self.call("eth_call", (request, block)).await
    }

    /// `eth_getTransactionReceipt` — `None` until the transaction is mined.
    pub async fn transaction_receipt(&self, tx: &TxHash) -> Result<Option<Receipt>, RpcError> {
        match self.call("eth_getTransactionReceipt", (tx,)).await {
            Ok(receipt) => Ok(Some(receipt)),
            // The node's `null`: known or not, it is not mined yet.
            Err(RpcError::Empty) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// `eth_getLogs`.
    ///
    /// Logs come back in block order from every node this has been used against,
    /// but ordering is not part of the JSON-RPC contract, so a consumer that cares
    /// sorts by `(blockNumber, logIndex)` itself rather than assuming.
    pub async fn get_logs(&self, filter: &LogFilter) -> Result<Vec<Log>, RpcError> {
        self.call("eth_getLogs", (filter,)).await
    }

    /// Any method, with your own parameters and result type.
    ///
    /// The escape hatch, and how a method gets modelled: call it with a candidate
    /// type, confirm the shape against a live answer, then move it into a typed
    /// method with a test.
    pub async fn call<P, R>(&self, method: &str, params: P) -> Result<R, RpcError>
    where
        P: Serialize,
        R: DeserializeOwned,
    {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let request = RpcRequest {
            jsonrpc: "2.0",
            id,
            method,
            params,
        };

        let response = self
            .http
            .request_text_with_details(HttpMethod::POST, &self.url, Some(&request))
            .await?;

        if !(200..300).contains(&response.status_code) {
            return Err(RpcError::Transport {
                status: response.status_code,
                body: truncate(&response.data),
            });
        }

        parse_response(&response.data)
    }

    /// Every request in `batch`, as one HTTP request. `Err` is the request as a whole
    /// failing; each request's own outcome is read from the [`Answers`].
    pub async fn send(&self, batch: &Batch) -> Result<Answers, RpcError> {
        let asked = batch.len();
        let first_id = self.next_id.fetch_add(asked as u64, Ordering::Relaxed);
        let requests: Vec<RpcRequest<'_, &serde_json::Value>> = batch
            .calls
            .iter()
            .zip(first_id..)
            .map(|((method, params), id)| RpcRequest {
                jsonrpc: "2.0",
                id,
                method,
                params,
            })
            .collect();

        let response = self
            .http
            .request_text_with_details(HttpMethod::POST, &self.url, Some(&requests))
            .await?;

        if !(200..300).contains(&response.status_code) {
            return Err(RpcError::Transport {
                status: response.status_code,
                body: truncate(&response.data),
            });
        }

        parse_batch(&response.data, first_id, asked)
    }
}

/// Reads a response body, preferring the node's error over its result.
fn parse_response<R: DeserializeOwned>(body: &str) -> Result<R, RpcError> {
    let envelope: RpcBody = serde_json::from_str(body)?;
    if let Some(failure) = envelope.error {
        return Err(RpcError::Rpc {
            code: failure.code,
            message: failure.message,
        });
    }

    let carrier: RpcResult<R> = serde_json::from_str(body)?;
    carrier.result.ok_or(RpcError::Empty)
}

/// Bounds a body kept for an error message, so a proxy's HTML page cannot become
/// the error.
fn truncate(body: &str) -> String {
    const LIMIT: usize = 400;
    if body.chars().count() <= LIMIT {
        return body.to_owned();
    }
    body.chars().take(LIMIT).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_params_is_the_empty_array_not_null() {
        assert_eq!(serde_json::to_string(&NoParams()).unwrap(), "[]");
    }

    #[test]
    fn a_request_is_the_json_rpc_shape() {
        let request = RpcRequest {
            jsonrpc: "2.0",
            id: 1,
            method: "eth_getLogs",
            params: NoParams(),
        };
        assert_eq!(
            serde_json::to_string(&request).unwrap(),
            r#"{"jsonrpc":"2.0","id":1,"method":"eth_getLogs","params":[]}"#
        );
    }

    #[test]
    fn a_call_puts_its_request_and_block_in_a_positional_array() {
        let to = Address::parse("0x7980aa64093853cb78c927e05b88fed96e945f81").unwrap();
        let data = HexData::new("0x6352211e").unwrap();
        let params = (
            CallRequest {
                to: &to,
                data: &data,
            },
            BlockTag::Latest,
        );
        assert_eq!(
            serde_json::to_string(&params).unwrap(),
            format!(r#"[{{"to":"{to}","data":"0x6352211e"}},"latest"]"#)
        );
    }

    #[test]
    fn a_simulation_carries_its_sender() {
        let to = Address::parse("0x09d540a877a1bd07e4808e54e9de33e634cd5119").unwrap();
        let owner = Address::parse("0x7b9a5c8113f85d2d4070706c31c421b485aa97ea").unwrap();
        let request = TransactionRequest::read(to.clone(), HexData::new("0x18160ddd").unwrap())
            .from(owner.clone());
        assert_eq!(
            serde_json::to_string(&(&request, BlockTag::Latest)).unwrap(),
            format!(r#"[{{"from":"{owner}","to":"{to}","data":"0x18160ddd"}},"latest"]"#)
        );
    }

    #[test]
    fn a_receipt_that_is_not_there_yet_is_empty_not_an_error() {
        assert!(matches!(
            parse_response::<Receipt>(r#"{"jsonrpc":"2.0","id":1,"result":null}"#).unwrap_err(),
            RpcError::Empty
        ));
    }

    #[test]
    fn a_block_number_and_the_header_timestamp_are_quantities() {
        // The params are positional: a quantity and "not full transactions".
        assert_eq!(
            serde_json::to_string(&(Quantity::from(42_u64), false)).unwrap(),
            r#"["0x2a",false]"#
        );
        let header: TimestampOnly =
            serde_json::from_str(r#"{"timestamp":"0x64","transactions":[]}"#).unwrap();
        assert_eq!(header.timestamp.get(), 100);
    }

    #[test]
    fn a_header_read_by_tag_names_the_tag() {
        assert_eq!(
            serde_json::to_string(&(BlockTag::Finalized, false)).unwrap(),
            r#"["finalized",false]"#
        );
    }

    #[test]
    fn a_batch_of_headers_reads_each_in_the_order_asked() {
        let mut batch = Batch::new();
        let slots: Vec<Slot<BlockHeader>> = [7_u64, 9]
            .iter()
            .map(|&block| {
                batch
                    .add("eth_getBlockByNumber", (BlockTag::Number(block), false))
                    .unwrap()
            })
            .collect();
        let mut answers = parse_batch(
            r#"[{"jsonrpc":"2.0","id":2,"result":{"number":"0x9","hash":"0x09","parentHash":"0x08","timestamp":"0x65"}},
                {"jsonrpc":"2.0","id":1,"result":{"number":"0x7","hash":"0x07","parentHash":"0x06","timestamp":"0x64"}}]"#,
            1,
            batch.len(),
        )
        .unwrap();
        let headers: Vec<BlockHeader> = slots
            .into_iter()
            .map(|slot| answers.take(slot).unwrap())
            .collect();
        assert_eq!(headers[0].height(), 7);
        assert_eq!(headers[1].hash, "0x09");
        assert_eq!(headers[1].time(), 0x65);
    }

    #[test]
    fn a_result_is_read_from_the_envelope() {
        let value: Vec<Log> = parse_response(r#"{"jsonrpc":"2.0","id":1,"result":[]}"#).unwrap();
        assert!(value.is_empty());
    }

    #[test]
    fn an_error_wins_over_a_null_result() {
        // What a node sends for a revert: `result: null` beside the error.
        let error = parse_response::<HexData>(
            r#"{"jsonrpc":"2.0","id":1,"result":null,"error":{"code":3,"message":"execution reverted"}}"#,
        )
        .unwrap_err();
        assert!(matches!(
            error,
            RpcError::Rpc { code: 3, ref message } if message == "execution reverted"
        ));
    }

    #[test]
    fn a_null_result_with_no_error_says_there_was_no_result() {
        assert!(matches!(
            parse_response::<HexData>(r#"{"jsonrpc":"2.0","id":1,"result":null}"#).unwrap_err(),
            RpcError::Empty
        ));
    }

    #[test]
    fn a_batch_is_read_in_the_order_asked_whatever_order_it_was_answered_in() {
        let mut batch = Batch::new();
        let head = batch
            .add::<_, Quantity>("eth_blockNumber", NoParams())
            .unwrap();
        let reverted = batch.add::<_, HexData>("eth_call", NoParams()).unwrap();
        let unmined = batch
            .add::<_, Receipt>("eth_getTransactionReceipt", NoParams())
            .unwrap();
        // Ids start at 7, as a client that has already made six calls would send them.
        let mut answers = parse_batch(
            r#"[{"jsonrpc":"2.0","id":9,"result":null},
                {"jsonrpc":"2.0","id":8,"error":{"code":3,"message":"execution reverted","data":"0x"}},
                {"jsonrpc":"2.0","id":7,"result":"0x2a"}]"#,
            7,
            batch.len(),
        )
        .unwrap();
        assert_eq!(answers.take(head).unwrap().get(), 42);
        assert!(matches!(
            answers.take(reverted).unwrap_err(),
            RpcError::Rpc { code: 3, .. }
        ));
        assert!(matches!(
            answers.take(unmined).unwrap_err(),
            RpcError::Empty
        ));
    }

    #[test]
    fn a_batch_with_a_request_unanswered_is_not_read_as_empty() {
        let error = parse_batch(r#"[{"jsonrpc":"2.0","id":1,"result":"0x1"}]"#, 1, 2).unwrap_err();
        assert!(matches!(
            error,
            RpcError::Unanswered {
                asked: 2,
                missing: 1
            }
        ));
    }

    #[test]
    fn a_batch_refused_whole_is_the_nodes_error() {
        let error = parse_batch(
            r#"{"jsonrpc":"2.0","error":{"code":429,"message":"Too Many Requests"}}"#,
            1,
            2,
        )
        .unwrap_err();
        assert!(matches!(error, RpcError::Rpc { code: 429, .. }));
    }

    #[test]
    fn a_batch_request_serialises_as_an_array_of_calls() {
        let params = serde_json::to_value(("latest", false)).unwrap();
        let requests = vec![RpcRequest {
            jsonrpc: "2.0",
            id: 1,
            method: "eth_getBlockByNumber",
            params: &params,
        }];
        assert_eq!(
            serde_json::to_string(&requests).unwrap(),
            r#"[{"jsonrpc":"2.0","id":1,"method":"eth_getBlockByNumber","params":["latest",false]}]"#
        );
    }

    #[test]
    fn a_long_error_body_is_truncated() {
        let body = "x".repeat(1000);
        assert_eq!(truncate(&body).chars().count(), 400);
    }
}
