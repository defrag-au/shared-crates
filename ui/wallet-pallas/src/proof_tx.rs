//! A transaction that proves a wallet and can never move anything.
//!
//! The fallback for a wallet that will not do CIP-30 `signData` — Lace on a Trezor answers
//! "CIP-8 data signing is not supported on Trezor devices" — but will sign a transaction, as
//! every hardware wallet does. The wallet signs a transaction body instead of a message, and
//! the body is built so that its signature says the same thing a CIP-8 signature would:
//!
//! - **the message** rides as CIP-20 metadata (label 674, `msg`), and the body commits to it
//!   through `auxiliary_data_hash`, so a witness over the body is a witness over the message;
//! - **the stake key** is made to sign by a 0-ADA withdrawal from the wallet's reward address —
//!   a wallet witnesses a withdrawal with the key that address is made from, the same key CIP-8
//!   `signData` over a reward address uses;
//! - **nothing can move**: the time-to-live is slot [`TTL_SLOT`], long past, so no node will
//!   accept it. The one input comes back to its own address less the fee, so even the wallet's
//!   preview shows nothing leaving.
//!
//! [`build`] makes the body on the page, from the wallet's own UTxOs; [`verify`] checks the
//! witness set the wallet returns against the message the verifier expects. They live together
//! because the metadata encoding is the contract between them.
//!
//! The body is written by hand, in the canonical form a hardware wallet re-serialises to
//! (definite lengths, keys ascending, sets as plain arrays, outputs in the legacy array form,
//! assets in canonical order): a device signs its own serialisation, and a body it would
//! write differently is signed over bytes the verifier never sees.

use std::collections::BTreeMap;
use std::convert::Infallible;

use pallas_codec::minicbor::{self, Encoder, encode};
use pallas_crypto::hash::Hasher;
use pallas_crypto::key::ed25519::{PublicKey, Signature};
use pallas_primitives::conway::{TransactionInput, TransactionOutput, Tx, WitnessSet};
use thiserror::Error;

/// The time-to-live every proof carries: slot 1, in July 2020. A transaction past its TTL is
/// rejected by every node, so a signed proof can never be submitted, by anyone.
pub const TTL_SLOT: u64 = 1;

/// The fee written into the body. Never paid — the transaction cannot land — but a wallet
/// previews it, so it is an honest-looking amount rather than zero.
pub const FEE_LOVELACE: u64 = 200_000;

/// CIP-20's transaction message label.
pub const LABEL: u64 = 674;

/// CIP-20 caps each `msg` line at 64 bytes.
const LINE_BYTES: usize = 64;

/// What the input must hold beyond the fee for the returned output to look like one.
const LEFT_LOVELACE: u64 = 1_000_000;

/// Why a proof is not the wallet's over the expected message.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProofError {
    /// The transaction or witness set could not be read at all.
    #[error("unreadable: {0}")]
    Unreadable(String),
    /// The body could still be submitted: it is not a proof, it is a transaction.
    #[error("the transaction is not one that can never be submitted")]
    Live,
    /// The body commits to other metadata than this message.
    #[error("the transaction carries a different message")]
    NotThisMessage,
    /// The body withdraws from no single key-hash reward address, so no stake key was asked for.
    #[error("the transaction asks no stake key to sign")]
    NoStakeKey,
    /// No witness verifies from the withdrawal's stake key.
    #[error("the wallet's stake key did not sign the transaction")]
    Unsigned,
}

/// Build the proof transaction for `message`, signed for by the reward address
/// `reward_address_hex` (`e1…`), spending one of `utxos_hex` — CIP-30 `getUtxos()` as it
/// answers. Hex CBOR, ready for `signTx(tx, true)`.
pub fn build(
    message: &str,
    reward_address_hex: &str,
    utxos_hex: &[String],
) -> Result<String, BuildError> {
    let reward = hex::decode(reward_address_hex)
        .map_err(|e| BuildError::RewardAddress(format!("not hex: {e}")))?;
    stake_credential(&reward)
        .ok_or_else(|| BuildError::RewardAddress("not a key-hash reward address".into()))?;
    let spent = pick(utxos_hex)?;
    let bytes = encode_tx(message, &reward, &spent, TTL_SLOT)
        .map_err(|e| BuildError::Encode(e.to_string()))?;
    Ok(hex::encode(bytes))
}

/// Why a proof could not be built.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BuildError {
    #[error("the reward address is unusable: {0}")]
    RewardAddress(String),
    /// The wallet holds no UTxO a proof can spend: every hardware wallet needs an input.
    #[error("the wallet has no plain UTxO of at least 1.2 ADA to build the proof with")]
    NoUtxo,
    #[error("could not encode the proof: {0}")]
    Encode(String),
}

/// Check a CIP-30 `signTx` witness set over a proof transaction against `expected_message`.
/// The answer is the stake key that signed, raw (32 bytes): the caller derives the stake
/// address from it and compares that to the one it was told, exactly as for a CIP-8 key.
pub fn verify(
    tx_hex: &str,
    witness_set_hex: &str,
    expected_message: &str,
) -> Result<[u8; 32], ProofError> {
    let tx_bytes =
        hex::decode(tx_hex).map_err(|e| ProofError::Unreadable(format!("tx hex: {e}")))?;
    let tx: Tx =
        minicbor::decode(&tx_bytes).map_err(|e| ProofError::Unreadable(format!("tx: {e}")))?;
    let body = &tx.transaction_body;

    match body.ttl {
        Some(ttl) if ttl <= TTL_SLOT => {}
        _ => return Err(ProofError::Live),
    }

    let expected = auxiliary_data(expected_message)
        .map_err(|e| ProofError::Unreadable(format!("metadata: {e}")))?;
    if body.auxiliary_data_hash != Some(Hasher::<256>::hash(&expected)) {
        return Err(ProofError::NotThisMessage);
    }

    let credential = match body.withdrawals.as_ref() {
        Some(withdrawals) if withdrawals.len() == 1 => withdrawals
            .keys()
            .next()
            .and_then(|account| stake_credential(account))
            .ok_or(ProofError::NoStakeKey)?,
        _ => return Err(ProofError::NoStakeKey),
    };

    let witness_bytes = hex::decode(witness_set_hex)
        .map_err(|e| ProofError::Unreadable(format!("witness hex: {e}")))?;
    let witnesses: WitnessSet = minicbor::decode(&witness_bytes)
        .map_err(|e| ProofError::Unreadable(format!("witness set: {e}")))?;

    let body_hash = Hasher::<256>::hash(body.raw_cbor());
    for witness in witnesses.vkeywitness.iter().flat_map(|set| set.iter()) {
        let (Ok(vkey), Ok(signature)) = (
            <[u8; 32]>::try_from(witness.vkey.as_slice()),
            <[u8; 64]>::try_from(witness.signature.as_slice()),
        ) else {
            continue;
        };
        if Hasher::<224>::hash(&vkey).as_ref() == credential
            && PublicKey::from(vkey).verify(body_hash, &Signature::from(signature))
        {
            return Ok(vkey);
        }
    }
    Err(ProofError::Unsigned)
}

/// The message as CIP-20 `msg` lines: one per line of text, each cut at 64 bytes on a
/// character boundary. A blank line stays, as an empty string.
pub fn metadata_lines(message: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for line in message.split('\n') {
        if line.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut rest = line;
        while !rest.is_empty() {
            let mut cut = rest.len().min(LINE_BYTES);
            while !rest.is_char_boundary(cut) {
                cut -= 1;
            }
            lines.push(rest[..cut].to_string());
            rest = &rest[cut..];
        }
    }
    lines
}

/// The auxiliary data a proof of `message` carries: `{674: {"msg": [line, …]}}`, the plain
/// Shelley metadata form. Its Blake2b-256 is what the body commits to.
fn auxiliary_data(message: &str) -> Result<Vec<u8>, encode::Error<Infallible>> {
    let lines = metadata_lines(message);
    let mut e = Encoder::new(Vec::new());
    e.map(1)?
        .u64(LABEL)?
        .map(1)?
        .str("msg")?
        .array(lines.len() as u64)?;
    for line in &lines {
        e.str(line)?;
    }
    Ok(e.into_writer())
}

/// The stake credential of a key-hash reward address: header `0xe0`/`0xe1` and 28 bytes.
fn stake_credential(reward: &[u8]) -> Option<&[u8]> {
    (reward.len() == 29 && reward[0] & 0xf0 == 0xe0).then(|| &reward[1..])
}

/// A UTxO the proof spends, read out of the wallet's CBOR.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Spent {
    tx_hash: [u8; 32],
    index: u64,
    address: Vec<u8>,
    lovelace: u64,
    /// Policy id → asset name → quantity, already in canonical order (see [`AssetName`]).
    assets: BTreeMap<Vec<u8>, BTreeMap<AssetName, u64>>,
}

/// An asset name in canonical CBOR map-key order: shorter first, then bytewise.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct AssetName {
    len: usize,
    bytes: Vec<u8>,
}

/// The UTxO a proof spends: a plain one — key address, no datum, no script — with room for
/// the fee. Pure ADA first, since a device shows every token in an output; then the most ADA.
fn pick(utxos_hex: &[String]) -> Result<Spent, BuildError> {
    utxos_hex
        .iter()
        .filter_map(|utxo| read_utxo(utxo))
        .filter(|spent| spent.lovelace >= FEE_LOVELACE + LEFT_LOVELACE)
        .max_by_key(|spent| (spent.assets.is_empty(), spent.lovelace))
        .ok_or(BuildError::NoUtxo)
}

/// One CIP-30 UTxO, if it is a plain one a proof can spend.
fn read_utxo(utxo_hex: &str) -> Option<Spent> {
    let bytes = hex::decode(utxo_hex).ok()?;
    let (input, output): (TransactionInput, TransactionOutput) = minicbor::decode(&bytes).ok()?;
    let tx_hash: [u8; 32] = input.transaction_id.as_ref().try_into().ok()?;
    let mut assets: BTreeMap<Vec<u8>, BTreeMap<AssetName, u64>> = BTreeMap::new();
    let mut hold = |policy: &[u8], name: &[u8], quantity: u64| {
        assets.entry(policy.to_vec()).or_default().insert(
            AssetName {
                len: name.len(),
                bytes: name.to_vec(),
            },
            quantity,
        );
    };

    let (address, lovelace) = match &output {
        TransactionOutput::Legacy(legacy) => {
            if legacy.datum_hash.is_some() {
                return None;
            }
            use pallas_primitives::alonzo::Value;
            let lovelace = match &legacy.amount {
                Value::Coin(coin) => *coin,
                Value::Multiasset(coin, multi) => {
                    for (policy, names) in multi.iter() {
                        for (name, quantity) in names.iter() {
                            hold(policy.as_ref(), name.as_ref(), *quantity);
                        }
                    }
                    *coin
                }
            };
            (legacy.address.to_vec(), lovelace)
        }
        TransactionOutput::PostAlonzo(post) => {
            if post.datum_option.is_some() || post.script_ref.is_some() {
                return None;
            }
            use pallas_primitives::conway::Value;
            let lovelace = match &post.value {
                Value::Coin(coin) => *coin,
                Value::Multiasset(coin, multi) => {
                    for (policy, names) in multi.iter() {
                        for (name, quantity) in names.iter() {
                            hold(policy.as_ref(), name.as_ref(), u64::from(*quantity));
                        }
                    }
                    *coin
                }
            };
            (post.address.to_vec(), lovelace)
        }
    };

    // A key payment credential: header types 0, 2, 4 and 6 (even), Shelley only.
    let header = *address.first()?;
    if header >> 4 > 7 || (header >> 4) % 2 == 1 {
        return None;
    }
    Some(Spent {
        tx_hash,
        index: input.index,
        address,
        lovelace,
        assets,
    })
}

/// `[body, {}, true, auxiliary_data]` — the body and auxiliary data in canonical form.
fn encode_tx(
    message: &str,
    reward: &[u8],
    spent: &Spent,
    ttl: u64,
) -> Result<Vec<u8>, encode::Error<Infallible>> {
    let aux = auxiliary_data(message)?;
    let aux_hash = Hasher::<256>::hash(&aux);

    let mut e = Encoder::new(Vec::new());
    e.array(4)?;

    // Body: 0 inputs, 1 outputs, 2 fee, 3 ttl, 5 withdrawals, 7 auxiliary data hash.
    e.map(6)?;
    e.u8(0)?
        .array(1)?
        .array(2)?
        .bytes(&spent.tx_hash)?
        .u64(spent.index)?;
    e.u8(1)?.array(1)?.array(2)?.bytes(&spent.address)?;
    let returned = spent.lovelace - FEE_LOVELACE;
    if spent.assets.is_empty() {
        e.u64(returned)?;
    } else {
        e.array(2)?.u64(returned)?.map(spent.assets.len() as u64)?;
        for (policy, names) in &spent.assets {
            e.bytes(policy)?.map(names.len() as u64)?;
            for (name, quantity) in names {
                e.bytes(&name.bytes)?.u64(*quantity)?;
            }
        }
    }
    e.u8(2)?.u64(FEE_LOVELACE)?;
    e.u8(3)?.u64(ttl)?;
    e.u8(5)?.map(1)?.bytes(reward)?.u64(0)?;
    e.u8(7)?.bytes(aux_hash.as_ref())?;

    // No witnesses yet; valid; the message.
    e.map(0)?;
    e.bool(true)?;
    let mut bytes = e.into_writer();
    bytes.extend_from_slice(&aux);
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pallas_crypto::key::ed25519::SecretKey;

    const MESSAGE: &str = "OG Cardano lucky dip\n\
        Prove this wallet to see the address on record for its slots.\n\
        \n\
        Wallet: stake1u87h24h6a7rt7tlzrvfgfmplw7ahg4c8szd5akl2ayawyqs7lknv3\n\
        Request: abc123\n\
        \n\
        Signing this moves nothing and costs nothing.";

    fn stake_key() -> SecretKey {
        SecretKey::from([42u8; 32])
    }

    fn reward_address(key: &SecretKey) -> Vec<u8> {
        let mut reward = vec![0xe1];
        reward.extend_from_slice(Hasher::<224>::hash(key.public_key().as_ref()).as_ref());
        reward
    }

    /// A CIP-30 UTxO: `[[tx_hash, index], [address, value]]`, a base address (type 0).
    fn utxo(seed: u8, lovelace: u64, assets: &[(&[u8], &[u8], u64)]) -> String {
        let mut e = Encoder::new(Vec::new());
        e.array(2).unwrap();
        e.array(2)
            .unwrap()
            .bytes(&[seed; 32])
            .unwrap()
            .u64(0)
            .unwrap();
        e.array(2).unwrap().bytes(&[0x01; 57]).unwrap();
        if assets.is_empty() {
            e.u64(lovelace).unwrap();
        } else {
            e.array(2).unwrap().u64(lovelace).unwrap();
            e.map(assets.len() as u64).unwrap();
            for (policy, name, quantity) in assets {
                e.bytes(policy).unwrap().map(1).unwrap();
                e.bytes(name).unwrap().u64(*quantity).unwrap();
            }
        }
        hex::encode(e.into_writer())
    }

    /// What CIP-30 `signTx` answers: `{0: [[vkey, signature], …]}` over the body's hash.
    fn witness_set(tx_hex: &str, keys: &[&SecretKey]) -> String {
        let tx_bytes = hex::decode(tx_hex).unwrap();
        let tx: Tx = minicbor::decode(&tx_bytes).unwrap();
        let body_hash = Hasher::<256>::hash(tx.transaction_body.raw_cbor());
        let mut e = Encoder::new(Vec::new());
        e.map(1)
            .unwrap()
            .u8(0)
            .unwrap()
            .array(keys.len() as u64)
            .unwrap();
        for key in keys {
            let signature = key.sign(body_hash);
            e.array(2).unwrap();
            e.bytes(key.public_key().as_ref()).unwrap();
            e.bytes(signature.as_ref()).unwrap();
        }
        hex::encode(e.into_writer())
    }

    #[test]
    fn a_built_proof_is_dead_on_arrival_and_returns_its_input() {
        let key = stake_key();
        let reward = reward_address(&key);
        let tx_hex = build(MESSAGE, &hex::encode(&reward), &[utxo(7, 5_000_000, &[])]).unwrap();

        let bytes = hex::decode(&tx_hex).unwrap();
        let tx: Tx = minicbor::decode(&bytes).unwrap();
        let body = &tx.transaction_body;
        assert_eq!(body.ttl, Some(TTL_SLOT), "a proof must be past its TTL");
        assert_eq!(body.fee, FEE_LOVELACE);
        assert_eq!(body.inputs.len(), 1);
        assert_eq!(body.outputs.len(), 1);
        let withdrawals = body.withdrawals.as_ref().unwrap();
        assert_eq!(withdrawals.len(), 1);
        let (account, amount) = withdrawals.iter().next().unwrap();
        assert_eq!(account.as_ref() as &[u8], reward.as_slice());
        assert_eq!(*amount, 0, "the withdrawal only asks for the stake key");
        match &body.outputs[0] {
            TransactionOutput::Legacy(out) => {
                assert_eq!(out.address.as_ref() as &[u8], [0x01; 57].as_slice());
                assert_eq!(
                    out.amount,
                    pallas_primitives::alonzo::Value::Coin(5_000_000 - FEE_LOVELACE),
                    "the input comes back to its own address, less the fee"
                );
            }
            other => panic!("expected the legacy output form, got {other:?}"),
        }
        assert_eq!(
            body.auxiliary_data_hash,
            Some(Hasher::<256>::hash(&auxiliary_data(MESSAGE).unwrap()))
        );
    }

    #[test]
    fn the_stake_keys_witness_verifies_for_its_message_and_nothing_else() {
        let key = stake_key();
        let payment = SecretKey::from([9u8; 32]);
        let tx_hex = build(
            MESSAGE,
            &hex::encode(reward_address(&key)),
            &[utxo(7, 5_000_000, &[])],
        )
        .unwrap();
        // The wallet witnesses the input with its payment key and the withdrawal with its stake
        // key, in whatever order it likes.
        let witnesses = witness_set(&tx_hex, &[&payment, &key]);

        assert_eq!(
            verify(&tx_hex, &witnesses, MESSAGE),
            Ok(<[u8; 32]>::try_from(key.public_key().as_ref()).unwrap())
        );
        assert_eq!(
            verify(&tx_hex, &witnesses, &MESSAGE.replace("abc123", "abc124")),
            Err(ProofError::NotThisMessage)
        );
    }

    #[test]
    fn a_proof_without_the_stake_keys_witness_is_refused() {
        let key = stake_key();
        let payment = SecretKey::from([9u8; 32]);
        let tx_hex = build(
            MESSAGE,
            &hex::encode(reward_address(&key)),
            &[utxo(7, 5_000_000, &[])],
        )
        .unwrap();
        assert_eq!(
            verify(&tx_hex, &witness_set(&tx_hex, &[&payment]), MESSAGE),
            Err(ProofError::Unsigned)
        );
    }

    #[test]
    fn a_witness_over_another_body_is_refused() {
        let key = stake_key();
        let reward = hex::encode(reward_address(&key));
        let signed = build(MESSAGE, &reward, &[utxo(7, 5_000_000, &[])]).unwrap();
        let other = build(MESSAGE, &reward, &[utxo(8, 5_000_000, &[])]).unwrap();
        assert_eq!(
            verify(&other, &witness_set(&signed, &[&key]), MESSAGE),
            Err(ProofError::Unsigned)
        );
    }

    #[test]
    fn a_transaction_that_could_land_is_not_a_proof() {
        let key = stake_key();
        let reward = reward_address(&key);
        let spent = read_utxo(&utxo(7, 5_000_000, &[])).unwrap();
        let live = hex::encode(encode_tx(MESSAGE, &reward, &spent, 200_000_000).unwrap());
        assert_eq!(
            verify(&live, &witness_set(&live, &[&key]), MESSAGE),
            Err(ProofError::Live)
        );
    }

    #[test]
    fn pure_ada_is_spent_before_a_utxo_carrying_tokens() {
        let policy = [0xaa; 28];
        let utxos = [
            utxo(1, 50_000_000, &[(&policy, b"nft", 1)]),
            utxo(2, 3_000_000, &[]),
            utxo(3, 1_000_000, &[]),
        ];
        assert_eq!(pick(&utxos).unwrap().tx_hash, [2; 32]);
        // Nothing plain big enough: the most ADA, tokens and all.
        assert_eq!(pick(&utxos[..1]).unwrap().tx_hash, [1; 32]);
        assert_eq!(pick(&utxos[2..]), Err(BuildError::NoUtxo));
    }

    #[test]
    fn assets_are_written_in_canonical_order() {
        let key = stake_key();
        let policy = [0xaa; 28];
        let mut e = Encoder::new(Vec::new());
        e.array(2).unwrap();
        e.array(2).unwrap().bytes(&[4; 32]).unwrap().u64(0).unwrap();
        e.array(2).unwrap().bytes(&[0x01; 57]).unwrap();
        e.array(2).unwrap().u64(9_000_000).unwrap().map(1).unwrap();
        // Not canonical: the longer name first.
        e.bytes(&policy).unwrap().map(2).unwrap();
        e.bytes(b"zz").unwrap().u64(1).unwrap();
        e.bytes(b"b").unwrap().u64(1).unwrap();
        let tx_hex = build(
            MESSAGE,
            &hex::encode(reward_address(&key)),
            &[hex::encode(e.into_writer())],
        )
        .unwrap();
        let bytes = hex::decode(&tx_hex).unwrap();
        let short = bytes.windows(2).position(|w| w == [0x41, b'b']).unwrap();
        let long = bytes
            .windows(3)
            .position(|w| w == [0x42, b'z', b'z'])
            .unwrap();
        assert!(short < long, "a shorter asset name sorts first");
    }

    #[test]
    fn a_script_or_datum_utxo_is_never_spent() {
        let mut e = Encoder::new(Vec::new());
        e.array(2).unwrap();
        e.array(2).unwrap().bytes(&[5; 32]).unwrap().u64(0).unwrap();
        // Type 1: a script payment credential.
        e.array(2)
            .unwrap()
            .bytes(&[0x11; 57])
            .unwrap()
            .u64(9_000_000)
            .unwrap();
        assert_eq!(read_utxo(&hex::encode(e.into_writer())), None);
    }

    #[test]
    fn lines_fit_cip20_and_keep_their_blank_lines() {
        let lines = metadata_lines(MESSAGE);
        assert!(lines.iter().all(|line| line.len() <= LINE_BYTES));
        assert_eq!(lines.iter().filter(|line| line.is_empty()).count(), 2);
        // The 67-byte wallet line is cut, and nothing is lost in the cut.
        assert_eq!(lines.concat(), MESSAGE.replace('\n', ""));
        // A multi-byte character is never split.
        let dashes = "—".repeat(30);
        assert!(
            metadata_lines(&dashes)
                .iter()
                .all(|l| l.chars().all(|c| c == '—'))
        );
    }

    #[test]
    fn a_reward_address_that_is_not_one_is_refused() {
        let utxos = [utxo(7, 5_000_000, &[])];
        assert!(matches!(
            build(MESSAGE, "zz", &utxos),
            Err(BuildError::RewardAddress(_))
        ));
        // A script stake credential (header 0xf1) has no key to sign with.
        let script = format!("f1{}", "00".repeat(28));
        assert!(matches!(
            build(MESSAGE, &script, &utxos),
            Err(BuildError::RewardAddress(_))
        ));
    }
}
