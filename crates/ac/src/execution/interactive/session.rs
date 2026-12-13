//! Manual interactive session loop (issue #503, local-first §9.1).
//!
//! The user answers solver prompts turn by turn in their own
//! terminal; every solver stdout chunk and every submitted input is
//! recorded as a direction-tagged [`Turn`]. The session handles the
//! required edge cases explicitly:
//!
//! - **flush**: every user submission is written *and* flushed before
//!   the loop continues, so line-buffered solvers see it immediately;
//! - **input wait vs. official TLE**: waiting for the *user* never
//!   counts against the solver — the only clock is
//!   [`SessionBudget::overall_timeout`], and solver-side waiting is
//!   never labelled a time limit;
//! - **EOF**: [`UserEvent::Eof`] closes the solver's stdin;
//! - **abnormal exit / output limit / cancel**: the process is killed
//!   and always reaped; the end reason records which fired.
//!
//! Input arrives through `next_input`, a poll-style callback returning
//! [`UserEvent::Tick`] when nothing is pending. This keeps the loop
//! responsive to solver output, timeouts, and cancellation without
//! blocking on the user — the CLI feeds it from a stdin reader thread,
//! tests feed it a script.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::process::{ExitInfo, Limits, SolverProcess, SolverSpec};
use super::transcript::{EndReason, EndRecord, Turn, TurnDirection, encode_hex};

/// Default overall session budget: generous enough for human
/// interaction, bounded so a forgotten session cannot run forever.
pub const DEFAULT_OVERALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Default per-stream output cap, mirroring the batch runner.
pub const DEFAULT_MAX_OUTPUT_BYTES: u64 = 64 * 1024 * 1024;
/// Poll slice for the session loop.
const TICK: Duration = Duration::from_millis(10);

/// Runtime budget for a manual session.
#[derive(Clone, Copy, Debug)]
pub struct SessionBudget {
    /// Whole-session wall-clock cap. There is deliberately no
    /// per-turn input timeout: waiting for the human is not solver
    /// waiting and must not be conflated with an official TLE.
    pub overall_timeout: Duration,
    /// Cap on each of solver stdout and stderr.
    pub max_output_bytes: Option<u64>,
}

impl Default for SessionBudget {
    fn default() -> Self {
        Self {
            overall_timeout: DEFAULT_OVERALL_TIMEOUT,
            max_output_bytes: Some(DEFAULT_MAX_OUTPUT_BYTES),
        }
    }
}

/// One poll of the user-input side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UserEvent {
    /// Bytes the user submitted; the session ensures a trailing
    /// newline before writing them to solver stdin.
    Line(Vec<u8>),
    /// The user's stdin reached EOF; the solver's stdin is closed.
    Eof,
    /// Nothing pending; the loop re-checks solver state.
    Tick,
}

/// Result of a finished manual session.
#[derive(Clone, Debug)]
pub struct SessionOutcome {
    /// Ordered turns plus terminal record — feed to
    /// [`InteractiveCaseFile::new`] + [`super::transcript::save_case`]
    /// to persist, or discard for a play-only session.
    pub turns: Vec<Turn>,
    /// How the session ended.
    pub end: EndRecord,
    /// Final solver exit info, when the process was reaped.
    pub exit: Option<ExitInfo>,
}

impl SessionOutcome {
    /// I-28 classification of this session. Only clean endings map to
    /// `manual_completed`; every harness-forced end is `incomplete`.
    #[must_use]
    pub fn verdict(&self) -> super::InteractiveVerdict {
        match self.end.reason {
            EndReason::Exited | EndReason::Eof => super::InteractiveVerdict::ManualCompleted,
            EndReason::Cancelled => super::InteractiveVerdict::Incomplete {
                reason: "cancelled".to_owned(),
            },
            EndReason::Timeout => super::InteractiveVerdict::Incomplete {
                reason: "timeout".to_owned(),
            },
            EndReason::OutputLimit => super::InteractiveVerdict::Incomplete {
                reason: "output_limit".to_owned(),
            },
            EndReason::Killed => super::InteractiveVerdict::Incomplete {
                reason: "killed".to_owned(),
            },
        }
    }
}

/// Runs one manual interactive session to completion.
///
/// - `next_input` is polled each loop iteration; returning
///   [`UserEvent::Tick`] yields control back after [`TICK`].
/// - `display` receives solver stdout plus session prompts; `diagnostics`
///   receives solver stderr. The streams are never merged.
/// - `cancel` requests termination (e.g. SIGINT via the CLI); the
///   solver is killed and reaped before returning.
/// - `prompt`, when set, is written to `display` whenever the session
///   is idle waiting for the next user event.
/// - `observer`, when set, is invoked with each recorded [`Turn`] as
///   soon as it lands — the CLI uses it to stream per-turn progress
///   to observing clients before the session finishes (#504).
///
/// # Errors
///
/// Returns the underlying [`std::io::Error`] when the solver cannot be
/// spawned or a display stream fails. Solver-side I/O failures surface
/// through the end record instead.
#[allow(clippy::too_many_lines)] // One event loop; the interleaved I/O bookkeeping is the session's core.
#[allow(clippy::too_many_arguments)] // Each parameter is a distinct session concern.
pub fn run_manual(
    spec: &SolverSpec,
    budget: &SessionBudget,
    next_input: &mut dyn FnMut() -> UserEvent,
    display: &mut dyn Write,
    diagnostics: &mut dyn Write,
    cancel: &AtomicBool,
    prompt: Option<&str>,
    mut observer: Option<&mut dyn FnMut(&Turn)>,
) -> std::io::Result<SessionOutcome> {
    let proc = SolverProcess::spawn(
        spec,
        Limits {
            max_output_bytes: budget.max_output_bytes,
        },
    )?;
    let started = Instant::now();
    let deadline = started + budget.overall_timeout;

    let mut turns: Vec<Turn> = Vec::new();
    let mut seq = 0_u64;
    // Solver stdout received since the last recorded turn boundary.
    let mut pending_solver: Vec<u8> = Vec::new();
    let mut user_eof = false;
    let mut prompt_shown = false;

    // Fold buffered solver output into one solver turn.
    macro_rules! flush_solver_turn {
        () => {
            if !pending_solver.is_empty() {
                seq += 1;
                turns.push(Turn {
                    seq,
                    direction: TurnDirection::Solver,
                    at_ms: millis(started),
                    text: String::from_utf8_lossy(&pending_solver).into_owned(),
                    data: encode_hex(&pending_solver),
                });
                pending_solver.clear();
                if let Some(observe) = observer.as_deref_mut() {
                    observe(turns.last().expect("just pushed"));
                }
            }
        };
    }

    let (reason, exit) = loop {
        if cancel.load(Ordering::Relaxed) {
            break (EndReason::Cancelled, proc.kill());
        }
        if Instant::now() >= deadline {
            break (EndReason::Timeout, proc.kill());
        }
        if proc.output_limit_exceeded() {
            break (EndReason::OutputLimit, proc.kill());
        }
        if let Some(info) = proc.poll_exit() {
            break (
                if user_eof {
                    EndReason::Eof
                } else {
                    EndReason::Exited
                },
                Some(info),
            );
        }

        // Forward fresh solver output; stdout feeds both the display
        // and the pending transcript turn, stderr only diagnostics.
        let out = proc.take_stdout();
        if !out.is_empty() {
            pending_solver.extend_from_slice(&out);
            display.write_all(&out)?;
            display.flush()?;
            prompt_shown = false;
        }
        let err = proc.take_stderr();
        if !err.is_empty() {
            diagnostics.write_all(&err)?;
            diagnostics.flush()?;
        }

        match next_input() {
            UserEvent::Line(mut bytes) => {
                if !bytes.ends_with(b"\n") {
                    bytes.push(b'\n');
                }
                flush_solver_turn!();
                seq += 1;
                turns.push(Turn {
                    seq,
                    direction: TurnDirection::User,
                    at_ms: millis(started),
                    text: String::from_utf8_lossy(&bytes).into_owned(),
                    data: encode_hex(&bytes),
                });
                if let Some(observe) = observer.as_deref_mut() {
                    observe(turns.last().expect("just pushed"));
                }
                // A closed/broken stdin means the solver is gone or
                // closing; the exit check above catches it next pass.
                let _ = proc.send(&bytes);
                prompt_shown = false;
            }
            UserEvent::Eof => {
                if !user_eof {
                    user_eof = true;
                    proc.close_stdin();
                }
            }
            UserEvent::Tick => {
                if let Some(prompt) = prompt {
                    if !prompt_shown {
                        display.write_all(prompt.as_bytes())?;
                        display.flush()?;
                        prompt_shown = true;
                    }
                }
                std::thread::sleep(TICK);
            }
        }
    };

    // Final drain so the transcript keeps the solver's last words.
    let out = proc.take_stdout();
    if !out.is_empty() {
        pending_solver.extend_from_slice(&out);
        let _ = display.write_all(&out);
        let _ = display.flush();
    }
    let err = proc.take_stderr();
    if !err.is_empty() {
        let _ = diagnostics.write_all(&err);
        let _ = diagnostics.flush();
    }
    flush_solver_turn!();

    let wall_time_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    Ok(SessionOutcome {
        turns,
        end: EndRecord {
            reason,
            exit_code: exit.and_then(|e| e.code),
            signal: exit.and_then(|e| e.signal),
            wall_time_ms,
            stdout_bytes: u64::try_from(proc.stdout_len()).unwrap_or(u64::MAX),
            stderr_bytes: u64::try_from(proc.stderr_len()).unwrap_or(u64::MAX),
        },
        exit,
    })
}

fn millis(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::execution::interactive::transcript::EndReason as Reason;
    use std::collections::BTreeMap;

    fn spec(program: &str, args: &[&str]) -> SolverSpec {
        SolverSpec {
            program: std::path::PathBuf::from(program),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            cwd: None,
            env: BTreeMap::default(),
        }
    }

    /// Scripted input: replays `events`, then ticks so the loop can
    /// observe solver exit, then EOFs forever. `gap` ticks are inserted
    /// after each event so the solver can produce its turn before the
    /// next scripted input arrives (mimicking a human reading output).
    fn scripted_input(events: Vec<UserEvent>, gap: usize) -> impl FnMut() -> UserEvent {
        let mut events = std::collections::VecDeque::from(events);
        let mut ticks = 0_usize;
        let mut since_event = gap;
        move || {
            if since_event > 0 {
                since_event -= 1;
                ticks += 1;
                return UserEvent::Tick;
            }
            if let Some(event) = events.pop_front() {
                since_event = gap;
                return event;
            }
            ticks += 1;
            if ticks > 2_000 {
                UserEvent::Eof
            } else {
                UserEvent::Tick
            }
        }
    }

    #[cfg(unix)]
    fn run_script(
        solver: &SolverSpec,
        events: Vec<UserEvent>,
        budget: &SessionBudget,
    ) -> SessionOutcome {
        // ~1s of ticks between scripted inputs: enough for `sh`
        // solvers to print their prompts.
        let mut input = scripted_input(events, 100);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let cancel = AtomicBool::new(false);
        run_manual(
            solver, budget, &mut input, &mut out, &mut err, &cancel, None, None,
        )
        .expect("session")
    }

    /// A solver that prints a prompt, reads one line, prints the
    /// answer, then exits — the acceptance multi-turn shape, twice.
    #[cfg(unix)]
    const ECHO_SOLVER: &str = "printf 'p1> '; read a; printf 'got %s\\n' \"$a\"; printf 'p2> '; read b; printf 'got %s\\n' \"$b\"";

    #[cfg(unix)]
    #[test]
    fn records_multi_turn_session() {
        let solver = spec("sh", &["-c", ECHO_SOLVER]);
        let outcome = run_script(
            &solver,
            vec![
                UserEvent::Line(b"first\n".to_vec()),
                UserEvent::Line(b"second\n".to_vec()),
            ],
            &SessionBudget {
                overall_timeout: Duration::from_secs(10),
                ..SessionBudget::default()
            },
        );
        assert_eq!(outcome.end.reason, Reason::Exited);
        assert_eq!(outcome.end.exit_code, Some(0));
        // solver, user, solver, user, solver turns (output may merge).
        let solver_turns = outcome
            .turns
            .iter()
            .filter(|t| t.direction == TurnDirection::Solver)
            .count();
        let user_turns = outcome
            .turns
            .iter()
            .filter(|t| t.direction == TurnDirection::User)
            .count();
        assert_eq!(user_turns, 2);
        assert!(solver_turns >= 2, "turns: {:?}", outcome.turns);
        let text: String = outcome
            .turns
            .iter()
            .map(|t| t.text.as_str())
            .collect::<Vec<_>>()
            .join("");
        assert!(text.contains("p1>"), "{text}");
        assert!(text.contains("got first"), "{text}");
        assert!(text.contains("p2>"), "{text}");
        assert!(text.contains("got second"), "{text}");
        assert_eq!(
            outcome.verdict(),
            super::super::InteractiveVerdict::ManualCompleted
        );
    }

    #[cfg(unix)]
    #[test]
    fn eof_closes_stdin_and_records_eof() {
        // `cat` exits when stdin hits EOF.
        let solver = spec("cat", &[]);
        let outcome = run_script(
            &solver,
            vec![UserEvent::Line(b"data\n".to_vec()), UserEvent::Eof],
            &SessionBudget {
                overall_timeout: Duration::from_secs(10),
                ..SessionBudget::default()
            },
        );
        assert_eq!(outcome.end.reason, Reason::Eof);
        assert_eq!(outcome.end.exit_code, Some(0));
        let echoed = outcome
            .turns
            .iter()
            .filter(|t| t.direction == TurnDirection::Solver)
            .map(|t| t.text.as_str())
            .collect::<String>();
        assert!(echoed.contains("data"), "{echoed}");
    }

    #[cfg(unix)]
    #[test]
    fn cancel_kills_and_reports_incomplete() {
        let solver = spec("sleep", &["30"]);
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        // Flip the flag from another thread shortly after start.
        let flag = std::sync::Arc::clone(&cancel);
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            flag.store(true, Ordering::Relaxed);
        });
        let mut input = scripted_input(vec![], 0);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let outcome = run_manual(
            &solver,
            &SessionBudget::default(),
            &mut input,
            &mut out,
            &mut err,
            &cancel,
            None,
            None,
        )
        .expect("session");
        canceller.join().expect("join");
        assert_eq!(outcome.end.reason, Reason::Cancelled);
        assert_eq!(
            outcome.verdict(),
            super::super::InteractiveVerdict::Incomplete {
                reason: "cancelled".to_owned()
            }
        );
        assert!(outcome.exit.is_some_and(|e| e.killed));
    }

    #[cfg(unix)]
    #[test]
    fn timeout_kills_runaway_solver() {
        let solver = spec("sleep", &["30"]);
        let outcome = run_script(
            &solver,
            vec![],
            &SessionBudget {
                overall_timeout: Duration::from_millis(150),
                ..SessionBudget::default()
            },
        );
        assert_eq!(outcome.end.reason, Reason::Timeout);
        assert_eq!(
            outcome.verdict(),
            super::super::InteractiveVerdict::Incomplete {
                reason: "timeout".to_owned()
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn abnormal_exit_is_recorded_not_passed() {
        let solver = spec("sh", &["-c", "echo boom; exit 3"]);
        let outcome = run_script(
            &solver,
            vec![],
            &SessionBudget {
                overall_timeout: Duration::from_secs(10),
                ..SessionBudget::default()
            },
        );
        assert_eq!(outcome.end.reason, Reason::Exited);
        assert_eq!(outcome.end.exit_code, Some(3));
        // Manual completion is recorded, but exit!=0 stays visible in
        // the end record; verdict is still only `manual_completed`
        // (I-28: manual end is never a correctness claim).
        assert_eq!(
            outcome.verdict(),
            super::super::InteractiveVerdict::ManualCompleted
        );
    }

    #[cfg(unix)]
    #[test]
    fn output_limit_kills_and_reports() {
        let solver = spec("yes", &[]);
        let outcome = run_script(
            &solver,
            vec![],
            &SessionBudget {
                overall_timeout: Duration::from_secs(10),
                max_output_bytes: Some(4096),
            },
        );
        assert_eq!(outcome.end.reason, Reason::OutputLimit);
        assert_eq!(
            outcome.verdict(),
            super::super::InteractiveVerdict::Incomplete {
                reason: "output_limit".to_owned()
            }
        );
    }
}
