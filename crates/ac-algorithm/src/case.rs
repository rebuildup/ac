//! Case vocabulary shared with the real test pipeline (issue #498).
//!
//! The former skeleton `Case`/`ExpectedOutput` structs duplicated the
//! pipeline's own case model (`LocalCase` in the CLI crate's test
//! runner) and were removed: the real pipeline is the single case
//! model. What remains here is the vocabulary the pipeline actually
//! consumes — where a case came from and how its output is compared.

/// Where a case came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum CaseKind {
    /// Sample cases published with the problem statement.
    Sample,
    /// System test cases the contest publishes outside the statement
    /// (e.g. `AtCoder`'s Dropbox shares, #100).
    System,
    /// Cases created or imported by the user.
    Manual,
    /// Cases produced by the input generator (A-03, ac-test semantics).
    Generated,
    /// Interactive cases recorded from manual dialogue runs (#503).
    /// Replay/interactor verdicts are tracked separately and never
    /// counted as batch comparison passes.
    Interactive,
}

/// How program output is compared against the expected output.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum OutputComparator {
    /// Byte-exact match after trailing-whitespace normalization.
    Exact,
    /// Token-wise comparison ignoring whitespace layout.
    Tokenwise,
    /// Numeric comparison with an absolute epsilon (floating-point output).
    Float { epsilon: f64 },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparator_serializes_with_epsilon() {
        let comparator = OutputComparator::Float { epsilon: 1e-6 };
        let json = serde_json::to_string(&comparator).expect("serialize");
        assert!(json.contains("1e-6") || json.contains("0.000001"));
    }
}
