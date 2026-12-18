//! Machine/human output separation (use-cases.md 操作モデルの原則,
//! product.md C-12).
//!
//! `--json` emits one unadorned JSON document on stdout — safe to pipe.
//! Human output is pretty text on stdout; diagnostics and errors always
//! go to stderr. The two never mix: JSON mode suppresses all human
//! rendering, including progress notes.

pub(crate) mod bound_display;

use std::io::{self, Write};

/// How a command renders its result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Output {
    /// Pretty text for humans (default).
    #[default]
    Human,
    /// Single unadorned JSON document on stdout.
    Json,
}

/// Writes `value` as compact JSON followed by a newline.
///
/// # Errors
///
/// Returns an [`io::Error`] when serialization or the write fails.
pub fn write_json(value: &serde_json::Value) -> io::Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, value)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    out.write_all(b"\n")
}

/// Emits a command result in the requested mode: JSON verbatim, or the
/// human rendering produced by `render`.
///
/// # Errors
///
/// Propagates [`write_json`] failures; `render` is infallible by
/// convention (rendering problems are bugs, not user errors).
pub fn emit(output: Output, value: &serde_json::Value, render: impl FnOnce(&serde_json::Value)) {
    match output {
        Output::Json => {
            if let Err(err) = write_json(value) {
                eprintln!("error: cannot write JSON output: {err}");
                std::process::exit(1);
            }
        }
        Output::Human => render(value),
    }
}
