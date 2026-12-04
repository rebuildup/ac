//! Iterator consumption semantics (issue #382).
//!
//! [`IterSem`] is the semantic summary of an iterator value: what a full
//! drain consumes, how many *source* elements it pulls, whether that
//! count is data-dependent, and whether a single `next` pull performs
//! exactly the recorded per-element effects. It replaces the
//! collect-specific type-name checks with a compositional model: every
//! lazy adapter constructor contributes its per-element effect (a user
//! closure, a predicate, or nothing) and every drain terminal
//! (`collect`, `for_each`, `fold`, `sum`, eager `itertools` consumers,
//! `from_iter`, `Vec::extend`, …) interprets the same summary.
//!
//! The model is deliberately conservative: anything it cannot account
//! for (`flat_map`/`flatten` inner iterators, `zip`/`chain` second
//! sources, itertools batching adapters, inexact predicate counts)
//! either marks the summary unmodelled — deferring to the legacy
//! contract path — or degrades the terminal to `Opaque`, never to a
//! silently wrong `Pure`.

use ac_frontend::{SourceSpan, Type};

use crate::contract;
use crate::model::{AffineExpr, ConsumeKind, ConsumeOrigin};
use crate::prov::Prov;

/// Identity of a user closure attached to an adapter: the ADT def-path
/// plus the source span of the closure expression. Charon lowers every
/// closure in one function to the same `<parent>::Closure` def-path, so
/// the span is what lets the interpreter pick the right same-named
/// `call*` shim (#384).
pub type ClosureRef = (String, Option<SourceSpan>);

/// Effect incurred per *source element* pulled while draining an
/// iterator, in pull order.
#[derive(Debug, Clone, PartialEq)]
pub enum DrainFx {
    /// One input unit consumed per source element (base token/line/byte
    /// iterators).
    Consume {
        /// What one pull consumes.
        kind: ConsumeKind,
    },
    /// A user closure invoked while producing each element.
    /// `exact` is true when the invocation count equals the number of
    /// source elements drained (e.g. `map` over a 1:1 chain); false when
    /// it is only bounded by it (`skip_while` predicates, `inspect`
    /// over `filter`, terminal closures over non-1:1 chains).
    Closure {
        /// Closure ADT def-path (`<parent>::Closure`); the interpreter
        /// resolves `<parent>::{call,call_mut,call_once}` shims.
        def: String,
        /// Whether invocations equal the drained source-element count.
        exact: bool,
        /// Source span of the closure expression, when known —
        /// disambiguates same-named shims under one parent.
        span: Option<SourceSpan>,
    },
    /// Per-element effect that cannot be modeled (unresolvable callable,
    /// nested iterator pulls).
    Opaque,
}

/// Consumption semantics of one iterator value.
#[derive(Debug, Clone, PartialEq)]
// The flags are orthogonal semantic dimensions (count exactness, pull
// transparency, termination, model coverage), not a state machine.
#[allow(clippy::struct_excessive_bools)]
pub struct IterSem {
    /// Per-source-element effects of a full drain, in pull order.
    /// Empty means pure data movement.
    pub drain_fx: Vec<DrainFx>,
    /// Exact number of *source* elements a full drain consumes:
    /// `(provenance, affine form over input events)`.
    pub drain_count: Option<(Prov, Option<AffineExpr>)>,
    /// A full drain's consumption is data-dependent (early-stopping or
    /// variable-multiplicity adapters): terminals cannot synthesize an
    /// exact `Repeat`.
    pub drain_dependent: bool,
    /// The number of *yielded* elements equals the drained source count
    /// (1:1 adapters preserved; `filter`/`step_by`/`take` break it).
    /// Terminal closures run once per yield, so non-`yield_exact`
    /// chains cannot place a non-pure terminal closure.
    pub yield_exact: bool,
    /// One `next()` pull performs `drain_fx` exactly once (a
    /// transparent 1:1 chain over a contract-known base).
    pub pull_transparent: bool,
    /// The iterator never exhausts (`cycle`, `repeat`-like sources).
    pub infinite: bool,
    /// The chain contains iterator sources this model does not track
    /// (`zip`/`chain` second iterators, `flat_map`/`flatten` inner
    /// iterators, itertools combinatorial adapters). Terminals defer to
    /// the legacy path rather than risk an unsound verdict.
    pub unmodeled_inner: bool,
    /// Where the consumed bytes originate, for `Consume` events.
    pub origin: ConsumeOrigin,
}

impl IterSem {
    /// Pure data movement over an already-materialized source.
    #[must_use]
    pub fn pure() -> Self {
        Self {
            drain_fx: Vec::new(),
            drain_count: None,
            drain_dependent: false,
            yield_exact: true,
            pull_transparent: true,
            infinite: false,
            unmodeled_inner: false,
            origin: ConsumeOrigin::Unknown,
        }
    }

    /// Base token/line/byte iterator: one input unit per pull, unknown
    /// remaining count.
    #[must_use]
    pub fn consuming(kind: ConsumeKind, origin: ConsumeOrigin) -> Self {
        Self {
            drain_fx: vec![DrainFx::Consume { kind }],
            drain_count: None,
            drain_dependent: false,
            yield_exact: true,
            pull_transparent: true,
            infinite: false,
            unmodeled_inner: false,
            origin,
        }
    }

    /// Range-like source with a known element count and no per-element
    /// input effect.
    #[must_use]
    pub fn counted(count: (Prov, Option<AffineExpr>)) -> Self {
        Self {
            drain_count: Some(count),
            ..Self::pure()
        }
    }

    /// Compose a lazy adapter constructor (`map`, `filter`, `take`, …)
    /// over this summary. `closure` is the callee's closure def-path
    /// when the method takes one. Returns `None` for leaves that are not
    /// modeled lazy adapters — the caller then leaves provenance to the
    /// legacy contract path.
    #[must_use]
    pub fn adapt(&self, leaf: &str, closure: Option<&ClosureRef>) -> Option<Self> {
        let mut s = self.clone();
        // Adapters whose per-element work invokes a closure: the closure
        // runs once per *yielded* inner element, so it is exact exactly
        // when the inner chain is yield-exact.
        let push_closure = |s: &mut Self, exact: bool| {
            s.drain_fx.push(match closure {
                Some((def, span)) => DrainFx::Closure {
                    def: def.clone(),
                    exact,
                    span: *span,
                },
                None => DrainFx::Opaque,
            });
        };
        match leaf {
            // 1:1 transforms: yield count and pull transparency preserved.
            "map" | "inspect" | "scan" => {
                push_closure(&mut s, self.yield_exact);
                s.yield_exact = self.yield_exact;
                s.pull_transparent = self.pull_transparent;
            }
            // Predicate adapters: per-source-element closure calls, but
            // yields shrink, pulls become variable, and `filter_map`'s
            // closure returns `Option` (still once per source element).
            "filter" | "filter_map" => {
                push_closure(&mut s, self.yield_exact);
                s.yield_exact = false;
                s.pull_transparent = false;
            }
            "enumerate" | "copied" | "cloned" | "rev" | "fuse" | "by_ref" => {}
            // Early-stopping / variable-multiplicity adapters.
            "take_while" | "map_while" => {
                push_closure(&mut s, false);
                s.drain_dependent = true;
                s.yield_exact = false;
                s.pull_transparent = false;
            }
            "skip_while" => {
                push_closure(&mut s, false);
                s.yield_exact = false;
                s.pull_transparent = false;
            }
            // Bounded / stepped adapters: drain still consumes the whole
            // source for `skip`/`step_by`, but `take` stops early.
            "take" => {
                s.drain_dependent = true;
                s.yield_exact = false;
            }
            "skip" | "step_by" => {
                s.yield_exact = false;
                s.pull_transparent = false;
            }
            // `peekable` may answer `next` from its slot without pulling.
            "peekable" => {
                s.pull_transparent = false;
            }
            "cycle" => {
                s.infinite = true;
            }
            // Multi-source / inner-iterator adapters: consumption the
            // model cannot see — defer rather than guess.
            "zip" | "chain" | "flat_map" | "flatten" => {
                s.unmodeled_inner = true;
                if matches!(leaf, "flat_map" | "flatten") {
                    s.drain_dependent = true;
                }
            }
            _ => return None,
        }
        Some(s)
    }

    /// Mark the summary as containing iterator sources the model does
    /// not track (itertools combinatorial adapters).
    #[must_use]
    pub fn unmodeled(mut self) -> Self {
        self.unmodeled_inner = true;
        self
    }
}

/// Reconstruct an [`IterSem`] from a value's *type* when runtime extras
/// were lost (e.g. iterator fields read inside an inlined callee whose
/// parameters bind `Unknown`). Adapter `Adt`s compose recursively through
/// their iterator-typed arguments; closures are recovered from `::Closure`
/// type arguments. Returns `None` for types with no modeled iterator
/// semantics — callers then keep the legacy contract behavior.
#[must_use]
pub fn from_type(ty: &Type) -> Option<IterSem> {
    from_type_depth(ty, 0)
}

fn from_type_depth(ty: &Type, depth: u8) -> Option<IterSem> {
    if depth > 16 {
        return None;
    }
    let Type::Adt { path, args } = peel_ref(ty) else {
        return None;
    };
    // Materialized sources first: str/container/range iterators yield
    // already-read elements. `repeat`-like infinite sources are carved
    // out before the materialized check.
    if path == "core::iter::sources::repeat::Repeat" {
        return Some(IterSem {
            infinite: true,
            ..IterSem::pure()
        });
    }
    if contract::materialized_iter_leaf(path) {
        return Some(IterSem::pure());
    }
    // Concrete io iterators — the only non-materialized base iterators
    // with contract-known per-pull consumption.
    match path.as_str() {
        "alloc::io::util::Lines" => {
            return Some(IterSem::consuming(
                ConsumeKind::Line,
                ConsumeOrigin::Unknown,
            ));
        }
        "alloc::io::util::Bytes" => {
            return Some(IterSem::consuming(
                ConsumeKind::Byte,
                ConsumeOrigin::Unknown,
            ));
        }
        _ => {}
    }
    let indices = contract::adapter_iter_arg_indices(path)?;
    let inner_ty = args.get(indices[0])?;
    let mut sem = from_type_depth(inner_ty, depth + 1)?;
    if path.starts_with("itertools::") {
        // itertools adapters hide combinatorial inner iterators.
        sem = sem.unmodeled();
        return Some(sem);
    }
    // Adapter leaf is the module segment before the struct name
    // (`core::iter::adapters::map::Map` → `map`).
    let leaf = path.rsplit("::").nth(1)?;
    let closure = args.iter().find_map(|t| match peel_ref(t) {
        Type::Adt { path, .. } if path.ends_with("::Closure") => Some((path.clone(), None)),
        _ => None,
    });
    sem.adapt(leaf, closure.as_ref())
}

fn peel_ref(ty: &Type) -> &Type {
    match ty {
        Type::Ref { pointee, .. } => peel_ref(pointee),
        other => other,
    }
}
