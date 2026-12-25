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

class FakeObserver {
    static instances = [];
    constructor(callback) {
        this.callback = callback;
        this.observed = [];
        this.unobserved = [];
        this.disconnected = false;
        FakeObserver.instances.push(this);
    }
    observe(el) {
        this.observed.push(el);
    }
    unobserve(el) {
        this.unobserved.push(el);
    }
    disconnect() {
        this.disconnected = true;
    }
    fire(entries) {
        this.callback(entries);
    }
}

function editorialLink() {
    const a = fakeElement('a');
    a.href = 'https://atcoder.jp/contests/abc350/editorial/1';
    a.classList = fakeClassList();
    a.classList.contains = () => false;
    return a;
}

test('all-editorials: stale pump unobserves only its own observer', async () => {
    FakeObserver.instances = [];
    const link = editorialLink();
    const held = deferred();
    const sandbox = {
        console,
        URL,
        setTimeout,
        clearTimeout,
        window: {},
        document: {
            head: fakeElement('head'),
            getElementById: () => null,
            getElementsByTagName: (tag) => (tag === 'a' ? [link] : []),
            createElement: (tag) => fakeElement(tag),
            querySelector: () => null,
        },
        IntersectionObserver: FakeObserver,
        chrome: { runtime: { getURL: (p) => `chrome-extension://x/${p}` } },
        fetch: () => held.promise,
    };
    sandbox.window = sandbox;
    sandbox.window.location = {
        pathname: '/contests/abc350/editorial',
        origin: 'https://atcoder.jp',
        href: 'https://atcoder.jp/contests/abc350/editorial',
    };
    const mod = loadModule('modules/all-editorials.js', sandbox);

    mod.init();
    const obs1 = FakeObserver.instances[0];
    assert.ok(obs1, 'init must create an observer');
    assert.deepEqual(obs1.observed, [link]);

    // Drive the link into the queue; the pump starts a held fetch.
    obs1.fire([{ isIntersecting: true, target: link }]);
    await new Promise((r) => setTimeout(r, 400)); // QUEUE_INTERVAL_MS = 200

    // OFF then ON: observer2 replaces observer1.
    mod.destroy();
    mod.init();
    const obs2 = FakeObserver.instances[1];
    assert.ok(obs2 && obs2 !== obs1);

    // Reject the stale fetch; its finally must unobserve on obs1 only.
    held.reject(new Error('stale fetch failed'));
    await new Promise((r) => setTimeout(r, 20));

    assert.deepEqual(obs1.unobserved, [link], 'old observer unobserves its link');
    assert.deepEqual(obs2.unobserved, [], 'new observer must not be touched by stale completion');
});
