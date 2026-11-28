//! Run seeding.
//!
//! Everything random in a run derives from one seed, so a run is reproducible
//! and auditable (`docs/MISSION_INK_CONTRACT.md` §6). The seed is injected as
//! `run_seed` and the story's preamble feeds it to `SEED_RANDOM`.

/// Derive a story seed from a run id and mission id.
///
/// FNV-1a rather than `DefaultHasher`: `std`'s hasher is explicitly not
/// guaranteed stable across releases, and a seed that changes under a compiler
/// upgrade would silently break replay of historical runs.
///
/// Returns a non-negative `i32` because Ink integers are signed 32-bit and a
/// negative seed reads badly in a `VAR` block.
pub fn run_seed(run_id: &str, mission_id: &str) -> i32 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    let mut hash = OFFSET;
    for byte in run_id
        .as_bytes()
        .iter()
        .chain(b":")
        .chain(mission_id.as_bytes())
    {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(PRIME);
    }

    // Fold to 31 bits.
    ((hash ^ (hash >> 32)) & 0x7fff_ffff) as i32
}

/// A tiny deterministic PRNG for engine-side choices (`Target::Random`).
///
/// Not cryptographic and not trying to be — it exists so that resolving
/// `strain:random` is reproducible from the run seed without pulling `rand`
/// into a crate that must stay wasm-light.
#[derive(Debug, Clone)]
pub struct RunRng(u64);

impl RunRng {
    pub fn new(seed: i32) -> Self {
        // Splitmix-style seeding; avoid a zero state.
        Self((seed as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    /// Next value in `0..n`. Returns 0 when `n == 0`.
    pub fn pick(&mut self, n: usize) -> usize {
        if n == 0 {
            return 0;
        }
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let v = self.0.wrapping_mul(0x2545_f491_4f6c_dd1d);
        (v >> 33) as usize % n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_is_stable_and_non_negative() {
        let a = run_seed("run_01J8Z", "rust_flats_reactor");
        assert_eq!(a, run_seed("run_01J8Z", "rust_flats_reactor"));
        assert!(a >= 0);
    }

    #[test]
    fn seed_varies_with_both_inputs() {
        let base = run_seed("run_a", "mission_a");
        assert_ne!(base, run_seed("run_b", "mission_a"));
        assert_ne!(base, run_seed("run_a", "mission_b"));
    }

    #[test]
    fn separator_prevents_collisions() {
        // Without the ':' these would hash identically.
        assert_ne!(run_seed("ab", "c"), run_seed("a", "bc"));
    }

    #[test]
    fn rng_is_deterministic_and_in_range() {
        let picks: Vec<_> = {
            let mut r = RunRng::new(42);
            (0..10).map(|_| r.pick(3)).collect()
        };
        let again: Vec<_> = {
            let mut r = RunRng::new(42);
            (0..10).map(|_| r.pick(3)).collect()
        };
        assert_eq!(picks, again);
        assert!(picks.iter().all(|&p| p < 3));
    }

    #[test]
    fn rng_handles_empty_range() {
        assert_eq!(RunRng::new(1).pick(0), 0);
    }
}
