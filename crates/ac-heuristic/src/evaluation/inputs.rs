//! Input materialization (H-02, issue #30): turn a persisted [`SeedSet`]
//! into the `{:04}.txt` input files the official tools consume.
//!
//! The official `gen` binary takes a `seeds.txt` (one `u64` per line) and
//! writes `{:04}.txt` files named by line position (spike #11 §2–§3).
//! [`materialize_inputs`] regenerates that file from the seed *values* —
//! original `seeds.txt` line numbers are provenance only — runs `gen` as a
//! bulk [`JobManager`] job, and reports where the inputs landed. Results
//! are cached under the caller-chosen directory keyed by content, so
//! repeated runs skip regeneration.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ac_services::jobs::{JobClass, JobLimits, JobManager, JobSpec, JobState, StdinSpec};

use crate::evaluation::Error;
use crate::evaluation::score::log_tail;
use crate::seed_set::SeedSet;

/// Where generated inputs live relative to the seeds directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputLayout {
    /// `<dir>/{:04}.txt` — the documented `gen -d` output.
    Flat,
    /// `<dir>/in/{:04}.txt` — tolerated variant seen in older layouts.
    Nested,
}

/// A materialized input directory for one seed set.
#[derive(Clone, Debug)]
pub struct InputSet {
    /// Directory passed to `gen -d`.
    pub dir: PathBuf,
    /// Detected output layout.
    pub layout: InputLayout,
    /// Number of inputs (== seed count).
    pub count: usize,
}

impl InputSet {
    /// Path of the input file for zero-based seed `index`.
    #[must_use]
    pub fn input_path(&self, index: usize) -> PathBuf {
        let name = format!("{index:04}.txt");
        match self.layout {
            InputLayout::Flat => self.dir.join(name),
            InputLayout::Nested => self.dir.join("in").join(name),
        }
    }
}

/// Ensures `dir` contains one input file per seed in `seed_set`, running
/// `gen` through the job manager when the cached content is stale.
///
/// `gen` is invoked as `gen <seeds.txt> -d <dir>` (current CLI, spike
/// #11 §3); when that produces no recognizable inputs the legacy
/// stdin style (`gen < seeds.txt`, outputs under `in/` in the working
/// directory, e.g. ahc001) is tried as a fallback.
///
/// # Errors
///
/// Returns [`Error::Generation`] when `gen` fails, times out, or leaves
/// an unrecognized output layout, and [`Error::Job`] on submission
/// failures.
pub fn materialize_inputs(
    jobs: &JobManager,
    generator: &Path,
    seed_set: &SeedSet,
    dir: &Path,
    timeout: Duration,
    max_output_bytes: Option<u64>,
) -> Result<InputSet, Error> {
    std::fs::create_dir_all(dir)?;
    let seeds_path = dir.join("seeds.txt");
    let mut content = String::with_capacity(seed_set.len() * 21);
    for entry in &seed_set.entries {
        content.push_str(&entry.seed.to_string());
        content.push('\n');
    }

    let fresh = std::fs::read_to_string(&seeds_path).is_ok_and(|existing| existing == content)
        && detect_layout(dir, seed_set.len()).is_some();
    if !fresh {
        std::fs::write(&seeds_path, &content)?;
        let count = seed_set.len();
        let modern = run_gen_modern(
            jobs,
            generator,
            &seeds_path,
            dir,
            seed_set,
            timeout,
            max_output_bytes,
        )?;
        let modern_ok = modern.state == JobState::Succeeded && detect_layout(dir, count).is_some();
        if !modern_ok {
            // Older generators (e.g. ahc001, spike #11 §8.4) take no
            // arguments: seeds arrive on stdin and `in/{:04}.txt` lands
            // under the working directory. Retry in that style before
            // declaring generation failed.
            let legacy = run_gen_legacy(
                jobs,
                generator,
                &seeds_path,
                dir,
                seed_set,
                timeout,
                max_output_bytes,
            )?;
            let legacy_ok =
                legacy.state == JobState::Succeeded && detect_layout(dir, count).is_some();
            if !legacy_ok {
                let detail = modern
                    .error
                    .clone()
                    .or_else(|| Some(log_tail(&modern.log_dir.join("stderr.log"), 8 * 1024)))
                    .unwrap_or_else(|| "gen produced no recognizable inputs".to_owned());
                return Err(Error::Generation { detail });
            }
        }
    }

    let layout = detect_layout(dir, seed_set.len()).ok_or_else(|| Error::Generation {
        detail: format!(
            "gen produced no recognizable {{:04}}.txt inputs under {}",
            dir.display()
        ),
    })?;
    Ok(InputSet {
        dir: dir.to_path_buf(),
        layout,
        count: seed_set.len(),
    })
}

/// Base `gen` job spec shared by both invocation styles.
fn gen_spec(
    generator: &Path,
    seed_set: &SeedSet,
    timeout: Duration,
    max_output_bytes: Option<u64>,
) -> JobSpec {
    let mut spec = JobSpec::new(generator);
    spec.limits = JobLimits {
        timeout: Some(timeout),
        max_output_bytes,
        ..JobLimits::default()
    };
    spec.class = JobClass::Bulk;
    spec.metadata
        .insert("purpose".to_owned(), "seed-input-generation".to_owned());
    spec.metadata
        .insert("seed_set".to_owned(), seed_set.id.as_str().to_owned());
    spec
}

/// Current `gen` CLI: `gen <seeds.txt> -d <dir>` (spike #11 §3).
#[allow(clippy::too_many_arguments)]
fn run_gen_modern(
    jobs: &JobManager,
    generator: &Path,
    seeds_path: &Path,
    dir: &Path,
    seed_set: &SeedSet,
    timeout: Duration,
    max_output_bytes: Option<u64>,
) -> Result<ac_services::jobs::JobRecord, Error> {
    let mut spec = gen_spec(generator, seed_set, timeout, max_output_bytes);
    spec.args = vec![
        seeds_path.to_string_lossy().into_owned(),
        "-d".to_owned(),
        dir.to_string_lossy().into_owned(),
    ];
    let job = jobs.submit(spec)?;
    wait_job(jobs, &job)
}

/// Legacy `gen` CLI (pre-2023 contests such as ahc001, spike #11 §8.4):
/// no arguments, seeds on stdin, `in/{:04}.txt` under the working dir.
#[allow(clippy::too_many_arguments)]
fn run_gen_legacy(
    jobs: &JobManager,
    generator: &Path,
    seeds_path: &Path,
    dir: &Path,
    seed_set: &SeedSet,
    timeout: Duration,
    max_output_bytes: Option<u64>,
) -> Result<ac_services::jobs::JobRecord, Error> {
    let mut spec = gen_spec(generator, seed_set, timeout, max_output_bytes);
    spec.cwd = Some(dir.to_path_buf());
    spec.stdin = Some(StdinSpec::File(seeds_path.to_path_buf()));
    let job = jobs.submit(spec)?;
    wait_job(jobs, &job)
}

/// Detects whether inputs landed flat or under `in/`, verifying every
/// expected file exists so a partially deleted cache regenerates.
fn detect_layout(dir: &Path, count: usize) -> Option<InputLayout> {
    if count == 0 {
        return None;
    }
    let check = |layout: InputLayout| {
        (0..count).all(|index| {
            InputSet {
                dir: dir.to_path_buf(),
                layout,
                count,
            }
            .input_path(index)
            .is_file()
        })
    };
    if check(InputLayout::Flat) {
        Some(InputLayout::Flat)
    } else if check(InputLayout::Nested) {
        Some(InputLayout::Nested)
    } else {
        None
    }
}

/// Waits for `id` to reach a terminal state, retrying across
/// [`ac_services::jobs::JobError::WaitTimeout`] chunks so jobs without a
/// configured timeout can still run to completion.
pub(crate) fn wait_job(
    jobs: &JobManager,
    id: &ac_services::jobs::JobId,
) -> Result<ac_services::jobs::JobRecord, Error> {
    loop {
        match jobs.wait(id, Duration::from_secs(3600)) {
            Ok(record) => return Ok(record),
            Err(ac_services::jobs::JobError::WaitTimeout(_)) => {}
            Err(err) => return Err(Error::Job(err)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::EvaluationToolsetId;
    use crate::seed_set::{SeedEntry, SeedKind, SeedOrigin};
    #[cfg(unix)]
    use ac_services::jobs::JobManagerConfig;
    use std::time::SystemTime;

    fn seed_set(seeds: &[u64]) -> SeedSet {
        SeedSet {
            id: crate::ids::SeedSetId::new("ss-1"),
            toolset: EvaluationToolsetId::new("ts-1"),
            kind: SeedKind::Eval,
            entries: seeds
                .iter()
                .enumerate()
                .map(|(i, seed)| SeedEntry {
                    line: u32::try_from(i + 1).unwrap(),
                    seed: *seed,
                })
                .collect(),
            origin: SeedOrigin::Explicit,
            created_at: SystemTime::UNIX_EPOCH,
        }
    }

    #[cfg(unix)]
    fn fake_gen(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("gen");
        std::fs::write(
            &path,
            "#!/bin/sh\n# fake gen: write {:04}.txt per seeds.txt line\nmkdir -p \"$3\"\ni=0\nwhile IFS= read -r seed; do\n  printf 'input-%s' \"$seed\" > \"$3/$(printf '%04d' \"$i\").txt\"\n  i=$((i+1))\ndone < \"$1\"\n",
        )
        .expect("write gen");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }

    #[cfg(unix)]
    #[test]
    fn materialize_runs_gen_and_reuses_cache() {
        let dir = tempfile::tempdir().expect("tempdir");
        let jobs = JobManager::in_memory(JobManagerConfig::new(dir.path())).expect("jobs");
        let generator = fake_gen(dir.path());
        let set = seed_set(&[7, 8, 9]);
        let out = dir.path().join("inputs");

        let inputs =
            materialize_inputs(&jobs, &generator, &set, &out, Duration::from_secs(30), None)
                .expect("materialize");
        assert_eq!(inputs.layout, InputLayout::Flat);
        assert_eq!(inputs.count, 3);
        assert_eq!(
            std::fs::read_to_string(inputs.input_path(2)).expect("read"),
            "input-9"
        );

        // A missing input invalidates the cache and forces regeneration.
        std::fs::remove_file(inputs.input_path(1)).expect("remove");
        let regenerated =
            materialize_inputs(&jobs, &generator, &set, &out, Duration::from_secs(30), None)
                .expect("regenerate");
        assert!(regenerated.input_path(1).is_file());

        // Identical content now hits the cache: seeds.txt untouched.
        let marker = out.join("seeds.txt");
        let before = std::fs::metadata(&marker).expect("marker");
        let _ = materialize_inputs(&jobs, &generator, &set, &out, Duration::from_secs(30), None)
            .expect("cached");
        let after = std::fs::metadata(&marker).expect("marker");
        assert_eq!(
            before.modified().expect("mtime"),
            after.modified().expect("mtime")
        );
    }

    /// Writes an executable shell script and returns its path.
    #[cfg(unix)]
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, body).expect("write script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }

    /// Fake legacy `gen` (ahc001 style): ignores arguments, reads seeds
    /// from stdin, writes `in/{:04}.txt` under the working directory.
    #[cfg(unix)]
    fn fake_legacy_gen(dir: &Path) -> PathBuf {
        script(
            dir,
            "gen-legacy",
            "#!/bin/sh\nmkdir -p in\ni=0\nwhile IFS= read -r seed; do\n  printf 'legacy-%s' \"$seed\" > \"in/$(printf '%04d' \"$i\").txt\"\n  i=$((i+1))\ndone\n",
        )
    }

    #[cfg(unix)]
    #[test]
    fn materialize_falls_back_to_stdin_gen() {
        let dir = tempfile::tempdir().expect("tempdir");
        let jobs = JobManager::in_memory(JobManagerConfig::new(dir.path())).expect("jobs");
        let generator = fake_legacy_gen(dir.path());
        let set = seed_set(&[11, 22]);
        let out = dir.path().join("inputs");

        let inputs =
            materialize_inputs(&jobs, &generator, &set, &out, Duration::from_secs(30), None)
                .expect("materialize");
        assert_eq!(inputs.layout, InputLayout::Nested);
        assert_eq!(inputs.count, 2);
        assert_eq!(
            std::fs::read_to_string(inputs.input_path(1)).expect("read"),
            "legacy-22"
        );
    }
}
