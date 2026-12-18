//! AC-19-compliant useful-upper-bound evaluation (issue #390).
//!
//! Replaces the contradictory `useful_ver` (variables-empty) criterion
//! with the AC-19 contract from `docs/requirements/quality-acceptance.md`
//! §1.2. Faithful port of the spike harness `summarize-ac19.py`.
//!
//! `useful_ac19` (per main-scope time bound) requires ALL of:
//!   - binding eligible: status not failed/unsupported and at least one
//!     spec-matched binding (AC-19 excludes failed/zero-binding opaque
//!     symbols)
//!   - derivation in {exact, `upper_bound`, interval}
//!   - non-vacuous (not lower==upper==0)
//!   - non-trivial (numeric hi <= 1e15 OR symbolic expr without 'unknown')
//!   - no `cost_component/termination` unresolved
//!   - no opaque/unmodeled touch in unresolved+evidence
//!   - input provenance: EVERY variable in `variables` has a
//!     `variable_spans` entry whose span joins a *spec-matched*
//!     binding `entry_call_span` (`spec_corr` == verified); spans that
//!     only match unbound consume sites are `unbound`, never verified;
//!     variable-free (constant) bounds count as provenance-trivial
//!   - eligible assumptions: every assumption discharged
//!     (`contract_pinned`); 'unverified' assumptions disqualify
//!   - independent reference: a hand-derived per-task reference entry
//!     for the bound's `cost_kind` exists (same resource quantity,
//!     declared domain/guarantee), and the comparison verdict is
//!     `confirmed` (trustworthy numeric hi <= reference) or `symbolic`
//!     (non-finite/saturated hi with a clean spec-correlated parametric
//!     expr). `exceeded`/`unverified`/`no_reference` disqualify.
//!
//! Reference comparison rules (canonicalized here before use, per
//! review of #390): the reference number is NOT an unconditional hard
//! threshold — it is a hand-derived upper bound on the declared
//! resource quantity under the declared problem-constraint domain.
//! Numeric `hi` above `NUM_LIMIT` is treated as non-finite (saturation
//! artifact per AC-19) and falls back to the symbolic rule.
//!
//! Usage: `ac-eval summarize <corpus-map> <results_dir> <label> [out_dir]`

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Value, json};

const OK_DERIV: &[&str] = &["exact", "upper_bound", "interval"];
const BAD_UNRES: &[&str] = &["cost_component", "termination"];
const TIME_KINDS: &[&str] = &["abstract_steps", "iteration_count"];
const NUM_LIMIT: i128 = 1_000_000_000_000_000;

/// Hand-derived independent reference for one task (from
/// ref-compare-257; problem constraints + source, never analyzer
/// output). `iter_num` is an upper bound on the dominant loop
/// iteration count under the declared constraint domain;
/// `step_num` stays `None` — no independent abstract-step model
/// exists, so step-quantity comparisons are symbolic-only.
struct Reference {
    /// Asymptotic description of the dominant cost.
    desc: &'static str,
    /// Problem-constraint domain the derivation assumes.
    basis: &'static str,
    /// Numeric bound in `iteration_count` units, when derivable.
    iter_num: Option<f64>,
    /// Numeric bound in `abstract_steps` units (always `None` today).
    step_num: Option<f64>,
}

#[allow(clippy::match_same_arms)] // hand-derived REF table: equal refs are intentional
fn reference(task: &str) -> Option<Reference> {
    let r = |desc: &'static str, basis: &'static str, iter_num: Option<f64>| Reference {
        desc,
        basis,
        iter_num,
        step_num: None,
    };
    Some(match task {
        "abc477_b" => r("O(n log n) sort×2", "N∈[2,100]", Some(1e3)),
        "abc477_c" => r("O(|s|·|t|+Q·log M)", "Q≤2e5; |s|,|t| は入力長依存", None),
        "abc477_d" => r("O(Q·N) worst", "N,Q≤3e5", Some(9e10)),
        "abc477_e" => r("O((N+Q) log)", "N,Q≤2e5", Some(1e7)),
        "abc478_b" => r("O(N^3)", "N≤100", Some(1e6)),
        "abc478_c" => r("O(N+log N)", "N≤2e5", Some(2e5)),
        "abc478_d" => r("O(Q log Q + N + Q)", "N,Q≤2e5", Some(7e6)),
        "abc478_e" => r("O((N+Q) log)", "N,Q≤2e5", Some(1e7)),
        "abc479_b" => r("O(N) iter chain", "N≤100", Some(1e3)),
        "abc479_c" => r("O(2^N · N)", "N≤20", Some(1e7)),
        "abc479_d" => r("O(N + Q log N)", "N,Q≤3e5", Some(6e6)),
        "abc479_e" => r("O(N log N + Q log N)", "N≤2e5", Some(1e7)),
        "abc480_b" => r("O(M·N·L)", "N,M≤100; L=文字列長", None),
        "abc480_c" => r("O(N log N) heap", "N≤2e5, K,T≤1e9", Some(4e6)),
        "abc480_d" => r("O(N + Q log N)", "N,Q≤1e5", Some(2e6)),
        "abc480_e" => r("O(N)", "N≤1e18(入力長依存)", None),
        "abc481_b" => r("O(N)", "N≤100", Some(1e3)),
        "abc481_c" => r("O(Q) hashmap", "Q≤2e5", Some(2e5)),
        "abc481_d" => r("O(N+M) 0-1 BFS", "N,M≤2e5", Some(4e5)),
        "abc481_e" => r("O((T+N) log)", "T,N≤2e5", Some(1e7)),
        "abc482_b" => r("O(1) 5x5 fixed", "固定盤面", Some(1e2)),
        "abc482_c" => r("O(N + U log U + Q log U)", "N,Q≤3e5", Some(1e7)),
        "abc482_d" => r("O(N)", "N≤2e5", Some(2e5)),
        "abc482_e" => r("O((N+M) log)", "N≤2e5", Some(1e7)),
        "abc483_b" => r("O(N + ΣK_i) deque", "N,Q≤100", Some(1e4)),
        "abc483_c" => r("O((N+M) log + stale pops)", "N,M≤2e5", Some(1e7)),
        "abc483_d" => r("O(N)", "N≤2e5", Some(2e5)),
        "abc483_e" => r("O((N+M) log)", "N≤2e5, M≤6", Some(1e7)),
        "abc484_b" => r("O(K log K)", "K≤9", Some(1e2)),
        "abc484_c" => r("O(N · const) sub()", "N≤2e5", Some(1e6)),
        "abc484_d" => r("O(N) hash agg", "N≤2e5", Some(2e5)),
        "abc484_e" => r("O(N log N)", "N≤3e5", Some(1e7)),
        "abc485_b" => r("O(総文字数)", "N,M≤100", Some(1e4)),
        "abc485_c" => r("O(N) interval group", "N≤3e5", Some(3e5)),
        "abc485_d" => r("O(N) 2-pass+loop", "N≤3e5", Some(3e5)),
        "abc485_e" => r("O((N+M) log)", "N,M≤2e5", Some(1e7)),
        "abc486_b" => r("O((N+M) log N) BTreeSet", "N,M≤100", Some(1e4)),
        "abc486_c" => r("O(N) amortized idx", "N≤3e5", Some(3e5)),
        "abc486_d" => r("O(N^2) DP", "N≤6000", Some(3.6e7)),
        "abc486_e" => r("O((N+M) log)", "N,M≤2e5", Some(1e7)),
        _ => return None,
    })
}

/// Numeric reference bound for `kind`, when the entry declares one.
fn ref_num_for(re: &Reference, kind: &str) -> Option<f64> {
    match kind {
        "iteration_count" => re.iter_num,
        "abstract_steps" => re.step_num,
        _ => None,
    }
}

/// Independent comparison evidence for one fixed
/// `(task, cost_kind, expr)` triple (`eval/ref-verdicts.json`). The
/// common evaluator cannot decide asymptotic equivalence, so the
/// symbolic verdict requires an entry whose `expr` matches the
/// candidate's rendered expression EXACTLY — an oversized, rewritten,
/// or foreign expression cannot reuse another bound's evidence
/// (review of #390, comment-7363444052).
#[derive(Debug)]
struct RefVerdictEntry {
    verdict: String,
    reference: String,
    domain: String,
    rationale: String,
}

/// `(task, cost_kind, expr) -> evidence` lookup table.
#[derive(Default)]
struct RefVerdicts {
    map: BTreeMap<(String, String, String), RefVerdictEntry>,
}

impl RefVerdicts {
    fn get(&self, task: &str, kind: &str, expr: &str) -> Option<&RefVerdictEntry> {
        self.map
            .get(&(task.to_owned(), kind.to_owned(), expr.to_owned()))
    }

    /// Loads `ref-verdicts.json` beside the corpus manifest when
    /// present; a missing file yields an empty table (every symbolic
    /// comparison then reports `unverified`).
    fn load(manifest: &Path) -> Self {
        let path = manifest
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("ref-verdicts.json");
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        let Ok(doc) = serde_json::from_str::<Value>(&text) else {
            return Self::default();
        };
        let mut map = BTreeMap::new();
        for c in doc["comparisons"].as_array().into_iter().flatten() {
            let (Some(t), Some(k), Some(e), Some(v)) = (
                c["task"].as_str(),
                c["cost_kind"].as_str(),
                c["expr"].as_str(),
                c["verdict"].as_str(),
            ) else {
                continue;
            };
            if !matches!(v, "useful" | "exceeded") {
                continue;
            }
            map.insert(
                (t.to_owned(), k.to_owned(), e.to_owned()),
                RefVerdictEntry {
                    verdict: v.to_owned(),
                    reference: c["reference"].as_str().unwrap_or("").to_owned(),
                    domain: c["domain"].as_str().unwrap_or("").to_owned(),
                    rationale: c["rationale"].as_str().unwrap_or("").to_owned(),
                },
            );
        }
        Self { map }
    }
}

fn int_field(v: &Value, key: &str) -> Option<i128> {
    v.get(key)?.get("integer")?.as_str()?.parse().ok()
}

fn span_key(s: &Value) -> Option<String> {
    // `file` serializes as either a string path or a numeric file index.
    let file = match s.get("file")? {
        Value::String(f) => f.clone(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let sl = s["start"]["line"].as_i64()?;
    let sc = s["start"]["column"].as_i64()?;
    let el = s["end"]["line"].as_i64()?;
    let ec = s["end"]["column"].as_i64()?;
    Some(format!("{file}:{sl}:{sc}-{el}:{ec}"))
}

fn as_str_vec(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array).map_or_default(|a| {
        a.iter()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect()
    })
}

/// Classifies one bound's input provenance.
///
/// `verified` requires EVERY name in `variables` to carry a
/// `variable_spans` entry resolving to a spec-matched binding span —
/// missing keys, unbound-read spans, foreign spans, and extra keys all
/// disqualify. `unbound` marks the distinct case where every resolved
/// span is a consume site no spec symbol bound (choice discriminants
/// and friends): real input provenance, but NOT spec correlation.
#[allow(clippy::too_many_lines)]
fn spec_correlation(
    vars: &[String],
    vmap: &serde_json::Map<String, Value>,
    spec_spans: &BTreeSet<String>,
    read_spans: &BTreeSet<String>,
) -> (String, usize) {
    if vars.is_empty() {
        return ("constant".to_owned(), 0);
    }
    if spec_spans.is_empty() {
        return ("unverified".to_owned(), 0);
    }
    let varset: BTreeSet<&str> = vars.iter().map(String::as_str).collect();
    let extra_keys = vmap.keys().filter(|k| !varset.contains(k.as_str())).count();
    let mut n_spec = 0usize;
    let mut n_unbound = 0usize;
    let mut n_other = 0usize;
    for var in vars {
        match vmap.get(var).and_then(Value::as_str) {
            Some(sp) if spec_spans.contains(sp) => n_spec += 1,
            Some(sp) if read_spans.contains(sp) => n_unbound += 1,
            _ => n_other += 1,
        }
    }
    let total = vars.len();
    let clean_meta = extra_keys == 0 && n_other == 0;
    let corr = if n_spec == total && clean_meta {
        "verified"
    } else if n_spec == 0 && n_unbound == total && clean_meta {
        "unbound"
    } else if n_spec > 0 {
        "partial"
    } else {
        "unverified"
    };
    (corr.to_owned(), n_spec)
}

/// Compares the bound against the task's independent reference for the
/// same `cost_kind`. Verdicts: `confirmed` (trustworthy numeric hi <=
/// reference), `symbolic` (parametric expr carrying matching
/// independent comparison evidence), `exceeded` (numeric hi above a
/// trustworthy reference, or evidence of excess), `unverified`
/// (insufficient basis — including ANY expr without evidence),
/// `no_reference` (task has no reference entry at all).
///
/// Endpoint classes (review of #390): a present `hi` <= `NUM_LIMIT`
/// is a trustworthy numeric endpoint; a present `hi` > `NUM_LIMIT` is
/// a *large finite* endpoint — real data, not a saturation artifact —
/// but too coarse over unconstrained analyzer ranges to confirm
/// anything, so it defers to the expr-evidence path exactly like an
/// absent endpoint. No path lets a large finite `hi` or a clean
/// expr alone bypass the comparison.
// `h` is bounded by `NUM_LIMIT` (1e15 < 2^53), so the f64 cast is exact.
#[allow(clippy::cast_precision_loss)]
fn ref_verdict(
    hi: Option<i128>,
    expr: &str,
    has_unknown: bool,
    n_vars: usize,
    re: Option<&Reference>,
    kind: &str,
    evidence: Option<&RefVerdictEntry>,
) -> &'static str {
    let Some(re) = re else {
        return "no_reference";
    };
    let trustworthy_hi = hi.filter(|h| *h <= NUM_LIMIT);
    if let (Some(h), Some(rn)) = (trustworthy_hi, ref_num_for(re, kind)) {
        return if h as f64 <= rn {
            "confirmed"
        } else {
            "exceeded"
        };
    }
    // The numeric endpoint is absent, too coarse, or the quantity has
    // no numeric reference: the parametric expr itself must carry
    // independent comparison evidence bound to this exact expression.
    if !expr.is_empty() && !has_unknown && n_vars > 0 {
        match evidence {
            Some(e) if e.verdict == "useful" => "symbolic",
            Some(e) if e.verdict == "exceeded" => "exceeded",
            _ => "unverified",
        }
    } else {
        "unverified"
    }
}

fn eval_bound(
    b: &Value,
    task: &str,
    spec_spans: &BTreeSet<String>,
    read_spans: &BTreeSet<String>,
    bind_ok: bool,
    reference: Option<&Reference>,
    verdicts: &RefVerdicts,
) -> Value {
    let v = &b["value"];
    let sym = &v["symbolic"];
    let expr = sym["expression"].as_str().unwrap_or("");
    let lo = int_field(v, "lower");
    let hi = int_field(v, "upper");
    let unres: Vec<String> = b["unresolved"].as_array().map_or_default(|a| {
        a.iter()
            .filter_map(|u| u["kind"].as_str().map(str::to_owned))
            .collect()
    });
    let vars = as_str_vec(sym.get("variables"));
    let empty = serde_json::Map::new();
    let vmap = sym["variable_spans"].as_object().unwrap_or(&empty);
    let vacuous = lo == Some(0) && hi == Some(0);
    let has_unknown = expr.split_whitespace().any(|w| w == "unknown");
    let blob = format!(
        "{}{}",
        serde_json::to_string(&b["unresolved"]).unwrap_or_default(),
        serde_json::to_string(&b["evidence"]).unwrap_or_default()
    );
    let opaque_touch = blob.contains("opaque") || blob.contains("unmodeled");
    let asm = b["assumptions"].as_array().cloned().unwrap_or_default();
    let n_unverified_asm = asm
        .iter()
        .filter(|a| a["state"]["state"].as_str() != Some("discharged"))
        .count();
    let (spec_corr, corr_matched) = spec_correlation(&vars, vmap, spec_spans, read_spans);
    let kind = b["cost_kind"].as_str().unwrap_or("");
    let evidence = verdicts.get(task, kind, expr);
    let rv = ref_verdict(hi, expr, has_unknown, vars.len(), reference, kind, evidence);
    // Numeric endpoint class for audit: a present `hi` is a genuine
    // finite interval endpoint — small enough to confirm
    // (`numeric`), or a large finite value too coarse over
    // unconstrained analyzer ranges (`large_finite`); absent means
    // the quantity has no numeric endpoint at all.
    let endpoint = match hi {
        None => "absent",
        Some(h) if h <= NUM_LIMIT => "numeric",
        Some(_) => "large_finite",
    };
    let derivation = b["derivation"].as_str().unwrap_or("");
    let provable = OK_DERIV.contains(&derivation);
    let no_bad_unresolved = !unres.iter().any(|u| BAD_UNRES.contains(&u.as_str()));
    let non_trivial = hi.is_some_and(|h| h <= NUM_LIMIT) || (!expr.is_empty() && !has_unknown);
    let ac19 = provable
        && bind_ok
        && no_bad_unresolved
        && !vacuous
        && non_trivial
        && !opaque_touch
        && matches!(spec_corr.as_str(), "verified" | "constant")
        && n_unverified_asm == 0
        && matches!(rv, "confirmed" | "symbolic");
    let incl = provable && no_bad_unresolved && !vacuous && non_trivial && !opaque_touch;
    json!({
        "cost_kind": b["cost_kind"],
        "derivation": b["derivation"],
        "lower": lo.map(|x| x.to_string()).map_or(Value::Null, |s| json!(s)),
        "upper": hi.map(|x| x.to_string()).map_or(Value::Null, |s| json!(s)),
        "expr": expr.chars().take(160).collect::<String>(),
        "variables": vars,
        "n_vars": vars_len(&b["value"]["symbolic"]["variables"]),
        "unresolved": unres,
        "vacuous": vacuous,
        "provable": provable,
        "no_bad_unresolved": no_bad_unresolved,
        "non_trivial": non_trivial,
        "opaque_touch": opaque_touch,
        "n_assumptions": asm.len(),
        "n_unverified_asm": n_unverified_asm,
        "spec_corr": spec_corr,
        "corr_matched": corr_matched,
        "corr_total": vars_len(&b["value"]["symbolic"]["variables"]),
        "ref_verdict": rv,
        "endpoint": endpoint,
        "ref_evidence": evidence.map_or(Value::Null, |e| {
            json!({
                "verdict": e.verdict,
                "reference": e.reference,
                "domain": e.domain,
                "rationale": e.rationale,
            })
        }),
        "bind_ok": bind_ok,
        "ac19": ac19,
        "incl": incl,
    })
}

fn vars_len(v: &Value) -> usize {
    v.as_array().map_or(0, Vec::len)
}

#[allow(clippy::too_many_lines)] // per-task row assembly is clearer inline than a table
pub fn summarize(map_path: &Path, results_dir: &Path, label: &str, out_dir: &Path) {
    // Corpus manifest: `<task_id> <io_kind> <repo> <relpath>` per line.
    // `io_kind` is explicit (`std`/`ext`) — never inferred from the
    // repo column, which records the solution author instead.
    let mut tasks = Vec::new();
    let mut io_of: BTreeMap<String, String> = BTreeMap::new();
    let mut corpus_dups: Vec<String> = Vec::new();
    let mut corpus_bad_suffix: Vec<String> = Vec::new();
    let mut corpus_bad_io: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    // Independent comparison evidence lives beside the manifest
    // (`eval/ref-verdicts.json`); absent file => every symbolic
    // comparison reports `unverified`.
    let verdicts = RefVerdicts::load(map_path);
    let map = std::fs::read_to_string(map_path).expect("read corpus map");
    for line in map.lines() {
        let mut it = line.split_whitespace();
        let (Some(t), Some(io), Some(_repo), Some(_path)) =
            (it.next(), it.next(), it.next(), it.next())
        else {
            continue;
        };
        if !seen.insert(t.to_owned()) {
            corpus_dups.push(t.to_owned());
        }
        let letter = t.rsplit('_').next().unwrap_or("");
        if !matches!(letter, "a" | "b" | "c" | "d" | "e") {
            corpus_bad_suffix.push(t.to_owned());
        }
        if !matches!(io, "std" | "ext") {
            corpus_bad_io.push(t.to_owned());
        }
        tasks.push(t.to_owned());
        io_of.insert(t.to_owned(), io.to_owned());
    }
    // Fixed evaluation population: exactly the manifest's C/D tasks.
    // Missing results count as failures, never as exclusions.
    let cd_set: BTreeSet<String> = tasks
        .iter()
        .filter(|t| matches!(t.rsplit('_').next(), Some("c" | "d")))
        .cloned()
        .collect();
    let corpus_valid = tasks.len() == 40
        && cd_set.len() == 20
        && corpus_dups.is_empty()
        && corpus_bad_suffix.is_empty()
        && corpus_bad_io.is_empty();

    let mut rows: Vec<Value> = Vec::new();
    let mut missing_tasks: Vec<String> = Vec::new();
    for t in &tasks {
        let letter = t.rsplit('_').next().unwrap_or("");
        let f = results_dir.join(format!("{t}.json"));
        if !f.exists() {
            missing_tasks.push(t.clone());
            rows.push(json!({"task": t, "io": io_of.get(t), "missing": true}));
            continue;
        }
        let j: Value = serde_json::from_str(&std::fs::read_to_string(&f).expect("read result"))
            .expect("parse");
        let bnd = &j["binding"];
        let bind_status = bnd["status"].as_str().map(str::to_owned);
        let bindings = bnd["bindings"].as_array().cloned().unwrap_or_default();
        // Spec correlation anchors ONLY at spec-matched binding spans;
        // `entry_call_spans` additionally covers unbound consume sites
        // (choice discriminants etc.) which must not verify provenance.
        let mut spec_spans: BTreeSet<String> = BTreeSet::default();
        let mut read_spans: BTreeSet<String> = BTreeSet::default();
        for b in &bindings {
            if let Some(k) = span_key(&b["entry_call_span"]) {
                spec_spans.insert(k);
            }
        }
        for s in bnd["entry_call_spans"].as_array().into_iter().flatten() {
            if let Some(k) = span_key(s) {
                read_spans.insert(k);
            }
        }
        // AC-19: failed/unsupported binding or zero spec-matched
        // bindings disqualify every bound of the task.
        let bind_ok = !matches!(bind_status.as_deref(), Some("failed" | "unsupported"))
            && !bindings.is_empty();
        let bounds = j["bounds"].as_array().cloned().unwrap_or_default();
        let mains: Vec<&Value> = bounds
            .iter()
            .filter(|b| {
                b["subject"]["scope"].as_str() == Some(&format!("function {letter}::main"))
                    && TIME_KINDS.contains(&b["cost_kind"].as_str().unwrap_or(""))
            })
            .collect();
        let re = reference(t);
        let evals: Vec<Value> = mains
            .iter()
            .map(|b| {
                eval_bound(
                    b,
                    t,
                    &spec_spans,
                    &read_spans,
                    bind_ok,
                    re.as_ref(),
                    &verdicts,
                )
            })
            .collect();
        let ac19: Vec<&Value> = evals.iter().filter(|e| e["ac19"] == true).collect();
        let incl: Vec<&Value> = evals.iter().filter(|e| e["incl"] == true).collect();
        let ref_desc = re.as_ref().map_or("—", |r| r.desc);
        let ref_basis = re.as_ref().map_or("—", |r| r.basis);
        let ref_num = re.as_ref().and_then(|r| r.iter_num);
        let his: Vec<f64> = evals
            .iter()
            .filter_map(|e| e["upper"].as_str().and_then(|s| s.parse::<f64>().ok()))
            .collect();
        let detail: Vec<Value> = evals
            .iter()
            .map(|e| {
                json!({
                    "cost_kind": e["cost_kind"],
                    "derivation": e["derivation"],
                    "upper": e["upper"],
                    "spec_corr": e["spec_corr"],
                    "ref_verdict": e["ref_verdict"],
                    "endpoint": e["endpoint"],
                    "ref_evidence": e["ref_evidence"],
                    "n_unverified_asm": e["n_unverified_asm"],
                    "expr": e["expr"],
                })
            })
            .collect();
        rows.push(json!({
            "task": t,
            "io": io_of.get(t),
            "bind": bind_status,
            "bind_ok": bind_ok,
            "n_main": mains.len(),
            "n_incl": incl.len(),
            "n_ac19": ac19.len(),
            "ac19_kinds": sorted_kinds(&ac19),
            "incl_kinds": sorted_kinds(&incl),
            "ref": ref_desc,
            "ref_basis": ref_basis,
            "ref_num": ref_num,
            "min_hi": his.iter().min_by(|a, b| a.total_cmp(b)),
            "detail": detail,
        }));
    }
    let eval_complete = missing_tasks.is_empty() && corpus_valid;

    // C/D gate over the FIXED manifest population: every declared C/D
    // task is in the denominator whether or not its result exists.
    let is_cd = |r: &Value| r["task"].as_str().is_some_and(|t| cd_set.contains(t));
    let gate = |key: &str| {
        let sel: Vec<&Value> = rows.iter().filter(|r| is_cd(r)).collect();
        let hit = sel
            .iter()
            .filter(|r| r[key].as_i64().unwrap_or(0) > 0)
            .count();
        json!([hit, sel.len()])
    };
    let gate_io = |key: &str, io: &str| {
        let sel: Vec<&Value> = rows
            .iter()
            .filter(|r| is_cd(r) && r["io"].as_str() == Some(io))
            .collect();
        let hit = sel
            .iter()
            .filter(|r| r[key].as_i64().unwrap_or(0) > 0)
            .count();
        json!([hit, sel.len()])
    };
    let mut io_bind: BTreeMap<String, usize> = BTreeMap::new();
    for r in &rows {
        *io_bind
            .entry(r["bind"].as_str().unwrap_or("none").to_owned())
            .or_default() += 1;
    }
    let count_pos = |key: &str| {
        rows.iter()
            .filter(|r| r[key].as_i64().unwrap_or(0) > 0)
            .count()
    };
    let gate_cd_ac19 = gate("n_ac19");
    let gate_cd_ac19_hit = gate_cd_ac19[0].as_i64().unwrap_or(0);
    let summary = json!({
        "label": label,
        "n": rows.len(),
        "eval_complete": eval_complete,
        "corpus_valid": corpus_valid,
        "corpus": {
            "tasks": tasks.len(),
            "cd": cd_set.len(),
            "duplicates": corpus_dups,
            "bad_suffix": corpus_bad_suffix,
            "bad_io": corpus_bad_io,
            "missing_results": missing_tasks,
        },
        "ac19_tasks": count_pos("n_ac19"),
        "incl_tasks": count_pos("n_incl"),
        "gate_cd_ac19": gate_cd_ac19,
        "gate_cd_ac19_pass": eval_complete && gate_cd_ac19_hit >= 10,
        "gate_cd_incl": gate("n_incl"),
        "cd_std_ac19": gate_io("n_ac19", "std"),
        "cd_ext_ac19": gate_io("n_ac19", "ext"),
        "io_bind": io_bind,
    });
    let out = json!({"summary": summary, "rows": rows});
    std::fs::create_dir_all(out_dir).expect("create out dir");
    let jp = out_dir.join(format!("summary-ac19-{label}.json"));
    std::fs::write(&jp, serde_json::to_string_pretty(&out).expect("serialize"))
        .expect("write json");

    let mut md = vec![
        format!("# AC-19 useful-upper-bound evaluation — {label}"),
        String::new(),
        format!(
            "ac19 tasks: {}/40, incl(lenient): {}/40",
            summary["ac19_tasks"], summary["incl_tasks"]
        ),
        format!(
            "C/D gate ac19: {}, incl: {}",
            summary["gate_cd_ac19"], summary["gate_cd_incl"]
        ),
        format!("bind: {}", summary["io_bind"]),
        format!(
            "eval_complete: {}, corpus_valid: {}",
            summary["eval_complete"], summary["corpus_valid"]
        ),
        String::new(),
        "| task | io | bind | ac19 | incl | ref | basis |".to_owned(),
        "|---|---|---|---|---|---|---|".to_owned(),
    ];
    for r in out["rows"].as_array().expect("rows") {
        if r["missing"].as_bool().unwrap_or(false) {
            md.push(format!(
                "| {} | {} | missing | | | | |",
                r["task"],
                r["io"].as_str().unwrap_or("")
            ));
            continue;
        }
        md.push(format!(
            "| {} | {} | {} | {} | {} | {} | {} |",
            r["task"].as_str().unwrap_or(""),
            r["io"].as_str().unwrap_or(""),
            r["bind"].as_str().unwrap_or(""),
            r["n_ac19"],
            r["n_incl"],
            r["ref"].as_str().unwrap_or(""),
            r["ref_basis"].as_str().unwrap_or("")
        ));
    }
    let mp = out_dir.join(format!("ac19-{label}.md"));
    std::fs::write(&mp, md.join("\n") + "\n").expect("write md");
    println!(
        "{}",
        serde_json::to_string_pretty(&summary).expect("summary")
    );
    eprintln!("wrote {} {}", jp.display(), mp.display());
}

fn sorted_kinds(evals: &[&Value]) -> Vec<String> {
    let mut kinds: Vec<String> = evals
        .iter()
        .filter_map(|e| e["cost_kind"].as_str().map(str::to_owned))
        .collect();
    kinds.sort();
    kinds.dedup();
    kinds
}
#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    /// Builds a minimal main-scope time bound JSON in the shape
    /// `eval_bound` consumes.
    fn bound(
        cost_kind: &str,
        derivation: &str,
        expr: &str,
        vars: &[&str],
        var_spans: &[(&str, &str)],
        lower: &str,
        upper: &str,
    ) -> Value {
        json!({
            "cost_kind": cost_kind,
            "derivation": derivation,
            "unresolved": [],
            "evidence": [],
            "assumptions": [],
            "value": {
                "lower": {"integer": lower},
                "upper": {"integer": upper},
                "symbolic": {
                    "expression": expr,
                    "variables": vars,
                    "variable_spans": var_spans.iter().copied().collect::<BTreeMap<_,_>>(),
                },
            },
        })
    }

    fn entry(spans: &[&str]) -> BTreeSet<String> {
        spans.iter().map(|s| (*s).to_owned()).collect()
    }

    /// A reference entry for tests: `iteration_count` numeric bound.
    fn test_ref() -> Reference {
        Reference {
            desc: "O(N)",
            basis: "N≤100",
            iter_num: Some(1e3),
            step_num: None,
        }
    }

    /// Builds a verdict table with one `(task, kind, expr)` entry.
    fn verdicts_one(task: &str, kind: &str, expr: &str, verdict: &str) -> RefVerdicts {
        let mut map = BTreeMap::new();
        map.insert(
            (task.to_owned(), kind.to_owned(), expr.to_owned()),
            RefVerdictEntry {
                verdict: verdict.to_owned(),
                reference: String::new(),
                domain: String::new(),
                rationale: String::new(),
            },
        );
        RefVerdicts { map }
    }

    /// Default evaluation: spec+read spans both contain the given
    /// span, binding eligible, reference present, no evidence.
    fn eval_default(b: &Value) -> Value {
        eval_bound(
            b,
            "testtask",
            &entry(&["0:10:1-10:9"]),
            &entry(&["0:10:1-10:9", "0:77:1-77:9"]),
            true,
            Some(&test_ref()),
            &RefVerdicts::default(),
        )
    }

    #[test]
    fn verified_bound_passes_ac19() {
        let b = bound(
            "iteration_count",
            "upper_bound",
            "8 * sym1",
            &["sym1"],
            &[("sym1", "0:10:1-10:9")],
            "0",
            "800",
        );
        let e = eval_default(&b);
        assert_eq!(e["spec_corr"], "verified");
        assert_eq!(e["ref_verdict"], "confirmed");
        assert_eq!(e["ac19"], true);
    }

    /// Review counterexample: `variables=[sym1]` with EMPTY
    /// `variable_spans` must NOT verify — previously `0==0` passed.
    #[test]
    fn missing_variable_span_key_fails_ac19() {
        let mut b = bound(
            "iteration_count",
            "upper_bound",
            "8 * sym1",
            &["sym1"],
            &[],
            "0",
            "800",
        );
        // variable_spans present but empty object.
        b["value"]["symbolic"]["variable_spans"] = json!({});
        let e = eval_default(&b);
        assert_ne!(e["spec_corr"], "verified");
        assert_eq!(e["ac19"], false);
    }

    /// Negative: one of several variables lacks a span entry.
    #[test]
    fn partially_missing_spans_fail_ac19() {
        let b = bound(
            "iteration_count",
            "upper_bound",
            "sym1 + sym2",
            &["sym1", "sym2"],
            &[("sym1", "0:10:1-10:9")],
            "0",
            "800",
        );
        let e = eval_default(&b);
        assert_eq!(e["spec_corr"], "partial");
        assert_eq!(e["ac19"], false);
    }

    /// Negative: extra keys in `variable_spans` that are not in
    /// `variables` make the provenance metadata inconsistent.
    #[test]
    fn extra_variable_span_keys_fail_ac19() {
        let mut b = bound(
            "iteration_count",
            "upper_bound",
            "8 * sym1",
            &["sym1"],
            &[("sym1", "0:10:1-10:9"), ("symX", "0:10:1-10:9")],
            "0",
            "800",
        );
        b["value"]["symbolic"]["variable_spans"] = json!({
            "sym1": "0:10:1-10:9",
            "symX": "0:10:1-10:9",
        });
        let e = eval_default(&b);
        assert_ne!(e["spec_corr"], "verified");
        assert_eq!(e["ac19"], false);
    }

    /// Review counterexample: a span matching only an UNBOUND consume
    /// site (in `entry_call_spans` but no spec-matched binding) is
    /// `unbound`, never `verified`.
    #[test]
    fn unbound_read_site_is_not_spec_correlation() {
        let b = bound(
            "iteration_count",
            "upper_bound",
            "8 * sym1",
            &["sym1"],
            &[("sym1", "0:77:1-77:9")],
            "0",
            "800",
        );
        let e = eval_default(&b);
        assert_eq!(e["spec_corr"], "unbound");
        assert_eq!(e["ac19"], false);
    }

    /// Negative: partially-correlated variables stay `partial`.
    #[test]
    fn partial_correlation_fails_ac19() {
        let b = bound(
            "iteration_count",
            "upper_bound",
            "sym1 + sym2",
            &["sym1", "sym2"],
            &[("sym1", "0:10:1-10:9"), ("sym2", "0:99:1-99:9")],
            "0",
            "800",
        );
        let e = eval_default(&b);
        assert_eq!(e["spec_corr"], "partial");
        assert_eq!(e["ac19"], false);
    }

    /// AC-19: failed/zero-binding tasks disqualify every bound even
    /// when the bound itself looks clean (`bind_ok=false`).
    #[test]
    fn failed_or_zero_binding_fails_ac19() {
        let b = bound(
            "iteration_count",
            "upper_bound",
            "8 * sym1",
            &["sym1"],
            &[("sym1", "0:10:1-10:9")],
            "0",
            "800",
        );
        let e = eval_bound(
            &b,
            "testtask",
            &entry(&["0:10:1-10:9"]),
            &entry(&["0:10:1-10:9"]),
            false,
            Some(&test_ref()),
            &RefVerdicts::default(),
        );
        assert_eq!(e["bind_ok"], false);
        assert_eq!(e["ac19"], false);
    }

    /// Negative: `unknown` derivation never passes.
    #[test]
    fn unknown_derivation_fails_ac19() {
        let b = bound(
            "abstract_steps",
            "unknown",
            "8 * sym1",
            &["sym1"],
            &[("sym1", "0:10:1-10:9")],
            "0",
            "800",
        );
        assert_eq!(eval_default(&b)["ac19"], false);
    }

    /// Negative: vacuous bounds (0..0) are excluded.
    #[test]
    fn vacuous_bound_fails_ac19() {
        let b = bound("iteration_count", "interval", "0", &[], &[], "0", "0");
        let e = eval_default(&b);
        assert_eq!(e["vacuous"], true);
        assert_eq!(e["ac19"], false);
    }

    /// Negative: unresolved `cost_component`/`termination` disqualify.
    #[test]
    fn unresolved_cost_or_termination_fails_ac19() {
        for kind in ["cost_component", "termination"] {
            let mut b = bound(
                "iteration_count",
                "upper_bound",
                "8 * sym1",
                &["sym1"],
                &[("sym1", "0:10:1-10:9")],
                "0",
                "800",
            );
            b["unresolved"] = json!([{"kind": kind}]);
            assert_eq!(eval_default(&b)["ac19"], false, "unresolved {kind}");
        }
    }

    /// Negative: opaque/unmodeled touches disqualify.
    #[test]
    fn opaque_touch_fails_ac19() {
        let mut b = bound(
            "iteration_count",
            "upper_bound",
            "8 * sym1",
            &["sym1"],
            &[("sym1", "0:10:1-10:9")],
            "0",
            "800",
        );
        b["unresolved"] = json!([{"kind": "opaque_call"}]);
        assert_eq!(eval_default(&b)["ac19"], false);
        let mut b2 = bound(
            "iteration_count",
            "upper_bound",
            "8 * sym1",
            &["sym1"],
            &[("sym1", "0:10:1-10:9")],
            "0",
            "800",
        );
        b2["evidence"] = json!([{"summary": "unmodeled extern"}]);
        assert_eq!(eval_default(&b2)["ac19"], false);
    }

    /// Negative: unverified (non-discharged) assumption disqualifies.
    #[test]
    fn unverified_assumption_fails_ac19() {
        let mut b = bound(
            "iteration_count",
            "upper_bound",
            "8 * sym1",
            &["sym1"],
            &[("sym1", "0:10:1-10:9")],
            "0",
            "800",
        );
        b["assumptions"] = json!([{"state": {"state": "unverified"}}]);
        let e = eval_default(&b);
        assert_eq!(e["n_unverified_asm"], 1);
        assert_eq!(e["ac19"], false);
    }

    /// Reference negatives: no entry, oversized hi, unit mismatch.
    #[test]
    fn reference_gates_ac19() {
        let mk = || {
            bound(
                "iteration_count",
                "upper_bound",
                "8 * sym1",
                &["sym1"],
                &[("sym1", "0:10:1-10:9")],
                "0",
                "800",
            )
        };
        // No reference entry at all.
        let e = eval_bound(
            &mk(),
            "testtask",
            &entry(&["0:10:1-10:9"]),
            &entry(&["0:10:1-10:9"]),
            true,
            None,
            &RefVerdicts::default(),
        );
        assert_eq!(e["ref_verdict"], "no_reference");
        assert_eq!(e["ac19"], false);

        // Trustworthy hi above the reference → exceeded.
        let mut big = mk();
        big["value"]["upper"] = json!({"integer": "5000"});
        let e = eval_default(&big);
        assert_eq!(e["ref_verdict"], "exceeded");
        assert_eq!(e["ac19"], false);

        // Unit mismatch: reference has no abstract_steps number →
        // a trustworthy step hi cannot be confirmed.
        let mut steps = mk();
        steps["cost_kind"] = json!("abstract_steps");
        steps["value"]["upper"] = json!({"integer": "800"});
        let e = eval_default(&steps);
        assert_eq!(e["ref_verdict"], "unverified");
        assert_eq!(e["ac19"], false);

        // Large finite hi (>NUM_LIMIT) with a clean parametric expr
        // but NO comparison evidence → unverified. This is the review
        // counterexample: an oversized expr must not bypass the
        // reference comparison through the symbolic path.
        let mut sym = mk();
        sym["value"]["upper"] = json!({"integer": "99999999999999999999"});
        let e = eval_default(&sym);
        assert_eq!(e["endpoint"], "large_finite");
        assert_eq!(e["ref_verdict"], "unverified");
        assert_eq!(e["ac19"], false);

        // Oversized expr shape (quartic vs O(N) reference) with no
        // evidence → unverified, never symbolic.
        let mut oversized = mk();
        oversized["value"]["symbolic"]["expression"] = json!("sym1 * sym1 * sym1 * sym1");
        oversized["value"]["upper"] = json!({"integer": "99999999999999999999"});
        let e = eval_default(&oversized);
        assert_eq!(e["ref_verdict"], "unverified");
        assert_eq!(e["ac19"], false);
    }

    /// The symbolic path passes ONLY with independent evidence bound
    /// to the exact (task, kind, expr) triple.
    #[test]
    fn symbolic_requires_matching_evidence() {
        let mk = || {
            bound(
                "iteration_count",
                "upper_bound",
                "8 * sym1",
                &["sym1"],
                &[("sym1", "0:10:1-10:9")],
                "0",
                "99999999999999999999", // large finite endpoint
            )
        };
        // Matching useful evidence → symbolic.
        let v = verdicts_one("testtask", "iteration_count", "8 * sym1", "useful");
        let e = eval_bound(
            &mk(),
            "testtask",
            &entry(&["0:10:1-10:9"]),
            &entry(&["0:10:1-10:9"]),
            true,
            Some(&test_ref()),
            &v,
        );
        assert_eq!(e["ref_verdict"], "symbolic");
        assert_eq!(e["ac19"], true);

        // Evidence for a DIFFERENT expr does not apply.
        let v = verdicts_one("testtask", "iteration_count", "16 * sym1", "useful");
        let e = eval_bound(
            &mk(),
            "testtask",
            &entry(&["0:10:1-10:9"]),
            &entry(&["0:10:1-10:9"]),
            true,
            Some(&test_ref()),
            &v,
        );
        assert_eq!(e["ref_verdict"], "unverified");
        assert_eq!(e["ac19"], false);

        // Evidence for a DIFFERENT cost_kind does not apply
        // (wrong-quantity bypass).
        let v = verdicts_one("testtask", "abstract_steps", "8 * sym1", "useful");
        let e = eval_bound(
            &mk(),
            "testtask",
            &entry(&["0:10:1-10:9"]),
            &entry(&["0:10:1-10:9"]),
            true,
            Some(&test_ref()),
            &v,
        );
        assert_eq!(e["ref_verdict"], "unverified");
        assert_eq!(e["ac19"], false);

        // Evidence verdict `exceeded` → exceeded, not symbolic.
        let v = verdicts_one("testtask", "iteration_count", "8 * sym1", "exceeded");
        let e = eval_bound(
            &mk(),
            "testtask",
            &entry(&["0:10:1-10:9"]),
            &entry(&["0:10:1-10:9"]),
            true,
            Some(&test_ref()),
            &v,
        );
        assert_eq!(e["ref_verdict"], "exceeded");
        assert_eq!(e["ac19"], false);
    }

    /// An absent numeric endpoint (no `upper`) takes the same
    /// evidence path — unrepresentable endpoint is not a free pass.
    #[test]
    fn absent_endpoint_requires_evidence() {
        let mut b = bound(
            "iteration_count",
            "upper_bound",
            "8 * sym1",
            &["sym1"],
            &[("sym1", "0:10:1-10:9")],
            "0",
            "99999999999999999999",
        );
        b["value"].as_object_mut().unwrap().remove("upper");
        let e = eval_default(&b);
        assert_eq!(e["endpoint"], "absent");
        assert_eq!(e["ref_verdict"], "unverified");
        assert_eq!(e["ac19"], false);

        // With matching evidence the absent endpoint still verifies.
        let v = verdicts_one("testtask", "iteration_count", "8 * sym1", "useful");
        let e = eval_bound(
            &b,
            "testtask",
            &entry(&["0:10:1-10:9"]),
            &entry(&["0:10:1-10:9"]),
            true,
            Some(&test_ref()),
            &v,
        );
        assert_eq!(e["ref_verdict"], "symbolic");
        assert_eq!(e["ac19"], true);
    }

    /// Negative: unknown expr without finite hi fails non-triviality.
    #[test]
    fn unknown_expr_without_finite_hi_fails_ac19() {
        let mut b = bound(
            "iteration_count",
            "upper_bound",
            "unknown",
            &["sym1"],
            &[("sym1", "0:10:1-10:9")],
            "0",
            "999999999999999999",
        );
        let e = eval_default(&b);
        assert_eq!(e["non_trivial"], false);
        assert_eq!(e["ac19"], false);
        b["value"]["upper"] = json!({"integer": "800"});
        let e2 = eval_default(&b);
        assert_eq!(e2["non_trivial"], true);
    }

    /// Constant bounds are provenance-trivial but still need a
    /// reference verdict.
    #[test]
    fn constant_bound_is_provenance_trivial() {
        let b = bound("iteration_count", "upper_bound", "42", &[], &[], "0", "42");
        let e = eval_default(&b);
        assert_eq!(e["spec_corr"], "constant");
        assert_eq!(e["ref_verdict"], "confirmed");
        assert_eq!(e["ac19"], true);
    }

    // -----------------------------------------------------------------
    // Aggregation-path contract tests: `summarize` over a synthetic
    // corpus manifest + results directory.
    // -----------------------------------------------------------------

    fn tmpdir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("ac-eval-test-{}-{}", std::process::id(), tag));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("tmpdir");
        d
    }

    /// Writes a minimal result JSON for `task` with one verified
    /// `iteration_count` bound.
    fn write_result(dir: &std::path::Path, task: &str, letter: &str) {
        let b = bound(
            "iteration_count",
            "upper_bound",
            "8 * sym1",
            &["sym1"],
            &[("sym1", "0:10:1-10:9")],
            "0",
            // Saturated hi → symbolic reference verdict (quantity
            // match), independent of per-task numeric references.
            "99999999999999999999",
        );
        let span = json!({"file": 0, "start": {"line": 10, "column": 1},
                          "end": {"line": 10, "column": 9}});
        let j = json!({
            "binding": {
                "status": "matched",
                "bindings": [{"symbol": "sym1", "entry_call_span": span}],
                "entry_call_spans": [span],
            },
            "bounds": [{
                "subject": {"scope": format!("function {letter}::main")},
                "cost_kind": "iteration_count",
                "derivation": "upper_bound",
                "unresolved": [],
                "evidence": [],
                "assumptions": [],
                "value": b["value"],
            }],
        });
        std::fs::write(
            dir.join(format!("{task}.json")),
            serde_json::to_string(&j).expect("ser"),
        )
        .expect("write result");
    }

    /// The fixed 40-task corpus ids (mirrors `eval/corpus-map.txt`).
    const CORPUS_TASKS: [&str; 40] = [
        "abc477_b", "abc477_c", "abc477_d", "abc477_e", "abc478_b", "abc478_c", "abc478_d",
        "abc478_e", "abc479_b", "abc479_c", "abc479_d", "abc479_e", "abc480_b", "abc480_c",
        "abc480_d", "abc480_e", "abc481_b", "abc481_c", "abc481_d", "abc481_e", "abc482_b",
        "abc482_c", "abc482_d", "abc482_e", "abc483_b", "abc483_c", "abc483_d", "abc483_e",
        "abc484_b", "abc484_c", "abc484_d", "abc484_e", "abc485_b", "abc485_c", "abc485_d",
        "abc485_e", "abc486_b", "abc486_c", "abc486_d", "abc486_e",
    ];

    /// Builds a synthetic 40-task manifest (20 C/D) under `dir`.
    fn write_manifest(dir: &std::path::Path, dup: bool, bad_io: bool) {
        let mut s = String::new();
        for (i, t) in CORPUS_TASKS.iter().enumerate() {
            let io = if bad_io {
                "bogus"
            } else if i % 2 == 0 {
                "std"
            } else {
                "ext"
            };
            let _ = writeln!(s, "{t} {io} repo path/{t}.rs");
            if dup && i == 0 {
                let _ = writeln!(s, "{t} std repo path/{t}.rs");
            }
        }
        std::fs::write(dir.join("map.txt"), s).expect("write map");
    }

    /// Writes `ref-verdicts.json` granting `useful` evidence for the
    /// synthetic `"8 * sym1"` expr of every corpus task.
    fn write_verdicts(dir: &std::path::Path) {
        let comps: Vec<Value> = CORPUS_TASKS
            .iter()
            .map(|t| {
                json!({
                    "task": t,
                    "cost_kind": "iteration_count",
                    "expr": "8 * sym1",
                    "verdict": "useful",
                })
            })
            .collect();
        std::fs::write(
            dir.join("ref-verdicts.json"),
            serde_json::to_string(&json!({"comparisons": comps})).expect("ser"),
        )
        .expect("write verdicts");
    }

    fn read_summary(out: &std::path::Path) -> Value {
        let f = std::fs::read_dir(out)
            .expect("out dir")
            .filter_map(std::result::Result::ok)
            .map(|e| e.path())
            .find(|p| p.to_string_lossy().contains("summary-ac19-"))
            .expect("summary json");
        serde_json::from_str(&std::fs::read_to_string(f).expect("read")).expect("parse")
    }

    #[test]
    fn summarize_fixed_population_and_missing_results() {
        let root = tmpdir("pop");
        let map = root.join("map.txt");
        let res = root.join("res");
        let out = root.join("out");
        write_manifest(&root, false, false);
        std::fs::create_dir_all(&res).expect("res");
        // Write results for all tasks EXCEPT one C/D task.
        let maptxt = std::fs::read_to_string(&map).expect("map");
        let mut skipped = String::new();
        for line in maptxt.lines() {
            let mut it = line.split_whitespace();
            let t = it.next().unwrap();
            let letter = t.rsplit('_').next().unwrap();
            if skipped.is_empty() && letter == "c" {
                skipped = t.to_owned();
                continue;
            }
            write_result(&res, t, letter);
        }
        summarize(&map, &res, "test", &out);
        let s = read_summary(&out);
        let sum = &s["summary"];
        assert_eq!(sum["corpus"]["tasks"], 40);
        assert_eq!(sum["corpus"]["cd"], 20);
        assert_eq!(sum["eval_complete"], false, "missing result");
        assert_eq!(sum["corpus_valid"], true);
        assert_eq!(sum["gate_cd_ac19"][1], 20, "fixed C/D denominator");
        assert!(
            sum["corpus"]["missing_results"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m.as_str() == Some(skipped.as_str()))
        );
        assert_eq!(sum["gate_cd_ac19_pass"], false);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn summarize_duplicate_and_bad_manifest_flagged() {
        let root = tmpdir("dup");
        let map = root.join("map.txt");
        let res = root.join("res");
        let out = root.join("out");
        write_manifest(&root, true, true);
        std::fs::create_dir_all(&res).expect("res");
        let maptxt = std::fs::read_to_string(&map).expect("map");
        for line in maptxt.lines() {
            let t = line.split_whitespace().next().unwrap();
            write_result(&res, t, t.rsplit('_').next().unwrap());
        }
        summarize(&map, &res, "test", &out);
        let s = read_summary(&out);
        let sum = &s["summary"];
        assert_eq!(sum["corpus_valid"], false);
        assert_eq!(sum["eval_complete"], false);
        assert_ne!(sum["corpus"]["duplicates"].as_array().unwrap().len(), 0);
        assert_ne!(sum["corpus"]["bad_io"].as_array().unwrap().len(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn summarize_complete_eval_can_pass_gate() {
        let root = tmpdir("ok");
        let map = root.join("map.txt");
        let res = root.join("res");
        let out = root.join("out");
        write_manifest(&root, false, false);
        write_verdicts(&root);
        std::fs::create_dir_all(&res).expect("res");
        let maptxt = std::fs::read_to_string(&map).expect("map");
        for line in maptxt.lines() {
            let t = line.split_whitespace().next().unwrap();
            write_result(&res, t, t.rsplit('_').next().unwrap());
        }
        summarize(&map, &res, "test", &out);
        let s = read_summary(&out);
        let sum = &s["summary"];
        assert_eq!(sum["eval_complete"], true);
        assert_eq!(sum["corpus_valid"], true);
        assert_eq!(sum["gate_cd_ac19"], json!([20, 20]));
        assert_eq!(sum["gate_cd_ac19_pass"], true);
        // io column drives the std/ext split: 10 std + 10 ext C/D.
        assert_eq!(sum["cd_std_ac19"], json!([10, 10]));
        assert_eq!(sum["cd_ext_ac19"], json!([10, 10]));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Without `ref-verdicts.json` the identical results cannot pass:
    /// the symbolic comparison has no independent evidence, so every
    /// bound reports `unverified` and the gate fails (review of #390).
    #[test]
    fn summarize_without_evidence_fails_gate() {
        let root = tmpdir("noev");
        let map = root.join("map.txt");
        let res = root.join("res");
        let out = root.join("out");
        write_manifest(&root, false, false);
        // NOTE: no write_verdicts — evidence absent.
        std::fs::create_dir_all(&res).expect("res");
        let maptxt = std::fs::read_to_string(&map).expect("map");
        for line in maptxt.lines() {
            let t = line.split_whitespace().next().unwrap();
            write_result(&res, t, t.rsplit('_').next().unwrap());
        }
        summarize(&map, &res, "test", &out);
        let s = read_summary(&out);
        let sum = &s["summary"];
        assert_eq!(sum["eval_complete"], true);
        assert_eq!(sum["gate_cd_ac19"], json!([0, 20]));
        assert_eq!(sum["gate_cd_ac19_pass"], false);
        assert_eq!(sum["ac19_tasks"], 0);
        let _ = std::fs::remove_dir_all(&root);
    }
}
