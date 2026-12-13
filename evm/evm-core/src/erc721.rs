//! ERC-721 with no runtime: how a token moved (the `Transfer` log), the calls
//! that ask who owns it, and the call that moves it.
//!
//! Reading these over a node is `evm-chain-reader`'s; this is what the reader,
//! a client building a transfer, and a test all share.
//!
//! The selectors and the topic are constants, each pinned twice by the tests:
//! against [`crate::selector`]'s keccak, and against EIP-721's interface id
//! (`0x80ac58cd`), which is the XOR of the standard's nine selectors and so
//! cannot agree with a wrong one.

use crate::abi::{self, AbiError};
use crate::address::Address;
use crate::log::{HexData, Log};
use crate::prepared::{Blocker, Condition, PreparedCall, Read, Test};
use crate::request::TransactionRequest;
use crate::uint256::U256;

/// `keccak256("Transfer(address,address,uint256)")` — the first indexed word of
/// every ERC-721 movement, mints and burns included.
pub const TRANSFER_TOPIC: &str =
    "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";

/// `ownerOf(uint256)`.
pub const OWNER_OF: [u8; 4] = [0x63, 0x52, 0x21, 0x1e];

/// `balanceOf(address)`.
pub const BALANCE_OF: [u8; 4] = [0x70, 0xa0, 0x82, 0x31];

/// `safeTransferFrom(address,address,uint256)` — the three-argument form.
pub const SAFE_TRANSFER_FROM: [u8; 4] = [0x42, 0x84, 0x2e, 0x0e];

/// The signature [`SAFE_TRANSFER_FROM`] is the selector of.
pub const SAFE_TRANSFER_FROM_SIGNATURE: &str = "safeTransferFrom(address,address,uint256)";

/// One asset's movement, decoded from a `Transfer` log.
///
/// A mint is `from` zero and a burn is `to` zero — the same mapping the design note
/// puts in the chain-specific normaliser, which is why the zero address is carried
/// rather than filtered here.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Transfer {
    /// The contract that emitted it.
    pub contract: Address,
    /// Where it came from — the zero address on a mint.
    pub from: Address,
    /// Where it went — the zero address on a burn.
    pub to: Address,
    /// Which token.
    pub token_id: U256,
    /// The transaction, when the node filled it in.
    pub transaction: Option<String>,
    /// The block it is in.
    pub block: Option<u64>,
    /// Its position in the block, which with `block` is what orders a replay.
    pub log_index: Option<u64>,
}

impl Transfer {
    /// A mint — the token came from nowhere.
    pub fn is_mint(&self) -> bool {
        self.from.is_zero()
    }

    /// A burn — the token went nowhere.
    pub fn is_burn(&self) -> bool {
        self.to.is_zero()
    }
}

/// Decodes a `Transfer` log.
///
/// Two shapes carry `topics[0] == TRANSFER_TOPIC`, and both are in use:
///
/// - **Three topics, token id in `data`** — EIP-721's own, and the common one.
/// - **Four topics, `data` empty, token id as a third indexed argument** — observed
///   on Robinhood Chain (see `evm-chain-reader`'s
///   `tests/fixtures/transfer_indexed_token_id.json`). Some implementations declare
///   `Transfer(address indexed, address indexed, uint256 indexed)`; the topic hash
///   is identical, so nothing downstream can tell them apart by `topics[0]` alone
///   and a reader keyed only on the standard shape either errors or reads a token
///   id out of an empty blob.
///
/// Anything else is refused rather than guessed at: the topic count is the only
/// thing that distinguishes the two, so a third arrangement is a contract this
/// crate has not seen and should not be inferring a token id from.
pub fn decode_transfer(log: &Log) -> Result<Transfer, AbiError> {
    let Some(first) = log.topics.first() else {
        return Err(AbiError::WrongTopics {
            expected: "3 or 4",
            got: 0,
        });
    };

    if first.as_str() != TRANSFER_TOPIC {
        return Err(AbiError::WrongEvent {
            expected: "Transfer(address,address,uint256)",
            got: first.as_str().to_owned(),
        });
    }

    let token_id = match log.topics.len() {
        3 => {
            let data = log.data.decode()?;
            U256::from_word(abi::word_at(&data, 0)?)
        }
        4 => U256::decode_word(log.topics[3].as_str())?,
        other => {
            return Err(AbiError::WrongTopics {
                expected: "3 or 4",
                got: other,
            });
        }
    };

    Ok(Transfer {
        contract: log.address.clone(),
        from: Address::from_topic(log.topics[1].as_str())?,
        to: Address::from_topic(log.topics[2].as_str())?,
        token_id,
        transaction: log.transaction().map(str::to_owned),
        block: log.block(),
        log_index: log.log_index.map(|index| index.get()),
    })
}

/// The calldata for `ownerOf(token)`.
pub fn owner_of(token: &U256) -> HexData {
    abi::static_call(OWNER_OF, &[*token.as_bytes()])
}

/// The calldata for `balanceOf(owner)`.
pub fn balance_of(owner: &Address) -> HexData {
    abi::static_call(BALANCE_OF, &[owner.to_word()])
}

/// The calldata for `safeTransferFrom(from, to, token)`.
///
/// The safe form, because a holder moving a token to a contract wallet should
/// have the receiver asked rather than the token stranded; to a plain account
/// it is the same as `transferFrom`.
pub fn safe_transfer_from(from: &Address, to: &Address, token: &U256) -> HexData {
    abi::static_call(
        SAFE_TRANSFER_FROM,
        &[from.to_word(), to.to_word(), *token.as_bytes()],
    )
}

/// One token, moved by its holder: a prepared call that is done once
/// `ownerOf(token)` is `to`, and blocked while it is anyone but `from`.
///
/// `name` is what the reader calls the token ("PERP #1234").
pub fn transfer(
    chain_id: u64,
    contract: &Address,
    from: &Address,
    to: &Address,
    token: &U256,
    name: &str,
) -> PreparedCall {
    let owner_read = Read {
        label: format!("ownerOf({token})"),
        data: owner_of(token),
    };
    PreparedCall {
        chain_id,
        title: format!("Send {name}"),
        function: SAFE_TRANSFER_FROM_SIGNATURE.to_owned(),
        signer: from.clone(),
        request: TransactionRequest::read(contract.clone(), safe_transfer_from(from, to, token)),
        done: Some(Condition {
            read: owner_read.clone(),
            test: Test::Is(HexData::from_bytes(&to.to_word())),
        }),
        blockers: vec![Blocker {
            when: Condition {
                read: owner_read,
                test: Test::IsNot(HexData::from_bytes(&from.to_word())),
            },
            reason: format!("{from} no longer holds {name}."),
        }],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hex::{self, Quantity};
    use crate::log::LogTopic;
    use crate::prepared::{Event, Phase, Run, Slot};
    use crate::selector::{event_topic, selector};

    const MADJACKET: &str = "0x7980aa64093853cb78c927e05b88fed96e945f81";
    const BUYER: &str = "0x61040e143a77f165ba44543af4a079f2c809d14b";
    const VAULT: &str = "0x7b9a5c8113f85d2d4070706c31c421b485aa97ea";

    fn word_of_address(address: &str) -> String {
        format!("0x{}{}", "0".repeat(24), &address[2..])
    }

    fn transfer_log(from: &str, to: &str, token: &str) -> Log {
        Log {
            address: Address::parse(MADJACKET).unwrap(),
            topics: vec![
                LogTopic::parse(TRANSFER_TOPIC).unwrap(),
                LogTopic::parse(&word_of_address(from)).unwrap(),
                LogTopic::parse(&word_of_address(to)).unwrap(),
            ],
            data: HexData::new(format!("0x{token:0>64}")).unwrap(),
            block_number: Some(Quantity::from(17_000_000)),
            block_hash: None,
            transaction_hash: Some(HexData::new(format!("0x{}", "22".repeat(32))).unwrap()),
            transaction_index: None,
            log_index: Some(Quantity::from(3)),
            removed: None,
        }
    }

    #[test]
    fn the_constants_are_their_signatures_keccak() {
        assert_eq!(OWNER_OF, selector("ownerOf(uint256)"));
        assert_eq!(BALANCE_OF, selector("balanceOf(address)"));
        assert_eq!(SAFE_TRANSFER_FROM, selector(SAFE_TRANSFER_FROM_SIGNATURE));
        assert_eq!(
            TRANSFER_TOPIC,
            event_topic("Transfer(address,address,uint256)").as_str()
        );
    }

    /// EIP-721 defines its interface id as the XOR of its nine function
    /// selectors and states it: `0x80ac58cd`. A wrong selector here, or a
    /// keccak that is not Ethereum's, cannot reproduce it.
    #[test]
    fn the_standards_selectors_xor_to_its_interface_id() {
        let id = [
            "balanceOf(address)",
            "ownerOf(uint256)",
            "safeTransferFrom(address,address,uint256,bytes)",
            SAFE_TRANSFER_FROM_SIGNATURE,
            "transferFrom(address,address,uint256)",
            "approve(address,uint256)",
            "setApprovalForAll(address,bool)",
            "getApproved(uint256)",
            "isApprovedForAll(address,address)",
        ]
        .iter()
        .map(|signature| u32::from_be_bytes(selector(signature)))
        .fold(0, |id, selector| id ^ selector);
        assert_eq!(id, 0x80ac_58cd);
    }

    #[test]
    fn a_transfer_log_decodes_into_its_two_accounts_and_its_token() {
        let log = transfer_log("0x0000000000000000000000000000000000000000", BUYER, "4d2");
        let transfer = decode_transfer(&log).unwrap();

        assert_eq!(transfer.contract.as_str(), MADJACKET);
        assert_eq!(transfer.from, Address::parse(Address::ZERO).unwrap());
        assert_eq!(transfer.to.as_str(), BUYER);
        assert_eq!(transfer.token_id.to_decimal(), "1234");
        assert_eq!(transfer.block, Some(17_000_000));
        assert_eq!(transfer.log_index, Some(3));
        assert!(transfer.is_mint());
        assert!(!transfer.is_burn());
    }

    #[test]
    fn a_log_of_another_event_is_refused_rather_than_parsed_as_a_transfer() {
        let mut log = transfer_log(BUYER, BUYER, "1");
        log.topics[0] =
            LogTopic::parse("0xf8e1a15aba9398e019f0b49df1a4fde98ee17ae345cb5f6b5e2c27f5033e8ce7")
                .unwrap();

        assert!(matches!(
            decode_transfer(&log).unwrap_err(),
            AbiError::WrongEvent { .. }
        ));
    }

    #[test]
    fn a_log_with_the_wrong_number_of_topics_is_refused() {
        let mut log = transfer_log(BUYER, BUYER, "1");
        log.topics.pop();
        assert_eq!(
            decode_transfer(&log).unwrap_err(),
            AbiError::WrongTopics {
                expected: "3 or 4",
                got: 2
            }
        );
    }

    #[test]
    fn a_read_is_a_selector_followed_by_one_word() {
        let token = U256::from_decimal("1234").unwrap();
        assert_eq!(
            owner_of(&token).as_str(),
            format!("0x6352211e{:0>64}", "4d2")
        );

        let owner = Address::parse(MADJACKET).unwrap();
        assert_eq!(
            balance_of(&owner).as_str(),
            format!("0x70a08231{}{}", "0".repeat(24), &MADJACKET[2..])
        );
    }

    #[test]
    fn a_safe_transfer_is_its_selector_and_three_words() {
        let from = Address::parse(BUYER).unwrap();
        let to = Address::parse(VAULT).unwrap();
        let token = U256::from_u64(1234);
        assert_eq!(
            safe_transfer_from(&from, &to, &token).as_str(),
            format!(
                "0x{}{}{}{}",
                hex::encode(&SAFE_TRANSFER_FROM),
                &word_of_address(BUYER)[2..],
                &word_of_address(VAULT)[2..],
                format_args!("{:0>64}", "4d2"),
            )
        );
    }

    /// A holder's move, as the prepared-call machine sees it: blocked when the
    /// token has gone elsewhere, done when it is already at the destination.
    #[test]
    fn a_holders_transfer_reads_ownership_before_and_after() {
        let from = Address::parse(BUYER).unwrap();
        let to = Address::parse(VAULT).unwrap();
        let contract = Address::parse(MADJACKET).unwrap();
        let call = transfer(
            4663,
            &contract,
            &from,
            &to,
            &U256::from_u64(7),
            "MadJacket #7",
        );
        assert_eq!(call.signer, from);
        assert_eq!(call.title, "Send MadJacket #7");

        let owner_is = |who: &str| Event::Read {
            slot: Slot::Done,
            result: Ok(HexData::new(word_of_address(who)).unwrap()),
        };
        let blocker_is = |who: &str| Event::Read {
            slot: Slot::Blocker(0),
            result: Ok(HexData::new(word_of_address(who)).unwrap()),
        };

        let (mut held, _) = Run::new(call.clone());
        held.handle(owner_is(BUYER));
        held.handle(blocker_is(BUYER));
        assert_eq!(held.phase(), &Phase::Connect);

        let (mut gone, _) = Run::new(call.clone());
        gone.handle(owner_is(MADJACKET));
        gone.handle(blocker_is(MADJACKET));
        assert!(
            matches!(gone.phase(), Phase::Blocked(reason) if reason.contains("no longer holds"))
        );

        let (mut arrived, _) = Run::new(call);
        arrived.handle(owner_is(VAULT));
        arrived.handle(blocker_is(VAULT));
        assert_eq!(arrived.phase(), &Phase::AlreadyDone);
    }
}
