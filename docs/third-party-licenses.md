# Third-party licenses

The browser extension (`src/resources/`) ports functionality from
Greasy Fork userscripts listed in the Issue #37 migration table. Each
ported file records its upstream source (Greasy Fork ID, author,
version, license) in its header comment. This document collects the
license texts that apply to the ported code.

## MIT License ports

The following ports are derivative works of MIT-licensed upstream
scripts. The MIT License text below applies to each, with the
copyright holder being the upstream author noted per entry.

| Module | Upstream | Author | Version |
|---|---|---|---|
| `modules/ac-predictor.js` | Greasy Fork #369954 (+ #386999 minimal mode) | keymoon | 2.0.12 |
| `modules/result-notifier.js` | Greasy Fork #371225 | satanic0258 | 1.0.6 |
| `modules/performance-colorizer.js` | Greasy Fork #371693 | satanic0258 | 1.0.5 |
| `modules/difficulty-display.js` | Greasy Fork #397185 (+ runtime dep #437862 atcoder-problems-api) | hotarunw | 2.1.0 |
| `main/perf-graph.js` | Greasy Fork #586685 | kirameku | 1.1.13 |

```
MIT License

Copyright (c) <upstream author listed above>

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## CC0-1.0 ports

| Module | Upstream | Author | Version |
|---|---|---|---|
| `modules/dropdown-tasks.js` | Greasy Fork #529085 | magurofly | 2026-07-04 |
| `modules/user-colorizer.js` | Greasy Fork #397710 | morio_prog | 1.3 |
| `main/standings-analysis.js` | Greasy Fork #398439 | RTnF | 0.2.1 |

Dedicated to the public domain under
[CC0-1.0](https://creativecommons.org/publicdomain/zero/1.0/).

## No explicit upstream license (clean-room reimplementation)

These upstream scripts declare no license on Greasy Fork. The ports are
clean-room-style reimplementations of the documented behavior rather than
verbatim copies; upstream source was used only to confirm observable
behavior.

| Module | Upstream | Author |
|---|---|---|
| `modules/all-open.js` | Greasy Fork #387471 | hotman |
| `modules/language-buttons.js` | Greasy Fork #421663 | magurofly |
| `modules/all-editorials.js` | Greasy Fork #416554 | w0mbat |
