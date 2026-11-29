//! Referential-integrity checks for a [`ProblemSpec`].
//!
//! The extractor is conservative, but consumers (`GenSpec` projection,
//! analysis) rely on the spec being internally consistent. These checks
//! are deliberately syntactic — they verify that references resolve and
//! literal contradictions are absent, not that constraints are
//! satisfiable.

use std::collections::{BTreeMap, BTreeSet};

use crate::expr::Expr;
use crate::spec::{Constraint, ProblemSpec, RelOp, Schema};

/// Severity of a [`Diagnostic`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// The spec is internally inconsistent; consumers should reject it.
    Error,
    /// Suspicious but possibly intentional; consumers may proceed.
    Warning,
}

/// One validation finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// Severity.
    pub severity: Severity,
    /// Human-readable message.
    pub message: String,
}

/// Validates `spec` and returns all findings (empty = clean).
#[must_use]
pub fn validate_spec(spec: &ProblemSpec) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let mut symbols: BTreeMap<&str, usize> = BTreeMap::new();
    let mut displays: BTreeSet<&str> = BTreeSet::new();

    for s in &spec.symbols {
        *symbols.entry(s.id.as_str()).or_default() += 1;
        if !displays.insert(s.display.as_str()) {
            out.push(Diagnostic {
                severity: Severity::Warning,
                message: format!("duplicate symbol display `{}`", s.display),
            });
        }
    }
    for (id, n) in &symbols {
        if *n > 1 {
            out.push(Diagnostic {
                severity: Severity::Error,
                message: format!("duplicate symbol id `{id}` ({n} declarations)"),
            });
        }
    }

    // Base names of declared symbol families (`X_i` → `X`).
    let symbol_bases: BTreeSet<String> = spec.symbols.iter().map(|s| base_of(&s.display)).collect();

    // Schema walk: scalar refs must resolve; collect expr vars.
    let mut expr_vars: BTreeSet<String> = BTreeSet::new();
    walk_schema(&spec.input, &spec.symbols, &mut out, &mut expr_vars);
    for c in &spec.constraints {
        walk_constraint(c, &mut expr_vars);
    }
    if let Some(rc) = &spec.output.repeat_count {
        collect_expr_vars(rc, &mut expr_vars);
    }

    // Unresolved variable bases: warn unless they look like binders
    // (single lowercase letter) — index variables are not symbols.
    for v in &expr_vars {
        if symbol_bases.contains(v) {
            continue;
        }
        let looks_like_binder =
            v.len() == 1 && v.chars().next().is_some_and(|c| c.is_ascii_lowercase());
        if !looks_like_binder {
            out.push(Diagnostic {
                severity: Severity::Warning,
                message: format!("variable `{v}` used but no symbol family declares it"),
            });
        }
    }

    // Contradictory literal bounds inside And-of-Compares.
    check_literal_bounds(&spec.constraints, &mut out);

    out
}

fn base_of(display: &str) -> String {
    match display.find('_') {
        Some(i) => display[..i].to_string(),
        None => display.to_string(),
    }
}

fn walk_schema(
    schema: &Schema,
    symbols: &[crate::spec::Symbol],
    out: &mut Vec<Diagnostic>,
    expr_vars: &mut BTreeSet<String>,
) {
    match schema {
        Schema::Scalar { symbol, .. } => {
            if !symbols.iter().any(|s| &s.id == symbol) {
                out.push(Diagnostic {
                    severity: Severity::Error,
                    message: format!("schema references undeclared symbol id `{symbol}`"),
                });
            }
        }
        Schema::Record { fields, .. } => {
            for f in fields {
                walk_schema(f, symbols, out, expr_vars);
            }
        }
        Schema::Repeat { count, body, .. } => {
            collect_expr_vars(count, expr_vars);
            walk_schema(body, symbols, out, expr_vars);
        }
        Schema::Choice { arms, .. } => {
            for arm in arms {
                collect_expr_vars(&arm.value, expr_vars);
                walk_schema(&arm.body, symbols, out, expr_vars);
            }
        }
        Schema::Sequence { items, .. } => {
            for i in items {
                walk_schema(i, symbols, out, expr_vars);
            }
        }
        Schema::Line { body, .. } | Schema::UntilEof { body, .. } => {
            walk_schema(body, symbols, out, expr_vars);
        }
        Schema::RepeatUntil {
            test_read,
            stop_condition,
            body,
            ..
        } => {
            walk_schema(test_read, symbols, out, expr_vars);
            walk_schema(body, symbols, out, expr_vars);
            if let Some(e) = stop_condition {
                collect_expr_vars(e, expr_vars);
            }
        }
        Schema::Unknown { .. } => {}
    }
}

fn walk_constraint(c: &Constraint, expr_vars: &mut BTreeSet<String>) {
    match c {
        Constraint::Compare { lhs, rhs, .. } => {
            collect_expr_vars(lhs, expr_vars);
            collect_expr_vars(rhs, expr_vars);
        }
        Constraint::And { items, .. } | Constraint::Or { items, .. } => {
            for i in items {
                walk_constraint(i, expr_vars);
            }
        }
        Constraint::Implies {
            antecedent,
            consequent,
            ..
        } => {
            walk_constraint(antecedent, expr_vars);
            walk_constraint(consequent, expr_vars);
        }
        Constraint::ForAll {
            binders, predicate, ..
        } => {
            for b in binders {
                collect_expr_vars(&b.lo, expr_vars);
                collect_expr_vars(&b.hi, expr_vars);
            }
            walk_constraint(predicate, expr_vars);
        }
        Constraint::Domain { values, .. } => {
            for v in values {
                collect_expr_vars(v, expr_vars);
            }
        }
        Constraint::GlobalPredicate { args, .. } => {
            for a in args {
                collect_expr_vars(a, expr_vars);
            }
        }
        Constraint::Unknown { .. } => {}
    }
}

fn collect_expr_vars(e: &Expr, out: &mut BTreeSet<String>) {
    match e {
        Expr::Var(v) => {
            out.insert(v.base.clone());
            for i in &v.indices {
                collect_expr_vars(i, out);
            }
        }
        Expr::Neg(x) | Expr::Abs(x) => collect_expr_vars(x, out),
        Expr::Add(xs)
        | Expr::Mul(xs)
        | Expr::Min(xs)
        | Expr::Max(xs)
        | Expr::Set(xs)
        | Expr::Tuple(xs) => {
            for x in xs {
                collect_expr_vars(x, out);
            }
        }
        Expr::Div { lhs, rhs } | Expr::Pow { lhs, rhs } => {
            collect_expr_vars(lhs, out);
            collect_expr_vars(rhs, out);
        }
        Expr::Sum { lo, hi, body, .. } | Expr::Prod { lo, hi, body, .. } => {
            collect_expr_vars(lo, out);
            collect_expr_vars(hi, out);
            collect_expr_vars(body, out);
        }
        Expr::Len { value, .. } => collect_expr_vars(value, out),
        Expr::Int(_) => {}
    }
}

/// Detects `And[lo <= X, X <= hi]` patterns where both bounds are integer
/// literals and the effective lower bound exceeds the upper bound — a
/// guaranteed-empty domain emitted by a rule bug, not by the statement.
fn check_literal_bounds(constraints: &[Constraint], out: &mut Vec<Diagnostic>) {
    for c in constraints {
        match c {
            Constraint::And { items, .. } => {
                let mut lowers: BTreeMap<String, i128> = BTreeMap::new();
                let mut uppers: BTreeMap<String, i128> = BTreeMap::new();
                for it in items {
                    if let Constraint::Compare { lhs, op, rhs, .. } = it {
                        record_literal_bound(lhs, *op, rhs, &mut lowers, &mut uppers);
                    }
                }
                for (var, lo) in &lowers {
                    if let Some(hi) = uppers.get(var) {
                        if lo > hi {
                            out.push(Diagnostic {
                                severity: Severity::Error,
                                message: format!(
                                    "contradictory literal bounds: `{var}` lo={lo} > hi={hi}"
                                ),
                            });
                        }
                    }
                }
                check_literal_bounds(items, out);
            }
            Constraint::Or { items, .. } => check_literal_bounds(items, out),
            Constraint::Implies {
                antecedent,
                consequent,
                ..
            } => {
                check_literal_bounds(std::slice::from_ref(antecedent), out);
                check_literal_bounds(std::slice::from_ref(consequent), out);
            }
            Constraint::ForAll { predicate, .. } => {
                check_literal_bounds(std::slice::from_ref(predicate), out);
            }
            _ => {}
        }
    }
}

/// Records an integer literal bound on a variable, normalizing
/// `Int <= Var`, `Var >= Int`, `Var <= Int`, `Int >= Var` forms. Strict
/// inequalities adjust the effective bound by 1.
fn record_literal_bound(
    lhs: &Expr,
    op: RelOp,
    rhs: &Expr,
    lowers: &mut BTreeMap<String, i128>,
    uppers: &mut BTreeMap<String, i128>,
) {
    let int_val = |e: &Expr| e.as_int();
    let var_key = |e: &Expr| {
        if let Expr::Var(_) = e {
            Some(e.key())
        } else {
            None
        }
    };
    // (constant side value, var side key, is_lower_bound, strict)
    let bound = match (lhs, op, rhs) {
        // `k <= v` / `k < v` → lower bound k
        (Expr::Int(_), RelOp::Le, Expr::Var(_)) => {
            int_val(lhs).map(|k| (var_key(rhs).unwrap(), k, true, false))
        }
        (Expr::Int(_), RelOp::Lt, Expr::Var(_)) => {
            int_val(lhs).map(|k| (var_key(rhs).unwrap(), k, true, true))
        }
        // `v >= k` / `v > k` → lower bound k
        (Expr::Var(_), RelOp::Ge, Expr::Int(_)) => {
            int_val(rhs).map(|k| (var_key(lhs).unwrap(), k, true, false))
        }
        (Expr::Var(_), RelOp::Gt, Expr::Int(_)) => {
            int_val(rhs).map(|k| (var_key(lhs).unwrap(), k, true, true))
        }
        // `v <= k` / `v < k` → upper bound k
        (Expr::Var(_), RelOp::Le, Expr::Int(_)) => {
            int_val(rhs).map(|k| (var_key(lhs).unwrap(), k, false, false))
        }
        (Expr::Var(_), RelOp::Lt, Expr::Int(_)) => {
            int_val(rhs).map(|k| (var_key(lhs).unwrap(), k, false, true))
        }
        // `k >= v` / `k > v` → upper bound k
        (Expr::Int(_), RelOp::Ge, Expr::Var(_)) => {
            int_val(lhs).map(|k| (var_key(rhs).unwrap(), k, false, false))
        }
        (Expr::Int(_), RelOp::Gt, Expr::Var(_)) => {
            int_val(lhs).map(|k| (var_key(rhs).unwrap(), k, false, true))
        }
        _ => None,
    };
    if let Some((key, k, is_lower, strict)) = bound {
        // Effective integer bound: `k < v` ⇔ `k+1 <= v`; `v < k` ⇔ `v <= k-1`.
        let effective = if is_lower {
            if strict { k + 1 } else { k }
        } else if strict {
            k - 1
        } else {
            k
        };
        let map = if is_lower { lowers } else { uppers };
        map.entry(key)
            .and_modify(|e| {
                if is_lower {
                    *e = (*e).max(effective);
                } else {
                    *e = (*e).min(effective);
                }
            })
            .or_insert(effective);
    }
}
