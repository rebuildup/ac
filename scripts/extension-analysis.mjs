// extension-analysis.mjs — real-browser verification for the atc
// extension analysis/prediction/notification modules (#827) over CDP.
//
// Same preconditions as extension-modules.mjs: Chrome running with
// --remote-debugging-port and the extension loaded via
// Extensions.loadUnpacked. Probes both worlds: isolated content
// script (ac-predictor, result-notifier) and page MAIN world
// (standings-analysis, perf-graph) injected by background.js.
//
// Note: /contests/<c>/standings requires an AtCoder login, so the
// standings-analysis check fabricates a minimal `__vue__` standings
// object on a public contest page instead of using live data — it
// verifies the module's DOM/watch/render path end to end. Live
// standings data remains a real-account acceptance item.
//
// Usage: node scripts/extension-analysis.mjs <debug-port>

const PORT = process.argv[2];
if (!PORT) {
    console.error('usage: node scripts/extension-analysis.mjs <debug-port>');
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

async function openPage(url) {
    return fetch(`http://127.0.0.1:${PORT}/json/new?${encodeURIComponent(url)}`, {
        method: 'PUT',
    }).then((r) => r.json());
}

function contextsOf(client) {
    return client.events
        .filter((e) => e.method === 'Runtime.executionContextCreated')
        .map((e) => e.params.context);
}

async function isolatedContext(client, timeoutMs = 30000) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
        const contexts = contextsOf(client)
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

async function mainContext(client) {
    const contexts = contextsOf(client).filter(
        (c) => c.auxData && c.auxData.isDefault === true
    );
    return contexts.length ? contexts[contexts.length - 1].id : null;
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

const results = {};
const verdicts = []; // { section, probe, ok, value }
// Registered probes that never reach judge() are reported MISSING
// and fail — an unexecuted probe can never silently PASS.
const expectedProbes = new Set();
const judgedProbes = new Set();

function expectProbe(section, probe) {
    expectedProbes.add(`${section}.${probe}`);
}

function judge(section, probe, value) {
    expectProbe(section, probe);
    judgedProbes.add(`${section}.${probe}`);
    const ok =
        !(typeof value === 'string' && value.startsWith('ERROR:')) &&
        value !== null &&
        value !== false &&
        value !== 'SKIP: no context' &&
        value !== 'SKIP: no isolated context';
    verdicts.push({ section, probe, ok, value });
}

async function openAndReload(url) {
    const target = await openPage(url);
    await sleep(2500);
    const client = connect(target.webSocketDebuggerUrl);
    await client.ready;
    await client.send('Runtime.enable');
    await client.send('Page.enable');
    await client.send('Page.reload', { ignoreCache: true });
    return { target, client };
}

// 1. Contest tasks page: result-notifier container + ac-predictor
//    active flag (isolated world).
{
    const { target, client } = await openAndReload(
        'https://atcoder.jp/contests/abc350/tasks'
    );
    const ctxId = await isolatedContext(client);
    const out = { url: target.url, contextFound: ctxId !== null };
    expectProbe('tasks', 'notifierContainer');
    expectProbe('tasks', 'predictorActive');
    for (const [name, expr] of [
        ['notifierContainer', `!!document.getElementById('atc-result-notifier-container')`],
        ['predictorActive', `globalThis.__atcPredictorActive === true`],
    ]) {
        out[name] = ctxId === null
            ? 'SKIP: no isolated context'
            : await waitFor(client, expr, ctxId, 30000);
    }
    results.tasks = out;
    judge('tasks', 'notifierContainer', out.notifierContainer);
    judge('tasks', 'predictorActive', out.predictorActive);
    console.log('--- tasks ---');
    console.log(JSON.stringify(out, null, 2));
    client.ws.close();
    await fetch(`http://127.0.0.1:${PORT}/json/close/${target.id}`).catch(() => {});
}

// 2. standings-analysis (MAIN world): fabricate a minimal __vue__
//    standings object on a public contest page and verify the table.
{
    const { target, client } = await openAndReload(
        'https://atcoder.jp/contests/abc350/tasks'
    );
    await sleep(5000);
    const defId = await mainContext(client);
    const out = { url: target.url, mainContextFound: defId !== null };
    expectProbe('standingsAnalysis', 'moduleRegistered');
    expectProbe('standingsAnalysis', 'acsaTable');
    expectProbe('standingsAnalysis', 'acsaRows');
    if (defId !== null) {
        try {
            await evaluate(
                client,
                `(() => {
                    const host = document.createElement('div');
                    host.id = 'vue-standings';
                    document.body.appendChild(host);
                    host.__vue__ = {
                        standings: {
                            TaskInfo: [{ Assignment: 'A', TaskScreenName: 'a' }],
                            StandingsData: [
                                { UserScreenName: 'u1', UserIsDeleted: false, Competitions: 5, Rating: 2000, TaskResults: { a: { Score: 100, Penalty: 1 } } },
                                { UserScreenName: 'u2', UserIsDeleted: false, Competitions: 3, Rating: 1500, TaskResults: { a: { Score: 100, Penalty: 0 } } },
                                { UserScreenName: 'u3', UserIsDeleted: false, Competitions: 2, Rating: 0, TaskResults: { a: { Score: 0, Failure: 2 } } },
                            ],
                        },
                        filtered: false,
                        filteredStandings: null,
                        tries: [3],
                        ac: [2],
                        userScreenName: 'u1',
                        $watch(prop, cb) { cb(host.__vue__.standings, null); return () => {}; },
                    };
                    return 'stub installed';
                })()`,
                defId
            );
            out.moduleRegistered = await waitFor(
                client,
                `!!(window.__atcMainModules && window.__atcMainModules['standings-analysis'])`,
                defId,
                30000
            );
            out.acsaTable = await waitFor(
                client,
                `!!document.getElementById('acsa-table')`,
                defId,
                30000
            );
            out.acsaRows = await evaluate(
                client,
                `document.querySelectorAll('#acsa-table tbody tr').length`,
                defId
            ).catch((e) => `ERROR: ${e.message}`);
            out.acsaSolveRate = await evaluate(
                client,
                `document.querySelector('#acsa-table tbody tr:nth-child(2) td:nth-child(4)')?.textContent`,
                defId
            ).catch((e) => `ERROR: ${e.message}`);
        } catch (error) {
            out.error = error.message;
        }
    }
    results.standingsAnalysis = out;
    judge('standingsAnalysis', 'moduleRegistered', out.moduleRegistered);
    judge('standingsAnalysis', 'acsaTable', out.acsaTable);
    judge(
        'standingsAnalysis',
        'acsaRows',
        typeof out.acsaRows === 'number' && out.acsaRows >= 3
            ? true
            : out.acsaRows
    );
    console.log('--- standingsAnalysis ---');
    console.log(JSON.stringify(out, null, 2));
    client.ws.close();
    await fetch(`http://127.0.0.1:${PORT}/json/close/${target.id}`).catch(() => {});
}

// 3. User rating graph: perf-graph (MAIN world) + ac-predictor
//    estimator elements (isolated world).
{
    const { target, client } = await openAndReload(
        'https://atcoder.jp/users/tourist?graph=rating'
    );
    const ctxId = await isolatedContext(client);
    const defId = await mainContext(client);
    const out = { url: target.url, contextFound: ctxId !== null };
    for (const name of [
        'moduleLoaded',
        'onoffButton',
        'downloadButton',
        'perfStageDrawn',
        'predictorElems',
    ]) {
        expectProbe('perfgraph', name);
    }
    const probes = [
        ['moduleLoaded', `!!(window.__atcMainModules && window.__atcMainModules['perf-graph'] && window.__atcMainModules['perf-graph'].loaded)`, 'main', 30000],
        ['onoffButton', `!!document.getElementById('onoffButton')`, 'main', 90000],
        ['downloadButton', `!!document.getElementById('downloadGraphButton')`, 'main', 90000],
        ['perfStageDrawn', `(async () => { for (let i = 0; i < 90; i++) { if (window.__atcPerfGraphTicker && window.stageGraph && window.stageGraph.numChildren > 10) return true; await new Promise(r => setTimeout(r, 1000)); } return false; })()`, 'main', 120000],
        ['predictorElems', `document.querySelectorAll('[id*="ac-predictor"], [class*="ac-predictor"], #estimator-input').length`, 'isolated', 60000],
    ];
    for (const [name, expr, world, timeout] of probes) {
        const evalCtx = world === 'main' ? defId : ctxId;
        if (evalCtx === null) {
            out[name] = 'SKIP: no context';
            continue;
        }
        try {
            out[name] = await waitFor(client, expr, evalCtx, timeout);
        } catch (error) {
            out[name] = `ERROR: ${error.message}`;
        }
    }
    results.perfgraph = out;
    for (const name of [
        'moduleLoaded',
        'onoffButton',
        'downloadButton',
        'perfStageDrawn',
        'predictorElems',
    ]) {
        judge('perfgraph', name, out[name]);
    }
    console.log('--- perfgraph ---');
    console.log(JSON.stringify(out, null, 2));
    client.ws.close();
    await fetch(`http://127.0.0.1:${PORT}/json/close/${target.id}`).catch(() => {});
}

// 4. MAIN-world disable check: turn perf-graph off via settings in the
//    isolated world; the service worker pushes {enabled:false} into the
//    MAIN world and the module tears itself down live — no reload. The
//    official #ratingGraph/#ratingStatus canvases must survive untouched.
{
    const { target, client } = await openAndReload(
        'https://atcoder.jp/users/tourist?graph=rating'
    );
    const ctxId = await isolatedContext(client);
    const out = {};
    for (const name of [
        'moduleConfigDisabled',
        'moduleCanvasesGone',
        'moduleStagesGone',
        'moduleButtonsGone',
        'officialCanvasesSurvive',
    ]) {
        expectProbe('perfgraphOff', name);
    }
    if (ctxId !== null) {
        try {
            await evaluate(
                client,
                `atcSettings.setModule('perf-graph', { enabled: false })`,
                ctxId
            );
            // Wait for the settings write -> service worker ->
            // executeScript -> onConfig -> teardown round trip.
            await sleep(2000);
            const defId = await mainContext(client);
            out.moduleConfigDisabled = await evaluate(
                client,
                `(window.__atcMainConfig || {})['perf-graph'] && window.__atcMainConfig['perf-graph'].enabled === false`,
                defId
            ).catch((e) => `ERROR: ${e.message}`);
            out.moduleCanvasesGone = await evaluate(
                client,
                `!document.getElementById('atcPerfGraphCanvas') && !document.getElementById('atcPerfStatusCanvas')`,
                defId
            ).catch((e) => `ERROR: ${e.message}`);
            out.moduleStagesGone = await evaluate(
                client,
                `!window.__atcPerfStageGraph && !window.__atcPerfStageStatus && !window.__atcPerfGraphTicker && !window.__customInit`,
                defId
            ).catch((e) => `ERROR: ${e.message}`);
            out.moduleButtonsGone = await evaluate(
                client,
                `!document.getElementById('onoffButton') && !document.getElementById('downloadGraphButton')`,
                defId
            ).catch((e) => `ERROR: ${e.message}`);
            out.officialCanvasesSurvive = await evaluate(
                client,
                `!!document.getElementById('ratingGraph') && !!document.getElementById('ratingStatus')`,
                defId
            ).catch((e) => `ERROR: ${e.message}`);
            const ctxId2 = await isolatedContext(client);
            if (ctxId2 !== null) {
                await evaluate(
                    client,
                    `atcSettings.setModule('perf-graph', { enabled: true })`,
                    ctxId2
                ).catch(() => {});
            }
        } catch (error) {
            out.error = error.message;
        }
    } else {
        out.error = 'no isolated context';
    }
    results.perfgraphOff = out;
    for (const name of [
        'moduleConfigDisabled',
        'moduleCanvasesGone',
        'moduleStagesGone',
        'moduleButtonsGone',
        'officialCanvasesSurvive',
    ]) {
        judge('perfgraphOff', name, out[name]);
    }
    console.log('--- perfgraphOff ---');
    console.log(JSON.stringify(out, null, 2));
    client.ws.close();
    await fetch(`http://127.0.0.1:${PORT}/json/close/${target.id}`).catch(() => {});
}

// 5. ac-predictor estimator (isolated world): on a public user page,
//    open the side menu, drive the estimator with a real input, and
//    compare the displayed result against the same rating engine
//    run on the real fetched history. Also anchors the engine
//    against the profile's own last NewRating (known data).
{
    const { target, client } = await openAndReload(
        'https://atcoder.jp/users/tourist'
    );
    const ctxId = await isolatedContext(client);
    const out = { url: target.url, contextFound: ctxId !== null };
    for (const name of [
        'estimatorEnabled',
        'uiMatchesEngine',
        'ratingAnchor',
    ]) {
        expectProbe('estimator', name);
    }
    if (ctxId !== null) {
        try {
            // Ensure full mode so the side menu exists regardless of
            // persisted settings.
            await evaluate(
                client,
                `atcSettings.setModule('ac-predictor', { enabled: true, mode: 'full' })`,
                ctxId
            );
            const menuReady = await waitFor(
                client,
                `!!document.getElementById('sidemenu-key')`,
                ctxId,
                60000
            );
            out.menuReady = menuReady === true;
            if (menuReady) {
                await evaluate(
                    client,
                    `document.getElementById('sidemenu-key').click(); true`,
                    ctxId
                );
                // afterOpen fetches the profile's public history. It
                // settles either with estimator-alert text (failure /
                // out of scope) or a populated input-desc (model ready).
                const settled = await waitFor(
                    client,
                    `(() => {
                        const a = document.getElementById('estimator-alert');
                        const d = document.getElementById('estimator-input-desc');
                        return (a && a.textContent.trim()) ||
                               (d && d.textContent.trim()) ? true : null;
                    })()`,
                    ctxId,
                    90000
                );
                const alertText = await evaluate(
                    client,
                    `document.getElementById('estimator-alert').textContent`,
                    ctxId
                );
                out.alertText = alertText;
                // Enabled means: no alert AND the input is not disabled.
                out.estimatorEnabled =
                    settled === true &&
                    !(typeof alertText === 'string' && alertText.trim()) &&
                    (await evaluate(
                        client,
                        `document.getElementById('estimator-input')?.disabled === false`,
                        ctxId
                    )) === true;
                if (out.estimatorEnabled) {
                    // Drive a real input event, then read the result.
                    await evaluate(
                        client,
                        `(() => {
                            const i = document.getElementById('estimator-input');
                            i.value = '2000';
                            i.dispatchEvent(new Event('keyup', { bubbles: true }));
                            return true;
                        })()`,
                        ctxId
                    );
                    await sleep(500);
                    const ui = await evaluate(
                        client,
                        `Number(document.getElementById('estimator-res').value)`,
                        ctxId
                    );
                    const desc = await evaluate(
                        client,
                        `document.getElementById('estimator-input-desc').textContent`,
                        ctxId
                    );
                    out.uiResult = ui;
                    out.modelDesc = desc;
                    // Expected value from the same engine on the same
                    // real history data, fetched independently here.
                    const expected = await evaluate(
                        client,
                        `(async () => {
                            const res = await fetch('/users/tourist/history/json?contestType=algorithm');
                            if (!res.ok) return 'ERROR: history ' + res.status;
                            const data = await res.json();
                            const hist = globalThis.__atcPredictorCalc
                                .getPerformanceHistories(data);
                            if (hist.length === 0) return 'ERROR: empty history';
                            const calc = globalThis.__atcPredictorCalc;
                            const desc = document.getElementById('estimator-input-desc').textContent;
                            let expected;
                            if (desc.includes('目標レーティング')) {
                                expected = calc.calcRequiredPerformance(
                                    calc.unpositivizeRating(2000), hist);
                            } else {
                                expected = calc.positivizeRating(
                                    calc.calcAlgRatingFromHistory(hist.concat([2000])));
                            }
                            const anchor = calc.calcAlgRatingFromHistory(hist);
                            const lastRated = data.filter(x => x.IsRated)
                                .sort((a, b) => new Date(a.EndTime) - new Date(b.EndTime))
                                .pop();
                            return { expected, anchor, lastNewRating: lastRated ? lastRated.NewRating : null, histLen: hist.length };
                        })()`,
                        ctxId
                    );
                    out.engine = expected;
                    if (expected && typeof expected === 'object') {
                        out.uiMatchesEngine =
                            typeof ui === 'number' &&
                            Math.abs(ui - expected.expected) <= 0.02;
                        out.ratingAnchor =
                            expected.lastNewRating !== null &&
                            Math.abs(expected.anchor - expected.lastNewRating) <= 1;
                    } else {
                        out.uiMatchesEngine = expected;
                        out.ratingAnchor = expected;
                    }
                }
            }
        } catch (error) {
            out.error = error.message;
        }
    }
    results.estimator = out;
    judge('estimator', 'estimatorEnabled', out.estimatorEnabled === true ? true : out.estimatorEnabled);
    judge('estimator', 'uiMatchesEngine', out.uiMatchesEngine);
    judge('estimator', 'ratingAnchor', out.ratingAnchor);
    console.log('--- estimator ---');
    console.log(JSON.stringify(out, null, 2));
    client.ws.close();
    await fetch(`http://127.0.0.1:${PORT}/json/close/${target.id}`).catch(() => {});
}

// 6. Estimator scope negative: off /users/<name> pages the estimator
//    must show its notice and keep inputs disabled (no empty-history
//    computation).
{
    const { target, client } = await openAndReload(
        'https://atcoder.jp/contests/abc350/tasks'
    );
    const ctxId = await isolatedContext(client);
    const out = { url: target.url, contextFound: ctxId !== null };
    for (const name of ['noticeShown', 'inputDisabled']) {
        expectProbe('estimatorScope', name);
    }
    if (ctxId !== null) {
        try {
            await evaluate(
                client,
                `atcSettings.setModule('ac-predictor', { enabled: true, mode: 'full' })`,
                ctxId
            );
            const menuReady = await waitFor(
                client,
                `!!document.getElementById('sidemenu-key')`,
                ctxId,
                60000
            );
            out.menuReady = menuReady === true;
            if (menuReady) {
                await evaluate(
                    client,
                    `document.getElementById('sidemenu-key').click(); true`,
                    ctxId
                );
                const alertText = await waitFor(
                    client,
                    `(() => { const a = document.getElementById('estimator-alert'); return a && a.textContent.trim() ? a.textContent.trim() : null; })()`,
                    ctxId,
                    30000
                );
                out.alertText = alertText;
                out.noticeShown = typeof alertText === 'string' && alertText.length > 0;
                out.inputDisabled = await evaluate(
                    client,
                    `document.getElementById('estimator-input')?.disabled === true`,
                    ctxId
                ).catch((e) => `ERROR: ${e.message}`);
            }
        } catch (error) {
            out.error = error.message;
        }
    }
    results.estimatorScope = out;
    judge('estimatorScope', 'noticeShown', out.noticeShown === true ? true : out.noticeShown);
    judge('estimatorScope', 'inputDisabled', out.inputDisabled);
    console.log('--- estimatorScope ---');
    console.log(JSON.stringify(out, null, 2));
    client.ws.close();
    await fetch(`http://127.0.0.1:${PORT}/json/close/${target.id}`).catch(() => {});
}

// Negative control: ATC_CDP_NEGATIVE=1 forces one guaranteed-FAIL
// verdict so the nonzero exit path can be exercised on demand.
if (process.env.ATC_CDP_NEGATIVE === '1') {
    judge('selftest', 'negativeControl', false);
}

// Any expected probe that never reached judge() is a failure.
for (const key of expectedProbes) {
    if (!judgedProbes.has(key)) {
        const dot = key.lastIndexOf('.');
        verdicts.push({
            section: key.slice(0, dot),
            probe: key.slice(dot + 1),
            ok: false,
            value: 'MISSING: probe never executed',
        });
    }
}

console.log(JSON.stringify(results, null, 2));

const failed = verdicts.filter((v) => !v.ok);
for (const v of verdicts) {
    console.log(`${v.ok ? 'PASS' : 'FAIL'} ${v.section}.${v.probe} = ${JSON.stringify(v.value)}`);
}
console.log(failed.length ? `FAIL (${failed.length})` : 'PASS');
process.exit(failed.length ? 1 : 0);
