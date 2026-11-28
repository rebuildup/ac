//! Evaluation toolsets: the versioned bundle of official AHC tools (generator,
//! tester, visualizer, scorer) and the contest-specific evaluation contract
//! they implement (H-01, spike #11 §8.1).
//!
//! Evaluation semantics are delegated to the official tools themselves; this
//! type records *which* contract applies so trials can be interpreted
//! correctly (batch vs interactive, score direction, absolute vs relative).

use std::collections::BTreeSet;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::ids::{EvaluationToolsetId, ProblemId};

/// Which official tools a toolset provides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ToolKind {
    /// Input generator (`gen`).
    Generator,
    /// Batch/interactive tester that drives the solver.
    Tester,
    /// Visualizer / scorer (`vis`).
    Visualizer,
    /// Standalone scorer, when distinct from the visualizer.
    Scorer,
}

/// Execution protocol the contest's tools implement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToolProtocol {
    /// Solver reads all input, writes all output (`gen`/`vis` style).
    Batch,
    /// Tester drives the solver turn by turn (reactive style).
    Interactive,
}

/// Whether a higher or lower score is better.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ScoreDirection {
    /// Higher score is better.
    Maximize,
    /// Lower score is better.
    Minimize,
}

/// How the official score is expressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ScoreKind {
    /// Absolute score; locally comparable across runs.
    Absolute,
    /// Score relative to a reference (e.g. best score). The local record keeps
    /// the raw value only — the official relative figure is never computed
    /// locally (spike #11 §8.4, §9).
    RelativeReference,
}

/// Toolchain that built the official tools, for reproducibility.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolchainInfo {
    /// `rustc --version` output at build time.
    pub rustc_version: String,
    /// `cargo --version` output at build time.
    pub cargo_version: String,
}

/// A versioned set of official evaluation tools for one problem.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvaluationToolset {
    /// Toolset identifier.
    pub id: EvaluationToolsetId,
    /// Problem this toolset evaluates.
    pub problem: ProblemId,
    /// Download source the tools were fetched from.
    pub source_url: String,
    /// SHA-256 (lowercase hex) of the fetched archive.
    pub archive_sha256: String,
    /// Execution protocol.
    pub protocol: ToolProtocol,
    /// Score direction for comparisons.
    pub score_direction: ScoreDirection,
    /// Score expression kind.
    pub score_kind: ScoreKind,
    /// Which official tools are present.
    pub tools: BTreeSet<ToolKind>,
    /// Version identifier of the seeds file (e.g. its content hash or tag),
    /// when the contest ships one.
    pub seeds_version: Option<String>,
    /// Toolchain that built the tools, when recorded.
    pub toolchain: Option<ToolchainInfo>,
    /// When this toolset was registered.
    pub created_at: SystemTime,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolset_records_contract_fields() {
        let toolset = EvaluationToolset {
            id: EvaluationToolsetId::new("ts-1"),
            problem: ProblemId::new("ahc001_a"),
            source_url: "https://atcoder.jp/contests/ahc001/tasks/ahc001_a".to_owned(),
            archive_sha256: "ab".repeat(32),
            protocol: ToolProtocol::Interactive,
            score_direction: ScoreDirection::Maximize,
            score_kind: ScoreKind::RelativeReference,
            tools: BTreeSet::from([ToolKind::Generator, ToolKind::Tester]),
            seeds_version: Some("seeds-v1".to_owned()),
            toolchain: None,
            created_at: SystemTime::UNIX_EPOCH,
        };
        assert_eq!(toolset.protocol, ToolProtocol::Interactive);
        assert!(toolset.tools.contains(&ToolKind::Tester));
        assert!(!toolset.tools.contains(&ToolKind::Visualizer));
    }
}
