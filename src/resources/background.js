// atc bridge service worker.
//
// Owns everything that content scripts cannot do:
// - `chrome.cookies` read of `REVEL_SESSION` and POST /auth/import
//   (login pairing, one-time, kept in `chrome.storage.session`).
// - Turnstile minting via `chrome.scripting.executeScript` in the
//   page MAIN world — content scripts live in an isolated world and
//   cannot see `window.turnstile`.
// - Service-pairing long-poll of `/auth/turnstile/poll` so the SW
//   stays alive while a submit is in flight.
// - Badge status on atcoder.jp tabs + in-page status relay.

'use strict';

const LOGIN_PAIRING_KEY = 'atc.login.pairing';
const SERVICE_PAIRINGS_KEY = 'atc.service.pairings';
const COOKIE_URL = 'https://atcoder.jp/';
const COOKIE_NAME = 'REVEL_SESSION';
const COOKIE_DOMAIN_SUFFIX = 'atcoder.jp';
const PAIRING_TTL_MS = 15 * 60 * 1000;
const POLL_WAIT_MS = 20000;
const POLL_ERROR_BACKOFF_MS = 5000;
const KEEPALIVE_ALARM = 'atc-service-keepalive';
// port -> pairing token of the running loop. Keyed by generation,
// not just port: when a fresh `atc` run rotates the service token,
// the new pairing's loop must start immediately instead of waiting
// for the stale loop to notice and exit.
const activePolls = new Map();

const BADGE = {
    synced: { text: 'AC', color: '#2da44e' },
    anonymous: { text: '--', color: '#6e7781' },
    unknown: { text: '?', color: '#bf8700' },
};

function sleep(ms) {
    return new Promise((resolve) => setTimeout(resolve, ms));
}

// --- badge ------------------------------------------------------------

async function badgeFor(tabId) {
    try {
        const cookies = await chrome.cookies.getAll({
            domain: COOKIE_DOMAIN_SUFFIX,
            name: COOKIE_NAME,
        });
        const state = cookies.length > 0 ? 'synced' : 'anonymous';
        await chrome.action.setBadgeText({ tabId, text: BADGE[state].text });
        await chrome.action.setBadgeBackgroundColor({
            tabId,
            color: BADGE[state].color,
        });
    } catch {
        await chrome.action.setBadgeText({ tabId, text: BADGE.unknown.text });
        await chrome.action.setBadgeBackgroundColor({
            tabId,
            color: BADGE.unknown.color,
        });
    }
}

chrome.tabs.onUpdated.addListener((tabId, changeInfo, tab) => {
    if (changeInfo.status !== 'complete') return;
    if (tab.url && tab.url.startsWith('https://atcoder.jp/')) {
        badgeFor(tabId);
    }
});

chrome.tabs.onActivated.addListener(({ tabId }) => {
    chrome.tabs.get(tabId, (tab) => {
        if (tab.url && tab.url.startsWith('https://atcoder.jp/')) {
            badgeFor(tabId);
        }
    });
});

// --- in-page status relay ----------------------------------------------

function broadcastStatus(state) {
    chrome.tabs
        .query({ url: 'https://atcoder.jp/*' })
        .then((tabs) => {
            for (const tab of tabs) {
                if (tab.id === undefined) continue;
                chrome.tabs.sendMessage(
                    tab.id,
                    { type: 'atc-status', state },
                    () => void chrome.runtime.lastError
                );
            }
        })
        .catch(() => {});
}

// --- login pairing (one-time, storage.session) --------------------------

async function readPairing() {
    try {
        const stored = await chrome.storage.session.get(LOGIN_PAIRING_KEY);
        const pairing = stored[LOGIN_PAIRING_KEY];
        if (
            pairing &&
            Number.isInteger(pairing.port) &&
            typeof pairing.token === 'string' &&
            Number.isFinite(pairing.expiresAt)
        ) {
            if (pairing.expiresAt === 0 || pairing.expiresAt > Date.now()) {
                return pairing;
            }
            await clearPairing();
        }
    } catch (error) {
        console.warn('[atc-login] cannot read pairing state', error);
    }
    return null;
}

async function storePairing(pairing) {
    try {
        const now = Date.now();
        const expiresAt = Number.isFinite(pairing.expiresAt)
            ? pairing.expiresAt === 0
                ? 0
                : Math.min(pairing.expiresAt, now + PAIRING_TTL_MS)
            : now + PAIRING_TTL_MS;
        await chrome.storage.session.set({
            [LOGIN_PAIRING_KEY]: {
                port: pairing.port,
                token: pairing.token,
                expiresAt,
            },
        });
    } catch (error) {
        console.warn('[atc-login] cannot store pairing state', error);
    }
}

async function clearPairing() {
    try {
        await chrome.storage.session.remove(LOGIN_PAIRING_KEY);
    } catch (error) {
        console.warn('[atc-login] cannot clear pairing state', error);
    }
}

async function deliver(cookie, pairing) {
    try {
        const response = await fetch(
            `http://127.0.0.1:${pairing.port}/auth/import`,
            {
                method: 'POST',
                headers: {
                    'Content-Type': 'application/json',
                    Authorization: `Bearer ${pairing.token}`,
                },
                body: JSON.stringify({ session: cookie }),
            }
        );
        if (!response.ok) {
            console.warn(`[atc-login] bridge rejected request with HTTP ${response.status}`);
            return;
        }
        // The bridge accepted the session: the one-time pairing is
        // consumed and must not deliver again on later cookie changes.
        await clearPairing();
        broadcastStatus('connected');
        console.info('[atc-login] session accepted by atc');
    } catch (error) {
        // Bridge unreachable: the login attempt has ended, so pairing
        // stops handling the cookie instead of lingering until expiry.
        await clearPairing();
        console.warn('[atc-login] bridge unreachable; pairing cleared', error);
    }
}

async function attemptDelivery() {
    const pairing = await readPairing();
    if (!pairing) {
        return;
    }
    try {
        const cookie = await chrome.cookies.get({
            url: COOKIE_URL,
            name: COOKIE_NAME,
        });
        if (cookie && typeof cookie.value === 'string' && cookie.value.length > 0) {
            await deliver(cookie.value, pairing);
        }
    } catch (error) {
        console.warn('[atc-login] cannot read cookies', error);
    }
}

// Fires when REVEL_SESSION appears or changes — this covers the case
// where the page was opened before the user finished logging in.
chrome.cookies.onChanged.addListener((changeInfo) => {
    const cookie = changeInfo && changeInfo.cookie;
    if (
        cookie &&
        cookie.name === COOKIE_NAME &&
        typeof cookie.domain === 'string' &&
        (cookie.domain === COOKIE_DOMAIN_SUFFIX ||
            cookie.domain.endsWith(`.${COOKIE_DOMAIN_SUFFIX}`))
    ) {
        attemptDelivery();
    }
});

// --- service pairings (persistent, storage.local) ------------------------

async function readServicePairings() {
    try {
        const stored = await chrome.storage.local.get(SERVICE_PAIRINGS_KEY);
        const pairings = stored[SERVICE_PAIRINGS_KEY];
        if (!Array.isArray(pairings)) {
            return [];
        }
        return pairings.filter(
            (p) =>
                p &&
                Number.isInteger(p.port) &&
                p.port >= 1 &&
                p.port <= 65535 &&
                typeof p.token === 'string' &&
                /^[0-9a-f]+$/i.test(p.token)
        );
    } catch (error) {
        console.warn('[atc-service] cannot read pairings', error);
        return [];
    }
}

async function storeServicePairing(port, token) {
    // One pairing per port: a fresh `atc` run rotates the service
    // token, and the newest pairing is the only valid generation —
    // keeping the stale one would let an old stateLoop/pollLoop
    // resurrect a dead credential.
    const pairings = (await readServicePairings()).filter(
        (p) => p.port !== port
    );
    pairings.push({ port, token });
    try {
        await chrome.storage.local.set({ [SERVICE_PAIRINGS_KEY]: pairings });
    } catch (error) {
        console.warn('[atc-service] cannot store pairing', error);
    }
}

async function removeServicePairing(port, token) {
    const pairings = await readServicePairings();
    const kept = pairings.filter(
        (p) => !(p.port === port && (token === undefined || p.token === token))
    );
    if (kept.length === pairings.length) {
        return;
    }
    try {
        await chrome.storage.local.set({ [SERVICE_PAIRINGS_KEY]: kept });
    } catch (error) {
        console.warn('[atc-service] cannot remove pairing', error);
    }
}

async function pollLoop(pairing) {
    if (activePolls.get(pairing.port) === pairing.token) {
        return;
    }
    activePolls.set(pairing.port, pairing.token);
    try {
        for (;;) {
            const current = await readServicePairings();
            if (!current.some((p) => p.port === pairing.port && p.token === pairing.token)) {
                return;
            }
            let job = null;
            try {
                const response = await fetch(
                    `http://127.0.0.1:${pairing.port}/auth/turnstile/poll?wait_ms=${POLL_WAIT_MS}`,
                    { headers: { Authorization: `Bearer ${pairing.token}` } }
                );
                if (response.status === 200) {
                    job = await response.json().catch(() => null);
                } else if (response.status === 401) {
                    // Bridge rotated its service token; this pairing is
                    // stale and can never succeed — drop it so a fresh
                    // `atc submit` re-pairs. Only this generation's
                    // credential is removed; a newer pairing for the
                    // same port survives.
                    await removeServicePairing(pairing.port, pairing.token);
                    return;
                } else if (response.status !== 204) {
                    await sleep(POLL_ERROR_BACKOFF_MS);
                    continue;
                }
            } catch {
                // Bridge down between commands: keep the pairing and retry.
                await sleep(POLL_ERROR_BACKOFF_MS);
                continue;
            }
            if (job && typeof job.id === 'string' && typeof job.sitekey === 'string') {
                await handleChallenge(pairing, job);
            }
        }
    } finally {
        if (activePolls.get(pairing.port) === pairing.token) {
            activePolls.delete(pairing.port);
        }
    }
}

function startServicePolling() {
    readServicePairings().then((pairings) => {
        for (const pairing of pairings) {
            pollLoop(pairing);
            stateLoop(pairing);
        }
    });
}

// --- run-state projection (#860) ----------------------------------------
//
// The SW is the ONLY fetcher of `GET /state`: one bounded poll per
// service pairing, results cached in `chrome.storage.local` so the
// last-known snapshot survives a service-worker restart. Content
// scripts and the popup pull snapshots through `atc-state-query`;
// state never triggers a broadcast to every tab, and a failed fetch
// keeps the previous snapshot marked unreachable — never live.

const STATE_POLL_MS = 3000;
const STATE_CACHE_KEY = 'atc.state.cache';
const STATE_ERROR_BACKOFF_MS = 5000;
// Bound on a single `/state` fetch — loopback should answer in ms,
// so a hung bridge thread must not stall the poll loop forever.
const STATE_FETCH_TIMEOUT_MS = 4000;
// Cached snapshots older than this are dropped at load: a bridge
// that has been gone for days must not resurrect as "last known".
const STATE_CACHE_MAX_AGE_MS = 7 * 24 * 60 * 60 * 1000;
// port -> pairing token of the running state loop (see activePolls).
const activeStatePolls = new Map();
// port -> { projectId, fetchedAt, dataAt, reachable, state }
//   fetchedAt: last poll *attempt* (success or failure)
//   dataAt:    last successful projection — the only timestamp
//              consumers may treat as "state as of"
const stateCache = new Map();

async function readStateCache() {
    try {
        const stored = await chrome.storage.local.get(STATE_CACHE_KEY);
        const entries = stored[STATE_CACHE_KEY];
        if (!entries || typeof entries !== 'object') {
            return {};
        }
        const out = {};
        const now = Date.now();
        for (const [port, entry] of Object.entries(entries)) {
            if (
                !entry ||
                typeof entry.projectId !== 'string' ||
                !Number.isFinite(entry.fetchedAt) ||
                now - entry.fetchedAt > STATE_CACHE_MAX_AGE_MS ||
                typeof entry.reachable !== 'boolean'
            ) {
                continue;
            }
            // A cached projection must belong to the project it is
            // filed under — a port recycled by a different workspace
            // must not inherit the old project's snapshot.
            const stateProject =
                entry.state && entry.state.project
                    ? entry.state.project.id
                    : null;
            if (stateProject !== null && stateProject !== entry.projectId) {
                continue;
            }
            // Legacy entries predate `dataAt`: reachable snapshots
            // were fetched at fetchedAt; unreachable ones have no
            // trustworthy data time.
            const dataAt = Number.isFinite(entry.dataAt)
                ? entry.dataAt
                : entry.reachable
                  ? entry.fetchedAt
                  : null;
            out[port] = { ...entry, dataAt };
        }
        return out;
    } catch (error) {
        console.warn('[atc-state] cannot read cache', error);
        return {};
    }
}

// Cache writes are serialized through this chain: every stateLoop
// reads-modifies-writes the same STATE_CACHE_KEY, and concurrent
// read→write pairs would otherwise let the later write resurrect a
// stale snapshot and drop a sibling port's entry.
let stateCacheWriteQueue = Promise.resolve();

function enqueueStateCacheWrite(work) {
    const run = stateCacheWriteQueue.then(work, work);
    stateCacheWriteQueue = run.catch(() => {});
    return run;
}

async function writeStateCache(port, entry) {
    try {
        await enqueueStateCacheWrite(async () => {
            const all = await readStateCache();
            if (entry) {
                all[port] = entry;
            } else {
                delete all[port];
            }
            await chrome.storage.local.set({ [STATE_CACHE_KEY]: all });
        });
    } catch (error) {
        console.warn('[atc-state] cannot write cache', error);
    }
}

// Evicts a port's snapshot everywhere — called when its pairing is
// gone so `atc-state-query` never serves a project nothing can
// reach anymore.
async function dropStateCache(port) {
    stateCache.delete(port);
    await writeStateCache(port, null);
}

async function loadStateCache() {
    const entries = await readStateCache();
    for (const [port, entry] of Object.entries(entries)) {
        // A persisted `reachable: true` describes the moment it was
        // written, not now — the bridge may have exited while the
        // service worker was dead. Restore last-known *data* but
        // mark it unreachable until the next successful /state.
        stateCache.set(Number(port), { ...entry, reachable: false });
    }
    // Snapshots whose pairing no longer exists are unreachable
    // forever — prune them instead of serving ghosts after a
    // service-worker restart.
    const pairings = await readServicePairings();
    const paired = new Set(pairings.map((p) => p.port));
    for (const port of [...stateCache.keys()]) {
        if (!paired.has(port)) {
            await dropStateCache(port);
        }
    }
}

function snapshotFor(reachable, state, projectId, dataAt) {
    return {
        projectId,
        fetchedAt: Date.now(),
        dataAt: dataAt ?? null,
        reachable,
        state: state || null,
    };
}

// Persist at most every STATE_PERSIST_MS, or immediately when
// reachability flips — storage.local must survive SW restarts but
// does not need a write per poll.
const STATE_PERSIST_MS = 30 * 1000;

async function persistState(port, entry, force, lastPersistAt) {
    if (!force && Date.now() - lastPersistAt < STATE_PERSIST_MS) {
        return lastPersistAt;
    }
    await writeStateCache(port, entry);
    return Date.now();
}

async function stateLoop(pairing) {
    if (activeStatePolls.get(pairing.port) === pairing.token) {
        return;
    }
    activeStatePolls.set(pairing.port, pairing.token);
    let lastPersistAt = 0;
    try {
        for (;;) {
            const current = await readServicePairings();
            if (
                !current.some(
                    (p) => p.port === pairing.port && p.token === pairing.token
                )
            ) {
                // Pairing rotated or was removed. If a *newer*
                // generation for this port exists, its own loop owns
                // the snapshot now — leave it alone; only evict when
                // nothing can reach the bridge anymore.
                if (!current.some((p) => p.port === pairing.port)) {
                    await dropStateCache(pairing.port);
                }
                return;
            }
            const previous = stateCache.get(pairing.port);
            let wait = STATE_POLL_MS;
            try {
                const response = await fetch(
                    `http://127.0.0.1:${pairing.port}/state`,
                    {
                        headers: {
                            Authorization: `Bearer ${pairing.token}`,
                        },
                        signal: AbortSignal.timeout(STATE_FETCH_TIMEOUT_MS),
                    }
                );
                if (response.status === 200) {
                    const state = await response.json().catch(() => null);
                    const projectId =
                        state && state.project ? state.project.id : null;
                    if (typeof projectId === 'string') {
                        const entry = snapshotFor(
                            true,
                            state,
                            projectId,
                            Date.now()
                        );
                        stateCache.set(pairing.port, entry);
                        lastPersistAt = await persistState(
                            pairing.port,
                            entry,
                            !previous || !previous.reachable,
                            lastPersistAt
                        );
                    } else if (previous) {
                        // Malformed projection: keep last-known data
                        // and its dataAt, mark unreachable.
                        const entry = {
                            ...previous,
                            reachable: false,
                            fetchedAt: Date.now(),
                        };
                        stateCache.set(pairing.port, entry);
                        lastPersistAt = await persistState(
                            pairing.port,
                            entry,
                            previous.reachable,
                            lastPersistAt
                        );
                    }
                } else if (response.status === 401) {
                    // Bridge rotated its service token; same handling
                    // as the Turnstile poll — drop only this
                    // generation's pairing and snapshot.
                    await removeServicePairing(pairing.port, pairing.token);
                    const stillPaired = (await readServicePairings()).some(
                        (p) => p.port === pairing.port
                    );
                    if (!stillPaired) {
                        await dropStateCache(pairing.port);
                    }
                    return;
                } else {
                    wait = STATE_ERROR_BACKOFF_MS;
                    if (previous && previous.reachable) {
                        const entry = {
                            ...previous,
                            reachable: false,
                            fetchedAt: Date.now(),
                        };
                        stateCache.set(pairing.port, entry);
                        lastPersistAt = await persistState(
                            pairing.port,
                            entry,
                            true,
                            lastPersistAt
                        );
                    }
                }
            } catch {
                // Bridge down between commands or fetch timed out:
                // keep last-known data (and its dataAt) marked
                // unreachable, and retry.
                wait = STATE_ERROR_BACKOFF_MS;
                if (previous && previous.reachable) {
                    const entry = {
                        ...previous,
                        reachable: false,
                        fetchedAt: Date.now(),
                    };
                    stateCache.set(pairing.port, entry);
                    lastPersistAt = await persistState(
                        pairing.port,
                        entry,
                        true,
                        lastPersistAt
                    );
                }
            }
            await sleep(wait);
        }
    } finally {
        if (activeStatePolls.get(pairing.port) === pairing.token) {
            activeStatePolls.delete(pairing.port);
        }
    }
}

// `atc-state-query` → latest snapshots, deduplicated by projectId
// (several pairings can front the same project; freshest wins).
// Optional `projectId` scopes the answer to one project. Never
// includes tokens, ports, or paths — only what /state itself
// already exposes plus reachability metadata.
function stateQuery(sendResponse, projectId) {
    const byProject = new Map();
    for (const entry of stateCache.values()) {
        if (!entry.projectId) continue;
        if (projectId && entry.projectId !== projectId) continue;
        const prev = byProject.get(entry.projectId);
        if (!prev || entry.fetchedAt > prev.fetchedAt) {
            byProject.set(entry.projectId, {
                projectId: entry.projectId,
                fetchedAt: entry.fetchedAt,
                dataAt: entry.dataAt ?? null,
                reachable: entry.reachable,
                state: entry.state,
            });
        }
    }
    sendResponse({ ok: true, projects: [...byProject.values()] });
}

async function atcoderTabId() {
    try {
        const tabs = await chrome.tabs.query({ url: 'https://atcoder.jp/*' });
        const active = tabs.find((tab) => tab.active);
        return (active || tabs[0] || {}).id;
    } catch {
        return undefined;
    }
}

// Both functions run in the page's main world via
// `chrome.scripting.executeScript`: content scripts live in an isolated
// world that cannot see `window.turnstile`, and page CSP blocks inline
// `<script>` injection, so the extension API is the only reliable
// injection path. `executeScript` does not await a returned promise, so
// the starter kicks off the mint and stores the outcome on
// `window.__atcTurnstileMints`; the reader collects it on a later call.
// Both functions must stay self-contained — they are serialized.
function pageStartTurnstileMint(sitekey, requestId) {
    window.__atcTurnstileMints = window.__atcTurnstileMints || {};
    const store = window.__atcTurnstileMints;
    if (store[requestId]) {
        return;
    }
    store[requestId] = { status: 'pending' };
    const finish = (payload) => {
        // First result wins: the 30s watchdog (or a late error
        // callback) must not overwrite a token that already landed.
        if (store[requestId].status === 'done') {
            return;
        }
        store[requestId] = Object.assign({ status: 'done' }, payload);
    };
    const containerId = 'atc-ts-' + requestId;
    const cleanup = () => {
        const container = document.getElementById(containerId);
        if (container) {
            container.remove();
        }
    };
    const render = () => {
        if (!document.body) {
            setTimeout(render, 50);
            return;
        }
        const container = document.createElement('div');
        container.id = containerId;
        container.style.cssText =
            'position:fixed;left:-10000px;top:0;width:300px;height:70px;';
        document.body.appendChild(container);
        try {
            window.turnstile.render(container, {
                sitekey: sitekey,
                callback: (token) => {
                    cleanup();
                    finish({ token: token });
                },
                'error-callback': () => {
                    cleanup();
                    finish({ error: 'turnstile challenge error' });
                },
                'timeout-callback': () => {
                    cleanup();
                    finish({ error: 'turnstile challenge timeout' });
                },
            });
        } catch (error) {
            cleanup();
            finish({ error: String(error) });
        }
    };
    if (window.turnstile) {
        render();
    } else {
        const api = document.createElement('script');
        api.src =
            'https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit';
        api.async = true;
        api.onload = () => {
            let tries = 0;
            const timer = setInterval(() => {
                tries += 1;
                if (window.turnstile) {
                    clearInterval(timer);
                    render();
                    return;
                }
                if (tries > 300) {
                    clearInterval(timer);
                    finish({ error: 'turnstile api load timeout' });
                }
            }, 50);
        };
        api.onerror = () => finish({ error: 'turnstile api failed to load' });
        (document.head || document.documentElement).appendChild(api);
    }
    setTimeout(() => {
        cleanup();
        finish({ error: 'turnstile mint timeout' });
    }, 30000);
}

function pageReadTurnstileMint(requestId) {
    const entry = (window.__atcTurnstileMints || {})[requestId];
    if (!entry || entry.status !== 'done') {
        return null;
    }
    delete window.__atcTurnstileMints[requestId];
    return { token: entry.token, error: entry.error };
}

async function executeInTab(tabId, func, args) {
    const results = await chrome.scripting.executeScript({
        target: { tabId: tabId },
        world: 'MAIN',
        func: func,
        args: args,
    });
    return results && results[0] ? results[0].result : null;
}

async function mintInTab(tabId, sitekey, requestId) {
    const deadline = Date.now() + 40000;
    let started = false;
    while (Date.now() < deadline) {
        try {
            if (!started) {
                await executeInTab(tabId, pageStartTurnstileMint, [sitekey, requestId]);
                started = true;
            }
            const result = await executeInTab(tabId, pageReadTurnstileMint, [requestId]);
            if (result && (result.token || result.error)) {
                return result;
            }
        } catch {
            // Tab still loading or not scriptable yet; retry.
        }
        await sleep(500);
    }
    return { error: 'no atcoder.jp tab could run the Turnstile challenge' };
}

async function handleChallenge(pairing, job) {
    broadcastStatus('challenging');
    let tabId = await atcoderTabId();
    if (tabId === undefined) {
        try {
            const created = await chrome.tabs.create({
                url: 'https://atcoder.jp/',
                active: false,
            });
            tabId = created.id;
        } catch {
            tabId = undefined;
        }
    }
    const minted =
        tabId === undefined
            ? { error: 'could not open an atcoder.jp tab for the challenge' }
            : await mintInTab(tabId, job.sitekey, job.id);
    const body = { id: job.id };
    if (minted.token) {
        body.token = minted.token;
    } else {
        body.error = minted.error || 'turnstile mint failed';
    }
    try {
        const response = await fetch(
            `http://127.0.0.1:${pairing.port}/auth/turnstile/result`,
            {
                method: 'POST',
                headers: {
                    'Content-Type': 'application/json',
                    Authorization: `Bearer ${pairing.token}`,
                },
                body: JSON.stringify(body),
            }
        );
        if (response.ok) {
            broadcastStatus(minted.token ? 'done' : 'error');
        } else {
            // Bridge rejected the result (job gone/expired): the
            // mint is over either way — never leave 'challenging'.
            broadcastStatus('error');
        }
    } catch (error) {
        console.warn('[atc-service] cannot deliver challenge result', error);
        // Bridge unreachable mid-challenge: the toast contract is
        // transient — report the terminal error state.
        broadcastStatus('error');
    }
}

// --- restricted read-only fetch proxy -----------------------------------
//
// Page-assist modules may need public data that the page's CSP
// connect-src would block (e.g. kenkoooo.com). This handler is not a
// generic proxy: it accepts GET requests to an explicit route table
// only, never forwards cookies or credentials, refuses redirects,
// bounds the response size, and only answers senders that are our
// content script running in the top frame of an atcoder.jp page.

const FETCH_PROXY_TIMEOUT_MS = 15000;
const FETCH_PROXY_MAX_BYTES = 32 * 1024 * 1024;

// Each route pins host + exact path shape + the only query keys the
// modules legitimately send. Anything else is rejected before fetch.
const FETCH_PROXY_ROUTES = [
    {
        host: 'kenkoooo.com',
        routes: [
            {
                path: /^\/atcoder\/resources\/(?:contests|problems|problem-models)\.json$/,
                params: [],
            },
            {
                path: /^\/atcoder\/atcoder-api\/v3\/user\/submission_count$/,
                params: ['user', 'from_second', 'to_second'],
            },
            {
                path: /^\/atcoder\/atcoder-api\/v3\/user\/submissions$/,
                params: ['user', 'from_second'],
            },
        ],
    },
    {
        host: 'data.ac-predictor.com',
        routes: [
            { path: /^\/contest-details\.json$/, params: [] },
            { path: /^\/aperfs\/[A-Za-z0-9_-]+\.json$/, params: [] },
        ],
    },
];

function atcoderTopFrameSender(sender) {
    return (
        sender &&
        sender.tab &&
        typeof sender.tab.id === 'number' &&
        sender.frameId === 0 &&
        typeof sender.url === 'string' &&
        sender.url.startsWith('https://atcoder.jp/')
    );
}

async function readBodyCapped(response) {
    if (!response.body) {
        const text = await response.text();
        if (text.length > FETCH_PROXY_MAX_BYTES) {
            throw new Error('response too large');
        }
        return text;
    }
    const reader = response.body.getReader();
    const chunks = [];
    let total = 0;
    for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        total += value.byteLength;
        if (total > FETCH_PROXY_MAX_BYTES) {
            await reader.cancel();
            throw new Error('response too large');
        }
        chunks.push(value);
    }
    const merged = new Uint8Array(total);
    let offset = 0;
    for (const chunk of chunks) {
        merged.set(chunk, offset);
        offset += chunk.byteLength;
    }
    return new TextDecoder().decode(merged);
}

function fetchProxy(message, sender, sendResponse) {
    if (!atcoderTopFrameSender(sender)) {
        sendResponse({ ok: false, error: 'sender not allowed' });
        return false;
    }
    let url;
    try {
        url = new URL(typeof message.url === 'string' ? message.url : '');
    } catch {
        sendResponse({ ok: false, error: 'invalid url' });
        return false;
    }
    if (url.protocol !== 'https:' || url.username || url.password) {
        sendResponse({ ok: false, error: 'url not allowed' });
        return false;
    }
    const host = FETCH_PROXY_ROUTES.find((r) => r.host === url.hostname);
    const route =
        host &&
        host.routes.find(
            (r) =>
                r.path.test(url.pathname) &&
                [...url.searchParams.keys()].every((k) => r.params.includes(k))
        );
    if (!route) {
        sendResponse({ ok: false, error: 'url not allowed' });
        return false;
    }
    const headers = {};
    if (message.headers && typeof message.headers === 'object') {
        for (const key of ['if-none-match', 'accept']) {
            const value = message.headers[key];
            if (typeof value === 'string') headers[key] = value;
        }
    }
    fetch(url.href, {
        method: 'GET',
        headers,
        credentials: 'omit',
        redirect: 'error',
        signal: AbortSignal.timeout(FETCH_PROXY_TIMEOUT_MS),
    })
        .then(async (res) => {
            const isRevalidate = res.status === 304;
            sendResponse({
                // ok = transport succeeded; callers interpret status
                // (304 revalidation is a success, not an HTTP error).
                ok: true,
                status: res.status,
                etag: res.headers.get('etag') || '',
                body:
                    res.ok || isRevalidate
                        ? await readBodyCapped(res)
                        : '',
            });
        })
        .catch((error) => sendResponse({ ok: false, error: String(error) }));
    return true;
}

// --- MAIN-world page modules ---------------------------------------------
//
// Catalog entries with `world: 'main'` need page globals (Vue
// instances, CreateJS, page jQuery) that isolated content scripts
// cannot see. modules.js reports the desired state; this worker
// injects main/<id>.js into the MAIN world and pushes config through
// atcMainConfigure. Module files are idempotent: they register
// window.__atcMainModules[id] once per document and react to
// onConfig({enabled, mode}) for later changes.

// Serialized into the page by chrome.scripting.executeScript — must
// stay self-contained (no closure references). Returns false when the
// live document URL falls outside the module's urlPrefixes so the
// caller can skip the module-file injection.
function atcMainConfigure(id, config, urlPrefixes) {
    const path = window.location ? window.location.pathname || '' : '';
    const allowed =
        !Array.isArray(urlPrefixes) ||
        urlPrefixes.length === 0 ||
        urlPrefixes.some(
            (prefix) => typeof prefix === 'string' && path.startsWith(prefix)
        );
    if (!allowed) {
        return false;
    }
    window.__atcMainConfig = window.__atcMainConfig || {};
    window.__atcMainConfig[id] = config;
    const modules = window.__atcMainModules || {};
    const mod = modules[id];
    if (mod && typeof mod.onConfig === 'function') {
        try {
            mod.onConfig(config);
        } catch (error) {
            console.warn('[atc-main:' + id + '] onConfig failed', error);
        }
    }
    return true;
}

// The only catalog entries allowed to run in the MAIN world, mapped
// to the exact file injected for each, plus the pathname prefixes
// each may run under. Kept in sync with catalog.js `world: 'main'`
// entries by contract test; never derive the file path or scope
// from the message id.
const MAIN_MODULE_FILES = {
    'perf-graph': 'main/perf-graph.js',
    'standings-analysis': 'main/standings-analysis.js',
};
const MAIN_MODULE_SCOPES = {
    'perf-graph': ['/users/'],
    'standings-analysis': ['/contests/'],
};
const MAIN_MODULE_IDS = new Set(Object.keys(MAIN_MODULE_FILES));

async function syncMainModule(sender, message) {
    const id = typeof message.id === 'string' ? message.id : '';
    const documentId =
        typeof sender.documentId === 'string' ? sender.documentId : '';
    if (
        !atcoderTopFrameSender(sender) ||
        !MAIN_MODULE_IDS.has(id) ||
        !documentId
    ) {
        return;
    }
    // The module's catalog urlPrefixes must cover the sender document;
    // the same check runs again inside the target document below.
    const prefixes = MAIN_MODULE_SCOPES[id] || [];
    let senderPath = '';
    try {
        senderPath = new URL(sender.url).pathname;
    } catch {
        return;
    }
    if (
        prefixes.length > 0 &&
        !prefixes.some((prefix) => senderPath.startsWith(prefix))
    ) {
        return;
    }
    const config = {
        enabled: message.enabled === true,
        mode: typeof message.mode === 'string' ? message.mode : undefined,
    };
    // Pin the target to the exact document that sent the message: a
    // same-tab or same-origin navigation invalidates the documentId
    // and the injection fails instead of landing in the new document.
    // InjectionTarget requires tabId; documentIds is an additional
    // constraint, not a substitute.
    const target = {
        tabId: sender.tab.id,
        documentIds: [documentId],
    };
    let scopeOk = false;
    try {
        const results = await chrome.scripting.executeScript({
            target,
            world: 'MAIN',
            func: atcMainConfigure,
            args: [id, config, prefixes],
        });
        scopeOk = !!(results && results[0] && results[0].result === true);
    } catch {
        // Document navigated away or cannot be scripted; the next
        // reconcile on the new document retries.
        return;
    }
    if (!config.enabled || !scopeOk) {
        return;
    }
    try {
        await chrome.scripting.executeScript({
            target,
            world: 'MAIN',
            files: [MAIN_MODULE_FILES[id]],
        });
    } catch (error) {
        console.warn(`[atc] main module inject failed: ${id}`, error);
    }
}

// --- atc-open-tabs -------------------------------------------------------
// The problem-nav module asks the worker to open the official task list.
// window.open() bursts are popup-blocked once the user gesture is
// spent on a fetch, so tabs are created here instead. Every URL must
// match the strict task-page shape for the sender's own contest;
// anything else is dropped.

const OPEN_TABS_MAX = 20;
const TASK_URL_RE =
    /^https:\/\/atcoder\.jp\/contests\/([A-Za-z0-9_-]+)\/tasks\/[A-Za-z0-9_-]+\/?$/;

// Tabs may only be opened for the contest the sender is actually on:
// derive the contest id from the sender document's own URL and drop
// every candidate that names a different contest.
function senderContestId(sender) {
    try {
        const m = /^\/contests\/([^/]+)/.exec(new URL(sender.url).pathname);
        return m ? m[1] : null;
    } catch {
        return null;
    }
}

async function openTaskTabs(message, sender, sendResponse) {
    if (!atcoderTopFrameSender(sender)) {
        sendResponse({ ok: false, error: 'sender not allowed', opened: 0 });
        return;
    }
    const contestId = senderContestId(sender);
    if (!contestId) {
        sendResponse({ ok: false, error: 'no contest context', opened: 0 });
        return;
    }
    const urls = Array.isArray(message.urls) ? message.urls : [];
    const valid = [];
    const seen = new Set();
    for (const url of urls) {
        if (typeof url !== 'string') continue;
        const m = TASK_URL_RE.exec(url);
        if (!m || m[1] !== contestId) continue;
        if (seen.has(url)) continue;
        seen.add(url);
        valid.push(url);
        if (valid.length >= OPEN_TABS_MAX) break;
    }
    let opened = 0;
    for (const url of valid) {
        try {
            await chrome.tabs.create({ url, active: false });
            opened += 1;
        } catch (error) {
            console.warn('[atc] open-task tab failed', url, error);
        }
    }
    sendResponse({ ok: true, opened, requested: valid.length });
}

// --- action popup state -------------------------------------------------
// The popup asks for a read-only snapshot: whether an AtCoder session
// cookie is visible to the browser (same check the badge uses) and
// whether any service pairing is stored. No tokens or ports leave the
// worker — only booleans.

async function popupState() {
    let cookieState = 'unknown';
    try {
        const cookies = await chrome.cookies.getAll({
            domain: COOKIE_DOMAIN_SUFFIX,
            name: COOKIE_NAME,
        });
        cookieState = cookies.length > 0 ? 'synced' : 'anonymous';
    } catch {
        cookieState = 'unknown';
    }
    const pairings = await readServicePairings();
    return { cookieState, servicePaired: pairings.length > 0 };
}

// --- messages ------------------------------------------------------------

chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
    if (!message || typeof message !== 'object') {
        return false;
    }
    if (message.type === 'atc-login-pairing') {
        const port = Number(message.port);
        const token = typeof message.token === 'string' ? message.token : '';
        if (
            Number.isInteger(port) &&
            port >= 1 &&
            port <= 65535 &&
            /^[0-9a-f]+$/i.test(token)
        ) {
            storePairing({
                port,
                token: token.toLowerCase(),
                expiresAt: Number(message.expiresAt),
            }).then(() => attemptDelivery());
        }
        sendResponse({ ok: true });
        return false;
    }
    if (message.type === 'atc-login-attempt') {
        attemptDelivery();
        sendResponse({ ok: true });
        return false;
    }
    if (message.type === 'atc-fetch') {
        return fetchProxy(message, _sender, sendResponse);
    }
    if (message.type === 'atc-main-module') {
        syncMainModule(_sender, message).catch((error) =>
            console.warn('[atc] main module sync failed', error)
        );
        sendResponse({ ok: true });
        return false;
    }
    if (message.type === 'atc-popup-state') {
        popupState()
            .then(sendResponse)
            .catch(() => sendResponse({ cookieState: 'unknown', servicePaired: false }));
        return true;
    }
    if (message.type === 'atc-open-tabs') {
        openTaskTabs(message, _sender, sendResponse);
        return true;
    }
    if (message.type === 'atc-service-pairing') {
        const port = Number(message.port);
        const token = typeof message.token === 'string' ? message.token : '';
        if (
            Number.isInteger(port) &&
            port >= 1 &&
            port <= 65535 &&
            /^[0-9a-f]+$/i.test(token)
        ) {
            // Always (re)start polling: the message itself just woke the
            // service worker, so an existing loop may have died with it.
            storeServicePairing(port, token.toLowerCase()).then(() => {
                startServicePolling();
                stateLoop({ port, token: token.toLowerCase() });
            });
        }
        sendResponse({ ok: true });
        return false;
    }
    if (message.type === 'atc-state-query') {
        const projectId =
            typeof message.projectId === 'string' ? message.projectId : null;
        stateQuery(sendResponse, projectId);
        return false;
    }
    return false;
});

if (chrome.alarms) {
    try {
        chrome.alarms.create(KEEPALIVE_ALARM, { periodInMinutes: 1 });
        chrome.alarms.onAlarm.addListener((alarm) => {
            if (alarm && alarm.name === KEEPALIVE_ALARM) {
                startServicePolling();
            }
        });
    } catch (error) {
        console.warn('[atc-service] cannot create keepalive alarm', error);
    }
}
chrome.runtime.onStartup?.addListener?.(startServicePolling);
chrome.runtime.onInstalled?.addListener?.(startServicePolling);
loadStateCache().then(startServicePolling);
