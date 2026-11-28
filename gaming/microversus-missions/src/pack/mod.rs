//! Content packs: everything a collection supplies to the engine
//! (`docs/MISSION_CONTENT_PACK.md` D4).
//!
//! Loading is byte-oriented (`from_parts`) rather than path-oriented, because
//! the worker reads pack files from R2 and the CLI reads them from disk. Only
//! the CLI-facing `from_dir` touches the filesystem, behind `std`-only code
//! the worker never calls.

mod attrition;
mod economy;
mod fixtures;
mod requirements;
mod roles;

pub use attrition::{AttritionConfig, Condition, Ladder, RepairCosts};
pub use economy::{CooldownTable, EconomyConfig, LevelGate, TierYield, XpWeights, YieldTable};
pub use fixtures::{Fixture, FixtureConfig};
pub use requirements::{check_all, SquadRequirement};
pub use roles::{slugify, RoleDefinition, RoleDerivation, RoleMatch, RolesConfig, TraitValue};

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// `pack.toml` — pack identity and limits.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PackMeta {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_id: Option<String>,

    /// Trait key whose values are the pack's roles. **Optional** — Ug vs Donut
    /// has no role/faction trait and derives nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_axis: Option<String>,

    #[serde(default = "default_max_squad")]
    pub max_squad_size: u8,

    #[serde(default = "default_max_beats")]
    pub max_beats: usize,

    #[serde(default = "default_contract_version")]
    pub contract_version: i32,

    /// Game world this pack's persistent asset state belongs to.
    ///
    /// Defaults to [`Self::id`], and for missions that default is usually
    /// right: a pack declares a `policy_id` and draws its roster from that
    /// collection, so **the pack is the world**. The guild is only where the
    /// command was typed.
    ///
    /// Set explicitly to share progression across packs — two packs over the
    /// same collection that should agree about an asset's condition.
    ///
    /// Deliberately *not* guild-derived: an NFT is one object, and the same
    /// asset holding different wound states per server would let a player dodge
    /// the cost-of-failure loop by switching servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world: Option<String>,

    /// Season for persistent asset state.
    ///
    /// **Changing this resets every asset's progression** for this world:
    /// season is part of the primary key of `season_asset_state`, so a new
    /// season means every asset reads back Fresh at level 1. That is the point
    /// — but it makes this the most destructive field in the file.
    ///
    /// Hence: authored explicitly, and **never derived** from a content hash or
    /// [`Self::contract_version`]. Patching a mission after launch — a typo, a
    /// balance tweak — must not churn the season. A pack that says nothing
    /// stays in [`DEFAULT_SEASON`] indefinitely, which is the safe direction to
    /// fail.
    #[serde(default = "default_season")]
    pub season: String,
}

/// Season a pack gets when it declares none. Stable forever — a silent bump
/// would wipe progression.
pub const DEFAULT_SEASON: &str = "s1";

fn default_season() -> String {
    DEFAULT_SEASON.to_string()
}

impl PackMeta {
    /// The world this pack's asset state belongs to.
    pub fn world(&self) -> &str {
        self.world.as_deref().unwrap_or(&self.id)
    }

    /// `{world}:{season}` — the partition key `season_asset_state` is keyed by.
    ///
    /// Built here rather than at each call site so the two halves can't be
    /// assembled in the wrong order, or with a stray separator, by a caller
    /// that only has one of them in hand.
    pub fn season_key(&self) -> String {
        format!("{}:{}", self.world(), self.season)
    }
}

/// A pack that says nothing gets the full contract allowance.
///
/// Derived from the constant rather than repeated: a literal here that drifted
/// *above* [`MAX_SQUAD_SLOTS`] would make every pack omitting the field fail
/// validation with a message about a limit it never set.
fn default_max_squad() -> u8 {
    crate::contract::MAX_SQUAD_SLOTS
}
fn default_max_beats() -> usize {
    12
}
fn default_contract_version() -> i32 {
    crate::CONTRACT_VERSION
}

/// One entry on the mission board.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MissionDef {
    pub id: String,
    pub name: String,
    #[serde(default = "default_tier")]
    pub tier: u8,
    /// Story id; resolves to `narratives/<story>.ink.json`.
    pub story: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blurb: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default = "default_weight")]
    pub weight: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_cooldown: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer_window: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<SquadRequirement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub art: Option<String>,
    /// Material drops. **Never authored** — the validator extracts these from
    /// the story's `material:` tags and writes them into the built manifest,
    /// so a board listing can't drift from what the story actually gives.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drops: Vec<String>,
}

fn default_tier() -> u8 {
    1
}
fn default_weight() -> u32 {
    10
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct MissionsConfig {
    #[serde(default, rename = "mission")]
    pub missions: Vec<MissionDef>,
}

/// A craftable material.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MaterialDef {
    pub id: String,
    pub name: String,
}

/// A crafting recipe. Mirrors `microversus-crafting`'s shape; the pack owns
/// the declaration, the crafting crate owns the project mechanics.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RecipeDef {
    pub id: String,
    pub name: String,
    #[serde(default = "default_recipe_tier")]
    pub tier: String,
    #[serde(default = "default_min_contributors")]
    pub min_contributors: u8,
    #[serde(default)]
    pub forge_fee: u32,
    #[serde(default)]
    pub materials: HashMap<String, u32>,
}

fn default_recipe_tier() -> String {
    "common".into()
}
fn default_min_contributors() -> u8 {
    1
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct RecipesConfig {
    #[serde(default, rename = "material")]
    pub materials: Vec<MaterialDef>,
    #[serde(default, rename = "recipe")]
    pub recipes: Vec<RecipeDef>,
}

/// A trophy unlockable for the base.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TrophyDef {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_slot: Option<String>,
    #[serde(default)]
    pub first_only: bool,
}

/// A recordable service-history event.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct HistoryEventDef {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct TrophiesConfig {
    #[serde(default, rename = "trophy")]
    pub trophies: Vec<TrophyDef>,
    #[serde(default, rename = "history_event")]
    pub history_events: Vec<HistoryEventDef>,
}

/// What points can be spent on. `kind` is a closed set mirroring the engine's
/// `Redemption` enum — a pack **cannot** declare a payout
/// (`docs/MISSION_ENGINE_DESIGN.md` §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RedemptionKind {
    Repair,
    CooldownSkip,
    SquadSlot,
    Cosmetic,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CatalogueItem {
    pub id: String,
    pub kind: RedemptionKind,
    pub price: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub art: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct CatalogueConfig {
    #[serde(default, rename = "item")]
    pub items: Vec<CatalogueItem>,
}

/// A fully loaded content pack.
#[derive(Debug, Clone)]
pub struct ContentPack {
    pub meta: PackMeta,
    pub roles: RolesConfig,
    pub missions: MissionsConfig,
    pub attrition: AttritionConfig,
    pub economy: EconomyConfig,
    pub recipes: RecipesConfig,
    pub trophies: TrophiesConfig,
    pub catalogue: CatalogueConfig,
    pub fixtures: FixtureConfig,
}

#[derive(Debug, thiserror::Error)]
pub enum PackError {
    #[error("missing required pack file: {0}")]
    Missing(&'static str),

    #[error("failed to parse {file}: {source}")]
    Parse {
        file: String,
        #[source]
        source: toml::de::Error,
    },

    #[error("failed to read {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("{0}")]
    Invalid(String),
}

impl ContentPack {
    /// Load from named file contents — the worker's path (R2 bytes) and the
    /// CLI's path (via [`ContentPack::from_dir`]) both land here.
    ///
    /// Only `pack.toml` is required; everything else defaults empty so a pack
    /// can grow incrementally during authoring.
    pub fn from_parts(files: &HashMap<String, String>) -> Result<Self, PackError> {
        let meta: PackMeta = parse_required(files, "pack.toml")?;
        let mut roles: RolesConfig = parse_optional(files, "roles.toml")?;
        let missions: MissionsConfig = parse_optional(files, "missions.toml")?;
        let attrition: AttritionConfig = parse_optional(files, "attrition.toml")?;
        let economy: EconomyConfig = parse_optional(files, "economy.toml")?;
        let recipes: RecipesConfig = parse_optional(files, "recipes.toml")?;
        let trophies: TrophiesConfig = parse_optional(files, "trophies.toml")?;
        let catalogue: CatalogueConfig = parse_optional(files, "catalogue.toml")?;
        let fixtures: FixtureConfig = parse_optional(files, "fixtures.toml")?;

        if meta.contract_version != crate::CONTRACT_VERSION {
            return Err(PackError::Invalid(format!(
                "pack.toml declares contract_version {} but this engine implements {}",
                meta.contract_version,
                crate::CONTRACT_VERSION
            )));
        }

        if meta.max_squad_size > crate::contract::MAX_SQUAD_SLOTS {
            return Err(PackError::Invalid(format!(
                "max_squad_size {} exceeds the {} member slots the contract exposes",
                meta.max_squad_size,
                crate::contract::MAX_SQUAD_SLOTS
            )));
        }

        // `season_key` is `{world}:{season}`, so a colon in either half makes
        // the composite key ambiguous — `a:b` + `c` and `a` + `b:c` collide.
        // That would silently merge two worlds' asset progression, which is
        // unrecoverable once written, so it is refused at load rather than
        // discovered in the data.
        for (field, value) in [("world", meta.world()), ("season", meta.season.as_str())] {
            if value.is_empty() {
                return Err(PackError::Invalid(format!("{field} must not be empty")));
            }
            if value.contains(':') {
                return Err(PackError::Invalid(format!(
                    "{field} {value:?} must not contain ':' — it separates the two halves of the \
                     season key, and a colon inside one makes the key ambiguous"
                )));
            }
        }

        // Derivation without an axis is a config mistake, not a silent no-op:
        // the author expected roles to appear and none would.
        if roles.derive.from_axis {
            let Some(axis) = meta.primary_axis.as_deref() else {
                return Err(PackError::Invalid(
                    "roles.toml sets [derive] from_axis but pack.toml declares no primary_axis"
                        .to_string(),
                ));
            };
            if roles.derive.values.is_empty() {
                return Err(PackError::Invalid(format!(
                    "roles.toml sets [derive] from_axis but lists no `values` for `{axis}` — \
                     derivation would silently produce no roles, and every has_<role> gate in \
                     every story would stay shut. Populate them from the collection's trait \
                     schema (`narrative-tools mission sync-traits`)."
                )));
            }
            let values = roles.derive.values.clone();
            roles.expand_from_axis(axis, &values);
        }

        let pack = Self {
            meta,
            roles,
            missions,
            attrition,
            economy,
            recipes,
            trophies,
            catalogue,
            fixtures,
        };
        pack.validate_internal_references()?;
        Ok(pack)
    }

    /// Load from a directory. CLI-side only.
    pub fn from_dir(dir: &std::path::Path) -> Result<Self, PackError> {
        const FILES: &[&str] = &[
            "pack.toml",
            "roles.toml",
            "missions.toml",
            "attrition.toml",
            "economy.toml",
            "recipes.toml",
            "trophies.toml",
            "catalogue.toml",
            "fixtures.toml",
        ];

        let mut files = HashMap::new();
        for name in FILES {
            let path = dir.join(name);
            if !path.exists() {
                continue;
            }
            let content = std::fs::read_to_string(&path).map_err(|source| PackError::Io {
                path: path.display().to_string(),
                source,
            })?;
            files.insert((*name).to_string(), content);
        }
        Self::from_parts(&files)
    }

    /// Role ids, used to generate `has_*`/`count_*` Ink variables.
    pub fn role_ids(&self) -> Vec<String> {
        self.roles.role_ids()
    }

    pub fn mission(&self, id: &str) -> Option<&MissionDef> {
        self.missions.missions.iter().find(|m| m.id == id)
    }

    pub fn has_material(&self, id: &str) -> bool {
        self.recipes.materials.iter().any(|m| m.id == id)
    }

    pub fn has_trophy(&self, id: &str) -> bool {
        self.trophies.trophies.iter().any(|t| t.id == id)
    }

    pub fn has_history_event(&self, id: &str) -> bool {
        self.trophies.history_events.iter().any(|e| e.id == id)
    }

    pub fn has_role(&self, id: &str) -> bool {
        self.roles.roles.iter().any(|r| r.id == id)
    }

    /// Cross-file checks that don't need a story.
    fn validate_internal_references(&self) -> Result<(), PackError> {
        for mission in &self.missions.missions {
            if !(1..=3).contains(&mission.tier) {
                return Err(PackError::Invalid(format!(
                    "mission `{}` has tier {} (expected 1–3)",
                    mission.id, mission.tier
                )));
            }
            for req in &mission.requires {
                if let Some(role) = req.referenced_roles() {
                    if !self.has_role(role) {
                        return Err(PackError::Invalid(format!(
                            "mission `{}` requires role `{role}`, which roles.toml doesn't declare",
                            mission.id
                        )));
                    }
                }
                if req.needs_axis() && self.meta.primary_axis.is_none() {
                    return Err(PackError::Invalid(format!(
                        "mission `{}` has an axis-scoped requirement but the pack declares no primary_axis",
                        mission.id
                    )));
                }
            }
        }

        for recipe in &self.recipes.recipes {
            for material in recipe.materials.keys() {
                if !self.has_material(material) {
                    return Err(PackError::Invalid(format!(
                        "recipe `{}` needs undeclared material `{material}`",
                        recipe.id
                    )));
                }
            }
        }

        Ok(())
    }
}

fn parse_required<T: for<'de> Deserialize<'de>>(
    files: &HashMap<String, String>,
    name: &'static str,
) -> Result<T, PackError> {
    let raw = files.get(name).ok_or(PackError::Missing(name))?;
    toml::from_str(raw).map_err(|source| PackError::Parse {
        file: name.to_string(),
        source,
    })
}

fn parse_optional<T: for<'de> Deserialize<'de> + Default>(
    files: &HashMap<String, String>,
    name: &'static str,
) -> Result<T, PackError> {
    match files.get(name) {
        None => Ok(T::default()),
        Some(raw) => toml::from_str(raw).map_err(|source| PackError::Parse {
            file: name.to_string(),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    const MINIMAL: &str = r#"
id = "toolheads"
name = "Toolheads"
primary_axis = "role"
"#;

    #[test]
    fn a_pack_needs_only_pack_toml() {
        let pack = ContentPack::from_parts(&files(&[("pack.toml", MINIMAL)])).unwrap();
        assert_eq!(pack.meta.id, "toolheads");
        assert_eq!(pack.meta.max_squad_size, crate::contract::MAX_SQUAD_SLOTS);
        assert_eq!(pack.meta.max_beats, 12);
        assert!(pack.role_ids().is_empty());
    }

    #[test]
    fn axis_is_optional() {
        let pack = ContentPack::from_parts(&files(&[(
            "pack.toml",
            r#"id = "ug"
name = "Ug vs Donut""#,
        )]))
        .unwrap();
        assert!(pack.meta.primary_axis.is_none());
    }

    #[test]
    fn derive_without_an_axis_is_rejected_loudly() {
        // Silently deriving nothing would leave the author wondering why
        // has_* variables never fire.
        let err = ContentPack::from_parts(&files(&[
            ("pack.toml", "id = \"ug\"\nname = \"Ug\""),
            ("roles.toml", "[derive]\nfrom_axis = true"),
        ]))
        .unwrap_err();
        assert!(err.to_string().contains("primary_axis"), "{err}");
    }

    #[test]
    fn squad_size_cannot_exceed_contract_slots() {
        let err = ContentPack::from_parts(&files(&[(
            "pack.toml",
            "id = \"x\"\nname = \"X\"\nmax_squad_size = 9",
        )]))
        .unwrap_err();
        assert!(err.to_string().contains("member slots"), "{err}");
    }

    #[test]
    fn contract_version_mismatch_is_rejected() {
        // Derived from the current version so bumping the contract doesn't
        // silently turn this into a no-op test.
        let wrong = crate::CONTRACT_VERSION + 1;
        let err = ContentPack::from_parts(&files(&[(
            "pack.toml",
            &format!("id = \"x\"\nname = \"X\"\ncontract_version = {wrong}"),
        )]))
        .unwrap_err();
        assert!(err.to_string().contains("contract_version"), "{err}");
    }

    #[test]
    fn mission_requiring_an_undeclared_role_is_rejected() {
        let err = ContentPack::from_parts(&files(&[
            ("pack.toml", MINIMAL),
            (
                "missions.toml",
                r#"
[[mission]]
id = "m1"
name = "M1"
story = "m1"
requires = [{ type = "min_role", role = "medic", count = 1 }]
"#,
            ),
        ]))
        .unwrap_err();
        assert!(err.to_string().contains("medic"), "{err}");
    }

    #[test]
    fn axis_requirement_on_axis_less_pack_is_rejected() {
        let err = ContentPack::from_parts(&files(&[
            ("pack.toml", "id = \"ug\"\nname = \"Ug\""),
            (
                "missions.toml",
                r#"
[[mission]]
id = "m1"
name = "M1"
story = "m1"
requires = [{ type = "uniform" }]
"#,
            ),
        ]))
        .unwrap_err();
        assert!(err.to_string().contains("primary_axis"), "{err}");
    }

    #[test]
    fn recipe_with_undeclared_material_is_rejected() {
        let err = ContentPack::from_parts(&files(&[
            ("pack.toml", MINIMAL),
            (
                "recipes.toml",
                r#"
[[material]]
id = "scrap"
name = "Scrap"

[[recipe]]
id = "r1"
name = "R1"
[recipe.materials]
unobtainium = 3
"#,
            ),
        ]))
        .unwrap_err();
        assert!(err.to_string().contains("unobtainium"), "{err}");
    }

    #[test]
    fn catalogue_cannot_express_a_payout() {
        // The closed enum is the invariant — a pack declaring `kind = "tip"`
        // must fail to parse, not be ignored.
        let err = ContentPack::from_parts(&files(&[
            ("pack.toml", MINIMAL),
            (
                "catalogue.toml",
                "[[item]]\nid = \"x\"\nkind = \"tip\"\nprice = 1",
            ),
        ]))
        .unwrap_err();
        assert!(matches!(err, PackError::Parse { .. }), "{err}");
    }

    #[test]
    fn a_pack_that_says_nothing_is_its_own_world_in_the_default_season() {
        // The safe direction to fail. A pack declaring neither field must land
        // somewhere stable, because the alternative — deriving either from
        // content — turns a typo fix into a progression wipe.
        let pack = ContentPack::from_parts(&files(&[("pack.toml", MINIMAL)])).unwrap();
        assert_eq!(pack.meta.world(), "toolheads");
        assert_eq!(pack.meta.season, DEFAULT_SEASON);
        assert_eq!(pack.meta.season_key(), "toolheads:s1");
    }

    #[test]
    fn an_explicit_world_lets_two_packs_share_progression() {
        // The reason `world` exists at all: two packs over one collection that
        // should agree about an asset's condition.
        let pack = ContentPack::from_parts(&files(&[(
            "pack.toml",
            "id = \"toolheads-raids\"\nname = \"Raids\"\nworld = \"toolheads\"\nseason = \"s2\"\n",
        )]))
        .unwrap();
        assert_eq!(pack.meta.world(), "toolheads");
        assert_eq!(pack.meta.season_key(), "toolheads:s2");
    }

    #[test]
    fn a_colon_in_either_half_is_refused_at_load() {
        // `{world}:{season}` is ambiguous if either half contains the
        // separator — `a:b` + `c` collides with `a` + `b:c`, silently merging
        // two worlds' asset state. Unrecoverable once written, so it fails
        // here instead.
        for meta in [
            "id = \"p\"\nname = \"P\"\nworld = \"a:b\"\n",
            "id = \"p\"\nname = \"P\"\nseason = \"s:1\"\n",
        ] {
            let err = ContentPack::from_parts(&files(&[("pack.toml", meta)])).unwrap_err();
            assert!(err.to_string().contains("':'"), "{err}");
        }
    }

    #[test]
    fn an_empty_season_is_refused() {
        let err = ContentPack::from_parts(&files(&[(
            "pack.toml",
            "id = \"p\"\nname = \"P\"\nseason = \"\"\n",
        )]))
        .unwrap_err();
        assert!(err.to_string().contains("season"), "{err}");
    }

    #[test]
    fn bad_tier_is_rejected() {
        let err = ContentPack::from_parts(&files(&[
            ("pack.toml", MINIMAL),
            (
                "missions.toml",
                "[[mission]]\nid = \"m\"\nname = \"M\"\nstory = \"m\"\ntier = 7",
            ),
        ]))
        .unwrap_err();
        assert!(err.to_string().contains("tier"), "{err}");
    }
}
