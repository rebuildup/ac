// result-notifier — port of Greasy Fork #371225
// "AtCoderResultNotifier" (satanic0258, MIT, version 1.0.6).
//
// Watches your own submissions for judging-in-progress (WJ) results
// and shows an in-page toast when a verdict is finalized. It polls
// /contests/<c>/submissions/me/status/json every 5 s only while the
// tab has focus, stops watching 5 min after blur, and forgets WJ
// entries 10 min after last visit. Notifications are DOM toasts —
// no Notification permission is required.
//
// Port notes:
//  - jQuery -> vanilla DOM/fetch; $.ajax -> fetch().
//  - Upstream appended its container unconditionally on every
//    atcoder.jp page; here the module only runs where it can act
//    (any atcoder.jp page, matching upstream @include) and the
//    polling loop is bound to the module lifecycle: destroy()
//    clears the timer, removes listeners, and the toast container.
//  - Only your own submissions are tracked (submissions/me), so no
//    other users' results can trigger a notification.
//  - Duplicate notifications are prevented by the WJ id set: an id
//    is removed once its verdict leaves the 'default' class.
//  - Cross-tab dedupe (#859): every finalized verdict is claimed in
//    a shared localStorage ledger keyed by the official event
//    identity — (contest, submission id, verdict), the same tuple
//    `.atc/results/` records — so several atcoder.jp tabs polling
//    the same WJ->final transition produce exactly one toast. The
//    getItem->setItem pair is not atomic across renderer processes
//    (each storage call is a separate IPC another tab can
//    interleave), so claims run inside a navigator.locks critical
//    section when Web Locks is available; without it the synchronous
//    claim remains as a best-effort fallback.

'use strict';

(function () {
    const ID = 'result-notifier';
    const STORAGE_WJ = 'atc.result-notifier-wj';
    const STORAGE_LAST_FETCHED = 'atc.result-notifier-last-fetched';
    const STORAGE_NOTIFIED = 'atc.result-notifier-notified';
    const NOTIFIED_TTL_MS = 30 * 24 * 60 * 60 * 1000;
    const NOTIFIED_MAX = 500;
    const POLL_MS = 5 * 1000;
    const INACTIVE_STOP_MS = 5 * 60 * 1000;
    const WJ_TTL_MS = 10 * 60 * 1000;
    const CONTAINER_TTL_MS = 10 * 1000;
    const INF = (Number.MAX_SAFE_INTEGER - 1) / 2;

    let timer = null;
    let focusTimer = null;
    let active = false;
    // Bumped on init/destroy: an in-flight reloadAllWJ from a previous
    // generation must not reschedule the poll timer or notify into
    // the new generation's container.
    let generation = 0;
    let pollGeneration = 0;
    let lastNotifiedAt = null;
    let lastFocusedAt = INF;
    let container = null;
    let styleEl = null;

    const onFocus = () => {
        focusTimer = setTimeout(() => {
            focusTimer = null;
            lastFocusedAt = Date.now();
            try {
                localStorage.setItem(STORAGE_LAST_FETCHED, String(lastFocusedAt));
            } catch {}
        }, 50);
        clearTimeout(timer);
        timer = setTimeout(reloadAllWJ, POLL_MS);
    };
    const onBlur = () => {
        lastFocusedAt = Date.now();
        try {
            localStorage.setItem(STORAGE_LAST_FETCHED, String(lastFocusedAt));
        } catch {}
    };

    function classifyStatus(status) {
        if (status === 'AC') return 'success';
        if (
            status === 'WJ' ||
            status === 'WR' ||
            status.match(/^[\d|\/|\s]*$/) !== null
        ) {
            return 'default';
        }
        return 'warning';
    }

    async function requestProblemName(contestName, id) {
        try {
            const res = await fetch(
                `https://atcoder.jp/contests/${contestName}/submissions/${id}`,
                { credentials: 'same-origin' }
            );
            if (!res.ok) return `ERROR: can't load ProblemName`;
            const doc = new DOMParser().parseFromString(
                await res.text(),
                'text/html'
            );
            const td = doc.querySelector('table td:nth-child(2)');
            const a = td && td.querySelector('a');
            if (!a) return `ERROR: can't load ProblemName`;
            const clone = a.cloneNode(true);
            clone.setAttribute('target', '_blank');
            const wrap = document.createElement('span');
            wrap.appendChild(clone);
            return wrap.innerHTML;
        } catch {
            return `ERROR: can't load ProblemName`;
        }
    }

    function isValidLastFocusedAt() {
        let stored;
        try {
            stored = localStorage.getItem(STORAGE_LAST_FETCHED);
        } catch {
            return false;
        }
        if (!stored) return false;
        if (lastFocusedAt !== Number(stored)) return false;
        if (Date.now() > lastFocusedAt + INACTIVE_STOP_MS) return false;
        return true;
    }

    function notify(problemNameHtml, contestName, id, resultStatus, label, execTime, usedMemory) {
        if (!active || !container || pollGeneration !== generation) return;
        const div = document.createElement('div');
        div.className = 'atc-result-notification';
        div.innerHTML =
            '<ul>' +
            `<li>${problemNameHtml}</li>` +
            `<li><a href="https://atcoder.jp/contests/${contestName}/submissions/${id}" target="_blank">#${id}</a>` +
            `　<span class="label label-${label}">${resultStatus}</span>　${execTime}　${usedMemory}</li>` +
            '</ul>';
        div.addEventListener('click', () => div.remove());
        container.appendChild(div);
        lastNotifiedAt = Date.now();
    }

    // Claims (contest, submission id, verdict) in the shared ledger.
    // Returns false when another tab already notified this exact
    // verdict. The ledger update itself stays synchronous; the
    // navigator.locks wrapper serializes the whole read-check-write
    // across tabs so two renderers cannot interleave between the
    // getItem and setItem IPCs.
    function claimNotification(contestName, id, verdict) {
        const key = `${contestName}:${id}:${verdict}`;
        const now = Date.now();
        let map = {};
        try {
            map = JSON.parse(localStorage.getItem(STORAGE_NOTIFIED)) || {};
        } catch {
            map = {};
        }
        const seen = map[key];
        if (typeof seen === 'number' && now - seen < NOTIFIED_TTL_MS) {
            return false;
        }
        map[key] = now;
        for (const k of Object.keys(map)) {
            if (now - map[k] >= NOTIFIED_TTL_MS) delete map[k];
        }
        const keys = Object.keys(map);
        if (keys.length > NOTIFIED_MAX) {
            keys.sort((a, b) => map[a] - map[b]);
            for (const k of keys.slice(0, keys.length - NOTIFIED_MAX)) {
                delete map[k];
            }
        }
        try {
            localStorage.setItem(STORAGE_NOTIFIED, JSON.stringify(map));
        } catch {
            // Storage unavailable/full: notify anyway — a duplicate
            // toast is recoverable, a silently dropped verdict is not.
        }
        return true;
    }

    // Serializes claimNotification across same-origin tabs via Web
    // Locks. Falls back to the direct synchronous claim where
    // navigator.locks is unavailable (older browsers, test
    // harnesses).
    async function claimNotificationExclusive(contestName, id, verdict) {
        const locks =
            typeof navigator !== 'undefined' && navigator.locks
                ? navigator.locks
                : null;
        if (!locks || typeof locks.request !== 'function') {
            return claimNotification(contestName, id, verdict);
        }
        let claimed = false;
        await locks.request('atc-result-notifier-ledger', () => {
            claimed = claimNotification(contestName, id, verdict);
        });
        return claimed;
    }

    async function reloadWJ(contestName, id, jsonData) {
        if (!jsonData[id]) return id;
        const html = new DOMParser().parseFromString(jsonData[id].Html, 'text/html');
        const statusEl = html.querySelector('span');
        const resultStatus = statusEl ? statusEl.textContent : '';
        const resultLabel = classifyStatus(resultStatus);
        if (resultLabel !== 'default') {
            let execTime = '';
            let usedMemory = '';
            const body = html.body;
            if (body && body.children.length > 1) {
                execTime = body.children[1].textContent || '';
                usedMemory = body.children[2].textContent || '';
            }
            const problemName = await requestProblemName(contestName, id);
            // The fetch above can span a settings toggle or page
            // teardown: claiming now would burn the verdict's 30-day
            // ledger slot for a toast this generation can never
            // display, suppressing every other tab. Bail before the
            // claim, not after.
            if (!active || pollGeneration !== generation) {
                return null;
            }
            if (!(await claimNotificationExclusive(contestName, id, resultStatus))) {
                return null;
            }
            notify(problemName, contestName, id, resultStatus, resultLabel, execTime, usedMemory);
            return null;
        }
        return id;
    }

    async function reloadWJOnContest(contestName, wjEntry) {
        const ids = wjEntry.ID || [];
        if (ids.length === 0) return;
        const url =
            `https://atcoder.jp/contests/${contestName}/submissions/me/status/json?sids[]=` +
            ids.join('&sids[]=');
        try {
            const res = await fetch(url, { credentials: 'same-origin' });
            if (!res.ok) return;
            const data = (await res.json()).Result || {};
            const results = await Promise.all(
                ids.map((id) => reloadWJ(contestName, id, data))
            );
            const remaining = results.filter(Boolean);
            if (remaining.length > 0) {
                wjEntry.ID = remaining;
            } else {
                delete wjJson[contestName];
            }
        } catch (error) {
            console.warn(`[atc-module:${ID}] status fetch failed`, contestName, error);
        }
    }

    let wjJson = null;

    function loadWJ() {
        try {
            wjJson = JSON.parse(localStorage.getItem(STORAGE_WJ));
        } catch {
            wjJson = null;
        }
    }

    function saveWJ() {
        try {
            localStorage.setItem(STORAGE_WJ, JSON.stringify(wjJson || {}));
        } catch {}
    }

    async function reloadAllWJ() {
        timer = null;
        const gen = generation;
        pollGeneration = gen;
        if (!active || gen !== generation) return;
        if (
            !lastNotifiedAt ||
            Date.now() > lastNotifiedAt + CONTAINER_TTL_MS
        ) {
            if (container) container.textContent = '';
            lastNotifiedAt = INF;
        }
        if (document.hasFocus()) {
            lastFocusedAt = Date.now();
            try {
                localStorage.setItem(STORAGE_LAST_FETCHED, String(lastFocusedAt));
            } catch {}
        }
        if (!isValidLastFocusedAt()) return;
        loadWJ();
        if (!wjJson) return;
        const now = Date.now();
        for (const contestName of Object.keys(wjJson)) {
            const entry = wjJson[contestName];
            const fetched = Number(entry.lastFetchedAt || 0);
            if (!fetched || now > fetched + WJ_TTL_MS) {
                delete wjJson[contestName];
                continue;
            }
            await reloadWJOnContest(contestName, entry);
            if (gen !== generation) return;
        }
        saveWJ();
        if (gen === generation && timer === null) {
            timer = setTimeout(reloadAllWJ, POLL_MS);
        }
    }

    function collectWJ() {
        const match = /^https:\/\/atcoder\.jp\/contests\/([^/]*)\/submissions\/me/.exec(
            window.location.href
        );
        if (!match) return;
        const contestName = match[1];
        loadWJ();
        if (!wjJson) wjJson = {};
        const entry = wjJson[contestName] || {};
        const set = new Set(entry.ID || []);
        // Rows whose status label is still 'default' are WJ-like.
        document
            .querySelectorAll('.table-responsive > table > tbody tr')
            .forEach((row) => {
                const label = row.querySelector('.label');
                if (classifyStatus(label ? label.textContent.trim() : '') !== 'default') {
                    return;
                }
                const links = row.querySelectorAll('td a[href*="/submissions/"]');
                const last = links[links.length - 1];
                const m = last && /\/submissions\/(\d+)$/.exec(last.getAttribute('href') || '');
                if (m) set.add(m[1]);
            });
        if (set.size > 0) {
            entry.lastFetchedAt = String(Date.now());
            entry.ID = [...set];
            wjJson[contestName] = entry;
        } else {
            delete wjJson[contestName];
        }
        saveWJ();
    }

    function ensureStyle() {
        if (styleEl) return;
        styleEl = document.createElement('style');
        styleEl.textContent =
            '#atc-result-notifier-container{position:fixed;top:120px;left:20px;z-index:1000}' +
            '.atc-result-notification{position:sticky;top:0;left:0;background:#FFF;' +
            'border-radius:4px;border:medium solid #000;cursor:pointer;overflow:hidden;' +
            '-webkit-animation:atc-rn-fadeOut 7s ease 0s forwards;' +
            'animation:atc-rn-fadeOut 7s ease 0s forwards}' +
            '@keyframes atc-rn-fadeOut{0%{opacity:0;height:0}15%{opacity:1;height:4.4em}' +
            '85%{opacity:1;height:4.4em;border-width:3px 3px}' +
            '100%{opacity:0;height:0;border-width:0 3px}}' +
            '.atc-result-notification>ul{list-style:none;margin:0;padding:.3em .8em 0 .8em}';
        document.head.appendChild(styleEl);
    }

    atcModules.register(ID, {
        init() {
            active = true;
            generation += 1;
            pollGeneration = generation;
            ensureStyle();
            collectWJ();
            container = document.createElement('div');
            container.id = 'atc-result-notifier-container';
            (document.body || document.documentElement).appendChild(container);
            window.addEventListener('focus', onFocus);
            window.addEventListener('blur', onBlur);
            lastFocusedAt = Date.now();
            try {
                localStorage.setItem(STORAGE_LAST_FETCHED, String(lastFocusedAt));
            } catch {}
            timer = setTimeout(reloadAllWJ, POLL_MS);
        },
        destroy() {
            active = false;
            generation += 1;
            clearTimeout(timer);
            timer = null;
            clearTimeout(focusTimer);
            focusTimer = null;
            window.removeEventListener('focus', onFocus);
            window.removeEventListener('blur', onBlur);
            if (container) {
                container.remove();
                container = null;
            }
            if (styleEl) {
                styleEl.remove();
                styleEl = null;
            }
        },
    });
})();
