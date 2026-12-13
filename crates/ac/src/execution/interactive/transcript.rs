//! Interactive case format and transcript recording (issue #503,
//! local-first §9.2).
//!
//! Cases live under `<unit>/testcases/interactive/<name>/case.json` —
//! a separate namespace from batch `*.in`/`*.out` assets so the two
//! can never be confused by discovery. Each file pins the solver that
//! recorded the session (program + sha256 when readable), records
//! provenance (`origin: "manual"`), and stores the direction-tagged
//! turn list with per-turn timestamps.
//!
//! Turn bodies are stored twice: `text` is a UTF-8-lossy rendering for
//! humans, `data` is the exact byte payload hex-encoded so replay can
//! reproduce non-UTF-8 solver output faithfully.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::process::SolverSpec;

/// Directory name under `testcases/` reserved for interactive cases.
pub const INTERACTIVE_DIR: &str = "interactive";
/// Case file name inside each interactive case directory.
pub const CASE_FILE: &str = "case.json";
/// On-disk format tag.
pub const FORMAT: &str = "ac-interactive/v1";
/// Provenance marker required by §9.2: the turns came from a manual
/// interactive execution, not a generated or official asset.
pub const ORIGIN_MANUAL: &str = "manual";

/// Direction of one recorded turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnDirection {
    /// Bytes the solver wrote to stdout.
    Solver,
    /// Bytes the user (or replay driver) wrote to solver stdin.
    User,
}

/// One recorded turn. `seq` is the 1-based position in the transcript;
/// `at_ms` is the offset from session start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    /// 1-based sequence number in record order.
    pub seq: u64,
    /// Which side produced the turn.
    pub direction: TurnDirection,
    /// Milliseconds since session start.
    pub at_ms: u64,
    /// UTF-8-lossy rendering for display.
    pub text: String,
    /// Exact payload, hex-encoded.
    pub data: String,
}

impl Turn {
    /// Decodes the exact payload.
    ///
    /// # Errors
    ///
    /// Returns `Err` when the hex payload is malformed.
    pub fn bytes(&self) -> Result<Vec<u8>, String> {
        decode_hex(&self.data)
    }
}

/// Why the recorded session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndReason {
    /// The solver exited on its own.
    Exited,
    /// The user closed stdin (EOF) and the solver then exited.
    Eof,
    /// The user cancelled the session.
    Cancelled,
    /// The overall session timeout fired.
    Timeout,
    /// The output cap fired.
    OutputLimit,
    /// The runner killed the process for a non-budget reason (for
    /// example a replay deviation stop). Manual sessions never
    /// produce this.
    Killed,
}

/// Terminal state of a recorded session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndRecord {
    /// Termination classification.
    pub reason: EndReason,
    /// Solver exit code, when it exited.
    pub exit_code: Option<i32>,
    /// Terminating signal, when killed by one.
    pub signal: Option<i32>,
    /// Wall-clock duration of the session.
    pub wall_time_ms: u64,
    /// Total solver stdout bytes observed.
    pub stdout_bytes: u64,
    /// Total solver stderr bytes observed.
    pub stderr_bytes: u64,
}

/// Solver identity pinned into the case.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SolverPin {
    /// Program that ran (path or PATH name as invoked).
    pub program: String,
    /// Arguments.
    #[serde(default)]
    pub args: Vec<String>,
    /// sha256 of the program file, when it was readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

impl SolverPin {
    /// Pins `spec`, hashing `program` when it is a readable file.
    #[must_use]
    pub fn from_spec(spec: &SolverSpec) -> Self {
        let sha256 = std::fs::read(&spec.program)
            .ok()
            .map(|bytes| format!("{:x}", Sha256::digest(&bytes)));
        Self {
            program: spec.program.to_string_lossy().into_owned(),
            args: spec.args.clone(),
            sha256,
        }
    }

    /// `true` when the pinned hash matches `spec`'s current program.
    /// `None` when either side lacks a hash (e.g. PATH-resolved
    /// names), so callers must treat it as "unknown", not "match".
    #[must_use]
    pub fn matches_spec(&self, spec: &SolverSpec) -> Option<bool> {
        let current = std::fs::read(&spec.program)
            .ok()
            .map(|bytes| format!("{:x}", Sha256::digest(&bytes)))?;
        Some(self.sha256.as_ref() == Some(&current))
    }
}

/// The on-disk interactive case document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InteractiveCaseFile {
    /// Must equal [`FORMAT`].
    pub format: String,
    /// Case name (directory name).
    pub name: String,
    /// Provenance — [`ORIGIN_MANUAL`] for recorded sessions.
    pub origin: String,
    /// Solver pinned at record time.
    pub solver: SolverPin,
    /// Unix seconds when the session was recorded.
    pub recorded_at_unix: u64,
    /// Direction-tagged turns in record order.
    pub turns: Vec<Turn>,
    /// How the recorded session ended.
    pub end: EndRecord,
}

impl InteractiveCaseFile {
    /// Builds a case file for `name` from a finished transcript.
    #[must_use]
    pub fn new(name: &str, spec: &SolverSpec, turns: Vec<Turn>, end: EndRecord) -> Self {
        Self {
            format: FORMAT.to_owned(),
            name: name.to_owned(),
            origin: ORIGIN_MANUAL.to_owned(),
            solver: SolverPin::from_spec(spec),
            recorded_at_unix: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            turns,
            end,
        }
    }
}

/// Errors from interactive-case I/O.
#[derive(Debug, thiserror::Error)]
pub enum TranscriptError {
    /// Filesystem failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Malformed case document.
    #[error("invalid interactive case {path}: {reason}")]
    Invalid {
        /// Case directory or file involved.
        path: PathBuf,
        /// What was wrong.
        reason: String,
    },
}

/// Directory holding all interactive cases for a unit: the unit's
/// case root (`testcases/` for legacy units, `testcases/<unit>/` for
/// single-package units, #522).
#[must_use]
pub fn interactive_root(case_root: &Path) -> PathBuf {
    case_root.join(INTERACTIVE_DIR)
}

/// Validates a case name: single normal path component, no traversal.
fn check_name(name: &str) -> Result<(), TranscriptError> {
    let valid = !name.is_empty()
        && name != "."
        && name != ".."
        && Path::new(name)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    if valid {
        Ok(())
    } else {
        Err(TranscriptError::Invalid {
            path: PathBuf::from(name),
            reason: "case name must be a single path component".to_owned(),
        })
    }
}

/// Persists `case` to `<case_root>/interactive/<name>/case.json`.
///
/// # Errors
///
/// [`TranscriptError::Invalid`] for bad names or format drift;
/// [`TranscriptError::Io`] on write failure.
pub fn save_case(case_root: &Path, case: &InteractiveCaseFile) -> Result<PathBuf, TranscriptError> {
    check_name(&case.name)?;
    if case.format != FORMAT {
        return Err(TranscriptError::Invalid {
            path: interactive_root(case_root).join(&case.name),
            reason: format!("unsupported format `{}`", case.format),
        });
    }
    let dir = interactive_root(case_root).join(&case.name);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(CASE_FILE);
    let text = serde_json::to_string_pretty(case).map_err(|err| TranscriptError::Invalid {
        path: path.clone(),
        reason: format!("cannot encode case: {err}"),
    })?;
    std::fs::write(&path, text)?;
    Ok(path)
}

/// Loads `<case_root>/interactive/<name>/case.json`.
///
/// # Errors
///
/// [`TranscriptError::Io`] when the file is missing or unreadable;
/// [`TranscriptError::Invalid`] on parse/format errors.
pub fn load_case(case_root: &Path, name: &str) -> Result<InteractiveCaseFile, TranscriptError> {
    check_name(name)?;
    let path = interactive_root(case_root).join(name).join(CASE_FILE);
    let text = std::fs::read_to_string(&path)?;
    let case: InteractiveCaseFile =
        serde_json::from_str(&text).map_err(|err| TranscriptError::Invalid {
            path: path.clone(),
            reason: format!("cannot parse case: {err}"),
        })?;
    if case.format != FORMAT {
        return Err(TranscriptError::Invalid {
            path,
            reason: format!("unsupported format `{}`", case.format),
        });
    }
    if case.name != name {
        return Err(TranscriptError::Invalid {
            path,
            reason: format!(
                "case name `{}` does not match directory `{name}`",
                case.name
            ),
        });
    }
    Ok(case)
}

/// Lists interactive case names under a unit's case root, sorted.
/// A missing `interactive/` directory yields an empty list.
#[must_use]
pub fn discover_cases(case_root: &Path) -> Vec<String> {
    let root = interactive_root(case_root);
    let mut names = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && path.join(CASE_FILE).is_file() {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    names.sort();
    names
}

/// Encodes bytes as lowercase hex.
#[must_use]
pub fn encode_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Decodes lowercase/uppercase hex produced by [`encode_hex`].
pub fn decode_hex(text: &str) -> Result<Vec<u8>, String> {
    if text.len() % 2 != 0 {
        return Err("odd-length hex payload".to_owned());
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    for pair in bytes.chunks_exact(2) {
        let hi = hex_digit(pair[0])?;
        let lo = hex_digit(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_digit(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(format!("invalid hex digit `{}`", byte as char)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn hex_roundtrip() {
        let bytes = [0x00, 0x0f, 0xff, b'a'];
        let encoded = encode_hex(&bytes);
        assert_eq!(encoded, "000fff61");
        assert_eq!(decode_hex(&encoded).expect("decode"), bytes);
        assert!(decode_hex("abc").is_err());
        assert!(decode_hex("zz").is_err());
    }

    #[test]
    fn save_load_roundtrip_and_discovery() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        let spec = SolverSpec {
            program: PathBuf::from("/bin/cat"),
            args: vec![],
            cwd: None,
            env: BTreeMap::default(),
        };
        let turns = vec![
            Turn {
                seq: 1,
                direction: TurnDirection::Solver,
                at_ms: 0,
                text: "prompt> ".to_owned(),
                data: encode_hex(b"prompt> "),
            },
            Turn {
                seq: 2,
                direction: TurnDirection::User,
                at_ms: 5,
                text: "42\n".to_owned(),
                data: encode_hex(b"42\n"),
            },
        ];
        let end = EndRecord {
            reason: EndReason::Exited,
            exit_code: Some(0),
            signal: None,
            wall_time_ms: 9,
            stdout_bytes: 7,
            stderr_bytes: 0,
        };
        let case = InteractiveCaseFile::new("first", &spec, turns, end);
        let path = save_case(&problem.join("testcases"), &case).expect("save");
        assert!(path.ends_with("testcases/interactive/first/case.json"));
        let loaded = load_case(&problem.join("testcases"), "first").expect("load");
        assert_eq!(loaded, case);
        assert_eq!(
            discover_cases(&problem.join("testcases")),
            vec!["first".to_owned()]
        );
    }

    #[test]
    fn rejects_traversal_and_format_drift() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        let spec = SolverSpec {
            program: PathBuf::from("cat"),
            args: vec![],
            cwd: None,
            env: BTreeMap::default(),
        };
        let mut case = InteractiveCaseFile::new(
            "../evil",
            &spec,
            vec![],
            EndRecord {
                reason: EndReason::Exited,
                exit_code: Some(0),
                signal: None,
                wall_time_ms: 0,
                stdout_bytes: 0,
                stderr_bytes: 0,
            },
        );
        assert!(save_case(&problem.join("testcases"), &case).is_err());
        case.name = "ok".to_owned();
        case.format = "other".to_owned();
        assert!(save_case(&problem.join("testcases"), &case).is_err());
        assert!(load_case(&problem.join("testcases"), "missing").is_err());
    }
}
