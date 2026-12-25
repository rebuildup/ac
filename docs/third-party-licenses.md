# Third-party licenses

The browser extension (`src/resources/`) ports functionality from
Greasy Fork userscripts listed in the Issue #37 migration table.
Each module records its upstream source (Greasy Fork ID, author,
version, license) in its header comment.

The canonical license notice that ships inside the exported
extension is `src/resources/THIRD_PARTY_LICENSES.txt` (referenced
from `pages/options.html` and exported by `atc extension`, so it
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
| `modules/problem-nav.js` | Greasy Fork #529085 | magurofly | 2026-07-04 |
| `modules/user-colorizer.js` | Greasy Fork #397710 | morio_prog | 1.3 |
| `main/standings-analysis.js` | Greasy Fork #398439 | RTnF | 0.2.1 |

Dedicated to the public domain under
[CC0-1.0](https://creativecommons.org/publicdomain/zero/1.0/).

## No declared upstream license (clean-room reimplementation)

Greasy Fork's API reports `license: null` for these scripts, so
they are all-rights-reserved and must not be copied. Verified
against the Greasy Fork API and `update.greasyfork.org` sources on
2026-12-24; the versions below are the ones compared.

The modules were written independently against the observed
user-visible behavior only; no upstream source code is included.
Concrete differences from each upstream version:

| Module | Upstream (version checked) | Author | Basis / differences |
|---|---|---|---|
| `modules/problem-nav.js` | GF #387471 `atcoder_all_open` v1.0.9 | hotman | Upstream hops through an `?all_open=yes` intermediate page and reads the first `.table-striped` table; this port fetches the official `/contests/<id>/tasks` document once at init, keeps only strict same-origin `/contests/<id>/tasks/<label>` links (max 20, sender's own contest only, enforced again in the service worker), and creates the tabs via `chrome.tabs.create`. The bulk-open action lives inside the same dropdown as the task list (#859 merge of the former `all-open` module). |
| `modules/language-buttons.js` | GF #421663 `AtCoderLanguageButtons` v0.3.0 | magurofly | Upstream is jQuery + `GM_getValue`/`GM_setValue` + bootstrap.js modal; this port is vanilla DOM, `chrome.storage.local`, and a hand-built modal. |
| `modules/all-editorials.js` | GF #416554 `View All Editorials` v1.5.0 | w0mbat | Upstream lazy-loads KaTeX, code-prettify and jquery.timeago from CDNs; remote script loading is not permitted here, so the same KaTeX release AtCoder itself serves is bundled instead (see Bundled renderer above) and math renders for real. code-prettify and timeago remain absent: code blocks display formatted but without syntax colors, and timestamps stay absolute (recorded functional differences). Queue pacing (200 ms) and IntersectionObserver lazy expansion are behavioral spec only. |
