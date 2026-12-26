//! `resolve_language` matching tests.

use super::*;
use crate::parse::submit::LanguageOption;

fn lang_form(names: &[&str]) -> SubmitForm {
    SubmitForm {
        csrf_token: String::new(),
        languages: names
            .iter()
            .map(|name| LanguageOption {
                id: (*name).to_owned(),
                name: (*name).to_owned(),
            })
            .collect(),
        tasks: Vec::new(),
        requires_browser: false,
    }
}

fn resolves(form: &SubmitForm, query: &str) -> String {
    resolve_language(form, query).expect("resolve").name.clone()
}

#[test]
fn python_stays_distinct_from_pypy_variant() {
    let form = lang_form(&["Python", "Python (PyPy)", "Rust (1.75.0)"]);
    assert_eq!(resolves(&form, "python"), "Python");
    assert_eq!(resolves(&form, "pypy"), "Python (PyPy)");
    assert_eq!(resolves(&form, "python (pypy)"), "Python (PyPy)");
}

#[test]
fn toolchain_tag_is_stripped_for_base_match() {
    let form = lang_form(&["C++ (GCC 12.2)", "C (GCC 12.2)", "Rust (1.75.0)"]);
    assert_eq!(resolves(&form, "c++"), "C++ (GCC 12.2)");
    assert_eq!(resolves(&form, "rust"), "Rust (1.75.0)");
}

#[test]
fn common_aliases_resolve() {
    let form = lang_form(&[
        "C++ (GCC 12.2)",
        "C# (Mono)",
        "Go",
        "JavaScript",
        "Common Lisp",
        "Objective-C",
    ]);
    assert_eq!(resolves(&form, "cpp"), "C++ (GCC 12.2)");
    assert_eq!(resolves(&form, "csharp"), "C# (Mono)");
    assert_eq!(resolves(&form, "golang"), "Go");
    assert_eq!(resolves(&form, "js"), "JavaScript");
    assert_eq!(resolves(&form, "common-lisp"), "Common Lisp");
    assert_eq!(resolves(&form, "objc"), "Objective-C");
}

#[test]
fn ambiguity_and_miss_still_error() {
    let form = lang_form(&["C++ (GCC 12.2)", "C++ (Clang)", "Go"]);
    // Both C++ variants share the `c++` base but `(Clang)` has no
    // digit — base tier yields only GCC; full-name query selects
    // Clang explicitly.
    assert_eq!(resolves(&form, "c++ (clang)"), "C++ (Clang)");
    let err = resolve_language(&form, "cobol").expect_err("no match");
    assert!(err.to_string().contains("no language option"));
    let dup = lang_form(&["Go", "Go"]);
    assert!(resolve_language(&dup, "go").is_err());
}
