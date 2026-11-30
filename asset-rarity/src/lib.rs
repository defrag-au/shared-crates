//! Pluggable NFT rarity scoring.
//!
//! Provides a common [`Scorer`] trait with implementations for:
//! - [`MagicEdenScorer`] — statistical rarity (product of trait probabilities)
//! - [`ICScorer`] — OpenRarity information content (entropy-normalized IC)
//!
//! # Usage
//! ```
//! use asset_rarity::{Token, Attribute, score_and_rank, MagicEdenScorer};
//!
//! let tokens = vec![
//!     Token::new("1", vec![Attribute::new("hat", "red"), Attribute::new("body", "blue")]),
//!     Token::new("2", vec![Attribute::new("hat", "red"), Attribute::new("body", "green")]),
//!     Token::new("3", vec![Attribute::new("hat", "gold"), Attribute::new("body", "blue")]),
//! ];
//!
//! let ranked = score_and_rank(&MagicEdenScorer, &tokens);
//! assert_eq!(ranked[0].rank, 1); // rarest token
//! ```

mod collection;
mod information_content;
mod magic_eden;
mod ranker;

pub use collection::{Collection, build_collection};
pub use information_content::ICScorer;
pub use magic_eden::MagicEdenScorer;

/// A single trait_type/value attribute (Solana Metaplex format).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribute {
    pub trait_type: String,
    pub value: String,
}

impl Attribute {
    pub fn new(trait_type: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            trait_type: trait_type.into(),
            value: value.into(),
        }
    }
}

/// A token with its id and flat attribute list.
#[derive(Debug, Clone)]
pub struct Token {
    pub id: String,
    pub attributes: Vec<Attribute>,
}

impl Token {
    pub fn new(id: impl Into<String>, attributes: Vec<Attribute>) -> Self {
        Self {
            id: id.into(),
            attributes,
        }
    }

    /// Count of non-null attributes on this token.
    pub fn trait_count(&self) -> usize {
        self.attributes.len()
    }
}

/// A scored and ranked token.
#[derive(Debug, Clone)]
pub struct RankedToken {
    pub id: String,
    pub score: f64,
    pub rank: usize,
}

/// Pluggable scoring algorithm.
pub trait Scorer {
    /// Score all tokens against collection statistics.
    /// Returns `(token_id, score)` pairs.
    fn score(&self, collection: &Collection, tokens: &[Token]) -> Vec<(String, f64)>;

    /// Whether lower scores indicate rarer tokens.
    /// - `true` for Magic Eden (product of probabilities)
    /// - `false` for IC (higher information = rarer)
    fn lower_is_rarer(&self) -> bool;

    /// Human-readable name for this algorithm.
    fn name(&self) -> &str;
}

/// How scored tokens are put in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RankRule {
    /// By score alone.
    #[default]
    ScoreOnly,
    /// OpenRarity's rule: a token holding a unique trait value (one no other
    /// token has) ranks above every token that holds none, then by score
    /// within each group.
    ///
    /// Without it, a collection's one-of-one characters — a "Leader" whose
    /// every other category is empty — lose to ordinary tokens that stack a
    /// dozen merely-rare traits, since a score adds up across categories and
    /// a one-of-one is worth only one category's share of it.
    UniqueTraitsFirst,
}

/// Build collection stats and score+rank all tokens with the given algorithm.
pub fn score_and_rank(scorer: &dyn Scorer, tokens: &[Token]) -> Vec<RankedToken> {
    score_and_rank_by(scorer, tokens, RankRule::ScoreOnly)
}

/// [`score_and_rank`], putting the tokens in order by `rule`.
pub fn score_and_rank_by(
    scorer: &dyn Scorer,
    tokens: &[Token],
    rule: RankRule,
) -> Vec<RankedToken> {
    score_and_rank_in_tiers(scorer, tokens, |collection, token| match rule {
        RankRule::ScoreOnly => 0,
        RankRule::UniqueTraitsFirst => match holds_unique(collection, token) {
            true => 0,
            false => 1,
        },
    })
}

/// [`score_and_rank`] in tiers that `tier` assigns: every token in tier 0
/// ranks above every token in tier 1, and so on; within a tier, by score.
/// For an order the statistics cannot know, such as a curator's (a
/// collection's leaders above its other one-of-ones).
pub fn score_and_rank_in_tiers(
    scorer: &dyn Scorer,
    tokens: &[Token],
    tier: impl Fn(&Collection, &Token) -> u8,
) -> Vec<RankedToken> {
    let collection = build_collection(tokens);
    let scores = scorer.score(&collection, tokens);
    let tiered = scores
        .into_iter()
        .zip(tokens)
        .map(|((id, score), token)| (id, score, tier(&collection, token)))
        .collect();
    ranker::rank_in_tiers(tiered, scorer.lower_is_rarer())
}

/// Whether `token` holds a value no other token in `collection` has. A
/// missing slot (a null marker) never counts: lacking a trait is not a trait.
pub fn holds_unique(collection: &Collection, token: &Token) -> bool {
    collection::normalize_token_attributes(token, &collection.shape)
        .iter()
        .any(|(trait_type, slot, value)| {
            !value.starts_with("__null_")
                && collection.count_for_value(trait_type, *slot, value) == 1
        })
}

#[cfg(test)]
mod rule_tests {
    use super::*;

    /// A hundred ordinary tokens, each value in each of sixteen categories
    /// shared by two of them; and a "leader" with a one-of-one value, wearing
    /// values the ordinary tokens already have. Its one rare trait is worth
    /// less than sixteen merely-rare ones.
    fn collection() -> Vec<Token> {
        let value = |i: usize, c: usize| format!("v{}", (i * 3 + c * 7) % 50);
        let mut tokens: Vec<Token> = (0..100)
            .map(|i| {
                let attrs = (0..16)
                    .map(|c| Attribute::new(format!("cat{c}"), value(i, c)))
                    .collect();
                Token::new(format!("t{i}"), attrs)
            })
            .collect();
        let mut leader: Vec<Attribute> = (0..16)
            .map(|c| Attribute::new(format!("cat{c}"), value(0, c)))
            .collect();
        leader.push(Attribute::new("Leader", "The Only One"));
        tokens.push(Token::new("leader", leader));
        tokens
    }

    #[test]
    fn a_one_of_one_leads_under_the_unique_rule_and_not_by_score_alone() {
        let tokens = collection();
        let by_score = score_and_rank(&ICScorer, &tokens);
        let leader = by_score.iter().find(|r| r.id == "leader").unwrap();
        assert!(leader.rank > 1, "by score it loses: rank {}", leader.rank);

        let unique = score_and_rank_by(&ICScorer, &tokens, RankRule::UniqueTraitsFirst);
        assert_eq!(unique[0].id, "leader");
        assert_eq!(unique[0].rank, 1);
    }

    #[test]
    fn lacking_a_trait_is_not_a_unique_trait() {
        // One token is the only one without a "hat": that absence must not
        // lift it, though it is the only token with that null marker.
        let mut tokens: Vec<Token> = (0..10)
            .map(|i| {
                Token::new(
                    format!("t{i}"),
                    vec![
                        Attribute::new("hat", "cap"),
                        Attribute::new("body", format!("b{}", i % 2)),
                    ],
                )
            })
            .collect();
        tokens.push(Token::new("bare", vec![Attribute::new("body", "b0")]));
        let collection = build_collection(&tokens);
        assert!(!holds_unique(&collection, tokens.last().unwrap()));
    }
}
