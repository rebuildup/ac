//! Project-local state under `.ac/` (design doc §5).
//!
//! Everything `ac` persists lives inside the user's project: the
//! workspace state (`state.json`), the loopback bridge coordinates
//! (`bridge.json`, mode 0600), and the `AtCoder` session credential
//! (`credentials/session.json`, mode 0600). Nothing outside the
//! project directory is ever written.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

mod atomic;
mod credentials;
mod lock;

use crate::error::{AppError, Result, io};
pub(crate) use atomic::atomic_write;
pub(crate) use credentials::{
    CredentialBase, clear_session_for_generation, load_session_info, rotate_session,
    save_session_handle_for_generation,
};
pub use credentials::{clear_session, load_session, load_session_handle, save_new_session};
pub(crate) use lock::{lock_state, lock_submit};

/// Name of the per-project state directory.
pub const AC_DIR_NAME: &str = ".ac";

/// One joined problem recorded in `state.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProblemEntry {
    /// `AtCoder` contest slug (`abc351`).
    pub contest: String,
    /// Task screen name (`abc351_a`).
    pub task: String,
    /// Canonical statement URL.
    pub url: String,
    /// Directory/slug used for `cases/` and `src/bin/`.
    pub slug: String,
}

/// `.ac/state.json` content: joined problems keyed by slug.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WorkspaceState {
    /// slug → problem entry.
    #[serde(default)]
    pub problems: BTreeMap<String, ProblemEntry>,
}

/// Persisted loopback bridge coordinates (`bridge.json`, 0600).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BridgeInfo {
    /// Loopback port the bridge listens on.
    pub port: u16,
    /// Service token required on bridge endpoints.
    pub service_token: String,
}

/// An initialized `ac` project located on disk.
#[derive(Clone, Debug)]
pub struct Project {
    /// Absolute project root (contains `.ac/` and `Cargo.toml`).
    pub root: PathBuf,
    /// `<root>/.ac`.
    pub ac_dir: PathBuf,
}

impl Project {
    /// `.ac/` directory path.
    #[must_use]
    pub fn ac_dir(&self) -> &Path {
        &self.ac_dir
    }

    /// `state.json` path.
    #[must_use]
    pub fn state_file(&self) -> PathBuf {
        self.ac_dir.join("state.json")
    }

    /// `bridge.json` path.
    #[must_use]
    pub fn bridge_file(&self) -> PathBuf {
        self.ac_dir.join("bridge.json")
    }

    /// `config.json` path (project-local settings; NOT gitignored).
    #[must_use]
    pub fn config_file(&self) -> PathBuf {
        self.ac_dir.join("config.json")
    }

    /// `credentials/` directory.
    #[must_use]
    pub fn credentials_dir(&self) -> PathBuf {
        self.ac_dir.join("credentials")
    }

    /// Session credential file inside `credentials/`.
    #[must_use]
    pub fn session_file(&self) -> PathBuf {
        self.credentials_dir().join("session.json")
    }

    /// `cases/` directory.
    #[must_use]
    pub fn cases_dir(&self) -> PathBuf {
        self.root.join("cases")
    }

    /// `src/bin/` directory.
    #[must_use]
    pub fn src_bin_dir(&self) -> PathBuf {
        self.root.join("src").join("bin")
    }

    /// Root `Cargo.toml`.
    #[must_use]
    pub fn cargo_toml(&self) -> PathBuf {
        self.root.join("Cargo.toml")
    }

    /// `activities/` directory: one `<pid>-<seq>.json` per running job.
    #[must_use]
    pub fn activities_dir(&self) -> PathBuf {
        self.ac_dir.join("activities")
    }

    /// `activities/<pid>-<seq>.json` path for one command job.
    #[must_use]
    pub fn activity_file(&self, pid: u32, seq: u64) -> PathBuf {
        self.activities_dir().join(format!("{pid}-{seq}.json"))
    }

    /// `results/` directory holding per-slug test/submit results.
    #[must_use]
    pub fn results_dir(&self) -> PathBuf {
        self.ac_dir.join("results")
    }

    /// `results/<slug>.json` path.
    #[must_use]
    pub fn result_file(&self, slug: &str) -> PathBuf {
        self.results_dir().join(format!("{slug}.json"))
    }
}

/// Finds the enclosing project by walking up from `start` looking for
/// a `.ac/` directory. `None` outside any project.
#[must_use]
pub fn find_project(start: &Path) -> Option<Project> {
    for dir in start.ancestors() {
        let ac_dir = dir.join(AC_DIR_NAME);
        if ac_dir.is_dir() {
            return Some(Project {
                root: dir.to_path_buf(),
                ac_dir,
            });
        }
    }
    None
}

/// Resolves the current project or fails with setup guidance.
///
/// # Errors
///
/// [`AppError::usage`] when no `.ac/` exists above the cwd.
pub fn require_project() -> Result<Project> {
    let cwd = std::env::current_dir().map_err(|e| AppError::env(format!("cannot get cwd: {e}")))?;
    find_project(&cwd).ok_or_else(|| {
        AppError::usage("not inside an ac project; run `ac init` in the project directory first")
    })
}

/// Loads `state.json`; missing file yields an empty state, malformed
/// JSON is an environment error.
///
/// # Errors
///
/// I/O or JSON parse failures.
pub fn load_state(project: &Project) -> Result<WorkspaceState> {
    let path = project.state_file();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(WorkspaceState::default());
        }
        Err(err) => return Err(io(&path, err)),
    };
    let mut state: WorkspaceState = crate::json::from_str(&text)
        .map_err(|err| AppError::env(format!("cannot parse {}: {err}", path.display())))?;
    // Slugs are joined into `cases/`, `src/bin/`, and `results/`
    // paths verbatim, so anything outside the `slug_for` charset —
    // or a key/slug mismatch, which would make CLI (keys) and TUI
    // (`entry.slug`) disagree — is corrupt data and dropped rather
    // than failing the whole workspace.
    state
        .problems
        .retain(|key, entry| key == &entry.slug && valid_slug(key));
    Ok(state)
}

/// `true` when `slug` is a safe single path component: the
/// `slug_for` output charset (`[a-z0-9_-]`), non-empty and bounded.
fn valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 255
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Atomically writes `state.json` (tmp file + rename).
///
/// # Errors
///
/// I/O or serialization failures.
pub fn save_state(project: &Project, state: &WorkspaceState) -> Result<()> {
    let path = project.state_file();
    let json = serde_json::to_vec_pretty(state)
        .map_err(|err| AppError::env(format!("cannot serialize state.json: {err}")))?;
    atomic_write(&path, &json, false)
}

/// Loads `bridge.json`; `None` when absent or malformed.
#[must_use]
pub fn load_bridge(project: &Project) -> Option<BridgeInfo> {
    let text = fs::read_to_string(project.bridge_file()).ok()?;
    let info: BridgeInfo = crate::json::from_str(&text).ok()?;
    (info.port != 0 && !info.service_token.is_empty()).then_some(info)
}

/// Atomically writes `bridge.json` with mode 0600.
///
/// # Errors
///
/// I/O or serialization failures.
pub fn save_bridge(project: &Project, info: &BridgeInfo) -> Result<()> {
    let path = project.bridge_file();
    let json = serde_json::to_vec_pretty(info)
        .map_err(|err| AppError::env(format!("cannot serialize bridge.json: {err}")))?;
    atomic_write(&path, &json, true)
}

/// Derives the problem slug for a task screen name:
/// `abc351_a` → `a`, `ahc001` → `ahc001`. Port of the v0.5 rule.
#[must_use]
pub fn slug_for(task: &str) -> String {
    let candidate = task.rsplit('_').next().unwrap_or(task);
    let cleaned: String = candidate
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('-');
    if cleaned.is_empty() {
        "problem".to_owned()
    } else {
        cleaned.to_owned()
    }
}

/// Allocates a free slug for `(contest, task)`: the base slug, or
/// `base-2`, `base-3`, … when the slug is taken by a different
/// problem. Re-joining the same problem reuses its slug.
#[must_use]
pub fn allocate_slug(state: &WorkspaceState, contest: &str, task: &str) -> String {
    let base = slug_for(task);
    match state.problems.get(&base) {
        None => return base,
        Some(entry) if entry.contest == contest && entry.task == task => return base,
        Some(_) => {}
    }
    for n in 2.. {
        let candidate = format!("{base}-{n}");
        match state.problems.get(&candidate) {
            None => return candidate,
            Some(entry) if entry.contest == contest && entry.task == task => {
                return candidate;
            }
            Some(_) => {}
        }
    }
    unreachable!()
}

/// Resolves a user-facing problem selector to `(slug, entry)`.
///
/// Matching is tiered: an exact slug or task id always wins; the
/// task's trailing label (`abc351_a` → `a`) is only consulted when
/// nothing else matches, and multiple label hits are an ambiguity
/// error — contests reuse the same letters, so a silent first match
/// could point `ac submit` at the wrong problem.
pub fn resolve_problem<'a>(
    state: &'a WorkspaceState,
    selector: &str,
) -> Result<(&'a str, &'a ProblemEntry)> {
    let needle = selector.trim().to_ascii_lowercase();
    if let Some((slug, entry)) = state
        .problems
        .iter()
        .find(|(slug, _)| slug.eq_ignore_ascii_case(&needle))
    {
        return Ok((slug.as_str(), entry));
    }
    if let Some((slug, entry)) = state
        .problems
        .iter()
        .find(|(_, entry)| entry.task.eq_ignore_ascii_case(&needle))
    {
        return Ok((slug.as_str(), entry));
    }
    let matches: Vec<(&String, &ProblemEntry)> = state
        .problems
        .iter()
        .filter(|(_, entry)| {
            entry
                .task
                .rsplit('_')
                .next()
                .unwrap_or(&entry.task)
                .eq_ignore_ascii_case(&needle)
        })
        .collect();
    match matches.as_slice() {
        [] => Err(AppError::usage(format!(
            "no joined problem matches `{selector}`"
        ))),
        [(slug, entry)] => Ok((slug.as_str(), entry)),
        _ => {
            let candidates = matches
                .iter()
                .take(5)
                .map(|(slug, entry)| format!("{slug} ({})", entry.task))
                .collect::<Vec<_>>()
                .join(", ");
            Err(AppError::usage(format!(
                "ambiguous selector `{selector}`; matches {candidates} — use a full slug or task id"
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_project() -> (tempfile::TempDir, Project) {
        let dir = tempfile::tempdir().expect("tempdir");
        let ac_dir = dir.path().join(".ac");
        fs::create_dir_all(&ac_dir).expect("mkdir .ac");
        let root = dir.path().to_path_buf();
        (dir, Project { root, ac_dir })
    }

    #[test]
    fn state_roundtrip() {
        let (_dir, project) = temp_project();
        let mut state = WorkspaceState::default();
        state.problems.insert(
            "a".to_owned(),
            ProblemEntry {
                contest: "abc351".to_owned(),
                task: "abc351_a".to_owned(),
                url: "https://atcoder.jp/contests/abc351/tasks/abc351_a".to_owned(),
                slug: "a".to_owned(),
            },
        );
        save_state(&project, &state).expect("save");
        let loaded = load_state(&project).expect("load");
        assert_eq!(loaded.problems.len(), 1);
        assert_eq!(loaded.problems["a"].task, "abc351_a");
    }

    #[test]
    fn load_state_drops_unsafe_or_mismatched_slugs() {
        let (_dir, project) = temp_project();
        let entry = |slug: &str| {
            serde_json::json!({
                "contest": "abc351",
                "task": "abc351_a",
                "url": "https://atcoder.jp/contests/abc351/tasks/abc351_a",
                "slug": slug,
            })
        };
        let json = serde_json::json!({
            "problems": {
                "good": entry("good"),
                "../escape": entry("../escape"),
                "has space": entry("has space"),
                "UPPER": entry("UPPER"),
                "mismatch": entry("other"),
            }
        });
        fs::write(project.state_file(), serde_json::to_vec(&json).unwrap()).expect("write");
        let loaded = load_state(&project).expect("load");
        assert_eq!(loaded.problems.len(), 1);
        assert!(loaded.problems.contains_key("good"));
    }

    #[test]
    fn bridge_info_roundtrip() {
        let (_dir, project) = temp_project();
        let info = BridgeInfo {
            port: 41000,
            service_token: "tok".to_owned(),
        };
        save_bridge(&project, &info).expect("save bridge");
        let loaded = load_bridge(&project).expect("load bridge");
        assert_eq!(loaded.port, 41000);
        assert_eq!(loaded.service_token, "tok");
    }

    #[test]
    fn slug_allocation_dedupes() {
        let state = WorkspaceState::default();
        assert_eq!(allocate_slug(&state, "abc351", "abc351_a"), "a");
        let mut state = state;
        state.problems.insert(
            "a".to_owned(),
            ProblemEntry {
                contest: "abc351".to_owned(),
                task: "abc351_a".to_owned(),
                url: String::new(),
                slug: "a".to_owned(),
            },
        );
        // Same problem reuses the slug; a different task gets -2.
        assert_eq!(allocate_slug(&state, "abc351", "abc351_a"), "a");
        assert_eq!(allocate_slug(&state, "abc351", "abc351_b"), "b");
        state.problems.insert(
            "b".to_owned(),
            ProblemEntry {
                contest: "other".to_owned(),
                task: "x_b".to_owned(),
                url: String::new(),
                slug: "b".to_owned(),
            },
        );
        assert_eq!(allocate_slug(&state, "abc351", "abc351_b"), "b-2");
    }

    #[test]
    fn resolve_problem_by_label() {
        let mut state = WorkspaceState::default();
        state.problems.insert(
            "a".to_owned(),
            ProblemEntry {
                contest: "abc351".to_owned(),
                task: "abc351_a".to_owned(),
                url: String::new(),
                slug: "a".to_owned(),
            },
        );
        assert!(resolve_problem(&state, "a").is_ok());
        assert!(resolve_problem(&state, "abc351_a").is_ok());
        assert!(resolve_problem(&state, "zzz").is_err());
    }

    #[test]
    fn resolve_problem_rejects_ambiguous_label() {
        let mut state = WorkspaceState::default();
        for (slug, task) in [("a-2", "abc352_a"), ("a-3", "ahc075_a")] {
            state.problems.insert(
                slug.to_owned(),
                ProblemEntry {
                    contest: task.split('_').next().unwrap_or(task).to_owned(),
                    task: task.to_owned(),
                    url: String::new(),
                    slug: slug.to_owned(),
                },
            );
        }
        let err = resolve_problem(&state, "a").expect_err("ambiguous label");
        assert!(err.to_string().contains("ambiguous selector `a`"));
        assert!(err.to_string().contains("a-2 (abc352_a)"));
        // Exact task id still resolves unambiguously.
        assert_eq!(
            resolve_problem(&state, "ahc075_a").expect("task id").0,
            "a-3"
        );
    }
}
