//! `.ac/config.json`: project-local settings shared by the CLI and
//! the TUI Settings overlay.
//!
//! The file is intentionally NOT gitignored (team/workspace settings
//! persist), unlike `activities/`, `results/`, and `credentials/`.
//! Missing files or missing keys fall back to [`Config::default`];
//! writes are atomic temp-file + rename.

use std::fs;

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};
use crate::state::{WorkspaceRoot, atomic_write};

/// Build/test language pattern used when neither CLI flag nor TUI
/// picker overrides it.
pub(crate) const DEFAULT_LANGUAGE: &str = "rust";

/// `.ac/config.json` content. Every field has a serde default so a
/// partial file still loads.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Language pattern for `submit` (matched against the submit form).
    pub language: String,
    /// Cargo build profile for `test`: `debug` (dev) or `release`.
    pub build_profile: String,
    /// Concurrent sample-case executions for `test`.
    pub test_parallelism: usize,
    /// Multiplier applied to the per-case timeout.
    pub timeout_scale: f64,
    /// Dashboard auto-follows the newest save/activity slug.
    pub auto_follow: bool,
    /// Saving `src/bin/<slug>.rs` debounces into an automatic `test`.
    pub auto_test_on_save: bool,
    /// `submit` warns when the latest local test run did not pass.
    pub submit_require_pass: bool,
    /// TUI theme name (`dark` / `high_contrast` / `minimal`).
    pub theme: String,
    /// TUI density override (`auto` / `compact` / `wide`).
    pub density: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            language: DEFAULT_LANGUAGE.to_owned(),
            build_profile: "debug".to_owned(),
            test_parallelism: 4,
            timeout_scale: 1.0,
            auto_follow: true,
            auto_test_on_save: false,
            submit_require_pass: true,
            theme: "dark".to_owned(),
            density: "auto".to_owned(),
        }
    }
}

/// Loads `.ac/config.json`; missing or malformed files yield defaults.
#[must_use]
pub fn load_config(project: &WorkspaceRoot) -> Config {
    let Ok(text) = fs::read_to_string(project.config_file()) else {
        return Config::default();
    };
    crate::json::from_str(&text).unwrap_or_default()
}

/// Atomically persists `config` to `.ac/config.json`.
///
/// # Errors
///
/// Serialization or filesystem failures.
pub fn save_config(project: &WorkspaceRoot, config: &Config) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(config)
        .map_err(|e| AppError::env(format!("cannot serialize config.json: {e}")))?;
    project.check_state_path(&project.config_file())?;
    atomic_write(&project.config_file(), &bytes, false)
}

/// Cargo profile flag value for `build_profile` (`debug`→`dev`).
#[must_use]
pub fn cargo_profile(build_profile: &str) -> &str {
    match build_profile {
        "release" => "release",
        _ => "dev",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_project() -> (tempfile::TempDir, WorkspaceRoot) {
        let dir = tempfile::tempdir().expect("tempdir");
        let ac_dir = dir.path().join(".ac");
        fs::create_dir_all(&ac_dir).expect("mkdir .ac");
        (
            dir,
            WorkspaceRoot {
                root: PathBuf::from("."),
                ac_dir,
            },
        )
    }

    #[test]
    fn missing_config_yields_defaults() {
        let (_dir, project) = temp_project();
        let config = load_config(&project);
        assert_eq!(config, Config::default());
        assert_eq!(config.language, "rust");
        assert_eq!(config.test_parallelism, 4);
        assert!(config.auto_follow);
        assert!(!config.auto_test_on_save);
    }

    #[test]
    fn config_roundtrip_and_partial_load() {
        let (_dir, project) = temp_project();
        let config = Config {
            theme: "high_contrast".to_owned(),
            test_parallelism: 8,
            timeout_scale: 2.0,
            ..Config::default()
        };
        save_config(&project, &config).expect("save");
        let loaded = load_config(&project);
        assert_eq!(loaded, config);
        // Partial file: only overridden keys, rest default.
        fs::write(
            project.config_file(),
            r#"{"theme":"minimal","auto_test_on_save":true}"#,
        )
        .expect("write partial");
        let partial = load_config(&project);
        assert_eq!(partial.theme, "minimal");
        assert!(partial.auto_test_on_save);
        assert_eq!(partial.test_parallelism, 4);
        assert_eq!(partial.language, "rust");
    }

    #[test]
    fn malformed_config_yields_defaults() {
        let (_dir, project) = temp_project();
        fs::write(project.config_file(), "{not json").expect("write");
        assert_eq!(load_config(&project), Config::default());
    }
}
