// Action popup for the atc extension.
//
// Shows the persistent bridge state (AtCoder session cookie visible to
// the browser, service pairing stored) plus how many page-assist
// modules are enabled. All values are read-only snapshots; settings
// are changed on the options page, never here.

'use strict';

const COOKIE_LABELS = {
    synced: ['連携済み', 'state-ok'],
    anonymous: ['未ログイン', 'state-off'],
    unknown: ['不明', 'state-warn'],
};

const PAIR_LABELS = {
    true: ['設定済み', 'state-ok'],
    false: ['未設定（atc submit 時に自動連携）', 'state-off'],
};

function setState(id, text, cls) {
    const el = document.getElementById(id);
    if (!el) return;
    el.textContent = text;
    el.className = cls || '';
}

function sendRuntime(message) {
    return new Promise((resolve) => {
        try {
            chrome.runtime.sendMessage(message, (response) => {
                void chrome.runtime.lastError;
                resolve(response || null);
            });
        } catch {
            resolve(null);
        }
    });
}

async function render() {
    const manifest = chrome.runtime.getManifest();
    const versionEl = document.getElementById('version');
    if (versionEl) versionEl.textContent = `バージョン ${manifest.version}`;

    const state = await sendRuntime({ type: 'atc-popup-state' });
    const cookie = state && state.cookieState ? state.cookieState : 'unknown';
    const [cookieText, cookieCls] = COOKIE_LABELS[cookie] || COOKIE_LABELS.unknown;
    setState('cookie-state', cookieText, cookieCls);

    const paired = !!(state && state.servicePaired === true);
    const [pairText, pairCls] = PAIR_LABELS[String(paired)];
    setState('pair-state', pairText, pairCls);

    let enabled = 0;
    let total = 0;
    try {
        const settings = await atcSettings.load();
        const catalog = Array.isArray(globalThis.atcCatalog) ? globalThis.atcCatalog : [];
        total = catalog.length;
        enabled = catalog.filter(
            (entry) => entry && settings.modules[entry.id] && settings.modules[entry.id].enabled === true
        ).length;
    } catch (error) {
        console.warn('[atc-popup] settings unavailable', error);
    }
    setState(
        'module-state',
        total > 0 ? `${enabled}/${total} 件が有効` : 'なし',
        enabled > 0 ? 'state-ok' : 'state-off'
    );
    const note = document.getElementById('module-note');
    if (note) {
        note.textContent =
            'ページ補助はグローバル設定です。各機能は対応するページでのみ動作します。';
    }
}

// --- atc run state (#857) ----------------------------------------------
//
// Read-only projection of `.atc/` activity/results via the service
// worker's `atc-state-query`. The popup never guesses which project
// a contest belongs to: with several projects the user picks one
// explicitly. Everything shown is labeled as atc's record — the
// official judge verdict on the page itself is never touched.

const STAGE_LABELS = {
    starting: '開始中',
    preparing: '準備中',
    building: 'ビルド中',
    running_cases: 'ケース実行中',
    submitting: '提出処理中',
    judging: '判定確認中',
    fetching: '取得中',
    waiting_auth: '認証待ち',
    working: '実行中',
};

function fmtAgo(ms) {
    if (!Number.isFinite(ms)) return '';
    const diff = Date.now() - ms;
    if (diff < 60_000) return 'たった今';
    if (diff < 3_600_000) return `${Math.floor(diff / 60_000)}分前`;
    if (diff < 86_400_000) return `${Math.floor(diff / 3_600_000)}時間前`;
    return `${Math.floor(diff / 86_400_000)}日前`;
}

function problemLine(result) {
    const bits = [];
    const test = result.test;
    if (test && typeof test.all_pass === 'boolean') {
        const cases = Array.isArray(test.cases) ? test.cases : [];
        const pass = cases.filter((c) => c && c.pass === true).length;
        bits.push(
            test.all_pass
                ? `サンプル全通過${cases.length ? ` ${pass}/${cases.length}` : ''}`
                : `サンプル ${pass}/${cases.length}`
        );
    }
    const submits = Array.isArray(result.submits) ? result.submits : [];
    const latest = submits[submits.length - 1];
    if (latest && typeof latest.verdict === 'string') {
        bits.push(`判定 ${latest.verdict}`);
    }
    return bits.join(' · ');
}

function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
}

function renderProblem(project, problemKey, result, activities, isCurrent) {
    // "Running" requires BOTH a reachable bridge and a live (fresh
    // heartbeat) activity: a crashed process leaves `active: true`
    // records whose `live` flag is already false, and a disconnected
    // bridge's cached projection must not keep the live decoration.
    const jobs = (Array.isArray(activities) ? activities : []).filter(
        (a) =>
            a &&
            a.problem === problemKey &&
            project.reachable === true &&
            a.live === true
    );
    const wrap = el('div', `prob${jobs.length ? ' live' : ''}`);
    const head = el('div');
    head.appendChild(el('span', 'pid', problemKey));
    if (isCurrent) head.appendChild(el('span', 'meta', '（このページ）'));
    wrap.appendChild(head);
    // `result` may be null: a first `test`/`submit` publishes an
    // activity before any result record exists — show progress only,
    // never invent sample or verdict data.
    const summary = result ? problemLine(result) : null;
    if (summary) wrap.appendChild(el('div', 'sum', summary));

    if (jobs.length) {
        const ul = el('ul', 'jobs');
        for (const job of jobs.slice(0, 4)) {
            const stage = STAGE_LABELS[job.stage] || job.stage || '実行中';
            const prog =
                job.progress && Number.isFinite(job.progress.done)
                    ? ` ${job.progress.done}/${job.progress.total}`
                    : '';
            const src = job.source === 'tui' ? 'TUI' : job.source === 'cli' ? 'CLI' : '';
            ul.appendChild(
                el(
                    'li',
                    null,
                    `${stage}${prog}${src ? `（${src}）` : ''} · ${fmtAgo(job.updated_at_ms)}`
                )
            );
        }
        wrap.appendChild(ul);
    }
    const age = result ? fmtAgo(result.updated_at_ms) : null;
    if (age) wrap.appendChild(el('div', 'meta', `atc 記録 ${age}`));
    return wrap;
}

async function activeTabUrl() {
    try {
        const tabs = await chrome.tabs.query({ active: true, currentWindow: true });
        const url = tabs && tabs[0] ? tabs[0].url : null;
        return typeof url === 'string' ? url : null;
    } catch {
        return null;
    }
}

function currentTask(url) {
    if (!url) return null;
    const m = /\/contests\/([^/]+)\/tasks\/([^/?#]+)/.exec(url);
    return m ? { contest: m[1], task: m[2] } : null;
}

let runStateProjects = [];
let selectedProjectId = null;
let runStateProjectsSig = null;
let runStateProjectsLabelSig = null;

function projectLabel(p) {
    const account =
        p.state && p.state.project && p.state.project.account;
    return account
        ? `${account} (${p.projectId.slice(0, 6)})`
        : `project ${p.projectId.slice(0, 6)}`;
}

function selectedProject() {
    if (runStateProjects.length === 1) return runStateProjects[0];
    return runStateProjects.find((p) => p.projectId === selectedProjectId) || null;
}

// Rebuilds the project <select> only when the paired-project set
// actually changed — a periodic refresh must not steal focus or
// reset an open dropdown while the user is picking.
function renderProjectSelect() {
    const row = document.getElementById('project-row');
    const select = document.getElementById('project-select');
    if (!row || !select) return;
    const sig = runStateProjects.map((p) => p.projectId).join(',');
    const labelSig = runStateProjects.map(projectLabel).join('|');
    const labelsChanged = labelSig !== runStateProjectsLabelSig;
    runStateProjectsLabelSig = labelSig;
    if (sig === runStateProjectsSig) {
        // Same project set: an account/handle change must still
        // refresh the option labels. Update textContent in place so
        // the user's selection and focus survive the refresh.
        if (labelsChanged) {
            const byId = new Map(
                runStateProjects.map((p) => [p.projectId, projectLabel(p)])
            );
            for (const opt of select.options) {
                const label = byId.get(opt.value);
                if (label !== undefined) opt.textContent = label;
            }
        }
        return;
    }
    runStateProjectsSig = sig;
    if (runStateProjects.length > 1) {
        row.hidden = false;
        select.textContent = '';
        for (const p of runStateProjects) {
            const opt = document.createElement('option');
            opt.value = p.projectId;
            opt.textContent = projectLabel(p);
            select.appendChild(opt);
        }
        if (!runStateProjects.some((p) => p.projectId === selectedProjectId)) {
            // Multiple projects: require an explicit pick — never
            // guess which workspace the user means.
            selectedProjectId = null;
            const placeholder = document.createElement('option');
            placeholder.value = '';
            placeholder.textContent = '選択してください';
            select.insertBefore(placeholder, select.firstChild);
            select.value = '';
        } else {
            select.value = selectedProjectId;
        }
    } else {
        row.hidden = true;
        selectedProjectId =
            runStateProjects.length === 1 ? runStateProjects[0].projectId : null;
    }
}

function renderRunStateBody() {
    const body = document.getElementById('runstate-body');
    const conn = document.getElementById('runstate-conn');
    if (!body || !conn) return;
    body.textContent = '';

    if (runStateProjects.length === 0) {
        conn.textContent = '未接続（ブリッジなし・未ペアリング）';
        conn.className = 'state-off';
        return;
    }
    const project = selectedProject();
    if (!project) {
        conn.textContent = 'project を選択';
        conn.className = 'state-warn';
        return;
    }
    conn.textContent = project.reachable
        ? '接続中'
        : `最終既知（${fmtAgo(project.dataAt) || '時刻不明'}）`;
    conn.className = project.reachable ? 'state-ok' : 'state-warn';

    const state = project.state || {};
    const account =
        state.project && typeof state.project.account === 'string'
            ? state.project.account
            : null;
    // Same attribution contract as the in-page chip: a missing
    // handle is labeled explicitly so a foreign project's official
    // verdict can never read as the viewer's own.
    body.appendChild(
        el('div', 'meta', `account: ${account || '不明（atc 記録）'}`)
    );

    const results = Array.isArray(state.results) ? state.results : [];
    const activities = Array.isArray(state.activities) ? state.activities : [];
    const task = currentTask(activeTabUrlCache);
    const key = task ? `${task.contest}/${task.task}` : null;

    // Related problem first (exact contest/task match only), then
    // the newest few results, then live activities that have no
    // result record yet (first test/submit publishes activity
    // before results exist). Problems are deduplicated by key.
    const resultByProblem = new Map();
    for (const r of results) {
        if (r && typeof r.problem === 'string') {
            resultByProblem.set(r.problem, r);
        }
    }
    const liveProblems = project.reachable === true
        ? activities.filter(
              (a) => a && typeof a.problem === 'string' && a.live === true
          )
        : [];
    const liveProblemKeys = new Set(liveProblems.map((a) => a.problem));
    const ordered = [];
    const seen = new Set();
    const pushProblem = (problemKey, isCurrent) => {
        if (!problemKey || seen.has(problemKey)) return;
        // Skip problems with neither a result nor a live activity —
        // an empty row would impersonate an atc record that does
        // not exist.
        if (!resultByProblem.has(problemKey) && !liveProblemKeys.has(problemKey)) {
            return;
        }
        seen.add(problemKey);
        ordered.push({
            problem: problemKey,
            result: resultByProblem.get(problemKey) || null,
            isCurrent,
        });
    };
    if (key) pushProblem(key, true);
    for (const r of results.slice(0, 5)) {
        if (r) pushProblem(r.problem, false);
    }
    for (const a of liveProblems) {
        pushProblem(a.problem, a.problem === key);
    }
    if (ordered.length === 0) {
        body.appendChild(
            el('div', 'meta', 'この project に atc の記録はまだありません')
        );
        return;
    }
    for (const { problem, result, isCurrent } of ordered.slice(0, 6)) {
        body.appendChild(
            renderProblem(project, problem, result, activities, isCurrent)
        );
    }
    const trunc = state.truncated;
    if (trunc && (trunc.activities > 0 || trunc.problems > 0)) {
        body.appendChild(
            el('div', 'meta', `※ 省略あり（activities ${trunc.activities}, problems ${trunc.problems}）`)
        );
    }
}

let activeTabUrlCache = null;

async function renderRunState() {
    activeTabUrlCache = await activeTabUrl();
    const res = await sendRuntime({ type: 'atc-state-query' });
    runStateProjects =
        res && res.ok && Array.isArray(res.projects) ? res.projects : [];
    renderProjectSelect();
    renderRunStateBody();
}

document.addEventListener('DOMContentLoaded', () => {
    render().catch((error) => console.warn('[atc-popup] render failed', error));
    renderRunState().catch((error) =>
        console.warn('[atc-popup] runstate render failed', error)
    );
    // The popup is a live view, not a snapshot: refresh while open so
    // a run starting/finishing or a bridge disconnecting shows up
    // without reopening. 4s tracks the SW's 3s /state poll.
    const runStateTimer = setInterval(() => {
        renderRunState().catch(() => {});
    }, 4000);
    window.addEventListener('pagehide', () => clearInterval(runStateTimer));
    const select = document.getElementById('project-select');
    if (select) {
        select.addEventListener('change', () => {
            selectedProjectId = select.value || null;
            renderRunStateBody();
        });
    }
    const button = document.getElementById('open-options');
    if (button) {
        button.addEventListener('click', () => {
            try {
                chrome.runtime.openOptionsPage();
            } catch {
                // Options page unavailable; nothing else to do.
            }
        });
    }
});
