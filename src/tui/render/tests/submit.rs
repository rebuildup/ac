//! Submit-confirm dialog render tests.

use super::*;

/// The submit-confirm dialog must show the real first-failure
/// verdict (TLE here), not a blanket "WA".
#[test]
fn submit_confirm_shows_real_failing_verdict() {
    use crate::activity::results::TestResultFile;
    use crate::activity::{CaseResult, ProblemResults};

    let mut state = fixture_state(&["a"]);
    state.results.insert(
        "abc351/abc351_a".to_owned(),
        ProblemResults {
            problem: "abc351/abc351_a".to_owned(),
            test: Some(TestResultFile {
                all_pass: false,
                cases: vec![
                    CaseResult {
                        case: 1,
                        verdict: "PASS".to_owned(),
                        pass: true,
                        elapsed_ms: 5,
                        exit_code: Some(0),
                        status: "ok".to_owned(),
                        cmd: String::new(),
                        input_file: "sample_1.in".to_owned(),
                        input: Some("private stdin sentinel".to_owned()),
                        expected: String::new(),
                        actual: String::new(),
                        stderr: String::new(),
                    },
                    CaseResult {
                        case: 2,
                        verdict: "TLE".to_owned(),
                        pass: false,
                        elapsed_ms: 30_000,
                        exit_code: None,
                        status: "timeout".to_owned(),
                        cmd: String::new(),
                        input_file: "sample_1.in".to_owned(),
                        input: Some("private stdin sentinel".to_owned()),
                        expected: String::new(),
                        actual: String::new(),
                        stderr: String::new(),
                    },
                ],
                updated_at_ms: crate::activity::now_ms(),
            }),
            submits: Vec::new(),
            updated_at_ms: crate::activity::now_ms(),
        },
    );
    state.overlay = Overlay::SubmitConfirm;
    let (text, _) = draw(&state, 100, 30);
    assert!(text.contains("1/2 TLE"), "verdict missing:\n{text}");
    assert!(!text.contains("1/2 WA"), "wrong verdict shown:\n{text}");
}
