//! Official submit form and Rust option contracts.

use super::*;

fn form(fixed_task: &str, options: &str) -> SubmitForm {
    parse_submit_form(&format!(
        r#"<form method="POST" action="/contests/abc350/submit">
        <input name="csrf_token" value="fixture">
        <input name="data.TaskScreenName" value="{fixed_task}">
        <select name="data.LanguageId">{options}</select>
        </form>"#,
    ))
    .expect("parse")
    .expect("form")
}

#[test]
fn exact_versioned_rust_is_taken_from_form_options() {
    let fixture = form(
        "abc350_a",
        r#"<option value="8001">Python (3.11.0)</option>
           <option value="7002">Rust (rustc 1.85.0)</option>
           <option value="7003" disabled>Rust (rustc 1.90.0)</option>"#,
    );
    verify_form_target(&fixture, "abc350", "abc350_a").expect("target");
    let rust = resolve_language(&fixture, "Rust").expect("Rust");
    assert_eq!(rust.name, "Rust (rustc 1.85.0)");
    assert_eq!(rust.id, "7002");
    assert_eq!(resolve_language(&fixture, &rust.name).expect("exact"), rust);
    assert!(resolve_language(&fixture, "Python").is_err());
    assert!(resolve_language(&fixture, "rustc").is_err());
    assert!(resolve_language(&fixture, "Rust (1.85.0)").is_err());
}

#[test]
fn wrong_task_action_missing_version_and_ambiguous_ids_are_rejected() {
    let mut fixture = form("abc350_b", r#"<option value="7002">Rust (1.85.0)</option>"#);
    assert!(verify_form_target(&fixture, "abc350", "abc350_a").is_err());
    fixture.action = "https://atcoder.jp.example/contests/abc350/submit".to_owned();
    assert!(verify_form_target(&fixture, "abc350", "abc350_b").is_err());

    for options in [
        r#"<option value="7002">Rust</option>"#,
        r#"<option value="invalid">Rust (1.85.0)</option>"#,
        r#"<option value="7002">Rust (1.85.0)</option><option value="7002">Python (3.11.0)</option>"#,
        r#"<option value="7002">Rust (1.85.0)</option><option value="7003">Rust (1.89.0)</option>"#,
    ] {
        assert!(resolve_language(&form("abc350_a", options), "rust").is_err());
    }
}
