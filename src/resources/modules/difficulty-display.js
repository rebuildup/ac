// difficulty-display — port of Greasy Fork #397185
// "atcoder-difficulty-display" (hotarunw, MIT, version 2.1.0).
// The upstream @require dependency atcoder-problems-api
// (Greasy Fork #437862, no license declared) is used only for the
// public kenkoooo.com API endpoints; no code from it is included.
//
// Shows AtCoder Problems (kenkoooo.com) estimated difficulty circles
// next to task links, and on individual task pages appends Difficulty
// plus submission-status info (pre/during/after contest results,
// penalties, first-AC time, marathon scores).
//
// Port notes:
//  - GM_getValue/GM_setValue -> chrome.storage.local module key.
//  - GM_xmlhttpRequest (used for CORS) -> plain fetch(); kenkoooo.com
//    serves Access-Control-Allow-Origin: * so no proxy is needed.
//  - Response bodies are cached in the Cache API with their ETag so
//    repeat page loads stay cheap (304 revalidation).
//  - Page globals `userScreenName`/`startTime`/`endTime` are not
//    visible to content scripts: the handle is read from /settings
//    (same method as `atc` core), contest times come from
//    kenkoooo contests.json.
//  - Bootstrap tooltips are not initialized (no jQuery); the native
//    title attribute still works.
//  - All external traffic is GET-only to kenkoooo.com public
//    resources/API; nothing is sent except the public username query
//    parameter, matching upstream.

'use strict';

(function () {
    const ID = 'difficulty-display';
    const STORAGE_KEY = 'atc.module.difficulty-display';
    const CACHE_NAME = 'atc-difficulty-http';
    const SUBMISSIONS_DB = 'atc-difficulty-submissions';
    const SUBMISSIONS_STORE = 'subs';
    const V3_API = 'https://kenkoooo.com/atcoder/atcoder-api/v3';
    const RESOURCES = 'https://kenkoooo.com/atcoder/resources';
    const INF = 1e10;

    const nonPenaltyJudge = ['AC', 'CE', 'IE', 'WJ', 'WR'];
    const permanentContestIDs = [
        'practice',
        'APG4b',
        'abs',
        'practice2',
        'typical90',
        'math-and-algorithm',
        'tessoku-book',
    ];

    let styleEl = null;
    // Teardown contract: `active` guards async continuations so an
    // in-flight fetch cannot render after destroy(); every injected
    // node carries an `atc-dd*` marker class or id and every class
    // added to a host element is recorded in `injectedClasses`.
    let active = false;
    // Bumped on every init/destroy: async work captures the generation
    // it started in and must not touch the DOM after it changes, so
    // OFF -> ON cannot be polluted by the previous run's continuations.
    let generation = 0;
    // Fetch timestamps recorded by xfetch (Cache API header on hits,
    // Date.now() on fresh bodies) so the UI can mark how old the
    // unofficial estimate data is (#859).
    const fetchStamps = new Map();
    let modelsDataStamp = '';
    const injectedClasses = new Map();
    const moduleState = { hideDifficulty: false };
    const stateLoaded = chrome.storage.local
        .get(STORAGE_KEY)
        .then((stored) => {
            const v = stored && stored[STORAGE_KEY];
            if (v && typeof v.hideDifficulty === 'boolean') {
                moduleState.hideDifficulty = v.hideDifficulty;
            }
        })
        .catch(() => {});

    function saveState() {
        chrome.storage.local
            .set({ [STORAGE_KEY]: moduleState })
            .catch(() => {});
    }

    // ---------- small helpers (ported from upstream) ----------

    const parseURL = (url) =>
        url.split('/').map((x) => x.replace(/\?.*/i, ''));
    const URL_ = parseURL(window.location.href);
    const contestID = URL_[4] ?? '';
    const pageType = (() => {
        if (URL_.length < 6) return '';
        if (URL_.length >= 7 && URL_[5] === 'submissions' && URL_[6] !== 'me')
            return 'submission';
        if (URL_.length >= 8 && URL_[5] === 'tasks' && URL_[7] === 'editorial')
            return 'task_editorial';
        if (URL_.length >= 7 && URL_[5] === 'tasks') return 'task';
        return URL_[5] ?? '';
    })();

    const searchSubmissionInfo = (key) => {
        const tds = Array.prototype.slice.call(
            document.getElementsByTagName('td')
        );
        return tds.filter((elem) => {
            const text = elem.previousElementSibling?.textContent;
            return typeof text === 'string' && key.includes(text);
        })[0];
    };

    const taskID = (() => {
        if (pageType === 'task') return URL_[6] ?? '';
        if (pageType === 'submission') {
            const cell = searchSubmissionInfo(['問題', 'Task']);
            const link = cell && cell.getElementsByTagName('a')[0];
            return link ? (parseURL(link.href)[6] ?? '') : '';
        }
        return '';
    })();

    const clipDifficulty = (d) =>
        Math.round(d >= 400 ? d : (400 / Math.exp(1.0 - d / 400)));

    const ThemeLight = {
        difficultyBlackColor: '#404040',
        difficultyGreyColor: '#808080',
        difficultyBrownColor: '#804000',
        difficultyGreenColor: '#008000',
        difficultyCyanColor: '#00C0C0',
        difficultyBlueColor: '#0000FF',
        difficultyYellowColor: '#C0C000',
        difficultyOrangeColor: '#FF8000',
        difficultyRedColor: '#FF0000',
    };

    const RatingColors = [
        'Black', 'Grey', 'Brown', 'Green', 'Cyan', 'Blue', 'Yellow',
        'Orange', 'Red',
    ];
    const getRatingColor = (rating) => {
        const index = Math.min(
            Math.floor(rating / 400),
            RatingColors.length - 2
        );
        return RatingColors[index + 1] ?? 'Black';
    };
    const getRatingColorClass = (rating) => {
        const map = {
            Black: 'difficulty-black', Grey: 'difficulty-grey',
            Brown: 'difficulty-brown', Green: 'difficulty-green',
            Cyan: 'difficulty-cyan', Blue: 'difficulty-blue',
            Yellow: 'difficulty-yellow', Orange: 'difficulty-orange',
            Red: 'difficulty-red',
        };
        return map[getRatingColor(rating)] || 'difficulty-black';
    };
    const getRatingColorCode = (ratingColor) =>
        ThemeLight[`difficulty${ratingColor}Color`] ||
        ThemeLight.difficultyBlackColor;

    const getColor = (difficulty) => {
        if (difficulty < 3200) return getRatingColor(difficulty);
        if (difficulty < 3600) return 'Bronze';
        if (difficulty < 4000) return 'Silver';
        return 'Gold';
    };
    const getRatingMetalColorCode = (metal) => {
        switch (metal) {
            case 'Bronze': return { base: '#965C2C', highlight: '#FFDABD' };
            case 'Silver': return { base: '#808080', highlight: 'white' };
            default: return { base: '#FFD700', highlight: 'white' };
        }
    };
    const topcoderLikeCircle = (color, rating, big = true, extra = '') => {
        const fillRatio = rating >= 3200 ? 1.0 : (rating % 400) / 400;
        let borderColor;
        let background;
        if (color === 'Bronze' || color === 'Silver' || color === 'Gold') {
            const metal = getRatingMetalColorCode(color);
            borderColor = metal.base;
            background =
                `linear-gradient(to right, ${metal.base}, ${metal.highlight}, ` +
                `${metal.base})`;
        } else {
            const code = getRatingColorCode(color);
            borderColor = code;
            background =
                `border-box linear-gradient(to top, ${code} ${fillRatio * 100}%, ` +
                `rgba(0,0,0,0) ${fillRatio * 100}%)`;
        }
        const cls = `topcoder-like-circle ${big ? 'topcoder-like-circle-big' : ''} rating-circle atc-dd`;
        // The value is AtCoder Problems' community estimate, not an
        // official AtCoder rating — the tooltip must say so, and mark
        // the data's fetch date when known.
        const prefix =
            `推定難易度（非公式${modelsDataStamp ? `・${modelsDataStamp}時点` : ''}）`;
        const content = extra ? `${prefix}: ${extra}` : `${prefix}: ${rating}`;
        return `<span class="${cls}" style="border-color:${borderColor};background:${background};" title="${content}"></span>`;
    };
    const difficultyCircle = (difficulty, big = true, extra = '') => {
        if (Number.isNaN(difficulty)) {
            const cls =
                `glyphicon glyphicon-question-sign aria-hidden='true' ` +
                `difficulty-unavailable ${big ? 'difficulty-unavailable-icon-big' : 'difficulty-unavailable-icon'} atc-dd`;
            return `<span class="${cls}" title="推定難易度を取得できません（AtCoder Problems にデータなし）"></span>`;
        }
        return topcoderLikeCircle(getColor(difficulty), difficulty, big, extra);
    };

    // ---------- styles (upstream css verbatim, scoped class names kept)

    const CSS = `
.difficulty-red{color:#ff0000}.difficulty-orange{color:#ff8000}
.difficulty-yellow{color:#c0c000}.difficulty-blue{color:#0000ff}
.difficulty-cyan{color:#00c0c0}.difficulty-green{color:#008000}
.difficulty-brown{color:#804000}.difficulty-grey{color:#808080}
.topcoder-like-circle{display:block;border-radius:50%;border-style:solid;border-width:1px;width:12px;height:12px}
.topcoder-like-circle-big{border-width:3px;width:36px;height:36px}
.rating-circle{margin-right:5px;display:inline-block}
.difficulty-unavailable{color:#17a2b8}
.difficulty-unavailable-icon{margin-right:0.3px}
.difficulty-unavailable-icon-big{font-size:36px;margin-right:5px}
.label-status-a{color:white}
.label-success-after-contest{background-color:#9ad59e}
.label-warning-after-contest{background-color:#ffdd99}`;

    function ensureStyle() {
        if (styleEl) return;
        styleEl = document.createElement('style');
        styleEl.textContent = CSS;
        document.head.appendChild(styleEl);
    }

    // ---------- HTTP with ETag cache (replaces GM_xmlhttpRequest) ----

    async function cacheStore() {
        if (typeof caches === 'undefined') return null;
        try {
            return await caches.open(CACHE_NAME);
        } catch {
            return null;
        }
    }

    // atcoder.jp's CSP connect-src blocks cross-origin fetches from the
    // page, so kenkoooo.com goes through the service worker's
    // allowlisted read-only proxy (same role as upstream's
    // GM_xmlhttpRequest). Same-origin URLs use plain fetch().
    function httpGet(url, headers) {
        if (url.startsWith('https://kenkoooo.com/')) {
            return new Promise((resolve, reject) => {
                chrome.runtime.sendMessage(
                    { type: 'atc-fetch', url, headers },
                    (res) => {
                        if (chrome.runtime.lastError) {
                            reject(new Error(chrome.runtime.lastError.message));
                            return;
                        }
                        if (!res || res.ok !== true) {
                            reject(
                                new Error(
                                    `proxy fetch ${url}: ${res ? res.status || res.error : 'no response'}`
                                )
                            );
                            return;
                        }
                        resolve({
                            status: res.status,
                            etag: res.etag || '',
                            text: () => Promise.resolve(res.body || ''),
                        });
                    }
                );
            });
        }
        return fetch(url, { headers }).then((res) => ({
            status: res.status,
            etag: res.headers.get('etag') || '',
            text: () => res.text(),
        }));
    }

    async function xfetch(url) {
        const store = await cacheStore();
        const cacheKey = new Request(url);
        let previousEtag = '';
        if (store) {
            try {
                const hit = await store.match(cacheKey);
                if (hit) previousEtag = hit.headers.get('x-atc-etag') || '';
            } catch {
                /* ignore */
            }
        }
        const res = await httpGet(
            url,
            previousEtag ? { 'If-None-Match': previousEtag } : {}
        );
        if (res.status === 304 && store) {
            const hit = await store.match(cacheKey);
            if (hit) {
                fetchStamps.set(
                    url,
                    Number(hit.headers.get('x-atc-fetched-at')) || Date.now()
                );
                return hit.json();
            }
        }
        if (res.status < 200 || res.status >= 300) {
            throw new Error(`fetch ${url}: ${res.status}`);
        }
        const text = await res.text();
        const fetchedAt = Date.now();
        fetchStamps.set(url, fetchedAt);
        if (store) {
            try {
                await store.put(
                    cacheKey,
                    new Response(text, {
                        headers: {
                            'x-atc-etag': res.etag,
                            'x-atc-fetched-at': String(fetchedAt),
                            'content-type': 'application/json',
                        },
                    })
                );
            } catch {
                /* quota/errors: skip caching */
            }
        }
        return JSON.parse(text);
    }

    function stampLabel(url) {
        const ts = fetchStamps.get(url);
        if (!ts) return '';
        const d = new Date(ts);
        const mm = String(d.getMonth() + 1).padStart(2, '0');
        const dd = String(d.getDate()).padStart(2, '0');
        return `${mm}/${dd}`;
    }

    // ---------- submissions via atcoder-api v3 + IDB cache -----------

    function idbOpen() {
        return new Promise((resolve, reject) => {
            const req = indexedDB.open(SUBMISSIONS_DB, 1);
            req.onupgradeneeded = () => {
                req.result.createObjectStore(SUBMISSIONS_STORE);
            };
            req.onsuccess = () => resolve(req.result);
            req.onerror = () => reject(req.error);
        });
    }

    function idbGet(db, user) {
        return new Promise((resolve, reject) => {
            const tx = db.transaction(SUBMISSIONS_STORE, 'readonly');
            const req = tx.objectStore(SUBMISSIONS_STORE).get(user);
            req.onsuccess = () => resolve(req.result);
            req.onerror = () => reject(req.error);
        });
    }

    function idbPut(db, user, value) {
        return new Promise((resolve, reject) => {
            const tx = db.transaction(SUBMISSIONS_STORE, 'readwrite');
            tx.objectStore(SUBMISSIONS_STORE).put(value, user);
            tx.oncomplete = () => resolve();
            tx.onerror = () => reject(tx.error);
        });
    }

    const submissionsCount = (user, from, to) =>
        xfetchJson(
            `${V3_API}/user/submission_count?user=${encodeURIComponent(user)}` +
                `&from_second=${from}&to_second=${to}`
        ).then((d) => d.count);
    const apiSubmissions = (user, from) =>
        xfetchJson(
            `${V3_API}/user/submissions?user=${encodeURIComponent(user)}` +
                `&from_second=${from}`
        );

    // xfetch variant that returns parsed JSON directly (xfetch already
    // JSON.parses; submissions endpoints are JSON too).
    const xfetchJson = xfetch;

    async function getSubmissions(user) {
        const count = await submissionsCount(user, -1, INF);
        if (count === 0) return [];
        let entries = [];
        let db = null;
        try {
            db = await idbOpen();
            entries = (await idbGet(db, user)) || [];
        } catch {
            db = null;
        }
        let lastEpoch =
            entries.length > 0
                ? entries[entries.length - 1].epoch_second
                : -1;
        while (entries.length < count) {
            const latest = await apiSubmissions(user, lastEpoch + 1);
            if (!Array.isArray(latest) || latest.length === 0) break;
            for (const s of latest) {
                entries.push(s);
                lastEpoch = s.epoch_second;
            }
            if (db) {
                try {
                    await idbPut(db, user, entries);
                } catch {
                    /* keep going without persistence */
                }
            }
        }
        return entries;
    }

    // ---------- current user handle (replaces userScreenName) --------

    let userHandlePromise = null;
    function currentUserHandle() {
        if (!userHandlePromise) {
            userHandlePromise = fetch('/settings', { credentials: 'same-origin' })
                .then((res) => {
                    if (!res.ok) throw new Error(`settings: ${res.status}`);
                    return res.text();
                })
                .then((html) => {
                    const doc = new DOMParser().parseFromString(html, 'text/html');
                    const a = doc.querySelector("a[href*='/users/']");
                    const href = a && a.getAttribute('href');
                    const m = href && /\/users\/([A-Za-z0-9_-]+)/.exec(href);
                    if (!m) throw new Error('handle not found');
                    return m[1];
                })
                .catch((error) => {
                    console.warn(`[atc-module:${ID}] user lookup failed`, error);
                    return null;
                });
        }
        return userHandlePromise;
    }

    // ---------- contest times (replaces startTime/endTime globals) ---

    let contestsPromise = null;
    function contestTimes() {
        if (!contestsPromise) {
            contestsPromise = xfetch(`${RESOURCES}/contests.json`)
                .then((list) => {
                    const c = Array.isArray(list)
                        ? list.find((x) => x && x.id === contestID)
                        : null;
                    if (!c) return null;
                    return {
                        start: c.start_epoch_second * 1000,
                        end: (c.start_epoch_second + c.duration_second) * 1000,
                    };
                })
                .catch(() => null);
        }
        return contestsPromise;
    }

    // ---------- problem-model helpers (typical90 + merge) ------------

    const getTypical90Difficulty = (title) => {
        const table = [
            ['★1', 149, '200 点問題レベル'], ['★2', 399, '300 点問題レベル'],
            ['★3', 799, ''], ['★4', 1199, '400 点問題レベル'],
            ['★5', 1599, '500 点問題レベル'],
            ['★6', 1999, 'これが安定して解ければ上級者です'],
            ['★7', 2399, 'チャレンジ問題枠です'],
        ];
        for (const [star, diff, desc] of table) {
            if (title.includes(star)) {
                return { difficulty: diff, extra: desc };
            }
        }
        return null;
    };

    function addTypical90Difficulty(problemModels, problems) {
        const models = { ...problemModels };
        for (const p of problems) {
            if (p.contest_id !== 'typical90') continue;
            const t = getTypical90Difficulty(p.title || '');
            if (!t) continue;
            models[p.id] = {
                slope: NaN, intercept: NaN, variance: NaN,
                difficulty: t.difficulty, discrimination: NaN,
                irt_loglikelihood: NaN, irt_users: NaN,
                is_experimental: false, extra_difficulty: t.extra,
            };
        }
        return models;
    }

    // ---------- DOM scanning (ported) ---------------------------------

    function getElementsColorizable() {
        const out = [];
        if (pageType === 'task') {
            const h2 = document.getElementsByClassName('h2')[0];
            if (h2) out.push({ element: h2, taskID, big: true });
        }
        let anchors = Array.prototype.slice.call(
            document.getElementsByTagName('a')
        );
        anchors = anchors.filter(
            (el) =>
                !(
                    (pageType === 'tasks' || pageType === 'score') &&
                    !el.parentElement?.previousElementSibling
                )
        );
        anchors = anchors.filter((el) => !el.href.includes('?lang='));
        anchors = anchors.filter(
            (el) =>
                !(
                    pageType === 'editorial' &&
                    el.children[0]?.classList.contains('glyphicon-new-window')
                )
        );
        for (const el of anchors) {
            const url = parseURL(el.href);
            const id =
                (url[url.length - 2] ?? '') === 'tasks'
                    ? url[url.length - 1] ?? ''
                    : '';
            const big = el.parentElement?.tagName.includes('H2') ?? false;
            const afterbegin =
                el.parentElement?.parentElement?.classList.contains(
                    'dropdown-menu'
                ) ?? false;
            out.push({ element: el, taskID: id, big, afterbegin });
        }
        const h3s = Array.prototype.slice.call(
            document.getElementsByTagName('h3')
        );
        for (const el of h3s) {
            const url = parseURL(el.getElementsByTagName('a')[0]?.href ?? '');
            const id =
                (url[url.length - 2] ?? '') === 'tasks'
                    ? url[url.length - 1] ?? ''
                    : '';
            out.push({ element: el, taskID: id, big: true, afterbegin: true });
        }
        return out;
    }

    function getElementOfProblemStatus() {
        if (pageType !== 'task') return undefined;
        const ps = Array.prototype.slice.call(
            document.getElementById('main-container')?.getElementsByTagName('p') ||
                []
        );
        return ps.find(
            (p) =>
                p.textContent?.includes('メモリ制限') ||
                p.textContent?.includes('Memory Limit')
        );
    }

    function isContestOver(endMs) {
        if (!(URL_[3] === 'contests' && URL_.length >= 5)) return true;
        if (permanentContestIDs.includes(contestID)) return true;
        return Date.now() > endMs;
    }

    // ---------- submission analysis (ported) --------------------------

    const parseMaxScore = (subs) =>
        subs.length === 0
            ? undefined
            : subs.reduce((l, r) => (l.point > r.point ? l : r));
    const parsePenalties = (subs) => {
        let penalties = 0;
        let hasAccepted = false;
        for (const s of subs) {
            hasAccepted = s.result === 'AC' || hasAccepted;
            if (!hasAccepted && !nonPenaltyJudge.includes(s.result)) {
                penalties += 1;
            }
        }
        return penalties;
    };
    const parseFirstAcceptedTime = (subs) => subs.find((s) => s.result === 'AC');
    const parseRepresentative = (subs) => {
        const ac = subs.filter((s) => s.result === 'AC');
        const nonAC = subs.filter((s) => s.result !== 'AC');
        if (ac.length > 0) return ac[ac.length - 1];
        if (nonAC.length > 0) return nonAC[nonAC.length - 1];
        return undefined;
    };

    function analyzeSubmissions(submissions, times) {
        const subs = submissions.filter((s) => s.problem_id === taskID);
        const { start, end } = times;
        const pick = (list) => ({
            maxScore: parseMaxScore(list),
            firstAc: parseFirstAcceptedTime(list),
            representative: parseRepresentative(list),
        });
        return {
            before: pick(
                subs.filter(
                    (s) =>
                        s.contest_id === contestID &&
                        s.epoch_second * 1000 < start
                )
            ),
            during: {
                ...pick(
                    subs.filter(
                        (s) =>
                            s.contest_id === contestID &&
                            s.epoch_second * 1000 >= start &&
                            s.epoch_second * 1000 < end
                    )
                ),
                penalties: parsePenalties(
                    subs.filter(
                        (s) =>
                            s.contest_id === contestID &&
                            s.epoch_second * 1000 >= start &&
                            s.epoch_second * 1000 < end
                    )
                ),
            },
            after: pick(
                subs.filter(
                    (s) =>
                        s.contest_id === contestID &&
                        s.epoch_second * 1000 >= end
                )
            ),
            another: pick(subs.filter((s) => s.contest_id !== contestID)),
        };
    }

    function statusLabelHtml(submission, type) {
        if (!submission) return '';
        const isAC = submission.result === 'AC';
        const cls = {
            before: 'label-primary',
            during: isAC ? 'label-success' : 'label-warning',
            after: isAC
                ? 'label-success-after-contest'
                : 'label-warning-after-contest',
            another: 'label-default',
        }[type];
        const content = {
            before: 'コンテスト前の提出',
            during: 'コンテスト中の提出',
            after: 'コンテスト後の提出',
            another: '別コンテストの同じ問題への提出',
        }[type];
        const href = `https://atcoder.jp/contests/${submission.contest_id}/submissions/${submission.id}`;
        return (
            `<span class="label ${cls}" title="${content}">` +
            `<a class="label-status-a" href="${href}">${submission.result}</a></span> `
        );
    }
    function penaltiesHtml(n) {
        if (n <= 0) return '';
        return (
            `<span title="コンテスト中のペナルティ数" class="difficulty-red" ` +
            `style="font-weight:bold;font-size:x-small">(${n})</span>`
        );
    }
    function firstAcHtml(submission, startSec) {
        if (!submission) return '';
        const elapsed = submission.epoch_second - startSec;
        const sec = elapsed % 60;
        const min = Math.trunc(elapsed / 60);
        const href = `https://atcoder.jp/contests/${submission.contest_id}/submissions/${submission.id}`;
        return (
            `<span title="提出時間">` +
            `<a class="difficulty-orange" style="font-weight:bold;font-size:x-small" href="${href}">` +
            `${min}:${String(sec).padStart(2, '0')}</a></span>`
        );
    }
    function scoreHtml(submission, type) {
        if (!submission || submission.point < 10000) return '';
        const cls = {
            before: 'difficulty-blue',
            during: 'difficulty-green',
            after: 'difficulty-yellow',
            another: 'difficulty-grey',
        }[type];
        const content = {
            before: 'コンテスト前の提出',
            during: 'コンテスト中の提出',
            after: 'コンテスト後の提出',
            another: '別コンテストの同じ問題への提出',
        }[type];
        const href = `https://atcoder.jp/contests/${submission.contest_id}/submissions/${submission.id}`;
        return (
            `<span title="${content}">` +
            `<a class="${cls}" style="font-weight:bold" href="${href}">${submission.point}</a></span> `
        );
    }

    // ---------- main flows --------------------------------------------

    async function contestPageProcess(gen) {
        const times = await contestTimes();
        if (!active || gen !== generation) return;
        if (!times) return; // unknown contest: nothing to compare against
        if (!isContestOver(times.end)) return;
        ensureStyle();

        const [problems, rawModels] = await Promise.all([
            xfetch(`${RESOURCES}/problems.json`),
            xfetch(`${RESOURCES}/problem-models.json`),
        ]);
        modelsDataStamp = stampLabel(`${RESOURCES}/problem-models.json`);
        const problemModels = addTypical90Difficulty(
            rawModels && typeof rawModels === 'object' ? rawModels : {},
            Array.isArray(problems) ? problems : []
        );

        const needStatus = pageType === 'task';
        let submissions = [];
        if (needStatus) {
            const user = await currentUserHandle();
            if (user) {
                try {
                    submissions = await getSubmissions(user);
                } catch (error) {
                    console.warn(`[atc-module:${ID}] submissions failed`, error);
                }
            }
        }
        if (!active || gen !== generation) return;

        const elements = getElementsColorizable().filter(
            (el) => el.taskID in problemModels
        );
        const problemStatusEl = getElementOfProblemStatus();

        const colorize = () => {
            for (const el of elements) {
                const model = problemModels[el.taskID];
                const difficulty = clipDifficulty(model?.difficulty ?? NaN);
                const added = [];
                if (!Number.isNaN(difficulty)) {
                    added.push(getRatingColorClass(difficulty));
                } else {
                    added.push('difficulty-unavailable');
                }
                el.element.classList.add(...added);
                injectedClasses.set(el.element, added);
                if (model?.is_experimental) {
                    el.element.insertAdjacentHTML(
                        'afterbegin',
                        '<span class="atc-dd-exp">🧪</span>'
                    );
                }
                el.element.insertAdjacentHTML(
                    el.afterbegin ? 'afterbegin' : 'beforebegin',
                    difficultyCircle(difficulty, el.big, model?.extra_difficulty)
                );
            }

            if (problemStatusEl) {
                const model = problemModels[taskID];
                const difficulty = clipDifficulty(model?.difficulty ?? NaN);
                let cls = '';
                if (difficulty) cls = getRatingColorClass(difficulty);
                else if (model) cls = 'difficulty-unavailable';
                const value = difficulty
                    ? String(difficulty)
                    : model
                      ? 'Unavailable'
                      : 'None';
                const experimental = model?.is_experimental ? '🧪' : '';
                problemStatusEl.insertAdjacentHTML(
                    'beforeend',
                    `<span class="atc-dd-status"> / 推定難易度（非公式${modelsDataStamp ? `・${modelsDataStamp}時点` : ''}）: <span style="font-weight:bold" class="${cls}">${experimental}${value}</span></span>`
                );

                if (submissions.length > 0) {
                    const analyze = analyzeSubmissions(submissions, times);
                    let statusHtml = '';
                    statusHtml += statusLabelHtml(analyze.before.representative, 'before');
                    statusHtml += statusLabelHtml(analyze.during.representative, 'during');
                    statusHtml += statusLabelHtml(analyze.after.representative, 'after');
                    statusHtml += statusLabelHtml(analyze.another.representative, 'another');
                    statusHtml += penaltiesHtml(analyze.during.penalties);
                    statusHtml += firstAcHtml(analyze.during.firstAc, times.start / 1000);
                    if (statusHtml.length > 0) {
                        problemStatusEl.insertAdjacentHTML(
                            'beforeend',
                            `<span class="atc-dd-status"> / Status: ${statusHtml}</span>`
                        );
                    }
                    let scoresHtml = '';
                    scoresHtml += scoreHtml(analyze.before.maxScore, 'before');
                    scoresHtml += scoreHtml(analyze.during.maxScore, 'during');
                    scoresHtml += scoreHtml(analyze.after.maxScore, 'after');
                    scoresHtml += scoreHtml(analyze.another.maxScore, 'another');
                    if (scoresHtml.length > 0) {
                        problemStatusEl.insertAdjacentHTML(
                            'beforeend',
                            `<span class="atc-dd-status"> / Scores: ${scoresHtml}</span>`
                        );
                    }
                }
            }
        };

        if (!moduleState.hideDifficulty) {
            colorize();
        } else {
            const place =
                document.getElementsByTagName('h2')[0] ??
                document.getElementsByClassName('h2')[0];
            if (place) {
                place.insertAdjacentHTML(
                    'beforebegin',
                    `<input type="button" id="${ID}-reveal" class="btn btn-info" value="Show Difficulty" />`
                );
                const button = document.getElementById(`${ID}-reveal`);
                if (button) {
                    button.addEventListener('click', () => {
                        button.style.display = 'none';
                        colorize();
                    });
                }
            }
        }
    }

    const SETTINGS_HTML =
        '<div id="atc-dd-settings"><h2>atcoder-difficulty-display</h2><hr />' +
        '<div class="form-horizontal">' +
        '<div class="form-group">' +
        '<label class="control-label col-sm-3">ネタバレ防止</label>' +
        '<div class="col-sm-5"><div class="checkbox"><label>' +
        `<input type="checkbox" id="${ID}-hide" />` +
        ' 画面上のボタンを押した後に難易度が表示されるようにする' +
        '</label></div></div></div></div></div>';

    function settingPageProcess() {
        const insertion = document.getElementsByClassName('form-horizontal')[0];
        if (!insertion) return;
        insertion.insertAdjacentHTML('afterend', SETTINGS_HTML);
        const box = document.getElementById(`${ID}-hide`);
        if (box) {
            stateLoaded.then(() => {
                if (active && box.isConnected) box.checked = moduleState.hideDifficulty;
            });
            box.addEventListener('change', () => {
                moduleState.hideDifficulty = box.checked;
                saveState();
            });
        }
    }

    atcModules.register(ID, {
        init() {
            active = true;
            generation += 1;
            const gen = generation;
            const isContest = URL_[3] === 'contests' && URL_.length >= 5;
            const isSettings = URL_[3] === 'settings' && URL_.length === 4;
            if (!isContest && !isSettings) return;
            stateLoaded.then(() => {
                if (!active || gen !== generation) return;
                if (isContest) {
                    contestPageProcess(gen).catch((error) =>
                        console.warn(`[atc-module:${ID}] failed`, error)
                    );
                } else {
                    settingPageProcess();
                }
            });
        },
        destroy() {
            active = false;
            generation += 1;
            if (styleEl) {
                styleEl.remove();
                styleEl = null;
            }
            document.getElementById(`${ID}-reveal`)?.remove();
            document.getElementById('atc-dd-settings')?.remove();
            document
                .querySelectorAll('.atc-dd, .atc-dd-exp, .atc-dd-status')
                .forEach((el) => el.remove());
            for (const [el, classes] of injectedClasses) {
                for (const cls of classes) el.classList.remove(cls);
            }
            injectedClasses.clear();
        },
    });
})();
