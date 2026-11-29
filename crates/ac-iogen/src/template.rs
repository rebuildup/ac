//! Vendored reader substrates and prefix extraction.
//!
//! The four files under `templates/` are byte-identical to atcoder-kit
//! `27c79d7f9dffd5fd382f019ae778d8a1097f37bd`
//! `rust/templates/`. They are crate-owned assets: nothing here reads
//! `.reference/` or any external checkout at build or run time. The
//! pinned upstream copies under `tests/fixtures/atcoder-kit-27c79d7/`
//! exist solely so tests can prove the generated reader prefix still
//! matches the compat-verified kit text (ADR-0010 D-3).

use crate::style::IoStyle;

const CONTEST: &str = include_str!("../templates/contest.rs");
const ABC: &str = include_str!("../templates/abc.rs");
const LINE_INPUT: &str = include_str!("../templates/line_input.rs");
const PROCONIO: &str = include_str!("../templates/proconio.rs");

/// Full vendored template source for `style` (including its placeholder
/// `fn main`, which generation always replaces).
#[must_use]
pub(crate) fn template_source(style: IoStyle) -> &'static str {
    match style {
        IoStyle::Token => CONTEST,
        IoStyle::Scanner => ABC,
        IoStyle::Line => LINE_INPUT,
        IoStyle::Proconio => PROCONIO,
    }
}

/// Everything before the last `fn main` in the template: the reader
/// substrate that generated skeletons inherit verbatim.
///
/// # Panics
///
/// Panics if a vendored template no longer contains `fn main`; the
/// fixtures test guards this invariant.
#[must_use]
pub(crate) fn reader_prefix(style: IoStyle) -> String {
    let src = template_source(style);
    let idx = src
        .rfind("fn main")
        .expect("vendored template must contain `fn main`");
    src[..idx].to_owned()
}
