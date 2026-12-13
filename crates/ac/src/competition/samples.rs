//! Official sample testcase persistence (issue #99).
//!
//! `problem samples` writes the parsed statement's sample pairs to
//! `<problem>/testcases/samples/sample-N.in` / `.out`, the same layout
//! cargo-compete's `retrieve testcases` produces. Persisted samples are
//! ordinary testcase files: [`crate::testrun::discover_manual_cases`]
//! classifies them [`CaseKind::Sample`](ac_algorithm::case::CaseKind)
//! and `algorithm test` runs them with expected-output comparison —
//! reproducible offline, unlike the live statement fetch.
//!
//! Provenance (source URL, fetch time, statement language) is recorded
//! in `testcases/samples/.meta.json`; the leading dot keeps it out of
//! case discovery.

use std::path::{Path, PathBuf};

use ac_network::parsers::problem::Sample;
use serde::{Deserialize, Serialize};

/// Directory under `testcases/` that marks discovered cases as
/// [`CaseKind::Sample`](ac_algorithm::case::CaseKind).
pub const SAMPLES_DIR: &str = "samples";
/// Sidecar file recording where the persisted samples came from.
const META_FILE: &str = ".meta.json";
/// File-name stem prefix for persisted samples (`sample-1.in`, …).
const SAMPLE_STEM: &str = "sample-";

/// Provenance sidecar content (`testcases/samples/.meta.json`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SamplesMeta {
    /// Canonical statement URL the samples were parsed from.
    pub source: String,
    /// Fetch time, unix milliseconds (original fetch on cache hits).
    pub fetched_at: i64,
    /// Statement language the samples were taken from (`ja`, `en`, …).
    pub lang: String,
    /// Number of sample pairs persisted.
    pub samples: usize,
    /// SHA-256 of the raw statement body, hex.
    pub content_hash: String,
}

/// One problem's persistence outcome on the wire.
#[derive(Clone, Debug, Serialize)]
pub struct SamplesWrite {
    /// Workspace directory name of the problem.
    pub problem: String,
    /// Official task screen name, when known.
    pub task: Option<String>,
    /// Statement language the samples came from.
    pub lang: String,
    /// Number of sample pairs written.
    pub samples: usize,
    /// Files written by this call (`.in`/`.out` pairs plus `.meta.json`).
    pub written: Vec<PathBuf>,
    /// Stale `sample-N.*` files removed before writing.
    pub removed: usize,
    /// Whether the statement body came from the shared cache.
    pub from_cache: bool,
    /// Whether a stale cache entry was served.
    pub stale: bool,
    /// Source URL and fetch provenance.
    pub source: String,
    /// See [`SamplesMeta::fetched_at`].
    pub fetched_at: i64,
}

/// `problem.samples` wire report.
#[derive(Clone, Debug, Serialize)]
pub struct SamplesReport {
    /// Session id.
    pub session: ac_session::session::SessionId,
    /// Contest slug.
    pub contest: String,
    /// Per-problem outcomes in task-list order (`--all`) or single.
    pub problems: Vec<SamplesOutcome>,
}

/// One selected problem's outcome: either a [`SamplesWrite`] or a
/// per-problem failure (bulk mode keeps going).
#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
pub enum SamplesOutcome {
    /// Samples were persisted.
    Written(SamplesWrite),
    /// The problem could not be processed; carries the reason.
    Failed {
        /// Workspace directory name, or the requested id.
        problem: String,
        /// Failure description.
        error: String,
    },
}

/// `true` for files this module manages: `sample-N.in`/`.out` (and the
/// `.ans` variant readers may have added by hand).
fn is_managed_sample_file(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(SAMPLE_STEM) else {
        return false;
    };
    rest.split_once('.').is_some_and(|(digits, ext)| {
        !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
            && matches!(ext, "in" | "out" | "ans")
    })
}

/// Writes `samples` as `<case_root>/samples/sample-N.in`/`.out` plus
/// the provenance sidecar, replacing any previously persisted set.
///
/// Stale managed files (`sample-N.*` not reproduced by this fetch) are
/// removed first so a shrunken official sample list never leaves
/// orphaned cases behind. User files outside the `sample-N.*` pattern
/// are untouched.
///
/// # Errors
///
/// [`std::io::Error`] on filesystem failure.
pub fn materialize(
    case_root: &Path,
    samples: &[Sample],
    meta: &SamplesMeta,
) -> std::io::Result<(Vec<PathBuf>, usize)> {
    let dir = case_root.join(SAMPLES_DIR);
    std::fs::create_dir_all(&dir)?;

    let mut removed = 0usize;
    for entry in std::fs::read_dir(&dir)?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if is_managed_sample_file(&name) {
            std::fs::remove_file(entry.path())?;
            removed += 1;
        }
    }

    let mut written = Vec::new();
    for (index, sample) in samples.iter().enumerate() {
        let stem = format!("{SAMPLE_STEM}{}", index + 1);
        let input = dir.join(format!("{stem}.in"));
        std::fs::write(&input, sample.input.as_bytes())?;
        written.push(input);
        let output = dir.join(format!("{stem}.out"));
        std::fs::write(&output, sample.output.as_bytes())?;
        written.push(output);
    }
    let meta_path = dir.join(META_FILE);
    let meta_json = serde_json::to_string_pretty(meta)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    std::fs::write(&meta_path, format!("{meta_json}\n"))?;
    written.push(meta_path);
    Ok((written, removed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(input: &str, output: &str) -> Sample {
        Sample {
            input: input.to_owned(),
            output: output.to_owned(),
        }
    }

    fn meta() -> SamplesMeta {
        SamplesMeta {
            source: "https://atcoder.jp/contests/abc351/tasks/abc351_a".to_owned(),
            fetched_at: 1_700_000_000_000,
            lang: "ja".to_owned(),
            samples: 2,
            content_hash: "ab".repeat(32),
        }
    }

    #[test]
    fn materialize_writes_pairs_and_meta() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        std::fs::create_dir_all(&problem).expect("mkdir");
        let samples = vec![sample("1 2\n", "3\n"), sample("4 5\n", "9\n")];
        let (written, removed) =
            materialize(&problem.join("testcases"), &samples, &meta()).expect("materialize");
        assert_eq!(removed, 0);
        assert_eq!(written.len(), 5); // 2 in + 2 out + meta
        let dir = problem.join("testcases").join(SAMPLES_DIR);
        assert_eq!(
            std::fs::read_to_string(dir.join("sample-1.in")).expect("in"),
            "1 2\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("sample-2.out")).expect("out"),
            "9\n"
        );
        let meta_text = std::fs::read_to_string(dir.join(META_FILE)).expect("meta");
        let parsed: SamplesMeta = serde_json::from_str(&meta_text).expect("parse meta");
        assert_eq!(parsed.lang, "ja");
        assert_eq!(parsed.samples, 2);
    }

    #[test]
    fn materialize_removes_stale_managed_files_only() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        let dir = problem.join("testcases").join(SAMPLES_DIR);
        std::fs::create_dir_all(&dir).expect("mkdir");
        // Stale managed files from a previous, larger fetch.
        std::fs::write(dir.join("sample-1.in"), "old\n").expect("write");
        std::fs::write(dir.join("sample-3.in"), "old\n").expect("write");
        std::fs::write(dir.join("sample-3.out"), "old\n").expect("write");
        std::fs::write(dir.join("sample-3.ans"), "old\n").expect("write");
        // User files must survive.
        std::fs::write(dir.join("notes.txt"), "mine\n").expect("write");
        std::fs::write(dir.join("sample-x.in"), "mine\n").expect("write");

        let samples = vec![sample("1\n", "1\n")];
        let (_written, removed) =
            materialize(&problem.join("testcases"), &samples, &meta()).expect("materialize");
        assert_eq!(removed, 4);
        assert!(!dir.join("sample-3.in").exists());
        assert!(dir.join("sample-1.in").exists());
        assert!(dir.join("notes.txt").exists());
        assert!(dir.join("sample-x.in").exists());
    }

    #[test]
    fn persisted_samples_discover_as_sample_kind() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        std::fs::create_dir_all(&problem).expect("mkdir");
        let samples = vec![sample("1 2\n", "3\n")];
        materialize(&problem.join("testcases"), &samples, &meta()).expect("materialize");
        let cases = crate::testrun::discover_manual_cases(&problem).expect("discover");
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].kind, ac_algorithm::case::CaseKind::Sample);
        assert_eq!(cases[0].name, "samples/sample-1");
        assert!(cases[0].expected.is_some());
    }
}
