//! Library contract registry (design doc §7.4/§13, issue #368).
//!
//! Canonical catalog of *external library* API contracts: which resolved
//! def paths the analyzer claims a cost/effect model for, which library
//! version the claim applies to, where the claim comes from, and whether
//! it is actually implemented yet.
//!
//! # What this is (and is not)
//!
//! §13 requires library models to bind to a **resolved API ID**, a
//! **pinned version**, **contract tests**, and **provenance** — and
//! forbids treating unproven fragments as successful. This module is the
//! registry half of that requirement:
//!
//! * [`REGISTRY`] is the single catalog. Entries describe contracts for
//!   *external* crates (`proconio`, `itertools`, `num-*`,
//!   `ac-library-rs`, path/workspace crates like `mylib`). Sysroot
//!   (`core`/`alloc`/`std`) contracts are versioned by the pinned
//!   toolchain ([`crate::library`]) and are migrated here
//!   incrementally; problem-local crates (`d::*`) are *not* library
//!   contracts and never belong in this registry.
//! * [`ContractStatus::Planned`] entries document intended contracts
//!   for priority libraries **without** claiming the analyzer applies
//!   them — unproven fragments must not look successful.
//! * Runtime version resolution for non-sysroot crates is still
//!   `"unknown"` (LLBC carries no per-crate versions; sysroot paths are
//!   pinned by `pin_sysroot_library_versions`). [`VersionPin::Crate`]
//!   records the version the contract is *claimed for*; wiring
//!   `Cargo.lock` resolution into `LibraryRef.version` is a follow-up.
//!
//! # Contract tests
//!
//! In-module tests enforce the registry invariants: unique API ids,
//! provenance on every entry, version pins well-formed, and
//! `Active`/`Planned` mechanism claims consistent with status.

/// The library version identity a contract entry applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionPin {
    /// Sysroot crates (`core`/`alloc`/`std`/`proc_macro`): the contract
    /// follows the analysis toolchain, pinned by
    /// `pin_sysroot_library_versions` to `charon::TOOLCHAIN_VERSION`.
    Toolchain,
    /// An external crate at an exact version. For crates.io deps the
    /// `Cargo.lock` checksum is the integrity anchor; for path/workspace
    /// crates the [`Provenance::SourceRepo`] revision is.
    Crate {
        /// Crate name as reported by `LibraryRef.name` (the lib target
        /// name, e.g. `ac_library` for package `ac-library-rs`).
        name: &'static str,
        /// Exact version the contract is claimed for.
        version: &'static str,
    },
    /// Version identity not yet resolvable — the contract may only be
    /// `Planned` until pinning lands. Kept explicit so entries cannot
    /// silently claim unversioned guarantees.
    Unresolved,
}

/// Whether the analyzer actually applies the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContractStatus {
    /// Implemented: the named mechanism consumes this entry's contract.
    Active,
    /// Documented intent only — no analyzer mechanism applies it yet.
    Planned,
    /// Withdrawn: kept for provenance of past claims.
    Retired,
}

/// Where a contract claim comes from (§13 根拠追跡).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    /// Rust standard library — contract follows the pinned toolchain's
    /// documented semantics.
    StdToolchain,
    /// crates.io package at an exact version; integrity anchored by the
    /// analyzed project's `Cargo.lock` checksum.
    CratesIo {
        /// Package name on crates.io.
        package: &'static str,
        /// Exact version.
        version: &'static str,
    },
    /// Git repository source at an exact revision (path/workspace deps).
    SourceRepo {
        /// Repository URL or `owner/name` shorthand.
        repo: &'static str,
        /// Pinned commit SHA.
        revision: &'static str,
    },
}

/// One library API contract entry.
#[derive(Debug, Clone, Copy)]
pub struct LibraryContract {
    /// Resolved API id — the def path the lowering emits on
    /// `CallTarget::External` (e.g. `alloc::vec::Vec::push`,
    /// `proconio::source::read`). Never a source-level name.
    pub api: &'static str,
    /// Provider crate name as reported by `LibraryRef.name`.
    pub library: &'static str,
    /// Version identity the contract applies to.
    pub version: VersionPin,
    /// Implementation status — `Planned` entries are documentation,
    /// not claims.
    pub status: ContractStatus,
    /// The analyzer mechanism that applies (or will apply) this
    /// contract, e.g. `ac-resource::ContainerOp::Push`,
    /// `ac-binding::contract::CONTRACTS[proconio.source.read]`, or
    /// `planned:ac-resource cost model` for unimplemented entries.
    pub mechanism: &'static str,
    /// One-line cost/effect summary in §7.4 terms.
    pub summary: &'static str,
    /// Provenance required by §13.
    pub provenance: Provenance,
}

/// The contract registry. Ordered by library for readability; lookup is
/// linear (the set is small and consulted at analysis setup, not per
/// instruction).
pub static REGISTRY: &[LibraryContract] = &[
    // ----- proconio 0.5.0 (input consume / probe) -----
    // Implemented in `ac-binding::contract::CONTRACTS`; the IO-binding
    // facet is active. Cost side remains `OpaqueCost::Assumed` per-token.
    LibraryContract {
        api: "proconio::__acquire_global_stdin_lock",
        library: "proconio",
        version: VersionPin::Crate {
            name: "proconio",
            version: "0.5.0",
        },
        status: ContractStatus::Active,
        mechanism: "ac-binding::contract::CONTRACTS[proconio.stdin.lock]",
        summary: " acquires the global stdin lock handle; O(1), no token consumed",
        provenance: Provenance::CratesIo {
            package: "proconio",
            version: "0.5.0",
        },
    },
    LibraryContract {
        api: "proconio::source::read",
        library: "proconio",
        version: VersionPin::Crate {
            name: "proconio",
            version: "0.5.0",
        },
        status: ContractStatus::Active,
        mechanism: "ac-binding::contract::CONTRACTS[proconio.source.read]",
        summary: "reads one whitespace-delimited token; O(token bytes) buffered",
        provenance: Provenance::CratesIo {
            package: "proconio",
            version: "0.5.0",
        },
    },
    LibraryContract {
        api: "proconio::marker::read",
        library: "proconio",
        version: VersionPin::Crate {
            name: "proconio",
            version: "0.5.0",
        },
        status: ContractStatus::Active,
        mechanism: "ac-binding::contract::CONTRACTS[proconio.marker.read]",
        summary: "reads one token through the marker reader; O(token bytes)",
        provenance: Provenance::CratesIo {
            package: "proconio",
            version: "0.5.0",
        },
    },
    LibraryContract {
        api: "proconio::is_stdin_empty",
        library: "proconio",
        version: VersionPin::Crate {
            name: "proconio",
            version: "0.5.0",
        },
        status: ContractStatus::Active,
        mechanism: "ac-binding::contract::CONTRACTS[proconio.stdin.empty]",
        summary: "probes buffered stdin state; O(1), consumes no token",
        provenance: Provenance::CratesIo {
            package: "proconio",
            version: "0.5.0",
        },
    },
    // ----- itertools 0.14.0 -----
    LibraryContract {
        api: "itertools::Itertools::sorted_by",
        library: "itertools",
        version: VersionPin::Crate {
            name: "itertools",
            version: "0.14.0",
        },
        status: ContractStatus::Planned,
        mechanism: "planned:ac-resource sort cost model + ac-binding materialization check",
        summary: "collects and sorts; O(n log n) comparisons under element Ord + O(n) alloc",
        provenance: Provenance::CratesIo {
            package: "itertools",
            version: "0.14.0",
        },
    },
    LibraryContract {
        api: "itertools::Itertools::collect_vec",
        library: "itertools",
        version: VersionPin::Crate {
            name: "itertools",
            version: "0.14.0",
        },
        status: ContractStatus::Planned,
        mechanism: "planned:ac-resource collect cost model",
        summary: "eager collect into Vec; O(n) moves + O(n) alloc, size hint dependent",
        provenance: Provenance::CratesIo {
            package: "itertools",
            version: "0.14.0",
        },
    },
    // ----- num-traits 0.2.19 / num-integer 0.1.47 -----
    LibraryContract {
        api: "num_traits::sign::abs",
        library: "num_traits",
        version: VersionPin::Crate {
            name: "num_traits",
            version: "0.2.19",
        },
        status: ContractStatus::Planned,
        mechanism: "planned:ac-binding Pure shim (scalar operands)",
        summary: "absolute value; O(1), panics only on MIN (abort-class)",
        provenance: Provenance::CratesIo {
            package: "num-traits",
            version: "0.2.19",
        },
    },
    LibraryContract {
        api: "num_traits::identities::is_zero",
        library: "num_traits",
        version: VersionPin::Crate {
            name: "num_traits",
            version: "0.2.19",
        },
        status: ContractStatus::Planned,
        mechanism: "planned:ac-binding Pure shim (scalar operands)",
        summary: "zero test; O(1), no side effects",
        provenance: Provenance::CratesIo {
            package: "num-traits",
            version: "0.2.19",
        },
    },
    LibraryContract {
        api: "num_integer::gcd",
        library: "num_integer",
        version: VersionPin::Crate {
            name: "num_integer",
            version: "0.1.47",
        },
        status: ContractStatus::Planned,
        mechanism: "planned:ac-resource O(log min(a,b)) cost model",
        summary: "greatest common divisor; O(log min) Euclid steps, O(1) space",
        provenance: Provenance::CratesIo {
            package: "num-integer",
            version: "0.1.47",
        },
    },
    // ----- ac-library-rs 0.2.0 (lib target `ac_library`) -----
    // Observed opaque paths on driver-356: scc::{new,add_edge,scc},
    // segtree::{new,from,get,set,prod,min_left,max_right,all_prod}.
    LibraryContract {
        api: "ac_library::scc::new",
        library: "ac_library",
        version: VersionPin::Crate {
            name: "ac_library",
            version: "0.2.0",
        },
        status: ContractStatus::Planned,
        mechanism: "planned:ac-resource SCC ctor cost model",
        summary: "SCC graph ctor; O(V) space for n vertices",
        provenance: Provenance::CratesIo {
            package: "ac-library-rs",
            version: "0.2.0",
        },
    },
    LibraryContract {
        api: "ac_library::scc::add_edge",
        library: "ac_library",
        version: VersionPin::Crate {
            name: "ac_library",
            version: "0.2.0",
        },
        status: ContractStatus::Planned,
        mechanism: "planned:ac-resource edge-append cost model",
        summary: "appends a directed edge; O(1) amortized",
        provenance: Provenance::CratesIo {
            package: "ac-library-rs",
            version: "0.2.0",
        },
    },
    LibraryContract {
        api: "ac_library::scc::scc",
        library: "ac_library",
        version: VersionPin::Crate {
            name: "ac_library",
            version: "0.2.0",
        },
        status: ContractStatus::Planned,
        mechanism: "planned:ac-resource Tarjan O(V+E) cost model",
        summary: "computes strongly connected components; O(V+E) time, O(V) stack",
        provenance: Provenance::CratesIo {
            package: "ac-library-rs",
            version: "0.2.0",
        },
    },
    LibraryContract {
        api: "ac_library::segtree::new",
        library: "ac_library",
        version: VersionPin::Crate {
            name: "ac_library",
            version: "0.2.0",
        },
        status: ContractStatus::Planned,
        mechanism: "planned:ac-resource segtree ctor cost model",
        summary: "segment tree ctor over n leaves; O(n) build, O(n) space",
        provenance: Provenance::CratesIo {
            package: "ac-library-rs",
            version: "0.2.0",
        },
    },
    LibraryContract {
        api: "ac_library::segtree::from",
        library: "ac_library",
        version: VersionPin::Crate {
            name: "ac_library",
            version: "0.2.0",
        },
        status: ContractStatus::Planned,
        mechanism: "planned:ac-resource segtree from-slice cost model",
        summary: "builds segtree from a slice; O(n) build",
        provenance: Provenance::CratesIo {
            package: "ac-library-rs",
            version: "0.2.0",
        },
    },
    LibraryContract {
        api: "ac_library::segtree::get",
        library: "ac_library",
        version: VersionPin::Crate {
            name: "ac_library",
            version: "0.2.0",
        },
        status: ContractStatus::Planned,
        mechanism: "planned:ac-resource point query O(log n)",
        summary: "point query; O(log n) under monoid op cost",
        provenance: Provenance::CratesIo {
            package: "ac-library-rs",
            version: "0.2.0",
        },
    },
    LibraryContract {
        api: "ac_library::segtree::set",
        library: "ac_library",
        version: VersionPin::Crate {
            name: "ac_library",
            version: "0.2.0",
        },
        status: ContractStatus::Planned,
        mechanism: "planned:ac-resource point update O(log n)",
        summary: "point update; O(log n) under monoid op cost",
        provenance: Provenance::CratesIo {
            package: "ac-library-rs",
            version: "0.2.0",
        },
    },
    LibraryContract {
        api: "ac_library::segtree::prod",
        library: "ac_library",
        version: VersionPin::Crate {
            name: "ac_library",
            version: "0.2.0",
        },
        status: ContractStatus::Planned,
        mechanism: "planned:ac-resource range query O(log n)",
        summary: "range product query; O(log n) under monoid op cost",
        provenance: Provenance::CratesIo {
            package: "ac-library-rs",
            version: "0.2.0",
        },
    },
    LibraryContract {
        api: "ac_library::segtree::min_left",
        library: "ac_library",
        version: VersionPin::Crate {
            name: "ac_library",
            version: "0.2.0",
        },
        status: ContractStatus::Planned,
        mechanism: "planned:ac-resource binary-lifting query O(log n)",
        summary: "leftmost index satisfying predicate; O(log n) under monoid op cost",
        provenance: Provenance::CratesIo {
            package: "ac-library-rs",
            version: "0.2.0",
        },
    },
    LibraryContract {
        api: "ac_library::segtree::max_right",
        library: "ac_library",
        version: VersionPin::Crate {
            name: "ac_library",
            version: "0.2.0",
        },
        status: ContractStatus::Planned,
        mechanism: "planned:ac-resource binary-lifting query O(log n)",
        summary: "rightmost index satisfying predicate; O(log n) under monoid op cost",
        provenance: Provenance::CratesIo {
            package: "ac-library-rs",
            version: "0.2.0",
        },
    },
    LibraryContract {
        api: "ac_library::segtree::all_prod",
        library: "ac_library",
        version: VersionPin::Crate {
            name: "ac_library",
            version: "0.2.0",
        },
        status: ContractStatus::Planned,
        mechanism: "planned:ac-resource whole-range query O(1)",
        summary: "product over all elements; O(1) under stored root",
        provenance: Provenance::CratesIo {
            package: "ac-library-rs",
            version: "0.2.0",
        },
    },
    // ----- mylib (paruma workspace path crate) -----
    // `mylib` is a path dependency inside the analyzed repository; the
    // contract pins the repository revision the corpus was taken at.
    LibraryContract {
        api: "mylib::data_structure::fenwick_tree::FenwickTree",
        library: "mylib",
        version: VersionPin::Unresolved,
        status: ContractStatus::Planned,
        mechanism: "planned:ac-resource Fenwick O(log n) update/query model",
        summary: "Fenwick tree point update / prefix query; O(log n) each",
        provenance: Provenance::SourceRepo {
            repo: "paruma/atcoder_rust",
            revision: "7f9ffd12c53689fab46e0149f0b252f867a04631",
        },
    },
    LibraryContract {
        api: "mylib::graph::tree_diameter::tree_diameter",
        library: "mylib",
        version: VersionPin::Unresolved,
        status: ContractStatus::Planned,
        mechanism: "planned:ac-resource two-DFS O(V) cost model",
        summary: "tree diameter via two DFS traversals; O(V) time, O(V) space",
        provenance: Provenance::SourceRepo {
            repo: "paruma/atcoder_rust",
            revision: "7f9ffd12c53689fab46e0149f0b252f867a04631",
        },
    },
];

/// Look up registry entries for a resolved def path. Returns all matches
/// (api ids are unique today; the slice keeps the API total).
pub fn contracts_for(api: &str) -> impl Iterator<Item = &'static LibraryContract> {
    REGISTRY.iter().filter(move |c| c.api == api)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn api_ids_are_unique() {
        let mut seen = BTreeSet::new();
        for c in REGISTRY {
            assert!(seen.insert(c.api), "duplicate api id: {}", c.api);
        }
    }

    #[test]
    fn every_entry_has_provenance_and_version_policy() {
        for c in REGISTRY {
            // Provenance is always present by construction (enum has no
            // unit "none" variant); assert the meaningful fields.
            match c.provenance {
                Provenance::StdToolchain | Provenance::CratesIo { .. } => {}
                Provenance::SourceRepo { repo, revision } => {
                    assert!(!repo.is_empty() && !revision.is_empty());
                }
            }
            match c.version {
                VersionPin::Toolchain => {
                    assert_eq!(c.library, "std", "toolchain pin is sysroot-only");
                }
                VersionPin::Crate { name, version } => {
                    assert!(!name.is_empty() && !version.is_empty());
                }
                // Unresolved pins may only back Planned entries — an
                // Active contract must name the version it applies to.
                VersionPin::Unresolved => assert_eq!(
                    c.status,
                    ContractStatus::Planned,
                    "{}: Unresolved version cannot back an Active/Retired contract",
                    c.api
                ),
            }
        }
    }

    #[test]
    fn active_entries_name_a_mechanism_planned_entries_do_not_claim_one() {
        for c in REGISTRY {
            match c.status {
                ContractStatus::Active => {
                    assert!(
                        c.mechanism.contains("ac-"),
                        "{}: Active entry must name an implemented mechanism, got {:?}",
                        c.api,
                        c.mechanism
                    );
                }
                ContractStatus::Planned => {
                    assert!(
                        c.mechanism.starts_with("planned:"),
                        "{}: Planned entry must not claim an implemented mechanism, got {:?}",
                        c.api,
                        c.mechanism
                    );
                }
                ContractStatus::Retired => {}
            }
        }
    }

    #[test]
    fn registry_covers_observed_driver_356_opaque_paths() {
        // Spot-check: every non-std opaque path observed on driver-356
        // that belongs to a *library* (not problem-local `d::*` or
        // closure-erased std shims) has a registry entry.
        for api in [
            "ac_library::scc::scc",
            "ac_library::segtree::get",
            "itertools::Itertools::sorted_by",
            "num_traits::sign::abs",
            "num_integer::gcd",
            "proconio::is_stdin_empty",
        ] {
            assert!(
                contracts_for(api).next().is_some(),
                "{api} observed opaque but missing from registry"
            );
        }
    }
}
