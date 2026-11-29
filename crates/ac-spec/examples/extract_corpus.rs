//! Corpus validation harness for the deterministic extractor
//! (issue #139). Not shipped as a library API.
//!
//! Usage: `cargo run -p ac-spec --example extract_corpus -- [dir]`
//! Defaults to `.tmp/corpus` (git-ignored). Each `*.html` file is one
//! `AtCoder` task page; the harness extracts ja and en specs and prints
//! per-problem metrics plus a summary.

use std::path::PathBuf;

use ac_spec::{Severity, extract_spec, parse_task_html, validate_spec};

fn main() {
    let dir = std::env::args()
        .nth(1)
        .map_or_else(|| PathBuf::from(".tmp/corpus"), PathBuf::from);
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("corpus dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "html"))
        .collect();
    files.sort();

    let mut rows = Vec::new();
    for path in &files {
        let problem = path.file_stem().unwrap().to_string_lossy().to_string();
        let html = std::fs::read_to_string(path).expect("read html");
        let (doc, limits) = parse_task_html(&problem, &html, "corpus");
        for lang in ["ja", "en"] {
            let spec = extract_spec(&doc, lang, &limits);
            // extract_spec falls back to ja/en when the requested
            // language is absent — only count a row when the spec's
            // language actually matches the request.
            if spec.language != lang {
                continue;
            }
            let diags = validate_spec(&spec);
            let errors = diags
                .iter()
                .filter(|d| d.severity == Severity::Error)
                .count();
            rows.push(Row {
                problem: problem.clone(),
                lang: lang.to_owned(),
                complete: spec.unparsed.is_empty(),
                unparsed: spec.unparsed.len(),
                constraints: spec.constraints.len(),
                symbols: spec.symbols.len(),
                notes: spec.notes.clone(),
                diag_errors: errors,
                diag_warnings: diags.len() - errors,
                assumed: spec.assumed_count(),
            });
        }
    }

    let mut ja_total = 0;
    let mut ja_complete = 0;
    let mut en_total = 0;
    let mut en_complete = 0;
    let mut unparsed_total = 0;
    let mut diag_errors = 0;
    for r in &rows {
        println!(
            "{} {} complete={} unparsed={} constraints={} symbols={} assumed={} notes={} diag_err={} diag_warn={}",
            r.problem,
            r.lang,
            r.complete,
            r.unparsed,
            r.constraints,
            r.symbols,
            r.notes.len(),
            r.assumed,
            r.diag_errors,
            r.diag_warnings
        );
        for n in &r.notes {
            println!("    note: {n}");
        }
        unparsed_total += r.unparsed;
        diag_errors += r.diag_errors;
        match r.lang.as_str() {
            "ja" => {
                ja_total += 1;
                ja_complete += usize::from(r.complete);
            }
            "en" => {
                en_total += 1;
                en_complete += usize::from(r.complete);
            }
            _ => {}
        }
    }
    println!("---");
    println!(
        "ja: {ja_complete}/{ja_total} complete ({:.1}%)",
        pct(ja_complete, ja_total)
    );
    println!(
        "en: {en_complete}/{en_total} complete ({:.1}%)",
        pct(en_complete, en_total)
    );
    println!("unparsed lines total: {unparsed_total}");
    println!("validation errors total: {diag_errors}");
    println!(
        "assumed-fact entries total: {}",
        rows.iter().map(|r| r.assumed).sum::<usize>()
    );
}

#[allow(clippy::cast_precision_loss)]
fn pct(a: usize, b: usize) -> f64 {
    if b == 0 {
        0.0
    } else {
        100.0 * a as f64 / b as f64
    }
}

struct Row {
    problem: String,
    lang: String,
    complete: bool,
    unparsed: usize,
    constraints: usize,
    symbols: usize,
    notes: Vec<String>,
    diag_errors: usize,
    diag_warnings: usize,
    assumed: usize,
}
