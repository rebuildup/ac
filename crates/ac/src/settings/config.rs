//! Project and work-unit settings for local-first execution.
//!
//! Settings are partial by design. Values are resolved independently in
//! builtin → project → unit → CLI order, and every selected value retains
//! its source so reports can explain the effective contract.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::submit_policy::{ArmConfig, RequiredSetKind};
use ac_fit::{FitCategory, FitRequirement, FitRequirements};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Setting<T> {
    pub value: T,
    pub source: SettingSource,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "path", rename_all = "snake_case")]
pub enum SettingSource {
    Builtin,
    Official,
    Project(PathBuf),
    Unit(PathBuf),
    Cli,
}

impl fmt::Display for SettingSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Builtin => f.write_str("builtin"),
            Self::Official => f.write_str("official statement/spec"),
            Self::Project(path) | Self::Unit(path) => write!(f, "{}", path.display()),
            Self::Cli => f.write_str("cli"),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CliSettings {
    pub time_ms: Option<u64>,
    pub memory_bytes: Option<u64>,
    pub language: Option<String>,
    pub profile: Option<PathBuf>,
    pub checker: Option<CheckerKind>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CheckerKind {
    Exact,
    Token,
    Float { epsilon: f64 },
    Program { path: PathBuf, sha256: String },
    Interactor { path: PathBuf, sha256: String },
}

#[derive(Clone, Debug)]
pub struct EffectiveSettings {
    pub display_name: Option<Setting<String>>,
    pub time_ms: Option<Setting<u64>>,
    pub memory_bytes: Option<Setting<u64>>,
    pub problem_kind: Setting<String>,
    pub language: Option<Setting<String>>,
    pub profile: Option<Setting<PathBuf>>,
    pub checker: Setting<CheckerKind>,
    pub auto_test: Setting<bool>,
    pub submit_policy: Setting<String>,
    /// Required-test-set kind for conditional submission (§7.2).
    pub submit_required: Setting<RequiredSetKind>,
    /// Resource-fit requirements for conditional submission (§8);
    /// empty means unconstrained.
    pub submit_fit: Setting<FitRequirements>,
    /// Continuous auto-submit arm parameters (§7.3); disabled by
    /// default.
    pub submit_arm: Setting<ArmConfig>,
}

#[derive(Clone, Debug)]
struct ResolvedLimits {
    time_ms: Option<Setting<u64>>,
    memory_bytes: Option<Setting<u64>>,
}

#[derive(Debug)]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ConfigFile {
    display_name: Option<String>,
    problem: ProblemSettings,
    limits: LimitSettings,
    runner: RunnerSettings,
    checker: CheckerSettings,
    testing: TestingSettings,
    submit: SubmitSettings,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProblemSettings {
    kind: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct LimitSettings {
    time_ms: Option<u64>,
    memory_bytes: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RunnerSettings {
    language: Option<String>,
    profile: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct CheckerSettings {
    kind: Option<String>,
    epsilon: Option<f64>,
    path: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct TestingSettings {
    auto: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SubmitSettings {
    policy: Option<String>,
    /// `comparable` (default) or `all` — the required-test set (§7.2).
    required_cases: Option<String>,
    /// Resource-fit requirements (`any`, `bound`, `measured`,
    /// `estimated`) evaluated against the #502 fit assessment.
    fit: SubmitFitSettings,
    /// Continuous auto-submit arm (§7.3); disabled unless enabled.
    arm: SubmitArmSettings,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SubmitFitSettings {
    time: Option<String>,
    memory: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SubmitArmSettings {
    enabled: Option<bool>,
    duration_secs: Option<u64>,
    max_sends: Option<u32>,
    allow_override: Option<bool>,
    rearm: Option<bool>,
}

impl SubmitSettings {
    /// `submit.fit.<axis>` spelling for `time`/`memory`.
    fn fit_field(&self, axis: &str) -> Option<&str> {
        match axis {
            "time" => self.fit.time.as_deref(),
            "memory" => self.fit.memory.as_deref(),
            _ => None,
        }
    }
}

/// Resolves project and unit configuration. Both files are optional; a
/// malformed present file is an error rather than silently falling back.
pub fn resolve(
    project_root: &Path,
    unit_root: &Path,
    cli: &CliSettings,
) -> Result<EffectiveSettings, ConfigError> {
    let project_path = project_root.join(".ac/project.toml");
    let unit_path = unit_root.join("problem.toml");
    let project = load_optional(&project_path)?;
    let unit = load_optional(&unit_path)?;
    let display_name =
        resolve_display_name(project.as_ref(), unit.as_ref(), &project_path, &unit_path);
    let limits = resolve_limits(
        project.as_ref(),
        unit.as_ref(),
        &project_path,
        &unit_path,
        cli,
    )?;
    let problem_kind =
        resolve_problem_kind(project.as_ref(), unit.as_ref(), &project_path, &unit_path)?;
    let (language, profile) = resolve_runner(
        project.as_ref(),
        unit.as_ref(),
        &project_path,
        &unit_path,
        project_root,
        unit_root,
        cli,
    );
    let checker = resolve_checker(
        project.as_ref(),
        unit.as_ref(),
        &project_path,
        &unit_path,
        project_root,
        unit_root,
        cli,
    )?;
    let policies = resolve_policies(project.as_ref(), unit.as_ref(), &project_path, &unit_path)?;

    Ok(EffectiveSettings {
        display_name,
        time_ms: limits.time_ms,
        memory_bytes: limits.memory_bytes,
        problem_kind,
        language,
        profile,
        checker,
        auto_test: policies.auto_test,
        submit_policy: policies.policy,
        submit_required: policies.required,
        submit_fit: policies.fit,
        submit_arm: policies.arm,
    })
}

fn resolve_display_name(
    project: Option<&ConfigFile>,
    unit: Option<&ConfigFile>,
    project_path: &Path,
    unit_path: &Path,
) -> Option<Setting<String>> {
    resolve_value_opt(
        project.and_then(|c| c.display_name.clone()),
        project_path.to_path_buf(),
        unit.and_then(|c| c.display_name.clone()),
        unit_path.to_path_buf(),
        None,
    )
}

fn resolve_limits(
    project: Option<&ConfigFile>,
    unit: Option<&ConfigFile>,
    project_path: &Path,
    unit_path: &Path,
    cli: &CliSettings,
) -> Result<ResolvedLimits, ConfigError> {
    let time = resolve_setting(
        project.and_then(|c| c.limits.time_ms),
        project_path.to_path_buf(),
        unit.and_then(|c| c.limits.time_ms),
        unit_path.to_path_buf(),
        cli.time_ms,
    );
    if time.as_ref().is_some_and(|setting| setting.value == 0) {
        return Err(ConfigError(
            "limits.time_ms must be greater than zero".to_owned(),
        ));
    }
    let memory = resolve_setting(
        project.and_then(|c| c.limits.memory_bytes),
        project_path.to_path_buf(),
        unit.and_then(|c| c.limits.memory_bytes),
        unit_path.to_path_buf(),
        cli.memory_bytes,
    );
    if memory.as_ref().is_some_and(|setting| setting.value == 0) {
        return Err(ConfigError(
            "limits.memory_bytes must be greater than zero".to_owned(),
        ));
    }
    Ok(ResolvedLimits {
        time_ms: time,
        memory_bytes: memory,
    })
}

fn resolve_problem_kind(
    project: Option<&ConfigFile>,
    unit: Option<&ConfigFile>,
    project_path: &Path,
    unit_path: &Path,
) -> Result<Setting<String>, ConfigError> {
    let kind = resolve_value(
        "batch".to_owned(),
        project.and_then(|c| c.problem.kind.clone()),
        project_path.to_path_buf(),
        unit.and_then(|c| c.problem.kind.clone()),
        unit_path.to_path_buf(),
    );
    if !matches!(kind.value.as_str(), "batch" | "interactive") {
        return Err(ConfigError(format!(
            "problem.kind must be `batch` or `interactive`, got `{}`",
            kind.value
        )));
    }
    Ok(kind)
}

fn resolve_runner(
    project: Option<&ConfigFile>,
    unit: Option<&ConfigFile>,
    project_path: &Path,
    unit_path: &Path,
    project_root: &Path,
    unit_root: &Path,
    cli: &CliSettings,
) -> (Option<Setting<String>>, Option<Setting<PathBuf>>) {
    let language = resolve_value_opt(
        project.and_then(|c| c.runner.language.clone()),
        project_path.to_path_buf(),
        unit.and_then(|c| c.runner.language.clone()),
        unit_path.to_path_buf(),
        cli.language.clone(),
    );
    let project_profile = resolve_profile_path(
        project.and_then(|c| c.runner.profile.as_ref()),
        project_root,
    );
    let unit_profile =
        resolve_profile_path(unit.and_then(|c| c.runner.profile.as_ref()), unit_root);
    let cli_profile = resolve_profile_path(cli.profile.as_ref(), project_root);
    let profile = resolve_value_opt(
        project_profile,
        project_path.to_path_buf(),
        unit_profile,
        unit_path.to_path_buf(),
        cli_profile,
    );
    (language, profile)
}

fn resolve_profile_path(profile: Option<&PathBuf>, base: &Path) -> Option<PathBuf> {
    profile.map(|path| {
        if path.is_absolute() {
            path.clone()
        } else {
            base.join(path)
        }
    })
}

fn resolve_checker(
    project: Option<&ConfigFile>,
    unit: Option<&ConfigFile>,
    project_path: &Path,
    unit_path: &Path,
    project_root: &Path,
    unit_root: &Path,
    cli: &CliSettings,
) -> Result<Setting<CheckerKind>, ConfigError> {
    if let Some(value) = cli.checker.clone() {
        return Ok(Setting {
            value,
            source: SettingSource::Cli,
        });
    }
    if let Some(settings) = unit.filter(|c| c.checker.kind.is_some()) {
        return Ok(Setting {
            value: parse_checker(&settings.checker, unit_path, unit_root, unit_root)?,
            source: SettingSource::Unit(unit_path.to_path_buf()),
        });
    }
    if let Some(settings) = project.filter(|c| c.checker.kind.is_some()) {
        return Ok(Setting {
            value: parse_checker(&settings.checker, project_path, project_root, project_root)?,
            source: SettingSource::Project(project_path.to_path_buf()),
        });
    }
    Ok(Setting {
        value: CheckerKind::Exact,
        source: SettingSource::Builtin,
    })
}

/// Resolved policy-family settings: auto-test toggle plus the whole
/// `submit.*` surface (§7).
struct PolicySettings {
    auto_test: Setting<bool>,
    policy: Setting<String>,
    required: Setting<RequiredSetKind>,
    fit: Setting<FitRequirements>,
    arm: Setting<ArmConfig>,
}

fn resolve_policies(
    project: Option<&ConfigFile>,
    unit: Option<&ConfigFile>,
    project_path: &Path,
    unit_path: &Path,
) -> Result<PolicySettings, ConfigError> {
    let auto_test = resolve_value(
        true,
        project.and_then(|c| c.testing.auto),
        project_path.to_path_buf(),
        unit.and_then(|c| c.testing.auto),
        unit_path.to_path_buf(),
    );
    let submit_policy = resolve_value(
        "test_only".to_owned(),
        project.and_then(|c| c.submit.policy.clone()),
        project_path.to_path_buf(),
        unit.and_then(|c| c.submit.policy.clone()),
        unit_path.to_path_buf(),
    );
    if crate::submit_policy::SubmitPolicy::parse(&submit_policy.value).is_none() {
        return Err(ConfigError(format!(
            "submit.policy must be `test_only`, `conditional`, or `override`, got `{}`",
            submit_policy.value
        )));
    }
    let submit_required = resolve_value(
        RequiredSetKind::Comparable,
        project
            .and_then(|c| c.submit.required_cases.clone())
            .and_then(|value| RequiredSetKind::parse(&value)),
        project_path.to_path_buf(),
        unit.and_then(|c| c.submit.required_cases.clone())
            .and_then(|value| RequiredSetKind::parse(&value)),
        unit_path.to_path_buf(),
    );
    // An unrecognized required_cases spelling must error, not fall
    // back to the default — resolve_value would silently drop it.
    for (config, path) in [(project, project_path), (unit, unit_path)] {
        if let Some(value) = config.and_then(|c| c.submit.required_cases.as_ref()) {
            if RequiredSetKind::parse(value).is_none() {
                return Err(ConfigError(format!(
                    "submit.required_cases must be `comparable` or `all`, got `{value}` in {}",
                    path.display()
                )));
            }
        }
    }
    let fit = resolve_fit(project, unit, project_path, unit_path)?;
    let arm = resolve_arm(project, unit, project_path, unit_path);
    Ok(PolicySettings {
        auto_test,
        policy: submit_policy,
        required: submit_required,
        fit,
        arm,
    })
}

/// Resolves `submit.fit.{time,memory}` independently per resource so a
/// unit can constrain only one axis. Unknown spellings are errors.
fn resolve_fit(
    project: Option<&ConfigFile>,
    unit: Option<&ConfigFile>,
    project_path: &Path,
    unit_path: &Path,
) -> Result<Setting<FitRequirements>, ConfigError> {
    let mut requirements = FitRequirements::default();
    let mut source: Option<SettingSource> = None;
    for (axis, slot) in [
        ("time", &mut requirements.time),
        ("memory", &mut requirements.memory),
    ] {
        let raw = resolve_value_opt(
            project.and_then(|c| c.submit.fit_field(axis).map(str::to_owned)),
            project_path.to_path_buf(),
            unit.and_then(|c| c.submit.fit_field(axis).map(str::to_owned)),
            unit_path.to_path_buf(),
            None,
        );
        let Some(setting) = raw else { continue };
        let requirement = parse_fit_requirement(&setting.value).ok_or_else(|| {
            ConfigError(format!(
                "submit.fit.{axis} must be `any`, `bound`, `measured`, or `estimated`, got `{}`",
                setting.value
            ))
        })?;
        *slot = Some(requirement);
        source = Some(setting.source);
    }
    Ok(match source {
        Some(source) => Setting {
            value: requirements,
            source,
        },
        None => Setting {
            value: requirements,
            source: SettingSource::Builtin,
        },
    })
}

fn parse_fit_requirement(value: &str) -> Option<FitRequirement> {
    Some(match value {
        "any" => FitRequirement::AnyFit,
        "bound" => FitRequirement::Category(FitCategory::FitsBound),
        "measured" => FitRequirement::Category(FitCategory::FitsMeasured),
        "estimated" => FitRequirement::Category(FitCategory::Estimated),
        _ => return None,
    })
}

/// Resolves `submit.arm.*` field-wise (unit overrides project per
/// field) into an [`ArmConfig`]. Validity (enabled ⇒ duration +
/// budget) is checked by the policy gate, not here, so a malformed
/// arm reports `arm_invalid` instead of a config error.
fn resolve_arm(
    project: Option<&ConfigFile>,
    unit: Option<&ConfigFile>,
    project_path: &Path,
    unit_path: &Path,
) -> Setting<ArmConfig> {
    let mut source: Option<SettingSource> = None;
    let pick = |project_value: Option<bool>, unit_value: Option<bool>| -> Option<Setting<bool>> {
        resolve_value_opt(
            project_value,
            project_path.to_path_buf(),
            unit_value,
            unit_path.to_path_buf(),
            None,
        )
    };
    let enabled = pick(
        project.and_then(|c| c.submit.arm.enabled),
        unit.and_then(|c| c.submit.arm.enabled),
    );
    let allow_override = pick(
        project.and_then(|c| c.submit.arm.allow_override),
        unit.and_then(|c| c.submit.arm.allow_override),
    );
    let rearm = pick(
        project.and_then(|c| c.submit.arm.rearm),
        unit.and_then(|c| c.submit.arm.rearm),
    );
    let duration_secs = resolve_value_opt(
        project.and_then(|c| c.submit.arm.duration_secs),
        project_path.to_path_buf(),
        unit.and_then(|c| c.submit.arm.duration_secs),
        unit_path.to_path_buf(),
        None,
    );
    let max_sends = resolve_value_opt(
        project.and_then(|c| c.submit.arm.max_sends),
        project_path.to_path_buf(),
        unit.and_then(|c| c.submit.arm.max_sends),
        unit_path.to_path_buf(),
        None,
    );
    for setting in [
        enabled.as_ref().map(|s| s.source.clone()),
        allow_override.as_ref().map(|s| s.source.clone()),
        rearm.as_ref().map(|s| s.source.clone()),
        duration_secs.as_ref().map(|s| s.source.clone()),
        max_sends.as_ref().map(|s| s.source.clone()),
    ]
    .into_iter()
    .flatten()
    {
        source = Some(setting);
    }
    let config = ArmConfig {
        enabled: enabled.as_ref().is_some_and(|s| s.value),
        duration_secs: duration_secs.map(|s| s.value),
        max_sends: max_sends.map_or_else(|| ArmConfig::default().max_sends, |s| s.value),
        allow_override: allow_override.as_ref().is_some_and(|s| s.value),
        rearm: rearm.as_ref().is_some_and(|s| s.value),
    };
    match source {
        Some(source) => Setting {
            value: config,
            source,
        },
        None => Setting {
            value: ArmConfig::default(),
            source: SettingSource::Builtin,
        },
    }
}

fn load_optional(path: &Path) -> Result<Option<ConfigFile>, ConfigError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(ConfigError(format!(
                "cannot read {}: {err}",
                path.display()
            )));
        }
    };
    toml::from_str(&text)
        .map(Some)
        .map_err(|err| ConfigError(format!("invalid {}: {err}", path.display())))
}

fn resolve_setting<T>(
    project_value: Option<T>,
    project_path: PathBuf,
    unit_value: Option<T>,
    unit_path: PathBuf,
    cli_value: Option<T>,
) -> Option<Setting<T>> {
    if let Some(value) = cli_value {
        Some(Setting {
            value,
            source: SettingSource::Cli,
        })
    } else {
        resolve_value_opt(project_value, project_path, unit_value, unit_path, None)
    }
}

fn resolve_value<T>(
    default: T,
    project_value: Option<T>,
    project_path: PathBuf,
    unit_value: Option<T>,
    unit_path: PathBuf,
) -> Setting<T> {
    resolve_value_opt(project_value, project_path, unit_value, unit_path, None).unwrap_or(Setting {
        value: default,
        source: SettingSource::Builtin,
    })
}

fn resolve_value_opt<T>(
    project_value: Option<T>,
    project_path: PathBuf,
    unit_value: Option<T>,
    unit_path: PathBuf,
    cli_value: Option<T>,
) -> Option<Setting<T>> {
    if let Some(value) = cli_value {
        Some(Setting {
            value,
            source: SettingSource::Cli,
        })
    } else if let Some(value) = unit_value {
        Some(Setting {
            value,
            source: SettingSource::Unit(unit_path),
        })
    } else {
        project_value.map(|value| Setting {
            value,
            source: SettingSource::Project(project_path),
        })
    }
}

fn parse_checker(
    settings: &CheckerSettings,
    config_path: &Path,
    base_root: &Path,
    boundary_root: &Path,
) -> Result<CheckerKind, ConfigError> {
    match settings.kind.as_deref().unwrap_or("exact") {
        "exact" => Ok(CheckerKind::Exact),
        "token" => Ok(CheckerKind::Token),
        "float" => {
            let epsilon = settings.epsilon.unwrap_or(1e-6);
            if !epsilon.is_finite() || epsilon < 0.0 {
                return Err(ConfigError(format!(
                    "invalid checker.epsilon in {}",
                    config_path.display()
                )));
            }
            Ok(CheckerKind::Float { epsilon })
        }
        "program" | "interactor" => {
            let relative = settings.path.as_ref().ok_or_else(|| {
                ConfigError(format!(
                    "checker.path is required in {}",
                    config_path.display()
                ))
            })?;
            if relative.is_absolute()
                || relative
                    .components()
                    .any(|part| !matches!(part, std::path::Component::Normal(_)))
            {
                return Err(ConfigError(format!(
                    "checker.path must stay inside the work unit in {}",
                    config_path.display()
                )));
            }
            let path = base_root.join(relative);
            let canonical_boundary = std::fs::canonicalize(boundary_root).map_err(|err| {
                ConfigError(format!("cannot resolve {}: {err}", boundary_root.display()))
            })?;
            let canonical_path = std::fs::canonicalize(&path).map_err(|err| {
                ConfigError(format!("cannot resolve checker {}: {err}", path.display()))
            })?;
            if !canonical_path.starts_with(&canonical_boundary) || !canonical_path.is_file() {
                return Err(ConfigError(format!(
                    "checker target {} must be a file inside its project",
                    path.display()
                )));
            }
            let bytes = std::fs::read(&canonical_path).map_err(|err| {
                ConfigError(format!(
                    "cannot read checker {}: {err}",
                    canonical_path.display()
                ))
            })?;
            let sha256 = format!("{:x}", Sha256::digest(bytes));
            if settings.kind.as_deref() == Some("interactor") {
                Ok(CheckerKind::Interactor {
                    path: relative.clone(),
                    sha256,
                })
            } else {
                Ok(CheckerKind::Program {
                    path: relative.clone(),
                    sha256,
                })
            }
        }
        other => Err(ConfigError(format!(
            "unsupported checker.kind `{other}` in {}",
            config_path.display()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_config_and_precedence_keep_sources() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path();
        let unit = project.join("a");
        std::fs::create_dir_all(project.join(".ac")).expect(".ac");
        std::fs::create_dir_all(&unit).expect("unit");
        std::fs::write(
            project.join(".ac/project.toml"),
            "[limits]\ntime_ms=5000\nmemory_bytes=1000\n[runner]\nlanguage='rust'\n",
        )
        .expect("project config");
        std::fs::write(
            unit.join("problem.toml"),
            "[limits]\ntime_ms=1000\n[checker]\nkind='token'\n",
        )
        .expect("unit config");
        let settings = resolve(
            project,
            &unit,
            &CliSettings {
                time_ms: Some(250),
                ..CliSettings::default()
            },
        )
        .expect("resolve");
        assert_eq!(settings.time_ms.as_ref().expect("time").value, 250);
        assert_eq!(
            settings.time_ms.as_ref().expect("time source").source,
            SettingSource::Cli
        );
        assert_eq!(settings.memory_bytes.as_ref().expect("memory").value, 1000);
        assert_eq!(
            settings
                .memory_bytes
                .as_ref()
                .expect("memory source")
                .source,
            SettingSource::Project(project.join(".ac/project.toml"))
        );
        assert_eq!(settings.language.expect("language").value, "rust");
        assert_eq!(settings.checker.value, CheckerKind::Token);
    }

    #[test]
    fn absent_settings_use_distinct_builtins_and_missing_checker_is_reported() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path();
        let unit = project.join("a");
        std::fs::create_dir_all(&unit).expect("unit");
        let settings = resolve(project, &unit, &CliSettings::default()).expect("defaults");
        assert_eq!(settings.problem_kind.value, "batch");
        assert_eq!(settings.submit_policy.value, "test_only");
        assert!(settings.time_ms.is_none());
        std::fs::write(unit.join("problem.toml"), "[checker]\nkind='program'\n").expect("config");
        assert!(
            resolve(project, &unit, &CliSettings::default())
                .unwrap_err()
                .to_string()
                .contains("checker.path is required")
        );
    }

    #[test]
    fn special_checker_is_pinned_and_cannot_escape_the_unit() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path();
        let unit = project.join("a");
        std::fs::create_dir_all(unit.join("tools")).expect("unit");
        std::fs::write(unit.join("tools/checker"), "checker-v1").expect("checker");
        std::fs::write(
            unit.join("problem.toml"),
            "[checker]\nkind='program'\npath='tools/checker'\n",
        )
        .expect("config");
        let settings = resolve(project, &unit, &CliSettings::default()).expect("resolve");
        let CheckerKind::Program { sha256, .. } = settings.checker.value else {
            panic!("program checker")
        };
        assert_eq!(sha256, format!("{:x}", Sha256::digest(b"checker-v1")));
        std::fs::write(
            unit.join("problem.toml"),
            "[checker]\nkind='program'\npath='../outside'\n",
        )
        .expect("config");
        assert!(
            resolve(project, &unit, &CliSettings::default())
                .unwrap_err()
                .to_string()
                .contains("inside the work unit")
        );
    }
}
