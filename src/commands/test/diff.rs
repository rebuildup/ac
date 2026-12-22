//! Minimal unified-style diff shared by the CLI and the TUI.

/// Diff context lines shown around the first mismatch.
pub(crate) const DIFF_CONTEXT: usize = 3;
/// Cap on printed diff lines per side.
pub(crate) const DIFF_LINE_CAP: usize = 60;

/// One rendered diff line: ` ` context, `-` expected-only, `+`
/// actual-only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DiffLine {
    /// Marker character.
    pub marker: char,
    /// Line text.
    pub text: String,
}

/// Common prefix/suffix trimmed, the middle shown with `-`/`+`
/// markers and [`DIFF_CONTEXT`] lines of context, capped at
/// [`DIFF_LINE_CAP`] lines per side.
#[must_use]
pub(crate) fn diff(expected: &str, actual: &str) -> Vec<DiffLine> {
    let exp: Vec<&str> = expected.lines().collect();
    let act: Vec<&str> = actual.lines().collect();
    let mut pre = 0;
    while pre < exp.len() && pre < act.len() && exp[pre] == act[pre] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < exp.len() - pre
        && suf < act.len() - pre
        && exp[exp.len() - 1 - suf] == act[act.len() - 1 - suf]
    {
        suf += 1;
    }
    let exp_mid = &exp[pre..exp.len() - suf];
    let act_mid = &act[pre..act.len() - suf];
    let ctx_start = pre.saturating_sub(DIFF_CONTEXT);
    let mut out: Vec<DiffLine> = Vec::new();
    for line in &exp[ctx_start..pre] {
        out.push(DiffLine {
            marker: ' ',
            text: (*line).to_owned(),
        });
    }
    let exp_shown = exp_mid.len().min(DIFF_LINE_CAP);
    let act_shown = act_mid.len().min(DIFF_LINE_CAP);
    for line in &exp_mid[..exp_shown] {
        out.push(DiffLine {
            marker: '-',
            text: (*line).to_owned(),
        });
    }
    for line in &act_mid[..act_shown] {
        out.push(DiffLine {
            marker: '+',
            text: (*line).to_owned(),
        });
    }
    if exp_mid.len() > exp_shown || act_mid.len() > act_shown {
        out.push(DiffLine {
            marker: ' ',
            text: "… (diff truncated)".to_owned(),
        });
    }
    let suf_start = act.len() - suf;
    for line in &act[suf_start..(suf_start + DIFF_CONTEXT).min(act.len())] {
        out.push(DiffLine {
            marker: ' ',
            text: (*line).to_owned(),
        });
    }
    out
}
