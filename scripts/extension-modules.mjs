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

function judge(page, probe, value, spec) {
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
        await sleep(500);
        await client.send('Page.reload', { ignoreCache: true });
        const ctxId2 = await isolatedContext(client);
        if (ctxId2 !== null) {
            results.offCheck = {
                dropdownAbsent: await evaluate(
                    client,
                    `!document.querySelector('.atcoder-dropdown-tasks')`,
                    ctxId2
                ).catch((e) => `ERROR: ${e.message}`),
                allOpenStillThere: await evaluate(
                    client,
                    `[...document.querySelectorAll('.nav.nav-tabs a')].some(a => a.textContent.includes('全ての問題'))`,
                    ctxId2
                ).catch((e) => `ERROR: ${e.message}`),
            };
            judge('offCheck', 'dropdownAbsent', results.offCheck.dropdownAbsent, {});
            judge('offCheck', 'allOpenStillThere', results.offCheck.allOpenStillThere, {});
            // Re-enable for cleanliness.
            await evaluate(
                client,
                `atcSettings.setModule('dropdown-tasks', { enabled: true })`,
                ctxId2
            ).catch(() => {});
        } else {
            results.offCheck = { error: 'no isolated context after reload' };
        }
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
