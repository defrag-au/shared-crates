//! `GET /accounts/{address}`: the OpenSea profile behind an address.
//!
//! Every address answers, a profile or not: one that never signed up comes back with no
//! username, no picture and a `joined_date` of the epoch. Several addresses can answer with
//! the same username, since one OpenSea account can hold several wallets.

use serde::{Deserialize, Serialize};

use crate::{OpenseaClient, OpenseaError};

/// An address's OpenSea profile, as far as its owner filled it in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub address: String,
    /// `None` for an address that has never signed up.
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub profile_image_url: Option<String>,
    #[serde(default)]
    pub ens_name: Option<String>,
    #[serde(default)]
    pub is_verified: bool,
    /// Empty when not given, never absent in the captures.
    #[serde(default)]
    pub website: String,
    #[serde(default)]
    pub social_media_accounts: Vec<SocialAccount>,
    /// `YYYY-MM-DD`; `1970-01-01` for an address with no profile.
    #[serde(default)]
    pub joined_date: Option<String>,
}

/// One account the owner linked to their profile: `twitter`, `instagram`. Whatever they
/// added, not checked here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SocialAccount {
    pub platform: String,
    pub username: String,
}

impl Account {
    /// The username, where the address has a profile at all.
    pub fn name(&self) -> Option<&str> {
        self.username.as_deref().filter(|name| !name.is_empty())
    }

    /// The username linked on `platform`, if one is.
    pub fn social(&self, platform: &str) -> Option<&str> {
        self.social_media_accounts
            .iter()
            .find(|account| account.platform.eq_ignore_ascii_case(platform))
            .map(|account| account.username.as_str())
            .filter(|name| !name.is_empty())
    }
}

impl OpenseaClient {
    /// `GET /accounts/{address}`: the profile behind `address`.
    pub async fn account(&self, address: &str) -> Result<Account, OpenseaError> {
        self.get_json(&format!("/accounts/{}", address.to_ascii_lowercase()))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two answers from December 2026, a Robinhood holder's with a profile and one from an
    /// address that never signed up (addresses made up; the shapes are the API's).
    #[test]
    fn a_profile_and_an_address_without_one_both_read() {
        let profile = r#"{
            "address": "0x00000000000000000000000000000000000000aa",
            "username": "oddmatter",
            "display_name": "oddmatter",
            "ens_name": null,
            "is_verified": false,
            "is_agent": false,
            "follower_count": 0,
            "following_count": 0,
            "nft_pfp": {"chain": "robinhood", "token_id": "1"},
            "profile_image_url": "https://i2c.seadn.io/robinhood/pfp.webp",
            "banner_image_url": null,
            "bio": "",
            "website": "",
            "social_media_accounts": [{"platform": "twitter", "username": "oddmatter"}],
            "joined_date": "2026-11-19"
        }"#;
        let account: Account = serde_json::from_str(profile).unwrap();
        assert_eq!(account.name(), Some("oddmatter"));
        assert_eq!(account.social("Twitter"), Some("oddmatter"));
        assert_eq!(account.social("instagram"), None);

        let nobody = r#"{
            "address": "0x00000000000000000000000000000000000000bb",
            "username": null,
            "display_name": null,
            "ens_name": null,
            "is_verified": false,
            "profile_image_url": null,
            "website": "",
            "social_media_accounts": [],
            "joined_date": "1970-01-01"
        }"#;
        let account: Account = serde_json::from_str(nobody).unwrap();
        assert_eq!(account.name(), None);
        assert_eq!(account.profile_image_url, None);
    }
}
