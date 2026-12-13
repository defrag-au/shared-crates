//! ERC-721: who owns a token, and how it moved — read over a node.
//!
//! Two ways to answer "who owns what", and a reconcile wants both:
//!
//! - [`EvmRpcClient::owner_of`] and [`EvmRpcClient::balance_of`] read the contract's
//!   current state. This is truth, and it is the oracle a stream-fed ledger is
//!   checked against.
//! - [`EvmRpcClient::transfers`] replays `Transfer` logs over a block range. This is
//!   history, and it is the same event OpenSea's `item_transferred` reports — which
//!   is what makes it the check for whether the stream is a subset of the chain.
//!
//! The calldata, the topic and the log decoder are `evm-core`'s
//! (`evm_core::erc721`), where they are pinned against keccak and EIP-721's
//! interface id.

use evm_core::erc721::{self as core, TRANSFER_TOPIC, Transfer, decode_transfer};

use crate::abi;
use crate::address::Address;
use crate::block::BlockTag;
use crate::log::{LogFilter, LogTopic};
use crate::rpc::{EvmRpcClient, RpcError};
use crate::uint256::U256;

impl EvmRpcClient {
    /// `ownerOf(uint256)` — the current owner, read at a block.
    ///
    /// A token that does not exist reverts on a spec-compliant contract, which
    /// arrives as [`RpcError::Rpc`] rather than a zero address.
    pub async fn owner_of(
        &self,
        contract: &Address,
        token: &U256,
        block: BlockTag,
    ) -> Result<Address, RpcError> {
        let result = self
            .eth_call(contract, &core::owner_of(token), block)
            .await?;
        Ok(abi::address(&abi::single_word(&result)?)?)
    }

    /// `balanceOf(address)` — how many of the collection an account holds.
    pub async fn balance_of(
        &self,
        contract: &Address,
        owner: &Address,
        block: BlockTag,
    ) -> Result<U256, RpcError> {
        let result = self
            .eth_call(contract, &core::balance_of(owner), block)
            .await?;
        Ok(abi::uint(&abi::single_word(&result)?))
    }

    /// Every `Transfer` of a contract over a block range, in the order the node
    /// returned them.
    ///
    /// Logs a reorg has removed are dropped: they are not chain truth, and a
    /// reconcile that applied one would write an owner the chain does not have.
    pub async fn transfers(
        &self,
        contract: &Address,
        from: BlockTag,
        to: BlockTag,
    ) -> Result<Vec<Transfer>, RpcError> {
        let filter = LogFilter::contract(contract.clone(), from, to)
            .topics(vec![Some(LogTopic::parse(TRANSFER_TOPIC)?)]);

        let logs = self.get_logs(&filter).await?;
        let mut transfers = Vec::with_capacity(logs.len());
        for log in logs.iter().filter(|log| !log.is_removed()) {
            transfers.push(decode_transfer(log)?);
        }
        Ok(transfers)
    }
}
