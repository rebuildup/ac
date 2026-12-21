//! Per-selected-problem detail data: sample-case I/O previews
//! merged with the latest test results. Problem constraints
//! (time/memory limit, score) live in `problem.json` and are read
//! from [`crate::workspace::ProblemRef::info`] directly.
//! Split from `mod.rs` for the 500-line cap.

/// One sample case's I/O preview for the detail panel.
#[derive(Clone, Debug)]
pub struct CaseIo {
    /// 1-based case index.
    pub case: usize,
    /// Input preview (first lines, truncated).
    pub input: String,
    /// Expected-output preview.
    pub expected: String,
    /// Actual stdout from the latest run (empty when unrun/pass-hidden).
    pub actual: String,
}

/// Per-selected-problem detail data rebuilt when the problem's
/// `cases/` files or results change.
#[derive(Clone, Debug, Default)]
pub struct DetailData {
    /// Sample case I/O previews merged with latest results, sorted.
    pub cases: Vec<CaseIo>,
}

/// Preview cap: lines kept per case I/O side.
const PREVIEW_LINES: usize = 4;
/// Preview cap: characters kept per line.
const PREVIEW_LINE_CHARS: usize = 120;

/// Builds the truncated preview text for one case file.
pub(crate) fn preview(text: &str) -> String {
    text.lines()
        .take(PREVIEW_LINES)
        .map(|line| {
            let truncated: String = line.chars().take(PREVIEW_LINE_CHARS).collect();
            if line.chars().count() > PREVIEW_LINE_CHARS {
                format!("{truncated}…")
            } else {
                truncated
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
