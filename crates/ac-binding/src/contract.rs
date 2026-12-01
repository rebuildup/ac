//! Standard-library API contract table (design doc §6.2.0, §7.4).
//!
//! Contracts are keyed by **resolved API identity + typed signature**, never
//! by source names, string literals, or macro spellings:
//!
//! - `path` is the *resolved def path* carried by
//!   [`ac_frontend::CallTarget::External`] (e.g.
//!   `"std::io::stdio::read_to_string"`, `"core::str::iter::next"`). Two
//!   different methods that render to the same path — e.g.
//!   `alloc::io::util::next` for both `Lines` and `Bytes` — are
//!   disambiguated by the *type* of the receiver argument
//!   ([`TypePattern`]).
//! - `library` pins the providing crate when the lowering recorded one;
//!   contracts declare which crate names they accept.
//!
//! Matching is deliberately conservative: an API whose signature does not
//! match the recorded pattern is *not* contracted and degrades to
//! [`crate::model::TraceNode::Opaque`] — local opacity, known-part costs
//! preserved (§6.2.0 未知の reader は局所的に Opaque).
//!
//! # Coverage (this increment)
//!
//! Covered S0 paths:
//! - `stdin().lock().bytes()` + `map`/`skip_while`/`take_while`/`collect`/
//!   `parse` token reader (token-boundary predicates recorded as an
//!   assumption — see [`TokenBoundary`]).
//! - `Read::read_to_string`/`read_to_end` + `split_whitespace`/
//!   `split_ascii_whitespace` + `next`/`parse`.
//! - `stdin().read_line`, `StdinLock::read_line`, `BufRead::read_line`,
//!   `BufRead::lines` + `split_whitespace`/`parse`.
//! - `print!`/`println!` (`std::io::stdio::_print`), `write!`/`writeln!`
//!   (`Write::write_fmt` on stdout-bound writers), `BufWriter`, stdout
//!   lock, `Stdout::write_all`, `flush`.
//! - Index-based scanners over `read_to_end` buffers: `Vec`/`slice` index
//!   (buffer view), `slice::iter` + `map` + `collect::<String>` +
//!   `str::parse`, gated on loop-guarded whitespace checks — see
//!   [`ContractKind::BufferView`] and the interpreter's
//!   `index_scanner_guard` assumption.
//!
//! Structured so remaining S0 paths slot in: `chars()`/`split(char)`
//! tokenizers and proconio are one table row each.
//!
//! NOT covered yet (degrade to `Opaque`, recorded in the PR): arbitrary
//! `FromStr` impl cost, `Vec`-collecting terminals other than the token
//! chain, `io::copy`, interactive I/O.

use std::sync::LazyLock;

use ac_frontend::{CallTarget, Type};
use serde::{Deserialize, Serialize};

/// Receiver/argument type pattern. Matches against [`Type`] structurally:
/// ADT def paths and reference pointees — resolved type identity, not
/// source-level names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TypePattern {
    /// Any type.
    Any,
    /// `Type::Adt` whose def path equals `path` (type arguments ignored —
    /// generic arguments are often `Opaque` placeholders after lowering).
    Adt {
        /// Resolved def path, e.g. `"alloc::string::String"`.
        path: &'static str,
    },
    /// `Type::Ref` whose pointee matches `inner`.
    Ref {
        /// Pointee pattern.
        inner: Box<TypePattern>,
    },
    /// `Type::Ref` (any pointee).
    AnyRef,
    /// `Type::Adt` whose def path *contains* `needle` as a `::`-separated
    /// suffix segment — used for iterator adapter chains where the
    /// interesting base type is nested inside generic arguments.
    AdtContains {
        /// Substring that must appear in the def path.
        needle: &'static str,
    },
}

impl TypePattern {
    /// Whether `ty` matches this pattern.
    #[must_use]
    pub fn matches(&self, ty: &Type) -> bool {
        match self {
            Self::Any => true,
            Self::Adt { path } => adt_path(ty) == Some(*path),
            Self::AnyRef => matches!(ty, Type::Ref { .. }),
            Self::Ref { inner } => match ty {
                Type::Ref { pointee, .. } => inner.matches(pointee),
                _ => false,
            },
            Self::AdtContains { needle } => {
                adt_path(ty).is_some_and(|p| p.contains(needle)) || type_contains_adt(ty, needle)
            }
        }
    }
}

/// Def path of a [`Type::Adt`], if any.
fn adt_path(ty: &Type) -> Option<&str> {
    match ty {
        Type::Adt { path, .. } => Some(path.as_str()),
        _ => None,
    }
}

/// Whether `ty` or any nested generic argument is an ADT whose path
/// contains `needle`. Used to recognize iterator adapter chains such as
/// `TakeWhile<SkipWhile<Map<Bytes<StdinLock>>>>` where the base reader type
/// is buried in type arguments.
fn type_contains_adt(ty: &Type, needle: &str) -> bool {
    match ty {
        Type::Adt { path, args } => {
            path.contains(needle) || args.iter().any(|a| type_contains_adt(a, needle))
        }
        Type::Ref { pointee, .. } => type_contains_adt(pointee, needle),
        Type::Slice { element } | Type::Array { element, .. } => type_contains_adt(element, needle),
        Type::Tuple(items) => items.iter().any(|t| type_contains_adt(t, needle)),
        _ => false,
    }
}

/// Whether `ty` or any nested generic argument mentions `needle` in an ADT
/// def path. Public wrapper over the internal recursive check, used by the
/// interpreter for stream-vs-buffer origin detection.
#[must_use]
pub fn type_contains_pub(ty: &Type, needle: &str) -> bool {
    type_contains_adt(ty, needle)
}

/// Semantic classification of a contracted call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContractKind {
    /// `std::io::stdio::stdin` / `stdout` — produces the shared handle.
    /// No consumption, no event.
    StdHandle,
    /// `.lock()` on a std handle — produces a lock guard bound to the same
    /// underlying stream. Direction (in/out) comes from the receiver type.
    StreamLock,
    /// `BufWriter::new` / `BufReader::new` — wraps a writer/reader.
    /// Buffering is a memory concern, not an IO event.
    BufferedAdapter,
    /// `BufWriter::flush` — forces buffered output; not itself a write of
    /// new content (the `write_fmt` already emitted the Write event).
    Flush,
    /// `read_to_string`/`read_to_end`/`read_line` family: bulk/line physical
    /// read into the buffer argument.
    BulkRead {
        /// What the read obtains.
        extent: crate::model::BufferExtent,
        /// Whether the unit is a whole line (`read_line`) vs bulk bytes.
        line_unit: bool,
    },
    /// `BufRead::lines` — produces a line iterator over the receiver.
    LinesIter,
    /// `Read::bytes` — produces a byte iterator over the receiver.
    BytesIter,
    /// `str::split_whitespace`/`split_ascii_whitespace`/`split`/`lines`/
    /// `chars` — produces a token iterator over a string buffer.
    SplitIter,
    /// `core::slice::iter` — produces an element iterator over a slice.
    /// Provenance mechanics match [`ContractKind::SplitIter`] (deref the
    /// `&[T]` receiver) but the elements are not tokens by themselves.
    SliceIter,
    /// Index/slice access into a container (`Vec::index`, slice `Index`)
    /// — produces a *view* of the container's content. The result
    /// provenance is `Derived{op: "buffer_view:…", inputs: [container]}` so
    /// downstream `slice::iter → map → collect → parse` chains can be
    /// recognized as index-scanner token extraction when the container is
    /// an [`crate::prov::Prov::InputBuffer`].
    BufferView,
    /// `Iterator::next` (or inherent `next`) on a token iterator —
    /// consumes one logical token. Encoding comes from the receiver type.
    TokenNext,
    /// `next` on a `Lines` iterator — consumes one physical line.
    LineNext,
    /// `next` on a `Bytes` iterator — consumes one byte.
    ByteNext,
    /// `next` on a `Range` — consumes no input; produces the loop index.
    RangeNext,
    /// `str::parse` — converts a token `&str` to a typed value. Does not
    /// consume a new token; provenance passes through from the argument.
    Parse,
    /// `unwrap`/`ok`/`expect`/`deref` and other transparent adapters —
    /// result provenance = first argument provenance.
    Passthrough,
    /// Formatting plumbing (`core::fmt::*`, `rt::new_*`) — provenance is
    /// `Derived` over the arguments so `Write` events see what is output.
    FmtPlumbing,
    /// `std::io::stdio::_print` — `print!`/`println!` output event.
    PrintStdout,
    /// `Write::write_fmt`/`write_all` on a stdout-bound writer.
    WriteStdout,
    /// `Iterator::map`/`skip_while`/`take_while`/etc — lazy adapter;
    /// provenance passes the underlying iterator through a `Derived` node
    /// so terminal operations still see the input source.
    IterAdapter,
    /// `into_iter` — may wrap a `Range` (loop trip source) or pass through.
    IntoIter,
    /// `Iterator::collect` — terminal operation. On the recognized
    /// bytes→token chain it consumes exactly one whitespace token; on
    /// other iterators it consumes the remainder (recorded conservatively).
    Collect,
    /// Recognized but semantically inert for IO binding (e.g. panicking
    /// paths, `char::is_whitespace`, intrinsics, `Vec::new`).
    Pure,
    /// `core::intrinsics::{add,sub,mul}_with_overflow` — checked
    /// arithmetic returning `(T, bool)`. Field `0` carries the arithmetic
    /// result (affine-recoverable); field `1` is the overflow flag.
    CheckedArith,
}

/// One row of the contract table.
#[derive(Debug, Clone)]
pub struct Contract {
    /// Stable contract id used in evidence and event metadata.
    pub id: &'static str,
    /// Resolved def path this contract applies to.
    pub path: &'static str,
    /// Crate names accepted for `library` (empty = any/unknown).
    pub libraries: &'static [&'static str],
    /// Pattern for argument 0 (the receiver for methods). `None` = the
    /// contract does not constrain the receiver type.
    pub arg0: Option<TypePattern>,
    /// Pattern for argument 1 (e.g. the buffer of `read_to_string`).
    pub arg1: Option<TypePattern>,
    /// What the call means for IO binding.
    pub kind: ContractKind,
}

const STD: &[&str] = &["std"];
const CORE: &[&str] = &["core"];
const ALLOC: &[&str] = &["alloc"];
const PROCONIO: &[&str] = &["proconio"];

/// The contract table. Order matters only for documentation; lookup is by
/// exact `path` then signature patterns.
#[rustfmt::skip]
static CONTRACTS: LazyLock<Vec<Contract>> = LazyLock::new(|| vec![
    // ----- stdin / stdout handles and locks -----
    Contract { id: "std.io.stdin",        path: "std::io::stdio::stdin",                  libraries: STD,   arg0: None, arg1: None, kind: ContractKind::StdHandle },
    Contract { id: "std.io.stdout",       path: "std::io::stdio::stdout",                 libraries: STD,   arg0: None, arg1: None, kind: ContractKind::StdHandle },
    Contract { id: "std.io.lock",         path: "std::io::stdio::lock",                   libraries: STD,   arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::StreamLock },
    // ----- bulk / line physical reads -----
    Contract { id: "std.io.read_to_string", path: "std::io::stdio::read_to_string",       libraries: STD,   arg0: Some(TypePattern::AnyRef), arg1: Some(TypePattern::AnyRef), kind: ContractKind::BulkRead { extent: crate::model::BufferExtent::WholeInput, line_unit: false } },
    Contract { id: "std.io.read_line",    path: "std::io::stdio::read_line",              libraries: STD,   arg0: Some(TypePattern::AnyRef), arg1: Some(TypePattern::Ref { inner: Box::new(TypePattern::Adt { path: "alloc::string::String" }) }), kind: ContractKind::BulkRead { extent: crate::model::BufferExtent::Partial, line_unit: true } },
    Contract { id: "bufreader.new",       path: "alloc::io::buffered::bufreader::new",    libraries: ALLOC, arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::BufferedAdapter },
    Contract { id: "bufreader.read_to_string", path: "alloc::io::buffered::bufreader::read_to_string", libraries: ALLOC, arg0: Some(TypePattern::AnyRef), arg1: Some(TypePattern::AnyRef), kind: ContractKind::BulkRead { extent: crate::model::BufferExtent::WholeInput, line_unit: false } },
    Contract { id: "bufreader.read_to_end", path: "alloc::io::buffered::bufreader::read_to_end", libraries: ALLOC, arg0: Some(TypePattern::AnyRef), arg1: Some(TypePattern::AnyRef), kind: ContractKind::BulkRead { extent: crate::model::BufferExtent::WholeInput, line_unit: false } },
    Contract { id: "bufread.lines",       path: "alloc::io::buf_read::BufRead::lines",    libraries: ALLOC, arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::LinesIter },
    Contract { id: "bufread.read_line",   path: "alloc::io::buf_read::BufRead::read_line", libraries: ALLOC, arg0: Some(TypePattern::AnyRef), arg1: Some(TypePattern::Ref { inner: Box::new(TypePattern::Adt { path: "alloc::string::String" }) }), kind: ContractKind::BulkRead { extent: crate::model::BufferExtent::Partial, line_unit: true } },
    Contract { id: "std.io.read_to_end",  path: "std::io::stdio::read_to_end",            libraries: STD,   arg0: Some(TypePattern::AnyRef), arg1: Some(TypePattern::AnyRef), kind: ContractKind::BulkRead { extent: crate::model::BufferExtent::WholeInput, line_unit: false } },
    // ----- byte / token iterators -----
    Contract { id: "read.bytes",          path: "alloc::io::read::Read::bytes",           libraries: ALLOC, arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::BytesIter },
    Contract { id: "str.split_whitespace", path: "core::str::split_whitespace",           libraries: CORE,  arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::SplitIter },
    Contract { id: "str.split_ascii_whitespace", path: "core::str::split_ascii_whitespace", libraries: CORE, arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::SplitIter },
    Contract { id: "str.trim",            path: "core::str::trim",                       libraries: CORE,  arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::Passthrough },
    Contract { id: "str.from_utf8",       path: "core::str::from_utf8",                  libraries: CORE,  arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::Passthrough },
    // ----- index-based scanner support (std-only) -----
    Contract { id: "vec.len",             path: "alloc::vec::len",                       libraries: ALLOC, arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::Pure },
    Contract { id: "string.len",          path: "alloc::string::len",                    libraries: ALLOC, arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::Pure },
    Contract { id: "num.is_ascii_whitespace", path: "core::num::is_ascii_whitespace",    libraries: CORE,  arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::Pure },
    Contract { id: "intrinsic.add_with_overflow", path: "core::intrinsics::add_with_overflow", libraries: CORE, arg0: Some(TypePattern::Any), arg1: Some(TypePattern::Any), kind: ContractKind::CheckedArith },
    Contract { id: "intrinsic.sub_with_overflow", path: "core::intrinsics::sub_with_overflow", libraries: CORE, arg0: Some(TypePattern::Any), arg1: Some(TypePattern::Any), kind: ContractKind::CheckedArith },
    Contract { id: "intrinsic.mul_with_overflow", path: "core::intrinsics::mul_with_overflow", libraries: CORE, arg0: Some(TypePattern::Any), arg1: Some(TypePattern::Any), kind: ContractKind::CheckedArith },
    Contract { id: "vec.index",           path: "alloc::vec::index",                     libraries: ALLOC, arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::BufferView },
    Contract { id: "slice.index",         path: "core::slice::index",                    libraries: CORE,  arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::BufferView },
    Contract { id: "slice.iter",          path: "core::slice::iter",                     libraries: CORE,  arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::SliceIter },
    // ----- iterator terminals and adapters -----
    Contract { id: "iter.collect",        path: "core::iter::traits::iterator::Iterator::collect", libraries: CORE, arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::Collect },
    Contract { id: "iter.map",            path: "core::iter::traits::iterator::Iterator::map", libraries: CORE, arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::IterAdapter },
    Contract { id: "iter.skip_while",     path: "core::iter::traits::iterator::Iterator::skip_while", libraries: CORE, arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::IterAdapter },
    Contract { id: "iter.take_while",     path: "core::iter::traits::iterator::Iterator::take_while", libraries: CORE, arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::IterAdapter },
    Contract { id: "iter.into_iter",      path: "core::iter::traits::collect::into_iter", libraries: CORE, arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::IntoIter },
    Contract { id: "range.next",          path: "core::iter::range::next",                libraries: CORE,  arg0: Some(TypePattern::Ref { inner: Box::new(TypePattern::Adt { path: "core::ops::range::Range" }) }), arg1: None, kind: ContractKind::RangeNext },
    // ----- per-type `next` (path shared; receiver type decides) -----
    Contract { id: "str.iter.next",       path: "core::str::iter::next",                  libraries: CORE,  arg0: Some(TypePattern::Ref { inner: Box::new(TypePattern::Adt { path: "core::str::iter::SplitWhitespace" }) }), arg1: None, kind: ContractKind::TokenNext },
    Contract { id: "str.iter.next",       path: "core::str::iter::next",                  libraries: CORE,  arg0: Some(TypePattern::Ref { inner: Box::new(TypePattern::Adt { path: "core::str::iter::SplitAsciiWhitespace" }) }), arg1: None, kind: ContractKind::TokenNext },
    Contract { id: "str.iter.next",       path: "core::str::iter::next",                  libraries: CORE,  arg0: Some(TypePattern::Ref { inner: Box::new(TypePattern::Adt { path: "core::str::iter::Chars" }) }), arg1: None, kind: ContractKind::TokenNext },
    Contract { id: "str.iter.next",       path: "core::str::iter::next",                  libraries: CORE,  arg0: Some(TypePattern::Ref { inner: Box::new(TypePattern::Adt { path: "core::str::iter::Split" }) }), arg1: None, kind: ContractKind::TokenNext },
    Contract { id: "str.iter.next",       path: "core::str::iter::next",                  libraries: CORE,  arg0: Some(TypePattern::Ref { inner: Box::new(TypePattern::Adt { path: "core::str::iter::Lines" }) }), arg1: None, kind: ContractKind::LineNext },
    // ----- io util next: Lines / Bytes share the path; type decides -----
    Contract { id: "io.util.next.lines",  path: "alloc::io::util::next",                  libraries: ALLOC, arg0: Some(TypePattern::Ref { inner: Box::new(TypePattern::Adt { path: "alloc::io::util::Lines" }) }), arg1: None, kind: ContractKind::LineNext },
    Contract { id: "io.util.next.bytes",  path: "alloc::io::util::next",                  libraries: ALLOC, arg0: Some(TypePattern::Ref { inner: Box::new(TypePattern::Adt { path: "alloc::io::util::Bytes" }) }), arg1: None, kind: ContractKind::ByteNext },
    // ----- parse / transparent adapters -----
    Contract { id: "str.parse",           path: "core::str::parse",                       libraries: CORE,  arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::Parse },
    Contract { id: "result.unwrap",       path: "core::result::unwrap",                   libraries: CORE,  arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::Passthrough },
    Contract { id: "result.ok",           path: "core::result::ok",                       libraries: CORE,  arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::Passthrough },
    Contract { id: "option.unwrap",       path: "core::option::unwrap",                   libraries: CORE,  arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::Passthrough },
    Contract { id: "option.expect",       path: "core::option::expect",                   libraries: CORE,  arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::Passthrough },
    Contract { id: "string.deref",        path: "alloc::string::deref",                   libraries: ALLOC, arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::Passthrough },
    Contract { id: "string.new",          path: "alloc::string::new",                     libraries: ALLOC, arg0: None, arg1: None, kind: ContractKind::Pure },
    Contract { id: "vec.new",             path: "alloc::vec::new",                        libraries: ALLOC, arg0: None, arg1: None, kind: ContractKind::Pure },
    // ----- output -----
    Contract { id: "io._print",           path: "std::io::stdio::_print",                 libraries: STD,   arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::PrintStdout },
    Contract { id: "io.write_fmt",        path: "core::io::write::Write::write_fmt",      libraries: CORE,  arg0: Some(TypePattern::AnyRef), arg1: Some(TypePattern::Any), kind: ContractKind::WriteStdout },
    Contract { id: "io.write_all",        path: "core::io::write::Write::write_all",      libraries: CORE,  arg0: Some(TypePattern::AnyRef), arg1: Some(TypePattern::AnyRef), kind: ContractKind::WriteStdout },
    Contract { id: "io.write.flush",      path: "core::io::write::Write::flush",          libraries: CORE,  arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::Flush },
    Contract { id: "std.io.write_all",    path: "std::io::stdio::write_all",              libraries: STD,   arg0: Some(TypePattern::AnyRef), arg1: Some(TypePattern::AnyRef), kind: ContractKind::WriteStdout },
    Contract { id: "std.io.flush",        path: "std::io::stdio::flush",                  libraries: STD,   arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::Flush },
    Contract { id: "bufwriter.new",       path: "alloc::io::buffered::bufwriter::new",    libraries: ALLOC, arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::BufferedAdapter },
    Contract { id: "bufwriter.flush",     path: "alloc::io::buffered::bufwriter::flush",  libraries: ALLOC, arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::Flush },
    // ----- formatting plumbing -----
    Contract { id: "fmt.new",             path: "core::fmt::new",                         libraries: CORE,  arg0: None, arg1: None, kind: ContractKind::FmtPlumbing },
    Contract { id: "fmt.from_str",        path: "core::fmt::from_str",                    libraries: CORE,  arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::FmtPlumbing },
    // ----- proconio `input!` / `read_value!` -----
    // `input!` acquires a global stdin lock, then each field lowers to one
    // `<T as Readable>::read(&mut source)` call. Every `Readable` impl
    // (scalars via `FromStr`, `marker::{Chars,Bytes,Usize1,…}`, derived
    // types) consumes exactly one whitespace-delimited token, so both
    // observed def paths share the `TokenNext` contract; the receiver is
    // the `&mut` source handle rather than an iterator.
    Contract { id: "proconio.stdin.lock",  path: "proconio::__acquire_global_stdin_lock", libraries: PROCONIO, arg0: None, arg1: None, kind: ContractKind::StdHandle },
    Contract { id: "proconio.source.read", path: "proconio::source::read",               libraries: PROCONIO, arg0: None, arg1: None, kind: ContractKind::TokenNext },
    Contract { id: "proconio.marker.read", path: "proconio::marker::read",               libraries: PROCONIO, arg0: None, arg1: None, kind: ContractKind::TokenNext },
    // `MutexGuard::deref_mut` on the proconio stdin lock: the `&mut`
    // source handed to `Readable::read` must keep the handle provenance.
    Contract { id: "std.mutex.deref_mut",   path: "std::sync::poison::mutex::deref_mut",  libraries: STD,     arg0: None, arg1: None, kind: ContractKind::Passthrough },
    // `core::fmt::rt::*` constructors (new_display, new_debug, ...)
    // are handled by prefix match in `classify` — see below.
    // ----- recognized pure std calls -----
    Contract { id: "char.is_whitespace",  path: "core::char::methods::is_whitespace",     libraries: CORE,  arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::Pure },
]);

/// `core::fmt::rt::*` argument constructors — matched by path prefix because
/// the set grows with formatting traits; all are pure provenance plumbing.
const FMT_RT_PREFIX: &str = "core::fmt::rt::";

/// `core::panicking::*` — panic paths; not IO, treated as pure divergence
/// markers (the `Abort` instruction carries the real semantics).
const PANIC_PREFIX: &str = "core::panicking::";

/// `core::intrinsics::*` — arithmetic intrinsics lowered opaquely; pure.
const INTRINSIC_PREFIX: &str = "core::intrinsics::";

/// Result of contract lookup.
#[derive(Debug, Clone)]
pub struct ContractMatch {
    /// The matched contract (or a synthesized one for prefix rules).
    pub contract: ContractKind,
    /// Contract id for evidence (the table row id, or the def path for
    /// prefix-matched rows).
    pub id: String,
}

/// Look up the contract for an external call.
///
/// `path` is the resolved def path; `args` are the call argument *types* in
/// order (receiver first for methods); `library` is the provider crate name
/// when known.
///
/// Returns `None` when no contract matches — the caller must treat the call
/// as opaque.
#[must_use]
pub fn classify(path: &str, library: Option<&str>, args: &[Type]) -> Option<ContractMatch> {
    // Exact contract rows win over prefix families: `core::intrinsics::`
    // has both a `Pure` catch-all and specific `*_with_overflow` rows.
    for contract in CONTRACTS.iter() {
        if contract.path != path {
            continue;
        }
        if !contract.libraries.is_empty()
            && library.is_some_and(|lib| !contract.libraries.contains(&lib))
        {
            continue;
        }
        if let Some(pat) = &contract.arg0 {
            let Some(first) = args.first() else { continue };
            if !pat.matches(first) {
                continue;
            }
        }
        if let Some(pat) = &contract.arg1 {
            let Some(second) = args.get(1) else { continue };
            if !pat.matches(second) {
                continue;
            }
        }
        return Some(ContractMatch {
            contract: contract.kind,
            id: contract.id.to_owned(),
        });
    }

    // Prefix families catch the rest.
    if path.starts_with(FMT_RT_PREFIX) {
        return Some(ContractMatch {
            contract: ContractKind::FmtPlumbing,
            id: path.to_owned(),
        });
    }
    if path.starts_with(PANIC_PREFIX) || path.starts_with(INTRINSIC_PREFIX) {
        return Some(ContractMatch {
            contract: ContractKind::Pure,
            id: path.to_owned(),
        });
    }
    None
}

/// Extract `(path, library)` from a [`CallTarget`]; `None` for non-external
/// targets.
#[must_use]
pub fn external_id(target: &CallTarget) -> Option<(&str, Option<&str>)> {
    match target {
        CallTarget::External { path, library } => {
            Some((path.as_str(), library.as_ref().map(|l| l.name.as_str())))
        }
        _ => None,
    }
}

/// Argument types of a call, in order, resolved through the function's
/// value table. Missing entries yield [`Type::Opaque`].
#[must_use]
pub fn arg_types(args: &[ac_frontend::ValueId], values: &[ac_frontend::ValueInfo]) -> Vec<Type> {
    args.iter()
        .map(|id| {
            values.get(id.0 as usize).map_or_else(
                || Type::Opaque("ac-binding: missing value".to_owned()),
                |v| v.ty.clone(),
            )
        })
        .collect()
}

/// Whether `ty` is (or contains) the token-chain shape produced by
/// `stdin().lock().bytes().map(..).skip_while(..).take_while(..)` — used by
/// [`ContractKind::Collect`] to decide whether collecting yields *one*
/// whitespace token vs consuming the remainder.
#[must_use]
pub fn is_token_chain(ty: &Type) -> bool {
    type_contains_adt(ty, "alloc::io::util::Bytes")
        && type_contains_adt(ty, "std::io::stdio::StdinLock")
        && type_contains_adt(ty, "take_while::TakeWhile")
        && type_contains_adt(ty, "skip_while::SkipWhile")
}

/// Token encoding implied by a `core::str::iter::*` iterator ADT path.
#[must_use]
pub fn split_encoding(iter_adt_path: &str) -> crate::model::TokenEncoding {
    use crate::model::TokenEncoding as E;
    if iter_adt_path.contains("SplitAsciiWhitespace") {
        E::AsciiWhitespace
    } else if iter_adt_path.contains("SplitWhitespace") {
        E::Whitespace
    } else if iter_adt_path.contains("Lines") {
        E::Line
    } else {
        // `Chars`, `Split` (delimiter not visible in the type), and
        // anything unrecognized: token boundary unknown.
        E::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stdin_source_ref() -> Type {
        Type::Ref {
            mutable: true,
            pointee: Box::new(Type::Adt {
                path: "proconio::StdinSource".to_owned(),
                args: Vec::new(),
            }),
        }
    }

    #[test]
    fn proconio_input_rows_classify() {
        let lock = classify(
            "proconio::__acquire_global_stdin_lock",
            Some("proconio"),
            &[],
        )
        .expect("stdin lock contract");
        assert!(matches!(lock.contract, ContractKind::StdHandle));

        for path in ["proconio::source::read", "proconio::marker::read"] {
            let m = classify(path, Some("proconio"), &[stdin_source_ref()])
                .unwrap_or_else(|| panic!("{path} contract"));
            assert!(
                matches!(m.contract, ContractKind::TokenNext),
                "{path} must be a token consume"
            );
        }

        let deref = classify(
            "std::sync::poison::mutex::deref_mut",
            Some("std"),
            &[stdin_source_ref()],
        )
        .expect("mutex deref contract");
        assert!(matches!(deref.contract, ContractKind::Passthrough));
    }

    #[test]
    fn proconio_rows_reject_foreign_library() {
        assert!(
            classify(
                "proconio::source::read",
                Some("other"),
                &[stdin_source_ref()]
            )
            .is_none(),
            "proconio read must not apply to other providers"
        );
    }

    #[test]
    fn checked_arith_rows_win_over_intrinsic_prefix() {
        for path in [
            "core::intrinsics::add_with_overflow",
            "core::intrinsics::sub_with_overflow",
            "core::intrinsics::mul_with_overflow",
        ] {
            let m = classify(
                path,
                Some("core"),
                &[
                    Type::Int(ac_frontend::IntTy::I64),
                    Type::Int(ac_frontend::IntTy::I64),
                ],
            )
            .unwrap_or_else(|| panic!("{path} contract"));
            assert!(
                matches!(m.contract, ContractKind::CheckedArith),
                "{path} must be checked arithmetic"
            );
        }
        // Other intrinsics stay `Pure` via the prefix family.
        let m = classify(
            "core::intrinsics::unchecked_add",
            Some("core"),
            &[
                Type::Int(ac_frontend::IntTy::I64),
                Type::Int(ac_frontend::IntTy::I64),
            ],
        )
        .expect("intrinsic prefix contract");
        assert!(matches!(m.contract, ContractKind::Pure));
    }
}
