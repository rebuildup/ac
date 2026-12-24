//! Case-file ordering shared by `atc test` and the TUI inspector:
//! numbers inside file names compare numerically so `sample_2.in`
//! precedes `sample_10.in` (design doc §5.1).

use std::cmp::Ordering;
use std::path::Path;

/// Orders case input paths so numbers inside file names compare
/// numerically: `sample_2.in` precedes `sample_10.in`. Both `atc test`
/// and the TUI inspector sort with this so case numbers match the
/// `AtCoder` sample numbers even with 10+ samples.
#[must_use]
pub(crate) fn compare_case_inputs(a: &Path, b: &Path) -> Ordering {
    natural_cmp(case_file_name(a), case_file_name(b))
        .then_with(|| case_file_name(a).cmp(case_file_name(b)))
}

fn case_file_name(p: &Path) -> &str {
    p.file_name().and_then(|n| n.to_str()).unwrap_or("")
}

/// Natural-order string compare: ASCII digit runs compare by numeric
/// value, all other characters compare lexically.
fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut atc = a.chars().peekable();
    let mut bc = b.chars().peekable();
    loop {
        match (atc.peek().copied(), bc.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let ord = cmp_digit_run(&mut atc, &mut bc);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(x), Some(y)) => {
                let ord = x.cmp(&y);
                if ord != Ordering::Equal {
                    return ord;
                }
                atc.next();
                bc.next();
            }
        }
    }
}

/// Consumes the digit run at each iterator head and compares the runs
/// by numeric value, ignoring leading zeros.
fn cmp_digit_run(
    a: &mut std::iter::Peekable<std::str::Chars>,
    b: &mut std::iter::Peekable<std::str::Chars>,
) -> Ordering {
    let mut da = String::new();
    while a.peek().is_some_and(char::is_ascii_digit) {
        da.push(a.next().expect("peeked digit"));
    }
    let mut db = String::new();
    while b.peek().is_some_and(char::is_ascii_digit) {
        db.push(b.next().expect("peeked digit"));
    }
    let na = da.trim_start_matches('0');
    let nb = db.trim_start_matches('0');
    na.len().cmp(&nb.len()).then_with(|| na.cmp(nb))
}
