//! Ink tag vocabulary — parsing and targets.
//!
//! Tags are the only way a story tells the engine what happened. The story
//! declares (`# strain:mechanic`); the engine decides what that costs. See
//! `docs/MISSION_INK_CONTRACT.md` §4.

use serde::{Deserialize, Serialize};
use std::fmt;

/// A parsed Ink tag.
///
/// Unknown prefixes become [`Tag::Unknown`] rather than an error, so a single
/// bad tag doesn't abort a walk — the *validator* is what turns them into
/// errors (contract §1.5). That split lets `play` show a story with a typo
/// while `validate` still refuses to ship it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tag {
    // ── Presentation (§4.1) ─────────────────────────────────────────────
    /// Character id from the pack, or `member_N` for a squad member.
    Speaker(String),
    Mood(String),
    Portrait(String),

    // ── Public track (§4.2) ─────────────────────────────────────────────
    /// Nominates the mid-run line for the public deployment message.
    Public(String),

    // ── Consequences (§4.3) ─────────────────────────────────────────────
    Outcome(MissionOutcome),
    Points(i32),
    Material {
        id: String,
        qty: u32,
    },
    Strain {
        target: Target,
        steps: u8,
    },
    Restore {
        target: Target,
        steps: u8,
    },
    Trophy(String),
    History {
        target: Target,
        event: String,
    },
    /// Cooldown modifier in minutes, signed.
    Cooldown(i64),
    Redirect(String),

    /// Reserved and unused in mission stories; the validator warns.
    Action(String),

    /// Anything else. Validator error.
    Unknown(String),
}

/// Terminal outcome of a mission run.
/// Ordered best-to-worst, so reports can sort outcomes meaningfully.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissionOutcome {
    Success,
    Partial,
    Failure,
}

impl MissionOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Partial => "partial",
            Self::Failure => "failure",
        }
    }
}

impl fmt::Display for MissionOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Who a consequence applies to (§4.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Target {
    /// `member_1` … `member_4`, stored 1-based as authored.
    Member(u8),
    /// First present member holding this role, in slot order.
    Role(String),
    Random,
    Weakest,
    Strongest,
    All,
}

impl Target {
    fn parse(raw: &str) -> Self {
        match raw {
            "random" => Self::Random,
            "weakest" => Self::Weakest,
            "strongest" => Self::Strongest,
            "all" => Self::All,
            other => match other
                .strip_prefix("member_")
                .and_then(|n| n.parse::<u8>().ok())
            {
                Some(n) if (1..=crate::contract::MAX_SQUAD_SLOTS).contains(&n) => Self::Member(n),
                // `member_9` is a role named "member_9" as far as parsing is
                // concerned; the validator catches it because no such role
                // exists in the pack. Better than silently clamping.
                _ => Self::Role(other.to_string()),
            },
        }
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Member(n) => write!(f, "member_{n}"),
            Self::Role(r) => f.write_str(r),
            Self::Random => f.write_str("random"),
            Self::Weakest => f.write_str("weakest"),
            Self::Strongest => f.write_str("strongest"),
            Self::All => f.write_str("all"),
        }
    }
}

/// Why a tag couldn't be parsed into its intended variant.
///
/// Distinct from [`Tag::Unknown`]: this is "you meant `strain:` but the
/// argument is wrong", which is a more useful error than "unknown tag".
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TagParseError {
    #[error("`{tag}`: expected {expected}, got `{got}`")]
    BadArgument {
        tag: String,
        expected: &'static str,
        got: String,
    },
    #[error("`{0}`: missing value after `:`")]
    MissingValue(String),
}

impl Tag {
    /// Parse one tag as it appears in Ink (without the leading `#`).
    ///
    /// Ink hands tags back already trimmed of `#`, but whitespace around the
    /// value survives, so `# points: 10` and `#points:10` must agree.
    pub fn parse(raw: &str) -> Result<Self, TagParseError> {
        let raw = raw.trim();
        let (key, value) = match raw.split_once(':') {
            Some((k, v)) => (k.trim(), v.trim()),
            // A bare tag with no colon is never valid vocabulary.
            None => return Ok(Tag::Unknown(raw.to_string())),
        };

        if value.is_empty() && !matches!(key, "public") {
            return Err(TagParseError::MissingValue(key.to_string()));
        }

        Ok(match key {
            "speaker" => Tag::Speaker(value.to_string()),
            "mood" => Tag::Mood(value.to_string()),
            "portrait" => Tag::Portrait(value.to_string()),
            "public" => Tag::Public(value.to_string()),
            "redirect" => Tag::Redirect(value.to_string()),
            "action" => Tag::Action(value.to_string()),
            "trophy" => Tag::Trophy(value.to_string()),

            "outcome" => Tag::Outcome(match value {
                "success" => MissionOutcome::Success,
                "partial" => MissionOutcome::Partial,
                "failure" => MissionOutcome::Failure,
                other => {
                    return Err(TagParseError::BadArgument {
                        tag: "outcome".into(),
                        expected: "success | partial | failure",
                        got: other.to_string(),
                    })
                }
            }),

            "points" => {
                Tag::Points(
                    value
                        .parse::<i32>()
                        .map_err(|_| TagParseError::BadArgument {
                            tag: "points".into(),
                            expected: "an integer",
                            got: value.to_string(),
                        })?,
                )
            }

            "material" => {
                let (id, qty) = split_optional_arg(value);
                let qty = match qty {
                    None => 1,
                    Some(q) => q.parse::<u32>().map_err(|_| TagParseError::BadArgument {
                        tag: "material".into(),
                        expected: "a positive quantity",
                        got: q.to_string(),
                    })?,
                };
                Tag::Material {
                    id: id.to_string(),
                    qty,
                }
            }

            "strain" | "restore" => {
                let (target, steps) = split_optional_arg(value);
                let steps = match steps {
                    None => 1,
                    Some(s) => s.parse::<u8>().map_err(|_| TagParseError::BadArgument {
                        tag: key.to_string(),
                        expected: "a step count",
                        got: s.to_string(),
                    })?,
                };
                let target = Target::parse(target);
                if key == "strain" {
                    Tag::Strain { target, steps }
                } else {
                    Tag::Restore { target, steps }
                }
            }

            "history" => {
                let (target, event) =
                    value
                        .split_once(':')
                        .ok_or_else(|| TagParseError::BadArgument {
                            tag: "history".into(),
                            expected: "<target>:<event>",
                            got: value.to_string(),
                        })?;
                Tag::History {
                    target: Target::parse(target.trim()),
                    event: event.trim().to_string(),
                }
            }

            "cooldown" => Tag::Cooldown(parse_duration_minutes(value).ok_or_else(|| {
                TagParseError::BadArgument {
                    tag: "cooldown".into(),
                    expected: "a signed duration like +2h or -30m",
                    got: value.to_string(),
                }
            })?),

            other => Tag::Unknown(other.to_string()),
        })
    }

    /// True for tags that change game state (§4.3), as opposed to presentation.
    pub fn is_consequence(&self) -> bool {
        matches!(
            self,
            Tag::Outcome(_)
                | Tag::Points(_)
                | Tag::Material { .. }
                | Tag::Strain { .. }
                | Tag::Restore { .. }
                | Tag::Trophy(_)
                | Tag::History { .. }
                | Tag::Cooldown(_)
        )
    }
}

/// Split `"a:b"` into `("a", Some("b"))`, or `"a"` into `("a", None)`.
fn split_optional_arg(value: &str) -> (&str, Option<&str>) {
    match value.split_once(':') {
        Some((a, b)) => (a.trim(), Some(b.trim())),
        None => (value, None),
    }
}

/// Parse `+2h`, `-30m`, `90m`, `1h30m` into signed minutes.
fn parse_duration_minutes(raw: &str) -> Option<i64> {
    let (sign, rest) = match raw.strip_prefix('-') {
        Some(r) => (-1, r),
        None => (1, raw.strip_prefix('+').unwrap_or(raw)),
    };
    if rest.is_empty() {
        return None;
    }

    let mut total = 0i64;
    let mut digits = String::new();
    let mut saw_unit = false;

    for ch in rest.chars() {
        match ch {
            '0'..='9' => digits.push(ch),
            'h' | 'm' => {
                if digits.is_empty() {
                    return None;
                }
                let n: i64 = digits.parse().ok()?;
                total += if ch == 'h' { n * 60 } else { n };
                digits.clear();
                saw_unit = true;
            }
            _ => return None,
        }
    }

    // Trailing digits with no unit (`+90`) are ambiguous — reject rather than
    // guess minutes.
    if !digits.is_empty() || !saw_unit {
        return None;
    }
    Some(sign * total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presentation_tags_round_trip() {
        assert_eq!(
            Tag::parse("speaker:member_2").unwrap(),
            Tag::Speaker("member_2".into())
        );
        assert_eq!(Tag::parse("mood:wary").unwrap(), Tag::Mood("wary".into()));
        assert_eq!(
            Tag::parse("public:reached the reactor").unwrap(),
            Tag::Public("reached the reactor".into())
        );
    }

    #[test]
    fn whitespace_is_tolerated() {
        // `# points: 10` and `#points:10` must agree — authors write both.
        assert_eq!(Tag::parse("  points: 10 ").unwrap(), Tag::Points(10));
        assert_eq!(Tag::parse("points:10").unwrap(), Tag::Points(10));
    }

    #[test]
    fn material_defaults_to_one() {
        assert_eq!(
            Tag::parse("material:scrap").unwrap(),
            Tag::Material {
                id: "scrap".into(),
                qty: 1
            }
        );
        assert_eq!(
            Tag::parse("material:coolant_cell:2").unwrap(),
            Tag::Material {
                id: "coolant_cell".into(),
                qty: 2
            }
        );
    }

    #[test]
    fn strain_defaults_to_one_step_and_parses_targets() {
        assert_eq!(
            Tag::parse("strain:strongest").unwrap(),
            Tag::Strain {
                target: Target::Strongest,
                steps: 1
            }
        );
        assert_eq!(
            Tag::parse("strain:member_2:3").unwrap(),
            Tag::Strain {
                target: Target::Member(2),
                steps: 3
            }
        );
        assert_eq!(
            Tag::parse("restore:mechanic").unwrap(),
            Tag::Restore {
                target: Target::Role("mechanic".into()),
                steps: 1
            }
        );
    }

    #[test]
    fn member_slot_out_of_range_is_a_role_not_a_clamped_slot() {
        // Silently clamping member_9 to member_4 would apply a consequence to
        // the wrong asset. Treating it as a role means the validator rejects it.
        assert_eq!(
            Tag::parse("strain:member_9").unwrap(),
            Tag::Strain {
                target: Target::Role("member_9".into()),
                steps: 1
            }
        );
    }

    #[test]
    fn history_requires_target_and_event() {
        assert_eq!(
            Tag::parse("history:member_1:read_the_reactor_log").unwrap(),
            Tag::History {
                target: Target::Member(1),
                event: "read_the_reactor_log".into()
            }
        );
        assert!(matches!(
            Tag::parse("history:member_1"),
            Err(TagParseError::BadArgument { .. })
        ));
    }

    #[test]
    fn cooldown_parses_signed_durations() {
        assert_eq!(Tag::parse("cooldown:+2h").unwrap(), Tag::Cooldown(120));
        assert_eq!(Tag::parse("cooldown:-30m").unwrap(), Tag::Cooldown(-30));
        assert_eq!(Tag::parse("cooldown:1h30m").unwrap(), Tag::Cooldown(90));
        // Unitless is ambiguous.
        assert!(Tag::parse("cooldown:+90").is_err());
    }

    #[test]
    fn bad_outcome_is_an_error_not_unknown() {
        assert!(matches!(
            Tag::parse("outcome:triumph"),
            Err(TagParseError::BadArgument { .. })
        ));
    }

    #[test]
    fn unrecognised_prefix_becomes_unknown() {
        assert_eq!(
            Tag::parse("wound:member_1").unwrap(),
            Tag::Unknown("wound".into())
        );
        assert_eq!(
            Tag::parse("bare_tag").unwrap(),
            Tag::Unknown("bare_tag".into())
        );
    }

    #[test]
    fn consequence_classification() {
        assert!(Tag::parse("points:5").unwrap().is_consequence());
        assert!(Tag::parse("outcome:success").unwrap().is_consequence());
        assert!(!Tag::parse("speaker:member_1").unwrap().is_consequence());
        assert!(!Tag::parse("public:x").unwrap().is_consequence());
    }
}
