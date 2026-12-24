// all-editorials — clean-room reimplementation of the behavior of
// Greasy Fork #416554 "View All Editorials / 解説ぜんぶ見る"
// v1.5.0 (w0mbat; license field verified empty via the Greasy
// Fork API on 2026-12-24). The upstream script declares no license
// on Greasy Fork and is all-rights-reserved, so this file was written
// independently against the documented behavior; no upstream
// source code is included.
//
// On a contest's /editorial index page, lazily expands every linked
// per-problem editorial inline so all public editorials can be read
// on one page. Only links the page itself exposes are fetched
// (same-origin GET); nothing is accessed beyond what the contest
// editorial index already links to.
//
// Port notes:
//  - upstream pulled KaTeX, code-prettify and jquery.timeago from
//    CDNs at runtime; remote script loading is not allowed in this
//    extension, so math stays as raw TeX source and code blocks are
//    not syntax-highlighted (recorded difference vs upstream).
//    Timestamps keep their server-rendered text.
//  - IntersectionObserver + 200 ms queue pacing preserved.
//  - destroy() removes every injected node and disconnects the
//    observer.

'use strict';

(function () {
    const ID = 'all-editorials';
    const QUEUE_INTERVAL_MS = 200;

    let observer = null;
    let queueTimer = null;
    let active = false;
    // Incremented on every init/destroy so an in-flight fetch from a
    // previous generation can never render into the new one.
    let generation = 0;
    const pending = new Set();
    const injected = [];
    let styleEl = null;

    function ensureStyle() {
        if (styleEl) return;
        styleEl = document.createElement('style');
        styleEl.textContent =
            'pre code { tab-size: 4; }' +
            '#main-container > div.row > div:nth-child(2) > ul > li { font-size: larger; }' +
            '.atc-editorial-content { margin-top: 0.3em; font-size: smaller; }';
        document.head.appendChild(styleEl);
    }

    function scrape(doc) {
        const body = '#main-container > div.row > div:nth-child(2)';
        return [
            doc.querySelector(`${body} > div:nth-of-type(1)`),
            doc.querySelector(`${body} > div:nth-of-type(2)`),
        ];
    }

    async function fetchEditorial(link) {
        const res = await fetch(link.href, { credentials: 'same-origin' });
        if (!res.ok) throw new Error(`fetch failed: ${res.status}`);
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
    }

    async function loadEditorial(link, gen) {
        const [content, history] = await fetchEditorial(link);
        if (!active || gen !== generation) return;
        renderEditorial(link, content, history);
    }

    function pumpQueue() {
        queueTimer = null;
        const next = pending.values().next();
        if (next.done) return;
        const link = next.value;
        pending.delete(link);
        const gen = generation;
        loadEditorial(link, gen)
            .catch((ex) =>
                console.warn(`[atc-module:${ID}] editorial load failed`, link.href, ex)
            )
            .finally(() => {
                if (observer) observer.unobserve(link);
                if (pending.size > 0) schedulePump();
            });
    }

    function schedulePump() {
        if (queueTimer === null && pending.size > 0) {
            queueTimer = setTimeout(pumpQueue, QUEUE_INTERVAL_MS);
        }
    }

    function onIntersect(entries) {
        for (const entry of entries) {
            if (entry.isIntersecting) {
                pending.add(entry.target);
                schedulePump();
            } else {
                pending.delete(entry.target);
            }
        }
    }

    atcModules.register(ID, {
        init() {
            active = true;
            generation += 1;
            const path = window.location.pathname || '';
            if (!/^\/contests\/[^/]+\/editorial\/?(\?.*)?$/.test(path)) return;
            ensureStyle();
            const links = [...document.getElementsByTagName('a')].filter(
                (link) =>
                    /\/contests\/.+\/editorial\//.test(link.href) &&
                    !link.classList.contains('spoiler')
            );
            if (links.length === 0) return;
            observer = new IntersectionObserver(onIntersect);
            for (const link of links) observer.observe(link);
        },
        destroy() {
            active = false;
            generation += 1;
            if (observer) {
                observer.disconnect();
                observer = null;
            }
            if (queueTimer !== null) {
                clearTimeout(queueTimer);
                queueTimer = null;
            }
            pending.clear();
            for (const div of injected.splice(0)) div.remove();
            if (styleEl) {
                styleEl.remove();
                styleEl = null;
            }
        },
    });
})();
