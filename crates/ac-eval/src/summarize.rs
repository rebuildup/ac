//! AC-19-compliant useful-upper-bound evaluation (issue #390).
//!
//! Replaces the contradictory `useful_ver` (variables-empty) criterion
//! with the AC-19 contract from `docs/requirements/quality-acceptance.md`
//! §1.2. Faithful port of the spike harness `summarize-ac19.py`.
//!
//! `useful_ac19` (per main-scope time bound) requires ALL of:
//!   - binding matched (no failed/zero-binding opaque-symbol exprs)
//!   - derivation in {exact, `upper_bound`, interval}
//!   - non-vacuous (not lower==upper==0)
//!   - non-trivial (numeric hi <= 1e15 OR symbolic expr without 'unknown')
//!   - no `cost_component/termination` unresolved
//!   - no opaque/unmodeled touch in unresolved+evidence
//!   - input provenance: every symbolic variable's origin span joins a
//!     binding `entry_call_span` (`spec_corr` == verified); variable-free
//!     (constant) bounds count as provenance-trivial
//!   - eligible assumptions: every assumption discharged
//!     (`contract_pinned`); 'unverified' assumptions disqualify
//!
//! plus a recorded independent-reference comparison (hand-derived REF
//! table below, never analyzer output) reported per task.
//!
//! Usage: `ac-eval summarize <corpus-map> <results_dir> <label> [out_dir]`

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Value, json};

const OK_DERIV: &[&str] = &["exact", "upper_bound", "interval"];
const BAD_UNRES: &[&str] = &["cost_component", "termination"];
const TIME_KINDS: &[&str] = &["abstract_steps", "iteration_count"];
const NUM_LIMIT: f64 = 1e15;

/// Hand-derived independent reference bounds (from ref-compare-257;
/// problem constraints + source, never analyzer output).
#[allow(clippy::match_same_arms)] // hand-derived REF table: equal refs are intentional
fn reference(task: &str) -> (&'static str, Option<f64>) {
    match task {
        "abc477_b" => ("O(n log n) sort×2, n≤100", Some(1e3)),
        "abc477_c" => ("O(|s|·|t|+Q·log M)", None),
        "abc477_d" => ("O(Q·N) worst, N,Q≤3e5", Some(9e10)),
        "abc477_e" => ("O((N+Q) log)", Some(1e7)),
        "abc478_b" => ("O(N^3), N≤100", Some(1e6)),
        "abc478_c" => ("O(N+log N), N≤2e5", Some(2e5)),
        "abc478_d" => ("O(Q log Q + N + Q)", Some(7e6)),
        "abc478_e" => ("O((N+Q) log)", Some(1e7)),
        "abc479_b" => ("O(N) iter chain, N≤100", Some(1e3)),
        "abc479_c" => ("O(2^N·N), N≤20", Some(1e7)),
        "abc479_d" => ("O(N+Q log N)", Some(6e6)),
        "abc479_e" => ("O(N log N + Q log N)", Some(1e7)),
        "abc480_b" => ("O(M·N·L)", None),
        "abc480_c" => ("O(N log N) heap", Some(4e6)),
        "abc480_d" => ("O(N+Q log N)", Some(2e6)),
        "abc480_e" => ("O(N), N≤1e18", None),
        "abc481_b" => ("O(N), N≤100", Some(1e3)),
        "abc481_c" => ("O(Q) hashmap", Some(2e5)),
        "abc481_d" => ("O(N+M) 0-1 BFS", Some(4e5)),
        "abc481_e" => ("O((T+N) log)", Some(1e7)),
        "abc482_b" => ("O(1) 5x5 fixed", Some(1e2)),
        "abc482_c" => ("O(N+U log U+Q log U)", Some(1e7)),
        "abc482_d" => ("O(N) single pass", Some(2e5)),
        "abc482_e" => ("O((N+M) log)", Some(1e7)),
        "abc483_b" => ("O(N+ΣK_i) deque", Some(1e4)),
        "abc483_c" => ("O((N+M) log + stale pops)", Some(1e7)),
        "abc483_d" => ("O(N) 2-pass", Some(2e5)),
        "abc483_e" => ("O((N+M) log), M≤6", Some(1e7)),
        "abc484_b" => ("O(K log K), K≤9", Some(1e2)),
        "abc484_c" => ("O(N·const) sub()", Some(1e6)),
        "abc484_d" => ("O(N) hash agg", Some(2e5)),
        "abc484_e" => ("O(N log N)", Some(1e7)),
        "abc485_b" => ("O(total chars), N,M≤100", Some(1e4)),
        "abc485_c" => ("O(N) interval group", Some(3e5)),
        "abc485_d" => ("O(N) 2-pass+loop", Some(3e5)),
        "abc485_e" => ("O((N+M) log)", Some(1e7)),
        "abc486_b" | "abc486_c" | "abc486_d" | "abc486_e" => ("", None),
        _ => ("—", None),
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

#[allow(clippy::cast_possible_truncation)] // NUM_LIMIT as i128 is the documented magnitude gate
fn eval_bound(b: &Value, entry_spans: &BTreeSet<String>) -> Value {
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
    let vspans: Vec<String> = sym["variable_spans"].as_object().map_or_default(|m| {
        m.values()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    });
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
    let matched_spans = vspans.iter().filter(|sp| entry_spans.contains(*sp)).count();
    let spec_corr = if vars.is_empty() {
        "constant"
    } else if entry_spans.is_empty() {
        "unverified"
    } else if matched_spans == vspans.len() {
        "verified"
    } else if matched_spans > 0 {
        "partial"
    } else {
        "unverified"
    };
    let derivation = b["derivation"].as_str().unwrap_or("");
    let provable = OK_DERIV.contains(&derivation);
    let no_bad_unresolved = !unres.iter().any(|u| BAD_UNRES.contains(&u.as_str()));
    let non_trivial =
        hi.is_some_and(|h| h <= NUM_LIMIT as i128) || (!expr.is_empty() && !has_unknown);
    let ac19 = provable
        && no_bad_unresolved
        && !vacuous
        && non_trivial
        && !opaque_touch
        && matches!(spec_corr, "verified" | "constant")
        && n_unverified_asm == 0;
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
        "corr_matched": matched_spans,
        "corr_total": vspans.len(),
        "ac19": ac19,
        "incl": incl,
    })
}

fn vars_len(v: &Value) -> usize {
    v.as_array().map_or(0, Vec::len)
}

#[allow(clippy::too_many_lines)] // per-task row assembly is clearer inline than a table
#[allow(clippy::cast_possible_truncation)] // NUM_LIMIT as i128 is the documented magnitude gate
pub fn summarize(map_path: &Path, results_dir: &Path, label: &str, out_dir: &Path) {
    let mut tasks = Vec::new();
    let mut io_of: BTreeMap<String, String> = BTreeMap::new();
    let map = std::fs::read_to_string(map_path).expect("read corpus map");
    for line in map.lines() {
        let mut it = line.split_whitespace();
        let (Some(t), Some(repo), _) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        tasks.push(t.to_owned());
        io_of.insert(t.to_owned(), repo.to_owned());
    }

    let mut rows: Vec<Value> = Vec::new();
    for t in &tasks {
        let letter = t.rsplit('_').next().unwrap_or("");
        let f = results_dir.join(format!("{t}.json"));
        if !f.exists() {
            rows.push(json!({"task": t, "missing": true}));
            continue;
        }
        let j: Value = serde_json::from_str(&std::fs::read_to_string(&f).expect("read result"))
            .expect("parse");
        let bnd = &j["binding"];
        let bind_status = bnd["status"].as_str().map(str::to_owned);
        let mut entry_spans: BTreeSet<String> = BTreeSet::default();
        for b in bnd["bindings"].as_array().into_iter().flatten() {
            if let Some(k) = span_key(&b["entry_call_span"]) {
                entry_spans.insert(k);
            }
        }
        for s in bnd["entry_call_spans"].as_array().into_iter().flatten() {
            if let Some(k) = span_key(s) {
                entry_spans.insert(k);
            }
        }
        let bounds = j["bounds"].as_array().cloned().unwrap_or_default();
        let mains: Vec<&Value> = bounds
            .iter()
            .filter(|b| {
                b["subject"]["scope"].as_str() == Some(&format!("function {letter}::main"))
                    && TIME_KINDS.contains(&b["cost_kind"].as_str().unwrap_or(""))
            })
            .collect();
        let evals: Vec<Value> = mains.iter().map(|b| eval_bound(b, &entry_spans)).collect();
        let ac19: Vec<&Value> = evals.iter().filter(|e| e["ac19"] == true).collect();
        let incl: Vec<&Value> = evals.iter().filter(|e| e["incl"] == true).collect();
        let (ref_desc, ref_num) = reference(t);
        let his: Vec<f64> = evals
            .iter()
            .filter_map(|e| e["upper"].as_str().and_then(|s| s.parse::<f64>().ok()))
            .collect();
        let ref_cmp =
            ref_num.and_then(|rn| his.iter().min_by(|a, b| a.total_cmp(b)).map(|m| m / rn));
        let detail: Vec<Value> = evals
            .iter()
            .map(|e| {
                json!({
                    "cost_kind": e["cost_kind"],
                    "derivation": e["derivation"],
                    "upper": e["upper"],
                    "spec_corr": e["spec_corr"],
                    "n_unverified_asm": e["n_unverified_asm"],
                    "expr": e["expr"],
                })
            })
            .collect();
        rows.push(json!({
            "task": t,
            "io": io_of.get(t),
            "bind": bind_status,
            "n_main": mains.len(),
            "n_incl": incl.len(),
            "n_ac19": ac19.len(),
            "ac19_kinds": sorted_kinds(&ac19),
            "incl_kinds": sorted_kinds(&incl),
            "ref": ref_desc,
            "ref_num": ref_num,
            "min_hi": his.iter().min_by(|a, b| a.total_cmp(b)),
            "ref_ratio": ref_cmp,
            "detail": detail,
        }));
    }

    let is_cd = |r: &Value| {
        !r["missing"].as_bool().unwrap_or(false)
            && matches!(
                r["task"].as_str().unwrap_or("").rsplit('_').next(),
                Some("c" | "d")
            )
    };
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
    let summary = json!({
        "label": label,
        "n": rows.len(),
        "ac19_tasks": count_pos("n_ac19"),
        "incl_tasks": count_pos("n_incl"),
        "gate_cd_ac19": gate("n_ac19"),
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
        String::new(),
        "| task | io | bind | ac19 | incl | ref | min_hi/ref |".to_owned(),
        "|---|---|---|---|---|---|---|".to_owned(),
    ];
    for r in out["rows"].as_array().expect("rows") {
        if r["missing"].as_bool().unwrap_or(false) {
            continue;
        }
        let rr = r["ref_ratio"]
            .as_f64()
            .map_or_else(|| "—".to_owned(), |x| format!("{x:.3}"));
        md.push(format!(
            "| {} | {} | {} | {} | {} | {} | {} |",
            r["task"].as_str().unwrap_or(""),
            r["io"].as_str().unwrap_or(""),
            r["bind"].as_str().unwrap_or(""),
            r["n_ac19"],
            r["n_incl"],
            r["ref"].as_str().unwrap_or(""),
            rr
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
        let e = eval_bound(&b, &entry(&["0:10:1-10:9"]));
        assert_eq!(e["spec_corr"], "verified");
        assert_eq!(e["ac19"], true);
    }

    /// Negative: a variable whose origin span matches no binding
    /// `entry_call_span` must not verify spec correlation.
    #[test]
    fn unmatched_variable_span_fails_ac19() {
        let b = bound(
            "iteration_count",
            "upper_bound",
            "8 * sym1",
            &["sym1"],
            &[("sym1", "0:99:1-99:9")],
            "0",
            "800",
        );
        let e = eval_bound(&b, &entry(&["0:10:1-10:9"]));
        assert_eq!(e["spec_corr"], "unverified");
        assert_eq!(e["ac19"], false);
    }

    /// Negative: partially-correlated variables stay `partial` and
    /// fail the strict gate.
    #[test]
    fn partial_correlation_fails_ac19() {
        let b = bound(
            "iteration_count",
            "upper_bound",
            "sym1 + sym2",
            &["sym1", "sym2"],
            &[("sym1", "0:10:1-10:9"), ("sym2", "0:77:1-77:9")],
            "0",
            "800",
        );
        let e = eval_bound(&b, &entry(&["0:10:1-10:9"]));
        assert_eq!(e["spec_corr"], "partial");
        assert_eq!(e["ac19"], false);
    }

    /// Negative: `unknown` derivation never passes even with perfect
    /// provenance.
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
        let e = eval_bound(&b, &entry(&["0:10:1-10:9"]));
        assert_eq!(e["ac19"], false);
    }

    /// Negative: vacuous bounds (0..0) are excluded.
    #[test]
    fn vacuous_bound_fails_ac19() {
        let b = bound(
            "iteration_count",
            "interval",
            "0",
            &[],
            &[],
            "0",
            "0",
        );
        let e = eval_bound(&b, &entry(&["0:10:1-10:9"]));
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
            let e = eval_bound(&b, &entry(&["0:10:1-10:9"]));
            assert_eq!(e["ac19"], false, "unresolved {kind} must fail");
        }
    }

    /// Negative: opaque/unmodeled touches in unresolved or evidence
    /// disqualify the bound.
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
        assert_eq!(eval_bound(&b, &entry(&["0:10:1-10:9"]))["ac19"], false);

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
        assert_eq!(eval_bound(&b2, &entry(&["0:10:1-10:9"]))["ac19"], false);
    }

    /// Negative: an unverified (non-discharged) assumption disqualifies
    /// even when every other criterion holds.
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
        let e = eval_bound(&b, &entry(&["0:10:1-10:9"]));
        assert_eq!(e["n_unverified_asm"], 1);
        assert_eq!(e["ac19"], false);
    }

    /// Negative: an unbounded symbolic expr with no numeric bound and
    /// an `unknown` term is non-trivial only if the expr is clean —
    /// `unknown` inside makes it trivial-fail unless hi <= 1e15.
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
        // hi > 1e15 and expr contains 'unknown' -> non_trivial = false
        let e = eval_bound(&b, &entry(&["0:10:1-10:9"]));
        assert_eq!(e["non_trivial"], false);
        assert_eq!(e["ac19"], false);
        b["value"]["upper"] = json!({"integer": "800"});
        let e2 = eval_bound(&b, &entry(&["0:10:1-10:9"]));
        assert_eq!(e2["non_trivial"], true, "finite hi rescues triviality");
    }

    /// Negative: variable-free (constant) bounds are provenance-
    /// trivial but still must satisfy every other criterion.
    #[test]
    fn constant_bound_is_provenance_trivial() {
        let b = bound(
            "iteration_count",
            "upper_bound",
            "42",
            &[],
            &[],
            "0",
            "42",
        );
        let e = eval_bound(&b, &entry(&[]));
        assert_eq!(e["spec_corr"], "constant");
        assert_eq!(e["ac19"], true);
    }
}
