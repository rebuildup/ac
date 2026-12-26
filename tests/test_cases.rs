use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

const SOURCE: &str = r#"
fn main() {
    let input = std::io::read_to_string(std::io::stdin()).unwrap();
    match input.trim() {
        "1" => print!("before\n0\n"),
        "2" => {
            dbg!(2);
            println!("4");
        }
        "3" => {
            eprintln!("third\u{1b}[32m");
        }
        "panic" => panic!("fixture panic"),
        "slow" => {
            println!("partial stdout");
            std::thread::sleep(std::time::Duration::from_secs(10));
        }
        _ => unreachable!(),
    }
}
"#;

fn atc(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_atc"))
        .current_dir(cwd)
        .env_remove("CARGO_TARGET_DIR")
        .args(args)
        .output()
        .expect("run atc")
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).expect("JSON stdout")
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("fixture directory");
    let root = dir.path();
    assert!(atc(root, &["init"]).status.success());
    let contest = root.join("abc081");
    let cases = contest.join("cases/b");
    fs::create_dir_all(&cases).unwrap();
    fs::create_dir_all(contest.join("src")).unwrap();
    fs::write(
        contest.join("Cargo.toml"),
        "[package]\nname = \"abc081\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[[bin]]\nname = \"b\"\npath = \"src/b.rs\"\n",
    )
    .unwrap();
    fs::write(contest.join("src/b.rs"), SOURCE).unwrap();
    fs::write(
        cases.join("problem.json"),
        r#"{"contest":"abc081","task":"abc081_b","url":"https://atcoder.jp/contests/abc081/tasks/abc081_b","samples":3}"#,
    )
    .unwrap();
    for (name, input, expected) in [
        ("sample_1", "1\n", "before\n2\n"),
        ("sample_2", "2\n", "4\n"),
        ("sample_3", "3\n", "6\n"),
    ] {
        fs::write(cases.join(format!("{name}.in")), input).unwrap();
        fs::write(cases.join(format!("{name}.out")), expected).unwrap();
    }
    dir
}

#[test]
fn all_failures_and_selected_pass_show_the_executed_io() {
    let dir = fixture();
    let contest = dir.path().join("abc081");
    let output = atc(&contest, &["test", "b"]);
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8(output.stdout).unwrap();
    for text in [
        "case 1 (sample_1.in)",
        "input: 1",
        "+0",
        "case 3 (sample_3.in)",
        "input: 3",
        "stdout: (empty)",
        "third\\u{1b}[32m",
        "1 passed, 2 failed",
        "1 passing case(s) wrote stderr",
        "atc test abc081/abc081_b --case 3",
    ] {
        assert!(stdout.contains(text), "missing {text:?}: {stdout}");
    }
    assert!(!stdout.contains('\x1b'));

    let output = atc(
        dir.path(),
        &["test", "abc081/abc081_b", "--case", "2", "--json"],
    );
    assert!(output.status.success(), "{output:?}");
    let value = json(&output);
    assert_eq!(value["cases"].as_array().unwrap().len(), 1);
    let case = &value["cases"][0];
    assert_eq!(case["verdict"], "PASS");
    assert_eq!(case["input"], "2\n");
    assert_eq!(case["expected"], "4\n");
    assert_eq!(case["actual"], "4\n");
    assert!(case["stderr"].as_str().unwrap().contains("2 = 2"));

    let output = atc(&contest, &["test", "b", "--verbose", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    let value = json(&output);
    assert_eq!(value["cases"][1]["verdict"], "PASS");
    assert_eq!(value["cases"][2]["actual"], "");
}

#[test]
fn list_is_read_only_and_ce_includes_source_line() {
    let dir = fixture();
    let root = dir.path();
    let contest = root.join("abc081");
    let source = contest.join("src/b.rs");
    fs::write(&source, "fn main() {\n    missing();\n}\n").unwrap();

    let results = root.join(".atc/results/abc081");
    fs::create_dir_all(&results).unwrap();
    let result = results.join("abc081_b.json");
    fs::write(&result, "unchanged").unwrap();

    let output = atc(&contest, &["test", "b", "--list", "--json"]);
    assert!(output.status.success(), "{output:?}");
    let value = json(&output);
    assert_eq!(value["cases"][0]["input"], "1\n");
    assert_eq!(value["cases"][2]["expected"], "6\n");
    assert_eq!(fs::read_to_string(result).unwrap(), "unchanged");
    assert!(!contest.join("target").exists());
    assert!(!contest.join("Cargo.lock").exists());

    let output = atc(&contest, &["test", "b", "--case", "0", "--list"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("out of range")
    );

    let output = atc(&contest, &["test", "b"]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr).unwrap().replace('\\', "/");
    assert!(
        stderr.contains("CE") && stderr.contains("src/b.rs:2:"),
        "{stderr}"
    );
    assert!(stderr.contains("cases were not run"), "{stderr}");
}

#[test]
fn runtime_error_and_timeout_keep_their_own_diagnostics() {
    let dir = fixture();
    let contest = dir.path().join("abc081");
    fs::write(contest.join("cases/b/sample_1.in"), "panic\n").unwrap();
    fs::write(contest.join("cases/b/sample_2.in"), "slow\n").unwrap();
    let output = atc(&contest, &["test", "b", "--timeout", "2", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    let value = json(&output);
    let cases = value["cases"].as_array().unwrap();
    assert_eq!(cases[0]["verdict"], "RE");
    assert!(
        cases[0]["stderr"]
            .as_str()
            .unwrap()
            .contains("fixture panic")
    );
    assert_eq!(cases[1]["verdict"], "TLE");
    assert_eq!(cases[1]["reason"], "exceeded the 2s timeout");
    assert_eq!(cases[1]["actual"], "partial stdout\n");
}

#[cfg(windows)]
#[test]
fn printed_rerun_works_in_powershell() {
    let dir = fixture();
    let contest = dir.path().join("abc081");
    let output = atc(&contest, &["test", "b", "--case", "3", "--json"]);
    let value = json(&output);
    let rerun = value["cases"][0]["cmd"].as_str().unwrap();
    let replayed = Command::new("pwsh")
        .current_dir(&contest)
        .env("ATC_FIXTURE_BIN", env!("CARGO_BIN_EXE_atc"))
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("Set-Alias atc $env:ATC_FIXTURE_BIN; {rerun}; exit $LASTEXITCODE"),
        ])
        .output()
        .expect("run PowerShell");
    assert_eq!(replayed.status.code(), Some(1));
    let stdout = String::from_utf8(replayed.stdout).unwrap();
    assert!(
        stdout.contains("sample_3.in") && stdout.contains("input: 3"),
        "{stdout}"
    );
}
