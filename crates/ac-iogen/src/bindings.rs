//! Problem Spec schema → Rust binding lowering.
//!
//! Two lowering paths share one supported fragment:
//!
//! - **Token path** ([`lower_token_schema`]): used by `token`, `scanner`,
//!   and `proconio` styles. [`Schema::Line`] nodes are transparent —
//!   whitespace-token readers consume the same logical token stream —
//!   and every schema node lowers to named [`Binding`]s whose `init` is a
//!   Rust expression producing the value.
//! - **Line path** ([`lower_line_schema`]): used by the `line` style.
//!   Every schema node is read as physical lines via `read_vi()` /
//!   `read_s()` and lowers to statement strings.
//!
//! Symbols referenced by any [`Schema::Repeat`] `count` expression bind
//! as `usize`; other integer symbols bind as `i64`. This mirrors the E5
//! spike convention (`n`, `m`, `h`, `w` are counts) and keeps `(0..n)`
//! ranges and proconio `[T; n]` sizes well-typed. A symbol used both as a
//! count and as signed data is a known limitation of the fragment.

use std::collections::{HashMap, HashSet};

use ac_spec::{Expr, ProblemSpec, Schema, Symbol, SymbolId, SymbolType, VarRef};

use crate::generate::GenerateError;
use crate::style::IoStyle;

/// Rust type of a lowered binding. `Vec` keeps its count expression so
/// the proconio path can render `[elem; count]` array syntax.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RustTy {
    /// `i64` — ordinary integer symbol.
    Int,
    /// `usize` — symbol referenced by a repeat count.
    Usize,
    /// `String` — string symbol.
    Str,
    /// `Vec<elem>` read `count` times.
    Vec {
        /// Element type.
        elem: Box<Self>,
        /// Count expression rendered as Rust (usize-typed variables).
        count: String,
    },
    /// Fixed tuple `(T1, T2, ...)`.
    Tuple(Vec<Self>),
}

impl RustTy {
    /// Standard-library rendering (`i64`, `Vec<i64>`, `(i64, i64)`).
    #[must_use]
    pub(crate) fn std(&self) -> String {
        match self {
            Self::Int => "i64".to_owned(),
            Self::Usize => "usize".to_owned(),
            Self::Str => "String".to_owned(),
            Self::Vec { elem, .. } => format!("Vec<{}>", elem.std()),
            Self::Tuple(fields) => {
                let inner = fields.iter().map(Self::std).collect::<Vec<_>>().join(", ");
                format!("({inner})")
            }
        }
    }

    /// proconio `input!` rendering (`i64`, `[i64; n]`, `(i64, i64)`).
    #[must_use]
    pub(crate) fn proconio(&self) -> String {
        match self {
            Self::Int => "i64".to_owned(),
            Self::Usize => "usize".to_owned(),
            Self::Str => "String".to_owned(),
            Self::Vec { elem, count } => format!("[{}; {count}]", elem.proconio()),
            Self::Tuple(fields) => {
                let inner = fields
                    .iter()
                    .map(Self::proconio)
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("({inner})")
            }
        }
    }
}

/// One named input binding on the token path.
#[derive(Debug)]
pub(crate) struct Binding {
    /// Rust identifier, unique within the skeleton.
    pub(crate) name: String,
    /// Binding type.
    pub(crate) ty: RustTy,
    /// Rust expression producing the value. Unused by the proconio path,
    /// which declares bindings inside `input!` instead.
    pub(crate) init: String,
}

/// Shared lowering state: an owned copy of the spec's symbol table,
/// count-marked symbols, and the used-identifier set that keeps
/// generated names unique and ordered.
pub(crate) struct Ctx {
    /// Spec symbols, indexed by [`Ctx::by_id`].
    symbols: Vec<Symbol>,
    by_id: HashMap<SymbolId, usize>,
    by_display: HashMap<String, usize>,
    /// Symbols referenced by repeat counts; they bind as `usize`.
    usize_symbols: HashSet<SymbolId>,
    /// Identifier assigned to each emitted scalar binding; doubles as
    /// the set of symbols count expressions may reference (they must be
    /// bound earlier in consumption order).
    idents: HashMap<SymbolId, String>,
    used_names: HashSet<String>,
    /// Counter for `read_vi` temporaries on the line path.
    line_tmp: usize,
}

impl Ctx {
    fn new(spec: &ProblemSpec) -> Self {
        let mut by_id = HashMap::new();
        let mut by_display = HashMap::new();
        for (i, s) in spec.symbols.iter().enumerate() {
            by_id.insert(s.id.clone(), i);
            by_display.entry(s.display.clone()).or_insert(i);
        }
        let mut usize_symbols = HashSet::new();
        collect_count_vars(&spec.input, &by_display, &mut usize_symbols, &spec.symbols);
        Self {
            symbols: spec.symbols.clone(),
            by_id,
            by_display,
            usize_symbols,
            idents: HashMap::new(),
            used_names: HashSet::new(),
            line_tmp: 0,
        }
    }

    /// Assigns (or returns) the unique identifier for the symbol at
    /// `idx`.
    fn ident_for(&mut self, idx: usize) -> String {
        let id = self.symbols[idx].id.clone();
        if let Some(ident) = self.idents.get(&id) {
            return ident.clone();
        }
        let base = sanitize_ident(&self.symbols[idx].display);
        let ident = self.fresh_name(&base);
        self.idents.insert(id, ident.clone());
        ident
    }

    /// Index of `id` in [`Ctx::symbols`].
    fn index_of(&self, id: &SymbolId) -> Result<usize, GenerateError> {
        self.by_id
            .get(id)
            .copied()
            .ok_or_else(|| GenerateError::UnknownSymbol(id.clone()))
    }

    /// Deduplicated identifier for a non-symbol binding (repeat vecs).
    fn vec_ident(&mut self, symbol_idxs: &[usize]) -> String {
        let mut bases: Vec<String> = Vec::new();
        for &i in symbol_idxs {
            let base = self.symbols[i].display.split('_').next().unwrap_or("");
            let base = sanitize_ident(base);
            if !base.is_empty() && !bases.contains(&base) {
                bases.push(base);
            }
        }
        let joined = if bases.is_empty() {
            "values".to_owned()
        } else {
            bases.join("_")
        };
        self.fresh_name(&joined)
    }

    /// `base` made unique against `used_names` (and keyword-safe).
    fn fresh_name(&mut self, base: &str) -> String {
        let mut base = base.to_owned();
        if is_rust_keyword(&base) {
            base.push('_');
        }
        let mut candidate = base.clone();
        let mut n = 2;
        while self.used_names.contains(&candidate) {
            candidate = format!("{base}_{n}");
            n += 1;
        }
        self.used_names.insert(candidate.clone());
        candidate
    }

    /// Fresh temporary name for a `read_vi()` row.
    fn line_tmp_name(&mut self) -> String {
        let name = format!("__ac_line_{}", self.line_tmp);
        self.line_tmp += 1;
        name
    }

    /// Rust type for the symbol at `idx` (`usize` when
    /// count-referenced).
    fn scalar_ty(&self, idx: usize) -> Result<RustTy, GenerateError> {
        let symbol = &self.symbols[idx];
        match symbol.ty {
            SymbolType::Int => Ok(if self.usize_symbols.contains(&symbol.id) {
                RustTy::Usize
            } else {
                RustTy::Int
            }),
            SymbolType::String { .. } => Ok(RustTy::Str),
            SymbolType::Unknown => {
                Err(GenerateError::UnsupportedSymbolType(symbol.display.clone()))
            }
        }
    }

    /// Render a count expression as a `usize` Rust expression. Only
    /// integer literals, previously bound variables, and `+ - * /`
    /// unary/binary arithmetic are supported; anything else is refused
    /// rather than guessed.
    ///
    /// Expressions that can go negative — or use `abs`, which unsigned
    /// integers do not have — are evaluated in `i128` and converted via
    /// `usize::try_from`, so the result always compiles in the `usize`
    /// contexts counts occupy (`0..n` ranges, `assert_eq!` on `len()`,
    /// proconio `[T; n]` sizes).
    fn count_expr(&self, expr: &Expr) -> Result<String, GenerateError> {
        if count_expr_is_usize_safe(expr) {
            self.count_expr_usize(expr)
        } else {
            Ok(format!(
                "usize::try_from({}).expect(\"repeat count must be non-negative\")",
                self.count_expr_i128(expr)?
            ))
        }
    }

    /// `usize`-domain rendering for count expressions that cannot go
    /// negative (see [`count_expr_is_usize_safe`]).
    fn count_expr_usize(&self, expr: &Expr) -> Result<String, GenerateError> {
        match expr {
            Expr::Int(i) => Ok(i.as_str().to_owned()),
            Expr::Var(v) => self.count_var(v),
            Expr::Neg(e) => Ok(format!("-({})", self.count_expr_usize(e)?)),
            Expr::Abs(e) => Ok(format!("({}).abs()", self.count_expr_usize(e)?)),
            Expr::Add(xs) => {
                let parts = xs
                    .iter()
                    .map(|x| self.count_expr_usize(x))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(format!("({})", parts.join(" + ")))
            }
            Expr::Mul(xs) => {
                let parts = xs
                    .iter()
                    .map(|x| self.count_expr_usize(x))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(format!("({})", parts.join(" * ")))
            }
            Expr::Div { lhs, rhs } => Ok(format!(
                "({} / {})",
                self.count_expr_usize(lhs)?,
                self.count_expr_usize(rhs)?
            )),
            _ => Err(GenerateError::UnsupportedExpr(format!("{expr:?}"))),
        }
    }

    /// `i128`-domain rendering: literals are suffixed `i128` and
    /// variables cast with `as i128`, so negative intermediate values
    /// stay well-typed. The caller converts back via `usize::try_from`.
    fn count_expr_i128(&self, expr: &Expr) -> Result<String, GenerateError> {
        match expr {
            Expr::Int(i) => Ok(format!("{}i128", i.as_str())),
            Expr::Var(v) => Ok(format!("({} as i128)", self.count_var(v)?)),
            Expr::Neg(e) => Ok(format!("-({})", self.count_expr_i128(e)?)),
            Expr::Abs(e) => Ok(format!("({}).abs()", self.count_expr_i128(e)?)),
            Expr::Add(xs) => {
                let parts = xs
                    .iter()
                    .map(|x| self.count_expr_i128(x))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(format!("({})", parts.join(" + ")))
            }
            Expr::Mul(xs) => {
                let parts = xs
                    .iter()
                    .map(|x| self.count_expr_i128(x))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(format!("({})", parts.join(" * ")))
            }
            Expr::Div { lhs, rhs } => Ok(format!(
                "({} / {})",
                self.count_expr_i128(lhs)?,
                self.count_expr_i128(rhs)?
            )),
            _ => Err(GenerateError::UnsupportedExpr(format!("{expr:?}"))),
        }
    }

    fn count_var(&self, var: &VarRef) -> Result<String, GenerateError> {
        if !var.indices.is_empty() {
            return Err(GenerateError::UnsupportedExpr(format!(
                "indexed count variable {}",
                var.display()
            )));
        }
        let idx = self
            .by_display
            .get(&var.base)
            .copied()
            .ok_or_else(|| GenerateError::UnboundCountVar(var.base.clone()))?;
        let id = &self.symbols[idx].id;
        let ident = self
            .idents
            .get(id)
            .ok_or_else(|| GenerateError::UnboundCountVar(var.base.clone()))?;
        Ok(ident.clone())
    }
}

fn is_rust_keyword(ident: &str) -> bool {
    matches!(
        ident,
        "as" | "break"
            | "const"
            | "continue"
            | "crate"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "fn"
            | "for"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "Self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "type"
            | "unsafe"
            | "use"
            | "where"
            | "while"
    )
}

/// `A_i` → `a_i`, `N` → `n`.
fn sanitize_ident(display: &str) -> String {
    let mut out = String::new();
    let mut last_us = false;
    for c in display.chars() {
        if c.is_ascii_alphanumeric() {
            out.extend(c.to_lowercase());
            last_us = false;
        } else if !last_us {
            out.push('_');
            last_us = true;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "sym".to_owned()
    } else if trimmed.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("v_{trimmed}")
    } else {
        trimmed.to_owned()
    }
}

/// Symbol-table indices under `schema`, in consumption order (`Line`
/// transparent). Used to name repeat bindings after their field bases.
fn scalar_symbol_idxs(
    schema: &Schema,
    ctx: &Ctx,
    out: &mut Vec<usize>,
) -> Result<(), GenerateError> {
    match schema {
        Schema::Scalar { symbol, .. } => out.push(ctx.index_of(symbol)?),
        Schema::Sequence { items, .. } | Schema::Record { fields: items, .. } => {
            for item in items {
                scalar_symbol_idxs(item, ctx, out)?;
            }
        }
        Schema::Repeat { body, .. } | Schema::Line { body, .. } | Schema::UntilEof { body, .. } => {
            scalar_symbol_idxs(body, ctx, out)?;
        }
        Schema::Choice { arms, .. } => {
            for arm in arms {
                scalar_symbol_idxs(&arm.body, ctx, out)?;
            }
        }
        Schema::RepeatUntil {
            test_read, body, ..
        } => {
            scalar_symbol_idxs(test_read, ctx, out)?;
            scalar_symbol_idxs(body, ctx, out)?;
        }
        Schema::Unknown { .. } => {}
    }
    Ok(())
}

/// Collects symbol ids referenced by repeat `count` expressions into
/// `out`, resolved through `by_display` (display name → symbol index).
fn collect_count_vars(
    schema: &Schema,
    by_display: &HashMap<String, usize>,
    out: &mut HashSet<SymbolId>,
    symbols: &[Symbol],
) {
    match schema {
        Schema::Sequence { items, .. } | Schema::Record { fields: items, .. } => {
            for item in items {
                collect_count_vars(item, by_display, out, symbols);
            }
        }
        Schema::Repeat { count, body, .. } => {
            mark_count_vars(count, by_display, out, symbols);
            collect_count_vars(body, by_display, out, symbols);
        }
        Schema::Line { body, .. } | Schema::UntilEof { body, .. } => {
            collect_count_vars(body, by_display, out, symbols);
        }
        Schema::RepeatUntil {
            test_read, body, ..
        } => {
            collect_count_vars(test_read, by_display, out, symbols);
            collect_count_vars(body, by_display, out, symbols);
        }
        Schema::Choice { arms, .. } => {
            for arm in arms {
                collect_count_vars(&arm.body, by_display, out, symbols);
            }
        }
        _ => {}
    }
}

/// Marks every symbol referenced by `expr` as count-used.
fn mark_count_vars(
    expr: &Expr,
    by_display: &HashMap<String, usize>,
    out: &mut HashSet<SymbolId>,
    symbols: &[Symbol],
) {
    let mut displays = Vec::new();
    expr_var_displays(expr, &mut displays);
    for d in displays {
        if let Some(&i) = by_display.get(&d) {
            out.insert(symbols[i].id.clone());
        }
    }
}

/// Appends every free variable display name in `expr` to `out`.
fn expr_var_displays(expr: &Expr, out: &mut Vec<String>) {
    match expr {
        Expr::Var(v) => {
            if v.indices.is_empty() {
                out.push(v.base.clone());
            }
        }
        Expr::Int(_) => {}
        Expr::Neg(e) | Expr::Abs(e) => expr_var_displays(e, out),
        Expr::Add(xs)
        | Expr::Mul(xs)
        | Expr::Set(xs)
        | Expr::Tuple(xs)
        | Expr::Min(xs)
        | Expr::Max(xs) => {
            for x in xs {
                expr_var_displays(x, out);
            }
        }
        Expr::Div { lhs, rhs } | Expr::Pow { lhs, rhs } => {
            expr_var_displays(lhs, out);
            expr_var_displays(rhs, out);
        }
        Expr::Sum { lo, hi, body, .. } | Expr::Prod { lo, hi, body, .. } => {
            expr_var_displays(lo, out);
            expr_var_displays(hi, out);
            expr_var_displays(body, out);
        }
        Expr::Len { value, .. } => expr_var_displays(value, out),
    }
}

/// Whether `expr` can be rendered directly in a `usize` context:
/// non-negative literals that fit `usize`, no negation, and no `abs`
/// (unsigned integers have no `abs` method). Anything else must go
/// through the `i128` rendering plus `usize::try_from` conversion.
fn count_expr_is_usize_safe(expr: &Expr) -> bool {
    match expr {
        Expr::Int(i) => {
            let s = i.as_str();
            !s.starts_with('-') && s.parse::<u128>().is_ok_and(|v| v <= usize::MAX as u128)
        }
        Expr::Var(_) => true,
        Expr::Add(xs) | Expr::Mul(xs) => xs.iter().all(count_expr_is_usize_safe),
        Expr::Div { lhs, rhs } => count_expr_is_usize_safe(lhs) && count_expr_is_usize_safe(rhs),
        // `Neg`, `Abs`, and every unsupported node take the `i128`
        // path (or are refused there).
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Token path (token / scanner / proconio styles)
// ---------------------------------------------------------------------------

/// Lowers `schema` to ordered [`Binding`]s for whitespace-token styles.
/// `init` expressions use `read()` for `token`/`proconio` (the latter
/// discards `init`) and `sc.next()` for `scanner`.
pub(crate) fn lower_token_schema(
    schema: &Schema,
    spec: &ProblemSpec,
    style: IoStyle,
) -> Result<Vec<Binding>, GenerateError> {
    let mut ctx = Ctx::new(spec);
    let read = if style == IoStyle::Scanner {
        "sc.next()"
    } else {
        "read()"
    };
    let mut out = Vec::new();
    token_node(schema, &mut ctx, read, &mut out)?;
    Ok(out)
}

fn token_node(
    schema: &Schema,
    ctx: &mut Ctx,
    read: &str,
    out: &mut Vec<Binding>,
) -> Result<(), GenerateError> {
    match schema {
        Schema::Scalar {
            symbol, encoding, ..
        } => {
            check_token_encoding(*encoding)?;
            let idx = ctx.index_of(symbol)?;
            let ty = ctx.scalar_ty(idx)?;
            let name = ctx.ident_for(idx);
            out.push(Binding {
                name,
                ty,
                init: read.to_owned(),
            });
        }
        Schema::Sequence { items, .. } | Schema::Record { fields: items, .. } => {
            for item in items {
                token_node(item, ctx, read, out)?;
            }
        }
        Schema::Line { body, .. } => token_node(body, ctx, read, out)?,
        Schema::Repeat { count, body, .. } => {
            let count_src = ctx.count_expr(count)?;
            let (elem_init, elem_ty) = token_elem(body, ctx, read)?;
            let mut syms = Vec::new();
            scalar_symbol_idxs(body, ctx, &mut syms)?;
            let name = ctx.vec_ident(&syms);
            out.push(Binding {
                name,
                ty: RustTy::Vec {
                    elem: Box::new(elem_ty),
                    count: count_src.clone(),
                },
                init: format!("(0..{count_src}).map(|_| {elem_init}).collect()"),
            });
        }
        Schema::Choice { .. } => return Err(GenerateError::UnsupportedNode("choice")),
        Schema::UntilEof { .. } => return Err(GenerateError::UnsupportedNode("until_eof")),
        Schema::RepeatUntil { .. } => {
            return Err(GenerateError::UnsupportedNode("repeat_until"));
        }
        Schema::Unknown { .. } => return Err(GenerateError::UnsupportedNode("unknown")),
    }
    Ok(())
}

/// Encodings a whitespace-token reader can consume. `Line`/`String`
/// tokens may contain whitespace and are refused here; the `line` style
/// owns them.
fn check_token_encoding(encoding: ac_spec::Encoding) -> Result<(), GenerateError> {
    match encoding {
        ac_spec::Encoding::Integer | ac_spec::Encoding::Whitespace => Ok(()),
        other => Err(GenerateError::UnsupportedEncoding(format!("{other:?}"))),
    }
}

/// Expression + type for one repetition element on the token path.
fn token_elem(
    schema: &Schema,
    ctx: &mut Ctx,
    read: &str,
) -> Result<(String, RustTy), GenerateError> {
    match schema {
        Schema::Scalar {
            symbol, encoding, ..
        } => {
            check_token_encoding(*encoding)?;
            let idx = ctx.index_of(symbol)?;
            Ok((read.to_owned(), ctx.scalar_ty(idx)?))
        }
        Schema::Line { body, .. } => token_elem(body, ctx, read),
        Schema::Record { fields, .. } | Schema::Sequence { items: fields, .. } => {
            if fields.len() == 1 {
                return token_elem(&fields[0], ctx, read);
            }
            let mut exprs = Vec::new();
            let mut tys = Vec::new();
            for f in fields {
                let (e, t) = token_elem(f, ctx, read)?;
                exprs.push(e);
                tys.push(t);
            }
            Ok((format!("({})", exprs.join(", ")), RustTy::Tuple(tys)))
        }
        Schema::Repeat { count, body, .. } => {
            let count_src = ctx.count_expr(count)?;
            let (inner, inner_ty) = token_elem(body, ctx, read)?;
            let ty = RustTy::Vec {
                elem: Box::new(inner_ty),
                count: count_src.clone(),
            };
            Ok((
                format!(
                    "(0..{count_src}).map(|_| {inner}).collect::<{}>()",
                    ty.std()
                ),
                ty,
            ))
        }
        Schema::Choice { .. } => Err(GenerateError::UnsupportedNode("choice")),
        Schema::UntilEof { .. } => Err(GenerateError::UnsupportedNode("until_eof")),
        Schema::RepeatUntil { .. } => Err(GenerateError::UnsupportedNode("repeat_until")),
        Schema::Unknown { .. } => Err(GenerateError::UnsupportedNode("unknown")),
    }
}

// ---------------------------------------------------------------------------
// Line path (line style)
// ---------------------------------------------------------------------------

/// One flat leaf of a line: symbol index plus its assigned type.
struct Leaf {
    /// Index into [`Ctx::symbols`].
    symbol: usize,
    ty: RustTy,
}

/// Collects the scalar leaves of one physical line's content. `Line`
/// nodes are transparent; `Sequence`/`Record` flatten in order. A
/// trailing [`Schema::Repeat`] is reported via `tail` (rest-of-line
/// vector); a non-trailing repeat is refused.
fn line_leaves<'a>(
    schema: &'a Schema,
    ctx: &Ctx,
    leaves: &mut Vec<Leaf>,
    tail: &mut Option<&'a Schema>,
) -> Result<(), GenerateError> {
    match schema {
        Schema::Scalar { symbol, .. } => {
            let idx = ctx.index_of(symbol)?;
            let ty = ctx.scalar_ty(idx)?;
            leaves.push(Leaf { symbol: idx, ty });
        }
        Schema::Sequence { items, .. } | Schema::Record { fields: items, .. } => {
            for (i, item) in items.iter().enumerate() {
                if matches!(item, Schema::Repeat { .. }) {
                    if i + 1 == items.len() {
                        *tail = Some(item);
                    } else {
                        return Err(GenerateError::LineContentUnsupported(
                            "repeat not in trailing position".to_owned(),
                        ));
                    }
                } else {
                    line_leaves(item, ctx, leaves, tail)?;
                }
            }
        }
        Schema::Line { body, .. } => line_leaves(body, ctx, leaves, tail)?,
        Schema::Repeat { .. } => {
            if tail.is_some() {
                return Err(GenerateError::LineContentUnsupported(
                    "repeat not in trailing position".to_owned(),
                ));
            }
            *tail = Some(schema);
        }
        Schema::Choice { .. } => return Err(GenerateError::UnsupportedNode("choice")),
        Schema::UntilEof { .. } => return Err(GenerateError::UnsupportedNode("until_eof")),
        Schema::RepeatUntil { .. } => {
            return Err(GenerateError::UnsupportedNode("repeat_until"));
        }
        Schema::Unknown { .. } => return Err(GenerateError::UnsupportedNode("unknown")),
    }
    Ok(())
}

/// Lowers `schema` to `read_vi()`/`read_s()` statements for the line
/// style. Caller must guarantee [`crate::inspect::has_line_structure`].
pub(crate) fn lower_line_schema(
    schema: &Schema,
    spec: &ProblemSpec,
) -> Result<Vec<String>, GenerateError> {
    let mut ctx = Ctx::new(spec);
    let mut out = Vec::new();
    line_node(schema, &mut ctx, &mut out)?;
    Ok(out)
}

/// Top-level line-mode dispatch: `Sequence` items each become their own
/// line unit(s); `Record`/`Scalar`/`Line` are one line; `Repeat` is a
/// repetition of lines.
fn line_node(schema: &Schema, ctx: &mut Ctx, out: &mut Vec<String>) -> Result<(), GenerateError> {
    match schema {
        Schema::Sequence { items, .. } => {
            for item in items {
                line_node(item, ctx, out)?;
            }
        }
        Schema::Repeat { count, body, .. } => {
            let count_src = ctx.count_expr(count)?;
            let (elem, elem_ty) = line_elem(body, ctx)?;
            let mut syms = Vec::new();
            scalar_symbol_idxs(body, ctx, &mut syms)?;
            let name = ctx.vec_ident(&syms);
            out.push(format!(
                "    let {name}: Vec<{}> = (0..{count_src}).map(|_| {elem}).collect();\n",
                elem_ty.std()
            ));
        }
        Schema::Choice { .. } => return Err(GenerateError::UnsupportedNode("choice")),
        Schema::UntilEof { .. } => return Err(GenerateError::UnsupportedNode("until_eof")),
        Schema::RepeatUntil { .. } => {
            return Err(GenerateError::UnsupportedNode("repeat_until"));
        }
        Schema::Unknown { .. } => return Err(GenerateError::UnsupportedNode("unknown")),
        // Record, Scalar, Line{..}: one physical line of content.
        other => line_unit(other, ctx, out)?,
    }
    Ok(())
}

/// Emits statements reading one physical line: either a `read_vi()`
/// destructure (integer tokens), a `read_s()` (single string token), or
/// a rest-of-line `Vec` for a trailing repeat.
fn line_unit(schema: &Schema, ctx: &mut Ctx, out: &mut Vec<String>) -> Result<(), GenerateError> {
    let mut leaves = Vec::new();
    let mut tail: Option<&Schema> = None;
    line_leaves(schema, ctx, &mut leaves, &mut tail)?;

    // A lone Repeat with no scalar prefix: the whole line is a Vec.
    if leaves.is_empty() {
        if let Some(Schema::Repeat { count, body, .. }) = tail {
            return line_vec_row(count, body, ctx, out);
        }
        return Err(GenerateError::LineContentUnsupported(
            "empty line content".to_owned(),
        ));
    }

    if all_strings(&leaves) {
        if leaves.len() == 1 && tail.is_none() {
            let name = ctx.ident_for(leaves[0].symbol);
            out.push(format!("    let {name} = read_s();\n"));
            return Ok(());
        }
        return Err(GenerateError::LineContentUnsupported(
            "string tokens must occupy a whole line alone".to_owned(),
        ));
    }
    if leaves.iter().any(|l| matches!(l.ty, RustTy::Str)) {
        return Err(GenerateError::LineContentUnsupported(
            "mixed string and integer tokens on one line".to_owned(),
        ));
    }

    // Assign leaf identifiers before rendering the count expression:
    // a trailing repeat's count may reference a scalar on this same
    // line (e.g. `K B_1 ... B_K`), which must already be bound.
    let leaf_names: Vec<String> = leaves.iter().map(|l| ctx.ident_for(l.symbol)).collect();

    let tmp = ctx.line_tmp_name();
    out.push(format!("    let {tmp} = read_vi();\n"));

    // Leaf bindings precede the length assertion: a trailing repeat's
    // count may reference a scalar on this same line, and the assert
    // renders that count expression.
    for (i, leaf) in leaves.iter().enumerate() {
        out.push(format!(
            "    let {} = {tmp}[{i}]{};\n",
            leaf_names[i],
            usize_cast(&leaf.ty)
        ));
    }

    out.push(format!(
        "    assert_eq!({tmp}.len(), {});\n",
        expected_len(&leaves, tail, ctx)?
    ));

    if let Some(rep) = tail {
        let Schema::Repeat { body, .. } = rep else {
            unreachable!("tail is always a Repeat")
        };
        let mut syms = Vec::new();
        scalar_symbol_idxs(body, ctx, &mut syms)?;
        let name = ctx.vec_ident(&syms);
        let elem_ty = line_rest_elem_ty(body, ctx)?;
        let rest = if matches!(elem_ty, RustTy::Usize) {
            format!(
                "{tmp}[{}..].iter().map(|&x| x as usize).collect()",
                leaves.len()
            )
        } else {
            format!("{tmp}[{}..].to_vec()", leaves.len())
        };
        out.push(format!(
            "    let {name}: Vec<{}> = {rest};\n",
            elem_ty.std()
        ));
    }
    Ok(())
}

/// `Line{Repeat{..}}` row: the whole line is one `Vec<i64>` plus a
/// length assertion against the declared count.
fn line_vec_row(
    count: &Expr,
    body: &Schema,
    ctx: &mut Ctx,
    out: &mut Vec<String>,
) -> Result<(), GenerateError> {
    let body = unwrap_line(body);
    let Schema::Scalar { symbol, .. } = body else {
        return Err(GenerateError::LineContentUnsupported(
            "line repeat body must be a single integer scalar".to_owned(),
        ));
    };
    let idx = ctx.index_of(symbol)?;
    if !matches!(ctx.scalar_ty(idx)?, RustTy::Int) {
        return Err(GenerateError::LineContentUnsupported(
            "line repeat elements must be i64 integers".to_owned(),
        ));
    }
    let mut syms = Vec::new();
    scalar_symbol_idxs(body, ctx, &mut syms)?;
    let name = ctx.vec_ident(&syms);
    let count_src = ctx.count_expr(count)?;
    out.push(format!("    let {name}: Vec<i64> = read_vi();\n"));
    out.push(format!("    assert_eq!({name}.len(), {count_src});\n"));
    Ok(())
}

/// Whether every leaf is a string-typed scalar.
fn all_strings(leaves: &[Leaf]) -> bool {
    !leaves.is_empty() && leaves.iter().all(|l| matches!(l.ty, RustTy::Str))
}

/// Token count a `read_vi()` row must have: leaf count plus the trailing
/// repeat's declared count (when present).
fn expected_len(
    leaves: &[Leaf],
    tail: Option<&Schema>,
    ctx: &Ctx,
) -> Result<String, GenerateError> {
    let base = leaves.len();
    match tail {
        None => Ok(base.to_string()),
        Some(Schema::Repeat { count, .. }) => {
            let c = ctx.count_expr(count)?;
            Ok(format!("({base} + {c})"))
        }
        _ => unreachable!("tail is always a Repeat"),
    }
}

/// `as usize` for count-typed leaves, empty otherwise (`read_vi` yields
/// `i64`).
fn usize_cast(ty: &RustTy) -> &'static str {
    if matches!(ty, RustTy::Usize) {
        " as usize"
    } else {
        ""
    }
}

/// Element type for a rest-of-line `Vec` (`tmp[k..].to_vec()`): flat
/// integer scalars only.
fn line_rest_elem_ty(schema: &Schema, ctx: &Ctx) -> Result<RustTy, GenerateError> {
    let mut leaves = Vec::new();
    let mut tail = None;
    line_leaves(schema, ctx, &mut leaves, &mut tail)?;
    if tail.is_some()
        || leaves
            .iter()
            .any(|l| !matches!(l.ty, RustTy::Int | RustTy::Usize))
    {
        return Err(GenerateError::LineContentUnsupported(
            "rest-of-line repeat must be flat integers".to_owned(),
        ));
    }
    Ok(if leaves.iter().all(|l| matches!(l.ty, RustTy::Usize)) {
        RustTy::Usize
    } else {
        RustTy::Int
    })
}

fn unwrap_line(schema: &Schema) -> &Schema {
    match schema {
        Schema::Line { body, .. } => unwrap_line(body),
        other => other,
    }
}

/// Element expression + type for one repeated *line* on the line path.
/// The result is a Rust expression (possibly a block) evaluated once
/// per iteration inside `.map(|_| ...)`.
fn line_elem(schema: &Schema, ctx: &mut Ctx) -> Result<(String, RustTy), GenerateError> {
    let body = unwrap_line(schema);
    match body {
        // A line holding `count` integers → `read_vi()` row.
        Schema::Repeat { count, body, .. } => {
            let inner = unwrap_line(body);
            let Schema::Scalar { symbol, .. } = inner else {
                return Err(GenerateError::LineContentUnsupported(
                    "line repeat body must be a single integer scalar".to_owned(),
                ));
            };
            let idx = ctx.index_of(symbol)?;
            if !matches!(ctx.scalar_ty(idx)?, RustTy::Int) {
                return Err(GenerateError::LineContentUnsupported(
                    "line repeat elements must be i64 integers".to_owned(),
                ));
            }
            let count_src = ctx.count_expr(count)?;
            Ok((
                format!("{{ let v = read_vi(); assert_eq!(v.len(), {count_src}); v }}"),
                RustTy::Vec {
                    elem: Box::new(RustTy::Int),
                    count: count_src,
                },
            ))
        }
        // Flat scalar group → destructure one `read_vi()` row.
        Schema::Scalar { .. } | Schema::Record { .. } | Schema::Sequence { .. } => {
            let mut leaves = Vec::new();
            let mut tail = None;
            line_leaves(body, ctx, &mut leaves, &mut tail)?;
            if tail.is_some() || leaves.is_empty() {
                return Err(GenerateError::LineContentUnsupported(
                    "repeated line content must be flat".to_owned(),
                ));
            }
            if all_strings(&leaves) {
                if leaves.len() == 1 {
                    return Ok(("read_s()".to_owned(), RustTy::Str));
                }
                return Err(GenerateError::LineContentUnsupported(
                    "string tokens must occupy a whole line alone".to_owned(),
                ));
            }
            if leaves.iter().any(|l| matches!(l.ty, RustTy::Str)) {
                return Err(GenerateError::LineContentUnsupported(
                    "mixed string and integer tokens on one line".to_owned(),
                ));
            }
            let n = leaves.len();
            let value = if n == 1 {
                format!("v[0]{}", usize_cast(&leaves[0].ty))
            } else {
                let fields = leaves
                    .iter()
                    .enumerate()
                    .map(|(i, l)| format!("v[{i}]{}", usize_cast(&l.ty)))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("({fields})")
            };
            let ty = if n == 1 {
                leaves[0].ty.clone()
            } else {
                RustTy::Tuple(leaves.iter().map(|l| l.ty.clone()).collect())
            };
            Ok((
                format!("{{ let v = read_vi(); assert_eq!(v.len(), {n}); {value} }}"),
                ty,
            ))
        }
        Schema::Choice { .. } => Err(GenerateError::UnsupportedNode("choice")),
        Schema::UntilEof { .. } => Err(GenerateError::UnsupportedNode("until_eof")),
        Schema::RepeatUntil { .. } => Err(GenerateError::UnsupportedNode("repeat_until")),
        Schema::Unknown { .. } => Err(GenerateError::UnsupportedNode("unknown")),
        Schema::Line { .. } => unreachable!("unwrap_line removed Line nodes"),
    }
}
