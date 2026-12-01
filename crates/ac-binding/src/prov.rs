//! Value provenance lattice (design doc §6.2 abstract domain).
//!
//! [`Prov`] answers "where does this value come from?" independently of any
//! problem spec: a value is a constant, derived from a recorded input
//! consumption [`EventId`], derived from other provenances, a merge of
//! alternatives, or unknown. Binding to spec symbols happens later in
//! [`crate::bind`]; this lattice only tracks *that* a value is input-derived
//! and *which* consumption produced it.
//!
//! Soundness rule (§6.3): joins only ever widen. When alternatives cannot be
//! represented within the bound, the result is [`Prov::Unknown`] — never a
//! silently narrowed provenance.

use serde::{Deserialize, Serialize};

/// Identity of a recorded input-consumption event in a [`crate::Trace`].
pub type EventId = u32;

/// Maximum number of alternatives kept in [`Prov::Choice`]. Beyond this the
/// join widens to [`Prov::Unknown`].
pub const MAX_CHOICE_ARMS: usize = 4;

/// Maximum number of inputs kept in [`Prov::Derived`]. Beyond this the join
/// widens to [`Prov::Unknown`].
pub const MAX_DERIVED_INPUTS: usize = 8;

/// Abstract provenance of a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[derive(Default)]
pub enum Prov {
    /// No dependence on program input (constants, computed locals, handles).
    Const,
    /// The value *is* (a projection of) the token/line/byte consumed by the
    /// recorded event — e.g. the `&str` yielded by `SplitWhitespace::next`,
    /// before or after `parse`.
    Input {
        /// The consumption event that produced the underlying input bytes.
        event: EventId,
    },
    /// The value is definitely input-derived but the producing event could
    /// not be resolved (e.g. it flowed through an opaque-but-recognized
    /// reader). Binding may still use it, with reduced confidence.
    InputUnknown,
    /// Bulk physical input held in a buffer (`read_to_string`/`read_to_end`
    /// result). Distinct from [`Prov::Input`]: it is *bytes*, not a logical
    /// token — token consumption happens later through split iterators.
    InputBuffer {
        /// How much input the buffer holds.
        extent: crate::model::BufferExtent,
    },
    /// A deterministic function of other provenances (`a + b`, `parse`,
    /// iterator adapters, aggregate construction). `op` is a stable
    /// producer-chosen tag (contract id or IR op name), not source text.
    Derived {
        /// Operation tag.
        op: String,
        /// Operand provenances.
        inputs: Vec<Prov>,
    },
    /// One of several possible provenances (control-flow merge). Bounded by
    /// [`MAX_CHOICE_ARMS`]; larger merges widen to [`Prov::Unknown`].
    Choice {
        /// Alternative provenances, deduplicated.
        arms: Vec<Prov>,
    },
    /// Provenance cannot be determined — may or may not be input-derived.
    /// The conservative top of the lattice for "do not know".
    #[default]
    Unknown,
}

impl Prov {
    /// The constant provenance.
    #[must_use]
    pub const fn constant() -> Self {
        Self::Const
    }

    /// Provenance of a value produced by consumption `event`.
    #[must_use]
    pub const fn input(event: EventId) -> Self {
        Self::Input { event }
    }

    /// Whether the value is known to depend on program input in any way.
    #[must_use]
    pub fn is_input_dependent(&self) -> bool {
        match self {
            Self::Input { .. } | Self::InputUnknown | Self::InputBuffer { .. } => true,
            Self::Derived { inputs, .. } => inputs.iter().any(Self::is_input_dependent),
            Self::Choice { arms } => arms.iter().any(Self::is_input_dependent),
            Self::Const | Self::Unknown => false,
        }
    }

    /// All [`EventId`]s this provenance transitively depends on.
    #[must_use]
    pub fn events(&self) -> Vec<EventId> {
        let mut out = Vec::new();
        self.collect_events(&mut out);
        out
    }

    fn collect_events(&self, out: &mut Vec<EventId>) {
        match self {
            Self::Input { event } => out.push(*event),
            Self::Derived { inputs, .. } => {
                for input in inputs {
                    input.collect_events(out);
                }
            }
            Self::Choice { arms } => {
                for arm in arms {
                    arm.collect_events(out);
                }
            }
            Self::InputUnknown | Self::InputBuffer { .. } | Self::Const | Self::Unknown => {}
        }
    }

    /// Bounded derived provenance; widens to [`Prov::Unknown`] when the
    /// input count exceeds [`MAX_DERIVED_INPUTS`].
    ///
    /// # Panics
    /// Never in practice: the single-element branch pops after a length
    /// check (`expect("len checked")`).
    #[must_use]
    pub fn derived(op: impl Into<String>, inputs: Vec<Prov>) -> Self {
        let mut inputs = inputs;
        inputs.retain(|p| !matches!(p, Self::Const));
        match inputs.len() {
            0 => return Self::Const,
            // A deterministic function of a single provenance is still
            // that provenance for binding purposes.
            1 => return inputs.pop().expect("len checked"),
            n if n > MAX_DERIVED_INPUTS => return Self::Unknown,
            _ => {}
        }
        Self::Derived {
            op: op.into(),
            inputs,
        }
    }

    /// Join (control-flow merge) of two provenances. Always a widening:
    /// equal values keep their provenance; differing values become a bounded
    /// [`Prov::Choice`], and [`Prov::Unknown`] absorbs everything except an
    /// already-unknown operand.
    #[must_use]
    pub fn join(a: &Self, b: &Self) -> Self {
        if a == b {
            return a.clone();
        }
        // Unknown absorbs: the merged value may be anything.
        if matches!(a, Self::Unknown) || matches!(b, Self::Unknown) {
            return Self::Unknown;
        }
        // Derived with the same op and arity merges pointwise — this keeps
        // e.g. `phi(read(), read())` precise instead of collapsing to a
        // choice of two derived trees.
        if let (
            Self::Derived {
                op: op_a,
                inputs: ia,
            },
            Self::Derived {
                op: op_b,
                inputs: ib,
            },
        ) = (a, b)
        {
            if op_a == op_b && ia.len() == ib.len() {
                let inputs: Vec<Prov> = ia
                    .iter()
                    .zip(ib.iter())
                    .map(|(x, y)| Self::join(x, y))
                    .collect();
                return Self::derived(op_a.clone(), inputs);
            }
        }
        Self::choice(vec![a.clone(), b.clone()])
    }

    /// Build a bounded choice; widens to [`Prov::Unknown`] past
    /// [`MAX_CHOICE_ARMS`] distinct arms.
    ///
    /// # Panics
    /// Never in practice: the single-element branch pops after a length
    /// check (`expect("len checked")`).
    #[must_use]
    pub fn choice(arms: Vec<Prov>) -> Self {
        let mut flat: Vec<Prov> = Vec::new();
        for arm in arms {
            match arm {
                Self::Choice { arms: inner } => {
                    for inner_arm in inner {
                        push_unique(&mut flat, inner_arm);
                    }
                }
                other => push_unique(&mut flat, other),
            }
        }
        match flat.len() {
            0 => Self::Unknown,
            1 => flat.pop().expect("len checked"),
            n if n > MAX_CHOICE_ARMS => Self::Unknown,
            _ => {
                // Canonical arm order so `join` is symmetric.
                flat.sort_by_key(|p| format!("{p:?}"));
                Self::Choice { arms: flat }
            }
        }
    }
}

fn push_unique(arms: &mut Vec<Prov>, arm: Prov) {
    if !arms.contains(&arm) {
        arms.push(arm);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_is_symmetric_and_widening() {
        let a = Prov::input(1);
        let b = Prov::input(2);
        assert_eq!(Prov::join(&a, &b), Prov::join(&b, &a));
        assert!(matches!(Prov::join(&a, &b), Prov::Choice { .. }));
        assert_eq!(Prov::join(&Prov::Unknown, &a), Prov::Unknown);
        assert_eq!(Prov::join(&a, &a), a);
    }

    #[test]
    fn choice_widens_past_bound() {
        let arms: Vec<Prov> = (0..10).map(Prov::input).collect();
        assert_eq!(Prov::choice(arms), Prov::Unknown);
    }

    #[test]
    fn derived_drops_const_inputs() {
        assert_eq!(
            Prov::derived("add", vec![Prov::Const, Prov::input(3)]),
            Prov::input(3)
        );
        assert_eq!(Prov::derived("add", vec![Prov::Const]), Prov::Const);
    }
}
