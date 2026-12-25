// extension/pages.mjs — per-page live probe for the #858 module
// audit. Opens each URL in a CDP-driven Chrome that already has the
// unpacked extension loaded, waits for the isolated content-script
// world, and records which module-owned DOM each page actually
// renders. Login-walled destinations are recorded as observed
// (loginWall), never bypassed.
//
// Usage: node scripts/extension/pages.mjs <cdp-port>
const PORT = process.argv[2];
if (!PORT) {
    console.error('usage: node scripts/extension/pages.mjs <cdp-port>');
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
        } else if (msg.method) events.push(msg);
    };
    const ready = new Promise((resolve, reject) => {
        ws.onopen = resolve;
        ws.onerror = reject;
    });
    const send = (method, params = {}) => ready.then(() => new Promise((resolve, reject) => {
        const mid = ++id;
        pending.set(mid, (msg) => msg.error ? reject(new Error(JSON.stringify(msg.error))) : resolve(msg.result));
        ws.send(JSON.stringify({ id: mid, method, params }));
    }));
    return { ws, send, ready, events };
}

async function evaluate(client, expression, contextId) {
    const params = { expression, returnByValue: true, awaitPromise: true };
    if (contextId) params.contextId = contextId;
    const result = await client.send('Runtime.evaluate', params);
    if (result.exceptionDetails) {
        throw new Error(result.exceptionDetails.exception?.description || result.exceptionDetails.text);
    }
    return result.result.value;
}

async function openPage(url) {
    return fetch(`http://127.0.0.1:${PORT}/json/new?${encodeURIComponent(url)}`, { method: 'PUT' }).then((r) => r.json());
}

async function closePage(id) {
    await fetch(`http://127.0.0.1:${PORT}/json/close/${id}`).catch(() => {});
}

async function isolatedContext(client, timeoutMs = 30000) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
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
            const probe = await evaluate(client, 'typeof globalThis.atcModules', c.id).catch(() => null);
            if (probe === 'object') return c.id;
        }
        await sleep(500);
    }
    return null;
}

async function mainContext(client) {
    const contexts = client.events
        .filter((e) => e.method === 'Runtime.executionContextCreated')
        .map((e) => e.params.context)
        .filter((c) => c.auxData && c.auxData.isDefault === true);
    return contexts.length ? contexts[contexts.length - 1].id : null;
}

async function waitFor(client, expression, contextId, timeoutMs = 30000) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
        try {
            const value = await evaluate(client, expression, contextId);
            if (value) return value;
        } catch {}
        await sleep(750);
    }
    return null;
}

const COMMON = `(() => {
  const q = (s) => document.querySelector(s);
  const qa = (s) => [...document.querySelectorAll(s)];
  const text = (s) => (q(s)?.textContent || '').trim();
  return {
    title: document.title,
    path: location.pathname,
    finalUrl: location.href,
    lang: document.documentElement.lang || null,
    pill: text('#atc-status-pill') || null,
    navTabs: qa('.nav.nav-tabs, #contest-nav-tabs').length,
    openAllItem: qa('.atcoder-dropdown-tasks .dropdown-menu li.atc-pn-openall').length,
    dropdownCaret: !!q('.atcoder-dropdown-tasks .caret'),
    dropdownItems: qa('.atcoder-dropdown-tasks .dropdown-menu li').length,
    difficultyCircles: qa('.topcoder-like-circle, .difficulty-unavailable').length,
    difficultyClasses: qa('a').filter(a => [...a.classList].some(c => c.startsWith('difficulty-'))).length,
    languageButtons: qa('#select-lang .btn').length,
    languageCog: !!q('#select-lang .glyphicon-cog, #select-lang button.glyphicon'),
    userColorized: qa('a.user-red, a.user-orange, a.user-yellow, a.user-blue, a.user-cyan, a.user-green, a.user-brown, a.user-gray, a.user-unrated, img[src*="crown"]').length,
    perfCells: qa('#history tbody tr td[style*="background"]').length,
    acsaTable: !!q('#acsa-table'),
    acsaRows: qa('#acsa-table tbody tr').length,
    editorialExpanded: qa('.atc-editorial-content').length,
    predictorSideMenu: !!q('#sidemenu-key'),
    predictorStandingsCells: qa('.ac-predictor-standings-elem').length,
    predictorEstimator: !!q('#estimator-input'),
    resultNotifier: !!q('#atc-result-notifier-container'),
    perfGraphButtons: qa('#onoffButton, #downloadGraphButton').length,
    officialRatingCanvases: qa('#ratingGraph, #ratingStatus').length,
    loginWall: /\\/login/.test(location.pathname) || !!q('input[name="data.LoginId"]'),
  };
})()`;

const pages = [
  ['contests-index-en', 'https://atcoder.jp/contests?lang=en'],
  ['contests-index-ja', 'https://atcoder.jp/contests?lang=ja'],
  ['abc489-top', 'https://atcoder.jp/contests/abc489?lang=en'],
  ['abc489-tasks-en', 'https://atcoder.jp/contests/abc489/tasks?lang=en'],
  ['abc489-task-en', 'https://atcoder.jp/contests/abc489/tasks/abc489_a?lang=en'],
  ['abc489-submissions', 'https://atcoder.jp/contests/abc489/submissions'],
  ['abc489-standings', 'https://atcoder.jp/contests/abc489/standings'],
  ['abc489-virtual-standings', 'https://atcoder.jp/contests/abc489/standings/virtual'],
  ['abc489-results', 'https://atcoder.jp/contests/abc489/results'],
  ['abc489-editorial', 'https://atcoder.jp/contests/abc489/editorial?lang=en'],
  ['abc489-editorial-item', 'https://atcoder.jp/contests/abc489/editorial/30052?lang=en'],
  ['ahc075-top', 'https://atcoder.jp/contests/ahc075?lang=en'],
  ['ahc075-tasks', 'https://atcoder.jp/contests/ahc075/tasks?lang=en'],
  ['arc234-tasks', 'https://atcoder.jp/contests/arc234/tasks?lang=en'],
  ['agc080-tasks', 'https://atcoder.jp/contests/agc080/tasks?lang=en'],
  ['user-profile', 'https://atcoder.jp/users/tourist?lang=en'],
  ['user-rating-graph', 'https://atcoder.jp/users/tourist?graph=rating&lang=en'],
  ['user-history', 'https://atcoder.jp/users/tourist/history?lang=en'],
];

const out = {};
for (const [name, url] of pages) {
  const target = await openPage(url);
  await sleep(2500);
  const client = connect(target.webSocketDebuggerUrl);
  await client.ready;
  await client.send('Runtime.enable');
  await client.send('Page.enable');
  await client.send('Page.reload', { ignoreCache: true });
  const ctxId = await isolatedContext(client, 30000);
  const defId = await mainContext(client);
  const record = { requestedUrl: url, isolatedContext: ctxId !== null, mainContext: defId !== null };
  if (ctxId !== null) {
    // Give async modules a bounded chance; individual probes can wait longer below.
    await waitFor(client, 'document.readyState === "complete" || document.readyState === "interactive"', ctxId, 15000);
    await sleep(2500);
    record.isolated = await evaluate(client, COMMON, ctxId).catch((e) => ({ error: e.message }));
    if (record.isolated && record.isolated.difficultyCircles === 0 && /tasks/.test(url)) {
      record.isolated.difficultyCircles = await waitFor(client, `document.querySelectorAll('.topcoder-like-circle, .difficulty-unavailable').length`, ctxId, 45000);
      record.isolated.difficultyClasses = await evaluate(client, `document.querySelectorAll('a').length && [...document.querySelectorAll('a')].filter(a => [...a.classList].some(c => c.startsWith('difficulty-'))).length`, ctxId).catch(() => null);
    }
    if (record.isolated && /editorial\/?$/.test(new URL(url).pathname)) {
      record.isolated.editorialExpanded = await (async () => {
        await evaluate(client, `window.scrollTo(0, document.body.scrollHeight); true`, ctxId).catch(() => {});
        await sleep(2500);
        await evaluate(client, `window.scrollTo(0, document.body.scrollHeight); true`, ctxId).catch(() => {});
        await sleep(4000);
        return evaluate(client, `document.querySelectorAll('.atc-editorial-content').length`, ctxId).catch(() => null);
      })();
    }
    if (record.isolated && /graph=rating/.test(url)) {
      record.main = await evaluate(client, `(() => ({
        moduleLoaded: !!(window.__atcMainModules && window.__atcMainModules['perf-graph'] && window.__atcMainModules['perf-graph'].loaded),
        onoffButton: !!document.getElementById('onoffButton'),
        downloadButton: !!document.getElementById('downloadGraphButton'),
        officialCanvases: document.querySelectorAll('#ratingGraph, #ratingStatus').length,
        moduleCanvases: document.querySelectorAll('#atcPerfGraphCanvas, #atcPerfStatusCanvas').length,
      }))()`, defId).catch((e) => ({ error: e.message }));
    }
  }
  out[name] = record;
  console.log(`--- ${name} ---`);
  console.log(JSON.stringify(record, null, 2));
  client.ws.close();
  await closePage(target.id);
}
console.log('JSON=' + JSON.stringify(out));
