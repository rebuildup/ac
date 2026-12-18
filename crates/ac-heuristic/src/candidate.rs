//! Solution candidates: fixed source snapshots with their parameters,
//! ready to be evaluated and promoted (H-04, H-08).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::ids::{CandidateId, ProblemId};

/// A fixed, evaluable solution snapshot for a problem.
///
/// The source file is the source of truth; `source_sha256` pins the exact
/// bytes so a candidate's evaluation can always be tied back to the code
/// that produced it — including uncommitted changes, per H-04.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    /// Candidate identifier.
    pub id: CandidateId,
    /// Problem this candidate solves.
    #[serde(with = "crate::ids::problem_ref_string")]
    pub problem: ProblemId,
    /// Path to the editable source file.
    pub source_path: PathBuf,
    /// Lowercase hex SHA-256 of the source bytes at snapshot time.
    pub source_sha256: String,
    /// Git commit the snapshot was taken at, when the workspace is a
    /// repository. `None` for uncommitted-only states.
    pub git_commit: Option<String>,
    /// Named tunable parameters (e.g. iteration budget, seed strategy).
    /// Values are kept as text; interpretation belongs to the solver.
    pub parameters: BTreeMap<String, String>,
    /// When the snapshot was recorded.
    pub created_at: SystemTime,
}
