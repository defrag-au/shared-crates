//! # bot-assets
//!
//! Core types for NFT trait matching and power calculation.
//!
//! This crate provides reusable primitives for working with NFT traits:
//! - **TraitMatcher**: Flexible matching logic (Any, Exact, AnyOf)
//! - **TraitCondition**: Conditions on specific traits
//! - **PowerConfig/PowerCalculator**: Calculate combat power from traits
//!
//! ## Example: Trait Matching
//!
//! ```rust
//! use microversus_assets::{TraitMatcher, TraitCondition};
//!
//! // Match exactly "Captain"
//! let matcher = TraitMatcher::exact("Captain");
//! assert!(matcher.matches("Captain"));
//! assert!(!matcher.matches("Swab"));
//!
//! // Match any of several values
//! let matcher = TraitMatcher::any_of(["Captain", "First Mate"]);
//! assert!(matcher.matches("Captain"));
//! assert!(matcher.matches("First Mate"));
//! ```
//!
//! ## Example: Power Calculation
//!
//! ```rust
//! use microversus_assets::{PowerConfigBuilder, PowerCalculator};
//! use std::collections::HashMap;
//!
//! let config = PowerConfigBuilder::new()
//!     .base_power(100)
//!     .add_trait(
//!         "rank",
//!         "Rank",
//!         vec!["Captain".to_string(), "Swab".to_string()],
//!         100, // Captain power
//!         10,  // Swab power
//!     )
//!     .build();
//!
//! let calc = PowerCalculator::new(&config);
//!
//! let mut traits = HashMap::new();
//! traits.insert("Rank".to_string(), vec!["Captain".to_string()]);
//!
//! let power = calc.calculate(&traits, None, 100);
//! assert_eq!(power, 200); // 100 base + 100 trait
//! ```

mod condition;
mod matcher;
mod power;
mod requirement;

pub use condition::TraitCondition;
pub use matcher::TraitMatcher;
pub use power::{PowerCalculator, PowerConfig, PowerConfigBuilder, TraitPowerConfig};
pub use requirement::Requirement;
