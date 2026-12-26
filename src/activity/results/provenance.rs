//! Binds local test results to the solution and the ordered case inputs.

use std::fmt::Write;
use std::fs;
use std::path::Path;
use std::time::SystemTime;

use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};

use crate::commands::test::cases::{CasePair, collect_cases};
use crate::error::{AppError, Result, io};
use crate::state::WorkspaceRoot;
use crate::workspace::ProblemRef;

use super::{TestResultFile, read_results};
use crate::commands::test::engine::CaseReport;

#[derive(PartialEq, Eq)]
struct Snapshot {
    fingerprint: String,
    case_bytes: Vec<([u8; 32], [u8; 32])>,
    modified: Vec<SystemTime>,
}

fn byte_digest(bytes: &[u8]) -> [u8; 32] {
    ring::digest::digest(&SHA256, bytes)
        .as_ref()
        .try_into()
        .expect("SHA256 digest")
}

fn hash_part(hash: &mut Context, bytes: &[u8]) {
    hash.update(&(bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

fn hash_file(hash: &mut Context, path: &Path) -> Result<(Vec<u8>, SystemTime)> {
    let modified = || {
        fs::metadata(path)
            .and_then(|meta| meta.modified())
            .map_err(|e| io(path, e))
    };
    let before = modified()?;
    let bytes = fs::read(path).map_err(|e| io(path, e))?;
    let after = modified()?;
    if before != after {
        return Err(AppError::usage("test input changed while reading"));
    }
    if let Some(name) = path.file_name() {
        hash_part(hash, name.as_encoded_bytes());
    }
    hash_part(hash, &bytes);
    Ok((bytes, after))
}

fn snapshot(problem: &ProblemRef, expected_source: Option<&str>) -> Result<Snapshot> {
    problem.verify_files()?;
    let pairs = collect_cases(problem, None)?;
    snapshot_pairs(problem, expected_source, &pairs)
}

fn snapshot_pairs(
    problem: &ProblemRef,
    expected_source: Option<&str>,
    pairs: &[CasePair],
) -> Result<Snapshot> {
    let mut hash = Context::new(&SHA256);
    hash_part(&mut hash, b"atc test inputs v1");
    hash_part(&mut hash, problem.key().as_bytes());
    let (source, modified) = hash_file(&mut hash, &problem.source_path())?;
    if expected_source.is_some_and(|expected| expected.as_bytes() != source) {
        return Err(AppError::usage(
            "solution changed while checking local tests",
        ));
    }
    let mut times = vec![modified];
    let mut case_bytes = Vec::with_capacity(pairs.len());
    for (input, expected) in pairs {
        let (data, modified) = hash_file(&mut hash, input)?;
        times.push(modified);
        let (answer, modified) = hash_file(&mut hash, expected)?;
        times.push(modified);
        case_bytes.push((byte_digest(&data), byte_digest(&answer)));
    }
    let mut fingerprint = String::with_capacity(64);
    for byte in hash.finish().as_ref() {
        let _ = write!(fingerprint, "{byte:02x}");
    }
    Ok(Snapshot {
        fingerprint,
        case_bytes,
        modified: times,
    })
}

pub(crate) struct TestAttempt {
    pub(super) problem: ProblemRef,
    before: Option<Snapshot>,
    started_at_ms: u64,
    only_case: Option<usize>,
}

impl TestAttempt {
    #[cfg(test)]
    pub(crate) fn begin(problem: &ProblemRef, only_case: Option<usize>) -> Self {
        let pairs = collect_cases(problem, only_case).unwrap_or_default();
        Self::begin_cases(problem, only_case, &pairs)
    }

    pub(crate) fn begin_cases(
        problem: &ProblemRef,
        only_case: Option<usize>,
        pairs: &[CasePair],
    ) -> Self {
        let started_at_ms = crate::activity::now_ms();
        Self {
            problem: problem.clone(),
            before: if only_case.is_none() {
                problem
                    .verify_files()
                    .and_then(|()| snapshot_pairs(problem, None, pairs))
                    .ok()
            } else {
                snapshot(problem, None).ok()
            },
            started_at_ms,
            only_case,
        }
    }

    pub(super) fn finish(
        &self,
        cases: &[&CaseReport],
        previous: Option<&TestResultFile>,
    ) -> Option<TestProvenance> {
        let previous = previous.and_then(|test| test.provenance.as_ref());
        if previous.is_some_and(|prior| prior.started_at_ms > self.started_at_ms) {
            return None;
        }
        let after = snapshot(&self.problem, None).ok();
        let changed = self.before.is_some() && self.before != after;
        let stable = after.filter(|after| {
            self.before.as_ref() == Some(after)
                && cases.iter().all(|row| {
                    !row.pass
                        || row
                            .case
                            .checked_sub(1)
                            .and_then(|index| after.case_bytes.get(index))
                            .is_some_and(|(data, answer)| {
                                row.input_digest
                                    .is_some_and(|digest| digest.as_ref() == data)
                                    && byte_digest(row.expected.as_bytes()) == *answer
                            })
                })
        });
        let failed = cases.is_empty() || cases.iter().any(|case| !case.pass);
        let (status, fingerprint, full_pass_at_ms) = match (stable, failed) {
            (None, _) if changed => (Coverage::Stale, None, None),
            (None, false) => (Coverage::Stale, None, None),
            (None, true) => (Coverage::Failed, None, None),
            (Some(input), true) => (Coverage::Failed, Some(input.fingerprint), None),
            (Some(input), false) => {
                let full = self.only_case.is_none()
                    && cases.len() == input.case_bytes.len()
                    && cases
                        .iter()
                        .enumerate()
                        .all(|(index, row)| row.case == index + 1);
                let full_pass_at_ms = if full {
                    Some(crate::activity::now_ms())
                } else {
                    previous
                        .filter(|prior| prior.fingerprint.as_ref() == Some(&input.fingerprint))
                        .and_then(|prior| prior.full_pass_at_ms)
                };
                let coverage = if full {
                    Coverage::Full
                } else {
                    Coverage::Partial
                };
                (coverage, Some(input.fingerprint), full_pass_at_ms)
            }
        };
        Some(TestProvenance {
            status,
            fingerprint,
            full_pass_at_ms,
            started_at_ms: self.started_at_ms,
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct TestProvenance {
    status: Coverage,
    fingerprint: Option<String>,
    full_pass_at_ms: Option<u64>,
    started_at_ms: u64,
}

impl TestProvenance {
    pub(super) fn complete_pass(&self) -> bool {
        self.status == Coverage::Full
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Coverage {
    Full,
    Partial,
    Failed,
    Stale,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TestStatus {
    Full,
    FullWithPartialRerun,
    Partial,
    Failed(String),
    Stale,
    Unverified,
}

impl TestStatus {
    pub(crate) fn passed(&self) -> bool {
        matches!(self, Self::Full | Self::FullWithPartialRerun)
    }

    pub(crate) fn text(&self) -> String {
        match self {
            Self::Full => "all cases passed for this source and case set".to_owned(),
            Self::FullWithPartialRerun => {
                "all cases passed for this source and case set (latest rerun was partial)"
                    .to_owned()
            }
            Self::Partial => "partial test pass only".to_owned(),
            Self::Failed(verdict) => format!("latest test failed ({verdict})"),
            Self::Stale => "saved tests are stale (source or cases changed)".to_owned(),
            Self::Unverified => "no verified local test result".to_owned(),
        }
    }
}

pub(crate) fn submission_test_status(
    project: &WorkspaceRoot,
    problem: &ProblemRef,
    source: &str,
) -> TestStatus {
    let Some(result) = read_results(project, problem.contest(), problem.task())
        .filter(|result| result.problem == problem.key())
        .and_then(|result| result.test)
    else {
        return TestStatus::Unverified;
    };
    let Some(provenance) = result.provenance else {
        return TestStatus::Unverified;
    };
    if let Some(fingerprint) = &provenance.fingerprint
        && !snapshot(problem, Some(source)).is_ok_and(|input| &input.fingerprint == fingerprint)
    {
        return TestStatus::Stale;
    }
    match provenance.status {
        Coverage::Failed => {
            TestStatus::Failed(result.cases.iter().find(|case| !case.pass).map_or_else(
                || "run did not complete".to_owned(),
                |case| case.verdict.clone(),
            ))
        }
        Coverage::Stale => TestStatus::Stale,
        Coverage::Full if provenance.fingerprint.is_some() && result.all_pass => TestStatus::Full,
        Coverage::Partial
            if provenance.full_pass_at_ms.is_some() && provenance.fingerprint.is_some() =>
        {
            TestStatus::FullWithPartialRerun
        }
        Coverage::Partial => TestStatus::Partial,
        Coverage::Full => TestStatus::Unverified,
    }
}
