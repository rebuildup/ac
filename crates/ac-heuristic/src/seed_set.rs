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

/// How a seed set is meant to be used (H-02).
///
/// Train/eval separation is an explicit property of the set, not a naming
/// convention: evaluation plans reference a [`SeedSetId`], and downstream
/// experiment logic can require `Eval` seeds for honest measurement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SeedKind {
    /// Seeds reserved for training/tuning runs.
    Train,
    /// Seeds reserved for evaluation/measurement runs.
    Eval,
}

impl SeedKind {
    /// Persistence string used by the `seed_sets.kind` column.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Train => "train",
            Self::Eval => "eval",
        }
    }

    /// Parses a persisted kind string. Unknown values return `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "train" => Some(Self::Train),
            "eval" => Some(Self::Eval),
            _ => None,
        }
    }
}

/// Where the seed list came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SeedOrigin {
    /// Parsed from a `seeds.txt` file at this path.
    SeedsFile { path: PathBuf },
    /// Enumerated explicitly (e.g. a generated range recorded by value).
    Explicit,
}

/// How a [`SeedSet`] was requested before resolution (H-02).
///
/// [`SeedSpec::resolve`] turns any variant into the line ↔ seed entries
/// the official generator consumes. Resolved sets persist the spec so the
/// collection stays reproducible.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SeedSpec {
    /// Inclusive `start..=end` stepped by `step` (`step` must be ≥ 1).
    Range {
        /// First seed value.
        start: u64,
        /// Last seed value (inclusive).
        end: u64,
        /// Increment between consecutive seeds.
        step: u64,
    },
    /// Explicit seed values in the given order.
    Values(Vec<u64>),
    /// A `seeds.txt` file parsed line by line (line numbers preserved).
    File(PathBuf),
}

/// Error resolving a [`SeedSpec`].
#[derive(Debug, thiserror::Error)]
pub enum SeedSpecError {
    /// The range step was zero.
    #[error("seed range step must be at least 1")]
    StepTooSmall,
    /// The range produced no seeds (`start > end`).
    #[error("seed range is empty: start {start} > end {end}")]
    EmptyRange {
        /// Requested first seed.
        start: u64,
        /// Requested last seed.
        end: u64,
    },
    /// An explicit value list was empty.
    #[error("seed value list is empty")]
    EmptyValues,
    /// The seed file could not be read.
    #[error("cannot read seed file {path}: {source}")]
    Io {
        /// File that failed to read.
        path: PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// The seed file content was malformed.
    #[error("invalid seed file: {0}")]
    Parse(#[from] SeedParseError),
}

/// A versioned collection of seeds for one evaluation toolset.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SeedSet {
    /// Seed set identifier.
    pub id: SeedSetId,
    /// Toolset these seeds belong to.
    pub toolset: EvaluationToolsetId,
    /// Train/eval usage kind.
    pub kind: SeedKind,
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

impl SeedSpec {
    /// Resolves the spec into line ↔ seed entries.
    ///
    /// `Range`/`Values` entries are numbered 1-based in resolution order —
    /// matching the `seeds.txt` the evaluation runner regenerates. `File`
    /// keeps the original file's line numbers. Duplicate seed values keep
    /// their first entry so the `(experiment, candidate, seed)` trial key
    /// stays unique.
    ///
    /// # Errors
    ///
    /// Returns [`SeedSpecError`] for empty/invalid specs, unreadable files,
    /// or malformed file content.
    pub fn resolve(&self) -> Result<Vec<SeedEntry>, SeedSpecError> {
        let entries = match self {
            Self::Range { start, end, step } => {
                if *step == 0 {
                    return Err(SeedSpecError::StepTooSmall);
                }
                if start > end {
                    return Err(SeedSpecError::EmptyRange {
                        start: *start,
                        end: *end,
                    });
                }
                let mut values = Vec::new();
                let mut current = *start;
                while current <= *end {
                    values.push(current);
                    match current.checked_add(*step) {
                        Some(next) => current = next,
                        None => break,
                    }
                }
                Self::enumerate(values)
            }
            Self::Values(values) => {
                if values.is_empty() {
                    return Err(SeedSpecError::EmptyValues);
                }
                Self::enumerate(values.clone())
            }
            Self::File(path) => {
                let content =
                    std::fs::read_to_string(path).map_err(|source| SeedSpecError::Io {
                        path: path.clone(),
                        source,
                    })?;
                SeedSet::parse_seed_lines(&content)?
            }
        };
        let entries = Self::dedupe(entries);
        if entries.is_empty() {
            return Err(SeedSpecError::EmptyValues);
        }
        Ok(entries)
    }

    fn enumerate(values: Vec<u64>) -> Vec<SeedEntry> {
        values
            .into_iter()
            .enumerate()
            .map(|(index, seed)| SeedEntry {
                line: u32::try_from(index + 1).unwrap_or(u32::MAX),
                seed,
            })
            .collect()
    }

    fn dedupe(entries: Vec<SeedEntry>) -> Vec<SeedEntry> {
        let mut seen = std::collections::BTreeSet::new();
        entries
            .into_iter()
            .filter(|entry| seen.insert(entry.seed))
            .collect()
    }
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
            kind: SeedKind::Eval,
            entries,
            origin: SeedOrigin::Explicit,
            created_at: SystemTime::UNIX_EPOCH,
        };
        assert_eq!(set.len(), 2);
        assert!(!set.is_empty());
        assert_eq!(set.seed_for_line(2), Some(9));
        assert_eq!(set.seed_for_line(99), None);
    }

    #[test]
    fn spec_range_enumerates_inclusive_steps() {
        let entries = SeedSpec::Range {
            start: 10,
            end: 20,
            step: 5,
        }
        .resolve()
        .expect("resolve");
        assert_eq!(
            entries,
            vec![
                SeedEntry { line: 1, seed: 10 },
                SeedEntry { line: 2, seed: 15 },
                SeedEntry { line: 3, seed: 20 },
            ]
        );
    }

    #[test]
    fn spec_range_rejects_bad_params() {
        assert!(matches!(
            SeedSpec::Range {
                start: 1,
                end: 9,
                step: 0
            }
            .resolve(),
            Err(SeedSpecError::StepTooSmall)
        ));
        assert!(matches!(
            SeedSpec::Range {
                start: 9,
                end: 1,
                step: 1
            }
            .resolve(),
            Err(SeedSpecError::EmptyRange { .. })
        ));
        assert!(matches!(
            SeedSpec::Values(vec![]).resolve(),
            Err(SeedSpecError::EmptyValues)
        ));
    }

    #[test]
    fn spec_values_dedupes_preserving_first() {
        let entries = SeedSpec::Values(vec![3, 1, 3, 2])
            .resolve()
            .expect("resolve");
        assert_eq!(
            entries.iter().map(|e| e.seed).collect::<Vec<_>>(),
            vec![3, 1, 2]
        );
    }

    #[test]
    fn spec_file_keeps_original_line_numbers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("seeds.txt");
        std::fs::write(&path, "5\n\n7\n").expect("write");
        let entries = SeedSpec::File(path).resolve().expect("resolve");
        assert_eq!(
            entries,
            vec![
                SeedEntry { line: 1, seed: 5 },
                SeedEntry { line: 3, seed: 7 },
            ]
        );
    }
}
