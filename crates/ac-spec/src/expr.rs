//! Canonical expression layer for the Problem Spec DSL (issue #139).
//!
//! Problem statements spell the same mathematical object many ways:
//! `\frac{N(N+1)}{2}` vs `N(N+1)/2`, `\min(H \times W, 3 \times 10^5)` vs
//! `min(H*W,300000)`, `u _ i` vs `u_i`, `X_{i}` vs `X_i`. This module parses
//! normalized statement text into a typed [`Expr`] AST and rewrites it into
//! a **canonical form** so that equivalent spellings inside the supported
//! fragment compare equal.
//!
//! # What "equivalence-decidable" means here
//!
//! [`Expr::parse`] produces a normal form for the fragment it accepts:
//! flattened associative operators, canonically ordered commutative
//! operands, folded integer constants, normalized subscripts, and one
//! spelling per function. Two expressions that parse to the same AST are
//! equal *by construction*; the converse is **not** claimed — `a-b` and
//! `-(b-a)` are not rewritten into each other, and no general mathematical
//! equivalence (distributivity, division associativity, ...) is decided.
//! Consumers needing stronger equivalence must keep both forms or escalate
//! to a solver; this layer exists so statement-level variants collapse to
//! one representation.
//!
//! Parsing is total: [`Expr::parse`] either returns a canonical [`Expr`] or
//! [`ExprError`]. Extractor callers treat a parse failure as
//! "uninterpretable" and route the line to `unparsed` — expressions are
//! never guessed. Input is expected to be markup-normalized already (the
//! extractor's `norm_tex` output): `\frac` arrives as `frac`, `\min` as
//! `min`, unicode operators as ASCII.

use std::fmt;

use ac_analysis::IntegerText;
use serde::{Deserialize, Serialize};

/// A canonical mathematical expression over problem-statement symbols.
///
/// Values built through [`Expr::parse`] or the `mk_*` helpers are already
/// canonical: associative operators are flat and ordered, integer
/// constants are folded where `i128` arithmetic succeeds, and commutative
/// operands are sorted by [`Expr::key`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Expr {
    /// Integer literal in canonical form (no leading zeros).
    Int(IntegerText),
    /// A named symbol with optional subscript indices, e.g. `N`, `X_i`,
    /// `A_{i,j}`.
    Var(VarRef),
    /// Unary negation.
    Neg(Box<Expr>),
    /// Absolute value `|e|`. Distinct from [`Expr::Len`] so string-length
    /// notation is not confused with numeric magnitude.
    Abs(Box<Expr>),
    /// Addition; flattened and canonically ordered.
    Add(Vec<Expr>),
    /// Multiplication; flattened and canonically ordered. Implicit
    /// juxtaposition (`N(N+1)`, `2 x`) parses into this node.
    Mul(Vec<Expr>),
    /// Division `a / b` (including `frac{a}{b}`).
    Div {
        /// Dividend.
        lhs: Box<Expr>,
        /// Divisor.
        rhs: Box<Expr>,
    },
    /// Exponentiation `a ^ b`.
    Pow {
        /// Base.
        lhs: Box<Expr>,
        /// Exponent.
        rhs: Box<Expr>,
    },
    /// `min(a, b, ...)`; arguments sorted and deduplicated.
    Min(Vec<Expr>),
    /// `max(a, b, ...)`; arguments sorted and deduplicated.
    Max(Vec<Expr>),
    /// `sum(i, lo, hi, body)` — bounded summation over an inclusive range.
    Sum {
        /// Bound index variable name.
        index: String,
        /// Inclusive lower bound.
        lo: Box<Expr>,
        /// Inclusive upper bound.
        hi: Box<Expr>,
        /// Summand.
        body: Box<Expr>,
    },
    /// `prod(i, lo, hi, body)` — bounded product over an inclusive range.
    Prod {
        /// Bound index variable name.
        index: String,
        /// Inclusive lower bound.
        lo: Box<Expr>,
        /// Inclusive upper bound.
        hi: Box<Expr>,
        /// Factor.
        body: Box<Expr>,
    },
    /// `len(value, unit)` — a length in an explicit unit (design doc §4.1).
    Len {
        /// The measured value.
        value: Box<Expr>,
        /// The unit the length is counted in.
        unit: LengthUnit,
    },
    /// An explicit set `{a, b, ...}`, e.g. a value domain `{0, 1}`.
    Set(Vec<Expr>),
    /// A tuple `(a, b, ...)`, e.g. the pair `(R_i, C_i)`.
    Tuple(Vec<Expr>),
}

/// A variable reference: base name plus canonical subscript indices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VarRef {
    /// Base identifier (`X` in `X_i`).
    pub base: String,
    /// Subscript indices in order; empty for a plain scalar.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub indices: Vec<Expr>,
}

impl VarRef {
    /// Canonical display form: `A`, `A_i`, `A_{i,j}`.
    #[must_use]
    pub fn display(&self) -> String {
        if self.indices.is_empty() {
            return self.base.clone();
        }
        let inner: Vec<String> = self.indices.iter().map(index_display).collect();
        if inner.len() == 1 {
            format!("{}_{}", self.base, inner[0])
        } else {
            format!("{}_{{{}}}", self.base, inner.join(","))
        }
    }
}

/// Human form for one subscript inside [`VarRef::display`]: scalar
/// variables and integers render bare (`A_i`, `A_1`) instead of their
/// canonical `var:`/`int:` keys. Composite index expressions keep the
/// canonical key so they stay unambiguous.
fn index_display(expr: &Expr) -> String {
    match expr {
        Expr::Var(var) => var.display(),
        Expr::Int(int) => int.as_str().to_owned(),
        _ => expr.key(),
    }
}

/// Unit for [`Expr::Len`] (design doc §4.1: byte / Unicode scalar / token /
/// element).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LengthUnit {
    /// Bytes.
    Byte,
    /// Unicode scalar values (characters).
    UnicodeScalar,
    /// Whitespace-separated tokens.
    Token,
    /// Elements of a sequence/container.
    Element,
}

/// Why an expression failed to parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("expression parse error at byte {pos}: {message}")]
pub struct ExprError {
    /// Byte position in the input where parsing stopped.
    pub pos: usize,
    /// Human-readable reason.
    pub message: String,
}

impl Expr {
    /// Parses `text` into a canonical [`Expr`].
    ///
    /// Accepts markup-normalized statement text: `frac{a}{b}`/`frac{a}b`
    /// → division, `min(...)`/`max(...)`, `X_i`/`X_{i,j}`/`X _ i`
    /// subscripts, `|e|` absolute value, `10^5` powers, `{a,b}` sets,
    /// `(a, b)` tuples, `sum(i,lo,hi,body)`/`prod(...)`, `len(v,unit)`,
    /// `abs(e)`, and implicit multiplication by juxtaposition.
    ///
    /// # Errors
    ///
    /// [`ExprError`] when the text is not a single well-formed expression.
    pub fn parse(text: &str) -> Result<Self, ExprError> {
        let normalized = normalize_spaced_subscripts(text);
        let tokens = tokenize(&normalized)?;
        let mut p = Parser {
            tokens,
            pos: 0,
            abs_depth: 0,
        };
        let expr = p.parse_expr()?;
        if p.pos != p.tokens.len() {
            return Err(ExprError {
                pos: p.tokens.get(p.pos).map_or(normalized.len(), |t| t.pos),
                message: "trailing tokens after expression".to_owned(),
            });
        }
        Ok(expr)
    }

    /// Canonical serialization; the equality form for [`Expr`].
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::Int(i) => format!("int:{}", i.as_str()),
            Self::Var(v) => format!("var:{}", v.display()),
            Self::Neg(e) => format!("neg({})", e.key()),
            Self::Abs(e) => format!("abs({})", e.key()),
            Self::Add(xs) => format!("add({})", join_keys(xs)),
            Self::Mul(xs) => format!("mul({})", join_keys(xs)),
            Self::Div { lhs, rhs } => format!("div({},{})", lhs.key(), rhs.key()),
            Self::Pow { lhs, rhs } => format!("pow({},{})", lhs.key(), rhs.key()),
            Self::Min(xs) => format!("min({})", join_keys(xs)),
            Self::Max(xs) => format!("max({})", join_keys(xs)),
            Self::Sum {
                index,
                lo,
                hi,
                body,
            } => {
                format!("sum({index},{},{},{})", lo.key(), hi.key(), body.key())
            }
            Self::Prod {
                index,
                lo,
                hi,
                body,
            } => {
                format!("prod({index},{},{},{})", lo.key(), hi.key(), body.key())
            }
            Self::Len { value, unit } => format!("len({},{unit:?})", value.key()),
            Self::Set(xs) => format!("set({})", join_keys(xs)),
            Self::Tuple(xs) => format!("tuple({})", join_keys(xs)),
        }
    }

    /// Integer value when the expression is an integer constant.
    #[must_use]
    pub fn as_int(&self) -> Option<i128> {
        match self {
            Self::Int(i) => i.as_str().parse().ok(),
            _ => None,
        }
    }
}

fn join_keys(xs: &[Expr]) -> String {
    xs.iter().map(Expr::key).collect::<Vec<_>>().join(",")
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.key())
    }
}

// ---------------------------------------------------------------------------
// Canonical constructors
// ---------------------------------------------------------------------------

fn int_expr(v: i128) -> Expr {
    Expr::Int(IntegerText::from_i128(v))
}

fn sort_dedup(xs: &mut Vec<Expr>) {
    xs.sort_by_key(Expr::key);
    xs.dedup();
}

/// Canonical `Add`: flattens nested sums and folds integer constants.
/// Empty input is `0`; a single survivor is returned unwrapped.
///
/// Every integer term — including ones surfaced by flattening nested
/// `Add`s — folds into the accumulator. Folding only top-level args
/// would let `dedup` merge two identical literals (e.g. `N-1 - 1`
/// collapsing to `N-1`), silently dropping a unit.
#[must_use]
pub fn mk_add(xs: Vec<Expr>) -> Expr {
    let mut flat = Vec::new();
    let mut stack: Vec<Expr> = xs;
    while let Some(x) = stack.pop() {
        match x {
            Expr::Add(inner) => stack.extend(inner),
            other => flat.push(other),
        }
    }
    let mut terms = Vec::new();
    let mut acc: i128 = 0;
    let mut overflowed = false;
    for e in flat {
        match e {
            Expr::Int(i) => match i.as_str().parse::<i128>() {
                Ok(v) => match acc.checked_add(v) {
                    Some(s) => acc = s,
                    None => overflowed = true,
                },
                Err(_) => terms.push(Expr::Int(i)),
            },
            other => terms.push(other),
        }
    }
    if !overflowed {
        terms.push(int_expr(acc));
    }
    sort_dedup(&mut terms);
    match terms.len() {
        0 => int_expr(0),
        1 => terms.pop().unwrap_or_else(|| int_expr(0)),
        _ => Expr::Add(terms),
    }
}

/// Canonical `Mul`: flattens nested products and folds integer constants.
/// On `i128` overflow the factors are kept unfolded — never silently
/// wrapped or approximated.
#[must_use]
pub fn mk_mul(xs: Vec<Expr>) -> Expr {
    // Flatten nested products first so every integer factor — including
    // ones surfaced from inner `Mul`s — folds into `ints`. Leaving them
    // as terms would let `dedup` merge equal literals and silently drop
    // a factor.
    let mut flat = Vec::new();
    let mut stack: Vec<Expr> = xs;
    while let Some(x) = stack.pop() {
        match x {
            Expr::Mul(inner) => stack.extend(inner),
            other => flat.push(other),
        }
    }
    let mut ints: Vec<i128> = Vec::new();
    let mut terms = Vec::new();
    for e in flat {
        match e {
            Expr::Int(i) => match i.as_str().parse::<i128>() {
                Ok(v) => ints.push(v),
                Err(_) => terms.push(Expr::Int(i)),
            },
            other => terms.push(other),
        }
    }
    let mut flat = terms;
    if !ints.is_empty() {
        match ints.iter().try_fold(1i128, |a, b| a.checked_mul(*b)) {
            Some(0) => return int_expr(0),
            Some(1) if !flat.is_empty() => {}
            Some(v) => flat.push(int_expr(v)),
            None => flat.extend(ints.into_iter().map(int_expr)),
        }
    }
    sort_dedup(&mut flat);

    // Reassociate division: `a * (b/c)` → `(a*b)/c`, so `N(N+1)/2`
    // and `frac{N(N+1)}{2}` share one canonical shape.
    let mut divs = Vec::new();
    flat.retain(|e| {
        if let Expr::Div { lhs, rhs } = e {
            divs.push(((**lhs).clone(), (**rhs).clone()));
            false
        } else {
            true
        }
    });
    if !divs.is_empty() {
        let mut num = flat;
        let mut den = Vec::new();
        for (l, r) in divs {
            num.push(l);
            den.push(r);
        }
        return mk_div(mk_mul(num), mk_mul(den));
    }

    match flat.len() {
        0 => int_expr(1),
        1 => flat.pop().unwrap_or_else(|| int_expr(0)),
        _ => Expr::Mul(flat),
    }
}

/// `a - b` as canonical addition of the negation.
#[must_use]
pub fn mk_sub(a: Expr, b: Expr) -> Expr {
    mk_add(vec![a, mk_neg(b)])
}

/// Canonical negation: `-(-x)` cancels, negation distributes over `Add`,
/// `-(a*b)` factors `-1` into the product, and integer literals fold.
#[must_use]
pub fn mk_neg(e: Expr) -> Expr {
    match e {
        Expr::Int(i) => match i.as_str().parse::<i128>().ok().and_then(i128::checked_neg) {
            Some(v) => int_expr(v),
            None => Expr::Neg(Box::new(Expr::Int(i))),
        },
        Expr::Neg(inner) => *inner,
        Expr::Add(xs) => mk_add(xs.into_iter().map(mk_neg).collect()),
        Expr::Mul(xs) => mk_mul(std::iter::once(int_expr(-1)).chain(xs).collect()),
        other => Expr::Neg(Box::new(other)),
    }
}

/// `a / b`; folds only exact integer division so no rounding is implied.
#[must_use]
pub fn mk_div(a: Expr, b: Expr) -> Expr {
    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
        if y != 0 && x % y == 0 {
            if let Some(v) = x.checked_div(y) {
                return int_expr(v);
            }
        }
    }
    Expr::Div {
        lhs: Box::new(a),
        rhs: Box::new(b),
    }
}

/// `a ^ b`; folds non-negative integer powers that fit `i128`.
#[must_use]
pub fn mk_pow(a: Expr, b: Expr) -> Expr {
    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
        if let Ok(exp) = u32::try_from(y) {
            if let Some(v) = x.checked_pow(exp) {
                return int_expr(v);
            }
        }
    }
    Expr::Pow {
        lhs: Box::new(a),
        rhs: Box::new(b),
    }
}

/// Canonical `min`/`max`: same-kind nesting flattens, arguments are
/// sorted and deduplicated.
#[must_use]
pub fn mk_minmax(is_min: bool, xs: Vec<Expr>) -> Expr {
    let mut flat = Vec::new();
    for x in xs {
        match (&x, is_min) {
            (Expr::Min(inner), true) | (Expr::Max(inner), false) => {
                flat.extend(inner.iter().cloned());
            }
            _ => flat.push(x),
        }
    }
    sort_dedup(&mut flat);
    match flat.len() {
        0 => int_expr(if is_min { i128::MAX } else { i128::MIN }),
        1 => flat.pop().unwrap_or_else(|| int_expr(0)),
        _ => {
            if is_min {
                Expr::Min(flat)
            } else {
                Expr::Max(flat)
            }
        }
    }
}

/// Canonical [`Expr::Var`].
#[must_use]
pub fn mk_var(base: &str, indices: Vec<Expr>) -> Expr {
    Expr::Var(VarRef {
        base: base.to_owned(),
        indices,
    })
}

// ---------------------------------------------------------------------------
// Lexer / parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Int(String),
    Ident(String),
    LParen,
    RParen,
    LBrace,
    RBrace,
    Comma,
    Plus,
    Minus,
    Star,
    Slash,
    Caret,
    Pipe,
}

#[derive(Clone)]
struct Token {
    tok: Tok,
    pos: usize,
}

#[allow(clippy::too_many_lines)]
fn tokenize(input: &str) -> Result<Vec<Token>, ExprError> {
    let b = input.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    let err = |pos: usize, msg: String| ExprError { pos, message: msg };
    while i < b.len() {
        let c = b[i] as char;
        match c {
            c if c.is_whitespace() => i += 1,
            '0'..='9' => {
                let start = i;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                out.push(Token {
                    tok: Tok::Int(input[start..i].to_owned()),
                    pos: start,
                });
            }
            'a'..='z' | 'A'..='Z' | '_' => {
                let start = i;
                while i < b.len() {
                    let c = b[i] as char;
                    if c.is_ascii_alphanumeric() || c == '_' {
                        i += 1;
                    } else {
                        break;
                    }
                }
                out.push(Token {
                    tok: Tok::Ident(input[start..i].to_owned()),
                    pos: start,
                });
            }
            '(' => {
                out.push(Token {
                    tok: Tok::LParen,
                    pos: i,
                });
                i += 1;
            }
            ')' => {
                out.push(Token {
                    tok: Tok::RParen,
                    pos: i,
                });
                i += 1;
            }
            '{' => {
                out.push(Token {
                    tok: Tok::LBrace,
                    pos: i,
                });
                i += 1;
            }
            '}' => {
                out.push(Token {
                    tok: Tok::RBrace,
                    pos: i,
                });
                i += 1;
            }
            ',' => {
                out.push(Token {
                    tok: Tok::Comma,
                    pos: i,
                });
                i += 1;
            }
            '+' => {
                out.push(Token {
                    tok: Tok::Plus,
                    pos: i,
                });
                i += 1;
            }
            '-' => {
                out.push(Token {
                    tok: Tok::Minus,
                    pos: i,
                });
                i += 1;
            }
            '*' => {
                out.push(Token {
                    tok: Tok::Star,
                    pos: i,
                });
                i += 1;
            }
            '/' => {
                out.push(Token {
                    tok: Tok::Slash,
                    pos: i,
                });
                i += 1;
            }
            '^' => {
                out.push(Token {
                    tok: Tok::Caret,
                    pos: i,
                });
                i += 1;
            }
            '|' => {
                out.push(Token {
                    tok: Tok::Pipe,
                    pos: i,
                });
                i += 1;
            }
            '.' => {
                if input[i..].starts_with("...") {
                    i += 3;
                } else {
                    return Err(err(i, "unexpected '.'".to_owned()));
                }
            }
            _ => return Err(err(i, format!("unexpected character {c:?}"))),
        }
    }
    Ok(out)
}

/// `X _ i` / `X _ {i,j}` spaced-subscript normalization. `X_i` already
/// lexes as one identifier; this only joins an identifier, whitespace, a
/// lone `_`, and the subscript that follows.
fn normalize_spaced_subscripts(text: &str) -> String {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE
        .get_or_init(|| regex::Regex::new(r"([A-Za-z][A-Za-z0-9]*)\s+_\s*").expect("static regex"));
    re.replace_all(text, "${1}_").into_owned()
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    /// Nesting depth of `|…|` absolute-value primaries — inside them a
    /// `|` is the closer, never an implicit-multiplication operand.
    abs_depth: usize,
}

/// English words that may never be variables. Statement text is routed
/// through [`Expr::parse`] only after rule-level extraction, but DSL
/// consumers and tests rely on prose failing loudly.
const STOPWORDS: &[&str] = &[
    "an",
    "the",
    "is",
    "are",
    "was",
    "were",
    "be",
    "been",
    "being",
    "of",
    "and",
    "or",
    "in",
    "on",
    "at",
    "to",
    "for",
    "with",
    "by",
    "from",
    "that",
    "this",
    "these",
    "those",
    "it",
    "its",
    "as",
    "if",
    "then",
    "else",
    "when",
    "while",
    "not",
    "no",
    "do",
    "does",
    "did",
    "has",
    "have",
    "had",
    "can",
    "could",
    "will",
    "would",
    "shall",
    "should",
    "may",
    "might",
    "must",
    "odd",
    "even",
    "integer",
    "integers",
    "number",
    "numbers",
    "string",
    "strings",
    "value",
    "values",
    "each",
    "every",
    "all",
    "any",
    "per",
    "over",
    "under",
    "between",
    "satisfying",
    "given",
    "than",
    "into",
    "about",
    "such",
    "only",
    "also",
    "both",
    "either",
    "neither",
    "more",
    "most",
    "less",
    "least",
    "first",
    "last",
    "next",
    "new",
    "true",
    "false",
];

/// Tokens that can begin a primary (used for implicit multiplication).
fn starts_primary(tok: Option<&Tok>) -> bool {
    matches!(
        tok,
        Some(Tok::Int(_) | Tok::Ident(_) | Tok::LParen | Tok::LBrace | Tok::Pipe)
    )
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.tokens.get(self.pos).map(|t| &t.tok)
    }

    fn next(&mut self) -> Option<Tok> {
        let t = self.tokens.get(self.pos).map(|t| t.tok.clone());
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn err<T>(&self, msg: &str) -> Result<T, ExprError> {
        let pos = self.tokens.get(self.pos).map_or(0, |t| t.pos);
        Err(ExprError {
            pos,
            message: msg.to_owned(),
        })
    }

    fn parse_expr(&mut self) -> Result<Expr, ExprError> {
        let mut terms = vec![self.parse_term()?];
        loop {
            match self.peek() {
                Some(Tok::Plus) => {
                    self.next();
                    terms.push(self.parse_term()?);
                }
                Some(Tok::Minus) => {
                    self.next();
                    terms.push(mk_neg(self.parse_term()?));
                }
                _ => break,
            }
        }
        if terms.len() == 1 {
            Ok(terms.pop().unwrap())
        } else {
            Ok(mk_add(terms))
        }
    }

    fn parse_term(&mut self) -> Result<Expr, ExprError> {
        let mut factors = vec![self.parse_factor()?];
        loop {
            match self.peek() {
                Some(Tok::Star) => {
                    self.next();
                    factors.push(self.parse_factor()?);
                }
                Some(Tok::Slash) => {
                    self.next();
                    let rhs = self.parse_factor()?;
                    let lhs = factors.pop().unwrap();
                    factors.push(mk_div(lhs, rhs));
                }
                Some(tok)
                    if starts_primary(Some(tok))
                        && !(matches!(tok, Tok::Pipe) && self.abs_depth > 0) =>
                {
                    factors.push(self.parse_factor()?);
                }
                _ => break,
            }
        }
        if factors.len() == 1 {
            Ok(factors.pop().unwrap())
        } else {
            Ok(mk_mul(factors))
        }
    }

    fn parse_factor(&mut self) -> Result<Expr, ExprError> {
        match self.peek() {
            Some(Tok::Minus) => {
                self.next();
                Ok(mk_neg(self.parse_factor()?))
            }
            Some(Tok::Plus) => {
                self.next();
                self.parse_factor()
            }
            _ => self.parse_power(),
        }
    }

    fn parse_power(&mut self) -> Result<Expr, ExprError> {
        let base = self.parse_primary()?;
        if matches!(self.peek(), Some(Tok::Caret)) {
            self.next();
            let exp = self.parse_factor()?;
            return Ok(mk_pow(base, exp));
        }
        Ok(base)
    }

    fn parse_primary(&mut self) -> Result<Expr, ExprError> {
        let Some(tok) = self.next() else {
            return self.err("unexpected end of expression");
        };
        match tok {
            Tok::Int(d) => match d.parse::<i128>() {
                Ok(v) => Ok(int_expr(v)),
                Err(_) => IntegerText::new(&d).map(Expr::Int).map_err(|_| ExprError {
                    pos: 0,
                    message: format!("invalid integer literal {d:?}"),
                }),
            },
            Tok::Ident(name) => self.parse_ident_primary(&name),
            Tok::LParen => {
                if matches!(self.peek(), Some(Tok::RParen)) {
                    self.next();
                    return self.err("empty parentheses");
                }
                let first = self.parse_expr()?;
                if matches!(self.peek(), Some(Tok::Comma)) {
                    let mut items = vec![first];
                    while matches!(self.peek(), Some(Tok::Comma)) {
                        self.next();
                        items.push(self.parse_expr()?);
                    }
                    if !matches!(self.next(), Some(Tok::RParen)) {
                        return self.err("expected ')' after tuple");
                    }
                    Ok(Expr::Tuple(items))
                } else {
                    if !matches!(self.next(), Some(Tok::RParen)) {
                        return self.err("expected ')'");
                    }
                    Ok(first)
                }
            }
            Tok::LBrace => {
                let mut items = Vec::new();
                if matches!(self.peek(), Some(Tok::RBrace)) {
                    self.next();
                    return Ok(Expr::Set(items));
                }
                loop {
                    items.push(self.parse_expr()?);
                    match self.next() {
                        Some(Tok::Comma) => {}
                        Some(Tok::RBrace) => break,
                        _ => return self.err("expected ',' or '}' in set"),
                    }
                }
                Ok(Expr::Set(items))
            }
            Tok::Pipe => {
                self.abs_depth += 1;
                let inner = self.parse_expr();
                self.abs_depth -= 1;
                let inner = inner?;
                if !matches!(self.next(), Some(Tok::Pipe)) {
                    return self.err("expected closing '|'");
                }
                Ok(Expr::Abs(Box::new(inner)))
            }
            other => self.err(&format!("unexpected token {other:?}")),
        }
    }

    /// Ident-led primaries: variables with `_` subscripts, `frac`,
    /// `min`/`max`, `sum`/`prod`, `len`, `abs`.
    fn parse_ident_primary(&mut self, name: &str) -> Result<Expr, ExprError> {
        if name.ends_with('_') {
            let base = name.strip_suffix('_').unwrap_or(name);
            return self.parse_subscripted(base);
        }
        // Split `X_i` / `X_i_j` at the first underscore: base + index expr.
        if let Some(us) = name.find('_') {
            let base = &name[..us];
            let idx_text = &name[us + 1..];
            if base.is_empty() || idx_text.is_empty() {
                return self.err("malformed subscripted identifier");
            }
            // Function names never contain '_', so this is a variable.
            let index = Expr::parse(idx_text).map_err(|e| ExprError {
                pos: e.pos,
                message: format!("bad subscript in {name:?}: {}", e.message),
            })?;
            return Ok(mk_var(base, vec![index]));
        }
        match name {
            "frac" | "dfrac" | "tfrac" => {
                let (num, den) = self.parse_frac_args()?;
                Ok(mk_div(num, den))
            }
            "min" | "max" => {
                let args = self.parse_call_args()?;
                Ok(mk_minmax(name == "min", args))
            }
            "sum" | "prod" => self.parse_sumprod(name == "sum"),
            "len" => {
                let args = self.parse_call_args()?;
                if args.len() != 2 {
                    return self.err("len expects 2 arguments");
                }
                let mut args = args.into_iter();
                let value = args.next().unwrap();
                let unit = match args.next().unwrap() {
                    Expr::Var(v) if v.indices.is_empty() => match v.base.as_str() {
                        "byte" => LengthUnit::Byte,
                        "uchar" => LengthUnit::UnicodeScalar,
                        "token" => LengthUnit::Token,
                        "elem" => LengthUnit::Element,
                        _ => return self.err("len unit must be byte/uchar/token/elem"),
                    },
                    _ => return self.err("len unit must be byte/uchar/token/elem"),
                };
                Ok(Expr::Len {
                    value: Box::new(value),
                    unit,
                })
            }
            "abs" => {
                let args = self.parse_call_args()?;
                if args.len() != 1 {
                    return self.err("abs expects 1 argument");
                }
                Ok(Expr::Abs(Box::new(args.into_iter().next().unwrap())))
            }
            _ => {
                // English function words are never variables — `N is an
                // odd number` must not silently become a product.
                if STOPWORDS.contains(&name.to_lowercase().as_str()) {
                    return self.err(&format!("reserved word {name:?}"));
                }
                if is_ident_like(name) {
                    Ok(mk_var(name, Vec::new()))
                } else {
                    self.err("invalid identifier")
                }
            }
        }
    }

    /// `X_{i,j}` — brace-group subscript after `X_`.
    fn parse_subscripted(&mut self, base: &str) -> Result<Expr, ExprError> {
        if !matches!(self.peek(), Some(Tok::LBrace)) {
            return self.err("expected '{' after subscript marker");
        }
        self.next();
        let mut indices = Vec::new();
        loop {
            indices.push(self.parse_expr()?);
            match self.next() {
                Some(Tok::Comma) => {}
                Some(Tok::RBrace) => break,
                _ => return self.err("expected ',' or '}' in subscript"),
            }
        }
        Ok(mk_var(base, indices))
    }

    /// `frac{a}{b}`, `frac{a}b` (brace elision), or `frac(a)(b)`.
    fn parse_frac_args(&mut self) -> Result<(Expr, Expr), ExprError> {
        let num = self.parse_group()?;
        // Denominator: a second group, or — when brace elision collapsed
        // `{2}` to `2` — a single factor.
        let den = if matches!(self.peek(), Some(Tok::LBrace | Tok::LParen)) {
            self.parse_group()?
        } else {
            self.parse_factor()?
        };
        Ok((num, den))
    }

    /// One `{...}` or `(...)` group.
    fn parse_group(&mut self) -> Result<Expr, ExprError> {
        let open = self.next();
        let close = match open {
            Some(Tok::LBrace) => Tok::RBrace,
            Some(Tok::LParen) => Tok::RParen,
            _ => return self.err("expected '{' or '('"),
        };
        let e = self.parse_expr()?;
        match self.next() {
            Some(t) if t == close => Ok(e),
            _ => self.err("unclosed group"),
        }
    }

    /// `(a, b, ...)` call argument list.
    fn parse_call_args(&mut self) -> Result<Vec<Expr>, ExprError> {
        if !matches!(self.next(), Some(Tok::LParen)) {
            return self.err("expected '('");
        }
        let mut args = Vec::new();
        if matches!(self.peek(), Some(Tok::RParen)) {
            self.next();
            return Ok(args);
        }
        loop {
            args.push(self.parse_expr()?);
            match self.next() {
                Some(Tok::Comma) => {}
                Some(Tok::RParen) => break,
                _ => return self.err("expected ',' or ')'"),
            }
        }
        Ok(args)
    }

    /// `sum(i, lo, hi, body)` / `prod(i, lo, hi, body)` canonical call
    /// form. The `\sum_{i=lo}^{hi}` markup form is normalized by the
    /// extractor before expressions reach this parser.
    fn parse_sumprod(&mut self, is_sum: bool) -> Result<Expr, ExprError> {
        let args = self.parse_call_args()?;
        if args.len() != 4 {
            return self.err("sum/prod expects (index, lo, hi, body)");
        }
        let Expr::Var(idx) = &args[0] else {
            return self.err("sum/prod index must be a variable");
        };
        if !idx.indices.is_empty() {
            return self.err("sum/prod index must be unindexed");
        }
        let index = idx.base.clone();
        let lo = Box::new(args[1].clone());
        let hi = Box::new(args[2].clone());
        let body = Box::new(args[3].clone());
        Ok(if is_sum {
            Expr::Sum {
                index,
                lo,
                hi,
                body,
            }
        } else {
            Expr::Prod {
                index,
                lo,
                hi,
                body,
            }
        })
    }
}

fn is_ident_like(s: &str) -> bool {
    let mut ch = s.chars();
    ch.next().is_some_and(|c| c.is_ascii_alphabetic())
        && ch.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Expr {
        Expr::parse(s).unwrap_or_else(|e| panic!("parse {s:?}: {e}"))
    }

    #[test]
    fn frac_and_div_agree() {
        assert_eq!(parse("frac{N(N+1)}{2}"), parse("N(N+1)/2"));
        assert_eq!(parse("frac{N(N+1)}{2}"), parse("frac{N(N+1)}2"));
        assert_eq!(parse("dfrac{a}{b}"), parse("a/b"));
    }

    #[test]
    fn min_and_whitespace_variants() {
        assert_eq!(parse("min(H * W, 3 * 10^5)"), parse("min(H*W,300000)"));
        assert_eq!(parse("2* 10^5"), parse("200000"));
        assert_eq!(parse("max(1, 2, 3)"), parse("max(3,1,2)"));
    }

    #[test]
    fn subscript_variants() {
        assert_eq!(parse("u _ i"), parse("u_i"));
        assert_eq!(parse("X_{i,j}"), parse("X _ {i,j}"));
        assert_eq!(parse("X_{i}"), parse("X_i"));
        assert_eq!(parse("A_1"), { mk_var("A", vec![int_expr(1)]) });
    }

    #[test]
    fn commutative_ordering_and_constants() {
        assert_eq!(parse("a + b"), parse("b+a"));
        assert_eq!(parse("2 * x * 3"), parse("6*x"));
        assert_eq!(parse("1+2+3"), int_expr(6));
        assert_eq!(parse("10^5-1"), int_expr(99999));
        assert_ne!(parse("a - b"), parse("b - a"));
    }

    #[test]
    fn sets_tuples_abs_len() {
        assert_eq!(parse("{0,1}"), Expr::Set(vec![int_expr(0), int_expr(1)]));
        assert_eq!(
            parse("(R_i, C_i)"),
            Expr::Tuple(vec![
                mk_var("R", vec![mk_var("i", vec![])]),
                mk_var("C", vec![mk_var("i", vec![])]),
            ])
        );
        assert!(matches!(parse("|S|"), Expr::Abs(_)));
        assert!(matches!(
            parse("len(S, uchar)"),
            Expr::Len {
                unit: LengthUnit::UnicodeScalar,
                ..
            }
        ));
    }

    #[test]
    fn sum_canonical() {
        let s = parse("sum(i,1,N,A_i)");
        assert!(matches!(s, Expr::Sum { .. }));
    }

    #[test]
    fn flattened_literals_fold_without_dedup_loss() {
        // `A_1 … A_{N-1}` counts as `mk_sub(N-1, 1) + 1`; each literal
        // must fold, not dedup away.
        let count = mk_add(vec![mk_sub(parse("N-1"), parse("1")), parse("1")]);
        assert_eq!(count, parse("N-1"));
        assert_eq!(mk_mul(vec![parse("2*N"), parse("2*M")]), parse("4*N*M"));
    }

    #[test]
    fn rejects_garbage() {
        assert!(Expr::parse("").is_err());
        assert!(Expr::parse("1 <").is_err());
        assert!(Expr::parse("foo(").is_err());
        assert!(Expr::parse("a b").is_ok()); // implicit mul: a*b — valid fragment
        assert!(Expr::parse("N is an odd number").is_err());
    }
}
