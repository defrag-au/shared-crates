//! `fair-draw/v1`: a random draw anyone can check.
//!
//! Given a public 32-byte seed (a future block's hash, mixed with whatever the
//! draw commits to), this crate turns it into numbers and orderings that no
//! one could have chosen, and that anyone can recompute. It needs only
//! SHA-256, so the algorithm below can be re-implemented in any language from
//! this page alone.
//!
//! # The algorithm
//!
//! **Draws.** The k-th draw (k = 0, 1, 2, …) is the first 8 bytes, read
//! big-endian, of
//!
//! ```text
//! sha256(seed ‖ k as an 8-byte big-endian integer)
//! ```
//!
//! **Uniform in `0..n`.** Take draws until one, `x`, is below
//! `limit = 2^64 − (2^64 mod n)`, then return `x mod n`. `limit` is the
//! largest multiple of `n` that fits, so every remainder has exactly
//! `limit / n` draws that produce it: no value is favoured. At least half of
//! all draws are accepted for any `n`, so the loop ends quickly.
//!
//! **Shuffle.** Fisher–Yates from the back, sharing one draw counter:
//!
//! ```text
//! for i from len − 1 down to 1:
//!     j = uniform(i + 1)
//!     swap items[i], items[j]
//! ```
//!
//! With uniform `j`, every one of the `len!` orderings is equally likely.
//!
//! **Permutation.** `permutation(seed, n)` shuffles `[1, 2, …, n]`.
//!
//! # Who uses it
//!
//! `reveal/v1` (the `reveal-core` crate) shuffles an NFT collection's sources
//! with [`permutation`], seeded from its commit line and a target block hash.
//!
//! # Versioning
//!
//! Every detail above is part of `fair-draw/v1`, the byte order and the
//! counter included. Any change to what a seed produces is `fair-draw/v2`, and
//! must never replace v1 in place: past draws have to keep verifying.

use sha2::{Digest, Sha256};

/// The algorithm this crate implements.
pub const ALGORITHM: &str = "fair-draw/v1";

/// The stream of draws from one seed.
#[derive(Debug, Clone)]
pub struct Draws {
    seed: [u8; 32],
    k: u64,
}

impl Draws {
    pub fn new(seed: [u8; 32]) -> Self {
        Self { seed, k: 0 }
    }

    /// How many draws have been taken.
    pub fn taken(&self) -> u64 {
        self.k
    }

    /// The next draw: the first 8 bytes of `sha256(seed ‖ k)`, big-endian.
    pub fn next_u64(&mut self) -> u64 {
        let mut bytes = [0u8; 40];
        bytes[..32].copy_from_slice(&self.seed);
        bytes[32..].copy_from_slice(&self.k.to_be_bytes());
        self.k += 1;
        let digest = Sha256::digest(bytes);
        u64::from_be_bytes(digest[..8].try_into().expect("a digest has 32 bytes"))
    }

    /// Uniform in `0..n`, by rejection sampling.
    ///
    /// # Panics
    ///
    /// If `n` is 0: there is nothing to choose from.
    pub fn uniform(&mut self, n: u64) -> u64 {
        assert!(n > 0, "uniform(0): an empty range has no values");
        loop {
            if let Some(value) = accept(self.next_u64(), n, 64) {
                return value;
            }
        }
    }
}

/// The rejection rule, for a draw `x` of `bits` bits: `Some(x mod n)` when
/// `x` is below the largest multiple of `n` that fits in `2^bits`, else
/// `None`. The real draw uses 64 bits; the tests run the same rule at 8 and
/// 16 bits, where every draw can be enumerated.
pub fn accept(x: u64, n: u64, bits: u32) -> Option<u64> {
    debug_assert!((1..=64).contains(&bits) && n > 0);
    let span = 1u128 << bits;
    let limit = span - span % u128::from(n);
    (u128::from(x) < limit).then(|| x % n)
}

/// Shuffles `items` in place with Fisher–Yates, drawing from `draws`.
pub fn shuffle_with<T>(draws: &mut Draws, items: &mut [T]) {
    fisher_yates(items, |n| draws.uniform(n));
}

/// Fisher–Yates with the choices supplied: `pick(n)` must return a value in
/// `0..n`. Split from the draw so the Kani proofs can range over every
/// possible sequence of choices.
fn fisher_yates<T>(items: &mut [T], mut pick: impl FnMut(u64) -> u64) {
    for i in (1..items.len()).rev() {
        let j = pick(i as u64 + 1) as usize;
        items.swap(i, j);
    }
}

/// Shuffles `items` in place, seeded by `seed`.
pub fn shuffle<T>(seed: &[u8; 32], items: &mut [T]) {
    shuffle_with(&mut Draws::new(*seed), items);
}

/// `[1, 2, …, n]` shuffled by `seed`.
pub fn permutation(seed: &[u8; 32], n: u32) -> Vec<u32> {
    let mut perm: Vec<u32> = (1..=n).collect();
    shuffle(seed, &mut perm);
    perm
}

/// Proofs for Kani (`cargo kani -p fair-draw`), which checks them over every
/// input within their bounds, not a sample. NOT YET RUN (2026-12-14): Kani's
/// setup needs rustup, which these machines do not carry beside the Nix
/// toolchain; the likely home is CI (`model-checking/kani-github-action`).
/// Until a run passes, nothing may claim the draw is formally verified.
/// Together they would give uniformity:
///
/// 1. `accept` is exact: every accepted draw maps to its remainder, the
///    accepted range is a whole multiple of `n`, so each value in `0..n` has
///    the same number of draws behind it.
/// 2. Fisher–Yates maps choice sequences to orderings one-to-one. There are
///    `1 × 2 × … × len = len!` choice sequences and `len!` orderings, so
///    one-to-one means every ordering comes from exactly one sequence: with
///    uniform choices, every ordering is equally likely.
#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    fn accept_is_exact() {
        let x: u64 = kani::any();
        let n: u64 = kani::any();
        kani::assume(n > 0);
        let span = 1u128 << 64;
        let limit = span - span % u128::from(n);
        assert!(
            limit % u128::from(n) == 0,
            "the accepted range is whole multiples of n"
        );
        assert!(limit > span / 2, "over half of all draws are accepted");
        match accept(x, n, 64) {
            Some(v) => assert!(v < n && v == x % n && u128::from(x) < limit),
            None => assert!(u128::from(x) >= limit),
        }
    }

    /// A choice sequence for a shuffle of `L` items: `picks[i]` is the choice
    /// made when `pick(i + 1)` is asked, so it lies in `0..=i`.
    fn choices<const L: usize>() -> [u64; L] {
        let picks: [u64; L] = kani::any();
        for (i, &p) in picks.iter().enumerate() {
            kani::assume(p <= i as u64);
        }
        picks
    }

    fn run<const L: usize>(picks: &[u64; L]) -> [u8; L] {
        let mut items: [u8; L] = std::array::from_fn(|i| i as u8);
        fisher_yates(&mut items, |n| {
            assert!(
                n >= 1 && n as usize <= L,
                "asked for a range it has items for"
            );
            picks[(n - 1) as usize]
        });
        items
    }

    fn is_ordering<const L: usize>(items: &[u8; L]) -> bool {
        (0..L as u8).all(|v| items.contains(&v))
    }

    macro_rules! orderings {
        ($($name:ident: $len:literal),*) => {$(
            #[kani::proof]
            #[kani::unwind(8)]
            fn $name() {
                let a = choices::<$len>();
                let b = choices::<$len>();
                let (ra, rb) = (run(&a), run(&b));
                assert!(is_ordering(&ra), "every result is an ordering of the items");
                // picks[0] is never asked for (no choice for the last item),
                // so sequences are compared from index 1.
                if a[1..] != b[1..] {
                    assert!(ra != rb, "different choices give different orderings");
                }
            }
        )*};
    }

    orderings!(one_to_one_2: 2, one_to_one_3: 3, one_to_one_4: 4, one_to_one_5: 5, one_to_one_6: 6);
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::HashMap;

    fn seed_of(bytes: &[u8]) -> [u8; 32] {
        Sha256::digest(bytes).into()
    }

    fn hex(text: &str) -> [u8; 32] {
        let bytes: Vec<u8> = (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect();
        bytes.try_into().unwrap()
    }

    /// The published test vector. The expected values were computed by a
    /// separate implementation of the text above — bash with `sha256sum`,
    /// `xxd` and `bc` (2026-12-14) — not by this crate.
    #[test]
    fn the_test_vector_matches_an_independent_implementation() {
        let seed = hex("ad646c7e4cafd45df68e56dd9af9abe059c2d8693b8bdf8671414b2f43645666");
        let mut draws = Draws::new(seed);
        let mut perm: Vec<u32> = (1..=10).collect();
        shuffle_with(&mut draws, &mut perm);
        assert_eq!(perm, [9, 5, 4, 10, 1, 7, 8, 3, 2, 6]);
        assert_eq!(draws.taken(), 9, "no draw was rejected for n ≤ 10");
    }

    /// Every remainder has exactly the same number of accepted draws, checked
    /// over every possible 8-bit and 16-bit draw, through the same rule the
    /// 64-bit draw uses.
    #[test]
    fn rejection_leaves_every_value_equally_likely() {
        for bits in [8u32, 16] {
            let span = 1u64 << bits;
            for n in 1..=span.min(300) {
                let mut counts = vec![0u64; n as usize];
                let mut rejected = 0;
                for x in 0..span {
                    match accept(x, n, bits) {
                        Some(v) => counts[v as usize] += 1,
                        None => rejected += 1,
                    }
                }
                assert!(counts.iter().all(|&c| c == counts[0]), "bits {bits} n {n}");
                assert_eq!(rejected, span % n, "only the remainder is thrown away");
                assert!(rejected * 2 < span, "under half rejected");
            }
        }
    }

    #[test]
    fn rejection_at_64_bits_throws_away_only_the_top_remainder() {
        for n in [1u64, 2, 3, 6000, 1 << 32, u64::MAX] {
            let limit = (1u128 << 64) - (1u128 << 64) % u128::from(n);
            assert_eq!(limit % u128::from(n), 0);
            assert!(limit > 1u128 << 63);
            assert_eq!(
                accept((limit - 1) as u64, n, 64),
                Some(((limit - 1) as u64) % n)
            );
            if limit < 1u128 << 64 {
                assert_eq!(accept(limit as u64, n, 64), None);
            }
        }
    }

    /// The 6 orderings of 3 items from 60,000 fixed seeds: a chi-square test
    /// against uniform (5 degrees of freedom; 20.52 is the p = 0.001 cut).
    /// The seeds are fixed, so this never flakes; it guards against a
    /// systematic bias, such as an off-by-one in `uniform(i + 1)`.
    #[test]
    fn small_shuffles_are_uniform() {
        let runs = 60_000u32;
        let mut counts: HashMap<Vec<u32>, u32> = HashMap::new();
        for i in 0..runs {
            *counts
                .entry(permutation(&seed_of(&i.to_be_bytes()), 3))
                .or_default() += 1;
        }
        assert_eq!(counts.len(), 6);
        let expected = f64::from(runs) / 6.0;
        let chi2: f64 = counts
            .values()
            .map(|&c| (f64::from(c) - expected).powi(2) / expected)
            .sum();
        assert!(chi2 < 20.52, "chi-square {chi2} over {counts:?}");
    }

    /// Each of 10 sources lands in each of 10 positions about equally often
    /// (81 degrees of freedom; 126.5 is the p = 0.001 cut).
    #[test]
    fn every_source_reaches_every_position() {
        let runs = 20_000u32;
        let mut grid = [[0u32; 10]; 10];
        for i in 0..runs {
            for (pos, &source) in permutation(&seed_of(&i.to_le_bytes()), 10)
                .iter()
                .enumerate()
            {
                grid[source as usize - 1][pos] += 1;
            }
        }
        let expected = f64::from(runs) / 10.0;
        let chi2: f64 = grid
            .iter()
            .flatten()
            .map(|&c| (f64::from(c) - expected).powi(2) / expected)
            .sum();
        assert!(chi2 < 126.5, "chi-square {chi2}");
    }

    proptest! {
        #[test]
        fn a_permutation_holds_each_id_once(seed in any::<[u8; 32]>(), n in 0u32..3000) {
            let mut perm = permutation(&seed, n);
            perm.sort_unstable();
            prop_assert_eq!(perm, (1..=n).collect::<Vec<_>>());
        }

        #[test]
        fn the_same_seed_gives_the_same_draw(seed in any::<[u8; 32]>(), n in 0u32..500) {
            prop_assert_eq!(permutation(&seed, n), permutation(&seed, n));
        }

        #[test]
        fn a_shuffle_keeps_every_item(seed in any::<[u8; 32]>(), items in proptest::collection::vec(any::<u8>(), 0..200)) {
            let mut shuffled = items.clone();
            shuffle(&seed, &mut shuffled);
            let mut a = items;
            a.sort_unstable();
            shuffled.sort_unstable();
            prop_assert_eq!(a, shuffled);
        }

        #[test]
        fn uniform_stays_in_range(seed in any::<[u8; 32]>(), n in 1u64..=u64::MAX) {
            let mut draws = Draws::new(seed);
            for _ in 0..8 {
                prop_assert!(draws.uniform(n) < n);
            }
        }

        /// A shuffle of n uses n − 1 accepted draws, plus any rejections.
        #[test]
        fn a_shuffle_takes_at_least_one_draw_per_swap(seed in any::<[u8; 32]>(), n in 1u32..500) {
            let mut draws = Draws::new(seed);
            let mut items: Vec<u32> = (0..n).collect();
            shuffle_with(&mut draws, &mut items);
            prop_assert!(draws.taken() >= u64::from(n - 1));
        }

        /// The rejection rule matches its definition for any draw and range.
        #[test]
        fn accept_is_the_rule_as_written(x in any::<u64>(), n in 1u64..=u64::MAX) {
            let limit = (1u128 << 64) - (1u128 << 64) % u128::from(n);
            let expected = (u128::from(x) < limit).then(|| x % n);
            prop_assert_eq!(accept(x, n, 64), expected);
        }

        /// Changing one byte of the seed changes the draw (with overwhelming
        /// probability for n ≥ 20, where 20! orderings exist).
        #[test]
        fn the_seed_matters(seed in any::<[u8; 32]>(), byte in 0usize..32, n in 20u32..200) {
            let mut other = seed;
            other[byte] ^= 1;
            prop_assert_ne!(permutation(&seed, n), permutation(&other, n));
        }
    }

    #[test]
    #[should_panic(expected = "uniform(0)")]
    fn uniform_of_nothing_panics() {
        Draws::new([0; 32]).uniform(0);
    }
}
