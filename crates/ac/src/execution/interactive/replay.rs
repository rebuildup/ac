//! Deterministic replay of a recorded interactive case (issue #503,
//! local-first §9.2/§9.3).
//!
//! Replay feeds the recorded user turns back to the solver in order
//! while prefix-matching solver stdout against the recorded solver
//! turns. Matching is byte-exact over the *ordered* turn sequence:
//!
//! - solver turns compare as a stream — a recorded solver turn is
//!   satisfied once its bytes appear as the next bytes of actual
//!   output, and any surplus carries into the following solver turn;
//! - the first divergence (different byte, solver exit before
//!   recorded output, unexpected post-record output, or a different
//!   exit code where the record pinned one) stops the run and is
//!   reported as [`InteractiveVerdict::ReplayDeviated`];
//! - timeouts, cancellation, and harness failures produce
//!   [`InteractiveVerdict::Incomplete`] — never a match.
//!
//! `replay_matched` certifies only that the recorded manual session
//! reproduces; it says nothing about correctness or official verdicts.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::InteractiveVerdict;
use super::process::{ExitInfo, Limits, SolverProcess, SolverSpec};
use super::transcript::{EndReason, EndRecord, InteractiveCaseFile, SolverPin, TurnDirection};
use serde::Serialize;

/// Default whole-replay budget.
pub const DEFAULT_REPLAY_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Default per-solver-turn wait; `None` means "rest of the overall
/// budget". Solver compute time between prompts is legitimate, so the
/// default is generous rather than tight.
pub const DEFAULT_TURN_TIMEOUT: Duration = Duration::from_secs(60);
/// Cap on post-record exit wait.
const EXIT_GRACE: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(10);
/// Preview length embedded in deviation reports.
const PREVIEW_BYTES: usize = 512;

/// Runtime budget for one replay.
#[derive(Clone, Copy, Debug)]
pub struct ReplayBudget {
    /// Whole-run wall-clock cap.
    pub overall_timeout: Duration,
    /// Per solver-turn wait cap. `None` uses the remaining overall
    /// budget.
    pub turn_timeout: Option<Duration>,
    /// Cap on each solver output stream.
    pub max_output_bytes: Option<u64>,
}

impl Default for ReplayBudget {
    fn default() -> Self {
        Self {
            overall_timeout: DEFAULT_REPLAY_TIMEOUT,
            turn_timeout: Some(DEFAULT_TURN_TIMEOUT),
            max_output_bytes: Some(super::session::DEFAULT_MAX_OUTPUT_BYTES),
        }
    }
}

/// Where and why replay diverged from the recording.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DeviationReport {
    /// 1-based transcript turn sequence (past-the-end for output the
    /// record never contained).
    pub turn: u64,
    /// Which side diverged (`solver` output vs `user` input echo of
    /// solver state).
    pub direction: String,
    /// Stable reason fragment.
    pub reason: String,
    /// Recorded bytes preview.
    pub expected_preview: Option<String>,
    /// Actual bytes preview.
    pub actual_preview: Option<String>,
}

/// Result of one replay run (pre-report-assembly).
#[derive(Clone, Debug)]
pub struct ReplayOutcome {
    /// I-28 classification.
    pub verdict: InteractiveVerdict,
    /// Transcript turns total.
    pub turns_total: usize,
    /// Turns fully reproduced before stop.
    pub turns_matched: usize,
    /// Deviation detail when `verdict` is `replay_deviated`.
    pub deviation: Option<DeviationReport>,
    /// Solver terminal record.
    pub end: Option<EndRecord>,
    /// Wall-clock duration.
    pub wall_time_ms: u64,
    /// sha256 of the replay solver's program file.
    pub solver_sha256: Option<String>,
    /// Whether it matches the hash pinned in the case (`None` = unknown).
    pub solver_hash_matches: Option<bool>,
    /// Final solver exit info.
    pub exit: Option<ExitInfo>,
}

/// Interactor connection boundary record (local-first §9.2).
///
/// This issue ships the *boundary*: the configured interactor's
/// provenance (config source), pinned target hash, and the execution
/// budget that would apply are recorded on every interactive report.
/// Interactor *execution* — driving solver and interactor against each
/// other — is a later increment; `executed` therefore stays `false`
/// and no verdict is produced from it.
#[derive(Clone, Debug, Serialize)]
pub struct InteractorBoundary {
    /// `interactor` when a checker interactor is configured.
    pub kind: String,
    /// Configured path (unit-relative, as pinned).
    pub path: Option<std::path::PathBuf>,
    /// sha256 pinned at config resolution.
    pub sha256: Option<String>,
    /// Where the checker setting came from.
    pub source: crate::config::SettingSource,
    /// Wall-clock budget that would govern interactor execution.
    pub execution_budget_ms: Option<u64>,
    /// Always `false` in this increment — boundary only.
    pub executed: bool,
    /// Human-readable scope note.
    pub note: String,
}

/// Serializable solver exit snapshot for the wire report.
#[derive(Clone, Debug, Serialize)]
pub struct SolverExitReport {
    /// Process exit code, when it exited normally.
    pub code: Option<i32>,
    /// Terminating signal, when killed by one (Unix).
    pub signal: Option<i32>,
    /// `true` when the harness killed the process (timeout/cancel/limit).
    pub killed: bool,
    /// Wall-clock milliseconds from spawn to reap.
    pub wall_time_ms: u64,
}

impl From<ExitInfo> for SolverExitReport {
    fn from(exit: ExitInfo) -> Self {
        Self {
            code: exit.code,
            signal: exit.signal,
            killed: exit.killed,
            wall_time_ms: u64::try_from(exit.wall_time.as_millis()).unwrap_or(u64::MAX),
        }
    }
}

/// Wire report for `algorithm.interactive.replay`: the I-28 verdict
/// plus the context needed to interpret it (build, solver pin,
/// checker/interactor boundary). Never contains a batch verdict.
#[derive(Clone, Debug, Serialize)]
pub struct InteractiveReport {
    /// Problem directory name.
    pub problem: String,
    /// Official task screen name, when known.
    pub task: Option<String>,
    /// Interactive case name.
    pub case: String,
    /// I-28 classification — never a batch PASS.
    pub verdict: InteractiveVerdict,
    /// Whether the solver build succeeded before replay.
    pub build_ok: bool,
    /// sha256 of the replay solver's program file.
    pub solver_sha256: Option<String>,
    /// Whether it matches the hash pinned in the case (`null` = unknown).
    pub solver_hash_matches: Option<bool>,
    /// Transcript turns total.
    pub turns_total: usize,
    /// Turns reproduced before stop.
    pub turns_matched: usize,
    /// Deviation detail when `verdict` is `replay_deviated`.
    pub deviation: Option<DeviationReport>,
    /// Solver terminal record.
    pub end: Option<EndRecord>,
    /// Final solver exit snapshot, when the process was reaped.
    pub solver_exit: Option<SolverExitReport>,
    /// Wall-clock duration in milliseconds.
    pub wall_time_ms: u64,
    /// Checker selection/provenance (interactor boundary input).
    pub checker: crate::testrun::CheckerReport,
    /// Interactor connection boundary record, when configured.
    pub interactor: Option<InteractorBoundary>,
    /// Non-fatal notes.
    pub warnings: Vec<String>,
}

/// Errors from replay orchestration.
#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    /// Spawn/I/O failure before a verdict could form.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Case document could not be interpreted.
    #[error("invalid case: {0}")]
    InvalidCase(String),
}

/// One replay step derived from the transcript.
enum Step {
    /// Wait for solver stdout to match these bytes next.
    Expect { seq: u64, bytes: Vec<u8> },
    /// Write these bytes to solver stdin.
    Send { seq: u64, bytes: Vec<u8> },
}

/// Replays `case` against `spec`.
///
/// # Errors
///
/// [`ReplayError::Io`] on spawn failure; [`ReplayError::InvalidCase`]
/// on malformed turn payloads. Solver-side outcomes are reported via
/// [`ReplayOutcome::verdict`], not errors.
#[allow(clippy::too_many_lines)] // One sequential step loop; splitting would scatter the deviation bookkeeping.
pub fn replay_case(
    spec: &SolverSpec,
    case: &InteractiveCaseFile,
    budget: &ReplayBudget,
    cancel: &AtomicBool,
) -> Result<ReplayOutcome, ReplayError> {
    let started = Instant::now();
    let solver_pin = SolverPin::from_spec(spec);
    let solver_hash_matches = case.solver.matches_spec(spec);

    let steps = build_steps(case)?;
    let proc = SolverProcess::spawn(
        spec,
        Limits {
            max_output_bytes: budget.max_output_bytes,
        },
    )?;
    let deadline = started + budget.overall_timeout;

    // `pending` holds solver stdout bytes received but not yet matched
    // against a recorded solver turn; `consumed` is the absolute stdout
    // offset already folded into `pending`.
    let mut pending: Vec<u8> = Vec::new();
    let mut consumed = 0_usize;
    let mut matched = 0_usize;
    let mut deviation: Option<DeviationReport> = None;
    let mut incomplete: Option<String> = None;
    let mut exit: Option<ExitInfo> = None;
    // Seq used for post-record deviations.
    let post_seq = case.turns.iter().map(|t| t.seq).max().unwrap_or(0) + 1;

    'steps: for step in &steps {
        match step {
            Step::Send { seq, bytes } => {
                if cancel.load(Ordering::Relaxed) {
                    incomplete = Some("cancelled".to_owned());
                    exit = proc.kill();
                    break 'steps;
                }
                if proc.send(bytes).is_err() {
                    // Solver closed stdin or died before this
                    // recorded input — a genuine divergence.
                    exit = proc.poll_exit();
                    deviation = Some(DeviationReport {
                        turn: *seq,
                        direction: "user".to_owned(),
                        reason: "solver_ended_before_input".to_owned(),
                        expected_preview: preview(bytes),
                        actual_preview: None,
                    });
                    exit = exit.or_else(|| proc.kill());
                    break 'steps;
                }
                matched += 1;
            }
            Step::Expect { seq, bytes } => {
                let turn_deadline = budget
                    .turn_timeout
                    .map_or(deadline, |t| (Instant::now() + t).min(deadline));
                loop {
                    // Fold newly arrived stdout into `pending`.
                    let fresh = proc.stdout_since(consumed);
                    if !fresh.is_empty() {
                        consumed = proc.stdout_len();
                        pending.extend_from_slice(&fresh);
                    }
                    match match_expect(&pending, bytes) {
                        ExpectMatch::Complete => {
                            pending.drain(..bytes.len());
                            matched += 1;
                            break;
                        }
                        ExpectMatch::Waiting => {}
                        ExpectMatch::Diverged { at } => {
                            deviation = Some(DeviationReport {
                                turn: *seq,
                                direction: "solver".to_owned(),
                                reason: "output_mismatch".to_owned(),
                                expected_preview: preview(&bytes[at.min(bytes.len())..]),
                                actual_preview: preview(&pending[at.min(pending.len())..]),
                            });
                            exit = proc.kill();
                            break 'steps;
                        }
                    }
                    if let Some(info) = proc.poll_exit() {
                        // Solver ended mid-turn: matched prefix is a
                        // deviation only when output was still owed.
                        deviation = Some(DeviationReport {
                            turn: *seq,
                            direction: "solver".to_owned(),
                            reason: "solver_exited".to_owned(),
                            expected_preview: preview(bytes),
                            actual_preview: preview(&pending),
                        });
                        exit = Some(info);
                        break 'steps;
                    }
                    if cancel.load(Ordering::Relaxed) {
                        incomplete = Some("cancelled".to_owned());
                        exit = proc.kill();
                        break 'steps;
                    }
                    if proc.output_limit_exceeded() {
                        incomplete = Some("output_limit".to_owned());
                        exit = proc.kill();
                        break 'steps;
                    }
                    if Instant::now() >= turn_deadline || Instant::now() >= deadline {
                        incomplete = Some("timeout".to_owned());
                        exit = proc.kill();
                        break 'steps;
                    }
                    std::thread::sleep(POLL);
                }
            }
        }
    }

    // Mirror the recorded EOF: the manual session closed stdin before
    // the solver exited.
    if deviation.is_none() && incomplete.is_none() && case.end.reason == EndReason::Eof {
        proc.close_stdin();
    }

    // Post-record phase: the solver must exit without producing output
    // the record never contained. `pending` may already hold surplus
    // bytes folded during the last Expect match.
    if deviation.is_none() && incomplete.is_none() && !pending.is_empty() {
        deviation = Some(DeviationReport {
            turn: post_seq,
            direction: "solver".to_owned(),
            reason: "unexpected_output".to_owned(),
            expected_preview: None,
            actual_preview: preview(&pending),
        });
        exit = proc.kill();
    }
    if deviation.is_none() && incomplete.is_none() {
        let grace_deadline = (Instant::now() + EXIT_GRACE).min(deadline);
        loop {
            let fresh = proc.stdout_since(consumed);
            if !fresh.is_empty() {
                deviation = Some(DeviationReport {
                    turn: post_seq,
                    direction: "solver".to_owned(),
                    reason: "unexpected_output".to_owned(),
                    expected_preview: None,
                    actual_preview: preview(&fresh),
                });
                exit = proc.kill();
                break;
            }
            if let Some(info) = proc.poll_exit() {
                exit = Some(info);
                break;
            }
            if cancel.load(Ordering::Relaxed) {
                incomplete = Some("cancelled".to_owned());
                exit = proc.kill();
                break;
            }
            if proc.output_limit_exceeded() {
                incomplete = Some("output_limit".to_owned());
                exit = proc.kill();
                break;
            }
            if Instant::now() >= grace_deadline {
                incomplete = Some("exit_timeout".to_owned());
                exit = proc.kill();
                break;
            }
            std::thread::sleep(POLL);
        }

        // Exit-code parity: only meaningful when the recording pinned
        // a clean exit. Timeout/cancelled recordings carry no stable
        // expectation.
        if deviation.is_none()
            && incomplete.is_none()
            && matches!(case.end.reason, EndReason::Exited | EndReason::Eof)
        {
            if let (Some(recorded), Some(actual)) = (case.end.exit_code, exit.and_then(|e| e.code))
            {
                if recorded != actual {
                    deviation = Some(DeviationReport {
                        turn: post_seq,
                        direction: "solver".to_owned(),
                        reason: "exit_code_mismatch".to_owned(),
                        expected_preview: Some(recorded.to_string()),
                        actual_preview: Some(actual.to_string()),
                    });
                }
            }
        }
    }

    let wall_time_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let end = exit.map(|e| EndRecord {
        reason: if e.killed {
            match incomplete.as_deref() {
                Some("cancelled") => EndReason::Cancelled,
                Some("timeout" | "exit_timeout") => EndReason::Timeout,
                Some("output_limit") => EndReason::OutputLimit,
                _ => EndReason::Killed,
            }
        } else if case.end.reason == EndReason::Eof {
            EndReason::Eof
        } else {
            EndReason::Exited
        },
        exit_code: e.code,
        signal: e.signal,
        wall_time_ms,
        stdout_bytes: u64::try_from(proc.stdout_len()).unwrap_or(u64::MAX),
        stderr_bytes: u64::try_from(proc.stderr_len()).unwrap_or(u64::MAX),
    });

    let verdict = if let Some(dev) = &deviation {
        InteractiveVerdict::ReplayDeviated {
            case: case.name.clone(),
            turn: dev.turn,
            detail: format!("{} at turn {}", dev.reason, dev.turn),
        }
    } else if let Some(reason) = incomplete {
        InteractiveVerdict::Incomplete { reason }
    } else {
        InteractiveVerdict::ReplayMatched
    };

    Ok(ReplayOutcome {
        verdict,
        turns_total: case.turns.len(),
        turns_matched: matched,
        deviation,
        end,
        wall_time_ms,
        solver_sha256: solver_pin.sha256,
        solver_hash_matches,
        exit,
    })
}

enum ExpectMatch {
    /// `pending` already covers the whole expected turn.
    Complete,
    /// `pending` is still a strict prefix of the expected turn.
    Waiting,
    /// First differing byte offset within `pending`.
    Diverged { at: usize },
}

/// Compares accumulated actual bytes (`pending`) against one recorded
/// solver turn (`expected`).
fn match_expect(pending: &[u8], expected: &[u8]) -> ExpectMatch {
    if pending.len() >= expected.len() {
        let head = &pending[..expected.len()];
        if head == expected {
            return ExpectMatch::Complete;
        }
        let at = head
            .iter()
            .zip(expected.iter())
            .position(|(a, b)| a != b)
            .unwrap_or(expected.len().min(pending.len()));
        return ExpectMatch::Diverged { at };
    }
    // pending is shorter: still matching iff it equals the expected
    // prefix.
    if expected.starts_with(pending) {
        ExpectMatch::Waiting
    } else {
        let at = pending
            .iter()
            .zip(expected.iter())
            .position(|(a, b)| a != b)
            .unwrap_or(pending.len());
        ExpectMatch::Diverged { at }
    }
}

fn build_steps(case: &InteractiveCaseFile) -> Result<Vec<Step>, ReplayError> {
    let mut steps = Vec::with_capacity(case.turns.len());
    for turn in &case.turns {
        let bytes = turn.bytes().map_err(ReplayError::InvalidCase)?;
        let step = match turn.direction {
            TurnDirection::Solver => Step::Expect {
                seq: turn.seq,
                bytes,
            },
            TurnDirection::User => Step::Send {
                seq: turn.seq,
                bytes,
            },
        };
        steps.push(step);
    }
    Ok(steps)
}

fn preview(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let mut text = String::from_utf8_lossy(&bytes[..bytes.len().min(PREVIEW_BYTES)]).into_owned();
    if bytes.len() > PREVIEW_BYTES {
        text.push('…');
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::execution::interactive::session::{SessionBudget, run_manual};
    #[cfg(unix)]
    use crate::execution::interactive::transcript::{
        EndRecord, InteractiveCaseFile, SolverPin, Turn, encode_hex,
    };
    use std::collections::BTreeMap;
    #[cfg(unix)]
    use std::collections::VecDeque;
    use std::path::PathBuf;
    #[cfg(unix)]
    use std::sync::atomic::AtomicBool;

    fn solver_spec(program: &str, args: &[&str]) -> SolverSpec {
        SolverSpec {
            program: PathBuf::from(program),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            cwd: None,
            env: BTreeMap::default(),
        }
    }

    /// Records a session against `sh -c SCRIPT` with scripted input,
    /// then returns the case file (unsaved). ~500ms of ticks separate
    /// inputs so solver turns interleave like a human session.
    #[cfg(unix)]
    fn record(script: &str, inputs: Vec<&[u8]>) -> (InteractiveCaseFile, SolverSpec) {
        record_eof(script, inputs, true)
    }

    #[cfg(unix)]
    fn record_eof(
        script: &str,
        inputs: Vec<&[u8]>,
        eof: bool,
    ) -> (InteractiveCaseFile, SolverSpec) {
        let spec = solver_spec("sh", &["-c", script]);
        let mut events = VecDeque::from(
            inputs
                .into_iter()
                .map(|b| super::super::session::UserEvent::Line(b.to_vec()))
                .chain(eof.then_some(super::super::session::UserEvent::Eof))
                .collect::<Vec<_>>(),
        );
        let mut gap = 0_usize;
        let mut input = move || {
            if gap > 0 {
                gap -= 1;
                return super::super::session::UserEvent::Tick;
            }
            if let Some(event) = events.pop_front() {
                gap = 50; // ~500ms at the 10ms poll slice
                return event;
            }
            super::super::session::UserEvent::Tick
        };
        let mut out = Vec::new();
        let mut err = Vec::new();
        let cancel = AtomicBool::new(false);
        let outcome = run_manual(
            &spec,
            &SessionBudget {
                overall_timeout: Duration::from_secs(10),
                ..SessionBudget::default()
            },
            &mut input,
            &mut out,
            &mut err,
            &cancel,
            None,
            None,
        )
        .expect("record");
        let case = InteractiveCaseFile::new("rec", &spec, outcome.turns, outcome.end);
        (case, spec)
    }

    #[cfg(unix)]
    fn replay(case: &InteractiveCaseFile, spec: &SolverSpec) -> ReplayOutcome {
        replay_case(
            spec,
            case,
            &ReplayBudget {
                overall_timeout: Duration::from_secs(10),
                turn_timeout: Some(Duration::from_secs(5)),
                ..ReplayBudget::default()
            },
            &AtomicBool::new(false),
        )
        .expect("replay")
    }

    /// The L09 shape: multi-turn manual record → replay match.
    #[cfg(unix)]
    #[test]
    fn record_then_replay_matches() {
        let script =
            "printf 'n? '; read a; echo \"a=$a\"; printf 'm? '; read b; echo \"b=$b\"; echo done";
        let (case, spec) = record(script, vec![b"3\n", b"4\n"]);
        assert!(case.turns.len() >= 4, "turns: {:?}", case.turns);
        let outcome = replay(&case, &spec);
        assert_eq!(
            outcome.verdict,
            InteractiveVerdict::ReplayMatched,
            "deviation: {:?}",
            outcome.deviation
        );
        assert_eq!(outcome.turns_matched, case.turns.len());
    }

    #[cfg(unix)]
    #[test]
    fn replay_stops_and_reports_on_deviation() {
        // Record against the cooperative solver, replay against one
        // that answers differently on the second turn.
        let script = "printf 'q> '; read a; echo \"ok:$a\"";
        let (case, _) = record(script, vec![b"x\n"]);
        let bad = solver_spec("sh", &["-c", "printf 'q> '; read a; echo \"DIFFERENT:$a\""]);
        let outcome = replay(&case, &bad);
        match outcome.verdict {
            InteractiveVerdict::ReplayDeviated { turn, .. } => {
                assert!(turn >= 1);
            }
            other => panic!("expected replay_deviated, got {other:?}"),
        }
        assert!(outcome.deviation.is_some());
        assert!(outcome.turns_matched < case.turns.len());
    }

    #[cfg(unix)]
    #[test]
    fn replay_reports_solver_early_exit() {
        // Recorded solver prints two prompts; replay solver exits
        // after the first.
        let script = "printf 'one '; read a; echo \"r1:$a\"; printf 'two '; read b; echo \"r2:$b\"";
        let (case, _) = record(script, vec![b"1\n", b"2\n"]);
        let early = solver_spec(
            "sh",
            &["-c", "printf 'one '; read a; echo \"r1:$a\"; exit 0"],
        );
        let outcome = replay(&case, &early);
        assert!(matches!(
            outcome.verdict,
            InteractiveVerdict::ReplayDeviated { .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn replay_unexpected_extra_output_deviates() {
        let script = "printf 'q> '; read a; echo \"ok:$a\"";
        let (case, _) = record(script, vec![b"x\n"]);
        let noisy = solver_spec(
            "sh",
            &["-c", "printf 'q> '; read a; echo \"ok:$a\"; echo EXTRA"],
        );
        let outcome = replay(&case, &noisy);
        assert!(matches!(
            outcome.verdict,
            InteractiveVerdict::ReplayDeviated { .. }
        ));
        assert_eq!(
            outcome.deviation.as_ref().map(|d| d.reason.as_str()),
            Some("unexpected_output")
        );
    }

    #[cfg(unix)]
    #[test]
    fn replay_timeout_is_incomplete_not_deviated() {
        // Handcrafted case expecting solver output that never arrives:
        // the turn wait hits its timeout → `incomplete`, never a
        // false deviation or match.
        let case = InteractiveCaseFile {
            format: super::super::transcript::FORMAT.to_owned(),
            name: "slow".to_owned(),
            origin: super::super::transcript::ORIGIN_MANUAL.to_owned(),
            solver: SolverPin {
                program: "sh".to_owned(),
                args: vec![],
                sha256: None,
            },
            recorded_at_unix: 0,
            turns: vec![Turn {
                seq: 1,
                direction: TurnDirection::Solver,
                at_ms: 0,
                text: "never arrives\n".to_owned(),
                data: encode_hex(b"never arrives\n"),
            }],
            end: EndRecord {
                reason: EndReason::Exited,
                exit_code: Some(0),
                signal: None,
                wall_time_ms: 1,
                stdout_bytes: 14,
                stderr_bytes: 0,
            },
        };
        let stuck = solver_spec("sh", &["-c", "sleep 5"]);
        let outcome = replay_case(
            &stuck,
            &case,
            &ReplayBudget {
                overall_timeout: Duration::from_secs(10),
                turn_timeout: Some(Duration::from_millis(200)),
                ..ReplayBudget::default()
            },
            &AtomicBool::new(false),
        )
        .expect("replay");
        assert_eq!(
            outcome.verdict,
            InteractiveVerdict::Incomplete {
                reason: "timeout".to_owned()
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn replay_solver_awaiting_input_is_incomplete() {
        // Recorded session ended on solver exit; the replay solver
        // instead waits for more input — the post-record grace expires
        // → `incomplete`, not a match.
        let script = "printf 'q> '; read a; echo \"ok:$a\"";
        let (case, _) = record_eof(script, vec![b"x\n"], false);
        assert_eq!(case.end.reason, EndReason::Exited);
        let stuck = solver_spec(
            "sh",
            &["-c", "printf 'q> '; read a; echo \"ok:$a\"; read b"],
        );
        let outcome = replay_case(
            &stuck,
            &case,
            &ReplayBudget {
                overall_timeout: Duration::from_secs(2),
                turn_timeout: Some(Duration::from_secs(5)),
                ..ReplayBudget::default()
            },
            &AtomicBool::new(false),
        )
        .expect("replay");
        assert_eq!(
            outcome.verdict,
            InteractiveVerdict::Incomplete {
                reason: "exit_timeout".to_owned()
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn replay_cancel_is_incomplete() {
        let script = "printf 'q> '; read a; echo \"ok:$a\"";
        let (case, spec) = record(script, vec![b"x\n"]);
        let cancel = AtomicBool::new(true); // already cancelled
        let outcome = replay_case(&spec, &case, &ReplayBudget::default(), &cancel).expect("replay");
        assert!(matches!(
            outcome.verdict,
            InteractiveVerdict::Incomplete { .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn replay_spawn_failure_is_error_not_verdict() {
        let script = "true";
        let (case, _) = record(script, vec![]);
        let missing = solver_spec("/nonexistent/solver-binary", &[]);
        let result = replay_case(
            &missing,
            &case,
            &ReplayBudget::default(),
            &AtomicBool::new(false),
        );
        assert!(result.is_err());
    }

    #[test]
    fn verdict_serializes_i28_labels() {
        let json = serde_json::to_value(InteractiveVerdict::ReplayMatched).expect("json");
        assert_eq!(json, serde_json::json!("replay_matched"));
        let json = serde_json::to_value(InteractiveVerdict::ManualCompleted).expect("json");
        assert_eq!(json, serde_json::json!("manual_completed"));
    }
}
