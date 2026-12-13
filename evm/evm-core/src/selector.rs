//! Keccak-256, and the two things the ABI derives from it: a function's
//! four-byte selector and an event's topic.
//!
//! Computed, not looked up, so a new call needs no constant written from
//! memory. The constants that do exist ([`crate::erc721`]'s selectors and
//! topic) are pinned by tests against this function *and* against EIP-721's
//! own interface id, so a wrong one fails twice.

use sha3::{Digest, Keccak256};

use crate::log::LogTopic;

/// Keccak-256 — Ethereum's, not NIST SHA3-256, whose padding differs.
pub fn keccak256(bytes: &[u8]) -> [u8; 32] {
    Keccak256::digest(bytes).into()
}

/// A function's selector: the first four bytes of the keccak of its canonical
/// signature, `name(type,type)` with no spaces and no parameter names.
pub fn selector(signature: &str) -> [u8; 4] {
    let digest = keccak256(signature.as_bytes());
    [digest[0], digest[1], digest[2], digest[3]]
}

/// An event's `topics[0]`: the whole keccak of its canonical signature.
pub fn event_topic(signature: &str) -> LogTopic {
    LogTopic::from_word(keccak256(signature.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hex;

    #[test]
    fn keccak_is_ethereums_and_not_nist_sha3() {
        // keccak256("") — NIST SHA3-256 of "" is a7ffc6f8…, which is the bug
        // this test exists to catch.
        assert_eq!(
            hex::encode(&keccak256(b"")),
            "c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"
        );
    }

    /// Selectors every ERC-721 tool and the provenance page already use.
    #[test]
    fn selectors_match_the_ones_already_in_use() {
        for (signature, expected) in [
            ("ownerOf(uint256)", "6352211e"),
            ("balanceOf(address)", "70a08231"),
            ("totalSupply()", "18160ddd"),
            ("tokenURI(uint256)", "c87b56dd"),
            ("transfer(address,uint256)", "a9059cbb"),
            ("supportsInterface(bytes4)", "01ffc9a7"),
            ("setProvenanceHash(bytes32)", "099b6bfa"),
            ("provenanceHash()", "c6ab67a3"),
        ] {
            assert_eq!(hex::encode(&selector(signature)), expected, "{signature}");
        }
    }

    #[test]
    fn the_transfer_topic_is_the_events_keccak() {
        assert_eq!(
            event_topic("Transfer(address,address,uint256)").as_str(),
            "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef"
        );
    }
}
