// run-status — compact atc run-state display for contest pages
// (#857). Read-only consumer of the `atc-state-query` snapshot the
// service worker projects from `.atc/` via the bridge.
//
// Placement contract: the indicator lives *in flow* inside the
// official task-name cell / next to the problem title — never a
// fixed overlay, never covering the official clock, nav, forms, or
// scroll. Detail expands only on explicit user activation
// (<details>/<summary> gives keyboard + screen-reader support for
// free). OFF, unpaired, and disconnected states render nothing at
// all rather than impersonating a running job.
//
// Matching contract (projection doc §state-sync): the service
// worker scopes the answer to the sender page's own contest/task.
// A problem is shown only when exactly one reachable project claims
// it — via results OR live activities. Two projects touching the
// same problem is ambiguous: the module shows nothing rather than
// guessing. Live jobs and completed results are displayed as
// separate sections; the official judge verdict is labeled as atc's
// record and never confused with a submission id.

'use strict';

(function () {
    const ID = 'run-status';
    const POLL_MS = 30 * 1000;
    const MAX_LIST_ROWS = 12;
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

    let cleanup = null;
    let generation = 0;
    // Signature of the last rendered snapshot; an unchanged signature
    // skips the DOM rewrite entirely so an open <details> or keyboard
    // focus is never destroyed by a no-op poll.
    let lastSignature = null;

    function contestTaskFromPath() {
        const m = /^\/contests\/([^/]+)\/tasks\/([^/?#]+)/.exec(
            window.location.pathname || ''
        );
        return m ? { contest: m[1], task: m[2] } : null;
    }

    function contestFromPath() {
        // Task-list pages live at /contests/<id>/tasks; the contest
        // landing page is /contests/<id>.
        const m = /^\/contests\/([^/]+)(?:\/tasks)?\/?$/.exec(
            window.location.pathname || ''
        );
        return m ? m[1] : null;
    }

    function isTaskListPage() {
        const p = window.location.pathname || '';
        return /^\/contests\/[^/]+\/tasks\/?$/.test(p);
    }

    // Remove every node this module rendered (keeps the <style>).
    function clearRendered() {
        for (const node of document.querySelectorAll('.atc-rs')) {
            node.remove();
        }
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

    // Collect per-problem candidates from the scoped `entries`
    // payload. A problem key is claimed by a project through its
    // result records AND/OR its live activities; claims by two
    // different projectIds make the problem ambiguous.
    function collectMatches(query) {
        const entries =
            query && Array.isArray(query.entries) ? query.entries : [];
        const byProblem = new Map(); // "contest/task" -> match
        for (const e of entries) {
            if (!e || typeof e.projectId !== 'string') continue;
            // Page chips are a *live* signal only: an unreachable
            // project's last-known snapshot stays available to the
            // popup (labeled 最終既知) but must not leave a chip on
            // the page pretending the bridge is still connected.
            if (e.reachable !== true) continue;
            const claim = (problemKey, kind, payload) => {
                if (typeof problemKey !== 'string') return;
                let m = byProblem.get(problemKey);
                if (!m) {
                    m = {
                        projectId: e.projectId,
                        account: typeof e.account === 'string' ? e.account : null,
                        dataAt: e.dataAt ?? null,
                        result: null,
                        activities: [],
                        ambiguous: false,
                    };
                    byProblem.set(problemKey, m);
                }
                if (m.projectId !== e.projectId) {
                    m.ambiguous = true;
                    return;
                }
                if (kind === 'result') m.result = payload;
                else m.activities.push(payload);
            };
            for (const r of Array.isArray(e.problems) ? e.problems : []) {
                if (!r || typeof r.contest !== 'string' || typeof r.task !== 'string') {
                    continue;
                }
                claim(`${r.contest}/${r.task}`, 'result', r);
            }
            for (const a of Array.isArray(e.activities) ? e.activities : []) {
                // Only *live* activities claim a problem: a finished
                // job's record must not make the problem ambiguous
                // against another project's results.
                if (a && a.live === true) claim(a.problem, 'activity', a);
            }
        }
        return byProblem;
    }

    function problemParts(match) {
        // One-line chip text. Live jobs first, then the last recorded
        // sample/official result — never merged into one verdict.
        const parts = [];
        const liveJobs = match.activities.filter(
            (a) => a && a.live === true
        );
        for (const job of liveJobs.slice(0, 2)) {
            const stage = STAGE_LABELS[job.stage] || job.stage || '実行中';
            const prog =
                job.progress && Number.isFinite(job.progress.done)
                    ? ` ${job.progress.done}/${job.progress.total}`
                    : '';
            parts.push(`実行中 ${stage}${prog}`);
        }
        const r = match.result;
        if (r) {
            const test = r.test;
            if (test && typeof test.all_pass === 'boolean') {
                const cases = Array.isArray(test.cases) ? test.cases : [];
                const pass = cases.filter((c) => c && c.pass === true).length;
                parts.push(
                    test.all_pass
                        ? `サンプル全通過${cases.length ? `（${pass}/${cases.length}）` : ''}`
                        : `サンプル ${pass}/${cases.length} 通過`
                );
            }
            const submits = Array.isArray(r.submits) ? r.submits : [];
            const latest = submits[submits.length - 1];
            if (latest && typeof latest.verdict === 'string') {
                parts.push(`最終判定 ${latest.verdict}`);
            }
        }
        return parts;
    }

    function el(tag, className, text) {
        const node = document.createElement(tag);
        if (className) node.className = className;
        if (text !== undefined) node.textContent = text;
        return node;
    }

    function fmtAge(ms) {
        if (!Number.isFinite(ms)) return '';
        const diff = Date.now() - ms;
        if (diff < 60_000) return 'たった今';
        if (diff < 3_600_000) return `${Math.floor(diff / 60_000)}分前`;
        if (diff < 86_400_000) return `${Math.floor(diff / 3_600_000)}時間前`;
        return `${Math.floor(diff / 86_400_000)}日前`;
    }

    // Account attribution contract: every rendered verdict belongs
    // to the atc record of *some* project. A known handle is shown
    // verbatim; an unknown one gets an explicit unattributed label —
    // never silence, which would let a foreign project's official
    // verdict read as the viewer's own.
    function accountLabel(account) {
        return typeof account === 'string' && account
            ? `account ${account}`
            : 'account 不明';
    }

    function buildDetail(match) {
        const frag = document.createDocumentFragment();
        const metaBits = ['atc 記録', accountLabel(match.account)];
        metaBits.push(`${fmtAge(match.dataAt) || '今'} 時点の状態`);
        frag.appendChild(el('div', 'atc-rs-meta', metaBits.join(' · ')));

        // Live jobs and completed results are separate sections —
        // a running submit must never be presented as its verdict.
        const liveJobs = match.activities.filter((a) => a && a.live === true);
        if (liveJobs.length) {
            frag.appendChild(el('div', 'atc-rs-h', '実行中ジョブ'));
            for (const job of liveJobs.slice(0, 6)) {
                const stage = STAGE_LABELS[job.stage] || job.stage || '実行中';
                const prog =
                    job.progress && Number.isFinite(job.progress.done)
                        ? ` ${job.progress.done}/${job.progress.total}`
                        : '';
                const src =
                    job.source === 'tui' ? 'TUI' : job.source === 'cli' ? 'CLI' : '';
                frag.appendChild(
                    el(
                        'div',
                        'atc-rs-line',
                        `${stage}${prog}${src ? `（${src}）` : ''} · ${fmtAge(job.updated_at_ms)}`
                    )
                );
            }
        }

        const r = match.result;
        if (r) {
            const test = r.test;
            if (test) {
                const cases = Array.isArray(test.cases) ? test.cases : [];
                frag.appendChild(el('div', 'atc-rs-h', 'サンプルテスト'));
                frag.appendChild(
                    el(
                        'div',
                        'atc-rs-line',
                        test.all_pass
                            ? `全 ${cases.length} 件通過`
                            : `通過 ${cases.filter((c) => c && c.pass === true).length}/${cases.length} 件`
                    )
                );
                for (const c of cases.slice(0, 20)) {
                    if (!c) continue;
                    frag.appendChild(
                        el(
                            'div',
                            'atc-rs-line atc-rs-case',
                            `#${c.case}: ${c.verdict}${c.pass ? ' ✓' : ' ✗'}${
                                Number.isFinite(c.elapsed_ms) ? ` (${c.elapsed_ms}ms)` : ''
                            }`
                        )
                    );
                }
            }

            const submits = Array.isArray(r.submits) ? r.submits : [];
            if (submits.length) {
                frag.appendChild(el('div', 'atc-rs-h', '提出（atc 記録の公式判定）'));
                for (const s of submits.slice(-8).reverse()) {
                    const bits = [
                        s.verdict,
                        typeof s.language === 'string' ? s.language : null,
                        Number.isFinite(s.at_ms) ? fmtAge(s.at_ms) : null,
                    ].filter(Boolean);
                    frag.appendChild(el('div', 'atc-rs-line', bits.join(' · ')));
                }
            }
        }
        return frag;
    }

    function renderChip(problemKey, match) {
        const parts = problemParts(match);
        if (!parts.length) return null;
        const details = el('details', 'atc-rs');
        details.dataset.problem = problemKey;
        const summaryEl = el('summary', 'atc-rs-chip', `atc ${parts.join(' · ')}`);
        details.appendChild(summaryEl);
        details.appendChild(buildDetail(match));
        return details;
    }

    function injectStyles() {
        if (document.getElementById('atc-rs-style')) return;
        const style = el('style');
        style.id = 'atc-rs-style';
        style.textContent = `
.atc-rs { display:inline-block; margin-left:8px; font:12px/1.5 system-ui,sans-serif; vertical-align:middle; }
.atc-rs-chip { display:inline-block; padding:1px 8px; border-radius:10px; background:#ddf4ff; color:#0550ae; cursor:pointer; list-style:none; }
.atc-rs-chip::-webkit-details-marker { display:none; }
.atc-rs[open] .atc-rs-chip { background:#b6e3ff; }
.atc-rs-meta { margin-top:4px; color:#57606a; font-size:11px; }
.atc-rs-h { margin-top:6px; font-weight:600; color:#1f2328; }
.atc-rs-line { color:#444c56; font-size:12px; }
.atc-rs-case { font-family:ui-monospace,monospace; font-size:11px; }
.atc-rs-list { display:inline-block; margin:2px 0 2px 8px; font:11px/1.4 system-ui,sans-serif; }
.atc-rs-list .atc-rs-chip { padding:0 6px; font-size:11px; }
`;
        (document.head || document.documentElement).appendChild(style);
    }

    // --- task page: chip next to the problem title --------------------

    function taskAnchor() {
        const scope = document.getElementById('main-container') || document.body;
        if (!scope) return null;
        // AtCoder renders the task title as the first heading inside
        // #main-container; fall back to the contest/task breadcrumb
        // row's first heading-like element.
        return (
            scope.querySelector('h1, h2, .h2') ||
            scope.querySelector('#main-container > div > h2')
        );
    }

    function renderTaskPage(problemKey, match) {
        const anchor = taskAnchor();
        if (!anchor || !anchor.parentNode) return;
        injectStyles();
        const chip = renderChip(problemKey, match);
        if (!chip) return;
        // In-flow, adjacent to the title — inside the heading's
        // parent so it scrolls and wraps with official content.
        anchor.parentNode.insertBefore(chip, anchor.nextSibling);
    }

    // --- task list page: per-row markers -------------------------------
    //
    // Markers go INSIDE the task-name <td> of the official row —
    // never as a sibling of <td> under <tr> (invalid table DOM the
    // browser would hoist). Each problem is marked at most once, and
    // only same-origin links shaped exactly
    // /contests/<this-contest>/tasks/<task> count.

    function renderTaskList(byProblem, contest) {
        injectStyles();
        const re = new RegExp(`^/contests/${contest.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}/tasks/([^/?#]+)$`);
        const marked = new Set();
        let count = 0;
        for (const a of document.querySelectorAll('a[href]')) {
            if (count >= MAX_LIST_ROWS) break;
            let u;
            try {
                u = new URL(a.href, window.location.origin);
            } catch {
                continue;
            }
            if (u.origin !== window.location.origin) continue;
            const m = re.exec(u.pathname || '');
            if (!m) continue;
            const problemKey = `${contest}/${m[1]}`;
            if (marked.has(problemKey)) continue;
            const match = byProblem.get(problemKey);
            if (!match || match.ambiguous) continue;
            const chip = renderChip(problemKey, match);
            if (!chip) continue;
            chip.classList.add('atc-rs-list');
            // Prefer the official task-name cell; fall back to the
            // link's own parent so the marker stays in flow.
            const cell = a.closest('td') || a.parentNode;
            if (!cell) continue;
            cell.appendChild(chip);
            marked.add(problemKey);
            count += 1;
        }
    }

    function snapshotSignature(byProblem) {
        // Cheap change detector over *meaningful* state only.
        // `dataAt`/`fetchedAt` advance on every successful 3s poll,
        // so they must NOT be part of the signature — otherwise an
        // open <details> or focused summary would be destroyed by a
        // no-op refresh. Job progress/stage and result history are
        // what the user actually sees change.
        const parts = [];
        for (const [key, m] of byProblem) {
            if (m.ambiguous) continue;
            // Every field the renderer can display must be covered:
            // job stage/progress/source/age, per-case verdict/pass/
            // elapsed, all_pass, submit id/verdict/language/age, and
            // the account label. Only transport timestamps
            // (`dataAt`/`fetchedAt`) are excluded — they advance on
            // every poll without changing what the user sees.
            const jobs = m.activities
                .filter((a) => a && a.live === true)
                .map(
                    (a) =>
                        `${a.kind}:${a.stage}:${a.progress ? a.progress.done : ''}/` +
                        `${a.progress ? a.progress.total : ''}:${a.source || ''}:` +
                        `${a.updated_at_ms ?? ''}`
                )
                .sort();
            const r = m.result;
            const submits = r && Array.isArray(r.submits) ? r.submits : [];
            const submitSig = submits
                .slice(-8)
                .map(
                    (s) =>
                        `${s.submission_id}:${s.verdict}:${s.language || ''}:` +
                        `${s.at_ms ?? ''}:${s.elapsed_ms ?? ''}`
                )
                .join(',');
            const cases =
                r && r.test && Array.isArray(r.test.cases) ? r.test.cases : [];
            const testSig =
                r && r.test
                    ? `${r.test.all_pass}:${cases
                          .map(
                              (c) =>
                                  `${c.case}:${c.verdict}:${c.pass}:${c.elapsed_ms ?? ''}`
                          )
                          .join(',')}`
                    : '-';
            parts.push(
                `${key}:${m.projectId}:${m.account || ''}:${jobs.join(';')}:` +
                    `${testSig}:${submitSig}`
            );
        }
        parts.sort();
        return parts.join('|');
    }

    async function refresh() {
        const gen = generation;
        const task = contestTaskFromPath();
        const listPage = isTaskListPage();
        if (!task && !listPage) return;

        const query = await sendRuntime({ type: 'atc-state-query' });
        if (gen !== generation) return;
        const byProblem = collectMatches(query);

        const signature = snapshotSignature(byProblem);
        if (signature === lastSignature) {
            return; // nothing changed — keep DOM, focus, open details
        }
        lastSignature = signature;
        clearRendered();

        if (task) {
            const problemKey = `${task.contest}/${task.task}`;
            const match = byProblem.get(problemKey);
            if (match && !match.ambiguous) {
                renderTaskPage(problemKey, match);
            }
        } else if (listPage) {
            const contest = contestFromPath();
            if (contest) {
                renderTaskList(byProblem, contest);
            }
        }
        // Contest landing pages get no injection: there is no single
        // related task to bind to.
    }

    function boot() {
        if (cleanup) return;
        const gen = ++generation;
        const styleCleanup = () => {
            for (const node of document.querySelectorAll('.atc-rs')) {
                node.remove();
            }
            const style = document.getElementById('atc-rs-style');
            if (style) style.remove();
        };
        const poll = () => {
            if (document.visibilityState === 'visible') {
                refresh().catch(() => {});
            }
        };
        poll();
        const timer = setInterval(poll, POLL_MS);
        const onVisible = () => poll();
        document.addEventListener('visibilitychange', onVisible);
        cleanup = () => {
            generation += 1;
            clearInterval(timer);
            document.removeEventListener('visibilitychange', onVisible);
            styleCleanup();
        };
        void gen;
    }

    function destroy() {
        lastSignature = null;
        if (cleanup) {
            cleanup();
            cleanup = null;
        }
    }

    atcModules.register(ID, { init: boot, destroy });

    // Pure matching/labeling helpers, exposed for contract tests.
    // The isolated world keeps this unreachable from page scripts.
    globalThis.__atcRunStatus = {
        collectMatches,
        problemParts,
        snapshotSignature,
        accountLabel,
    };
})();
