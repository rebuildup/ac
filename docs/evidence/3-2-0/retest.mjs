const PORT = '9250';
const sleep = (ms) => new Promise(r => setTimeout(r, ms));
const j = (u, o) => fetch(u, o).then(r => r.json());
const { writeFileSync } = await import('node:fs');

async function openAndCheck(url, match, shotName, waitMs = 14000) {
  const t = await j(`http://127.0.0.1:${PORT}/json/new?${encodeURIComponent(url)}`, { method: 'PUT' });
  await sleep(4000);
  await fetch(`http://127.0.0.1:${PORT}/json/activate/${t.id}`);
  await sleep(waitMs);
  const list = await j(`http://127.0.0.1:${PORT}/json/list`);
  const page = list.find(x => x.id === t.id);
  const ws = new WebSocket(page.webSocketDebuggerUrl);
  let id = 0; const pending = new Map(); const events = [];
  ws.onmessage = e => { const m = JSON.parse(e.data); if (m.id && pending.has(m.id)) { pending.get(m.id)(m); pending.delete(m.id); } else if (m.method) events.push(m); };
  await new Promise(r => ws.onopen = r);
  const send = (method, params={}) => new Promise((res, rej) => { const i = ++id; pending.set(i, m => m.error ? rej(new Error(JSON.stringify(m.error))) : res(m.result)); ws.send(JSON.stringify({id:i,method,params})); });
  await send('Runtime.enable'); await send('Page.enable');
  await sleep(1000);
  // dispatch visibilitychange inside isolated world to force a poll
  const contexts = events.filter(e => e.method === 'Runtime.executionContextCreated').map(e => e.params.context);
  for (const ctx of contexts) {
    const r = await send('Runtime.evaluate', { expression: 'typeof globalThis.atcModules', contextId: ctx.id, returnByValue: true });
    if (r.result && r.result.value === 'object') {
      await send('Runtime.evaluate', { expression: `document.dispatchEvent(new Event('visibilitychange'))`, contextId: ctx.id });
      await sleep(3000);
    }
  }
  const r = await send('Runtime.evaluate', { expression: `JSON.stringify({vis:document.visibilityState, chips:[...document.querySelectorAll('.atc-rs')].map(x=>({cls:x.className, text:(x.querySelector('.atc-rs-chip')?.textContent||'').slice(0,80)}))})`, returnByValue: true });
  console.log(shotName, r.result.value);
  const shot = await send('Page.captureScreenshot', { format: 'png' });
  writeFileSync(`/tmp/atc-verify/shots/${shotName}.png`, Buffer.from(shot.data, 'base64'));
  ws.close();
}

await openAndCheck('https://atcoder.jp/contests/abc350/tasks', 'tasklist', '13-after-tasklist-fixed');
await openAndCheck('https://atcoder.jp/contests/abc350/tasks/abc350_a', 'taskpage', '14-after-taskpage-fixed');
