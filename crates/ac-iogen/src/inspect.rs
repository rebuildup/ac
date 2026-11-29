//! Spec inspection helpers shared by generation and edit judging.

use ac_spec::{ProblemSpec, Schema};

/// Whether `schema` contains at least one [`Schema::Line`] node, i.e.
/// declares that physical input line boundaries are meaningful.
///
/// This reports the spec's declaration only; it never infers line
/// structure (issue #141 known limit — inference is out of scope).
#[must_use]
pub fn has_line_structure(schema: &Schema) -> bool {
    match schema {
        Schema::Line { .. } => true,
        Schema::Sequence { items, .. } | Schema::Record { fields: items, .. } => {
            items.iter().any(has_line_structure)
        }
        Schema::Repeat { body, .. } | Schema::UntilEof { body, .. } => has_line_structure(body),
        Schema::RepeatUntil {
            body, test_read, ..
        } => has_line_structure(body) || has_line_structure(test_read),
        Schema::Choice { arms, .. } => arms.iter().any(|a| has_line_structure(&a.body)),
        Schema::Scalar { .. } | Schema::Unknown { .. } => false,
    }
}

/// Logical input consumption order of `spec`: symbol display names in
/// the order their reads occur, covering the generatable fragment
/// (`Sequence`/`Record`/`Scalar`/`Repeat`/`Line`).
///
/// Returns `None` when the schema contains a node outside that
/// fragment (`Choice`, `UntilEof`, `RepeatUntil`, `Unknown`), since a
/// partial order would be misleading for edit-boundary checks. A
/// `Repeat` contributes its body's order once; count expressions
/// consume no input.
#[must_use]
pub fn consume_order(spec: &ProblemSpec) -> Option<Vec<String>> {
    let mut out = Vec::new();
    consume_node(&spec.input, spec, &mut out)?;
    Some(out)
}

fn consume_node(schema: &Schema, spec: &ProblemSpec, out: &mut Vec<String>) -> Option<()> {
    match schema {
        Schema::Scalar { symbol, .. } => {
            let display = spec
                .symbols
                .iter()
                .find(|s| &s.id == symbol)
                .map_or_else(|| symbol.clone(), |s| s.display.clone());
            out.push(display);
        }
        Schema::Sequence { items, .. } | Schema::Record { fields: items, .. } => {
            for item in items {
                consume_node(item, spec, out)?;
            }
        }
        Schema::Repeat { body, .. } | Schema::Line { body, .. } => {
            consume_node(body, spec, out)?;
        }
        Schema::UntilEof { .. }
        | Schema::RepeatUntil { .. }
        | Schema::Choice { .. }
        | Schema::Unknown { .. } => {
            return None;
        }
    }
    Some(())
}
