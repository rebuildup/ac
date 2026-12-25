//! Local `atc` state under `.atc/` (design doc §5.4).
//!
//! `.atc/` belongs to the atc root — a user-owned collection directory
//! or a standalone contest project — and holds only auxiliary state:
//! settings, the loopback bridge coordinates, the `AtCoder` session
//! credential, activities, per-problem results, submit locks, and
//! caches. Contest projects and problem directories are the source
//! of truth for code, cases, and identity; nothing here is required
//! to build or run them.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

mod atomic;
mod credentials;
mod lock;

use crate::error::{AppError, Result};
pub(crate) use atomic::atomic_write;
pub(crate) use credentials::{
    CredentialBase, clear_session_for_generation, load_session_info, rotate_session,
    save_session_handle_for_generation,
};
pub use credentials::{clear_session, load_session, load_session_handle, save_new_session};
pub(crate) use lock::{FileLock, acquire_file_lock, lock_state, lock_submit};

/// Name of the per-root state directory.
pub const ATC_DIR_NAME: &str = ".atc";

/// Persisted loopback bridge coordinates (`bridge.json`, 0600).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BridgeInfo {
    /// Loopback port the bridge listens on.
    pub port: u16,
    /// Service token required on the bridge's `/auth/*` endpoints.
    pub service_token: String,
    /// Read-only token accepted on `GET /state` (and rejected
    /// everywhere else). Empty only in `bridge.json` files written
    /// before scoped tokens existed; [`crate::bridge::Bridge::start`]
    /// fills it on the next start.
    #[serde(default)]
    pub state_token: String,
}

/// An atc root located on disk: the directory owning `.atc/`.
///
/// The root is either a collection directory (contest projects are
/// its children) or a standalone contest project (it is itself a
/// contest package). Which scope applies is decided by
/// [`crate::workspace::resolve_scope`], not by this type.
#[derive(Clone, Debug)]
pub struct WorkspaceRoot {
    /// Absolute root path (contains `.atc/`).
    pub root: PathBuf,
    /// `<root>/.atc`.
    pub atc_dir: PathBuf,
}

impl WorkspaceRoot {
    /// `.atc/` directory path.
    #[must_use]
    pub fn atc_dir(&self) -> &Path {
        &self.atc_dir
    }

    /// `bridge.json` path.
    #[must_use]
    pub fn bridge_file(&self) -> PathBuf {
        self.atc_dir.join("bridge.json")
    }

    /// `config.json` path (root-local settings; NOT gitignored).
    #[must_use]
    pub fn config_file(&self) -> PathBuf {
        self.atc_dir.join("config.json")
    }

    /// `credentials/` directory.
    #[must_use]
    pub fn credentials_dir(&self) -> PathBuf {
        self.atc_dir.join("credentials")
    }

    /// Session credential file inside `credentials/`.
    #[must_use]
    pub fn session_file(&self) -> PathBuf {
        self.credentials_dir().join("session.json")
    }

    /// `activities/` directory: one `<pid>-<seq>.json` per running job.
    #[must_use]
    pub fn activities_dir(&self) -> PathBuf {
        self.atc_dir.join("activities")
    }

    /// `activities/<pid>-<seq>.json` path for one command job.
    #[must_use]
    pub fn activity_file(&self, pid: u32, seq: u64) -> PathBuf {
        self.activities_dir().join(format!("{pid}-{seq}.json"))
    }

    /// `results/` directory holding per-problem test/submit results.
    #[must_use]
    pub fn results_dir(&self) -> PathBuf {
        self.atc_dir.join("results")
    }

    /// `results/<contest>/<task>.json` path for one problem. Both
    /// components must already be safe single path components —
    /// callers validate official ids before deriving paths.
    #[must_use]
    pub fn result_file(&self, contest: &str, task: &str) -> PathBuf {
        self.results_dir()
            .join(contest)
            .join(format!("{task}.json"))
    }

    /// Verifies `path` — which must live under this root — does not
    /// traverse a symlink/junction at or below the root. Every `.atc/`
    /// write and delete goes through this check first so a planted
    /// link can never redirect runtime state outside the workspace
    /// (design doc §5.6).
    ///
    /// # Errors
    ///
    /// [`AppError::usage`] naming the first linked component.
    pub(crate) fn check_state_path(&self, path: &Path) -> Result<()> {
        crate::workspace::boundary::reject_symlinked_components(&self.root, path)
    }
}

/// Loads `bridge.json`; `None` when absent or malformed.
#[must_use]
pub fn load_bridge(root: &WorkspaceRoot) -> Option<BridgeInfo> {
    let text = fs::read_to_string(root.bridge_file()).ok()?;
    let info: BridgeInfo = crate::json::from_str(&text).ok()?;
    (info.port != 0 && !info.service_token.is_empty()).then_some(info)
}

/// Atomically writes `bridge.json` with mode 0600.
///
/// # Errors
///
/// I/O or serialization failures.
pub fn save_bridge(root: &WorkspaceRoot, info: &BridgeInfo) -> Result<()> {
    let path = root.bridge_file();
    root.check_state_path(&path)?;
    let json = serde_json::to_vec_pretty(info)
        .map_err(|err| AppError::env(format!("cannot serialize bridge.json: {err}")))?;
    atomic_write(&path, &json, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn temp_root() -> (tempfile::TempDir, WorkspaceRoot) {
        let dir = tempfile::tempdir().expect("tempdir");
        let atc_dir = dir.path().join(".atc");
        fs::create_dir_all(&atc_dir).expect("mkdir .atc");
        let root = dir.path().to_path_buf();
        (dir, WorkspaceRoot { root, atc_dir })
    }

    #[test]
    fn bridge_info_roundtrip() {
        let (_dir, root) = temp_root();
        let info = BridgeInfo {
            port: 41000,
            service_token: "tok".to_owned(),
            state_token: "state-tok".to_owned(),
        };
        save_bridge(&root, &info).expect("save bridge");
        let loaded = load_bridge(&root).expect("load bridge");
        assert_eq!(loaded.port, 41000);
        assert_eq!(loaded.service_token, "tok");
        assert_eq!(loaded.state_token, "state-tok");

        // `bridge.json` files written before scoped tokens have no
        // `state_token` key — they must still load.
        std::fs::write(
            root.bridge_file(),
            r#"{"port":41001,"service_token":"old"}"#,
        )
        .expect("write legacy bridge.json");
        let legacy = load_bridge(&root).expect("load legacy bridge");
        assert_eq!(legacy.state_token, "");
    }

    #[test]
    fn result_file_nests_by_contest_and_task() {
        let (_dir, root) = temp_root();
        let path = root.result_file("abc350", "abc350_a");
        assert!(path.ends_with("results/abc350/abc350_a.json"));
        assert_ne!(
            path,
            root.result_file("abc351", "abc351_a"),
            "same label in different contests must not collide"
        );
    }
}
