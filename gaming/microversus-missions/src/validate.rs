//! Authoring-time checks (`docs/MISSION_INK_CONTRACT.md` §8).
//!
//! Errors block; warnings inform. The split matters: a story with an unknown
//! tag is broken and must not ship, but a story with no `public:` line just
//! means a quieter deployment message, which may be exactly what the author
//! wanted.

use std::collections::BTreeMap;

use crate::contract::{
    looks_like_engine_variable, probe_list, MissionOutcome, Squad, Tag, VarValue,
};
use crate::pack::ContentPack;
use crate::walk::{self, WalkResult};

/// One finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub message: String,
    /// Where it was found — a fixture id, or `None` for a static check.
    pub fixture: Option<String>,
}

impl Finding {
    fn global(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            fixture: None,
        }
    }

    fn in_fixture(fixture: &str, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            fixture: Some(fixture.to_string()),
        }
    }
}

/// Per-fixture summary — the table an author reads.
#[derive(Debug, Clone)]
pub struct FixtureReport {
    pub fixture_id: String,
    pub paths: usize,
    pub max_depth: usize,
    pub outcomes: Vec<MissionOutcome>,
    pub materials: BTreeMap<String, u32>,
    /// (min, max) strain steps per outcome label.
    pub strain: BTreeMap<String, (i16, i16)>,
    pub incomplete: bool,
}

/// The full result of validating one story.
#[derive(Debug, Clone, Default)]
pub struct Report {
    pub story_id: String,
    pub errors: Vec<Finding>,
    pub warnings: Vec<Finding>,
    pub fixtures: Vec<FixtureReport>,
    /// Materials the story can drop, for the built manifest.
    pub drops: Vec<String>,
}

impl Report {
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Discord's button-label limit; a longer bracket silently breaks the adapter.
const MAX_CHOICE_LABEL: usize = 80;
/// Soft guidance for phone readability (contract §7).
const SOFT_MAX_BEAT_CHARS: usize = 600;

/// Validate one compiled story against a pack.
pub fn validate_story(
    story_json: &str,
    pack: &ContentPack,
    story_id: &str,
    seeds: &[i32],
) -> Report {
    let mut report = Report {
        story_id: story_id.to_string(),
        ..Default::default()
    };

    let role_ids = pack.role_ids();

    // ── Static: declared variables ──────────────────────────────────────
    let known: Vec<String> = probe_list(&role_ids).into_iter().map(|v| v.name).collect();
    let declared = match walk::declared_variables(story_json, &known) {
        Ok(d) => d,
        Err(e) => {
            report.errors.push(Finding::global(e.to_string()));
            return report;
        }
    };

    // contract_version must be present and current.
    match walk::int_variable(story_json, "contract_version") {
        Ok(Some(v)) if v == crate::CONTRACT_VERSION => {}
        Ok(Some(v)) => report.errors.push(Finding::global(format!(
            "contract_version is {v}, expected {}",
            crate::CONTRACT_VERSION
        ))),
        Ok(None) => report
            .errors
            .push(Finding::global("missing `VAR contract_version`")),
        Err(e) => report.errors.push(Finding::global(e.to_string())),
    }

    if !declared.iter().any(|d| d == "run_seed") {
        report.errors.push(Finding::global(
            "missing `VAR run_seed` — the story cannot be seeded, so runs won't replay",
        ));
    }

    // A story from before `squad_roles` still declares `has_<role>`. The
    // engine no longer injects those, so they silently keep their declared
    // default — a gate that reads as working and is stuck on/off forever.
    // Probing is exact: if the story declares the name, bladeink sees it.
    for role in &role_ids {
        let stale = format!("has_{role}");
        if walk::declared_variables(story_json, std::slice::from_ref(&stale))
            .map(|found| !found.is_empty())
            .unwrap_or(false)
        {
            report.errors.push(Finding::global(format!(
                "`{stale}` is no longer injected — the engine would leave it at its                  declared default forever. Use `{{squad_roles has {role}}}` instead"
            )));
        }
    }

    // A story written against a larger squad still declares `member_5_*`. The
    // engine injects only `member_1..MAX_SQUAD_SLOTS`, so the extras keep their
    // declared defaults forever — `member_5_present = false` reads as "that
    // slot is empty" rather than "that slot cannot exist", so a gate on it is
    // quietly dead rather than obviously wrong.
    //
    // Probed a few slots past the ceiling: enough to catch a story from any
    // previous ceiling without unbounded probing.
    for slot in (crate::contract::MAX_SQUAD_SLOTS + 1)..=(crate::contract::MAX_SQUAD_SLOTS + 4) {
        let stale = format!("member_{slot}_present");
        if walk::declared_variables(story_json, std::slice::from_ref(&stale))
            .map(|found| !found.is_empty())
            .unwrap_or(false)
        {
            report.errors.push(Finding::global(format!(
                "`member_{slot}_*` is beyond the {} squad slots the engine injects — \
                 those VARs would keep their declared defaults forever. \
                 Regenerate the preamble with `just missions-vars <pack>`",
                crate::contract::MAX_SQUAD_SLOTS
            )));
        }
    }

    // The LIST declarations must match the engine exactly. Ink numbers items
    // positionally, so a reordered, renamed or truncated declaration takes
    // injected values that mean something else — silently. This is the check
    // that makes the positional coupling safe, and it's why the preamble is
    // generated rather than hand-written.
    report
        .errors
        .extend(check_list_declarations(story_json, &role_ids));

    // v1 injected conditions as strings, so a story could compare against the
    // pack's *display* name and silently never fire. v2 uses lists, but a
    // story carrying a leftover string comparison would still compile — catch
    // it rather than let it look like it works.
    for condition in crate::pack::Condition::ALL {
        for candidate in [
            pack.attrition.ladder.name_of(condition).to_string(),
            condition.as_str().to_string(),
        ] {
            if story_mentions_literal(story_json, &candidate) {
                report.warnings.push(Finding::global(format!(
                    "story contains the string literal \"{candidate}\"; conditions are an Ink \
                     LIST in contract v{} — compare with `{} `, not a string",
                    crate::CONTRACT_VERSION,
                    condition.as_str()
                )));
            }
        }
    }

    // Axis variables on an axis-less pack can never fire.
    if pack.meta.primary_axis.is_none() {
        for name in ["squad_uniform", "squad_axis_count"] {
            if declared.iter().any(|d| d == name) {
                report.warnings.push(Finding::global(format!(
                    "`{name}` is declared but this pack has no primary_axis — the branch can never fire"
                )));
            }
        }
    }

    // ── Walk every fixture × seed ───────────────────────────────────────
    if pack.fixtures.fixtures.is_empty() {
        report.warnings.push(Finding::global(
            "pack declares no fixtures — nothing walked",
        ));
        return report;
    }

    let mut all_materials: BTreeMap<String, u32> = BTreeMap::new();

    for fixture in &pack.fixtures.fixtures {
        let squad = fixture.to_squad();
        if squad.size() > pack.meta.max_squad_size as usize {
            report.errors.push(Finding::in_fixture(
                &fixture.id,
                format!(
                    "fixture has {} members but the pack allows {}",
                    squad.size(),
                    pack.meta.max_squad_size
                ),
            ));
            continue;
        }

        let mut combined: Option<WalkResult> = None;

        for &seed in seeds {
            let run_vars = run_context(pack, story_id);
            let result =
                match walk::walk_story(story_json, pack, &squad, &fixture.id, seed, &run_vars) {
                    Ok(r) => r,
                    Err(e) => {
                        report
                            .errors
                            .push(Finding::in_fixture(&fixture.id, e.to_string()));
                        continue;
                    }
                };

            check_walk(&result, &squad, pack, &declared, &role_ids, &mut report);

            for (id, qty) in result.materials() {
                let entry = all_materials.entry(id).or_insert(0);
                *entry = (*entry).max(qty);
            }

            match &mut combined {
                None => combined = Some(result),
                Some(acc) => acc.paths.extend(result.paths),
            }
        }

        if let Some(result) = combined {
            report.fixtures.push(FixtureReport {
                fixture_id: fixture.id.clone(),
                paths: result.paths.len(),
                max_depth: result.max_depth(),
                outcomes: result.reachable_outcomes().into_iter().collect(),
                materials: result.materials(),
                strain: result.strain_by_outcome(&squad),
                incomplete: result.incomplete,
            });
        }
    }

    report.drops = all_materials.keys().cloned().collect();

    // A story nobody can finish successfully is usually a bug, but it's the
    // author's call — warn rather than block.
    if !report.fixtures.is_empty()
        && !report
            .fixtures
            .iter()
            .any(|f| f.outcomes.contains(&MissionOutcome::Success))
    {
        report
            .warnings
            .push(Finding::global("no fixture can reach outcome:success"));
    }

    report
}

/// Checks that need a completed walk.
fn check_walk(
    result: &WalkResult,
    squad: &Squad,
    pack: &ContentPack,
    declared: &[String],
    role_ids: &[String],
    report: &mut Report,
) {
    let fixture = &result.fixture_id;

    if result.incomplete {
        report.warnings.push(Finding::in_fixture(
            fixture,
            "walk hit its path budget — coverage is partial, not exhaustive",
        ));
    }

    if !result.any_public_tag() {
        report.warnings.push(Finding::in_fixture(
            fixture,
            "no `public:` tag on any path — the deployment message will only show deploy → result",
        ));
    }

    for path in &result.paths {
        let where_ = format!("path [{}]", path.labels.join(" → "));

        // Terminal outcome.
        match path.outcome_count {
            0 => report.errors.push(Finding::in_fixture(
                fixture,
                format!("{where_} ends without an `outcome:` tag"),
            )),
            1 => {}
            n => report.errors.push(Finding::in_fixture(
                fixture,
                format!("{where_} declares {n} `outcome:` tags; exactly one is allowed"),
            )),
        }

        if path.truncated {
            report.errors.push(Finding::in_fixture(
                fixture,
                format!(
                    "{where_} exceeds max_beats ({}) without resolving",
                    pack.meta.max_beats
                ),
            ));
        }

        // Choice labels must fit a Discord button.
        for label in &path.labels {
            if label.chars().count() > MAX_CHOICE_LABEL {
                report.errors.push(Finding::in_fixture(
                    fixture,
                    format!(
                        "choice label is {} chars (max {MAX_CHOICE_LABEL}): \"{}…\"",
                        label.chars().count(),
                        label.chars().take(40).collect::<String>()
                    ),
                ));
            }
        }

        for text in &path.beat_texts {
            if text.chars().count() > SOFT_MAX_BEAT_CHARS {
                report.warnings.push(Finding::in_fixture(
                    fixture,
                    format!(
                        "a beat is {} chars; over ~{SOFT_MAX_BEAT_CHARS} reads poorly on a phone",
                        text.chars().count()
                    ),
                ));
            }
        }

        // Tag-level checks.
        let mut strained_roles: Vec<&str> = Vec::new();
        for beat in &path.beats {
            for tag in &beat.tags {
                match tag {
                    Tag::Unknown(raw) => report.errors.push(Finding::in_fixture(
                        fixture,
                        format!("unknown tag `{raw}` — not contract vocabulary"),
                    )),
                    Tag::Action(name) => report.warnings.push(Finding::in_fixture(
                        fixture,
                        format!("`action:{name}` is reserved and ignored in mission stories"),
                    )),
                    Tag::Material { id, .. } if !pack.has_material(id) => {
                        report.errors.push(Finding::in_fixture(
                            fixture,
                            format!("`material:{id}` is not declared in recipes.toml"),
                        ))
                    }
                    Tag::Trophy(id) if !pack.has_trophy(id) => {
                        report.errors.push(Finding::in_fixture(
                            fixture,
                            format!("`trophy:{id}` is not declared in trophies.toml"),
                        ))
                    }
                    Tag::History { event, .. } if !pack.has_history_event(event) => {
                        report.errors.push(Finding::in_fixture(
                            fixture,
                            format!("`history:…:{event}` is not a declared history event"),
                        ))
                    }
                    Tag::Strain {
                        target: crate::contract::Target::Role(role),
                        ..
                    } => {
                        if pack.has_role(role) {
                            strained_roles.push(role.as_str());
                        } else {
                            report.errors.push(Finding::in_fixture(
                                fixture,
                                format!("`strain:{role}` targets a role the pack doesn't declare"),
                            ));
                        }
                    }
                    Tag::Speaker(id) => {
                        let is_member = id
                            .strip_prefix("member_")
                            .and_then(|n| n.parse::<u8>().ok())
                            .is_some_and(|n| (1..=crate::contract::MAX_SQUAD_SLOTS).contains(&n));
                        if !is_member && !id.is_empty() {
                            // Characters live in characters.toml, which this
                            // crate doesn't parse — the CLI cross-checks it.
                        }
                    }
                    _ => {}
                }
            }
        }

        // A `strain:<role>` on a path that never asserted `has_<role>` is a
        // no-op waiting to happen: the author probably meant to guard it.
        for role in strained_roles {
            let guard = format!("has_{role}");
            if !declared.contains(&guard) && role_ids.iter().any(|r| r == role) {
                report.warnings.push(Finding::in_fixture(
                    fixture,
                    format!(
                        "`strain:{role}` appears but the story never declares `{guard}` — \
                         if no member holds that role the strain silently does nothing"
                    ),
                ));
            }
        }

        // Resolution sanity: the record must be derivable.
        let _ = path.resolve(squad, result.seed);
    }
}

/// Assert the story's `LIST` declarations match the engine's, exactly and in
/// order.
///
/// Compiled Ink carries `listDefs` as `{ "ListName": { "item": value } }`, so
/// this is an exact comparison rather than a heuristic. A story that doesn't
/// declare a list at all is fine — it simply doesn't use it.
fn check_list_declarations(story_json: &str, role_ids: &[String]) -> Vec<Finding> {
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(story_json) else {
        return vec![Finding::global("story JSON could not be parsed")];
    };
    let Some(defs) = parsed.get("listDefs").and_then(|d| d.as_object()) else {
        // No lists declared anywhere; nothing to check.
        return Vec::new();
    };

    let mut findings = Vec::new();

    for expected in crate::contract::all_lists(role_ids) {
        let Some(actual) = defs.get(&expected.name).and_then(|d| d.as_object()) else {
            continue; // story doesn't use this list
        };

        for (index, item) in expected.items.iter().enumerate() {
            let want = (index + 1) as i64;
            match actual.get(item).and_then(|v| v.as_i64()) {
                Some(got) if got == want => {}
                Some(got) => findings.push(Finding::global(format!(
                    "LIST {} declares `{item}` = {got}, engine injects {want} — \
                     regenerate the preamble with `mission vars`",
                    expected.name
                ))),
                None => findings.push(Finding::global(format!(
                    "LIST {} is missing `{item}` — regenerate the preamble with `mission vars`",
                    expected.name
                ))),
            }
        }

        for extra in actual.keys() {
            if !expected.items.iter().any(|i| i == extra) {
                findings.push(Finding::global(format!(
                    "LIST {} declares `{extra}`, which the engine doesn't know — \
                     regenerate the preamble with `mission vars`",
                    expected.name
                )));
            }
        }
    }

    findings
}

/// Does the compiled story contain this string as a literal?
///
/// Compiled Ink stores string constants as `{"^text"}` entries, so a substring
/// search over the JSON is enough to spot a comparison against the wrong
/// vocabulary. Deliberately coarse: a false positive here is a clear error
/// message, and the alternative is parsing Ink's runtime container format.
fn story_mentions_literal(story_json: &str, literal: &str) -> bool {
    story_json.contains(&format!("^{literal}"))
}

/// Run-context variables the validator injects, so a story branching on
/// `mission_id` or `operator_name` behaves plausibly during a walk.
fn run_context(pack: &ContentPack, story_id: &str) -> BTreeMap<String, VarValue> {
    BTreeMap::from([
        (
            "collection".to_string(),
            VarValue::String(pack.meta.id.clone()),
        ),
        (
            "mission_id".to_string(),
            VarValue::String(story_id.to_string()),
        ),
        (
            "operator_name".to_string(),
            VarValue::String("Validator".into()),
        ),
        ("operator_level".to_string(), VarValue::Int(1)),
        ("missions_completed".to_string(), VarValue::Int(0)),
        ("mission_runs".to_string(), VarValue::Int(0)),
        (
            "contract_version".to_string(),
            VarValue::Int(crate::CONTRACT_VERSION),
        ),
    ])
}

/// Warn about variables a story declares that look like engine variables but
/// aren't in this pack's probe list — a typo'd role, or a member slot beyond
/// the contract.
///
/// Needs the story's full variable list, which bladeink can't enumerate; the
/// CLI supplies it by scanning the compiled JSON.
pub fn check_declared_names(names: &[String], role_ids: &[String]) -> Vec<Finding> {
    let known: Vec<String> = probe_list(role_ids).into_iter().map(|v| v.name).collect();
    names
        .iter()
        .filter(|n| !known.contains(n) && looks_like_engine_variable(n))
        .map(|n| {
            Finding::global(format!(
                "`{n}` looks like an engine variable but isn't one for this pack — \
                 typo'd role, or a member slot beyond the contract?"
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typo_d_role_variables_are_flagged() {
        let findings = check_declared_names(
            &[
                "count_mechanic".into(),
                "count_wizrd".into(),
                "panel_open".into(),
                "member_9_name".into(),
                // `has_*` is no longer generated at all, so any of them is
                // stale rather than merely misspelled.
                "has_mechanic".into(),
            ],
            &["mechanic".into()],
        );
        let messages: Vec<_> = findings.iter().map(|f| f.message.as_str()).collect();
        assert_eq!(findings.len(), 3, "{messages:?}");
        assert!(messages.iter().any(|m| m.contains("count_wizrd")));
        assert!(messages.iter().any(|m| m.contains("member_9_name")));
        assert!(messages.iter().any(|m| m.contains("has_mechanic")));
    }

    #[test]
    fn author_local_variables_are_not_flagged() {
        let findings = check_declared_names(
            &["panel_open".into(), "took_the_long_way".into()],
            &["mechanic".into()],
        );
        assert!(findings.is_empty());
    }

    // ── LIST declaration drift ──────────────────────────────────────────
    //
    // Ink numbers list items positionally, so these are the failures that
    // would otherwise be silent: injection would land on the wrong item.

    fn story_with_lists(defs: &str) -> String {
        format!(r#"{{"inkVersion":21,"root":[],"listDefs":{defs}}}"#)
    }

    #[test]
    fn matching_declarations_pass() {
        let json = story_with_lists(
            r#"{"Condition":{"fresh":1,"bloodied":2,"battered":3,"critical":4,"incapacitated":5},
                "Role":{"mechanic":1,"scavenger":2}}"#,
        );
        let findings = check_list_declarations(&json, &["mechanic".into(), "scavenger".into()]);
        assert!(findings.is_empty(), "{findings:#?}");
    }

    #[test]
    fn reordered_declaration_is_caught() {
        // battered/bloodied swapped — every ordinal comparison would be wrong.
        let json = story_with_lists(
            r#"{"Condition":{"fresh":1,"battered":2,"bloodied":3,"critical":4,"incapacitated":5}}"#,
        );
        let findings = check_list_declarations(&json, &[]);
        assert!(
            findings.iter().any(|f| f.message.contains("bloodied")),
            "{findings:#?}"
        );
    }

    #[test]
    fn missing_item_is_caught() {
        let json =
            story_with_lists(r#"{"Condition":{"fresh":1,"bloodied":2,"battered":3,"critical":4}}"#);
        let findings = check_list_declarations(&json, &[]);
        assert!(
            findings.iter().any(|f| f.message.contains("incapacitated")),
            "{findings:#?}"
        );
    }

    #[test]
    fn unknown_item_is_caught() {
        let json = story_with_lists(r#"{"Role":{"mechanic":1,"scavenger":2,"wizard":3}}"#);
        let findings = check_list_declarations(&json, &["mechanic".into(), "scavenger".into()]);
        assert!(
            findings.iter().any(|f| f.message.contains("wizard")),
            "{findings:#?}"
        );
    }

    #[test]
    fn a_story_declaring_no_lists_is_fine() {
        let json = r#"{"inkVersion":21,"root":[]}"#;
        assert!(check_list_declarations(json, &["mechanic".into()]).is_empty());
    }
}
