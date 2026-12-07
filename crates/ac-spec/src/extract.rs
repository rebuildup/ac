//! Layer-2 deterministic extraction (issue #139, design doc §4.3–4.4).
//!
//! Ports the E4 spike's rule set (`docs/spikes/evaluation/125-e4-spec-extraction.md`
//! §2.2, §4) into the product boundary and fixes its known gaps:
//!
//! - **Provenance**: every emitted schema element and constraint carries
//!   [`FactProvenance`] with the original-text [`SourceSpan`], statement
//!   and extractor versions, extraction method, and verification state.
//! - **Canonical expressions**: every expression goes through
//!   [`Expr::parse`]; uninterpretable expression text fails the fact and
//!   the line lands in [`ProblemSpec::unparsed`] — never guessed.
//! - **Format coverage**: multi-line `<pre>` blocks, tuple-per-line
//!   repeats, `T case_i … case_T` test-case loops, `query_i` choice
//!   bodies, and `{0,1}` domains are lowered into the §4.1 [`Schema`]
//!   grammar instead of being dropped.
//! - **EN applicability**: the same rules run on `en` sections; English
//!   patterns are added only where they mirror the Japanese ones.
//!
//! Conservative fallback contract (ADR-0009 D-4): a line the rules cannot
//! interpret is preserved verbatim in `unparsed` with its span. Facts are
//! only emitted when the deterministic correspondence to the cited span
//! holds; heuristic interpretations carry
//! [`VerificationState::Assumed`] with an [`Assumption`].

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use ac_analysis::{
    Assumption, AssumptionPredicate, AssumptionState, AssumptionTier, IntegerText, SourceSpan,
    VersionedRef,
};
use regex::Regex;

use crate::document::{ContentLine, SectionBlock, StatementDocument};
use crate::expr::{self, Expr, LengthUnit, VarRef};
use crate::spec::{
    ChoiceArm, Constraint, Encoding, ExtractionMethod, FactProvenance, IndexRange, OutputLine,
    OutputSpec, PredicateKind, ProblemSpec, RelOp, ResourceLimits, SPEC_SCHEMA_VERSION, Schema,
    Symbol, SymbolId, SymbolType, UnparsedItem, UnparsedStage, VerificationState,
};

/// Placeholder families whose `<pre>` rows reference a detail format
/// defined elsewhere (`\mathrm{case}_i`, `\mathrm{query}_q`, …).
const PLACEHOLDER_BASES: &[&str] = &["case", "query", "testcase", "query_i"];

/// Extracts a [`ProblemSpec`] from `doc` using the `lang` section
/// (`ja` preferred by callers; pass `"en"` for the English measurement).
/// `limits` comes from [`crate::atcoder::parse_task_html`].
#[must_use]
pub fn extract_spec(doc: &StatementDocument, lang: &str, limits: &ResourceLimits) -> ProblemSpec {
    let chosen = doc
        .languages
        .iter()
        .find(|l| l.lang == lang)
        .or_else(|| doc.languages.iter().find(|l| l.lang == "ja"))
        .or_else(|| doc.languages.iter().find(|l| l.lang == "en"))
        .or_else(|| doc.languages.first());

    let mut spec = ProblemSpec {
        schema_version: SPEC_SCHEMA_VERSION.to_owned(),
        problem: doc.source.clone(),
        language: chosen.map_or(lang.to_owned(), |l| l.lang.clone()),
        symbols: Vec::new(),
        input: Schema::Unknown {
            note: "no statement sections".to_owned(),
            evidence: Vec::new(),
            provenance: None,
        },
        constraints: Vec::new(),
        output: OutputSpec::default(),
        limits: limits.clone(),
        unparsed: Vec::new(),
        notes: Vec::new(),
    };

    let Some(block) = chosen else {
        spec.notes
            .push("statement has no language sections".to_owned());
        return spec;
    };

    let mut cx = ExtractCtx::new(doc);

    // --- repeat / test-case detection over all text ---
    let all_text = block
        .sections
        .iter()
        .flat_map(|s| s.lines.iter().map(|l| l.text().to_owned()))
        .collect::<Vec<_>>()
        .join("\n");
    let repeat_var = detect_repeat_var(&all_text);

    // --- index-name hints from constraint/prose text (`X_i` → i) ---
    let index_hints = collect_index_hints(block);

    // --- sections ---
    let format_sec = block.sections.iter().find(|s| is_format_section(&s.title));
    let constraint_secs: Vec<&SectionBlock> = block
        .sections
        .iter()
        .filter(|s| is_constraint_section(&s.title))
        .collect();
    let output_sec = block.sections.iter().find(|s| is_output_section(&s.title));

    if format_sec.is_none() {
        spec.notes.push("no input-format section".to_owned());
    }
    if constraint_secs.is_empty() {
        spec.notes.push("no constraint section".to_owned());
    }

    // --- input schema ---
    if let Some(sec) = format_sec {
        let (schema, syms, unparsed) =
            parse_input_schema(sec, &mut cx, repeat_var.as_deref(), &index_hints);
        spec.input = schema;
        spec.symbols.extend(syms);
        spec.unparsed.extend(unparsed);
    }

    // --- constraints ---
    let mut string_vars: BTreeSet<String> = BTreeSet::new();
    for sec in &constraint_secs {
        for line in &sec.lines {
            parse_constraint_content(
                line,
                &sec.title,
                repeat_var.as_deref(),
                &mut cx,
                &mut spec.constraints,
                &mut string_vars,
            );
        }
    }
    // Structural/string facts mentioned outside the constraint section
    // (problem-statement prose), marked with their source section.
    for sec in &block.sections {
        if is_constraint_section(&sec.title)
            || is_format_section(&sec.title)
            || is_output_section(&sec.title)
            || is_sample_section(&sec.title)
        {
            continue;
        }
        for line in &sec.lines {
            scan_prose_line(line, &mut cx, &mut spec.constraints, &mut string_vars);
        }
    }

    // Resolve element types now that string_vars is complete.
    resolve_string_types(&mut spec.symbols, &string_vars);
    rewrite_abs_to_len(&mut spec.constraints, &string_vars);
    dedupe_constraints(&mut spec.constraints);

    // --- output evidence ---
    if let Some(sec) = output_sec {
        for line in &sec.lines {
            if matches!(line, ContentLine::Pre { .. }) || is_formatish(line.text()) {
                spec.output.lines.push(OutputLine {
                    text: line.text().to_owned(),
                    span: Some(line.span().clone()),
                });
            }
        }
    }
    if let Some(rv) = &repeat_var {
        spec.output.repeat_count = Expr::parse(rv).ok();
    }

    spec.unparsed.extend(cx.take_unparsed());
    spec
}

// ---------------------------------------------------------------------------
// Context: provenance factory + unparsed accumulation
// ---------------------------------------------------------------------------

struct ExtractCtx<'a> {
    doc: &'a StatementDocument,
    counter: usize,
    unparsed_items: Vec<UnparsedItem>,
    /// Query-count variable name observed in the format section
    /// (`query_Q` → `Q`), used as the `ForAll` upper bound for
    /// query-scoped constraints.
    query_var: Option<String>,
}

impl<'a> ExtractCtx<'a> {
    fn new(doc: &'a StatementDocument) -> Self {
        Self {
            doc,
            counter: 0,
            unparsed_items: Vec::new(),
            query_var: None,
        }
    }

    fn take_unparsed(&mut self) -> Vec<UnparsedItem> {
        std::mem::take(&mut self.unparsed_items)
    }

    fn next_id(&mut self, kind: &str) -> String {
        self.counter += 1;
        format!("{kind}-{}", self.counter)
    }

    fn prov(
        &mut self,
        rule: &str,
        span: Option<&SourceSpan>,
        method: ExtractionMethod,
        verification: VerificationState,
    ) -> FactProvenance {
        FactProvenance {
            source: self.doc.source.clone(),
            span: span.cloned(),
            extractor: VersionedRef {
                id: format!("ac-spec.rule.{rule}"),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                digest: None,
            },
            method,
            verification,
        }
    }

    /// Provenance for a deterministic fact confirmed against its span.
    fn verified(&mut self, rule: &str, span: Option<&SourceSpan>) -> FactProvenance {
        self.prov(
            rule,
            span,
            ExtractionMethod::DeterministicRule,
            VerificationState::Verified,
        )
    }

    /// Provenance for a fact resting on an explicit assumption.
    fn assumed(
        &mut self,
        rule: &str,
        span: Option<&SourceSpan>,
        kind: &str,
        detail: &str,
    ) -> FactProvenance {
        let id = self.next_id("asm");
        let assumption = Assumption {
            id: id.clone(),
            tier: AssumptionTier::InputDomain,
            predicate: AssumptionPredicate {
                kind: kind.to_owned(),
                parameters: BTreeMap::from([("detail".to_owned(), detail.to_owned())]),
            },
            state: AssumptionState::Unverified,
            depends_on: Vec::new(),
            residuals: Vec::new(),
        };
        self.prov(
            rule,
            span,
            ExtractionMethod::DeterministicRule,
            VerificationState::Assumed { assumption },
        )
    }

    /// Records an uninterpretable line in `unparsed` (never guesses).
    fn record_unparsed(
        &mut self,
        section: &str,
        text: &str,
        span: &SourceSpan,
        stage: UnparsedStage,
        reason: Option<String>,
    ) {
        self.unparsed_items.push(UnparsedItem {
            section: section.to_owned(),
            text: norm_tex(text),
            span: Some(span.clone()),
            stage,
            reason,
        });
    }
}

// ---------------------------------------------------------------------------
// Text normalization (ported from E4)
// ---------------------------------------------------------------------------

/// LaTeX/markup → ASCII normalization. Ported from the E4 scratch
/// extractor; the ordering of command replacements matters.
#[allow(clippy::too_many_lines)]
pub(crate) fn norm_tex(text: &str) -> String {
    const CMDS: &[(&str, &str)] = &[
        ("\\ldotsb", "..."),
        ("\\dotsb", "..."),
        ("\\dotsc", "..."),
        ("\\dotsm", "..."),
        ("\\dotsi", "..."),
        ("\\dotso", "..."),
        ("\\ldots", "..."),
        ("\\cdots", "..."),
        ("\\vdots", "..."),
        ("\\ddots", "..."),
        ("\\dots", "..."),
        ("\\leqq", "<="),
        ("\\leqslant", "<="),
        ("\\leq", "<="),
        ("\\le", "<="),
        ("\\geqq", ">="),
        ("\\geqslant", ">="),
        ("\\geq", ">="),
        ("\\ge", ">="),
        ("\\ll", "<<"),
        ("\\gg", ">>"),
        ("\\lt", "<"),
        ("\\gt", ">"),
        ("\\neq", "!="),
        ("\\ne", "!="),
        ("\\times", "*"),
        ("\\cdot", "*"),
        ("\\ast", "*"),
        ("\\div", "/"),
        ("\\pm", "+-"),
        ("\\mp", "-+"),
        ("\\equiv", "=="),
        ("\\approx", "~="),
        ("\\bmod", " mod "),
        ("\\pmod", " mod "),
        ("\\left", ""),
        ("\\right", ""),
        ("\\,", " "),
        ("\\;", " "),
        ("\\:", " "),
        ("\\!", ""),
        ("\\ ", " "),
        ("\\quad", "  "),
        ("\\qquad", "  "),
        ("\\%", "%"),
        ("\\&", "&"),
        ("\\#", "#"),
        ("\\_", "_"),
        ("\\{", "{"),
        ("\\}", "}"),
        ("\\lceil", "ceil("),
        ("\\rceil", ")"),
        ("\\lfloor", "floor("),
        ("\\rfloor", ")"),
        ("\\langle", "<"),
        ("\\rangle", ">"),
        ("\\lbrace", "{"),
        ("\\rbrace", "}"),
        ("\\lbrack", "["),
        ("\\rbrack", "]"),
        ("\\infty", "inf"),
        ("\\to", "->"),
        ("\\rightarrow", "->"),
        ("\\leftarrow", "<-"),
        ("\\in", " in "),
        ("\\notin", " notin "),
        ("\\subset", " subset "),
        ("\\subseteq", " subseteq "),
        ("\\cup", " cup "),
        ("\\cap", " cap "),
        ("\\forall", "forall "),
        ("\\exists", "exists "),
        ("\\neg", "!"),
        ("\\land", " and "),
        ("\\lor", " or "),
        ("\\oplus", "+"),
        ("\\otimes", "*"),
        ("\\alpha", "alpha"),
        ("\\beta", "beta"),
        ("\\gamma", "gamma"),
        ("\\delta", "delta"),
        ("\\epsilon", "eps"),
        ("\\varepsilon", "eps"),
        ("\\lambda", "lambda"),
        ("\\mu", "mu"),
        ("\\pi", "pi"),
        ("\\sigma", "sigma"),
        ("\\phi", "phi"),
        ("\\omega", "omega"),
        ("\\theta", "theta"),
        ("\\text", ""),
        ("\\mathrm", ""),
        ("\\mathbf", ""),
        ("\\mathit", ""),
        ("\\mathsf", ""),
        ("\\mathtt", ""),
        ("\\operatorname", ""),
        ("\\displaystyle", ""),
        ("\\limits", ""),
        ("\\nolimits", ""),
        ("~", " "),
    ];
    let mut out = String::with_capacity(text.len() + 16);
    let mut rest = text;
    while !rest.is_empty() {
        if rest.starts_with('\\') {
            let mut matched = false;
            for (cmd, rep) in CMDS {
                if rest.starts_with(cmd) {
                    out.push_str(rep);
                    rest = &rest[cmd.len()..];
                    matched = true;
                    break;
                }
            }
            if matched {
                continue;
            }
            if let Some(end) = rest[1..].find(|c: char| !c.is_ascii_alphabetic()) {
                let name = &rest[1..=end];
                out.push_str(name);
                rest = &rest[1 + end..];
                continue;
            }
            rest = &rest[1..];
            continue;
        }
        let ch = rest.chars().next().unwrap();
        let mapped = match ch {
            '≤' | '≦' | '﹤' => Some("<="),
            '≥' | '≧' | '﹥' => Some(">="),
            '≠' => Some("!="),
            '−' | '–' | '—' | '―' => Some("-"),
            '×' | '⋅' | '∙' => Some("*"),
            '…' | '⋯' => Some("..."),
            '∑' => Some("sum"),
            '∏' => Some("prod"),
            '∞' => Some("inf"),
            '　' | '$' | '&' | '\u{a0}' => Some(" "),
            _ => None,
        };
        if let Some(rep) = mapped {
            out.push_str(rep);
        } else {
            out.push(ch);
        }
        rest = &rest[ch.len_utf8()..];
    }
    let out = collapse_braces(&out);
    let joined = out.split_whitespace().collect::<Vec<_>>().join(" ");
    // English comparator phrases → symbolic operators.
    let phrase_re =
        Regex::new(r"\b(at most|no more than|at least|no less than|less than|greater than)\b")
            .unwrap();
    let mapped = phrase_re
        .replace_all(&joined, |c: &regex::Captures| match &c[1] {
            "at most" | "no more than" => "<=",
            "at least" | "no less than" => ">=",
            "less than" => "<",
            "greater than" => ">",
            _ => unreachable!(),
        })
        .to_string();
    // Spaced subscripts `X _ i` / `X _ {i,j}` → `X_i` / `X_i,j`.
    let sub_re =
        Regex::new(r"\b([A-Za-z][A-Za-z0-9]*)\s+_\s+([A-Za-z0-9]+(?:\s*,\s*[A-Za-z0-9]+)*)")
            .unwrap();
    let mut prev = mapped.clone();
    loop {
        let next = sub_re
            .replace_all(&prev, |c: &regex::Captures| {
                let idx: String = c[2].chars().filter(|ch| !ch.is_whitespace()).collect();
                format!("{}_{}", &c[1], idx)
            })
            .to_string();
        if next == prev {
            break;
        }
        prev = next;
    }
    // A trailing sentence period is punctuation, not content.
    prev.strip_suffix('.')
        .or_else(|| prev.strip_suffix('。'))
        .unwrap_or(&prev)
        .trim_end()
        .to_owned()
}

fn collapse_braces(s: &str) -> String {
    let mut cur = s.to_string();
    loop {
        let next = replace_once(&cur, "{", "}");
        if next == cur {
            break;
        }
        cur = next;
    }
    cur.replace("_ {", "_").replace("^ {", "^")
}

fn replace_once(s: &str, _open: &str, _close: &str) -> String {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if let Some(rel) = s[i + 1..].find('}') {
                let inner = &s[i + 1..i + 1 + rel];
                if !inner.contains(['{', '}']) && !inner.trim().is_empty() {
                    let prev = s[..i].chars().last();
                    // Whitespace inside index braces (`R_{N - 1}`,
                    // `A_{i, j}`) is insignificant — compact it away.
                    let compact: String = inner.chars().filter(|c| !c.is_whitespace()).collect();
                    // Collapse index/set braces only in subscript/superscript
                    // or non-identifier context — `frac{a}{b}` must keep
                    // its braces for the expression parser.
                    let prev_ok = prev.is_none_or(|c| !c.is_ascii_alphanumeric());
                    let looks_index = prev == Some('_')
                        || prev == Some('^')
                        || (prev_ok
                            && compact
                                .chars()
                                .all(|c| c.is_ascii_alphanumeric() || "_+-,.".contains(c))
                            && compact
                                .chars()
                                .any(|c| c.is_ascii_alphabetic() || c.is_ascii_digit()));
                    if looks_index {
                        let mut out = String::with_capacity(s.len());
                        out.push_str(&s[..i]);
                        out.push_str(&compact);
                        out.push_str(&s[i + 1 + rel + 1..]);
                        return out;
                    }
                }
                i += 1 + rel + 1;
                continue;
            }
        }
        i += 1;
    }
    s.to_string()
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn is_ident(s: &str) -> bool {
    let mut ch = s.chars();
    ch.next().is_some_and(|c| c.is_ascii_alphabetic())
        && ch.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `A_i` → (`A`, `i`); `A_{i,j}`/`A_i,j` → (`A`, `i,j`); `N` → (`N`, None).
fn base_name(indexed: &str) -> (String, Option<String>) {
    if let Some(idx) = indexed.find('_') {
        let name = &indexed[..idx];
        if !is_ident(name) {
            return (indexed.to_string(), None);
        }
        let rest = indexed[idx + 1..].trim().to_string();
        let rest = rest.trim_start_matches('{').trim_end_matches('}');
        if rest.is_empty() {
            return (indexed.to_string(), None);
        }
        (name.to_string(), Some(rest.to_string()))
    } else {
        (indexed.to_string(), None)
    }
}

/// Strip a trailing parenthesized index annotation like `(1 <= i <= N)`.
fn strip_paren_annotation(s: &str) -> (String, Option<String>) {
    let mut depth = 0i32;
    let mut last_open = None;
    for (i, c) in s.char_indices() {
        match c {
            '(' => {
                if depth == 0 {
                    last_open = Some(i);
                }
                depth += 1;
            }
            ')' => {
                depth -= 1;
                if depth == 0 {
                    if let Some(o) = last_open {
                        let inner = &s[o + 1..i];
                        // Only a real index-range annotation
                        // (`1 <= i <= N`) is stripped — `(i != j)` is a
                        // constraint condition, not an annotation.
                        if inner.contains(['<', '>', '='])
                            && parse_index_annotation(inner.trim()).is_some()
                        {
                            let before = s[..o].trim_end().to_string();
                            return (before, Some(inner.trim().to_string()));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    (s.trim().to_string(), None)
}

/// Split a comparison chain `a OP b OP c ...` into triples.
fn split_comparisons(text: &str) -> Option<Vec<(String, String, String)>> {
    let re = Regex::new(r"(<=|>=|==|!=|<|>)").unwrap();
    let mut parts: Vec<&str> = Vec::new();
    let mut ops: Vec<String> = Vec::new();
    let mut last = 0;
    for m in re.find_iter(text) {
        parts.push(&text[last..m.start()]);
        ops.push(m.as_str().to_string());
        last = m.end();
    }
    if ops.is_empty() {
        return None;
    }
    parts.push(&text[last..]);
    if parts.iter().any(|p| p.trim().is_empty()) {
        return None;
    }
    let mut out = Vec::new();
    for i in 0..ops.len() {
        out.push((
            parts[i].trim().to_string(),
            ops[i].clone(),
            parts[i + 1].trim().to_string(),
        ));
    }
    Some(out)
}

fn is_constraint_var(s: &str) -> bool {
    let (base, idx) = base_name(s);
    (is_ident(&base) && idx.is_some()) || is_ident(s)
}

fn rel_op(op: &str) -> Option<RelOp> {
    Some(match op {
        "<" => RelOp::Lt,
        "<=" => RelOp::Le,
        ">" => RelOp::Gt,
        ">=" => RelOp::Ge,
        "==" | "=" => RelOp::Eq,
        "!=" => RelOp::Ne,
        _ => return None,
    })
}

/// Parse an expression; `A_i,j` (collapsed `A_{i,j}`) is re-braced
/// first — but only outside parentheses, so `(X_i,Y_i)` tuples and
/// `len(S_i,uchar)` call args are not corrupted into `X_{i,Y_i}` /
/// `S_{i,uchar}`. On failure returns None — caller routes to `unparsed`.
fn parse_expr(text: &str) -> Option<Expr> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    let fixed = rebrace_multi_index(t);
    Expr::parse(&fixed).ok()
}

/// Rewrites `base_i,j` → `base_{i,j}` at bracket depth 0 only.
fn rebrace_multi_index(t: &str) -> String {
    let re = Regex::new(r"([A-Za-z][A-Za-z0-9]*)_([A-Za-z0-9]+(?:,[A-Za-z0-9]+)+)\b").unwrap();
    // Bracket depth at each byte offset.
    let bytes = t.as_bytes();
    let mut depth = vec![0i32; bytes.len() + 1];
    let mut d = 0i32;
    for (i, &b) in bytes.iter().enumerate() {
        depth[i] = d;
        match b {
            b'(' | b'[' | b'{' => d += 1,
            b')' | b']' | b'}' => d -= 1,
            _ => {}
        }
    }
    depth[bytes.len()] = d;
    let mut out = String::with_capacity(t.len());
    let mut last = 0;
    for c in re.captures_iter(t) {
        let m = c.get(0).unwrap();
        if depth[m.start()] != 0 {
            continue;
        }
        out.push_str(&t[last..m.start()]);
        out.push_str(c.get(1).unwrap().as_str());
        out.push_str("_{");
        out.push_str(c.get(2).unwrap().as_str());
        out.push('}');
        last = m.end();
    }
    out.push_str(&t[last..]);
    out
}

fn int_expr(n: i128) -> Expr {
    Expr::Int(IntegerText::from_i128(n))
}

// ---------------------------------------------------------------------------
// Section classification (ja + en)
// ---------------------------------------------------------------------------

fn is_format_section(title: &str) -> bool {
    (title.contains("入力") || title.to_lowercase().starts_with("input"))
        && !(title.contains("例") || title.to_lowercase().contains("sample"))
}

fn is_constraint_section(title: &str) -> bool {
    (title.contains("制約") || title.to_lowercase().contains("constraint"))
        && !(title.contains("例") || title.to_lowercase().contains("sample"))
}

fn is_output_section(title: &str) -> bool {
    (title.contains("出力") || title.to_lowercase().starts_with("output"))
        && !(title.contains("例") || title.to_lowercase().contains("sample"))
}

/// Sample I/O sections carry worked examples and editorial remarks, not
/// spec facts; the prose scan must not read them.
fn is_sample_section(title: &str) -> bool {
    let t = title.to_lowercase();
    title.contains("例")
        || t.contains("sample")
        || t.contains("example")
        || title.contains("入出力")
}

fn is_formatish(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    let tokens: Vec<&str> = t.split_whitespace().collect();
    tokens.iter().all(|tok| {
        is_ident(tok)
            || tok.chars().all(|c| c.is_ascii_digit() || ",.".contains(c))
            || *tok == "..."
            || tok.contains('_')
    }) && tokens
        .iter()
        .any(|t| t.chars().next().is_some_and(|c| c.is_ascii_uppercase()))
}

/// Detect `T 個のテストケース` / `T test cases` → repeat variable name.
fn detect_repeat_var(all_text: &str) -> Option<String> {
    let norm = norm_tex(all_text);
    for re in [
        Regex::new(r"\b([A-Za-z][A-Za-z0-9]*)\s*個のテストケース").unwrap(),
        Regex::new(r"\b([A-Za-z][A-Za-z0-9]*)\s+test cases?\b").unwrap(),
    ] {
        if let Some(c) = re.captures(&norm) {
            return Some(c.get(1).unwrap().as_str().to_owned());
        }
    }
    None
}

/// Collects `base → index-name` hints from `X_i`-style occurrences in all
/// statement text. Used to name `Repeat.index` consistently with the
/// constraint scopes (`query_q`, `A_i`, …).
fn collect_index_hints(block: &crate::document::LanguageBlock) -> BTreeMap<String, String> {
    let mut hints: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let re =
        Regex::new(r"\b([A-Za-z][A-Za-z0-9]*)_([A-Za-z][A-Za-z0-9]*(?:,[A-Za-z][A-Za-z0-9]*)*)\b")
            .unwrap();
    for sec in &block.sections {
        for line in &sec.lines {
            let norm = norm_tex(line.text());
            for c in re.captures_iter(&norm) {
                let base = c.get(1).unwrap().as_str().to_owned();
                let idx = c.get(2).unwrap().as_str();
                for part in idx.split(',') {
                    let p = part.trim();
                    if is_ident(p) {
                        *hints
                            .entry(base.clone())
                            .or_default()
                            .entry(p.to_owned())
                            .or_default() += 1;
                    }
                }
            }
        }
    }
    hints
        .into_iter()
        .filter_map(|(b, counts)| {
            counts
                .into_iter()
                .max_by_key(|(_, n)| *n)
                .map(|(name, _)| (b, name))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Input format → Schema
// ---------------------------------------------------------------------------

/// One flattened format row from `<pre>` blocks.
struct FormatRow {
    /// Token texts (empty for ellipsis rows).
    tokens: Vec<String>,
    /// True for `\vdots`/`...` rows.
    ellipsis: bool,
    span: SourceSpan,
}

/// A `(base, index_expr_texts)` token like `X_1`, `A_{i,j}`, `query_q`.
#[derive(Debug, Clone)]
struct IndexedTok {
    base: String,
    /// Index expression texts per dimension.
    indices: Vec<String>,
}

fn parse_indexed_tok(tok: &str) -> Option<IndexedTok> {
    let (base, idx) = base_name(tok);
    let idx = idx?;
    let indices: Vec<String> = idx
        .split(',')
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
        .collect();
    if indices.is_empty() || !is_ident(&base) {
        return None;
    }
    Some(IndexedTok { base, indices })
}

fn is_placeholder_base(base: &str) -> bool {
    PLACEHOLDER_BASES.contains(&base)
}

/// Parsed index annotation `(1 <= i <= N)` → [`IndexRange`].
fn parse_index_annotation(inner: &str) -> Option<IndexRange> {
    let cmps = split_comparisons(&norm_tex(inner))?;
    if cmps.len() != 2 {
        return None;
    }
    let (a, op0, m) = &cmps[0];
    let (m2, op1, b) = &cmps[1];
    if m != m2 {
        return None;
    }
    let var = m.trim().to_owned();
    if !is_ident(&var) {
        return None;
    }
    Some(IndexRange {
        var,
        lo: parse_expr(a)?,
        lo_exclusive: *op0 == "<",
        hi: parse_expr(b)?,
        hi_exclusive: *op1 == "<",
    })
}

/// Row classification during format interpretation.
#[derive(Clone)]
#[allow(clippy::large_enum_variant)]
enum RowItem {
    /// A fully interpreted schema node.
    Node(Schema),
    /// A placeholder repeat (`case_i …`, `query_q …`) awaiting its
    /// detail body. `prefix` holds sibling items on the same input line
    /// before the repeat (e.g. the `T` in `T case_1 … case_T`).
    Pending {
        prefix: Vec<Schema>,
        base: String,
        count: Expr,
        index: String,
        span: SourceSpan,
    },
}

/// Parses the input-format section into a [`Schema`] plus declared
/// symbols and `unparsed` entries.
#[allow(clippy::too_many_lines)]
fn parse_input_schema(
    sec: &SectionBlock,
    cx: &mut ExtractCtx,
    _repeat_var: Option<&str>,
    index_hints: &BTreeMap<String, String>,
) -> (Schema, Vec<Symbol>, Vec<UnparsedItem>) {
    let mut symbols = Vec::new();
    let mut unparsed = Vec::new();

    // Flatten <pre> lines into rows, preserving block identity.
    let mut rows: Vec<FormatRow> = Vec::new();
    for line in &sec.lines {
        if let ContentLine::Pre { text, span } = line {
            for tl in text.lines() {
                let tl = tl.trim();
                if tl.is_empty() {
                    continue;
                }
                let n = norm_tex(tl);
                let ellipsis = n == "..." || n.chars().all(|c| c == '.' || c == ' ');
                let tokens: Vec<String> = if ellipsis {
                    Vec::new()
                } else {
                    n.split_whitespace().map(str::to_owned).collect()
                };
                rows.push(FormatRow {
                    tokens,
                    ellipsis,
                    span: span.clone(),
                });
            }
        }
    }

    // Fallback: prose lines that look like format.
    if rows.is_empty() {
        for line in &sec.lines {
            if let ContentLine::Prose { .. } = line {
                let n = norm_tex(line.text());
                if is_formatish(&n) {
                    rows.push(FormatRow {
                        tokens: n.split_whitespace().map(str::to_owned).collect(),
                        ellipsis: false,
                        span: line.span().clone(),
                    });
                }
            }
        }
    }

    // Interpret rows into items; placeholder refs queue for binding.
    let mut items: Vec<RowItem> = Vec::new();
    let mut pending: VecDeque<(String, usize)> = VecDeque::new(); // base → item idx
    let mut i = 0;
    while i < rows.len() {
        let row = &rows[i];
        if row.ellipsis {
            unparsed.push(UnparsedItem {
                section: sec.title.clone(),
                text: "...".to_owned(),
                span: Some(row.span.clone()),
                stage: UnparsedStage::Format,
                reason: Some("stray ellipsis".to_owned()),
            });
            i += 1;
            continue;
        }

        // Inline ellipsis inside one row's tokens.
        if row.tokens.iter().any(|t| t == "...") {
            match interpret_inline_ellipsis(&rows[i], cx, &mut symbols, index_hints) {
                Ok(item) => {
                    push_item(&mut items, &mut pending, item);
                    i += 1;
                    continue;
                }
                Err(reason) => {
                    unparsed.push(UnparsedItem {
                        section: sec.title.clone(),
                        text: row.tokens.join(" "),
                        span: Some(row.span.clone()),
                        stage: UnparsedStage::Format,
                        reason: Some(reason),
                    });
                    i += 1;
                    continue;
                }
            }
        }

        // Multi-row ellipsis group: instance rows … ELLIPSIS … last rows.
        if looks_like_instance_row(row) {
            // Field bases of the first instance row bound the group —
            // a following row of a different family (e.g. `query_i`
            // after `R_i C_i`) starts a new group.
            let first_bases = row_field_bases(row);
            let mut j = i;
            let mut group: Vec<&FormatRow> = Vec::new();
            let mut saw_ellipsis = false;
            while j < rows.len() {
                if rows[j].ellipsis {
                    saw_ellipsis = true;
                    group.push(&rows[j]);
                    j += 1;
                    while j < rows.len()
                        && !rows[j].ellipsis
                        && looks_like_instance_row(&rows[j])
                        && row_field_bases(&rows[j]) == first_bases
                    {
                        group.push(&rows[j]);
                        j += 1;
                    }
                    break;
                }
                if !looks_like_instance_row(&rows[j]) || row_field_bases(&rows[j]) != first_bases {
                    break;
                }
                group.push(&rows[j]);
                j += 1;
            }
            if saw_ellipsis && group.len() >= 3 {
                match interpret_repeat_group(&group, cx, &mut symbols, index_hints) {
                    Ok(item) => {
                        push_item(&mut items, &mut pending, item);
                        i = j;
                        continue;
                    }
                    Err(reason) => {
                        unparsed.push(UnparsedItem {
                            section: sec.title.clone(),
                            text: group
                                .iter()
                                .map(|r| r.tokens.join(" "))
                                .collect::<Vec<_>>()
                                .join(" | "),
                            span: group.first().map(|r| r.span.clone()),
                            stage: UnparsedStage::Format,
                            reason: Some(reason),
                        });
                        i = j;
                        continue;
                    }
                }
            }
            // Instance rows without ellipsis fall through to simple row.
        }

        // Choice rows: consecutive rows starting with an integer literal.
        if let Some((schema, consumed)) = try_choice(&rows[i..], cx, &mut symbols) {
            // A choice immediately following a pending placeholder is its
            // body (query detail formats).
            if let Some(&(_, idx)) = pending.back() {
                if matches!(items[idx], RowItem::Pending { .. }) {
                    attach_choice_body(&mut items, idx, schema, cx);
                    pending.retain(|&(_, i)| i != idx);
                    i += consumed;
                    continue;
                }
            }
            items.push(RowItem::Node(schema));
            i += consumed;
            continue;
        }

        // Simple / placeholder rows.
        match interpret_simple_row(&rows[i], cx, &mut symbols, index_hints) {
            Ok(item) => {
                push_item(&mut items, &mut pending, item);
            }
            Err(reason) => {
                unparsed.push(UnparsedItem {
                    section: sec.title.clone(),
                    text: rows[i].tokens.join(" "),
                    span: Some(rows[i].span.clone()),
                    stage: UnparsedStage::Format,
                    reason: Some(reason),
                });
            }
        }
        i += 1;
    }

    // Assemble: Pending items collect the Node items that follow them
    // (until the next Pending) as their detail body. Node items between
    // two Pendings therefore belong to the earlier one's body — this
    // matches the corpus convention where a `case_i`/`query_i` reference
    // is always followed by its detail format.
    let mut schemas: Vec<Schema> = Vec::new();
    let mut k = 0;
    while k < items.len() {
        match &items[k] {
            RowItem::Node(s) => {
                schemas.push(s.clone());
                k += 1;
            }
            RowItem::Pending {
                prefix,
                base,
                count,
                index,
                span,
            } => {
                let mut body_items = Vec::new();
                let mut m = k + 1;
                while m < items.len() {
                    if let RowItem::Node(s) = &items[m] {
                        body_items.push(s.clone());
                        m += 1;
                    } else {
                        break;
                    }
                }
                let body = if body_items.is_empty() {
                    Schema::Unknown {
                        note: format!("placeholder {base}_* body not found in input section"),
                        evidence: vec![span.clone()],
                        provenance: None,
                    }
                } else if body_items.len() == 1 {
                    wrap_body(body_items.pop().unwrap())
                } else {
                    Schema::Sequence {
                        items: body_items.into_iter().map(wrap_body).collect(),
                        provenance: None,
                    }
                };
                let repeat = Schema::Repeat {
                    count: count.clone(),
                    index: Some(index.clone()),
                    body: Box::new(body),
                    provenance: Some(cx.verified("format.placeholder", Some(span))),
                };
                schemas.push(if prefix.is_empty() {
                    repeat
                } else {
                    let mut line_items = prefix.clone();
                    line_items.push(repeat);
                    Schema::Line {
                        body: Box::new(Schema::Sequence {
                            items: line_items,
                            provenance: None,
                        }),
                        provenance: None,
                    }
                });
                k = m;
            }
        }
    }

    let schema = if schemas.len() == 1 {
        schemas.pop().unwrap()
    } else {
        Schema::Sequence {
            items: schemas,
            provenance: Some(cx.verified("format.sequence", None)),
        }
    };
    (schema, symbols, unparsed)
}

fn push_item(items: &mut Vec<RowItem>, pending: &mut VecDeque<(String, usize)>, item: RowItem) {
    if let RowItem::Pending { base, .. } = &item {
        pending.push_back((base.clone(), items.len()));
    }
    items.push(item);
}

/// Attaches a Choice schema as the body of a Pending item, preserving
/// any prefix siblings.
fn attach_choice_body(items: &mut [RowItem], idx: usize, choice: Schema, cx: &mut ExtractCtx) {
    let RowItem::Pending {
        prefix,
        count,
        index,
        span,
        ..
    } = items[idx].clone()
    else {
        return;
    };
    let repeat = Schema::Repeat {
        count,
        index: Some(index),
        body: Box::new(wrap_body(choice)),
        provenance: Some(cx.verified("format.choice_body", Some(&span))),
    };
    items[idx] = RowItem::Node(if prefix.is_empty() {
        repeat
    } else {
        let mut line_items = prefix;
        line_items.push(repeat);
        Schema::Line {
            body: Box::new(Schema::Sequence {
                items: line_items,
                provenance: None,
            }),
            provenance: None,
        }
    });
}

/// Wraps a repeat body in `Line` unless it already denotes a line
/// boundary or a multi-line structure.
fn wrap_body(body: Schema) -> Schema {
    match body {
        Schema::Line { .. }
        | Schema::Repeat { .. }
        | Schema::Sequence { .. }
        | Schema::UntilEof { .. }
        | Schema::RepeatUntil { .. }
        | Schema::Unknown { .. } => body,
        _ => Schema::Line {
            body: Box::new(body),
            provenance: None,
        },
    }
}

/// Interprets `A_1 A_2 ... A_N` / `T case_1 ... case_T` inline.
#[allow(clippy::too_many_lines)]
fn interpret_inline_ellipsis(
    row: &FormatRow,
    cx: &mut ExtractCtx,
    symbols: &mut Vec<Symbol>,
    index_hints: &BTreeMap<String, String>,
) -> Result<RowItem, String> {
    let pos = row
        .tokens
        .iter()
        .position(|t| t == "...")
        .ok_or("no ellipsis")?;
    if pos == 0 || pos + 1 >= row.tokens.len() {
        return Err("ellipsis at edge".to_owned());
    }
    let pre = &row.tokens[..pos];
    let post = &row.tokens[pos + 1..];

    // Leading plain identifiers are scalars; the rest are instance tokens.
    let mut scalar_end = 0;
    for t in pre {
        if parse_indexed_tok(t).is_some() {
            break;
        }
        if !is_ident(t) {
            return Err(format!("bad token before ellipsis: {t}"));
        }
        scalar_end += 1;
    }
    let scalar_toks = &pre[..scalar_end];
    let inst_pre = &pre[scalar_end..];
    let inst_post = post;

    let mut all: Vec<IndexedTok> = Vec::new();
    for t in inst_pre.iter().chain(inst_post.iter()) {
        all.push(parse_indexed_tok(t).ok_or_else(|| format!("bad instance token: {t}"))?);
    }
    let dims = all.first().map_or(0, |t| t.indices.len());
    if dims == 0 || dims > 2 || all.iter().any(|t| t.indices.len() != dims) {
        return Err("unsupported index dims".to_owned());
    }

    // Group tokens by first index value → per-iteration field bases.
    let mut by_index: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for t in &all {
        by_index
            .entry(t.indices[0].clone())
            .or_default()
            .push(t.base.clone());
    }
    let fields = by_index
        .values()
        .next()
        .cloned()
        .ok_or("empty instance set")?;
    if by_index.values().any(|v| *v != fields) {
        return Err("inconsistent fields across iterations".to_owned());
    }

    // Placeholder families (case_i, query_q) → Pending repeat, body bound
    // later from detail rows. `prefix` = leading scalars on the same line.
    if fields.iter().all(|b| is_placeholder_base(b)) {
        let base = fields[0].clone();
        let lo = parse_expr(&all.first().unwrap().indices[0]).ok_or("bad lo index")?;
        let hi = parse_expr(&all.last().unwrap().indices[0]).ok_or("bad hi index")?;
        if base == "query" {
            if let Expr::Var(v) = &hi {
                cx.query_var = Some(v.base.clone());
            }
        }
        let count = expr::mk_add(vec![expr::mk_sub(hi, lo), int_expr(1)]);
        let index = index_hints
            .get(&base)
            .cloned()
            .unwrap_or_else(|| "i".to_owned());
        let mut prefix = Vec::new();
        for t in scalar_toks {
            let id = ensure_symbol(symbols, t, cx);
            prefix.push(Schema::Scalar {
                symbol: id,
                encoding: Encoding::Integer,
                provenance: None,
            });
        }
        return Ok(RowItem::Pending {
            prefix,
            base,
            count,
            index,
            span: row.span.clone(),
        });
    }

    // Ordinary array repeat.
    let lo = parse_expr(&all.first().unwrap().indices[0]).ok_or("bad lo index")?;
    let hi = parse_expr(&all.last().unwrap().indices[0]).ok_or("bad hi index")?;
    let count = expr::mk_add(vec![expr::mk_sub(hi, lo), int_expr(1)]);
    let index_names = resolve_index_names(&fields, dims, index_hints, cx);
    let body = build_indexed_body(&fields, dims, &index_names, symbols, cx);

    let mut seq_items: Vec<Schema> = Vec::new();
    for t in scalar_toks {
        let id = ensure_symbol(symbols, t, cx);
        seq_items.push(Schema::Scalar {
            symbol: id,
            encoding: Encoding::Integer,
            provenance: None,
        });
    }
    seq_items.push(Schema::Repeat {
        count,
        index: index_names.first().cloned(),
        body: Box::new(Schema::Line {
            body: Box::new(body),
            provenance: None,
        }),
        provenance: Some(cx.verified("format.repeat_inline", Some(&row.span))),
    });

    Ok(RowItem::Node(if seq_items.len() == 1 {
        seq_items.pop().unwrap()
    } else {
        Schema::Sequence {
            items: seq_items,
            provenance: None,
        }
    }))
}

/// Interprets a multi-row ellipsis group (instance rows around `\vdots`).
fn interpret_repeat_group(
    group: &[&FormatRow],
    cx: &mut ExtractCtx,
    symbols: &mut Vec<Symbol>,
    index_hints: &BTreeMap<String, String>,
) -> Result<RowItem, String> {
    let mut iters: Vec<(Vec<Expr>, Vec<String>)> = Vec::new();
    let mut lo_idx: Option<Expr> = None;
    let mut hi_idx: Option<Expr> = None;

    for row in group {
        if row.ellipsis {
            continue;
        }
        let mut idx_vals: Option<Vec<Expr>> = None;
        let mut bases = Vec::new();
        for tok in &row.tokens {
            let Some(it) = parse_indexed_tok(tok) else {
                return Err(format!("bad instance token: {tok}"));
            };
            let mut vals = Vec::new();
            for ix in &it.indices {
                match parse_expr(ix) {
                    Some(e) => vals.push(e),
                    None => return Err(format!("bad index expr: {ix}")),
                }
            }
            match &idx_vals {
                None => idx_vals = Some(vals),
                Some(prev) if *prev == vals => {}
                Some(_) => return Err("mixed indices within row".to_owned()),
            }
            bases.push(it.base);
        }
        let Some(vals) = idx_vals else {
            return Err("empty row in group".to_owned());
        };
        if lo_idx.is_none() {
            lo_idx = vals.first().cloned();
        }
        hi_idx = vals.last().cloned();
        iters.push((vals, bases));
    }

    if iters.len() < 2 {
        return Err("too few iterations".to_owned());
    }
    let fields = iters[0].1.clone();
    if iters.iter().any(|(_, b)| *b != fields) {
        return Err("inconsistent fields across iterations".to_owned());
    }
    let dims = iters[0].0.len();
    if dims == 0 || dims > 2 {
        return Err("unsupported index dims".to_owned());
    }

    // Placeholder families → Pending.
    if fields.iter().all(|b| is_placeholder_base(b)) {
        let base = fields[0].clone();
        let (Some(lo), Some(hi)) = (lo_idx, hi_idx) else {
            return Err("missing index bounds".to_owned());
        };
        if base == "query" {
            if let Expr::Var(v) = &hi {
                cx.query_var = Some(v.base.clone());
            }
        }
        let count = expr::mk_add(vec![expr::mk_sub(hi, lo), int_expr(1)]);
        let index = index_hints
            .get(&base)
            .cloned()
            .unwrap_or_else(|| "i".to_owned());
        let span = group[0].span.clone();
        return Ok(RowItem::Pending {
            prefix: Vec::new(),
            base,
            count,
            index,
            span,
        });
    }

    let (Some(lo), Some(hi)) = (lo_idx, hi_idx) else {
        return Err("missing index bounds".to_owned());
    };
    let count = expr::mk_add(vec![expr::mk_sub(hi, lo), int_expr(1)]);
    let index_names = resolve_index_names(&fields, dims, index_hints, cx);
    let body = build_indexed_body(&fields, dims, &index_names, symbols, cx);
    Ok(RowItem::Node(Schema::Repeat {
        count,
        index: index_names.first().cloned(),
        body: Box::new(Schema::Line {
            body: Box::new(body),
            provenance: None,
        }),
        provenance: Some(cx.verified("format.repeat_group", group.first().map(|r| &r.span))),
    }))
}

/// `1 u d` / `2 l r` consecutive rows → Choice.
fn try_choice(
    rows: &[FormatRow],
    cx: &mut ExtractCtx,
    symbols: &mut Vec<Symbol>,
) -> Option<(Schema, usize)> {
    let mut arms = Vec::new();
    let mut consumed = 0;
    for row in rows {
        if row.ellipsis || row.tokens.len() < 2 {
            break;
        }
        let Ok(v) = row.tokens[0].parse::<i128>() else {
            break;
        };
        if !row.tokens[1..].iter().all(|t| is_ident(t)) {
            break;
        }
        let fields: Vec<Schema> = row.tokens[1..]
            .iter()
            .map(|t| {
                let id = ensure_symbol(symbols, t, cx);
                Schema::Scalar {
                    symbol: id,
                    encoding: Encoding::Integer,
                    provenance: None,
                }
            })
            .collect();
        let body = if fields.len() == 1 {
            fields.into_iter().next().unwrap()
        } else {
            Schema::Record {
                fields,
                provenance: None,
            }
        };
        arms.push(ChoiceArm {
            value: int_expr(v),
            body,
        });
        consumed += 1;
        if consumed >= 8 {
            break;
        }
    }
    if arms.len() < 2 {
        return None;
    }
    Some((
        Schema::Choice {
            arms,
            provenance: Some(cx.verified("format.choice", rows.first().map(|r| &r.span))),
        },
        consumed,
    ))
}

/// Interprets a simple (non-ellipsis, non-choice) row.
fn interpret_simple_row(
    row: &FormatRow,
    cx: &mut ExtractCtx,
    symbols: &mut Vec<Symbol>,
    index_hints: &BTreeMap<String, String>,
) -> Result<RowItem, String> {
    if row.tokens.is_empty() {
        return Err("empty row".to_owned());
    }

    // Placeholder reference row: all tokens share one placeholder family
    // with identifier indices (`query_1 query_2 ... query_Q` style with
    // ident indices like `query_q`, or numeric handled elsewhere).
    let indexed: Option<Vec<IndexedTok>> =
        row.tokens.iter().map(|t| parse_indexed_tok(t)).collect();
    if let Some(toks) = indexed {
        if !toks.is_empty()
            && toks.iter().all(|t| is_placeholder_base(&t.base))
            && toks.iter().all(|t| {
                t.indices
                    .iter()
                    .all(|ix| is_ident(ix) || ix.chars().next().is_some_and(|c| c.is_ascii_digit()))
            })
        {
            let base = toks[0].base.clone();
            let first_idx = parse_expr(&toks[0].indices[0]).ok_or("bad index")?;
            let last_idx = parse_expr(&toks.last().unwrap().indices[0]).ok_or("bad index")?;
            if base == "query" {
                if let Expr::Var(v) = &last_idx {
                    cx.query_var = Some(v.base.clone());
                }
            }
            let count = expr::mk_add(vec![expr::mk_sub(last_idx, first_idx), int_expr(1)]);
            let index = index_hints
                .get(&base)
                .cloned()
                .unwrap_or_else(|| "i".to_owned());
            return Ok(RowItem::Pending {
                prefix: Vec::new(),
                base,
                count,
                index,
                span: row.span.clone(),
            });
        }
    }

    // All plain identifiers → scalars / record.
    if row.tokens.iter().all(|t| is_ident(t)) {
        let fields: Vec<Schema> = row
            .tokens
            .iter()
            .map(|t| {
                let id = ensure_symbol(symbols, t, cx);
                Schema::Scalar {
                    symbol: id,
                    encoding: Encoding::Integer,
                    provenance: None,
                }
            })
            .collect();
        return Ok(RowItem::Node(if fields.len() == 1 {
            fields.into_iter().next().unwrap()
        } else {
            Schema::Record {
                fields,
                provenance: None,
            }
        }));
    }

    // Indexed tokens without ellipsis (`X_i Y_i` fixed index).
    let indexed2: Option<Vec<IndexedTok>> =
        row.tokens.iter().map(|t| parse_indexed_tok(t)).collect();
    if let Some(toks) = indexed2 {
        if toks.iter().all(|t| !t.indices.is_empty()) {
            let dims = toks[0].indices.len();
            let index_names = resolve_index_names(
                &toks.iter().map(|t| t.base.clone()).collect::<Vec<_>>(),
                dims,
                index_hints,
                cx,
            );
            let fields: Vec<Schema> = toks
                .iter()
                .map(|t| {
                    let display = indexed_display(&t.base, &index_names, t.indices.len());
                    let id = ensure_symbol(symbols, &display, cx);
                    Schema::Scalar {
                        symbol: id,
                        encoding: Encoding::Integer,
                        provenance: None,
                    }
                })
                .collect();
            return Ok(RowItem::Node(if fields.len() == 1 {
                fields.into_iter().next().unwrap()
            } else {
                Schema::Record {
                    fields,
                    provenance: None,
                }
            }));
        }
    }

    Err(format!("unrecognized format row: {}", row.tokens.join(" ")))
}

fn looks_like_instance_row(row: &FormatRow) -> bool {
    if row.ellipsis || row.tokens.is_empty() {
        return false;
    }
    row.tokens.iter().all(|t| {
        parse_indexed_tok(t).is_some() || t.chars().next().is_some_and(|c| c.is_ascii_digit())
    })
}

/// Ordered field bases of an instance row (`R_1 C_1` → `[R, C]`).
fn row_field_bases(row: &FormatRow) -> Vec<String> {
    row.tokens
        .iter()
        .filter_map(|t| parse_indexed_tok(t).map(|it| it.base))
        .collect()
}

/// Resolves index variable names for `dims` dimensions, preferring
/// constraint-observed names (`X_i` → `i`) over i/j/k defaults.
fn resolve_index_names(
    fields: &[String],
    dims: usize,
    index_hints: &BTreeMap<String, String>,
    _cx: &mut ExtractCtx,
) -> Vec<String> {
    // Gather candidate names across field bases; majority wins per dim.
    let mut out = Vec::new();
    for d in 0..dims.min(3) {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for base in fields {
            // For multi-dim we only have one hint per base; use it for
            // dim 0 and default deeper dims.
            if d == 0 {
                if let Some(name) = index_hints.get(base) {
                    *counts.entry(name.clone()).or_default() += 1;
                }
            }
        }
        let name = counts
            .into_iter()
            .max_by_key(|(_, n)| *n)
            .map_or_else(|| ["i", "j", "k"][d.min(2)].to_owned(), |(n, _)| n);
        out.push(name);
    }
    while out.len() < dims {
        out.push(["i", "j", "k"][out.len().min(2)].to_owned());
    }
    out.truncate(dims.max(1));
    out
}

fn indexed_display(base: &str, index_names: &[String], dims: usize) -> String {
    if dims == 0 {
        return base.to_owned();
    }
    let idx = &index_names[..dims.min(index_names.len())];
    if idx.len() == 1 {
        format!("{base}_{}", idx[0])
    } else {
        format!("{base}_{{{}}}", idx.join(","))
    }
}

fn build_indexed_body(
    fields: &[String],
    dims: usize,
    index_names: &[String],
    symbols: &mut Vec<Symbol>,
    cx: &mut ExtractCtx,
) -> Schema {
    let mut field_schemas = Vec::new();
    for base in fields {
        let display = indexed_display(base, index_names, dims);
        let sym = ensure_symbol(symbols, &display, cx);
        field_schemas.push(Schema::Scalar {
            symbol: sym,
            encoding: Encoding::Integer,
            provenance: None,
        });
    }
    if field_schemas.len() == 1 {
        field_schemas.pop().unwrap()
    } else {
        Schema::Record {
            fields: field_schemas,
            provenance: None,
        }
    }
}

fn ensure_symbol(symbols: &mut Vec<Symbol>, display: &str, cx: &mut ExtractCtx) -> SymbolId {
    if let Some(s) = symbols.iter().find(|s| s.display == display) {
        return s.id.clone();
    }
    let id = format!("sym{}", symbols.len() + 1);
    symbols.push(Symbol {
        id: id.clone(),
        display: display.to_owned(),
        ty: SymbolType::Int,
        provenance: Some(cx.verified("format.symbol", None)),
    });
    id
}

// ---------------------------------------------------------------------------
// Constraints
// ---------------------------------------------------------------------------

/// Parses one content line from a constraint section.
fn parse_constraint_content(
    line: &ContentLine,
    section: &str,
    repeat_var: Option<&str>,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
    string_vars: &mut BTreeSet<String>,
) {
    // A PRE block inside constraints is itself a list of constraint
    // lines.
    for sub in line.text().lines() {
        parse_constraint_line(
            sub,
            line.span(),
            section,
            repeat_var,
            cx,
            constraints,
            string_vars,
        );
    }
}

fn parse_constraint_line(
    raw: &str,
    span: &SourceSpan,
    section: &str,
    repeat_var: Option<&str>,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
    string_vars: &mut BTreeSet<String>,
) {
    let mut line = raw.trim().to_string();
    for p in ["- ", "・ ", "• ", "* "] {
        if let Some(r) = line.strip_prefix(p) {
            line = r.trim_start().to_string();
            break;
        }
    }
    let numbered = Regex::new(r"^\d+[.)]\s+").unwrap();
    line = numbered.replace(&line, "").to_string();
    if line.is_empty() {
        return;
    }
    let norm = norm_tex(&line);
    if norm.is_empty() {
        return;
    }

    // Compound lines: `X は <range> を満たす奇数` /
    // `N is an odd number satisfying <range>` — split at the boundary
    // marker and process each side independently.
    for marker in ["を満たす", "satisfying ", "such that "] {
        if let Some(pos) = norm.find(marker) {
            let (head, tail) = norm.split_at(pos);
            let tail = tail[marker.len()..].trim();
            let head = head.trim();
            if !head.is_empty() {
                parse_constraint_fragment(
                    head,
                    span,
                    section,
                    repeat_var,
                    cx,
                    constraints,
                    string_vars,
                );
            }
            if !tail.is_empty() {
                if emit_type_qualifier(tail, head, span, section, cx, constraints) {
                    // `… を満たす整数` / `… satisfying`-less qualifier:
                    // the type fact is attached to the head subject.
                } else {
                    parse_constraint_fragment(
                        tail,
                        span,
                        section,
                        repeat_var,
                        cx,
                        constraints,
                        string_vars,
                    );
                }
            }
            return;
        }
    }

    parse_constraint_fragment(
        &norm,
        span,
        section,
        repeat_var,
        cx,
        constraints,
        string_vars,
    );
}

/// Handles bare type-qualifier compound tails (`… を満たす整数`,
/// `… satisfying`-style `odd`/`even`/`integer`): attaches the type fact
/// to the subject of the head fragment. Returns true when the tail was
/// a recognized qualifier (head subject permitting).
fn emit_type_qualifier(
    tail: &str,
    head: &str,
    span: &SourceSpan,
    section: &str,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) -> bool {
    enum Qual {
        Integer,
        Odd,
        Even,
    }
    let t = tail.trim().trim_end_matches(['。', '.']).trim();
    let qual = match t {
        "整数" | "整数である" | "整数です" | "integer" | "integers" | "an integer" => {
            Qual::Integer
        }
        "奇数" | "奇数である" | "odd" | "an odd number" | "odd number" => Qual::Odd,
        "偶数" | "偶数である" | "even" | "an even number" | "even number" => Qual::Even,
        _ => return false,
    };
    // Subject of the head: `N は …` / `N is an integer` /
    // `X_i, Y_i は …`. The head may carry a leading scope prefix
    // (`タイプ 1 のクエリにおいて、 X は …`), so take the LAST
    // subject-marker match.
    let re = Regex::new(
        r"([A-Za-z][A-Za-z0-9_]*(?:_\{?[A-Za-z0-9,]+\}?)?(?:\s*[,、と]\s*[A-Za-z][A-Za-z0-9_]*(?:_\{?[A-Za-z0-9,]+\}?)?)*)\s*(?:は|が|is|are)\b",
    )
    .unwrap();
    let Some(c) = re.captures_iter(head.trim()).last() else {
        return false;
    };
    let subjects = c.get(1).unwrap().as_str();
    let mut emitted = false;
    for part in split_top_commas(subjects) {
        for tok in part.split(|ch: char| ch == '、' || ch == 'と' || ch.is_whitespace()) {
            let tok = tok.trim();
            if !is_constraint_var(tok) {
                continue;
            }
            match qual {
                Qual::Integer => {
                    let Some(e) = parse_expr(tok) else { continue };
                    constraints.push(Constraint::GlobalPredicate {
                        predicate: PredicateKind::Custom {
                            name: "integer_type".to_owned(),
                        },
                        target: None,
                        args: vec![e],
                        provenance: Some(cx.verified("type.qualifier", Some(span))),
                    });
                }
                Qual::Odd | Qual::Even => {
                    constraints.push(Constraint::GlobalPredicate {
                        predicate: if matches!(qual, Qual::Odd) {
                            PredicateKind::Odd
                        } else {
                            PredicateKind::Even
                        },
                        target: Some(tok.to_owned()),
                        args: Vec::new(),
                        provenance: Some(cx.verified("parity.qualifier", Some(span))),
                    });
                }
            }
            emitted = true;
        }
    }
    if !emitted {
        cx.record_unparsed(
            section,
            &format!("{head} {tail}"),
            span,
            UnparsedStage::Constraint,
            Some("type qualifier without identifiable subject".to_owned()),
        );
        return true;
    }
    true
}

/// Parses a constraint fragment (already normalized).
#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_lines)]
fn parse_constraint_fragment(
    norm: &str,
    span: &SourceSpan,
    section: &str,
    repeat_var: Option<&str>,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
    string_vars: &mut BTreeSet<String>,
) {
    // Strip a trailing `(1 <= i <= N)` index annotation before any
    // comparison splitting — its `<=` tokens would otherwise corrupt
    // the chain. The annotation becomes a ForAll binder scope.
    let (work, ann) = strip_paren_annotation(norm);
    let ann_scope = ann.as_ref().and_then(|a| parse_index_annotation(a));
    let work = work.trim();
    if work.is_empty() {
        return;
    }

    // Choice-input declarations are global facts — handle before scope
    // stripping so `各クエリはタイプ 1 またはタイプ 2` is not wrapped.
    if is_choice_input_decl(work) {
        constraints.push(Constraint::GlobalPredicate {
            predicate: PredicateKind::ChoiceInput,
            target: None,
            args: Vec::new(),
            provenance: Some(cx.verified("predicate.choice_input", Some(span))),
        });
        return;
    }

    // Type-conditional constraints:
    //   `タイプ 2 のクエリにおいて、C は…` / `In type-1 queries, X is …`
    // → Implies(query is type N, <parsed rest>).
    if let Some((type_n, rest)) = split_type_conditional(work) {
        let mut cons_v = Vec::new();
        parse_constraint_fragment(
            &rest,
            span,
            section,
            repeat_var,
            cx,
            &mut cons_v,
            string_vars,
        );
        let meaningful: Vec<Constraint> = cons_v
            .into_iter()
            .filter(|c| !matches!(c, Constraint::Unknown { .. }))
            .collect();
        if meaningful.is_empty() {
            push_constraint_unknown(
                norm,
                span,
                section,
                cx,
                constraints,
                "type-conditional body not understood",
            );
            return;
        }
        let cons = if meaningful.len() == 1 {
            meaningful.into_iter().next().unwrap()
        } else {
            Constraint::And {
                items: meaningful,
                provenance: Some(cx.verified("typecond.and", Some(span))),
            }
        };
        constraints.push(Constraint::Implies {
            antecedent: Box::new(Constraint::GlobalPredicate {
                predicate: PredicateKind::Custom {
                    name: "query_type_eq".to_owned(),
                },
                target: None,
                args: vec![int_expr(type_n)],
                provenance: Some(cx.verified("typecond.ante", Some(span))),
            }),
            consequent: Box::new(cons),
            provenance: Some(cx.verified("typecond.implies", Some(span))),
        });
        return;
    }

    // Query-scoped constraints: `for each query, …`, `各クエリについて…`,
    // `s != t for each query.` → wrap the parsed core in ForAll over the
    // query index. Recursion consumes the marker, so it terminates.
    if let Some((core, binder)) = extract_query_scope(work, cx) {
        let mut inner = Vec::new();
        parse_constraint_fragment(
            &core,
            span,
            section,
            repeat_var,
            cx,
            &mut inner,
            string_vars,
        );
        let meaningful: Vec<Constraint> = inner
            .into_iter()
            .filter(|c| !matches!(c, Constraint::Unknown { .. }))
            .collect();
        if meaningful.is_empty() {
            push_constraint_unknown(
                norm,
                span,
                section,
                cx,
                constraints,
                "query-scoped constraint not understood",
            );
            return;
        }
        let mut binders = vec![binder];
        if let Some(s) = ann_scope {
            binders.push(s);
        }
        let pred = if meaningful.len() == 1 {
            meaningful.into_iter().next().unwrap()
        } else {
            Constraint::And {
                items: meaningful,
                provenance: Some(cx.verified("scope.and", Some(span))),
            }
        };
        constraints.push(Constraint::ForAll {
            binders,
            predicate: Box::new(pred),
            provenance: Some(cx.verified("scope.query", Some(span))),
        });
        return;
    }

    // Implication: `A ならば B`, `A のとき B`, `if A then B`.
    if let Some((ante, cons)) = split_implies(work) {
        let mut ante_v = Vec::new();
        let mut cons_v = Vec::new();
        parse_constraint_fragment(
            &ante,
            span,
            section,
            repeat_var,
            cx,
            &mut ante_v,
            string_vars,
        );
        parse_constraint_fragment(
            &cons,
            span,
            section,
            repeat_var,
            cx,
            &mut cons_v,
            string_vars,
        );
        let meaningful = |v: Vec<Constraint>| -> Vec<Constraint> {
            v.into_iter()
                .filter(|c| !matches!(c, Constraint::Unknown { .. }))
                .collect()
        };
        let (ante_v, cons_v) = (meaningful(ante_v), meaningful(cons_v));
        if !ante_v.is_empty() && !cons_v.is_empty() {
            let wrap = |v: Vec<Constraint>, cx: &mut ExtractCtx| -> Constraint {
                if v.len() == 1 {
                    v.into_iter().next().unwrap()
                } else {
                    Constraint::And {
                        items: v,
                        provenance: Some(cx.verified("implies.and", Some(span))),
                    }
                }
            };
            constraints.push(Constraint::Implies {
                antecedent: Box::new(wrap(ante_v, cx)),
                consequent: Box::new(wrap(cons_v, cx)),
                provenance: Some(cx.verified("implies.split", Some(span))),
            });
            return;
        }
        // A side failed → the whole line is uninterpreted.
        push_constraint_unknown(
            norm,
            span,
            section,
            cx,
            constraints,
            "implication side not understood",
        );
        return;
    }

    // Structural predicates first; a line may carry both a structural
    // fact and comparisons (compound heads).
    let had_structural = try_structural(work, span, cx, constraints, string_vars);
    let had_parity = try_parity(work, span, cx, constraints);

    // Aggregate sum/product.
    if try_sumprod(work, span, section, repeat_var, cx, constraints) {
        return;
    }
    // Domain `x in {a,b}`.
    if try_domain(work, ann_scope.as_ref(), span, cx, constraints) {
        return;
    }
    // String type declarations.
    if try_string_decl(work, span, cx, string_vars, constraints) {
        return;
    }
    // Pairwise inequality `(X_i,Y_i) != (X_j,Y_j) if i != j`.
    if try_pairwise_ne(work, span, cx, constraints) {
        return;
    }
    // Integer-type declarations (`N,M は整数`, `N is an integer`).
    if try_integer_decl(work, span, cx, constraints) {
        return;
    }
    // Named global predicates (distinct-count, unique solution, choice
    // input, collinear-free).
    if try_named_predicates(work, span, cx, constraints) {
        return;
    }
    // Textual bounds (`X は LO 以上 HI 以下`, `between A and B`).
    if try_text_bounds(work, ann_scope.as_ref(), span, section, cx, constraints) {
        return;
    }
    // Interval notation `X in [lo, hi, inclusive]`.
    if try_interval(work, ann_scope.as_ref(), span, section, cx, constraints) {
        return;
    }
    // Strict chains `lo <= X_1 < X_2 < ... < X_N <= hi`.
    if try_strict_chain(work, span, section, cx, constraints) {
        return;
    }
    // Symbolic comparisons (`<=`, `!=`, ...). `|S|` on a declared string
    // variable is string length, not absolute value.
    let cmp_text = strip_subject_prefix(&rewrite_len_bars(work, string_vars));
    if let Some(cmps) = split_comparisons(&cmp_text) {
        if try_bounds(&cmps, ann_scope.as_ref(), span, section, cx, constraints) {
            return;
        }
        if try_compares(&cmps, span, cx, constraints) {
            return;
        }
    }

    // A line fully handled by structural/parity/string rules (no
    // comparison operators present) is not a partial loss.
    let had_cmps = split_comparisons(&cmp_text).is_some();
    if (had_structural || had_parity) && !had_cmps {
        return;
    }
    push_constraint_unknown(
        norm,
        span,
        section,
        cx,
        constraints,
        if had_structural || had_parity {
            "partial: structural fact emitted, remainder uninterpreted"
        } else {
            "no deterministic rule matched"
        },
    );
}

/// The same fact is often stated in both the problem prose and the
/// constraints section (or emitted by two overlapping rules). Keep one
/// copy, preferring `Verified` provenance over `Assumed`.
fn dedupe_constraints(constraints: &mut Vec<Constraint>) {
    let mut best: std::collections::HashMap<String, (usize, Constraint)> =
        std::collections::HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for c in constraints.drain(..) {
        let key = constraint_key(&c);
        let assumed = c.assumed_count();
        if let Some((prev_assumed, prev)) = best.get_mut(&key) {
            if assumed < *prev_assumed {
                *prev_assumed = assumed;
                *prev = c;
            }
        } else {
            order.push(key.clone());
            best.insert(key, (assumed, c));
        }
    }
    *constraints = order
        .into_iter()
        .filter_map(|k| best.remove(&k).map(|(_, c)| c))
        .collect();
}

/// Structural identity of a constraint ignoring provenance and source
/// evidence, for deduplication.
fn constraint_key(c: &Constraint) -> String {
    match c {
        Constraint::Compare { lhs, op, rhs, .. } => {
            format!("cmp({lhs:?},{op:?},{rhs:?})")
        }
        Constraint::And { items, .. } => {
            format!(
                "and({})",
                items
                    .iter()
                    .map(constraint_key)
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }
        Constraint::Or { items, .. } => {
            format!(
                "or({})",
                items
                    .iter()
                    .map(constraint_key)
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }
        Constraint::Implies {
            antecedent,
            consequent,
            ..
        } => format!(
            "impl({},{})",
            constraint_key(antecedent),
            constraint_key(consequent)
        ),
        Constraint::ForAll {
            binders, predicate, ..
        } => format!("forall({binders:?},{})", constraint_key(predicate)),
        Constraint::Domain { symbol, values, .. } => format!("dom({symbol},{values:?})"),
        Constraint::GlobalPredicate {
            predicate,
            target,
            args,
            ..
        } => format!("gp({predicate:?},{target:?},{args:?})"),
        Constraint::Unknown { note, .. } => format!("unknown({note})"),
    }
}

fn push_constraint_unknown(
    norm: &str,
    span: &SourceSpan,
    section: &str,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
    reason: &str,
) {
    constraints.push(Constraint::Unknown {
        note: format!("unparsed constraint: {norm}"),
        evidence: vec![span.clone()],
        provenance: Some(cx.verified("constraint.unparsed", Some(span))),
    });
    cx.record_unparsed(
        section,
        norm,
        span,
        UnparsedStage::Constraint,
        Some(reason.to_owned()),
    );
}

/// Strips a leading subject prefix (`N は `, `The values A_i are `)
/// before comparison operands — `N は 1 <= N <= 100` parses as the
/// range it denotes.
fn strip_subject_prefix(work: &str) -> String {
    // Only strip when a comparison operator exists later in the line.
    if !work.contains(['<', '>', '=']) {
        return work.to_owned();
    }
    let re = Regex::new(r"^(.+?)\s+(?:は|が|is|are)\s+").unwrap();
    if let Some(c) = re.captures(work) {
        let prefix = c.get(1).unwrap().as_str();
        // The prefix must look like a subject (identifiers only), not
        // an expression.
        if prefix
            .split(|ch: char| ch == ',' || ch == '、' || ch.is_whitespace())
            .all(|t| is_constraint_var(t.trim()) || t.trim().is_empty())
        {
            return work[c.get(0).unwrap().end()..].trim().to_owned();
        }
    }
    work.to_owned()
}

/// Extracts a query scope marker, returning the remaining core text and
/// the `ForAll` binder over the query index.
fn extract_query_scope(work: &str, cx: &ExtractCtx) -> Option<(String, IndexRange)> {
    const MARKERS: &[&str] = &[
        "各クエリについて",
        "各クエリにおいて",
        "各質問において",
        "各クエリは",
        "各出来事において",
        "各出来事では",
        "各イベントにおいて",
        "各イベントでは",
        "For each query",
        "for each query",
        "in each query",
        "per query",
        "In each event",
        "in each event",
        "For each event",
        "for each event",
        "In every event",
        "in every event",
        "For every query",
        "for every query",
        "各クエリごと",
    ];
    for m in MARKERS {
        if let Some(pos) = work.find(m) {
            // Trim dangling separators left by the removal.
            let core = format!("{}{}", &work[..pos], &work[pos + m.len()..])
                .trim()
                .trim_start_matches(['、', ',', '，'])
                .trim_end_matches(['、', ',', '，', '。', '.'])
                .trim()
                .to_owned();
            if core.is_empty() {
                return None;
            }
            let hi_var = cx.query_var.clone().unwrap_or_else(|| "Q".to_owned());
            return Some((
                core,
                IndexRange {
                    var: "q".to_owned(),
                    lo: int_expr(1),
                    lo_exclusive: false,
                    hi: Expr::Var(VarRef {
                        base: hi_var,
                        indices: vec![],
                    }),
                    hi_exclusive: false,
                },
            ));
        }
    }
    None
}

/// Splits `A ならば B` / `A のとき B` / `if A then B` into antecedent and
/// consequent. Returns None when no implication marker is present.
fn split_implies(work: &str) -> Option<(String, String)> {
    for marker in ["ならば", "のとき", "場合は", "場合、", " then ", " when "] {
        if let Some(pos) = work.find(marker) {
            let (a, b) = work.split_at(pos);
            let b = &b[marker.len()..];
            let a = a.trim().trim_start_matches("if ").trim();
            let b = b.trim();
            if !a.is_empty() && !b.is_empty() {
                return Some((a.to_owned(), b.to_owned()));
            }
        }
    }
    None
}

/// Prose-line scan outside constraint/format/output sections.
fn scan_prose_line(
    line: &ContentLine,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
    string_vars: &mut BTreeSet<String>,
) {
    let norm = norm_tex(line.text());
    let interesting = [
        "文字列",
        "string",
        "順列",
        "permutation",
        "permute",
        "互いに異なる",
        "distinct",
        "pairwise",
        "木",
        "tree",
        "連結",
        "connected",
        "奇数",
        "偶数",
        "odd",
        "even",
        "coprime",
        "互いに素",
        "単純",
        "simple",
        "sorted",
        "単調",
    ];
    if !interesting.iter().any(|p| norm.contains(p)) {
        return;
    }
    let mut tmp_constraints = Vec::new();
    let mut tmp_strings = BTreeSet::new();
    let mut sub_cx = ExtractCtx {
        doc: cx.doc,
        counter: cx.counter,
        unparsed_items: Vec::new(),
        query_var: None,
    };
    let hit_struct = try_structural(
        &norm,
        line.span(),
        &mut sub_cx,
        &mut tmp_constraints,
        &mut tmp_strings,
    );
    let hit_parity =
        !hit_struct && try_parity(&norm, line.span(), &mut sub_cx, &mut tmp_constraints);
    let hit_str = !hit_struct
        && !hit_parity
        && try_string_decl(
            &norm,
            line.span(),
            &mut sub_cx,
            &mut tmp_strings,
            &mut tmp_constraints,
        );
    if hit_struct || hit_parity || hit_str {
        cx.counter = sub_cx.counter;
        cx.unparsed_items.extend(sub_cx.unparsed_items);
        // Facts derived from prose location are Assumed: the rule is
        // deterministic but their binding to the constraint set is
        // interpretive.
        for c in &mut tmp_constraints {
            downgrade_to_assumed(c, cx, line.span());
        }
        constraints.extend(tmp_constraints);
        string_vars.extend(tmp_strings);
    }
}

fn downgrade_to_assumed(c: &mut Constraint, cx: &mut ExtractCtx, span: &SourceSpan) {
    let prov = cx.assumed(
        "prose.structural",
        Some(span),
        "prose_fact",
        "fact extracted from problem-statement prose",
    );
    match c {
        Constraint::GlobalPredicate { provenance, .. }
        | Constraint::Compare { provenance, .. }
        | Constraint::Domain { provenance, .. } => *provenance = Some(prov),
        _ => {}
    }
}

// --- structural predicates -------------------------------------------------

#[allow(clippy::too_many_lines)]
fn try_structural(
    norm: &str,
    span: &SourceSpan,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
    _string_vars: &mut BTreeSet<String>,
) -> bool {
    let has = |pats: &[&str]| pats.iter().any(|p| norm.contains(p));
    let mut emitted = false;

    macro_rules! emit {
        ($kind:expr, $target:expr) => {
            constraints.push(Constraint::GlobalPredicate {
                predicate: $kind,
                target: $target,
                args: Vec::new(),
                provenance: Some(cx.verified("struct.predicate", Some(span))),
            });
            emitted = true;
        };
    }

    // Bare 順列/"permutation" also appears in counting prose ("順列の個数");
    // require an explicit "is a permutation"-style framing.
    if has(&[
        "順列である",
        "順列です",
        "順列となる",
        "is a permutation",
        "are a permutation",
        "forms a permutation",
        "permutation of",
    ]) {
        emit!(PredicateKind::Permutation, extract_struct_target(norm));
    }
    if has(&[
        "木である",
        "木です",
        "木をなす",
        "木となる",
        "が木で",
        "は木で",
        "is a tree",
        "is tree",
        "forms a tree",
    ]) && !norm.contains("連結成分")
        && !norm.contains("connected component")
    {
        emit!(PredicateKind::Tree, extract_graph_target(norm));
    }
    // 連結/connected also means concatenation (連結する) and appears in
    // "connected component"; require explicit graph vocabulary on the
    // same line before claiming graph connectivity.
    let graph_ctx = has(&[
        "グラフ",
        "頂点",
        "辺",
        "木",
        "graph",
        "vertex",
        "vertices",
        "edge",
        "edges",
    ]);
    if graph_ctx
        && has(&["連結", "connected"])
        && !norm.contains("連結成分")
        && !norm.contains("connected component")
    {
        emit!(PredicateKind::Connected, extract_graph_target(norm));
    }
    if has(&["単純グラフ", "単純なグラフ", "simple graph"]) {
        emit!(PredicateKind::SimpleGraph, Some("?".to_owned()));
    }
    if has(&["多重辺", "multiple edges", "multigraph"])
        && has(&["ない", "なし", "no ", "持たない", "含まない", "without"])
    {
        emit!(PredicateKind::NoMultiEdges, Some("?".to_owned()));
    }
    if has(&["自己ループ", "self-loop", "self loop"])
        && has(&["ない", "なし", "no ", "持たない", "含まない", "without"])
    {
        emit!(PredicateKind::NoSelfLoops, Some("?".to_owned()));
    }
    if has(&["無向", "undirected"]) {
        emit!(PredicateKind::Undirected, Some("?".to_owned()));
    }
    if has(&["有向", "directed"]) {
        emit!(PredicateKind::Directed, Some("?".to_owned()));
    }
    // Bare "distinct"/"異なる" is ambiguous ("three distinct kinds",
    // "異なるようなもの"); require an explicit mutual-distinct framing.
    if has(&[
        "互いに異なる",
        "すべて異なる",
        "相異なる",
        "all distinct",
        "pairwise distinct",
        "mutually distinct",
        "are distinct",
        "be distinct",
        "all different",
        "distinct from each other",
        "values are distinct",
    ]) {
        emit!(PredicateKind::Distinct, extract_distinct_target(norm));
    }
    // Strictness matters: 狭義単調増加 / strictly increasing is not the
    // same fact as 単調増加 / non-decreasing.
    let order = if has(&[
        "狭義単調増加",
        "strictly increasing",
        "strictly monotonically increasing",
    ]) {
        Some("asc_strict")
    } else if has(&[
        "単調増加",
        "non-decreasing",
        "nondecreasing",
        "monotonically increasing",
        "昇順に並んで",
        "昇順である",
        "昇順にソート",
        "ascending order",
    ]) {
        Some("asc")
    } else if has(&[
        "狭義単調減少",
        "strictly decreasing",
        "strictly monotonically decreasing",
    ]) {
        Some("desc_strict")
    } else if has(&[
        "単調減少",
        "non-increasing",
        "nonincreasing",
        "monotonically decreasing",
        "降順に並んで",
        "降順である",
        "descending order",
    ]) {
        Some("desc")
    } else {
        None
    };
    if let Some(order) = order {
        constraints.push(Constraint::GlobalPredicate {
            predicate: PredicateKind::Sorted {
                order: order.to_owned(),
            },
            target: extract_struct_target(norm),
            args: Vec::new(),
            provenance: Some(cx.verified("struct.sorted", Some(span))),
        });
        emitted = true;
    }
    if has(&["互いに素", "coprime"]) {
        emit!(PredicateKind::Coprime, Some("?".to_owned()));
    }
    emitted
}

/// Odd/even parity facts (fixes the `479_e` compound miss vs E4).
/// Requires an explicit copula (`X is even`, `X_i は偶数`) so prose like
/// "even if" / "but even in that case" cannot produce a fact.
fn try_parity(
    norm: &str,
    span: &SourceSpan,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) -> bool {
    const IDENT: &str = r"([A-Za-z][A-Za-z0-9_]*(?:_\{?[A-Za-z0-9,]+\}?)?)";
    let patterns = [
        format!(r"\b{IDENT}\s+(?:is|are|was|were|be|being|remains?)\s+(?:an?\s+)?(odd|even)\b"),
        format!(r"{IDENT}\s*(?:は|が)\s*(奇数|偶数)"),
    ];
    let mut emitted = false;
    for pat in &patterns {
        let re = Regex::new(pat).unwrap();
        for cap in re.captures_iter(norm) {
            let subject = cap.get(1).unwrap().as_str();
            if !plausible_var(subject) {
                continue;
            }
            let word = cap.get(2).unwrap().as_str();
            let kind = if matches!(word, "odd" | "奇数") {
                PredicateKind::Odd
            } else {
                PredicateKind::Even
            };
            constraints.push(Constraint::GlobalPredicate {
                predicate: kind,
                target: Some(subject.to_owned()),
                args: Vec::new(),
                provenance: Some(cx.verified("struct.parity", Some(span))),
            });
            emitted = true;
        }
    }
    emitted
}

/// A target token is plausible only when it looks like a statement
/// variable: contains `_`/digits, or is a single uppercase letter / all
/// caps. This rejects English prose words (`There`, `price`, `Person`).
fn plausible_var(t: &str) -> bool {
    if t.is_empty() {
        return false;
    }
    if t.contains('_') || t.chars().any(|c| c.is_ascii_digit()) {
        return true;
    }
    t.chars().all(|c| c.is_ascii_uppercase())
}

/// Subject of a graph predicate (Tree/Connected). Only accepts an
/// identifier adjacent to the predicate keyword — prose like "N is odd"
/// elsewhere on the same merged line must not be picked up.
fn extract_graph_target(norm: &str) -> Option<String> {
    const IDENT: &str = r"([A-Za-z][A-Za-z0-9_]*(?:_\{?[A-Za-z0-9,]+\}?)?)";
    for pat in [
        format!(r"{IDENT}\s*(?:は|が|を)?\s*木(?:をなす|となる|である|です)?"),
        format!(r"{IDENT}\s+(?:is|are|was|were|forms?)\s+(?:a\s+|an\s+)?tree\b"),
        format!(r"{IDENT}\s*(?:は|が)?\s*連結"),
        format!(r"{IDENT}\s+(?:is|are|was|were)\s+connected\b"),
    ] {
        let re = Regex::new(&pat).unwrap();
        for cap in re.captures_iter(norm) {
            let t = cap.get(1).unwrap().as_str();
            if plausible_var(t) {
                return Some(t.to_owned());
            }
        }
    }
    None
}

fn extract_struct_target(norm: &str) -> Option<String> {
    let re = Regex::new(
        r"([A-Za-z][A-Za-z0-9_]*(?:_\{?[A-Za-z0-9,]+\}?)?)\s*(?:は|が|を|の|より|について|に対し|に対して|は、| is | are | was | were )",
    )
    .unwrap();
    for cap in re.captures_iter(norm) {
        let t = cap.get(1).unwrap().as_str();
        if plausible_var(t) {
            return Some(t.to_owned());
        }
    }
    let re2 = Regex::new(r"\b([A-Za-z][A-Za-z0-9]*)_\{?[A-Za-z0-9,]+\}?").unwrap();
    if let Some(c) = re2.captures(norm) {
        let t = c.get(1).unwrap().as_str();
        if plausible_var(t) {
            return Some(t.to_owned());
        }
    }
    None
}

fn extract_distinct_target(norm: &str) -> Option<String> {
    let re = Regex::new(r"\b([A-Za-z][A-Za-z0-9]*)_\{?[A-Za-z0-9,]+\}?").unwrap();
    let mut bases = BTreeSet::new();
    for c in re.captures_iter(norm) {
        bases.insert(c.get(1).unwrap().as_str().to_string());
    }
    if bases.len() == 1 {
        return bases.into_iter().next();
    }
    extract_struct_target(norm)
}

/// Upper bound of a sum-over-cases aggregate from English phrasing:
/// `over the T cases` → `T`; `over all test cases` → `repeat_var`.
fn case_count_var(rest: &str, repeat_var: Option<&str>) -> Option<Expr> {
    let named = Regex::new(r"\bover\s+(?:the\s+)?([A-Za-z]\w*)\s+(?:test\s+)?cases?\b").unwrap();
    if let Some(c) = named.captures(rest) {
        let w = c.get(1).unwrap().as_str();
        if !matches!(w, "all" | "the" | "test" | "each" | "every" | "single") {
            return Some(Expr::Var(VarRef {
                base: w.to_owned(),
                indices: vec![],
            }));
        }
    }
    let generic = Regex::new(r"\bover\s+(?:all|the|each|every)?\s*(?:test\s+)?cases?\b").unwrap();
    if generic.is_match(rest) {
        return repeat_var.map(|rv| {
            Expr::Var(VarRef {
                base: rv.to_owned(),
                indices: vec![],
            })
        });
    }
    repeat_var.map(|rv| {
        Expr::Var(VarRef {
            base: rv.to_owned(),
            indices: vec![],
        })
    })
}

/// Japanese case sums with bound words instead of operators:
/// `T 個のケースにわたる N の総和は E 以下` etc.
fn try_ja_case_sum(
    norm: &str,
    span: &SourceSpan,
    _section: &str,
    repeat_var: Option<&str>,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) -> bool {
    const OPS: &[(&str, RelOp)] = &[
        ("以下", RelOp::Le),
        ("以上", RelOp::Ge),
        ("未満", RelOp::Lt),
        ("以内", RelOp::Le),
        ("より大きい", RelOp::Gt),
        ("より小さい", RelOp::Lt),
        ("を超える", RelOp::Gt),
        ("を超え", RelOp::Gt),
    ];
    // (count-var capture or none, summed var, bound expr, op)
    let res = Regex::new(
        r"^([A-Za-z]\w*)\s*個の(?:テスト)?ケースにわたる\s*([A-Za-z]\w*)\s*の総和は\s*(.+)$",
    )
    .unwrap()
    .captures(norm)
    .map(|c| {
        (
            Some(c.get(1).unwrap().as_str().to_owned()),
            c.get(2).unwrap().as_str().to_owned(),
            c.get(3).unwrap().as_str().to_owned(),
        )
    })
    .or_else(|| {
        Regex::new(
            r"^(?:全ての|すべての)?(?:テスト)?ケースにおける\s*([A-Za-z]\w*)\s*の総和は\s*(.+)$",
        )
        .unwrap()
        .captures(norm)
        .map(|c| {
            (
                None,
                c.get(1).unwrap().as_str().to_owned(),
                c.get(2).unwrap().as_str().to_owned(),
            )
        })
    })
    .or_else(|| {
        Regex::new(r"^([A-Za-z]\w*)\s*の総和は\s*(.+)$")
            .unwrap()
            .captures(norm)
            .map(|c| {
                (
                    None,
                    c.get(1).unwrap().as_str().to_owned(),
                    c.get(2).unwrap().as_str().to_owned(),
                )
            })
    });
    let Some((count_var, summed, tail)) = res else {
        return false;
    };
    // Split `E 以下` → expr + marker (longest marker first).
    let mut found: Option<(&str, RelOp, &str)> = None;
    for (marker, op) in OPS {
        if let Some(pos) = tail.rfind(marker) {
            let e = tail[..pos].trim();
            if !e.is_empty() {
                found = Some((e, *op, marker));
                break;
            }
        }
    }
    let Some((bound_text, op, _)) = found else {
        return false;
    };
    let hi = match &count_var {
        Some(v) => Expr::Var(VarRef {
            base: v.clone(),
            indices: vec![],
        }),
        None => match repeat_var {
            Some(rv) => Expr::Var(VarRef {
                base: rv.to_owned(),
                indices: vec![],
            }),
            None => return false,
        },
    };
    let Some(bound_e) = parse_expr(bound_text) else {
        return false;
    };
    let index = "i".to_owned();
    let body = Expr::Var(VarRef {
        base: summed.clone(),
        indices: vec![Expr::Var(VarRef {
            base: index.clone(),
            indices: vec![],
        })],
    });
    constraints.push(Constraint::Compare {
        lhs: Expr::Sum {
            index,
            lo: Box::new(int_expr(1)),
            hi: Box::new(hi),
            body: Box::new(body),
        },
        op,
        rhs: bound_e,
        provenance: Some(cx.verified("aggregate.case_sum", Some(span))),
    });
    true
}

// --- aggregate ---------------------------------------------------------------

fn try_sumprod(
    norm: &str,
    span: &SourceSpan,
    section: &str,
    repeat_var: Option<&str>,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) -> bool {
    let has_sum_word = Regex::new(r"\bsum\b").unwrap().is_match(norm)
        || norm.contains("総和")
        || norm.contains("sum of");
    let has_prod_word = Regex::new(r"\bprod\b").unwrap().is_match(norm) || norm.contains("総積");
    let has_chain = norm.contains("...") && (norm.contains('+') || norm.contains('*'));
    if !(has_sum_word || has_prod_word || has_chain) {
        return false;
    }

    // Japanese case sums without symbolic operators:
    //   `T 個のケースにわたる N の総和は E 以下`
    //   `全てのテストケースにおける N の総和は E 以下`
    //   `N の総和は E 以下` (range from repeat_var)
    if try_ja_case_sum(norm, span, section, repeat_var, cx, constraints) {
        return true;
    }
    let Some(cmps) = split_comparisons(norm) else {
        constraints.push(Constraint::Unknown {
            note: format!("aggregate without comparison: {norm}"),
            evidence: vec![span.clone()],
            provenance: Some(cx.verified("aggregate.nocmp", Some(span))),
        });
        cx.record_unparsed(
            section,
            norm,
            span,
            UnparsedStage::Constraint,
            Some("aggregate without comparison".to_owned()),
        );
        return true;
    };
    let lhs = cmps[0].0.clone();
    let rhs = cmps.last().unwrap().2.clone();
    let op = cmps[0].1.clone();
    let Some(op) = rel_op(&op) else {
        constraints.push(Constraint::Unknown {
            note: format!("aggregate bad op: {norm}"),
            evidence: vec![span.clone()],
            provenance: Some(cx.verified("aggregate.badop", Some(span))),
        });
        return true;
    };

    let agg_expr = if has_prod_word {
        build_agg_expr(&lhs, true, repeat_var)
    } else {
        build_agg_expr(&lhs, false, repeat_var)
    };
    let Some(lhs_e) = agg_expr else {
        constraints.push(Constraint::Unknown {
            note: format!("aggregate lhs not understood: {norm}"),
            evidence: vec![span.clone()],
            provenance: Some(cx.verified("aggregate.lhs", Some(span))),
        });
        cx.record_unparsed(
            section,
            norm,
            span,
            UnparsedStage::Constraint,
            Some("aggregate lhs not understood".to_owned()),
        );
        return true;
    };
    let Some(rhs_e) = parse_expr(&rhs) else {
        constraints.push(Constraint::Unknown {
            note: format!("aggregate rhs not understood: {norm}"),
            evidence: vec![span.clone()],
            provenance: Some(cx.verified("aggregate.rhs", Some(span))),
        });
        cx.record_unparsed(
            section,
            norm,
            span,
            UnparsedStage::Constraint,
            Some("aggregate rhs not understood".to_owned()),
        );
        return true;
    };
    constraints.push(Constraint::Compare {
        lhs: lhs_e,
        op,
        rhs: rhs_e,
        provenance: Some(cx.verified("aggregate.cmp", Some(span))),
    });
    true
}

/// Builds `Expr::Sum`/`Expr::Prod` from an aggregate lhs.
/// Handles `A_1 + A_2 + ... + A_N`, `sum of N over all test cases`,
/// `N の総和`.
fn build_agg_expr(lhs: &str, is_prod: bool, repeat_var: Option<&str>) -> Option<Expr> {
    let l = lhs.trim();

    // `A_1 + A_2 + ... + A_N` style chains.
    if l.contains("...") {
        let re = Regex::new(r"\b([A-Za-z][A-Za-z0-9]*)_([A-Za-z0-9]+)").unwrap();
        let mut toks: Vec<(String, String)> = Vec::new();
        for c in re.captures_iter(l) {
            toks.push((
                c.get(1).unwrap().as_str().to_owned(),
                c.get(2).unwrap().as_str().to_owned(),
            ));
        }
        if toks.is_empty() {
            return None;
        }
        let base = toks[0].0.clone();
        if toks.iter().any(|(b, _)| *b != base) {
            return None;
        }
        let lo = parse_expr(&toks[0].1)?;
        let hi = parse_expr(&toks.last().unwrap().1)?;
        // Index name: the base of the hi index if it's an identifier
        // (e.g. `A_N` → N is a var, index name still `i` by convention);
        // we use `i` unless hi itself is a bare identifier suggesting
        // the loop var appears in constraints — keep `i` for simplicity
        // and consistency with schema defaults.
        let index = "i".to_owned();
        let body = Expr::Var(VarRef {
            base,
            indices: vec![Expr::Var(VarRef {
                base: index.clone(),
                indices: vec![],
            })],
        });
        return Some(if is_prod {
            Expr::Prod {
                index,
                lo: Box::new(lo),
                hi: Box::new(hi),
                body: Box::new(body),
            }
        } else {
            Expr::Sum {
                index,
                lo: Box::new(lo),
                hi: Box::new(hi),
                body: Box::new(body),
            }
        });
    }

    // `sum of X ...` / `X の総和` / `The sum of X over all test cases`.
    for pat in ["sum of ", "総和"] {
        if let Some(pos) = l.find(pat) {
            let rest = &l[pos + pat.len()..];
            let tok = rest.split_whitespace().next()?;
            let (base, idx) = base_name(tok.trim_matches(|c| c == '{' || c == '}'));
            if base.is_empty() || !is_ident(&base) {
                return None;
            }
            let hi = case_count_var(rest, repeat_var)?;
            let index = idx
                .and_then(|i| i.split(',').next().map(str::to_owned))
                .filter(|s| is_ident(s))
                .unwrap_or_else(|| "i".to_owned());
            let body = Expr::Var(VarRef {
                base,
                indices: vec![Expr::Var(VarRef {
                    base: index.clone(),
                    indices: vec![],
                })],
            });
            return Some(if is_prod {
                Expr::Prod {
                    index,
                    lo: Box::new(int_expr(1)),
                    hi: Box::new(hi),
                    body: Box::new(body),
                }
            } else {
                Expr::Sum {
                    index,
                    lo: Box::new(int_expr(1)),
                    hi: Box::new(hi),
                    body: Box::new(body),
                }
            });
        }
    }

    // `sum(...)`/`prod(...)` canonical calls.
    if let Some(e) = parse_expr(l) {
        if matches!(e, Expr::Sum { .. } | Expr::Prod { .. }) {
            return Some(e);
        }
    }
    None
}

// --- domain -------------------------------------------------------------------

fn try_domain(
    norm: &str,
    idx_scope: Option<&IndexRange>,
    span: &SourceSpan,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) -> bool {
    // `X in {a, b}` — note collapse_braces may have elided the braces to
    // `X in a, b`, so braces are optional.
    let re = Regex::new(
        r"^([A-Za-z][A-Za-z0-9_]*(?:_\{?[A-Za-z0-9,]+\}?)?)\s+in\s+\{?([0-9A-Za-z_, ]+?)\}?\s*$",
    )
    .unwrap();
    let Some(c) = re.captures(norm) else {
        return false;
    };
    let symbol = c.get(1).unwrap().as_str().to_owned();
    let inner = c.get(2).unwrap().as_str();
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    if parts.len() < 2 {
        return false;
    }
    let values: Option<Vec<Expr>> = parts.iter().map(|p| parse_expr(p)).collect();
    let Some(values) = values else {
        constraints.push(Constraint::Unknown {
            note: format!("domain values not understood: {norm}"),
            evidence: vec![span.clone()],
            provenance: Some(cx.verified("domain.values", Some(span))),
        });
        return true;
    };
    let mut c = Constraint::Domain {
        symbol,
        values,
        provenance: Some(cx.verified("domain.set", Some(span))),
    };
    if let Some(scope) = idx_scope {
        c = Constraint::ForAll {
            binders: vec![scope.clone()],
            predicate: Box::new(c),
            provenance: Some(cx.verified("domain.scope", Some(span))),
        };
    }
    constraints.push(c);
    true
}

// --- string declarations --------------------------------------------------------

#[allow(clippy::too_many_lines)]
fn try_string_decl(
    norm: &str,
    span: &SourceSpan,
    cx: &mut ExtractCtx,
    string_vars: &mut BTreeSet<String>,
    constraints: &mut Vec<Constraint>,
) -> bool {
    // JA: `S は A, B, C からなる長さ N の文字列`, `S_i,T_j は英小文字からなる文字列`,
    //     `C は英小文字 1 文字`.
    // EN: `S is a string`, `C is a single lowercase English letter`.
    let ja_re = Regex::new(
        r"^([A-Za-z][A-Za-z0-9_]*(?:_\{?[A-Za-z0-9,]+\}?)?(?:\s*[,、と]\s*[A-Za-z][A-Za-z0-9_]*(?:_\{?[A-Za-z0-9,]+\}?)?)*)\s*(?:は|が)\s*(.+)$",
    )
    .unwrap();
    let en_re = Regex::new(
        r"^(?:(?:Each|All|every|each)\s+(?:of\s+)?)?([A-Za-z][A-Za-z0-9_]*(?:_\{?[A-Za-z0-9,]+\}?)?(?:\s*(?:,|and)\s*[A-Za-z][A-Za-z0-9_]*(?:_\{?[A-Za-z0-9,]+\}?)?)*)\s+(?:is|are)\s+(.+)$",
    )
    .unwrap();

    let (subjects, rest, is_ja) = if let Some(c) = ja_re.captures(norm) {
        (
            c.get(1).unwrap().as_str().to_owned(),
            c.get(2).unwrap().as_str().to_owned(),
            true,
        )
    } else if let Some(c) = en_re.captures(norm) {
        (
            c.get(1).unwrap().as_str().to_owned(),
            c.get(2).unwrap().as_str().to_owned(),
            false,
        )
    } else {
        return false;
    };

    // The predicate region must actually declare a string/letter type.
    let declares_string = if is_ja {
        rest.contains("文字列")
            || (rest.contains("文字")
                && (rest.contains("からなる")
                    || rest.contains("のみ")
                    || rest.contains("英小文字")
                    || rest.contains("英大文字")
                    || rest.contains("数字")))
    } else {
        Regex::new(r"(?i)\b(strings?|letters?|characters?|chars?)\b|\bconsisting\s+of\b")
            .unwrap()
            .is_match(&rest)
    };
    if !declares_string {
        return false;
    }

    // Subject tokens → string variables. Split on top-level commas only
    // (never inside `{…}` index groups).
    let mut vars: Vec<String> = Vec::new();
    for part in split_top_commas(&subjects) {
        for tok in part.split(|ch: char| ch == '、' || ch == 'と' || ch.is_whitespace()) {
            let tok = tok.trim();
            if tok.is_empty() || tok.eq_ignore_ascii_case("and") {
                continue;
            }
            if is_constraint_var(tok) {
                vars.push(tok.to_owned());
            }
        }
    }
    if vars.is_empty() {
        return false;
    }
    for v in &vars {
        let (base, _) = base_name(v);
        string_vars.insert(base);
    }

    // `string_type` fact preserving the declared variables.
    let var_exprs: Vec<Expr> = vars.iter().filter_map(|v| parse_expr(v)).collect();
    if !var_exprs.is_empty() {
        constraints_push_string(cx, span, constraints, "string_type", var_exprs.clone());
    }

    // Length bounds: `長さ LO 以上 HI 以下`, `長さ N`, `長さ 1 以上 10 以下`,
    // EN `length N`, `of length LO to HI`, `single` → 1.
    let (len_lo, len_hi) = extract_string_length(&rest, is_ja);
    if let (Some(lo), Some(hi)) = (len_lo.clone(), len_hi.clone()) {
        for v in &vars {
            let Some(var_e) = parse_expr(v) else { continue };
            let len_e = Expr::Len {
                value: Box::new(var_e.clone()),
                unit: LengthUnit::UnicodeScalar,
            };
            constraints.push(Constraint::Compare {
                lhs: lo.clone(),
                op: RelOp::Le,
                rhs: len_e.clone(),
                provenance: Some(cx.verified("string.len_lo", Some(span))),
            });
            constraints.push(Constraint::Compare {
                lhs: len_e,
                op: RelOp::Le,
                rhs: hi.clone(),
                provenance: Some(cx.verified("string.len_hi", Some(span))),
            });
        }
    } else if let Some(n) = len_lo.or(len_hi) {
        for v in &vars {
            let Some(var_e) = parse_expr(v) else { continue };
            let len_e = Expr::Len {
                value: Box::new(var_e),
                unit: LengthUnit::UnicodeScalar,
            };
            constraints.push(Constraint::Compare {
                lhs: len_e,
                op: RelOp::Eq,
                rhs: n.clone(),
                provenance: Some(cx.verified("string.len_eq", Some(span))),
            });
        }
    }

    // Alphabet tag → custom predicate (alphabet identity is not an Expr).
    if let Some(tag) = string_alphabet_tag(&rest, is_ja) {
        if !var_exprs.is_empty() {
            constraints_push_string(
                cx,
                span,
                constraints,
                &format!("string_alphabet_{tag}"),
                var_exprs,
            );
        }
    }
    true
}

fn constraints_push_string(
    cx: &mut ExtractCtx,
    span: &SourceSpan,
    constraints: &mut Vec<Constraint>,
    name: &str,
    args: Vec<Expr>,
) {
    constraints.push(Constraint::GlobalPredicate {
        predicate: PredicateKind::Custom {
            name: name.to_owned(),
        },
        target: None,
        args,
        provenance: Some(cx.verified("string.decl", Some(span))),
    });
}

/// Splits on commas not inside `{…}`.
fn split_top_commas(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for ch in s.chars() {
        match ch {
            '{' => depth += 1,
            '}' => depth -= 1,
            ',' if depth == 0 => {
                out.push(cur.trim().to_owned());
                cur.clear();
                continue;
            }
            _ => {}
        }
        cur.push(ch);
    }
    out.push(cur.trim().to_owned());
    out
}

/// Extracts `(lo, hi)` length bounds from a string-declaration predicate
/// region. Returns `(Some(n), None)` style via single values too —
/// callers distinguish exact vs ranged.
fn extract_string_length(rest: &str, is_ja: bool) -> (Option<Expr>, Option<Expr>) {
    if is_ja {
        // `長さ LO 以上 HI 以下` / `長さ LO 以上 HI 未満` / `長さ N` /
        // `長さ N の` / `N 文字`.
        let ranged = Regex::new(r"長さ\s*(.+?)\s*以上\s*(.+?)\s*(?:以下|未満|以内)").unwrap();
        if let Some(c) = ranged.captures(rest) {
            let lo = parse_expr(c.get(1).unwrap().as_str().trim());
            let hi = parse_expr(c.get(2).unwrap().as_str().trim());
            if lo.is_some() && hi.is_some() {
                return (lo, hi);
            }
        }
        let exact =
            Regex::new(r"長さ\s*([0-9A-Za-z_^{}()+\-*/ ]+?)(?:\s*の|\s*で|$|から)").unwrap();
        if let Some(c) = exact.captures(rest) {
            if let Some(e) = parse_expr(c.get(1).unwrap().as_str().trim()) {
                return (Some(e), None);
            }
        }
        let chars = Regex::new(r"([0-9]+)\s*文字").unwrap();
        if let Some(c) = chars.captures(rest) {
            if let Ok(n) = c.get(1).unwrap().as_str().parse::<i128>() {
                return (Some(int_expr(n)), None);
            }
        }
        return (None, None);
    }
    // EN: `length N`, `of length N`, `lengths LO to HI`,
    // `length between LO and HI`, `single` → 1.
    let between_len =
        Regex::new(r"(?i)length\s+between\s+(.+?)\s+and\s+(.+?)(?:\s|,|\.|$)").unwrap();
    if let Some(c) = between_len.captures(rest) {
        let lo = parse_expr(c.get(1).unwrap().as_str().trim());
        let hi = parse_expr(c.get(2).unwrap().as_str().trim());
        if lo.is_some() && hi.is_some() {
            return (lo, hi);
        }
    }
    let ranged =
        Regex::new(r"(?i)length\s+(.+?)\s+(?:to|through|and)\s+(.+?)(?:\s|$|,|\.)").unwrap();
    if let Some(c) = ranged.captures(rest) {
        let lo = parse_expr(c.get(1).unwrap().as_str().trim());
        let hi = parse_expr(c.get(2).unwrap().as_str().trim());
        if lo.is_some() && hi.is_some() {
            return (lo, hi);
        }
    }
    let exact = Regex::new(r"(?i)(?:of\s+)?length\s+([0-9A-Za-z_^{}()+\-*/]+)").unwrap();
    if let Some(c) = exact.captures(rest) {
        if let Some(e) = parse_expr(c.get(1).unwrap().as_str().trim()) {
            return (Some(e), None);
        }
    }
    if Regex::new(r"(?i)\bsingle\b").unwrap().is_match(rest) {
        return (Some(int_expr(1)), None);
    }
    (None, None)
}

/// Alphabet tag for `string_alphabet_*` predicates.
fn string_alphabet_tag(rest: &str, is_ja: bool) -> Option<String> {
    if is_ja {
        if rest.contains("英小文字") {
            return Some("lower_alpha".to_owned());
        }
        if rest.contains("英大文字") {
            return Some("upper_alpha".to_owned());
        }
        if rest.contains("数字") {
            return Some("digit".to_owned());
        }
        if rest.contains("からなる") || rest.contains("のみ") {
            return Some("custom".to_owned());
        }
        return None;
    }
    let lower = rest.to_lowercase();
    let has_lower = lower.contains("lowercase") || lower.contains("lower case");
    let has_upper = lower.contains("uppercase") || lower.contains("upper case");
    let has_digit = lower.contains("digit") || lower.contains("numeric");
    match (has_lower, has_upper, has_digit) {
        (true, false, false) => Some("lower_alpha".to_owned()),
        (false, true, false) => Some("upper_alpha".to_owned()),
        (false, false, true) => Some("digit".to_owned()),
        (true, false, true) | (false, true, true) => Some("alnum".to_owned()),
        _ => {
            if lower.contains("consisting of") || lower.contains("characters from") {
                Some("custom".to_owned())
            } else {
                None
            }
        }
    }
}

// --- integer-type boilerplate -----------------------------------------------------

/// `入力される値は全て整数` / `All input values are integers` — a
/// universal integer-type declaration. Emitted as a `Custom` predicate
/// so the fact is preserved without inventing a dedicated kind.
fn try_integer_decl(
    norm: &str,
    span: &SourceSpan,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) -> bool {
    let ja_global = norm.contains("整数")
        && (norm.contains("全て") || norm.contains("すべて") || norm.contains("のみ"))
        && (norm.contains("入力") || norm.contains("値"));
    let lower = norm.to_lowercase();
    let en_global = Regex::new(r"\b(all|every)\b[^.]*\bintegers?\b")
        .unwrap()
        .is_match(&lower)
        || Regex::new(r"\binput\b[^.]*\bintegers?\b")
            .unwrap()
            .is_match(&lower);
    if ja_global || en_global {
        constraints.push(Constraint::GlobalPredicate {
            predicate: PredicateKind::Custom {
                name: "all_inputs_integer".to_owned(),
            },
            target: None,
            args: Vec::new(),
            provenance: Some(cx.verified("type.all_integer", Some(span))),
        });
        return true;
    }

    // Per-symbol integer declarations:
    //   `N,M は整数` / `N は整数` / `N is an integer` /
    //   `N,M are integers`.
    let decl_re = Regex::new(
        r"^([A-Za-z][A-Za-z0-9_]*(?:_\{?[A-Za-z0-9,]+\}?)?(?:\s*[,、と]\s*[A-Za-z][A-Za-z0-9_]*(?:_\{?[A-Za-z0-9,]+\}?)?)*)\s*(?:は|が)\s*整数[.。]?\s*$",
    )
    .unwrap();
    if let Some(c) = decl_re.captures(norm) {
        let subjects = c.get(1).unwrap().as_str();
        let mut emitted = false;
        for part in subjects.split([',', '、', 'と']) {
            let part = part.trim();
            if part.is_empty() || !is_constraint_var(part) {
                continue;
            }
            let Some(e) = parse_expr(part) else { continue };
            constraints.push(Constraint::GlobalPredicate {
                predicate: PredicateKind::Custom {
                    name: "integer_type".to_owned(),
                },
                target: None,
                args: vec![e],
                provenance: Some(cx.verified("type.integer", Some(span))),
            });
            emitted = true;
        }
        if emitted {
            return true;
        }
    }
    // EN per-symbol: `N is an integer`, `N and M are integers`.
    let en_re = Regex::new(
        r"^([A-Za-z][A-Za-z0-9_]*(?:_\{?[A-Za-z0-9,]+\}?)?(?:\s*(?:,|and)\s*[A-Za-z][A-Za-z0-9_]*(?:_\{?[A-Za-z0-9,]+\}?)?)*)\s+(?:is|are)\s+(?:an?\s+)?integers?[.。]?\s*$",
    )
    .unwrap();
    if let Some(c) = en_re.captures(norm) {
        let subjects = c.get(1).unwrap().as_str();
        let mut emitted = false;
        for part in subjects.split(|ch: char| ch == ',' || ch.is_whitespace()) {
            if part.eq_ignore_ascii_case("and") {
                continue;
            }
            if part.is_empty() || !is_constraint_var(part) {
                continue;
            }
            let Some(e) = parse_expr(part) else { continue };
            constraints.push(Constraint::GlobalPredicate {
                predicate: PredicateKind::Custom {
                    name: "integer_type".to_owned(),
                },
                target: None,
                args: vec![e],
                provenance: Some(cx.verified("type.integer", Some(span))),
            });
            emitted = true;
        }
        if emitted {
            return true;
        }
    }
    false
}

// --- pairwise inequality ---------------------------------------------------------

fn try_pairwise_ne(
    norm: &str,
    span: &SourceSpan,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) -> bool {
    // `(X_i,Y_i) != (X_j,Y_j)` optionally followed by `if i != j` /
    // `(i != j)` / `i \ne j` condition.
    let re = Regex::new(r"\(([^()]*)\)\s*!=\s*\(([^()]*)\)").unwrap();
    let Some(c) = re.captures(norm) else {
        return false;
    };
    // The trailing condition must mention an inequality on indices.
    let tail = &norm[c.get(0).unwrap().end()..];
    if !(tail.contains("!=")
        || tail.contains("\u{2260}")
        || tail.contains("でない")
        || tail.contains("場合を除"))
    {
        // Still a valid pairwise fact even without explicit condition?
        // E4 required the `if i != j` guard; require it conservatively.
        return false;
    }
    let left = c.get(1).unwrap().as_str();
    let right = c.get(2).unwrap().as_str();
    let mut bases = BTreeSet::new();
    for part in left.split(',').chain(right.split(',')) {
        let (b, _) = base_name(part.trim());
        if !b.is_empty() {
            bases.insert(b);
        }
    }
    let (Some(lhs_e), Some(rhs_e)) = (
        parse_expr(&format!("({left})")),
        parse_expr(&format!("({right})")),
    ) else {
        return false;
    };
    if bases.len() == 1 {
        constraints.push(Constraint::GlobalPredicate {
            predicate: PredicateKind::PairwiseNe,
            target: bases.into_iter().next(),
            args: vec![lhs_e, rhs_e],
            provenance: Some(cx.verified("compare.pairwisene", Some(span))),
        });
    } else {
        // Multi-family tuples (`(X_i,Y_i) != (X_j,Y_j)`): the DSL's
        // PairwiseNe targets a single family, so preserve the fact as a
        // custom predicate with both tuple arguments.
        constraints.push(Constraint::GlobalPredicate {
            predicate: PredicateKind::Custom {
                name: "pairwise_ne".to_owned(),
            },
            target: None,
            args: vec![lhs_e, rhs_e],
            provenance: Some(cx.verified("compare.pairwisene_multi", Some(span))),
        });
    }
    true
}

/// Choice-input declaration: each query carries a type discriminator.
fn is_choice_input_decl(work: &str) -> bool {
    // JA: `タイプ 1 またはタイプ 2 のいずれか`, `各クエリはタイプ …`.
    if work.contains("タイプ")
        && (work.contains("いずれか") || work.contains("または") || work.contains("もしくは"))
    {
        return true;
    }
    // EN: `Each query is of type 1 or type 2`, `queries have two types`.
    let en = Regex::new(
        r"(?i)\b(each|every)\s+quer(?:y|ies)\b[^.]*\btypes?\b|\bquer(?:y|ies)\b[^.]*\b(?:two|2|three|3)\s+types?\b",
    )
    .unwrap();
    en.is_match(work)
}

/// Splits `タイプ N のクエリ…、REST` / `In type-N queries, REST` into the
/// type number and the remaining constraint text.
fn split_type_conditional(work: &str) -> Option<(i128, String)> {
    let ja = Regex::new(
        r"^タイプ\s*(\d+)\s*のクエリ(?:において|では|における|のとき|においては)?[、,]?\s*(.+)$",
    )
    .unwrap();
    if let Some(c) = ja.captures(work) {
        let n = c.get(1).unwrap().as_str().parse().ok()?;
        let rest = c.get(2).unwrap().as_str().trim();
        if !rest.is_empty() {
            return Some((n, rest.to_owned()));
        }
    }
    let en = Regex::new(r"(?i)^(?:in|for)\s+type-(\d+)\s+quer(?:y|ies)\s*,?\s*(.+)$").unwrap();
    if let Some(c) = en.captures(work) {
        let n = c.get(1).unwrap().as_str().parse().ok()?;
        let rest = c.get(2).unwrap().as_str().trim();
        if !rest.is_empty() {
            return Some((n, rest.to_owned()));
        }
    }
    None
}

/// Rewrites `|X|` to `len(X,uchar)` when `X` is a declared string
/// variable — `|S|` on strings is length, not absolute value.
fn rewrite_len_bars(text: &str, string_vars: &BTreeSet<String>) -> String {
    if string_vars.is_empty() || !text.contains('|') {
        return text.to_owned();
    }
    let re = Regex::new(r"\|\s*([A-Za-z][A-Za-z0-9_]*(?:_\{?[A-Za-z0-9,]+\}?)?)\s*\|").unwrap();
    re.replace_all(text, |c: &regex::Captures| {
        let tok = c.get(1).unwrap().as_str();
        let (base, _) = base_name(tok);
        if string_vars.contains(&base) {
            format!("len({tok}, uchar)")
        } else {
            c.get(0).unwrap().as_str().to_owned()
        }
    })
    .to_string()
}

/// Interval notation: `X in [lo, hi]`, `X in [lo, hi, inclusive]`,
/// `X in [lo, hi, exclusive]` → bound comparisons.
fn try_interval(
    work: &str,
    idx_scope: Option<&IndexRange>,
    span: &SourceSpan,
    section: &str,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) -> bool {
    let re = Regex::new(
        r"^([A-Za-z][A-Za-z0-9_]*(?:_\{?[A-Za-z0-9,]+\}?)?)\s+in\s*\[\s*(.+?)\s*,\s*(.+?)\s*(?:,\s*(inclusive|exclusive)\.?)?\s*\]\s*$",
    )
    .unwrap();
    let Some(c) = re.captures(work) else {
        return false;
    };
    let subjects = c.get(1).unwrap().as_str();
    let lo = c.get(2).unwrap().as_str().trim();
    let hi = c.get(3).unwrap().as_str().trim();
    let exclusive = c
        .get(4)
        .is_some_and(|m| m.as_str().eq_ignore_ascii_case("exclusive"));
    // Subject may be a comma list (`X, Y in […]`); emit per variable.
    let vars: Vec<&str> = subjects.split(',').map(str::trim).collect();
    if vars.is_empty() || vars.iter().any(|v| !is_constraint_var(v)) {
        return false;
    }
    for v in vars {
        let chain = if exclusive {
            format!("{lo} <= {v} < {hi}")
        } else {
            format!("{lo} <= {v} <= {hi}")
        };
        finish_bounds(&chain, idx_scope, span, section, cx, constraints);
    }
    true
}

/// Strict monotone chains `lo <= X_1 < X_2 < ... < X_N <= hi` — decomposed
/// into endpoint bounds plus a `strict_asc` sorted predicate, which is
/// faithful (no invented pairwise facts).
fn try_strict_chain(
    work: &str,
    span: &SourceSpan,
    _section: &str,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) -> bool {
    if !work.contains("...") {
        return false;
    }
    let re = Regex::new(
        r"^(?:(.+?)\s*(<=|<)\s*)?([A-Za-z][A-Za-z0-9]*)_([A-Za-z0-9]+)\s*<\s*([A-Za-z][A-Za-z0-9]*)_([A-Za-z0-9]+)\s*<\s*\.\.\.\s*<\s*([A-Za-z][A-Za-z0-9]*)_([A-Za-z0-9]+)\s*(?:(<=|<)\s*(.+?))?$",
    )
    .unwrap();
    let Some(c) = re.captures(work) else {
        return false;
    };
    let base1 = c.get(3).unwrap().as_str();
    let base2 = c.get(5).unwrap().as_str();
    let base3 = c.get(7).unwrap().as_str();
    if base1 != base2 || base2 != base3 {
        return false;
    }
    let first = format!("{}_{}", base1, c.get(4).unwrap().as_str());
    let last = format!("{}_{}", base1, c.get(8).unwrap().as_str());
    // Endpoint bounds.
    if let (Some(lo), Some(lo_op)) = (c.get(1), c.get(2)) {
        let lo_op = lo_op.as_str();
        let lo_e = parse_expr(lo.as_str().trim());
        let first_e = parse_expr(&first);
        if let (Some(l), Some(f)) = (lo_e, first_e) {
            constraints.push(Constraint::Compare {
                lhs: l,
                op: if lo_op == "<" { RelOp::Lt } else { RelOp::Le },
                rhs: f,
                provenance: Some(cx.verified("chain.lo", Some(span))),
            });
        }
    }
    if let (Some(hi_op), Some(hi)) = (c.get(9), c.get(10)) {
        let hi_op = hi_op.as_str();
        let last_e = parse_expr(&last);
        let hi_e = parse_expr(hi.as_str().trim());
        if let (Some(l), Some(h)) = (last_e, hi_e) {
            constraints.push(Constraint::Compare {
                lhs: l,
                op: if hi_op == "<" { RelOp::Lt } else { RelOp::Le },
                rhs: h,
                provenance: Some(cx.verified("chain.hi", Some(span))),
            });
        }
    }
    constraints.push(Constraint::GlobalPredicate {
        predicate: PredicateKind::Sorted {
            order: "strict_asc".to_owned(),
        },
        target: Some(base1.to_owned()),
        args: Vec::new(),
        provenance: Some(cx.verified("chain.sorted", Some(span))),
    });
    true
}

// --- named global predicates ---------------------------------------------------

/// Statement-level predicates that do not fit Compare/Domain: distinctness
/// requirements, unique-solution, choice input, collinearity exclusion.
#[allow(clippy::too_many_lines)]
fn try_named_predicates(
    work: &str,
    span: &SourceSpan,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) -> bool {
    // `N 個の異なる値` / `at least K distinct values` / `K 種類以上`.
    // `A_i は相異なる` / `A_i are pairwise distinct` / `are distinct`.
    const NUMWORD: &str = r"(?:[0-9]+|one|two|three|four|five|six|seven|eight|nine|ten)";
    let distinct_count = Regex::new(&format!(
        r"(?i)(?:({NUMWORD})\s*(?:個|種類)\s*(?:以上|の)?\s*(?:異なる|distinct)|(?:at\s+least|more\s+than|no\s+less\s+than)\s+({NUMWORD})\s+distinct)",
    ))
    .unwrap();
    if let Some(c) = distinct_count.captures(work) {
        let raw = c.get(1).or_else(|| c.get(2)).unwrap().as_str();
        let n = raw.parse::<i128>().ok().or_else(|| {
            [
                ("one", 1),
                ("two", 2),
                ("three", 3),
                ("four", 4),
                ("five", 5),
                ("six", 6),
                ("seven", 7),
                ("eight", 8),
                ("nine", 9),
                ("ten", 10),
            ]
            .iter()
            .find(|(w, _)| *w == raw)
            .map(|(_, v)| *v)
        });
        let Some(n) = n else { return false };
        // Scope the count to the symbol family named after the marker
        // (`appear in C_1, ..., C_N` → `C`).
        let target = extract_distinct_target(work);
        constraints.push(Constraint::GlobalPredicate {
            predicate: PredicateKind::MinDistinctValues { count: int_expr(n) },
            target,
            args: Vec::new(),
            provenance: Some(cx.verified("predicate.min_distinct", Some(span))),
        });
        return true;
    }

    // Pairwise distinctness over a family:
    //   `A_i は相異なる` / `A_i, A_j は相異なる` / `The A_i are pairwise distinct`
    //   / `The values A_i are distinct` / `X_i != X_j` handled elsewhere.
    let pair_distinct = [
        ("相異なる", "ja"),
        ("互いに異なる", "ja"),
        ("pairwise distinct", "en"),
        ("all distinct", "en"),
        ("are distinct", "en"),
        ("is distinct", "en"),
    ];
    for (marker, _) in pair_distinct {
        if let Some(pos) = work.find(marker) {
            let subject = work[..pos].trim();
            let tail = work[pos + marker.len()..].trim();
            // Reject when the marker is part of a larger claim we cannot
            // scope (e.g. `distinct` inside `at least K distinct values`
            // already handled above, or prose about the answer).
            if tail.starts_with("値") || tail.starts_with("value") || tail.starts_with("values") {
                continue;
            }
            // Extract candidate symbol mentions from the subject region.
            let sym_re = Regex::new(r"\b([A-Z][A-Za-z0-9_]*(?:_\{?[A-Za-z0-9,]+\}?)?)").unwrap();
            let mut targets: Vec<String> = Vec::new();
            for c in sym_re.captures_iter(subject) {
                let t = c.get(1).unwrap().as_str().to_owned();
                if !matches!(
                    t.as_str(),
                    "The"
                        | "A"
                        | "An"
                        | "All"
                        | "Each"
                        | "For"
                        | "If"
                        | "In"
                        | "It"
                        | "Its"
                        | "No"
                        | "Not"
                        | "Of"
                        | "On"
                        | "Or"
                        | "Such"
                        | "That"
                        | "These"
                        | "They"
                        | "This"
                        | "To"
                        | "Was"
                        | "What"
                        | "When"
                        | "Where"
                        | "Which"
                        | "While"
                        | "With"
                        | "You"
                        | "Your"
                ) {
                    targets.push(t);
                }
            }
            if targets.is_empty() {
                // e.g. `値はすべて相異なる` — keep as unscoped distinct.
                constraints.push(Constraint::GlobalPredicate {
                    predicate: PredicateKind::Distinct,
                    target: None,
                    args: Vec::new(),
                    provenance: Some(cx.verified("predicate.distinct", Some(span))),
                });
                return true;
            }
            let target = targets.join(", ");
            constraints.push(Constraint::GlobalPredicate {
                predicate: PredicateKind::Distinct,
                target: Some(target),
                args: Vec::new(),
                provenance: Some(cx.verified("predicate.distinct", Some(span))),
            });
            return true;
        }
    }

    // Unique-solution declarations.
    //   `答えがちょうど 1 つに特定できる` / `The answer is uniquely determined`
    //   / `there is exactly one ...` / `unique` (as a noun claim about the answer).
    let unique_markers = [
        "ちょうど 1 つ",
        "ただ一つ",
        "一意に定ま",
        "unique",
        "uniquely determined",
        "exactly one",
    ];
    for m in unique_markers {
        if work.contains(m) {
            // Avoid matching `unique` used adjectivally on inputs
            // (`all values are unique` handled above as distinct only when
            // paired with pairwise markers — `unique` alone is ambiguous,
            // so require answer-context words for the bare `unique`).
            if m == "unique" {
                let lower = work.to_lowercase();
                if !(lower.contains("answer")
                    || lower.contains("solution")
                    || lower.contains("output")
                    || work.contains("答え")
                    || work.contains("解"))
                {
                    continue;
                }
            }
            constraints.push(Constraint::GlobalPredicate {
                predicate: PredicateKind::UniqueSolution,
                target: None,
                args: Vec::new(),
                provenance: Some(cx.verified("predicate.unique", Some(span))),
            });
            return true;
        }
    }

    // Choice input: queries carry a type discriminator (early check in
    // parse_constraint_fragment normally handles this first).
    if is_choice_input_decl(work) {
        constraints.push(Constraint::GlobalPredicate {
            predicate: PredicateKind::ChoiceInput,
            target: None,
            args: Vec::new(),
            provenance: Some(cx.verified("predicate.choice_input", Some(span))),
        });
        return true;
    }

    // Collinearity exclusion.
    //   `No two distinct stars are collinear` / `一直線上に並ぶことはない`
    //   / `3 点が一直線上に並ばない` / `not collinear` / `collinear でない`.
    let collinear = ["collinear", "一直線上に並", "同一直線上"];
    for m in collinear {
        if work.contains(m) {
            // Only when negated or quantifier-scoped (`no two`, `ない`,
            // `ず`, `cannot`, `never`, `does not`). Case-insensitive:
            // sentence-initial `No two ...` is the common EN form.
            let lower = work.to_lowercase();
            let negated = lower.contains("no ")
                || work.contains("ない")
                || work.contains("ず")
                || lower.contains("never")
                || lower.contains("cannot")
                || lower.contains("not ")
                || lower.contains("won't");
            if !negated {
                // Positive collinearity claims are rare and ambiguous —
                // leave uninterpreted rather than guess.
                continue;
            }
            constraints.push(Constraint::GlobalPredicate {
                predicate: PredicateKind::Custom {
                    name: "no_collinear".to_owned(),
                },
                target: None,
                args: Vec::new(),
                provenance: Some(cx.verified("predicate.no_collinear", Some(span))),
            });
            return true;
        }
    }

    // Tree-ness / connectivity of a given graph.
    //   `与えられるグラフは木である` / `The given graph is a tree`
    //   / `forms a tree` / `is a tree`.
    let tree_markers = ["は木", "木である", "木です", "a tree", "tree"];
    for m in tree_markers {
        if work.contains(m) {
            // `tree` alone is too generic in EN — require graph context.
            if m == "tree" || m == "a tree" {
                let lower = work.to_lowercase();
                if !(lower.contains("graph")
                    || lower.contains("edges")
                    || lower.contains("vertices")
                    || work.contains("グラフ")
                    || work.contains("頂点")
                    || work.contains("辺"))
                {
                    continue;
                }
            }
            let pred = if work.contains("連結")
                || work.to_lowercase().contains("connected")
                || work.contains("木")
            {
                PredicateKind::Tree
            } else {
                PredicateKind::Connected
            };
            constraints.push(Constraint::GlobalPredicate {
                predicate: pred,
                target: None,
                args: Vec::new(),
                provenance: Some(cx.verified("predicate.tree", Some(span))),
            });
            return true;
        }
    }

    false
}

// --- textual bounds -------------------------------------------------------------

/// Japanese/English bound phrasing that never produces symbolic operators:
/// `X は LO 以上 HI 以下`, `X は HI 未満`, `X is an integer between A and B`,
/// `X is at least A and at most B`, `X satisfies 1 <= X <= 100`-style
/// subject+`を満たす` tails. Converts to a comparison chain and delegates
/// to the comparison rules.
#[allow(clippy::too_many_lines)]
fn try_text_bounds(
    work: &str,
    idx_scope: Option<&IndexRange>,
    span: &SourceSpan,
    section: &str,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) -> bool {
    let mut text = work.trim().to_owned();
    // `between A and B, inclusive` — the inclusivity marker is not part
    // of the bound operand.
    for suf in [", inclusive", " inclusive", ",inclusive"] {
        if let Some(t) = text.strip_suffix(suf) {
            text = t.trim_end().to_owned();
        }
    }
    let text = text.trim();

    // EN `between A and B` → `A <= X <= B` requires knowing the subject;
    // handle `X is an integer between A and B` / `X is between A and B`.
    let between_re = Regex::new(
        r"^(.+?)\s+(?:is|are)\s+(?:(?:an?|the)\s+)?(?:integer|integers|number|numbers)?\s*(?:satisfying\s+|such\s+that\s+)?between\s+(.+?)\s+and\s+(.+?)\s*$",
    )
    .unwrap();
    if let Some(c) = between_re.captures(text) {
        let subject = c.get(1).unwrap().as_str().trim();
        let lo = c.get(2).unwrap().as_str().trim();
        let hi = c.get(3).unwrap().as_str().trim();
        let chain = format!("{lo} <= {subject} <= {hi}");
        return finish_bounds(&chain, idx_scope, span, section, cx, constraints);
    }

    // EN `at least A and at most B` / `no less than A and no more than B`.
    let atleast_re = Regex::new(
        r"^(.+?)\s+(?:is|are)\s+(?:at\s+least|no\s+less\s+than)\s+(.+?)\s+and\s+(?:at\s+most|no\s+more\s+than)\s+(.+?)\s*$",
    )
    .unwrap();
    if let Some(c) = atleast_re.captures(text) {
        let subject = c.get(1).unwrap().as_str().trim();
        let lo = c.get(2).unwrap().as_str().trim();
        let hi = c.get(3).unwrap().as_str().trim();
        let chain = format!("{lo} <= {subject} <= {hi}");
        return finish_bounds(&chain, idx_scope, span, section, cx, constraints);
    }

    // Japanese bound phrases. Normalize markers to comparison operators
    // on a synthesized chain, keeping the original span.
    //   `X は LO 以上 HI 以下` → `LO <= X <= HI`
    //   `X は LO 以上`         → `LO <= X`
    //   `X は HI 以下|未満|以内` → `X <=|< HI`
    //   `X は LO より大きい`    → `LO < X`
    //   `X は HI より小さい`    → `X < HI`
    //   `X は LO 以上 HI 以下を満たす` handled by caller stripping.
    let jp_re = Regex::new(r"^(.+?)\s*は\s*(.+)$").unwrap();
    if let Some(c) = jp_re.captures(text) {
        let subject = c.get(1).unwrap().as_str().trim();
        let mut rest = c.get(2).unwrap().as_str().trim().to_owned();
        // Strip trailing copula/qualifier phrases before marker matching.
        for suf in [
            "を満たす整数",
            "を満たす値",
            "を満たす",
            "となる",
            "である",
            "です",
            "の整数",
            "の値",
        ] {
            if let Some(r) = rest.strip_suffix(suf) {
                rest = r.trim_end().to_owned();
            }
        }
        while rest.ends_with(['。', '.']) {
            rest.pop();
        }
        let rest = rest.trim();
        // `N は 1 <= N <= 100` already symbolic → delegate directly.
        if rest.contains(['<', '>', '=']) {
            return finish_bounds(rest, idx_scope, span, section, cx, constraints);
        }
        // Two-sided: `LO 以上 HI 以下|未満|以内`.
        if let Some((lo, hi_part)) = rest.split_once("以上") {
            let hi = hi_part.trim();
            for (marker, op) in [
                ("以下", "<="),
                ("未満", "<"),
                ("以内", "<="),
                ("より小さい", "<"),
                ("より小さく", "<"),
            ] {
                if let Some(h) = hi.strip_suffix(marker) {
                    let h = h.trim();
                    if !h.is_empty() {
                        let chain = format!("{} <= {} {} {}", lo.trim(), subject, op, h);
                        return finish_bounds(&chain, idx_scope, span, section, cx, constraints);
                    }
                }
            }
        }
        // One-sided upper: `HI 以下|未満|以内|より小さい`.
        for (marker, op) in [
            ("以下", "<="),
            ("未満", "<"),
            ("以内", "<="),
            ("より小さい", "<"),
            ("より小さく", "<"),
            ("以下である", "<="),
        ] {
            if let Some(h) = rest.strip_suffix(marker) {
                let h = h.trim();
                if !h.is_empty() && !h.contains('は') {
                    let chain = format!("{subject} {op} {h}");
                    return finish_bounds(&chain, idx_scope, span, section, cx, constraints);
                }
            }
        }
        // One-sided lower: `LO 以上|より大きい|を超える`.
        for (marker, op) in [
            ("以上", ">="),
            ("より大きい", ">"),
            ("より大きく", ">"),
            ("を超える", ">"),
            ("を超え", ">"),
        ] {
            if let Some(lo) = rest.strip_suffix(marker) {
                let lo = lo.trim();
                if !lo.is_empty() && !lo.contains('は') {
                    let chain = format!("{lo} {op} {subject}");
                    return finish_bounds(&chain, idx_scope, span, section, cx, constraints);
                }
            }
        }
    }

    false
}

/// Runs the comparison pipeline on a synthesized chain.
fn finish_bounds(
    chain: &str,
    idx_scope: Option<&IndexRange>,
    span: &SourceSpan,
    section: &str,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) -> bool {
    if let Some(cmps) = split_comparisons(chain) {
        if try_bounds(&cmps, idx_scope, span, section, cx, constraints) {
            return true;
        }
        if try_compares(&cmps, span, cx, constraints) {
            return true;
        }
    }
    // Synthesized chain failed → report the ORIGINAL wording, not the
    // chain, so `unparsed` stays faithful to the statement.
    cx.record_unparsed(
        section,
        chain,
        span,
        UnparsedStage::Constraint,
        Some("textual bound shape recognized but operands not understood".to_owned()),
    );
    constraints.push(Constraint::Unknown {
        note: format!("unparsed constraint: {chain}"),
        evidence: vec![span.clone()],
        provenance: Some(cx.verified("constraint.unparsed", Some(span))),
    });
    true
}

// --- bounds / comparisons ---------------------------------------------------------

fn try_bounds(
    cmps: &[(String, String, String)],
    idx_scope: Option<&IndexRange>,
    span: &SourceSpan,
    section: &str,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) -> bool {
    // var-list middle: `l <= X, Y <= r`
    if cmps.len() == 2 {
        let (l0, op0, m) = &cmps[0];
        let (m2, op1, r) = &cmps[1];
        if m == m2 {
            let names: Vec<&str> = m.split(',').map(str::trim).collect();
            if names.iter().all(|n| is_constraint_var(n)) {
                for n in names {
                    emit_bound(
                        n,
                        l0,
                        op0,
                        r,
                        op1,
                        idx_scope,
                        span,
                        section,
                        cx,
                        constraints,
                    );
                }
                return true;
            }
        }
    }

    if cmps.len() == 1 {
        let (a, op, b) = &cmps[0];
        if is_ident(a) && is_ident(b) {
            push_compare(a, op, b, idx_scope, span, cx, constraints);
            return true;
        }
        let a_ident = is_constraint_var(a);
        let b_ident = is_constraint_var(b);
        match (a_ident, b_ident) {
            (true, false) => {
                emit_two_part(a, op, b, true, idx_scope, span, section, cx, constraints);
                return true;
            }
            (false, true) => {
                emit_two_part(b, op, a, false, idx_scope, span, section, cx, constraints);
                return true;
            }
            _ => {}
        }
        return false;
    }

    // 3+ chains are handled by try_compares (faithful pairwise triples).
    false
}

/// Generic pairwise comparisons (tuples, expr-var, var-var).
fn try_compares(
    cmps: &[(String, String, String)],
    span: &SourceSpan,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) -> bool {
    let mut all_ok = true;
    let mut emitted = Vec::new();
    for (a, op, b) in cmps {
        let (Some(lhs), Some(rhs), Some(op)) = (parse_expr(a), parse_expr(b), rel_op(op)) else {
            all_ok = false;
            break;
        };
        emitted.push(Constraint::Compare {
            lhs,
            op,
            rhs,
            provenance: Some(cx.verified("compare.pair", Some(span))),
        });
    }
    if !all_ok || emitted.is_empty() {
        return false;
    }
    if emitted.len() == 1 {
        constraints.push(emitted.pop().unwrap());
    } else {
        let prov = cx.verified("compare.chain", Some(span));
        constraints.push(Constraint::And {
            items: emitted,
            provenance: Some(prov),
        });
    }
    true
}

fn push_compare(
    a: &str,
    op: &str,
    b: &str,
    scope: Option<&IndexRange>,
    span: &SourceSpan,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) {
    let Some(op) = rel_op(op) else { return };
    let cmp = Constraint::Compare {
        lhs: Expr::Var(VarRef {
            base: a.to_owned(),
            indices: vec![],
        }),
        op,
        rhs: Expr::Var(VarRef {
            base: b.to_owned(),
            indices: vec![],
        }),
        provenance: Some(cx.verified("compare.varvar", Some(span))),
    };
    push_maybe_forall(cmp, scope, span, cx, constraints);
}

fn push_maybe_forall(
    cmp: Constraint,
    scope: Option<&IndexRange>,
    span: &SourceSpan,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) {
    match scope {
        Some(r) => constraints.push(Constraint::ForAll {
            binders: vec![r.clone()],
            predicate: Box::new(cmp),
            provenance: Some(cx.verified("forall.scope", Some(span))),
        }),
        None => constraints.push(cmp),
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_bound(
    var: &str,
    low_text: &str,
    op_low: &str,
    high_text: &str,
    op_high: &str,
    scope: Option<&IndexRange>,
    span: &SourceSpan,
    section: &str,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) {
    let (lo, lo_strict, hi, hi_strict) = match (op_low, op_high) {
        ("<=", "<=") => (low_text, false, high_text, false),
        ("<=", "<") => (low_text, false, high_text, true),
        ("<", "<=") => (low_text, true, high_text, false),
        ("<", "<") => (low_text, true, high_text, true),
        (">=", ">=") => (high_text, false, low_text, false),
        (">=", ">") => (high_text, false, low_text, true),
        (">", ">=") => (high_text, true, low_text, false),
        (">", ">") => (high_text, true, low_text, true),
        _ => {
            constraints.push(Constraint::Unknown {
                note: format!("bound with mixed ops on {var}"),
                evidence: vec![span.clone()],
                provenance: Some(cx.verified("bound.mixedops", Some(span))),
            });
            cx.record_unparsed(
                section,
                &format!("{var}: {low_text}{op_low}..{op_high}{high_text}"),
                span,
                UnparsedStage::Constraint,
                Some("mixed comparison operators".to_owned()),
            );
            return;
        }
    };
    push_bound_parts(
        var,
        lo,
        lo_strict,
        hi,
        hi_strict,
        scope,
        span,
        section,
        cx,
        constraints,
    );
}

#[allow(clippy::too_many_arguments)]
fn push_bound_parts(
    var: &str,
    lo: &str,
    lo_strict: bool,
    hi: &str,
    hi_strict: bool,
    scope: Option<&IndexRange>,
    span: &SourceSpan,
    section: &str,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) {
    let Some(var_e) = var_expr(var) else {
        constraints.push(Constraint::Unknown {
            note: format!("bound var not understood: {var}"),
            evidence: vec![span.clone()],
            provenance: Some(cx.verified("bound.var", Some(span))),
        });
        cx.record_unparsed(
            section,
            &format!("{var} in [{lo}, {hi}]"),
            span,
            UnparsedStage::Constraint,
            Some("bound variable not understood".to_owned()),
        );
        return;
    };
    let (Some(lo_e), Some(hi_e)) = (parse_expr(lo), parse_expr(hi)) else {
        constraints.push(Constraint::Unknown {
            note: format!("bound expr not understood: {var} in [{lo}, {hi}]"),
            evidence: vec![span.clone()],
            provenance: Some(cx.assumed(
                "bound.expr_parse",
                Some(span),
                "expr_parse",
                &format!("lo={lo} hi={hi}"),
            )),
        });
        cx.record_unparsed(
            section,
            &format!("{var} in [{lo}, {hi}]"),
            span,
            UnparsedStage::Constraint,
            Some("bound expression not understood".to_owned()),
        );
        return;
    };

    let mut items = vec![
        Constraint::Compare {
            lhs: lo_e,
            op: if lo_strict { RelOp::Lt } else { RelOp::Le },
            rhs: var_e.clone(),
            provenance: Some(cx.verified("bound.lo", Some(span))),
        },
        Constraint::Compare {
            lhs: var_e,
            op: if hi_strict { RelOp::Lt } else { RelOp::Le },
            rhs: hi_e,
            provenance: Some(cx.verified("bound.hi", Some(span))),
        },
    ];
    let body = if items.len() == 1 {
        items.pop().unwrap()
    } else {
        Constraint::And {
            items,
            provenance: Some(cx.verified("bound.and", Some(span))),
        }
    };
    push_maybe_forall(body, scope, span, cx, constraints);
}

/// `X OP expr` / `expr OP X` single comparisons.
#[allow(clippy::too_many_arguments)]
fn emit_two_part(
    var: &str,
    op: &str,
    expr_text: &str,
    var_is_left: bool,
    scope: Option<&IndexRange>,
    span: &SourceSpan,
    section: &str,
    cx: &mut ExtractCtx,
    constraints: &mut Vec<Constraint>,
) {
    let Some(var_e) = var_expr(var) else {
        constraints.push(Constraint::Unknown {
            note: format!("two-part var not understood: {var}"),
            evidence: vec![span.clone()],
            provenance: Some(cx.verified("twopart.var", Some(span))),
        });
        return;
    };
    let Some(e) = parse_expr(expr_text) else {
        constraints.push(Constraint::Unknown {
            note: format!("two-part expr not understood: {var} {op} {expr_text}"),
            evidence: vec![span.clone()],
            provenance: Some(cx.assumed("twopart.expr", Some(span), "expr_parse", expr_text)),
        });
        cx.record_unparsed(
            section,
            &format!("{var} {op} {expr_text}"),
            span,
            UnparsedStage::Constraint,
            Some("comparison expression not understood".to_owned()),
        );
        return;
    };
    let Some(op) = rel_op(op) else { return };
    let (lhs, rhs) = if var_is_left { (var_e, e) } else { (e, var_e) };
    let cmp = Constraint::Compare {
        lhs,
        op,
        rhs,
        provenance: Some(cx.verified("bound.part", Some(span))),
    };
    push_maybe_forall(cmp, scope, span, cx, constraints);
}

/// `X_i`/`X_{i,j}`/`N` → `Expr::Var` with parsed indices.
fn var_expr(var: &str) -> Option<Expr> {
    let (base, idx) = base_name(var);
    if !is_ident(&base) {
        return None;
    }
    let indices = match idx {
        Some(i) => {
            let parts: Vec<&str> = i.split(',').map(str::trim).collect();
            let mut out = Vec::new();
            for p in parts {
                out.push(parse_expr(p)?);
            }
            out
        }
        None => Vec::new(),
    };
    Some(Expr::Var(VarRef { base, indices }))
}

// --- post-processing -------------------------------------------------------------

fn resolve_string_types(symbols: &mut [Symbol], string_vars: &BTreeSet<String>) {
    for s in symbols {
        let (base, _) = base_name(&s.display);
        if string_vars.contains(&base) || string_vars.contains(&s.display) {
            s.ty = SymbolType::String {
                len: None,
                alphabet: None,
            };
        }
    }
}

/// Rewrites `Abs(Var)` over string-typed vars into `Len(.., UnicodeScalar)`
/// anywhere inside constraint expressions (`|S_i|` is length, never
/// absolute value, once `S` is declared a string).
fn rewrite_abs_to_len(constraints: &mut [Constraint], string_vars: &BTreeSet<String>) {
    fn is_string_var(e: &Expr, string_vars: &BTreeSet<String>) -> bool {
        if let Expr::Var(v) = e {
            if v.indices.is_empty() {
                return string_vars.contains(&v.base);
            }
            let disp = v.display();
            let (base, _) = base_name(&disp);
            return string_vars.contains(&base);
        }
        false
    }
    fn rexpr(e: &mut Expr, string_vars: &BTreeSet<String>) {
        // Rewrite this node first, then recurse into children.
        if let Expr::Abs(inner) = e {
            if is_string_var(inner, string_vars) {
                *e = Expr::Len {
                    value: inner.clone(),
                    unit: LengthUnit::UnicodeScalar,
                };
                return;
            }
        }
        match e {
            Expr::Neg(x) | Expr::Abs(x) | Expr::Len { value: x, .. } => rexpr(x, string_vars),
            Expr::Add(xs)
            | Expr::Mul(xs)
            | Expr::Min(xs)
            | Expr::Max(xs)
            | Expr::Set(xs)
            | Expr::Tuple(xs) => {
                for x in xs {
                    rexpr(x, string_vars);
                }
            }
            Expr::Div { lhs, rhs } | Expr::Pow { lhs, rhs } => {
                rexpr(lhs, string_vars);
                rexpr(rhs, string_vars);
            }
            Expr::Sum { lo, hi, body, .. } | Expr::Prod { lo, hi, body, .. } => {
                rexpr(lo, string_vars);
                rexpr(hi, string_vars);
                rexpr(body, string_vars);
            }
            Expr::Int(_) | Expr::Var(_) => {}
        }
    }
    fn rargs(args: &mut [Expr], string_vars: &BTreeSet<String>) {
        for a in args {
            rexpr(a, string_vars);
        }
    }
    fn walk(c: &mut Constraint, string_vars: &BTreeSet<String>) {
        match c {
            Constraint::Compare { lhs, rhs, .. } => {
                rexpr(lhs, string_vars);
                rexpr(rhs, string_vars);
            }
            Constraint::And { items, .. } | Constraint::Or { items, .. } => {
                for i in items {
                    walk(i, string_vars);
                }
            }
            Constraint::Implies {
                antecedent,
                consequent,
                ..
            } => {
                walk(antecedent, string_vars);
                walk(consequent, string_vars);
            }
            Constraint::ForAll { predicate, .. } => walk(predicate, string_vars),
            Constraint::Domain { values, .. } => rargs(values, string_vars),
            Constraint::GlobalPredicate { args, .. } => rargs(args, string_vars),
            Constraint::Unknown { .. } => {}
        }
    }
    for c in constraints {
        walk(c, string_vars);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atcoder::parse_task_html;
    use crate::spec::{Constraint, PredicateKind};

    fn spec_for(ja_constraints: &str, en_constraints: &str) -> ProblemSpec {
        let html = format!(
            r#"<!doctype html><html><body><div id="task-statement">
<span class="lang"><span class="lang-ja">
<section><h3>問題文</h3><p>問題。</p></section>
<section><h3>制約</h3>{ja_constraints}</section>
<section><h3>入力</h3><pre>N</pre></section>
</span><span class="lang-en">
<section><h3>Problem Statement</h3><p>Problem.</p></section>
<section><h3>Constraints</h3>{en_constraints}</section>
<section><h3>Input</h3><pre>N</pre></section>
</span></span></div>
<p>Time Limit: 2 sec / Memory Limit: 1024 MB</p></body></html>"#
        );
        let (doc, limits) = parse_task_html("abc000_b", &html, "test");
        extract_spec(&doc, "ja", &limits)
    }

    #[test]
    fn extracts_numeric_bounds() {
        let spec = spec_for(
            r"<p>1 \le N \le 100</p><p>1 \le A_i \le 10^9</p>",
            r"<p>1 \le N \le 100</p>",
        );
        assert!(spec.is_complete(), "unparsed: {:?}", spec.unparsed);
        // Every emitted fact carries provenance with a source span.
        assert!(spec.constraints.iter().all(|c| c.provenance().is_some()));
    }

    #[test]
    fn extracts_implies_and_parity() {
        let spec = spec_for(
            r"<p>i \ne j ならば S_i \ne S_j</p><p>X_i は偶数</p>",
            "<p>constraints</p>",
        );
        assert!(
            spec.constraints
                .iter()
                .any(|c| matches!(c, Constraint::Implies { .. }))
        );
        assert!(spec.constraints.iter().any(|c| matches!(
            c,
            Constraint::GlobalPredicate {
                predicate: PredicateKind::Even,
                ..
            }
        )));
    }

    #[test]
    fn extracts_string_declaration() {
        let spec = spec_for(
            r"<p>S_i,T_j は英小文字からなる文字列</p><p>1 \le |S_i| \le 10</p>",
            "<p>constraints</p>",
        );
        assert!(spec.constraints.iter().any(|c| matches!(
            c,
            Constraint::GlobalPredicate {
                predicate: PredicateKind::Custom { .. },
                ..
            }
        )));
        // `|S_i|` must be Len, not Abs — string length semantics.
        let has_len = spec
            .constraints
            .iter()
            .any(|c| format!("{c:?}").contains("Len {"));
        assert!(has_len, "expected Len expr in constraints");
    }

    #[test]
    fn uninterpreted_lines_fall_back_to_unparsed() {
        let spec = spec_for(
            "<p>この行はどの規則にも合致しない未知の制約である</p>",
            "<p>constraints</p>",
        );
        assert!(!spec.is_complete());
        assert!(spec.unparsed.iter().any(|u| u.text.contains("未知の制約")));
    }

    #[test]
    fn prose_facts_are_assumed_not_verified() {
        // A structural fact stated in the problem prose (not 制約) is
        // emitted with Assumed provenance.
        let html = r#"<!doctype html><html><body><div id="task-statement">
<span class="lang"><span class="lang-ja">
<section><h3>問題文</h3><p>与えられるグラフは木である。</p></section>
<section><h3>制約</h3><p>1 \le N \le 100</p></section>
<section><h3>入力</h3><pre>N</pre></section>
</span></span></div></body></html>"#;
        let (doc, limits) = parse_task_html("abc000_b", html, "test");
        let spec = extract_spec(&doc, "ja", &limits);
        let tree = spec.constraints.iter().find(|c| {
            matches!(
                c,
                Constraint::GlobalPredicate {
                    predicate: PredicateKind::Tree,
                    ..
                }
            )
        });
        let Some(tree) = tree else {
            panic!("expected Tree predicate");
        };
        assert_eq!(tree.assumed_count(), 1);
    }
}
