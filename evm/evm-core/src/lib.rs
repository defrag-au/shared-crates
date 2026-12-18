//! EVM values and calls with no runtime.
//!
//! Everything here is a value or a pure function: no HTTP, no async, and no
//! wasm-bindgen anywhere in the dependency tree. That is the crate's reason to
//! exist apart from `evm-chain-reader`, whose node client brings an HTTP stack
//! (and with it wasm-bindgen on wasm32) — which a macroquad client cannot link.
//! So the reader re-exports these types, and a client that only needs to build
//! and check a transaction depends on this crate alone.
//!
//! - **Values:** [`Address`], [`U256`], [`Quantity`] and [`HexData`], [`BlockTag`],
//!   the log types, a [`TxHash`] and a [`Receipt`].
//! - **The ABI** ([`abi`]): static words, `string`/`bytes`, and [`Function`]
//!   calldata checked against its signature; [`selector`] for keccak-derived
//!   selectors and topics.
//! - **ERC-721** ([`erc721`]): the `Transfer` log, `ownerOf`/`balanceOf` reads,
//!   and `safeTransferFrom`.
//! - **Seaport** ([`seaport`]): the `OrderFulfilled` log every marketplace fill on
//!   Seaport emits — what an order gave and what it got.
//! - **The prepared call** ([`prepared`]): one transaction worked out ahead of
//!   time for a named signer, and the I/O-free machine that carries it from
//!   "is it still needed?" to "the contract now says so". An owner setting a
//!   provenance hash and a holder moving a token are the same machine.
//! - **Batches** ([`batch`]): EIP-5792's `wallet_sendCalls` request, and the
//!   wallet's capabilities and batch status as they are read.
//!
//! # Every constant here was checked, not recalled
//!
//! A wrong selector is a call that reverts, and a wrong topic is a scan that
//! silently returns nothing. Each constant is pinned by a test against the keccak
//! of its signature, and ERC-721's against the standard's own interface id.

pub mod abi;
pub mod address;
pub mod batch;
pub mod block;
pub mod erc721;
pub mod hex;
pub mod log;
pub mod prepared;
pub mod request;
pub mod seaport;
pub mod selector;
pub mod siwe;
pub mod uint256;

pub use abi::{AbiError, AbiValue, Function};
pub use address::{Address, AddressError};
pub use block::{BlockHeader, BlockTag};
pub use hex::{HexError, Quantity};
pub use log::{HexData, Log, LogFilter, LogTopic};
pub use prepared::{PreparedCall, Run};
pub use request::{Receipt, ReceiptStatus, TransactionRequest, TxHash, TxHashError, Wei};
pub use uint256::{U256, U256Error};
