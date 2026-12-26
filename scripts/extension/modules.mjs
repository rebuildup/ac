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

// 1. Contest tasks page: problem-nav (merged dropdown + open-all),
//    difficulty-display.
await checkPage(
    'tasks',
    'https://atcoder.jp/contests/abc350/tasks',
    {
        dropdownMenuItems: {
            expr: `document.querySelectorAll('.atcoder-dropdown-tasks .dropdown-menu li').length`,
            timeout: 20000,
        },
        openAllItem: {
            expr: `!!document.querySelector('.atcoder-dropdown-tasks .dropdown-menu li.atc-pn-openall a')`,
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
            // Explicit-operation contract: expansion happens ONLY on a
            // per-link「解説を表示」click — scrolling must never fetch.
            // Click the first enabled control once (waitFor re-polls
            // this expr, so the click must be idempotent: a clicked
            // button is disabled or relabeled and is skipped), then
            // wait for the injected content node.
            expr: `(async () => { const b = [...document.querySelectorAll('.atc-editorial-expand')].find(x => !x.disabled && x.textContent === '解説を表示'); if (b) b.click(); await new Promise(r => setTimeout(r, 8000)); return document.querySelectorAll('.atc-editorial-content').length; })()`,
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

// 6. OFF check: disable problem-nav via settings, reload tasks page.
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
                `atcSettings.setModule('problem-nav', { enabled: false })`,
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
        expectProbe('offCheck', 'openAllItemAbsent', false);
        await sleep(500);
        results.offCheck = {
            dropdownAbsent: await evaluate(
                client,
                `!document.querySelector('.atcoder-dropdown-tasks')`,
                ctxId
            ).catch((e) => `ERROR: ${e.message}`),
            openAllItemAbsent: await evaluate(
                client,
                `!document.querySelector('.atcoder-dropdown-tasks .dropdown-menu li.atc-pn-openall')`,
                ctxId
            ).catch((e) => `ERROR: ${e.message}`),
        };
        judge('offCheck', 'dropdownAbsent', results.offCheck.dropdownAbsent, {});
        judge('offCheck', 'openAllItemAbsent', results.offCheck.openAllItemAbsent, {});
        // Re-enable for cleanliness.
        await evaluate(
            client,
            `atcSettings.setModule('problem-nav', { enabled: true, mode: 'list-open' })`,
            ctxId
        ).catch(() => {});
    } else {
        expectProbe('offCheck', 'dropdownAbsent', false);
        expectProbe('offCheck', 'openAllItemAbsent', false);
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
    for (const p of ['buttonsRendered', 'buttonsRemoved']) {
        expectProbe('languageButtonsFixture', p, false);
    }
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

// 8. problem-nav open-all real-click checks: the merged module puts
//    the bulk-open action inside the hover dropdown
//    (li.atc-pn-openall), fed by the tasks document fetched once at
//    init. Drive actual mouse clicks — hover the 問題 tab first so
//    the CSS :hover menu becomes visible — and verify the service
//    worker opens exactly the official task set, never a
//    self-reported count. Covers failure -> retry item, an
//    independent URL-set comparison, the contest-top and
//    individual-problem pages, the >20 cap, and a genuine partial
//    open (worker opens a subset, module must show the N/M label).
//    Every probe is registered before any work so an early exception
//    reports MISSING rather than silently skipping.
const NAV_CONTEST = 'abc350';
const NAV_TAB_SEL = '.atcoder-dropdown-tasks';
const OPEN_ALL_SEL =
    '.atcoder-dropdown-tasks .dropdown-menu li.atc-pn-openall a';
const RETRY_SEL =
    '.atcoder-dropdown-tasks .dropdown-menu li.atc-pn-retry a';
const NAV_PROBES = [
    'retryShown',
    'failOpenedNoTabs',
    'okLabelCount',
    'tabUrlsMatchTasks',
    'overLimitCapped',
    'partialLabelShown',
    'topPageOpensTasks',
    'problemPageOpensTasks',
];
for (const p of NAV_PROBES) expectProbe('problemNavClick', p, false);

// Independent expectation: fetch the official tasks page from Node
// (no page context, no module code) and collect the task URLs in
// document order, capped the same way the module caps.
async function expectedTaskUrls(contest) {
    const res = await fetch(`https://atcoder.jp/contests/${contest}/tasks`);
    if (!res.ok) throw new Error(`tasks fetch: ${res.status}`);
    const html = await res.text();
    const re = new RegExp(
        `href="(/contests/${contest}/tasks/[^"/?#]+)"`,
        'g'
    );
    const seen = new Set();
    const urls = [];
    for (const m of html.matchAll(re)) {
        const u = `https://atcoder.jp${m[1]}`;
        if (seen.has(u)) continue;
        seen.add(u);
        urls.push(u);
        if (urls.length >= 20) break;
    }
    return urls;
}

async function problemNavSession(url) {
    const target = await openPage(url);
    await sleep(2500);
    const client = connect(target.webSocketDebuggerUrl);
    await client.ready;
    await client.send('Runtime.enable');
    await client.send('Page.enable');
    await client.send('Page.reload', { ignoreCache: true });
    const ctxId = await isolatedContext(client);

    async function hoverTab() {
        const rect = await evaluate(
            client,
            `(() => { const t = document.querySelector('${NAV_TAB_SEL}'); if (!t) return null; const r = t.getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + r.height / 2 }; })()`,
            ctxId
        );
        if (!rect) return false;
        await client.send('Input.dispatchMouseEvent', {
            type: 'mouseMoved',
            x: rect.x,
            y: rect.y,
        });
        await sleep(400);
        return true;
    }

    // Real click on the first element matching sel inside the
    // hover-revealed dropdown.
    async function clickSel(sel) {
        if (!(await hoverTab())) return false;
        const rect = await evaluate(
            client,
            `(() => { const a = document.querySelector('${sel}'); if (!a) return null; const r = a.getBoundingClientRect(); return r.width > 0 ? { x: r.x + r.width / 2, y: r.y + r.height / 2 } : null; })()`,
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

    async function selText(sel) {
        return evaluate(
            client,
            `(() => { const a = document.querySelector('${sel}'); return a ? a.textContent : null; })()`,
            ctxId
        ).catch(() => null);
    }

    async function waitSel(sel, timeoutMs = 20000) {
        return waitFor(
            client,
            `!!document.querySelector('${sel}')`,
            ctxId,
            timeoutMs
        );
    }

    async function setNav(enabled, mode) {
        const patch = { enabled };
        if (mode) patch.mode = mode;
        await evaluate(
            client,
            `atcSettings.setModule('problem-nav', ${JSON.stringify(patch)})`,
            ctxId
        );
    }

    async function targetIds() {
        const list = await fetch(`http://127.0.0.1:${PORT}/json/list`).then((r) =>
            r.json()
        );
        return new Set(list.map((t) => t.id));
    }

    // New tabs can still report about:blank while they navigate;
    // poll until every fresh page target carries its final URL.
    async function newTabUrls(before) {
        const beforeSet = new Set(before);
        const deadline = Date.now() + 20000;
        let urls = [];
        for (;;) {
            const after = await fetch(`http://127.0.0.1:${PORT}/json/list`).then((r) =>
                r.json()
            );
            urls = after
                .filter((t) => t.type === 'page' && !beforeSet.has(t.id))
                .map((t) => t.url);
            const pending = urls.filter(
                (u) => !u.startsWith('http')
            );
            if (pending.length === 0 || Date.now() > deadline) return urls;
            await sleep(1000);
        }
    }

    async function closeNewTabs(before) {
        const after = await targetIds();
        for (const id of [...after].filter((id) => !before.has(id))) {
            await fetch(`http://127.0.0.1:${PORT}/json/close/${id}`).catch(() => {});
        }
    }

    return {
        target,
        client,
        ctxId,
        clickSel,
        selText,
        waitSel,
        setNav,
        targetIds,
        newTabUrls,
        closeNewTabs,
    };
}

const navOut = {};
let expectedTaskList = [];
try {
    expectedTaskList = await expectedTaskUrls(NAV_CONTEST);
    const expected = expectedTaskList;
    navOut.expectedCount = expected.length;

    // Stub helpers evaluated inside the page's isolated world.
    const STUB_FETCH_500 = `(() => {
        window.__atcOrigFetch = window.fetch;
        window.fetch = (url, opts) => {
            if (String(url).includes('/contests/${NAV_CONTEST}/tasks')) {
                return Promise.resolve(new Response('boom', { status: 500 }));
            }
            return window.__atcOrigFetch(url, opts);
        };
        return true;
    })()`;
    const STUB_FETCH_25 = `(() => {
        window.__atcOrigFetch = window.fetch;
        const links = Array.from({ length: 25 }, (_, i) =>
            '<a href="/contests/${NAV_CONTEST}/tasks/t' +
            String(i).padStart(2, '0') + '">t</a>').join('');
        window.fetch = (url, opts) => {
            if (String(url).includes('/contests/${NAV_CONTEST}/tasks')) {
                // Plain object: Response.url is read-only and empty
                // for synthetic responses, but the module validates
                // the final URL.
                return Promise.resolve({
                    ok: true,
                    url: 'https://atcoder.jp/contests/${NAV_CONTEST}/tasks',
                    text: async () =>
                        '<html><body>' + links + '</body></html>',
                });
            }
            return window.__atcOrigFetch(url, opts);
        };
        return true;
    })()`;
    const RESTORE_FETCH = `window.fetch = window.__atcOrigFetch; true`;
    const STUB_SEND_SLICE = `(() => {
        window.__atcOrigSend = chrome.runtime.sendMessage.bind(chrome.runtime);
        chrome.runtime.sendMessage = (msg) => {
            if (msg && msg.type === 'atc-open-tabs' && Array.isArray(msg.urls)) {
                return window.__atcOrigSend({
                    type: msg.type,
                    urls: msg.urls.slice(0, 3),
                });
            }
            return window.__atcOrigSend(msg);
        };
        return chrome.runtime.sendMessage !== window.__atcOrigSend;
    })()`;
    const RESTORE_SEND = `chrome.runtime.sendMessage = window.__atcOrigSend; true`;

    // Re-init the module so its init-time fetch runs under the
    // currently installed stub.
    async function reinitNav(s) {
        await s.setNav(false);
        await sleep(1200);
        await s.setNav(true, 'list-open');
    }

    // --- tasks page: failure->retry, URL-set equality, cap, partial ---
    {
        const s = await problemNavSession(
            `https://atcoder.jp/contests/${NAV_CONTEST}/tasks`
        );
        navOut.tasks = { url: s.target.url, contextFound: s.ctxId !== null };
        if (s.ctxId !== null) {
            await s.setNav(true, 'list-open');
            navOut.tasks.openAllReady =
                (await s.waitSel(OPEN_ALL_SEL, 20000)) === true;

            // Failure path: the tasks fetch is stubbed to 500 and the
            // module re-inits; the dropdown must show the retry item
            // and clicking it must not open tabs.
            await evaluate(s.client, STUB_FETCH_500, s.ctxId);
            await reinitNav(s);
            navOut.tasks.retryShown =
                (await s.waitSel(RETRY_SEL, 20000)) === true;
            const beforeFail = await s.targetIds();
            await s.clickSel(RETRY_SEL);
            await sleep(3000);
            navOut.tasks.failLabel = await s.selText(RETRY_SEL);
            navOut.tasks.failNewTabs = (await s.newTabUrls(beforeFail)).length;

            // Retry with the real fetch: the menu populates and the
            // opened tab URL set must equal the independently fetched
            // official task set.
            await evaluate(s.client, RESTORE_FETCH, s.ctxId);
            await s.clickSel(RETRY_SEL);
            await s.waitSel(OPEN_ALL_SEL, 30000);
            const beforeOk = await s.targetIds();
            await s.clickSel(OPEN_ALL_SEL);
            const okLabel = await waitFor(
                s.client,
                `(() => { const t = document.querySelector('${OPEN_ALL_SEL}'); return t && /件オープン済み/.test(t.textContent) ? t.textContent : null; })()`,
                s.ctxId,
                60000
            );
            navOut.tasks.okLabel = okLabel;
            const openedUrls = await s.newTabUrls(beforeOk);
            navOut.tasks.openedCount = openedUrls.length;
            const expectedSet = new Set(expected);
            const openedSet = new Set(openedUrls);
            navOut.tasks.urlSetsEqual =
                openedSet.size === expectedSet.size &&
                [...openedSet].every((u) => expectedSet.has(u));
            navOut.tasks.unexpectedUrls = openedUrls.filter(
                (u) => !expectedSet.has(u)
            );
            await s.closeNewTabs(beforeOk);

            // Over-limit: stub the tasks fetch with 25 synthetic task
            // links; the module and the worker must both cap at 20.
            await evaluate(s.client, STUB_FETCH_25, s.ctxId);
            await reinitNav(s);
            await s.waitSel(OPEN_ALL_SEL, 20000);
            const beforeCap = await s.targetIds();
            await s.clickSel(OPEN_ALL_SEL);
            const capLabel = await waitFor(
                s.client,
                `(() => { const t = document.querySelector('${OPEN_ALL_SEL}'); return t && /（(?:20件オープン済み|20\\/\\d+件)）/.test(t.textContent) ? t.textContent : null; })()`,
                s.ctxId,
                60000
            );
            const capUrls = await s.newTabUrls(beforeCap);
            // Only the synthetic task URLs prove the cap; unrelated
            // page targets (stray tabs on a shared debug Chrome) must
            // not count against it.
            const capTaskRe = new RegExp(
                `/contests/${NAV_CONTEST}/tasks/t\\d\\d$`
            );
            const capTaskUrls = capUrls.filter((u) => capTaskRe.test(u));
            navOut.tasks.overLimitLabel = capLabel;
            navOut.tasks.overLimitTabs = capTaskUrls.length;
            navOut.tasks.overLimitStrayTabs =
                capUrls.length - capTaskUrls.length;
            await s.closeNewTabs(beforeCap);
            await evaluate(s.client, RESTORE_FETCH, s.ctxId);
            await reinitNav(s);
            await s.waitSel(OPEN_ALL_SEL, 30000);

            // Partial failure: truncate the URL list inside the real
            // sendMessage path so the worker opens a subset; the label
            // must report opened/total, not pretend full success.
            await evaluate(s.client, STUB_SEND_SLICE, s.ctxId);
            const beforePart = await s.targetIds();
            await s.clickSel(OPEN_ALL_SEL);
            const partLabel = await waitFor(
                s.client,
                `(() => { const t = document.querySelector('${OPEN_ALL_SEL}'); return t && /\\/\\d+件\\）/.test(t.textContent) ? t.textContent : null; })()`,
                s.ctxId,
                60000
            );
            const partUrls = await s.newTabUrls(beforePart);
            navOut.tasks.partialLabel = partLabel;
            navOut.tasks.partialTabs = partUrls.length;
            navOut.tasks.sendMessageStubbed = partLabel !== null;
            await s.closeNewTabs(beforePart);
            await evaluate(s.client, RESTORE_SEND, s.ctxId);
        }
        s.client.ws.close();
        await fetch(`http://127.0.0.1:${PORT}/json/close/${s.target.id}`).catch(() => {});
    }

    // --- contest top page and individual problem page ---
    for (const [key, path] of [
        ['topPageOpensTasks', `/contests/${NAV_CONTEST}`],
        ['problemPageOpensTasks', `/contests/${NAV_CONTEST}/tasks/${NAV_CONTEST}_a`],
    ]) {
        const s = await problemNavSession(`https://atcoder.jp${path}`);
        navOut[key] = { url: s.target.url, contextFound: s.ctxId !== null };
        if (s.ctxId !== null) {
            await s.setNav(true, 'list-open');
            const ready = await s.waitSel(OPEN_ALL_SEL, 30000);
            navOut[key].linkPresent = ready === true;
            const before = await s.targetIds();
            if (ready === true) {
                await s.clickSel(OPEN_ALL_SEL);
                const label = await waitFor(
                    s.client,
                    `(() => { const t = document.querySelector('${OPEN_ALL_SEL}'); return t && /件オープン済み/.test(t.textContent) ? t.textContent : null; })()`,
                    s.ctxId,
                    60000
                );
                const urls = await s.newTabUrls(before);
                const expectedSet = new Set(expected);
                navOut[key].label = label;
                navOut[key].openedCount = urls.length;
                navOut[key].urlsMatch =
                    urls.length === expected.length &&
                    urls.every((u) => expectedSet.has(u));
                await s.closeNewTabs(before);
            }
        }
        s.client.ws.close();
        await fetch(`http://127.0.0.1:${PORT}/json/close/${s.target.id}`).catch(() => {});
    }
} catch (error) {
    navOut.error = error.message;
}
results.problemNavClick = navOut;
console.log('--- problemNavClick ---');
console.log(JSON.stringify(navOut, null, 2));

const t = navOut.tasks || {};
judge('problemNavClick', 'retryShown', t.retryShown === true, {});
judge('problemNavClick', 'failOpenedNoTabs', t.failNewTabs === 0, {});
judge(
    'problemNavClick',
    'okLabelCount',
    typeof t.okLabel === 'string' && /[1-9]\d*件オープン済み/.test(t.okLabel),
    {}
);
judge('problemNavClick', 'tabUrlsMatchTasks', t.urlSetsEqual === true, {});
judge(
    'problemNavClick',
    'overLimitCapped',
    t.overLimitTabs === 20 &&
        /（(?:20件オープン済み|20\/\d+件)）/.test(t.overLimitLabel || ''),
    {}
);
// Negative control for the cap-label judgment: the accepted forms
// must reject a retry label, a wrong count, and the bare partial
// regex alone must NOT match a clean 20/20 success — proving the
// suite distinguishes full success from partial success.
{
    const CAP_LABEL_OK = /（(?:20件オープン済み|20\/\d+件)）/;
    const PARTIAL_ONLY = /\(20\/\d+件\)/;
    judge(
        'problemNavClick',
        'capLabelNegativeControl',
        CAP_LABEL_OK.test('すべて開く（20件オープン済み）') === true &&
            CAP_LABEL_OK.test('すべて開く（20/25件）') === true &&
            CAP_LABEL_OK.test('すべて開く（失敗・再試行）') === false &&
            CAP_LABEL_OK.test('すべて開く（19件オープン済み）') === false &&
            PARTIAL_ONLY.test('すべて開く（20件オープン済み）') === false,
        {}
    );
}
judge(
    'problemNavClick',
    'partialLabelShown',
    t.sendMessageStubbed === true &&
        typeof t.partialLabel === 'string' &&
        /\/\d+件\）/.test(t.partialLabel) &&
        t.partialTabs === 3,
    {}
);
judge('problemNavClick', 'topPageOpensTasks', navOut.topPageOpensTasks?.urlsMatch === true, {});
judge('problemNavClick', 'problemPageOpensTasks', navOut.problemPageOpensTasks?.urlsMatch === true, {});

// 8b. problem-nav OFF->ON race: the tasks fetch now happens at init,
//     so hold it, cycle the module off and on while it is in flight,
//     then release the stale responses. The stale continuation must
//     not fill the rebuilt menu; the live generation must still list
//     tasks and open the real task set on click.
{
    const RACE_PROBES = [
        'staleFetchNoTabs',
        'menuRebuilt',
        'openAfterRaceOpens',
    ];
    for (const p of RACE_PROBES) expectProbe('problemNavRace', p, false);
    const out = {};
    const s = await problemNavSession(
        `https://atcoder.jp/contests/${NAV_CONTEST}/tasks`
    );
    out.url = s.target.url;
    out.contextFound = s.ctxId !== null;
    if (s.ctxId !== null) {
        try {
            await s.setNav(false);
            await sleep(1200);
            // Hold every tasks fetch; release manually.
            await evaluate(
                s.client,
                `(() => {
                    window.__atcOrigFetch = window.fetch;
                    window.__atcHeldFetch = [];
                    window.fetch = (url, opts) => {
                        if (String(url).includes('/contests/${NAV_CONTEST}/tasks')) {
                            return new Promise((resolve, reject) => {
                                window.__atcHeldFetch.push(() =>
                                    window.__atcOrigFetch(url, opts).then(resolve, reject)
                                );
                            });
                        }
                        return window.__atcOrigFetch(url, opts);
                    };
                    return true;
                })()`,
                s.ctxId
            );
            // ON: the init fetch goes in flight (held).
            await s.setNav(true, 'list-open');
            const held = await waitFor(
                s.client,
                `window.__atcHeldFetch && window.__atcHeldFetch.length > 0`,
                s.ctxId,
                15000
            );
            out.fetchHeld = held === true;
            // OFF then ON again while both generations' fetches pend.
            await s.setNav(false);
            await sleep(1200);
            await s.setNav(true, 'list-open');
            await waitFor(
                s.client,
                `window.__atcHeldFetch && window.__atcHeldFetch.length > 1`,
                s.ctxId,
                15000
            );
            const before = await s.targetIds();
            // Release every held fetch; stale continuations must bail
            // on the disconnected menu.
            await evaluate(
                s.client,
                `(() => { const fns = window.__atcHeldFetch.splice(0); for (const fn of fns) fn(); return fns.length; })()`,
                s.ctxId
            );
            await sleep(3000);
            const staleUrls = await s.newTabUrls(before);
            out.staleTabCount = staleUrls.length;
            // The live generation's menu must be populated exactly
            // once: one open-all item, no retry item.
            out.menuRebuilt =
                (await evaluate(
                    s.client,
                    `(() => ({
                        openAll: document.querySelectorAll('${OPEN_ALL_SEL}').length,
                        retry: document.querySelectorAll('${RETRY_SEL}').length,
                        tabs: document.querySelectorAll('${NAV_TAB_SEL}').length,
                    }))()`,
                    s.ctxId
                ).catch(() => null)) || null;
            // Restore fetch and verify the live generation still opens
            // the real task set on a fresh click.
            await evaluate(s.client, `window.fetch = window.__atcOrigFetch; true`, s.ctxId);
            const beforeRetry = await s.targetIds();
            await s.clickSel(OPEN_ALL_SEL);
            const retryLabel = await waitFor(
                s.client,
                `(() => { const t = document.querySelector('${OPEN_ALL_SEL}'); return t && /件オープン済み/.test(t.textContent) ? t.textContent : null; })()`,
                s.ctxId,
                60000
            );
            const retryUrls = await s.newTabUrls(beforeRetry);
            const expectedSet = new Set(expectedTaskList);
            out.retryLabel = retryLabel;
            out.retryCount = retryUrls.length;
            out.retryUrlsMatch =
                retryUrls.length === expectedTaskList.length &&
                retryUrls.every((u) => expectedSet.has(u));
            await s.closeNewTabs(beforeRetry);
        } catch (error) {
            out.error = error.message;
        }
    } else {
        out.error = 'no isolated context';
    }
    s.client.ws.close();
    await fetch(`http://127.0.0.1:${PORT}/json/close/${s.target.id}`).catch(() => {});
    results.problemNavRace = out;
    console.log('--- problemNavRace ---');
    console.log(JSON.stringify(out, null, 2));
    judge('problemNavRace', 'staleFetchNoTabs', out.staleTabCount === 0, {});
    judge(
        'problemNavRace',
        'menuRebuilt',
        out.menuRebuilt &&
            out.menuRebuilt.openAll === 1 &&
            out.menuRebuilt.retry === 0 &&
            out.menuRebuilt.tabs === 1,
        {}
    );
    judge('problemNavRace', 'openAfterRaceOpens', out.retryUrlsMatch === true, {});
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
            const bOk = await waitFor(
                client,
                `(() => {
                    const a = document.querySelector('a[href="/users/fixture_b"]');
                    if (!a || !a.classList.contains('user-brown')) return false;
                    const prev = a.previousElementSibling;
                    return prev && prev.tagName === 'SPAN' &&
                        !document.querySelector('img[src*="crown_bronze"]');
                })()`,
                ctxId,
                30000
            );
            out.bDotNoCrown = bOk === true;
            const cOk = await waitFor(
                client,
                `(() => {
                    const a = document.querySelector('a[href="/users/fixture_c"]');
                    if (!a || !a.classList.contains('user-blue')) return false;
                    const prev = a.previousElementSibling;
                    return prev && prev.tagName === 'SPAN';
                })()`,
                ctxId,
                30000
            );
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
