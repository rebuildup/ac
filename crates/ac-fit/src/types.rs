//! Rust type candidates derived from the Problem Spec (issue #502, §8.1,
//! ledger I-18).
//!
//! Candidates are *suggestions with rationale*, never guarantees:
//!
//! - Only spec-declared information is used — literal value bounds from
//!   constraints that hold unconditionally (top-level constraints, `And`
//!   conjuncts, `ForAll` predicates), explicit `Domain` value sets, and
//!   role hints (repeat counts, loop indices). Bounds inside `Or`
//!   branches or `Implies` consequents are conditional and are not used.
//! - `usize` candidates always carry the target-dependent-width caveat;
//!   nothing here claims the *solution's* intermediate arithmetic is
//!   overflow-free — only that the input value range fits the type.
//! - Symbols with no usable evidence get no fabricated candidates.
//!
//! The `usize`-for-counts convention mirrors `ac-iogen`'s binding rules
//! (repeat-count and index symbols bind as `usize`, other integers as
//! `i64`): candidates align with what the generator would emit rather
//! than duplicating a competing rule.

use std::collections::{BTreeSet, HashMap, HashSet};

use ac_spec::{Constraint, Expr, ProblemSpec, RelOp, Schema, Symbol, SymbolId, SymbolType, VarRef};
use serde::{Deserialize, Serialize};

/// Rust type candidates for one spec symbol.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TypeCandidates {
    /// Stable spec symbol id.
    pub symbol: SymbolId,
    /// Display name as written in the statement.
    pub display: String,
    /// Declared spec type (`int`, `string`, `unknown`).
    pub declared: String,
    /// Role hints that influenced the candidates (e.g. `repeat_count`,
    /// `index`). Empty when no role evidence exists.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    /// The value-range evidence the candidates rest on, when any bound
    /// was found. `lo`/`hi` are canonical integer texts; `None` means
    /// that side is unbounded in the extracted spec.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<RangeEvidence>,
    /// Candidate Rust types with per-candidate rationale.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<TypeSuggestion>,
    /// Caveats and absence notes (unverified sides, missing evidence).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// One suggested Rust type plus the reason it is a candidate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TypeSuggestion {
    /// Rust type spelling (e.g. `i64`, `usize`, `String`).
    pub ty: String,
    /// Why this type is suggested, including which bounds were checked
    /// and which sides remain unverified.
    pub rationale: String,
}

/// Value-range evidence behind a [`TypeCandidates`] entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RangeEvidence {
    /// Effective lower bound, canonical integer text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lo: Option<String>,
    /// Effective upper bound, canonical integer text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hi: Option<String>,
    /// Where the bounds came from (e.g. `constraint`, `domain`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
}

/// Infers type candidates for every declared spec symbol.
#[must_use]
pub fn infer_type_candidates(spec: &ProblemSpec) -> Vec<TypeCandidates> {
    let ctx = Ctx::new(spec);
    spec.symbols
        .iter()
        .map(|symbol| candidates_for(symbol, &ctx, spec))
        .collect()
}

/// Shared inference state: symbol lookup tables and role-hint sets.
struct Ctx {
    /// display/base name → symbol index (first declaration wins, same as
    /// `ac-iogen`).
    by_name: HashMap<String, usize>,
    /// Symbols referenced by repeat `count` expressions.
    count_symbols: HashSet<SymbolId>,
    /// Symbols used as repeat loop indices.
    index_symbols: HashSet<SymbolId>,
}

impl Ctx {
    fn new(spec: &ProblemSpec) -> Self {
        let mut by_name = HashMap::new();
        for (i, s) in spec.symbols.iter().enumerate() {
            by_name.entry(s.display.clone()).or_insert(i);
            by_name.entry(base_of(&s.display)).or_insert(i);
        }
        let mut count_symbols = HashSet::new();
        let mut index_symbols = HashSet::new();
        collect_schema_roles(
            &spec.input,
            &by_name,
            &spec.symbols,
            &mut count_symbols,
            &mut index_symbols,
        );
        Self {
            by_name,
            count_symbols,
            index_symbols,
        }
    }

    /// Whether `var` refers to the symbol at `idx`. Indexed vars match
    /// on their base (`X_i`, `X_j` → the `X` family); plain vars match
    /// display or base.
    fn var_matches(&self, var: &VarRef, idx: usize) -> bool {
        let key = if var.indices.is_empty() {
            var.display()
        } else {
            var.base.clone()
        };
        self.by_name.get(&key).is_some_and(|&i| i == idx)
    }
}

/// `A_i` → `A`, `N` → `N`.
fn base_of(display: &str) -> String {
    match display.find('_') {
        Some(i) => display[..i].to_owned(),
        None => display.to_owned(),
    }
}

/// Walks the input schema collecting repeat-count variables and index
/// symbols — the same role convention `ac-iogen` uses for `usize`.
fn collect_schema_roles(
    schema: &Schema,
    by_name: &HashMap<String, usize>,
    symbols: &[Symbol],
    count_symbols: &mut HashSet<SymbolId>,
    index_symbols: &mut HashSet<SymbolId>,
) {
    match schema {
        Schema::Sequence { items, .. } | Schema::Record { fields: items, .. } => {
            for item in items {
                collect_schema_roles(item, by_name, symbols, count_symbols, index_symbols);
            }
        }
        Schema::Repeat {
            count, index, body, ..
        } => {
            mark_expr_symbols(count, by_name, symbols, count_symbols);
            if let Some(id) = index {
                index_symbols.insert(id.clone());
            }
            collect_schema_roles(body, by_name, symbols, count_symbols, index_symbols);
        }
        Schema::Line { body, .. } | Schema::UntilEof { body, .. } => {
            collect_schema_roles(body, by_name, symbols, count_symbols, index_symbols);
        }
        Schema::Choice { arms, .. } => {
            for arm in arms {
                collect_schema_roles(&arm.body, by_name, symbols, count_symbols, index_symbols);
            }
        }
        Schema::RepeatUntil {
            test_read, body, ..
        } => {
            collect_schema_roles(test_read, by_name, symbols, count_symbols, index_symbols);
            collect_schema_roles(body, by_name, symbols, count_symbols, index_symbols);
        }
        _ => {}
    }
}

/// Marks every symbol referenced by `expr` as count-used.
fn mark_expr_symbols(
    expr: &Expr,
    by_name: &HashMap<String, usize>,
    symbols: &[Symbol],
    out: &mut HashSet<SymbolId>,
) {
    match expr {
        Expr::Var(v) => {
            if v.indices.is_empty() {
                if let Some(&i) = by_name.get(&v.base) {
                    out.insert(symbols[i].id.clone());
                }
            }
        }
        Expr::Neg(e) | Expr::Abs(e) => mark_expr_symbols(e, by_name, symbols, out),
        Expr::Len { value, .. } => mark_expr_symbols(value, by_name, symbols, out),
        Expr::Add(xs)
        | Expr::Mul(xs)
        | Expr::Min(xs)
        | Expr::Max(xs)
        | Expr::Set(xs)
        | Expr::Tuple(xs) => {
            for x in xs {
                mark_expr_symbols(x, by_name, symbols, out);
            }
        }
        Expr::Div { lhs, rhs } | Expr::Pow { lhs, rhs } => {
            mark_expr_symbols(lhs, by_name, symbols, out);
            mark_expr_symbols(rhs, by_name, symbols, out);
        }
        Expr::Sum { lo, hi, body, .. } | Expr::Prod { lo, hi, body, .. } => {
            for e in [lo.as_ref(), hi.as_ref(), body.as_ref()] {
                mark_expr_symbols(e, by_name, symbols, out);
            }
        }
        Expr::Int(_) => {}
    }
}

/// Integer literal bounds collected per symbol.
#[derive(Default)]
struct Bounds {
    lo: Option<i128>,
    hi: Option<i128>,
    sources: BTreeSet<String>,
}

impl Bounds {
    fn tighten_lo(&mut self, v: i128, source: &str) {
        self.lo = Some(self.lo.map_or(v, |cur| cur.max(v)));
        self.sources.insert(source.to_owned());
    }

    fn tighten_hi(&mut self, v: i128, source: &str) {
        self.hi = Some(self.hi.map_or(v, |cur| cur.min(v)));
        self.sources.insert(source.to_owned());
    }
}

/// Builds the candidate entry for one symbol.
fn candidates_for(symbol: &Symbol, ctx: &Ctx, spec: &ProblemSpec) -> TypeCandidates {
    let mut notes = Vec::new();
    let mut roles = Vec::new();
    if ctx.count_symbols.contains(&symbol.id) {
        roles.push("repeat_count".to_owned());
    }
    if ctx.index_symbols.contains(&symbol.id) {
        roles.push("index".to_owned());
    }

    match symbol.ty {
        SymbolType::String { .. } => TypeCandidates {
            symbol: symbol.id.clone(),
            display: symbol.display.clone(),
            declared: "string".to_owned(),
            roles,
            range: None,
            suggestions: vec![TypeSuggestion {
                ty: "String".to_owned(),
                rationale: "declared string symbol; read as a string token".to_owned(),
            }],
            notes,
        },
        SymbolType::Unknown => {
            notes.push("symbol type is unknown in the spec; no candidates".to_owned());
            TypeCandidates {
                symbol: symbol.id.clone(),
                display: symbol.display.clone(),
                declared: "unknown".to_owned(),
                roles,
                range: None,
                suggestions: Vec::new(),
                notes,
            }
        }
        SymbolType::Int => int_candidates(symbol, ctx, spec, roles, &mut notes),
    }
}

/// Signed primitive ladder, narrowest first. Bounds are `i128`, so
/// every entry fits inside the evidence domain by construction.
const SIGNED_INT_TYPES: &[(&str, i128, i128)] = &[
    ("i8", -128, 127),
    ("i16", -32768, 32767),
    ("i32", -2_147_483_648, 2_147_483_647),
    ("i64", -9_223_372_036_854_775_808, 9_223_372_036_854_775_807),
    ("i128", i128::MIN, i128::MAX),
];

/// Unsigned primitive ladder. `u128`'s top exceeds `i128`, but range
/// evidence is `i128`-bounded, so `i128::MAX` is the effective cap —
/// any representable upper bound already fits.
const UNSIGNED_INT_TYPES: &[(&str, i128, i128)] = &[
    ("u8", 0, 255),
    ("u16", 0, 65535),
    ("u32", 0, 4_294_967_295),
    ("u64", 0, 18_446_744_073_709_551_615),
    ("u128", 0, i128::MAX),
];

/// Builds the suggestion list for an integer symbol from collected
/// [`Bounds`] plus role hints, appending caveats to `notes`.
///
/// A type is a *verified* candidate only when both bounds are proven
/// and fit. With partial evidence only the widest safe conventional
/// defaults are suggested — narrower types cannot be verified.
fn int_suggestions(
    bounds: &Bounds,
    roles: &[String],
    notes: &mut Vec<String>,
) -> Vec<TypeSuggestion> {
    let mut suggestions: Vec<TypeSuggestion> = Vec::new();
    let lo = bounds.lo;
    let hi = bounds.hi;
    let lo_text = lo.map_or_else(|| "-∞".to_owned(), |v| v.to_string());
    let hi_text = hi.map_or_else(|| "+∞".to_owned(), |v| v.to_string());
    let verified = lo.is_some() && hi.is_some();
    let lo_fits = |min: i128| lo.is_none_or(|v| v >= min);
    let hi_fits = |max: i128| hi.is_none_or(|v| v <= max);

    if verified {
        for (name, min, max) in SIGNED_INT_TYPES {
            if lo_fits(*min) && hi_fits(*max) {
                suggestions.push(TypeSuggestion {
                    ty: (*name).to_owned(),
                    rationale: format!("range [{lo_text}, {hi_text}] fits {name}"),
                });
            }
        }
        // Unsigned candidates require a proven non-negative lower bound.
        if lo.is_some_and(|v| v >= 0) {
            for (name, min, max) in UNSIGNED_INT_TYPES {
                if lo_fits(*min) && hi_fits(*max) {
                    suggestions.push(TypeSuggestion {
                        ty: (*name).to_owned(),
                        rationale: format!("non-negative range [{lo_text}, {hi_text}] fits {name}"),
                    });
                }
            }
            // usize fits when the range is non-negative and within the
            // widest common target (u64). Width caveat is in `notes`.
            if hi_fits(i128::from(u64::MAX)) {
                suggestions.push(TypeSuggestion {
                    ty: "usize".to_owned(),
                    rationale: format!(
                        "non-negative range [{lo_text}, {hi_text}] fits usize on 64-bit targets"
                    ),
                });
            }
        }
    } else if lo.is_some() || hi.is_some() {
        // Partial evidence: suggest only a wide signed default whose
        // *known* side fits; the unverified side is named explicitly.
        let ty = if lo_fits(i128::from(i64::MIN)) && hi_fits(i128::from(i64::MAX)) {
            Some("i64")
        } else if lo_fits(i128::MIN) && hi_fits(i128::MAX) {
            Some("i128")
        } else {
            None
        };
        if let Some(ty) = ty {
            suggestions.push(TypeSuggestion {
                ty: ty.to_owned(),
                rationale: format!(
                    "partial range [{lo_text}, {hi_text}] fits {ty}; unbounded side(s) not verified — conventional default"
                ),
            });
        } else {
            notes.push(
                "known range bounds exceed i128 on at least one side; no safe integer candidate"
                    .to_owned(),
            );
        }
    }

    // Role-based usize candidate (ac-iogen convention), independent of
    // the proven range.
    if roles.iter().any(|r| r == "repeat_count" || r == "index") {
        if lo.is_some_and(|v| v < 0) {
            notes.push(
                "count/index role suggests usize, but the proven lower bound is negative"
                    .to_owned(),
            );
        } else {
            let caveat = if lo.is_none() {
                "; lower bound unverified — requires non-negative inputs"
            } else {
                ""
            };
            let already = suggestions.iter().any(|s| s.ty == "usize");
            if !already {
                suggestions.push(TypeSuggestion {
                    ty: "usize".to_owned(),
                    rationale: format!(
                        "used as a repeat count/index (ac-iogen usize convention){caveat}"
                    ),
                });
            }
        }
    }

    if suggestions.is_empty() {
        notes.push(
            "no value-range or role evidence yields a candidate; types withheld rather than guessed"
                .to_owned(),
        );
    }
    if (lo.is_none() || hi.is_none()) && !suggestions.is_empty() {
        notes.push(
            "range evidence is partial; unbounded sides are not verified against any type"
                .to_owned(),
        );
    }
    notes.push(
        "candidates cover the input value range only; intermediate arithmetic overflow is not guaranteed safe"
            .to_owned(),
    );
    notes.push("usize/isize width is target-dependent".to_owned());
    suggestions
}

/// Integer-symbol candidates: literal bounds → fitting primitive types,
/// plus the `usize` role candidate when the symbol is a count/index.
fn int_candidates(
    symbol: &Symbol,
    ctx: &Ctx,
    spec: &ProblemSpec,
    roles: Vec<String>,
    notes: &mut Vec<String>,
) -> TypeCandidates {
    let idx = ctx
        .by_name
        .get(&symbol.display)
        .copied()
        .or_else(|| ctx.by_name.get(&base_of(&symbol.display)).copied());
    let mut bounds = Bounds::default();
    if let Some(i) = idx {
        for constraint in &spec.constraints {
            collect_from_constraint(constraint, i, ctx, &mut bounds);
        }
    }
    let range = if bounds.lo.is_some() || bounds.hi.is_some() {
        Some(RangeEvidence {
            lo: bounds.lo.map(|v| v.to_string()),
            hi: bounds.hi.map(|v| v.to_string()),
            sources: bounds.sources.iter().cloned().collect(),
        })
    } else {
        None
    };

    let suggestions = int_suggestions(&bounds, &roles, notes);

    TypeCandidates {
        symbol: symbol.id.clone(),
        display: symbol.display.clone(),
        declared: "int".to_owned(),
        roles,
        range,
        suggestions,
        notes: std::mem::take(notes),
    }
}

/// Recursive bound collection. Only positions whose predicate holds for
/// *every* input contribute: top-level constraints, `And` conjuncts,
/// and `ForAll` predicates (still universal over their binders).
/// `Or`, `Implies`, `GlobalPredicate`, and `Unknown` nodes contribute
/// nothing — a bound true on one branch is not a bound.
fn collect_from_constraint(constraint: &Constraint, idx: usize, ctx: &Ctx, bounds: &mut Bounds) {
    match constraint {
        Constraint::Compare { lhs, op, rhs, .. } => {
            record_compare(lhs, *op, rhs, idx, ctx, bounds, "constraint");
        }
        Constraint::And { items, .. } => {
            for item in items {
                collect_from_constraint(item, idx, ctx, bounds);
            }
        }
        Constraint::ForAll { predicate, .. } => {
            collect_from_constraint(predicate, idx, ctx, bounds);
        }
        Constraint::Domain { symbol, values, .. } => {
            collect_domain_bounds(symbol, values, idx, ctx, bounds);
        }
        _ => {}
    }
}

/// Records `var <op> literal` / `literal <op> var` bounds for the symbol
/// at `idx`, normalizing all orientations and strict inequalities.
fn record_compare(
    lhs: &Expr,
    op: RelOp,
    rhs: &Expr,
    idx: usize,
    ctx: &Ctx,
    bounds: &mut Bounds,
    source: &str,
) {
    // Resolve which side is the tracked var and which is the literal.
    // (bound value, is_lower_bound_on_var, strict)
    let bound = match (lhs, op, rhs) {
        (Expr::Var(v), RelOp::Le, Expr::Int(_)) => ctx
            .var_matches(v, idx)
            .then(|| (rhs.as_int(), false, false)),
        (Expr::Var(v), RelOp::Lt, Expr::Int(_)) => {
            ctx.var_matches(v, idx).then(|| (rhs.as_int(), false, true))
        }
        (Expr::Var(v), RelOp::Ge, Expr::Int(_)) => {
            ctx.var_matches(v, idx).then(|| (rhs.as_int(), true, false))
        }
        (Expr::Var(v), RelOp::Gt, Expr::Int(_)) => {
            ctx.var_matches(v, idx).then(|| (rhs.as_int(), true, true))
        }
        (Expr::Int(_), RelOp::Le, Expr::Var(v)) => {
            ctx.var_matches(v, idx).then(|| (lhs.as_int(), true, false))
        }
        (Expr::Int(_), RelOp::Lt, Expr::Var(v)) => {
            ctx.var_matches(v, idx).then(|| (lhs.as_int(), true, true))
        }
        (Expr::Int(_), RelOp::Ge, Expr::Var(v)) => ctx
            .var_matches(v, idx)
            .then(|| (lhs.as_int(), false, false)),
        (Expr::Int(_), RelOp::Gt, Expr::Var(v)) => {
            ctx.var_matches(v, idx).then(|| (lhs.as_int(), false, true))
        }
        _ => None,
    };
    let Some((value, is_lower, strict)) = bound else {
        return;
    };
    let Some(value) = value else { return };
    // `v < k` ⇔ `v <= k-1`; `k < v` ⇔ `k+1 <= v`.
    let effective = if is_lower {
        if strict {
            value.checked_add(1)
        } else {
            Some(value)
        }
    } else if strict {
        value.checked_sub(1)
    } else {
        Some(value)
    };
    let Some(effective) = effective else { return };
    if is_lower {
        bounds.tighten_lo(effective, source);
    } else {
        bounds.tighten_hi(effective, source);
    }
}

/// `symbol in {v1, v2, ...}` contributes exact bounds when every listed
/// value is an integer literal and `symbol` resolves to the tracked
/// symbol.
fn collect_domain_bounds(
    display: &str,
    values: &[Expr],
    idx: usize,
    ctx: &Ctx,
    bounds: &mut Bounds,
) {
    let Some(&i) = ctx.by_name.get(display) else {
        return;
    };
    if i != idx {
        return;
    }
    let ints: Option<Vec<i128>> = values.iter().map(Expr::as_int).collect();
    let Some(ints) = ints.filter(|v| !v.is_empty()) else {
        return;
    };
    if let Some(lo) = ints.iter().copied().min() {
        bounds.tighten_lo(lo, "domain");
    }
    if let Some(hi) = ints.iter().copied().max() {
        bounds.tighten_hi(hi, "domain");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_spec::{
        Encoding, IndexRange, OutputSpec, ProblemSpec, ResourceLimits, SPEC_SCHEMA_VERSION,
    };

    fn e(text: &str) -> Expr {
        Expr::parse(text).expect("expr")
    }

    fn cmp(lhs: &str, op: RelOp, rhs: &str) -> Constraint {
        Constraint::Compare {
            lhs: e(lhs),
            op,
            rhs: e(rhs),
            provenance: None,
        }
    }

    fn and(items: Vec<Constraint>) -> Constraint {
        Constraint::And {
            items,
            provenance: None,
        }
    }

    fn int_spec(constraints: Vec<Constraint>) -> ProblemSpec {
        ProblemSpec {
            schema_version: SPEC_SCHEMA_VERSION.to_owned(),
            problem: ac_analysis::VersionedRef {
                id: "p".to_owned(),
                version: "t".to_owned(),
                digest: None,
            },
            language: "en".to_owned(),
            symbols: vec![
                Symbol {
                    id: "N".to_owned(),
                    display: "N".to_owned(),
                    ty: SymbolType::Int,
                    provenance: None,
                },
                Symbol {
                    id: "A".to_owned(),
                    display: "A_i".to_owned(),
                    ty: SymbolType::Int,
                    provenance: None,
                },
                Symbol {
                    id: "S".to_owned(),
                    display: "S".to_owned(),
                    ty: SymbolType::String {
                        len: None,
                        alphabet: None,
                    },
                    provenance: None,
                },
                Symbol {
                    id: "Q".to_owned(),
                    display: "Q".to_owned(),
                    ty: SymbolType::Unknown,
                    provenance: None,
                },
            ],
            input: Schema::Sequence {
                items: vec![
                    Schema::Scalar {
                        symbol: "N".to_owned(),
                        encoding: Encoding::Integer,
                        provenance: None,
                    },
                    Schema::Repeat {
                        count: e("N"),
                        index: Some("I".to_owned()),
                        body: Box::new(Schema::Scalar {
                            symbol: "A".to_owned(),
                            encoding: Encoding::Integer,
                            provenance: None,
                        }),
                        provenance: None,
                    },
                    Schema::Scalar {
                        symbol: "S".to_owned(),
                        encoding: Encoding::String,
                        provenance: None,
                    },
                ],
                provenance: None,
            },
            constraints,
            output: OutputSpec::default(),
            limits: ResourceLimits::default(),
            unparsed: Vec::new(),
            notes: Vec::new(),
        }
    }

    #[test]
    fn literal_bounds_produce_ranged_candidates() {
        let spec = int_spec(vec![
            and(vec![
                cmp("1", RelOp::Le, "N"),
                cmp("N", RelOp::Le, "1000000000"),
            ]),
            Constraint::ForAll {
                binders: vec![IndexRange {
                    var: "i".to_owned(),
                    lo: e("1"),
                    lo_exclusive: false,
                    hi: e("N"),
                    hi_exclusive: false,
                }],
                predicate: Box::new(and(vec![
                    cmp("1", RelOp::Le, "A_i"),
                    cmp("A_i", RelOp::Le, "1000000000"),
                ])),
                provenance: None,
            },
        ]);
        let out = infer_type_candidates(&spec);
        let n = out.iter().find(|c| c.symbol == "N").expect("N");
        assert_eq!(n.range.as_ref().and_then(|r| r.lo.as_deref()), Some("1"));
        assert_eq!(
            n.range.as_ref().and_then(|r| r.hi.as_deref()),
            Some("1000000000")
        );
        let tys: Vec<&str> = n.suggestions.iter().map(|s| s.ty.as_str()).collect();
        assert!(tys.contains(&"i32"), "{tys:?}");
        assert!(tys.contains(&"i64"));
        assert!(tys.contains(&"usize"), "count role: {tys:?}");
        assert!(!tys.contains(&"i8"));
        // A_i shares the family range.
        let a = out.iter().find(|c| c.symbol == "A").expect("A");
        assert_eq!(
            a.range.as_ref().and_then(|r| r.hi.as_deref()),
            Some("1000000000")
        );
    }

    #[test]
    fn negative_range_excludes_unsigned() {
        let spec = int_spec(vec![and(vec![
            cmp("-100", RelOp::Le, "N"),
            cmp("N", RelOp::Le, "100"),
        ])]);
        let out = infer_type_candidates(&spec);
        let n = out.iter().find(|c| c.symbol == "N").expect("N");
        let tys: Vec<&str> = n.suggestions.iter().map(|s| s.ty.as_str()).collect();
        assert!(tys.contains(&"i8"));
        assert!(!tys.iter().any(|t| t.starts_with('u')), "{tys:?}");
        // N is the repeat count, but the proven lower bound is negative —
        // the usize role suggestion is suppressed with an explanatory
        // note rather than emitted unconditionally.
        assert!(!tys.contains(&"usize"), "{tys:?}");
        assert!(
            n.notes.iter().any(|t| t.contains("negative")),
            "{:?}",
            n.notes
        );
    }

    #[test]
    fn or_branch_bounds_are_not_used() {
        let spec = int_spec(vec![Constraint::Or {
            items: vec![cmp("1", RelOp::Le, "N"), cmp("N", RelOp::Le, "5")],
            provenance: None,
        }]);
        let out = infer_type_candidates(&spec);
        let n = out.iter().find(|c| c.symbol == "N").expect("N");
        assert!(n.range.is_none(), "conditional bound must not apply");
    }

    #[test]
    fn no_evidence_withholds_candidates() {
        let spec = int_spec(Vec::new());
        let out = infer_type_candidates(&spec);
        let q = out.iter().find(|c| c.symbol == "Q").expect("Q");
        assert_eq!(q.suggestions.len(), 0);
        let a = out.iter().find(|c| c.symbol == "A").expect("A");
        // A is a repeat element, not a count — no range and no role.
        assert_eq!(a.suggestions.len(), 0);
        assert!(a.range.is_none());
        // N is the repeat count: usize role candidate survives even
        // without range evidence.
        let n = out.iter().find(|c| c.symbol == "N").expect("N");
        let tys: Vec<&str> = n.suggestions.iter().map(|s| s.ty.as_str()).collect();
        assert_eq!(tys, ["usize"]);
    }

    #[test]
    fn string_and_unknown_symbols() {
        let spec = int_spec(Vec::new());
        let out = infer_type_candidates(&spec);
        let s = out.iter().find(|c| c.symbol == "S").expect("S");
        assert_eq!(s.suggestions[0].ty, "String");
        let q = out.iter().find(|c| c.symbol == "Q").expect("Q");
        assert_eq!(q.declared, "unknown");
        assert_eq!(q.suggestions.len(), 0);
    }

    #[test]
    fn domain_constraint_gives_exact_bounds() {
        let spec = int_spec(vec![Constraint::Domain {
            symbol: "A_i".to_owned(),
            values: vec![e("0"), e("1")],
            provenance: None,
        }]);
        let out = infer_type_candidates(&spec);
        let a = out.iter().find(|c| c.symbol == "A").expect("A");
        assert_eq!(a.range.as_ref().and_then(|r| r.lo.as_deref()), Some("0"));
        assert_eq!(a.range.as_ref().and_then(|r| r.hi.as_deref()), Some("1"));
        let tys: Vec<&str> = a.suggestions.iter().map(|s| s.ty.as_str()).collect();
        assert!(tys.contains(&"u8"), "{tys:?}");
        assert!(tys.contains(&"i8"));
    }
}
