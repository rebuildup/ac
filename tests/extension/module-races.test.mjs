// Deterministic race contract tests for extension modules (#835
// re-audit): an async operation started under one module generation
// must not produce side effects after destroy/re-init. Loads the real
// module files into a vm with minimal DOM/fetch/observer fakes and
// drives init/destroy/click by hand — no browser required.

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import vm from 'node:vm';

const RESOURCES = path.resolve(
    path.dirname(fileURLToPath(import.meta.url)),
    '../../src/resources'
);
const load = (name) => readFileSync(path.join(RESOURCES, name), 'utf8');

function deferred() {
    let resolve;
    let reject;
    const promise = new Promise((res, rej) => {
        resolve = res;
        reject = rej;
    });
    return { promise, resolve, reject };
}

function fakeClassList() {
    const set = new Set();
    return {
        add: (c) => set.add(c),
        remove: (c) => set.delete(c),
        contains: (c) => set.has(c),
        _set: set,
    };
}

function fakeElement(tag) {
    return {
        tag,
        children: [],
        style: {},
        classList: fakeClassList(),
        textContent: '',
        href: '',
        id: '',
        className: '',
        parentNode: null,
        listeners: {},
        appendChild(child) {
            this.children.push(child);
            child.parentNode = this;
            return child;
        },
        insertBefore(child, _ref) {
            this.children.push(child);
            child.parentNode = this;
            return child;
        },
        insertAdjacentElement(_where, child) {
            if (this.parentNode) {
                this.parentNode.children.push(child);
                child.parentNode = this.parentNode;
            }
            return child;
        },
        remove() {
            if (this.parentNode) {
                const i = this.parentNode.children.indexOf(this);
                if (i >= 0) this.parentNode.children.splice(i, 1);
                this.parentNode = null;
            }
        },
        addEventListener(type, fn) {
            this.listeners[type] = fn;
        },
    };
}

function loadModule(file, sandbox) {
    const ctx = vm.createContext(sandbox);
    let registered = null;
    sandbox.atcModules = {
        register(id, def) {
            registered = { id, ...def };
        },
    };
    vm.runInContext(load(file), ctx, { filename: file });
    assert.ok(registered, `${file} must register a module`);
    return registered;
}

const TASK_HTML = `
<html><body>
<a href="/contests/abc350/tasks/abc350_a">A</a>
<a href="/contests/abc350/tasks/abc350_b">B</a>
<a href="/contests/abc350/tasks/abc350_c">C</a>
</body></html>`;

function tasksResponse() {
    return {
        ok: true,
        url: 'https://atcoder.jp/contests/abc350/tasks',
        text: async () => TASK_HTML,
    };
}

// --- problem-nav -----------------------------------------------------
//
// The merged module fetches the tasks document once at init (dropdown
// items + the list-open action share it). The stale-generation
// contract: a fetch started under a destroyed generation must not
// populate the new generation's menu.

const TASK_ROWS = [
    { num: 'A', name: 'Problem A', label: 'abc350_a' },
    { num: 'B', name: 'Problem B', label: 'abc350_b' },
    { num: 'C', name: 'Problem C', label: 'abc350_c' },
];

let CONNECTED_ROOT = null;

function navElement(tag) {
    const el = fakeElement(tag);
    Object.defineProperty(el, 'isConnected', {
        get() {
            let n = this;
            while (n.parentNode) n = n.parentNode;
            return CONNECTED_ROOT !== null && n === CONNECTED_ROOT;
        },
    });
    el.getBoundingClientRect = () => ({ top: 0, height: 40 });
    el.scrollIntoView = () => {};
    el._qs = {};
    el.querySelector = (sel) => el._qs[sel] || null;
    el.querySelectorAll = () => [];
    return el;
}

function makeProblemNavDom() {
    CONNECTED_ROOT = {};
    const root = navElement('html');
    root.parentNode = CONNECTED_ROOT;

    const tabLink = navElement('a');
    tabLink.href = 'https://atcoder.jp/contests/abc350/tasks';
    const tasksTab = navElement('li');
    tasksTab._qs = { a: tabLink };
    tasksTab.appendChild(tabLink);
    const otherLi = navElement('li');
    const list = navElement('ul');
    list.appendChild(otherLi);
    list.appendChild(tasksTab);
    list.appendChild(navElement('li'));
    const navTabs = navElement('div');
    navTabs.id = 'contest-nav-tabs';
    navTabs._qs = { 'ul > li:nth-child(2)': tasksTab };
    navTabs.appendChild(list);
    root.appendChild(navTabs);

    // Parsed tasks document: rows drive the dropdown items; the
    // a[href] set drives the list-open URL validation.
    const rows = TASK_ROWS.map((t) => {
        const anchor = {
            href: `https://atcoder.jp/contests/abc350/tasks/${t.label}`,
        };
        return {
            cells: [
                {
                    textContent: t.num,
                    querySelector: () => anchor,
                },
                { textContent: t.name },
            ],
        };
    });
    const linkAnchors = TASK_ROWS.map((t) => ({
        getAttribute: () => `/contests/abc350/tasks/${t.label}`,
    }));
    const doc = {
        querySelectorAll: (sel) =>
            sel === 'a[href]' ? linkAnchors : rows,
    };
    return { root, navTabs, tasksTab, tabLink, doc };
}

function problemNavSandbox(dom, fetchImpl, sends) {
    const adopted = [];
    const sandbox = {
        console,
        URL,
        setTimeout,
        clearTimeout,
        CSSStyleSheet: class {
            replaceSync() {}
        },
        DOMParser: class {
            parseFromString() {
                return dom.doc;
            }
        },
        window: {},
        document: {
            adoptedStyleSheets: adopted,
            getElementById: (id) =>
                id === 'contest-nav-tabs' ? dom.navTabs : null,
            createElement: (tag) => navElement(tag),
        },
        fetch: fetchImpl,
        chrome: {
            runtime: {
                sendMessage: async (msg) => {
                    sends.push(msg);
                    return { opened: msg.urls.length };
                },
            },
        },
    };
    sandbox.window = sandbox;
    sandbox.window.location = {
        pathname: '/contests/abc350',
        origin: 'https://atcoder.jp',
        href: 'https://atcoder.jp/contests/abc350',
    };
    return sandbox;
}

test('problem-nav: stale init fetch cannot populate the new menu', async () => {
    const dom = makeProblemNavDom();
    const sends = [];
    const held = deferred();
    let fetchCount = 0;
    const sandbox = problemNavSandbox(dom, () => {
        fetchCount += 1;
        return fetchCount === 1 ? held.promise : Promise.resolve(tasksResponse());
    }, sends);
    const mod = loadModule('modules/problem-nav.js', sandbox);

    mod.init({ settings: { mode: 'list-open' } });
    const staleMenu = dom.tasksTab.children.find(
        (c) => c.className === 'dropdown-menu'
    );
    assert.ok(staleMenu, 'init must append the dropdown menu');

    // OFF then ON while the first fetch is still pending.
    mod.destroy();
    mod.init({ settings: { mode: 'list-open' } });
    const liveMenu = dom.tasksTab.children.find(
        (c) => c.className === 'dropdown-menu' && c !== staleMenu
    );
    assert.ok(liveMenu, 're-init must build a new menu element');
    assert.equal(staleMenu.isConnected, false, 'destroy must disconnect the old menu');

    // Release the stale fetch; its continuation must bail on
    // !menu.isConnected and leave the live menu alone.
    held.resolve(tasksResponse());
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(staleMenu.children.length, 0, 'stale fetch must not fill the old menu');
    assert.equal(
        liveMenu.children.filter((li) => li.className !== 'atc-pn-openall').length,
        TASK_ROWS.length,
        'live menu lists every task'
    );

    // The list-open item performs the explicit multi-tab open.
    const openLi = liveMenu.children.find(
        (li) => li.className === 'atc-pn-openall'
    );
    assert.ok(openLi, 'list-open mode adds the open-all item');
    const openLink = openLi.children[0];
    openLink.listeners.click({ preventDefault() {} });
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(sends.length, 1);
    assert.equal(sends[0].type, 'atc-open-tabs');
    assert.equal(sends[0].urls.length, TASK_ROWS.length);
    assert.match(openLink.textContent, /3件オープン済み/);
});

test('problem-nav: list mode omits the open-all item', async () => {
    const dom = makeProblemNavDom();
    const sends = [];
    const sandbox = problemNavSandbox(dom, async () => tasksResponse(), sends);
    const mod = loadModule('modules/problem-nav.js', sandbox);

    mod.init({ settings: { mode: 'list' } });
    await new Promise((r) => setTimeout(r, 20));
    const menu = dom.tasksTab.children.find(
        (c) => c.className === 'dropdown-menu'
    );
    assert.ok(menu);
    assert.equal(menu.children.length, TASK_ROWS.length);
    assert.ok(
        !menu.children.some((li) => li.className === 'atc-pn-openall'),
        'list mode must not offer bulk open'
    );
});

// --- all-editorials ---------------------------------------------------
//
// Explicit-operation contract (#859): no fetch may happen on init,
// scroll, or hover — only a per-link「解説を表示」click enqueues one.
// A fetch started under a destroyed generation must not render into
// the new generation's DOM.

function editorialLink() {
    const a = fakeElement('a');
    a.href = 'https://atcoder.jp/contests/abc350/editorial/1';
    a.classList = fakeClassList();
    a.classList.contains = () => false;
    const li = fakeElement('li');
    li.appendChild(a);
    return { link: a, li };
}

function editorialSandbox(link, fetchImpl) {
    const head = fakeElement('head');
    const document = {
        head,
        getElementById: () => null,
        getElementsByTagName: (tag) => (tag === 'a' ? [link] : []),
        createElement: (tag) => fakeElement(tag),
        importNode: (node) => node,
        querySelector: () => null,
    };
    const sandbox = {
        console,
        URL,
        setTimeout,
        clearTimeout,
        DOMParser: class {
            parseFromString() {
                return {
                    querySelector: () => fakeElement('div'),
                };
            }
        },
        window: {},
        document,
        chrome: { runtime: { getURL: (p) => `chrome-extension://x/${p}` } },
        renderMathInElement: () => {},
        katex: {},
        fetch: fetchImpl,
    };
    sandbox.window = sandbox;
    sandbox.window.location = {
        pathname: '/contests/abc350/editorial',
        origin: 'https://atcoder.jp',
        href: 'https://atcoder.jp/contests/abc350/editorial',
    };
    return sandbox;
}

function editorialResponse() {
    return {
        ok: true,
        url: 'https://atcoder.jp/contests/abc350/editorial/1',
        text: async () => '<html></html>',
    };
}

const sleep20 = () => new Promise((r) => setTimeout(r, 20));
const sleep300 = () => new Promise((r) => setTimeout(r, 300));

test('all-editorials: init performs no fetch; click drives the queue', async () => {
    const { link, li } = editorialLink();
    let fetches = 0;
    const sandbox = editorialSandbox(link, async () => {
        fetches += 1;
        return editorialResponse();
    });
    const mod = loadModule('modules/all-editorials.js', sandbox);

    mod.init();
    await sleep20();
    assert.equal(fetches, 0, 'init must not fetch any editorial');

    const button = li.children.find(
        (c) => c.className === 'atc-editorial-expand'
    );
    assert.ok(button, 'init attaches an explicit expand control');
    assert.equal(button.textContent, '解説を表示');

    button.listeners.click();
    await sleep300(); // QUEUE_INTERVAL_MS = 200 pacing
    assert.equal(fetches, 1, 'click enqueues exactly one fetch');
    await sleep20();
    assert.equal(button.textContent, '展開済み');
    assert.ok(
        li.children.some((c) => c.className === 'atc-editorial-content'),
        'successful fetch renders the editorial inline'
    );
});

test('all-editorials: fetch failure restores the retry control', async () => {
    const { link, li } = editorialLink();
    const sandbox = editorialSandbox(link, async () => {
        throw new Error('network down');
    });
    const mod = loadModule('modules/all-editorials.js', sandbox);

    mod.init();
    const button = li.children.find(
        (c) => c.className === 'atc-editorial-expand'
    );
    button.listeners.click();
    await sleep300();
    await sleep20();
    assert.equal(button.disabled, false, 'failure re-enables the control');
    assert.equal(button.textContent, '解説を表示（失敗・再試行）');
    assert.ok(
        !li.children.some((c) => c.className === 'atc-editorial-content'),
        'failed fetch renders nothing'
    );
});

test('all-editorials: stale generation cannot render after re-init', async () => {
    const { link, li } = editorialLink();
    const held = deferred();
    const sandbox = editorialSandbox(link, () => held.promise);
    const mod = loadModule('modules/all-editorials.js', sandbox);

    mod.init();
    const staleButton = li.children.find(
        (c) => c.className === 'atc-editorial-expand'
    );
    staleButton.listeners.click();
    await sleep300(); // pump starts the held fetch

    mod.destroy();
    mod.init();
    const liveButton = li.children.find(
        (c) => c.className === 'atc-editorial-expand' && c !== staleButton
    );
    assert.ok(liveButton, 're-init attaches a fresh control');

    held.resolve(editorialResponse());
    await sleep20();
    assert.ok(
        !li.children.some((c) => c.className === 'atc-editorial-content'),
        'stale fetch must not render into the live generation'
    );
    assert.notEqual(staleButton.textContent, '展開済み');
});

// --- result-notifier cross-tab verdict dedupe (#859) -----------------
//
// The shared localStorage ledger keyed by (contest, submission id,
// verdict) — the same identity `.atc/results/` records — must let
// exactly one of several same-origin tabs toast a WJ->final
// transition. Two module instances in separate vm contexts share one
// localStorage object, standing in for two browser tabs.

function fakeStorage() {
    const map = new Map();
    return {
        getItem: (k) => (map.has(k) ? map.get(k) : null),
        setItem: (k, v) => map.set(k, String(v)),
        removeItem: (k) => map.delete(k),
        _map: map,
    };
}

function resultNotifierSandbox(storage) {
    const timers = [];
    const body = fakeElement('body');
    const head = fakeElement('head');
    const row = {
        querySelector: (sel) =>
            sel === '.label' ? { textContent: 'WJ' } : null,
        querySelectorAll: (sel) =>
            sel.includes('/submissions/')
                ? [{ getAttribute: () => '/contests/abc350/submissions/123' }]
                : [],
    };
    const document = {
        readyState: 'complete',
        hasFocus: () => true,
        head,
        body,
        documentElement: fakeElement('html'),
        createElement: (tag) => fakeElement(tag),
        querySelectorAll: (sel) =>
            sel.includes('table-responsive') ? [row] : [],
    };
    const sandbox = {
        console,
        document,
        localStorage: storage,
        DOMParser: class {
            parseFromString(html) {
                if (html.includes('<span>')) {
                    return {
                        querySelector: (sel) =>
                            sel === 'span' ? { textContent: 'AC' } : null,
                        body: {
                            children: [
                                {},
                                { textContent: '12 ms' },
                                { textContent: '3.1 MB' },
                            ],
                        },
                    };
                }
                return {
                    querySelector: (sel) =>
                        sel === 'table td:nth-child(2)'
                            ? { querySelector: () => fakeElement('a') }
                            : null,
                };
            }
        },
        fetch: async (url) => {
            if (url.includes('status/json')) {
                return {
                    ok: true,
                    json: async () => ({
                        Result: { 123: { Html: '<span>AC</span>' } },
                    }),
                };
            }
            return { ok: true, text: async () => '<html>problem</html>' };
        },
        setTimeout: (fn) => {
            timers.push(fn);
            return timers.length;
        },
        clearTimeout: () => {},
        setInterval: () => 0,
        clearInterval: () => {},
        Promise,
        JSON,
        Date,
        Number,
        RegExp,
        Set,
        Map,
        Object,
        Array,
        String,
        Error,
        isNaN,
        parseInt,
        parseFloat,
    };
    sandbox.window = sandbox;
    sandbox.window.location = {
        href: 'https://atcoder.jp/contests/abc350/submissions/me',
    };
    sandbox.addEventListener = () => {};
    sandbox.removeEventListener = () => {};
    return { sandbox, timers, body };
}

function notificationCount(body) {
    const container = body.children.find(
        (c) => c.id === 'atc-result-notifier-container'
    );
    if (!container) return 0;
    return container.children.filter(
        (c) => c.className === 'atc-result-notification'
    ).length;
}

test('result-notifier: shared verdict ledger dedupes across tabs', async () => {
    const storage = fakeStorage();
    const tab1 = resultNotifierSandbox(storage);
    const mod1 = loadModule('modules/result-notifier.js', tab1.sandbox);
    mod1.init();
    await tab1.timers.shift()(); // first poll: WJ -> AC

    assert.equal(notificationCount(tab1.body), 1, 'first tab toasts once');
    const ledger = JSON.parse(storage.getItem('atc.result-notifier-notified'));
    assert.ok(ledger['abc350:123:AC'], 'ledger claims the verdict identity');

    // Second tab on the same origin re-collects the same WJ row and
    // polls the same finalized verdict.
    const tab2 = resultNotifierSandbox(storage);
    const mod2 = loadModule('modules/result-notifier.js', tab2.sandbox);
    mod2.init();
    await tab2.timers.shift()();

    assert.equal(
        notificationCount(tab2.body),
        0,
        'second tab must not re-toast a claimed verdict'
    );
});
