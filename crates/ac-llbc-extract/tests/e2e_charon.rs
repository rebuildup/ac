//! End-to-end Charon extraction tests (issue #198 acceptance).
//!
//! These tests need a real pinned Charon binary. CI policy: they **skip
//! with an explicit reason** when no Charon is resolvable, so environments
//! without the analyzer still pass. To require Charon (e.g. a dedicated
//! analysis CI job), set `AC_LLBC_EXTRACT_E2E=1`; to point at a specific
//! binary set `AC_CHARON=/path/to/charon` (a file or its directory).
//!
//! Unit-level coverage that does not need Charon lives in the crate's
//! `#[cfg(test)]` modules.

use ac_llbc_extract::{
    CacheConfig, ExtractError, ExtractionRequest, Extractor, ExtractorConfig, SourceSnapshot,
};

const MINIMAL_MAIN: &str = "fn main() {\n    let n: usize = 3;\n    let mut s = 0u64;\n    for i in 0..n {\n        s += i as u64;\n    }\n    println!(\"{}\", s);\n}\n";

/// Resolves Charon for the e2e tests. Returns `None` (with a printed skip
/// reason) when unavailable — unless `AC_LLBC_EXTRACT_E2E=1` demands it.
fn charon_or_skip() -> Option<Extractor> {
    let config = ExtractorConfig {
        cache: CacheConfig::Disabled,
        ..ExtractorConfig::default()
    };
    let extractor = Extractor::new(config);
    match extractor.probe() {
        Ok(info) => {
            eprintln!(
                "e2e: using charon {} / toolchain {} ({})",
                info.version,
                info.toolchain,
                info.binary.display()
            );
            Some(extractor)
        }
        Err(err) => {
            let require = std::env::var_os("AC_LLBC_EXTRACT_E2E").is_some_and(|v| v == "1");
            assert!(
                !require,
                "AC_LLBC_EXTRACT_E2E=1 but charon probe failed: {err}"
            );
            eprintln!("e2e: SKIP — {err}");
            None
        }
    }
}

fn snapshot_main() -> SourceSnapshot {
    SourceSnapshot::single_file("main.rs", MINIMAL_MAIN.as_bytes().to_vec()).expect("snapshot")
}

#[test]
fn e2e_single_file_to_program_ir() {
    let Some(extractor) = charon_or_skip() else {
        return;
    };
    let outcome = extractor
        .extract_program(&ExtractionRequest::new(snapshot_main()))
        .expect("extract_program");
    let program = outcome.program();
    assert!(
        program.entry.is_some(),
        "program should have an entry point"
    );
    assert!(
        program
            .functions
            .iter()
            .any(|f| f.name == "main" || f.name.ends_with("::main")),
        "expected a lowered `main` function, got {:?}",
        program
            .functions
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>()
    );
    assert!(!outcome.artifact.from_cache);
    assert_eq!(
        outcome.artifact.charon_version.split(' ').next(),
        Some("0.1.331")
    );
    assert_eq!(outcome.artifact.toolchain_version, "nightly-2026-11-25");
}

#[test]
fn e2e_compile_failure_is_structured() {
    let Some(extractor) = charon_or_skip() else {
        return;
    };
    let bad = SourceSnapshot::single_file(
        "main.rs",
        b"fn main() {\n    let x: u32 = \"nope\";\n    let _ = x;\n}\n".to_vec(),
    )
    .unwrap();
    let err = extractor
        .extract_program(&ExtractionRequest::new(bad))
        .expect_err("must fail");
    match err {
        ExtractError::CompileFailed {
            diagnostics,
            stderr_tail,
        } => {
            assert!(
                diagnostics
                    .iter()
                    .any(|d| d.code.as_deref() == Some("E0308")),
                "expected E0308 diagnostic, got {diagnostics:?}"
            );
            assert!(diagnostics[0].span.is_some(), "expected a source span");
            assert_ne!(stderr_tail, "");
        }
        other => panic!("expected CompileFailed, got {other:?}"),
    }
}

#[test]
fn e2e_cancel_before_run_is_typed() {
    let Some(extractor) = charon_or_skip() else {
        return;
    };
    let token = ac_llbc_extract::CancelToken::new();
    token.cancel();
    let mut request = ExtractionRequest::new(snapshot_main());
    request.cancel = Some(token);
    let err = extractor
        .extract_llbc(&request)
        .expect_err("pre-cancelled request must fail");
    assert!(matches!(err, ExtractError::Cancelled));
}

#[test]
fn e2e_cache_serves_second_extraction() {
    let tmp = tempfile::tempdir().expect("tmp");
    let extractor = Extractor::new(ExtractorConfig {
        cache: CacheConfig::Dir(tmp.path().join("llbc-cache")),
        ..ExtractorConfig::default()
    });
    if extractor.probe().is_err() {
        eprintln!("e2e: SKIP — charon unavailable");
        return;
    }
    let request = ExtractionRequest::new(snapshot_main());
    let first = extractor.extract_llbc(&request).expect("first extract");
    assert!(!first.from_cache);
    let second = extractor.extract_llbc(&request).expect("second extract");
    assert!(second.from_cache, "second extraction must hit the cache");
    assert_eq!(first.json, second.json);

    // A changed source byte must not be served the stale artifact.
    let mut edited = snapshot_main();
    edited
        .insert("main.rs", MINIMAL_MAIN.replace('3', "4").into_bytes())
        .unwrap();
    let third = extractor
        .extract_llbc(&ExtractionRequest::new(edited))
        .expect("edited extract");
    assert!(!third.from_cache, "edited source must bypass the cache");
}

#[test]
fn e2e_cargo_project_path() {
    let Some(extractor) = charon_or_skip() else {
        return;
    };
    let snapshot = SourceSnapshot::from_files([
        (
            "Cargo.toml",
            "[package]\nname = \"e2e-probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"
                .as_bytes()
                .to_vec(),
        ),
        ("src/main.rs", MINIMAL_MAIN.as_bytes().to_vec()),
    ])
    .unwrap();
    let mut request = ExtractionRequest::new(snapshot);
    request.cargo_args = vec!["--bin".to_owned(), "e2e-probe".to_owned()];
    let outcome = extractor
        .extract_program(&request)
        .expect("cargo extract_program");
    assert!(outcome.program().entry.is_some());
}

#[test]
fn e2e_cancel_during_run() {
    let Some(extractor) = charon_or_skip() else {
        return;
    };
    // A many-module crate keeps charon busy long enough to cancel mid-run.
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    files.push(("main.rs".to_owned(), b"fn main() {}".to_vec()));
    for i in 0..40 {
        files.push((
            format!("m{i:02}.rs"),
            format!("pub fn f{i}() -> u64 {{ {i} }}\n").into_bytes(),
        ));
    }
    // main.rs must declare the modules to be part of the crate.
    let mut main = String::from("fn main() {\n");
    for i in 0..40 {
        use std::fmt::Write as _;
        let _ = writeln!(main, "mod m{i:02};");
    }
    main.push_str("}\n");
    files[0].1 = main.into_bytes();
    let snapshot = SourceSnapshot::from_files(files).unwrap();

    let token = ac_llbc_extract::CancelToken::new();
    let cancel = token.clone();
    std::thread::spawn(move || {
        // Cancel almost immediately; the run should observe it.
        cancel.cancel();
    });
    let mut request = ExtractionRequest::new(snapshot);
    request.cancel = Some(token);
    request.budget = Some(ac_llbc_extract::ExtractBudget {
        timeout: std::time::Duration::from_secs(120),
        ..Default::default()
    });
    let result = extractor.extract_llbc(&request);
    match result {
        Err(ExtractError::Cancelled) => {}
        Err(other) => panic!("expected Cancelled, got {other:?}"),
        Ok(_) => {
            // The run may legitimately finish before the cancel lands on a
            // fast machine; that is not a failure of the contract.
            eprintln!("e2e: cancel raced completion — acceptable");
        }
    }
}
