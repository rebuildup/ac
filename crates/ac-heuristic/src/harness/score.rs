//! A contest-reported score value.
//!
//! Scores are `i64` because official tools emit `Score = <i64>` and negative
//! values occur (spike #11 §8.4). A score of `0` does **not** imply invalid
//! output — validity is carried by the trial's status and failure fields,
//! never inferred from the value (spike #11 §9).

use std::fmt;

use serde::{Deserialize, Serialize};

/// A raw score reported by an official evaluation tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Score(pub i64);

impl Score {
    /// Wraps a raw score value.
    #[must_use]
    pub const fn new(value: i64) -> Self {
        Self(value)
    }

    /// Returns the underlying value.
    #[must_use]
    pub const fn value(self) -> i64 {
        self.0
    }
}

impl fmt::Display for Score {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<i64> for Score {
    fn from(value: i64) -> Self {
        Self(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn score_preserves_negative_and_zero() {
        assert_eq!(Score::new(-5).value(), -5);
        assert_eq!(Score::new(0).value(), 0);
    }
}
