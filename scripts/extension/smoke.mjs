// extension-smoke.mjs — real-browser smoke check for the atc
// extension over the Chrome DevTools Protocol.
//
// Branded Chrome >=137 ignores `--load-extension`, so load the
// exported directory through CDP instead:
//
//   chrome --headless=new --remote-debugging-port=<port> \
//     --enable-unsafe-extension-debugging about:blank
//   # then, on the browser-level websocket from /json/version:
//   Extensions.loadUnpacked { path: "<repo>/.atc/browser-extension" }
//
// This script expects that state already exists: an atcoder.jp page
// target plus the loaded extension. It reloads the page so content
// scripts inject, then verifies the module framework globals, the
// absence of any permanent status element, the service worker, the
// action popup, and the options page.
//
// Usage: node scripts/extension/smoke.mjs <debug-port>

const PORT = process.argv[2];
if (!PORT) {
    console.error('usage: node scripts/extension/smoke.mjs <debug-port>');
    process.exit(2);
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function targets() {
    const res = await fetch(`http://127.0.0.1:${PORT}/json/list`);
    return res.json();
}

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
                        msg.error ? reject(new Error(JSON.stringify(msg.error))) : resolve(msg.result)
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
        throw new Error(`eval failed: ${JSON.stringify(result.exceptionDetails)}`);
    }
    return result.result.value;
}

// Polls until `expr` evaluates truthy or ~10s elapse; used where the
// page needs async render (popup.js) before values can be asserted.
async function waitForEval(client, expr, timeoutMs = 10000) {
    const end = Date.now() + timeoutMs;
    while (Date.now() < end) {
        const v = await evaluate(client, expr).catch(() => null);
        if (v) return v;
        await sleep(250);
    }
    return null;
}

const deadline = Date.now() + 60000;
let page;
while (Date.now() < deadline) {
    const list = await targets().catch(() => []);
    page = list.find((t) => t.type === 'page' && t.url.startsWith('https://atcoder.jp/'));
    if (page) break;
    await sleep(500);
}
if (!page) {
    console.error('FAIL: no atcoder.jp page target');
    process.exit(1);
}
await sleep(2000);

const client = connect(page.webSocketDebuggerUrl);
await client.ready;
await client.send('Runtime.enable');
await client.send('Page.enable');
// Reload so the content script's isolated world is created after
// Runtime.enable and shows up in executionContextCreated events.
await client.send('Page.reload', { ignoreCache: true });
await sleep(5000);

const contexts = client.events
    .filter((e) => e.method === 'Runtime.executionContextCreated')
    .map((e) => e.params.context);
const checks = {};
let extContext = null;
for (const ctx of contexts) {
    if (ctx.auxData && ctx.auxData.isDefault === false) {
        const probe = await evaluate(client, 'typeof globalThis.atcModules', ctx.id).catch(() => null);
        if (probe === 'object') {
            extContext = ctx.id;
            break;
        }
    }
}
checks.isolatedWorldFound = extContext !== null;
if (extContext === null) {
    console.log(JSON.stringify(checks, null, 2));
    console.log('FAIL');
    process.exit(1);
}

checks.atcModules = await evaluate(client, 'typeof globalThis.atcModules', extContext);
checks.atcSettings = await evaluate(client, 'typeof globalThis.atcSettings', extContext);
checks.atcCatalogIsArray = await evaluate(client, 'Array.isArray(globalThis.atcCatalog)', extContext);
checks.extensionId = await evaluate(client, 'chrome.runtime.id', extContext);
checks.permanentPillAbsent = await evaluate(
    client,
    'document.getElementById("atc-status-pill") === null && document.getElementById("atc-status-toast") === null',
    extContext
);

const list2 = await targets();
const sw = list2.find(
    (t) => t.type === 'service_worker' && t.url === `chrome-extension://${checks.extensionId}/background.js`
);
checks.serviceWorker = sw ? sw.url : null;

{
    const created = await fetch(
        `http://127.0.0.1:${PORT}/json/new?${encodeURIComponent(`chrome-extension://${checks.extensionId}/pages/options.html`)}`,
        { method: 'PUT' }
    ).then((r) => r.json()).catch(() => null);
    if (created && created.webSocketDebuggerUrl) {
        await sleep(1000);
        const opt = connect(created.webSocketDebuggerUrl);
        await opt.ready;
        checks.optionsVersion = await evaluate(opt, `document.getElementById('version')?.textContent || null`);
        checks.optionsBodyText = await evaluate(opt, `document.body.innerText.slice(0, 200)`);
        opt.ws.close();
    } else {
        checks.optionsError = 'could not open options page';
    }
}

// The action popup must render its state rows from the service
// worker snapshot and the shared settings store.
{
    const created = await fetch(
        `http://127.0.0.1:${PORT}/json/new?${encodeURIComponent(`chrome-extension://${checks.extensionId}/pages/popup.html`)}`,
        { method: 'PUT' }
    ).then((r) => r.json()).catch(() => null);
    if (created && created.webSocketDebuggerUrl) {
        await sleep(1000);
        const pop = connect(created.webSocketDebuggerUrl);
        await pop.ready;
        // The static HTML ships '…' placeholders; wait for popup.js
        // render() to replace them, then require the real labels —
        // a non-rendered popup must not pass as a string.
        const rendered = await waitForEval(
            pop,
            `document.getElementById('cookie-state')?.textContent !== '…' && document.getElementById('module-state')?.textContent !== '…'`
        );
        checks.popupRendered = rendered;
        checks.popupCookieState = await evaluate(pop, `document.getElementById('cookie-state')?.textContent || null`);
        checks.popupModuleState = await evaluate(pop, `document.getElementById('module-state')?.textContent || null`);
        // The run-state section must also finish rendering: '…' is
        // the static placeholder, never an acceptable final value.
        const runRendered = await waitForEval(
            pop,
            `document.getElementById('runstate-conn')?.textContent !== '…'`
        );
        checks.popupRunStateRendered = runRendered;
        checks.popupRunStateConn = await evaluate(pop, `document.getElementById('runstate-conn')?.textContent || null`);
        pop.ws.close();
        await fetch(`http://127.0.0.1:${PORT}/json/close/${created.id}`).catch(() => {});
    } else {
        checks.popupError = 'could not open popup page';
    }
}

// Negative scope check: a non-AtCoder page must not see the content
// script globals or any status element.
{
    const other = await client.send('Target.createTarget', { url: 'https://example.com/' });
    await sleep(3000);
    const list3 = await targets();
    const otherPage = list3.find((t) => t.type === 'page' && t.url === 'https://example.com/');
    if (otherPage) {
        const oc = connect(otherPage.webSocketDebuggerUrl);
        await oc.ready;
        checks.offSiteStatusEl = await evaluate(
            oc,
            '!!document.getElementById("atc-status-pill") || !!document.getElementById("atc-status-toast")'
        );
        checks.offSiteAtc = await evaluate(oc, 'typeof globalThis.atcModules');
        oc.ws.close();
        await client.send('Target.closeTarget', { targetId: other.targetId });
    }
}

console.log(JSON.stringify(checks, null, 2));
const ok =
    checks.atcModules === 'object' &&
    checks.atcSettings === 'object' &&
    checks.atcCatalogIsArray === true &&
    typeof checks.extensionId === 'string' &&
    checks.permanentPillAbsent === true &&
    checks.serviceWorker &&
    typeof checks.optionsVersion === 'string' &&
    checks.popupRendered === true &&
    ['連携済み', '未ログイン', '不明'].includes(checks.popupCookieState) &&
    (checks.popupModuleState === 'なし' ||
        /^\d+\/\d+ 件が有効$/.test(checks.popupModuleState || '')) &&
    checks.popupRunStateRendered === true &&
    // `project を選択` is a valid rendered state: with several paired
    // projects the popup requires an explicit pick before showing
    // per-problem state — the initial '…' placeholder is still
    // rejected because the runstate block only renders post-query.
    /^(未接続|接続中|最終既知|project を選択)/.test(checks.popupRunStateConn || '') &&
    checks.offSiteStatusEl === false &&
    checks.offSiteAtc === 'undefined';
console.log(ok ? 'PASS' : 'FAIL');
client.ws.close();
process.exit(ok ? 0 : 1);
