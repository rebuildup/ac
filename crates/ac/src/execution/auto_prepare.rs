//! Automatic problem preparation orchestration for the problem-first CLI.
//!
//! The orchestrator keeps user commands synchronous only for work the
//! command itself needs (statement-derived cases). Source analysis is
//! submitted to the daemon asynchronously and keyed by a digest of the
//! problem's Rust inputs, so saving unchanged sources never queues a
//! duplicate run and editing the source supersedes the recorded key.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ac_services::unit_layout::{UnitLayout, UnitPaths};
use ac_session::resolve::ResolvedTarget;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::client::{self, CommandError};
use crate::proto;

const STATE_FILE: &str = "automation.json";
const LOCK_FILE: &str = "automation.lock";
pub(crate) const SOURCE_SAVE_COALESCE: Duration = Duration::from_millis(200);

#[derive(Clone, Debug)]
struct PendingSourceSave {
    hash: String,
    first_seen: Instant,
}

/// Confirms that a source digest stayed unchanged across the save debounce
/// window before the daemon starts work for it.
#[derive(Default)]
pub(crate) struct SourceSaveCoalescer {
    pending: HashMap<PathBuf, PendingSourceSave>,
    published: HashMap<PathBuf, String>,
}

impl SourceSaveCoalescer {
    /// Returns true once per digest, after it has remained unchanged for
    /// `SOURCE_SAVE_COALESCE`.
    pub(crate) fn is_stable(&mut self, path: &Path, hash: &str, now: Instant) -> bool {
        if self
            .published
            .get(path)
            .is_some_and(|current| current == hash)
        {
            self.pending.remove(path);
            return false;
        }
        match self.pending.get(path) {
            Some(pending) if pending.hash == hash => {
                if now.saturating_duration_since(pending.first_seen) < SOURCE_SAVE_COALESCE {
                    return false;
                }
            }
            _ => {
                self.pending.insert(
                    path.to_path_buf(),
                    PendingSourceSave {
                        hash: hash.to_owned(),
                        first_seen: now,
                    },
                );
                return false;
            }
        }
        self.pending.remove(path);
        self.published.insert(path.to_path_buf(), hash.to_owned());
        true
    }

    /// Drops a pending save when the source no longer has a digestible input.
    pub(crate) fn forget(&mut self, path: &Path) {
        self.pending.remove(path);
    }
}

/// Persistent per-workspace automation state (`.ac/automation.json`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AutomationState {
    /// Automation records keyed by official task screen name or, when
    /// the screen name is unavailable, the workspace problem label.
    #[serde(default)]
    pub problems: BTreeMap<String, ProblemAutomation>,
}

/// Hash-keyed preparation and analysis state for one problem.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProblemAutomation {
    /// Statement content hash whose samples/spec/generated cases were
    /// last prepared.
    #[serde(default)]
    pub statement_hash: Option<String>,
    /// Digest of source inputs for which analysis was last queued.
    #[serde(default)]
    pub analysis_source_hash: Option<String>,
    /// Latest source-analysis run id. Only this generation is reported.
    #[serde(default)]
    pub analysis_run: Option<String>,
    /// Last observed analysis state (`queued`, `running`, `completed`,
    /// `failed`, `cancelled`, `timed_out`).
    #[serde(default)]
    pub analysis_state: Option<String>,
    /// Statement hash for which public system-case retrieval last
    /// reached a stable answer (`written` or `not_found`). Transport and
    /// credential failures are not negative-cached.
    #[serde(default)]
    pub system_cases_statement_hash: Option<String>,
    /// Last stable public system-case outcome (`written`/`not_found`).
    #[serde(default)]
    pub system_cases_status: Option<String>,
    /// Test generation key (`test_generation_key`) last queued or
    /// completed for this problem (#500).
    #[serde(default)]
    pub test_generation: Option<String>,
    /// Latest test run id (save-triggered or recorded manual).
    #[serde(default)]
    pub test_run: Option<String>,
    /// Last observed test state (`queued`, `running`, `finished`,
    /// `failed`, `superseded`, `cancelled`).
    #[serde(default)]
    pub test_state: Option<String>,
    /// Bounded generation→run history (#516): when saved source
    /// returns to a past generation, the matching run/report is
    /// re-presented instead of recomputed or forgotten. Oldest entries
    /// drop first past the history bound.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub test_history: Vec<TestHistoryEntry>,
    /// Continuous auto-submit arm runtime (#501, local-first.md §7.3):
    /// window, send budget, latest intent, auth latch. `None` until an
    /// armed evaluation first runs; the arm *configuration* itself
    /// lives in `problem.toml`/`project.toml` and is re-read every
    /// scan so revocation takes effect immediately.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submit_arm: Option<crate::submit_policy::ArmState>,
    /// Last automation update, unix milliseconds.
    #[serde(default)]
    pub updated_at: i64,
}

/// One generation→run binding in [`ProblemAutomation::test_history`]
/// (#516). Enough to re-resolve `algorithm.test.status`/`report` for a
/// revisited generation without recomputing the generation key's
/// inputs again.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TestHistoryEntry {
    /// Test generation key this run satisfies.
    pub generation: String,
    /// Run id (`algorithm.test.*` handle, `test-…` or a recorded id).
    pub run: String,
    /// Last observed phase for the run.
    #[serde(default)]
    pub state: Option<String>,
    /// Last update, unix milliseconds.
    #[serde(default)]
    pub updated_at: i64,
}

/// Maximum retained generation→run bindings per problem. Revisits
/// beyond the bound simply recompute — correctness never depends on
/// history, only re-presentation latency does.
const TEST_HISTORY_LIMIT: usize = 16;

/// One automatic-preparation step outcome.
#[derive(Clone, Debug, Serialize)]
pub struct AutomationStep {
    /// Step name (`samples`, `spec`, `cases`, `source_analysis`).
    pub step: &'static str,
    /// `ran`, `cached`, `queued`, `running`, `completed`, `skipped`, or
    /// `failed`.
    pub status: String,
    /// Human-readable detail, never secret-bearing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Automatic preparation report merged into problem-first command
/// output.
#[derive(Clone, Debug, Serialize)]
pub struct AutomationReport {
    /// Canonical problem key used in `.ac/automation.json`.
    pub problem: String,
    /// Statement content hash when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub statement_hash: Option<String>,
    /// Source digest used for the analysis generation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_hash: Option<String>,
    /// Latest analysis run id; older generations are intentionally absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub analysis_run: Option<String>,
    /// Latest observed analysis state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub analysis_state: Option<String>,
    /// Step outcomes in execution order.
    pub steps: Vec<AutomationStep>,
}

/// Input for one problem's automatic preparation.
pub struct PrepareProblem<'a> {
    /// Resolved session target reused by daemon calls.
    pub target: &'a ResolvedTarget,
    /// Canonical problem key (task screen name preferred).
    pub problem_key: &'a str,
    /// Selector understood by daemon-side problem resolution.
    pub problem_selector: Option<String>,
    /// Workspace root containing `.ac/automation.json`.
    pub workspace_root: &'a Path,
    /// Resolved unit locations (#522): supplies the case root
    /// (`testcases/<unit>` for single-package workspaces), the source
    /// manifest/binary set for `source_digest`, and the config dir for
    /// `problem.toml`.
    pub paths: &'a UnitPaths,
    /// Re-fetch statement-derived data even when a cache entry exists.
    pub refresh: bool,
}

/// Reads one problem's durable automation record without creating or
/// mutating state. Used by the daemon-side save watcher.
#[must_use]
pub(crate) fn problem_record(
    workspace_root: &Path,
    problem_key: &str,
) -> Option<ProblemAutomation> {
    read_state(&state_path(workspace_root))
        .problems
        .get(problem_key)
        .cloned()
}

/// Records a generation when the caller already holds the workspace
/// automation lock. The daemon save watcher uses this form because it
/// must make check/queue/publish atomic against interactive preparation.
pub(crate) fn record_analysis_generation_locked(
    workspace_root: &Path,
    problem_key: &str,
    source_hash: &str,
    run: &str,
) -> Result<(), CommandError> {
    let path = state_path(workspace_root);
    let mut state = read_state(&path);
    let mut record = state.problems.get(problem_key).cloned().unwrap_or_default();
    record.analysis_source_hash = Some(source_hash.to_owned());
    record.analysis_run = Some(run.to_owned());
    record.analysis_state = Some("queued".to_owned());
    record.updated_at = unix_millis();
    state.problems.insert(problem_key.to_owned(), record);
    write_state(&path, &state)
}

/// Records a test generation when the caller already holds the
/// workspace automation lock. Used by the save watcher at enqueue time
/// and by `algorithm.test` after a dedup-eligible manual run
/// completes, so both paths publish the same freshness contract (#500).
pub(crate) fn record_test_generation_locked(
    workspace_root: &Path,
    problem_key: &str,
    generation: &str,
    run: &str,
    phase: &str,
) -> Result<(), CommandError> {
    let path = state_path(workspace_root);
    let mut state = read_state(&path);
    let mut record = state.problems.get(problem_key).cloned().unwrap_or_default();
    record.test_generation = Some(generation.to_owned());
    record.test_run = Some(run.to_owned());
    record.test_state = Some(phase.to_owned());
    record.updated_at = unix_millis();
    // #516: keep a bounded generation→run binding so a revisit to a
    // past generation re-presents its run/report instead of
    // recomputing. Upsert by generation; newest entries survive.
    if let Some(entry) = record
        .test_history
        .iter_mut()
        .find(|entry| entry.generation == generation)
    {
        run.clone_into(&mut entry.run);
        entry.state = Some(phase.to_owned());
        entry.updated_at = record.updated_at;
    } else {
        record.test_history.push(TestHistoryEntry {
            generation: generation.to_owned(),
            run: run.to_owned(),
            state: Some(phase.to_owned()),
            updated_at: record.updated_at,
        });
    }
    while record.test_history.len() > TEST_HISTORY_LIMIT {
        record.test_history.remove(0);
    }
    state.problems.insert(problem_key.to_owned(), record);
    write_state(&path, &state)
}

/// Generation→run binding for `generation` in a problem's durable
/// test history (#516); `None` when the generation was never recorded
/// or aged out of the bound.
#[must_use]
pub(crate) fn test_history_run<'a>(
    record: &'a ProblemAutomation,
    generation: &str,
) -> Option<&'a str> {
    record
        .test_history
        .iter()
        .find(|entry| entry.generation == generation)
        .map(|entry| entry.run.as_str())
}

/// Reads one problem's durable submit-arm runtime without creating or
/// mutating state. Used by `submit.evaluate` and the armed watcher.
#[must_use]
pub(crate) fn submit_arm_record(
    workspace_root: &Path,
    problem_key: &str,
) -> Option<crate::submit_policy::ArmState> {
    problem_record(workspace_root, problem_key).and_then(|record| record.submit_arm)
}

/// Persists the submit-arm runtime when the caller already holds the
/// workspace automation lock. `None` clears the arm (explicit
/// revocation path); otherwise the whole [`ArmState`] is replaced so
/// callers always write a complete consistent snapshot (#501).
pub(crate) fn record_submit_arm_locked(
    workspace_root: &Path,
    problem_key: &str,
    arm: Option<crate::submit_policy::ArmState>,
) -> Result<(), CommandError> {
    let path = state_path(workspace_root);
    let mut state = read_state(&path);
    let mut record = state.problems.get(problem_key).cloned().unwrap_or_default();
    record.submit_arm = arm;
    record.updated_at = unix_millis();
    state.problems.insert(problem_key.to_owned(), record);
    write_state(&path, &state)
}

/// Clears the arm's auth latch after a new explicit submission intent
/// (§7.3: 認証後の自動送信は行わない — recovery alone never resumes
/// the arm; only an explicit `submit.send` does). No-op when no arm
/// record or latch exists.
pub(crate) fn clear_submit_auth_latch(
    workspace_root: &Path,
    problem_key: &str,
) -> Result<(), CommandError> {
    let Some(mut arm) = submit_arm_record(workspace_root, problem_key) else {
        return Ok(());
    };
    if arm.auth_latch_ms.is_none() {
        return Ok(());
    }
    arm.auth_latch_ms = None;
    record_submit_arm_locked(workspace_root, problem_key, Some(arm))
}

/// Digest of every file below `testcases/` — the case-set component of
/// the test generation key (#500, local-first.md §5). Relative paths
/// are hashed with contents so renames and edits both mint a new
/// generation; a missing directory hashes as empty.
#[must_use]
pub fn case_set_digest(paths: &UnitPaths) -> String {
    let mut files = Vec::new();
    collect_files(&paths.case_root, &mut files);
    files.sort();
    let base = digest_base(paths);
    let mut hasher = Sha256::new();
    for path in files {
        let relative = path
            .strip_prefix(base)
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        hasher.update(relative.as_bytes());
        hasher.update([0]);
        match std::fs::read(&path) {
            Ok(bytes) => {
                hasher.update(bytes);
            }
            Err(_) => {
                hasher.update(b"<unreadable>");
            }
        }
        hasher.update([0]);
    }
    format!("{:x}", hasher.finalize())
}

/// Resolves the unit's effective settings for automation decisions.
/// `unit_meta` is the directory owning `problem.toml`: the problem
/// directory for legacy units, `.ac/units/<unit>` for single-package
/// units (#522 — see [`UnitPaths::meta_dir`]). `project.toml`/
/// `problem.toml` errors propagate: a malformed config must not
/// silently enable or disable automatic testing.
pub(crate) fn unit_settings(
    workspace_root: &Path,
    unit_meta: &Path,
) -> Result<crate::config::EffectiveSettings, crate::config::ConfigError> {
    let project_root = ac_services::paths::ProjectPaths::discover(workspace_root)
        .map_or_else(|_| workspace_root.to_path_buf(), |paths| paths.root);
    crate::config::resolve(
        &project_root,
        unit_meta,
        &crate::config::CliSettings::default(),
    )
}

/// Digest of everything a save can change that automation cares
/// about: Rust source inputs, the `testcases/` tree, and the unit /
/// project config files. The watcher coalesces on this so editing a
/// case file or `problem.toml` re-evaluates automation just like a
/// source save (#500). `None` when there are no digestible source
/// inputs — the same gate source analysis uses.
#[must_use]
pub fn scan_digest(workspace_root: &Path, paths: &UnitPaths) -> Option<String> {
    Some(scan_digest_with_source(
        &source_digest(paths)?,
        workspace_root,
        paths,
    ))
}

/// [`scan_digest`] with the source digest supplied by the caller, so
/// the watcher hashes the unit's sources once per scan instead of
/// twice.
#[must_use]
pub fn scan_digest_with_source(
    source_hash: &str,
    workspace_root: &Path,
    paths: &UnitPaths,
) -> String {
    let project_root = ac_services::paths::ProjectPaths::discover(workspace_root)
        .map_or_else(|_| workspace_root.to_path_buf(), |paths| paths.root);
    let mut hasher = Sha256::new();
    hasher.update(source_hash.as_bytes());
    hasher.update([0]);
    hasher.update(case_set_digest(paths).as_bytes());
    hasher.update([0]);
    for path in [
        project_root.join(".ac").join("project.toml"),
        paths.problem_toml(),
    ] {
        hasher.update(path.to_string_lossy().as_bytes());
        hasher.update([0]);
        hasher.update(std::fs::read(&path).unwrap_or_default());
        hasher.update([0]);
    }
    format!("{:x}", hasher.finalize())
}

/// Generation key for test-result freshness (local-first.md §5): the
/// scan digest plus the effective judge-profile fingerprint and the
/// last prepared statement hash (live statement samples are part of
/// the effective case set). Two runs with the same key are the same
/// conditions, so the save watcher, a deduplicated `algorithm.test`,
/// and repeat saves all converge on one run (#500).
///
/// `problem_key` is the automation-record key (task screen name or
/// workspace dir name); `data_dir` supplies the default
/// `judge-profile.json` lookup used by `judge_profile::resolve_profile`.
/// Returns `None` when unit settings or source inputs cannot be
/// resolved — callers then skip dedup/auto-queue and let the explicit
/// path surface the error.
#[must_use]
pub fn test_generation_key(
    workspace_root: &Path,
    paths: &UnitPaths,
    problem_key: &str,
    data_dir: Option<&Path>,
) -> Option<String> {
    let settings = unit_settings(workspace_root, &paths.meta_dir).ok()?;
    let scan = scan_digest(workspace_root, paths)?;
    let mut hasher = Sha256::new();
    hasher.update(scan.as_bytes());
    hasher.update([0]);
    hasher.update(
        profile_fingerprint(
            settings
                .profile
                .as_ref()
                .map(|setting| setting.value.as_path()),
            data_dir,
        )
        .as_bytes(),
    );
    hasher.update([0]);
    if let Some(hash) =
        problem_record(workspace_root, problem_key).and_then(|record| record.statement_hash)
    {
        hasher.update(hash.as_bytes());
    }
    Some(format!("{:x}", hasher.finalize()))
}

/// Fingerprint of the profile `resolve_profile` would select:
/// explicit/unit-config path → file bytes, else `<data_dir>/
/// judge-profile.json` when present, else the builtin contract.
fn profile_fingerprint(configured: Option<&Path>, data_dir: Option<&Path>) -> String {
    let candidate = configured.map(Path::to_path_buf).or_else(|| {
        data_dir
            .map(|dir| dir.join("judge-profile.json"))
            .filter(|p| p.is_file())
    });
    match candidate {
        Some(path) => std::fs::read(&path).map_or_else(
            |_| format!("unreadable:{}", path.display()),
            |bytes| format!("{:x}", Sha256::digest(bytes)),
        ),
        None => "builtin".to_owned(),
    }
}

/// Runs automatic preparation for one problem.
///
/// Samples/spec/case generation are synchronous because `ac test` needs
/// their file artifacts. Source analysis is daemon-side and returns a
/// run handle immediately. Errors are represented in step outcomes; the
/// caller decides whether the foreground operation may continue with
/// pre-existing cases.
#[allow(clippy::too_many_lines)] // Orchestration keeps hash transitions in one lock-critical-section narrative.
pub fn prepare_problem(input: &PrepareProblem<'_>) -> Result<AutomationReport, CommandError> {
    let _lock = AutomationLock::acquire(input.workspace_root)?;
    let state_path = state_path(input.workspace_root);
    let mut state = read_state(&state_path);
    let mut record = state
        .problems
        .get(input.problem_key)
        .cloned()
        .unwrap_or_default();
    let mut steps = Vec::new();

    let samples_params = proto::ProblemSamplesParams {
        target: input.target.clone(),
        problem: input.problem_selector.clone(),
        all: false,
        refresh: input.refresh,
        lang: None,
    };
    let mut statement_hash = None;
    match call_typed(proto::PROBLEM_SAMPLES, &samples_params) {
        Ok(_) => {
            statement_hash = read_samples_hash(&input.paths.case_root);
            steps.push(AutomationStep {
                step: "samples",
                status: "ran".to_owned(),
                detail: statement_hash
                    .as_ref()
                    .map(|hash| format!("statement sha256 {hash}")),
            });
        }
        Err(err) => {
            steps.push(AutomationStep {
                step: "samples",
                status: "failed".to_owned(),
                detail: Some(err.to_string()),
            });
        }
    }

    if let Some(hash) = &statement_hash {
        let statement_changed = record.statement_hash.as_ref() != Some(hash);
        if input.refresh || statement_changed {
            let spec_params = proto::SpecBuildParams {
                target: proto::OperationTarget::Session(input.target.clone()),
                problem: input.problem_selector.clone(),
                lang: None,
                refresh: input.refresh,
            };
            match call_typed(proto::SPEC_BUILD, &spec_params) {
                Ok(_) => steps.push(AutomationStep {
                    step: "spec",
                    status: "ran".to_owned(),
                    detail: None,
                }),
                Err(err) => steps.push(AutomationStep {
                    step: "spec",
                    status: "failed".to_owned(),
                    detail: Some(err.to_string()),
                }),
            }

            let cases_params = proto::AlgorithmCasesParams {
                target: input.target.clone(),
                problem: input.problem_selector.clone(),
                lang: None,
                materialize: true,
                seed: None,
                import_yaml: None,
                import_dir: None,
                all: false,
                from_spec: false,
            };
            match call_typed(proto::ALGORITHM_CASES, &cases_params) {
                Ok(_) => steps.push(AutomationStep {
                    step: "cases",
                    status: "ran".to_owned(),
                    detail: None,
                }),
                Err(err) => steps.push(AutomationStep {
                    step: "cases",
                    status: "failed".to_owned(),
                    detail: Some(err.to_string()),
                }),
            }
            record.statement_hash = Some(hash.clone());
        } else {
            steps.push(AutomationStep {
                step: "spec",
                status: "cached".to_owned(),
                detail: Some("statement hash unchanged".to_owned()),
            });
            steps.push(AutomationStep {
                step: "cases",
                status: "cached".to_owned(),
                detail: Some("statement hash unchanged".to_owned()),
            });
        }
    }

    if let Some(hash) = &statement_hash {
        prepare_system_cases(input, hash, &mut record, &mut steps);
    }

    let source_hash = source_digest(input.paths);
    if let Some(hash) = &source_hash {
        if record.analysis_source_hash.as_ref() == Some(hash) && record.analysis_run.is_some() {
            if let Some(run) = record.analysis_run.clone() {
                match client::call(proto::SOURCE_ANALYZE_STATUS, json!({ "run": run })) {
                    Ok(status) => {
                        let state_name = analysis_state(&status);
                        record.analysis_state.clone_from(&state_name);
                        let detail = status["error"]
                            .as_str()
                            .filter(|error| !error.is_empty())
                            .map_or_else(|| run.clone(), |error| format!("{run}: {error}"));
                        if matches!(
                            state_name.as_deref(),
                            Some("failed" | "cancelled" | "timed_out")
                        ) {
                            // A failed generation is negative cache only for
                            // the lifetime of that job. Explicit problem-first
                            // operations are the user's retry boundary; they
                            // must be able to requeue unchanged source after
                            // installing Charon or fixing the environment.
                            record.analysis_run = None;
                            record.analysis_state = None;
                            queue_source_analysis(input, hash, &mut record, &mut steps);
                        } else {
                            steps.push(AutomationStep {
                                step: "source_analysis",
                                status: state_name.unwrap_or_else(|| "running".to_owned()),
                                detail: Some(detail),
                            });
                        }
                    }
                    Err(err) => {
                        if err.to_string().contains("unknown analysis run") {
                            // Runs are daemon-lifetime scoped. A restart makes
                            // the persisted generation unobservable, so requeue
                            // the unchanged source digest rather than forcing
                            // the user to edit or clean `.ac/automation.json`.
                            record.analysis_run = None;
                            record.analysis_state = None;
                            queue_source_analysis(input, hash, &mut record, &mut steps);
                        } else {
                            steps.push(AutomationStep {
                                step: "source_analysis",
                                status: "failed".to_owned(),
                                detail: Some(err.to_string()),
                            });
                        }
                    }
                }
            }
        } else {
            queue_source_analysis(input, hash, &mut record, &mut steps);
        }
    } else {
        steps.push(AutomationStep {
            step: "source_analysis",
            status: "skipped".to_owned(),
            detail: Some("no digestible Rust source inputs".to_owned()),
        });
    }

    record.updated_at = unix_millis();
    state
        .problems
        .insert(input.problem_key.to_owned(), record.clone());
    write_state(&state_path, &state)?;

    Ok(AutomationReport {
        problem: input.problem_key.to_owned(),
        statement_hash,
        source_hash,
        analysis_run: record.analysis_run,
        analysis_state: record.analysis_state,
        steps,
    })
}

fn prepare_system_cases(
    input: &PrepareProblem<'_>,
    statement_hash: &str,
    record: &mut ProblemAutomation,
    steps: &mut Vec<AutomationStep>,
) {
    let system_needed = input.refresh
        || record.system_cases_statement_hash.as_deref() != Some(statement_hash)
        || record.system_cases_status.is_none();
    if !system_needed {
        steps.push(AutomationStep {
            step: "system_cases",
            status: "cached".to_owned(),
            detail: record.system_cases_status.clone(),
        });
        return;
    }
    let params = proto::ProblemSystemCasesParams {
        target: input.target.clone(),
        problem: input.problem_selector.clone(),
        all: false,
        link: None,
        path: None,
        refresh: input.refresh,
    };
    match call_typed(proto::PROBLEM_SYSTEM_CASES, &params) {
        Ok(value) => {
            let outcome = value["problems"].as_array().and_then(|items| items.first());
            let written = outcome.is_some_and(|item| item["cases"].as_u64().is_some());
            let status = if written { "written" } else { "not_found" };
            record.system_cases_statement_hash = Some(statement_hash.to_owned());
            record.system_cases_status = Some(status.to_owned());
            steps.push(AutomationStep {
                step: "system_cases",
                status: status.to_owned(),
                detail: outcome.and_then(|item| {
                    item["reason"]
                        .as_str()
                        .or_else(|| item["source"].as_str())
                        .map(str::to_owned)
                }),
            });
        }
        Err(err) => steps.push(AutomationStep {
            step: "system_cases",
            status: "failed".to_owned(),
            detail: Some(err.to_string()),
        }),
    }
}

fn queue_source_analysis(
    input: &PrepareProblem<'_>,
    hash: &str,
    record: &mut ProblemAutomation,
    steps: &mut Vec<AutomationStep>,
) {
    if record.analysis_source_hash.as_deref() != Some(hash) {
        if let Some(old_run) = record.analysis_run.clone() {
            // Only the newest source generation is published. Cancellation
            // is best-effort because the old run may already be terminal or
            // may belong to a previous daemon lifetime.
            let _ = client::call(proto::SOURCE_ANALYZE_CANCEL, json!({ "run": old_run }));
        }
    }
    let analyze_params = proto::SourceAnalyzeParams {
        target: proto::OperationTarget::Session(input.target.clone()),
        problem: input.problem_selector.clone(),
        timeout_secs: None,
        job_timeout_secs: None,
    };
    match call_typed(proto::SOURCE_ANALYZE, &analyze_params) {
        Ok(value) => {
            let run = value["run"].as_str().map(str::to_owned);
            record.analysis_source_hash = Some(hash.to_owned());
            record.analysis_run.clone_from(&run);
            record.analysis_state = Some("queued".to_owned());
            steps.push(AutomationStep {
                step: "source_analysis",
                status: "queued".to_owned(),
                detail: run,
            });
        }
        Err(err) => steps.push(AutomationStep {
            step: "source_analysis",
            status: "failed".to_owned(),
            detail: Some(err.to_string()),
        }),
    }
}

fn call_typed<T: Serialize>(method: &str, params: &T) -> Result<Value, CommandError> {
    let params = serde_json::to_value(params)
        .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?;
    client::call(method, params)
}

fn analysis_state(value: &Value) -> Option<String> {
    value["status"]
        .as_str()
        .or_else(|| value["run"]["phase"].as_str())
        .map(str::to_owned)
}

fn state_path(root: &Path) -> PathBuf {
    root.join(".ac").join(STATE_FILE)
}

fn read_state(path: &Path) -> AutomationState {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_state(path: &Path, state: &AutomationState) -> Result<(), CommandError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| {
            CommandError::failure(format!("cannot create {}: {err}", parent.display()))
        })?;
    }
    let mut text = serde_json::to_string_pretty(state)
        .map_err(|err| CommandError::failure(format!("cannot encode automation state: {err}")))?;
    text.push('\n');
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|err| CommandError::failure(format!("cannot write {}: {err}", path.display())))
}

fn read_samples_hash(case_root: &Path) -> Option<String> {
    let path = case_root
        .join(crate::samples::SAMPLES_DIR)
        .join(".meta.json");
    let text = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value["content_hash"].as_str().map(str::to_owned)
}

/// Digest of the inputs that determine Rust analysis: the unit's
/// package manifest plus every regular file of the unit's own source
/// tree, with relative paths included so a rename is a new
/// generation. Single-package units (#522) hash only their own
/// `src/<unit>.rs` / `src/<unit>/…` / `src/bin/<unit>.rs` files plus
/// the shared `Cargo.toml`/`Cargo.lock`/`build.rs` — sibling units'
/// sources never leak into the digest, while shared package inputs
/// re-generate every unit.
#[must_use]
pub fn source_digest(paths: &UnitPaths) -> Option<String> {
    let mut files = Vec::new();
    if paths.manifest.is_file() {
        files.push(paths.manifest.clone());
    }
    match paths.layout {
        UnitLayout::PerProblem => {
            collect_files(&paths.unit_root.join("src"), &mut files);
            let main = paths.unit_root.join("main.rs");
            if main.is_file() {
                files.push(main);
            }
        }
        UnitLayout::SinglePackage => {
            collect_unit_source_files(paths, &mut files);
            // Shared package inputs every unit of the workspace builds
            // through: a lockfile or build-script change re-generates
            // all units' digests, mirroring the analysis snapshot
            // (#522).
            for shared in ["Cargo.lock", "build.rs"] {
                let candidate = paths.workspace_root.join(shared);
                if candidate.is_file() {
                    files.push(candidate);
                }
            }
        }
    }
    if files.is_empty() {
        return None;
    }
    files.sort();
    files.dedup();
    let base = digest_base(paths);
    let mut hasher = Sha256::new();
    for path in files {
        let relative = path.strip_prefix(base).unwrap_or(&path);
        hasher.update(relative.to_string_lossy().as_bytes());
        hasher.update([0]);
        hasher.update(std::fs::read(&path).ok()?);
        hasher.update([0]);
    }
    Some(format!("{:x}", hasher.finalize()))
}

/// Source files a single-package unit owns (#522): the declared
/// `src/<unit>.rs` (or `src/bin/<unit>.rs`) binary plus the
/// `src/<unit>/` module directory when present.
fn collect_unit_source_files(paths: &UnitPaths, files: &mut Vec<PathBuf>) {
    let src = paths.workspace_root.join("src");
    for candidate in [
        src.join(format!("{}.rs", paths.name)),
        src.join("bin").join(format!("{}.rs", paths.name)),
    ] {
        if candidate.is_file() {
            files.push(candidate);
        }
    }
    collect_files(&src.join(&paths.name), files);
}

/// Path prefix source/case digests strip to keep relative names
/// stable: the unit directory for legacy units, the shared workspace
/// root for single-package units (#522).
fn digest_base(paths: &UnitPaths) -> &Path {
    match paths.layout {
        UnitLayout::PerProblem => &paths.unit_root,
        UnitLayout::SinglePackage => &paths.workspace_root,
    }
}

fn collect_files(dir: &Path, output: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, output);
        } else if path.is_file() {
            output.push(path);
        }
    }
}

fn unix_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
        })
}

/// Small same-host automation mutex. The lock serializes only hash/state
/// transitions in one workspace; daemon jobs themselves remain async.
pub(crate) struct AutomationLock {
    file: std::fs::File,
}

impl AutomationLock {
    pub(crate) fn acquire(root: &Path) -> Result<Self, CommandError> {
        use fs4::fs_std::FileExt;

        let dir = root.join(".ac");
        std::fs::create_dir_all(&dir).map_err(|err| {
            CommandError::failure(format!("cannot create {}: {err}", dir.display()))
        })?;
        let path = dir.join(LOCK_FILE);
        let started = Instant::now();
        loop {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .map_err(|err| {
                    CommandError::failure(format!("cannot open {}: {err}", path.display()))
                })?;
            match file.try_lock_exclusive() {
                Ok(true) => return Ok(Self { file }),
                Ok(false) => {
                    if started.elapsed() >= Duration::from_secs(10) {
                        return Err(CommandError::failure(format!(
                            "another ac command is preparing this workspace; wait for {} to be released",
                            path.display()
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(40));
                }
                Err(err) => {
                    return Err(CommandError::failure(format!(
                        "cannot lock {}: {err}",
                        path.display()
                    )));
                }
            }
        }
    }
}

impl Drop for AutomationLock {
    fn drop(&mut self) {
        let _ = fs4::fs_std::FileExt::unlock(&self.file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_save_coalesces_bursts_and_emits_only_stable_latest_hash() {
        let path = Path::new("unit");
        let start = Instant::now();
        let mut coalescer = SourceSaveCoalescer::default();

        assert!(!coalescer.is_stable(path, "first", start));
        assert!(!coalescer.is_stable(path, "latest", start + Duration::from_millis(100)));
        assert!(!coalescer.is_stable(path, "latest", start + Duration::from_millis(299)));
        assert!(coalescer.is_stable(path, "latest", start + Duration::from_millis(300)));
        assert!(!coalescer.is_stable(path, "latest", start + Duration::from_millis(500)));
    }

    #[test]
    fn source_save_forget_restarts_the_stability_window() {
        let path = Path::new("unit");
        let start = Instant::now();
        let mut coalescer = SourceSaveCoalescer::default();

        assert!(!coalescer.is_stable(path, "first", start));
        coalescer.forget(path);
        assert!(!coalescer.is_stable(path, "first", start + Duration::from_millis(500)));
        assert!(coalescer.is_stable(path, "first", start + Duration::from_millis(700)));
    }

    /// #516: every recorded generation keeps a bounded history
    /// binding; revisiting a past generation resolves its run, and
    /// re-recording upserts instead of duplicating.
    #[test]
    fn test_history_tracks_and_bounds_generations() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for i in 0..(TEST_HISTORY_LIMIT + 2) {
            record_test_generation_locked(
                root,
                "p",
                &format!("gen-{i}"),
                &format!("run-{i}"),
                "finished",
            )
            .expect("record");
        }
        let record = problem_record(root, "p").expect("record");
        assert_eq!(record.test_history.len(), TEST_HISTORY_LIMIT);
        // Oldest generations aged out; newest survive.
        assert!(test_history_run(&record, "gen-0").is_none());
        assert!(test_history_run(&record, "gen-1").is_none());
        let last = format!("gen-{}", TEST_HISTORY_LIMIT + 1);
        assert_eq!(
            test_history_run(&record, &last),
            Some(format!("run-{}", TEST_HISTORY_LIMIT + 1).as_str())
        );

        // Re-recording an existing generation upserts run/state.
        record_test_generation_locked(root, "p", "gen-3", "run-3b", "failed").expect("re-record");
        let record = problem_record(root, "p").expect("record");
        assert_eq!(record.test_history.len(), TEST_HISTORY_LIMIT);
        let entry = record
            .test_history
            .iter()
            .find(|entry| entry.generation == "gen-3")
            .expect("gen-3 entry");
        assert_eq!(entry.run, "run-3b");
        assert_eq!(entry.state.as_deref(), Some("failed"));
        // And the durable latest triple follows the latest write.
        assert_eq!(record.test_generation.as_deref(), Some("gen-3"));
        assert_eq!(record.test_run.as_deref(), Some("run-3b"));
    }

    #[test]
    fn source_digest_changes_with_bytes_and_names() {
        let temp = tempfile::tempdir().unwrap();
        let src = temp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("main.rs"), b"fn main() {}\n").unwrap();
        let paths = ac_services::unit_layout::standalone_paths(temp.path(), "a");
        let first = source_digest(&paths).unwrap();
        std::fs::write(src.join("main.rs"), b"fn main() { println!(\"x\"); }\n").unwrap();
        let second = source_digest(&paths).unwrap();
        assert_ne!(first, second);
        std::fs::rename(src.join("main.rs"), src.join("renamed.rs")).unwrap();
        let third = source_digest(&paths).unwrap();
        assert_ne!(second, third);
    }

    /// #522: single-package units digest only their own sources plus
    /// the shared package inputs — a sibling's `src/<unit>.rs` never
    /// leaks in, while `Cargo.toml`/`Cargo.lock`/`build.rs` changes
    /// re-generate every unit.
    #[test]
    fn source_digest_isolates_single_package_units() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"ws\"\n").unwrap();
        std::fs::write(root.join("Cargo.lock"), "# lock v1\n").unwrap();
        std::fs::write(src.join("a.rs"), b"fn main() {}\n").unwrap();
        std::fs::write(src.join("b.rs"), b"fn main() {}\n").unwrap();
        let unit_paths = |name: &str| {
            ac_services::unit_layout::layout_paths(
                root,
                name,
                ac_services::unit_layout::UnitLayout::SinglePackage,
            )
        };
        let (a_paths, b_paths) = (unit_paths("a"), unit_paths("b"));
        let a0 = source_digest(&a_paths).unwrap();
        let b0 = source_digest(&b_paths).unwrap();
        assert_ne!(a0, b0);

        // A sibling source edit moves only that unit's digest.
        std::fs::write(src.join("b.rs"), b"fn main() { println!(\"x\"); }\n").unwrap();
        assert_eq!(source_digest(&a_paths).unwrap(), a0);
        let b1 = source_digest(&b_paths).unwrap();
        assert_ne!(b1, b0);

        // Shared package inputs move every unit's digest.
        std::fs::write(root.join("Cargo.lock"), "# lock v2\n").unwrap();
        let a1 = source_digest(&a_paths).unwrap();
        let b2 = source_digest(&b_paths).unwrap();
        assert_ne!(a1, a0);
        assert_ne!(b2, b1);
        std::fs::write(root.join("build.rs"), b"fn main() {}\n").unwrap();
        assert_ne!(source_digest(&a_paths).unwrap(), a1);
        assert_ne!(source_digest(&b_paths).unwrap(), b2);
        std::fs::remove_file(root.join("build.rs")).unwrap();
        assert_eq!(source_digest(&a_paths).unwrap(), a1);
    }
}
