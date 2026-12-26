//! IPFS: content addressed by its own bytes.
//!
//! [`file_cid`] is the CID `ipfs add` gives a file, worked out from the
//! file's bytes alone — no node, no I/O — so a release tool can know what a
//! file's CID will be before uploading it, and check that the CID an upload
//! service hands back is the one the bytes have.
//!
//! Two [`Profile`]s, each matching one `ipfs add` setting exactly (pinned by
//! tests to CIDs kubo 0.43 produced for the same bytes): fixed 256 KiB
//! chunks, a balanced DAG of at most 174 links per node, sha2-256.
//!
//! - [`Profile::V1`] — `ipfs add --cid-version 1`: raw leaves, CIDv1 base32
//!   (`bafkrei…` for a file of one chunk, `bafybei…` above). Pinata's v3
//!   upload makes this by default (its `cid_version = "v1"`).
//! - [`Profile::V0`] — plain `ipfs add`: dag-pb leaves, CIDv0 base58
//!   (`Qm…`). Pinata's `cid_version = "v0"`; what the hodlcroft viewer
//!   checks older on-chain CIDs against.
//!
//! A file only: a folder's CID needs a UnixFS directory node over these,
//! which this module does not build.

use std::fmt;

use sha2::{Digest, Sha256};

use crate::{Error, Result};

/// Bytes per leaf: kubo's default fixed-size chunker.
pub const CHUNK_SIZE: usize = 256 * 1024;

/// Most links one DAG node holds: kubo's balanced-layout default.
pub const MAX_LINKS: usize = 174;

const RAW: u8 = 0x55;
const DAG_PB: u8 = 0x70;
const SHA2_256: u8 = 0x12;
const UNIXFS_FILE: u64 = 2;

const BASE32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
const BASE58: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

/// An IPFS content id, in the two shapes `ipfs add` (and Pinata) give a file
/// or folder hashed with sha2-256: CIDv1 in base32 (`b…`, 59 characters) or
/// CIDv0 (`Qm…`, 46 characters of base58).
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Cid(String);

impl Cid {
    pub fn parse(text: &str) -> Result<Self> {
        let v1 =
            text.len() == 59 && text.starts_with('b') && text.bytes().all(|b| BASE32.contains(&b));
        let v0 =
            text.len() == 46 && text.starts_with("Qm") && text.bytes().all(|b| BASE58.contains(&b));
        if v1 || v0 {
            Ok(Self(text.to_string()))
        } else {
            Err(Error(format!(
                "`{text}` is not a sha2-256 CID (v1 base32 `b…` or v0 `Qm…`)"
            )))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Cid {
    type Error = Error;

    fn try_from(text: String) -> Result<Self> {
        Self::parse(&text)
    }
}

impl From<Cid> for String {
    fn from(cid: Cid) -> Self {
        cid.0
    }
}

impl fmt::Display for Cid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which `ipfs add` setting the CID is to match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// `ipfs add --cid-version 1`: raw leaves, CIDv1.
    V1,
    /// `ipfs add`: dag-pb leaves, CIDv0.
    V0,
}

/// The CID `ipfs add` gives `data` under `profile`.
pub fn file_cid(data: &[u8], profile: Profile) -> Cid {
    let mut level: Vec<Link> = if data.is_empty() {
        vec![leaf(&[], profile)]
    } else {
        data.chunks(CHUNK_SIZE)
            .map(|chunk| leaf(chunk, profile))
            .collect()
    };
    while level.len() > 1 {
        level = level
            .chunks(MAX_LINKS)
            .map(|children| parent(children, profile))
            .collect();
    }
    let root = &level[0];
    // Built here in one of the two shapes `Cid::parse` accepts, so it is
    // constructed directly rather than parsed back.
    Cid(match profile {
        Profile::V0 => base58(&root.cid),
        Profile::V1 => format!("b{}", base32(&root.cid)),
    })
}

/// A block as its parent links to it.
struct Link {
    /// The binary CID (for CIDv0, the bare multihash).
    cid: Vec<u8>,
    /// The serialized size of the block and everything under it.
    tsize: u64,
    /// The file bytes under it.
    filesize: u64,
}

fn leaf(chunk: &[u8], profile: Profile) -> Link {
    let filesize = chunk.len() as u64;
    match profile {
        Profile::V1 => Link {
            cid: cid_v1(RAW, chunk),
            tsize: filesize,
            filesize,
        },
        Profile::V0 => {
            let mut unixfs = Vec::new();
            put_varint_field(&mut unixfs, 1, UNIXFS_FILE);
            // kubo writes no data field for an empty file, only its size.
            if !chunk.is_empty() {
                put_bytes_field(&mut unixfs, 2, chunk);
            }
            put_varint_field(&mut unixfs, 3, filesize);
            let mut node = Vec::new();
            put_bytes_field(&mut node, 1, &unixfs);
            Link {
                cid: multihash(&node),
                tsize: node.len() as u64,
                filesize,
            }
        }
    }
}

fn parent(children: &[Link], profile: Profile) -> Link {
    let filesize = children.iter().map(|c| c.filesize).sum();
    let mut unixfs = Vec::new();
    put_varint_field(&mut unixfs, 1, UNIXFS_FILE);
    put_varint_field(&mut unixfs, 3, filesize);
    for child in children {
        put_varint_field(&mut unixfs, 4, child.filesize);
    }
    // dag-pb's canonical form puts the links (field 2) before the data
    // (field 1), against protobuf's usual field order.
    let mut node = Vec::new();
    for child in children {
        let mut link = Vec::new();
        put_bytes_field(&mut link, 1, &child.cid);
        put_bytes_field(&mut link, 2, b"");
        put_varint_field(&mut link, 3, child.tsize);
        put_bytes_field(&mut node, 2, &link);
    }
    put_bytes_field(&mut node, 1, &unixfs);
    let cid = match profile {
        Profile::V0 => multihash(&node),
        Profile::V1 => cid_v1(DAG_PB, &node),
    };
    Link {
        cid,
        tsize: node.len() as u64 + children.iter().map(|c| c.tsize).sum::<u64>(),
        filesize,
    }
}

fn multihash(block: &[u8]) -> Vec<u8> {
    let mut out = vec![SHA2_256, 32];
    out.extend_from_slice(&Sha256::digest(block));
    out
}

fn cid_v1(codec: u8, block: &[u8]) -> Vec<u8> {
    let mut out = vec![1, codec];
    out.extend(multihash(block));
    out
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn put_varint_field(out: &mut Vec<u8>, field: u64, value: u64) {
    put_varint(out, field << 3);
    put_varint(out, value);
}

fn put_bytes_field(out: &mut Vec<u8>, field: u64, bytes: &[u8]) {
    put_varint(out, (field << 3) | 2);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

/// RFC 4648 base32, lowercase, unpadded — multibase `b`.
fn base32(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 8 / 5 + 1);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for &byte in bytes {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(BASE32[((buffer >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(BASE32[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// Bitcoin's base58 — how a CIDv0 is written.
fn base58(bytes: &[u8]) -> String {
    let mut digits: Vec<u8> = Vec::new();
    for &byte in bytes {
        let mut carry = u32::from(byte);
        for digit in digits.iter_mut() {
            carry += u32::from(*digit) << 8;
            *digit = (carry % 58) as u8;
            carry /= 58;
        }
        while carry > 0 {
            digits.push((carry % 58) as u8);
            carry /= 58;
        }
    }
    let zeros = bytes.iter().take_while(|&&b| b == 0).count();
    std::iter::repeat_n('1', zeros)
        .chain(digits.iter().rev().map(|&d| BASE58[d as usize] as char))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `yes abcdefghij | head -c <len>`: text that is not all one byte.
    fn yes(len: usize) -> Vec<u8> {
        b"abcdefghij\n".iter().copied().cycle().take(len).collect()
    }

    /// Every CID here is what `ipfs add -Q --only-hash [--cid-version 1]`
    /// (kubo 0.43.1) printed for the same bytes, 2026-11-30.
    fn kubo_vectors() -> Vec<(&'static str, Vec<u8>, &'static str, &'static str)> {
        vec![
            (
                "empty",
                Vec::new(),
                "bafkreihdwdcefgh4dqkjv67uzcmw7ojee6xedzdetojuzjevtenxquvyku",
                "QmbFMke1KXqnYyBBWxB74N4c5SBnJMVAiMNRcGu6x1AwQH",
            ),
            (
                "13 bytes",
                b"Hello, World!".to_vec(),
                "bafkreig77vqcdozl2wyk6z3cscaj5q5fggi53aoh64fewkdiri3cdauyn4",
                "QmZoBFCYa4gJRYhpKuVWXon461apqQYKb7FUqS2h9HPM3e",
            ),
            (
                "exactly one chunk",
                vec![0; CHUNK_SIZE],
                "bafkreiekhhjkxu4ztk3tyng3er3ijhg56mb44oe3gwbgquhzu4afrg2ksa",
                "QmRk1rduJvo5DfEYAaLobS2za9tDszk35hzaNSDCJ74DA7",
            ),
            (
                "two chunks",
                vec![0; 2 * CHUNK_SIZE],
                "bafybeig5axbv7uxiwv63kn6qvegw5vbz2tlgv4nhz4crv6g3f3rat7ttsi",
                "QmeBAFpC3fbNhVMsExM8uS23gKmiaPQJbNu5rFEKDGdhcW",
            ),
            (
                "a short last chunk",
                yes(1_000_000),
                "bafybeie24dbxb6jpi3tk6ltfdvakeonrbe4glmyn6hw67dbyix53pqooaq",
                "QmZGoEu2Pdk8noTuX8qDPbc7ajCB5hFiC48Jvgb2AYKFL2",
            ),
            (
                "one leaf past a full node (two levels)",
                yes(MAX_LINKS * CHUNK_SIZE + 1),
                "bafybeiacgtwylzg6bqbozazfmqitpfsyar2ekwe4jxrgcwa32psr6hh5q4",
                "QmapmVircpgWEEvGCqPugAvJLwhUnFpmEkVHCvuS9CFSQc",
            ),
        ]
    }

    #[test]
    fn a_file_gets_the_cid_kubo_gives_it() {
        for (what, bytes, v1, v0) in kubo_vectors() {
            assert_eq!(file_cid(&bytes, Profile::V1).as_str(), v1, "{what}, CIDv1");
            assert_eq!(file_cid(&bytes, Profile::V0).as_str(), v0, "{what}, CIDv0");
        }
    }

    /// Every CID `file_cid` makes is one `Cid::parse` accepts, so building
    /// it directly can never make a `Cid` the parser would refuse.
    #[test]
    fn every_cid_made_here_parses() {
        for (what, bytes, _, _) in kubo_vectors() {
            for profile in [Profile::V1, Profile::V0] {
                let cid = file_cid(&bytes, profile);
                assert_eq!(Cid::parse(cid.as_str()).as_ref(), Ok(&cid), "{what}");
            }
        }
    }

    #[test]
    fn only_sha256_cid_shapes_parse() {
        let (_, _, v1, v0) = &kubo_vectors()[1];
        for bad in [
            &v1.to_uppercase(),
            &v1[..58],
            &format!("{v1}a"),
            &format!("{}1", &v1[..58]),
            &v0[..45],
            &format!("{}0", &v0[..45]),
            &format!("Qn{}", &v0[2..]),
            "",
        ] {
            assert!(Cid::parse(bad).is_err(), "accepted: {bad}");
        }
    }

    #[test]
    fn base32_matches_rfc_4648() {
        // RFC 4648 §10, lowercased and unpadded.
        for (input, expected) in [
            ("", ""),
            ("f", "my"),
            ("fo", "mzxq"),
            ("foo", "mzxw6"),
            ("foob", "mzxw6yq"),
            ("fooba", "mzxw6ytb"),
            ("foobar", "mzxw6ytboi"),
        ] {
            assert_eq!(base32(input.as_bytes()), expected, "{input:?}");
        }
    }

    #[test]
    fn base58_keeps_leading_zero_bytes() {
        assert_eq!(base58(&[0, 0, 1]), "112");
        assert_eq!(base58(b"hello world"), "StV1DL6CwTryKyV");
    }
}
