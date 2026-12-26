//! A prepared call: one transaction worked out ahead of time, for a named
//! wallet to sign — and the steps that take it from "is it still needed?" to
//! "the contract now says so".
//!
//! Two kinds of caller need exactly this, which is why it is one type:
//!
//! - **An owner action** — `setProvenanceHash`, `setBaseURI` — prepared by the
//!   release tooling, signed by the contract owner on a page.
//! - **A holder action** — moving an ERC-721 between the holder's own wallets
//!   ([`crate::erc721::transfer`]) — prepared and signed in a client.
//!
//! Both want the same steps, each one a check the chain answers:
//!
//! ```text
//! Checking ──▶ AlreadyDone | Blocked          (the contract read first)
//!    │
//!    ▼
//! Connect ──▶ WrongSigner                     (the wallet must be the signer)
//!    │
//!    ▼
//! DryRun ──▶ Failed                           (eth_call from the signer)
//!    │
//!    ▼
//! Ready ── Send ──▶ Signing ──▶ Mining ──▶ Confirming ──▶ Done
//!   ▲                  │           │            │
//!   └──── declined ────┘           │            └──▶ Failed (reads otherwise)
//!                                  ├──▶ Failed (reverted)
//!                                  └──▶ Unconfirmed (no receipt in time)
//! ```
//!
//! [`Run`] is the machine, and it does no I/O: it answers each [`Event`] with
//! the [`Effect`]s the host performs — an `eth_call`, an `eth_sendTransaction`,
//! a receipt to watch — and the host reports back. A macroquad client drives it
//! from its wallet bridge, a test drives it from a script.
//!
//! **Unconfirmed is not Failed.** A host that stops waiting for a receipt has
//! not seen the transaction fail; it has stopped looking. Saying "mined, but…"
//! there would be a claim nobody checked.

use serde::{Deserialize, Serialize};

use crate::abi::AbiError;
use crate::address::Address;
use crate::log::HexData;
use crate::request::{ReceiptStatus, TransactionRequest, TxHash};
use crate::uint256::U256;

/// A read of the call's own contract: `eth_call` of `data` at the latest block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Read {
    /// What it reads, for the reader: `provenanceHash()`, `ownerOf(1234)`.
    pub label: String,
    pub data: HexData,
}

/// What a read's result is tested for.
///
/// Words compare as numbers, so a node that trims leading zeros from a result
/// is still answering the same value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "test", content = "word", rename_all = "snake_case")]
pub enum Test {
    Is(HexData),
    IsNot(HexData),
    IsZero,
    IsNonZero,
}

impl Test {
    /// Whether `result` passes. A result longer than a word is compared byte
    /// for byte by `Is`/`IsNot`, and is never zero.
    pub fn holds(&self, result: &HexData) -> Result<bool, AbiError> {
        let got = result.decode()?;
        match self {
            Self::Is(expected) => same(&got, &expected.decode()?),
            Self::IsNot(expected) => same(&got, &expected.decode()?).map(|same| !same),
            Self::IsZero => Ok(got.iter().all(|byte| *byte == 0)),
            Self::IsNonZero => Ok(got.iter().any(|byte| *byte != 0)),
        }
    }
}

/// Two results as the same value: as words when both fit one, else as bytes.
fn same(left: &[u8], right: &[u8]) -> Result<bool, AbiError> {
    if left.len() <= 32 && right.len() <= 32 {
        Ok(U256::from_bytes(left)? == U256::from_bytes(right)?)
    } else {
        Ok(left == right)
    }
}

/// A read and what it is tested for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Condition {
    pub read: Read,
    pub test: Test,
}

/// Something that, while it holds, means the call must not be sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocker {
    pub when: Condition,
    /// In a sentence, for the reader.
    pub reason: String,
}

/// One transaction, worked out ahead of time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreparedCall {
    /// The EIP-155 chain id the call is for.
    pub chain_id: u64,
    /// What it does, for the reader: "Set the provenance hash".
    pub title: String,
    /// The function's canonical signature, shown beside the calldata.
    pub function: String,
    /// The account that must sign. Not optional: a prepared call is for
    /// somebody, and a wallet that is anyone else is told so before it signs.
    pub signer: Address,
    /// The call itself, without a sender — [`Run`] adds `signer`.
    pub request: TransactionRequest,
    /// Holds once the call has taken effect: checked before (already done, so
    /// nothing to send) and read back after (done, rather than just mined).
    /// `None` for a call with nothing to read back, where a successful receipt
    /// is the end.
    pub done: Option<Condition>,
    /// Checked after `done`, in order; the first that holds blocks the call.
    pub blockers: Vec<Blocker>,
}

impl PreparedCall {
    /// The request as the signer sends it.
    pub fn signed_request(&self) -> TransactionRequest {
        self.request.clone().from(self.signer.clone())
    }

    fn read_request(&self, read: &Read) -> TransactionRequest {
        TransactionRequest::read(self.request.to.clone(), read.data.clone())
    }
}

/// Which read a result answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// [`PreparedCall::done`], before sending.
    Done,
    /// [`PreparedCall::blockers`]`[i]`.
    Blocker(usize),
    /// The call itself, from the signer, simulated.
    DryRun,
    /// [`PreparedCall::done`], after mining.
    ReadBack,
}

/// What the host does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// `eth_call` of `request` at the latest block; report [`Event::Read`].
    Call {
        slot: Slot,
        request: TransactionRequest,
    },
    /// `eth_sendTransaction` through the signer's wallet; report
    /// [`Event::Sent`], [`Event::Declined`] or [`Event::SendFailed`].
    Send(TransactionRequest),
    /// Poll `eth_getTransactionReceipt` until it is mined; report
    /// [`Event::Receipt`], or [`Event::ReceiptTimedOut`] on giving up.
    WatchReceipt(TxHash),
}

/// What happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A read's answer, or why it could not be made — a revert reads as an
    /// error, and for [`Slot::DryRun`] that is the point.
    Read {
        slot: Slot,
        result: Result<HexData, String>,
    },
    /// The wallet's account — on connect, and again whenever it changes.
    Account(Address),
    /// The reader pressed Send.
    Send,
    Sent(TxHash),
    /// The reader refused in the wallet: back to Ready, nothing said.
    Declined,
    SendFailed(String),
    Receipt(ReceiptStatus),
    ReceiptTimedOut,
}

/// Where a run is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Reading the contract: is it already done, is anything in the way.
    Checking,
    /// The contract already says what the call would make it say.
    AlreadyDone,
    /// A blocker holds; its reason.
    Blocked(String),
    /// Waiting for the signer's wallet.
    Connect,
    /// A wallet is connected, and it is not the signer.
    WrongSigner(Address),
    /// The call is being simulated from the signer.
    DryRun,
    /// Send is live.
    Ready,
    /// The wallet is asking the reader.
    Signing,
    Mining(TxHash),
    /// Mined; `done` is being read back.
    Confirming(TxHash),
    Done(TxHash),
    /// Sent, and no receipt by the time the host stopped waiting.
    Unconfirmed(TxHash),
    Failed {
        tx: Option<TxHash>,
        reason: String,
    },
}

/// A prepared call being carried out. See the [module docs](self).
#[derive(Debug, Clone)]
pub struct Run {
    call: PreparedCall,
    phase: Phase,
    account: Option<Address>,
    done_read: Option<HexData>,
    blocker_reads: Vec<Option<HexData>>,
}

impl Run {
    /// Start: the contract's reads, or straight to the wallet when there are none.
    pub fn new(call: PreparedCall) -> (Self, Vec<Effect>) {
        let mut run = Self {
            blocker_reads: vec![None; call.blockers.len()],
            call,
            phase: Phase::Checking,
            account: None,
            done_read: None,
        };
        let effects = run.check();
        (run, effects)
    }

    pub fn call(&self) -> &PreparedCall {
        &self.call
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// The wallet's account, once one has been reported.
    pub fn account(&self) -> Option<&Address> {
        self.account.as_ref()
    }

    /// From the top: read the contract again. For Try again after a failure,
    /// or a page left open long enough for the chain to have moved. The
    /// wallet's account is kept. A run with a transaction in flight is not
    /// restarted — that transaction is still the answer.
    pub fn restart(&mut self) -> Vec<Effect> {
        if matches!(
            self.phase,
            Phase::Signing | Phase::Mining(_) | Phase::Confirming(_)
        ) {
            return Vec::new();
        }
        self.check()
    }

    fn check(&mut self) -> Vec<Effect> {
        self.done_read = None;
        self.blocker_reads = vec![None; self.call.blockers.len()];
        let mut effects = Vec::new();
        if let Some(done) = &self.call.done {
            effects.push(Effect::Call {
                slot: Slot::Done,
                request: self.call.read_request(&done.read),
            });
        }
        for (index, blocker) in self.call.blockers.iter().enumerate() {
            effects.push(Effect::Call {
                slot: Slot::Blocker(index),
                request: self.call.read_request(&blocker.when.read),
            });
        }
        if effects.is_empty() {
            return self.at_wallet();
        }
        self.phase = Phase::Checking;
        effects
    }

    /// Answer `event` with what the host does next. An event that does not
    /// belong to the current phase changes nothing.
    pub fn handle(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Read { slot, result } => self.read(slot, result),
            Event::Account(account) => {
                self.account = Some(account);
                match self.phase {
                    Phase::Connect | Phase::WrongSigner(_) | Phase::DryRun | Phase::Ready => {
                        self.at_wallet()
                    }
                    _ => Vec::new(),
                }
            }
            Event::Send => match self.phase {
                Phase::Ready => {
                    self.phase = Phase::Signing;
                    vec![Effect::Send(self.call.signed_request())]
                }
                _ => Vec::new(),
            },
            Event::Sent(tx) => match self.phase {
                Phase::Signing => {
                    self.phase = Phase::Mining(tx.clone());
                    vec![Effect::WatchReceipt(tx)]
                }
                _ => Vec::new(),
            },
            Event::Declined => {
                if self.phase == Phase::Signing {
                    self.phase = Phase::Ready;
                }
                Vec::new()
            }
            Event::SendFailed(reason) => {
                if self.phase == Phase::Signing {
                    self.phase = Phase::Failed { tx: None, reason };
                }
                Vec::new()
            }
            Event::Receipt(status) => self.receipt(status),
            Event::ReceiptTimedOut => {
                if let Phase::Mining(tx) = &self.phase {
                    self.phase = Phase::Unconfirmed(tx.clone());
                }
                Vec::new()
            }
        }
    }

    /// After the contract's reads: the signer's wallet, then the dry run.
    fn at_wallet(&mut self) -> Vec<Effect> {
        match &self.account {
            None => {
                self.phase = Phase::Connect;
                Vec::new()
            }
            Some(account) if *account != self.call.signer => {
                self.phase = Phase::WrongSigner(account.clone());
                Vec::new()
            }
            Some(_) => {
                self.phase = Phase::DryRun;
                vec![Effect::Call {
                    slot: Slot::DryRun,
                    request: self.call.signed_request(),
                }]
            }
        }
    }

    fn read(&mut self, slot: Slot, result: Result<HexData, String>) -> Vec<Effect> {
        match (slot, &self.phase) {
            (Slot::Done | Slot::Blocker(_), Phase::Checking) => self.checked(slot, result),
            (Slot::DryRun, Phase::DryRun) => {
                self.phase = match result {
                    Ok(_) => Phase::Ready,
                    Err(reason) => Phase::Failed {
                        tx: None,
                        reason: format!("The call would fail: {reason}"),
                    },
                };
                Vec::new()
            }
            (Slot::ReadBack, Phase::Confirming(tx)) => {
                let tx = tx.clone();
                self.phase = self.read_back(tx, result);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn checked(&mut self, slot: Slot, result: Result<HexData, String>) -> Vec<Effect> {
        let label = match slot {
            Slot::Done => self.call.done.as_ref().map(|c| c.read.label.clone()),
            Slot::Blocker(index) => self
                .call
                .blockers
                .get(index)
                .map(|b| b.when.read.label.clone()),
            Slot::DryRun | Slot::ReadBack => None,
        }
        .unwrap_or_default();
        let data = match result {
            Ok(data) => data,
            Err(reason) => {
                self.phase = Phase::Failed {
                    tx: None,
                    reason: format!("{label} could not be read: {reason}"),
                };
                return Vec::new();
            }
        };
        match slot {
            Slot::Done => self.done_read = Some(data),
            Slot::Blocker(index) => {
                if let Some(entry) = self.blocker_reads.get_mut(index) {
                    *entry = Some(data);
                }
            }
            Slot::DryRun | Slot::ReadBack => {}
        }

        let done_in = self.call.done.is_none() || self.done_read.is_some();
        if !done_in || self.blocker_reads.iter().any(Option::is_none) {
            return Vec::new();
        }

        if let (Some(done), Some(read)) = (&self.call.done, &self.done_read) {
            match done.test.holds(read) {
                Ok(true) => {
                    self.phase = Phase::AlreadyDone;
                    return Vec::new();
                }
                Ok(false) => {}
                Err(error) => {
                    self.phase = Phase::Failed {
                        tx: None,
                        reason: format!("{} read back as something else: {error}", done.read.label),
                    };
                    return Vec::new();
                }
            }
        }
        for (blocker, read) in self.call.blockers.iter().zip(&self.blocker_reads) {
            let Some(read) = read else { continue };
            match blocker.when.test.holds(read) {
                Ok(true) => {
                    self.phase = Phase::Blocked(blocker.reason.clone());
                    return Vec::new();
                }
                Ok(false) => {}
                Err(error) => {
                    self.phase = Phase::Failed {
                        tx: None,
                        reason: format!(
                            "{} read back as something else: {error}",
                            blocker.when.read.label
                        ),
                    };
                    return Vec::new();
                }
            }
        }
        self.at_wallet()
    }

    fn receipt(&mut self, status: ReceiptStatus) -> Vec<Effect> {
        let Phase::Mining(tx) = &self.phase else {
            return Vec::new();
        };
        let tx = tx.clone();
        match (status, &self.call.done) {
            (ReceiptStatus::Reverted, _) => {
                self.phase = Phase::Failed {
                    tx: Some(tx),
                    reason: "The transaction was mined and reverted: nothing changed.".into(),
                };
                Vec::new()
            }
            (ReceiptStatus::Succeeded | ReceiptStatus::Unknown, Some(done)) => {
                let request = self.call.read_request(&done.read);
                self.phase = Phase::Confirming(tx);
                vec![Effect::Call {
                    slot: Slot::ReadBack,
                    request,
                }]
            }
            (ReceiptStatus::Succeeded, None) => {
                self.phase = Phase::Done(tx);
                Vec::new()
            }
            // Mined, with no status and nothing to read back: there is no
            // check left that could say it worked.
            (ReceiptStatus::Unknown, None) => {
                self.phase = Phase::Unconfirmed(tx);
                Vec::new()
            }
        }
    }

    fn read_back(&self, tx: TxHash, result: Result<HexData, String>) -> Phase {
        let Some(done) = &self.call.done else {
            return Phase::Done(tx);
        };
        match result.map(|data| (done.test.holds(&data), data)) {
            Ok((Ok(true), _)) => Phase::Done(tx),
            Ok((Ok(false), data)) => Phase::Failed {
                tx: Some(tx),
                reason: format!("Mined, but {} reads {data}.", done.read.label),
            },
            Ok((Err(error), _)) => Phase::Failed {
                tx: Some(tx),
                reason: format!(
                    "Mined, but {} could not be decoded: {error}",
                    done.read.label
                ),
            },
            Err(reason) => Phase::Failed {
                tx: Some(tx),
                reason: format!("Mined, but {} could not be read: {reason}", done.read.label),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::{AbiValue, Function};
    use crate::hex;

    const CONTRACT: &str = "0x09d540a877a1bd07e4808e54e9de33e634cd5119";
    const OWNER: &str = "0x7b9a5c8113f85d2d4070706c31c421b485aa97ea";
    const SOMEONE: &str = "0x61040e143a77f165ba44543af4a079f2c809d14b";
    const HASH: &str = "e0fab9ae46f430246c9aa773d6298992e165cec3be7153107cd0532d329ab19d";

    fn address(raw: &str) -> Address {
        Address::parse(raw).unwrap()
    }

    fn word(digits: &str) -> HexData {
        HexData::new(format!("0x{digits:0>64}")).unwrap()
    }

    fn tx() -> TxHash {
        TxHash::parse(&format!("0x{}", "22".repeat(32))).unwrap()
    }

    /// The provenance page, as a prepared call.
    fn provenance() -> PreparedCall {
        let mut hash = [0u8; 32];
        hash.copy_from_slice(&hex::decode(&format!("0x{HASH}")).unwrap());
        let set = Function::parse("setProvenanceHash(bytes32)").unwrap();
        PreparedCall {
            chain_id: 4663,
            title: "Set the provenance hash".into(),
            function: set.signature().into(),
            signer: address(OWNER),
            request: TransactionRequest::read(
                address(CONTRACT),
                set.encode(&[AbiValue::Bytes32(hash)]).unwrap(),
            ),
            done: Some(Condition {
                read: Read {
                    label: "provenanceHash()".into(),
                    data: HexData::new("0xc6ab67a3").unwrap(),
                },
                test: Test::Is(word(HASH)),
            }),
            blockers: vec![Blocker {
                when: Condition {
                    read: Read {
                        label: "totalSupply()".into(),
                        data: HexData::new("0x18160ddd").unwrap(),
                    },
                    test: Test::IsNonZero,
                },
                reason:
                    "Tokens are already minted: the contract no longer accepts a provenance hash."
                        .into(),
            }],
        }
    }

    fn read(slot: Slot, digits: &str) -> Event {
        Event::Read {
            slot,
            result: Ok(word(digits)),
        }
    }

    #[test]
    fn a_call_goes_from_its_checks_to_done() {
        let (mut run, effects) = Run::new(provenance());
        assert_eq!(run.phase(), &Phase::Checking);
        assert_eq!(effects.len(), 2, "the done read and the one blocker");

        assert!(run.handle(read(Slot::Done, "0")).is_empty());
        assert_eq!(run.phase(), &Phase::Checking, "the blocker is still out");
        assert!(run.handle(read(Slot::Blocker(0), "0")).is_empty());
        assert_eq!(run.phase(), &Phase::Connect);

        let dry = run.handle(Event::Account(address(OWNER)));
        assert_eq!(run.phase(), &Phase::DryRun);
        let [Effect::Call { slot, request }] = dry.as_slice() else {
            panic!("expected the dry run, got {dry:?}");
        };
        assert_eq!(*slot, Slot::DryRun);
        assert_eq!(
            request.from.as_ref(),
            Some(&address(OWNER)),
            "simulated as the owner"
        );

        run.handle(read(Slot::DryRun, ""));
        assert_eq!(run.phase(), &Phase::Ready);

        let send = run.handle(Event::Send);
        assert_eq!(send, vec![Effect::Send(run.call().signed_request())]);
        assert_eq!(
            run.handle(Event::Sent(tx())),
            vec![Effect::WatchReceipt(tx())]
        );
        let back = run.handle(Event::Receipt(ReceiptStatus::Succeeded));
        assert!(matches!(
            back.as_slice(),
            [Effect::Call {
                slot: Slot::ReadBack,
                ..
            }]
        ));
        run.handle(read(Slot::ReadBack, HASH));
        assert_eq!(run.phase(), &Phase::Done(tx()));
    }

    #[test]
    fn a_call_already_in_effect_has_nothing_to_send() {
        let (mut run, _) = Run::new(provenance());
        run.handle(read(Slot::Blocker(0), "0"));
        run.handle(read(Slot::Done, HASH));
        assert_eq!(run.phase(), &Phase::AlreadyDone);
    }

    #[test]
    fn a_blocker_that_holds_says_why() {
        let (mut run, _) = Run::new(provenance());
        run.handle(read(Slot::Done, "0"));
        run.handle(read(Slot::Blocker(0), "5"));
        assert!(matches!(run.phase(), Phase::Blocked(reason) if reason.contains("already minted")));
    }

    #[test]
    fn another_wallet_is_named_and_switching_to_the_signer_carries_on() {
        let (mut run, _) = Run::new(provenance());
        run.handle(Event::Account(address(SOMEONE)));
        run.handle(read(Slot::Done, "0"));
        run.handle(read(Slot::Blocker(0), "0"));
        assert_eq!(run.phase(), &Phase::WrongSigner(address(SOMEONE)));
        let effects = run.handle(Event::Account(address(OWNER)));
        assert_eq!(run.phase(), &Phase::DryRun);
        assert_eq!(effects.len(), 1);
    }

    #[test]
    fn a_refusal_in_the_wallet_goes_back_to_ready() {
        let (mut run, _) = Run::new(provenance());
        run.handle(Event::Account(address(OWNER)));
        run.handle(read(Slot::Done, "0"));
        run.handle(read(Slot::Blocker(0), "0"));
        run.handle(read(Slot::DryRun, ""));
        run.handle(Event::Send);
        run.handle(Event::Declined);
        assert_eq!(run.phase(), &Phase::Ready);
    }

    #[test]
    fn a_dry_run_that_reverts_fails_before_anything_is_signed() {
        let (mut run, _) = Run::new(provenance());
        run.handle(Event::Account(address(OWNER)));
        run.handle(read(Slot::Done, "0"));
        run.handle(read(Slot::Blocker(0), "0"));
        run.handle(Event::Read {
            slot: Slot::DryRun,
            result: Err("execution reverted: Ownable".into()),
        });
        assert!(matches!(
            run.phase(),
            Phase::Failed { tx: None, reason } if reason.contains("Ownable")
        ));
        assert!(run.handle(Event::Send).is_empty(), "nothing to send");
    }

    /// The bug the hand-written page had: giving up on the receipt is not the
    /// transaction failing, and is not "mined" either.
    #[test]
    fn no_receipt_in_time_is_unconfirmed_not_mined() {
        let (mut run, _) = Run::new(provenance());
        run.handle(Event::Account(address(OWNER)));
        run.handle(read(Slot::Done, "0"));
        run.handle(read(Slot::Blocker(0), "0"));
        run.handle(read(Slot::DryRun, ""));
        run.handle(Event::Send);
        run.handle(Event::Sent(tx()));
        run.handle(Event::ReceiptTimedOut);
        assert_eq!(run.phase(), &Phase::Unconfirmed(tx()));

        // Reading the contract again is how it is told apart from a dropped one.
        assert_eq!(run.restart().len(), 2);
        run.handle(read(Slot::Done, HASH));
        run.handle(read(Slot::Blocker(0), "0"));
        assert_eq!(run.phase(), &Phase::AlreadyDone);
    }

    #[test]
    fn a_revert_on_chain_fails_with_its_transaction() {
        let (mut run, _) = Run::new(provenance());
        run.handle(Event::Account(address(OWNER)));
        run.handle(read(Slot::Done, "0"));
        run.handle(read(Slot::Blocker(0), "0"));
        run.handle(read(Slot::DryRun, ""));
        run.handle(Event::Send);
        run.handle(Event::Sent(tx()));
        run.handle(Event::Receipt(ReceiptStatus::Reverted));
        assert!(matches!(run.phase(), Phase::Failed { tx: Some(t), .. } if *t == tx()));
    }

    #[test]
    fn a_read_back_that_disagrees_says_what_it_read() {
        let (mut run, _) = Run::new(provenance());
        run.handle(Event::Account(address(OWNER)));
        run.handle(read(Slot::Done, "0"));
        run.handle(read(Slot::Blocker(0), "0"));
        run.handle(read(Slot::DryRun, ""));
        run.handle(Event::Send);
        run.handle(Event::Sent(tx()));
        run.handle(Event::Receipt(ReceiptStatus::Succeeded));
        run.handle(read(Slot::ReadBack, "0"));
        assert!(matches!(
            run.phase(),
            Phase::Failed { tx: Some(_), reason } if reason.starts_with("Mined, but provenanceHash()")
        ));
    }

    #[test]
    fn a_call_with_no_reads_goes_straight_to_the_wallet() {
        let call = PreparedCall {
            done: None,
            blockers: Vec::new(),
            ..provenance()
        };
        let (mut run, effects) = Run::new(call);
        assert!(effects.is_empty());
        assert_eq!(run.phase(), &Phase::Connect);
        run.handle(Event::Account(address(OWNER)));
        run.handle(read(Slot::DryRun, ""));
        run.handle(Event::Send);
        run.handle(Event::Sent(tx()));
        run.handle(Event::Receipt(ReceiptStatus::Succeeded));
        assert_eq!(run.phase(), &Phase::Done(tx()));
    }

    #[test]
    fn a_trimmed_word_tests_equal_to_a_padded_one() {
        let trimmed = HexData::new("0x04d2").unwrap();
        assert!(Test::Is(word("4d2")).holds(&trimmed).unwrap());
        assert!(!Test::IsNot(word("4d2")).holds(&trimmed).unwrap());
        assert!(Test::IsZero.holds(&HexData::new("0x").unwrap()).unwrap());
    }

    /// The JSON a page or a release lock carries.
    #[test]
    fn a_prepared_call_round_trips_through_json() {
        let call = provenance();
        let json = serde_json::to_string(&call).unwrap();
        assert!(json.contains(r#""test":"is_non_zero""#), "{json}");
        let back: PreparedCall = serde_json::from_str(&json).unwrap();
        assert_eq!(back, call);
    }
}
