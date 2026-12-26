//! Per-selected-problem detail data: sample-case I/O previews
//! for files that have no result in the latest test run. Problem constraints
//! (time/memory limit, score) live in `problem.json` and are read
//! from [`crate::workspace::ProblemRef::info`] directly.
//! Split from `mod.rs` for the 500-line cap.

use std::collections::BTreeSet;

use super::AppState;

/// One sample case's I/O preview for the detail panel.
#[derive(Clone, Debug)]
pub struct CaseIo {
    /// 1-based case index.
    pub case: usize,
    pub input_file: String,
    /// Input preview (first lines, truncated).
    pub input: String,
    /// Expected-output preview.
    pub expected: String,
}

/// Per-selected-problem detail data rebuilt when the problem's
/// `cases/` files or results change.
#[derive(Clone, Debug, Default)]
pub struct DetailData {
    /// Current sample case I/O previews in natural filename order.
    pub cases: Vec<CaseIo>,
}

/// Preview cap: lines kept per case I/O side.
const PREVIEW_LINES: usize = 4;
/// Preview cap: characters kept per line.
const PREVIEW_LINE_CHARS: usize = 120;

/// Builds the truncated preview text for one case file.
pub(crate) fn preview(text: &str) -> String {
    crate::commands::test::report::preview_lines(text, PREVIEW_LINES, PREVIEW_LINE_CHARS).join("\n")
}

impl AppState {
    /// Enter/Space: expands every sample case, or collapses all when
    /// every case is already expanded.
    pub fn toggle_all_cases(&mut self) {
        let Some(test) = self
            .selected_entry()
            .and_then(|entry| self.results.get(&entry.key()))
            .and_then(|record| record.test.as_ref())
        else {
            return;
        };
        let indices: Vec<usize> = test
            .cases
            .iter()
            .filter(|c| c.pass)
            .map(|c| c.case)
            .collect();
        if indices.is_empty() {
            return;
        }
        let all = indices.iter().all(|i| self.expanded_cases.contains(i));
        self.expanded_cases = if all {
            BTreeSet::new()
        } else {
            indices.into_iter().collect()
        };
    }
}
