# Third-party licenses

The browser extension (`src/resources/`) ports functionality from
Greasy Fork userscripts listed in the Issue #37 migration table.
Each module records its upstream source (Greasy Fork ID, author,
version, license) in its header comment.

The canonical license notice that ships inside the exported
extension is `src/resources/THIRD_PARTY_LICENSES.txt` (referenced
from `options.html` and exported by `atc extension export`, so it
is also embedded in the `atc` binary via `include_str!`). This
document summarizes the same inventory for review.

## MIT License ports

| Module | Upstream | Author | Version |
|---|---|---|---|
| `modules/ac-predictor.js` | Greasy Fork #369954 (+ #386999 minimal mode) | keymoon | 2.0.12 |
| `modules/result-notifier.js` | Greasy Fork #371225 | satanic0258 | 1.0.6 |
| `modules/performance-colorizer.js` | Greasy Fork #371693 | satanic0258 | 1.0.5 |
| `modules/difficulty-display.js` | Greasy Fork #397185 | hotarunw | 2.1.0 |
| `main/perf-graph.js` | Greasy Fork #586685 | kirameku | 1.1.13 |

Copyright holders for the MIT text: keymoon, satanic0258, hotarunw,
kirameku. The full license text is in `THIRD_PARTY_LICENSES.txt`.

Note on `difficulty-display`: the upstream `@require` dependency
atcoder-problems-api (Greasy Fork #437862) declares no license.
Only its public API endpoints (kenkoooo.com) are used; no code from
that dependency is included.

## Bundled renderer

| Asset | Source | License |
|---|---|---|
| `vendor/katex/katex.min.js`, `auto-render.min.js`, `katex.min.css`, `fonts/*.woff2` | KaTeX (katex.org) — the same release files AtCoder serves from `img.atcoder.jp` for its own editorial pages | MIT, Copyright (c) 2013-2020 Khan Academy and other contributors |

Used by `modules/all-editorials.js` to render editorial math
client-side; no remote script loading.

## CC0-1.0 ports

| Module | Upstream | Author | Version |
|---|---|---|---|
| `modules/dropdown-tasks.js` | Greasy Fork #529085 | magurofly | 2026-07-04 |
| `modules/user-colorizer.js` | Greasy Fork #397710 | morio_prog | 1.3 |
| `main/standings-analysis.js` | Greasy Fork #398439 | RTnF | 0.2.1 |

Dedicated to the public domain under
[CC0-1.0](https://creativecommons.org/publicdomain/zero/1.0/).

## No declared upstream license (clean-room reimplementation)

Greasy Fork shows no license for these scripts, so they are
all-rights-reserved and must not be copied. The modules were
written independently against the documented user-visible
behavior; no upstream source code is included.

| Module | Upstream | Author |
|---|---|---|
| `modules/all-open.js` | Greasy Fork #387471 | hotman |
| `modules/language-buttons.js` | Greasy Fork #421663 | magurofly |
| `modules/all-editorials.js` | Greasy Fork #416554 | w0ombat |
