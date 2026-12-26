//! EVM wallets over the miniquad plugin protocol — the counterpart of
//! [`crate::bridge`]'s CIP-30 surface, and of `wallet-core`'s wasm-bindgen
//! `evm` module.
//!
//! Wallets are found through EIP-6963 announcements ([`list_wallets`]), each
//! carrying its own provider, so the wallet the reader picks is the one that is
//! asked — not whichever extension won `window.ethereum`. Every call that waits
//! returns a [`ReqId`]; [`poll`] it each frame, exactly as the CIP-30 bridge
//! works. [`changes`] reports what the connected wallet said on its own since
//! the last call: an account switch, a chain switch, or a disconnection.
//!
//! The page loads [`crate::EVM_PLUGIN_JS`] (`evm.js`) beside `wallet.js`. Native
//! builds get stubs: no wallets, and every request fails with "web-only".

use chains::EvmChainParams;
use evm_core::batch::{self, CallsStatus, Capabilities, SendCalls, Sent};
use evm_core::{Address, Receipt, TransactionRequest, TxHash};
use serde::{Deserialize, Serialize};

use crate::bridge::{FailureKind, PollResultDetailed, ReqId};

/// A chain a host wants the wallet on, and how to add it to a wallet that
/// does not know it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainTarget {
    pub chain_id: u64,
    /// The EIP-3085 details offered when the wallet answers "unrecognised
    /// chain". `None`: ask to switch, never to add.
    pub add: Option<AddChain>,
}

/// EIP-3085 `wallet_addEthereumChain`'s parameters, less the chain id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddChain {
    pub chain_name: String,
    pub rpc_urls: Vec<String>,
    pub native_currency: NativeCurrency,
    pub block_explorer_urls: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NativeCurrency {
    pub name: String,
    pub symbol: String,
    pub decimals: u8,
}

/// The JSON `evm_switch_chain` reads.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SwitchRequest<'a> {
    chain_id: String,
    add: Option<&'a AddChain>,
}

/// The JSON `evm_personal_sign` reads.
#[derive(Serialize)]
struct PersonalSign<'a> {
    message: &'a str,
    address: &'a str,
}

/// What `evm_sign_typed_data` is sent for `message_hex` (`0x…`) by `address`.
///
/// `typed_data` is the EIP-712 document **as a JSON string**, not a nested
/// value: the document is the caller's shape (a marketplace order), and this
/// bridge has no business modelling it. The plugin parses it and hands the
/// wallet the object it came from.
#[derive(Serialize)]
struct SignTypedData<'a> {
    typed_data: &'a str,
    address: &'a str,
}

/// What `evm_personal_sign` is sent for `message_hex` (`0x…`) by `address`.
fn personal_sign_json(message_hex: &str, address: &str) -> String {
    serde_json::to_string(&PersonalSign {
        message: message_hex,
        address,
    })
    .unwrap_or_default()
}

/// What `evm_sign_typed_data` is sent for `typed_data_json` by `address`.
fn sign_typed_data_json(typed_data_json: &str, address: &str) -> String {
    serde_json::to_string(&SignTypedData {
        typed_data: typed_data_json,
        address,
    })
    .unwrap_or_default()
}

impl ChainTarget {
    /// A chain `chains` has parameters for: switched to, and offered to a
    /// wallet that does not know it. The one place a target is built from, so
    /// the endpoints a wallet is given are the ones every other caller reads.
    pub fn of(params: &EvmChainParams) -> Self {
        Self {
            chain_id: params.chain.chain_id(),
            add: Some(AddChain {
                chain_name: params.name().to_string(),
                rpc_urls: params.rpc_urls.iter().map(|url| url.to_string()).collect(),
                native_currency: NativeCurrency {
                    name: params.currency.name.to_string(),
                    symbol: params.currency.symbol.to_string(),
                    decimals: params.currency.decimals,
                },
                block_explorer_urls: vec![params.explorer.to_string()],
            }),
        }
    }

    /// The request the plugin reads: the id as EIP-1193's `0x…` hex.
    fn request_json(&self) -> String {
        serde_json::to_string(&SwitchRequest {
            chain_id: format!("0x{:x}", self.chain_id),
            add: self.add.as_ref(),
        })
        .unwrap_or_default()
    }
}

/// One EVM wallet that announced itself under EIP-6963.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct EvmWallet {
    /// The announcement's `uuid`: the handle to connect it by. Opaque — the
    /// spec sets no format, so it is compared, never parsed.
    pub id: String,
    pub name: String,
    /// Reverse-DNS name (`io.rabby`): the stable way to recognise a wallet
    /// across versions. Empty when the wallet gave none.
    #[serde(default)]
    pub rdns: String,
}

/// What the connected wallet reported on its own since the last [`changes`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct EvmChanges {
    /// `accountsChanged`: the accounts now permitted. Empty means the reader
    /// disconnected this site in the wallet, or locked it.
    pub accounts: Option<Vec<String>>,
    /// `chainChanged`: the new `0x…` chain id.
    pub chain: Option<String>,
}

/// What `evm_send_transaction` and `evm_call` are sent.
fn transaction_json(request: &TransactionRequest) -> String {
    serde_json::to_string(request).unwrap_or_default()
}

/// A provider request with no dedicated entry, as `evm_request` takes it.
#[derive(Serialize)]
struct ProviderRequest<'a, P: Serialize> {
    method: &'a str,
    params: P,
}

fn provider_request_json<P: Serialize>(method: &str, params: P) -> String {
    serde_json::to_string(&ProviderRequest { method, params }).unwrap_or_default()
}

/// `wallet_getCapabilities` for `account` on `chain_id`.
fn capabilities_json(account: &Address, chain_id: u64) -> String {
    provider_request_json(
        "wallet_getCapabilities",
        (account, [batch::chain_hex(chain_id)]),
    )
}

fn send_calls_json(calls: &SendCalls) -> String {
    provider_request_json("wallet_sendCalls", [calls])
}

fn calls_status_json(id: &str) -> String {
    provider_request_json("wallet_getCallsStatus", [id])
}

/// A [`capabilities`]'s answer. A wallet that refuses the method does not
/// batch: that is the poll's error, [`Batching::Unsupported`] to the caller.
pub fn parse_capabilities(data: &str) -> Result<Capabilities, serde_json::Error> {
    serde_json::from_str(data)
}

/// A [`send_calls`]'s answer: the batch's id.
pub fn parse_sent(data: &str) -> Result<Sent, serde_json::Error> {
    serde_json::from_str(data)
}

/// A [`calls_status`]'s answer.
pub fn parse_calls_status(data: &str) -> Result<CallsStatus, serde_json::Error> {
    serde_json::from_str(data)
}

/// A [`send_transaction`]'s answer: the hash the wallet returned.
pub fn parse_tx_hash(data: &str) -> Result<TxHash, evm_core::TxHashError> {
    TxHash::parse(data)
}

/// A [`transaction_receipt`]'s answer: the receipt, or `None` while the
/// transaction is not yet mined.
pub fn parse_receipt(data: &str) -> Result<Option<Receipt>, serde_json::Error> {
    serde_json::from_str(data)
}

/// An EIP-155 chain id from `eth_chainId`'s `0x…` hex. `None` for anything
/// else, rather than a guess.
pub fn parse_chain_id(hex: &str) -> Option<u64> {
    let digits = hex
        .trim()
        .strip_prefix("0x")
        .or_else(|| hex.trim().strip_prefix("0X"))?;
    u64::from_str_radix(digits, 16).ok()
}

/// Whether `rgba` is a whole `size`×`size` image, before it becomes a texture.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn icon_len_ok(rgba: &[u8], size: u16) -> bool {
    size > 0 && rgba.len() == usize::from(size) * usize::from(size) * 4
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use super::{
        ChainTarget, EvmChanges, EvmWallet, FailureKind, PollResultDetailed, ReqId,
        calls_status_json, capabilities_json, icon_len_ok, personal_sign_json, send_calls_json,
        sign_typed_data_json, transaction_json,
    };
    use evm_core::batch::SendCalls;
    use evm_core::{Address, TransactionRequest, TxHash};
    use sapp_jsutils::JsObject;

    #[link(wasm_import_module = "env")]
    unsafe extern "C" {
        fn evm_list_wallets() -> JsObject;
        fn evm_connect(id: JsObject, silent: i32) -> i32;
        fn evm_chain_id() -> i32;
        fn evm_switch_chain(request: JsObject) -> i32;
        fn evm_personal_sign(request: JsObject) -> i32;
        fn evm_sign_typed_data(request: JsObject) -> i32;
        fn evm_send_transaction(request: JsObject) -> i32;
        fn evm_call(request: JsObject) -> i32;
        fn evm_receipt(hash: JsObject) -> i32;
        fn evm_request(request: JsObject) -> i32;
        fn evm_icon(id: JsObject, size: u32) -> i32;
        fn evm_icon_pixels(req: i32) -> JsObject;
        fn evm_disconnect();
        fn evm_changes() -> JsObject;
        fn evm_recheck();
        fn evm_cancel(req: i32);
        fn evm_poll(req: i32) -> JsObject;
    }

    fn js_to_string(js: JsObject) -> String {
        let mut s = String::new();
        js.to_string(&mut s);
        s
    }

    pub fn list_wallets() -> Vec<EvmWallet> {
        serde_json::from_str(&js_to_string(unsafe { evm_list_wallets() })).unwrap_or_default()
    }

    /// Ask wallet `id` for its accounts. `silent` uses `eth_accounts`, which
    /// never prompts: the reconnect on load, answering `Declined` when the site
    /// is not permitted. On ok, `data` is the first account.
    pub fn connect(id: &str, silent: bool) -> ReqId {
        ReqId(unsafe { evm_connect(JsObject::string(id), i32::from(silent)) })
    }

    /// `eth_chainId` of the connected wallet; on ok, `data` is `0x…` hex.
    pub fn chain_id() -> ReqId {
        ReqId(unsafe { evm_chain_id() })
    }

    /// Ask the connected wallet onto `target` (EIP-3326), adding it first
    /// (EIP-3085) when the wallet does not know it and `target.add` says how.
    /// On ok, `data` is the chain the wallet is on afterwards — read back, so
    /// a wallet that "switched" elsewhere is not taken at its word.
    pub fn switch_chain(target: &ChainTarget) -> ReqId {
        ReqId(unsafe { evm_switch_chain(JsObject::string(&target.request_json())) })
    }

    /// EIP-191 `personal_sign` of `message_hex` (`0x…`) by `address`, through
    /// the connected wallet. On ok, `data` is the signature (`0x…`); a reader
    /// refusing is `Declined`.
    pub fn personal_sign(message_hex: &str, address: &str) -> ReqId {
        let json = personal_sign_json(message_hex, address);
        ReqId(unsafe { evm_personal_sign(JsObject::string(&json)) })
    }

    /// EIP-712 `eth_signTypedData_v4` of `typed_data_json` by `address`, through
    /// the connected wallet. `typed_data_json` is the full document — domain,
    /// types, primaryType, message — as JSON text. On ok, `data` is the
    /// signature (`0x…`); a reader refusing is `Declined`.
    pub fn sign_typed_data(typed_data_json: &str, address: &str) -> ReqId {
        let json = sign_typed_data_json(typed_data_json, address);
        ReqId(unsafe { evm_sign_typed_data(JsObject::string(&json)) })
    }

    /// EIP-1193 `eth_sendTransaction` of `request` through the connected
    /// wallet, which prices the gas. On ok, `data` is the transaction hash
    /// ([`super::parse_tx_hash`]); a reader refusing is `Declined`.
    pub fn send_transaction(request: &TransactionRequest) -> ReqId {
        let json = transaction_json(request);
        ReqId(unsafe { evm_send_transaction(JsObject::string(&json)) })
    }

    /// `eth_call` of `request` at the latest block, through the connected
    /// wallet's node — a dry run as `request.from` when it is set. On ok,
    /// `data` is the result hex; a revert is `Failed` with the node's message.
    pub fn call(request: &TransactionRequest) -> ReqId {
        let json = transaction_json(request);
        ReqId(unsafe { evm_call(JsObject::string(&json)) })
    }

    /// `eth_getTransactionReceipt` of `tx`. On ok, `data` is the receipt's
    /// JSON, `null` while it is not yet mined ([`super::parse_receipt`]).
    pub fn transaction_receipt(tx: &TxHash) -> ReqId {
        ReqId(unsafe { evm_receipt(JsObject::string(tx.as_str())) })
    }

    fn request(json: &str) -> ReqId {
        ReqId(unsafe { evm_request(JsObject::string(json)) })
    }

    /// EIP-5792 `wallet_getCapabilities` for `account` on `chain_id`. On ok,
    /// `data` is the capabilities' JSON ([`super::parse_capabilities`]); a
    /// wallet without the method fails it.
    pub fn capabilities(account: &Address, chain_id: u64) -> ReqId {
        request(&capabilities_json(account, chain_id))
    }

    /// EIP-5792 `wallet_sendCalls` of `calls`: one approval for all of them.
    /// On ok, `data` is the batch's id ([`super::parse_sent`]); a reader
    /// refusing is `Declined`.
    pub fn send_calls(calls: &SendCalls) -> ReqId {
        request(&send_calls_json(calls))
    }

    /// EIP-5792 `wallet_getCallsStatus` of batch `id`. On ok, `data` is the
    /// status's JSON ([`super::parse_calls_status`]).
    pub fn calls_status(id: &str) -> ReqId {
        request(&calls_status_json(id))
    }

    pub fn icon(id: &str, size: u16) -> ReqId {
        ReqId(unsafe { evm_icon(JsObject::string(id), u32::from(size)) })
    }

    pub fn take_icon(req: ReqId, size: u16) -> Option<Vec<u8>> {
        let mut rgba = Vec::new();
        unsafe { evm_icon_pixels(req.0) }.to_byte_buffer(&mut rgba);
        icon_len_ok(&rgba, size).then_some(rgba)
    }

    /// Let go, revoking the site's permission where the wallet supports it.
    pub fn disconnect() {
        unsafe { evm_disconnect() }
    }

    pub fn changes() -> EvmChanges {
        serde_json::from_str(&js_to_string(unsafe { evm_changes() })).unwrap_or_default()
    }

    /// Ask the connected wallet for its accounts and chain now; the answers
    /// arrive through [`changes`], as the wallet's own events do. Nothing
    /// happens with no wallet connected.
    pub fn recheck() {
        unsafe { evm_recheck() }
    }

    pub fn cancel(req: ReqId) {
        unsafe { evm_cancel(req.0) }
    }

    pub fn poll(req: ReqId) -> PollResultDetailed {
        let s = js_to_string(unsafe { evm_poll(req.0) });
        serde_json::from_str(&s).unwrap_or(PollResultDetailed::Err {
            data: format!("malformed poll response: {s}"),
            kind: FailureKind::Failed,
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use super::{
        ChainTarget, EvmChanges, EvmWallet, FailureKind, PollResultDetailed, ReqId,
        calls_status_json, capabilities_json, personal_sign_json, send_calls_json,
        sign_typed_data_json, transaction_json,
    };
    use evm_core::batch::SendCalls;
    use evm_core::{Address, TransactionRequest, TxHash};

    pub fn list_wallets() -> Vec<EvmWallet> {
        Vec::new()
    }
    pub fn capabilities(account: &Address, chain_id: u64) -> ReqId {
        // Built natively too, so the request's shape is checked off the web.
        let _ = capabilities_json(account, chain_id);
        ReqId(0)
    }
    pub fn send_calls(calls: &SendCalls) -> ReqId {
        let _ = send_calls_json(calls);
        ReqId(0)
    }
    pub fn calls_status(id: &str) -> ReqId {
        let _ = calls_status_json(id);
        ReqId(0)
    }
    pub fn send_transaction(request: &TransactionRequest) -> ReqId {
        // Built natively too, so the request's shape is checked off the web.
        let _ = transaction_json(request);
        ReqId(0)
    }
    pub fn call(request: &TransactionRequest) -> ReqId {
        let _ = transaction_json(request);
        ReqId(0)
    }
    pub fn transaction_receipt(_tx: &TxHash) -> ReqId {
        ReqId(0)
    }
    pub fn personal_sign(message_hex: &str, address: &str) -> ReqId {
        // Built natively too, so the request's shape is checked off the web.
        let _ = personal_sign_json(message_hex, address);
        ReqId(0)
    }
    pub fn sign_typed_data(typed_data_json: &str, address: &str) -> ReqId {
        // Built natively too, so the request's shape is checked off the web.
        let _ = sign_typed_data_json(typed_data_json, address);
        ReqId(0)
    }
    pub fn connect(_id: &str, _silent: bool) -> ReqId {
        ReqId(0)
    }
    pub fn chain_id() -> ReqId {
        ReqId(0)
    }
    pub fn switch_chain(target: &ChainTarget) -> ReqId {
        // Built natively too, so the request's shape is checked off the web.
        let _ = target.request_json();
        ReqId(0)
    }
    pub fn icon(_id: &str, _size: u16) -> ReqId {
        ReqId(0)
    }
    pub fn take_icon(_req: ReqId, _size: u16) -> Option<Vec<u8>> {
        None
    }
    pub fn disconnect() {}
    pub fn changes() -> EvmChanges {
        EvmChanges::default()
    }
    pub fn recheck() {}
    pub fn cancel(_req: ReqId) {}
    pub fn poll(_req: ReqId) -> PollResultDetailed {
        PollResultDetailed::Err {
            data: "EVM wallets are web-only".into(),
            kind: FailureKind::Failed,
        }
    }
}

pub use imp::*;

/// Plugin version handshake for `evm.js`, which declares `version: 7`.
/// Bumped 1 → 2 with `switch_chain`, 2 → 3 with `recheck`, 3 → 4 with
/// `personal_sign`, 4 → 5 with `sign_typed_data`, 5 → 6 with
/// `send_transaction`, `call` and `transaction_receipt`, 6 → 7 with the
/// generic request EIP-5792's `capabilities`, `send_calls` and `calls_status`
/// go through.
#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
extern "C" fn evm_crate_version() -> u32 {
    7
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the plugin reads: the id as `0x…` hex, and EIP-3085's own field
    /// names for the chain to add.
    #[test]
    fn a_switch_request_is_written_as_the_plugin_reads_it() {
        let target = ChainTarget {
            chain_id: 4663,
            add: Some(AddChain {
                chain_name: "Robinhood Chain".into(),
                rpc_urls: vec!["https://rpc.example".into()],
                native_currency: NativeCurrency {
                    name: "Ether".into(),
                    symbol: "ETH".into(),
                    decimals: 18,
                },
                block_explorer_urls: Vec::new(),
            }),
        };
        assert_eq!(
            target.request_json(),
            r#"{"chainId":"0x1237","add":{"chainName":"Robinhood Chain","rpcUrls":["https://rpc.example"],"nativeCurrency":{"name":"Ether","symbol":"ETH","decimals":18},"blockExplorerUrls":[]}}"#
        );
        let switch_only = ChainTarget {
            chain_id: 1,
            add: None,
        };
        assert_eq!(
            switch_only.request_json(),
            r#"{"chainId":"0x1","add":null}"#
        );
    }

    #[test]
    fn a_target_built_from_chains_parameters_offers_them_to_the_wallet() {
        let params = chains::EvmChain::Robinhood.params().unwrap();
        let target = ChainTarget::of(params);
        assert_eq!(target.chain_id, 4663);
        let add = target.add.expect("offered to add");
        assert_eq!(add.chain_name, "Robinhood Chain");
        assert_eq!(add.rpc_urls[0], "https://rpc.mainnet.chain.robinhood.com");
        assert_eq!(
            add.block_explorer_urls,
            vec!["https://robinhoodchain.blockscout.com".to_string()]
        );
    }

    /// The plugin hands the object straight to the wallet, so it must be
    /// EIP-1193's own field names.
    #[test]
    fn a_transaction_is_written_as_the_plugin_hands_it_to_the_wallet() {
        let to = evm_core::Address::parse("0x09d540a877a1bd07e4808e54e9de33e634cd5119").unwrap();
        let from = evm_core::Address::parse("0x7b9a5c8113f85d2d4070706c31c421b485aa97ea").unwrap();
        let request =
            TransactionRequest::read(to.clone(), evm_core::HexData::new("0x42842e0e").unwrap())
                .from(from.clone());
        assert_eq!(
            transaction_json(&request),
            format!(r#"{{"from":"{from}","to":"{to}","data":"0x42842e0e"}}"#)
        );
    }

    #[test]
    fn a_receipt_reads_as_the_plugin_writes_it() {
        assert_eq!(parse_receipt("null").unwrap(), None);
        let hash = format!("0x{}", "22".repeat(32));
        let mined = parse_receipt(&format!(
            r#"{{"transactionHash":"{hash}","status":"0x1","blockNumber":"0x5"}}"#
        ))
        .unwrap()
        .expect("mined");
        assert_eq!(mined.outcome(), evm_core::ReceiptStatus::Succeeded);
        assert_eq!(
            parse_tx_hash(&format!("\"{hash}\"")).unwrap().as_str(),
            hash
        );
    }

    #[test]
    fn a_personal_sign_is_written_as_the_plugin_reads_it() {
        assert_eq!(
            personal_sign_json("0x4869", "0xab"),
            r#"{"message":"0x4869","address":"0xab"}"#
        );
    }

    /// The typed-data document is carried as a string so the plugin can parse
    /// it back into the object the wallet expects. A nested value here would be
    /// equivalent on the wire; a string is what keeps this bridge from having
    /// to model a marketplace order.
    #[test]
    fn a_typed_data_signature_request_carries_the_document_as_text() {
        #[derive(serde::Deserialize)]
        struct Sent {
            typed_data: String,
            address: String,
        }

        let document = r#"{"primaryType":"Order","domain":{"name":"Seaport"}}"#;
        let request = sign_typed_data_json(document, "0xab");

        assert_eq!(
            request,
            r#"{"typed_data":"{\"primaryType\":\"Order\",\"domain\":{\"name\":\"Seaport\"}}","address":"0xab"}"#
        );
        // And the string is the document itself, not a wrapper around it.
        let parsed: Sent = serde_json::from_str(&request).expect("the request is JSON");
        assert_eq!(parsed.typed_data, document);
        assert_eq!(parsed.address, "0xab");
    }

    #[test]
    fn a_chain_id_reads_from_hex() {
        assert_eq!(parse_chain_id("0x1"), Some(1));
        assert_eq!(parse_chain_id("0x1237"), Some(4663));
        assert_eq!(parse_chain_id(" 0X89 "), Some(137));
        assert_eq!(
            parse_chain_id("1"),
            None,
            "eth_chainId is always 0x-prefixed"
        );
        assert_eq!(parse_chain_id("0xzz"), None);
    }

    #[test]
    fn changes_read_as_the_plugin_writes_them() {
        let none: EvmChanges = serde_json::from_str(r#"{"accounts":null,"chain":null}"#).unwrap();
        assert_eq!(none, EvmChanges::default());
        let both: EvmChanges =
            serde_json::from_str(r#"{"accounts":["0xab"],"chain":"0x1"}"#).unwrap();
        assert_eq!(both.accounts.as_deref(), Some(&["0xab".to_string()][..]));
        assert_eq!(both.chain.as_deref(), Some("0x1"));
    }

    #[test]
    fn a_wallet_without_an_rdns_still_lists() {
        let wallets: Vec<EvmWallet> =
            serde_json::from_str(r#"[{"id":"u-1","name":"Rabby"}]"#).unwrap();
        assert_eq!(wallets[0].rdns, "");
    }

    #[test]
    fn the_batch_requests_carry_eip_5792s_params() {
        let account = Address::parse("0x61040e143a77f165ba44543af4a079f2c809d14b").unwrap();
        assert_eq!(
            capabilities_json(&account, 4663),
            r#"{"method":"wallet_getCapabilities","params":["0x61040e143a77f165ba44543af4a079f2c809d14b",["0x1237"]]}"#
        );
        assert_eq!(
            calls_status_json("0xabc"),
            r#"{"method":"wallet_getCallsStatus","params":["0xabc"]}"#
        );
        let calls = SendCalls::new(account, 4663, &[]);
        assert_eq!(
            send_calls_json(&calls),
            r#"{"method":"wallet_sendCalls","params":[{"version":"2.0.0","from":"0x61040e143a77f165ba44543af4a079f2c809d14b","chainId":"0x1237","atomicRequired":false,"calls":[]}]}"#
        );
    }

    #[test]
    fn the_plugin_and_the_crate_agree_on_the_version() {
        assert!(crate::EVM_PLUGIN_JS.contains("version: 7, name: 'evm'"));
        assert!(crate::EVM_PLUGIN_JS.contains("importObject.env.evm_request = evm_request"));
    }
}
