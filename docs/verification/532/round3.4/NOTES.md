# Round 3.4 evidence — humanized spec names and digest noise

Deployed binary: `cb5cf18` (merge of PR #553) at
`/Users/rebui/ac-work/cp/.tools/bin/ac`, project `/Users/rebui/ac-work/cp`,
daemon pid 5345. Captured with `.tmp/ptyshot.py` (truecolor pyte render).

## What changed vs round 3.3

- `VarRef::display()` renders subscript indices bare: `A_i`, `A_1`
  instead of canonical `var:A_var:i` / `int:1` keys. Composite index
  expressions keep `key()`.
- `humanize_var_name()` normalizes legacy cached spec names so old
  analyses display cleanly without re-analysis.
- Global predicates omit `args=0`.
- `== input ==` / `== input schema ==` headings are skipped when the
  cached spec has no `input` object.
- `analysis_digest_lines` uses `compact_error()`: first line, ≤56
  chars, word-boundary cut with `…`.
- Submissions table Verdict column shows `—` when `row.verdict` is
  `None` instead of echoing the row state.

## Captures

| File | Route | State | Shows |
| --- | --- | --- | --- |
| `wa-c-80x24` | `ac / abc487 / C` | WA + analysis blocked | `1 <= A_i <= 1000000`, `1 <= j <= 1000000`, `all_inputs_integer` (no `args=0`), compact Charon error line |
| `wa-a-80x24` | `ac / abc426 / A` | WA + analysis blocked | compact error, `== input ==` record schema retained where input exists |
| `wa-c-50x18` | `ac / abc487 / C` | WA, degraded band | section bars + summaries + first rows at 50 cols |
| `pass-localcheck-80x24` | `ac / Work unit / LOCAL-CHECK` | PASS | `1 cases · 1 pass`, `submit n/a` — unaffected path sanity check |

CE and running states were captured in rounds 3.1b/3.2; this round only
touches digest/submission text rendering, covered by unit tests
(`humanize_var_name_strips_legacy_typed_markers`,
`bound_rows_humanize_legacy_index_names`,
`global_predicate_omits_empty_args`,
`spec_digest_skips_input_heading_without_schema`).
