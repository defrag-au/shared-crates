//! Short-lived pulse tokens.
//!
//! A page connects to the pulse host directly and cross-origin, so the socket needs a
//! gate. The gate is a token the page's own site worker asks the pulse host for, over a
//! service binding, and hands to its page:
//!
//! ```text
//! page ──GET /api/pulse-token──► site worker ──POST /internal/pulse-token──► pulse host
//! page ◄──────────── TokenGrant { token, expires_at } ──────────────────────────┘
//! page ──wss /api/pulse──► Origin checked; first action carries the token; verified
//! ```
//!
//! # The format
//!
//! `base64url(JSON claims) . base64url(HMAC-SHA256 over the first part)`, no padding.
//! Verified statelessly, so issuing needs no storage.
//!
//! # The signing key
//!
//! Two keys do two jobs: the fleet's internal key proves a *caller* may ask for a token;
//! the signing key lets the host recognise a *token* as one it issued. The host need not
//! hold a second secret for the latter — [`TokenKey::derive`] derives it from the first.
//!
//! # What a token proves
//!
//! "Came through this site, for this scope, recently." Not who the visitor is: the site's
//! token route is public by necessity. That is enough for a public feed — it keeps the
//! pulse from being a free socket for any page on the internet, allows revocation by key
//! rotation, and bounds a leak's lifetime. Abuse control is still a per-IP cap at the host.
//!
//! # Checked only at connect
//!
//! An open socket outlives its token, so a long session costs nothing. A reconnect after
//! expiry fetches a new token from the site first.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chain_events::{AssetType, ChainRef};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::fmt;

type HmacSha256 = Hmac<Sha256>;

/// The claims layout this crate writes and accepts.
pub const CLAIMS_VERSION: u8 = 1;

/// The public pulse token's lifetime: an hour.
pub const PUBLIC_TOKEN_SECS: u64 = 60 * 60;

/// The longest lifetime any pulse token may claim, issued or accepted.
pub const MAX_TOKEN_SECS: u64 = 24 * 60 * 60;

/// How far ahead of the verifier's clock an issue time may be, for two workers whose
/// clocks disagree a little.
const CLOCK_SKEW_SECS: u64 = 60;

/// The shortest signing secret accepted: HMAC-SHA256's own block of strength.
const MIN_SECRET_BYTES: usize = 32;

/// Who a token is for. One variant today; a token minted for something else must not
/// open a pulse socket, and an enum makes that a parse failure rather than a string
/// comparison someone forgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Audience {
    Pulse,
}

/// What a token admits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub chain: ChainRef,
    pub collections: Collections,
}

/// Which of a chain's collections a token admits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Collections {
    /// Everything the chain's pulse watches.
    All,
    /// Only these. The narrower scope a holder's token will carry.
    Only(Vec<AssetType>),
}

impl Scope {
    /// The whole of a chain's pulse.
    pub fn chain(chain: ChainRef) -> Self {
        Self {
            chain,
            collections: Collections::All,
        }
    }

    /// Whether this scope admits `collection`.
    pub fn admits(&self, collection: &AssetType) -> bool {
        if collection.chain() != self.chain {
            return false;
        }
        match &self.collections {
            Collections::All => true,
            Collections::Only(allowed) => allowed.contains(collection),
        }
    }

    /// This scope narrowed to what a page `wants`: never wider than the token allows, however
    /// much the page asks for.
    pub fn narrowed(&self, wants: &Collections) -> Scope {
        let collections = match (&self.collections, wants) {
            (Collections::All, Collections::All) => Collections::All,
            (Collections::Only(allowed), Collections::All) => Collections::Only(allowed.clone()),
            (_, Collections::Only(wanted)) => Collections::Only(
                wanted
                    .iter()
                    .filter(|collection| self.admits(collection))
                    .cloned()
                    .collect(),
            ),
        };
        Scope {
            chain: self.chain,
            collections,
        }
    }
}

/// A token's claims.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PulseClaims {
    /// The layout version, [`CLAIMS_VERSION`].
    pub v: u8,
    pub aud: Audience,
    /// The site the token was issued through, as a host (`rh.perp.quest`), checked
    /// against the socket's `Origin` so a token lifted from one site cannot open a
    /// socket from another.
    pub site: String,
    pub scope: Scope,
    /// Issued at, unix seconds.
    pub iat: u64,
    /// Expires at, unix seconds.
    pub exp: u64,
    /// Which signing key, so the key rotates without a flag day.
    pub kid: String,
}

/// A site worker's ask, to [`INTERNAL_TOKEN_PATH`](crate::INTERNAL_TOKEN_PATH).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenRequest {
    pub site: String,
    pub scope: Scope,
}

/// A token and when it stops working. What the pulse host answers its site worker with,
/// and what the site worker answers its page with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenGrant {
    pub token: String,
    /// Unix seconds. A site caching the grant refreshes it well before this.
    pub expires_at: u64,
}

/// What a site's worker hands its page from [`SITE_TOKEN_PATH`](crate::SITE_TOKEN_PATH): where
/// the pulse's socket is, and the grant to present on it.
///
/// The socket travels with the token so the page never works out where the pulse lives: the
/// site's worker knows its environment (a dev page reaches the dev pulse), and on the pulse's own
/// host it knows its own scheme and port, which a page's `location.hostname` does not carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PulseTicket {
    /// `wss://…/api/pulse` (or `ws://` for a local pulse).
    pub socket: String,
    pub token: String,
    pub expires_at: u64,
}

impl PulseTicket {
    pub fn new(socket: impl Into<String>, grant: TokenGrant) -> Self {
        Self {
            socket: socket.into(),
            token: grant.token,
            expires_at: grant.expires_at,
        }
    }
}

/// A signing key. Its `Debug` names the key and never prints the secret.
#[derive(Clone)]
pub struct TokenKey {
    kid: String,
    secret: Vec<u8>,
}

impl TokenKey {
    /// A key named `kid`.
    pub fn new(kid: impl Into<String>, secret: impl Into<Vec<u8>>) -> Result<Self, KeyError> {
        let kid = kid.into();
        let secret = secret.into();
        if kid.is_empty() {
            return Err(KeyError::EmptyKid);
        }
        if secret.len() < MIN_SECRET_BYTES {
            return Err(KeyError::TooShort {
                len: secret.len(),
                min: MIN_SECRET_BYTES,
            });
        }
        Ok(Self { kid, secret })
    }

    /// A key derived from a secret the host already holds: HMAC-SHA256 of `root` over
    /// `label`, named `label`.
    ///
    /// This is how the pulse signs without a secret of its own. The root is the fleet's
    /// internal key, which already decides who may ask for a token, so deriving from it
    /// gives nothing away: anyone holding the root could get a token by asking. Rotating
    /// the root invalidates every outstanding token, which an hour-long token absorbs —
    /// open sockets are not re-checked, and a reconnecting page fetches a new one.
    ///
    /// The label separates this key from any other use of the same root; change it (say
    /// `…/v2`) to invalidate every token without touching the root.
    pub fn derive(root: &[u8], label: &str) -> Result<Self, KeyError> {
        if root.is_empty() {
            return Err(KeyError::EmptyRoot);
        }
        let mut mac = HmacSha256::new_from_slice(root).expect("HMAC takes a key of any length");
        mac.update(label.as_bytes());
        Self::new(label, mac.finalize().into_bytes().to_vec())
    }

    pub fn kid(&self) -> &str {
        &self.kid
    }

    fn mac(&self) -> HmacSha256 {
        HmacSha256::new_from_slice(&self.secret).expect("HMAC takes a key of any length")
    }

    fn sign(&self, message: &[u8]) -> Vec<u8> {
        let mut mac = self.mac();
        mac.update(message);
        mac.finalize().into_bytes().to_vec()
    }

    /// Constant-time, via `hmac`'s own comparison.
    fn verifies(&self, message: &[u8], tag: &[u8]) -> bool {
        let mut mac = self.mac();
        mac.update(message);
        mac.verify_slice(tag).is_ok()
    }
}

impl fmt::Debug for TokenKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TokenKey")
            .field("kid", &self.kid)
            .finish_non_exhaustive()
    }
}

/// The keys a host signs and verifies with: sign with the current one, accept either.
#[derive(Debug, Clone)]
pub struct KeyRing {
    current: TokenKey,
    previous: Option<TokenKey>,
}

impl KeyRing {
    pub fn new(current: TokenKey) -> Self {
        Self {
            current,
            previous: None,
        }
    }

    /// Keeps accepting tokens signed with the key being rotated out.
    pub fn with_previous(mut self, previous: TokenKey) -> Self {
        self.previous = Some(previous);
        self
    }

    fn keys(&self) -> impl Iterator<Item = &TokenKey> {
        std::iter::once(&self.current).chain(self.previous.as_ref())
    }
}

/// Signs a token for `request`, valid for `lifetime_secs` from `now`.
pub fn issue(
    ring: &KeyRing,
    request: &TokenRequest,
    lifetime_secs: u64,
    now: u64,
) -> Result<TokenGrant, IssueError> {
    if request.site.is_empty() {
        return Err(IssueError::EmptySite);
    }
    if lifetime_secs == 0 || lifetime_secs > MAX_TOKEN_SECS {
        return Err(IssueError::Lifetime {
            secs: lifetime_secs,
        });
    }
    let claims = PulseClaims {
        v: CLAIMS_VERSION,
        aud: Audience::Pulse,
        site: request.site.to_ascii_lowercase(),
        scope: request.scope.clone(),
        iat: now,
        exp: now + lifetime_secs,
        kid: ring.current.kid.clone(),
    };
    let json = serde_json::to_vec(&claims).map_err(|e| IssueError::Encode(e.to_string()))?;
    let payload = URL_SAFE_NO_PAD.encode(json);
    let tag = URL_SAFE_NO_PAD.encode(ring.current.sign(payload.as_bytes()));
    Ok(TokenGrant {
        token: format!("{payload}.{tag}"),
        expires_at: claims.exp,
    })
}

/// Checks a token presented on a socket whose upgrade carried `origin`.
///
/// The signature is checked before the claims are read, against each key in the ring,
/// and the claims must then name the key that verified them.
pub fn verify(
    ring: &KeyRing,
    token: &str,
    origin: Option<&str>,
    now: u64,
) -> Result<PulseClaims, TokenError> {
    let (payload, tag) = token.split_once('.').ok_or(TokenError::Malformed)?;
    if tag.contains('.') {
        return Err(TokenError::Malformed);
    }
    let tag = URL_SAFE_NO_PAD
        .decode(tag)
        .map_err(|_| TokenError::Malformed)?;
    let key = ring
        .keys()
        .find(|key| key.verifies(payload.as_bytes(), &tag))
        .ok_or(TokenError::BadSignature)?;

    let json = URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|_| TokenError::Malformed)?;
    let claims: PulseClaims = serde_json::from_slice(&json).map_err(|_| TokenError::Malformed)?;

    if claims.v != CLAIMS_VERSION {
        return Err(TokenError::UnsupportedVersion(claims.v));
    }
    if claims.kid != key.kid {
        return Err(TokenError::BadSignature);
    }
    if claims.exp <= now {
        return Err(TokenError::Expired { at: claims.exp });
    }
    if claims.iat > now + CLOCK_SKEW_SECS {
        return Err(TokenError::IssuedInFuture { at: claims.iat });
    }
    if claims.exp.saturating_sub(claims.iat) > MAX_TOKEN_SECS {
        return Err(TokenError::Lifetime {
            secs: claims.exp.saturating_sub(claims.iat),
        });
    }
    let origin = origin.ok_or(TokenError::MissingOrigin)?;
    if !origin_matches(&claims.site, origin) {
        return Err(TokenError::WrongOrigin {
            site: claims.site,
            origin: origin.to_string(),
        });
    }
    Ok(claims)
}

/// Whether a socket's `Origin` header is the site a token names.
///
/// `https://{site}` always; `http://{site}` only for a local site (`localhost`,
/// `127.0.0.1`), so a development page on `wrangler dev` can connect and nothing
/// deployed can over plain HTTP. The site may carry a port; the comparison ignores case.
pub fn origin_matches(site: &str, origin: &str) -> bool {
    let site = site.to_ascii_lowercase();
    let origin = origin.trim_end_matches('/').to_ascii_lowercase();
    if origin == format!("https://{site}") {
        return true;
    }
    let host = site.split(':').next().unwrap_or_default();
    matches!(host, "localhost" | "127.0.0.1") && origin == format!("http://{site}")
}

/// Why a key could not be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    EmptyKid,
    TooShort {
        len: usize,
        min: usize,
    },
    /// [`TokenKey::derive`] was given nothing to derive from.
    EmptyRoot,
}

impl fmt::Display for KeyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyKid => write!(formatter, "a signing key needs a kid"),
            Self::EmptyRoot => write!(formatter, "a derived signing key needs a root secret"),
            Self::TooShort { len, min } => {
                write!(
                    formatter,
                    "signing secret is {len} bytes; at least {min} needed"
                )
            }
        }
    }
}

impl std::error::Error for KeyError {}

/// Why a token could not be issued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueError {
    EmptySite,
    Lifetime { secs: u64 },
    Encode(String),
}

impl fmt::Display for IssueError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptySite => write!(formatter, "a pulse token needs a site"),
            Self::Lifetime { secs } => write!(
                formatter,
                "a pulse token lives between 1 and {MAX_TOKEN_SECS} seconds, not {secs}"
            ),
            Self::Encode(reason) => write!(formatter, "claims did not encode: {reason}"),
        }
    }
}

impl std::error::Error for IssueError {}

/// Why a token was refused. The host closes the socket on any of them; the variant is
/// for its logs, not for the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenError {
    Malformed,
    BadSignature,
    UnsupportedVersion(u8),
    Expired { at: u64 },
    IssuedInFuture { at: u64 },
    Lifetime { secs: u64 },
    MissingOrigin,
    WrongOrigin { site: String, origin: String },
}

impl fmt::Display for TokenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => write!(formatter, "not a pulse token"),
            Self::BadSignature => write!(formatter, "signature does not verify"),
            Self::UnsupportedVersion(v) => write!(formatter, "claims version {v} not supported"),
            Self::Expired { at } => write!(formatter, "expired at {at}"),
            Self::IssuedInFuture { at } => write!(formatter, "issued in the future, at {at}"),
            Self::Lifetime { secs } => {
                write!(
                    formatter,
                    "claims a {secs}s lifetime, over {MAX_TOKEN_SECS}s"
                )
            }
            Self::MissingOrigin => write!(formatter, "socket carried no Origin"),
            Self::WrongOrigin { site, origin } => {
                write!(formatter, "issued for {site}, presented from {origin}")
            }
        }
    }
}

impl std::error::Error for TokenError {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    const NOW: u64 = 1_790_000_000;
    const SITE: &str = "rh.perp.quest";
    const ORIGIN: Option<&str> = Some("https://rh.perp.quest");

    fn key(kid: &str, fill: u8) -> TokenKey {
        TokenKey::new(kid, vec![fill; 32]).unwrap()
    }

    fn ring() -> KeyRing {
        KeyRing::new(key("k2", 2))
    }

    fn chain() -> ChainRef {
        ChainRef::from_str("eip155:4663").unwrap()
    }

    fn request() -> TokenRequest {
        TokenRequest {
            site: SITE.to_string(),
            scope: Scope::chain(chain()),
        }
    }

    fn token() -> String {
        issue(&ring(), &request(), PUBLIC_TOKEN_SECS, NOW)
            .unwrap()
            .token
    }

    #[test]
    fn an_issued_token_verifies_and_carries_its_claims() {
        let grant = issue(&ring(), &request(), PUBLIC_TOKEN_SECS, NOW).unwrap();
        assert_eq!(grant.expires_at, NOW + PUBLIC_TOKEN_SECS);
        let claims = verify(&ring(), &grant.token, ORIGIN, NOW + 10).unwrap();
        assert_eq!(claims.site, SITE);
        assert_eq!(claims.aud, Audience::Pulse);
        assert_eq!(claims.kid, "k2");
        assert_eq!(claims.scope, Scope::chain(chain()));
        assert_eq!((claims.iat, claims.exp), (NOW, NOW + PUBLIC_TOKEN_SECS));
    }

    #[test]
    fn an_expired_token_is_refused() {
        assert_eq!(
            verify(&ring(), &token(), ORIGIN, NOW + PUBLIC_TOKEN_SECS),
            Err(TokenError::Expired {
                at: NOW + PUBLIC_TOKEN_SECS
            })
        );
    }

    #[test]
    fn a_token_from_another_site_is_refused() {
        assert!(matches!(
            verify(&ring(), &token(), Some("https://evil.example"), NOW),
            Err(TokenError::WrongOrigin { .. })
        ));
        assert_eq!(
            verify(&ring(), &token(), None, NOW),
            Err(TokenError::MissingOrigin)
        );
        // A look-alike host is another site.
        assert!(
            verify(
                &ring(),
                &token(),
                Some("https://rh.perp.quest.evil.example"),
                NOW
            )
            .is_err()
        );
        // Plain HTTP is not the deployed site.
        assert!(verify(&ring(), &token(), Some("http://rh.perp.quest"), NOW).is_err());
    }

    #[test]
    fn a_tampered_token_is_refused() {
        let token = token();
        let (payload, tag) = token.split_once('.').unwrap();

        // Claims rewritten to another site, with the old tag.
        let mut claims: PulseClaims =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap();
        claims.site = "evil.example".to_string();
        let forged = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
        assert_eq!(
            verify(
                &ring(),
                &format!("{forged}.{tag}"),
                Some("https://evil.example"),
                NOW
            ),
            Err(TokenError::BadSignature)
        );

        for malformed in ["", "nodot", "a.b.c", &format!("{payload}.!!!")] {
            assert_eq!(
                verify(&ring(), malformed, ORIGIN, NOW),
                Err(TokenError::Malformed),
                "{malformed}"
            );
        }
    }

    #[test]
    fn a_token_signed_with_an_unknown_key_is_refused() {
        let stranger = KeyRing::new(key("k2", 9));
        let token = issue(&stranger, &request(), PUBLIC_TOKEN_SECS, NOW)
            .unwrap()
            .token;
        assert_eq!(
            verify(&ring(), &token, ORIGIN, NOW),
            Err(TokenError::BadSignature)
        );
    }

    #[test]
    fn rotation_accepts_the_previous_key_and_signs_with_the_current() {
        let old = KeyRing::new(key("k1", 1));
        let rotated = KeyRing::new(key("k2", 2)).with_previous(key("k1", 1));
        let before = issue(&old, &request(), PUBLIC_TOKEN_SECS, NOW)
            .unwrap()
            .token;
        assert_eq!(verify(&rotated, &before, ORIGIN, NOW).unwrap().kid, "k1");
        let after = issue(&rotated, &request(), PUBLIC_TOKEN_SECS, NOW)
            .unwrap()
            .token;
        assert_eq!(verify(&rotated, &after, ORIGIN, NOW).unwrap().kid, "k2");
        // Once the old key is dropped, its tokens stop working.
        assert_eq!(
            verify(&ring(), &before, ORIGIN, NOW),
            Err(TokenError::BadSignature)
        );
    }

    #[test]
    fn a_lifetime_over_the_ceiling_is_neither_issued_nor_accepted() {
        assert_eq!(
            issue(&ring(), &request(), MAX_TOKEN_SECS + 1, NOW),
            Err(IssueError::Lifetime {
                secs: MAX_TOKEN_SECS + 1
            })
        );
        assert!(issue(&ring(), &request(), 0, NOW).is_err());
        assert!(issue(&ring(), &request(), MAX_TOKEN_SECS, NOW).is_ok());
    }

    #[test]
    fn a_token_from_the_future_is_refused_beyond_the_skew() {
        let early = issue(&ring(), &request(), PUBLIC_TOKEN_SECS, NOW + 30)
            .unwrap()
            .token;
        assert!(verify(&ring(), &early, ORIGIN, NOW).is_ok());
        let far = issue(&ring(), &request(), PUBLIC_TOKEN_SECS, NOW + 600)
            .unwrap()
            .token;
        assert_eq!(
            verify(&ring(), &far, ORIGIN, NOW),
            Err(TokenError::IssuedInFuture { at: NOW + 600 })
        );
    }

    #[test]
    fn a_derived_key_is_stable_per_root_and_label_and_signs_verifiable_tokens() {
        const LABEL: &str = "market-pulse/token/v1";
        let one = TokenKey::derive(b"internal-key", LABEL).unwrap();
        let again = TokenKey::derive(b"internal-key", LABEL).unwrap();
        assert_eq!(one.kid(), LABEL);

        // Issued by one instance, verified by another: the same root and label agree.
        let token = issue(&KeyRing::new(one), &request(), PUBLIC_TOKEN_SECS, NOW)
            .unwrap()
            .token;
        assert!(verify(&KeyRing::new(again), &token, ORIGIN, NOW).is_ok());

        // A rotated root, or a bumped label, refuses every outstanding token.
        let rotated = TokenKey::derive(b"rotated-internal-key", LABEL).unwrap();
        assert_eq!(
            verify(&KeyRing::new(rotated), &token, ORIGIN, NOW),
            Err(TokenError::BadSignature)
        );
        let bumped = TokenKey::derive(b"internal-key", "market-pulse/token/v2").unwrap();
        assert_eq!(
            verify(&KeyRing::new(bumped), &token, ORIGIN, NOW),
            Err(TokenError::BadSignature)
        );
        // A short root still yields a full-length key; an empty one is a misconfiguration.
        assert!(TokenKey::derive(b"k", LABEL).is_ok());
        assert_eq!(
            TokenKey::derive(b"", LABEL).unwrap_err(),
            KeyError::EmptyRoot
        );
    }

    #[test]
    fn a_short_secret_or_empty_kid_is_not_a_key() {
        assert_eq!(
            TokenKey::new("k", vec![0; 16]).unwrap_err(),
            KeyError::TooShort { len: 16, min: 32 }
        );
        assert_eq!(
            TokenKey::new("", vec![0; 32]).unwrap_err(),
            KeyError::EmptyKid
        );
    }

    #[test]
    fn a_keys_debug_never_prints_its_secret() {
        let shown = format!(
            "{:?}",
            TokenKey::new("k1", b"s3cr3t-s3cr3t-s3cr3t-s3cr3t-s3cr3t".to_vec()).unwrap()
        );
        assert!(shown.contains("k1"));
        assert!(!shown.contains("s3cr3t"));
    }

    #[test]
    fn origins_match_https_and_local_http_only() {
        assert!(origin_matches(SITE, "https://rh.perp.quest"));
        assert!(origin_matches(SITE, "https://RH.perp.quest/"));
        assert!(!origin_matches(SITE, "http://rh.perp.quest"));
        assert!(!origin_matches(SITE, "https://rh.perp.quest:8443"));
        assert!(origin_matches("localhost:8787", "http://localhost:8787"));
        assert!(origin_matches("127.0.0.1:8787", "http://127.0.0.1:8787"));
        assert!(!origin_matches("localhost:8787", "http://localhost:9999"));
    }

    #[test]
    fn a_page_narrows_its_scope_but_never_widens_it() {
        let syndicate = AssetType::new(
            chain(),
            "erc721",
            "0x88a85ef2c2fc428c2d22446572edf8622d6e4a96",
        )
        .unwrap();
        let initiates = AssetType::new(
            chain(),
            "erc721",
            "0x0d58589536f442da1c192c89232448c23d8b41bb",
        )
        .unwrap();
        let everything = Scope::chain(chain());
        assert_eq!(everything.narrowed(&Collections::All), everything);
        let just_syndicate = everything.narrowed(&Collections::Only(vec![syndicate.clone()]));
        assert!(just_syndicate.admits(&syndicate));
        assert!(!just_syndicate.admits(&initiates));

        // A token for Syndicate alone: asking for both still gets Syndicate alone.
        let narrow = Scope {
            chain: chain(),
            collections: Collections::Only(vec![syndicate.clone()]),
        };
        let asked = narrow.narrowed(&Collections::Only(vec![
            syndicate.clone(),
            initiates.clone(),
        ]));
        assert!(asked.admits(&syndicate));
        assert!(!asked.admits(&initiates));
        assert_eq!(narrow.narrowed(&Collections::All), narrow);
    }

    #[test]
    fn a_narrow_scope_admits_only_its_collections() {
        let syndicate = AssetType::new(
            chain(),
            "erc721",
            "0x88a85ef2c2fc428c2d22446572edf8622d6e4a96",
        )
        .unwrap();
        let initiates = AssetType::new(
            chain(),
            "erc721",
            "0x0d58589536f442da1c192c89232448c23d8b41bb",
        )
        .unwrap();
        let narrow = Scope {
            chain: chain(),
            collections: Collections::Only(vec![syndicate.clone()]),
        };
        assert!(narrow.admits(&syndicate));
        assert!(!narrow.admits(&initiates));
        assert!(Scope::chain(chain()).admits(&initiates));

        let base = ChainRef::from_str("eip155:8453").unwrap();
        let elsewhere =
            AssetType::new(base, "erc721", "0x88a85ef2c2fc428c2d22446572edf8622d6e4a96").unwrap();
        assert!(!Scope::chain(chain()).admits(&elsewhere));
    }
}
