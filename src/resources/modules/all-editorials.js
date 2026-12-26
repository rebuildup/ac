// all-editorials — clean-room reimplementation of the behavior of
// Greasy Fork #416554 "View All Editorials / 解説ぜんぶ見る"
// v1.5.0 (w0mbat; license field verified empty via the Greasy
// Fork API on 2026-12-24). The upstream script declares no license
// on Greasy Fork and is all-rights-reserved, so this file was
// written independently against the documented behavior; no
// upstream source code is included.
//
// On a contest's /editorial index page, lazily expands every linked
// per-problem editorial inline so all public editorials can be read
// on one page. Only links the page itself exposes are fetched
// (same-origin GET); nothing is accessed beyond what the contest
// editorial index already links to.
//
// Rendering:
//  - AtCoder renders editorial math client-side with KaTeX
//    ($$, $, \( \), \[ \] delimiters). This port bundles the same
//    KaTeX release AtCoder serves (vendor/katex/, MIT) plus its
//    auto-render extension, so expanded editorials show real math
//    instead of raw TeX. Code blocks arrive as server-rendered
//    <pre class="prettyprint"><code class="language-…"> and display
//    as formatted code (syntax colors are not applied — recorded
//    difference vs upstream's code-prettify).
//  - Only links shaped exactly /contests/<this-contest>/editorial/<id>
//    on this origin are candidates; anything else (other contests,
//    /login, /register, external hosts) is never fetched. A response
//    that lands on a login/redirect page is discarded, so
//    unpublished or auth-walled editorials never expand.
//  - Fetch/expand happens ONLY on an explicit per-link「解説を表示」
//    click — never on viewport entry, scroll, or page load. The
//    200 ms queue pacing is preserved for rapid successive clicks.
//  - destroy() removes every injected node, clears timers, and
//    invalidates in-flight work via the generation guard.

'use strict';

(function () {
    const ID = 'all-editorials';
    const QUEUE_INTERVAL_MS = 200;

    // Same delimiter set AtCoder's own editorial pages configure.
    const KATEX_OPTIONS = {
        delimiters: [
            { left: '$$', right: '$$', display: true },
            { left: '$', right: '$', display: false },
            { left: '\\(', right: '\\)', display: false },
            { left: '\\[', right: '\\]', display: true },
        ],
        ignoredTags: ['script', 'noscript', 'style', 'textarea', 'code', 'option'],
        ignoredClasses: ['prettyprint', 'source-code-for-copy'],
        throwOnError: false,
    };

    let queueTimer = null;
    let active = false;
    // Bumped on init/destroy; async continuations capture the
    // generation they started in and must not write to the DOM once
    // it changes (OFF -> ON cannot be polluted by stale work).
    let generation = 0;
    const pending = new Map(); // link -> expand button
    const injected = [];
    let styleEl = null;

    function escapeRegExp(s) {
        return s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    }

    function ensureStyle() {
        if (styleEl) return;
        styleEl = document.createElement('style');
        styleEl.textContent =
            'pre code { tab-size: 4; }' +
            'pre.prettyprint { background: #f6f8fa; padding: 0.8em;' +
            ' overflow-x: auto; border-radius: 4px; }' +
            '#main-container > div.row > div:nth-child(2) > ul > li { font-size: larger; }' +
            '.atc-editorial-content { margin-top: 0.3em; font-size: smaller; }' +
            '.atc-editorial-expand { margin-left: 6px; padding: 0 8px;' +
            ' font: 11px/1.6 system-ui, sans-serif; border: 1px solid #d0d7de;' +
            ' border-radius: 10px; background: #f6f8fa; color: #0550ae;' +
            ' cursor: pointer; vertical-align: middle; }' +
            '.atc-editorial-expand:hover { background: #eaeef2; }' +
            '.atc-editorial-expand:disabled { color: #8c959f; cursor: default; }';
        document.head.appendChild(styleEl);
        ensureKatexCss();
    }

    // KaTeX CSS + fonts ship inside the extension; font URLs inside
    // the stylesheet are relative, so they are rewritten to the
    // extension origin (fonts are web_accessible_resources).
    function ensureKatexCss() {
        if (document.getElementById('atc-katex-css')) return;
        const link = document.createElement('link');
        link.id = 'atc-katex-css';
        link.rel = 'stylesheet';
        // Page-context stylesheet loads need web_accessible_resources;
        // the css and its fonts/… files are declared there.
        link.href = chrome.runtime.getURL('vendor/katex/katex.min.css');
        document.head.appendChild(link);
    }

    // NOTE: the stylesheet itself is a web_accessible_resource, so its
    // relative url(fonts/…) references resolve to the bundled font
    // files under vendor/katex/fonts/ on the extension origin.

    // katex.min.js / auto-render.min.js are content-script files, so
    // `katex` and `renderMathInElement` already exist in this isolated
    // world. Guard anyway: a partial load must degrade to raw TeX,
    // never break the expansion.
    function renderMath(root) {
        try {
            if (
                typeof window.renderMathInElement === 'function' &&
                typeof window.katex === 'object' &&
                window.katex
            ) {
                window.renderMathInElement(root, KATEX_OPTIONS);
            }
        } catch (error) {
            console.warn(`[atc-module:${ID}] math render failed`, error);
        }
    }

    function scrape(doc) {
        const body = '#main-container > div.row > div:nth-child(2)';
        return [
            doc.querySelector(`${body} > div:nth-of-type(1)`),
            doc.querySelector(`${body} > div:nth-of-type(2)`),
        ];
    }

    function contestId() {
        const m = /^\/contests\/([^/]+)/.exec(window.location.pathname || '');
        return m ? m[1] : null;
    }

    function editorialPathOk(pathname, id) {
        return (
            typeof pathname === 'string' &&
            new RegExp(`^/contests/${escapeRegExp(id)}/editorial/\\d+/?$`).test(
                pathname
            )
        );
    }

    async function fetchEditorial(link, id) {
        const res = await fetch(link.href, { credentials: 'same-origin' });
        if (!res.ok) throw new Error(`fetch failed: ${res.status}`);
        // Reject login/register/other-contest landings: only the
        // public editorial document for THIS contest on THIS origin
        // may expand. Both origin and path are mandatory checks.
        const finalUrl = new URL(res.url);
        if (
            finalUrl.origin !== window.location.origin ||
            !editorialPathOk(finalUrl.pathname, id)
        ) {
            throw new Error(`editorial fetch landed on ${finalUrl.href}`);
        }
        const [content, history] = scrape(
            new DOMParser().parseFromString(await res.text(), 'text/html')
        );
        if (!content) throw new Error('scraping failed');
        return [content, history];
    }

    function renderEditorial(link, content, history) {
        const div = document.createElement('div');
        div.className = 'atc-editorial-content';
        div.appendChild(document.importNode(content, true));
        if (history) div.appendChild(document.importNode(history, true));
        link.parentNode.appendChild(div);
        injected.push(div);
        renderMath(div);
    }

    async function loadEditorial(link, gen) {
        const id = contestId();
        if (!id) return;
        const [content, history] = await fetchEditorial(link, id);
        if (!active || gen !== generation) return;
        renderEditorial(link, content, history);
    }

    function pumpQueue() {
        queueTimer = null;
        const next = pending.entries().next();
        if (next.done) return;
        const [link, button] = next.value;
        pending.delete(link);
        const gen = generation;
        loadEditorial(link, gen)
            .then(() => {
                if (!active || gen !== generation) return;
                button.disabled = true;
                button.textContent = '展開済み';
            })
            .catch((ex) => {
                console.warn(`[atc-module:${ID}] editorial load failed`, link.href, ex);
                // Explicit-operation contract: a failure restores the
                // control so the user can retry deliberately.
                if (active && gen === generation) {
                    button.disabled = false;
                    button.textContent = '解説を表示（失敗・再試行）';
                }
            })
            .finally(() => {
                if (pending.size > 0 && gen === generation) schedulePump();
            });
    }

    function schedulePump() {
        if (queueTimer === null && pending.size > 0) {
            queueTimer = setTimeout(pumpQueue, QUEUE_INTERVAL_MS);
        }
    }

    // Explicit per-link expand control: the ONLY path that enqueues
    // a fetch. Nothing is requested on load, scroll, or hover.
    function attachExpandControl(link, gen) {
        const button = document.createElement('button');
        button.type = 'button';
        button.className = 'atc-editorial-expand';
        button.textContent = '解説を表示';
        button.addEventListener('click', () => {
            if (!active || gen !== generation || pending.has(link)) return;
            button.disabled = true;
            button.textContent = '読み込み中…';
            pending.set(link, button);
            injected.push(button);
            schedulePump();
        });
        link.insertAdjacentElement('afterend', button);
        injected.push(button);
    }

    atcModules.register(ID, {
        init() {
            active = true;
            generation += 1;
            const path = window.location.pathname || '';
            const id = contestId();
            if (!id || !/^\/contests\/[^/]+\/editorial\/?(\?.*)?$/.test(path)) {
                return;
            }
            ensureStyle();
            // Candidates: same-origin links to THIS contest's public
            // per-problem editorial documents only.
            const re = new RegExp(
                `^/contests/${escapeRegExp(id)}/editorial/\\d+/?$`
            );
            const links = [...document.getElementsByTagName('a')].filter(
                (link) => {
                    if (link.classList.contains('spoiler')) return false;
                    let u;
                    try {
                        u = new URL(link.href);
                    } catch {
                        return false;
                    }
                    if (u.origin !== window.location.origin) return false;
                    return re.test(u.pathname);
                }
            );
            if (links.length === 0) return;
            const gen = generation;
            for (const link of links) attachExpandControl(link, gen);
        },
        destroy() {
            active = false;
            generation += 1;
            if (queueTimer !== null) {
                clearTimeout(queueTimer);
                queueTimer = null;
            }
            pending.clear();
            for (const div of injected.splice(0)) div.remove();
            const css = document.getElementById('atc-katex-css');
            if (css) css.remove();
            if (styleEl) {
                styleEl.remove();
                styleEl = null;
            }
        },
    });
})();
