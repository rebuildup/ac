// install-trace.mjs — machine-judged proof of the DOCUMENTED
// install/connect path for release-3-2-0 (re-audit
// comment-8089944305 item 2).
//
// What is real here (never hand-made):
//   - `atc init`, `atc extension`, `atc login`, `atc test`, and the
//     bare `atc` TUI — all real CLI invocations of the candidate
//     binary,
//   - the extension is loaded by launching Chrome for Testing with
//     --load-extension pointed at the directory `atc extension`
//     actually exported (the same load-unpacked path Vivaldi/Chrome
//     users follow),
//   - pairing comes from the URL `atc login` PRINTS — the script
//     parses stdout; it never reads bridge.json or constructs a
//     fragment by hand,
//   - running → result → disconnect is produced by real processes.
//
// Fixture inputs (clearly labeled, destroyed at exit):
//   - contest packages with sample cases (the `a` solution sleeps so
//     the live-job window is observable),
//   - `credentials/session.json` carries a fake handle — NEVER a
//     real credential,
//   - `atc login`'s auto-open is stubbed via a PATH-shadowed `open`
//     so the user's default browser is never touched; the pairing
//     URL is opened only inside the test Chrome.
//
// Two scenarios, both non-auth:
//   A. TUI-resident: bare `atc` owns the bridge; `atc login` prints
//      the pairing URL (Remote slot); state pairing survives the
//      login process exiting.
//   B. CLI-only: `atc login` itself owns the bridge while it waits;
//      `atc test` adopts it via ensure_state. Measures whether short
//      runs are observable and what happens when the owner exits.
//
// Usage:
//   node install-trace.mjs <atc-bin> <chrome-bin> [workdir] [--keep]
// <chrome-bin> is a Chromium-family binary that honours
// --load-extension (Chrome for Testing / Chromium; branded Chrome
// refuses the flag). Exit code is nonzero when any check fails.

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

const ATC = process.argv[2] ? path.resolve(process.argv[2]) : null;
const CHROME = process.argv[3] ? path.resolve(process.argv[3]) : null;
const KEEP = process.argv.includes('--keep');
const WORK_PARENT =
    process.argv[4] && !process.argv[4].startsWith('--')
        ? path.resolve(process.argv[4])
        : tmpdir();
if (!ATC || !CHROME) {
    console.error(
        'usage: node install-trace.mjs <atc-bin> <chrome-bin> [workdir] [--keep]'
    );
    process.exit(2);
}
mkdirSync(WORK_PARENT, { recursive: true });
// Only ever owns this freshly-created subdirectory.
const WORK = mkdtempSync(path.join(WORK_PARENT, 'atc-install-'));

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const results = [];
function check(name, ok, detail = '') {
    results.push({ name, ok: !!ok });
    console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${detail ? ` — ${detail}` : ''}`);
}
function writeJson(file, value) {
    mkdirSync(path.dirname(file), { recursive: true });
    writeFileSync(file, JSON.stringify(value, null, 2));
}
function readJson(file) {
    return JSON.parse(readFileSync(file, 'utf8'));
}

// Same fixture shape as state-trace.mjs: `sleepMs` per case keeps
// the live-activity window observable; cases run in parallel.
function contestPackage(root, contest, label, task, sleepMs, wrongSample) {
    const pkg = path.join(root, contest);
    mkdirSync(path.join(pkg, 'src'), { recursive: true });
    mkdirSync(path.join(pkg, 'cases', label), { recursive: true });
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
    writeFileSync(
        path.join(pkg, 'cases', label, 'sample_2.out'),
        wrongSample ? 'bad\n' : 'ok\n'
    );
}

function sessionFixture(root, handle) {
    writeJson(path.join(root, '.atc', 'credentials', 'session.json'), {
        REVEL_SESSION: 'fixture-not-a-real-cookie',
        handle,
        generation: `fixture-gen-${handle}`,
    });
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
                for (const [, p] of this.pending) p({ error: this.dead });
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
        // A closed target must degrade to a failed check, not an
        // unhandled rejection that aborts the whole trace.
        if (this.dead) return null;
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

async function openPage(cdpPort, url) {
    const t = await cdpJson(
        `http://127.0.0.1:${cdpPort}/json/new?${encodeURIComponent(url)}`,
        { method: 'PUT' }
    );
    const page = new Page(t.webSocketDebuggerUrl);
    await page.open();
    await page.send('Runtime.enable');
    await page.send('Page.enable');
    // Content scripts inject during navigation — asserting chips
    // before the document finishes loading reads an empty DOM.
    await waitFor(async () => {
        try {
            return (await page.eval('document.readyState')) === 'complete'
                ? true
                : null;
        } catch {
            return null;
        }
    }, 30000, 500);
    return { target: t, page };
}

async function openExtensionPage(cdpPort, extId, pagePath) {
    for (let attempt = 0; attempt < 4; attempt++) {
        const { target, page } = await openPage(
            cdpPort,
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
        await cdpJson(`http://127.0.0.1:${cdpPort}/json/close/${target.id}`).catch(
            () => {}
        );
    }
    throw new Error(`extension page ${pagePath} never loaded`);
}

async function chipTexts(page) {
    const raw = await page.eval(
        `JSON.stringify([...document.querySelectorAll('.atc-rs-chip')].map(x=>x.textContent))`
    );
    return JSON.parse(raw || '[]');
}

async function activate(cdpPort, targetId) {
    await fetch(`http://127.0.0.1:${cdpPort}/json/activate/${targetId}`).catch(
        () => {}
    );
}

// `exit` fires once — attaching after the process already finished
// would wait forever, so check the settled state first.
function waitExit(child) {
    if (child.exitCode !== null || child.signalCode !== null) {
        return Promise.resolve();
    }
    return new Promise((res) => child.once('exit', res));
}

// An open extension page used to keep the MV3 worker warm: each
// `atc-state-query` is a worker event that resets its idle timer, so
// the 3s stateLoop keeps polling instead of dying between the page's
// 30s run-status polls. Without it a live window can fall entirely
// inside a worker sleep gap. `keeperPage` is assigned by the caller.
let keeperPage = null;
async function swPoke() {
    if (!keeperPage) return;
    try {
        await keeperPage.page.eval(
            `chrome.runtime.sendMessage({type:'atc-state-query'}).then(()=>1).catch(()=>0)`
        );
    } catch {}
}

// Dumps the worker's persisted pairings + last /state snapshot so a
// chip-miss failure shows whether the worker saw the bridge
// (reach/dataAt/problems) rather than only what the page rendered.
async function swStateDump() {
    if (!keeperPage) return 'no-keeper';
    try {
        return await keeperPage.page.eval(
            `chrome.storage.local.get(['atc.state.pairings','atc.state.cache'])` +
                `.then(s=>JSON.stringify({` +
                `pairings:(s['atc.state.pairings']||[]).map(p=>p.port),` +
                `cache:Object.fromEntries(Object.entries(s['atc.state.cache']||{})` +
                `.map(([k,v])=>[k,{reach:v.reachable,dataAt:v.dataAt,` +
                `probs:(v.state?.results||[]).map(r=>r.contest+'/'+r.task)}]))}))`
        );
    } catch (e) {
        return `dump-failed:${e}`;
    }
}

// --- real process helpers -----------------------------------------

const tuis = [];
const procs = [];
const pages = [];
let chrome = null;

function expectScript() {
    return [
        'set timeout -1',
        'trap {catch {exec kill -TERM $pid}; exit} SIGTERM',
        'spawn sh -c "stty rows 40 cols 120; cd \\"$env(ATC_CWD)\\" && exec \\"$env(ATC_BIN)\\""',
        'set pid [exp_pid]',
        'expect eof',
        '',
    ].join('\n');
}

function launchTui(root) {
    const child = spawn('expect', ['-c', expectScript()], {
        env: { ...process.env, ATC_CWD: root, ATC_BIN: ATC },
        stdio: ['ignore', 'ignore', 'pipe'],
        detached: true,
    });
    child.stderr?.resume();
    tuis.push(child);
    return child;
}

function killTui(child, signal) {
    try {
        process.kill(-child.pid, signal);
    } catch {
        try {
            child.kill(signal);
        } catch {}
    }
}

// Real `atc test` CLI run; stdout/stderr go to a workdir log.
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
    procs.push(child);
    return child;
}

// `bridge.json` is published before the serve thread starts
// accepting, and a peer `atc test` probing inside that window can
// win bridge ownership — its exit would then kill `/state` for the
// extension. Gate on an authenticated `/health` round-trip instead.
async function waitBridgeServing(projDir, timeoutMs = 30000) {
    const file = path.join(projDir, '.atc', 'bridge.json');
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
        try {
            const info = JSON.parse(readFileSync(file, 'utf8'));
            const resp = await fetch(
                `http://127.0.0.1:${info.port}/health`,
                {
                    headers: {
                        Authorization: `Bearer ${info.service_token}`,
                    },
                    signal: AbortSignal.timeout(2000),
                }
            );
            if (resp.ok) {
                const body = await resp.json().catch(() => null);
                if (body && body.ok === true) return info;
            }
        } catch {}
        await sleep(500);
    }
    return null;
}

// `atc login` with the auto-open stubbed: a PATH-shadowed `open`
// no-ops so the user's default browser is never touched. Resolves
// with the printed pairing URL; the process keeps waiting for a
// sign-in we never perform (killed by the caller).
function runLogin(root) {
    const stubDir = path.join(WORK, 'open-stub');
    mkdirSync(stubDir, { recursive: true });
    const stub = path.join(stubDir, 'open');
    writeFileSync(stub, '#!/bin/sh\nexit 0\n');
    execFileSync('chmod', ['+x', stub]);
    return new Promise((resolve, reject) => {
        const child = spawn(ATC, ['login', '--show-pairing-url'], {
            cwd: root,
            env: { ...process.env, PATH: `${stubDir}:${process.env.PATH}` },
            stdio: ['ignore', 'pipe', 'pipe'],
        });
        procs.push(child);
        let buf = '';
        const onData = (chunk) => {
            buf += chunk.toString('utf8');
            const m = buf.match(/https:\/\/atcoder\.jp\/login#\S+/);
            if (m) {
                child.stdout?.off('data', onData);
                child.stderr?.off('data', onData);
                resolve({ child, url: m[0] });
            }
        };
        child.stdout?.on('data', onData);
        child.stderr?.on('data', onData);
        child.on('exit', (code) => {
            if (!buf.match(/https:\/\/atcoder\.jp\/login#/)) {
                reject(
                    new Error(`atc login exited ${code} before printing a pairing URL`)
                );
            }
        });
        setTimeout(
            () => reject(new Error('atc login printed no pairing URL in 60s')),
            60000
        ).unref();
    });
}

// Chrome for Testing with the extension loaded from the directory
// `atc extension` actually exported — the same load-unpacked path a
// Vivaldi/Chrome user follows.
async function launchChrome(extDir, cdpPort) {
    const profile = path.join(WORK, 'chrome-profile');
    mkdirSync(profile, { recursive: true });
    chrome = spawn(
        CHROME,
        [
            '--headless=new',
            `--load-extension=${extDir}`,
            `--remote-debugging-port=${cdpPort}`,
            `--user-data-dir=${profile}`,
            '--no-first-run',
            '--no-default-browser-check',
            'about:blank',
        ],
        { stdio: ['ignore', 'ignore', 'pipe'] }
    );
    chrome.stderr?.resume();
    procs.push(chrome);
    await waitFor(async () => {
        try {
            await cdpJson(`http://127.0.0.1:${cdpPort}/json/version`);
            return true;
        } catch {
            return null;
        }
    }, 30000, 500);
}

// Identify OUR extension's service worker by evaluating its
// manifest (other extensions may share the browser).
async function discoverExtensionId(cdpPort) {
    for (let attempt = 0; attempt < 30; attempt++) {
        try {
            const list = await cdpJson(`http://127.0.0.1:${cdpPort}/json/list`);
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
        } catch {}
        await sleep(1000);
    }
    return null;
}

async function finish(code) {
    for (const p of pages) {
        try {
            p.page.close();
        } catch {}
    }
    for (const t of tuis) killTui(t, 'SIGKILL');
    for (const p of procs) {
        try {
            p.kill('SIGKILL');
        } catch {}
    }
    const failed = results.filter((r) => !r.ok);
    console.log(
        `\n${results.length - failed.length}/${results.length} checks passed`
    );
    if (!KEEP) {
        try {
            rmSync(WORK, { recursive: true, force: true });
        } catch (err) {
            console.log(`workdir cleanup failed: ${err}`);
        }
    } else {
        console.log(`workdir kept: ${WORK}`);
    }
    process.exit(code === 0 && failed.length === 0 ? 0 : 1);
}

// Opens the `atc login` pairing URL inside the test Chrome — the
// extension's content script performs the real pairing.
async function openPairingUrl(cdpPort, url) {
    const { target, page } = await openPage(cdpPort, url);
    pages.push({ target, page });
    await activate(cdpPort, target.id);
    await sleep(4000); // content script capture + SW pairing write
}

async function main() {
    console.log(`workdir: ${WORK}`);
    mkdirSync(WORK, { recursive: true });
    const CDP = 9260 + (process.pid % 50); // per-run port, collision-safe

    // --- workspace via the REAL commands ----------------------------
    const proj = path.join(WORK, 'proj');
    execFileSync(ATC, ['init', proj], { stdio: 'pipe' });
    contestPackage(proj, 'abc350', 'a', 'abc350_a', 40000, false);
    contestPackage(proj, 'abc350', 'b', 'abc350_b', 4000, true);
    // `c` is the CLI-only scenario's long run (~40s) so its live
    // window comfortably covers the 30s chip poll.
    contestPackage(proj, 'abc350', 'c', 'abc350_c', 40000, false);
    sessionFixture(proj, 'fixture_user_a');

    // --- `atc extension` export (the documented install step) -------
    execFileSync(ATC, ['extension'], { cwd: proj, stdio: 'pipe' });
    const extDir = path.join(proj, '.atc', 'browser-extension');
    const manifest = readJson(path.join(extDir, 'manifest.json'));
    const atcVersion = execFileSync(ATC, ['--version'], {
        encoding: 'utf8',
    }).trim();
    check(
        'atc extension exports a loadable directory',
        existsSync(path.join(extDir, 'manifest.json')) &&
            existsSync(path.join(extDir, 'background.js')),
        extDir
    );
    check(
        'extension manifest version matches atc --version',
        manifest.version === atcVersion.replace(/^atc\s+/, ''),
        `manifest=${manifest.version} binary=${atcVersion}`
    );

    await launchChrome(extDir, CDP);
    const extId = await discoverExtensionId(CDP);
    check('extension loads in Chrome (SW discovered)', !!extId, extId || 'none');
    if (!extId) return finish(2);

    // ================================================================
    // Scenario A — TUI-resident bridge + `atc login` pairing URL
    // ================================================================
    launchTui(proj);
    // Wait for the TUI-owned bridge to actually serve — file
    // presence alone leaves a window where `atc test` could win the
    // bridge election and its exit would kill `/state`.
    const bridgeA = await waitBridgeServing(proj);
    check('TUI-owned bridge is serving before CLI runs', !!bridgeA);

    const loginA = await runLogin(proj);
    check(
        'atc login prints a pairing URL (TUI-resident)',
        loginA.url.includes('atc-state='),
        loginA.url.slice(0, 120)
    );
    await openPairingUrl(CDP, loginA.url);
    try {
        loginA.child.kill('SIGTERM');
    } catch {}

    // Task page WITHOUT any hand-built fragment: the SW already holds
    // the atc-state pairing from the login URL.
    const taskUrl =
        'https://atcoder.jp/contests/abc350/tasks/abc350_a';
    const p1 = await openPage(CDP, taskUrl);
    pages.push(p1);
    await activate(CDP, p1.target.id);
    await sleep(8000); // pairing poll + first scoped query

    // Open the popup now: its presence is required by the checks
    // below anyway, and routing SW pokes through it during the live
    // waits keeps the worker polling (see swPoke).
    const popup = await openExtensionPage(CDP, extId, 'pages/popup.html');
    pages.push(popup);
    keeperPage = popup;

    // Real `atc test` produces running → result on the page.
    const testA = runCliTest(path.join(proj, 'abc350'), 'abc350_a', [
        '--timeout',
        '60',
    ]);
    // Reload forces an immediate run-status poll inside the live
    // window instead of waiting out the 30s interval.
    await sleep(6000);
    await p1.page.send('Page.reload').catch(() => {});
    // run-status only polls while its tab is visible, and its 30s
    // interval can phase past a short live window — re-activate on
    // every probe and force one mid-window reload for an immediate
    // poll regardless of interval phase.
    const liveWaitStart = Date.now();
    let midReloaded = false;
    const chipsLive = await waitFor(async () => {
        await activate(CDP, p1.target.id);
        await swPoke();
        if (!midReloaded && Date.now() - liveWaitStart > 20000) {
            midReloaded = true;
            await p1.page.send('Page.reload').catch(() => {});
            await sleep(1500);
        }
        const n = await chipTexts(p1.page);
        return n.length === 1 && n[0].includes('実行中') ? n : null;
    }, 60000, 1000);
    check(
        'task page shows 実行中 chip from real atc test (paired via login URL)',
        !!chipsLive,
        JSON.stringify(chipsLive) +
            (chipsLive
                ? ''
                : ` vis=${await p1.page
                      .eval('document.visibilityState')
                      .catch(() => 'err')}`)
    );
    await waitExit(testA);
    const chipsDone = await waitFor(async () => {
        await activate(CDP, p1.target.id);
        await swPoke();
        const n = await chipTexts(p1.page);
        return n.length === 1 && n[0].includes('サンプル') ? n : null;
    }, 90000, 2000);
    check(
        'task page shows result chip after real atc test finishes',
        !!chipsDone && !chipsDone[0].includes('実行中'),
        JSON.stringify(chipsDone)
    );

    // Popup (opened before the test run): with a single paired
    // project the picker row stays hidden and the project
    // auto-selects — the contract is conn=接続中 plus the project's
    // account/problem rows in the body.
    await waitFor(async () => {
        try {
            const c = await popup.page.eval(
                `document.getElementById('runstate-conn')?.textContent || ''`
            );
            return c === '接続中' ? true : null;
        } catch {
            return null;
        }
    }, 20000, 500);
    await sleep(800);
    const popupState = await popup.page.eval(`(() => ({
        conn: document.getElementById('runstate-conn')?.textContent || '',
        body: document.getElementById('runstate-body')?.textContent || '',
    }))()`);
    check(
        'popup auto-selects the single paired project and shows 接続中',
        popupState.conn === '接続中' &&
            popupState.body.includes('fixture_user_a'),
        `conn=${popupState.conn} body=${popupState.body.slice(0, 120)}`
    );
    check(
        'popup shows account attribution and problem state',
        popupState.body.includes('fixture_user_a') &&
            popupState.body.includes('abc350'),
        popupState.body.slice(0, 160)
    );

    // Disconnect: kill the TUI → bridge dies → chip must vanish and
    // the still-open popup must degrade to 最終既知.
    killTui(tuis[0], 'SIGTERM');
    await activate(CDP, popup.target.id);
    await sleep(8000);
    const connDead = await popup.page.eval(
        `document.getElementById('runstate-conn')?.textContent || ''`
    );
    check(
        'popup degrades to 最終既知 after bridge loss',
        typeof connDead === 'string' && connDead.includes('最終既知'),
        connDead
    );
    await activate(CDP, p1.target.id);
    const chipsDead = await waitFor(async () => {
        await activate(CDP, p1.target.id);
        await swPoke();
        const n = await chipTexts(p1.page);
        return n.length === 0 ? true : null;
    }, 60000, 2000);
    check('chip disappears on bridge disconnect', chipsDead === true);

    // Extension update path: re-run `atc extension` (the documented
    // update step), then restart the browser on the same profile.
    // `chrome.runtime.reload()` permanently unloads --load-extension
    // extensions in Chrome for Testing, so a restart is the
    // deterministic equivalent — and it proves the stronger claim
    // that the pairing in chrome.storage.local survives a full
    // browser restart, not just an extension reload.
    execFileSync(ATC, ['extension'], { cwd: proj, stdio: 'pipe' });
    try {
        chrome.kill('SIGKILL');
    } catch {}
    await sleep(2000);
    await launchChrome(extDir, CDP);
    const extId2 = await discoverExtensionId(CDP);
    check(
        'extension reloads after atc extension re-export + browser restart',
        !!extId2,
        extId2 || 'no SW after restart'
    );
    if (extId2) {
        const popup2 = await openExtensionPage(CDP, extId2, 'pages/popup.html');
        pages.push(popup2);
        keeperPage = popup2;
        // `runstate-conn` starts as '…' while the popup queries the
        // worker — wait for a settled label, then for the body.
        const settled = await waitFor(async () => {
            try {
                const c = await popup2.page.eval(
                    `document.getElementById('runstate-conn')?.textContent || ''`
                );
                return typeof c === 'string' && c.length > 0 && c !== '…'
                    ? c
                    : null;
            } catch {
                return null;
            }
        }, 20000, 500);
        const body2 = await waitFor(async () => {
            try {
                const b = await popup2.page.eval(
                    `document.getElementById('runstate-body')?.textContent || ''`
                );
                return typeof b === 'string' && b.length > 0 ? b : null;
            } catch {
                return null;
            }
        }, 20000, 500);
        const conn2 = settled || '…';
        // Bridge is dead at this point, so the honest expectation is
        // a paired-but-unreachable project, NOT a lost pairing. With
        // a single project the picker row stays hidden by design —
        // the body listing the project is the persistence proof.
        check(
            'pairing survives extension update + browser restart (project still listed)',
            typeof conn2 === 'string' &&
                conn2.includes('最終既知') &&
                typeof body2 === 'string' &&
                body2.includes('fixture_user_a'),
            `conn=${conn2} body=${(body2 || '').slice(0, 120)}`
        );
    }

    // ================================================================
    // Scenario B — CLI-only: `atc login` owns the bridge while waiting
    // ================================================================
    const loginB = await runLogin(proj);
    check(
        'atc login prints a pairing URL (CLI-only)',
        loginB.url.includes('atc-state='),
        loginB.url.slice(0, 120)
    );
    await openPairingUrl(CDP, loginB.url);
    // `atc login` must own the bridge before `atc test` probes —
    // otherwise the short-lived test wins the election and its exit
    // kills `/state` for the rest of the scenario.
    const bridgeB = await waitBridgeServing(proj);
    check('CLI-only bridge is serving before atc test runs', !!bridgeB);

    // Short run first: `abc350_b` (~10s) — measure whether the 30s
    // chip poll can observe 実行中 at all.
    const testB = runCliTest(path.join(proj, 'abc350'), 'abc350_b');
    const pB = await openPage(
        CDP,
        'https://atcoder.jp/contests/abc350/tasks/abc350_b'
    );
    pages.push(pB);
    await activate(CDP, pB.target.id);
    await sleep(3000);
    await pB.page.send('Page.reload').catch(() => {}); // immediate poll inside the window
    let sawLiveB = false;
    const deadlineB = Date.now() + 30000;
    while (Date.now() < deadlineB) {
        await activate(CDP, pB.target.id);
        await swPoke();
        const n = await chipTexts(pB.page);
        if (n.length === 1 && n[0].includes('実行中')) {
            sawLiveB = true;
            break;
        }
        await sleep(1000);
    }
    console.log(
        `  short-run (~10s) live chip observed: ${sawLiveB} — ` +
            (sawLiveB
                ? 'the 30s poll caught it'
                : 'expected miss window; documented in README')
    );
    await waitExit(testB);
    // Reload forces an immediate run-status poll against the
    // post-run snapshot instead of waiting out the 30s interval.
    await pB.page.send('Page.reload').catch(() => {});
    await sleep(2000);
    let lastChipsB = null;
    const chipsStartB = Date.now();
    let midReloadedB = false;
    const chipsB = await waitFor(async () => {
        await activate(CDP, pB.target.id);
        await swPoke();
        if (!midReloadedB && Date.now() - chipsStartB > 40000) {
            midReloadedB = true;
            await pB.page.send('Page.reload').catch(() => {});
            await sleep(1500);
        }
        const n = await chipTexts(pB.page);
        lastChipsB = n;
        return n.length === 1 && n[0].includes('サンプル') ? n : null;
    }, 90000, 2000);
    check(
        'CLI-only result chip appears after short run finishes',
        !!chipsB,
        JSON.stringify(chipsB) +
            (chipsB
                ? ''
                : ` last=${JSON.stringify(lastChipsB)} vis=${await pB.page
                      .eval('document.visibilityState')
                      .catch(() => 'err')} sw=${await swStateDump()}`)
    );

    // Longer run on its own task page: `abc350_c` (~45s) must be
    // observable live.
    const pC = await openPage(
        CDP,
        'https://atcoder.jp/contests/abc350/tasks/abc350_c'
    );
    pages.push(pC);
    await activate(CDP, pC.target.id);
    await sleep(3000);
    const testA2 = runCliTest(path.join(proj, 'abc350'), 'abc350_c', [
        '--timeout',
        '60',
    ]);
    await sleep(8000);
    await pC.page.send('Page.reload').catch(() => {});
    const liveWaitStart2 = Date.now();
    let midReloaded2 = false;
    const chipsLive2 = await waitFor(async () => {
        await activate(CDP, pC.target.id);
        await swPoke();
        if (!midReloaded2 && Date.now() - liveWaitStart2 > 20000) {
            midReloaded2 = true;
            await pC.page.send('Page.reload').catch(() => {});
            await sleep(1500);
        }
        const n = await chipTexts(pC.page);
        return n.length === 1 && n[0].includes('実行中') ? n : null;
    }, 60000, 1000);
    check(
        'CLI-only long run shows 実行中 chip while bridge owner waits',
        !!chipsLive2,
        JSON.stringify(chipsLive2) +
            (chipsLive2
                ? ''
                : ` vis=${await pC.page
                      .eval('document.visibilityState')
                      .catch(() => 'err')}`)
    );
    await waitExit(testA2);

    // Disconnect: killing the login process kills its owned bridge.
    try {
        loginB.child.kill('SIGTERM');
    } catch {}
    await activate(CDP, pB.target.id);
    const chipsDeadB = await waitFor(async () => {
        await activate(CDP, pB.target.id);
        await swPoke();
        const n = await chipTexts(pB.page);
        return n.length === 0 ? true : null;
    }, 60000, 2000);
    check(
        'CLI-only chip disappears when the bridge owner exits',
        chipsDeadB === true
    );

    return finish(0);
}

main().catch((err) => {
    console.error(err);
    finish(2).catch(() => process.exit(2));
});
