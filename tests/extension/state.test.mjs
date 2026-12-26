// Contract tests for the SW run-state projection (#860): the
// service worker is the only `GET /state` fetcher, caches snapshots
// per pairing, dedupes by projectId for `atc-state-query`, and keeps
// last-known data marked unreachable — never live — on failure.
//
// background.js is loaded into a vm with a chrome mock. `setTimeout`
// inside the sandbox is a no-op so the infinite poll loops stall
// after their first iteration instead of keeping the test process
// alive; each test drives exactly one poll cycle via microtask flushes.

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

const PAIRING = { port: 41000, token: 'a'.repeat(48) };
// generated_at_ms must be ~now: stateProjectionUsable rejects
// projections older than STATE_PROJECTION_MAX_AGE_MS.
function projectState(overrides = {}) {
    return {
        version: 1,
        project: { id: '0123456789abcdef' },
        generated_at_ms: Date.now(),
        activities: [
            {
                pid: 1,
                seq: 0,
                kind: 'test',
                problem: 'abc350/abc350_a',
                stage: 'running_cases',
                progress: { done: 1, total: 3 },
                active: true,
                live: true,
                started_at_ms: Date.now(),
                updated_at_ms: Date.now(),
                source: 'cli',
                route: null,
                submission_id: null,
                failed: false,
            },
        ],
        results: [],
        ...overrides,
    };
}

const PROJECT_STATE = projectState();

function flush() {
    // Let the pairing -> store -> poll promise chain run its first
    // fetch cycle. fetch mocks resolve on microtasks; a few macrotask
    // ticks cover the async storage reads in between.
    return new Promise((resolve) => {
        let n = 0;
        const tick = () => (++n >= 8 ? resolve() : setImmediate(tick));
        tick();
    });
}

function makeHarness(fetchImpl, initialLocal = {}) {
    const local = { ...initialLocal };
    const calls = { fetch: [] };
    let listener = null;
    const sandbox = {
        console,
        fetch: (...args) => {
            calls.fetch.push(args);
            return fetchImpl(...args);
        },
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
        AbortSignal,
        setTimeout: () => 0,
        clearTimeout: () => {},
        setInterval: () => 0,
        clearInterval: () => {},
        chrome: {
            cookies: {
                getAll: async () => [],
                get: async () => null,
                onChanged: { addListener() {} },
            },
            tabs: {
                onUpdated: { addListener() {} },
                onActivated: { addListener() {} },
                query: async () => [],
                get: async (id) => ({ id, url: '' }),
                create: async () => ({ id: 1 }),
                sendMessage: () => {},
            },
            action: {
                setBadgeText: async () => {},
                setBadgeBackgroundColor: async () => {},
            },
            storage: {
                session: {
                    get: async () => ({}),
                    set: async () => {},
                    remove: async () => {},
                },
                local: {
                    get: async (key) =>
                        key === undefined ? { ...local } : { [key]: local[key] },
                    set: async (obj) => Object.assign(local, obj),
                    remove: async (key) => delete local[key],
                },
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
            scripting: { executeScript: async () => [{ result: null }] },
            alarms: { create() {}, onAlarm: { addListener() {} } },
        },
    };
    vm.createContext(sandbox);
    vm.runInContext(SRC, sandbox, { filename: 'background.js' });
    assert.ok(listener, 'background.js must register onMessage');

    // Default sender is an extension page (popup/options): the only
    // caller allowed the all-projects `projects` payload. Content
    // scripts must pass their own `url` to exercise the scoped path.
    const EXTENSION_SENDER = {
        url: 'chrome-extension://test-extension/popup.html',
    };
    function send(message, sender = EXTENSION_SENDER) {
        return new Promise((resolve) => {
            const keepOpen = listener(message, sender, resolve);
            if (keepOpen !== true) resolve(undefined);
        });
    }
    return { calls, send, local };
}

function stateFetch(status, body) {
    return async (url) => {
        const u = String(url);
        if (u.includes('/state')) {
            return {
                status,
                json: async () => body,
            };
        }
        // Turnstile poll and anything else: never resolve. The real
        // bridge long-polls up to 20s per request, which is what paces
        // pollLoop; an instantly-resolving mock would spin it forever.
        return new Promise(() => {});
    };
}

async function pair(h) {
    await h.send({
        type: 'atc-state-pairing',
        port: PAIRING.port,
        token: PAIRING.token,
    });
    await flush();
}

test('atc-state-query with no pairings returns empty projects', async () => {
    const h = makeHarness(stateFetch(200, PROJECT_STATE));
    const res = await h.send({ type: 'atc-state-query' });
    // vm-realm objects fail deepStrictEqual prototype checks; compare
    // fields instead.
    assert.equal(res.ok, true);
    assert.equal(res.projects.length, 0);
});

test('state poll caches projection and query dedupes by projectId', async () => {
    const h = makeHarness(stateFetch(200, PROJECT_STATE));
    await pair(h);
    const res = await h.send({ type: 'atc-state-query' });
    assert.equal(res.ok, true);
    assert.equal(res.projects.length, 1);
    const p = res.projects[0];
    assert.equal(p.projectId, '0123456789abcdef');
    assert.equal(p.reachable, true);
    assert.equal(p.state.activities[0].problem, 'abc350/abc350_a');
    // The query response must not leak the service token.
    assert.ok(!JSON.stringify(res).includes(PAIRING.token));
});

test('bridge failure keeps last-known snapshot marked unreachable', async () => {
    const now = Date.now();
    const seeded = {
        fetchedAt: now,
        dataAt: now,
        reachable: true,
        projectId: '0123456789abcdef',
        state: PROJECT_STATE,
    };
    const h = makeHarness(stateFetch(500, {}), {
        'atc.state.pairings': [
            { port: PAIRING.port, token: PAIRING.token },
        ],
        'atc.state.cache': { [PAIRING.port]: seeded },
    });
    await flush();
    const res = await h.send({ type: 'atc-state-query' });
    assert.equal(res.projects.length, 1);
    assert.equal(res.projects[0].reachable, false);
    // Last-known state is retained with its original fetch time.
    assert.equal(res.projects[0].state.activities[0].kind, 'test');
});

test('401 from /state drops the stale pairing and its snapshot', async () => {
    const h = makeHarness(stateFetch(401, {}), {
        'atc.state.pairings': [
            { port: PAIRING.port, token: PAIRING.token },
        ],
        'atc.state.cache': {
            [PAIRING.port]: {
                fetchedAt: Date.now(),
                dataAt: Date.now(),
                reachable: true,
                projectId: '0123456789abcdef',
                state: PROJECT_STATE,
            },
        },
    });
    await flush();
    const pairings = h.local['atc.state.pairings'];
    assert.ok(
        !pairings || pairings.length === 0,
        'stale pairing must be removed'
    );
    // The snapshot must be evicted too — no ghost project survives.
    const res = await h.send({ type: 'atc-state-query' });
    assert.equal(res.projects.length, 0);
});

test('state pairing rotation keeps only the newest token per port', async () => {
    const h = makeHarness(stateFetch(200, PROJECT_STATE));
    await pair(h);
    const NEW_TOKEN = 'b'.repeat(48);
    await h.send({
        type: 'atc-state-pairing',
        port: PAIRING.port,
        token: NEW_TOKEN,
    });
    await flush();
    const pairings = h.local['atc.state.pairings'];
    assert.equal(pairings.length, 1);
    assert.equal(pairings[0].token, NEW_TOKEN);
    // The rotated pairing polls with the new token.
    const stateCalls = h.calls.fetch.filter(([url]) =>
        String(url).includes('/state')
    );
    assert.ok(stateCalls.length > 0);
    const lastHeaders = stateCalls.at(-1)[1].headers;
    assert.equal(lastHeaders.Authorization, `Bearer ${NEW_TOKEN}`);
});

test('state query scopes by projectId', async () => {
    const h = makeHarness(stateFetch(200, PROJECT_STATE));
    await pair(h);
    const all = await h.send({ type: 'atc-state-query' });
    assert.equal(all.projects.length, 1);
    const scoped = await h.send({
        type: 'atc-state-query',
        projectId: 'ffffffffffffffff',
    });
    assert.equal(scoped.projects.length, 0);
    const hit = await h.send({
        type: 'atc-state-query',
        projectId: '0123456789abcdef',
    });
    assert.equal(hit.projects.length, 1);
});

test('dataAt tracks last success while fetchedAt tracks attempts', async () => {
    const h = makeHarness(stateFetch(200, PROJECT_STATE));
    await pair(h);
    const res = await h.send({ type: 'atc-state-query' });
    const first = res.projects[0];
    assert.equal(first.reachable, true);
    assert.ok(Number.isFinite(first.dataAt));
    assert.ok(first.dataAt <= first.fetchedAt);
});

test('in-flight response from a rotated-out pairing cannot overwrite the snapshot', async () => {
    const TOKEN_A = 'a'.repeat(48);
    const TOKEN_B = 'b'.repeat(48);
    const resolvers = {};
    const fetchImpl = (url, opts) => {
        const u = String(url);
        if (!u.includes('/state')) {
            return new Promise(() => {});
        }
        const token = String(opts.headers.Authorization).replace('Bearer ', '');
        return new Promise((resolve) => {
            resolvers[token] = resolve;
        });
    };
    const h = makeHarness(fetchImpl);
    await h.send({
        type: 'atc-state-pairing',
        port: PAIRING.port,
        token: TOKEN_A,
    });
    await flush();
    assert.ok(resolvers[TOKEN_A], 'generation A must have an in-flight fetch');

    // Rotate the pairing while A's fetch is still pending.
    await h.send({
        type: 'atc-state-pairing',
        port: PAIRING.port,
        token: TOKEN_B,
    });
    await flush();
    assert.ok(resolvers[TOKEN_B], 'generation B must have an in-flight fetch');

    // A's stale response lands first — it must be discarded.
    resolvers[TOKEN_A]({ status: 200, json: async () => PROJECT_STATE });
    await flush();
    // B's fresh response lands — it owns the snapshot.
    resolvers[TOKEN_B]({
        status: 200,
        json: async () => ({
            ...PROJECT_STATE,
            project: { id: 'bbbbbbbbbbbbbbbb' },
        }),
    });
    await flush();

    const res = await h.send({ type: 'atc-state-query' });
    assert.equal(res.projects.length, 1);
    assert.equal(res.projects[0].projectId, 'bbbbbbbbbbbbbbbb');
});

test('non-v1, stale, or future-dated projections are rejected as unreachable', async () => {
    for (const bad of [
        { ...PROJECT_STATE, version: 2 },
        { ...PROJECT_STATE, generated_at_ms: Date.now() + 3600_000 },
        // Older than STATE_PROJECTION_MAX_AGE_MS (5min): a responder
        // replaying a cached snapshot must not be stamped reachable.
        { ...PROJECT_STATE, generated_at_ms: Date.now() - 3600_000 },
        { ...PROJECT_STATE, project: { id: '' } },
        { version: 1 },
    ]) {
        const h = makeHarness(stateFetch(200, bad));
        await pair(h);
        const res = await h.send({ type: 'atc-state-query' });
        assert.equal(
            res.projects.length,
            0,
            `malformed projection must not be cached: ${JSON.stringify(bad).slice(0, 60)}`
        );
    }
});

// --- scoped atc-state-query (content-script senders) -----------------
//
// A content script must never receive the all-projects projection:
// the service worker derives scope from the SENDER's tab URL, not
// from message fields, and returns per-problem entries for the
// sender's own contest/task only.

const SCOPED_STATE = projectState({
    project: { id: '0123456789abcdef', account: 'atcoder_user' },
    activities: [
        {
            pid: 1,
            seq: 0,
            kind: 'test',
            problem: 'abc350/abc350_a',
            stage: 'running_cases',
            progress: { done: 2, total: 4 },
            active: true,
            live: true,
            started_at_ms: Date.now(),
            updated_at_ms: Date.now(),
            source: 'cli',
            route: null,
            submission_id: null,
            failed: false,
        },
        {
            pid: 2,
            seq: 0,
            kind: 'submit',
            problem: 'otherc/otherc_a',
            stage: 'judging',
            progress: null,
            active: true,
            live: true,
            started_at_ms: Date.now(),
            updated_at_ms: Date.now(),
            source: 'tui',
            route: null,
            submission_id: '999',
            failed: false,
        },
    ],
    results: [
        {
            problem: 'abc350/abc350_a',
            contest: 'abc350',
            task: 'abc350_a',
            updated_at_ms: Date.now(),
            test: { all_pass: true, updated_at_ms: Date.now(), cases: [] },
            submits: [
                {
                    submission_id: '12345',
                    verdict: 'AC',
                    exec_ms: 12,
                    route: 'extension_turnstile',
                    language: 'Rust',
                    url: 'https://atcoder.jp/contests/abc350/submissions/12345',
                    elapsed_ms: 5,
                    at_ms: Date.now(),
                },
            ],
        },
        {
            problem: 'abc350/abc350_b',
            contest: 'abc350',
            task: 'abc350_b',
            updated_at_ms: Date.now(),
            test: null,
            submits: [],
        },
        {
            problem: 'otherc/otherc_a',
            contest: 'otherc',
            task: 'otherc_a',
            updated_at_ms: Date.now(),
            test: null,
            submits: [],
        },
    ],
});

function contentSender(path) {
    return { url: `https://atcoder.jp${path}`, tab: { id: 7 } };
}

test('content script on a task page gets only its own problem entries', async () => {
    const h = makeHarness(stateFetch(200, SCOPED_STATE));
    await pair(h);
    const res = await h.send(
        { type: 'atc-state-query' },
        contentSender('/contests/abc350/tasks/abc350_a')
    );
    assert.equal(res.ok, true);
    // No all-projects payload may leak to a content script.
    assert.equal(res.projects, undefined);
    assert.equal(res.scope.contest, 'abc350');
    assert.equal(res.scope.task, 'abc350_a');
    assert.equal(res.entries.length, 1);
    const e = res.entries[0];
    assert.equal(e.projectId, '0123456789abcdef');
    assert.equal(e.account, 'atcoder_user');
    assert.equal(e.reachable, true);
    assert.equal(e.problems.length, 1);
    assert.equal(e.problems[0].problem, 'abc350/abc350_a');
    assert.equal(e.problems[0].submits[0].verdict, 'AC');
    // Only the in-scope live activity survives; the other contest's
    // TUI submit never leaves the service worker.
    assert.equal(e.activities.length, 1);
    assert.equal(e.activities[0].problem, 'abc350/abc350_a');
    assert.ok(!JSON.stringify(res).includes('otherc'));
    assert.ok(!JSON.stringify(res).includes(PAIRING.token));
});

test('content script on the task list sees the whole contest, not other contests', async () => {
    const h = makeHarness(stateFetch(200, SCOPED_STATE));
    await pair(h);
    const res = await h.send(
        { type: 'atc-state-query' },
        contentSender('/contests/abc350/tasks')
    );
    assert.equal(res.scope.contest, 'abc350');
    assert.equal(res.scope.task, null);
    assert.equal(res.entries.length, 1);
    const problems = res.entries[0].problems.map((p) => p.problem).sort();
    assert.deepEqual([...problems], ['abc350/abc350_a', 'abc350/abc350_b']);
    // The other contest's live activity is filtered out too.
    assert.equal(res.entries[0].activities.length, 1);
    assert.ok(!JSON.stringify(res).includes('otherc'));
});

test('non-contest and foreign-origin senders get an empty scope', async () => {
    const h = makeHarness(stateFetch(200, SCOPED_STATE));
    await pair(h);
    for (const sender of [
        contentSender('/contests'),
        contentSender('/login'),
        contentSender('/users/tourist'),
        { url: 'https://evil.example/contests/abc350/tasks/abc350_a' },
        { url: 'https://atcoder.jp.evil.example/contests/abc350' },
        {},
    ]) {
        const res = await h.send({ type: 'atc-state-query' }, sender);
        assert.equal(res.ok, true);
        assert.equal(res.scope, null);
        assert.equal(res.entries.length, 0);
        assert.equal(res.projects, undefined);
    }
});

test('message-body fields cannot widen a content script scope', async () => {
    const h = makeHarness(stateFetch(200, SCOPED_STATE));
    await pair(h);
    const res = await h.send(
        {
            type: 'atc-state-query',
            projectId: '0123456789abcdef',
            contest: 'otherc',
            task: 'otherc_a',
        },
        contentSender('/contests/abc350/tasks/abc350_a')
    );
    assert.equal(res.scope.contest, 'abc350');
    assert.equal(res.scope.task, 'abc350_a');
    assert.equal(res.entries.length, 1);
    assert.ok(!JSON.stringify(res).includes('otherc'));
});

test('cold worker: atc-state-query waits for the persisted cache restore', async () => {
    // A message that wakes a stopped worker must not observe the
    // pre-restore empty stateCache: the persisted last-known
    // snapshot (marked unreachable until the first /state poll)
    // has to be answered, not dropped.
    const persisted = {
        [String(PAIRING.port)]: {
            projectId: '0123456789abcdef',
            fetchedAt: Date.now(),
            dataAt: Date.now(),
            reachable: true,
            state: projectState(),
        },
    };
    const h = makeHarness(stateFetch(200, PROJECT_STATE), {
        'atc.state.cache': persisted,
        'atc.state.pairings': [PAIRING],
    });
    // No flush: the query is dispatched while loadStateCache() is
    // still in flight — exactly the wake-up race.
    const res = await h.send({ type: 'atc-state-query' });
    assert.equal(res.ok, true);
    assert.equal(res.projects.length, 1);
    assert.equal(res.projects[0].projectId, '0123456789abcdef');
    assert.equal(res.projects[0].reachable, false);
});
