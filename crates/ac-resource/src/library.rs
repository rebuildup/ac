//! Library cost/effect models for the small set of std container
//! operations this increment recognizes (design doc §7.4, issue #200:
//! "Vec 基本操作まで;それ以外は仮定/opaque として記録").
//!
//! # Recognition
//!
//! Recognized operations are identified by the *resolved callee path* on
//! [`ac_frontend::CallTarget::External`] (or the equivalent
//! [`ac_frontend::OpaqueCall`] inside [`InstrKind::Opaque`]) — never by
//! source-level names. The match is deliberately narrow: only
//! `alloc::vec::Vec` (and `alloc::collections::vec_deque::VecDeque`)
//! methods named `new`, `with_capacity`, `push`/`push_back`/`push_front`,
//! `pop`/`pop_front`/`pop_back`, `clear`, `swap_remove`, `remove`,
//! `insert`, `retain`, `len`, `index`/`index_mut`, `from_elem`/
//! `from_elem_global`. Non-container std calls are handled separately by
//! [`classify`] (panic/abort family and `unwrap`/`expect`).
//!
//! # Contract status
//!
//! Every applied model emits a [`LibraryModelRef`] + [`Evidence`] and an
//! open [`Assumption`] (`library_contract:<api>`), because the IR's
//! [`ac_frontend::OpaqueCost`] deliberately carries no unconditional
//! finite claim: the modeled cost is *conditional* on the pinned
//! contract, exactly as §7.4 requires ("モデルは解決済み API ID・型・
//! ライブラリ版・実行設定に結び付ける"). Results stay conditional
//! until the assumption is discharged.
//!
//! # Delta rules (§6.2.1)
//!
//! `push`/`insert` = +1 element; `pop`/`swap_remove`/`remove` = −1 on
//! success; failed `pop` = 0; `clear` = reset to empty; `retain` =
//! unknown decrease in `[0, len]`; `swap_remove`/`remove`/`insert` can
//! panic on out-of-range index → `may_abort` is set (index validity is
//! not proven here).

use ac_analysis::{
    Assumption, AssumptionPredicate, AssumptionState, AssumptionTier, DischargeBasis, Evidence,
    EvidenceKind,
};
use ac_frontend::{CallTarget, Type};

use crate::domain::{AbsValue, AllocId, AllocInfo, AllocKind, AllocRef};
use crate::range::ScalarRange;
use crate::sexpr::SExpr;
use crate::state::AbsState;

/// Crates shipped inside the pinned analysis toolchain
/// (`ac_llbc_extract::charon::TOOLCHAIN_VERSION` = `nightly-2026-11-25`).
/// Their standard-library contract is fixed by that toolchain, so a
/// `library_contract:*` assumption on a sysroot path discharges via
/// [`DischargeBasis::ContractPinned`] once the model itself is the
/// pinned contract (issue #289, RA2-6a). Bumping the analysis
/// toolchain requires re-validating these models — the pin is the
/// contract's version identity.
const SYROOT_CONTRACT_CRATES: &[&str] = &["alloc", "core", "std"];

/// Discharge state for a `library_contract` assumption on the resolved
/// API `path`: sysroot crates are pinned by the analysis toolchain;
/// third-party crates discharge once their `LibraryRef.version` is a
/// concrete pin (e.g. resolved from `Cargo.lock` during extraction —
/// `"unknown"` stays [`AssumptionState::Unverified`]). The pinned
/// `name:version` is recorded in the assumption's parameters, so the
/// discharge is auditable against the exact contract identity.
fn library_contract_state(
    path: &str,
    library: Option<&ac_frontend::LibraryRef>,
) -> AssumptionState {
    let crate_name = path.split("::").next().unwrap_or_default();
    let pinned = SYROOT_CONTRACT_CRATES.contains(&crate_name)
        || library.is_some_and(|lib| !lib.version.is_empty() && lib.version != "unknown");
    if pinned {
        AssumptionState::Discharged {
            basis: DischargeBasis::ContractPinned,
        }
    } else {
        AssumptionState::Unverified
    }
}

/// Which container operation a recognized call performs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerOp {
    /// `Vec::new` / `Vec::with_capacity` / `VecDeque` equivalents —
    /// produces a fresh empty container.
    New,
    /// `push` — append one element (+1).
    Push,
    /// `pop` — remove last (−1 on success, 0 on empty).
    Pop,
    /// `clear` — remove all elements.
    Clear,
    /// `swap_remove` — remove element at index (−1; panics on OOB).
    SwapRemove,
    /// `remove` — remove element at index shifting (−1; panics on OOB).
    Remove,
    /// `insert` — insert at index (+1; panics on OOB).
    Insert,
    /// Set/map `insert` — may-dedup insert: the length grows by `{0,1}`,
    /// expressible only on the may-upper-bound channel (#360).
    DedupInsert,
    /// Set/map `entry(k)` — produces an `Entry` handle modeled as
    /// [`AbsValue::Member`] of the map alloc so `and_modify`/`or_insert*`
    /// can resolve the map for length accounting (#364).
    Entry,
    /// `Entry::and_modify` — returns the handle unchanged; never inserts,
    /// so no length delta (#364).
    EntryModify,
    /// `Entry::{or_insert, or_insert_with, or_insert_with_key,
    /// or_default}` — may-insert: same `{0,1}` growth channel as
    /// [`ContainerOp::DedupInsert`], recorded on the entry's map (#364).
    EntryInsert,
    /// `retain` — keep subset (−k, k unknown in `[0, len]`).
    Retain,
    /// `len` — read the container length (non-mutating).
    Len,
    /// `index`/`index_mut` — element access (panics on OOB; produces a
    /// member reference for nested containers).
    Index,
    /// `from_elem`/`from_elem_global` — `vec![elem; n]` construction.
    FromElem,
}

/// A recognized container call.
#[derive(Debug, Clone)]
pub struct ContainerCall {
    /// The operation.
    pub op: ContainerOp,
    /// Resolved callee path (for evidence/assumption ids).
    pub path: String,
    /// Element type argument when recoverable from the path/type.
    pub elem: Option<Type>,
    /// Whether the callee is `VecDeque` (same delta rules, different
    /// capacity contract — noted in evidence).
    pub deque: bool,
}

/// Recognizes `path` as a modeled container operation. Returns `None`
/// for anything outside the narrow whitelist.
#[must_use]
pub fn recognize(path: &str) -> Option<ContainerCall> {
    let (container, method) = path.rsplit_once("::")?;
    // Both path shapes occur in the wild: `alloc::vec::Vec<T>::push`
    // (type-qualified) and `alloc::vec::push` (module-qualified, as
    // emitted for `OpaqueCall` targets by the llbc lowering).
    let is_vec = container.contains("vec::Vec")
        || container.ends_with("::vec")
        || container == "vec"
        || container.ends_with("::Vec")
        || container == "Vec"
        || container.contains("vec_deque");
    // Ordered sets/maps (`alloc::collections::btree::*`,
    // `std::collections::btree::*`) and hash sets/maps
    // (`std::collections::hash::*`, `hashbrown::*`) share the
    // length-tracking contract but dedup on `insert` (#360).
    let is_setmap = container.contains("BTreeSet")
        || container.contains("HashSet")
        || container.contains("BTreeMap")
        || container.contains("HashMap")
        || container.contains("btree::set")
        || container.contains("btree::map")
        || container.contains("hash::set")
        || container.contains("hash::map");
    if !is_vec && !is_setmap {
        return None;
    }
    let deque = container.contains("vec_deque") || container.contains("VecDeque");
    // Set/map ops are a strict subset: constructors, the may-dedup
    // `insert`, and the `entry` chain (`entry`/`and_modify`/`or_insert*`)
    // are modeled. `remove`/`retain`/`clear` take different signatures
    // and may-semantics than the Vec ops, `len` stays on the
    // `is_slice_len_path` channel, and `VacantEntry`/`OccupiedEntry`
    // methods are unmodeled — everything else falls through to opaque
    // handling (#360, #364).
    if is_setmap {
        let is_entry_type = container.contains("Entry") || container.contains("entry");
        let op = match method {
            "new" | "with_hasher" | "with_capacity_and_hasher" | "default" => ContainerOp::New,
            "insert" => ContainerOp::DedupInsert,
            "entry" if !is_entry_type => ContainerOp::Entry,
            "or_insert" | "or_insert_with" | "or_insert_with_key" | "or_default"
                if is_entry_type =>
            {
                ContainerOp::EntryInsert
            }
            "and_modify" if is_entry_type => ContainerOp::EntryModify,
            _ => return None,
        };
        return Some(ContainerCall {
            op,
            path: path.to_owned(),
            elem: None,
            deque,
        });
    }
    let op = match method {
        "new" | "with_capacity" => ContainerOp::New,
        "push" | "push_back" | "push_front" => ContainerOp::Push,
        "pop" | "pop_front" | "pop_back" => ContainerOp::Pop,
        "clear" => ContainerOp::Clear,
        "swap_remove" => ContainerOp::SwapRemove,
        "remove" => ContainerOp::Remove,
        "insert" => ContainerOp::Insert,
        "retain" => ContainerOp::Retain,
        "len" => ContainerOp::Len,
        "index" | "index_mut" => ContainerOp::Index,
        "from_elem" | "from_elem_global" => ContainerOp::FromElem,
        _ => return None,
    };
    Some(ContainerCall {
        op,
        path: path.to_owned(),
        elem: None,
        deque,
    })
}

/// How a non-container external call behaves with respect to
/// termination and abnormal exit, per the pinned std contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimpleCall {
    /// Never returns: the panic/abort family (`core::panicking::*`,
    /// `unwrap_failed`, `expect_failed`, alloc-error handling,
    /// `std::process::abort`).
    Diverging,
    /// Returns normally or panics (`unwrap`/`expect`): O(1) library
    /// work, `may_abort` set, cost/termination otherwise clean.
    MayAbort,
    /// Pure O(1) intrinsic that never panics and never diverges
    /// (`core::intrinsics::*_with_overflow`): produces an unknown
    /// value, poisons nothing.
    Pure,
    /// Pure O(1) std helper that never panics and never diverges —
    /// `Deref`/`DerefMut` shims, `String::new`/`clear`,
    /// `str::as_bytes`, … The produced payload is data-dependent, so
    /// the value is `Unknown`, but cost and termination stay clean.
    Cheap,
    /// std I/O and formatting machinery (`std::io::*`,
    /// `std::fmt::*`, `core::fmt::*`): O(1) handle operations whose
    /// cost and termination are *environment contracts* — stdin is
    /// finite, writes succeed. Recorded as an explicit assumption
    /// rather than silently claimed (issue #217).
    Environment,
}

/// Classifies well-known non-container std calls whose divergence
/// behavior is pinned by the std contract. Returns `None` for anything
/// unrecognized — the caller falls back to opaque handling.
///
/// Only `core::`/`std::`/`alloc::` paths plus the unambiguous external
/// crate prefixes (`proconio::`, `num_traits::`, `num_integer::`)
/// qualify so user symbols with colliding suffixes are never
/// misclassified.
#[must_use]
pub fn classify(path: &str) -> Option<SimpleCall> {
    // Foreign-crate prefixes are gated first: `proconio`,
    // `num-traits`, and `num-integer` are unambiguous (user symbols
    // cannot collide with an external crate path), but leaves not
    // listed there return `None` rather than falling through to the
    // std rules.
    if path.starts_with("proconio::")
        || path.starts_with("num_traits::")
        || path.starts_with("num_integer::")
    {
        return classify_foreign(path);
    }
    let std_path =
        path.starts_with("core::") || path.starts_with("std::") || path.starts_with("alloc::");
    if !std_path {
        return None;
    }
    if path.starts_with("core::panicking::")
        || path.ends_with("::unwrap_failed")
        || path.ends_with("::expect_failed")
        || path.ends_with("::handle_alloc_error")
        || path == "std::process::abort"
    {
        return Some(SimpleCall::Diverging);
    }
    if path.ends_with("::unwrap") || path.ends_with("::expect") {
        return Some(SimpleCall::MayAbort);
    }
    // `*_with_overflow` intrinsics return `(value, overflowed)` and
    // never trap — the non-panicking counterpart of checked arithmetic.
    if path.starts_with("core::intrinsics::") && path.ends_with("_with_overflow") {
        return Some(SimpleCall::Pure);
    }
    // std I/O + formatting: every `std::io`/`fmt` entry point lowers
    // to O(1) handle operations; their cost and termination are
    // environment contracts, recorded as assumptions by the caller.
    // `core::io`/`alloc::io` cover the no-std I/O traits and buffered
    // writers (`Write::write_fmt`, `BufWriter::flush`, …).
    if path.starts_with("std::io::")
        || path.starts_with("std::fmt::")
        || path.starts_with("core::fmt::")
        || path.starts_with("core::io::")
        || path.starts_with("alloc::io::")
    {
        return Some(SimpleCall::Environment);
    }
    // `core::cmp` (`min`/`max`/`clamp`/`Ordering` helpers) and
    // `core::num` (`abs_diff`, `int_log2`, …) are pure O(1).
    if path.starts_with("core::cmp::") || path.starts_with("core::num::") {
        return Some(SimpleCall::Cheap);
    }
    // `bool::then_some` is eager (the value is already computed);
    // `bool::then`/`option::map_or`/`unwrap_or_else` take lazy
    // closures whose cost is not modeled — deliberately excluded.
    // `option::unwrap_or` returns an already-computed default: O(1),
    // never panics. `slice::first`/`last` are O(1) endpoint reads.
    if matches!(
        path,
        "core::bool::then_some"
            | "core::option::unwrap_or"
            | "core::slice::first"
            | "core::slice::last"
            | "core::slice::get"
            | "core::slice::get_mut"
            | "core::slice::split_at_unchecked"
            // `?`-desugared `Try::branch`/`FromResidual` shims and the
            // `must_use`/`Default::default`/`Option::copied` helpers:
            // all O(1) discriminant checks, wraps, or trivial
            // constructors that never panic or diverge.
            | "core::result::branch"
            | "core::result::from_residual"
            | "core::option::branch"
            | "core::option::from_residual"
            | "core::option::copied"
            | "core::hint::must_use"
            | "core::default::Default::default"
            // `Default::default()` reached through the trait-shim path
            // and scalar/container `Option`/`Result` reads that never
            // invoke user code: `is_some`, `unwrap_or_default` (the
            // hidden `Default::default` is O(1) for every std type in
            // the pinned contract), `Into::into`-free numeric `From`,
            // `Range::contains`, tuple ordering, and the O(1)
            // container surface (`Vec::default`, `String::is_empty`,
            // `VecDeque::{is_empty,front}`).
            | "core::default::default"
            | "core::option::is_some"
            | "core::option::unwrap_or_default"
            | "core::result::unwrap_or"
            | "core::convert::num::from"
            | "core::ops::range::contains"
            | "core::tuple::lt"
            | "alloc::vec::default"
            | "alloc::string::is_empty"
            | "alloc::collections::vec_deque::is_empty"
            | "alloc::collections::vec_deque::front"
            // Marker/ZST `Hash` impls reached through derived `Hash`
            // on phantom-data fields (`MinMonoid<T>(Infallible,
            // PhantomData<fn() -> T>)` et al.): hashing a marker type
            // writes nothing — pure O(1).
            | "core::marker::hash"
            // `Box`/`Vec` spare-capacity internals reached through
            // `Vec::with_capacity`/`spare_capacity_mut` and the
            // `vec!` macro: uninit allocation and pointer writes are
            // O(1) under the pinned alloc contract.
            | "alloc::boxed::new_uninit"
            | "alloc::boxed::box_new"
            | "alloc::boxed::box_assume_init"
            | "alloc::boxed::box_assume_init_into_vec_unsafe"
    ) {
        return Some(SimpleCall::Cheap);
    }
    // `split_at`/`split_at_mut` panic when `mid > len` — O(1) work,
    // may panic (same tier as `unwrap`). Slice/Vec/VecDeque/String
    // indexing and `<[T]>::swap` are likewise O(1) bounds-checked
    // accesses that may panic. Only the impl-*module* forms are
    // listed: `alloc::vec::index`/`index_mut` and
    // `alloc::collections::vec_deque::index`/`index_mut` *themselves*
    // are the §6.2.1 container-op paths claimed by `recognize`, and
    // `::Vec::`/`::VecDeque::` impl paths likewise — only the
    // `::index::`/`::index_mut::` module forms (and `core::slice::
    // index::*`, incl. `slice_index` for range indexing) are O(1)
    // `MayAbort` here.
    if path.starts_with("core::slice::index")
        // `[T; N]` indexing is the same O(1) bounds-checked access as
        // slice indexing (`core::array::index`/`index_mut`).
        || path.starts_with("core::array::index")
        || path.starts_with("alloc::vec::index::")
        || path.starts_with("std::vec::index::")
        || path.starts_with("alloc::collections::vec_deque::index::")
        || path.starts_with("alloc::string::index::")
        || path.starts_with("core::str::index::")
        || matches!(
            path,
            "core::slice::split_at" | "core::slice::split_at_mut" | "core::slice::swap"
        )
    {
        return Some(SimpleCall::MayAbort);
    }
    // `core::ops::arith` trait ops reached through generic calls like
    // `core::ops::arith::sub` (the `Sub::sub` shim): O(1) on every
    // scalar type. `div`/`rem` may panic on division by zero and
    // `shl`/`shr` on overshift under checked builds — modeled
    // [`SimpleCall::MayAbort`] like `unwrap` (O(1), may panic, no
    // divergence, no cost poison).
    if let Some(rest) = path.strip_prefix("core::ops::arith::") {
        return match rest.rsplit("::").next().unwrap_or(rest) {
            "div" | "rem" | "shl" | "shr" | "div_assign" | "rem_assign" | "shl_assign"
            | "shr_assign" => Some(SimpleCall::MayAbort),
            "add" | "sub" | "mul" | "neg" | "bitand" | "bitor" | "bitxor" | "add_assign"
            | "sub_assign" | "mul_assign" | "bitand_assign" | "bitor_assign" | "bitxor_assign" => {
                Some(SimpleCall::Cheap)
            }
            _ => None,
        };
    }
    // Pure O(1) helpers: `Deref`/`DerefMut` shims (`Vec → [T]`,
    // `String → str`), trivial constructors/clear, `str::as_bytes`.
    // Exact paths/suffixes only — never `::new`/`::len` broadly, which
    // would shadow container models.
    if is_cheap_path(path) {
        return Some(SimpleCall::Cheap);
    }
    None
}

/// Classifies the unambiguous foreign-crate prefixes gated by
/// [`classify`]: `proconio`, `num-traits`, and `num-integer`.
///
/// `proconio` — the de-facto stdin library in competitive Rust:
/// `source::read`/`marker::read`/the stdin lock perform blocking
/// I/O, an environment contract exactly like `std::io` (stdin is
/// finite, reads terminate); `is_stdin_empty` is an O(1) probe of
/// buffered/locked state. The `proconio::` prefix is unambiguous —
/// user symbols cannot collide with an external crate path.
///
/// `num-traits`/`num-integer` scalar helpers used pervasively by
/// library code (`acl`, `proconio` internals, user modules):
/// comparisons/sign/abs are O(1); `gcd`/`lcm`/`pow`/`extended_gcd`
/// are `O(log)` with a ≤128-iteration bound on machine integers —
/// constant under the pinned contract. `*_floor`/`*_rem` family
/// panics on division by zero → [`SimpleCall::MayAbort`].
fn classify_foreign(path: &str) -> Option<SimpleCall> {
    if path.starts_with("proconio::") {
        return match path.rsplit("::").next() {
            Some("is_stdin_empty") => Some(SimpleCall::Cheap),
            Some("read" | "read_line" | "__acquire_global_stdin_lock") => {
                Some(SimpleCall::Environment)
            }
            _ => None,
        };
    }
    match path.rsplit("::").next().unwrap_or_default() {
        "div_floor" | "mod_floor" | "div_mod_floor" | "div_rem" | "div_ceil" => {
            Some(SimpleCall::MayAbort)
        }
        "abs" | "abs_sub" | "signum" | "is_zero" | "is_positive" | "is_negative" | "is_one"
        | "is_even" | "is_odd" | "one" | "zero" | "pow" | "gcd" | "lcm" | "extended_gcd"
        | "min" | "max" | "clamp" | "midpoint" => Some(SimpleCall::Cheap),
        _ => None,
    }
}

/// Whether `path` is a pure O(1) std helper with no panic or
/// divergence risk (see [`SimpleCall::Cheap`]).
fn is_cheap_path(path: &str) -> bool {
    let std_path =
        path.starts_with("core::") || path.starts_with("std::") || path.starts_with("alloc::");
    if !std_path {
        return false;
    }
    // `<T> as Deref(::Mut)>::deref(_mut)` — O(1) pointer unwraps.
    if path.ends_with("::deref") || path.ends_with("::deref_mut") {
        return true;
    }
    // Trait "view" methods reached through trait dispatch: the LLBC
    // lowering records them as `<trait def path>::<method>` (e.g.
    // `core::convert::AsRef::as_ref`), and resolved impls of the same
    // traits share the contract. All are O(1) ref/slice unwraps under
    // the pinned std contract; the `library_contract` assumption is
    // recorded by the caller either way.
    if path.ends_with("::AsRef::as_ref")
        || path.ends_with("::AsMut::as_mut")
        || path.ends_with("::Borrow::borrow")
        || path.ends_with("::BorrowMut::borrow_mut")
        || path.ends_with("::Deref::deref")
        || path.ends_with("::DerefMut::deref_mut")
        || path.ends_with("::RangeBounds::start_bound")
        || path.ends_with("::RangeBounds::end_bound")
    {
        return true;
    }
    // HashMap/HashSet O(1) field reads: `is_empty`/`capacity` read
    // fields. Constructors (`new`/`with_*`/`default`) are *not* here —
    // `recognize` claims them as tracked allocations (#360), and `len`
    // stays on the symbolic-length channel.
    if path.starts_with("std::collections::hash::")
        && matches!(path.rsplit("::").next(), Some("is_empty" | "capacity"))
    {
        return true;
    }
    // `BinaryHeap` O(1) surface: constructors, `peek` (top element).
    if path.starts_with("alloc::collections::binary_heap::")
        && matches!(
            path.rsplit("::").next(),
            Some("new" | "with_capacity" | "peek")
        )
    {
        return true;
    }
    // `String` O(1) helpers: `as_str` view, trivial constructors,
    // `push`/`pop` (amortized O(1) like `Vec::push`).
    if (path.starts_with("alloc::string::") || path.starts_with("std::string::"))
        && matches!(
            path.rsplit("::").next(),
            Some("as_str" | "default" | "push" | "pop")
        )
    {
        return true;
    }
    matches!(
        path,
        "alloc::string::new"
            | "alloc::string::String::new"
            | "alloc::string::clear"
            | "core::str::as_bytes"
            | "core::str::as_ptr"
            | "alloc::vec::Vec::as_ptr"
            | "alloc::vec::Vec::as_mut_ptr"
    )
}

/// Records the pinned-contract assumption + evidence for a
/// [`SimpleCall`]-classified external call (same `library_contract:*`
/// discipline as container ops).
pub fn record_simple_contract(
    state: &mut AbsState,
    path: &str,
    library: Option<&ac_frontend::LibraryRef>,
) {
    record_classified_contract(
        state,
        path,
        library,
        library_contract_state(path, library),
        "call is O(1) and may panic per the pinned std contract",
        &format!("std call {path} classified as simple (O(1), may panic)"),
    );
}

/// Contract record for [`SimpleCall::Cheap`] calls: pure O(1), no
/// panic, no divergence.
pub fn record_cheap_contract(
    state: &mut AbsState,
    path: &str,
    library: Option<&ac_frontend::LibraryRef>,
) {
    record_classified_contract(
        state,
        path,
        library,
        library_contract_state(path, library),
        "call is pure O(1) per the pinned std contract",
        &format!("std call {path} classified as cheap (pure O(1))"),
    );
}

/// Classifies `llbc.*` opaque operations emitted by the LLBC
/// lowering that carry no embedded [`ac_frontend::OpaqueCall`]. Most
/// `llbc.*` ops are genuine unknowns (malformed rvalues, statement
/// fallbacks) and stay `None`; the ones listed here are pure O(1)
/// IR-level artifacts whose cost/termination is fixed by the pinned
/// lowering contract — e.g. `llbc.rvalue::ref` materializes a
/// reference (address computation only) when the place cannot be
/// represented as a tracked [`InstrKind::Ref`](ac_frontend::InstrKind::Ref).
///
/// Returns the [`SimpleCall`] contract to apply, or `None`.
#[must_use]
pub fn classify_llbc_op(operation: &str) -> Option<SimpleCall> {
    match operation {
        // Reference materialization / operand copy / scalar unary ops:
        // pure O(1) IR-level artifacts (type-size copies are O(1) in
        // the input). `llbc.rvalue::repeat` ([elem; n]) and
        // `llbc.unop::vtable_lookup` (dynamic dispatch) are *not* O(1)
        // or not pure — deliberately excluded.
        "llbc.rvalue::ref"
        | "llbc.rvalue::use"
        | "llbc.rvalue::raw_ptr"
        | "llbc.unop::not"
        | "llbc.unop::neg" => return Some(SimpleCall::Cheap),
        _ => {}
    }
    // Unlowerable-operand / malformed fallbacks and opaque constant
    // materialization (`llbc.call::arg`, `llbc.const`,
    // `llbc.binop::*`, `llbc.aggregate::*`, `llbc.unop::{operand,
    // malformed}`, `llbc.rvalue::malformed`, `llbc.nullary`,
    // `llbc.discriminant`): the lowering emits these when a subterm
    // cannot be represented, and each one *produces an opaque
    // `Unknown`-typed value in O(1) and returns*. Only the
    // cost/termination contract is claimed here — the produced value
    // stays `AbsValue::unknown()`, so downstream dataflow remains
    // conservative (issue #217).
    if matches!(
        operation,
        "llbc.call::arg"
            | "llbc.const"
            | "llbc.nullary"
            | "llbc.discriminant"
            | "llbc.rvalue::malformed"
            | "llbc.unop::operand"
            | "llbc.unop::malformed"
            | "llbc.binop::operand"
            | "llbc.binop::malformed"
            | "llbc.binop::cmp"
            | "llbc.aggregate"
            | "llbc.aggregate::operand"
            | "llbc.aggregate::malformed"
    ) || operation.starts_with("llbc.binop::")
        || operation.starts_with("llbc.aggregate::")
    {
        return Some(SimpleCall::Cheap);
    }
    None
}

/// Contract record for a recognized `llbc.*` opaque op (see
/// [`classify_llbc_op`]): pure O(1) per the pinned lowering contract.
/// The op semantics are fixed by the pinned analysis toolchain
/// (`ac_llbc_extract::charon::TOOLCHAIN_VERSION`) together with this
/// crate's own lowering model, so the `library_contract` assumption
/// discharges via [`DischargeBasis::ContractPinned`] — the same basis
/// as sysroot contracts (issue #289, RA2-6a).
pub fn record_llbc_contract(state: &mut AbsState, operation: &str) {
    record_classified_contract(
        state,
        operation,
        None,
        AssumptionState::Discharged {
            basis: DischargeBasis::ContractPinned,
        },
        "IR-level op is pure O(1) per the pinned lowering contract",
        &format!("llbc op {operation} classified as cheap (pure O(1))"),
    );
}

/// Contract record for [`SimpleCall::Environment`] calls: O(1)
/// handle operations whose cost and termination are environment
/// contracts (finite stdin, successful writes).
pub fn record_env_contract(
    state: &mut AbsState,
    path: &str,
    library: Option<&ac_frontend::LibraryRef>,
) {
    record_classified_contract(
        state,
        path,
        library,
        library_contract_state(path, library),
        "call cost/termination is an environment contract (finite input, successful I/O)",
        &format!("std call {path} classified as environment-contract I/O"),
    );
}

fn record_classified_contract(
    state: &mut AbsState,
    path: &str,
    library: Option<&ac_frontend::LibraryRef>,
    discharge: AssumptionState,
    residual: &str,
    summary: &str,
) {
    let mut params = std::collections::BTreeMap::new();
    params.insert("api".to_owned(), path.to_owned());
    if let Some(lib) = library {
        params.insert(
            "library".to_owned(),
            format!("{}:{}", lib.name, lib.version),
        );
    }
    state.assume(Assumption {
        id: format!("library_contract:{path}"),
        tier: AssumptionTier::EnvironmentContract,
        predicate: AssumptionPredicate {
            kind: "library_contract".to_owned(),
            parameters: params,
        },
        state: discharge,
        depends_on: Vec::new(),
        residuals: vec![residual.to_owned()],
    });
    state.evidence.push(Evidence {
        kind: EvidenceKind::LibraryContract,
        summary: summary.to_owned(),
        span: None,
    });
}

/// Iterator operations modeled beyond the container whitelist:
/// `into_iter` on `core::ops::range::Range` produces
/// [`AbsValue::IterRange`] (O(1)); `core::iter::range::next` advances
/// the iterator in place and yields an `Option` payload modeled as a
/// one-element [`AbsValue::Tuple`] (O(1), may yield `None` — the
/// `Option` discriminant is not tracked, matching the may-analysis
/// discipline).
///
/// Std iterator *constructors* (`<[_]>::iter`, `str::chars`,
/// `str::split_whitespace`, collection `iter`/`into_iter`, `once`,
/// count-preserving/reducing `Iterator` adapters, `Range::new`) are
/// modeled as O(1) producers of [`AbsValue::IterRange`]. When the
/// source length is not tracked, the exclusive `end` is a fresh
/// symbolic `usize` variable: every terminating iteration count is
/// bounded by `usize::MAX`, so the interval evaluation stays a sound
/// over-approximation while keeping the trip count symbolic (issue
/// #217 — the previous `Unknown` result made every such loop
/// unanalyzable).
///
/// Returns `Some(AbsValue)` for recognized iterator paths, `None`
/// otherwise (caller falls back to opaque handling).
#[must_use]
pub fn iter_apply(
    state: &mut AbsState,
    function: &ac_frontend::Function,
    path: &str,
    args: &[ac_frontend::ValueId],
    instr: &ac_frontend::Instr,
) -> Option<AbsValue> {
    match path {
        // `IntoIterator::into_iter` shims and concrete `into_iter`
        // methods: `Range`, Vec/slice/collection iterators, and
        // iterator-identity (`it.into_iter()`).
        p if is_into_iter_path(p) => Some(into_iter_value(state, function, args)),
        // `core::ops::range::new(start, end)` — the `Range` struct
        // constructor; produces the `(start, end)` tuple that
        // [`into_iter_value`] turns into an [`AbsValue::IterRange`].
        "core::ops::range::new" => Some(range_new_value(state, args)),
        // `core::iter::sources::once::once` and the `core::iter::once`
        // free-function re-export — exactly one element.
        "core::iter::sources::once::once" | "core::iter::once" => Some(AbsValue::IterRange {
            current: SExpr::Const(0),
            end: SExpr::Const(1),
        }),
        // `core::iter::sources::empty::empty` / the `core::iter::empty`
        // free function — yields nothing.
        "core::iter::sources::empty::empty" | "core::iter::empty" => Some(AbsValue::IterRange {
            current: SExpr::Const(0),
            end: SExpr::Const(0),
        }),
        // Iterator constructors whose yield count is not statically
        // tracked (`slice::iter`, `str::chars`, `split_whitespace`,
        // collection `iter`, …): a tracked container receiver yields
        // its `len_expr`; anything else gets a fresh symbolic end.
        p if is_iter_ctor_path(p) => Some(iter_ctor_value(state, args)),
        // `Iterator` adapters: count-preserving/reducing adapters
        // propagate the inner range; `chain` sums both; `flat_map`/
        // `flatten` get a fresh symbolic end. Consuming methods
        // (`collect`, `sum`, `fold`, …) return `None` here so the
        // caller keeps the opaque-cost treatment.
        p if is_iter_adapter_path(p) => adapter_iter_value(state, path, args),
        // Collection constructors from an iterable
        // (`std::collections::hash::set::from_iter`,
        // `alloc::vec::from_iter`, …): consuming adapters whose
        // result is a tracked container of `rem` elements.
        p if is_from_iter_collection_path(p) => Some(from_iter_value(state, function, path, args)),
        // Concrete adapter-type paths (`core::iter::adapters::map::
        // try_fold`, `enumerate::fold`, `copied::fold`, …): the same
        // consuming-adapter contract as the `Iterator::` trait paths
        // when the leaf names a consuming method.
        p if is_iter_concrete_consuming_path(p) => Some(consuming_adapter_value(state, path, args)),
        // `<Range as Iterator>::next` and every other modeled
        // iterator `next` (`slice`, `str`, collection, adapter,
        // `itertools::adaptors::next`): all advance an
        // [`AbsValue::IterRange`] cell by one.
        p if is_iter_next_path(p) => Some(range_next_value(state, function, args, instr)),
        // `itertools` adapter/consuming methods (`Itertools::join`,
        // `collect_vec`, `unique`, `sorted_by`, `powerset`, …): the
        // same contracts as the `Iterator` models — count-preserving
        // adapters propagate the inner range (sound: they yield ≤
        // remaining), unbounded-shape adapters (`powerset`,
        // `tuple_combinations`, `cartesian_product`, `k_smallest`,
        // …) and `chain`-family get a fresh symbolic end, consuming
        // methods charge per-element steps. Ordered after
        // `is_iter_next_path` so `itertools::adaptors::next` keeps
        // the receiver-advance model.
        p if p.starts_with("itertools::") => itertools_value(state, path, args),
        // `<[T]>::len` — a pure O(1) read of the slice fat pointer's
        // length. Modeled as a fresh symbolic variable `slen_{id}`
        // (registered in `var_ranges`) so loop-bound recovery can
        // express `while i < xs.len()` trips parametrically. The same
        // name is reconstructed by `loopbound` from the produced
        // `ValueId`, keeping analysis and execution consistent.
        p if is_slice_len_path(p) => Some(slice_len_value(state, function, instr, args)),
        _ => None,
    }
}

/// Whether `path` is an `IntoIterator::into_iter` implementation under
/// the std prefixes (`core::iter::traits::collect::into_iter`,
/// `alloc::vec::into_iter`, `alloc::collections::vec_deque::into_iter`,
/// `std::collections::hash::map::into_iter`, …).
pub(crate) fn is_into_iter_path(path: &str) -> bool {
    path.ends_with("::into_iter")
        && (path.starts_with("core::") || path.starts_with("alloc::") || path.starts_with("std::"))
}

/// Whether `path` constructs an iterator whose yield count is bounded
/// only by its (untracked) source length: slice/collection `iter`
/// methods, `str` splitting/casing iterators, and slice
/// chunk/window iterators.
fn is_iter_ctor_path(path: &str) -> bool {
    let std_path =
        path.starts_with("core::") || path.starts_with("alloc::") || path.starts_with("std::");
    if !std_path {
        return false;
    }
    // `<[T]>::iter`, `<[T]>::iter_mut`, `Vec::iter`, `VecDeque::iter`,
    // `BTreeMap::iter`, `HashMap::iter`, `HashSet::iter`, … — every
    // std `::iter`/`::iter_mut` method returns an iterator.
    if path.ends_with("::iter") || path.ends_with("::iter_mut") {
        return true;
    }
    // `str` iterator constructors.
    if let Some(method) = path.strip_prefix("core::str::") {
        return matches!(
            method,
            "split_whitespace"
                | "split_ascii_whitespace"
                | "chars"
                | "char_indices"
                | "bytes"
                | "lines"
                | "split"
                | "rsplit"
                | "split_terminator"
                | "rsplit_terminator"
                | "split_inclusive"
                | "matches"
                | "match_indices"
        );
    }
    // BTree range/key/value views construct iterators whose yield
    // count is bounded only by the (untracked) map size: `range`,
    // `keys`, `values`, `upper_bound`, `lower_bound`. (`iter` is
    // already caught by the `::iter` suffix rule above; `next` on the
    // produced iterator is covered by `is_iter_next_path`.)
    if path.starts_with("alloc::collections::btree::")
        || path.starts_with("std::collections::btree::")
    {
        return matches!(
            path.rsplit("::").next(),
            Some("range" | "keys" | "values" | "upper_bound" | "lower_bound")
        );
    }
    // HashMap/HashSet key/value views: same untracked-size iterator
    // contract as the BTree views (`iter` itself is caught above).
    if path.starts_with("std::collections::hash::") {
        return matches!(path.rsplit("::").next(), Some("keys" | "values" | "drain"));
    }
    // `BinaryHeap::drain` yields every element — untracked count.
    if path == "alloc::collections::binary_heap::drain" {
        return true;
    }
    // Slice chunk/window/split iterators.
    if matches!(
        path,
        "core::slice::chunks"
            | "core::slice::chunks_exact"
            | "core::slice::windows"
            | "core::slice::split"
            | "core::slice::rsplit"
    ) {
        return true;
    }
    // `core::iter::sources` infinite/lazy constructors: `repeat`,
    // `repeat_with`, `successors`, `from_fn` produce iterators whose
    // yield count is bounded only by the consumer — the same
    // symbolic-`usize` contract as every other untracked source.
    // (`once`/`empty` are matched exactly in [`iter_apply`] before this
    // predicate is consulted.)
    if path.starts_with("core::iter::sources::") {
        return matches!(
            path.rsplit("::").next(),
            Some("repeat" | "repeat_with" | "successors" | "from_fn")
        );
    }
    // `core::iter`/`std::iter` free-function re-exports of the same
    // sources (`core::iter::repeat`, `std::iter::repeat_with`, …).
    if path.starts_with("core::iter::") || path.starts_with("std::iter::") {
        return matches!(
            path.rsplit("::").next(),
            Some("repeat" | "repeat_with" | "successors" | "from_fn")
        ) && path.matches("::").count() == 2;
    }
    false
}

/// Whether `path` is an `Iterator` trait adapter method
/// (`core::iter::traits::iterator::Iterator::{map,collect,…}`).
fn is_iter_adapter_path(path: &str) -> bool {
    path.starts_with("core::iter::traits::iterator::Iterator::")
}

/// Whether `path` names a *consuming* `Iterator` method on a concrete
/// adapter type (`core::iter::adapters::map::try_fold`,
/// `core::iter::adapters::enumerate::fold`,
/// `core::iter::adapters::copied::fold`, …) — the lowering records the
/// impl path rather than the trait path for these. The same shape
/// appears under `core::str::iter::`/`core::slice::iter::` (e.g.
/// `core::slice::iter::all`) and container-iterator impls
/// (`alloc::collections::…::Iter::fold`).
fn is_iter_concrete_consuming_path(path: &str) -> bool {
    (path.starts_with("core::iter::")
        || path.starts_with("core::str::iter::")
        || path.starts_with("core::slice::iter::")
        || path.starts_with("alloc::collections::"))
        && path.rsplit("::").next().is_some_and(is_consuming_iter_leaf)
}

/// Leaf names of consuming `Iterator` methods — shared by the
/// `Iterator::` trait-path arm and the concrete-adapter-path arm.
fn is_consuming_iter_leaf(name: &str) -> bool {
    matches!(
        name,
        "collect"
            | "sum"
            | "product"
            | "min"
            | "max"
            | "min_by"
            | "max_by"
            | "min_by_key"
            | "max_by_key"
            | "fold"
            | "try_fold"
            | "all"
            | "any"
            | "count"
            | "find"
            | "find_map"
            | "position"
            | "rposition"
            | "nth"
            | "last"
            | "for_each"
            | "try_for_each"
            | "partition"
            | "try_collect"
            | "cmp"
            | "partial_cmp"
            | "eq"
            | "ne"
            | "lt"
            | "le"
            | "gt"
            | "ge"
            | "is_sorted"
            | "sorted"
            | "collect_vec"
    )
}

/// Whether `path` is a slice/str search returning a *position* bounded
/// by the searched container (`partition_point`, `binary_search`,
/// …). The result is data-dependent but derives from the searched
/// content, so its provenance is the receiver's content origin rather
/// than the call site (#360).
pub(crate) fn is_position_search_path(path: &str) -> bool {
    path.starts_with("core::slice::")
        && matches!(
            path.rsplit("::").next(),
            Some(
                "partition_point"
                    | "partition_point_by"
                    | "binary_search"
                    | "binary_search_by"
                    | "binary_search_by_key"
            )
        )
}

/// Whether `path` is a container *removing* access used as a loop
/// guard (`while let Some(x) = q.pop_front()`): `Vec::pop` and
/// `VecDeque::pop_front`/`pop_back`. These are O(1) mutations of the
/// container itself — not iterator `next`s — but lower to the same
/// `Option`-producing opaque-call shape, so the loop-bound guard
/// chase recognizes them as drain producers (issue #395). Only
/// containers whose pop is already modeled O(1) by [`recognize`]
/// qualify: `BinaryHeap::pop`/`LinkedList` pops are O(log n)/unmodeled
/// and stay unrecognized here.
#[must_use]
pub fn is_drain_next_path(path: &str) -> bool {
    let Some((container, method)) = path.rsplit_once("::") else {
        return false;
    };
    if !matches!(method, "pop" | "pop_front" | "pop_back") {
        return false;
    }
    container.ends_with("::vec")
        || container == "vec"
        || container.contains("vec::Vec")
        || container.ends_with("::Vec")
        || container == "Vec"
        || container.contains("vec_deque")
}

/// Whether `path` is any modeled iterator `next`: the `Range`
/// specialization, slice/vec `into_iter` nexts, `str` iterator nexts,
/// `core::iter` adapter/source nexts, and BTree/Hash container
/// iterator nexts. Every recognized `next` must have an
/// [`iter_apply`] model — [`range_next_value`] — so the guard chase
/// and execution stay consistent.
pub(crate) fn is_iter_next_path(path: &str) -> bool {
    // `Range`/`RangeInclusive` nexts (`core::iter::range::next`, …).
    if path == "core::iter::range::next"
        || (path.ends_with("::next") && path.contains("iter::range"))
    {
        return true;
    }
    // Slice iterator nexts (`core::slice::iter::next`,
    // `core::slice::iter_mut::next`, `…::into_iter::next`).
    if path.starts_with("core::slice::iter") && path.ends_with("::next") {
        return true;
    }
    if path.ends_with("::next") && path.contains("into_iter") {
        return true;
    }
    // `str` iterator next (`Chars`, `SplitWhitespace`, `CharIndices`,
    // `Bytes`, … all lower to this path).
    if path == "core::str::iter::next" {
        return true;
    }
    // `core::iter` adapter/source nexts (`adapters::enumerate::next`,
    // `sources::once::next`, …).
    if path.starts_with("core::iter::") && path.ends_with("::next") {
        return true;
    }
    // `itertools::adaptors::next` — the free `next` helper lowers to
    // the same receiver-advance contract as the trait `next`s.
    if path == "itertools::adaptors::next" {
        return true;
    }
    // BTree/Hash container iterator nexts
    // (`alloc::collections::btree::set::next`,
    // `std::collections::hash::map::next`, …).
    (path.starts_with("alloc::collections::") || path.starts_with("std::collections::"))
        && path.ends_with("::next")
}

/// Whether `path` is a length query returning `usize` (`core::slice::len`,
/// `<[T]>::len`, `core::str::len`, `String::len`, `Vec::len`, …).
/// Only the length read is modeled — `is_empty` stays opaque. The
/// produced value is a fresh symbolic `usize` (`slen_{id}`), a sound
/// over-approximation for any terminating length.
pub(crate) fn is_slice_len_path(path: &str) -> bool {
    if !path.ends_with("::len") {
        return false;
    }
    path.contains("slice")
        || path.contains("::str::")
        || path.contains("string")
        || path.contains("vec")
        || path.contains("Vec")
        // O(1) length reads on hash containers and `BinaryHeap`:
        // `std::collections::hash::map::len`,
        // `std::collections::hash::set::len`,
        // `alloc::collections::binary_heap::len`,
        // `alloc::collections::btree::map::len`, …
        || path.starts_with("std::collections::hash::")
        || path.starts_with("alloc::collections::binary_heap::")
        || path.starts_with("alloc::collections::btree::")
        || path.starts_with("std::collections::btree::")
}

/// A fresh [`AbsValue::IterRange`] whose `end` is a new symbolic
/// `usize` variable: the universal over-approximation for an
/// iterator whose source length is not tracked (any terminating run
/// performs at most `usize::MAX` `next` calls).
fn fresh_iter_value(state: &mut AbsState, anchor: Option<ac_frontend::ValueId>) -> AbsValue {
    let range = ScalarRange::of_type(ac_frontend::IntTy::Usize);
    let end = state.fresh_sym_var(range);
    if let Some(arg) = anchor {
        anchor_var_origin(state, &end, arg);
    }
    AbsValue::IterRange {
        current: SExpr::Const(0),
        end: SExpr::var(end),
    }
}

/// `xs.iter()`/`chars()`/`split_*` constructors: a tracked container
/// receiver yields its `len_expr` as the end (input-derived iteration
/// counts stay expressed over correlated variables); untracked
/// sources — slices, strings, maps, sets — get the fresh symbolic
/// `usize` end of [`fresh_iter_value`].
fn iter_ctor_value(state: &mut AbsState, args: &[ac_frontend::ValueId]) -> AbsValue {
    if let Some(end) = args.first().and_then(|&a| container_len_ub_expr(state, a)) {
        return AbsValue::IterRange {
            current: SExpr::Const(0),
            end,
        };
    }
    fresh_iter_value(state, args.first().copied())
}

/// The `(current, end)` of the [`AbsValue::IterRange`] held by `arg`,
/// chasing `Ref` → cell indirections (an iterator moved behind `&mut`
/// still counts from where it was).
fn iter_range_of_value(state: &AbsState, arg: ac_frontend::ValueId) -> Option<(SExpr, SExpr)> {
    let mut abs = state.values.get(&arg)?.clone();
    for _ in 0..4 {
        match &abs {
            AbsValue::IterRange { current, end } => {
                return Some((current.clone(), end.clone()));
            }
            AbsValue::Ref(place) => match state.resolve_place(place) {
                crate::state::PlaceTarget::Cell(key) => abs = state.cell(&key)?,
                _ => return None,
            },
            _ => return None,
        }
    }
    None
}

/// Models an `Iterator` adapter call. Count-preserving and
/// count-reducing adapters (`map`, `enumerate`, `rev`, `filter`,
/// `copied`, `take`, `skip`, `zip`, …) propagate the inner iterator's
/// `(current, end)` — for reducing adapters the true remaining count
/// is `≤ end - current`, a sound over-approximation for upper bounds.
/// `chain` sums both remainders exactly. `flat_map`/`flatten` get a
/// fresh symbolic end. Consuming methods (`collect`, `sum`, `fold`,
/// …) charge `ADAPTER_PER_ELEMENT_STEPS * remaining` steps and yield
/// an unknown payload; `cycle` returns `None` (no finite claim).
fn adapter_iter_value(
    state: &mut AbsState,
    path: &str,
    args: &[ac_frontend::ValueId],
) -> Option<AbsValue> {
    let name = path.rsplit("::").next()?;
    match name {
        // Consuming methods (`collect`, `sum`, `fold`, …): the
        // adapter's internal per-element work (`next` + closure) is
        // not visible as IR instructions, so it is charged here as
        // `ADAPTER_PER_ELEMENT_STEPS * remaining` abstract steps —
        // an over-approximation since early-exit adapters
        // (`find`, `position`, `nth`) may stop sooner (issue #217).
        name if is_consuming_iter_leaf(name) => Some(consuming_adapter_value(state, path, args)),
        // Potentially non-terminating adapters: no finite claim.
        "cycle" => None,
        // `chain(self, other)`: yields all of `self` then all of
        // `other` — total `rem1 + rem2`.
        "chain" => {
            let rem = |state: &AbsState, arg: ac_frontend::ValueId| -> Option<SExpr> {
                let (current, end) = iter_range_of_value(state, arg)?;
                Some(
                    SExpr::NonNeg(Box::new(SExpr::Sub(Box::new(end), Box::new(current))))
                        .simplify(),
                )
            };
            match (args.first().copied(), args.get(1).copied()) {
                (Some(a), Some(b)) => match (rem(state, a), rem(state, b)) {
                    (Some(r1), Some(r2)) => Some(AbsValue::IterRange {
                        current: SExpr::Const(0),
                        end: SExpr::Add(Box::new(r1), Box::new(r2)).simplify(),
                    }),
                    _ => Some(fresh_iter_value(state, args.first().copied())),
                },
                _ => Some(fresh_iter_value(state, args.first().copied())),
            }
        }
        // `flat_map`/`flatten` yield a data-dependent number of items
        // per source element — only the `usize::MAX` bound is sound.
        "flat_map" | "flatten" => Some(fresh_iter_value(state, args.first().copied())),
        // Everything else under `Iterator::` that produces an
        // iterator preserves or reduces the source count: propagate
        // the inner `(current, end)`, falling back to the symbolic
        // `usize` end when the inner range is untracked.
        _ => match args.first().and_then(|&a| iter_range_of_value(state, a)) {
            Some((current, end)) => Some(AbsValue::IterRange { current, end }),
            None => Some(fresh_iter_value(state, args.first().copied())),
        },
    }
}

/// Per-element abstract-step constant charged for consuming
/// `Iterator` adapters: covers one `next` plus a typical closure
/// body and (for `collect`) the push, at pinned-contract fidelity.
/// Recorded as a `library_contract` assumption so the constant is
/// disclosed rather than silently claimed (issue #217).
const ADAPTER_PER_ELEMENT_STEPS: i128 = 16;

/// Models an `itertools` method (`itertools::Itertools::*` trait
/// paths and `itertools::adaptors::*` free functions). Three
/// contracts, mirroring the `Iterator` models:
///
/// - *consuming* methods (`join`, `collect_vec`, `partition`,
///   `k_smallest`, `product`, `format`, …) charge
///   [`ADAPTER_PER_ELEMENT_STEPS`] per remaining element via
///   [`consuming_adapter_value`];
/// - *count-preserving/reducing* adapters (`unique`, `dedup`,
///   `sorted_by`, `positions`, `tuple_windows`, `batching`, …) yield
///   at most the source's remaining count, so the inner
///   `(current, end)` propagates (falling back to the symbolic `usize`
///   end when untracked);
/// - *reshaping* adapters (`powerset`, `combinations`,
///   `permutations`, `cartesian_product`, `merge`, `interleave`,
///   `flat_map`, …) yield a data-dependent count — only the
///   `usize::MAX` bound is sound, so a fresh symbolic end is used.
///
/// Anything else returns `None` — the caller keeps the honest
/// opaque-cost treatment.
fn itertools_value(
    state: &mut AbsState,
    path: &str,
    args: &[ac_frontend::ValueId],
) -> Option<AbsValue> {
    let leaf = path.rsplit("::").next()?;
    if is_consuming_iter_leaf(leaf) || is_itertools_consuming_leaf(leaf) {
        return Some(consuming_adapter_value(state, path, args));
    }
    if is_itertools_count_preserving_leaf(leaf) {
        return match args.first().and_then(|&a| iter_range_of_value(state, a)) {
            Some((current, end)) => Some(AbsValue::IterRange { current, end }),
            None => Some(fresh_iter_value(state, args.first().copied())),
        };
    }
    // Reshaping adapters: data-dependent yield count — symbolic end.
    // (`pad_using`/`repeat_n`/`put_back`/`interleave_shortest` can
    // yield a bounded extra beyond `rem`, so they live here rather
    // than in the count-preserving list; `map_into` flattens, so it
    // is reshaping too.)
    if is_itertools_reshaping_leaf(leaf) {
        return Some(fresh_iter_value(state, args.first().copied()));
    }
    None
}

/// `itertools`-specific consuming leaves not covered by the
/// `Iterator` consuming set (`join`, `collect_vec`, `product`,
/// `counts`, …).
fn is_itertools_consuming_leaf(leaf: &str) -> bool {
    matches!(
        leaf,
        "join"
            | "collect_vec"
            | "into_group_map"
            | "into_grouping_map"
            | "partition_map"
            | "format"
            | "k_smallest"
            | "k_largest"
            | "product"
            | "tree_fold1"
            | "exactly_one"
            | "fold_options"
            | "process_results"
            | "counts"
            | "counts_by"
    )
}

/// `itertools` adapters that never yield more than the source's
/// remaining count (`unique`, `dedup`, `sorted`, `enumerate`, `zip`,
/// `positions`, `take`, `batching`, `tuple_windows`, …).
fn is_itertools_count_preserving_leaf(leaf: &str) -> bool {
    matches!(
        leaf,
        "unique"
            | "unique_by"
            | "unique_in_window"
            | "dedup"
            | "dedup_by"
            | "dedup_with_count"
            | "duplicates"
            | "duplicates_by"
            | "sorted"
            | "sorted_by"
            | "sorted_unstable"
            | "sorted_unstable_by"
            | "rev"
            | "enumerate"
            | "zip"
            | "zip_eq"
            | "positions"
            | "skip"
            | "skip_while"
            | "take"
            | "take_while"
            | "take_while_inclusive"
            | "step_by"
            | "inspect"
            | "fuse"
            | "peekable"
            | "peek_n"
            | "map"
            | "filter"
            | "filter_map"
            | "filter_ok"
            | "map_ok"
            | "cloned"
            | "copied"
            | "with_position"
            | "multipeek"
            | "tail"
            | "batching"
            | "chunks"
            | "chunks_exact"
            | "tuple_windows"
            | "windows"
    )
}

/// `itertools` adapters with a data-dependent yield count — powerset,
/// combinations/permutations, cartesian products, merges, flattening
/// (`map_into`, `flat_map`, `flatten`), and the bounded-extra
/// adapters (`pad_using`, `repeat_n`, `put_back`, `interleave_*`).
fn is_itertools_reshaping_leaf(leaf: &str) -> bool {
    matches!(
        leaf,
        "powerset"
            | "combinations"
            | "combinations_with_replacement"
            | "permutations"
            | "tuple_combinations"
            | "cartesian_product"
            | "multi_cartesian_product"
            | "kmerge"
            | "kmerge_by"
            | "merge"
            | "merge_join_by"
            | "chain"
            | "flatten"
            | "flat_map"
            | "map_into"
            | "coalesce"
            | "group_by"
            | "interleave"
            | "zip_longest"
            | "intersperse"
            | "tail_tuple"
            | "pad_using"
            | "repeat_n"
            | "put_back"
            | "interleave_shortest"
    )
}

/// Whether `path` is a collection `from_iter` constructor
/// (`std::collections::hash::set::from_iter`,
/// `alloc::collections::btree::map::from_iter`,
/// `alloc::vec::from_iter`, …) — a consuming adapter whose result is
/// a fresh tracked container.
fn is_from_iter_collection_path(path: &str) -> bool {
    path.rsplit("::").next() == Some("from_iter")
        && (path.starts_with("std::collections::")
            || path.starts_with("alloc::collections::")
            || path.starts_with("std::vec::")
            || path.starts_with("alloc::vec::"))
}

/// `Collection::from_iter(iter)` — charges the consuming contract over
/// the source's remaining count `rem` and yields a tracked container
/// allocation. The count is recovered through [`into_iter_value`] so
/// range sources keep their bound-derived expressions instead of
/// minting an opaque variable at the call site.
///
/// Contract per collection kind:
/// - *exact* (`Vec`/`VecDeque`): the result holds exactly `rem`
///   elements — `len_expr`/`len_ub_expr` are `rem`.
/// - *deduplicating* (`HashSet`/`BTreeSet`/`HashMap`/`BTreeMap`): the
///   result length is data-dependent in `0..=rem` — the exact
///   `len_expr` channel is poisoned to `Unknown` (the same discipline
///   [`ContainerOp::DedupInsert`] applies to `insert`) while
///   `len_ub_expr` keeps `rem` as the may-upper-bound, and the length
///   interval's lower endpoint collapses to `{0,1}`: a non-empty
///   source yields at least one distinct element, but duplicates may
///   collapse the rest, so `rem`'s lower bound is not a sound floor.
/// - *cost*: vec/hash constructors are `O(rem)` under the pinned
///   contract; `BTree*` constructors perform `rem` inserts of `O(log n)`
///   each — see [`charge_btree_from_iter`].
/// - *termination/element count*: the source must terminate for
///   `from_iter` to return; `rem` bounds a single consumption, never a
///   cumulative count — untracked sources get the fresh symbolic
///   `usize` remaining count (the same convention as
///   [`consuming_adapter_value`]), not a fabricated finite cap.
fn from_iter_value(
    state: &mut AbsState,
    function: &ac_frontend::Function,
    path: &str,
    args: &[ac_frontend::ValueId],
) -> AbsValue {
    let rem = args
        .first()
        .map(|&a| into_iter_value(state, function, &[a]))
        .and_then(|v| match v {
            AbsValue::IterRange { current, end } => Some(
                SExpr::NonNeg(Box::new(SExpr::Sub(Box::new(end), Box::new(current)))).simplify(),
            ),
            _ => None,
        })
        .filter(|e| !e.is_unknown())
        .unwrap_or_else(|| {
            let name = state.fresh_sym_var(ScalarRange::of_type(ac_frontend::IntTy::Usize));
            if let Some(&a) = args.first() {
                anchor_var_origin(state, &name, a);
            }
            SExpr::var(name)
        });
    let dedup = path.contains("btree") || path.contains("hash");
    if path.contains("btree") {
        charge_btree_from_iter(state, path, &rem);
    } else {
        charge_consuming_adapter(state, path, &rem);
    }
    let len_range = rem.eval_interval(&state.var_ranges);
    let id = state.fresh_alloc();
    let info = if dedup {
        // Data-dependent length in `0..=rem`: poison the exact channel,
        // keep `rem` on the may-upper-bound channel, and collapse the
        // interval floor to `{0,1}` — duplicates may shrink the true
        // length below `rem`'s lower bound.
        let lo = len_range.lo.map_or(Some(0), |l| Some(l.clamp(0, 1)));
        let len = ScalarRange::between(lo, len_range.hi);
        let mut info = AllocInfo::vec_like(None, len.clone(), SExpr::unknown());
        info.len_ub_expr = rem.clone();
        info.cap_lo = ScalarRange::between(lo, None);
        info
    } else {
        let mut info = AllocInfo::vec_like(None, len_range.clone(), rem);
        info.cap_lo = ScalarRange::between(len_range.lo, None);
        info
    };
    state.allocs.insert(id, info);
    state.alloc_multiplicity.insert(id, SExpr::Const(1));
    if !state.delta_stack.is_empty() {
        state.loop_created_allocs.insert(id);
    }
    AbsValue::Aggregate(id)
}

/// `BTreeSet`/`BTreeMap::from_iter` performs `rem` inserts of `O(log n)`
/// each — the flat `ADAPTER_PER_ELEMENT_STEPS * rem` contract would
/// under-approximate the true `O(rem log rem)` cost. Charges
/// `8 * rem * logfac + 8 * rem` steps where `logfac` is `log2(rem)`
/// when `rem` is a bare var/const (ADR-0014) and `Const(64)`
/// otherwise — `log2(usize::MAX) ≈ 64` dominates every feasible
/// `log2(rem)`, so the fallback never weakens the bound. The hidden
/// drive-loop iteration charge, `cost_lower_suspect`, and the
/// `library_contract` assumption follow [`charge_consuming_adapter`].
fn charge_btree_from_iter(state: &mut AbsState, path: &str, rem: &SExpr) {
    let log = SExpr::log2(rem.clone());
    let logfac = if log.is_unknown() {
        SExpr::Const(64)
    } else {
        log
    };
    // `8 * rem * logfac` covers the per-level insert probes; `+ 8 * rem`
    // covers the per-insert constant term (same `(per_level, per_call)`
    // split as `log2_per_call`'s `(8, 8)`).
    let cost = SExpr::Add(
        Box::new(
            SExpr::Mul(
                Box::new(SExpr::Mul(Box::new(SExpr::Const(8)), Box::new(rem.clone()))),
                Box::new(logfac),
            )
            .simplify(),
        ),
        Box::new(SExpr::Mul(Box::new(SExpr::Const(8)), Box::new(rem.clone()))),
    )
    .simplify();
    let prev = state.steps.clone();
    state.steps = state.cap_expr(SExpr::Add(Box::new(prev), Box::new(cost.clone())));
    state.charge_iters(cost);
    state.cost_lower_suspect = true;
    state.assume(Assumption {
        id: format!("library_contract:{path}"),
        tier: AssumptionTier::EnvironmentContract,
        predicate: AssumptionPredicate {
            kind: "library_contract".to_owned(),
            parameters: std::collections::BTreeMap::from([(
                "api".to_owned(),
                path.to_owned(),
            )]),
        },
        state: library_contract_state(path, state.call_library.as_ref()),
        depends_on: Vec::new(),
        residuals: vec![
            "btree from_iter charged 8*rem*log2(rem)+8*rem steps under the pinned-contract assumption"
                .to_owned(),
        ],
    });
    state.evidence.push(Evidence {
        kind: EvidenceKind::LibraryContract,
        summary: format!("btree collection from_iter {path} modeled as O(rem log rem)"),
        span: None,
    });
}

/// Models a consuming `Iterator` adapter (`collect`, `sum`, `fold`,
/// `count`, …): charges `ADAPTER_PER_ELEMENT_STEPS * remaining`
/// abstract steps where `remaining = end - current` of the receiver's
/// [`AbsValue::IterRange`], then yields an unknown payload (the
/// result is data-dependent). When the receiver's remaining count is
/// untracked, a fresh symbolic `usize` remaining count is charged —
/// sound for every terminating consumption (issue #217).
fn consuming_adapter_value(
    state: &mut AbsState,
    path: &str,
    args: &[ac_frontend::ValueId],
) -> AbsValue {
    // Remaining count: the receiver's tracked `end - current` when
    // available; otherwise a fresh symbolic `usize`. Every *terminating*
    // consumption performs at most `usize::MAX` `next` calls, so the
    // symbolic charge is a sound over-approximation — the same argument
    // [`fresh_iter_value`] uses for untracked iterator sources (issue
    // #217: `collect`/`fold`/`sum` on slices, strings, and adapter
    // chains whose length the state does not track).
    let rem = args
        .first()
        .and_then(|&a| iter_range_of_value(state, a))
        .map(|(current, end)| {
            SExpr::NonNeg(Box::new(SExpr::Sub(Box::new(end), Box::new(current)))).simplify()
        })
        .filter(|e| !e.is_unknown())
        .unwrap_or_else(|| {
            let name = state.fresh_sym_var(ScalarRange::of_type(ac_frontend::IntTy::Usize));
            if let Some(&a) = args.first() {
                anchor_var_origin(state, &name, a);
            }
            SExpr::var(name)
        });
    charge_consuming_adapter(state, path, &rem);
    // `collect_vec` yields a `Vec` with exactly `rem` elements: track it
    // as an allocation so downstream `len`/`iter`/indexing recover the
    // source-derived length instead of minting an opaque variable at
    // the call site (#356, #358).
    if path.rsplit("::").next() == Some("collect_vec") {
        let len_range = rem.eval_interval(&state.var_ranges);
        let id = state.fresh_alloc();
        let mut info = AllocInfo::vec_like(None, len_range.clone(), rem);
        info.cap_lo = ScalarRange::between(len_range.lo, None);
        state.allocs.insert(id, info);
        state.alloc_multiplicity.insert(id, SExpr::Const(1));
        if !state.delta_stack.is_empty() {
            state.loop_created_allocs.insert(id);
        }
        return AbsValue::Aggregate(id);
    }
    AbsValue::unknown()
}

/// Shared charging contract for consuming adapters (`collect`,
/// `fold`, `sum`, `from_iter`, …): `ADAPTER_PER_ELEMENT_STEPS * rem`
/// abstract steps plus the hidden drive-loop iteration charge, a
/// `library_contract` assumption, and the lower-bound suspect flag.
fn charge_consuming_adapter(state: &mut AbsState, path: &str, rem: &SExpr) {
    let cost = SExpr::Mul(
        Box::new(SExpr::Const(ADAPTER_PER_ELEMENT_STEPS)),
        Box::new(rem.clone()),
    )
    .simplify();
    let prev = state.steps.clone();
    state.steps = state.cap_expr(SExpr::Add(Box::new(prev), Box::new(cost.clone())));
    // The adapter's internal drive loop is not an IR instruction, so
    // `loopbound` never counts it: without this charge
    // `IterationCount` collapses to a vacuous `0` on iterator-chain
    // programs (issue #256). Each consumed element costs one `next`
    // visit plus the closure's internal iterations; under the same
    // pinned per-element contract that bounds steps at
    // `ADAPTER_PER_ELEMENT_STEPS * rem`, hidden iterations are bounded
    // by `ADAPTER_PER_ELEMENT_STEPS` per element (every iteration
    // performs at least one modeled step), so `cost + rem + 1` — the
    // `+1` is the final `None`-yielding `next` — is a sound upper.
    // The modeled per-element *maximum* makes the interval minimum
    // unreachable (a trivial closure iterates zero times), so lower
    // bounds are dropped via `cost_lower_suspect` — the same
    // treatment `callback_apply` gives hidden closures.
    state.charge_iters(
        SExpr::Add(
            Box::new(SExpr::Add(Box::new(cost), Box::new(rem.clone()))),
            Box::new(SExpr::Const(1)),
        )
        .simplify(),
    );
    state.cost_lower_suspect = true;
    state.assume(Assumption {
        id: format!("library_contract:{path}"),
        tier: AssumptionTier::EnvironmentContract,
        predicate: AssumptionPredicate {
            kind: "library_contract".to_owned(),
            parameters: std::collections::BTreeMap::from([(
                "api".to_owned(),
                path.to_owned(),
            )]),
        },
        state: library_contract_state(path, state.call_library.as_ref()),
        depends_on: Vec::new(),
        residuals: vec![format!(
            "consuming adapter charged {ADAPTER_PER_ELEMENT_STEPS} steps/element over remaining count"
        )],
    });
    state.evidence.push(Evidence {
        kind: EvidenceKind::LibraryContract,
        summary: format!("iterator adapter {path} modeled as O(remaining)"),
        span: None,
    });
}

/// Per-element abstract-step constants for length-proportional std
/// calls whose element/byte count is not tracked (issue #217).
///
/// - `slice::sort*`: comparison sort is `O(n log n)`; pinned as
///   `SORT_PER_ELEMENT * n` since `log2(usize::MAX) ≈ 64` comparisons
///   per element dominate the linear terms.
/// - `str::parse`, `slice::to_vec`, `string::to_string` (and generic
///   `ToString::to_string`): linear in the input length/element
///   count; the produced payload is data-dependent.
fn linear_per_element(path: &str) -> Option<i128> {
    // `ac-library-rs` (`ac_library::segtree`, `ac_library::scc`, …) is a
    // separate crate whose bodies are not lowered into the Program IR,
    // so its entry points arrive as `CallTarget::External`. Its public
    // surface is `O(n)`–`O(n log n)` under the pinned crate version
    // (Cargo.lock): segtree ops are `O(log n)`, builders/`scc` are
    // linear passes. Pinned at 64 steps/element — the same
    // `log2(usize::MAX) ≈ 64` dominance argument as `slice::sort` —
    // recorded as a `library_contract` assumption like every other
    // modeled external (issue #217).
    if path.starts_with("ac_library::") {
        return Some(64);
    }
    let std_path =
        path.starts_with("core::") || path.starts_with("std::") || path.starts_with("alloc::");
    if !std_path {
        return None;
    }
    if path.starts_with("alloc::slice::sort") || path.starts_with("core::slice::sort") {
        return Some(64);
    }
    if path == "core::str::parse" {
        return Some(8);
    }
    // `format!` materializes a `String` proportional to the rendered
    // output — same length-proportional contract as `to_string`.
    if path == "alloc::fmt::format" {
        return Some(8);
    }
    // UTF-8 validation is a single linear pass over the input.
    if path == "core::str::from_utf8" || path == "core::str::converts::from_utf8" {
        return Some(8);
    }
    if path == "alloc::slice::to_vec"
        || path == "alloc::string::to_string"
        || path == "alloc::string::ToString::to_string"
        || path.ends_with("::to_vec")
        || path.ends_with("::to_string")
    {
        return Some(8);
    }
    // BTree bulk operations are `O(n)`-ish (`retain` visits every
    // element, `append` moves the other tree's nodes, `split_off`
    // relocates a suffix). Point operations (`get`/`insert`/…) are
    // `O(log n)` and intercepted earlier by [`log2_per_call`]
    // (ADR-0014).
    if path.starts_with("alloc::collections::btree::") {
        let leaf = path.rsplit("::").next().unwrap_or_default();
        if matches!(leaf, "retain" | "append" | "split_off") {
            return Some(8);
        }
    }
    linear_collection_ops(path)
}

/// Length-proportional collection/string calls continued from
/// [`linear_per_element`]: hash collections (worst-case `O(n)` under
/// collisions), `BinaryHeap`, `str`/`String` scans and mutations,
/// container clones, and slice/vec bulk ops.
fn linear_collection_ops(path: &str) -> Option<i128> {
    // HashMap/HashSet probe/mutation/iteration-materialization ops:
    // expected `O(1)` but worst-case `O(n)` under hash collisions —
    // charged linearly (the report's domain is `worst_case`).
    // Constructors/`len`/`iter`/`into_iter`/`next`/`keys`/`values`
    // are handled earlier (cheap contract, symbolic len, iterator
    // models) and never reach this point.
    if path.starts_with("std::collections::hash::") {
        return Some(8);
    }
    // `BinaryHeap` `from_*`/`retain` are `O(n)`; `push`/`pop` are
    // `O(log n)` and intercepted earlier by [`log2_per_call`]
    // (ADR-0014). The O(1) surface and iterators are handled earlier.
    // `into_sorted_vec` additionally sorts — `O(n log n)`, same 64
    // steps/element pin as `slice::sort`.
    if path.starts_with("alloc::collections::binary_heap::") {
        let leaf = path.rsplit("::").next().unwrap_or_default();
        if matches!(leaf, "push" | "pop") {
            return None;
        }
        return Some(if leaf == "into_sorted_vec" { 64 } else { 8 });
    }
    // `str` scans, searches, case maps, and trims: `O(n)` (searchers
    // are `O(n + m)`, bounded by the same `usize` charge).
    if (path.starts_with("core::str::") || path.starts_with("alloc::str::"))
        && matches!(
            path.rsplit("::").next(),
            Some(
                "ends_with"
                    | "starts_with"
                    | "strip_prefix"
                    | "strip_suffix"
                    | "find"
                    | "rfind"
                    | "contains"
                    | "trim"
                    | "trim_start"
                    | "trim_end"
                    | "to_lowercase"
                    | "to_uppercase"
                    | "replace"
                    | "to_owned"
            )
        )
    {
        return Some(8);
    }
    // `String` mutations that copy/shift payload (`push_str`,
    // `insert_str`, `insert`, `remove`) and `String::clone`.
    if (path.starts_with("alloc::string::") || path.starts_with("std::string::"))
        && matches!(
            path.rsplit("::").next(),
            Some("push_str" | "insert_str" | "insert" | "remove" | "clone")
        )
    {
        return Some(8);
    }
    // Clone-family calls on *containers* are `O(payload)`: `Vec`/
    // `VecDeque` clones, `str::to_owned`, `Vec` slice equality, and
    // `Vec::dedup`. The generic `core::clone::Clone::clone` trait
    // shim is deliberately excluded — it also serves scalar `Copy`
    // types whose clone is O(1), and the produced type is not
    // visible here.
    if path.starts_with("alloc::vec::partial_eq::")
        || matches!(
            path,
            "alloc::vec::clone"
                | "alloc::vec::Vec::clone"
                | "alloc::collections::vec_deque::clone"
                | "alloc::str::to_owned"
                | "core::str::to_owned"
        )
        || ((path.starts_with("alloc::vec::") || path.starts_with("std::vec::"))
            && path.rsplit("::").next() == Some("dedup"))
        || path == "core::option::cloned"
    {
        return Some(8);
    }
    // Slice bulk moves/scans: `fill`, `reverse`, `copy_within` are
    // `O(n)` (`swap` is O(1) — classified `MayAbort` above;
    // `copy_from_slice`/`clone_from_slice` panic on length mismatch —
    // routed through `index_apply` instead).
    if matches!(
        path,
        "core::slice::fill" | "core::slice::reverse" | "core::slice::copy_within"
    ) {
        return Some(8);
    }
    // `Vec`/`VecDeque` bulk ops that are `O(n)` but not covered by the
    // container-op model: `extend` from an iterator, `PartialEq`
    // (`eq`), `Hash`.
    if (path.starts_with("alloc::vec::")
        || path.starts_with("std::vec::")
        || path.starts_with("alloc::collections::vec_deque::"))
        && matches!(
            path.rsplit("::").next(),
            Some("extend" | "eq" | "hash" | "extend_from_slice" | "extend_from_within")
        )
    {
        return Some(8);
    }
    // `core::hash::impls::hash` is the `[T]`/`str` `Hash` impl —
    // hashes every element/byte: `O(n)`.
    if path == "core::hash::impls::hash" {
        return Some(8);
    }
    None
}

/// Whether `path` is a *panicking* container operation whose probe
/// cost is not `O(1)`: `HashMap`/`BTreeMap` `index`/`index_mut`
/// (panic on absent key, `O(probe)`/`O(log n)`), the generic
/// `core::ops::index::Index` trait shims (impl-dependent — could be
/// a map), and `copy_from_slice`/`clone_from_slice` (panic on length
/// mismatch, `O(n)` memcpy). These get the same length-proportional
/// charge as [`linear_apply`] **plus** `may_abort`.
///
/// Slice/`Vec`/`VecDeque` indexing never reaches this point:
/// `classify` claims those paths first with the O(1) `MayAbort`
/// contract, and `Vec`/`VecDeque` `::Vec::`-style impl paths are
/// claimed by the §6.2.1 `ContainerOp::Index` model.
#[must_use]
pub fn index_apply(state: &mut AbsState, path: &str, args: &[ac_frontend::ValueId]) -> bool {
    let std_path =
        path.starts_with("core::") || path.starts_with("std::") || path.starts_with("alloc::");
    if !std_path {
        return false;
    }
    let leaf = path.rsplit("::").next().unwrap_or_default();
    let panicking = matches!(
        leaf,
        "index" | "index_mut" | "copy_from_slice" | "clone_from_slice"
    );
    if !panicking {
        return false;
    }
    let container_op = path.starts_with("std::collections::hash::map::")
        || path.starts_with("alloc::collections::btree::map::")
        || path.starts_with("core::ops::index::")
        // `core::slice::` covers only the `O(n)` panicking copies —
        // slice *indexing* is claimed by `classify` as O(1)
        // `MayAbort` before this point.
        || (path.starts_with("core::slice::")
            && matches!(leaf, "copy_from_slice" | "clone_from_slice"));
    if !container_op {
        return false;
    }
    // `BTreeMap`/`BTreeSet` indexing probes `O(log n)` — same log
    // charge as the point operations (ADR-0014). Hash-map indexing
    // stays length-proportional (worst-case `O(n)` under collisions)
    // and slice copies stay `O(n)`.
    if path.starts_with("alloc::collections::btree::") {
        charge_log_call(
            state,
            path,
            8,
            8,
            args,
            "panicking btree op charged 8 * log2(len) + 8 steps under the pinned-contract assumption; may panic on missing key",
            "std btree op modeled as O(log n) with may-panic contract",
        );
    } else {
        charge_length_call(
            state,
            path,
            8,
            args,
            "panicking container op charged 8 steps/element over a usize-bounded length; may panic on missing key/length mismatch",
            "std container op modeled as O(length) with may-panic contract",
        );
    }
    state.may_abort = true;
    true
}

/// Per-callback abstract-step constant for `Option`/`Result`
/// combinators that invoke a user closure *at most once* (`map`,
/// `and_then`, `is_some_and`, `unwrap_or_else`, …). Same disclosure
/// discipline as [`ADAPTER_PER_ELEMENT_STEPS`]: the callback body is
/// not visible as IR instructions, so a fixed per-call charge plus a
/// `library_contract` assumption is recorded rather than silently
/// claiming O(1) (issue #217).
const CALLBACK_STEPS: i128 = ADAPTER_PER_ELEMENT_STEPS;

/// Whether `path` is an `Option`/`Result` method that invokes a user
/// closure at most once. The combinator itself is O(1); the hidden
/// callback cost is charged as [`CALLBACK_STEPS`] under the same
/// pinned-contract assumption as consuming iterator adapters.
///
/// Deliberately excluded: `Option::map_or`'s eager default is fine
/// but `bool::then`/`option::map_or`-style *lazy* variants are all
/// covered here; `Result::map`/`and_then`/`or_else`/`unwrap_or_else`/
/// `inspect*` and `Option::is_some_and`/`unwrap_or_else`/`ok_or_else`/
/// `inspect` are included. `unwrap`/`expect` stay with `classify`
/// (`MayAbort`, no callback).
#[must_use]
pub fn is_callback_path(path: &str) -> bool {
    let std_path = path.starts_with("core::option::") || path.starts_with("core::result::");
    if !std_path {
        return false;
    }
    matches!(
        path.rsplit("::").next().unwrap_or_default(),
        "map"
            | "map_or"
            | "map_or_else"
            | "and_then"
            | "or_else"
            | "is_some_and"
            | "unwrap_or_else"
            | "ok_or_else"
            | "inspect"
            | "inspect_ok"
            | "inspect_err"
    )
}

/// Charges [`CALLBACK_STEPS`] flat abstract steps plus the
/// `library_contract` assumption for an [`is_callback_path`] call.
/// Returns `true` when `path` was recognized.
#[must_use]
pub fn callback_apply(state: &mut AbsState, path: &str) -> bool {
    if !is_callback_path(path) {
        return false;
    }
    let prev = state.steps.clone();
    state.steps = state.cap_expr(SExpr::Add(
        Box::new(prev),
        Box::new(SExpr::Const(CALLBACK_STEPS)),
    ));
    // The hidden closure body is not an IR call the analyzer can
    // resolve; under the same pinned contract that bounds its steps
    // at `CALLBACK_STEPS`, its internal iterations are bounded by the
    // same constant. The charge has a positive lower endpoint while
    // the real closure may do zero iterations, so lower bounds are
    // dropped via `cost_lower_suspect` (issue #256).
    state.charge_iters(SExpr::Const(CALLBACK_STEPS));
    state.cost_lower_suspect = true;
    state.assume(Assumption {
        id: format!("library_contract:{path}"),
        tier: AssumptionTier::EnvironmentContract,
        predicate: AssumptionPredicate {
            kind: "library_contract".to_owned(),
            parameters: std::collections::BTreeMap::from([(
                "api".to_owned(),
                path.to_owned(),
            )]),
        },
        state: library_contract_state(path, state.call_library.as_ref()),
        depends_on: Vec::new(),
        residuals: vec![format!(
            "callback combinator charged {CALLBACK_STEPS} steps for the at-most-once closure under the pinned-contract assumption"
        )],
    });
    state.evidence.push(Evidence {
        kind: EvidenceKind::LibraryContract,
        summary: format!("callback combinator {path} modeled as O(1) + fixed callback charge"),
        span: None,
    });
    true
}

/// O(log n) per-call std operations (ADR-0014): a single call costs
/// `per_level * log2(len) + per_level` abstract steps — the `+ per_level`
/// base covers the `len ∈ {0, 1}` cases where `log2` is 0 by convention.
/// Charged only when the resolved length is a bare `Var`/`Const` (the
/// ac-max cost grammar accepts `log2(<ident>)` only); compound length
/// expressions fall back to the `(per_level, linear_fallback)`
/// length-proportional charge, which is the same over-approximation
/// these paths used before ADR-0014. Returns
/// `(per_level, linear_fallback)`.
fn log2_per_call(path: &str) -> Option<(i128, i128)> {
    let std_path =
        path.starts_with("core::") || path.starts_with("std::") || path.starts_with("alloc::");
    if !std_path {
        return None;
    }
    // `BTreeMap`/`BTreeSet` point operations: `O(log n)` probe plus
    // rebalancing. `retain`/`append`/`split_off` are `O(n)`-ish and
    // stay on the length-proportional channel in `linear_per_element`.
    if path.starts_with("alloc::collections::btree::") {
        let leaf = path.rsplit("::").next().unwrap_or_default();
        if path.contains("::entry")
            || matches!(
                leaf,
                "insert"
                    | "remove"
                    | "contains_key"
                    | "contains"
                    | "get"
                    | "get_mut"
                    | "get_key_value"
                    | "last"
                    | "first"
                    | "pop_first"
                    | "pop_last"
            )
        {
            return Some((8, 8));
        }
    }
    // `BinaryHeap::push`/`pop` sift `O(log n)` levels; the rest of the
    // heap surface stays length-proportional (`from_*`/`retain` are
    // `O(n)`, `into_sorted_vec` is `O(n log n)` pinned at 64/element).
    if path.starts_with("alloc::collections::binary_heap::") {
        let leaf = path.rsplit("::").next().unwrap_or_default();
        if matches!(leaf, "push" | "pop") {
            return Some((8, 8));
        }
    }
    // Slice binary searches: `O(log n)` comparisons. The 64-step
    // linear fallback preserves the pre-ADR-0014 bound.
    if matches!(
        path,
        "core::slice::partition_point" | "core::slice::binary_search"
    ) {
        return Some((8, 64));
    }
    None
}

/// Logarithmic charge for [`log2_per_call`] operations (ADR-0014):
/// `per_level * log2(len) + per_level` steps when `len` renders as a
/// bare variable/constant, else the linear fallback charge — never a
/// weaker bound than the pre-log model.
fn charge_log_call(
    state: &mut AbsState,
    path: &str,
    per_level: i128,
    linear_fallback: i128,
    args: &[ac_frontend::ValueId],
    residual: &str,
    summary: &str,
) {
    let len_expr = call_len_expr(state, args);
    if len_expr.eval_interval(&state.var_ranges).lo > Some(0) {
        state.cost_lower_suspect = true;
    }
    let log = SExpr::log2(len_expr.clone());
    let cost = if log.is_unknown() {
        SExpr::Mul(Box::new(SExpr::Const(linear_fallback)), Box::new(len_expr)).simplify()
    } else {
        SExpr::Add(
            Box::new(SExpr::Mul(Box::new(SExpr::Const(per_level)), Box::new(log))),
            Box::new(SExpr::Const(per_level)),
        )
        .simplify()
    };
    let prev = state.steps.clone();
    state.steps = state.cap_expr(SExpr::Add(Box::new(prev), Box::new(cost.clone())));
    state.charge_iters(cost);
    state.assume(Assumption {
        id: format!("library_contract:{path}"),
        tier: AssumptionTier::EnvironmentContract,
        predicate: AssumptionPredicate {
            kind: "library_contract".to_owned(),
            parameters: std::collections::BTreeMap::from([("api".to_owned(), path.to_owned())]),
        },
        state: library_contract_state(path, state.call_library.as_ref()),
        depends_on: Vec::new(),
        residuals: vec![residual.to_owned()],
    });
    state.evidence.push(Evidence {
        kind: EvidenceKind::LibraryContract,
        summary: summary.to_owned(),
        span: None,
    });
}

/// Models a length-proportional std call (`slice::sort`,
/// `str::parse`, `slice::to_vec`, `ToString::to_string`, …): charges
/// `per_element * fresh_sym_len` abstract steps where the length is a
/// fresh symbolic `usize` — every terminating input length is
/// `≤ usize::MAX`, so the charge is a sound over-approximation. The
/// produced value is unknown (data-dependent). Returns `true` when
/// `path` was recognized.
pub fn linear_apply(state: &mut AbsState, path: &str, args: &[ac_frontend::ValueId]) -> bool {
    // O(log n) point operations are intercepted before the
    // length-proportional channel (ADR-0014).
    if let Some((per_level, linear_fallback)) = log2_per_call(path) {
        charge_log_call(
            state,
            path,
            per_level,
            linear_fallback,
            args,
            "O(log n) std call charged per_level * log2(len) + per_level under the pinned-contract assumption",
            "std call modeled as O(log n) per call (ADR-0014)",
        );
        return true;
    }
    let Some(per_element) = linear_per_element(path) else {
        return false;
    };
    charge_length_call(
        state,
        path,
        per_element,
        args,
        &format!(
            "length-proportional call charged {per_element} steps/element over a usize-bounded length"
        ),
        &format!("std call {path} modeled as O(length)"),
    );
    true
}

/// The length expression a container call is charged against: the
/// receiver's tracked `len_ub_expr` when it resolves (input-derived
/// quantities stay expressed over correlated variables); unresolved
/// receivers fall back to a fresh symbolic `usize` — every
/// terminating input length is `≤ usize::MAX`, so the charge stays a
/// sound over-approximation.
fn call_len_expr(state: &mut AbsState, args: &[ac_frontend::ValueId]) -> SExpr {
    args.first()
        .and_then(|&a| container_len_ub_expr(state, a))
        .unwrap_or_else(|| {
            let name = state.fresh_sym_var(ScalarRange::of_type(ac_frontend::IntTy::Usize));
            if let Some(&a) = args.first() {
                anchor_var_origin(state, &name, a);
            }
            SExpr::var(name)
        })
}

/// Shared charge for length-proportional std calls: adds
/// `per_element * len` abstract steps and records the
/// `library_contract` assumption + evidence.
fn charge_length_call(
    state: &mut AbsState,
    path: &str,
    per_element: i128,
    args: &[ac_frontend::ValueId],
    residual: &str,
    summary: &str,
) {
    let len_expr = call_len_expr(state, args);
    // A tracked length can have a positive lower endpoint, making the
    // modeled `per_element * len` minimum unreachable (the real
    // per-element cost may be smaller) — drop lower bounds honestly,
    // same discipline as [`charge_payload_call`].
    if len_expr.eval_interval(&state.var_ranges).lo > Some(0) {
        state.cost_lower_suspect = true;
    }
    let cost = SExpr::Mul(Box::new(SExpr::Const(per_element)), Box::new(len_expr)).simplify();
    let prev = state.steps.clone();
    state.steps = state.cap_expr(SExpr::Add(Box::new(prev), Box::new(cost.clone())));
    // The pinned per-element contract bounds the call's internal
    // iteration count by the same `per_element * len` charge (e.g.
    // `slice::sort` runs ~`n log n` ≤ `64n` comparison iterations)
    // (issue #256).
    state.charge_iters(cost);
    state.assume(Assumption {
        id: format!("library_contract:{path}"),
        tier: AssumptionTier::EnvironmentContract,
        predicate: AssumptionPredicate {
            kind: "library_contract".to_owned(),
            parameters: std::collections::BTreeMap::from([("api".to_owned(), path.to_owned())]),
        },
        state: library_contract_state(path, state.call_library.as_ref()),
        depends_on: Vec::new(),
        residuals: vec![residual.to_owned()],
    });
    state.evidence.push(Evidence {
        kind: EvidenceKind::LibraryContract,
        summary: summary.to_owned(),
        span: None,
    });
}

/// `xs.len()` → the receiver container's tracked `len_expr` when it
/// resolves (input-derived lengths stay expressed over correlated
/// variables); otherwise a symbolic usize `slen_{produced_id}` (O(1),
/// pure). `slen_{id}` names are also reconstructed by `loopbound`
/// from the produced `ValueId`, keeping analysis and execution
/// consistent.
fn slice_len_value(
    state: &mut AbsState,
    function: &ac_frontend::Function,
    instr: &ac_frontend::Instr,
    args: &[ac_frontend::ValueId],
) -> AbsValue {
    let range = instr
        .produces
        .and_then(|id| function.values.get(id.0 as usize))
        .map_or_else(
            || ScalarRange::of_type(ac_frontend::IntTy::Usize),
            |v| crate::state::scalar_range_of(&v.ty),
        );
    if let Some(expr) = args.first().and_then(|&a| container_len_expr(state, a)) {
        return AbsValue::scalar(range, expr);
    }
    let name = instr.produces.map_or_else(
        || state.fresh_sym_var(range.clone()),
        |id| format!("slen_{}", id.0),
    );
    state.var_ranges.insert(name.clone(), range.clone());
    if let Some(&a) = args.first() {
        anchor_var_origin(state, &name, a);
    }
    AbsValue::scalar(range, SExpr::var(name))
}

/// `into_iter(arg)` → [`AbsValue::IterRange`]; O(1) for any input,
/// so non-`Range` arguments still produce a (unknown) value without
/// poisoning cost.
///
/// Resolution order: an argument already holding an
/// [`AbsValue::IterRange`] is returned unchanged (`it.into_iter()` is
/// the identity on iterators); a `Range` aggregate becomes
/// `IterRange { current: start, end }`; a tracked container yields
/// its `len_expr`; a fixed-size array yields its length; anything
/// else — slices, strings, maps, sets, unresolved receivers — gets a
/// fresh symbolic `usize` end (sound: every terminating iteration
/// count is `≤ usize::MAX`).
fn into_iter_value(
    state: &mut AbsState,
    function: &ac_frontend::Function,
    args: &[ac_frontend::ValueId],
) -> AbsValue {
    let Some(&arg) = args.first() else {
        return AbsValue::unknown();
    };
    // `it.into_iter()` where `it` is already a tracked iterator.
    if let Some((current, end)) = iter_range_of_value(state, arg) {
        return AbsValue::IterRange { current, end };
    }
    // Only a `Range` aggregate becomes a tracked iterator — the
    // generic shim serves every `IntoIterator`, so the argument's
    // declared type is the discriminator.
    let range_kind = function
        .values
        .get(arg.0 as usize)
        .and_then(|v| match &v.ty {
            Type::Adt { path, .. } => {
                let is_range = path == "core::ops::range::Range"
                    || (path.ends_with("::Range") && path.contains("range"));
                let is_inclusive = path.ends_with("::RangeInclusive");
                (is_range || is_inclusive).then_some(is_inclusive)
            }
            _ => None,
        });
    if let Some(is_inclusive) = range_kind {
        if let Some(AbsValue::Tuple(elems)) = state.values.get(&arg) {
            if elems.len() >= 2 {
                let (current, end) = match (&elems[0], &elems[1]) {
                    (AbsValue::Scalar { expr: c, .. }, AbsValue::Scalar { expr: e, .. }) => {
                        (c.clone(), e.clone())
                    }
                    _ => (SExpr::unknown(), SExpr::unknown()),
                };
                // `a..=b` yields `b - a + 1` elements: shift the
                // inclusive end to the exclusive bound `IterRange`
                // expects.
                let end = if is_inclusive && !end.is_unknown() {
                    SExpr::Add(Box::new(end), Box::new(SExpr::Const(1))).simplify()
                } else {
                    end
                };
                if !current.is_unknown() && !end.is_unknown() {
                    return AbsValue::IterRange { current, end };
                }
            }
        }
        // A `Range` whose bounds were not recovered: the count is
        // still `≤ usize::MAX` — symbolic end keeps the loop analyzable.
        return fresh_iter_value(state, Some(arg));
    }
    // Vec/slice `into_iter`: the iterator covers the container's
    // tracked length. The argument may be the aggregate itself or a
    // reference to the cell holding it (`&vec`, `&slice`).
    if let Some(end) = container_len_ub_expr(state, arg) {
        return AbsValue::IterRange {
            current: SExpr::Const(0),
            end,
        };
    }
    // Fixed-size arrays: `for x in [T; N]` yields exactly `N`.
    if let Some(n) = function
        .values
        .get(arg.0 as usize)
        .and_then(|v| match &v.ty {
            Type::Array { len: Some(n), .. } => Some(*n),
            _ => None,
        })
    {
        return AbsValue::IterRange {
            current: SExpr::Const(0),
            end: SExpr::Const(i128::from(n)),
        };
    }
    // Untracked source (slice fat pointer, `str` chars, map/set,
    // unresolved receiver): symbolic `usize` end — a sound
    // over-approximation of any terminating iteration count.
    fresh_iter_value(state, Some(arg))
}

/// `core::ops::range::new(start, end)` → a two-element
/// [`AbsValue::Tuple`] mirroring the `Range { start, end }` layout so
/// [`into_iter_value`] recovers the bounds. Non-scalar endpoints
/// degrade to `AbsValue::unknown()` — `into_iter` then falls back to
/// the symbolic end.
fn range_new_value(state: &AbsState, args: &[ac_frontend::ValueId]) -> AbsValue {
    let scalar_elem = |v: ac_frontend::ValueId| {
        crate::exec::scalar_of(state, v).map_or_else(AbsValue::unknown, |(range, expr)| {
            AbsValue::scalar(range, expr)
        })
    };
    match (args.first(), args.get(1)) {
        (Some(&s), Some(&e)) => AbsValue::Tuple(vec![scalar_elem(s), scalar_elem(e)]),
        _ => AbsValue::unknown(),
    }
}

/// The tracked length expression of the container `arg` refers to:
/// `Aggregate(id)` directly, or `Ref(place)` → cell → `Aggregate`.
/// `Member` elements and unresolved receivers yield `None`. When the
/// precise `len_expr` was lost to a join but the length interval is
/// still bounded, a fresh symbolic variable over that interval keeps
/// the trip count expressible (sound: the true length lies inside).
fn container_len_expr(state: &mut AbsState, arg: ac_frontend::ValueId) -> Option<SExpr> {
    let alloc = match resolve_alloc(state, arg)? {
        AllocRef::Direct(id) => id,
        // Member elements are not containers — never widen to the
        // parent's allocation.
        AllocRef::Member(_) => return None,
    };
    let info = state.allocs.get(&alloc)?;
    if !info.len_expr.contains_unknown() {
        return Some(info.len_expr.clone());
    }
    let range = info.len.clone();
    mint_len_var(state, &range, arg)
}

/// The may-upper-bound length expression of the container `arg`
/// refers to (#352): `len_ub_expr` first — it stays sound where
/// conditional inserts made `len_expr` under-approximate — then
/// `len_expr`, then the same interval-variable fallback as
/// [`container_len_expr`]. Used where the result feeds an upper bound
/// (iteration ends, length-proportional cost charges), never as a
/// `.len()` *value*.
fn container_len_ub_expr(state: &mut AbsState, arg: ac_frontend::ValueId) -> Option<SExpr> {
    let alloc = match resolve_alloc(state, arg)? {
        AllocRef::Direct(id) => id,
        AllocRef::Member(_) => return None,
    };
    let (len_expr, len_ub_expr, range) = {
        let info = state.allocs.get(&alloc)?;
        (
            info.len_expr.clone(),
            info.len_ub_expr.clone(),
            info.len.clone(),
        )
    };
    // A candidate must be fully known *and* evaluate to a finite upper
    // bound over the current var ranges: `len_ub_expr` can retain
    // post-loop `Sum` totals over vars whose ranges are open, which
    // would poison any consumer's interval evaluation (e.g. an
    // iterator trip count) even though the expr renders fine.
    let evaluable =
        |e: &SExpr| !e.contains_unknown() && e.eval_interval(&state.var_ranges).hi.is_some();
    if evaluable(&len_ub_expr) {
        return Some(len_ub_expr);
    }
    if evaluable(&len_expr) {
        return Some(len_expr);
    }
    mint_len_var(state, &range, arg)
}

/// Fresh symbolic `usize` over the length interval `range` when the
/// precise expr was lost — the true length lies inside, so any use as
/// an upper bound stays sound.
fn mint_len_var(
    state: &mut AbsState,
    range: &ScalarRange,
    arg: ac_frontend::ValueId,
) -> Option<SExpr> {
    range.hi?;
    let name = state.fresh_sym_var(range.clone());
    anchor_var_origin(state, &name, arg);
    Some(SExpr::var(name))
}

/// `range::next(&mut iter)` → `Option<payload>`; advances the tracked
/// iterator's `current` by one when the receiver resolves to a cell.
fn range_next_value(
    state: &mut AbsState,
    function: &ac_frontend::Function,
    args: &[ac_frontend::ValueId],
    instr: &ac_frontend::Instr,
) -> AbsValue {
    // Advance the iterator cell when the `&mut self` receiver resolves.
    if let Some(&recv) = args.first() {
        let target = state
            .values
            .get(&recv)
            .and_then(|abs| match abs {
                AbsValue::Ref(key) => Some(key.clone()),
                _ => None,
            })
            .and_then(|key| match state.resolve_place(&key) {
                crate::state::PlaceTarget::Cell(k) => Some(k),
                _ => None,
            });
        if let Some(cell) = target {
            if let Some(AbsValue::IterRange { current, end }) = state.cell(&cell) {
                let next_current = SExpr::Add(Box::new(current), Box::new(SExpr::Const(1)));
                state.mem.insert(
                    cell.clone(),
                    AbsValue::IterRange {
                        current: next_current,
                        end,
                    },
                );
                state.written_places.insert(cell.skeleton());
            }
        }
    }
    // `Option<T>` payload: element type from the produced value's
    // `Option<T>` argument; range is the element type's, expr unknown
    // (the payload varies per iteration — a per-`it` value is not
    // expressible here).
    let payload = instr
        .produces
        .and_then(|id| function.values.get(id.0 as usize))
        .and_then(|v| match &v.ty {
            Type::Adt { args, .. } if args.len() == 1 => Some(args[0].clone()),
            _ => None,
        })
        .and_then(|ty| match &ty {
            Type::Int(t) => Some(ScalarRange::of_type(*t)),
            Type::Bool => Some(ScalarRange::between(Some(0), Some(1))),
            Type::Char => Some(ScalarRange::between(Some(0), Some(0x10_FFFF))),
            _ => None,
        })
        .unwrap_or_else(ScalarRange::full);
    AbsValue::Tuple(vec![AbsValue::scalar(payload, SExpr::unknown())])
}

// ---------------------------------------------------------------------
// Residual external families (issue #217)
// ---------------------------------------------------------------------
//
// The families below are the externals that survived the primary
// classifier chain on real Charon output: `mem::drop` glue, `Clone` /
// `Into::into` payload moves, `str::repeat`, and the `Fn*` vtable shims
// (`core::ops::function::FnMut::call_mut` & friends) emitted for closure
// calls. Each model is disclosed as a `library_contract` assumption like
// every other recognized external; genuinely unknown callees (user-crate
// trait shims whose monomorph cannot be resolved statically, separate
// dependency crates without a pinned model) keep the honest Unknown
// treatment.

/// Per-element abstract-step constant for heap-payload-proportional
/// externals (`mem::drop` teardown, `clone`, `Into::into`,
/// `str::repeat`): one element costs a small constant under the pinned
/// contract; the element *count* is tracked or a fresh symbolic `usize`.
const PAYLOAD_PER_ELEMENT_STEPS: i128 = 8;

/// Whether `ty` is an O(1) value type for clone/drop/convert purposes:
/// scalars, references, and function items move or copy without
/// touching heap payload. Unsized `str`/`[T]` never appear by value;
/// `Adt`/`Tuple`/`Array`/`Opaque` may own heap and stay payload-sized.
fn is_scalar_ty(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Unit
            | Type::Never
            | Type::Bool
            | Type::Char
            | Type::Int(_)
            | Type::Float(_)
            | Type::Ref { .. }
            | Type::Function { .. }
    )
}

/// Re-anchors a freshly minted symbolic variable to the content origin
/// of `arg` when known, so quantities derived from `arg` (lengths,
/// remaining counts) join the originating consume event rather than
/// the use site (#289).
fn anchor_var_origin(state: &mut AbsState, name: &str, arg: ac_frontend::ValueId) {
    if let Some(span) = state.content_origin_of(arg) {
        state.var_origins.insert(name.to_owned(), span);
    }
    // Record which parameters the anchored quantity derives from so
    // summary substitution can re-anchor the renamed variable to the
    // actual argument's content origin (#350).
    let deps = state.value_arg_deps(arg);
    if !deps.is_empty() {
        state.var_arg_deps.insert(name.to_owned(), deps);
    }
}

/// A fresh symbolic `usize` — the universal bound on any terminating
/// payload/iteration count (same argument as [`fresh_iter_value`]).
/// `anchor` re-anchors the variable to the content origin of the value
/// it bounds when one is known (#289).
fn fresh_usize_expr(state: &mut AbsState, anchor: Option<ac_frontend::ValueId>) -> SExpr {
    let name = state.fresh_sym_var(ScalarRange::of_type(ac_frontend::IntTy::Usize));
    if let Some(arg) = anchor {
        anchor_var_origin(state, &name, arg);
    }
    SExpr::var(name)
}

/// The declared type of the value `instr` produces, when present.
fn produced_ty(function: &ac_frontend::Function, instr: &ac_frontend::Instr) -> Option<Type> {
    instr
        .produces
        .and_then(|id| function.values.get(id.0 as usize))
        .map(|v| v.ty.clone())
}

/// The declared type of call argument `arg`, when present.
fn arg_ty(function: &ac_frontend::Function, arg: ac_frontend::ValueId) -> Option<Type> {
    function.values.get(arg.0 as usize).map(|v| v.ty.clone())
}

/// Shared charge for payload-proportional externals: adds
/// `per_element * len_expr` abstract steps and records the
/// `library_contract` assumption + evidence (same disclosure
/// discipline as [`charge_length_call`]).
fn charge_payload_call(
    state: &mut AbsState,
    path: &str,
    per_element: i128,
    len_expr: SExpr,
    residual: &str,
    summary: &str,
) {
    let cost = SExpr::Mul(Box::new(SExpr::Const(per_element)), Box::new(len_expr)).simplify();
    let prev = state.steps.clone();
    state.steps = state.cap_expr(SExpr::Add(Box::new(prev), Box::new(cost.clone())));
    // Hidden per-element iterations (nested drop glue, `Clone`/`From`
    // impl bodies) are bounded by the same `per_element` pinned
    // constant — every iteration performs at least one modeled step —
    // so the per-element step charge is also a sound iteration upper
    // (issue #256). The modeled per-element *maximum* makes the
    // interval minimum unreachable whenever `len_expr` has a positive
    // lower endpoint, so lower bounds are dropped via
    // `cost_lower_suspect`.
    state.charge_iters(cost);
    state.cost_lower_suspect = true;
    state.assume(Assumption {
        id: format!("library_contract:{path}"),
        tier: AssumptionTier::EnvironmentContract,
        predicate: AssumptionPredicate {
            kind: "library_contract".to_owned(),
            parameters: std::collections::BTreeMap::from([("api".to_owned(), path.to_owned())]),
        },
        state: library_contract_state(path, state.call_library.as_ref()),
        depends_on: Vec::new(),
        residuals: vec![residual.to_owned()],
    });
    state.evidence.push(Evidence {
        kind: EvidenceKind::LibraryContract,
        summary: summary.to_owned(),
        span: None,
    });
}

/// Element-visit count for a container op's internal linear pass
/// (`retain`/`remove`/`insert`/`clear`/`vec![x; n]`): the tracked
/// `len_expr` for [`AllocRef::Direct`] allocations, a fresh symbolic
/// `usize` for members and untracked lengths — every terminating pass
/// visits at most `usize::MAX` elements (same argument as
/// [`fresh_iter_value`], issue #256).
fn container_visit_expr(
    state: &mut AbsState,
    target: AllocRef,
    anchor: Option<ac_frontend::ValueId>,
) -> SExpr {
    match target {
        AllocRef::Direct(id) => state
            .allocs
            .get(&id)
            .map(|info| info.len_expr.clone())
            .filter(|expr| !expr.is_unknown())
            .unwrap_or_else(|| fresh_usize_expr(state, anchor)),
        AllocRef::Member(_) => fresh_usize_expr(state, anchor),
    }
}

/// Charges a container op's internal element pass: `per_element *
/// visit_expr` steps and the same expression to `iters` — hidden
/// per-element iterations (drop glue, the `retain` predicate) are
/// bounded by the `per_element` pinned constant since every iteration
/// performs at least one modeled step (issue #256).
/// `lower_safe = false` marks `cost_lower_suspect` — used when the
/// real pass may visit fewer elements than `visit_expr`'s lower
/// endpoint (e.g. `remove`/`insert` shift `len - index` elements) or
/// the per-element cost is contract-assumed rather than exact.
fn charge_elem_pass(
    state: &mut AbsState,
    visit_expr: SExpr,
    per_element: i128,
    lower_safe: bool,
    summary: &str,
) {
    let cost = SExpr::Mul(Box::new(SExpr::Const(per_element)), Box::new(visit_expr)).simplify();
    let prev = state.steps.clone();
    state.steps = state.cap_expr(SExpr::Add(Box::new(prev), Box::new(cost.clone())));
    state.charge_iters(cost);
    if !lower_safe {
        state.cost_lower_suspect = true;
    }
    state.evidence.push(Evidence {
        kind: EvidenceKind::LibraryContract,
        summary: summary.to_owned(),
        span: None,
    });
}

/// Binds `instr.produces` to an unknown payload after a modeled
/// external call (the result is data-dependent).
fn bind_unknown_result(
    state: &mut AbsState,
    instr: &ac_frontend::Instr,
    args: &[ac_frontend::ValueId],
) {
    if let Some(id) = instr.produces {
        state.values.insert(id, AbsValue::unknown());
        let deps = state.args_arg_deps(args);
        state.record_value_deps(id, deps);
    }
}

/// Whether `path` is a `Fn*` vtable-shim invocation
/// (`core::ops::function::Fn::call`, `FnMut::call_mut`,
/// `FnOnce::call_once`) — the lowering records closure calls through
/// these trait paths as externals even though the closure body is a
/// lowered function in the same program.
fn is_fn_shim_path(path: &str) -> bool {
    matches!(
        path,
        "core::ops::function::Fn::call"
            | "core::ops::function::FnMut::call_mut"
            | "core::ops::function::FnOnce::call_once"
    )
}

/// Models residual external families that survive the primary
/// classifier chain (issue #217). Returns `true` when `path` was
/// claimed; the caller then skips the honest-Unknown fallback.
///
/// - `core::mem::drop`/`std::mem::drop`: O(1) for scalar payloads;
///   tracked nested containers charge the member-family sum; other
///   heap payloads charge `8 * usize`-bounded teardown count. Drop
///   glue may run user `Drop` impls → `may_abort`, termination stays
///   clean under the recorded contract assumption.
/// - `core::clone::impls::clone` (slice/`str` clone impl): O(length).
/// - `core::clone::Clone::clone` / `core::convert::Into::into`:
///   scalar results are O(1); payload results charge
///   `8 * tracked-or-symbolic length`.
/// - `alloc::str::repeat`: O(output length), may panic on capacity
///   overflow.
/// - `core::ops::function::Fn*` shims: fixed [`CALLBACK_STEPS`]
///   charge — the same at-most-once-closure contract as
///   [`callback_apply`].
#[must_use]
pub fn extended_apply(
    state: &mut AbsState,
    function: &ac_frontend::Function,
    path: &str,
    library: Option<&ac_frontend::LibraryRef>,
    args: &[ac_frontend::ValueId],
    instr: &ac_frontend::Instr,
) -> bool {
    match path {
        "core::mem::drop" | "std::mem::drop" => {
            drop_apply(state, function, path, library, args, instr)
        }
        "core::clone::impls::clone" => slice_clone_apply(state, path, library, args, instr),
        "core::clone::Clone::clone" | "core::convert::Into::into" => {
            payload_convert_apply(state, function, path, library, args, instr)
        }
        "alloc::str::repeat" => str_repeat_apply(state, path, args, instr),
        p if is_fn_shim_path(p) => fn_shim_apply(state, path),
        _ => false,
    }
}

/// `mem::drop<T>(t)`: runs `T`'s drop glue. Scalar/reference payloads
/// are O(1); tracked allocations charge their teardown count (the
/// member-family sum for nested containers — the §6.2.1 quantity that
/// bounds `sum(len(g[i]))`); everything else charges
/// [`PAYLOAD_PER_ELEMENT_STEPS`] per element over a symbolic `usize`
/// (every terminating teardown touches at most `usize::MAX` elements).
fn drop_apply(
    state: &mut AbsState,
    function: &ac_frontend::Function,
    path: &str,
    library: Option<&ac_frontend::LibraryRef>,
    args: &[ac_frontend::ValueId],
    instr: &ac_frontend::Instr,
) -> bool {
    let scalar_arg = args
        .first()
        .and_then(|&a| arg_ty(function, a))
        .is_some_and(|ty| is_scalar_ty(&ty));
    if scalar_arg {
        record_cheap_contract(state, path, library);
        bind_unknown_result(state, instr, args);
        return true;
    }
    // Tracked-allocation refinements: scalar elements need no
    // per-element teardown (dealloc only → O(1)); nested containers
    // charge the member-family sum, the precise teardown count.
    if let Some(AllocRef::Direct(id)) = args.first().and_then(|&a| resolve_alloc(state, a)) {
        if let Some(info) = state.allocs.get(&id) {
            match &info.kind {
                AllocKind::Nested { .. } => {
                    let sum = SExpr::Add(
                        Box::new(info.member_base.clone()),
                        Box::new(info.member_delta_expr.clone()),
                    )
                    .simplify();
                    let len_expr = if sum.is_unknown() {
                        fresh_usize_expr(state, args.first().copied())
                    } else {
                        sum
                    };
                    charge_payload_call(
                        state,
                        path,
                        PAYLOAD_PER_ELEMENT_STEPS,
                        len_expr,
                        "drop glue charged per element over the member-family sum; user Drop impls assumed O(1) per element and terminating",
                        &format!(
                            "mem::drop {path} modeled as O(teardown count) over tracked member sum"
                        ),
                    );
                    state.may_abort = true;
                    bind_unknown_result(state, instr, args);
                    return true;
                }
                _ => {
                    if alloc_elem(info).is_some_and(is_scalar_ty) {
                        // `Vec<i32>`/`[u8; N]`-style payloads: buffer
                        // dealloc only, no element teardown.
                        record_cheap_contract(state, path, library);
                        bind_unknown_result(state, instr, args);
                        return true;
                    }
                }
            }
        }
    }
    // Untracked or heap-typed payload: teardown bounded by a symbolic
    // `usize` count (sound for every terminating drop).
    let len_expr = fresh_usize_expr(state, args.first().copied());
    charge_payload_call(
        state,
        path,
        PAYLOAD_PER_ELEMENT_STEPS,
        len_expr,
        "drop glue charged per element over a usize-bounded teardown count; user Drop impls assumed O(1) per element and terminating",
        &format!("mem::drop {path} modeled as O(teardown) over symbolic usize count"),
    );
    state.may_abort = true;
    bind_unknown_result(state, instr, args);
    true
}

/// `core::clone::impls::clone` — the `[T]`/`str` `Clone` impl:
/// O(length) copy into a fresh allocation. The receiver is a fat
/// pointer whose length is rarely tracked; a symbolic `usize` charge
/// is the sound over-approximation.
fn slice_clone_apply(
    state: &mut AbsState,
    path: &str,
    _library: Option<&ac_frontend::LibraryRef>,
    args: &[ac_frontend::ValueId],
    instr: &ac_frontend::Instr,
) -> bool {
    let len_expr = args
        .first()
        .and_then(|&a| container_len_ub_expr(state, a))
        .unwrap_or_else(|| fresh_usize_expr(state, args.first().copied()));
    charge_payload_call(
        state,
        path,
        PAYLOAD_PER_ELEMENT_STEPS,
        len_expr,
        "slice/str clone charged per element over a usize-bounded length",
        &format!("clone impl {path} modeled as O(length)"),
    );
    bind_unknown_result(state, instr, args);
    true
}

/// `Clone::clone` / `Into::into` shims: scalar results are O(1) moves;
/// payload results charge per element over the tracked container
/// length when the receiver resolves, else a symbolic `usize`.
/// `into` additionally covers `From::from` conversions whose impl may
/// allocate (`&str → String`) — hence the payload charge is keyed on
/// the *produced* type, not the receiver's.
fn payload_convert_apply(
    state: &mut AbsState,
    function: &ac_frontend::Function,
    path: &str,
    library: Option<&ac_frontend::LibraryRef>,
    args: &[ac_frontend::ValueId],
    instr: &ac_frontend::Instr,
) -> bool {
    if produced_ty(function, instr).is_some_and(|ty| is_scalar_ty(&ty)) {
        record_cheap_contract(state, path, library);
        bind_unknown_result(state, instr, args);
        return true;
    }
    let len_expr = args
        .first()
        .and_then(|&a| container_len_ub_expr(state, a))
        .unwrap_or_else(|| fresh_usize_expr(state, args.first().copied()));
    charge_payload_call(
        state,
        path,
        PAYLOAD_PER_ELEMENT_STEPS,
        len_expr,
        "clone/into payload charged per element over a usize-bounded length; user Clone/From impls assumed linear-bounded",
        &format!("convert {path} modeled as O(payload length)"),
    );
    state.may_abort = true;
    bind_unknown_result(state, instr, args);
    true
}

/// `alloc::str::repeat(n)`: produces `self.len * n` bytes — O(output
/// length). The output length is a fresh symbolic `usize` (bounded by
/// `String`'s `isize::MAX` capacity contract); the call panics on
/// capacity overflow → `may_abort`.
fn str_repeat_apply(
    state: &mut AbsState,
    path: &str,
    args: &[ac_frontend::ValueId],
    instr: &ac_frontend::Instr,
) -> bool {
    let len_expr = fresh_usize_expr(state, args.first().copied());
    charge_payload_call(
        state,
        path,
        PAYLOAD_PER_ELEMENT_STEPS,
        len_expr,
        "str::repeat charged per output byte over a usize-bounded length; panics on capacity overflow",
        &format!("str repeat {path} modeled as O(output length)"),
    );
    state.may_abort = true;
    bind_unknown_result(state, instr, args);
    true
}

/// `core::ops::function::Fn*` shim invocations: the closure body is a
/// lowered function, but the vtable-shim path carries no callee
/// identity the analyzer can resolve statically (monomorph names
/// collide). Charged [`CALLBACK_STEPS`] flat — the same
/// at-most-once-closure contract as [`callback_apply`] — under a
/// `library_contract` assumption.
fn fn_shim_apply(state: &mut AbsState, path: &str) -> bool {
    let prev = state.steps.clone();
    state.steps = state.cap_expr(SExpr::Add(
        Box::new(prev),
        Box::new(SExpr::Const(CALLBACK_STEPS)),
    ));
    // Same hidden-closure contract as `callback_apply`: internal
    // iterations bounded by `CALLBACK_STEPS`, lower bound dropped
    // because the real closure may iterate zero times (issue #256).
    state.charge_iters(SExpr::Const(CALLBACK_STEPS));
    state.cost_lower_suspect = true;
    state.assume(Assumption {
        id: format!("library_contract:{path}"),
        tier: AssumptionTier::EnvironmentContract,
        predicate: AssumptionPredicate {
            kind: "library_contract".to_owned(),
            parameters: std::collections::BTreeMap::from([(
                "api".to_owned(),
                path.to_owned(),
            )]),
        },
        state: library_contract_state(path, state.call_library.as_ref()),
        depends_on: Vec::new(),
        residuals: vec![format!(
            "closure invocation charged {CALLBACK_STEPS} steps; closure body cost bounded by the pinned-contract assumption"
        )],
    });
    state.evidence.push(Evidence {
        kind: EvidenceKind::LibraryContract,
        summary: format!("Fn shim {path} modeled as fixed closure charge"),
        span: None,
    });
    true
}

/// Extracts the callee path from a [`CallTarget`] when it is a resolved
/// external path.
#[must_use]
pub fn external_path(target: &CallTarget) -> Option<&str> {
    match target {
        CallTarget::External { path, .. } => Some(path.as_str()),
        _ => None,
    }
}

/// Resolves a call argument value to the allocation it denotes, if the
/// abstract state tracks it. [`AbsValue::Ref`] arguments (e.g. the
/// `&mut self` receiver produced by `InstrKind::Ref`) are chased
/// through [`AbsState::resolve_place`].
#[must_use]
pub fn resolve_alloc(state: &AbsState, arg: ac_frontend::ValueId) -> Option<AllocRef> {
    let abs = state.values.get(&arg)?;
    alloc_ref_of(state, abs, 0)
}

/// [`resolve_alloc`] on an already-fetched [`AbsValue`], chasing
/// reference targets with a depth cap.
fn alloc_ref_of(state: &AbsState, abs: &AbsValue, depth: u32) -> Option<AllocRef> {
    const MAX_REF_CHASE: u32 = 8;
    if depth >= MAX_REF_CHASE {
        return None;
    }
    match abs {
        AbsValue::Aggregate(id) => Some(AllocRef::Direct(*id)),
        AbsValue::Member { alloc, .. } => Some(AllocRef::Member(*alloc)),
        AbsValue::Ref(key) => match state.resolve_place(key) {
            crate::state::PlaceTarget::Cell(k) => state
                .cell(&k)
                .and_then(|inner| alloc_ref_of(state, &inner, depth + 1)),
            crate::state::PlaceTarget::Member { alloc, .. } => Some(AllocRef::Member(alloc)),
            crate::state::PlaceTarget::Unknown => None,
        },
        _ => None,
    }
}

/// Element type carried by an allocation, when known.
#[must_use]
pub fn alloc_elem(info: &AllocInfo) -> Option<&Type> {
    match &info.kind {
        AllocKind::VecLike { elem }
        | AllocKind::Nested { elem }
        | AllocKind::ArrayLike { elem, .. } => elem.as_ref(),
    }
}

/// Applies a recognized container operation to the abstract state.
///
/// `args[0]` is the receiver for method calls; for [`ContainerOp::New`]
/// the result is a fresh allocation returned via the out-param.
///
/// Returns `Some(AbsValue)` when the op produces a value to bind
/// (only [`ContainerOp::New`] and `pop`'s `Option` — the `Option` is
/// modeled as `Unknown` since its payload type is opaque here).
#[allow(clippy::too_many_lines)] // op dispatch is clearest as one match
pub fn apply(
    state: &mut AbsState,
    call: &ContainerCall,
    args: &[ac_frontend::ValueId],
    library: Option<&ac_frontend::LibraryRef>,
) -> Option<AbsValue> {
    record_contract(state, call, library);
    match call.op {
        ContainerOp::New => {
            let elem = call.elem.clone();
            let id = state.fresh_alloc();
            let mut info = if is_nested_elem(elem.as_ref()) {
                AllocInfo::nested(elem, ScalarRange::point(0), SExpr::Const(0))
            } else {
                AllocInfo::vec_like(elem, ScalarRange::point(0), SExpr::Const(0))
            };
            // `with_capacity(n)`: capacity ≥ n is a *lower* bound only;
            // length stays 0. `Vec::new` has no args.
            if let Some(AbsValue::Scalar { range, .. }) =
                args.first().and_then(|v| state.values.get(v))
            {
                info.cap_lo = info.cap_lo.join(range);
                info.cap_lo.hi = None;
            }
            state.allocs.insert(id, info);
            state.alloc_multiplicity.insert(id, SExpr::Const(1));
            if !state.delta_stack.is_empty() {
                state.loop_created_allocs.insert(id);
            }
            Some(AbsValue::Aggregate(id))
        }
        ContainerOp::Push | ContainerOp::Insert => {
            let Some(target) = args.first().and_then(|a| resolve_alloc(state, *a)) else {
                invalidate_all_relations(state);
                return None;
            };
            // `Vec::insert` shifts the tail — an internal O(len) pass
            // the IR never sees; `push` is amortized O(1) (realloc
            // copy is covered by the disclosed capacity contract).
            if call.op == ContainerOp::Insert {
                let visit = container_visit_expr(state, target, args.first().copied());
                charge_elem_pass(
                    state,
                    visit,
                    PAYLOAD_PER_ELEMENT_STEPS,
                    false,
                    "Vec::insert modeled as O(len) tail shift plus amortized insert",
                );
            }
            let dep_id = match target {
                AllocRef::Member(id) | AllocRef::Direct(id) => id,
            };
            record_alloc_arg_deps(state, dep_id, args);
            match target {
                // `g[u].push(x)` / `g[u].insert(.., x)`: one element appended
                // to one member → family sum +1 (§6.2.1).
                AllocRef::Member(id) => {
                    bump_member(state, id, &ScalarRange::point(1), &SExpr::Const(1));
                }
                AllocRef::Direct(id) => {
                    // Outer container length +1.
                    bump_len(state, id, &ScalarRange::point(1), &SExpr::Const(1));
                    // For a container-of-containers the pushed *element*
                    // is itself a container: `sum(len(g[i]))` grows by the
                    // pushed value's own length (§6.2.1 adjacency lists).
                    if is_nested(state, id) {
                        let value_arg = if call.op == ContainerOp::Push {
                            args.get(1)
                        } else {
                            args.get(2)
                        };
                        let (expr, range) = value_arg.map_or_else(
                            || (SExpr::unknown(), ScalarRange::between(Some(0), None)),
                            |v| pushed_len(state, *v),
                        );
                        bump_member(state, id, &range, &expr);
                    }
                }
            }
            if call.op == ContainerOp::Insert {
                state.may_abort = true; // index validity unproven
            }
            None
        }
        // Set/map `insert` (`BTreeSet`/`HashSet`/`BTreeMap`/`HashMap`):
        // may-dedup — the length grows by `{0,1}`, so the exact
        // `len_expr` channel is poisoned while `len_ub_expr` accrues
        // `+1` per call site (#360). Iteration-driven consumers read
        // the UB channel and keep input-derived trip counts.
        ContainerOp::DedupInsert => {
            let Some(target) = args.first().and_then(|a| resolve_alloc(state, *a)) else {
                invalidate_all_relations(state);
                return None;
            };
            if let AllocRef::Direct(id) = target {
                record_alloc_arg_deps(state, id, args);
                dedup_insert_delta(state, id);
            }
            None
        }
        // `entry(k)` returns an `Entry` handle modeled as a member of
        // the map alloc; `and_modify`/`or_insert*` resolve it back for
        // length accounting (#364). The handle itself mutates nothing.
        ContainerOp::Entry => {
            let result = match args.first().and_then(|a| resolve_alloc(state, *a)) {
                Some(AllocRef::Direct(id)) => {
                    let index = args
                        .get(1)
                        .and_then(|v| state.values.get(v))
                        .and_then(|a| match a {
                            AbsValue::Scalar { expr, .. } => Some(expr.clone()),
                            _ => None,
                        })
                        .unwrap_or_else(SExpr::unknown);
                    AbsValue::Member { alloc: id, index }
                }
                // Maps nested inside other containers are untracked;
                // the handle degrades to `Unknown`.
                _ => AbsValue::unknown(),
            };
            Some(result)
        }
        // `and_modify` never inserts — propagate the receiver handle so
        // a chained `or_insert*` still resolves the map (#364).
        ContainerOp::EntryModify => Some(
            args.first()
                .and_then(|a| state.values.get(a))
                .cloned()
                .unwrap_or_else(AbsValue::unknown),
        ),
        // `or_insert*` may insert when the entry is vacant — the same
        // `{0,1}` may-growth channel as `DedupInsert`, recorded on the
        // map alloc the handle references (#364).
        ContainerOp::EntryInsert => {
            let Some(target) = args.first().and_then(|a| resolve_alloc(state, *a)) else {
                invalidate_all_relations(state);
                return None;
            };
            let id = match target {
                AllocRef::Direct(id) | AllocRef::Member(id) => id,
            };
            record_alloc_arg_deps(state, id, args);
            dedup_insert_delta(state, id);
            None
        }
        ContainerOp::Pop => {
            let Some(target) = args.first().and_then(|a| resolve_alloc(state, *a)) else {
                invalidate_all_relations(state);
                return None;
            };
            match target {
                // Member emptiness is untracked → delta ∈ {-1, 0}.
                AllocRef::Member(id) => {
                    bump_member(
                        state,
                        id,
                        &ScalarRange::between(Some(-1), Some(0)),
                        &SExpr::unknown(),
                    );
                }
                AllocRef::Direct(id) => {
                    // new len ∈ [max(0, lo-1), hi]: upper bound preserved
                    // (§6.2.1: 削除のみなら旧上界は維持できる), lower may
                    // drop by at most 1. Exact −1 only when provably
                    // non-empty.
                    let provable = state
                        .allocs
                        .get(&id)
                        .is_some_and(|i| i.len.lo.is_some_and(|lo| lo >= 1));
                    if let Some(info) = state.allocs.get_mut(&id) {
                        let new_lo = info.len.lo.map(|lo| lo.saturating_sub(1).max(0));
                        info.len = ScalarRange::between(new_lo, info.len.hi);
                        info.len_expr = if provable {
                            SExpr::Sub(Box::new(info.len_expr.clone()), Box::new(SExpr::Const(1)))
                        } else {
                            SExpr::unknown()
                        };
                        if provable {
                            info.len_ub_expr = SExpr::Sub(
                                Box::new(info.len_ub_expr.clone()),
                                Box::new(SExpr::Const(1)),
                            );
                        }
                    }
                    state.record_len_delta_ub(
                        id,
                        if provable {
                            SExpr::Const(-1)
                        } else {
                            SExpr::unknown()
                        },
                        SExpr::Const(0),
                    );
                    if is_nested(state, id) {
                        // The removed member's length leaves the family sum.
                        shrink_member_unknown(state, id);
                    }
                    state.refresh_peak_bytes();
                }
            }
            // `Option<T>` result: payload type unknown here.
            Some(AbsValue::unknown())
        }
        ContainerOp::Clear => {
            let Some(target) = args.first().and_then(|a| resolve_alloc(state, *a)) else {
                invalidate_all_relations(state);
                return None;
            };
            // `clear` drops every element: an internal teardown pass
            // over the pre-clear length (issue #256).
            let visit = container_visit_expr(state, target, args.first().copied());
            charge_elem_pass(
                state,
                visit,
                PAYLOAD_PER_ELEMENT_STEPS,
                false,
                "Vec::clear modeled as O(len) element teardown",
            );
            match target {
                AllocRef::Member(id) => {
                    // Clearing one member subtracts its (untracked) length.
                    shrink_member_unknown(state, id);
                }
                AllocRef::Direct(id) => {
                    let old_len_expr = state
                        .allocs
                        .get(&id)
                        .map_or_else(SExpr::unknown, |i| i.len_expr.clone());
                    if let Some(info) = state.allocs.get_mut(&id) {
                        info.len = ScalarRange::point(0);
                        info.len_expr = SExpr::Const(0);
                        info.len_ub_expr = SExpr::Const(0);
                        // Capacity is retained by `clear`; keep cap_lo.
                        if matches!(info.kind, AllocKind::Nested { .. }) {
                            // All members dropped: family sum → 0, i.e.
                            // delta becomes `-member_base`.
                            let base = info.member_base.clone();
                            info.member_delta_expr =
                                SExpr::Sub(Box::new(SExpr::Const(0)), Box::new(base));
                            let br = info.member_base_range.clone();
                            info.member_delta = ScalarRange::between(
                                br.hi.and_then(i128::checked_neg),
                                br.lo.and_then(i128::checked_neg),
                            );
                        }
                    }
                    state.record_len_delta_ub(
                        id,
                        SExpr::Sub(Box::new(SExpr::Const(0)), Box::new(old_len_expr)),
                        SExpr::Const(0),
                    );
                    state.refresh_peak_bytes();
                }
            }
            None
        }
        ContainerOp::SwapRemove | ContainerOp::Remove => {
            let Some(target) = args.first().and_then(|a| resolve_alloc(state, *a)) else {
                invalidate_all_relations(state);
                return None;
            };
            state.may_abort = true; // panics on out-of-range index
            // `Vec::remove` shifts the tail — an internal O(len) pass;
            // `swap_remove` is O(1) (issue #256).
            if call.op == ContainerOp::Remove {
                let visit = container_visit_expr(state, target, args.first().copied());
                charge_elem_pass(
                    state,
                    visit,
                    PAYLOAD_PER_ELEMENT_STEPS,
                    false,
                    "Vec::remove modeled as O(len) tail shift",
                );
            }
            match target {
                AllocRef::Member(id) => {
                    bump_member(state, id, &ScalarRange::point(-1), &SExpr::Const(-1));
                }
                AllocRef::Direct(id) => {
                    // Definitely removes one element on non-panicking
                    // paths: len' = len - 1.
                    if let Some(info) = state.allocs.get_mut(&id) {
                        info.len = ScalarRange::between(
                            info.len.lo.map(|lo| lo.saturating_sub(1).max(0)),
                            info.len.hi.map(|hi| hi.saturating_sub(1)),
                        );
                        info.len_expr =
                            SExpr::Sub(Box::new(info.len_expr.clone()), Box::new(SExpr::Const(1)));
                        info.len_ub_expr = SExpr::Sub(
                            Box::new(info.len_ub_expr.clone()),
                            Box::new(SExpr::Const(1)),
                        );
                    }
                    state.record_len_delta_ub(id, SExpr::Const(-1), SExpr::Const(0));
                    if is_nested(state, id) {
                        shrink_member_unknown(state, id);
                    }
                    state.refresh_peak_bytes();
                }
            }
            // remove/swap_remove return the element — type unknown here.
            Some(AbsValue::unknown())
        }
        ContainerOp::Retain => {
            let Some(target) = args.first().and_then(|a| resolve_alloc(state, *a)) else {
                invalidate_all_relations(state);
                return None;
            };
            // `retain` scans every element through the predicate — an
            // internal O(len) pass plus per-element callback work the
            // IR never sees (issue #256).
            let visit = container_visit_expr(state, target, args.first().copied());
            charge_elem_pass(
                state,
                visit,
                PAYLOAD_PER_ELEMENT_STEPS,
                false,
                "Vec::retain modeled as O(len) predicate scan",
            );
            match target {
                AllocRef::Member(id) => shrink_member_unknown(state, id),
                AllocRef::Direct(id) => {
                    if let Some(info) = state.allocs.get_mut(&id) {
                        info.len = ScalarRange::between(Some(0), info.len.hi);
                        info.len_expr = SExpr::unknown();
                        if matches!(info.kind, AllocKind::Nested { .. }) {
                            shrink_member_fields(info);
                        }
                    }
                    state.record_len_delta_ub(id, SExpr::unknown(), SExpr::Const(0));
                    if is_nested(state, id) {
                        state.record_member_delta(id, SExpr::unknown());
                    }
                }
            }
            None
        }
        ContainerOp::Len => {
            // Non-mutating read: an unresolvable receiver yields an
            // unknown-but-nonnegative length — never invalidation.
            let unknown_len =
                || AbsValue::scalar(ScalarRange::between(Some(0), None), SExpr::unknown());
            let result = args
                .first()
                .and_then(|a| resolve_alloc(state, *a))
                .map_or_else(unknown_len, |target| match target {
                    AllocRef::Direct(id) => {
                        state.allocs.get(&id).map_or_else(unknown_len, |info| {
                            AbsValue::scalar(info.len.clone(), info.len_expr.clone())
                        })
                    }
                    // Member lengths are not tracked individually.
                    AllocRef::Member(_) => unknown_len(),
                });
            Some(result)
        }
        ContainerOp::Index => {
            // Bounds check may panic; index validity is unproven.
            state.may_abort = true;
            let result = match args.first().and_then(|a| resolve_alloc(state, *a)) {
                // `g[u]` on a container-of-containers yields a member
                // reference/value tracked through the parent's
                // member-sum delta.
                Some(AllocRef::Direct(id)) if is_nested(state, id) => {
                    let index_expr = args
                        .get(1)
                        .and_then(|v| state.values.get(v))
                        .and_then(|a| match a {
                            AbsValue::Scalar { expr, .. } => Some(expr.clone()),
                            _ => None,
                        })
                        .unwrap_or_else(SExpr::unknown);
                    AbsValue::Member {
                        alloc: id,
                        index: index_expr,
                    }
                }
                _ => AbsValue::unknown(),
            };
            Some(result)
        }
        ContainerOp::FromElem => {
            // `vec![elem; n]`: `args[0]` is the repeated element,
            // `args[1]` the count. Fresh container of length `n`.
            let elem = call.elem.clone();
            let (len_range, len_expr) = args.get(1).and_then(|v| state.values.get(v)).map_or_else(
                || (ScalarRange::between(Some(0), None), SExpr::unknown()),
                |a| match a {
                    AbsValue::Scalar { range, expr } => (range.clone(), expr.clone()),
                    _ => (ScalarRange::between(Some(0), None), SExpr::unknown()),
                },
            );
            let len_range = ScalarRange::between(len_range.lo.map(|l| l.max(0)), len_range.hi);
            let id = state.fresh_alloc();
            let nested_elem = is_nested_elem(elem.as_ref());
            let mut info = if nested_elem {
                // Every member starts as a clone of `elem`: the initial
                // family sum is `n * len(elem)` (§6.2.1 member_base).
                let (base_expr, base_range) = args.first().map_or_else(
                    || (SExpr::unknown(), ScalarRange::between(Some(0), None)),
                    |v| pushed_len(state, *v),
                );
                let mut info = AllocInfo::nested(elem, len_range.clone(), len_expr.clone());
                info.member_base = SExpr::Mul(Box::new(len_expr.clone()), Box::new(base_expr));
                info.member_base_range = len_range.mul(&base_range);
                info
            } else {
                AllocInfo::vec_like(elem, len_range.clone(), len_expr.clone())
            };
            // Capacity is at least the length but may be larger.
            info.cap_lo = ScalarRange::between(len_range.lo, None);
            state.allocs.insert(id, info);
            state.alloc_multiplicity.insert(id, SExpr::Const(1));
            if !state.delta_stack.is_empty() {
                state.loop_created_allocs.insert(id);
            }
            // `vec![elem; n]` fills `n` slots — an internal O(n) pass
            // (plus `n * len(elem)` member-element clones for nested
            // element types, covered by a symbolic-`usize` visit count)
            // the IR never sees (issue #256).
            let visit = if nested_elem || len_expr.is_unknown() {
                fresh_usize_expr(state, args.get(1).copied())
            } else {
                len_expr.clone()
            };
            charge_elem_pass(
                state,
                visit,
                PAYLOAD_PER_ELEMENT_STEPS,
                false,
                "vec![elem; n] modeled as O(n) fill pass",
            );
            Some(AbsValue::Aggregate(id))
        }
    }
}

/// Whether the element type is itself a Vec-like container (nested
/// tracking, §6.2.1 adjacency-list case).
fn is_nested_elem(elem: Option<&Type>) -> bool {
    let Some(Type::Adt { path, .. }) = elem else {
        return false;
    };
    path.contains("vec::Vec") || path.ends_with("::Vec") || path == "Vec"
}

/// Whether allocation `id` is a container-of-containers.
fn is_nested(state: &AbsState, id: AllocId) -> bool {
    state
        .allocs
        .get(&id)
        .is_some_and(|i| matches!(i.kind, AllocKind::Nested { .. }))
}

/// `len += delta_range`/`delta_expr` on a Direct container; raises the
/// capacity lower bound (capacity ≥ length always) without ever
/// lowering it.
fn bump_len(state: &mut AbsState, id: AllocId, delta_range: &ScalarRange, delta_expr: &SExpr) {
    let Some(info) = state.allocs.get_mut(&id) else {
        return;
    };
    info.len = info.len.add(delta_range);
    info.len_expr = SExpr::Add(
        Box::new(info.len_expr.clone()),
        Box::new(delta_expr.clone()),
    );
    // May-upper-bound channel (#352): only the non-negative part of a
    // delta can grow the length past the current bound.
    info.len_ub_expr = SExpr::Add(
        Box::new(info.len_ub_expr.clone()),
        Box::new(SExpr::NonNeg(Box::new(delta_expr.clone())).simplify()),
    );
    if let Some(lo) = info.len.lo {
        let floor = lo.max(0);
        info.cap_lo.lo = Some(info.cap_lo.lo.map_or(floor, |l| l.max(floor)));
        info.cap_lo.hi = None;
    }
    state.record_len_delta(id, delta_expr.clone());
    state.refresh_peak_bytes();
}

/// Union the parameter dependencies of every call argument into the
/// allocation's persistent `arg_deps` (#390): inserted keys/values may
/// determine the tracked length and member content even after the
/// precise exprs are poisoned, so provenance survives as a may-set.
/// Over-approximation only — it can make spec correlation *harder* to
/// verify, never fabricate it.
fn record_alloc_arg_deps(state: &mut AbsState, id: AllocId, args: &[ac_frontend::ValueId]) {
    let mut deps = std::collections::BTreeSet::new();
    for &a in args {
        deps.extend(state.value_arg_deps(a));
    }
    if deps.is_empty() {
        return;
    }
    if let Some(info) = state.allocs.get_mut(&id) {
        info.arg_deps.extend(deps);
    }
}

/// May-dedup length growth shared by set/map `insert` and the
/// `Entry::or_insert*` family: the length grows by `{0,1}`, so the
/// exact `len_expr` channel is poisoned while `len_ub_expr` accrues
/// `+1` per call site (#360, #364).
fn dedup_insert_delta(state: &mut AbsState, id: AllocId) {
    let Some(info) = state.allocs.get_mut(&id) else {
        return;
    };
    let old = info.len.clone();
    info.len = old.join(&old.add(&ScalarRange::point(1)));
    info.len_expr = SExpr::unknown();
    info.len_ub_expr = SExpr::Add(
        Box::new(info.len_ub_expr.clone()),
        Box::new(SExpr::Const(1)),
    );
    state.record_len_delta_ub(id, SExpr::unknown(), SExpr::Const(1));
    state.refresh_peak_bytes();
}

/// `member_delta += delta` on the *parent* allocation `id` — used both
/// for pushes into `g` itself (new member's length) and for element
/// pushes/pops inside a member `g[u]` (±1).
fn bump_member(state: &mut AbsState, id: AllocId, delta_range: &ScalarRange, delta_expr: &SExpr) {
    let Some(info) = state.allocs.get_mut(&id) else {
        return;
    };
    info.member_delta = info.member_delta.add(delta_range);
    info.member_delta_expr = SExpr::Add(
        Box::new(info.member_delta_expr.clone()),
        Box::new(delta_expr.clone()),
    );
    state.record_member_delta(id, delta_expr.clone());
}

/// An unknown decrease of the member-family sum: `new_sum ∈ [0, old_sum]`
/// so the delta's upper bound is preserved while the lower bound drops
/// to `-member_base.hi` (§6.2.1 削除のみなら旧上界は維持できる).
fn shrink_member_fields(info: &mut AllocInfo) {
    info.member_delta.lo = info.member_base_range.hi.and_then(i128::checked_neg);
    info.member_delta_expr = SExpr::unknown();
}

/// [`shrink_member_fields`] plus loop-delta recording.
fn shrink_member_unknown(state: &mut AbsState, id: AllocId) {
    if let Some(info) = state.allocs.get_mut(&id) {
        shrink_member_fields(info);
    }
    state.record_member_delta(id, SExpr::unknown());
}

/// Records the library contract evidence + assumption for `call`.
fn record_contract(
    state: &mut AbsState,
    call: &ContainerCall,
    library: Option<&ac_frontend::LibraryRef>,
) {
    let api_id = format!("{}::{}", call.path, op_name(call.op));
    let mut params = std::collections::BTreeMap::new();
    params.insert("api".to_owned(), call.path.clone());
    if let Some(lib) = library {
        params.insert(
            "library".to_owned(),
            format!("{}:{}", lib.name, lib.version),
        );
    }
    if call.deque {
        params.insert("container".to_owned(), "VecDeque".to_owned());
    }
    state.assume(Assumption {
        id: format!("library_contract:{api_id}"),
        tier: AssumptionTier::EnvironmentContract,
        predicate: AssumptionPredicate {
            kind: "library_contract".to_owned(),
            parameters: params,
        },
        state: library_contract_state(&call.path, library),
        depends_on: Vec::new(),
        residuals: vec![
            "capacity growth policy is not part of the std contract; byte-level bounds exclude capacity overhead".to_owned(),
            "member-sum tracking assumes no aliasing between distinct member accesses".to_owned(),
        ],
    });
    state.evidence.push(Evidence {
        kind: EvidenceKind::LibraryContract,
        summary: format!(
            "std container model {api_id} (delta rules per design §6.2.1); conditional on pinned contract"
        ),
        span: None,
    });
}

fn op_name(op: ContainerOp) -> &'static str {
    match op {
        ContainerOp::New => "new",
        ContainerOp::Push => "push",
        ContainerOp::Pop => "pop",
        ContainerOp::Clear => "clear",
        ContainerOp::SwapRemove => "swap_remove",
        ContainerOp::Remove => "remove",
        ContainerOp::Insert => "insert",
        ContainerOp::DedupInsert => "dedup_insert",
        ContainerOp::Entry => "entry",
        ContainerOp::EntryModify => "entry_modify",
        ContainerOp::EntryInsert => "entry_insert",
        ContainerOp::Retain => "retain",
        ContainerOp::Len => "len",
        ContainerOp::Index => "index",
        ContainerOp::FromElem => "from_elem",
    }
}

/// The length a pushed value contributes to a nested container's family
/// sum: an [`AbsValue::Aggregate`]'s tracked length, `Unknown` for a
/// [`AbsValue::Member`] (its individual length is not tracked), and 0
/// for scalars (not a container member).
fn pushed_len(state: &AbsState, value: ac_frontend::ValueId) -> (SExpr, ScalarRange) {
    match state.values.get(&value) {
        Some(AbsValue::Aggregate(id)) => state.allocs.get(id).map_or_else(
            || (SExpr::unknown(), ScalarRange::full()),
            |i| (i.len_expr.clone(), i.len.clone()),
        ),
        Some(AbsValue::Member { .. }) => (SExpr::unknown(), ScalarRange::between(Some(0), None)),
        _ => (SExpr::Const(0), ScalarRange::point(0)),
    }
}

/// Conservative invalidation when a recognized container op's receiver
/// cannot be resolved: every tracked relation is relaxed (§6.2.1
/// "対象・効果不明なら保守的に緩和").
fn invalidate_all_relations(state: &mut AbsState) {
    for info in state.allocs.values_mut() {
        info.invalidate_upper();
    }
    state
        .coverage_gaps
        .push("container op receiver unresolved; aggregate relations invalidated".to_owned());
}

#[cfg(test)]
mod tests {
    use ac_frontend::function::{Block, Function, Signature};
    use ac_frontend::span::{FileId, Position, SourceSpan};
    use ac_frontend::types::Type;

    use super::*;

    fn empty_function() -> Function {
        Function {
            name: "test::f".to_owned(),
            library: None,
            signature: Signature {
                params: Vec::new(),
                return_ty: Type::Unit,
            },
            values: Vec::new(),
            body: Block::new(),
            span: SourceSpan::new(
                FileId(0),
                Position { line: 1, column: 1 },
                Position { line: 1, column: 1 },
            ),
        }
    }

    /// ADR-0014: O(log n) point operations route to the log charge;
    /// bulk/linear operations stay on `linear_per_element`.
    #[test]
    fn log2_per_call_classification() {
        for path in [
            "alloc::collections::binary_heap::BinaryHeap<T>::push",
            "alloc::collections::binary_heap::BinaryHeap<T>::pop",
            "alloc::collections::btree::map::BTreeMap<K,V>::get",
            "alloc::collections::btree::map::entry::Entry<K,V>::or_insert",
            "core::slice::binary_search",
            "core::slice::partition_point",
        ] {
            assert!(
                log2_per_call(path).is_some(),
                "{path} must be log-classified"
            );
        }
        for path in [
            // Bulk/linear heap ops stay length-proportional.
            "alloc::collections::binary_heap::BinaryHeap<T>::into_sorted_vec",
            "alloc::collections::binary_heap::from_vec",
            // BTree bulk ops stay length-proportional.
            "alloc::collections::btree::map::BTreeMap<K,V>::retain",
            "alloc::collections::btree::map::BTreeMap<K,V>::append",
            "alloc::collections::btree::map::BTreeMap<K,V>::split_off",
            // Non-std and unrecognized paths.
            "mycrate::heap::push",
            "alloc::vec::Vec<T>::push",
        ] {
            assert!(
                log2_per_call(path).is_none(),
                "{path} must not be log-classified"
            );
        }
        // Binary search keeps its 64-step linear fallback.
        assert_eq!(log2_per_call("core::slice::binary_search"), Some((8, 64)));
    }

    /// ADR-0014: an unresolved receiver mints a fresh symbolic `usize`
    /// length, so the charge renders as `8 * log2(symN) + 8` — the
    /// ac-max-parseable `log2(<ident>)` form.
    #[test]
    fn charge_log_call_mints_log2_expr() {
        let f = empty_function();
        let mut state = AbsState::new(&f);
        charge_log_call(
            &mut state,
            "alloc::collections::binary_heap::BinaryHeap<T>::push",
            8,
            8,
            &[],
            "test residual",
            "test summary",
        );
        let rendered = state.steps.render();
        assert!(
            rendered.contains("log2("),
            "expected log2 term in steps expr, got {rendered}"
        );
        // `usize`-ranged fresh var → log2 interval upper bound is 64,
        // so the numeric upper endpoint is `8 * 64 + 8 = 520`.
        let hi = state
            .steps
            .eval_interval(&state.var_ranges)
            .hi
            .expect("steps upper bound must be finite");
        assert_eq!(hi, 520);
    }

    #[test]
    fn library_contract_state_discharges_sysroot_and_pinned() {
        for path in [
            "std::vec::Vec::<T>::push",
            "alloc::vec::Vec::<T>::with_capacity",
            "core::result::Result<T,E>::unwrap",
        ] {
            assert_eq!(
                library_contract_state(path, None),
                AssumptionState::Discharged {
                    basis: DischargeBasis::ContractPinned,
                },
                "{path}"
            );
        }
        // Third-party crates stay unverified while the version is
        // unresolved (`"unknown"`), and discharge once `Cargo.lock`
        // (or equivalent) pins a concrete version.
        let unpinned = ac_frontend::LibraryRef {
            name: "proconio".to_owned(),
            version: "unknown".to_owned(),
        };
        let pinned = ac_frontend::LibraryRef {
            name: "proconio".to_owned(),
            version: "0.4.3".to_owned(),
        };
        assert_eq!(
            library_contract_state("proconio::source::read", Some(&unpinned)),
            AssumptionState::Unverified
        );
        assert_eq!(
            library_contract_state("proconio::source::read", Some(&pinned)),
            AssumptionState::Discharged {
                basis: DischargeBasis::ContractPinned,
            }
        );
        for path in ["mycrate::helper::min", "<unknown>::f"] {
            assert_eq!(
                library_contract_state(path, None),
                AssumptionState::Unverified,
                "{path}"
            );
        }
    }
}
