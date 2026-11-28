//! Seed sets: the mapping between `seeds.txt` line numbers and seed values
//! (H-02, spike #11 §8.4).
//!
//! Official AHC tools treat the line number in `seeds.txt` as the input
//! filename index and the line content as an arbitrary `u64` seed value.
//! [`SeedSet`] preserves that correspondence so trials stay reproducible.

use std::path::PathBuf;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::ids::{EvaluationToolsetId, SeedSetId};

/// One line of a `seeds.txt` file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedEntry {
    /// 1-based line number; the official generator names inputs by it.
    pub line: u32,
    /// Seed value parsed from the line content.
    pub seed: u64,
}

/// Where the seed list came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SeedOrigin {
    /// Parsed from a `seeds.txt` file at this path.
    SeedsFile { path: PathBuf },
    /// Enumerated explicitly (e.g. a generated range recorded by value).
    Explicit,
}

/// A versioned collection of seeds for one evaluation toolset.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SeedSet {
    /// Seed set identifier.
    pub id: SeedSetId,
    /// Toolset these seeds belong to.
    pub toolset: EvaluationToolsetId,
    /// Line ↔ seed correspondence, ordered by line number.
    pub entries: Vec<SeedEntry>,
    /// How the seed list was produced.
    pub origin: SeedOrigin,
    /// When the set was recorded.
    pub created_at: SystemTime,
}

/// Error parsing `seeds.txt` content.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SeedParseError {
    /// A non-empty line was not a valid `u64`.
    #[error("line {line} is not a valid u64 seed: {content:?}")]
    InvalidSeed {
        /// 1-based line number.
        line: u32,
        /// Raw line content.
        content: String,
    },
}

impl SeedSet {
    /// Parses `seeds.txt` content into line ↔ seed entries.
    ///
    /// Blank lines are skipped; every other line must contain a single
    /// `u64`. Line numbers refer to the original file, so skipped blanks
    /// still consume a line number.
    ///
    /// # Errors
    ///
    /// Returns [`SeedParseError::InvalidSeed`] for the first malformed
    /// non-empty line.
    pub fn parse_seed_lines(content: &str) -> Result<Vec<SeedEntry>, SeedParseError> {
        let mut entries = Vec::new();
        for (index, raw) in content.lines().enumerate() {
            let line = u32::try_from(index + 1).unwrap_or(u32::MAX);
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let seed = trimmed
                .parse::<u64>()
                .map_err(|_| SeedParseError::InvalidSeed {
                    line,
                    content: trimmed.to_owned(),
                })?;
            entries.push(SeedEntry { line, seed });
        }
        Ok(entries)
    }

    /// Returns the number of seeds in the set.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when the set contains no seeds.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Looks up the seed recorded at `line`.
    #[must_use]
    pub fn seed_for_line(&self, line: u32) -> Option<u64> {
        self.entries
            .iter()
            .find(|entry| entry.line == line)
            .map(|entry| entry.seed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_seed_lines_maps_line_numbers_to_values() {
        let entries =
            SeedSet::parse_seed_lines("1\n\n18446744073709551615\n  42  \n").expect("parse");
        assert_eq!(
            entries,
            vec![
                SeedEntry { line: 1, seed: 1 },
                SeedEntry {
                    line: 3,
                    seed: u64::MAX
                },
                SeedEntry { line: 4, seed: 42 },
            ]
        );
    }

    #[test]
    fn parse_seed_lines_rejects_non_numeric() {
        let err = SeedSet::parse_seed_lines("1\nabc\n").expect_err("must fail");
        assert_eq!(
            err,
            SeedParseError::InvalidSeed {
                line: 2,
                content: "abc".to_owned()
            }
        );
    }

    #[test]
    fn seed_for_line_and_len() {
        let entries = SeedSet::parse_seed_lines("7\n9\n").expect("parse");
        let set = SeedSet {
            id: SeedSetId::new("seeds-1"),
            toolset: EvaluationToolsetId::new("ts-1"),
            entries,
            origin: SeedOrigin::Explicit,
            created_at: SystemTime::UNIX_EPOCH,
        };
        assert_eq!(set.len(), 2);
        assert!(!set.is_empty());
        assert_eq!(set.seed_for_line(2), Some(9));
        assert_eq!(set.seed_for_line(99), None);
    }
}
