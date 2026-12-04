//! AC-19 corpus evaluation harness (issue #390).
//!
//! `ac-eval run <problem_dir> <task_id> <out.json>` replicates the
//! `ac analyze source` library pipeline with per-stage timing; see
//! `run.rs`. `ac-eval summarize <corpus-map> <results_dir> <label>
//! [out_dir]` computes the AC-19 useful-upper-bound metrics; see
//! `summarize.rs`.
//!
//! Corpus materialization lives in `eval/` at the repository root;
//! see `eval/README.md`.

mod run;
mod summarize;

use std::path::{Path, PathBuf};

fn usage() -> ! {
    eprintln!("usage:");
    eprintln!("  ac-eval run <problem_dir> <task_id> <out.json>");
    eprintln!("  ac-eval summarize <corpus-map> <results_dir> <label> [out_dir]");
    std::process::exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("run") if args.len() == 5 => {
            run::run(Path::new(&args[2]), &args[3], Path::new(&args[4]));
        }
        Some("summarize") if args.len() >= 5 => {
            let out_dir = args
                .get(5)
                .map_or_else(|| PathBuf::from(&args[3]), PathBuf::from);
            summarize::summarize(Path::new(&args[2]), Path::new(&args[3]), &args[4], &out_dir);
        }
        _ => usage(),
    }
}
