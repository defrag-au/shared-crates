//! Reusable Discord-OAuth role gating.
//!
//! Adds "sign in with Discord, entitlements come from your server roles" to
//! any egui app + worker in the ecosystem. Three parts, each a separate
//! feature so an app pulls only what it needs:
//!
//! - **core** (always): the operator-owned config — which `(guild, role)`
//!   grants which feature entitlements — plus the pure resolution logic and
//!   the OAuth authorize-URL builder. This is the entire control surface:
//!   a server grants nothing unless it's in the config.
//! - **`worker`**: [`worker::begin_login`] and [`worker::finish_login`] —
//!   the OAuth routes a worker mounts. The callback exchanges the code, reads
//!   the user's roles in each configured guild, resolves entitlements, mints
//!   an `authorizations` session JWT, and redirects back to the app.
//! - **`web`**: [`web::Session`] — the frontend half for wasm-bindgen apps:
//!   begin-login redirect, token load from URL fragment / localStorage, and
//!   the parsed entitlement set for gating UI.
//! - **`miniquad`**: the same frontend half for macroquad games, through a
//!   miniquad plugin, with no wasm-bindgen anywhere in its tree.
//!
//! The frontend logic itself is [`session`], always compiled and free of any
//! browser binding: the `web` and `miniquad` features are thin edges over it.
//!
//! The resolved entitlements ride in the session JWT's `ent` claim, which
//! the `authorizations` crate consumes unchanged — so gating a feature is
//! the same `require()` / `gated()` call regardless of how the session was
//! obtained.
//!
//! ## The role-read scope
//!
//! Roles are read per-guild via `GET /users/@me/guilds/{guild}/member`
//! using the **user's** OAuth token (`guilds.members.read` scope) — the
//! design intent being that no bot need be present in the server. Discord's
//! historical behaviour here has been ambiguous in community docs; if a
//! given server requires the app's bot to be a member for that endpoint to
//! return data, the effect is only that the server's grants don't resolve
//! until the bot is invited — an onboarding step, not a code change. The
//! resolution logic is identical either way.

use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub mod scopes {
    //! OAuth2 scope constants.
    pub const IDENTIFY: &str = "identify";
    pub const GUILDS: &str = "guilds";
    pub const GUILDS_MEMBERS_READ: &str = "guilds.members.read";

    /// The scope set this crate's role gating needs.
    pub const REQUIRED: &[&str] = &[IDENTIFY, GUILDS, GUILDS_MEMBERS_READ];
}

// ============================================================================
// Config — the operator's control surface
// ============================================================================

/// The guild → role → feature grant map. Checked into the consuming worker
/// (e.g. via `include_str!` of a TOML file) so onboarding a server is a
/// reviewed, versioned edit.
///
/// ```toml
/// [[server]]
/// guild_id = "111111111111111111"
/// label = "SpaceBudz"
///   [[server.grant]]
///   roles = ["222222222222222222", "333333333333333333"]  # any of these
///   features = ["tools.visual-search"]
///   [[server.grant]]
///   roles = ["444444444444444444"]        # OG
///   match = "all"                         # require every listed role
///   features = ["tools.visual-search", "tools.pricing"]
///
/// [[server]]
/// guild_id = "555555555555555555"
/// label = "Private"
/// unlisted = true                         # grants, but never advertised
/// ```
#[derive(Debug, Clone, Deserialize, Default)]
pub struct GuildRoleConfig {
    #[serde(default, rename = "server")]
    pub servers: Vec<ServerConfig>,
    /// Direct per-user grants, matched by Discord user id independent of any
    /// server role. The operator/admin surface: a specific account gets a
    /// feature (e.g. `admin.access`) without needing a role in a guild.
    #[serde(default, rename = "admin")]
    pub admins: Vec<AdminGrant>,
}

/// A grant keyed to a specific Discord account rather than a server role —
/// the way operators/admins are named. Checked into the config alongside the
/// server grants, so who is an admin is reviewed + versioned + shipped.
///
/// ```toml
/// [[admin]]
/// user_id = "179744071361757184"
/// features = ["admin.access"]
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct AdminGrant {
    /// The Discord user id (the JWT/OAuth `sub`).
    pub user_id: String,
    /// Entitlement ids this account is granted (must match
    /// `authorizations::Feature` ids).
    pub features: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ServerConfig {
    pub guild_id: String,
    #[serde(default)]
    pub label: Option<String>,
    /// Optional Discord invite URL, surfaced on the requirements screen so
    /// a logged-in-but-unqualified user knows where to go.
    #[serde(default)]
    pub invite_url: Option<String>,
    /// Never advertise this server on the requirements screen, even though its
    /// roles grant features. For private/invite-only communities: granting
    /// access and telling the world to come join are separate decisions, and
    /// omitting `invite_url` alone still lists the server by name. `unlisted`
    /// removes it from [`GuildRoleConfig::access_providers`] entirely; role
    /// resolution for members is unaffected.
    #[serde(default)]
    pub unlisted: bool,
    #[serde(default, rename = "grant")]
    pub grants: Vec<RoleGrant>,
}

impl ServerConfig {
    /// The name it is shown by: its label, else its guild id.
    pub fn display_label(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.guild_id)
    }
}

/// A community a user could join to gain a feature — shown on the
/// requirements screen. Derived from the config; safe to expose publicly
/// (only display names, no role ids, just where to go).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AccessProvider {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_url: Option<String>,
    /// Human-readable prompts describing what to do to qualify (from the
    /// grants' `requirement`). One per feature-granting grant, deduped.
    /// Empty when the config didn't describe them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requirements: Vec<String>,
}

/// Response shape for a "what unlocks this feature" endpoint — shared by
/// the worker (serialize) and the frontend requirements screen
/// (deserialize).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AuthRequirements {
    /// The feature id the providers unlock.
    pub feature: String,
    /// Communities that grant it.
    pub providers: Vec<AccessProvider>,
}

/// How reading a user's roles in one configured guild went at sign-in: what a
/// "no access" screen needs to say *why*. A guild that could not be read and
/// one the user is not in both grant nothing, but only one is theirs to fix.
///
/// Carried in the session as text (`member`, `not-member`, `failed:429`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(from = "String")]
pub enum GuildRead {
    /// Their roles were read: without access, they lack a role that grants it.
    Member,
    /// They are not in the guild.
    NotMember,
    /// Discord did not give their roles: its HTTP status, or 0 for no answer.
    Failed(u16),
}

impl GuildRead {
    /// What a member read came to. `status` is `Err` with the HTTP status when
    /// it failed; `listed` is whether the user's own guild list names the guild,
    /// `None` when that list could not be read.
    pub fn of(status: Result<(), u16>, listed: Option<bool>) -> Self {
        match (status, listed) {
            (Ok(()), _) => Self::Member,
            (Err(_), Some(false)) | (Err(404), None) => Self::NotMember,
            (Err(status), _) => Self::Failed(status),
        }
    }
}

impl std::fmt::Display for GuildRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Member => f.write_str("member"),
            Self::NotMember => f.write_str("not-member"),
            Self::Failed(status) => write!(f, "failed:{status}"),
        }
    }
}

/// Never fails: a word from a newer worker must not cost the reader their
/// whole session, so it reads as a guild that could not be read.
impl From<String> for GuildRead {
    fn from(s: String) -> Self {
        match s.as_str() {
            "member" => Self::Member,
            "not-member" => Self::NotMember,
            other => Self::Failed(
                other
                    .strip_prefix("failed:")
                    .and_then(|status| status.parse().ok())
                    .unwrap_or(0),
            ),
        }
    }
}

/// How a grant's `roles` are matched against the user's roles.
#[derive(Debug, Clone, Copy, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MatchMode {
    /// Holding ANY of the listed roles qualifies (the default).
    #[default]
    Any,
    /// The user must hold EVERY listed role.
    All,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RoleGrant {
    /// Role ids that satisfy this grant. Matched any-of by default (see
    /// `match_mode`) — a partner typically lists the set of roles it wants
    /// to grant access, growing it over time without touching code.
    ///
    /// Empty when the grant matches on guild permissions instead.
    #[serde(default)]
    pub roles: Vec<String>,
    /// Discord permissions that satisfy this grant, any-of.
    ///
    /// The user's permissions are read once per login from
    /// `GET /users/@me/guilds`, which is the only endpoint that exposes the
    /// permissions Discord has computed for them in a guild. A grant with
    /// both `roles` and `permissions` requires both.
    #[serde(default)]
    pub permissions: Vec<GuildPermission>,
    /// Optional human-readable prompt describing what to do to qualify —
    /// shown on the requirements screen (role ids are opaque). Can explain
    /// *how* to earn the role, not just its name, e.g. "Hold the Deckhand
    /// role — verify an OG NFT in #verify". Purely cosmetic; matching is
    /// always by id.
    #[serde(default)]
    pub requirement: Option<String>,
    /// Match semantics for `roles`. TOML key `match`; defaults to `any`.
    #[serde(default, rename = "match")]
    pub match_mode: MatchMode,
    /// Entitlement ids this grant confers (must match
    /// `authorizations::Feature` ids, e.g. `"tools.visual-search"`).
    pub features: Vec<String>,
}

/// A guild permission a grant can require.
///
/// Only the two that mean "runs this server": Discord's permission bitfield
/// has dozens, but a notification admin is somebody who administers the guild,
/// not somebody who happens to hold a single moderation bit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuildPermission {
    /// Discord's `ADMINISTRATOR` (1 << 3).
    Administrator,
    /// Discord's `MANAGE_GUILD` (1 << 5) — "Manage Server".
    ManageGuild,
}

impl GuildPermission {
    /// The bit in Discord's permission bitfield.
    pub fn bit(self) -> u64 {
        match self {
            Self::Administrator => 1 << 3,
            Self::ManageGuild => 1 << 5,
        }
    }
}

impl GuildRoleConfig {
    /// Parse from TOML. Consuming workers typically
    /// `GuildRoleConfig::from_toml(include_str!("discord_gate.toml"))`.
    pub fn from_toml(s: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(s)
    }

    /// The guild ids to check at login — the config IS the allowlist, so
    /// only these servers are ever queried.
    pub fn guild_ids(&self) -> Vec<&str> {
        self.servers.iter().map(|s| s.guild_id.as_str()).collect()
    }

    /// Communities whose roles grant `feature_id` — for the requirements
    /// screen ("join one of these to gain access"). A server with no label
    /// falls back to its guild id. Exposes only label + invite (no role
    /// ids), so it's safe to serve publicly.
    ///
    /// `unlisted` servers are omitted: they still grant, they're just never
    /// held out as somewhere to go.
    pub fn access_providers(&self, feature_id: &str) -> Vec<AccessProvider> {
        self.servers
            .iter()
            .filter(|s| !s.unlisted)
            .filter(|s| {
                s.grants
                    .iter()
                    .any(|g| g.features.iter().any(|f| f == feature_id))
            })
            .map(|s| {
                // Collect the requirement prompt of every grant that confers
                // this feature, deduped in first-seen order.
                let mut requirements: Vec<String> = Vec::new();
                for g in &s.grants {
                    if g.features.iter().any(|f| f == feature_id)
                        && let Some(req) = &g.requirement
                        && !requirements.contains(req)
                    {
                        requirements.push(req.clone());
                    }
                }
                AccessProvider {
                    label: s.display_label().to_string(),
                    invite_url: s.invite_url.clone(),
                    requirements,
                }
            })
            .collect()
    }

    /// Resolve the user's granted entitlement ids from their Discord id +
    /// their role ids per guild. Deduped and sorted (stable `ent` claim).
    /// A guild the user isn't in, or has no qualifying role in, contributes
    /// nothing; `[[admin]]` grants matching `user_id` contribute regardless
    /// of guild membership.
    pub fn resolve(
        &self,
        user_id: &str,
        roles_by_guild: &HashMap<String, Vec<String>>,
    ) -> Vec<String> {
        self.resolve_with_permissions(user_id, roles_by_guild, &HashMap::new())
    }

    /// [`Self::resolve`], plus each guild's computed permission bitfield as
    /// returned by `GET /users/@me/guilds`.
    ///
    /// A grant is satisfied when every axis it names is satisfied: `roles`
    /// (any-of, or all with `match = "all"`) and `permissions` (any-of). A
    /// grant that names neither grants nothing — an empty grant is a config
    /// accident, not an everyone-grant.
    pub fn resolve_with_permissions(
        &self,
        user_id: &str,
        roles_by_guild: &HashMap<String, Vec<String>>,
        permissions_by_guild: &HashMap<String, u64>,
    ) -> Vec<String> {
        let mut ents: BTreeSet<String> = BTreeSet::new();
        // Direct per-user (admin) grants, which are not guild-scoped.
        for admin in &self.admins {
            if admin.user_id == user_id {
                ents.extend(admin.features.iter().cloned());
            }
        }
        for guild_ents in self
            .resolve_by_guild_with_permissions(roles_by_guild, permissions_by_guild)
            .into_values()
        {
            ents.extend(guild_ents);
        }
        ents.into_iter().collect()
    }

    /// The same resolution, kept per guild.
    ///
    /// A multi-project surface asks "did *this* project's guilds grant the
    /// feature", which a flat entitlement set cannot answer. Direct
    /// `[[admin]]` grants are deliberately absent: they are user-scoped, not
    /// membership in any guild, and a project gate is about its own guilds.
    pub fn resolve_by_guild_with_permissions(
        &self,
        roles_by_guild: &HashMap<String, Vec<String>>,
        permissions_by_guild: &HashMap<String, u64>,
    ) -> BTreeMap<String, BTreeSet<String>> {
        let mut by_guild: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        // Server grants. Membership is either source: the member endpoint
        // gives roles, the guilds endpoint gives permissions, and a grant
        // may need only one of them.
        for server in &self.servers {
            let user_roles = roles_by_guild.get(&server.guild_id);
            let permissions = permissions_by_guild
                .get(&server.guild_id)
                .copied()
                .unwrap_or(0);
            if user_roles.is_none() && !permissions_by_guild.contains_key(&server.guild_id) {
                continue;
            }
            for grant in &server.grants {
                if grant.roles.is_empty() && grant.permissions.is_empty() {
                    continue;
                }
                let roles_qualify = if grant.roles.is_empty() {
                    true
                } else {
                    let held = user_roles.cloned().unwrap_or_default();
                    match grant.match_mode {
                        MatchMode::Any => grant.roles.iter().any(|r| held.contains(r)),
                        MatchMode::All => grant.roles.iter().all(|r| held.contains(r)),
                    }
                };
                let permissions_qualify = grant.permissions.is_empty()
                    || grant
                        .permissions
                        .iter()
                        .any(|required| permissions & required.bit() != 0);
                if roles_qualify && permissions_qualify {
                    by_guild
                        .entry(server.guild_id.clone())
                        .or_default()
                        .extend(grant.features.iter().cloned());
                }
            }
        }
        by_guild
    }
}

// ============================================================================
// OAuth authorize URL
// ============================================================================

/// Build the Discord authorize URL to redirect the user to. `state` is the
/// caller's CSRF/return token (echoed back to the callback).
pub fn authorize_url(client_id: &str, redirect_uri: &str, scopes: &[&str], state: &str) -> String {
    format!(
        "https://discord.com/oauth2/authorize?response_type=code\
         &client_id={client_id}\
         &scope={}\
         &redirect_uri={}\
         &state={}\
         &prompt=none",
        percent_encode(&scopes.join(" ")),
        percent_encode(redirect_uri),
        percent_encode(state),
    )
}

/// Minimal RFC 3986 percent-encoding for query components (encodes
/// everything outside the unreserved set). Keeps the crate dep-light.
pub(crate) fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub mod session;

#[cfg(feature = "worker")]
pub mod worker;

#[cfg(feature = "web")]
pub mod web;

#[cfg(feature = "miniquad")]
pub mod miniquad;

#[cfg(test)]
mod tests {
    use super::*;

    const CFG: &str = r#"
[[server]]
guild_id = "g1"
label = "Alpha"
  # Any of several roles (default match) grants visual-search.
  [[server.grant]]
  roles = ["holder", "deckhand"]
  features = ["tools.visual-search"]
  # A distinct grant with extra features.
  [[server.grant]]
  roles = ["og"]
  features = ["tools.visual-search", "tools.pricing"]
  # All-of: requires BOTH roles.
  [[server.grant]]
  roles = ["founder", "verified"]
  match = "all"
  features = ["tools.pricing"]

[[server]]
guild_id = "g2"
  [[server.grant]]
  roles = ["member"]
  features = ["tools.visual-search"]

[[server]]
guild_id = "g3"
label = "Private"
unlisted = true
  [[server.grant]]
  roles = ["insider"]
  requirement = "Hold the insider role"
  features = ["tools.visual-search"]

[[admin]]
user_id = "admin-uid"
features = ["admin.access"]
"#;

    fn config() -> GuildRoleConfig {
        GuildRoleConfig::from_toml(CFG).unwrap()
    }

    /// An unlisted server still grants — it is only hidden from the
    /// requirements screen, so a private community can confer access without
    /// being advertised as somewhere to go.
    #[test]
    fn unlisted_server_grants_but_is_never_advertised() {
        let c = config();
        let providers = c.access_providers("tools.visual-search");
        let labels: Vec<&str> = providers.iter().map(|p| p.label.as_str()).collect();
        assert!(labels.contains(&"Alpha"));
        assert!(
            !labels.contains(&"Private"),
            "unlisted server must not appear on the requirements screen"
        );

        // Resolution is unaffected: an insider still gets the feature.
        let mut roles = HashMap::new();
        roles.insert("g3".to_string(), vec!["insider".to_string()]);
        let granted = c.resolve("someone", &roles);
        assert!(granted.iter().any(|f| f == "tools.visual-search"));
    }

    #[test]
    fn a_guild_that_could_not_be_read_is_not_one_the_user_is_missing_from() {
        assert_eq!(GuildRead::of(Ok(()), Some(true)), GuildRead::Member);
        assert_eq!(GuildRead::of(Err(404), Some(false)), GuildRead::NotMember);
        assert_eq!(GuildRead::of(Err(404), None), GuildRead::NotMember);
        // In their list, or no list to say: the read is what failed.
        assert_eq!(GuildRead::of(Err(429), Some(true)), GuildRead::Failed(429));
        assert_eq!(GuildRead::of(Err(429), None), GuildRead::Failed(429));
        // Not in their list: whatever the read said, they are not in it.
        assert_eq!(GuildRead::of(Err(429), Some(false)), GuildRead::NotMember);

        for read in [
            GuildRead::Member,
            GuildRead::NotMember,
            GuildRead::Failed(429),
        ] {
            assert_eq!(GuildRead::from(read.to_string()), read);
        }
        assert_eq!(GuildRead::from("new".to_string()), GuildRead::Failed(0));
    }

    #[test]
    fn parses_and_lists_guilds() {
        let c = config();
        assert_eq!(c.servers.len(), 3);
        assert_eq!(c.guild_ids(), vec!["g1", "g2", "g3"]);
        // Default match mode is Any.
        assert_eq!(c.servers[0].grants[0].match_mode, MatchMode::Any);
        assert_eq!(c.servers[0].grants[2].match_mode, MatchMode::All);
    }

    #[test]
    fn any_of_matches_on_a_single_listed_role() {
        let c = config();
        let mut roles = HashMap::new();
        // Holding just "deckhand" (one of the any-of set) qualifies.
        roles.insert("g1".to_string(), vec!["deckhand".to_string()]);
        assert_eq!(
            c.resolve("u1", &roles),
            vec!["tools.visual-search".to_string()]
        );
    }

    #[test]
    fn resolves_union_across_guilds_and_roles() {
        let c = config();
        let mut roles = HashMap::new();
        roles.insert("g1".to_string(), vec!["og".to_string()]);
        roles.insert("g2".to_string(), vec!["member".to_string()]);
        // og grants visual-search + pricing; g2 member grants visual-search.
        assert_eq!(
            c.resolve("u1", &roles),
            vec![
                "tools.pricing".to_string(),
                "tools.visual-search".to_string()
            ]
        );
    }

    #[test]
    fn admin_grant_resolves_by_user_id_without_any_roles() {
        let c = config();
        let empty = HashMap::new();
        // The named admin id gets admin.access with no guild roles at all.
        assert_eq!(
            c.resolve("admin-uid", &empty),
            vec!["admin.access".to_string()]
        );
        // A different id gets nothing from the admin table.
        assert!(c.resolve("someone-else", &empty).is_empty());
    }

    #[test]
    fn all_of_requires_every_role() {
        let c = config();
        // Only one of the two required roles → the all-of grant misses.
        let mut one = HashMap::new();
        one.insert("g1".to_string(), vec!["founder".to_string()]);
        assert!(c.resolve("u1", &one).is_empty());
        // Both → grant applies.
        let mut both = HashMap::new();
        both.insert(
            "g1".to_string(),
            vec!["founder".to_string(), "verified".to_string()],
        );
        assert_eq!(c.resolve("u1", &both), vec!["tools.pricing".to_string()]);
    }

    #[test]
    fn non_qualifying_roles_grant_nothing() {
        let c = config();
        let mut roles = HashMap::new();
        roles.insert("g1".to_string(), vec!["random-role".to_string()]);
        assert!(c.resolve("u1", &roles).is_empty());
        // A guild not in config is ignored even with matching-looking roles.
        let mut other = HashMap::new();
        other.insert("g99".to_string(), vec!["holder".to_string()]);
        assert!(c.resolve("u1", &other).is_empty());
    }

    const PERMISSION_CFG: &str = r#"
[[server]]
guild_id = "gp"
  [[server.grant]]
  permissions = ["administrator", "manage_guild"]
  features = ["holders.admin"]
  [[server.grant]]
  roles = ["og"]
  permissions = ["manage_guild"]
  features = ["holders.both"]
"#;

    /// Administrator and Manage Server are alternatives, not a pair: either
    /// bit in the user's computed guild permissions satisfies the grant.
    #[test]
    fn administrator_or_manage_server_grants() {
        let c = GuildRoleConfig::from_toml(PERMISSION_CFG).unwrap();
        let mut permissions = HashMap::new();

        permissions.insert("gp".to_string(), GuildPermission::Administrator.bit());
        assert_eq!(
            c.resolve_with_permissions("u1", &HashMap::new(), &permissions),
            vec!["holders.admin".to_string()]
        );

        permissions.insert("gp".to_string(), GuildPermission::ManageGuild.bit());
        assert_eq!(
            c.resolve_with_permissions("u1", &HashMap::new(), &permissions),
            vec!["holders.admin".to_string()]
        );

        // Some unrelated bit (VIEW_CHANNEL) is not "runs the server".
        permissions.insert("gp".to_string(), 1 << 10);
        assert!(
            c.resolve_with_permissions("u1", &HashMap::new(), &permissions)
                .is_empty()
        );
    }

    /// A grant naming both axes requires both; either alone is not enough.
    #[test]
    fn a_grant_with_roles_and_permissions_needs_both() {
        let c = GuildRoleConfig::from_toml(PERMISSION_CFG).unwrap();
        let mut roles = HashMap::new();
        roles.insert("gp".to_string(), vec!["og".to_string()]);
        let mut permissions = HashMap::new();
        permissions.insert("gp".to_string(), GuildPermission::ManageGuild.bit());

        let granted = c.resolve_with_permissions("u1", &roles, &permissions);
        assert_eq!(
            granted,
            vec!["holders.admin".to_string(), "holders.both".to_string(),]
        );

        // Manage Server without the role does not satisfy the both-axes grant.
        let granted = c.resolve_with_permissions("u1", &HashMap::new(), &permissions);
        assert_eq!(granted, vec!["holders.admin".to_string()]);
    }

    /// A guild the user is not in contributes nothing, and an empty grant is
    /// a config accident rather than an everyone-grant.
    #[test]
    fn permission_grants_need_guild_membership() {
        let c = GuildRoleConfig::from_toml(
            r#"
[[server]]
guild_id = "gp"
  [[server.grant]]
  permissions = ["administrator"]
  features = ["holders.admin"]
  [[server.grant]]
  features = ["holders.accident"]
"#,
        )
        .unwrap();
        assert!(
            c.resolve_with_permissions("u1", &HashMap::new(), &HashMap::new())
                .is_empty(),
            "no guild entry means no grant"
        );
        let mut permissions = HashMap::new();
        permissions.insert("gp".to_string(), GuildPermission::Administrator.bit());
        assert_eq!(
            c.resolve_with_permissions("u1", &HashMap::new(), &permissions),
            vec!["holders.admin".to_string()],
            "the empty grant must still match nothing"
        );
    }

    #[test]
    fn authorize_url_encodes_scope_and_redirect() {
        let u = authorize_url(
            "client123",
            "https://ownership.cnft.dev/auth/discord/callback",
            scopes::REQUIRED,
            "nonce",
        );
        assert!(u.contains("client_id=client123"));
        assert!(u.contains("scope=identify%20guilds%20guilds.members.read"));
        assert!(
            u.contains("redirect_uri=https%3A%2F%2Fownership.cnft.dev%2Fauth%2Fdiscord%2Fcallback")
        );
        assert!(u.contains("state=nonce"));
    }

    /// A multi-project surface needs to know *which* guild granted the
    /// feature; the flat set is the union and cannot answer that.
    #[test]
    fn per_guild_entitlements_name_only_the_qualifying_guild() {
        let mut roles = HashMap::new();
        roles.insert("g1".to_string(), vec!["holder".to_string()]);
        roles.insert("g2".to_string(), vec!["member".to_string()]);

        let by_guild = config().resolve_by_guild_with_permissions(&roles, &HashMap::new());
        assert_eq!(
            by_guild.get("g1").expect("g1 granted"),
            &BTreeSet::from(["tools.visual-search".to_string()])
        );
        assert_eq!(
            by_guild.get("g2").expect("g2 granted"),
            &BTreeSet::from(["tools.visual-search".to_string()])
        );
        assert!(
            !by_guild.contains_key("g3"),
            "g3 was not a member, so it must not appear at all"
        );

        // The flat view is still the union, unchanged.
        assert_eq!(
            config().resolve_with_permissions("u1", &roles, &HashMap::new()),
            vec!["tools.visual-search".to_string()]
        );
    }

    #[test]
    fn a_permission_grant_is_scoped_to_its_own_guild() {
        let mut permissions = HashMap::new();
        permissions.insert("gp".to_string(), GuildPermission::Administrator.bit());
        let c = GuildRoleConfig::from_toml(PERMISSION_CFG).unwrap();
        let by_guild = c.resolve_by_guild_with_permissions(&HashMap::new(), &permissions);
        assert_eq!(
            by_guild.get("gp").expect("gp granted"),
            &BTreeSet::from(["holders.admin".to_string()])
        );
        assert!(
            !by_guild.contains_key("g1"),
            "holding admin in gp says nothing about g1"
        );
    }
}
