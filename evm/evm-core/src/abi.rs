//! The ABI, as far as the calls here need it — and no further.
//!
//! **Reading:** a return of one static word (an address, a `uint256`, a
//! `bool`, a `bytes32`), or one `string`.
//!
//! **Writing:** a call whose arguments are static words or `string`/`bytes`,
//! laid out head then tail as the spec gives dynamic values ([`Function`]).
//!
//! No tuples and no arrays. A signature that names one is refused
//! ([`AbiError::UnsupportedType`]), never guessed at. `string` was the
//! deliberate step past one-word returns — `setBaseURI(string)` and reading a
//! `tokenURI` back are what needed it. The next type is the next decision:
//! here, or a full ABI crate.

use std::fmt;

use crate::address::{Address, AddressError};
use crate::hex::{self, HexError};
use crate::log::HexData;
use crate::selector;
use crate::uint256::{U256, U256Error};

/// How many bytes an ABI word is.
pub const WORD: usize = 32;

/// The parameter types [`Function`] encodes, as a canonical signature names them.
/// Beside these, any `uint<N>` (`N` a multiple of 8, up to 256) — see [`uint_bits`].
const SUPPORTED: &[&str] = &[
    "address",
    "uint256",
    "bool",
    "bytes32",
    "string",
    "bytes",
    "address[]",
];

/// The width of a `uint<N>` parameter, when `param` is one Solidity accepts.
fn uint_bits(param: &str) -> Option<u16> {
    let digits = param.strip_prefix("uint")?;
    if digits.starts_with('0') {
        return None;
    }
    let bits: u16 = digits.parse().ok()?;
    (bits.is_multiple_of(8) && (8..=256).contains(&bits)).then_some(bits)
}

/// Whether `arg` may stand for a parameter of type `param`. A [`AbiValue::Uint`]
/// stands for any `uint<N>`; whether it fits is [`fits`]'s question.
fn accepts(param: &str, arg: &AbiValue) -> bool {
    match arg {
        AbiValue::Uint(_) => uint_bits(param).is_some(),
        _ => arg.type_name() == param,
    }
}

/// Whether `arg` fits `param`'s width: a `uint48` argument with bits above its
/// low 48 is a different number by the time the contract reads it.
fn fits(param: &str, arg: &AbiValue) -> bool {
    let (AbiValue::Uint(value), Some(bits)) = (arg, uint_bits(param)) else {
        return true;
    };
    let unused = WORD - usize::from(bits / 8);
    value.as_bytes()[..unused].iter().all(|byte| *byte == 0)
}

/// Why a value was not the shape the ABI or the call promised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbiError {
    /// The call returned no data at all. On most nodes this is what a call to a
    /// selector the contract does not implement produces.
    NoData,
    /// The data was not the length the call's return type requires.
    WrongLength { expected: usize, got: usize },
    /// A return that should be an address carried bits above its low twenty bytes.
    /// Almost always a `uint256` return decoded as an address.
    NotAnAddress,
    /// A log had the wrong number of indexed words for the event.
    WrongTopics { expected: &'static str, got: usize },
    /// A log's first indexed word was not the event this decoder reads.
    WrongEvent { expected: &'static str, got: String },
    /// Malformed hex.
    Hex(HexError),
    /// A malformed address.
    Address(AddressError),
    /// A token id that was not a 256-bit integer.
    Uint(U256Error),
    /// A signature that is not `name(type,…)`.
    BadSignature(String),
    /// A parameter type this encoder does not write — a tuple, an array, or a
    /// non-canonical spelling such as `uint` for `uint256`.
    UnsupportedType(String),
    /// More or fewer arguments than the signature has parameters.
    ArgumentCount { expected: usize, got: usize },
    /// An argument of a different type from its parameter.
    ArgumentType {
        index: usize,
        expected: String,
        got: &'static str,
    },
    /// A number too large for its parameter's width (`uint48`, `uint8`, …).
    TooWide { index: usize, expected: String },
    /// A dynamic value's offset or length points outside the data.
    OutOfRange,
    /// A `string` return that is not UTF-8.
    NotUtf8,
}

impl fmt::Display for AbiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoData => formatter.write_str("the call returned no data"),
            Self::WrongLength { expected, got } => {
                write!(formatter, "expected {expected} bytes, got {got}")
            }
            Self::NotAnAddress => formatter
                .write_str("the word is not an address: bits above the low 20 bytes are set"),
            Self::WrongTopics { expected, got } => write!(
                formatter,
                "this event should have {expected} indexed words, got {got}"
            ),
            Self::WrongEvent { expected, got } => {
                write!(formatter, "not a {expected}: topics[0] is {got}")
            }
            Self::Hex(error) => write!(formatter, "{error}"),
            Self::Address(error) => write!(formatter, "{error}"),
            Self::Uint(error) => write!(formatter, "{error}"),
            Self::BadSignature(signature) => {
                write!(formatter, "not a function signature: {signature:?}")
            }
            Self::UnsupportedType(name) => write!(
                formatter,
                "parameter type {name:?} is not one this encoder writes ({}, uint8…uint256)",
                SUPPORTED.join(", ")
            ),
            Self::ArgumentCount { expected, got } => {
                write!(formatter, "expected {expected} arguments, got {got}")
            }
            Self::ArgumentType {
                index,
                expected,
                got,
            } => write!(
                formatter,
                "argument {index} should be {expected}, got {got}"
            ),
            Self::TooWide { index, expected } => {
                write!(formatter, "argument {index} does not fit in a {expected}")
            }
            Self::OutOfRange => {
                formatter.write_str("a dynamic value's offset or length is outside the data")
            }
            Self::NotUtf8 => formatter.write_str("the string is not UTF-8"),
        }
    }
}

impl std::error::Error for AbiError {}

impl From<HexError> for AbiError {
    fn from(error: HexError) -> Self {
        Self::Hex(error)
    }
}

impl From<AddressError> for AbiError {
    fn from(error: AddressError) -> Self {
        Self::Address(error)
    }
}

impl From<U256Error> for AbiError {
    fn from(error: U256Error) -> Self {
        Self::Uint(error)
    }
}

/// One argument to a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbiValue {
    Address(Address),
    Uint(U256),
    Bool(bool),
    Bytes32([u8; WORD]),
    String(String),
    Bytes(Vec<u8>),
    /// `address[]`: dynamic, so it goes in the tail as a length and one word
    /// per address.
    AddressArray(Vec<Address>),
}

impl AbiValue {
    /// The canonical type name a signature uses for it. A [`Self::Uint`] is
    /// named `uint256` here, and also encodes for a narrower `uint<N>`
    /// parameter it fits.
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Address(_) => "address",
            Self::Uint(_) => "uint256",
            Self::Bool(_) => "bool",
            Self::Bytes32(_) => "bytes32",
            Self::String(_) => "string",
            Self::Bytes(_) => "bytes",
            Self::AddressArray(_) => "address[]",
        }
    }

    /// Its word, when it is static; `None` for a dynamic value, which goes in
    /// the tail.
    fn static_word(&self) -> Option<[u8; WORD]> {
        match self {
            Self::Address(address) => Some(address.to_word()),
            Self::Uint(value) => Some(*value.as_bytes()),
            Self::Bool(flag) => Some(*U256::from_u64(u64::from(*flag)).as_bytes()),
            Self::Bytes32(word) => Some(*word),
            Self::String(_) | Self::Bytes(_) | Self::AddressArray(_) => None,
        }
    }

    /// A dynamic value's tail: its length, then its bytes padded to a word —
    /// or, for an array, its length then one word per element.
    fn tail(&self) -> Vec<u8> {
        let bytes: &[u8] = match self {
            Self::String(text) => text.as_bytes(),
            Self::Bytes(bytes) => bytes,
            Self::AddressArray(addresses) => {
                let mut out = Vec::with_capacity(WORD * (1 + addresses.len()));
                out.extend_from_slice(U256::from_u64(addresses.len() as u64).as_bytes());
                for address in addresses {
                    out.extend_from_slice(&address.to_word());
                }
                return out;
            }
            _ => return Vec::new(),
        };
        let padded = bytes.len().div_ceil(WORD) * WORD;
        let mut out = Vec::with_capacity(WORD + padded);
        out.extend_from_slice(U256::from_u64(bytes.len() as u64).as_bytes());
        out.extend_from_slice(bytes);
        out.resize(WORD + padded, 0);
        out
    }
}

/// A function, by its canonical signature: what it is called, the selector
/// that calls it, and the calldata for a set of arguments.
///
/// The signature is checked on the way in, and every argument against its
/// parameter, so calldata that reaches a wallet is calldata for the function
/// the reader is told it calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Function {
    signature: String,
    params: Vec<String>,
    selector: [u8; 4],
}

impl Function {
    /// Reads `name(type,type)`, canonical: no spaces, no parameter names, and
    /// `uint256` rather than `uint`.
    pub fn parse(signature: &str) -> Result<Self, AbiError> {
        let bad = || AbiError::BadSignature(signature.to_owned());
        let (name, rest) = signature.split_once('(').ok_or_else(bad)?;
        let inner = rest.strip_suffix(')').ok_or_else(bad)?;
        let name_ok = !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
        if !name_ok {
            return Err(bad());
        }
        let params: Vec<String> = if inner.is_empty() {
            Vec::new()
        } else {
            inner.split(',').map(str::to_owned).collect()
        };
        for param in &params {
            if param.is_empty() || param.contains(' ') {
                return Err(bad());
            }
            if !SUPPORTED.contains(&param.as_str()) && uint_bits(param).is_none() {
                return Err(AbiError::UnsupportedType(param.clone()));
            }
        }
        Ok(Self {
            signature: signature.to_owned(),
            params,
            selector: selector::selector(signature),
        })
    }

    /// The canonical signature, as given.
    pub fn signature(&self) -> &str {
        &self.signature
    }

    pub fn selector(&self) -> [u8; 4] {
        self.selector
    }

    /// The calldata: the selector, then the arguments' head, then their tail.
    pub fn encode(&self, args: &[AbiValue]) -> Result<HexData, AbiError> {
        if args.len() != self.params.len() {
            return Err(AbiError::ArgumentCount {
                expected: self.params.len(),
                got: args.len(),
            });
        }
        for (index, (arg, param)) in args.iter().zip(&self.params).enumerate() {
            if !accepts(param, arg) {
                return Err(AbiError::ArgumentType {
                    index,
                    expected: param.clone(),
                    got: arg.type_name(),
                });
            }
            if !fits(param, arg) {
                return Err(AbiError::TooWide {
                    index,
                    expected: param.clone(),
                });
            }
        }

        let encoded = encode(args);
        let mut data = Vec::with_capacity(4 + encoded.len());
        data.extend_from_slice(&self.selector);
        data.extend(encoded);
        Ok(HexData::from_bytes(&data))
    }
}

/// Values laid out as the ABI lays out a call's arguments or a function's
/// return: the head (static words, and offsets for dynamic values), then the
/// tail. What a contract returns for `string baseURI()` is `encode` of that
/// one string — which is how a read-back is compared with what was sent.
pub fn encode(args: &[AbiValue]) -> Vec<u8> {
    let head_len = args.len() * WORD;
    let mut head = Vec::with_capacity(head_len);
    let mut tail = Vec::new();
    for arg in args {
        match arg.static_word() {
            Some(word) => head.extend_from_slice(&word),
            None => {
                // The offset counts from the start of the values, not from
                // a selector.
                let offset = U256::from_u64((head_len + tail.len()) as u64);
                head.extend_from_slice(offset.as_bytes());
                tail.extend(arg.tail());
            }
        }
    }
    head.extend(tail);
    head
}

/// Builds calldata from a four-byte selector (`0x…`) and one word (`0x…`, 64
/// digits).
pub fn calldata(selector: &str, word: &str) -> Result<HexData, AbiError> {
    HexData::new(format!("{selector}{}", &word[2..])).map_err(AbiError::from)
}

/// Builds calldata from a selector and static words — for the calls whose
/// arguments are all one word each, where nothing can mismatch.
pub fn static_call(selector: [u8; 4], words: &[[u8; WORD]]) -> HexData {
    let mut data = Vec::with_capacity(4 + words.len() * WORD);
    data.extend_from_slice(&selector);
    for word in words {
        data.extend_from_slice(word);
    }
    HexData::from_bytes(&data)
}

/// Decodes a call's result into its single word.
pub fn single_word(data: &HexData) -> Result<[u8; WORD], AbiError> {
    let bytes = data.decode()?;
    if bytes.is_empty() {
        return Err(AbiError::NoData);
    }
    if bytes.len() != WORD {
        return Err(AbiError::WrongLength {
            expected: WORD,
            got: bytes.len(),
        });
    }

    let mut word = [0u8; WORD];
    word.copy_from_slice(&bytes);
    Ok(word)
}

/// Reads the big-endian word at a position.
pub fn word_at(bytes: &[u8], index: usize) -> Result<[u8; WORD], AbiError> {
    let start = index * WORD;
    let end = start + WORD;
    if bytes.len() < end {
        return Err(AbiError::WrongLength {
            expected: end,
            got: bytes.len(),
        });
    }

    let mut word = [0u8; WORD];
    word.copy_from_slice(&bytes[start..end]);
    Ok(word)
}

/// Reads an address from a word, refusing one with bits above its low twenty bytes.
///
/// Strict on purpose: a lenient read is what lets a `uint256` return be mistaken
/// for an address without anything saying so.
pub fn address(word: &[u8; WORD]) -> Result<Address, AbiError> {
    if word[..WORD - 20].iter().any(|byte| *byte != 0) {
        return Err(AbiError::NotAnAddress);
    }
    Address::parse(&hex::to_hex(&word[WORD - 20..])).map_err(AbiError::from)
}

/// Reads a `uint256` from a word.
pub fn uint(word: &[u8; WORD]) -> U256 {
    U256::from_word(*word)
}

/// Reads a `bool` from a word. Anything non-zero is true, as Solidity's decoder
/// does.
pub fn boolean(word: &[u8; WORD]) -> bool {
    word.iter().any(|byte| *byte != 0)
}

/// Decodes a call that returns one `string`: an offset, then at that offset a
/// length and the bytes.
pub fn string(data: &HexData) -> Result<String, AbiError> {
    let bytes = data.decode()?;
    if bytes.is_empty() {
        return Err(AbiError::NoData);
    }
    let offset = word_usize(&word_at(&bytes, 0)?)?;
    if offset % WORD != 0 {
        return Err(AbiError::OutOfRange);
    }
    let length = word_usize(&word_at(&bytes, offset / WORD)?)?;
    let start = offset + WORD;
    let end = start.checked_add(length).ok_or(AbiError::OutOfRange)?;
    let text = bytes.get(start..end).ok_or(AbiError::OutOfRange)?;
    String::from_utf8(text.to_vec()).map_err(|_| AbiError::NotUtf8)
}

/// A word that is a byte count or offset, refused when it cannot be one.
fn word_usize(word: &[u8; WORD]) -> Result<usize, AbiError> {
    U256::from_word(*word)
        .to_u64()
        .and_then(|value| usize::try_from(value).ok())
        .ok_or(AbiError::OutOfRange)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word_from(hex_digits: &str) -> [u8; WORD] {
        let bytes = hex::decode(&format!("0x{hex_digits:0>64}")).unwrap();
        let mut word = [0u8; WORD];
        word.copy_from_slice(&bytes);
        word
    }

    #[test]
    fn an_address_comes_out_of_its_word() {
        let word = word_from("7980aa64093853cb78c927e05b88fed96e945f81");
        assert_eq!(
            address(&word).unwrap().as_str(),
            "0x7980aa64093853cb78c927e05b88fed96e945f81"
        );
    }

    #[test]
    fn a_word_with_bits_above_the_low_twenty_bytes_is_not_an_address() {
        // A `uint256` return read as an address. There is no address in it, and
        // saying so is the point of the check.
        let word = word_from("1000000000000000000000000000000000000000000000000000000000000000");
        assert_eq!(address(&word).unwrap_err(), AbiError::NotAnAddress);
    }

    #[test]
    fn a_uint_and_a_bool_come_out_of_their_words() {
        assert_eq!(uint(&word_from("4d2")).to_decimal(), "1234");
        assert!(boolean(&word_from("1")));
        assert!(!boolean(&word_from("0")));
    }

    #[test]
    fn a_call_with_no_data_says_so() {
        assert_eq!(
            single_word(&HexData::new("0x").unwrap()).unwrap_err(),
            AbiError::NoData
        );
    }

    #[test]
    fn a_call_with_the_wrong_length_says_how_long_it_was() {
        let data = HexData::new("0x0011").unwrap();
        assert_eq!(
            single_word(&data).unwrap_err(),
            AbiError::WrongLength {
                expected: 32,
                got: 2
            }
        );
    }

    /// The provenance page's calldata, which was dry-run against the live
    /// contract from its owner.
    #[test]
    fn a_bytes32_call_is_the_selector_and_the_word() {
        let hash = "e0fab9ae46f430246c9aa773d6298992e165cec3be7153107cd0532d329ab19d";
        let call = Function::parse("setProvenanceHash(bytes32)").unwrap();
        let data = call.encode(&[AbiValue::Bytes32(word_from(hash))]).unwrap();
        assert_eq!(data.as_str(), format!("0x099b6bfa{hash}"));
    }

    #[test]
    fn a_string_argument_goes_in_the_tail_behind_its_offset() {
        let call = Function::parse("setBaseURI(string)").unwrap();
        let data = call
            .encode(&[AbiValue::String("ipfs://bafy/".into())])
            .unwrap();
        let text = hex::encode(b"ipfs://bafy/");
        let expected = format!(
            "0x{}{:0>64}{:0>64}{text:0<64}",
            hex::encode(&call.selector()),
            "20",
            "c",
        );
        assert_eq!(data.as_str(), expected);
    }

    #[test]
    fn static_and_dynamic_arguments_interleave_with_offsets_past_the_head() {
        let call = Function::parse("f(uint256,string,bool)").unwrap();
        let data = call
            .encode(&[
                AbiValue::Uint(U256::from_u64(7)),
                AbiValue::String("hi".into()),
                AbiValue::Bool(true),
            ])
            .unwrap();
        let expected = format!(
            "0x{}{:0>64}{:0>64}{:0>64}{:0>64}{:0<64}",
            hex::encode(&call.selector()),
            "7",
            "60", // three head words
            "1",
            "2",
            hex::encode(b"hi"),
        );
        assert_eq!(data.as_str(), expected);
    }

    #[test]
    fn arguments_are_checked_against_the_signature() {
        let call = Function::parse("safeTransferFrom(address,address,uint256)").unwrap();
        assert_eq!(
            call.encode(&[AbiValue::Bool(true)]).unwrap_err(),
            AbiError::ArgumentCount {
                expected: 3,
                got: 1
            }
        );
        let someone = AbiValue::Address(Address::parse(Address::ZERO).unwrap());
        assert_eq!(
            call.encode(&[
                someone.clone(),
                AbiValue::Uint(U256::ZERO),
                AbiValue::Uint(U256::ZERO)
            ])
            .unwrap_err(),
            AbiError::ArgumentType {
                index: 1,
                expected: "address".into(),
                got: "uint256"
            }
        );
    }

    #[test]
    fn a_signature_the_encoder_cannot_honour_is_refused() {
        assert_eq!(
            Function::parse("f(uint)").unwrap_err(),
            AbiError::UnsupportedType("uint".into())
        );
        assert_eq!(
            Function::parse("f(uint256[])").unwrap_err(),
            AbiError::UnsupportedType("uint256[]".into())
        );
        assert!(matches!(
            Function::parse("f(address to)").unwrap_err(),
            AbiError::BadSignature(_)
        ));
        assert!(matches!(
            Function::parse("noparens").unwrap_err(),
            AbiError::BadSignature(_)
        ));
        assert!(Function::parse("totalSupply()").is_ok());
    }

    /// Limit Break's transfer validator (`0x721c008f…`) on Robinhood Chain:
    /// this layout, sent from an account that does not own list 0, reverted
    /// with `CallerDoesNotOwnList()` on 2026-12-13 — the contract decoded the
    /// arguments and got as far as the owner check.
    #[test]
    fn narrow_uints_and_an_address_array_encode_as_solidity_lays_them_out() {
        let call = Function::parse("addAccountsToList(uint48,uint8,address[])").unwrap();
        assert_eq!(hex::encode(&call.selector()), "66e8304a");
        let raffle = Address::parse("0x4f162E43cDdF34Ac46cD3D5eA35176c1612AdBd8").unwrap();
        let data = call
            .encode(&[
                AbiValue::Uint(U256::from_u64(0)),
                AbiValue::Uint(U256::from_u64(1)),
                AbiValue::AddressArray(vec![raffle]),
            ])
            .unwrap();
        let expected = format!(
            "0x66e8304a{:0>64}{:0>64}{:0>64}{:0>64}{:0>64}",
            "0", "1", "60", "1", "4f162e43cddf34ac46cd3d5ea35176c1612adbd8",
        );
        assert_eq!(data.as_str(), expected);
    }

    #[test]
    fn a_number_wider_than_its_parameter_is_refused() {
        let call = Function::parse("f(uint8)").unwrap();
        assert!(call.encode(&[AbiValue::Uint(U256::from_u64(255))]).is_ok());
        assert_eq!(
            call.encode(&[AbiValue::Uint(U256::from_u64(256))])
                .unwrap_err(),
            AbiError::TooWide {
                index: 0,
                expected: "uint8".into()
            }
        );
    }

    #[test]
    fn only_widths_solidity_has_are_uints() {
        for bad in ["uint0", "uint7", "uint264", "uint08", "uintx"] {
            assert_eq!(
                Function::parse(&format!("f({bad})")).unwrap_err(),
                AbiError::UnsupportedType(bad.into()),
                "{bad}"
            );
        }
        assert!(Function::parse("f(uint48,uint8,uint160)").is_ok());
    }

    #[test]
    fn a_string_return_decodes() {
        let text = hex::encode(b"ipfs://bafy/1.json");
        let data = HexData::new(format!("0x{:0>64}{:0>64}{text:0<64}", "20", "12")).unwrap();
        assert_eq!(string(&data).unwrap(), "ipfs://bafy/1.json");
    }

    #[test]
    fn an_encoded_string_is_what_a_string_return_decodes_from() {
        let encoded = HexData::from_bytes(&encode(&[AbiValue::String("ipfs://bafy/".into())]));
        assert_eq!(string(&encoded).unwrap(), "ipfs://bafy/");
    }

    #[test]
    fn a_string_return_that_overruns_its_data_is_refused() {
        let data = HexData::new(format!("0x{:0>64}{:0>64}", "20", "40")).unwrap();
        assert_eq!(string(&data).unwrap_err(), AbiError::OutOfRange);
    }
}
