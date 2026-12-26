// state-trace.mjs — machine-judged live proof for the #857/#860
// state-sync acceptance criteria (final-audit item 4, re-audit
// comment-8088737109).
//
// Real components under test:
//   - the real `atc` binary end to end: `atc test` CLI runs and
//     TUI `t` jobs produce the activity/result files themselves —
//     running → result → disconnect is NEVER hand-made,
//   - the real unpacked extension in a real Chrome (CDP-driven),
//   - the real service-worker poll → scoped query → run-status/popup
//     render pipeline, including live refresh while surfaces stay
//     open.
//
// Fixture inputs (clearly labeled, destroyed at exit):
//   - contest packages with sample cases; the `a` solution sleeps
//     per case so the live-job window is observable,
//   - `credentials/session.json` carries a fake handle so the
//     account-identity field is exercised. NEVER a real credential.
//   - Submit records merged into real `atc test` result files —
//     `atc submit` needs AtCoder, so judge verdicts stay synthetic
//     fixtures (account names and verdicts are FIXTURE values, not
//     real-account acceptance; #597 stays independent).
//
// Workdir contract: `[workdir]` is only a *parent* — the script
// always creates its own `atc-trace-*` subdirectory via mkdtemp and
// deletes exactly that subdirectory. A sentinel file in the parent
// survives every exit path, including init failure.
//
// Usage:
//   node state-trace.mjs <atc-bin> <cdp-port> [workdir] [--keep]
// Requires `expect` (ships with macOS) and Chrome for Testing
// running with the unpacked extension and
// --remote-debugging-port=<cdp-port>.
// Exit code is nonzero when any check fails.

import { spawn, execFileSync } from 'node:child_process';
import {
    mkdtempSync,
    mkdirSync,
    writeFileSync,
    readFileSync,
    existsSync,
    createWriteStream,
    rmSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';

const ATC = process.argv[2]
    ? path.resolve(process.argv[2])
    : null;
const CDP = process.argv[3];
const KEEP = process.argv.includes('--keep');
const WORK_PARENT =
    process.argv[4] && !process.argv[4].startsWith('--')
        ? path.resolve(process.argv[4])
        : tmpdir();
if (!ATC || !CDP) {
    console.error(
        'usage: node state-trace.mjs <atc-bin> <cdp-port> [workdir] [--keep]'
    );
    process.exit(2);
}
mkdirSync(WORK_PARENT, { recursive: true });
// The script only ever owns this freshly-created subdirectory —
// never the user-supplied parent itself.
const WORK = mkdtempSync(path.join(WORK_PARENT, 'atc-trace-'));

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

function readJson(file) {
    return JSON.parse(readFileSync(file, 'utf8'));
}

// `sleepMs` per case keeps the live-activity window observable; the
// default `atc test` timeout is 30s/case so stay well under it.
function contestPackage(root, contest, label, task, sleepMs, wrongSample) {
    const pkg = path.join(root, contest);
    mkdirSync(path.join(pkg, 'src'), { recursive: true });
    mkdirSync(path.join(pkg, 'cases', label), { recursive: true });
    // A package can hold several problems: append a [[bin]] section
    // per label instead of overwriting the manifest (a second
    // contestPackage call must not unregister the first bin).
    const manifest = path.join(pkg, 'Cargo.toml');
    const binBlock = `[[bin]]\nname = "${label}"\npath = "src/${label}.rs"\n`;
    if (existsSync(manifest)) {
        writeFileSync(manifest, readFileSync(manifest, 'utf8') + '\n' + binBlock);
    } else {
        writeFileSync(
            manifest,
            `[package]\nname = "${contest}"\nversion = "0.1.0"\nedition = "2021"\n\n[workspace]\n\n${binBlock}`
        );
    }
    writeFileSync(
        path.join(pkg, 'src', `${label}.rs`),
        'use std::io::Read;\nuse std::time::Duration;\nfn main() { let mut s = String::new(); std::io::stdin().read_to_string(&mut s).unwrap(); std::thread::sleep(Duration::from_millis(' +
            sleepMs +
            ')); println!("ok"); }\n'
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
    // A wrong second sample yields a real WA verdict, not a fixture.
    writeFileSync(
        path.join(pkg, 'cases', label, 'sample_2.out'),
        wrongSample ? 'bad\n' : 'ok\n'
    );
}

function bridgeInfo(root) {
    return readJson(path.join(root, '.atc', 'bridge.json'));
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
const cliTests = [];
const pages = [];

// `expect` gives the TUI a real pty (the TUI refuses a piped
// stdin). It is spawned detached so the whole process group —
// expect plus the atc child — can be signalled as one unit. `keys`
// is an optional literal keystroke sent once after `keyDelayMs` —
// this is how the TUI's real `t` (run test) binding is exercised.
function expectScript(keyDelayMs, keys) {
    return [
        'set timeout -1',
        'trap {catch {exec kill -TERM $pid}; exit} SIGTERM',
        'spawn sh -c "stty rows 40 cols 120; cd \\"$env(ATC_CWD)\\" && exec \\"$env(ATC_BIN)\\""',
        'set pid [exp_pid]',
        keys ? `after ${keyDelayMs} {send "${keys}"}` : '',
        'expect eof',
        '',
    ].join('\n');
}

function launchTui(root, keys, keyDelayMs = 10000) {
    const child = spawn('expect', ['-c', expectScript(keyDelayMs, keys)], {
        env: { ...process.env, ATC_CWD: root, ATC_BIN: ATC },
        stdio: ['ignore', 'ignore', 'pipe'],
        detached: true,
    });
    child.stderr?.resume();
    tuis.push(child);
    return child;
}

// Real `atc test` CLI run inside a contest package. The process
// owns its activity heartbeat for the run's duration; on exit the
// record goes `active:false` and the result file is real.
let cliLogSeq = 0;
function runCliTest(root, selector, extraArgs = []) {
    const args = ['test', ...(selector ? [selector] : []), ...extraArgs];
    const tag = `cli-test-${++cliLogSeq}-${selector || 'all'}`;
    const out = createWriteStream(path.join(WORK, `${tag}.log`));
    const child = spawn(ATC, args, {
        cwd: root,
        stdio: ['ignore', 'pipe', 'pipe'],
    });
    child.stdout?.pipe(out);
    child.stderr?.pipe(out);
    cliTests.push(child);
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

async function activate(targetId) {
    await fetch(`http://127.0.0.1:${CDP}/json/activate/${targetId}`).catch(
        () => {}
    );
}

// Merges a synthetic submit record into a REAL `atc test` result
// file. `atc submit` requires AtCoder, so judge verdicts cannot be
// produced offline — the test/sample half of the record stays 100%
// real; only this appended entry is a labeled fixture.
function mergeSubmitFixture(root, contest, task, submit) {
    const file = path.join(root, '.atc', 'results', contest, `${task}.json`);
    const data = readJson(file);
    data.submits = [...(data.submits || []), submit];
    data.updated_at_ms = NOW();
    writeJson(file, data);
}

function submitFixture(id, verdict, atMs) {
    return {
        submission_id: id,
        verdict,
        exec_ms: 87,
        route: 'Chrome extension (Turnstile) → direct POST',
        language: 'Rust',
        url: `https://atcoder.jp/contests/abc350/submissions/${id}`,
        elapsed_ms: 12000,
        at_ms: atMs,
    };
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
    // `a` sleeps 40s/case (cases run in parallel → ~40s + build,
    // under the --timeout 60 bound) so the live window covers the
    // whole browser phase; `b` sleeps 4s and has a wrong second
    // sample → real WA verdict. projB's `a` sleeps less but still
    // outlives the popup live assert (TUI jobs keep the 30s default
    // per-case timeout, so stay under it).
    contestPackage(projA, 'abc350', 'a', 'abc350_a', 40000, false);
    contestPackage(projA, 'abc350', 'b', 'abc350_b', 4000, true);
    contestPackage(projB, 'abc350', 'a', 'abc350_a', 25000, false);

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

    // --- bridges first ---------------------------------------------
    // The TUI processes own the bridges. projB gets a real `t`
    // keystroke (sent ~20s in) → its only problem (abc350_a) runs a
    // real TUI-sourced test job.
    //
    // Ordering contract: CLI `atc test` also runs `ensure_state` —
    // the FULL bridge ensure — so it joins the bridge election. It
    // must only start AFTER the TUI bridge is published and the
    // pages have paired; otherwise a short-lived CLI can win the
    // election, die with the bridge, and 401-drop the pairing.
    launchTui(projA);
    launchTui(projB, 't', 20000);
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

    // bridge.json is published before the listener is guaranteed
    // ready — retry the first /state fetch instead of racing it.
    const stateA = await waitFor(async () => {
        try {
            const r = await fetch(`http://127.0.0.1:${infoA.port}/state`, {
                headers: { Authorization: `Bearer ${infoA.state_token}` },
                signal: AbortSignal.timeout(5000),
            });
            return r.ok ? await r.json() : null;
        } catch {
            return null;
        }
    }, 20000, 500);
    check(
        '/state serves TUI-owned bridge projection',
        !!(stateA && stateA.project && stateA.project.account),
        `account=${stateA?.project?.account}`
    );

    // --- browser pages: pair against the stable TUI-owned bridge --
    const fragA = `atc-state=${infoA.port}.${infoA.state_token}`;
    const fragB = `atc-state=${infoB.port}.${infoB.state_token}`;
    // p1: abc350_a paired to projA — ambiguity while projB lives,
    //     then the live+result chip surface.
    const p1 = await openPage(
        `https://atcoder.jp/contests/abc350/tasks/abc350_a#${fragA}`
    );
    pages.push(p1);
    // p2: abc350_b paired to projB — pairs the second bridge; its
    //     content script still pairs on load while hidden.
    const p2 = await openPage(
        `https://atcoder.jp/contests/abc350/tasks/abc350_b#${fragB}`
    );
    pages.push(p2);
    // p3: abc350_b paired to projA — a UNIQUE match (only projA has
    //     problem b), used for the strict ON→OFF→ON module check and
    //     the finished-record negative.
    const p3 = await openPage(
        `https://atcoder.jp/contests/abc350/tasks/abc350_b#${fragA}`
    );
    pages.push(p3);
    await Promise.all(
        [p1, p2, p3].map(({ page }) => page.send('Page.reload'))
    );
    // Only ONE tab can be visible: p1 is the visible surface under
    // test; activating it fires the visibilitychange poll.
    await activate(p1.target.id);
    await sleep(16000); // pair + first /state poll + run-status refresh

    // --- real CLI runs (post-pairing; they adopt the TUI bridge) ---
    // `abc350_b` finishes quickly (real WA result + finished
    // activity for the p3 negative); `abc350_a` stays live through
    // the browser phase (~45s incl. build).
    const testB = runCliTest(path.join(projA, 'abc350'), 'abc350_b');
    const testBExit = new Promise((res) => testB.on('exit', (c) => res(c)));
    const testA1 = runCliTest(path.join(projA, 'abc350'), 'abc350_a', [
        '--timeout',
        '60',
    ]);
    const testA1Exit = new Promise((res) =>
        testA1.on('exit', (c) => res(c))
    );
    await sleep(12000); // job start + first live activities

    // 1. Multi-project ambiguity: both bridges claim abc350/abc350_a
    //    (projA CLI live job + projB TUI job/result) → NOTHING.
    const chipsAmb = await chipTexts(p1.page);
    check(
        'multi-project ambiguity suppresses the chip',
        chipsAmb.length === 0,
        `${chipsAmb.length} chip(s) while 2 projects claim the problem`
    );

    // 2. Popup while both bridges live: explicit project selection,
    //    account labels, and a LIVE `.prob.live`/`.jobs` row. The
    //    live assert selects projA — its CLI `atc test` job has a
    //    ~45s window, much wider than projB's ~30s TUI job.
    let popup = null;
    const extId = await discoverExtensionId();
    check('extension id discovered', !!extId, extId || 'no atc SW target');
    const pickProject = async (frag) =>
        popup.page.eval(`(() => {
            const s = document.getElementById('project-select');
            const o = [...s.options].find(o => o.textContent.includes(${JSON.stringify(frag)}));
            if (!o) return null;
            s.value = o.value;
            s.dispatchEvent(new Event('change'));
            return o.value;
        })()`);
    if (extId) {
        popup = await openExtensionPage(extId, 'pages/popup.html');
        pages.push(popup);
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
        // Diagnostic: the unscoped project list the SW actually
        // serves — pairing/fetch problems show up here directly.
        const diag = await popup.page.eval(`(async () => {
            const r = await chrome.runtime.sendMessage({ type: 'atc-state-query' });
            return (r && r.projects || []).map(p => ({
                id: p.projectId && p.projectId.slice(0, 8),
                reachable: p.reachable,
                account: p.state && p.state.project && p.state.project.account,
                acts: (p.state && p.state.activities || []).map(a => a.problem + ':' + a.live),
                results: (p.state && p.state.results || []).map(r => r.problem),
            }));
        })()`);
        console.log('  state-query:', JSON.stringify(diag).slice(0, 1200));
        check(
            'popup lists both paired projects with accounts',
            Array.isArray(popupInfo.opts) &&
                popupInfo.opts.length >= 3 && // placeholder + 2 projects
                popupInfo.opts.some((o) => o.t.includes('fixture_user_a')) &&
                popupInfo.opts.some((o) => o.t.includes('fixture_user_b')),
            JSON.stringify(popupInfo.opts.map((o) => o.t))
        );
        // Pick projA first: its live CLI job must render
        // `.prob.live` with a `.jobs` list BEFORE any disconnect —
        // the post-kill check asserts the same nodes VANISH.
        const pickedA = await pickProject('fixture_user_a');
        check('popup project pick (projA) accepted', !!pickedA, String(pickedA));
        await sleep(1000);
        const liveDom = await popup.page.eval(`(() => ({
            probLive: document.querySelectorAll('#runstate-body .prob.live').length,
            jobs: document.querySelectorAll('#runstate-body .jobs li').length,
        }))()`);
        check(
            'popup renders .prob.live with .jobs while bridge+job live',
            liveDom.probLive >= 1 && liveDom.jobs >= 1,
            JSON.stringify(liveDom)
        );
        // Then pick projB — the project the disconnect check kills —
        // and confirm it reports connected.
        const pickedB = await pickProject('fixture_user_b');
        if (pickedB) {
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

    // 3. `abc350_b` real result must exist before the p3 checks;
    //    merge the synthetic submit fixture (atc submit needs
    //    AtCoder — offline impossible, judge records stay fixtures).
    const testBCode = await Promise.race([
        testBExit,
        sleep(90000).then(() => 'timeout'),
    ]);
    const resultB = path.join(projA, '.atc', 'results', 'abc350', 'abc350_b.json');
    check(
        'fast atc test wrote real abc350_b result',
        existsSync(resultB),
        `exit=${testBCode}`
    );
    if (existsSync(resultB)) {
        mergeSubmitFixture(projA, 'abc350', 'abc350_b',
            submitFixture('515151', 'WA', NOW() - 7200_000));
    }

    // 4. Strict ON→OFF→ON on p3 — a UNIQUE-match page, so the OFF
    //    assertion cannot be masked by ambiguity suppression.
    if (extId) {
        const optionsPage = await openExtensionPage(extId, 'pages/options.html');
        pages.push(optionsPage);
        const setEnabled = (on) =>
            optionsPage.page.eval(`(async (on) => {
                const cur = await chrome.storage.local.get('atc.settings');
                const s = cur['atc.settings'] || { version: 1, modules: {} };
                s.modules = s.modules || {};
                s.modules['run-status'] = { ...(s.modules['run-status'] || {}), enabled: on };
                await chrome.storage.local.set({ 'atc.settings': s });
                return true;
            })(${on})`);
        const reloadVisible = async (page) => {
            await page.page.send('Page.reload');
            await activate(page.target.id);
        };
        // ON baseline: unique match → chip present. p3 was hidden
        // while p1 was the visible surface, so activate it first —
        // run-status only polls while visible — and require the
        // merged fixture verdict so the baseline proves a fresh,
        // fully-populated render rather than a stale cache entry.
        await activate(p3.target.id);
        const chipsOn = await waitFor(async () => {
            const n = await chipTexts(p3.page);
            return n.length === 1 && n[0].includes('最終判定') ? n : null;
        }, 60000, 1000);
        check(
            'module ON renders chip on unique-match page',
            !!chipsOn && chipsOn[0].includes('最終判定'),
            JSON.stringify(chipsOn)
        );
        // OFF: reload with the module disabled → nothing renders.
        await setEnabled(false);
        await reloadVisible(p3);
        await sleep(10000);
        const chipsOff = await chipTexts(p3.page);
        check(
            'module OFF renders no chip on a paired live page',
            chipsOff.length === 0,
            `${chipsOff.length} chip(s)`
        );
        // ON again: the chip returns — proving OFF actually gated it.
        await setEnabled(true);
        await reloadVisible(p3);
        const chipsBack = await waitFor(async () => {
            const n = await chipTexts(p3.page);
            return n.length === 1 ? n : null;
        }, 60000, 1000);
        check(
            'module re-enabled restores the chip (ON→OFF→ON)',
            !!chipsBack,
            JSON.stringify(chipsBack)
        );
    }

    // 5. `abc350_a` real result: wait for the CLI run to finish
    //    (real running→result transition), merge the submit fixture,
    //    then start a SECOND real `atc test abc350_a` so a live job
    //    coexists with the recorded result.
    // `atc test` exits nonzero when any case fails, so completion is
    // judged by the real result file it wrote, not the exit code.
    const testA1Code = await Promise.race([
        testA1Exit,
        sleep(240000).then(() => 'timeout'),
    ]);
    const resultA = path.join(projA, '.atc', 'results', 'abc350', 'abc350_a.json');
    check(
        'first atc test wrote real abc350_a result',
        existsSync(resultA),
        `exit=${testA1Code}`
    );
    if (existsSync(resultA)) {
        mergeSubmitFixture(projA, 'abc350', 'abc350_a',
            submitFixture('424242', 'AC', NOW() - 3600_000));
    }
    const test2 = runCliTest(path.join(projA, 'abc350'), 'abc350_a', [
        '--timeout',
        '60',
    ]);

    // 6. Resolve ambiguity AND prove popup live refresh: kill projB's
    //    TUI → bridge dies → the still-open popup (projB selected)
    //    must flip to 最終既知 on its own interval AND lose
    //    `.prob.live`/`.jobs`.
    killTui(tuis[1], 'SIGTERM');
    if (popup) {
        await activate(popup.target.id); // popup interval needs visibility
        await sleep(7000); // popup 4s interval + SW unreachable mark
        const connAfter = await popup.page.eval(
            `document.getElementById('runstate-conn')?.textContent || ''`
        );
        check(
            'popup refreshes live while open (bridge loss → 最終既知)',
            typeof connAfter === 'string' && connAfter.includes('最終既知'),
            connAfter
        );
        const deadDom = await popup.page.eval(`(() => ({
            probLive: document.querySelectorAll('#runstate-body .prob.live').length,
            jobs: document.querySelectorAll('#runstate-body .jobs').length,
        }))()`);
        check(
            'popup live job rows vanish after bridge loss',
            deadDom.probLive === 0 && deadDom.jobs === 0,
            JSON.stringify(deadDom)
        );
    }
    // Now give p1 visibility back and let its poll render the chip —
    // projA's second real test is live AND its first result recorded.
    await activate(p1.target.id);
    await sleep(10000); // visibilitychange poll + SW cache settle
    const chipsLive = await waitFor(async () => {
        const n = await chipTexts(p1.page);
        return n.length === 1 ? n : null;
    }, 75000, 2000);
    console.log('  live chips:', chipsLive);
    check(
        'chip appears once ambiguity resolves',
        !!chipsLive && chipsLive[0].includes('実行中'),
        JSON.stringify(chipsLive)
    );
    check(
        'chip shows live job + real samples + fixture verdict together',
        !!chipsLive &&
            chipsLive[0].includes('サンプル') &&
            chipsLive[0].includes('最終判定'),
        chipsLive && chipsLive[0]
    );

    // 7. Detail expansion: live jobs vs recorded verdicts are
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
    check(
        'account attribution label present in detail',
        detail.includes('account fixture_user_a') &&
            detail.includes('atc 記録'),
        detail.slice(0, 140)
    );

    // 8. Finished-record negative on p3: projA's abc350_b `atc test`
    //    already completed → real `live:false` activity + real WA
    //    result → chip shows the verdict and NEVER 実行中. The chip
    //    node persists in the (hidden) DOM from the ON-restore
    //    render, so no re-activation is needed for the read.
    const chipsB = await chipTexts(p3.page);
    check(
        'finished real test never renders as a live job',
        chipsB.length === 1 &&
            !chipsB[0].includes('実行中') &&
            chipsB[0].includes('サンプル'),
        JSON.stringify(chipsB)
    );

    // 9. Disconnect: kill projA's TUI while test2's real job is
    //    still live → unreachable must suppress even a live job.
    killTui(tuis[0], 'SIGTERM');
    const cleared = await waitFor(async () => {
        await activate(p1.target.id);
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
        'disconnect removes the chip (live job + dead bridge)',
        cleared === true && remaining === 0,
        `${remaining} node(s)`
    );

    // Let the second real test finish cleanly before teardown so its
    // result record is complete (bounded — it may already be done).
    if (test2.exitCode === null && !test2.killed) {
        await Promise.race([
            new Promise((res) => test2.on('exit', res)),
            sleep(120000),
        ]);
    }

    return finish(0);
}

// Several extensions ship a background.js SW — identify ours by
// evaluating the manifest inside each SW target. MV3 workers go
// idle, so poll until ours is awake.
async function discoverExtensionId() {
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
}

function finish(code) {
    for (const k of cliTests) {
        try {
            k.kill('SIGKILL');
        } catch {}
    }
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
