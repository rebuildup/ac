// Vertical workflow proof for release-3-2-0 acceptance (#857/#860):
// real atc binary bridge + real Chrome + unpacked extension.
// Usage: node verify.mjs <debug-port> <bridge-port> <state-token> <shot-dir>
import { writeFileSync } from 'node:fs';

const PORT = process.argv[2];
const BRIDGE_PORT = process.argv[3];
const STATE_TOKEN = process.argv[4];
const SHOTS = process.argv[5] || '/tmp/atc-verify/shots';
const EXT = '/tmp/atc-verify/.atc/browser-extension';
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function j(url, opts) {
    const r = await fetch(url, opts);
    return r.json();
}

function connect(wsUrl) {
    const ws = new WebSocket(wsUrl);
    let id = 0;
    const pending = new Map();
    ws.onmessage = (e) => {
        const m = JSON.parse(e.data);
        if (m.id && pending.has(m.id)) {
            pending.get(m.id)(m);
            pending.delete(m.id);
        }
    };
    const ready = new Promise((res, rej) => {
        ws.onopen = res;
        ws.onerror = rej;
    });
    const send = (method, params = {}) =>
        ready.then(
            () =>
                new Promise((resolve, reject) => {
                    const mid = ++id;
                    pending.set(mid, (m) =>
                        m.error ? reject(new Error(JSON.stringify(m.error))) : resolve(m.result)
                    );
                    ws.send(JSON.stringify({ id: mid, method, params }));
                })
        );
    return { ws, send, ready };
}

async function evaluate(client, expression, contextId) {
    const params = { expression, returnByValue: true, awaitPromise: true };
    if (contextId) params.contextId = contextId;
    const r = await client.send('Runtime.evaluate', params);
    if (r.exceptionDetails) throw new Error(JSON.stringify(r.exceptionDetails));
    return r.result.value;
}

async function waitFor(client, expr, contextId, timeoutMs = 15000) {
    const end = Date.now() + timeoutMs;
    while (Date.now() < end) {
        const v = await evaluate(client, expr, contextId).catch(() => null);
        if (v) return v;
        await sleep(300);
    }
    return null;
}

async function shot(client, name) {
    const r = await client.send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(`${SHOTS}/${name}.png`, Buffer.from(r.data, 'base64'));
    console.log(`shot: ${name}.png`);
}

const version = await j(`http://127.0.0.1:${PORT}/json/version`);
const browser = connect(version.webSocketDebuggerUrl);
await browser.ready;

// Load the unpacked extension.
const loaded = await browser.send('Extensions.loadUnpacked', { path: EXT });
console.log('extension:', JSON.stringify(loaded));
const extId = loaded.id;
await sleep(1500);

async function openPage(url) {
    const t = await j(`http://127.0.0.1:${PORT}/json/new?${encodeURIComponent(url)}`, { method: 'PUT' });
    await sleep(2500);
    const list = await j(`http://127.0.0.1:${PORT}/json/list`);
    const page = list.find((x) => x.id === t.id) || list.find((x) => x.url === url);
    const c = connect(page.webSocketDebuggerUrl);
    await c.ready;
    await c.send('Page.enable');
    await c.send('Runtime.enable');
    return { target: page, client: c };
}

const out = { steps: [] };
const record = (k, v) => { out.steps.push({ k, v }); console.log(k, JSON.stringify(v)); };

// --- Step 1: BEFORE — task page without pairing fragment -------------
{
    const { client } = await openPage('https://atcoder.jp/contests/abc350/tasks/abc350_a');
    await sleep(2000);
    const chip = await evaluate(client, `document.querySelector('.atc-rs') !== null`);
    record('before.taskPage.chipAbsent', chip === false);
    await shot(client, '01-before-taskpage');
    // popup before pairing
    const pop = await openPage(`chrome-extension://${extId}/pages/popup.html`);
    await waitFor(pop.client, `document.getElementById('runstate-conn')?.textContent !== '…'`, null, 10000);
    const connBefore = await evaluate(pop.client, `document.getElementById('runstate-conn')?.textContent`);
    record('before.popup.conn', connBefore);
    await shot(pop.client, '02-before-popup');
    await j(`http://127.0.0.1:${PORT}/json/close/${pop.target.id}`).catch(() => {});
    pop.client.ws.close();
}

// --- Step 2: deliver the state pairing fragment ----------------------
{
    const frag = `atc-state=${BRIDGE_PORT}.${STATE_TOKEN}`;
    const { client } = await openPage(
        `https://atcoder.jp/contests/abc350/tasks/abc350_a#${frag}`
    );
    // content.js captures the fragment on load; stateLoop polls /state.
    // The chip appears once the first snapshot lands (~3s poll).
    const chip = await waitFor(
        client,
        `document.querySelector('.atc-rs') !== null`,
        null,
        20000
    );
    record('after.taskPage.chipPresent', chip === true);
    const chipText = await evaluate(
        client,
        `document.querySelector('.atc-rs-chip')?.textContent || null`
    );
    record('after.taskPage.chipText', chipText);
    const rsCount = await evaluate(
        client,
        `document.querySelectorAll('.atc-rs').length`
    );
    record('after.taskPage.rsCount', rsCount);
    await sleep(500);
    await shot(client, '03-after-taskpage-chip');
    // expand the details for the shot
    await evaluate(client, `document.querySelector('.atc-rs')?.setAttribute('open','')`);
    await sleep(300);
    await shot(client, '04-after-taskpage-detail');

    // task list page markers
    const list = await openPage(
        `https://atcoder.jp/contests/abc350/tasks#${frag}`
    );
    await sleep(6000);
    const listChips = await evaluate(
        list.client,
        `document.querySelectorAll('.atc-rs-list').length`
    );
    record('after.taskList.markers', listChips);
    await shot(list.client, '05-after-tasklist');
    list.client.ws.close();

    // popup after pairing
    const pop = await openPage(`chrome-extension://${extId}/pages/popup.html`);
    await waitFor(
        pop.client,
        `document.getElementById('runstate-conn')?.textContent !== '…'`,
        null,
        10000
    );
    await sleep(4000); // let stateLoop deliver the snapshot
    const connAfter = await evaluate(
        pop.client,
        `document.getElementById('runstate-conn')?.textContent`
    );
    const bodyText = await evaluate(
        pop.client,
        `document.getElementById('runstate-body')?.innerText || ''`
    );
    const projectRowHidden = await evaluate(
        pop.client,
        `document.getElementById('project-row')?.hidden`
    );
    record('after.popup.conn', connAfter);
    record('after.popup.projectRowHidden', projectRowHidden);
    record('after.popup.body', bodyText.slice(0, 400));
    await shot(pop.client, '06-after-popup');
    pop.client.ws.close();

    // negative: service token must NOT be accepted for /state via SW?
    // (SW only holds state pairing; verify /state rejects service-only
    // is covered by Rust tests — here verify popup never shows auth ops)
}

console.log('---RESULT---');
console.log(JSON.stringify(out, null, 2));
browser.ws.close();
process.exit(0);
