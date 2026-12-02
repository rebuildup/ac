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
    // `chars()` yields char tokens from an already-materialized string —
    // same iterator-provenance shape as the split family (its `next`
    // already has a `TokenNext` row).
    Contract { id: "str.chars",           path: "core::str::chars",                        libraries: CORE,  arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::SplitIter },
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
    // Trait-shim spelling lowering emits for `x.into_iter()` (#371).
    Contract { id: "iter.into_iter",      path: "core::iter::traits::collect::IntoIterator::into_iter", libraries: CORE, arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::IntoIter },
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
    // `str::parse` lowers through the `FromStr` shim — same token→value
    // conversion, no new consume. The callee sees only the `&str` token.
    Contract { id: "str.from_str",        path: "core::fmt::from_str_nonconst",            libraries: CORE,  arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::Parse },
    Contract { id: "result.unwrap",       path: "core::result::unwrap",                   libraries: CORE,  arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::Passthrough },
    Contract { id: "result.expect",       path: "core::result::expect",                   libraries: CORE,  arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::Passthrough },
    Contract { id: "result.ok",           path: "core::result::ok",                       libraries: CORE,  arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::Passthrough },
    Contract { id: "option.unwrap",       path: "core::option::unwrap",                   libraries: CORE,  arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::Passthrough },
    Contract { id: "option.expect",       path: "core::option::expect",                   libraries: CORE,  arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::Passthrough },
    Contract { id: "string.deref",        path: "alloc::string::deref",                   libraries: ALLOC, arg0: Some(TypePattern::AnyRef), arg1: None, kind: ContractKind::Passthrough },
    Contract { id: "string.new",          path: "alloc::string::new",                     libraries: ALLOC, arg0: None, arg1: None, kind: ContractKind::Pure },
    Contract { id: "vec.new",             path: "alloc::vec::new",                        libraries: ALLOC, arg0: None, arg1: None, kind: ContractKind::Pure },
    // ----- output -----
    Contract { id: "io._print",           path: "std::io::stdio::_print",                 libraries: STD,   arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::PrintStdout },
    // `eprintln!` — same output-event shape as `_print`, stream is stderr;
    // the binding model does not distinguish output streams.
    Contract { id: "io._eprint",          path: "std::io::stdio::_eprint",                libraries: STD,   arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::PrintStdout },
    // `std::io::stdio::write_fmt` — the stdio-module formatting entry used
    // by `print!`/`write!` lowering; writes to stdout, never reads.
    Contract { id: "io.write_fmt_stdio",  path: "std::io::stdio::write_fmt",              libraries: STD,   arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::PrintStdout },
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
    // `is_stdin_empty` probes buffered state without consuming a
    // token — inert for IO binding (#367).
    Contract { id: "proconio.stdin.empty", path: "proconio::is_stdin_empty",            libraries: PROCONIO, arg0: None, arg1: None, kind: ContractKind::Pure },
    // `MutexGuard::deref_mut` on the proconio stdin lock: the `&mut`
    // source handed to `Readable::read` must keep the handle provenance.
    Contract { id: "std.mutex.deref_mut",   path: "std::sync::poison::mutex::deref_mut",  libraries: STD,     arg0: None, arg1: None, kind: ContractKind::Passthrough },
    // `core::iter::sources` value constructors — they only capture
    // their element; `repeat_with`/`successors` are absent because
    // their `next` invokes a closure (#368).
    Contract { id: "iter.once",            path: "core::iter::sources::once::once",       libraries: CORE,    arg0: None, arg1: None, kind: ContractKind::Pure },
    Contract { id: "iter.empty",           path: "core::iter::sources::empty::empty",     libraries: CORE,    arg0: None, arg1: None, kind: ContractKind::Pure },
    Contract { id: "iter.repeat",          path: "core::iter::sources::repeat::repeat",   libraries: CORE,    arg0: None, arg1: None, kind: ContractKind::Pure },
    // `core::fmt::rt::*` constructors (new_display, new_debug, ...)
    // are handled by prefix match in `classify` — see below.
    // ----- recognized pure std calls -----
    Contract { id: "char.is_whitespace",  path: "core::char::methods::is_whitespace",     libraries: CORE,  arg0: Some(TypePattern::Any), arg1: None, kind: ContractKind::Pure },
]);

/// `core::panicking::*` — panic paths; not IO, treated as pure divergence
/// markers (the `Abort` instruction carries the real semantics).
const PANIC_PREFIX: &str = "core::panicking::";

/// `core::intrinsics::*` — arithmetic intrinsics lowered opaquely; pure.
const INTRINSIC_PREFIX: &str = "core::intrinsics::";

/// Exact def paths of std/container/compute calls that cannot perform
/// IO: they neither read the input stream nor eagerly invoke a user
/// closure. Element `Drop`/`Ord`/`Hash`/`Clone` impls are assumed
/// IO-free under the same environment contract as the rest of the table.
/// Deliberately excluded: methods that *invoke a closure inside the
/// call* (`Entry::and_modify`, `unwrap_or_else`, eager iterator
/// consumers), `from_iter`/`collect`-style pulls, `mem::drop`, generic
/// trait shims (`ops::arith`, `Default::default`, `AsRef::as_ref`),
/// `proconio::*` (stdin-touching), `ac_library::*`/user-crate externals.
/// `core::iter::adapters::*::next`/`fold` are not listed here either —
/// they are decided type-directedly in [`classify`] (materialized
/// chain + closure-free adapter for `next`; `fold` always takes a
/// closure and stays opaque).
const PURE_PATHS: &[&str] = &[
    // Vec/slice/String primitives and views.
    "alloc::vec::deref",
    "alloc::vec::deref_mut",
    "alloc::vec::index",
    "alloc::vec::index_mut",
    "alloc::vec::push",
    "alloc::vec::insert",
    "alloc::vec::from_elem_global",
    "alloc::vec::into_iter",
    "alloc::vec::into_iter::next",
    "alloc::slice::to_vec",
    "alloc::slice::sort",
    "alloc::slice::sort_unstable",
    "alloc::slice::reverse",
    "alloc::string::clear",
    "alloc::string::to_string",
    "core::slice::len",
    "core::slice::split_at",
    "core::slice::binary_search",
    "core::slice::partition_point",
    "core::slice::last",
    "core::slice::sort_unstable",
    "core::slice::reverse",
    "core::slice::iter::next",
    "core::slice::iter::into_iter",
    "core::str::as_bytes",
    "core::str::char_indices",
    // `core::str::iter::next` is a shared shim: the five arg-pattern
    // rows above claim the token/line iterators first, so this entry
    // only sees non-token str iterators (`CharIndices`,
    // `SplitInclusive`, …) whose `next` is pure data movement.
    "core::str::iter::next",
    // Range construction and bounds views.
    "core::ops::range::new",
    "core::ops::range::RangeBounds::start_bound",
    "core::ops::range::RangeBounds::end_bound",
    // Vec element removal that drops consecutive duplicates.
    "alloc::vec::dedup",
    // Comparisons and numeric helpers.
    "core::cmp::impls::min",
    "core::cmp::impls::max",
    "core::cmp::impls::eq",
    "core::cmp::min",
    "core::cmp::max",
    "core::num::abs_diff",
    "core::num::wrapping_neg",
    // Option adapters that take eager values, never closures.
    "core::option::unwrap_or",
    "core::option::copied",
    // Concrete container iterators — `next`/`iter` yield stored
    // elements; no IO channel exists.
    "core::iter::range::next",
    "core::iter::sources::successors::successors",
    "alloc::collections::vec_deque::into_iter::next",
    "alloc::collections::btree::set::next",
    "alloc::collections::btree::set::iter",
    "alloc::collections::btree::map::next",
    "alloc::collections::btree::map::iter",
    "alloc::collections::btree::map::iter_mut",
    "alloc::collections::btree::map::into_iter",
    "alloc::collections::hash::map::next",
    "alloc::collections::hash::map::iter",
    "alloc::collections::hash::set::next",
    "alloc::collections::hash::set::iter",
    "std::collections::hash::set::next",
    "std::collections::hash::set::iter",
    "std::collections::hash::map::next",
    // VecDeque / BinaryHeap / BTreeMap / BTreeSet / HashMap / HashSet.
    "alloc::collections::vec_deque::new",
    "alloc::collections::vec_deque::push_back",
    "alloc::collections::vec_deque::push_front",
    "alloc::collections::vec_deque::pop_front",
    "alloc::collections::vec_deque::into_iter",
    "alloc::collections::binary_heap::new",
    "alloc::collections::binary_heap::push",
    "alloc::collections::binary_heap::pop",
    "alloc::collections::btree::set::new",
    "alloc::collections::btree::set::insert",
    "alloc::collections::btree::set::remove",
    "alloc::collections::btree::set::range",
    "alloc::collections::btree::set::first",
    "alloc::collections::btree::map::new",
    "alloc::collections::btree::map::insert",
    "alloc::collections::btree::map::range",
    "alloc::collections::btree::map::last",
    "alloc::collections::btree::map::first",
    "alloc::collections::btree::map::get",
    "alloc::collections::btree::map::get_mut",
    "alloc::collections::btree::map::contains_key",
    "alloc::collections::btree::map::entry",
    "alloc::collections::btree::map::entry::or_insert",
    "std::collections::hash::map::new",
    "std::collections::hash::map::default",
    "std::collections::hash::map::entry",
    "std::collections::hash::map::or_default",
    "std::collections::hash::map::or_insert",
    "std::collections::hash::map::insert",
    "std::collections::hash::map::get",
    "std::collections::hash::map::get_mut",
    "std::collections::hash::map::index",
    "std::collections::hash::map::remove",
    "std::collections::hash::map::len",
    "std::collections::hash::map::iter",
    "std::collections::hash::map::values",
    "std::collections::hash::map::into_iter",
    "std::collections::hash::set::new",
    "std::collections::hash::set::insert",
    "std::collections::hash::set::remove",
    "std::collections::hash::set::contains",
    "std::collections::hash::set::clear",
    // `alloc::collections::hash` mirrors `std::collections::hash` — the
    // lowering records either prefix depending on resolution.
    "alloc::collections::hash::map::new",
    "alloc::collections::hash::map::default",
    "alloc::collections::hash::map::entry",
    "alloc::collections::hash::map::or_default",
    "alloc::collections::hash::map::or_insert",
    "alloc::collections::hash::map::insert",
    "alloc::collections::hash::map::get",
    "alloc::collections::hash::map::get_mut",
    "alloc::collections::hash::map::index",
    "alloc::collections::hash::map::remove",
    "alloc::collections::hash::map::len",
    "alloc::collections::hash::map::iter",
    "alloc::collections::hash::map::values",
    "alloc::collections::hash::map::into_iter",
    "alloc::collections::hash::set::new",
    "alloc::collections::hash::set::insert",
    "alloc::collections::hash::set::remove",
    "alloc::collections::hash::set::contains",
    "alloc::collections::hash::set::clear",
];

/// `Iterator` trait methods that only *construct* a lazy adapter — they
/// store the receiver/closure without pulling it, so the call itself
/// performs no IO. Eager consumers (`sum`, `fold`, `for_each`, `max`,
/// `collect`, comparisons, `try_*`, …) are absent: their internal
/// `next` pulls would hide inside this frame.
const LAZY_ITERATOR_CTORS: &[&str] = &[
    "by_ref",
    "chain",
    "cloned",
    "copied",
    "cycle",
    "enumerate",
    "filter",
    "filter_map",
    "flat_map",
    "flatten",
    "fuse",
    "inspect",
    "map",
    "map_while",
    "peekable",
    "rev",
    "scan",
    "skip",
    "step_by",
    "take",
    "zip",
];

/// `itertools::Itertools` methods with the same lazy-constructor
/// property. Eager collectors (`collect_vec`, `join`, `sorted*`,
/// `k_smallest`, `format`, …) are absent for the same reason as
/// [`LAZY_ITERATOR_CTORS`].
const LAZY_ITERTOOLS_METHODS: &[&str] = &[
    "batching",
    "chunks",
    "coalesce",
    "combinations",
    "combinations_with_replacement",
    "dedup",
    "dedup_with_count",
    "group_by",
    "interleave",
    "intersperse",
    "kmerge",
    "map_into",
    "merge",
    "multi_cartesian_product",
    "peek_nth",
    "permutations",
    "positions",
    "powerset",
    "tuple_combinations",
    "tuple_windows",
    "unique",
    "while_some",
];

pub(crate) const ITERATOR_TRAIT_PREFIX: &str = "core::iter::traits::iterator::Iterator::";
pub(crate) const ITERTOOLS_PREFIX: &str = "itertools::";

/// Whether `path`/`leaf` names a lazy iterator-adapter constructor —
/// shared by [`classify`] and the interpreter's [`crate::itersem`]
/// composition so both agree on which calls build iterators.
pub(crate) fn is_lazy_iter_ctor(path: &str) -> bool {
    let leaf = path.rsplit("::").next().unwrap_or(path);
    (path.starts_with(ITERATOR_TRAIT_PREFIX) && LAZY_ITERATOR_CTORS.contains(&leaf))
        || (path.starts_with(ITERTOOLS_PREFIX) && LAZY_ITERTOOLS_METHODS.contains(&leaf))
}

/// `Adt` paths whose iteration yields only already-materialized
/// elements — concrete iterators over slices, strings, arrays, ranges,
/// and std containers, plus the containers themselves (their
/// `IntoIterator` impls yield stored elements). Anything else —
/// `io::*`/`proconio` iterators, user types, unknown paths — is *not*
/// listed and stays conservatively opaque.
const MATERIALIZED_ITER_PATHS: &[&str] = &[
    // Slice / string / array iterators.
    "core::slice::iter::Iter",
    "core::slice::iter::IterMut",
    "core::str::iter::Bytes",
    "core::str::iter::Chars",
    "core::str::iter::CharIndices",
    "core::str::iter::Split",
    "core::str::iter::SplitWhitespace",
    "core::str::iter::SplitAsciiWhitespace",
    "core::str::iter::SplitInclusive",
    "core::str::iter::SplitTerminator",
    "core::str::iter::Lines",
    "core::array::iter::Iter",
    "core::array::iter::IterMut",
    "core::array::iter::IntoIter",
    "core::array::IntoIter",
    // Ranges — pure arithmetic positions.
    "core::ops::range::Range",
    "core::ops::range::RangeFrom",
    "core::ops::range::RangeFull",
    "core::ops::range::RangeInclusive",
    "core::ops::range::RangeTo",
    "core::ops::range::RangeToInclusive",
    // Vec / VecDeque iterators.
    "alloc::vec::into_iter::IntoIter",
    "alloc::collections::vec_deque::iter::Iter",
    "alloc::collections::vec_deque::iter_mut::IterMut",
    "alloc::collections::vec_deque::into_iter::IntoIter",
    // BTree iterators.
    "alloc::collections::btree::set::Iter",
    "alloc::collections::btree::set::IterMut",
    "alloc::collections::btree::set::IntoIter",
    "alloc::collections::btree::map::Iter",
    "alloc::collections::btree::map::IterMut",
    "alloc::collections::btree::map::IntoIter",
    "alloc::collections::btree::map::Keys",
    "alloc::collections::btree::map::Values",
    "alloc::collections::btree::map::Range",
    // Hash iterators (std and alloc spellings).
    "std::collections::hash::map::Iter",
    "std::collections::hash::map::IterMut",
    "std::collections::hash::map::IntoIter",
    "std::collections::hash::map::Keys",
    "std::collections::hash::map::Values",
    "std::collections::hash::set::Iter",
    "std::collections::hash::set::IntoIter",
    "alloc::collections::hash::map::Iter",
    "alloc::collections::hash::map::IterMut",
    "alloc::collections::hash::map::IntoIter",
    "alloc::collections::hash::map::Keys",
    "alloc::collections::hash::map::Values",
    "alloc::collections::hash::set::Iter",
    "alloc::collections::hash::set::IntoIter",
    // Containers themselves — `IntoIterator` yields stored elements.
    "alloc::vec::Vec",
    "alloc::string::String",
    "alloc::collections::vec_deque::VecDeque",
    "alloc::collections::binary_heap::BinaryHeap",
    "alloc::collections::btree::map::BTreeMap",
    "alloc::collections::btree::set::BTreeSet",
    "std::collections::hash::map::HashMap",
    "std::collections::hash::set::HashSet",
    "alloc::collections::hash::map::HashMap",
    "alloc::collections::hash::set::HashSet",
    // Fused sources over stored values — `once`/`empty`/`repeat`
    // yield only their captured element. `repeat_with`/`successors`
    // are absent: each `next` invokes a closure.
    "core::iter::sources::once::Once",
    "core::iter::sources::empty::Empty",
    "core::iter::sources::repeat::Repeat",
];

/// `itertools` lazy adapter struct names whose first type argument is
/// the source iterator (itertools' `<I, …>` convention, confirmed on
/// `Powerset`/`Unique`/`CoalesceBy`). Matched by leaf name under the
/// `itertools::` prefix because the module path varies
/// (`adaptors::`, `powerset::`, `unique_impl::`, …). Multi-source
/// adapters (`merge`, `interleave`, `kmerge`, …) are absent — their
/// extra iterators would go unchecked.
const ITERTOOLS_UNARY_ADAPTERS: &[&str] = &[
    "Batching",
    "Chunks",
    "Coalesce",
    "CoalesceBy",
    "Combinations",
    "Dedup",
    "DedupBy",
    "ErrIntoOk",
    "FilterErr",
    "FilterOk",
    "MapErr",
    "MapInto",
    "MapOk",
    "MapWindows",
    "OkIntoErr",
    "PeekNth",
    "Permutations",
    "Positions",
    "Powerset",
    "SkipWhileInclusive",
    "TakeWhileInclusive",
    "TupleCombinations",
    "TupleWindows",
    "Unique",
    "WhileSome",
];

/// Subset of [`ITERTOOLS_UNARY_ADAPTERS`] whose `next` invokes no user
/// closure or predicate — predicate-taking adapters (`Coalesce*`,
/// `Positions`, `*WhileInclusive`, `MapInto`, `FilterOk/Err`,
/// `MapOk/Err`, `Batching`, `MapWindows`, `DedupBy`) are absent, as
/// are multi-source adapters.
const ITERTOOLS_CLOSURE_FREE_ADAPTERS: &[&str] = &[
    "Chunks",
    "Combinations",
    "Dedup",
    "ErrIntoOk",
    "OkIntoErr",
    "PeekNth",
    "Permutations",
    "Powerset",
    "TupleCombinations",
    "TupleWindows",
    "Unique",
    "WhileSome",
];

/// Whether `path` is a [`MATERIALIZED_ITER_PATHS`] leaf — shallow check
/// used by [`crate::itersem::from_type`], which composes adapter chains
/// itself instead of using the recursive [`iter_chain_materialized`]
/// (that helper deliberately ignores closure arguments; iterator
/// semantics must account for them).
pub(crate) fn materialized_iter_leaf(path: &str) -> bool {
    MATERIALIZED_ITER_PATHS.contains(&path)
}

/// For lazy adapter `Adt` paths, the type-argument positions that hold
/// the wrapped iterator(s). Positions not listed (closures, item types)
/// cannot perform IO through the adapter and are ignored.
pub(crate) fn adapter_iter_arg_indices(path: &str) -> Option<&'static [usize]> {
    const UNARY: &[usize] = &[0];
    const BINARY: &[usize] = &[0, 1];
    // itertools adapters always take the source iterator first.
    if path.starts_with("itertools::")
        && path
            .rsplit("::")
            .next()
            .is_some_and(|leaf| ITERTOOLS_UNARY_ADAPTERS.contains(&leaf))
    {
        return Some(UNARY);
    }
    Some(match path {
        "core::iter::adapters::chain::Chain" | "core::iter::adapters::zip::Zip" => BINARY,
        "core::iter::adapters::map::Map"
        | "core::iter::adapters::filter::Filter"
        | "core::iter::adapters::filter_map::FilterMap"
        | "core::iter::adapters::flat_map::FlatMap"
        // `Flatten` lowers through the same adapter shape under the
        // `flatten` module — its first type argument is the source.
        | "core::iter::adapters::flatten::FlatMap"
        | "core::iter::adapters::enumerate::Enumerate"
        | "core::iter::adapters::copied::Copied"
        | "core::iter::adapters::cloned::Cloned"
        | "core::iter::adapters::rev::Rev"
        | "core::iter::adapters::skip::Skip"
        | "core::iter::adapters::take::Take"
        | "core::iter::adapters::step_by::StepBy"
        | "core::iter::adapters::peekable::Peekable"
        | "core::iter::adapters::fuse::Fuse"
        | "core::iter::adapters::cycle::Cycle"
        | "core::iter::adapters::inspect::Inspect"
        | "core::iter::adapters::scan::Scan"
        | "core::iter::adapters::map_while::MapWhile" => UNARY,
        _ => return None,
    })
}

/// Whether iterating `ty` can only yield already-materialized elements —
/// no stdin/IO channel exists anywhere in the chain. Adapter `Adt`s are
/// expanded through their iterator-typed arguments; unknown or
/// IO-backed types return `false` (conservative).
fn iter_chain_materialized(ty: &Type) -> bool {
    match ty {
        Type::Ref { pointee, .. } => iter_chain_materialized(pointee),
        Type::Slice { .. } | Type::Array { .. } | Type::Tuple(_) => true,
        Type::Adt { path, args } => {
            if MATERIALIZED_ITER_PATHS.contains(&path.as_str()) {
                return true;
            }
            if let Some(indices) = adapter_iter_arg_indices(path) {
                return indices
                    .iter()
                    .all(|&i| args.get(i).is_some_and(iter_chain_materialized));
            }
            false
        }
        _ => false,
    }
}

/// `Iterator` methods that pull the wrapped iterator *inside* the call
/// but take no user closure — `Pure` exactly when the receiver's
/// iterator chain is provably materialized (see
/// [`iter_chain_materialized`]); otherwise the hidden `next` pulls may
/// read input and the call must stay opaque. Closure-taking consumers
/// (`fold`, `for_each`, `all`, `find`, `max_by`, …) are absent: the
/// callee would hide user code regardless of materialization.
const EAGER_ITER_PULLS: &[&str] = &[
    "advance_by",
    "count",
    "eq",
    "ge",
    "gt",
    "last",
    "le",
    "lt",
    "max",
    "min",
    "ne",
    "next",
    "next_chunk",
    "nth",
    "product",
    "sum",
    "unzip",
];

/// `itertools::Itertools` eager consumers with the same no-closure
/// property as [`EAGER_ITER_PULLS`]. Closure-taking variants
/// (`sorted_by`, `k_smallest`, `fold_*`, …) are absent.
const EAGER_ITERTOOLS_PULLS: &[&str] = &[
    "at_most_one",
    "collect_tuple",
    "collect_vec",
    "counts",
    "exactly_one",
    "join",
    "next_tuple",
    "sorted",
    "sorted_unstable",
];

/// Iterator queries that never pull — pure regardless of the wrapped
/// iterator.
const PURE_ITER_QUERIES: &[&str] = &["size_hint"];

/// Lazy adapter `Adt` paths whose `next` pulls only the wrapped
/// iterator(s) — no closure is invoked inside the call. `Map`,
/// `Filter`, `Inspect`, `Scan`, `MapWhile`, `TakeWhile`, `SkipWhile`,
/// … are absent: their `next` calls user code that this frame cannot
/// see. Used only for the concrete `core::iter::adapters::<mod>::next`
/// impl paths; the trait shim goes through [`EAGER_ITER_PULLS`].
const CLOSURE_FREE_ADAPTERS: &[&str] = &[
    "core::iter::adapters::chain::Chain",
    "core::iter::adapters::zip::Zip",
    "core::iter::adapters::enumerate::Enumerate",
    "core::iter::adapters::rev::Rev",
    "core::iter::adapters::copied::Copied",
    "core::iter::adapters::cloned::Cloned",
    "core::iter::adapters::skip::Skip",
    "core::iter::adapters::take::Take",
    "core::iter::adapters::step_by::StepBy",
    "core::iter::adapters::peekable::Peekable",
    "core::iter::adapters::fuse::Fuse",
    "core::iter::adapters::cycle::Cycle",
];

const ADAPTERS_PREFIX: &str = "core::iter::adapters::";
const ARITH_PREFIX: &str = "core::ops::arith::";

/// Whether `ty` is a machine scalar (through references) — the only
/// operand shapes for which `core::ops::arith::*` resolves to a
/// primitive impl. `Add`/`Sub`/… on ADTs or opaque generics may run
/// user code and must stay uncontracted.
fn is_scalar_ty(ty: &Type) -> bool {
    match ty {
        Type::Ref { pointee, .. } => is_scalar_ty(pointee),
        Type::Bool | Type::Char | Type::Int(_) | Type::Float(_) => true,
        _ => false,
    }
}

/// Whether `ty`'s structure mentions an IO handle anywhere — drop
/// glue on such values can flush, unlock, or close real descriptors.
/// Matches the `io` path *segment* so `core::str::iter::Bytes` does
/// not false-positive on `std::io`'s `Bytes`; generic arguments are
/// walked so wrappers like
/// `MutexGuard<StdinSource<BufReader<Stdin>>>` are still caught.
fn type_mentions_io(ty: &Type) -> bool {
    match ty {
        Type::Ref { pointee, .. } => type_mentions_io(pointee),
        Type::Adt { path, args } => {
            path.split("::").any(|seg| seg == "io") || args.iter().any(type_mentions_io)
        }
        Type::Tuple(xs) => xs.iter().any(type_mentions_io),
        Type::Slice { element } | Type::Array { element, .. } => type_mentions_io(element),
        // Unknown/generic types and closure signatures may hide IO
        // handles — stay conservative.
        Type::Opaque(_) | Type::Function { .. } => true,
        _ => false,
    }
}

/// Like [`type_mentions_io`] but treats `Opaque`/`Function` leaves as
/// non-IO. Used for std trait-shim classification: the environment
/// contract already assumes element `Clone`/`Ord`/`Hash`/`Drop` impls
/// are IO-free for *any* type (including unresolved generics), so the
/// same assumption extends to `AsRef`/`Default`/comparison shims —
/// while concrete IO handle types still disqualify (#367).
fn type_mentions_io_concrete(ty: &Type) -> bool {
    match ty {
        Type::Ref { pointee, .. } => type_mentions_io_concrete(pointee),
        Type::Adt { path, args } => {
            path.split("::").any(|seg| seg == "io") || args.iter().any(type_mentions_io_concrete)
        }
        Type::Tuple(xs) => xs.iter().any(type_mentions_io_concrete),
        Type::Slice { element } | Type::Array { element, .. } => type_mentions_io_concrete(element),
        _ => false,
    }
}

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

    // Provably IO-free std/container/compute calls.
    if PURE_PATHS.contains(&path) {
        return Some(ContractMatch {
            contract: ContractKind::Pure,
            id: path.to_owned(),
        });
    }
    // Lazy iterator-adapter constructors: matched by trait prefix +
    // leaf name so eager consumers on the same trait stay opaque.
    let leaf = path.rsplit("::").next().unwrap_or(path);
    if path.starts_with(ITERATOR_TRAIT_PREFIX) && LAZY_ITERATOR_CTORS.contains(&leaf) {
        return Some(ContractMatch {
            contract: ContractKind::Pure,
            id: path.to_owned(),
        });
    }
    if path.starts_with(ITERTOOLS_PREFIX) && LAZY_ITERTOOLS_METHODS.contains(&leaf) {
        return Some(ContractMatch {
            contract: ContractKind::Pure,
            id: path.to_owned(),
        });
    }
    // Eager iterator consumers: `Pure` only when every pulled iterator
    // is provably materialized; hidden `next` pulls on input-backed
    // chains must stay opaque. Iterator comparisons pull *both*
    // operands, so `args[1]` (an `IntoIterator`) is checked too.
    if (path.starts_with(ITERATOR_TRAIT_PREFIX) && EAGER_ITER_PULLS.contains(&leaf))
        || (path.starts_with(ITERTOOLS_PREFIX) && EAGER_ITERTOOLS_PULLS.contains(&leaf))
    {
        let both = matches!(leaf, "eq" | "ne" | "lt" | "le" | "gt" | "ge");
        let materialized = args.first().is_some_and(iter_chain_materialized)
            && (!both || args.get(1).is_some_and(iter_chain_materialized));
        return materialized.then(|| ContractMatch {
            contract: ContractKind::Pure,
            id: path.to_owned(),
        });
    }
    // Queries that never pull are pure on any iterator.
    if path.starts_with(ITERATOR_TRAIT_PREFIX) && PURE_ITER_QUERIES.contains(&leaf) {
        return Some(ContractMatch {
            contract: ContractKind::Pure,
            id: path.to_owned(),
        });
    }
    if let Some(m) = classify_operand_shaped(path, leaf, args) {
        return Some(m);
    }

    // Prefix families catch the rest.
    // `core::fmt::*` — formatting plumbing (builders, `write_fmt`,
    // trait-shim forwards): never reads the input stream; output
    // provenance is `Derived` over the arguments (#367).
    if path.starts_with("core::fmt::") {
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

/// Operand-shape-directed rules that need the call's argument *types*:
/// concrete adapter `next` impls, `mem::drop`, and primitive operator
/// shims. Returns `Some(Pure)` only when the types prove the call
/// cannot touch IO or invoke hidden user code; `None` leaves the call
/// for the remaining prefix families (which never match these paths,
/// so the call ends up opaque).
fn classify_operand_shaped(path: &str, leaf: &str, args: &[Type]) -> Option<ContractMatch> {
    let pure = |id: &str| {
        Some(ContractMatch {
            contract: ContractKind::Pure,
            id: id.to_owned(),
        })
    };
    // Concrete `Iterator::next` impls on lazy adapters — the
    // `core::iter::adapters::<mod>::next` paths and the shared
    // `itertools::adaptors::next` shim: the same materialization rule
    // as the trait shim, restricted to adapters whose `next` invokes
    // no closure.
    if leaf == "next" && (path.starts_with(ADAPTERS_PREFIX) || path.starts_with("itertools::")) {
        let materialized = args
            .first()
            .map(|ty| match ty {
                Type::Ref { pointee, .. } => pointee.as_ref(),
                other => other,
            })
            .and_then(|ty| match ty {
                Type::Adt {
                    path: adt,
                    args: adt_args,
                } => {
                    let closure_free = if adt.starts_with("itertools::") {
                        adt.rsplit("::")
                            .next()
                            .is_some_and(|l| ITERTOOLS_CLOSURE_FREE_ADAPTERS.contains(&l))
                    } else {
                        CLOSURE_FREE_ADAPTERS.contains(&adt.as_str())
                    };
                    if !closure_free {
                        return None;
                    }
                    adapter_iter_arg_indices(adt).map(|indices| {
                        indices
                            .iter()
                            .all(|&i| adt_args.get(i).is_some_and(iter_chain_materialized))
                    })
                }
                _ => None,
            })
            .unwrap_or(false);
        return if materialized { pure(path) } else { None };
    }
    // `mem::drop` runs drop glue: pure unless the value's type tree
    // mentions an IO handle. Drop glue can flush/close but never
    // *reads* input, so IO-typed drops classify as `WriteStdout` —
    // a `Write` event for stdout-bound handles, a `may_write`-only
    // opaque otherwise, keeping `opaque_reads` clean either way. A
    // `Ref` argument drops only the reference itself — no glue runs.
    if path == "core::mem::drop" {
        return match args.first() {
            Some(Type::Ref { .. }) => pure(path),
            Some(ty) if type_mentions_io(ty) => Some(ContractMatch {
                contract: ContractKind::WriteStdout,
                id: path.to_owned(),
            }),
            Some(_) => pure(path),
            None => None,
        };
    }
    // `FromIterator::from_iter` and inherent `*::from_iter` collect an
    // iterator — `Pure` under the same materialization rule as the
    // eager consumers, restricted to std/alloc/core impls so user-crate
    // collectors stay uncontracted.
    if leaf == "from_iter"
        && (path.starts_with("alloc::") || path.starts_with("std::") || path.starts_with("core::"))
        && args.first().is_some_and(iter_chain_materialized)
    {
        return pure(path);
    }
    // Primitive operator shims (`core::ops::arith::*`): `Pure` only
    // when every operand is a machine scalar — user `Add`/`Sub`/…
    // impls on ADTs or opaque generics stay uncontracted.
    if path.starts_with(ARITH_PREFIX) && !args.is_empty() && args.iter().all(is_scalar_ty) {
        return pure(path);
    }
    classify_std_shim(path, leaf, args).or_else(|| classify_external_pure(path, leaf, args))
}

/// Std-path shims/helpers that cannot read input. Two groups:
///
/// * Trait-shim leaves (`clone`/`hash`/`cmp`/`eq`/`as_ref`/`default`/…)
///   — the element-impl IO-free assumption that container contracts
///   already rely on (`Ord`/`Hash`/`Clone` impls never touch the input
///   stream for any element type, generics included) applies equally
///   to direct shim calls, so they are `Pure` unless an operand
///   concretely mentions an IO handle.
///   `core::iter::*`/`itertools::*` are excluded: their `eq`/`lt`
///   leaves are eager pulls handled (or deliberately left opaque)
///   by the iterator rules in [`classify_operand_shaped`].
/// * Inherent helpers and `?`/predicate plumbing (`is_some`,
///   `branch`, `from_utf8`, collection `len`/`remove`/`front`, …)
///   — always std impls, never IO.
///
/// Deliberately still opaque: closure-invoking shims (`then_with`,
/// `fold`, `*_by_*`, `and_modify`, `unwrap_or_else`, pattern-taking
/// `replace`/`trim`/`split` family), eager iterator consumers, and
/// anything whose operands concretely mention an IO handle (#367).
fn classify_std_shim(path: &str, leaf: &str, args: &[Type]) -> Option<ContractMatch> {
    const SHIM_LEAVES: &[&str] = &[
        "clone",
        "hash",
        "cmp",
        "eq",
        "ne",
        "lt",
        "le",
        "gt",
        "ge",
        "partial_cmp",
        "max",
        "min",
        "as_ref",
        "as_mut",
        "borrow",
        "borrow_mut",
        "deref",
        "deref_mut",
        "into",
        "from",
        "default",
    ];
    const HELPER_LEAVES: &[&str] = &[
        "is_some",
        "is_none",
        "is_ok",
        "is_err",
        "branch",
        "from_residual",
        "from_utf8",
        "remove",
        "front",
        "is_empty",
        "len",
        "contains",
        "get",
        "insert",
        "entry",
        "or_insert",
        "or_default",
        "as_str",
        "push",
        "push_str",
        "format",
        "fill",
        "must_use",
        "count",
        "back",
        "front_mut",
        "back_mut",
        "unwrap_or_default",
        "repeat",
        "new_uninit",
        "box_assume_init_into_vec_unsafe",
    ];
    // Scalar arithmetic helpers — require machine-scalar operands
    // so trait-generic paths on ADTs stay uncontracted.
    const SCALAR_LEAVES: &[&str] = &[
        "abs",
        "checked_add",
        "checked_sub",
        "checked_mul",
        "checked_div",
        "checked_rem",
        "checked_neg",
        "overflowing_add",
        "overflowing_sub",
        "overflowing_mul",
        "leading_zeros",
        "trailing_zeros",
        "count_ones",
    ];
    let std_path =
        path.starts_with("core::") || path.starts_with("alloc::") || path.starts_with("std::");
    if !std_path
        || path.starts_with("core::iter::")
        || path.starts_with("itertools::")
        || !args.iter().all(|t| !type_mentions_io_concrete(t))
    {
        return None;
    }
    let pure = |id: &str| {
        Some(ContractMatch {
            contract: ContractKind::Pure,
            id: id.to_owned(),
        })
    };
    if SHIM_LEAVES.contains(&leaf) || HELPER_LEAVES.contains(&leaf) {
        return pure(path);
    }
    if SCALAR_LEAVES.contains(&leaf) && args.iter().all(is_scalar_ty) {
        return pure(path);
    }
    None
}

/// `ac_library::segtree` method leaves that cannot touch IO. The
/// segtree invokes element `Monoid`/`Bounded*` trait impls internally —
/// the same element-impl IO-free assumption container contracts rely on
/// (`Ord`/`Hash`/`Clone` impls are user code too). Closure-taking or
/// unrecognized leaves stay opaque by omission (#368).
const SEGTREE_LEAVES: &[&str] = &[
    "new",
    "from",
    "get",
    "set",
    "update",
    "prod",
    "all_prod",
    "min_left",
    "max_right",
    "clone",
    "len",
];

/// `ac_library::scc` method leaves — the graph algorithms take no
/// callbacks at all.
const SCC_LEAVES: &[&str] = &["new", "add_edge", "scc"];

/// Whether `ty` is a `str::replace`/`str::replacen` pattern that cannot
/// be a closure: `char`, `&str`/`&&str`, `&String`, `&[char]`,
/// `[char; N]` and references to them. `Pattern` is also implemented
/// for `FnMut(char) -> bool` — closures lower to `Function`/`Opaque`
/// and are rejected here, keeping predicate patterns opaque (#368).
///
/// Aggregate elements accept `Opaque` alongside `Char`: the only
/// `Pattern` impls for arrays/slices are char-based, and the analyzed
/// program compiled — a non-char aggregate could not appear as this
/// argument. (`char` array elements can lower to `Opaque` through the
/// `"malformed Scalar"` gap.)
fn is_plain_str_pattern(ty: &Type) -> bool {
    fn charish(ty: &Type) -> bool {
        matches!(ty, Type::Char | Type::Opaque(_))
    }
    match ty {
        Type::Char => true,
        Type::Array { element, .. } => charish(element),
        Type::Ref { pointee, .. } => match pointee.as_ref() {
            Type::Str => true,
            Type::Slice { element } | Type::Array { element, .. } => charish(element),
            Type::Adt { path, .. } => path.ends_with("String"),
            Type::Ref { pointee: inner, .. } => matches!(inner.as_ref(), Type::Str),
            _ => false,
        },
        _ => false,
    }
}

/// External-crate calls that cannot touch IO under the same
/// element-impl IO-free assumption as the std contracts (#368):
///
/// * `num_traits::*`/`num_integer::*` — pure math crates with no IO
///   surface; trait impls on numeric wrappers are covered by the same
///   assumption as `Ord`/`Hash`.
/// * `ac_library::segtree::*`/`ac_library::scc::*` — allowlisted method
///   leaves only; monoid callbacks are element trait impls.
/// * `alloc::str::replace`/`replacen` — only when the pattern argument
///   is provably non-closure ([`is_plain_str_pattern`]).
/// * `Vec::extend` — pulls the whole iterator, so it follows the eager
///   -consumer materialization rule.
///
/// Every rule still requires no operand to concretely mention an IO
/// handle. User-crate (`d::*`) and closure-erased paths are untouched —
/// those need value-provenance devirtualization (#371).
fn classify_external_pure(path: &str, leaf: &str, args: &[Type]) -> Option<ContractMatch> {
    if !args.iter().all(|t| !type_mentions_io_concrete(t)) {
        return None;
    }
    let pure = |id: &str| {
        Some(ContractMatch {
            contract: ContractKind::Pure,
            id: id.to_owned(),
        })
    };
    if path.starts_with("num_traits::") || path.starts_with("num_integer::") {
        return pure(path);
    }
    if path.starts_with("ac_library::segtree::") && SEGTREE_LEAVES.contains(&leaf) {
        return pure(path);
    }
    if path.starts_with("ac_library::scc::") && SCC_LEAVES.contains(&leaf) {
        return pure(path);
    }
    if matches!(path, "alloc::str::replace" | "alloc::str::replacen")
        && args.get(1).is_some_and(is_plain_str_pattern)
    {
        return pure(path);
    }
    if leaf == "extend"
        && path.starts_with("alloc::vec::")
        && args.get(1).is_some_and(iter_chain_materialized)
    {
        return pure(path);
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

        // `is_stdin_empty` probes buffered state without consuming a
        // token (#367).
        let empty = classify("proconio::is_stdin_empty", Some("proconio"), &[])
            .expect("stdin-empty contract");
        assert!(matches!(empty.contract, ContractKind::Pure));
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

    #[test]
    fn output_and_pure_paths_classify() {
        let any_arg = Type::Int(ac_frontend::IntTy::I64);
        let ref_arg = Type::Ref {
            mutable: false,
            pointee: Box::new(Type::Int(ac_frontend::IntTy::I64)),
        };
        for (path, lib, args, kind) in [
            (
                "std::io::stdio::_eprint",
                "std",
                vec![any_arg.clone()],
                ContractKind::PrintStdout,
            ),
            (
                "std::io::stdio::write_fmt",
                "std",
                vec![any_arg.clone()],
                ContractKind::PrintStdout,
            ),
            (
                "core::fmt::from_str_nonconst",
                "core",
                vec![ref_arg.clone()],
                ContractKind::Parse,
            ),
            ("alloc::vec::push", "alloc", vec![], ContractKind::Pure),
            (
                "core::slice::iter::next",
                "core",
                vec![],
                ContractKind::Pure,
            ),
            (
                "core::iter::traits::iterator::Iterator::copied",
                "core",
                vec![],
                ContractKind::Pure,
            ),
            (
                "core::iter::traits::iterator::Iterator::enumerate",
                "core",
                vec![],
                ContractKind::Pure,
            ),
            (
                "itertools::Itertools::powerset",
                "itertools",
                vec![],
                ContractKind::Pure,
            ),
        ] {
            let m = classify(path, Some(lib), &args).unwrap_or_else(|| panic!("{path} contract"));
            assert!(
                std::mem::discriminant(&m.contract) == std::mem::discriminant(&kind),
                "{path} must classify as {kind:?}, got {:?}",
                m.contract
            );
        }
    }

    fn adt(path: &str, args: Vec<Type>) -> Type {
        Type::Adt {
            path: path.to_owned(),
            args,
        }
    }

    #[test]
    fn eager_consumers_follow_receiver_materialization() {
        let slice_iter = adt("core::slice::iter::Iter", vec![]);
        let copied = adt(
            "core::iter::adapters::copied::Copied",
            vec![slice_iter.clone()],
        );
        let enumerate = adt(
            "core::iter::adapters::enumerate::Enumerate",
            vec![copied.clone()],
        );
        // `max`/`sum`/`collect_vec` on a materialized chain are pure.
        for (path, lib, arg) in [
            (
                "core::iter::traits::iterator::Iterator::max",
                "core",
                enumerate.clone(),
            ),
            (
                "core::iter::traits::iterator::Iterator::sum",
                "core",
                copied.clone(),
            ),
            (
                "itertools::Itertools::collect_vec",
                "itertools",
                slice_iter.clone(),
            ),
            (
                "core::iter::traits::iterator::Iterator::size_hint",
                "core",
                adt("alloc::io::util::Lines", vec![]),
            ),
        ] {
            let m = classify(path, Some(lib), &[arg]).unwrap_or_else(|| panic!("{path} contract"));
            assert!(
                matches!(m.contract, ContractKind::Pure),
                "{path} must be Pure on a materialized chain"
            );
        }
        // IO-backed and unknown receivers stay opaque.
        for (path, lib, arg) in [
            (
                "core::iter::traits::iterator::Iterator::max",
                "core",
                adt("alloc::io::util::Lines", vec![]),
            ),
            (
                "core::iter::traits::iterator::Iterator::next",
                "core",
                Type::Ref {
                    mutable: true,
                    pointee: Box::new(adt("alloc::io::util::Bytes", vec![])),
                },
            ),
            (
                "itertools::Itertools::join",
                "itertools",
                adt("user_crate::CustomIter", vec![]),
            ),
        ] {
            assert!(
                classify(path, Some(lib), &[arg]).is_none(),
                "{path} must stay opaque on a non-materialized receiver"
            );
        }
        // Closure-taking consumers stay opaque even on materialized data.
        assert!(
            classify(
                "core::iter::traits::iterator::Iterator::fold",
                Some("core"),
                &[copied.clone(), Type::Int(ac_frontend::IntTy::I64)],
            )
            .is_none(),
            "fold must stay opaque (hidden closure)"
        );
    }

    #[test]
    fn type_directed_purity_follows_operand_shapes() {
        let slice_iter = adt("core::slice::iter::Iter", vec![]);
        let vec_i64 = adt("alloc::vec::Vec", vec![Type::Int(ac_frontend::IntTy::I64)]);
        // `next` on a closure-free adapter over materialized data.
        let enumerate = Type::Ref {
            mutable: true,
            pointee: Box::new(adt(
                "core::iter::adapters::enumerate::Enumerate",
                vec![slice_iter.clone()],
            )),
        };
        let m = classify(
            "core::iter::adapters::enumerate::next",
            Some("core"),
            &[enumerate],
        )
        .expect("adapter next on materialized chain");
        assert!(matches!(m.contract, ContractKind::Pure));
        // Closure-invoking adapters stay opaque even when materialized.
        let map_next = Type::Ref {
            mutable: true,
            pointee: Box::new(adt(
                "core::iter::adapters::map::Map",
                vec![slice_iter.clone(), Type::Opaque("closure".into())],
            )),
        };
        assert!(
            classify("core::iter::adapters::map::next", Some("core"), &[map_next]).is_none(),
            "Map::next invokes its closure — must stay opaque"
        );
        // `mem::drop`: plain containers are pure; IO handles deep in
        // the type tree classify as `WriteStdout` — drop glue may
        // flush/close but never reads input.
        for (arg, want) in [
            (vec_i64.clone(), Some(ContractKind::Pure)),
            (
                Type::Ref {
                    mutable: true,
                    pointee: Box::new(vec_i64.clone()),
                },
                Some(ContractKind::Pure),
            ),
            (
                adt(
                    "std::sync::poison::mutex::MutexGuard",
                    vec![adt(
                        "proconio::StdinSource",
                        vec![adt(
                            "alloc::io::buffered::bufreader::BufReader",
                            vec![adt("std::io::stdio::Stdin", vec![])],
                        )],
                    )],
                ),
                Some(ContractKind::WriteStdout),
            ),
            (Type::Opaque("T".into()), Some(ContractKind::WriteStdout)),
        ] {
            let got = classify("core::mem::drop", Some("core"), &[arg]);
            assert_eq!(
                got.map(|m| m.contract),
                want,
                "mem::drop classification mismatch"
            );
        }
    }

    #[test]
    fn collectors_and_itertools_adapters_follow_materialization() {
        // `from_iter` collects under the same materialization rule.
        let range = adt(
            "core::ops::range::Range",
            vec![Type::Int(ac_frontend::IntTy::Usize)],
        );
        let m = classify(
            "std::collections::hash::set::from_iter",
            Some("std"),
            std::slice::from_ref(&range),
        )
        .expect("from_iter over a materialized range");
        assert!(matches!(m.contract, ContractKind::Pure));
        assert!(
            classify(
                "std::collections::hash::set::from_iter",
                Some("std"),
                &[adt("alloc::io::util::Lines", vec![])]
            )
            .is_none(),
            "from_iter over an IO iterator must stay opaque"
        );
        // itertools adapters expose their source iterator at arg0.
        let unique = adt(
            "itertools::unique_impl::Unique",
            vec![adt(
                "core::iter::adapters::cloned::Cloned",
                vec![adt("core::slice::iter::Iter", vec![])],
            )],
        );
        let m = classify(
            "itertools::Itertools::collect_vec",
            Some("itertools"),
            &[unique],
        )
        .expect("collect_vec over a materialized itertools chain");
        assert!(matches!(m.contract, ContractKind::Pure));
        // The shared `itertools::adaptors::next` shim resolves through
        // the receiver's adapter type the same way.
        let tuple_combinations = Type::Ref {
            mutable: true,
            pointee: Box::new(adt(
                "itertools::adaptors::TupleCombinations",
                vec![
                    adt(
                        "core::ops::range::Range",
                        vec![Type::Int(ac_frontend::IntTy::Usize)],
                    ),
                    Type::Tuple(vec![
                        Type::Int(ac_frontend::IntTy::Usize),
                        Type::Int(ac_frontend::IntTy::Usize),
                    ]),
                ],
            )),
        };
        let m = classify(
            "itertools::adaptors::next",
            Some("itertools"),
            &[tuple_combinations],
        )
        .expect("itertools adapter next on a materialized chain");
        assert!(matches!(m.contract, ContractKind::Pure));
    }

    #[test]
    fn arith_shims_follow_scalar_operands() {
        let vec_i64 = adt("alloc::vec::Vec", vec![Type::Int(ac_frontend::IntTy::I64)]);
        // Scalar operands are primitive impls; ADT/opaque operands may
        // run user `Add` code.
        for (args, want_pure) in [
            (
                vec![
                    Type::Int(ac_frontend::IntTy::I64),
                    Type::Int(ac_frontend::IntTy::I64),
                ],
                true,
            ),
            (
                vec![
                    Type::Ref {
                        mutable: true,
                        pointee: Box::new(Type::Int(ac_frontend::IntTy::Usize)),
                    },
                    Type::Int(ac_frontend::IntTy::Usize),
                ],
                true,
            ),
            (vec![vec_i64.clone(), vec_i64.clone()], false),
            (vec![], false),
        ] {
            let got = classify("core::ops::arith::add", Some("core"), &args);
            assert_eq!(
                got.is_some_and(|m| matches!(m.contract, ContractKind::Pure)),
                want_pure,
                "arith::add purity mismatch for {args:?}"
            );
        }
    }

    #[test]
    fn io_capable_paths_stay_uncontracted() {
        // Eager iterator consumers hide their `next` pulls inside the
        // call — they must remain opaque, not `Pure`.
        for path in [
            "core::iter::traits::iterator::Iterator::sum",
            "core::iter::traits::iterator::Iterator::max",
            "core::iter::traits::iterator::Iterator::fold",
            "core::iter::traits::iterator::Iterator::for_each",
            "core::iter::adapters::enumerate::next",
            "itertools::Itertools::collect_vec",
            "itertools::Itertools::join",
            "itertools::Itertools::sorted_by",
            // Closure-invoking and drop/glue entries.
            "std::collections::hash::map::and_modify",
            "core::result::unwrap_or_else",
            "core::mem::drop",
            "core::ops::arith::add",
            // Genuinely stdin-touching, unknown-crate, or unlisted-leaf
            // externals stay opaque.
            "mylib::data_structure::fenwick_tree::FenwickTree::new",
            "ac_library::segtree::unlisted_leaf",
            "ac_library::unlisted_mod::func",
        ] {
            assert!(
                classify(path, None, &[]).is_none(),
                "{path} must stay uncontracted"
            );
        }
    }

    #[test]
    fn std_shims_and_helpers_classify_pure() {
        let usize_ref = Type::Ref {
            mutable: false,
            pointee: Box::new(Type::Int(ac_frontend::IntTy::Usize)),
        };
        let slice_u8 = Type::Ref {
            mutable: false,
            pointee: Box::new(Type::Slice {
                element: Box::new(Type::Int(ac_frontend::IntTy::U8)),
            }),
        };
        for (path, args, want) in [
            // Trait shims over concrete non-IO operands.
            ("core::clone::impls::clone", vec![usize_ref.clone()], "pure"),
            (
                "core::tuple::lt",
                vec![usize_ref.clone(), usize_ref.clone()],
                "pure",
            ),
            ("core::hash::impls::hash", vec![usize_ref.clone()], "pure"),
            // Inherent helpers and `?`/predicate plumbing.
            (
                "core::str::converts::from_utf8",
                vec![slice_u8.clone()],
                "pure",
            ),
            (
                "core::result::from_residual",
                vec![usize_ref.clone()],
                "pure",
            ),
            (
                "alloc::vec::remove",
                vec![usize_ref.clone(), usize_ref.clone()],
                "pure",
            ),
            (
                "std::collections::hash::set::len",
                vec![usize_ref.clone()],
                "pure",
            ),
            // Formatting plumbing.
            (
                "core::fmt::debug_struct_field2_finish",
                vec![usize_ref.clone()],
                "fmt",
            ),
            // Opaque/generic operands still classify: the trait-impl
            // IO-free assumption covers unresolved generics.
            (
                "core::clone::Clone::clone",
                vec![Type::Opaque("llbc: type parameter".to_owned())],
                "pure",
            ),
            (
                "core::convert::AsRef::as_ref",
                vec![Type::Ref {
                    mutable: false,
                    pointee: Box::new(Type::Opaque("llbc: type parameter".to_owned())),
                }],
                "pure",
            ),
            ("core::default::Default::default", vec![], "pure"),
            // Still opaque: iterator pulls and closure-invoking shims.
            (
                "core::iter::traits::iterator::Iterator::eq",
                vec![usize_ref.clone(), usize_ref.clone()],
                "none",
            ),
            (
                "itertools::Itertools::sorted_by",
                vec![usize_ref.clone()],
                "none",
            ),
            (
                "core::result::unwrap_or_else",
                vec![usize_ref.clone()],
                "none",
            ),
            ("alloc::str::replace", vec![usize_ref.clone()], "none"),
        ] {
            let got = classify(path, None, &args);
            let ok = match want {
                "pure" => got
                    .as_ref()
                    .is_some_and(|m| matches!(m.contract, ContractKind::Pure)),
                "fmt" => got
                    .as_ref()
                    .is_some_and(|m| matches!(m.contract, ContractKind::FmtPlumbing)),
                _ => got.is_none(),
            };
            assert!(ok, "{path} classification mismatch for {args:?}: {got:?}");
        }
    }

    #[test]
    fn external_library_calls_classify_pure() {
        let str_ref = Type::Ref {
            mutable: false,
            pointee: Box::new(Type::Str),
        };
        let i64_ty = Type::Int(ac_frontend::IntTy::I64);
        let segtree_ref = Type::Ref {
            mutable: false,
            pointee: Box::new(Type::Adt {
                path: "ac_library::segtree::Segtree".to_owned(),
                args: vec![Type::Opaque("llbc: type parameter".to_owned())],
            }),
        };
        let io_ref = Type::Ref {
            mutable: false,
            pointee: Box::new(Type::Adt {
                path: "std::io::stdio::Stdin".to_owned(),
                args: vec![],
            }),
        };
        for (path, args, want) in [
            // num-traits / num-integer: pure math surface.
            ("num_traits::sign::abs", vec![i64_ty.clone()], "pure"),
            (
                "num_traits::identities::is_zero",
                vec![Type::Ref {
                    mutable: false,
                    pointee: Box::new(i64_ty.clone()),
                }],
                "pure",
            ),
            (
                "num_integer::gcd",
                vec![i64_ty.clone(), i64_ty.clone()],
                "pure",
            ),
            // ac_library segtree/scc allowlisted leaves.
            (
                "ac_library::segtree::get",
                vec![segtree_ref.clone()],
                "pure",
            ),
            (
                "ac_library::segtree::prod",
                vec![segtree_ref.clone()],
                "pure",
            ),
            ("ac_library::scc::scc", vec![segtree_ref.clone()], "pure"),
            (
                "ac_library::scc::add_edge",
                vec![segtree_ref.clone()],
                "pure",
            ),
            // `str::replace` only with a provably non-closure pattern.
            (
                "alloc::str::replace",
                vec![str_ref.clone(), str_ref.clone(), str_ref.clone()],
                "pure",
            ),
            (
                "alloc::str::replace",
                vec![
                    str_ref.clone(),
                    Type::Function {
                        params: vec![Type::Char],
                        ret: Box::new(Type::Bool),
                    },
                    str_ref.clone(),
                ],
                "none",
            ),
            // `Vec::extend` over a materialized range is pure; over an
            // IO-backed iterator it is not.
            (
                "alloc::vec::extend",
                vec![
                    Type::Ref {
                        mutable: true,
                        pointee: Box::new(Type::Adt {
                            path: "alloc::vec::Vec".to_owned(),
                            args: vec![i64_ty.clone()],
                        }),
                    },
                    Type::Adt {
                        path: "core::ops::range::Range".to_owned(),
                        args: vec![i64_ty.clone(), i64_ty.clone()],
                    },
                ],
                "pure",
            ),
            // Any operand concretely mentioning IO disqualifies.
            ("num_traits::sign::abs", vec![io_ref.clone()], "none"),
        ] {
            let got = classify(path, Some("ac_library"), &args);
            let ok = match want {
                "pure" => got
                    .as_ref()
                    .is_some_and(|m| matches!(m.contract, ContractKind::Pure)),
                _ => got.is_none(),
            };
            assert!(ok, "{path} classification mismatch for {args:?}: {got:?}");
        }
    }
}
