//! Terminal presentation layer.
//!
//! One [`Ui`] value decides once per invocation whether ANSI color,
//! OSC 8 links, and the stderr spinner may emit control characters:
//! they require a TTY, no `NO_COLOR`, a non-`dumb` `TERM`, and a
//! non-`--json` invocation. Piped output, `NO_COLOR=1`, and `--json`
//! therefore stay byte-clean for machines.

use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const RESET: &str = "\x1b[0m";
const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const SPINNER_PERIOD: Duration = Duration::from_millis(90);

/// Semantic paint kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// Success (`ok`, `PASS`, `AC`).
    Ok,
    /// Warning (`warn`, `WJ`).
    Warn,
    /// Failure (`FAIL`, `WA`, `error`).
    Err,
    /// Auxiliary text.
    Dim,
    /// Links and accents.
    Cyan,
    /// Emphasis.
    Bold,
}

/// Presentation capabilities for one command invocation.
#[derive(Clone, Copy, Debug)]
pub struct Ui {
    color: bool,
    motion: bool,
}

impl Ui {
    /// Detects capabilities from the process environment.
    #[must_use]
    pub fn detect(json: bool) -> Self {
        let (color, motion) = decide(DetectInput {
            json,
            stdout_tty: io::stdout().is_terminal(),
            stderr_tty: io::stderr().is_terminal(),
            no_color: std::env::var_os("NO_COLOR").is_some(),
            dumb_term: std::env::var("TERM").is_ok_and(|t| t == "dumb"),
        });
        Self { color, motion }
    }

    /// Forced capabilities (tests).
    #[cfg(test)]
    #[must_use]
    pub fn forced(color: bool, motion: bool) -> Self {
        Self { color, motion }
    }

    /// Paints `text` with `style` when color is enabled.
    #[must_use]
    pub fn paint(self, text: &str, style: Style) -> String {
        if !self.color {
            return text.to_owned();
        }
        let code = match style {
            Style::Ok => "32",
            Style::Warn => "33",
            Style::Err => "31",
            Style::Dim => "2",
            Style::Cyan => "36",
            Style::Bold => "1",
        };
        format!("\x1b[{code}m{text}{RESET}")
    }

    /// Success-styled text.
    #[must_use]
    pub fn ok(self, text: &str) -> String {
        self.paint(text, Style::Ok)
    }

    /// Error-styled text.
    #[must_use]
    pub fn err(self, text: &str) -> String {
        self.paint(text, Style::Err)
    }

    /// Dim auxiliary text.
    #[must_use]
    pub fn dim(self, text: &str) -> String {
        self.paint(text, Style::Dim)
    }

    /// Cyan accent text.
    #[must_use]
    pub fn cyan(self, text: &str) -> String {
        self.paint(text, Style::Cyan)
    }

    /// OSC 8 clickable link showing `label`; falls back to
    /// `label (url)` (or the bare URL when they match) without color.
    #[must_use]
    pub fn link(self, url: &str, label: &str) -> String {
        if self.color {
            format!("\x1b]8;;{url}\x1b\\{label}\x1b]8;;\x1b\\")
        } else if label == url {
            url.to_owned()
        } else {
            format!("{label} ({url})")
        }
    }

    /// Verdict code with its semantic color (`AC` green, `WJ` yellow,
    /// failure codes red).
    #[must_use]
    pub fn verdict(self, code: &str) -> String {
        let style = match code {
            "AC" => Style::Ok,
            "WJ" | "WR" => Style::Warn,
            "WA" | "TLE" | "MLE" | "RE" | "CE" | "IE" | "OLE" | "QLE" | "CLE" => Style::Err,
            _ => Style::Dim,
        };
        self.paint(code, style)
    }

    /// Starts a spinner on stderr; inert when motion is disabled.
    #[must_use]
    pub fn spinner(self, phase: &str) -> Spinner {
        Spinner::start(self.motion, phase.to_owned())
    }
}

/// Raw capability inputs, factored out for tests.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy)]
struct DetectInput {
    json: bool,
    stdout_tty: bool,
    stderr_tty: bool,
    no_color: bool,
    dumb_term: bool,
}

/// Pure capability decision.
fn decide(input: DetectInput) -> (bool, bool) {
    let allowed = !input.json && !input.no_color && !input.dumb_term;
    (allowed && input.stdout_tty, allowed && input.stderr_tty)
}

/// Elapsed-time rendering: `12.3s`, or `1m05s` past a minute.
#[must_use]
pub fn fmt_elapsed(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{:.1}s", d.as_secs_f64())
    } else {
        format!("{}m{:02}s", secs / 60, secs % 60)
    }
}

/// Non-blocking stderr spinner with phase text and elapsed time.
///
/// Dropping (or [`Spinner::finish`]) stops the thread and clears the
/// line so the final result prints cleanly. When motion is disabled
/// the spinner is inert and writes nothing.
pub struct Spinner {
    active: bool,
    stop: Arc<AtomicBool>,
    phase: Arc<Mutex<String>>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl Spinner {
    fn start(motion: bool, phase: String) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let shared_phase = Arc::new(Mutex::new(phase));
        let handle = if motion {
            let stop = Arc::clone(&stop);
            let phase = Arc::clone(&shared_phase);
            let started = Instant::now();
            std::thread::Builder::new()
                .name("atc-spinner".to_owned())
                .spawn(move || {
                    let mut frame = 0usize;
                    while !stop.load(Ordering::Relaxed) {
                        let line = {
                            let phase = phase
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .clone();
                            format!(
                                "\r\x1b[2K{} {} ({})",
                                FRAMES[frame % FRAMES.len()],
                                phase,
                                fmt_elapsed(started.elapsed())
                            )
                        };
                        {
                            let mut err = io::stderr().lock();
                            let _ = write!(err, "{line}");
                            let _ = err.flush();
                        }
                        frame += 1;
                        std::thread::sleep(SPINNER_PERIOD);
                    }
                })
                .ok()
        } else {
            None
        };
        Self {
            active: motion,
            stop,
            phase: shared_phase,
            handle: Mutex::new(handle),
        }
    }

    /// Updates the phase text shown next to the spinner.
    pub fn set_phase(&self, phase: impl Into<String>) {
        *self
            .phase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = phase.into();
    }

    /// Prints `line` on stderr without corrupting the spinner frame:
    /// clears the current line first, then the spinner redraws on its
    /// next tick. Falls back to a plain `eprintln` when inert.
    pub fn println(&self, line: &str) {
        if !self.active {
            eprintln!("{line}");
            return;
        }
        let mut err = io::stderr().lock();
        let _ = write!(err, "\r\x1b[2K{line}\n");
        let _ = err.flush();
    }

    /// Prints a result on stdout while keeping the spinner off its line.
    pub(crate) fn print_result(&self, line: &str) {
        if self.active {
            let mut err = io::stderr().lock();
            let _ = write!(err, "\r\x1b[2K");
            let _ = err.flush();
            println!("{line}");
        } else {
            println!("{line}");
        }
    }

    /// Stops the spinner and clears its line.
    pub fn finish(self) {
        self.halt();
    }

    fn halt(&self) {
        if !self.active {
            return;
        }
        self.stop.store(true, Ordering::Relaxed);
        let handle = self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
        let mut err = io::stderr().lock();
        let _ = write!(err, "\r\x1b[2K");
        let _ = err.flush();
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        self.halt();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::fn_params_excessive_bools)]
    fn input(json: bool, out: bool, err: bool, nc: bool, dumb: bool) -> DetectInput {
        DetectInput {
            json,
            stdout_tty: out,
            stderr_tty: err,
            no_color: nc,
            dumb_term: dumb,
        }
    }

    #[test]
    fn decide_matrix() {
        // TTY + no NO_COLOR + non-json → both enabled.
        assert_eq!(decide(input(false, true, true, false, false)), (true, true));
        // --json disables everything even on a TTY.
        assert_eq!(
            decide(input(true, true, true, false, false)),
            (false, false)
        );
        // NO_COLOR disables everything.
        assert_eq!(
            decide(input(false, true, true, true, false)),
            (false, false)
        );
        // dumb TERM disables everything.
        assert_eq!(
            decide(input(false, true, true, false, true)),
            (false, false)
        );
        // Piped stdout kills color but stderr may still animate.
        assert_eq!(
            decide(input(false, false, true, false, false)),
            (false, true)
        );
        // Piped stderr kills motion but stdout may still color.
        assert_eq!(
            decide(input(false, true, false, false, false)),
            (true, false)
        );
    }

    #[test]
    fn plain_ui_emits_no_escapes() {
        let ui = Ui::forced(false, false);
        assert_eq!(ui.paint("hi", Style::Ok), "hi");
        assert!(!ui.ok("ok").contains('\x1b'));
        assert!(!ui.verdict("AC").contains('\x1b'));
        assert_eq!(ui.link("https://x", "https://x"), "https://x");
        assert_eq!(ui.link("https://x", "label"), "label (https://x)");
    }

    #[test]
    fn color_ui_emits_ansi_and_osc8() {
        let ui = Ui::forced(true, true);
        assert!(ui.paint("hi", Style::Ok).contains("\x1b[32m"));
        assert!(ui.verdict("AC").contains("\x1b[32m"));
        assert!(ui.verdict("WA").contains("\x1b[31m"));
        assert!(ui.verdict("WJ").contains("\x1b[33m"));
        assert!(ui.link("https://x", "label").contains("\x1b]8;;https://x"));
    }

    #[test]
    fn spinner_inert_without_motion() {
        let ui = Ui::forced(true, false);
        let spinner = ui.spinner("phase");
        spinner.set_phase("other");
        spinner.finish(); // must not panic or write control chars
    }

    #[test]
    fn elapsed_format() {
        assert_eq!(fmt_elapsed(Duration::from_millis(12340)), "12.3s");
        assert_eq!(fmt_elapsed(Duration::from_secs(65)), "1m05s");
    }
}
