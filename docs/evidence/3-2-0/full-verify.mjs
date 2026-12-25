const PORT = '9250';
const FRAG = 'atc-state=41000.56426d9e8b50eeb38e64c8be96ba9bc8027cfb67d5585db5';
const sleep = (ms) => new Promise(r => setTimeout(r, ms));
const j = (u, o) => fetch(u, o).then(r => r.json());

// open task page WITH pairing fragment
const t = await j(`http://127.0.0.1:${PORT}/json/new?${encodeURIComponent(`https://atcoder.jp/contests/abc350/tasks/abc350_a#${FRAG}`)}`, { method: 'PUT' });
await sleep(4000);
// activate it (headless pages start hidden)
await fetch(`http://127.0.0.1:${PORT}/json/activate/${t.id}`);
await sleep(12000); // stateLoop first fetch + run-status poll
const list = await j(`http://127.0.0.1:${PORT}/json/list`);
const page = list.find(x => x.id === t.id);
const ws = new WebSocket(page.webSocketDebuggerUrl);
let id = 0; const pending = new Map(); const events = [];
ws.onmessage = e => { const m = JSON.parse(e.data); if (m.id && pending.has(m.id)) { pending.get(m.id)(m); pending.delete(m.id); } else if (m.method) events.push(m); };
await new Promise(r => ws.onopen = r);
const send = (method, params={}) => new Promise((res, rej) => { const i = ++id; pending.set(i, m => m.error ? rej(new Error(JSON.stringify(m.error))) : res(m.result)); ws.send(JSON.stringify({id:i,method,params})); });
await send('Runtime.enable'); await send('Page.enable');
await sleep(1500);
const contexts = events.filter(e => e.method === 'Runtime.executionContextCreated').map(e => e.params.context);
let iso = null;
for (const ctx of contexts) {
  const r = await send('Runtime.evaluate', { expression: 'typeof globalThis.atcModules', contextId: ctx.id, returnByValue: true });
  if (r.result && r.result.value === 'object') iso = ctx.id;
}
console.log('iso ctx:', iso);
if (iso) {
  const d = await send('Runtime.evaluate', { expression: `(async()=>{const q=await new Promise(r=>chrome.runtime.sendMessage({type:'atc-state-query'},r));return {projects:(q&&q.projects||[]).map(p=>({id:p.projectId,reach:p.reachable,dataAt:p.dataAt,results:(p.state&&p.state.results||[]).length}))};})()`, contextId: iso, returnByValue: true, awaitPromise: true });
  console.log('query:', JSON.stringify(d.result && d.result.value));
}
const main = await send('Runtime.evaluate', { expression: `JSON.stringify({vis:document.visibilityState, chips:[...document.querySelectorAll('.atc-rs')].map(x=>x.querySelector('.atc-rs-chip')?.textContent||'?')})`, returnByValue: true });
console.log('page:', main.result.value);
const shot = await send('Page.captureScreenshot', { format: 'png' });
const { writeFileSync } = await import('node:fs');
writeFileSync('/tmp/atc-verify/shots/10-after-taskpage.png', Buffer.from(shot.data, 'base64'));
ws.close();
