// extension-modules.mjs — real-browser verification for the atc
// extension page-assist modules (#826) over CDP.
//
// Expects the same state as extension-smoke.mjs: Chrome running with
// --remote-debugging-port and the extension already loaded via
// Extensions.loadUnpacked. For each test page it reloads, finds the
// content-script isolated world, and probes module-produced DOM.
//
// Usage: node scripts/extension-modules.mjs <debug-port>

const PORT = process.argv[2];
if (!PORT) {
    console.error('usage: node scripts/extension-modules.mjs <debug-port>');
    process.exit(2);
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function connect(wsUrl) {
    const ws = new WebSocket(wsUrl);
    let id = 0;
    const pending = new Map();
    const events = [];
    ws.onmessage = (event) => {
        const msg = JSON.parse(event.data);
        if (msg.id && pending.has(msg.id)) {
            pending.get(msg.id)(msg);
            pending.delete(msg.id);
        } else if (msg.method) {
            events.push(msg);
        }
    };
    const ready = new Promise((resolve, reject) => {
        ws.onopen = resolve;
        ws.onerror = reject;
    });
    const send = (method, params = {}) =>
        ready.then(
            () =>
                new Promise((resolve, reject) => {
                    const mid = ++id;
                    pending.set(mid, (msg) =>
                        msg.error
                            ? reject(new Error(JSON.stringify(msg.error)))
                            : resolve(msg.result)
                    );
                    ws.send(JSON.stringify({ id: mid, method, params }));
                })
        );
    return { ws, send, ready, events };
}

async function evaluate(client, expression, contextId) {
    const params = { expression, returnByValue: true, awaitPromise: true };
    if (contextId) params.contextId = contextId;
    const result = await client.send('Runtime.evaluate', params);
    if (result.exceptionDetails) {
        throw new Error(
            `eval failed: ${JSON.stringify(result.exceptionDetails.exception?.description || result.exceptionDetails.text)}`
        );
    }
    return result.result.value;
}

const results = {};
const verdicts = []; // { page, probe, ok, optional, value }
// Every probe the script intends to run is registered here; at the
// end, any registered probe that never reached judge() is reported
// MISSING and fails (optional probes stay NOT_RUN). A probe that is
// never executed can therefore never silently PASS.
const expectedProbes = new Map(); // 'page.probe' -> optional bool
const judgedProbes = new Set();

function expectProbe(page, probe, optional) {
    expectedProbes.set(`${page}.${probe}`, optional === true);
}

function judge(page, probe, value, spec) {
    expectProbe(page, probe, spec && spec.optional === true);
    judgedProbes.add(`${page}.${probe}`);
    const optional = spec.optional === true;
    let ok;
    if (typeof value === 'string' && value.startsWith('ERROR:')) {
        ok = false;
    } else if (spec.expect) {
        ok = spec.expect(value) === true;
    } else {
        ok = value === true || (typeof value === 'number' && value > 0);
    }
    verdicts.push({ page, probe, ok, optional, value });
    return ok;
}

async function openPage(url) {
    const created = await fetch(
        `http://127.0.0.1:${PORT}/json/new?${encodeURIComponent(url)}`,
        { method: 'PUT' }
    ).then((r) => r.json());
    return created;
}

async function isolatedContext(client, timeoutMs = 30000) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
        // Latest non-default contexts first; stale ids are skipped by
        // the probe (evaluate rejects with "Cannot find context").
        const contexts = client.events
            .filter((e) => e.method === 'Runtime.executionContextCreated')
            .map((e) => e.params.context)
            .filter((c) => c.auxData && c.auxData.isDefault === false);
        const seen = new Set();
        const unique = [];
        for (let i = contexts.length - 1; i >= 0; i -= 1) {
            if (!seen.has(contexts[i].id)) {
                seen.add(contexts[i].id);
                unique.push(contexts[i]);
            }
        }
        for (const c of unique) {
            const probe = await evaluate(
                client,
                'typeof globalThis.atcModules',
                c.id
            ).catch(() => null);
            if (probe === 'object') return c.id;
        }
        await sleep(500);
    }
    return null;
}

async function waitFor(client, expression, contextId, timeoutMs = 30000) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
        try {
            const value = await evaluate(client, expression, contextId);
            if (value) return value;
        } catch {
            /* retry */
        }
        await sleep(1000);
    }
    return null;
}

async function checkPage(name, url, probes) {
    const target = await openPage(url);
    await sleep(2500);
    const client = connect(target.webSocketDebuggerUrl);
    await client.ready;
    await client.send('Runtime.enable');
    await client.send('Page.enable');
    await client.send('Page.reload', { ignoreCache: true });
    const ctxId = await isolatedContext(client);
    const out = { url, contextFound: ctxId !== null };
    // Register expectations before the context check so a missing
    // isolated world reports every probe MISSING instead of skipping.
    for (const [probeName, spec] of Object.entries(probes)) {
        expectProbe(name, probeName, spec.optional === true);
    }
    if (ctxId !== null) {
        for (const [probeName, spec] of Object.entries(probes)) {
            const { expr, timeout = 30000 } = spec;
            try {
                const value = await waitFor(client, expr, ctxId, timeout);
                out[probeName] = value;
                judge(name, probeName, value, spec);
            } catch (error) {
                out[probeName] = `ERROR: ${error.message}`;
                judge(name, probeName, out[probeName], spec);
            }
        }
    }
    results[name] = out;
    console.log(`--- ${name} ---`);
    console.log(JSON.stringify(out, null, 2));
    client.ws.close();
    await fetch(`http://127.0.0.1:${PORT}/json/close/${target.id}`).catch(() => {});
    return out;
}

// 1. Contest tasks page: dropdown-tasks, all-open, difficulty-display.
await checkPage(
    'tasks',
    'https://atcoder.jp/contests/abc350/tasks',
    {
        dropdownMenuItems: {
            expr: `document.querySelectorAll('.atcoder-dropdown-tasks .dropdown-menu li').length`,
            timeout: 20000,
        },
        allOpenTab: {
            expr: `[...document.querySelectorAll('.nav.nav-tabs a')].some(a => a.textContent.includes('全ての問題'))`,
            timeout: 15000,
        },
        difficultyCircles: {
            expr: `document.querySelectorAll('.topcoder-like-circle, .difficulty-unavailable').length`,
            timeout: 60000,
        },
        difficultyClasses: {
            expr: `[...document.querySelectorAll('a')].filter(a => [...a.classList].some(c => c.startsWith('difficulty-'))).length`,
            timeout: 60000,
        },
    }
);

// 2. Submissions page: user-colorizer. /submissions redirects to
// login when logged out; recorded as NOT_RUN like the submit probes.
await checkPage(
    'submissions',
    'https://atcoder.jp/contests/abc350/submissions',
    {
        coloredUsers: {
            expr: `document.querySelectorAll('a.user-red, a.user-orange, a.user-yellow, a.user-blue, a.user-cyan, a.user-green, a.user-brown, a.user-gray, a.user-unrated, img[src*="crown"]').length`,
            timeout: 90000,
            optional: true,
        },
    }
);

// 3. User history page: performance-colorizer.
await checkPage(
    'history',
    'https://atcoder.jp/users/tourist/history',
    {
        perfCells: {
            expr: `document.querySelectorAll('#history tbody tr td[style*="background"]').length`,
            timeout: 30000,
        },
    }
);

// 4. Contest editorial index: all-editorials lazy expansion.
await checkPage(
    'editorial',
    'https://atcoder.jp/contests/abc350/editorial',
    {
        editorialLinks: {
            expr: `[...document.getElementsByTagName('a')].filter(a => /\\/contests\\/.+\\/editorial\\//.test(a.href) && !a.classList.contains('spoiler')).length`,
            timeout: 20000,
        },
        expandedEditorials: {
            expr: `(async () => { window.scrollTo(0, document.body.scrollHeight); await new Promise(r => setTimeout(r, 4000)); window.scrollTo(0, document.body.scrollHeight); return document.querySelectorAll('.atc-editorial-content').length; })()`,
            timeout: 60000,
        },
    }
);

// 5. Submit page: language-buttons (needs login; record presence).
await checkPage(
    'submit',
    'https://atcoder.jp/contests/abc350/submit',
    {
        languageSelect: {
            expr: `!!document.querySelector("#select-lang select[name='data.LanguageId']")`,
            timeout: 20000,
            // /submit redirects to login when logged out; recorded
            // as NOT_RUN rather than FAIL (real-account acceptance).
            optional: true,
        },
        languageButtons: {
            expr: `document.querySelectorAll('#select-lang .btn').length`,
            timeout: 20000,
            optional: true,
        },
    }
);

// 6. OFF check: disable dropdown-tasks via settings, reload tasks page.
{
    const target = await openPage('https://atcoder.jp/contests/abc350/tasks');
    await sleep(2500);
    const client = connect(target.webSocketDebuggerUrl);
    await client.ready;
    await client.send('Runtime.enable');
    await client.send('Page.enable');
    await client.send('Page.reload', { ignoreCache: true });
    const ctxId = await isolatedContext(client);
    let disabled = false;
    if (ctxId !== null) {
        try {
            await evaluate(
                client,
                `atcSettings.setModule('dropdown-tasks', { enabled: false })`,
                ctxId
            );
            disabled = true;
        } catch (error) {
            results.offCheck = { error: `setModule failed: ${error.message}` };
        }
    } else {
        results.offCheck = { error: 'no isolated context' };
    }
    if (disabled) {
        // The module framework tears the module down synchronously via
        // destroy(); no reload needed to observe OFF state.
        expectProbe('offCheck', 'dropdownAbsent', false);
        expectProbe('offCheck', 'allOpenStillThere', false);
        await sleep(500);
        results.offCheck = {
            dropdownAbsent: await evaluate(
                client,
                `!document.querySelector('.atcoder-dropdown-tasks')`,
                ctxId
            ).catch((e) => `ERROR: ${e.message}`),
            allOpenStillThere: await evaluate(
                client,
                `[...document.querySelectorAll('.nav.nav-tabs a')].some(a => a.textContent.includes('全ての問題'))`,
                ctxId
            ).catch((e) => `ERROR: ${e.message}`),
        };
        judge('offCheck', 'dropdownAbsent', results.offCheck.dropdownAbsent, {});
        judge('offCheck', 'allOpenStillThere', results.offCheck.allOpenStillThere, {});
        // Re-enable for cleanliness.
        await evaluate(
            client,
            `atcSettings.setModule('dropdown-tasks', { enabled: true })`,
            ctxId
        ).catch(() => {});
    } else {
        expectProbe('offCheck', 'dropdownAbsent', false);
        expectProbe('offCheck', 'allOpenStillThere', false);
    }
    console.log('--- offCheck ---');
    console.log(JSON.stringify(results.offCheck, null, 2));
    client.ws.close();
    await fetch(`http://127.0.0.1:${PORT}/json/close/${target.id}`).catch(() => {});
}

// 7. Fixture check for the auth-required language-buttons module:
//    fabricate the submit form's #select-lang DOM on a public tasks
//    page (same URL scope), cycle the module off/on through real
//    settings so init re-runs against the fixture, then verify the
//    buttons render and teardown removes them again.
{
    const target = await openPage('https://atcoder.jp/contests/abc350/tasks/abc350_a');
    await sleep(2500);
    const client = connect(target.webSocketDebuggerUrl);
    await client.ready;
    await client.send('Runtime.enable');
    await client.send('Page.enable');
    await client.send('Page.reload', { ignoreCache: true });
    const ctxId = await isolatedContext(client);
    const out = { fixture: false };
    if (ctxId !== null) {
        try {
            // The isolated world can exist before <body> is parsed;
            // wait for a real DOM before installing the fixture.
            await waitFor(client, '!!document.body', ctxId, 15000);
            await evaluate(
                client,
                `(() => {
                    if (document.getElementById('select-lang')) return 'exists';
                    const box = document.createElement('div');
                    box.id = 'select-lang';
                    box.innerHTML = '<select name="data.LanguageId">' +
                        '<option value="4006">C++ (GCC 12.2)</option>' +
                        '<option value="5001">Python (3.11.4)</option>' +
                        '</select>';
                    document.body.appendChild(box);
                    return 'installed';
                })()`,
                ctxId
            );
            out.fixture = true;
            // Seed the module's persisted language choice so buttons
            // render without driving the config modal.
            await evaluate(
                client,
                `chrome.storage.local.set({ 'atc.module.language-buttons': { languages: ['4006'], choice: '4006' } })`,
                ctxId
            );
            // Cycle off -> on so reconcile re-runs init against the
            // fixture DOM (the module early-returned at boot).
            await evaluate(
                client,
                `atcSettings.setModule('language-buttons', { enabled: false })`,
                ctxId
            );
            await sleep(800);
            await evaluate(
                client,
                `atcSettings.setModule('language-buttons', { enabled: true })`,
                ctxId
            );
            out.buttonsRendered = await waitFor(
                client,
                `document.querySelectorAll('#select-lang .btn').length`,
                ctxId,
                15000
            );
            out.cogPresent = await evaluate(
                client,
                `!!document.querySelector('#select-lang .glyphicon-cog, #select-lang button.glyphicon')`,
                ctxId
            ).catch((e) => `ERROR: ${e.message}`);
            // Teardown: disabling must remove every injected node.
            await evaluate(
                client,
                `atcSettings.setModule('language-buttons', { enabled: false })`,
                ctxId
            );
            await sleep(800);
            out.buttonsRemoved = await evaluate(
                client,
                `document.querySelectorAll('#select-lang .btn').length === 0`,
                ctxId
            ).catch((e) => `ERROR: ${e.message}`);
            await evaluate(
                client,
                `document.getElementById('select-lang')?.remove()`,
                ctxId
            ).catch(() => {});
            await evaluate(
                client,
                `atcSettings.setModule('language-buttons', { enabled: true })`,
                ctxId
            ).catch(() => {});
        } catch (error) {
            out.error = error.message;
        }
    } else {
        out.error = 'no isolated context';
    }
    results.languageButtonsFixture = out;
    console.log('--- languageButtonsFixture ---');
    console.log(JSON.stringify(out, null, 2));
    judge('languageButtonsFixture', 'buttonsRendered', out.buttonsRendered, {});
    judge('languageButtonsFixture', 'buttonsRemoved', out.buttonsRemoved, {});
    client.ws.close();
    await fetch(`http://127.0.0.1:${PORT}/json/close/${target.id}`).catch(() => {});
}

// 8. all-open real-click check: drive an actual mouse click on the
//    全ての問題 tab and verify the service worker opens one tab per
//    official task. First run stubs fetch to fail, proving the
//    failure label is shown and the control stays retryable; then
//    the real fetch path opens the real task tabs.
{
    const target = await openPage('https://atcoder.jp/contests/abc350/tasks');
    await sleep(2500);
    const client = connect(target.webSocketDebuggerUrl);
    await client.ready;
    await client.send('Runtime.enable');
    await client.send('Page.enable');
    await client.send('Page.reload', { ignoreCache: true });
    const ctxId = await isolatedContext(client);
    const out = {};
    const linkExpr = `[...document.querySelectorAll('.nav.nav-tabs a')].find(a => a.textContent.includes('全ての問題'))`;
    const labelExpr = `(() => { const a = ${linkExpr}; return a ? a.textContent : null; })()`;

    async function realClick() {
        const rect = await evaluate(
            client,
            `(() => { const a = ${linkExpr}; if (!a) return null; const r = a.getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + r.height / 2 }; })()`,
            ctxId
        );
        if (!rect) return false;
        await client.send('Input.dispatchMouseEvent', {
            type: 'mousePressed',
            x: rect.x,
            y: rect.y,
            button: 'left',
            clickCount: 1,
        });
        await client.send('Input.dispatchMouseEvent', {
            type: 'mouseReleased',
            x: rect.x,
            y: rect.y,
            button: 'left',
            clickCount: 1,
        });
        return true;
    }

    async function targetIds() {
        const list = await fetch(`http://127.0.0.1:${PORT}/json/list`).then((r) =>
            r.json()
        );
        return new Set(list.map((t) => t.id));
    }

    async function closeNewTabs(before) {
        const after = await targetIds();
        const fresh = [...after].filter((id) => !before.has(id));
        for (const id of fresh) {
            await fetch(`http://127.0.0.1:${PORT}/json/close/${id}`).catch(() => {});
        }
        return fresh.length;
    }

    if (ctxId !== null) {
        try {
            await evaluate(
                client,
                `atcSettings.setModule('all-open', { enabled: true })`,
                ctxId
            );
            const linkReady = await waitFor(client, `!!(${linkExpr})`, ctxId, 15000);
            out.linkPresent = linkReady === true;

            // --- failure path: stub the tasks fetch to 500 ---
            await evaluate(
                client,
                `(() => {
                    window.__atcOrigFetch = window.fetch;
                    window.fetch = (url, opts) => {
                        if (String(url).includes('/contests/abc350/tasks')) {
                            return Promise.resolve(new Response('boom', { status: 500 }));
                        }
                        return window.__atcOrigFetch(url, opts);
                    };
                    return true;
                })()`,
                ctxId
            );
            const beforeFail = await targetIds();
            await realClick();
            const failLabel = await waitFor(
                client,
                `(() => { const t = ${labelExpr}; return t && t.includes('失敗') ? t : null; })()`,
                ctxId,
                20000
            );
            out.failLabel = failLabel;
            out.failOpenedTabs = (await targetIds()).size - beforeFail.size;
            expectProbe('allOpenClick', 'failLabelShown', false);
            expectProbe('allOpenClick', 'failOpenedNoTabs', false);
            judge('allOpenClick', 'failLabelShown', typeof failLabel === 'string', {});
            judge('allOpenClick', 'failOpenedNoTabs', out.failOpenedTabs === 0, {});

            // --- success path: restore fetch, real click again ---
            await evaluate(client, `window.fetch = window.__atcOrigFetch; true`, ctxId);
            const beforeOk = await targetIds();
            await realClick();
            const okLabel = await waitFor(
                client,
                `(() => { const t = ${labelExpr}; return t && /\\d+件オープン/.test(t) ? t : null; })()`,
                ctxId,
                40000
            );
            out.okLabel = okLabel;
            const newTabs = (await targetIds()).size - beforeOk.size;
            out.newTabs = newTabs;
            const m = okLabel && /(\d+)\/\d+件オープン|(\d+)件オープン/.exec(okLabel);
            const claimed = m ? Number(m[1] || m[2]) : null;
            out.claimedCount = claimed;
            expectProbe('allOpenClick', 'okLabelCount', false);
            expectProbe('allOpenClick', 'tabCountMatches', false);
            judge(
                'allOpenClick',
                'okLabelCount',
                claimed !== null && claimed > 0,
                {}
            );
            judge(
                'allOpenClick',
                'tabCountMatches',
                claimed !== null && newTabs === claimed,
                {}
            );
            await closeNewTabs(beforeOk);
        } catch (error) {
            out.error = error.message;
        }
    } else {
        out.error = 'no isolated context';
        for (const p of ['failLabelShown', 'failOpenedNoTabs', 'okLabelCount', 'tabCountMatches']) {
            expectProbe('allOpenClick', p, false);
        }
    }
    results.allOpenClick = out;
    console.log('--- allOpenClick ---');
    console.log(JSON.stringify(out, null, 2));
    client.ws.close();
    await fetch(`http://127.0.0.1:${PORT}/json/close/${target.id}`).catch(() => {});
}

// 9. user-colorizer fixture: fabricate a submissions table + stub
//    /ranking and /users/*/history/json on a public contest page,
//    pushState into the module's path scope, cycle the module
//    off/on, and verify crown/dot/class rendering plus teardown.
{
    const target = await openPage('https://atcoder.jp/contests/abc350/tasks');
    await sleep(2500);
    const client = connect(target.webSocketDebuggerUrl);
    await client.ready;
    await client.send('Runtime.enable');
    await client.send('Page.enable');
    await client.send('Page.reload', { ignoreCache: true });
    const ctxId = await isolatedContext(client);
    const out = {};
    const PROBES = ['aCrownAndClass', 'bDotNoCrown', 'cOutOfRankDot', 'teardownClean'];
    if (ctxId !== null) {
        for (const p of PROBES) expectProbe('userColorizerFixture', p, false);
        try {
            await waitFor(client, '!!document.body', ctxId, 15000);
            await evaluate(
                client,
                `(() => {
                    history.pushState({}, '', '/contests/abc350/submissions');
                    const pads = Array.from({ length: 120 }, (_, i) =>
                        '<div class="username"><span>pad' + i + '</span></div>').join('');
                    window.__atcUcRanking =
                        '<html><body><div class="username"><span>fixture_a</span></div>' +
                        pads +
                        '<div class="username"><span>fixture_b</span></div></body></html>';
                    window.__atcUcHistories = {
                        fixture_a: [{ NewRating: 2000 }],
                        fixture_b: [{ NewRating: 500 }],
                        fixture_c: [{ NewRating: 1700 }],
                    };
                    const table = document.createElement('div');
                    table.className = 'table-responsive';
                    table.innerHTML = '<table><tbody><tr>' +
                        '<td><a href="/users/fixture_a">fixture_a</a></td>' +
                        '<td><a href="/users/fixture_b">fixture_b</a></td>' +
                        '<td><a href="/users/fixture_c">fixture_c</a></td>' +
                        '</tr></tbody></table>';
                    document.body.appendChild(table);
                    window.__atcUcOrigFetch = window.fetch;
                    window.fetch = (url, opts) => {
                        const u = String(url);
                        if (u === '/ranking' || u.endsWith('/ranking')) {
                            return Promise.resolve(new Response(window.__atcUcRanking, { status: 200 }));
                        }
                        const m = /^\\/users\\/([^/]+)\\/history\\/json/.exec(u);
                        if (m && window.__atcUcHistories[m[1]]) {
                            return Promise.resolve(new Response(
                                JSON.stringify(window.__atcUcHistories[m[1]]),
                                { status: 200, headers: { 'Content-Type': 'application/json' } }
                            ));
                        }
                        return window.__atcUcOrigFetch(url, opts);
                    };
                    for (const key of Object.keys(localStorage)) {
                        if (key.startsWith('atc.user-colorizer') || key.startsWith('rating-fixture')) {
                            localStorage.removeItem(key);
                        }
                    }
                    return true;
                })()`,
                ctxId
            );
            out.fixture = true;
            await evaluate(
                client,
                `atcSettings.setModule('user-colorizer', { enabled: false })`,
                ctxId
            );
            await sleep(800);
            await evaluate(
                client,
                `atcSettings.setModule('user-colorizer', { enabled: true })`,
                ctxId
            );
            const aOk = await waitFor(
                client,
                `(() => { const a = document.querySelector('a[href="/users/fixture_a"]'); return a && a.classList.contains('user-yellow') && !!document.querySelector('img[src*="crown_champion"]'); })()`,
                ctxId,
                30000
            );
            out.aCrownAndClass = aOk === true;
            const bOk = await evaluate(
                client,
                `(() => {
                    const a = document.querySelector('a[href="/users/fixture_b"]');
                    if (!a || !a.classList.contains('user-brown')) return false;
                    const prev = a.previousElementSibling;
                    return prev && prev.tagName === 'SPAN' &&
                        !document.querySelector('img[src*="crown_bronze"]');
                })()`,
                ctxId
            ).catch((e) => `ERROR: ${e.message}`);
            out.bDotNoCrown = bOk === true;
            const cOk = await evaluate(
                client,
                `(() => {
                    const a = document.querySelector('a[href="/users/fixture_c"]');
                    if (!a || !a.classList.contains('user-blue')) return false;
                    const prev = a.previousElementSibling;
                    return prev && prev.tagName === 'SPAN';
                })()`,
                ctxId
            ).catch((e) => `ERROR: ${e.message}`);
            out.cOutOfRankDot = cOk === true;
            // Teardown must remove every class/node the module added.
            await evaluate(
                client,
                `atcSettings.setModule('user-colorizer', { enabled: false })`,
                ctxId
            );
            await sleep(800);
            out.teardownClean = await evaluate(
                client,
                `document.querySelectorAll('a.user-yellow, a.user-brown, a.user-blue, a.user-red, img[src*="crown"]').length === 0`,
                ctxId
            ).catch((e) => `ERROR: ${e.message}`);
            for (const p of PROBES) {
                judge('userColorizerFixture', p, out[p], {});
            }
            await evaluate(
                client,
                `window.fetch = window.__atcUcOrigFetch; document.querySelector('.table-responsive')?.remove(); history.pushState({}, '', '/contests/abc350/tasks'); atcSettings.setModule('user-colorizer', { enabled: true }).catch(() => {});`,
                ctxId
            ).catch(() => {});
        } catch (error) {
            out.error = error.message;
        }
    } else {
        out.error = 'no isolated context';
        for (const p of PROBES) expectProbe('userColorizerFixture', p, false);
    }
    results.userColorizerFixture = out;
    console.log('--- userColorizerFixture ---');
    console.log(JSON.stringify(out, null, 2));
    client.ws.close();
    await fetch(`http://127.0.0.1:${PORT}/json/close/${target.id}`).catch(() => {});
}

// 10. result-notifier fixture: seed a WJ entry in localStorage, stub
//     the status/json + submission endpoints, and verify exactly one
//     verdict toast appears, WJ stays silent, no duplicate fires on
//     the next poll, and click dismisses.
{
    const target = await openPage('https://atcoder.jp/contests/abc350/tasks');
    await sleep(2500);
    const client = connect(target.webSocketDebuggerUrl);
    await client.ready;
    await client.send('Runtime.enable');
    await client.send('Page.enable');
    await client.send('Page.reload', { ignoreCache: true });
    const ctxId = await isolatedContext(client);
    const out = {};
    const PROBES = ['singleVerdictToast', 'wjSilent', 'noDuplicate', 'dismissWorks'];
    if (ctxId !== null) {
        for (const p of PROBES) expectProbe('resultNotifierFixture', p, false);
        try {
            await waitFor(client, '!!document.body', ctxId, 15000);
            await evaluate(
                client,
                `(() => {
                    window.__atcRnOrigFetch = window.fetch;
                    window.fetch = (url, opts) => {
                        const u = String(url);
                        if (u.includes('/submissions/me/status/json')) {
                            return Promise.resolve(new Response(JSON.stringify({
                                Result: {
                                    '990001': { Html: '<span>AC</span><div>12 ms</div><div>3 KB</div>' },
                                    '990002': { Html: '<span>WJ</span>' },
                                },
                            }), { status: 200, headers: { 'Content-Type': 'application/json' } }));
                        }
                        if (/\\/submissions\\/990001$/.test(u)) {
                            return Promise.resolve(new Response(
                                '<html><body><table><tr><td>1</td><td><a href="/contests/abc350/tasks/abc350_a">A - Past ABCs</a></td></tr></table></body></html>',
                                { status: 200 }
                            ));
                        }
                        return window.__atcRnOrigFetch(url, opts);
                    };
                    localStorage.setItem('atc.result-notifier-wj', JSON.stringify({
                        abc350: { ID: ['990001', '990002'], lastFetchedAt: String(Date.now()) },
                    }));
                    window.dispatchEvent(new Event('focus'));
                    return true;
                })()`,
                ctxId
            );
            out.seeded = true;
            const toast = await waitFor(
                client,
                `(() => {
                    const t = document.querySelector('.atc-result-notification');
                    return t && t.textContent.includes('AC') && t.textContent.includes('990001') ? t.textContent : null;
                })()`,
                ctxId,
                30000
            );
            out.toastText = toast;
            out.singleVerdictToast =
                typeof toast === 'string' &&
                (await evaluate(
                    client,
                    `document.querySelectorAll('.atc-result-notification').length`,
                    ctxId
                )) === 1;
            // One more poll cycle: the AC id is gone from wjJson, the
            // WJ id stays silent, and no second toast appears.
            await sleep(6000);
            const wjAfter = await evaluate(
                client,
                `(() => { try { return JSON.parse(localStorage.getItem('atc.result-notifier-wj')).abc350.ID; } catch { return null; } })()`,
                ctxId
            ).catch((e) => `ERROR: ${e.message}`);
            out.wjIdsAfter = wjAfter;
            out.wjSilent =
                Array.isArray(wjAfter) &&
                wjAfter.length === 1 &&
                wjAfter[0] === '990002' &&
                (await evaluate(
                    client,
                    `document.querySelectorAll('.atc-result-notification').length`,
                    ctxId
                )) === 1;
            out.noDuplicate = out.wjSilent;
            // Dismiss: clicking the toast removes it.
            await evaluate(
                client,
                `document.querySelector('.atc-result-notification')?.click(); true`,
                ctxId
            );
            await sleep(300);
            out.dismissWorks = await evaluate(
                client,
                `document.querySelectorAll('.atc-result-notification').length === 0`,
                ctxId
            ).catch((e) => `ERROR: ${e.message}`);
            for (const p of PROBES) {
                judge('resultNotifierFixture', p, out[p], {});
            }
            await evaluate(
                client,
                `window.fetch = window.__atcRnOrigFetch; localStorage.removeItem('atc.result-notifier-wj');`,
                ctxId
            ).catch(() => {});
        } catch (error) {
            out.error = error.message;
        }
    } else {
        out.error = 'no isolated context';
        for (const p of PROBES) expectProbe('resultNotifierFixture', p, false);
    }
    results.resultNotifierFixture = out;
    console.log('--- resultNotifierFixture ---');
    console.log(JSON.stringify(out, null, 2));
    client.ws.close();
    await fetch(`http://127.0.0.1:${PORT}/json/close/${target.id}`).catch(() => {});
}

// Negative control: ATC_CDP_NEGATIVE=1 forces one guaranteed-FAIL
// verdict so the nonzero exit path can be exercised on demand.
if (process.env.ATC_CDP_NEGATIVE === '1') {
    judge('selftest', 'negativeControl', false, {});
}

// Any expected probe that never reached judge() is a failure —
// unexecuted probes can never count as PASS.
for (const [key, optional] of expectedProbes) {
    if (!judgedProbes.has(key)) {
        const dot = key.lastIndexOf('.');
        verdicts.push({
            page: key.slice(0, dot),
            probe: key.slice(dot + 1),
            ok: false,
            optional,
            value: 'MISSING: probe never executed',
        });
    }
}

console.log(JSON.stringify(results, null, 2));

const failed = verdicts.filter((v) => !v.ok && !v.optional);
const skipped = verdicts.filter((v) => !v.ok && v.optional);
for (const v of verdicts) {
    const tag = v.ok ? 'PASS' : v.optional ? 'NOT_RUN' : 'FAIL';
    console.log(`${tag} ${v.page}.${v.probe} = ${JSON.stringify(v.value)}`);
}
if (skipped.length) {
    console.log(`${skipped.length} probe(s) NOT_RUN (auth-required, recorded only)`);
}
console.log(failed.length ? `FAIL (${failed.length})` : 'PASS');
process.exit(failed.length ? 1 : 0);
