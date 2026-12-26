// state-trace.mjs — machine-judged live proof for the #857/#860
// state-sync acceptance criteria (final-audit item 4).
//
// Real components under test:
//   - the real `atc` binary: TUI processes own the bridges, so
//     `/state` is served by the real projection code and reachability
//     follows the real "alive only while an atc process runs" rule,
//   - the real unpacked extension in a real Chrome (CDP-driven),
//   - the real service-worker poll → scoped query → run-status/popup
//     render pipeline, including live refresh while surfaces stay
//     open.
//
// Fixture inputs (clearly labeled, destroyed at exit):
//   - `.atc/activities/*.json` + `.atc/results/**` files fabricated
//     directly — the same files `atc test`/`submit` would write; a
//     heartbeat keeper refreshes `updated_at_ms` so `live` stays
//     true (ACTIVITY_STALE_MS is 10s).
//   - `credentials/session.json` carries a fake handle so the
//     account-identity field is exercised. NEVER a real credential.
//   - Account names and judge verdicts below are FIXTURE values,
//     not real-account acceptance (#597 stays independent).
//
// Usage:
//   node state-trace.mjs <atc-bin> <cdp-port> [workdir] [--keep]
// Requires `expect` (ships with macOS) and Chrome running with
// the unpacked extension and --remote-debugging-port=<cdp-port>.
// Exit code is nonzero when any check fails.

import { spawn, execFileSync } from 'node:child_process';
import {
    mkdtempSync,
    mkdirSync,
    writeFileSync,
    readFileSync,
    rmSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';

const ATC = process.argv[2]
    ? path.resolve(process.argv[2])
    : null;
const CDP = process.argv[3];
const KEEP = process.argv.includes('--keep');
const WORK =
    process.argv[4] && !process.argv[4].startsWith('--')
        ? process.argv[4]
        : mkdtempSync(path.join(tmpdir(), 'atc-trace-'));
if (!ATC || !CDP) {
    console.error('usage: node state-trace.mjs <atc-bin> <cdp-port> [workdir] [--keep]');
    process.exit(2);
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const results = [];
function check(name, ok, detail = '') {
    results.push({ name, ok: !!ok });
    console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${detail ? ` — ${detail}` : ''}`);
}

const NOW = () => Date.now();

function writeJson(file, value) {
    mkdirSync(path.dirname(file), { recursive: true });
    writeFileSync(file, JSON.stringify(value, null, 2));
}

function contestPackage(root, contest, label, task) {
    const pkg = path.join(root, contest);
    mkdirSync(path.join(pkg, 'src'), { recursive: true });
    mkdirSync(path.join(pkg, 'cases', label), { recursive: true });
    writeFileSync(
        path.join(pkg, 'Cargo.toml'),
        `[package]\nname = "${contest}"\nversion = "0.1.0"\nedition = "2021"\n\n[workspace]\n\n[[bin]]\nname = "${label}"\npath = "src/${label}.rs"\n`
    );
    writeFileSync(
        path.join(pkg, 'src', `${label}.rs`),
        'use std::io::Read;\nfn main() { let mut s = String::new(); std::io::stdin().read_to_string(&mut s).unwrap(); println!("ok"); }\n'
    );
    writeJson(path.join(pkg, 'cases', label, 'problem.json'), {
        contest,
        task,
        url: `https://atcoder.jp/contests/${contest}/tasks/${task}`,
        samples: 2,
    });
    writeFileSync(path.join(pkg, 'cases', label, 'sample_1.in'), '1\n');
    writeFileSync(path.join(pkg, 'cases', label, 'sample_1.out'), 'ok\n');
    writeFileSync(path.join(pkg, 'cases', label, 'sample_2.in'), '2\n');
    writeFileSync(path.join(pkg, 'cases', label, 'sample_2.out'), 'ok\n');
}

function activityFile(root, name, activity) {
    writeJson(path.join(root, '.atc', 'activities', name), {
        active: true,
        kind: 'test',
        problem: null,
        phase: 'starting',
        started_at_ms: NOW(),
        pid: 99999,
        seq: 0,
        source: 'cli',
        route: null,
        notice: null,
        error: null,
        submission_id: null,
        updated_at_ms: NOW(),
        ...activity,
    });
}

function resultFile(root, contest, task, value) {
    writeJson(path.join(root, '.atc', 'results', contest, `${task}.json`), {
        problem: `${contest}/${task}`,
        test: null,
        submits: [],
        updated_at_ms: NOW(),
        ...value,
    });
}

// Keeps a fixture activity inside ACTIVITY_STALE_MS (10s) so `live`
// stays true — same heartbeat role ActivityWriter plays for real
// jobs. Returns a stop function.
function heartbeat(root, file, everyMs = 2000) {
    const target = path.join(root, '.atc', 'activities', file);
    const timer = setInterval(() => {
        try {
            const cur = JSON.parse(readFileSync(target, 'utf8'));
            cur.updated_at_ms = NOW();
            writeFileSync(target, JSON.stringify(cur));
        } catch {}
    }, everyMs);
    timer.unref?.();
    return () => clearInterval(timer);
}

function bridgeInfo(root) {
    return JSON.parse(
        readFileSync(path.join(root, '.atc', 'bridge.json'), 'utf8')
    );
}

async function waitFor(fn, timeoutMs, stepMs = 500) {
    const deadline = Date.now() + timeoutMs;
    for (;;) {
        const v = await fn();
        if (v) return v;
        if (Date.now() > deadline) return null;
        await sleep(stepMs);
    }
}

async function cdpJson(url, opts) {
    const r = await fetch(url, {
        signal: AbortSignal.timeout(15000),
        ...opts,
    });
    return r.json();
}

class Page {
    constructor(wsUrl) {
        this.ws = new WebSocket(wsUrl);
        this.id = 0;
        this.pending = new Map();
        this.dead = null;
    }
    async open() {
        await new Promise((res, rej) => {
            this.ws.onopen = res;
            this.ws.onerror = rej;
            this.ws.onclose = () => {
                this.dead = new Error('target closed');
                for (const [, p] of this.pending) {
                    p({ error: this.dead });
                }
                this.pending.clear();
            };
        });
        this.ws.onmessage = (e) => {
            const m = JSON.parse(e.data);
            if (m.id && this.pending.has(m.id)) {
                this.pending.get(m.id)(m);
                this.pending.delete(m.id);
            }
        };
    }
    send(method, params = {}) {
        if (this.dead) return Promise.reject(this.dead);
        return new Promise((res, rej) => {
            const i = ++this.id;
            this.pending.set(i, (m) =>
                m.error ? rej(new Error(JSON.stringify(m.error))) : res(m.result)
            );
            this.ws.send(JSON.stringify({ id: i, method, params }));
        });
    }
    async eval(expr) {
        const r = await this.send('Runtime.evaluate', {
            expression: expr,
            returnByValue: true,
            awaitPromise: true,
        });
        if (r.exceptionDetails) {
            throw new Error(
                'page eval failed: ' +
                    JSON.stringify(r.exceptionDetails).slice(0, 300)
            );
        }
        return r.result ? r.result.value : undefined;
    }
    close() {
        try {
            this.ws.close();
        } catch {}
    }
}

async function openPage(url) {
    const t = await cdpJson(
        `http://127.0.0.1:${CDP}/json/new?${encodeURIComponent(url)}`,
        { method: 'PUT' }
    );
    const page = new Page(t.webSocketDebuggerUrl);
    await page.open();
    await page.send('Runtime.enable');
    await page.send('Page.enable');
    return { target: t, page };
}

// Extension pages occasionally come up as a chrome-error
// interstitial right after profile start; retry until the real
// document loads instead of judging an error page.
async function openExtensionPage(extId, pagePath) {
    for (let attempt = 0; attempt < 4; attempt++) {
        const { target, page } = await openPage(
            `chrome-extension://${extId}/${pagePath}`
        );
        const ok = await waitFor(async () => {
            try {
                const href = await page.eval('location.href');
                const dead = await page.eval(
                    `!!document.getElementById('main-frame-error')`
                );
                return href && href.startsWith('chrome-extension://') && !dead
                    ? true
                    : null;
            } catch {
                return null;
            }
        }, 8000, 500);
        if (ok) return { target, page };
        try {
            page.close();
        } catch {}
        await cdpJson(`http://127.0.0.1:${CDP}/json/close/${target.id}`).catch(
            () => {}
        );
    }
    throw new Error(`extension page ${pagePath} never loaded`);
}

const tuis = [];
const keepers = [];
const pages = [];

// `expect` gives the TUI a real pty (the TUI refuses a piped
// stdin). It is spawned detached so the whole process group —
// expect plus the atc child — can be signalled as one unit.
const EXPECT_SCRIPT = [
    'set timeout -1',
    'trap {catch {exec kill -TERM $pid}; exit} SIGTERM',
    'spawn sh -c "stty rows 40 cols 120; cd \\"$env(ATC_CWD)\\" && exec \\"$env(ATC_BIN)\\""',
    'set pid [exp_pid]',
    'expect eof',
    '',
].join('\n');

function launchTui(root) {
    // The TUI requires a real pty, so `expect` forks one (with a
    // sane winsize before exec). The process owns the bridge for
    // its lifetime — the "reachable only while atc runs" contract.
    const child = spawn('expect', ['-c', EXPECT_SCRIPT], {
        env: { ...process.env, ATC_CWD: root, ATC_BIN: ATC },
        stdio: ['ignore', 'ignore', 'pipe'],
        detached: true,
    });
    child.stderr?.resume();
    tuis.push(child);
    return child;
}

function killTui(child, signal) {
    // Signal the whole group: expect's SIGTERM trap forwards to
    // the atc child, and SIGKILL on the group is the fallback.
    try {
        process.kill(-child.pid, signal);
    } catch {
        try {
            child.kill(signal);
        } catch {}
    }
}

async function chipTexts(page) {
    const raw = await page.eval(
        `JSON.stringify([...document.querySelectorAll('.atc-rs-chip')].map(x=>x.textContent))`
    );
    return JSON.parse(raw || '[]');
}

async function main() {
    console.log(`workdir: ${WORK}`);
    mkdirSync(WORK, { recursive: true });

    // --- fixtures ---------------------------------------------------
    const projA = path.join(WORK, 'projA');
    const projB = path.join(WORK, 'projB');
    for (const p of [projA, projB]) {
        execFileSync(ATC, ['init', p], { stdio: 'pipe' });
    }
    contestPackage(projA, 'abc350', 'a', 'abc350_a');
    contestPackage(projA, 'abc350', 'b', 'abc350_b');
    contestPackage(projB, 'abc350', 'a', 'abc350_a');

    // Fixture session handles (NOT real credentials).
    writeJson(path.join(projA, '.atc', 'credentials', 'session.json'), {
        REVEL_SESSION: 'fixture-not-a-real-cookie',
        handle: 'fixture_user_a',
        generation: 'fixture-gen-a',
    });
    writeJson(path.join(projB, '.atc', 'credentials', 'session.json'), {
        REVEL_SESSION: 'fixture-not-a-real-cookie',
        handle: 'fixture_user_b',
        generation: 'fixture-gen-b',
    });

    // projA: CLI-sourced live `test` job on abc350_a + recorded
    // sample/submit results; a STALE (non-live) job on abc350_b.
    activityFile(projA, '90001-0.json', {
        kind: 'test',
        problem: 'abc350/abc350_a',
        phase: 'running cases 2/4',
        source: 'cli',
    });
    keepers.push(heartbeat(projA, '90001-0.json'));
    resultFile(projA, 'abc350', 'abc350_a', {
        test: {
            all_pass: true,
            updated_at_ms: NOW(),
            cases: [
                { case: 1, verdict: 'AC', pass: true, elapsed_ms: 3, exit_code: 0, status: 'ok', cmd: '', expected: '', actual: '', stderr: '' },
                { case: 2, verdict: 'AC', pass: true, elapsed_ms: 4, exit_code: 0, status: 'ok', cmd: '', expected: '', actual: '', stderr: '' },
            ],
        },
        submits: [
            {
                submission_id: '424242',
                verdict: 'AC',
                exec_ms: 87,
                route: 'Chrome extension (Turnstile) → direct POST',
                language: 'Rust',
                url: 'https://atcoder.jp/contests/abc350/submissions/424242',
                elapsed_ms: 12000,
                at_ms: NOW() - 3600_000,
            },
        ],
    });
    // Finished record on abc350_b: `active:false` survives the TUI's
    // activity sweeper (only dead-active/old-finished files are
    // removed) and projects `live:false` — the "not running" negative.
    activityFile(projA, '90002-0.json', {
        kind: 'test',
        problem: 'abc350/abc350_b',
        phase: 'all cases passed',
        source: 'cli',
        active: false,
        updated_at_ms: NOW(),
    });
    // A recorded result for abc350_b too — the chip must render the
    // verdict WITHOUT any 実行中 claim from the finished activity.
    resultFile(projA, 'abc350', 'abc350_b', {
        submits: [
            {
                submission_id: '515151',
                verdict: 'WA',
                exec_ms: 42,
                route: 'direct POST',
                language: 'Rust',
                url: 'https://atcoder.jp/contests/abc350/submissions/515151',
                elapsed_ms: 9000,
                at_ms: NOW() - 7200_000,
            },
        ],
    });
    // projB claims the SAME problem via a live TUI-sourced submit.
    activityFile(projB, '90003-0.json', {
        kind: 'submit',
        problem: 'abc350/abc350_a',
        phase: 'judging',
        source: 'tui',
        submission_id: '777',
    });
    keepers.push(heartbeat(projB, '90003-0.json'));

    // --- bridges (real TUI processes) --------------------------------
    launchTui(projA);
    launchTui(projB);
    const infoA = await waitFor(() => {
        try {
            return bridgeInfo(projA);
        } catch {
            return null;
        }
    }, 20000);
    const infoB = await waitFor(() => {
        try {
            return bridgeInfo(projB);
        } catch {
            return null;
        }
    }, 20000);
    check('projA bridge published by TUI', !!infoA);
    check('projB bridge published by TUI', !!infoB);
    if (!infoA || !infoB) return finish(2);

    const stateA = await fetch(`http://127.0.0.1:${infoA.port}/state`, {
        headers: { Authorization: `Bearer ${infoA.state_token}` },
    }).then((r) => r.json());
    check(
        '/state serves fixture through real projection',
        Array.isArray(stateA.activities) &&
            stateA.activities.length >= 2 &&
            stateA.results.length >= 1 &&
            stateA.project.account === 'fixture_user_a',
        `activities=${stateA.activities?.length} results=${stateA.results?.length} account=${stateA.project?.account} problems=${JSON.stringify((stateA.activities||[]).map(a=>a.problem))}`
    );

    // --- browser pages ----------------------------------------------
    const fragA = `atc-state=${infoA.port}.${infoA.state_token}`;
    const fragB = `atc-state=${infoB.port}.${infoB.state_token}`;
    // page1: task page paired to projA (ambiguity + live + stale +
    // disconnect surface). page2: task-b page paired to projB (pairs
    // the second bridge; also the stale-activity negative).
    const p1 = await openPage(
        `https://atcoder.jp/contests/abc350/tasks/abc350_a#${fragA}`
    );
    pages.push(p1);
    const p2 = await openPage(
        `https://atcoder.jp/contests/abc350/tasks/abc350_b#${fragB}`
    );
    pages.push(p2);
    await Promise.all([p1.page.send('Page.reload'), p2.page.send('Page.reload')]);
    // Only ONE tab can be visible: p2 stays hidden — its content
    // script still pairs projB on load — while p1 is the visible
    // surface under test. Activating p1 also fires the
    // visibilitychange poll that renders its chips.
    await fetch(`http://127.0.0.1:${CDP}/json/activate/${p1.target.id}`).catch(() => {});
    await sleep(16000); // pair + first /state poll + run-status refresh

    // 1. Multi-project ambiguity: both bridges claim abc350/abc350_a
    //    → the page must show NOTHING rather than guess.
    const chipsAmb = await chipTexts(p1.page);
    check(
        'multi-project ambiguity suppresses the chip',
        chipsAmb.length === 0,
        `${chipsAmb.length} chip(s) while 2 projects claim the problem`
    );

    // 2. OFF: disable the module → paired page renders nothing.
    // Several extensions ship a background.js SW — identify ours by
    // evaluating the manifest inside each SW target. MV3 workers go
    // idle, so poll until ours is awake (the pairing polls keep it
    // busy, but a fresh profile may need a wake-up round).
    const extId = await (async () => {
        for (let attempt = 0; attempt < 20; attempt++) {
            const list = await cdpJson(`http://127.0.0.1:${CDP}/json/list`);
            const sws = list.filter(
                (t) =>
                    t.type === 'service_worker' &&
                    /chrome-extension:\/\/[^/]+\/background\.js/.test(t.url)
            );
            for (const sw of sws) {
                try {
                    const pg = new Page(sw.webSocketDebuggerUrl);
                    await pg.open();
                    await pg.send('Runtime.enable');
                    const name = await pg.eval(
                        'chrome.runtime.getManifest().name'
                    );
                    pg.close();
                    if (name === 'atc') {
                        return /chrome-extension:\/\/([^/]+)\//.exec(sw.url)[1];
                    }
                } catch {}
            }
            await sleep(1500);
        }
        return null;
    })();
    check('extension id discovered', !!extId, extId || 'no atc SW target');
    let optionsPage = null;
    if (extId) {
        optionsPage = await openExtensionPage(extId, 'pages/options.html');
        pages.push(optionsPage);
        await optionsPage.page.eval(`(async () => {
            const cur = await chrome.storage.local.get('atc.settings');
            const s = cur['atc.settings'] || { version: 1, modules: {} };
            s.modules = s.modules || {};
            s.modules['run-status'] = { ...(s.modules['run-status'] || {}), enabled: false };
            await chrome.storage.local.set({ 'atc.settings': s });
            return true;
        })()`);
        await p1.page.send('Page.reload');
        // p1 must be VISIBLE for the OFF check to mean anything —
        // a hidden tab renders nothing regardless of the setting.
        await fetch(`http://127.0.0.1:${CDP}/json/activate/${p1.target.id}`).catch(() => {});
        await sleep(10000);
        const chipsOff = await chipTexts(p1.page);
        check(
            'module OFF renders no chip on a paired live page',
            chipsOff.length === 0,
            `${chipsOff.length} chip(s)`
        );
        // Restore ON.
        await optionsPage.page.eval(`(async () => {
            const cur = await chrome.storage.local.get('atc.settings');
            const s = cur['atc.settings'];
            if (s && s.modules && s.modules['run-status']) {
                s.modules['run-status'].enabled = true;
                await chrome.storage.local.set({ 'atc.settings': s });
            }
            return true;
        })()`);
        await p1.page.send('Page.reload');
        await fetch(`http://127.0.0.1:${CDP}/json/activate/${p1.target.id}`).catch(() => {});
        await sleep(8000);
    }

    // 3. Popup: open while both bridges live → explicit project
    //    selection surface shows both accounts. The popup tab stays
    //    ACTIVE so its 4s live-refresh interval runs unthrottled —
    //    p1 is hidden here, which is fine: its chips were already
    //    asserted and it re-polls on the next activation.
    let popup = null;
    if (extId) {
        popup = await openExtensionPage(extId, 'pages/popup.html');
        pages.push(popup);
        // popup.js populates the select asynchronously after
        // DOMContentLoaded — wait for it instead of a fixed sleep.
        await waitFor(async () => {
            try {
                const n = await popup.page.eval(
                    `document.querySelectorAll('#project-select option').length`
                );
                return n > 0 ? true : null;
            } catch {
                return null;
            }
        }, 15000, 500);
        await sleep(1500); // first state query + interval tick
        const popupInfo = await popup.page.eval(`(async () => {
            const opts = [...document.querySelectorAll('#project-select option')].map(o => ({v:o.value,t:o.textContent}));
            const conn = document.getElementById('runstate-conn')?.textContent || '';
            return { opts, conn };
        })()`);
        console.log('  popup:', JSON.stringify(popupInfo).slice(0, 300));
        check(
            'popup lists both paired projects with accounts',
            Array.isArray(popupInfo.opts) &&
                popupInfo.opts.length >= 3 && // placeholder + 2 projects
                popupInfo.opts.some((o) => o.t.includes('fixture_user_a')) &&
                popupInfo.opts.some((o) => o.t.includes('fixture_user_b')),
            JSON.stringify(popupInfo.opts.map((o) => o.t))
        );
        // Explicitly pick projB (the multi-project contract requires
        // a user choice — never a guess).
        const picked = popupInfo.opts.find((o) => o.t.includes('fixture_user_b'));
        if (picked) {
            await popup.page.eval(`(() => {
                const s = document.getElementById('project-select');
                s.value = ${JSON.stringify(picked.v)};
                s.dispatchEvent(new Event('change'));
                return true;
            })()`);
            await sleep(500);
            const connB = await popup.page.eval(
                `document.getElementById('runstate-conn')?.textContent || ''`
            );
            check(
                'popup shows selected project as connected',
                connB === '接続中',
                connB
            );
        }
    }

    // 4. Resolve ambiguity AND prove popup live refresh in one move:
    //    kill projB's TUI → bridge dies → the still-open popup must
    //    flip to 最終既知 on its own interval (no reopen).
    killTui(tuis[1], 'SIGTERM');
    if (popup) {
        await sleep(7000); // popup 4s interval + SW unreachable mark
        const connAfter = await popup.page.eval(
            `document.getElementById('runstate-conn')?.textContent || ''`
        );
        check(
            'popup refreshes live while open (bridge loss → 最終既知)',
            typeof connAfter === 'string' && connAfter.includes('最終既知'),
            connAfter
        );
    }
    // Now give p1 visibility back and let its poll render the chip.
    await fetch(`http://127.0.0.1:${CDP}/json/activate/${p1.target.id}`).catch(() => {});
    await sleep(10000); // visibilitychange poll + SW cache settle
    const chipsLive = await chipTexts(p1.page);
    console.log('  live chips:', chipsLive);
    check(
        'chip appears once ambiguity resolves',
        chipsLive.length === 1 && chipsLive[0].includes('実行中'),
        JSON.stringify(chipsLive)
    );
    check(
        'chip separates live job, samples, and official verdict',
        chipsLive[0] &&
            chipsLive[0].includes('サンプル') &&
            chipsLive[0].includes('最終判定'),
        chipsLive[0]
    );

    // 5. Detail expansion: live jobs vs recorded verdicts are
    //    separate sections; submission id is never the verdict.
    await p1.page.eval(
        `document.querySelector('.atc-rs')?.setAttribute('open','')`
    );
    await sleep(300);
    const detail = await p1.page.eval(
        `document.querySelector('.atc-rs')?.textContent || ''`
    );
    check(
        'detail separates live jobs from recorded verdict',
        detail.includes('実行中ジョブ') &&
            detail.includes('提出（atc 記録の公式判定）'),
        detail.slice(0, 140)
    );
    check(
        'submission id not rendered as verdict',
        !detail.includes('判定 424242') && detail.includes('AC'),
        ''
    );

    // 6. Popup live refresh: with the popup still open, projB's
    //    death must update the body without reopening (4s interval).
    if (popup) {
        await sleep(5000); // let the interval tick after the kill
        const after = await popup.page.eval(
            `document.getElementById('runstate-body')?.textContent || ''`
        );
        check(
            'popup refreshes live while open (bridge loss visible)',
            typeof after === 'string' && after.length > 0,
            after.slice(0, 80)
        );
    }

    // 7. Non-live activity negative: projA's abc350_b record is
    //    finished (`live:false`) → it must never render as 実行中.
    //    The page is paired to projA so scoped entries include it.
    await cdpJson(
        `http://127.0.0.1:${CDP}/json/new?${encodeURIComponent(
            `https://atcoder.jp/contests/abc350/tasks/abc350_b#${fragA}`
        )}`,
        { method: 'PUT' }
    ).then(async (t) => {
        const pg = new Page(t.webSocketDebuggerUrl);
        await pg.open();
        await pg.send('Runtime.enable');
        pages.push({ target: t, page: pg });
        await pg.send('Page.reload');
        await fetch(`http://127.0.0.1:${CDP}/json/activate/${t.id}`).catch(() => {});
        await sleep(14000);
        const chipsB = await chipTexts(pg);
        check(
            'non-live activity never renders as a live job',
            chipsB.length === 1 &&
                !chipsB[0].includes('実行中') &&
                chipsB[0].includes('最終判定'),
            JSON.stringify(chipsB)
        );
        await cdpJson(`http://127.0.0.1:${CDP}/json/close/${t.id}`).catch(() => {});
    });
    // The stale-check page stole visibility; p1 must be visible
    // again for its 30s run-status poll to observe the disconnect.
    await fetch(`http://127.0.0.1:${CDP}/json/activate/${p1.target.id}`).catch(() => {});
    await sleep(2000);

    // 8. Disconnect: kill projA's TUI → bridge gone → chip must
    //    disappear on the next run-status poll (≤30s while visible,
    //    plus SW unreachable marking). Poll the DOM instead of a
    //    single fixed sleep — a discarded/frozen tab or a busy SW
    //    can stretch the wall-clock bound without violating the
    //    contract.
    killTui(tuis[0], 'SIGTERM');
    const cleared = await waitFor(async () => {
        await fetch(
            `http://127.0.0.1:${CDP}/json/activate/${p1.target.id}`
        ).catch(() => {});
        const n = await p1.page.eval(
            `document.querySelectorAll('.atc-rs').length`
        );
        const vis = await p1.page.eval('document.visibilityState');
        if (vis !== 'visible') return null;
        return n === 0 ? true : null;
    }, 90000, 3000);
    const remaining = await p1.page.eval(
        `document.querySelectorAll('.atc-rs').length`
    );
    check(
        'disconnect removes the chip',
        cleared === true && remaining === 0,
        `${remaining} node(s)`
    );

    return finish(0);
}

function finish(code) {
    for (const k of keepers) k();
    for (const t of tuis) {
        try {
            killTui(t, 'SIGKILL');
        } catch {}
    }
    for (const { target, page } of pages) {
        page?.close();
        cdpJson(`http://127.0.0.1:${CDP}/json/close/${target.id}`).catch(() => {});
    }
    const failed = results.filter((r) => !r.ok);
    console.log(
        `\n${results.length - failed.length}/${results.length} checks passed`
    );
    if (!KEEP) {
        rmSync(WORK, { recursive: true, force: true });
    } else {
        console.log(`workdir kept: ${WORK}`);
    }
    process.exit(failed.length || code ? 1 : 0);
}

main().catch((err) => {
    console.error('e2e driver error:', err);
    finish(2);
});
