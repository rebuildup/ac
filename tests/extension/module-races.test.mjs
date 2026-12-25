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

function makeNav() {
    const nav = fakeElement('ul');
    nav.className = 'nav nav-tabs';
    // children[2] is the reference slot the module inserts before.
    nav.children = [fakeElement('li'), fakeElement('li'), fakeElement('li')];
    return nav;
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

// --- all-open -------------------------------------------------------

test('all-open: stale in-flight open sends no tabs and touches no DOM', async () => {
    const nav = makeNav();
    const sends = [];
    const held = deferred();
    const sandbox = {
        console,
        URL,
        setTimeout,
        clearTimeout,
        window: {},
        document: {
            querySelector: (sel) => (sel === '.nav.nav-tabs' ? nav : null),
            createElement: (tag) => fakeElement(tag),
        },
        fetch: () => held.promise,
        chrome: {
            runtime: {
                sendMessage: async (msg) => {
                    sends.push(msg);
                    return { ok: true, opened: msg.urls.length };
                },
            },
        },
        DOMParser: class {
            parseFromString(html) {
                const links = [];
                for (const m of html.matchAll(/href="([^"]+)"/g)) {
                    links.push({ getAttribute: () => m[1] });
                }
                return { querySelectorAll: () => links };
            }
        },
    };
    sandbox.window = sandbox;
    sandbox.window.location = {
        pathname: '/contests/abc350/tasks',
        origin: 'https://atcoder.jp',
        href: 'https://atcoder.jp/contests/abc350/tasks',
    };
    const mod = loadModule('modules/all-open.js', sandbox);

    mod.init();
    const firstLink = nav.children.find((c) => c.tag === 'li')?.children?.[0]
        || nav.children[nav.children.length - 1].children[0];
    assert.ok(firstLink, 'all-open must insert its tab link');

    // Click -> fetch goes in flight (held).
    firstLink.listeners.click({ preventDefault() {} });
    await new Promise((r) => setImmediate(r));

    // OFF then ON while the fetch is still pending.
    mod.destroy();
    mod.init();
    const secondLink = nav.children[nav.children.length - 1].children[0];
    assert.notEqual(secondLink, firstLink, 're-init must build a new element');

    // Release the stale fetch; the old continuation must not open
    // tabs or repaint the new element.
    held.resolve(tasksResponse());
    await new Promise((r) => setTimeout(r, 20));

    assert.equal(sends.length, 0, 'stale generation must not send atc-open-tabs');
    assert.equal(secondLink.textContent, '全ての問題');

    // Positive path: the live generation still opens and labels.
    sandbox.fetch = async () => tasksResponse();
    secondLink.listeners.click({ preventDefault() {} });
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(sends.length, 1);
    assert.equal(sends[0].type, 'atc-open-tabs');
    assert.equal(sends[0].urls.length, 3);
    assert.match(secondLink.textContent, /3件オープン/);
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
