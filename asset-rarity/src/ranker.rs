use crate::RankedToken;

/// Rank scored tokens with tie handling.
///
/// Ties share the same rank, and the next rank skips accordingly:
/// e.g. scores `[0.1, 0.2, 0.2, 0.5]` with `lower_is_rarer=true`
/// produce ranks `[1, 2, 2, 4]`.
#[cfg(test)]
pub fn rank(scores: Vec<(String, f64)>, lower_is_rarer: bool) -> Vec<RankedToken> {
    rank_in_tiers(
        scores.into_iter().map(|(id, s)| (id, s, 0)).collect(),
        lower_is_rarer,
    )
}

/// Rank scored tokens tier by tier: every token in tier 0 ranks above every
/// token in tier 1, and so on; within a tier, by score. Ties share a rank as
/// in [`rank`], and never span two tiers.
pub fn rank_in_tiers(scores: Vec<(String, f64, u8)>, lower_is_rarer: bool) -> Vec<RankedToken> {
    if scores.is_empty() {
        return Vec::new();
    }

    // Sort by tier, then score (rarest first)
    let mut indexed = scores;
    indexed.sort_by(|a, b| {
        let by_score = match lower_is_rarer {
            true => a.1.partial_cmp(&b.1),
            false => b.1.partial_cmp(&a.1),
        };
        a.2.cmp(&b.2)
            .then(by_score.unwrap_or(std::cmp::Ordering::Equal))
    });

    let mut result = Vec::with_capacity(indexed.len());
    let mut current_rank = 1usize;

    for (i, (id, score, tier)) in indexed.iter().enumerate() {
        if i > 0 {
            let (_, prev_score, prev_tier) = &indexed[i - 1];
            // Exact comparison — tokens with identical trait combinations produce
            // identical f64 scores (same multiplication sequence). No tolerance
            // needed; approximate ties would incorrectly collapse distinct scores.
            if score != prev_score || tier != prev_tier {
                current_rank = i + 1;
            }
        }

        result.push(RankedToken {
            id: id.clone(),
            score: *score,
            rank: current_rank,
        });
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rank_no_ties() {
        let scores = vec![("a".into(), 0.5), ("b".into(), 0.1), ("c".into(), 0.3)];
        let ranked = rank(scores, true);
        assert_eq!(ranked[0].id, "b");
        assert_eq!(ranked[0].rank, 1);
        assert_eq!(ranked[1].id, "c");
        assert_eq!(ranked[1].rank, 2);
        assert_eq!(ranked[2].id, "a");
        assert_eq!(ranked[2].rank, 3);
    }

    #[test]
    fn test_rank_with_ties_skip() {
        // Tied scores should share rank, next rank skips
        let scores = vec![
            ("a".into(), 0.2),
            ("b".into(), 0.2),
            ("c".into(), 0.1),
            ("d".into(), 0.5),
        ];
        let ranked = rank(scores, true);
        assert_eq!(ranked[0].id, "c");
        assert_eq!(ranked[0].rank, 1);
        // a and b tied at 0.2
        assert_eq!(ranked[1].rank, 2);
        assert_eq!(ranked[2].rank, 2);
        // d at 0.5 — rank 4 (not 3)
        assert_eq!(ranked[3].id, "d");
        assert_eq!(ranked[3].rank, 4);
    }

    #[test]
    fn test_rank_higher_is_rarer() {
        let scores = vec![("a".into(), 1.5), ("b".into(), 3.0), ("c".into(), 2.0)];
        let ranked = rank(scores, false); // higher = rarer
        assert_eq!(ranked[0].id, "b");
        assert_eq!(ranked[0].rank, 1);
        assert_eq!(ranked[1].id, "c");
        assert_eq!(ranked[1].rank, 2);
        assert_eq!(ranked[2].id, "a");
        assert_eq!(ranked[2].rank, 3);
    }

    #[test]
    fn a_lower_tier_outranks_any_score_and_ties_stay_in_their_tier() {
        let scores = vec![
            ("common-but-tier-0".into(), 0.9, 0),
            ("rarest-score".into(), 0.01, 1),
            ("also-0.9".into(), 0.9, 1),
        ];
        let ranked = rank_in_tiers(scores, true);
        assert_eq!(ranked[0].id, "common-but-tier-0");
        assert_eq!(ranked[0].rank, 1);
        assert_eq!(ranked[1].id, "rarest-score");
        assert_eq!(ranked[1].rank, 2);
        // Same score as the tier-0 token, but not tied with it.
        assert_eq!(ranked[2].rank, 3);
    }

    #[test]
    fn test_rank_empty() {
        let ranked = rank(Vec::new(), true);
        assert!(ranked.is_empty());
    }

    #[test]
    fn test_rank_single() {
        let ranked = rank(vec![("only".into(), 0.5)], true);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].rank, 1);
    }
}
