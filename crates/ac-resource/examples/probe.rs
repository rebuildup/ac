//! Probe harness: lower an `.llbc` fixture and print per-function
//! `BoundResult` summaries. Dev-only; used by the RA2 gap-closure work.
//!
//! Usage: `cargo run -p ac-resource --example probe -- <file.llbc>`

use std::fmt::Write as _;

use ac_analysis::{BoundResult, Derivation};

fn fmt_num(v: &ac_analysis::NumericValue) -> String {
    format!("{v:?}")
}

fn summarize(r: &BoundResult) -> String {
    let mut s = format!(
        "  {:?} {:?} term={:?} cov={:?}",
        r.cost_kind,
        r.derivation,
        r.termination,
        match &r.coverage {
            ac_analysis::Coverage::Complete => "complete".to_owned(),
            ac_analysis::Coverage::Partial { uncovered, .. } => {
                format!("partial({} gaps)", uncovered.len())
            }
        }
    );
    if let Some(sym) = &r.value.symbolic {
        let _ = write!(s, " sym={}", sym.expression);
    }
    if let Some(l) = r.sound_lower_bound() {
        let _ = write!(s, " lo={}", fmt_num(l));
    }
    if let Some(u) = r.sound_upper_bound() {
        let _ = write!(s, " hi={}", fmt_num(u));
    }
    if r.derivation == Derivation::Unknown {
        s.push_str(" [UNKNOWN]");
    }
    for u in &r.unresolved {
        let _ = write!(s, " | unresolved:{:?}:{}", u.kind, u.description);
    }
    s
}

fn dump_instr(instr: &ac_frontend::Instr, depth: usize) {
    let pad = "  ".repeat(depth);
    let produces = instr
        .produces
        .map_or_else(String::new, |v| format!(" ->v{}", v.0));
    let kind = match &instr.kind {
        ac_frontend::InstrKind::Opaque { op } => {
            let call = op.call.as_ref().map_or_else(String::new, |c| {
                format!(
                    " call={:?} args={:?}",
                    match &c.target {
                        ac_frontend::CallTarget::External { path, .. } => path.clone(),
                        other => format!("{other:?}"),
                    },
                    c.args.iter().map(|a| a.0).collect::<Vec<_>>()
                )
            });
            format!("Opaque[{}]{}", op.operation, call)
        }
        other => format!("{other:?}"),
    };
    // Compact one-line summary for verbose kinds.
    let short = if kind.len() > 220 {
        format!("{}…", &kind[..220])
    } else {
        kind
    };
    println!("{pad}{short}{produces}");
    match &instr.kind {
        ac_frontend::InstrKind::If {
            then_block,
            else_block,
            ..
        } => {
            println!("{pad}  then:");
            for i in &then_block.instrs {
                dump_instr(i, depth + 2);
            }
            if let Some(b) = else_block {
                println!("{pad}  else:");
                for i in &b.instrs {
                    dump_instr(i, depth + 2);
                }
            }
        }
        ac_frontend::InstrKind::Loop { body, .. } => {
            for i in &body.instrs {
                dump_instr(i, depth + 1);
            }
        }
        ac_frontend::InstrKind::Match { arms, .. } => {
            for arm in arms {
                println!("{pad}  arm:");
                for i in &arm.body.instrs {
                    dump_instr(i, depth + 2);
                }
            }
        }
        _ => {}
    }
}

fn main() {
    let path = std::env::args().nth(1).expect("usage: probe <file.llbc>");
    let dump = std::env::args().any(|a| a == "--dump");
    let text = std::fs::read_to_string(&path).expect("read llbc");
    let outcome = ac_llbc_lowering::lower_str(&text).expect("lowering must succeed");
    if dump {
        for f in &outcome.program.functions {
            println!("=== fn {} ===", f.name);
            for i in &f.body.instrs {
                dump_instr(i, 1);
            }
        }
        return;
    }
    eprintln!(
        "lowered {} functions, {} diagnostics",
        outcome.program.functions.len(),
        outcome.diagnostics.len()
    );
    for d in &outcome.diagnostics {
        eprintln!("  diag: {:?}", d.message);
    }
    let results = ac_resource::analyze_program(&outcome.program).expect("analyze must succeed");
    // Group by function scope.
    let mut by_fn: std::collections::BTreeMap<String, Vec<&BoundResult>> =
        std::collections::BTreeMap::new();
    for r in &results {
        by_fn.entry(r.subject.scope.clone()).or_default().push(r);
    }
    for (scope, rs) in &by_fn {
        println!("{scope}");
        for r in rs {
            println!("{}", summarize(r));
        }
    }
    // Aggregate: count derivations per cost kind across all results.
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for r in &results {
        *counts
            .entry(format!("{:?}/{:?}", r.cost_kind, r.derivation))
            .or_default() += 1;
    }
    println!("== summary ==");
    for (k, v) in counts {
        println!("  {k}: {v}");
    }
}
