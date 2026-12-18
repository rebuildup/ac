//! Handwritten cost-expression language (design doc §7.1, §8.1).
//!
//! The maximizer's objective is a finite sum of [`Term`]s. A term is a real
//! coefficient times a product of [`Factor`]s over named integer variables.
//! The supported atom set starts from the six atoms of spike E3
//! (`docs/spikes/evaluation/124-e3-numeric-maximization.md` §7): `x`, `x^2`, `x^3`,
//! `sqrt(x)`, `log2(x)`, `x*log2(x)`. Anything outside the classified
//! fragment is kept as an explicit [`Factor`] and routed to conservative
//! bound paths — never silently dropped.
//!
//! # Surface syntax
//!
//! ```text
//! expr    := term (('+' | '-') term)*
//! term    := factor (('*' | juxtaposition) factor)*
//! factor  := NUMBER | IDENT ('^' INT)? | 'sqrt' '(' IDENT ')' | 'log2' '(' IDENT ')' | 'sum' '(' IDENT ',' expr ')'
//! ```
//!
//! `sum(name, body)` is the item aggregation of the sum fragment (Model A
//! of the spike): it is only valid as a top-level summand, `body` must be
//! a univariate expression over `name`, and `name` must match the
//! [`crate::SumGroup`] item variable. `log` is accepted as an alias of
//! `log2`. Juxtaposition is accepted between factors (`2x`, `x log2(x)`,
//! `N*M`); `*` is always allowed. `+`/`-` are always sum separators — a
//! signed factor must follow `*` (e.g. `x*-2` is rejected, write `-2*x`).
//!
//! Examples: `N*M`, `N*log2(N) + Q*log2(N)`, `-3*k*log2(k)`,
//! `sum(N, N^2 + 100*sqrt(N))`.

use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Write as _;

/// Empirical outward-rounding margin applied to every f64 bound
/// (spike E3; ADR-0010 D-2: unproven — results carrying it are reported
/// with [`ac_analysis::Derivation::Empirical`], never as sound bounds).
pub const EMPIRICAL_MARGIN: f64 = 1e-9;

/// A product factor inside a [`Term`].
#[derive(Debug, Clone, PartialEq)]
pub enum Factor {
    /// `var^exp` for a nonzero integer exponent. `exp < 0` is a decay
    /// factor; `exp >= 0` stays in the exact-integer fragment.
    Pow { var: String, exp: i64 },
    /// `sqrt(var)`; requires `var >= 0` on the feasible domain.
    Sqrt { var: String },
    /// `log2(var)`; requires `var > 0` on the feasible domain.
    Log2 { var: String },
}

impl Factor {
    /// The variable this factor reads.
    #[must_use]
    pub fn var(&self) -> &str {
        match self {
            Self::Pow { var, .. } | Self::Sqrt { var } | Self::Log2 { var } => var,
        }
    }

    /// Canonical key for ordering.
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::Pow { var, exp } => format!("pow({var},{exp})"),
            Self::Sqrt { var } => format!("sqrt({var})"),
            Self::Log2 { var } => format!("log2({var})"),
        }
    }
}

/// One summand: `coeff * prod(factors)`. Empty `factors` is a constant
/// term.
#[derive(Debug, Clone, PartialEq)]
pub struct Term {
    /// Real coefficient. Integer-valued coefficients keep the exact path.
    pub coeff: f64,
    /// Product factors, canonically sorted by [`Factor::key`].
    pub factors: Vec<Factor>,
}

impl Term {
    /// The coefficient as `i128` when it is an exact safe-range integer.
    #[must_use]
    pub fn coeff_i128(&self) -> Option<i128> {
        coeff_as_i128(self.coeff)
    }

    /// Whether every factor is a non-negative integer power — the fragment
    /// evaluable in exact integer arithmetic.
    #[must_use]
    pub fn is_exact_fragment(&self) -> bool {
        self.factors
            .iter()
            .all(|f| matches!(f, Factor::Pow { exp, .. } if *exp >= 0))
    }

    /// Variables referenced by this term.
    pub fn vars(&self) -> impl Iterator<Item = &str> {
        self.factors.iter().map(Factor::var)
    }

    /// f64 evaluation under `env` (variable name -> value).
    #[must_use]
    pub fn eval_f64(&self, env: &dyn Fn(&str) -> f64) -> f64 {
        let mut v = self.coeff;
        for f in &self.factors {
            let x = env(f.var());
            v *= match f {
                Factor::Pow { exp, .. } => pow_f64(x, *exp),
                Factor::Sqrt { .. } => x.sqrt(),
                Factor::Log2 { .. } => x.log2(),
            };
        }
        v
    }

    /// Exact `i128` evaluation. `None` when the term leaves the exact
    /// fragment (non-integer coefficient, negative exponent,
    /// transcendental factor) or arithmetic overflows.
    #[must_use]
    pub fn eval_i128(&self, env: &dyn Fn(&str) -> Option<i128>) -> Option<i128> {
        let mut v = self.coeff_i128()?;
        for f in &self.factors {
            let x = env(f.var())?;
            v = match f {
                Factor::Pow { exp, .. } if *exp >= 0 => {
                    v.checked_mul(x.checked_pow(u32::try_from(*exp).ok()?)?)?
                }
                _ => return None,
            };
        }
        Some(v)
    }
}

fn pow_f64(x: f64, exp: i64) -> f64 {
    let e = exp.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    x.powi(e)
}

fn coeff_as_i128(c: f64) -> Option<i128> {
    // f64 integers are exact below 2^53; beyond that the coefficient is
    // already an empirical approximation.
    if !c.is_finite() || c.fract() != 0.0 || c.abs() >= 9_007_199_254_740_992.0 {
        return None;
    }
    Some(c as i128)
}

/// The parsed objective: scalar-variable terms plus per-item univariate
/// term lists keyed by item variable name.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Objective {
    /// Terms over scalar (non-item) variables.
    pub terms: Vec<Term>,
    /// `sum(name, body)` aggregations: item variable -> per-item terms.
    /// Every factor of every term must reference `name`
    /// ([`Objective::validate`] enforces this).
    pub item_terms: BTreeMap<String, Vec<Term>>,
}

/// Alias for the `SymbolicBound` text contract: the canonical expression
/// syntax of RA1-2 is this AST.
pub type CostExpr = Objective;

impl Objective {
    /// Whether the objective has any terms at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty() && self.item_terms.is_empty()
    }

    /// All variable names referenced by the objective — scalar term
    /// factors plus `sum(name, ...)` item keys — sorted.
    #[must_use]
    pub fn variables(&self) -> Vec<String> {
        let mut out: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for t in &self.terms {
            out.extend(t.vars().map(str::to_owned));
        }
        for (name, terms) in &self.item_terms {
            out.insert(name.clone());
            for t in terms {
                out.extend(t.vars().map(str::to_owned));
            }
        }
        out.into_iter().collect()
    }

    /// Scalar terms must not reference item variables; item bodies must be
    /// univariate in their key.
    ///
    /// # Errors
    ///
    /// Description of the first violation found.
    pub fn validate(&self, item_vars: &[&str]) -> Result<(), String> {
        for t in &self.terms {
            for v in t.vars() {
                if item_vars.contains(&v) {
                    return Err(format!(
                        "scalar term references item variable {v:?} outside sum()"
                    ));
                }
            }
        }
        for (name, terms) in &self.item_terms {
            for t in terms {
                for f in &t.factors {
                    if f.var() != name {
                        return Err(format!(
                            "item body of sum({name}, ...) references {v:?}",
                            v = f.var()
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Canonical text form.
    #[must_use]
    pub fn render(&self) -> String {
        let mut parts: Vec<String> = self.terms.iter().map(render_term).collect();
        for (name, terms) in &self.item_terms {
            let body = terms
                .iter()
                .map(render_term)
                .collect::<Vec<_>>()
                .join(" + ");
            parts.push(format!("sum({name}, {body})"));
        }
        if parts.is_empty() {
            "0".to_owned()
        } else {
            parts.join(" + ")
        }
    }
}

// Coefficients are rendered back exactly as parsed; `1.0` means "omit the
// coefficient".
#[allow(clippy::float_cmp)]
fn render_term(t: &Term) -> String {
    let mut s = String::new();
    if t.coeff < 0.0 {
        s.push('-');
    }
    let c = t.coeff.abs();
    if c != 1.0 || t.factors.is_empty() {
        if c.fract() == 0.0 && c.abs() < 1e15 {
            let _ = write!(s, "{}", c as i64);
        } else {
            let _ = write!(s, "{c}");
        }
        if !t.factors.is_empty() {
            s.push('*');
        }
    }
    let fs: Vec<String> = t.factors.iter().map(render_factor).collect();
    s.push_str(&fs.join("*"));
    s
}

fn render_factor(f: &Factor) -> String {
    match f {
        Factor::Pow { var, exp } => {
            if *exp == 1 {
                var.clone()
            } else {
                format!("{var}^{exp}")
            }
        }
        Factor::Sqrt { var } => format!("sqrt({var})"),
        Factor::Log2 { var } => format!("log2({var})"),
    }
}

impl fmt::Display for Term {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&render_term(self))
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Parse error with byte position.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cost expression parse error at byte {pos}: {message}")]
pub struct CostParseError {
    /// Byte offset in the input.
    pub pos: usize,
    /// Reason.
    pub message: String,
}

/// Parses `text` into an [`Objective`].
///
/// # Errors
///
/// [`CostParseError`] on malformed input. Semantic checks (univariate
/// item bodies, item-variable discipline) are deferred to
/// [`Objective::validate`].
pub fn parse(text: &str) -> Result<Objective, CostParseError> {
    let mut p = Parser {
        tokens: lex(text)?,
        pos: 0,
    };
    let obj = p.parse_objective()?;
    if p.pos != p.tokens.len() {
        return Err(p.err_here("trailing tokens"));
    }
    Ok(obj)
}

// ---------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Caret,
    LParen,
    RParen,
    Comma,
}

#[derive(Clone)]
struct Token {
    tok: Tok,
    pos: usize,
}

#[allow(clippy::too_many_lines)]
fn lex(input: &str) -> Result<Vec<Token>, CostParseError> {
    let b = input.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    let err = |pos: usize, msg: &str| CostParseError {
        pos,
        message: msg.to_owned(),
    };
    while i < b.len() {
        let c = b[i] as char;
        match c {
            c if c.is_whitespace() => i += 1,
            '0'..='9' => {
                let start = i;
                let mut seen_dot = false;
                let mut seen_exp = false;
                while i < b.len() {
                    let c = b[i] as char;
                    match c {
                        '0'..='9' => i += 1,
                        '.' if !seen_dot && !seen_exp => {
                            seen_dot = true;
                            i += 1;
                        }
                        'e' | 'E' if !seen_exp => {
                            seen_exp = true;
                            i += 1;
                            if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
                                i += 1;
                            }
                        }
                        _ => break,
                    }
                }
                let text = &input[start..i];
                let v: f64 = text.parse().map_err(|_| err(start, "malformed number"))?;
                if !v.is_finite() {
                    return Err(err(start, "non-finite number"));
                }
                out.push(Token {
                    tok: Tok::Num(v),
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
            '^' => {
                out.push(Token {
                    tok: Tok::Caret,
                    pos: i,
                });
                i += 1;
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
            ',' => {
                out.push(Token {
                    tok: Tok::Comma,
                    pos: i,
                });
                i += 1;
            }
            _ => return Err(err(i, "unexpected character")),
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

/// One additive component.
enum Component {
    /// A scalar term (possibly constant).
    Term(Term),
    /// `sum(name, body)` item aggregation.
    ItemSum { var: String, terms: Vec<Term> },
}

/// What a factor position produced: a real [`Factor`], a numeric
/// coefficient multiplier, or a parenthesized single term to merge.
enum FactorOrNum {
    Factor(Factor),
    Num(f64),
    Term(Term),
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.tokens.get(self.pos).map(|t| &t.tok)
    }

    fn peek2(&self) -> Option<&Tok> {
        self.tokens.get(self.pos + 1).map(|t| &t.tok)
    }

    fn next(&mut self) -> Option<Tok> {
        let t = self.tokens.get(self.pos).map(|t| t.tok.clone());
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn err_here(&self, msg: &str) -> CostParseError {
        CostParseError {
            pos: self
                .tokens
                .get(self.pos)
                .map_or_else(|| self.tokens.last().map_or(0, |t| t.pos + 1), |t| t.pos),
            message: msg.to_owned(),
        }
    }

    fn expect(&mut self, want: &Tok, what: &str) -> Result<(), CostParseError> {
        match self.next() {
            Some(t) if t == *want => Ok(()),
            _ => Err(self.err_here(&format!("expected {what}"))),
        }
    }

    fn at_term_end(&self) -> bool {
        matches!(
            self.peek(),
            None | Some(Tok::Plus | Tok::Minus | Tok::RParen | Tok::Comma)
        )
    }

    fn parse_objective(&mut self) -> Result<Objective, CostParseError> {
        let mut obj = Objective::default();
        for comp in self.parse_components(false)? {
            match comp {
                Component::Term(t) => obj.terms.push(t),
                Component::ItemSum { var, terms } => {
                    obj.item_terms.entry(var).or_default().extend(terms);
                }
            }
        }
        canonicalize_objective(&mut obj);
        Ok(obj)
    }

    /// `term (('+'|'-') term)*` down to `)`/end/`,`. `allow_sum` permits
    /// `sum(...)` components (top level and inside parens used as a
    /// factor — the latter is rejected by the factor merge anyway).
    fn parse_components(&mut self, _nested: bool) -> Result<Vec<Component>, CostParseError> {
        let mut out = Vec::new();
        let mut sign = 1.0f64;
        loop {
            if let Some(c) = self.parse_component(sign)? {
                out.push(c);
            }
            match self.peek() {
                Some(Tok::Plus) => {
                    self.next();
                    sign = 1.0;
                }
                Some(Tok::Minus) => {
                    self.next();
                    sign = -1.0;
                }
                _ => break,
            }
        }
        Ok(out)
    }

    /// One additive component: `sum(name, body)` or a product term.
    fn parse_component(&mut self, sign: f64) -> Result<Option<Component>, CostParseError> {
        if matches!(self.peek(), Some(Tok::Ident(n)) if n == "sum")
            && matches!(self.peek2(), Some(Tok::LParen))
        {
            self.next();
            self.next();
            let Some(Tok::Ident(var)) = self.next() else {
                return Err(self.err_here("expected item variable in sum()"));
            };
            self.expect(&Tok::Comma, "',' after sum() variable")?;
            let terms = self.parse_item_body()?;
            self.expect(&Tok::RParen, "')' closing sum()")?;
            return Ok(Some(Component::ItemSum { var, terms }));
        }
        if matches!(self.peek(), Some(Tok::Ident(n)) if n == "sum") {
            return Err(self.err_here("`sum` is reserved for item aggregation"));
        }
        self.parse_term(sign).map(|t| t.map(Component::Term))
    }

    /// Body of `sum(name, ...)`: additive terms; nested `sum` rejected.
    fn parse_item_body(&mut self) -> Result<Vec<Term>, CostParseError> {
        let mut terms = Vec::new();
        let mut sign = 1.0f64;
        loop {
            match self.peek() {
                Some(Tok::Ident(n)) if n == "sum" => {
                    return Err(self.err_here("nested sum() is not supported"));
                }
                _ => {}
            }
            if let Some(t) = self.parse_term(sign)? {
                terms.push(t);
            }
            match self.peek() {
                Some(Tok::Plus) => {
                    self.next();
                    sign = 1.0;
                }
                Some(Tok::Minus) => {
                    self.next();
                    sign = -1.0;
                }
                _ => break,
            }
        }
        Ok(terms)
    }

    /// `factor ((*|juxta) factor)*` with the additive sign folded into the
    /// coefficient. `None` when no factor starts here.
    fn parse_term(&mut self, sign: f64) -> Result<Option<Term>, CostParseError> {
        let mut coeff = sign;
        let mut factors: Vec<Factor> = Vec::new();
        let mut started = false;

        loop {
            // Separator handling: first factor needs none; later factors
            // need `*` or juxtaposition.
            if started {
                if matches!(self.peek(), Some(Tok::Star)) {
                    self.next();
                    // Optional sign directly after `*`: `x*-2`, `x*+y`.
                    match self.peek() {
                        Some(Tok::Minus) => {
                            self.next();
                            coeff = -coeff;
                        }
                        Some(Tok::Plus) => {
                            self.next();
                        }
                        _ => {}
                    }
                    if self.at_term_end() {
                        return Err(self.err_here("expected factor after '*'"));
                    }
                } else if self.at_term_end() {
                    break;
                }
                // Otherwise juxtaposition: fall through to factor parse.
            }

            match self.parse_factor_or_num()? {
                Some(FactorOrNum::Num(v)) => coeff *= v,
                Some(FactorOrNum::Factor(f)) => factors.push(f),
                Some(FactorOrNum::Term(t)) => {
                    coeff *= t.coeff;
                    factors.extend(t.factors);
                }
                None => {
                    if started {
                        break;
                    }
                    return Ok(None);
                }
            }
            started = true;
        }

        if !started {
            return Ok(None);
        }
        Ok(Some(Term { coeff, factors }))
    }

    /// One factor: number, variable power, `sqrt(ident)`, `log2(ident)`,
    /// or a parenthesized single term.
    fn parse_factor_or_num(&mut self) -> Result<Option<FactorOrNum>, CostParseError> {
        match self.peek().cloned() {
            Some(Tok::Num(v)) => {
                self.next();
                Ok(Some(FactorOrNum::Num(v)))
            }
            Some(Tok::Ident(name)) => {
                self.next();
                match name.as_str() {
                    "sqrt" | "log2" | "log" => {
                        if !matches!(self.peek(), Some(Tok::LParen)) {
                            // Bare `sqrt`/`log2` used as a variable name is
                            // rejected: these are reserved function words.
                            return Err(self.err_here(&format!("{name} expects '('")));
                        }
                        self.next();
                        let var = match self.next() {
                            Some(Tok::Ident(v))
                                if !matches!(v.as_str(), "sqrt" | "log2" | "log" | "sum") =>
                            {
                                v
                            }
                            _ => {
                                return Err(self.err_here("expected variable inside log/sqrt"));
                            }
                        };
                        self.expect(&Tok::RParen, "')' after log/sqrt argument")?;
                        Ok(Some(FactorOrNum::Factor(if name == "sqrt" {
                            Factor::Sqrt { var }
                        } else {
                            Factor::Log2 { var }
                        })))
                    }
                    "sum" => Err(self.err_here("sum() is only allowed as a top-level summand")),
                    _ => {
                        // Optional `^ exp` (signed integer exponent).
                        let mut exp = 1i64;
                        if matches!(self.peek(), Some(Tok::Caret)) {
                            self.next();
                            let mut esign = 1i64;
                            match self.peek() {
                                Some(Tok::Minus) => {
                                    self.next();
                                    esign = -1;
                                }
                                Some(Tok::Plus) => {
                                    self.next();
                                }
                                _ => {}
                            }
                            let digits = match self.next() {
                                Some(Tok::Num(v)) if v.fract() == 0.0 && v.abs() < 1e15 => v as i64,
                                _ => {
                                    return Err(
                                        self.err_here("expected integer exponent after '^'")
                                    );
                                }
                            };
                            exp = esign * digits;
                            if exp == 0 {
                                // `x^0` is the constant 1: emit no factor.
                                return Ok(None);
                            }
                        }
                        Ok(Some(FactorOrNum::Factor(Factor::Pow { var: name, exp })))
                    }
                }
            }
            Some(Tok::LParen) => {
                // Parenthesized group: only a single term may merge into
                // the surrounding product.
                self.next();
                let comps = self.parse_components(true)?;
                self.expect(&Tok::RParen, "')' closing group")?;
                let mut terms = Vec::new();
                for c in comps {
                    match c {
                        Component::Term(t) => terms.push(t),
                        Component::ItemSum { .. } => {
                            return Err(self.err_here("sum() cannot appear inside a product term"));
                        }
                    }
                }
                match terms.len() {
                    0 => Ok(None),
                    1 => Ok(Some(FactorOrNum::Term(terms.pop().unwrap()))),
                    _ => Err(self.err_here("parenthesized sums are not supported in cost terms")),
                }
            }
            _ => Ok(None),
        }
    }
}

/// Merge `Pow` factors on the same variable, drop zero coefficients,
/// fold per-item constant terms into one.
fn canonicalize_objective(obj: &mut Objective) {
    for terms in obj.item_terms.values_mut() {
        canonicalize_terms(terms);
    }
    canonicalize_terms(&mut obj.terms);
}

fn canonicalize_terms(terms: &mut Vec<Term>) {
    let mut constant = 0.0;
    for t in terms.iter_mut() {
        canonicalize_factors(&mut t.factors);
    }
    terms.retain(|t| {
        if t.factors.is_empty() {
            constant += t.coeff;
            false
        } else {
            t.coeff != 0.0
        }
    });
    if constant != 0.0 {
        terms.push(Term {
            coeff: constant,
            factors: Vec::new(),
        });
    }
}

/// Merge `Pow` factors sharing a variable (`x*x` -> `x^2`) and sort.
fn canonicalize_factors(factors: &mut Vec<Factor>) {
    let mut pow: BTreeMap<String, i64> = BTreeMap::new();
    let mut others: Vec<Factor> = Vec::new();
    for f in factors.drain(..) {
        match f {
            Factor::Pow { var, exp } => *pow.entry(var).or_insert(0) += exp,
            other => others.push(other),
        }
    }
    let mut out: Vec<Factor> = pow
        .into_iter()
        .filter(|(_, e)| *e != 0)
        .map(|(var, exp)| Factor::Pow { var, exp })
        .collect();
    out.extend(others);
    out.sort_by_key(Factor::key);
    *factors = out;
}
