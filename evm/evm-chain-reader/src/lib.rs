//! Read an EVM chain over JSON-RPC.
//!
//! This is the **reconcile oracle** for a stream-fed ownership ledger, and the
//! reader behind it. The OpenSea stream is best-effort with no replay, so a dropped
//! socket leaves a permanent hole in an event-sourced ledger; the chain does not.
//! An [`EvmRpcClient`] is how that hole is filled:
//!
//! - [`EvmRpcClient::owner_of`] and [`EvmRpcClient::balance_of`] read current state
//!   — the truth a ledger is checked against.
//! - [`EvmRpcClient::transfers`] replays ERC-721 `Transfer` logs, which is the same
//!   movement OpenSea's `item_transferred` reports and therefore the check for
//!   whether the stream is a subset of the chain.
//! - [`EvmRpcClient::supports_erc4906`] answers whether metadata changes are a
//!   replayable log or only a marketplace signal — see [`erc4906`]'s module docs.
//! - [`EvmRpcClient::get_logs`] is the general log query all of the above are built
//!   on, because a reconcile also has to be able to ask its own question.
//! - [`EvmRpcClient::block_headers`] reads many blocks' height, hash, parent and time
//!   in one batch — what a follower stamps rows with and checks reorgs against.
//! - [`alchemy`] is Alchemy's Transfers API: any block range, several contracts at
//!   once, where `eth_getLogs` is capped at ten blocks.
//!
//! # What it does not do
//!
//! No writes, no signing, no transactions — this crate reads. No ERC-1155: an
//! ERC-1155 `Transfer` carries a quantity and its event shape differs, and nothing
//! here has needed one yet.
//!
//! # The values are `evm-core`'s
//!
//! Addresses, `uint256`, hex, logs, the ABI and the `Transfer` decoder live in
//! `evm-core`, which has no runtime, so a macroquad client can use them without
//! this crate's HTTP stack. They are re-exported here unchanged, so a caller of
//! the reader names them exactly as before.
//!
//! # The endpoint is passed in
//!
//! [`EvmRpcClient::new`] takes a URL. Sourcing it — from a worker secret, a config
//! file, a flag — is the caller's job, for the same reason the OpenSea key is: this
//! crate has no notion of an environment, which is also what lets its tests run
//! offline.
//!
//! # Every constant here was checked, not recalled
//!
//! The function selectors, the event topics and the ERC-4906 interface id are the
//! standard ones, and each was verified against a signature database rather than
//! written from memory: a wrong selector is a call that reverts, and a wrong topic
//! is a scan that silently returns nothing — the same silent-failure shape as
//! OpenSea's wrong slug.

pub mod alchemy;
mod erc4906;
mod erc721;
mod rpc;

// The modules the reader's own code names by path, from `evm-core`.
use evm_core::{abi, address, block, hex, log, uint256};

pub use erc4906::{
    BATCH_METADATA_UPDATE_TOPIC, INTERFACE_ID, METADATA_UPDATE_TOPIC, MetadataEvent, MetadataUpdate,
};
pub use evm_core::erc721::{TRANSFER_TOPIC, Transfer, decode_transfer};
pub use evm_core::{
    AbiError, Address, AddressError, BlockHeader, BlockTag, HexData, HexError, Log, LogFilter,
    LogTopic, Quantity, Receipt, ReceiptStatus, TxHash, U256, U256Error,
};
pub use rpc::{Answers, Batch, EvmRpcClient, HEADERS_PER_BATCH, RpcError, Slot};
