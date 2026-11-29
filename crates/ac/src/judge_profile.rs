//! Judge Profile loading (issue #25, C-05).
//!
//! The official judge contract is a CI-generated, versioned artifact —
//! schema `judge-profile/v1` (`docs/spikes/13-judge-profile.schema.json`).
//! No published profile exists yet, so this module is the consumption
//! seam: it parses the documented fields a local runner needs, records
//! which profile was used in every report, and falls back to a builtin
//! `local` profile that only admits workspace-cargo execution.
//!
//! Profile values are data, never scraped at runtime: the client reads a
//! verified JSON file and nothing else (spike #13 §3).

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Schema version this loader accepts.
pub const SCHEMA_VERSION: &str = "judge-profile/v1";

/// Identifier of the builtin fallback profile. It carries no languages:
/// selecting it means "no official profile available; workspace builds
/// only" and is always reported as such in run results.
pub const BUILTIN_PROFILE_ID: &str = "ac-local/default";

/// Where the active profile came from. Serialized into run reports so a
/// local pass can always be traced to the contract it ran under.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(into = "String")]
pub enum ProfileOrigin {
    /// No profile file found; the builtin local contract is in effect.
    Builtin,
    /// Loaded from an explicit or data-dir profile file.
    File {
        /// Path that was read.
        path: PathBuf,
    },
}

impl From<ProfileOrigin> for String {
    fn from(origin: ProfileOrigin) -> Self {
        origin.to_string()
    }
}

impl fmt::Display for ProfileOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Builtin => f.write_str("builtin"),
            Self::File { path } => write!(f, "{}", path.display()),
        }
    }
}

/// The loaded profile plus its origin.
#[derive(Clone, Debug)]
pub struct ResolvedProfile {
    /// Parsed profile.
    pub profile: JudgeProfile,
    /// Where it came from.
    pub origin: ProfileOrigin,
}

/// A `judge-profile/v1` document, reduced to the fields the runner uses.
/// Unknown fields are ignored so newer profiles stay loadable; required
/// contract fields surface as [`ProfileError::Invalid`].
#[derive(Clone, Debug)]
pub struct JudgeProfile {
    /// `profile.id` — the immutable snapshot identifier.
    pub id: String,
    /// `profile.judge_update` label (e.g. `2025-10`).
    pub judge_update: String,
    /// `environment.default_env` applied to compile/run jobs.
    pub default_env: BTreeMap<String, String>,
    /// Language entries in official-list order.
    pub languages: Vec<LanguageProfile>,
}

/// One language's compile/run contract.
#[derive(Clone, Debug)]
pub struct LanguageProfile {
    /// Stable internal key (e.g. `rust-rustc-1.89.0`).
    pub key: String,
    /// Official display name.
    pub display_name: String,
    /// Bash compile script, when compilation is required.
    pub compile_script: Option<String>,
    /// `/judge`-relative object path whose existence marks compile success.
    pub compile_object: Option<String>,
    /// Whether the compile step is mandatory.
    pub compile_required: bool,
    /// Direct-exec argv (no shell); may contain `{memory:*}` placeholders.
    pub run_argv: Vec<String>,
    /// Extra run-time environment (placeholders allowed).
    pub run_env: BTreeMap<String, String>,
}

/// Errors from profile loading and language selection.
#[derive(Debug)]
pub enum ProfileError {
    /// Filesystem or JSON failure.
    Io(std::io::Error),
    /// The document is not a usable `judge-profile/v1`.
    Invalid(String),
    /// `--language` named a key the profile does not contain.
    UnknownLanguage(String),
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "{err}"),
            Self::Invalid(msg) | Self::UnknownLanguage(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ProfileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ProfileError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

#[derive(Deserialize)]
struct RawProfile {
    schema_version: String,
    profile: RawProfileMeta,
    #[serde(default)]
    environment: RawEnvironment,
    #[serde(default)]
    languages: Vec<RawLanguage>,
}

#[derive(Deserialize, Default)]
struct RawEnvironment {
    #[serde(default)]
    default_env: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct RawProfileMeta {
    id: String,
    judge_update: String,
}

#[derive(Deserialize)]
struct RawLanguage {
    key: String,
    display_name: String,
    #[serde(default)]
    compile: RawCompile,
    run: RawRun,
}

#[derive(Deserialize, Default)]
struct RawCompile {
    #[serde(default)]
    script: Option<String>,
    #[serde(default)]
    object: Option<String>,
    #[serde(default)]
    required: bool,
}

#[derive(Deserialize)]
struct RawRun {
    argv: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

impl JudgeProfile {
    /// The builtin fallback: no languages, `ac-local/default` identity.
    /// Used when no profile file exists; run reports always show
    /// `origin: builtin` so results are never mistaken for judge-verified.
    #[must_use]
    pub fn builtin() -> Self {
        Self {
            id: BUILTIN_PROFILE_ID.to_owned(),
            judge_update: "local".to_owned(),
            default_env: BTreeMap::new(),
            languages: Vec::new(),
        }
    }

    /// Loads and validates a `judge-profile/v1` JSON document.
    ///
    /// # Errors
    ///
    /// [`ProfileError::Io`] on read failure; [`ProfileError::Invalid`]
    /// when `schema_version` is wrong or a language lacks a runnable
    /// `run.argv`.
    pub fn load(path: &Path) -> Result<Self, ProfileError> {
        let text = std::fs::read_to_string(path)?;
        let raw: RawProfile = serde_json::from_str(&text)
            .map_err(|err| ProfileError::Invalid(format!("{}: {err}", path.display())))?;
        Self::from_raw(raw)
    }

    fn from_raw(raw: RawProfile) -> Result<Self, ProfileError> {
        if raw.schema_version != SCHEMA_VERSION {
            return Err(ProfileError::Invalid(format!(
                "unsupported schema_version `{}` (expected `{SCHEMA_VERSION}`)",
                raw.schema_version
            )));
        }
        let mut languages = Vec::with_capacity(raw.languages.len());
        for lang in raw.languages {
            if lang.run.argv.is_empty() {
                return Err(ProfileError::Invalid(format!(
                    "language `{}` has an empty run.argv",
                    lang.key
                )));
            }
            languages.push(LanguageProfile {
                key: lang.key,
                display_name: lang.display_name,
                compile_script: lang.compile.script,
                compile_object: lang.compile.object,
                compile_required: lang.compile.required,
                run_argv: lang.run.argv,
                run_env: lang.run.env,
            });
        }
        Ok(Self {
            id: raw.profile.id,
            judge_update: raw.profile.judge_update,
            default_env: raw.environment.default_env,
            languages,
        })
    }

    /// Finds a language by `key` or `display_name`.
    ///
    /// # Errors
    ///
    /// [`ProfileError::UnknownLanguage`] when nothing matches.
    pub fn language(&self, selector: &str) -> Result<&LanguageProfile, ProfileError> {
        self.languages
            .iter()
            .find(|lang| lang.key == selector || lang.display_name == selector)
            .ok_or_else(|| {
                ProfileError::UnknownLanguage(format!(
                    "judge profile `{}` has no language `{selector}`",
                    self.id
                ))
            })
    }
}

/// Resolves the active profile: explicit path → `<data_dir>/judge-profile.json`
/// → builtin. A present-but-invalid explicit/default file is an error;
/// only absence falls back.
///
/// # Errors
///
/// [`ProfileError`] when a candidate file exists but fails to load.
pub fn resolve_profile(
    requested: Option<&Path>,
    data_dir: Option<&Path>,
) -> Result<ResolvedProfile, ProfileError> {
    if let Some(path) = requested {
        return Ok(ResolvedProfile {
            profile: JudgeProfile::load(path)?,
            origin: ProfileOrigin::File {
                path: path.to_path_buf(),
            },
        });
    }
    if let Some(dir) = data_dir {
        let candidate = dir.join("judge-profile.json");
        if candidate.is_file() {
            return Ok(ResolvedProfile {
                profile: JudgeProfile::load(&candidate)?,
                origin: ProfileOrigin::File { path: candidate },
            });
        }
    }
    Ok(ResolvedProfile {
        profile: JudgeProfile::builtin(),
        origin: ProfileOrigin::Builtin,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "schema_version": "judge-profile/v1",
        "profile": {"id": "atcoder-2025-10/x/abc", "judge_update": "2025-10",
                    "generated_at": "2026-01-01T00:00:00Z",
                    "generator": {"name": "t", "version": "0"}},
        "sources": [],
        "environment": {},
        "languages": [{
            "key": "rust", "display_name": "Rust", "language": "Rust",
            "implementation": {"name": "rustc", "version": "1.89.0"},
            "edition": "2024", "atcoder_language_id": null,
            "filename": "src/main.rs",
            "compile": {"script": "rustc main.rs", "object": "main", "required": true},
            "run": {"argv": ["./main", "{memory:mb}"], "env": {"X": "1"}},
            "install": {"script_name": "x.toml",
                        "url": "https://example.com/x.toml",
                        "media_type": "application/toml",
                        "sha256": "0000000000000000000000000000000000000000000000000000000000000000"},
            "dependencies": []
        }],
        "unknowns": []
    }"#;

    #[test]
    fn loads_language_contract() {
        let tmp = tempfile::tempdir().expect("tmp");
        let path = tmp.path().join("profile.json");
        std::fs::write(&path, SAMPLE).expect("write");
        let profile = JudgeProfile::load(&path).expect("load");
        assert_eq!(profile.id, "atcoder-2025-10/x/abc");
        let lang = profile.language("rust").expect("rust");
        assert_eq!(lang.run_argv, vec!["./main", "{memory:mb}"]);
        assert_eq!(lang.run_env.get("X").map(String::as_str), Some("1"));
        assert_eq!(profile.language("Rust").expect("by display").key, "rust");
        assert!(matches!(
            profile.language("nope"),
            Err(ProfileError::UnknownLanguage(_))
        ));
    }

    #[test]
    fn rejects_wrong_schema_version() {
        let tmp = tempfile::tempdir().expect("tmp");
        let path = tmp.path().join("profile.json");
        std::fs::write(
            &path,
            SAMPLE.replace("judge-profile/v1", "judge-profile/v2"),
        )
        .expect("write");
        assert!(matches!(
            JudgeProfile::load(&path),
            Err(ProfileError::Invalid(_))
        ));
    }

    #[test]
    fn resolve_falls_back_to_builtin() {
        let tmp = tempfile::tempdir().expect("tmp");
        let resolved = resolve_profile(None, Some(tmp.path())).expect("resolve");
        assert_eq!(resolved.profile.id, BUILTIN_PROFILE_ID);
        assert_eq!(resolved.origin, ProfileOrigin::Builtin);
        assert!(resolved.profile.languages.is_empty());
    }

    #[test]
    fn resolve_prefers_data_dir_profile() {
        let tmp = tempfile::tempdir().expect("tmp");
        std::fs::write(tmp.path().join("judge-profile.json"), SAMPLE).expect("write");
        let resolved = resolve_profile(None, Some(tmp.path())).expect("resolve");
        assert_eq!(resolved.profile.id, "atcoder-2025-10/x/abc");
        assert!(matches!(resolved.origin, ProfileOrigin::File { .. }));
    }
}
