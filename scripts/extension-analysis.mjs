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

// Strict per-probe verdicts: every probe declares the exact shape its
// value must have. undefined, exceptions, missing values, empty
// strings, SKIP markers and wrong types all fail — a probe can never
// pass by accident. A probe without an entry here fails closed.
const PROBE_CHECKS = {
    'tasks.notifierContainer': (v) => v === true,
    'tasks.predictorActive': (v) => v === true,
    'standingsAnalysis.moduleRegistered': (v) => v === true,
    'standingsAnalysis.acsaTable': (v) => v === true,
    'standingsAnalysis.acsaRows': (v) => v === true,
    'perfgraph.moduleLoaded': (v) => v === true,
    'perfgraph.onoffButton': (v) => v === true,
    'perfgraph.downloadButton': (v) => v === true,
    'perfgraph.perfStageDrawn': (v) => v === true,
    'perfgraph.predictorElems': (v) =>
        typeof v === 'number' && Number.isFinite(v) && v >= 1,
    'perfgraphOff.moduleConfigDisabled': (v) => v === true,
    'perfgraphOff.moduleCanvasesGone': (v) => v === true,
    'perfgraphOff.moduleStagesGone': (v) => v === true,
    'perfgraphOff.moduleButtonsGone': (v) => v === true,
    'perfgraphOff.officialCanvasesSurvive': (v) => v === true,
    'perfgraphOff.officialStageSurvives': (v) => v === true,
    'perfgraphRace.stagesStable': (v) => v === true,
    'perfgraphRace.singleRender': (v) => v === true,
    'perfgraphRace.moduleBack': (v) => v === true,
    'perfgraphRace.liveDataRendered': (v) => v === true,
    'perfgraphRace.delayedLoadGuarded': (v) => v === true,
    'estimator.estimatorEnabled': (v) => v === true,
    'estimator.uiMatchesEngine': (v) => v === true,
    'estimator.ratingAnchor': (v) => v === true,
    'estimatorScope.noticeShown': (v) => v === true,
    'estimatorScope.inputDisabled': (v) => v === true,
    'selftest.negativeControl': (v) => v === true,
};

// ATC_CDP_FAULT=<section>.<probe> injects a fault into that real
// probe's value (undefined, as if the probe never produced a
// result) so the strict judge's failure path is exercised against
// the actual probe, not a synthetic self-test.
const FAULT_PROBE = process.env.ATC_CDP_FAULT || '';

function expectProbe(section, probe) {
    expectedProbes.add(`${section}.${probe}`);
}

function judge(section, probe, value) {
    const key = `${section}.${probe}`;
    expectProbe(section, probe);
    judgedProbes.add(key);
    const injected = FAULT_PROBE === key ? undefined : value;
    const check = PROBE_CHECKS[key];
    const ok =
        typeof check === 'function' && check(injected) === true;
    verdicts.push({
        section,
        probe,
        ok,
        value: injected === value ? value : `FAULT(injected): ${JSON.stringify(value)}`,
    });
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
                            TaskInfo: [
                                { Assignment: 'A', TaskScreenName: 'a' },
                                { Assignment: 'B', TaskScreenName: 'b' },
                            ],
                            StandingsData: [
                                { UserScreenName: 'u1', UserIsDeleted: false, Competitions: 5, Rating: 2000, TaskResults: { a: { Score: 100, Penalty: 1 }, b: { Score: 50, Penalty: 0 } } },
                                { UserScreenName: 'u2', UserIsDeleted: false, Competitions: 3, Rating: 1500, TaskResults: { a: { Score: 100, Penalty: 0 }, b: { Score: 50, Penalty: 1 } } },
                                { UserScreenName: 'u3', UserIsDeleted: false, Competitions: 2, Rating: 0, TaskResults: { a: { Score: 0, Failure: 2 }, b: { Score: 0, Failure: 1 } } },
                            ],
                        },
                        filtered: false,
                        filteredStandings: null,
                        tries: [3, 3],
                        ac: [2, 1],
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
        // Proof must come from the module-owned stage the extension
        // created (__atcPerfStageGraph); the official page's own
        // window.stageGraph exists independently and proves nothing.
        ['perfStageDrawn', `(async () => { for (let i = 0; i < 90; i++) { if (window.__atcPerfGraphTicker && window.__atcPerfStageGraph && window.__atcPerfStageGraph.numChildren > 10) return true; await new Promise(r => setTimeout(r, 1000)); } return false; })()`, 'main', 120000],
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
        'officialStageSurvives',
    ]) {
        expectProbe('perfgraphOff', name);
    }
    if (ctxId !== null) {
        try {
            // Wait until the OFFICIAL graph has actually drawn before
            // disabling the module, so the survival probe compares
            // real rendered content, not an empty canvas.
            const defEarly = await mainContext(client);
            out.officialGraphDrew =
                defEarly === null
                    ? false
                    : (await waitFor(
                          client,
                          `(() => {
                              const c = document.getElementById('ratingGraph');
                              if (!c) return false;
                              const d = c.getContext('2d').getImageData(0, 0, c.width, c.height).data;
                              let n = 0;
                              for (let i = 0; i < d.length; i += 400) {
                                  if (d[i] < 240 || d[i + 1] < 240 || d[i + 2] < 240) n++;
                              }
                              return n > 10;
                          })()`,
                          defEarly,
                          90000
                      )) === true;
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
            // The official page's own graph must also survive:
            // teardown may only drop module-owned stages. Proof is
            // drawn (non-blank) pixels on the official canvas — the
            // official stage object is closure-scoped, not a global.
            out.officialStageSurvives = await evaluate(
                client,
                `(() => {
                    const c = document.getElementById('ratingGraph');
                    if (!c) return false;
                    const d = c.getContext('2d').getImageData(0, 0, c.width, c.height).data;
                    let n = 0;
                    for (let i = 0; i < d.length; i += 400) {
                        if (d[i] < 240 || d[i + 1] < 240 || d[i + 2] < 240) n++;
                    }
                    return n > 10;
                })()`,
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
        'officialStageSurvives',
    ]) {
        judge('perfgraphOff', name, out[name]);
    }
    console.log('--- perfgraphOff ---');
    console.log(JSON.stringify(out, null, 2));
    client.ws.close();
    await fetch(`http://127.0.0.1:${PORT}/json/close/${target.id}`).catch(() => {});
}

// 4b. perf-graph OFF->ON race: hold the module's history fetches in
//     the MAIN world, cycle the module through three generations,
//     then release responses in NEW->OLD order carrying DIFFERENT
//     data. A stale generation must not render, register
//     timers/listeners, overwrite the live generation's
//     htmlPerfMap/rawJsonData, or run the missing-history /
//     delayed-onLoad continuations.
{
    const { target, client } = await openAndReload(
        'https://atcoder.jp/users/tourist?graph=rating'
    );
    const ctxId = await isolatedContext(client);
    const out = { url: target.url, contextFound: ctxId !== null };
    for (const name of [
        'stagesStable',
        'singleRender',
        'moduleBack',
        'liveDataRendered',
        'delayedLoadGuarded',
    ]) {
        expectProbe('perfgraphRace', name);
    }
    if (ctxId !== null) {
        try {
            // Keep the module off for the initial load so no fetch is
            // in flight before the wrappers go in.
            await evaluate(
                client,
                `atcSettings.setModule('perf-graph', { enabled: false })`,
                ctxId
            );
            await client.send('Page.reload', { ignoreCache: true });
            await sleep(4000);
            const ctxId2 = await isolatedContext(client);
            const defId = await mainContext(client);
            out.contexts = { isolated: ctxId2 !== null, main: defId !== null };
            if (ctxId2 !== null && defId !== null) {
                // Hold history fetches (resolver entries, not thunks),
                // count createjs.Stage constructions, and seed a
                // synthetic rating_history whose ContestName only the
                // fake JSON/HTML payloads below can match. perfText
                // inside stageStatus then reveals which generation's
                // data actually rendered.
                const armed = await evaluate(
                    client,
                    `(() => {
                        window.rating_history = [{
                            ContestName: 'FAKE_B', NewRating: 2000,
                            OldRating: 1900, EndTime: 1700000000, Place: 1,
                        }];
                        window.__atcRace = {
                            held: [], stages: 0, counting: true,
                            hold: true, origFetch: window.fetch.bind(window),
                            payloads: {
                                bJson: { j: [{ ContestName: 'FAKE_B', IsRated: true, NewRating: 2000, OldRating: 1900, EndTime: 1700000000, Place: 1 }] },
                                bHtml: { t: '<html><body><div id="history"><table><tbody><tr><td>x</td><td><a>FAKE_B</a></td><td>x</td><td>x</td><td>222</td></tr></tbody></table></div></body></html>' },
                                aJson: { j: [{ ContestName: 'FAKE_A', IsRated: true, NewRating: 1500, OldRating: 1400, EndTime: 1600000000, Place: 5 }] },
                                missHtml: { t: '<html><body><div>no history table</div></body></html>' },
                            },
                        };
                        const origFetch = window.__atcRace.origFetch;
                        window.fetch = (url, opts) => {
                            const u = String(url);
                            if (window.__atcRace.hold && u.includes('/users/') && u.includes('/history')) {
                                return new Promise((resolve, reject) => {
                                    window.__atcRace.held.push({
                                        url: u,
                                        resolve: (v) => resolve(v),
                                        release: () => origFetch(url, opts).then(resolve, reject),
                                    });
                                });
                            }
                            return origFetch(url, opts);
                        };
                        window.__atcRace.respond = (i, kind) => {
                            const p = window.__atcRace.payloads[kind];
                            const h = window.__atcRace.held[i];
                            h.done = true;
                            h.resolve({
                                ok: true, status: 200,
                                json: async () => p.j,
                                text: async () => p.t,
                            });
                        };
                        window.__atcRace.statusText = () => {
                            const out = [];
                            const walk = (node) => {
                                if (!node) return;
                                if (typeof node.text === 'string' && node.text) out.push(node.text);
                                const ch = node.children || [];
                                for (const c of ch) walk(c);
                            };
                            walk(window.__atcPerfStageStatus);
                            return out.join('|');
                        };
                        const OrigStage = window.createjs && window.createjs.Stage;
                        if (OrigStage) {
                            window.createjs.Stage = function (...args) {
                                // Count only module-owned canvases: a
                                // synthetic 'load' dispatch also
                                // retriggers the OFFICIAL graph, whose
                                // Stage constructions are not ours.
                                const c = args[0];
                                if (
                                    c &&
                                    (c.id === 'atcPerfGraphCanvas' ||
                                        c.id === 'atcPerfStatusCanvas')
                                ) {
                                    window.__atcRace.stages += 1;
                                }
                                return new OrigStage(...args);
                            };
                            window.createjs.Stage.prototype = OrigStage.prototype;
                        }
                        return { heldFetch: true, stageWrap: !!OrigStage };
                    })()`,
                    defId
                );
                out.armed = armed;
                const setMod = (enabled) =>
                    evaluate(
                        client,
                        `atcSettings.setModule('perf-graph', { enabled: ${enabled} })`,
                        ctxId2
                    );
                // g1 boots and its json fetch is held.
                await setMod(true);
                const h1 = await waitFor(
                    client,
                    `window.__atcRace && window.__atcRace.held.length >= 1`,
                    defId,
                    60000
                );
                out.boot1Held = h1 === true;
                // OFF->ON g2: g2's json fetch is held too.
                await setMod(false);
                await sleep(1500);
                await setMod(true);
                const h2 = await waitFor(
                    client,
                    `window.__atcRace && window.__atcRace.held.length >= 2`,
                    defId,
                    60000
                );
                out.boot2Held = h2 === true;
                // Resolve g2's json while g2 is still the live
                // generation: it passes the post-json stale check and
                // issues its text fetch, which stays held.
                await evaluate(client, `window.__atcRace.respond(1, 'aJson')`, defId);
                const h3 = await waitFor(
                    client,
                    `window.__atcRace && window.__atcRace.held.length >= 3`,
                    defId,
                    30000
                );
                out.g2TextHeld = h3 === true;
                // OFF->ON g3 (the generation that will render).
                await setMod(false);
                await sleep(1500);
                await setMod(true);
                const h4 = await waitFor(
                    client,
                    `window.__atcRace && window.__atcRace.held.length >= 4`,
                    defId,
                    60000
                );
                out.boot3Held = h4 === true;
                // Release NEW generation first: g3 json (idx3) then
                // g3 text (idx4) carrying dataset B (perf 222).
                await evaluate(client, `window.__atcRace.respond(3, 'bJson')`, defId);
                const h5 = await waitFor(
                    client,
                    `window.__atcRace && window.__atcRace.held.length >= 5`,
                    defId,
                    30000
                );
                out.g3TextHeld = h5 === true;
                await evaluate(client, `window.__atcRace.respond(4, 'bHtml')`, defId);
                // The render is proven by the status text itself:
                // perfText shows 'perf: 222' for dataset B.
                const drawn = await waitFor(
                    client,
                    `window.__atcRace.statusText().includes('perf: 222')`,
                    defId,
                    90000
                );
                out.rendered = drawn === true;
                // Now release the STALE generations, newest first:
                // g2's in-flight text fetch resolves with a document
                // MISSING #history (its myCustomInit branch must stay
                // guarded), then g1's still-pending json resolves and
                // must bail at the first post-await stale check.
                await evaluate(client, `window.__atcRace.respond(2, 'missHtml')`, defId);
                await sleep(1000);
                await evaluate(client, `window.__atcRace.respond(0, 'aJson')`, defId);
                await sleep(2000);
                const stages = await evaluate(
                    client,
                    `window.__atcRace.stages`,
                    defId
                ).catch((e) => `ERROR: ${e.message}`);
                out.stages = stages;
                await sleep(2000);
                const stages2 = await evaluate(
                    client,
                    `window.__atcRace.stages`,
                    defId
                ).catch((e) => `ERROR: ${e.message}`);
                out.stages2 = stages2;
                // Which dataset rendered? perfText inside stageStatus
                // shows 'perf: <Performance>' for the last history
                // entry; B must be 222, A would be 111 or empty.
                out.stageStatusText = await evaluate(
                    client,
                    `window.__atcRace.statusText()`,
                    defId
                ).catch((e) => `ERROR: ${e.message}`);
                out.liveDataRendered =
                    typeof out.stageStatusText === 'string' &&
                    out.stageStatusText.includes('perf: 222') &&
                    !out.stageStatusText.includes('111');
                // Delayed onLoad callback: dispatch 'load' (schedules
                // the +100ms myCustomInit), then cycle the module
                // OFF->ON synchronously through onConfig so the
                // pending callback belongs to a stale generation.
                // hold stays true, so the new boot's fetches remain
                // held and cannot render during the check window.
                await evaluate(
                    client,
                    `(() => {
                        window.dispatchEvent(new Event('load'));
                        const m = window.__atcMainModules['perf-graph'];
                        m.onConfig({ enabled: false });
                        m.onConfig({ enabled: true });
                        return 'cycled';
                    })()`,
                    defId
                );
                await sleep(400);
                const stagesAfterLoad = await evaluate(
                    client,
                    `window.__atcRace.stages`,
                    defId
                ).catch((e) => `ERROR: ${e.message}`);
                out.stagesAfterLoad = stagesAfterLoad;
                out.delayedLoadGuarded = stagesAfterLoad === 2;
                // Release the re-booted generation's held fetches
                // through to the real network; the module must come
                // back with stage + button.
                await evaluate(
                    client,
                    `(() => {
                        window.__atcRace.hold = false;
                        const hs = window.__atcRace.held.splice(0);
                        for (const h of hs) if (!h.done) h.release();
                        return hs.length;
                    })()`,
                    defId
                );
                const back = await waitFor(
                    client,
                    `!!(window.__atcPerfStageGraph && document.getElementById('onoffButton'))`,
                    defId,
                    90000
                );
                out.moduleBack = back === true;
            }
        } catch (error) {
            out.error = error.message;
        }
    } else {
        out.error = 'no isolated context';
    }
    results.perfgraphRace = out;
    // One render = stageGraph + stageStatus = 2 Stage constructions.
    // A stale generation rendering would push the count to 4+.
    judge(
        'perfgraphRace',
        'singleRender',
        out.stages === 2 && out.stages2 === 2
    );
    judge(
        'perfgraphRace',
        'stagesStable',
        out.stages === out.stages2 && typeof out.stages === 'number'
    );
    judge('perfgraphRace', 'moduleBack', out.moduleBack === true);
    judge('perfgraphRace', 'liveDataRendered', out.liveDataRendered === true);
    judge(
        'perfgraphRace',
        'delayedLoadGuarded',
        out.delayedLoadGuarded === true
    );
    console.log('--- perfgraphRace ---');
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
