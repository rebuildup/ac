// Contract tests for the service worker's restricted fetch proxy and
// MAIN-world module sync (#834). Loads the real background.js into a
// vm with a chrome mock, captures the onMessage handler, and drives
// it with synthetic senders/messages.

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import vm from 'node:vm';

const SRC = readFileSync(
    path.resolve(
        path.dirname(fileURLToPath(import.meta.url)),
        '../../src/resources/background.js'
    ),
    'utf8'
);

test('retired submit pairing cannot start a challenge in either tab', async () => {
    const { calls, send, localWrites } = makeHarness(async () => {
        assert.fail('retired submit pairing must not fetch');
    });
    for (const [id, task] of [[1, 'abc350_a'], [2, 'abc350_b']]) {
        await send(
            { type: 'atc-service-pairing', port: 41000, token: 'aabb' },
            { tab: { id }, url: `https://atcoder.jp/contests/abc350/tasks/${task}` }
        );
    }
    await new Promise(resolve => setImmediate(resolve));
    assert.deepEqual(localWrites, []);
    assert.deepEqual(calls, { executeScript: [], fetch: [], tabsCreate: [] });
});

function makeHarness(fetchImpl, opts = {}) {
    const calls = { executeScript: [], fetch: [], tabsCreate: [] };
    const localWrites = [];
    const sessionData = opts.sessionData || {};
    const cookiesGet = opts.cookiesGet || (async () => null);
    let listener = null;
    const tabUrls = new Map();
    // documentId -> live pathname the injected func observes. Lets a
    // test simulate the target document's real URL independently of
    // the sender.url captured at send time.
    const pagePaths = new Map();
    const sandbox = {
        console,
        fetch: (...args) => {
            calls.fetch.push(args);
            return fetchImpl(...args);
        },
        AbortSignal: { timeout: (ms) => ({ ms }) },
        TextDecoder,
        Uint8Array,
        URL,
        Promise,
        Set,
        Map,
        Number,
        String,
        Array,
        Object,
        JSON,
        RegExp,
        Date,
        setTimeout,
        clearTimeout,
        setInterval,
        clearInterval,
        chrome: {
            cookies: {
                getAll: async () => [],
                get: cookiesGet,
                onChanged: { addListener() {} },
            },
            tabs: {
                onUpdated: { addListener() {} },
                onActivated: { addListener() {} },
                query: async () => [],
                get: async (id) => ({ id, url: tabUrls.get(id) || '' }),
                create: async (opts) => {
                    calls.tabsCreate.push(opts);
                    return { id: 1 };
                },
                sendMessage: () => {},
            },
            action: {
                setBadgeText: async () => {},
                setBadgeBackgroundColor: async () => {},
            },
            storage: {
                session: {
                    get: async (keys) => {
                        const wanted = Array.isArray(keys) ? keys : [keys];
                        const out = {};
                        for (const k of wanted) {
                            if (k !== undefined && k in sessionData) {
                                out[k] = sessionData[k];
                            }
                        }
                        return out;
                    },
                    set: async () => {},
                    remove: async () => {},
                },
                local: { get: async () => ({}), set: async data => { localWrites.push(data); } },
                onChanged: { addListener() {} },
            },
            runtime: {
                onMessage: {
                    addListener(fn) {
                        listener = fn;
                    },
                },
                lastError: null,
                onStartup: { addListener() {} },
                onInstalled: { addListener() {} },
            },
            scripting: {
                executeScript: async (opts) => {
                    calls.executeScript.push(opts);
                    // Faithful to the Chrome API: InjectionTarget.tabId
                    // is required; documentIds alone is rejected.
                    if (
                        !opts.target ||
                        typeof opts.target.tabId !== 'number'
                    ) {
                        throw new Error(
                            'InjectionTarget.tabId is required'
                        );
                    }
                    if (opts.func) {
                        // Run the serialized func against a fake
                        // window so its live-document scope check is
                        // exercised for real.
                        const docId = opts.target.documentIds
                            ? opts.target.documentIds[0]
                            : '';
                        const pathname = pagePaths.get(docId) || '/';
                        const win = { location: { pathname } };
                        const factory = new Function(
                            'window',
                            'console',
                            `return (${opts.func.toString()})`
                        );
                        const fn = factory(win, console);
                        return [{ result: fn(...(opts.args || [])) }];
                    }
                    return [{ result: null }];
                },
            },
            alarms: {
                create() {},
                onAlarm: { addListener() {} },
            },
        },
    };
    vm.createContext(sandbox);
    vm.runInContext(SRC, sandbox, { filename: 'background.js' });
    assert.ok(listener, 'background.js must register onMessage');

    function send(message, sender) {
        return new Promise((resolve) => {
            const keepOpen = listener(message, sender, resolve);
            if (keepOpen !== true) resolve(undefined);
        });
    }
    return { calls, tabUrls, pagePaths, send, listener, localWrites };
}

const ATC_SENDER = {
    tab: { id: 7 },
    frameId: 0,
    documentId: 'doc-contest',
    url: 'https://atcoder.jp/contests/abc350/tasks',
};
const PROFILE_SENDER = {
    tab: { id: 8 },
    frameId: 0,
    documentId: 'doc-profile',
    url: 'https://atcoder.jp/users/tourist?graph=rating',
};
const OK_FETCH = async () => ({
    ok: true,
    status: 200,
    headers: { get: () => null },
    body: null,
    text: async () => '{}',
});

test('atc-fetch rejects non-AtCoder senders', async () => {
    const h = makeHarness(OK_FETCH);
    for (const sender of [
        { tab: { id: 7 }, frameId: 0, url: 'https://evil.example/x' },
        { tab: { id: 7 }, frameId: 1, url: 'https://atcoder.jp/' },
        { frameId: 0, url: 'https://atcoder.jp/' },
        { tab: { id: 7 }, frameId: 0 },
    ]) {
        const res = await h.send(
            { type: 'atc-fetch', url: 'https://kenkoooo.com/atcoder/resources/contests.json' },
            sender
        );
        assert.equal(res.ok, false, `sender ${JSON.stringify(sender)} must be rejected`);
    }
    assert.equal(h.calls.fetch.length, 0);
});

test('atc-fetch rejects non-allowlisted URLs', async () => {
    const h = makeHarness(OK_FETCH);
    const bad = [
        'https://kenkoooo.com/',
        'https://kenkoooo.com/atcoder/resources/secret.json',
        'https://kenkoooo.com/atcoder/atcoder-api/v3/user/submissions?user=a&admin=1',
        'https://data.ac-predictor.com/other.json',
        'https://data.ac-predictor.com/aperfs/../../etc.json',
        'http://kenkoooo.com/atcoder/resources/contests.json',
        'https://user:pass@kenkoooo.com/atcoder/resources/contests.json',
        'not a url',
    ];
    for (const url of bad) {
        const res = await h.send({ type: 'atc-fetch', url }, ATC_SENDER);
        assert.equal(res.ok, false, `${url} must be rejected`);
    }
    assert.equal(h.calls.fetch.length, 0);
});

test('atc-fetch allows the module endpoints with constrained fetch', async () => {
    const seen = [];
    const h = makeHarness(async (url, opts) => {
        seen.push({ url, opts });
        return OK_FETCH();
    });
    const good = [
        'https://kenkoooo.com/atcoder/resources/contests.json',
        'https://kenkoooo.com/atcoder/resources/problems.json',
        'https://kenkoooo.com/atcoder/resources/problem-models.json',
        'https://kenkoooo.com/atcoder/atcoder-api/v3/user/submission_count?user=tourist&from_second=-1&to_second=99999999999',
        'https://kenkoooo.com/atcoder/atcoder-api/v3/user/submissions?user=tourist&from_second=123',
        'https://data.ac-predictor.com/contest-details.json',
        'https://data.ac-predictor.com/aperfs/abc350.json',
    ];
    for (const url of good) {
        const res = await h.send({ type: 'atc-fetch', url }, ATC_SENDER);
        assert.equal(res.ok, true, `${url} must be allowed`);
        assert.equal(res.status, 200);
    }
    assert.equal(seen.length, good.length);
    for (const { opts } of seen) {
        assert.equal(opts.method, 'GET');
        assert.equal(opts.credentials, 'omit');
        assert.equal(opts.redirect, 'error');
        assert.ok(opts.signal);
    }
});

test('atc-fetch rejects oversized bodies', async () => {
    const big = 'x'.repeat(40 * 1024 * 1024);
    const h = makeHarness(async () => ({
        ok: true,
        status: 200,
        headers: { get: () => null },
        body: null,
        text: async () => big,
    }));
    const res = await h.send(
        { type: 'atc-fetch', url: 'https://data.ac-predictor.com/contest-details.json' },
        ATC_SENDER
    );
    assert.equal(res.ok, false);
});

test('atc-main-module rejects unknown ids and bad senders', async () => {
    const h = makeHarness(OK_FETCH);
    h.pagePaths.set('doc-contest', '/contests/abc350/tasks');
    h.pagePaths.set('doc-profile', '/users/tourist');
    for (const id of ['evil', 'perf-graph/../x', 'atc-fetch', '']) {
        await h.send({ type: 'atc-main-module', id, enabled: true }, ATC_SENDER);
    }
    const badSenders = [
        // Non-AtCoder origin.
        { ...ATC_SENDER, url: 'https://example.com/' },
        // Sub-frame sender.
        { ...ATC_SENDER, frameId: 1 },
        // Missing documentId: cannot pin the injection target.
        { tab: { id: 7 }, frameId: 0, url: ATC_SENDER.url },
        // Module scope mismatch: perf-graph must not run on /contests/.
        { ...ATC_SENDER, url: 'https://atcoder.jp/contests/abc350/tasks' },
    ];
    for (const sender of badSenders) {
        await h.send(
            { type: 'atc-main-module', id: 'perf-graph', enabled: true },
            sender
        );
        await h.send(
            { type: 'atc-main-module', id: 'standings-analysis', enabled: true },
            { ...PROFILE_SENDER }
        );
    }
    await new Promise((r) => setImmediate(r));
    assert.equal(h.calls.executeScript.length, 0);
});

test('atc-main-module injects pinned to the sender documentId', async () => {
    const h = makeHarness(OK_FETCH);
    h.pagePaths.set('doc-profile', '/users/tourist');
    await h.send(
        { type: 'atc-main-module', id: 'perf-graph', enabled: true, mode: 'x' },
        PROFILE_SENDER
    );
    await new Promise((r) => setImmediate(r));
    assert.equal(h.calls.executeScript.length, 2);
    // Both injections (configure func + module file) must target the
    // same tab AND the same pinned document.
    const targets = h.calls.executeScript.map((c) => ({
        tabId: c.target.tabId,
        documentIds: Array.from(c.target.documentIds || []),
    }));
    for (const t of targets) {
        assert.equal(t.tabId, PROFILE_SENDER.tab.id);
        assert.deepEqual(t.documentIds, ['doc-profile']);
    }
    assert.deepEqual(targets[0], targets[1]);
    for (const call of h.calls.executeScript) {
        assert.equal(call.world, 'MAIN');
    }
    assert.deepEqual(Array.from(h.calls.executeScript[1].files), [
        'main/perf-graph.js',
    ]);
    // The scope prefixes are pushed into the page for the live check.
    assert.deepEqual(Array.from(h.calls.executeScript[0].args[2]), ['/users/']);
});

test('atc-main-module skips file injection when live doc URL leaves scope', async () => {
    const h = makeHarness(OK_FETCH);
    // Sender claims a profile URL, but the pinned document's real
    // location is a contest page (same-document navigation race).
    h.pagePaths.set('doc-profile', '/contests/abc350/tasks');
    await h.send(
        { type: 'atc-main-module', id: 'perf-graph', enabled: true },
        PROFILE_SENDER
    );
    await new Promise((r) => setImmediate(r));
    // Only the configure func ran (and refused); no module file.
    assert.equal(h.calls.executeScript.length, 1);
    assert.ok(h.calls.executeScript[0].func);
});

test('atc-main-module disabled config still reaches an in-scope document', async () => {
    const h = makeHarness(OK_FETCH);
    h.pagePaths.set('doc-contest', '/contests/abc350/tasks');
    await h.send(
        { type: 'atc-main-module', id: 'standings-analysis', enabled: false },
        ATC_SENDER
    );
    await new Promise((r) => setImmediate(r));
    assert.equal(h.calls.executeScript.length, 1);
    assert.ok(h.calls.executeScript[0].func);
    assert.equal(h.calls.executeScript[0].args[1].enabled, false);
});

test('atc-open-tabs opens only strict task URLs, capped at 20', async () => {
    const h = makeHarness(OK_FETCH);
    const good = 'https://atcoder.jp/contests/abc350/tasks/abc350_a';
    const res = await h.send(
        {
            type: 'atc-open-tabs',
            urls: [
                good,
                good, // duplicate dropped
                'https://atcoder.jp/contests/abc350/tasks', // no label
                'https://atcoder.jp/contests/abc350/submissions',
                'https://atcoder.jp/contests/xyz999/tasks/xyz999_a', // foreign contest
                'https://evil.example/contests/abc350/tasks/x',
                'http://atcoder.jp/contests/abc350/tasks/x',
                'https://atcoder.jp/contests/abc350/tasks/x?y=1',
                'not a url',
                42,
                ...Array.from(
                    { length: 25 },
                    (_, i) =>
                        `https://atcoder.jp/contests/abc350/tasks/t${String(i).padStart(2, '0')}`
                ),
            ],
        },
        ATC_SENDER
    );
    assert.equal(res.ok, true);
    assert.equal(res.opened, 20);
    assert.equal(res.requested, 20);
    assert.equal(h.calls.tabsCreate.length, 20);
    for (const call of h.calls.tabsCreate) {
        assert.equal(call.active, false);
        assert.match(call.url, /^https:\/\/atcoder\.jp\/contests\/abc350\/tasks\//);
    }
    // The good URL and the generated t00..t24 survive; query string,
    // non-task URLs and other contests' tasks never reach
    // tabs.create.
    assert.ok(h.calls.tabsCreate.some((c) => c.url === good));
    assert.ok(!h.calls.tabsCreate.some((c) => c.url.includes('?')));
    assert.ok(
        !h.calls.tabsCreate.some((c) => c.url.includes('/contests/xyz999/'))
    );
});

test('atc-open-tabs drops every URL outside the sender contest', async () => {
    const h = makeHarness(OK_FETCH);
    const urls = [
        'https://atcoder.jp/contests/xyz999/tasks/xyz999_a',
        'https://atcoder.jp/contests/abc351/tasks/abc351_a',
    ];
    const res = await h.send({ type: 'atc-open-tabs', urls }, ATC_SENDER);
    assert.equal(res.ok, true);
    assert.equal(res.opened, 0);
    assert.equal(res.requested, 0);
    assert.equal(h.calls.tabsCreate.length, 0);
});

test('atc-open-tabs refuses senders with no contest context', async () => {
    const h = makeHarness(OK_FETCH);
    const res = await h.send(
        {
            type: 'atc-open-tabs',
            urls: ['https://atcoder.jp/contests/abc350/tasks/abc350_a'],
        },
        { tab: { id: 9 }, frameId: 0, url: 'https://atcoder.jp/' }
    );
    assert.equal(res.ok, false);
    assert.equal(h.calls.tabsCreate.length, 0);
});

test('atc-open-tabs rejects non-AtCoder and sub-frame senders', async () => {
    const h = makeHarness(OK_FETCH);
    const urls = ['https://atcoder.jp/contests/abc350/tasks/abc350_a'];
    for (const sender of [
        { tab: { id: 7 }, frameId: 0, url: 'https://evil.example/' },
        { tab: { id: 7 }, frameId: 1, url: ATC_SENDER.url },
        { frameId: 0, url: ATC_SENDER.url },
    ]) {
        const res = await h.send({ type: 'atc-open-tabs', urls }, sender);
        assert.equal(res.ok, false);
    }
    assert.equal(h.calls.tabsCreate.length, 0);
});

// --- login session delivery gate ------------------------------------
//
// AtCoder issues REVEL_SESSION to anonymous visitors, so a present
// cookie is not proof of sign-in. attemptDelivery must verify the
// session against /settings before POSTing it to /auth/import —
// otherwise the anonymous value consumes the login trial and
// `atc login` exits on its own credential check.

const LOGIN_PAIRING = {
    port: 41000,
    token: 'b'.repeat(48),
    trial: 'trial-1',
    expiresAt: Date.now() + 60000,
    tabId: null,
};

function loginHarness(settingsResponse) {
    const imports = [];
    const fetchImpl = async (url, init) => {
        const u = String(url);
        if (u === 'https://atcoder.jp/settings') {
            return settingsResponse;
        }
        if (u === 'http://127.0.0.1:41000/auth/import') {
            imports.push(init && init.body ? JSON.parse(init.body) : null);
            return { ok: true, status: 200 };
        }
        return { ok: false, status: 404 };
    };
    const h = makeHarness(fetchImpl, {
        sessionData: { 'atc.login.pairings': [LOGIN_PAIRING] },
        cookiesGet: async () => ({ value: 'anonymous-or-real-session' }),
    });
    return { h, imports };
}

async function flushDelivery() {
    // attemptDelivery is fire-and-forget from the message handler:
    // storage read -> cookie read -> /settings check -> import POST.
    for (let i = 0; i < 10; i++) {
        await new Promise((r) => setImmediate(r));
    }
}

test('anonymous REVEL_SESSION is not delivered to the bridge', async () => {
    const { h, imports } = loginHarness({
        ok: true,
        status: 200,
        url: 'https://atcoder.jp/login?continue=https%3A%2F%2Fatcoder.jp%2Fsettings',
    });
    await h.send({ type: 'atc-login-attempt' }, ATC_SENDER);
    await flushDelivery();
    assert.equal(imports.length, 0);
    // The /settings probe itself is the only AtCoder fetch.
    assert.ok(
        h.calls.fetch.some(([u]) => String(u) === 'https://atcoder.jp/settings')
    );
});

test('authenticated REVEL_SESSION is delivered to the bridge', async () => {
    const { h, imports } = loginHarness({
        ok: true,
        status: 200,
        url: 'https://atcoder.jp/settings',
    });
    await h.send({ type: 'atc-login-attempt' }, ATC_SENDER);
    await flushDelivery();
    assert.equal(imports.length, 1);
    assert.equal(imports[0].session, 'anonymous-or-real-session');
    assert.equal(imports[0].trial, 'trial-1');
});

test('unreachable /settings check does not deliver the cookie', async () => {
    const imports = [];
    const h = makeHarness(
        async (url, init) => {
            const u = String(url);
            if (u === 'https://atcoder.jp/settings') {
                throw new Error('network down');
            }
            if (u === 'http://127.0.0.1:41000/auth/import') {
                imports.push(init && init.body ? JSON.parse(init.body) : null);
                return { ok: true, status: 200 };
            }
            return { ok: false, status: 404 };
        },
        {
            sessionData: { 'atc.login.pairings': [LOGIN_PAIRING] },
            cookiesGet: async () => ({ value: 'session' }),
        }
    );
    await h.send({ type: 'atc-login-attempt' }, ATC_SENDER);
    await flushDelivery();
    assert.equal(imports.length, 0);
});
