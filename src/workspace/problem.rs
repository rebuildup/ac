//! Problem identity and on-disk reference: `problem.json` metadata
//! plus the `src/<label>.rs` + `cases/<label>/` paths derived from
//! the owning contest package (design doc §5.1, §5.3).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};
use crate::workspace::is_safe_component;

/// `cases/<label>/problem.json`: the problem's portable official
/// identity and constraints (design doc §5.1). Written by `atc join`,
/// refreshed by `atc get`; never required to build or run the package.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProblemInfo {
    /// Official `AtCoder` contest id.
    pub contest: String,
    /// Official task screen name (`abc350_a`).
    pub task: String,
    /// Canonical statement URL.
    pub url: String,
    /// Execution time limit text (e.g. `2000 ms`), when parsed.
    #[serde(default)]
    pub time_limit: Option<String>,
    /// Memory limit text, when parsed.
    #[serde(default)]
    pub memory_limit: Option<String>,
    /// Point score from the statement, when scored.
    #[serde(default)]
    pub score: Option<i64>,
    /// Number of materialized sample cases.
    #[serde(default)]
    pub samples: usize,
}

impl ProblemInfo {
    /// Validates the persisted official identity: `contest`/`task`
    /// must be safe single path components and `url` must equal the
    /// canonical URL derived from them. A `problem.json` that fails
    /// validation never becomes a [`ProblemRef`], so result files,
    /// manifests, and submit locks can never be steered outside the
    /// workspace by tampered metadata.
    ///
    /// # Errors
    ///
    /// [`AppError::usage`] naming the offending field.
    pub fn validate(&self) -> Result<()> {
        for (name, value) in [("contest", &self.contest), ("task", &self.task)] {
            if !is_safe_component(value) {
                return Err(AppError::usage(format!(
                    "problem.json {name} `{value}` is not a safe path component"
                )));
            }
        }
        let canonical = canonical_problem_url(&self.contest, &self.task);
        if self.url != canonical {
            return Err(AppError::usage(format!(
                "problem.json url `{}` is not the canonical {canonical}",
                self.url
            )));
        }
        Ok(())
    }
}

/// Canonical `AtCoder` statement URL for an official `(contest,
/// task)` pair — the single derivation point for `problem.json`'s
/// `url` field.
#[must_use]
pub fn canonical_problem_url(contest: &str, task: &str) -> String {
    format!("https://atcoder.jp/contests/{contest}/tasks/{task}")
}

/// A joined problem discovered on disk: `cases/<label>/` inside its
/// contest package plus the `src/<label>.rs` solution source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProblemRef {
    /// Contest package directory (`<root>/<contest>` or the
    /// standalone root) that owns this problem.
    pub package: PathBuf,
    /// Directory label (normalized official identifier) shared by
    /// `cases/<label>/` and `src/<label>.rs`.
    pub label: String,
    /// Official identity and constraints from `problem.json`.
    pub info: ProblemInfo,
}

impl ProblemRef {
    /// Official contest id.
    #[must_use]
    pub fn contest(&self) -> &str {
        &self.info.contest
    }

    /// Official task screen name.
    #[must_use]
    pub fn task(&self) -> &str {
        &self.info.task
    }

    /// Canonical identity key `contest/task`: collision-free across
    /// contests and the key `.atc/results/`, activities, and caches
    /// use for this problem (design doc §5.4).
    #[must_use]
    pub fn key(&self) -> String {
        format!("{}/{}", self.info.contest, self.info.task)
    }

    /// Canonical statement URL.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.info.url
    }

    /// `<contest>/<label>` display form, unambiguous across contests.
    #[must_use]
    pub fn display(&self) -> String {
        format!("{}/{}", self.info.contest, self.label)
    }

    /// `src/<label>.rs` — the Cargo bin source for this problem.
    #[must_use]
    pub fn source_path(&self) -> PathBuf {
        self.package.join("src").join(format!("{}.rs", self.label))
    }

    /// `src/<label>.rs` display form relative to the package
    /// directory, for UI hints (`abc351/src/a.rs`).
    #[must_use]
    pub fn source_display(&self) -> String {
        let package = self.package.file_name().map_or_else(
            || self.package.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        format!("{package}/src/{}.rs", self.label)
    }

    /// `cases/<label>/` — sample and user case files.
    #[must_use]
    pub fn cases_dir(&self) -> PathBuf {
        self.package.join("cases").join(&self.label)
    }

    /// Verifies the problem's on-disk boundary before atc *uses* it:
    /// no symlink/junction may sit on the package, manifest, `cases/`
    /// tree, `problem.json`, any case file, `src/` tree, or
    /// `src/<label>.rs`. Commands that submit or execute the
    /// solution call this first so a planted link cannot route an
    /// unrelated outside file into a POST body or a `cargo` build
    /// (design doc §5.6).
    ///
    /// # Errors
    ///
    /// [`AppError::usage`] naming the first linked component.
    pub fn verify_files(&self) -> Result<()> {
        use super::boundary::reject_linked_components;
        let package = &self.package;
        reject_linked_components(package, package)?;
        let manifest = package.join("Cargo.toml");
        if manifest.symlink_metadata().is_ok() {
            reject_linked_components(package, &manifest)?;
        }
        let case_dir = self.cases_dir();
        reject_linked_components(package, &case_dir.join("problem.json"))?;
        if let Ok(entries) = std::fs::read_dir(&case_dir) {
            for entry in entries.flatten() {
                reject_linked_components(package, &entry.path())?;
            }
        }
        let source = self.source_path();
        reject_linked_components(package, &source)?;
        Ok(())
    }
}
