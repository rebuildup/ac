// run-status — compact atc run-state display for contest pages
// (#857). Read-only consumer of the `atc-state-query` snapshot the
// service worker projects from `.atc/` via the bridge.
//
// Placement contract: the indicator lives *in flow* next to the
// official problem title / inside the task-name cell — never a
// fixed overlay, never covering the official clock, nav, forms, or
// scroll. Detail expands only on explicit user activation
// (<details>/<summary> gives keyboard + screen-reader support for
// free). OFF, unpaired, and disconnected states render nothing at
// all rather than impersonating a running job; a reachable=false
// snapshot is always labeled 最終既知 with its data time.
//
// Matching contract (projection doc §state-sync): a problem is
// shown only when exactly one reachable project state contains the
// page's contest/task ids. Two projects claiming the same problem
// is ambiguous — the module shows nothing rather than guessing.
// The displayed verdict is atc's last recorded *official* judge
// result; it is labeled as such and never writes back to the page.

'use strict';

(function () {
    const ID = 'run-status';
    const POLL_MS = 30 * 1000;
    const MAX_LIST_ROWS = 12;

    let cleanup = null;
    let generation = 0;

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

    // Collect {contest, task} -> snapshot entries across projects,
    // keeping only unambiguous single-project matches.
    function collectMatches(query) {
        const projects = (query && Array.isArray(query.projects)) ? query.projects : [];
        const byProblem = new Map(); // "c/t" -> {entry, project, ambiguous}
        const contests = new Set();
        for (const p of projects) {
            const state = p && p.state;
            // Page chips are a *live* signal only: an unreachable
            // project's last-known snapshot stays available to the
            // popup (labeled 最終既知) but must not leave a chip on
            // the page pretending the bridge is still connected.
            if (!state || p.reachable !== true) continue;
            const results = Array.isArray(state.results) ? state.results : [];
            for (const r of results) {
                if (!r || typeof r.contest !== 'string') continue;
                contests.add(r.contest);
                const key = `${r.contest}/${r.task}`;
                const prev = byProblem.get(key);
                if (prev) {
                    if (prev.projectId !== p.projectId) {
                        prev.ambiguous = true;
                    }
                } else {
                    byProblem.set(key, {
                        projectId: p.projectId,
                        reachable: p.reachable === true,
                        dataAt: p.dataAt ?? null,
                        entry: r,
                        ambiguous: false,
                    });
                }
            }
        }
        return { byProblem, contests, anyProjects: projects.length > 0 };
    }

    function problemSummary(match) {
        // One-line text for the compact chip. `null` when the problem
        // has no atc record worth showing.
        const r = match.entry;
        const parts = [];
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
        return parts.length ? parts.join(' · ') : null;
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

    function buildDetail(match) {
        const r = match.entry;
        const frag = document.createDocumentFragment();
        const meta = el(
            'div',
            'atc-rs-meta',
            match.reachable
                ? `atc 記録 · ${fmtAge(match.dataAt) || '今'} 時点の状態`
                : `atc 記録（最終既知 · ${fmtAge(match.dataAt) || '時刻不明'}）— ブリッジ未接続`
        );
        frag.appendChild(meta);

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
        return frag;
    }

    function renderChip(match) {
        const summary = problemSummary(match);
        if (!summary) return null;
        const details = el('details', 'atc-rs');
        const summaryEl = el('summary', 'atc-rs-chip', `atc ${summary}`);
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
.atc-rs-list { display:inline-block; margin-left:6px; font:11px/1.4 system-ui,sans-serif; }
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

    function renderTaskPage(match) {
        const anchor = taskAnchor();
        if (!anchor || !anchor.parentNode) return;
        injectStyles();
        const chip = renderChip(match);
        if (!chip) return;
        // In-flow, adjacent to the title — inside the heading's
        // parent so it scrolls and wraps with official content.
        anchor.parentNode.insertBefore(chip, anchor.nextSibling);
    }

    // --- task list page: per-row markers -------------------------------

    function renderTaskList(byProblem) {
        injectStyles();
        const re = /^\/contests\/([^/]+)\/tasks\/([^/?#]+)/;
        let marked = 0;
        for (const a of document.querySelectorAll('a[href]')) {
            if (marked >= MAX_LIST_ROWS) break;
            let u;
            try {
                u = new URL(a.href, window.location.origin);
            } catch {
                continue;
            }
            const m = re.exec(u.pathname || '');
            if (!m) continue;
            const match = byProblem.get(`${m[1]}/${m[2]}`);
            if (!match || match.ambiguous) continue;
            const summary = problemSummary(match);
            if (!summary) continue;
            const chip = renderChip(match);
            if (!chip) continue;
            chip.classList.add('atc-rs-list');
            // Marker lives inside the task-name cell next to the
            // official link — in flow, never overlaid.
            const cell = a.closest('td, div');
            if (cell && cell.parentNode) {
                cell.parentNode.insertBefore(chip, cell.nextSibling);
                marked += 1;
            }
        }
    }

    async function refresh() {
        const gen = generation;
        const task = contestTaskFromPath();
        const listPage = isTaskListPage();
        if (!task && !listPage) return;

        clearRendered();
        const query = await sendRuntime({ type: 'atc-state-query' });
        if (gen !== generation) return;
        const { byProblem, contests } = collectMatches(query);

        // This contest must appear in at least one project state;
        // otherwise there is nothing atc-related to show and we
        // render nothing (never confuse unpaired/disconnected with
        // an official running state).
        if (task) {
            const match = byProblem.get(`${task.contest}/${task.task}`);
            if (match && !match.ambiguous && contests.has(task.contest)) {
                renderTaskPage(match);
            }
        } else if (listPage) {
            const contest = contestFromPath();
            if (contest && contests.has(contest)) {
                renderTaskList(byProblem);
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
        if (cleanup) {
            cleanup();
            cleanup = null;
        }
    }

    atcModules.register(ID, { init: boot, destroy });
})();
