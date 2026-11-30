//! Exhaustive story walking.
//!
//! Drives a compiled story down every choice path, for each fixture and seed,
//! collecting the tags each path produces. This is what turns "the story
//! compiles" into "every path resolves, no path over-strains the squad, and
//! these are the materials it can actually drop".
//!
//! Used by [`crate::validate`] at authoring time, and available to a tuning
//! sim later.
//!
//! # Why state snapshots rather than replay
//!
//! Each branch point saves story state and restores it for the next sibling,
//! rather than re-running from the top. Replay would re-apply `~` side effects
//! and re-roll seeded randomness in a different order, so two walks of the
//! same story could disagree. Snapshotting keeps siblings genuinely
//! independent.

use std::collections::{BTreeMap, BTreeSet};

use bladeink::{story::Story, value_type::ValueType};

use crate::contract::{
    BeatConsequences, MissionOutcome, ResolutionRecord, RunRng, Squad, Tag, VarValue,
};
use crate::pack::{ContentPack, Ladder};

/// One complete path through a story.
#[derive(Debug, Clone)]
pub struct WalkPath {
    /// Choice indices taken, in order.
    pub choices: Vec<usize>,
    /// Choice labels taken, for reporting.
    pub labels: Vec<String>,
    /// Beats rendered along the way.
    pub beats: Vec<BeatConsequences>,
    /// Number of choice points passed.
    pub depth: usize,
    /// Terminal outcome, if the path declared one.
    pub outcome: Option<MissionOutcome>,
    /// True if the path stopped because it hit `max_beats`.
    pub truncated: bool,
    /// Every outcome tag seen — more than one is a contract violation.
    pub outcome_count: usize,
    /// Text rendered, for length checks.
    pub beat_texts: Vec<String>,
}

impl WalkPath {
    /// Resolution this path produces for a given squad.
    pub fn resolve(&self, squad: &Squad, seed: i32) -> ResolutionRecord {
        let mut rng = RunRng::new(seed);
        ResolutionRecord::from_beats(&self.beats, squad, |n| rng.pick(n))
    }
}

/// Result of walking one story with one fixture.
#[derive(Debug, Clone)]
pub struct WalkResult {
    pub fixture_id: String,
    pub seed: i32,
    pub paths: Vec<WalkPath>,
    /// Paths abandoned because the walk hit its path budget.
    pub incomplete: bool,
}

impl WalkResult {
    /// Distinct outcomes reachable with this fixture.
    pub fn reachable_outcomes(&self) -> BTreeSet<MissionOutcome> {
        self.paths.iter().filter_map(|p| p.outcome).collect()
    }

    /// Every material this story can drop, across all paths.
    pub fn materials(&self) -> BTreeMap<String, u32> {
        let mut best = BTreeMap::new();
        for path in &self.paths {
            let mut per_path: BTreeMap<&str, u32> = BTreeMap::new();
            for beat in &path.beats {
                for tag in &beat.tags {
                    if let Tag::Material { id, qty } = tag {
                        *per_path.entry(id.as_str()).or_insert(0) += qty;
                    }
                }
            }
            // Report the best case per material — "this mission can yield up
            // to 2 coolant cells" is the useful board figure.
            for (id, qty) in per_path {
                let entry = best.entry(id.to_string()).or_insert(0);
                *entry = (*entry).max(qty);
            }
        }
        best
    }

    /// Strain steps per outcome, for the authoring budget
    /// (`docs/MISSION_ATTRITION_ECONOMY.md` §2.3).
    pub fn strain_by_outcome(&self, squad: &Squad) -> BTreeMap<String, (i16, i16)> {
        let mut by: BTreeMap<String, (i16, i16)> = BTreeMap::new();
        for path in &self.paths {
            let label = path
                .outcome
                .map(|o| o.to_string())
                .unwrap_or_else(|| "unresolved".to_string());
            let steps = path.resolve(squad, self.seed).total_strain_steps();
            let entry = by.entry(label).or_insert((i16::MAX, i16::MIN));
            entry.0 = entry.0.min(steps);
            entry.1 = entry.1.max(steps);
        }
        by
    }

    pub fn max_depth(&self) -> usize {
        self.paths.iter().map(|p| p.depth).max().unwrap_or(0)
    }

    pub fn any_public_tag(&self) -> bool {
        self.paths.iter().any(|p| {
            p.beats
                .iter()
                .any(|b| b.tags.iter().any(|t| matches!(t, Tag::Public(_))))
        })
    }
}

/// Safety valve: a story with many branch points can explode combinatorially.
/// Hitting this is reported (`incomplete`) rather than silently truncating —
/// a bounded walk that claims full coverage is worse than an honest partial.
const MAX_PATHS: usize = 4096;

#[derive(Debug, thiserror::Error)]
pub enum WalkError {
    #[error("failed to load story: {0}")]
    Load(String),
    #[error("story error while walking: {0}")]
    Story(String),
}

/// Walk every path of a story for one squad.
pub fn walk_story(
    story_json: &str,
    pack: &ContentPack,
    squad: &Squad,
    fixture_id: &str,
    seed: i32,
    run_vars: &BTreeMap<String, VarValue>,
) -> Result<WalkResult, WalkError> {
    let role_ids = pack.role_ids();
    let mut vars = squad.to_variables(&role_ids);
    vars.extend(run_vars.clone());
    vars.insert("run_seed".into(), VarValue::Int(seed));

    let mut paths = Vec::new();
    let mut incomplete = false;

    // Explicit stack of choice prefixes to explore, so recursion depth can't
    // blow up on a deeply branching story.
    let mut frontier: Vec<Vec<usize>> = vec![Vec::new()];

    while let Some(prefix) = frontier.pop() {
        if paths.len() >= MAX_PATHS {
            incomplete = true;
            break;
        }

        let mut story = Story::new(story_json).map_err(|e| WalkError::Load(e.to_string()))?;
        inject(&mut story, &vars);

        let mut path = WalkPath {
            choices: Vec::new(),
            labels: Vec::new(),
            beats: Vec::new(),
            depth: 0,
            outcome: None,
            truncated: false,
            outcome_count: 0,
            beat_texts: Vec::new(),
        };

        let mut next_choice = prefix.iter().copied();
        let mut beat_index = 0usize;

        loop {
            // Render everything up to the next choice point or the end.
            let (text, tags) = advance(&mut story)?;
            if !text.trim().is_empty() || !tags.is_empty() {
                let parsed: Vec<Tag> = tags
                    .iter()
                    .map(|t| Tag::parse(t).unwrap_or_else(|_| Tag::Unknown(t.clone())))
                    .collect();

                path.outcome_count += parsed
                    .iter()
                    .filter(|t| matches!(t, Tag::Outcome(_)))
                    .count();
                if path.outcome.is_none() {
                    path.outcome = parsed.iter().find_map(|t| match t {
                        Tag::Outcome(o) => Some(*o),
                        _ => None,
                    });
                }

                path.beats.push(BeatConsequences::new(beat_index, parsed));
                path.beat_texts.push(text);
                beat_index += 1;
            }

            let choices = story.get_current_choices();
            if choices.is_empty() {
                break; // story ended
            }

            if path.depth >= pack.meta.max_beats {
                path.truncated = true;
                break;
            }

            match next_choice.next() {
                // Replaying the prefix.
                Some(idx) => {
                    let label = choices.get(idx).map(|c| c.text.clone()).unwrap_or_default();
                    story
                        .choose_choice_index(idx)
                        .map_err(|e| WalkError::Story(e.to_string()))?;
                    path.choices.push(idx);
                    path.labels.push(label);
                    path.depth += 1;
                }
                // Fresh branch point: take choice 0 here, queue the siblings.
                None => {
                    for idx in 1..choices.len() {
                        let mut sibling = path.choices.clone();
                        sibling.push(idx);
                        frontier.push(sibling);
                    }
                    let label = choices[0].text.clone();
                    story
                        .choose_choice_index(0)
                        .map_err(|e| WalkError::Story(e.to_string()))?;
                    path.choices.push(0);
                    path.labels.push(label);
                    path.depth += 1;
                }
            }
        }

        paths.push(path);
    }

    Ok(WalkResult {
        fixture_id: fixture_id.to_string(),
        seed,
        paths,
        incomplete,
    })
}

/// Continue the story to the next choice point, collecting text and tags.
///
/// Continues from the **top** — never `choose_path_string` — so the story's
/// preamble (including `SEED_RANDOM(run_seed)`) executes with injected values,
/// per `docs/MISSION_INK_CONTRACT.md` §9.
fn advance(story: &mut Story) -> Result<(String, Vec<String>), WalkError> {
    let mut text = String::new();
    let mut tags = Vec::new();

    while story.can_continue() {
        let line = story.cont().map_err(|e| WalkError::Story(e.to_string()))?;
        text.push_str(&line);
        if let Ok(current) = story.get_current_tags() {
            tags.extend(current);
        }
    }

    Ok((text, tags))
}

/// Inject values for variables the story declares. Anything it doesn't declare
/// is skipped, and author-local scratch is left untouched.
fn inject(story: &mut Story, vars: &BTreeMap<String, VarValue>) {
    for (name, value) in vars {
        if story.get_variable(name).is_none() {
            continue;
        }
        // One conversion, shared with the worker — see VarValue::to_ink_value.
        let _ = story.set_variable(name, &value.to_ink_value());
    }
}

/// Variables a story declares, for validation.
pub fn declared_variables(
    story_json: &str,
    all_names: &[String],
) -> Result<Vec<String>, WalkError> {
    let story = Story::new(story_json).map_err(|e| WalkError::Load(e.to_string()))?;
    Ok(all_names
        .iter()
        .filter(|n| story.get_variable(n).is_some())
        .cloned()
        .collect())
}

/// Read an int variable's value from a fresh story — used to check
/// `contract_version`.
pub fn int_variable(story_json: &str, name: &str) -> Result<Option<i32>, WalkError> {
    let story = Story::new(story_json).map_err(|e| WalkError::Load(e.to_string()))?;
    Ok(match story.get_variable(name) {
        Some(ValueType::Int(i)) => Some(i),
        _ => None,
    })
}

/// Convenience: the ladder a pack uses, for reporting.
pub fn ladder_of(pack: &ContentPack) -> &Ladder {
    &pack.attrition.ladder
}
