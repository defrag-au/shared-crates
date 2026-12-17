//! Sign-In with Ethereum (EIP-4361): the plain-text message a wallet signs to
//! prove it holds an account to a site, and the fields a site rebuilds it from.
//!
//! A site hands out a nonce, the wallet signs [`SiweMessage::text`] with
//! `personal_sign`, and the site is sent the fields and the signature. It
//! rebuilds the text from the fields and recovers the signer, so the text here
//! must be the standard's layout to the character: one blank line each side of
//! the statement, the fields in order, no trailing newline.
//!
//! ```text
//! opensea.io wants you to sign in with your Ethereum account:
//! 0x7276…163d
//!
//! Click to sign in and accept the Terms of Service.
//!
//! URI: https://opensea.io
//! Version: 1
//! Chain ID: 1
//! Nonce: h7o6lc9a54pjq9qjgdppcbo0j5
//! Issued At: 2026-09-30T12:00:00.000Z
//! ```
//!
//! Only what a sign-in needs is here: no expiry, not-before, request id or
//! resources. The address is written in its EIP-55 mixed case, which is why
//! this module (and not [`crate::address`], whose addresses are lower-case
//! identifiers) has the checksum.
//!
//! Pure: no clock and no I/O. The caller says when the message is issued.

use serde::{Deserialize, Serialize};

use crate::Address;
use crate::selector::keccak256;

/// The fields of a sign-in message, as a site that verifies one is sent them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiweMessage {
    /// Who is asking: `opensea.io`.
    pub domain: String,
    /// The account signing in, in EIP-55 mixed case.
    pub address: String,
    /// What the signer is agreeing to, on its own paragraph.
    pub statement: String,
    pub uri: String,
    /// The standard's version: `1`.
    pub version: String,
    /// The chain the session is for, as a decimal string.
    pub chain_id: String,
    /// The site's single-use nonce.
    pub nonce: String,
    /// When it was written, ISO 8601 in UTC: see [`issued_at`].
    pub issued_at: String,
    /// The word before `account:` on the first line. The standard says
    /// `Ethereum`; a site that takes other chains' wallets wants it said.
    #[serde(default = "ethereum")]
    pub account_type: String,
}

fn ethereum() -> String {
    "Ethereum".to_owned()
}

impl SiweMessage {
    /// A sign-in by `address` to `domain` at `uri`, issued at `unix_secs`.
    pub fn new(
        domain: &str,
        uri: &str,
        address: &Address,
        statement: &str,
        chain_id: u64,
        nonce: &str,
        unix_secs: u64,
    ) -> Self {
        Self {
            domain: domain.to_owned(),
            address: checksum(address),
            statement: statement.to_owned(),
            uri: uri.to_owned(),
            version: "1".to_owned(),
            chain_id: chain_id.to_string(),
            nonce: nonce.to_owned(),
            issued_at: issued_at(unix_secs),
            account_type: ethereum(),
        }
    }

    /// The message as the wallet shows and signs it.
    pub fn text(&self) -> String {
        format!(
            "{} wants you to sign in with your {} account:\n{}\n\n{}\n\nURI: {}\nVersion: {}\nChain ID: {}\nNonce: {}\nIssued At: {}",
            self.domain,
            self.account_type,
            self.address,
            self.statement,
            self.uri,
            self.version,
            self.chain_id,
            self.nonce,
            self.issued_at
        )
    }

    /// [`Self::text`] as `personal_sign` takes it: the UTF-8 bytes, `0x` hex.
    pub fn hex(&self) -> String {
        let mut out = String::from("0x");
        for byte in self.text().bytes() {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }
}

/// `address` in EIP-55 mixed case: a hex letter is upper-case when the matching
/// nibble of the Keccak-256 of the lower-case address (without `0x`) is 8 or
/// more.
pub fn checksum(address: &Address) -> String {
    let lower = address.as_str().trim_start_matches("0x");
    let hash = keccak256(lower.as_bytes());
    let mut out = String::with_capacity(42);
    out.push_str("0x");
    for (i, c) in lower.chars().enumerate() {
        let nibble = match i % 2 {
            0 => hash[i / 2] >> 4,
            _ => hash[i / 2] & 0x0f,
        };
        out.push(match nibble >= 8 {
            true => c.to_ascii_uppercase(),
            false => c,
        });
    }
    out
}

/// `unix_secs` as the standard writes a time: `2026-09-30T12:00:00.000Z`.
pub fn issued_at(unix_secs: u64) -> String {
    let days = unix_secs / 86_400;
    let secs = unix_secs % 86_400;
    let (year, month, day) = civil(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.000Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// The proleptic Gregorian date `days` after 1970-01-01, as (year, month, day).
/// Howard Hinnant's `civil_from_days`, for days on or after the epoch.
fn civil(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let day_of_era = z % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(raw: &str) -> Address {
        Address::parse(raw).unwrap()
    }

    /// EIP-55's own test vectors.
    #[test]
    fn addresses_are_written_in_eip55_case() {
        for vector in [
            "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed",
            "0xfB6916095ca1df60bB79Ce92cE3Ea74c37c5d359",
            "0xdbF03B407c01E7cD3CBea99509d93f8DDDC8C6FB",
            "0xD1220A0cf47c7B9Be7A2E6BA89F429762e7b9aDb",
            "0x52908400098527886E0F7030069857D2E4169EE7",
            "0xde709f2102306220921060314715629080e2fb77",
        ] {
            assert_eq!(checksum(&address(&vector.to_lowercase())), vector);
        }
    }

    #[test]
    fn times_are_written_as_the_standard_wants() {
        assert_eq!(issued_at(0), "1970-01-01T00:00:00.000Z");
        // A leap day, and the last second of a year.
        assert_eq!(issued_at(1_709_208_000), "2024-02-29T12:00:00.000Z");
        assert_eq!(issued_at(1_767_225_599), "2025-12-31T23:59:59.000Z");
        assert_eq!(issued_at(1_790_769_600), "2026-09-30T12:00:00.000Z");
    }

    fn message() -> SiweMessage {
        SiweMessage::new(
            "opensea.io",
            "https://opensea.io",
            &address("0x5aaeb6053f3e94c9b9a09f33669435e7ef1beaed"),
            "Click to sign in.",
            1,
            "h7o6lc9a54pjq9qjgdppcbo0j5",
            1_790_769_600,
        )
    }

    #[test]
    fn the_text_is_the_standards_layout_to_the_character() {
        assert_eq!(
            message().text(),
            "opensea.io wants you to sign in with your Ethereum account:\n\
             0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed\n\
             \n\
             Click to sign in.\n\
             \n\
             URI: https://opensea.io\n\
             Version: 1\n\
             Chain ID: 1\n\
             Nonce: h7o6lc9a54pjq9qjgdppcbo0j5\n\
             Issued At: 2026-09-30T12:00:00.000Z"
        );
    }

    #[test]
    fn the_hex_is_the_texts_bytes() {
        let hex = message().hex();
        assert!(hex.starts_with("0x6f70656e7365612e696f20")); // "opensea.io "
        assert_eq!(hex.len(), 2 + message().text().len() * 2);
    }

    #[test]
    fn the_fields_go_over_the_wire_in_camel_case() {
        let json = serde_json::to_value(message()).unwrap();
        for key in [
            "domain",
            "address",
            "statement",
            "uri",
            "version",
            "chainId",
            "nonce",
            "issuedAt",
            "accountType",
        ] {
            assert!(json.get(key).is_some(), "{key} is missing");
        }
        assert_eq!(json["chainId"], "1");
        let back: SiweMessage = serde_json::from_value(json).unwrap();
        assert_eq!(back, message());
    }
}
