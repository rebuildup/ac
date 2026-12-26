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

// Login pairings are keyed by `trial` (the per-attempt import
// capability): concurrent `atc login` runs each mint their own
// trial, and one attempt's delivery must never consume or clear a
// sibling attempt's pairing. Stored as an array under one key.
const LOGIN_PAIRINGS_KEY = 'atc.login.pairings';
const LEGACY_LOGIN_PAIRING_KEY = 'atc.login.pairing';
const STATE_PAIRINGS_KEY = 'atc.state.pairings';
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

// Tabs currently showing an auth-operation badge override. The
// badge is a toolbar surface — it can never cover official UI —
// and each override carries a hard expiry so a dead service
// worker or lost terminal message cannot leave it stuck.
const AUTH_BADGE_MS = {
    challenging: 120 * 1000, // covers the 40 s mint deadline + slack
    done: 8 * 1000,
    error: 8 * 1000,
    connected: 8 * 1000,
};
const AUTH_BADGE_STYLE = {
    challenging: { text: '…', color: '#9a6700' },
    done: { text: '✓', color: '#1a7f37' },
    error: { text: '!', color: '#cf222e' },
    connected: { text: '✓', color: '#1a7f37' },
};
const authBadges = new Map(); // tabId -> {text, color, until}

async function badgeFor(tabId) {
    try {
        const op = authBadges.get(tabId);
        if (op && op.until > Date.now()) {
            await chrome.action.setBadgeText({ tabId, text: op.text });
            await chrome.action.setBadgeBackgroundColor({
                tabId,
                color: op.color,
            });
            return;
        }
        authBadges.delete(tabId);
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

// Scoped status signal: only the tab that is the counterpart of the
// auth operation sees the badge — never every AtCoder tab. Terminal
// states restore the cookie badge after a short delay; the expiry
// timestamp plus the restore alarm guarantee the override cannot
// outlive the operation even if this worker dies mid-flight.
function tabStatus(tabId, state) {
    const ms = AUTH_BADGE_MS[state];
    const style = AUTH_BADGE_STYLE[state];
    if (!Number.isInteger(tabId) || ms === undefined || !style) {
        return;
    }
    authBadges.set(tabId, { ...style, until: Date.now() + ms });
    badgeFor(tabId);
    const restore = () => badgeFor(tabId);
    setTimeout(restore, ms);
    // Alarm backup: survives a service-worker restart between the
    // override and its expiry.
    try {
        chrome.alarms.create(`atc-badge-${tabId}`, { when: Date.now() + ms });
    } catch {
        // Alarms unavailable (older runtime): the setTimeout above
        // and the next badgeFor trigger still bound the override.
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

// --- login pairing (per-trial, storage.session) -------------------------

function validLoginPairing(p) {
    return (
        p &&
        Number.isInteger(p.port) &&
        p.port >= 1 &&
        p.port <= 65535 &&
        typeof p.token === 'string' &&
        typeof p.trial === 'string' &&
        p.trial.length > 0 &&
        Number.isFinite(p.expiresAt) &&
        (p.expiresAt === 0 || p.expiresAt > Date.now())
    );
}

// Reads every live login pairing. Also folds in a pairing written
// by the pre-trial single-slot format so an in-flight login survives
// an extension reload mid-upgrade.
async function readLoginPairings() {
    try {
        const stored = await chrome.storage.session.get([
            LOGIN_PAIRINGS_KEY,
            LEGACY_LOGIN_PAIRING_KEY,
        ]);
        const list = Array.isArray(stored[LOGIN_PAIRINGS_KEY])
            ? [...stored[LOGIN_PAIRINGS_KEY]]
            : [];
        const legacy = stored[LEGACY_LOGIN_PAIRING_KEY];
        if (legacy && typeof legacy === 'object') {
            list.unshift(legacy);
        }
        return list.filter(validLoginPairing);
    } catch (error) {
        console.warn('[atc-login] cannot read pairing state', error);
        return [];
    }
}

async function storeLoginPairing(pairing) {
    await enqueuePairingWrite(async () => {
        const now = Date.now();
        const expiresAt = Number.isFinite(pairing.expiresAt)
            ? pairing.expiresAt === 0
                ? 0
                : Math.min(pairing.expiresAt, now + PAIRING_TTL_MS)
            : now + PAIRING_TTL_MS;
        const entry = {
            port: pairing.port,
            token: pairing.token,
            trial: pairing.trial,
            expiresAt,
            // The tab that drove this login attempt owns the
            // post-import badge — never "whichever tab messaged
            // last".
            tabId: Number.isInteger(pairing.tabId) ? pairing.tabId : null,
        };
        const stored = await chrome.storage.session.get([
            LOGIN_PAIRINGS_KEY,
            LEGACY_LOGIN_PAIRING_KEY,
        ]);
        const list = Array.isArray(stored[LOGIN_PAIRINGS_KEY])
            ? stored[LOGIN_PAIRINGS_KEY].filter(
                  (p) => !(p && p.trial === entry.trial)
              )
            : [];
        const legacy = stored[LEGACY_LOGIN_PAIRING_KEY];
        if (legacy && typeof legacy === 'object' && legacy.trial !== entry.trial) {
            list.unshift(legacy);
        }
        list.push(entry);
        try {
            await chrome.storage.session.set({
                [LOGIN_PAIRINGS_KEY]: list,
            });
            await chrome.storage.session.remove(LEGACY_LOGIN_PAIRING_KEY);
        } catch (error) {
            console.warn('[atc-login] cannot store pairing state', error);
        }
    });
}

// Removes exactly one trial's pairing — a completed or failed
// delivery must never clear a sibling login attempt.
async function removeLoginPairing(trial) {
    await enqueuePairingWrite(async () => {
        try {
            const stored = await chrome.storage.session.get(LOGIN_PAIRINGS_KEY);
            const list = Array.isArray(stored[LOGIN_PAIRINGS_KEY])
                ? stored[LOGIN_PAIRINGS_KEY]
                : [];
            const kept = list.filter((p) => !(p && p.trial === trial));
            if (kept.length === list.length) {
                return;
            }
            await chrome.storage.session.set({
                [LOGIN_PAIRINGS_KEY]: kept,
            });
        } catch (error) {
            console.warn('[atc-login] cannot clear pairing state', error);
        }
    });
}

// Trials with an import fetch in flight — prevents a second cookie
// event from double-delivering the same attempt within one worker
// lifetime.
const loginDeliveries = new Set();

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
                body: JSON.stringify({ session: cookie, trial: pairing.trial }),
            }
        );
        if (!response.ok) {
            console.warn(`[atc-login] bridge rejected request with HTTP ${response.status}`);
            return;
        }
        // The bridge accepted the session: this trial's pairing is
        // consumed and must not deliver again on later cookie
        // changes. Sibling trials keep their own pairings.
        await removeLoginPairing(pairing.trial);
        if (Number.isInteger(pairing.tabId)) {
            tabStatus(pairing.tabId, 'connected');
        }
        console.info('[atc-login] session accepted by atc');
    } catch (error) {
        // Bridge unreachable: this login attempt has ended, so its
        // pairing stops handling the cookie instead of lingering
        // until expiry.
        await removeLoginPairing(pairing.trial);
        console.warn('[atc-login] bridge unreachable; pairing cleared', error);
    }
}

// AtCoder issues `REVEL_SESSION` to anonymous visitors too, so a
// present cookie proves nothing: only a session that still
// authenticates against `/settings` may complete a login attempt.
// Delivering the anonymous value would consume the trial and make
// `atc login` fail its own credential verification.
async function sessionCookieAuthenticated() {
    try {
        const response = await fetch('https://atcoder.jp/settings', {
            credentials: 'include',
            redirect: 'follow',
        });
        if (!response.ok) {
            return false;
        }
        // Anonymous sessions are redirected to the login page.
        return new URL(response.url).pathname !== '/login';
    } catch {
        return false;
    }
}

async function attemptDelivery() {
    const pairings = await readLoginPairings();
    if (pairings.length === 0) {
        return;
    }
    let cookie = null;
    try {
        const found = await chrome.cookies.get({
            url: COOKIE_URL,
            name: COOKIE_NAME,
        });
        if (found && typeof found.value === 'string' && found.value.length > 0) {
            cookie = found.value;
        }
    } catch (error) {
        console.warn('[atc-login] cannot read cookies', error);
        return;
    }
    if (!cookie) {
        return;
    }
    if (!(await sessionCookieAuthenticated())) {
        console.info(
            '[atc-login] REVEL_SESSION present but not authenticated; waiting for sign-in'
        );
        return;
    }
    for (const pairing of pairings) {
        if (loginDeliveries.has(pairing.trial)) {
            continue;
        }
        loginDeliveries.add(pairing.trial);
        deliver(cookie, pairing).finally(() => {
            loginDeliveries.delete(pairing.trial);
        });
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

// Pairing stores are read-modify-write arrays: concurrent stores for
// *different* ports would otherwise each read the pre-write array
// and the later write would silently drop the earlier port's
// pairing. Serialize every pairing mutation through this chain —
// same contract as stateCacheWriteQueue below.
let pairingWriteQueue = Promise.resolve();

function enqueuePairingWrite(work) {
    const run = pairingWriteQueue.then(work, work);
    pairingWriteQueue = run.catch(() => {});
    return run;
}

async function storeServicePairing(port, token) {
    // One pairing per port: a fresh `atc` run rotates the service
    // token, and the newest pairing is the only valid generation —
    // keeping the stale one would let an old stateLoop/pollLoop
    // resurrect a dead credential.
    await enqueuePairingWrite(async () => {
        const pairings = (await readServicePairings()).filter(
            (p) => p.port !== port
        );
        pairings.push({ port, token });
        try {
            await chrome.storage.local.set({ [SERVICE_PAIRINGS_KEY]: pairings });
        } catch (error) {
            console.warn('[atc-service] cannot store pairing', error);
        }
    });
}

async function removeServicePairing(port, token) {
    await enqueuePairingWrite(async () => {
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
    });
}

// --- state pairings (persistent, storage.local) -------------------------
//
// The read-only `atc-state=<port>.<token>` credential: accepted by
// `GET /state` only. Kept in a separate store from the service
// pairings so the state-view permission can never reach `/auth/*`
// — the bridge enforces the same split server-side.

async function readStatePairings() {
    try {
        const stored = await chrome.storage.local.get(STATE_PAIRINGS_KEY);
        const pairings = stored[STATE_PAIRINGS_KEY];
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
        console.warn('[atc-state] cannot read pairings', error);
        return [];
    }
}

async function storeStatePairing(port, token) {
    // One pairing per port: a fresh `atc` run rotates the state
    // token together with the service token, and the newest pairing
    // is the only valid generation.
    await enqueuePairingWrite(async () => {
        const pairings = (await readStatePairings()).filter(
            (p) => p.port !== port
        );
        pairings.push({ port, token });
        try {
            await chrome.storage.local.set({ [STATE_PAIRINGS_KEY]: pairings });
        } catch (error) {
            console.warn('[atc-state] cannot store pairing', error);
        }
    });
}

async function removeStatePairing(port, token) {
    await enqueuePairingWrite(async () => {
        const pairings = await readStatePairings();
        const kept = pairings.filter(
            (p) => !(p.port === port && (token === undefined || p.token === token))
        );
        if (kept.length === pairings.length) {
            return;
        }
        try {
            await chrome.storage.local.set({ [STATE_PAIRINGS_KEY]: kept });
        } catch (error) {
            console.warn('[atc-state] cannot remove pairing', error);
        }
    });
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
        }
    });
    readStatePairings().then((pairings) => {
        for (const pairing of pairings) {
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

async function writeStateCache(port, entry, stillCurrent) {
    try {
        await enqueueStateCacheWrite(async () => {
            // Generation check *inside* the serialized section: a
            // rotated-out loop's queued write must not land after
            // the newer generation's snapshot — the pre-enqueue
            // check alone leaves a window across the queue wait.
            if (stillCurrent && !(await stillCurrent())) {
                return;
            }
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
    // Snapshots whose state pairing no longer exists are unreachable
    // forever — prune them instead of serving ghosts after a
    // service-worker restart.
    const pairings = await readStatePairings();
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

async function persistState(port, entry, force, lastPersistAt, stillCurrent) {
    if (!force && Date.now() - lastPersistAt < STATE_PERSIST_MS) {
        return lastPersistAt;
    }
    await writeStateCache(port, entry, stillCurrent);
    return Date.now();
}

// `true` while `pairing` is still the stored generation for its
// port. Checked at the top of every poll *and* again after each
// awaited fetch: a response that lands after the pairing rotated
// belongs to a dead credential and must never overwrite the newer
// generation's snapshot.
async function statePairingCurrent(pairing) {
    const current = await readStatePairings();
    return current.some(
        (p) => p.port === pairing.port && p.token === pairing.token
    );
}

// Schema/protocol/freshness gate for a `/state` body: only a
// version-1 projection whose project id and generation timestamp
// are sane may become the cached snapshot. `generated_at_ms` far in
// the future means a bogus or misbound responder — reject it like a
// malformed body rather than stamping it "reachable".
const STATE_CLOCK_SKEW_MS = 60 * 1000;
// Lower bound for `generated_at_ms`: the bridge computes the
// projection per request, so a legit timestamp is ~now. A responder
// replaying an old snapshot must not be stamped reachable — the
// upper-bound skew check alone let arbitrarily stale projections in.
const STATE_PROJECTION_MAX_AGE_MS = 5 * 60 * 1000;

function stateProjectionUsable(state) {
    if (!state || typeof state !== 'object') return false;
    if (state.version !== 1) return false;
    const project = state.project;
    if (!project || typeof project.id !== 'string' || project.id.length === 0) {
        return false;
    }
    const generated = state.generated_at_ms;
    const now = Date.now();
    if (
        !Number.isFinite(generated) ||
        generated > now + STATE_CLOCK_SKEW_MS ||
        generated < now - STATE_PROJECTION_MAX_AGE_MS
    ) {
        return false;
    }
    return true;
}

async function stateLoop(pairing) {
    if (activeStatePolls.get(pairing.port) === pairing.token) {
        return;
    }
    activeStatePolls.set(pairing.port, pairing.token);
    let lastPersistAt = 0;
    try {
        for (;;) {
            if (!(await statePairingCurrent(pairing))) {
                // Pairing rotated or was removed. If a *newer*
                // generation for this port exists, its own loop owns
                // the snapshot now — leave it alone; only evict when
                // nothing can reach the bridge anymore.
                const current = await readStatePairings();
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
                // Generation re-check after the awaited fetch:
                // a slow response from a rotated-out credential
                // must not overwrite the current snapshot — on
                // success *or* failure paths alike.
                if (!(await statePairingCurrent(pairing))) {
                    return;
                }
                if (response.status === 200) {
                    const state = await response.json().catch(() => null);
                    // Second generation check after the body parse:
                    // `response.json()` is another await during which
                    // the pairing can rotate.
                    if (!(await statePairingCurrent(pairing))) {
                        return;
                    }
                    const projectId =
                        state && state.project ? state.project.id : null;
                    if (stateProjectionUsable(state)) {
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
                            lastPersistAt,
                            () => statePairingCurrent(pairing)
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
                            lastPersistAt,
                            () => statePairingCurrent(pairing)
                        );
                    }
                } else if (response.status === 401) {
                    // Bridge rotated its state token; same handling
                    // as the Turnstile poll — drop only this
                    // generation's pairing and snapshot.
                    await removeStatePairing(pairing.port, pairing.token);
                    const stillPaired = (await readStatePairings()).some(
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
                            lastPersistAt,
                            () => statePairingCurrent(pairing)
                        );
                    }
                }
            } catch {
                // Bridge down between commands or fetch timed out:
                // keep last-known data (and its dataAt) marked
                // unreachable, and retry — unless this generation
                // was rotated out while the fetch was in flight.
                if (!(await statePairingCurrent(pairing))) {
                    return;
                }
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
                        lastPersistAt,
                        () => statePairingCurrent(pairing)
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

// Dedupes cached snapshots by projectId (several pairings can front
// the same project; freshest dataAt wins).
function dedupeStateProjects(projectId) {
    const byProject = new Map();
    for (const entry of stateCache.values()) {
        if (!entry.projectId) continue;
        if (projectId && entry.projectId !== projectId) continue;
        const prev = byProject.get(entry.projectId);
        // Dedupe by dataAt — the last *successful* projection time —
        // not fetchedAt (last attempt): an unreachable entry that
        // polled recently must not mask a slightly older but still
        // authoritative snapshot from another pairing.
        const stamp = entry.dataAt ?? entry.fetchedAt;
        const prevStamp = prev ? (prev.dataAt ?? prev.fetchedAt) : -1;
        if (!prev || stamp > prevStamp) {
            byProject.set(entry.projectId, {
                projectId: entry.projectId,
                fetchedAt: entry.fetchedAt,
                dataAt: entry.dataAt ?? null,
                reachable: entry.reachable,
                state: entry.state,
            });
        }
    }
    return byProject;
}

// `atc-state-query` from an extension page (popup/options) → latest
// snapshots, deduplicated by projectId. This is the ONLY caller that
// sees every paired project — it is the explicit project-selection
// surface. Never includes tokens, ports, or paths.
function stateQuery(sendResponse, projectId) {
    sendResponse({
        ok: true,
        projects: [...dedupeStateProjects(projectId).values()],
    });
}

// `atc-state-query` from a content script → scoped projection only.
// The scope is derived from the SENDER's tab URL (never from the
// message body, which a compromised content context could lie
// about): only problems inside the sender's own contest — and, on a
// task page, only that task — are returned, as per-problem entries
// carrying account/reachability/dataAt plus live activities. Other
// projects' unrelated work never leaves the service worker.
function scopedStateQuery(sendResponse, scope) {
    const entries = [];
    for (const p of dedupeStateProjects(null).values()) {
        const state = p.state;
        if (!state || typeof state !== 'object') continue;
        const account =
            state.project && typeof state.project.account === 'string'
                ? state.project.account
                : null;
        const problems = [];
        const results = Array.isArray(state.results) ? state.results : [];
        for (const r of results) {
            if (!r || r.contest !== scope.contest) continue;
            if (scope.task && r.task !== scope.task) continue;
            problems.push(r);
        }
        const taskKey = scope.task ? `${scope.contest}/${scope.task}` : null;
        const activities = (Array.isArray(state.activities) ? state.activities : [])
            .filter(
                (a) =>
                    a &&
                    typeof a.problem === 'string' &&
                    a.problem.startsWith(`${scope.contest}/`) &&
                    (!taskKey || a.problem === taskKey)
            );
        if (problems.length === 0 && activities.length === 0) continue;
        entries.push({
            projectId: p.projectId,
            account,
            reachable: p.reachable,
            dataAt: p.dataAt ?? null,
            problems,
            activities,
        });
    }
    sendResponse({ ok: true, scope, entries });
}

// Extracts the contest/task scope a sender is allowed to see, from
// its own URL. Returns null for non-AtCoder or non-contest pages.
function senderScope(senderUrl) {
    let u;
    try {
        u = new URL(senderUrl);
    } catch {
        return null;
    }
    if (u.origin !== 'https://atcoder.jp') {
        return null;
    }
    const cm = /^\/contests\/([^/]+)/.exec(u.pathname);
    if (!cm) {
        return null;
    }
    const tm = /^\/contests\/[^/]+\/tasks\/([^/?#]+)/.exec(u.pathname);
    return { contest: cm[1], task: tm ? tm[1] : null };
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
    // The badge marks only the tab that actually runs the challenge —
    // the counterpart of this auth attempt — never every AtCoder tab.
    if (tabId !== undefined) {
        tabStatus(tabId, 'challenging');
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
            tabStatus(tabId, minted.token ? 'done' : 'error');
        } else {
            // Bridge rejected the result (job gone/expired): the
            // mint is over either way — never leave 'challenging'.
            tabStatus(tabId, 'error');
        }
    } catch (error) {
        console.warn('[atc-service] cannot deliver challenge result', error);
        // Bridge unreachable mid-challenge: the status contract is
        // transient — report the terminal error state.
        tabStatus(tabId, 'error');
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
        const trial = typeof message.trial === 'string' ? message.trial.toLowerCase() : '';
        // `trial` is the per-attempt import capability minted by the
        // bridge: without it `/auth/import` is rejected, so a pairing
        // missing one is useless and must not be stored. `tabId` is
        // the sender's tab — the post-import badge lands there, not
        // on whichever tab messaged last.
        if (
            Number.isInteger(port) &&
            port >= 1 &&
            port <= 65535 &&
            /^[0-9a-f]+$/i.test(token) &&
            /^[0-9a-f]+$/i.test(trial)
        ) {
            storeLoginPairing({
                port,
                token: token.toLowerCase(),
                trial,
                expiresAt: Number(message.expiresAt),
                tabId:
                    _sender && _sender.tab && Number.isInteger(_sender.tab.id)
                        ? _sender.tab.id
                        : null,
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
            });
        }
        sendResponse({ ok: true });
        return false;
    }
    if (message.type === 'atc-state-pairing') {
        const port = Number(message.port);
        const token = typeof message.token === 'string' ? message.token : '';
        if (
            Number.isInteger(port) &&
            port >= 1 &&
            port <= 65535 &&
            /^[0-9a-f]+$/i.test(token)
        ) {
            // Read-only credential: arms the `/state` poll loop only.
            // It is stored separately from the service pairing so it
            // can never be presented to `/auth/*`.
            storeStatePairing(port, token.toLowerCase()).then(() => {
                stateLoop({ port, token: token.toLowerCase() });
            });
        }
        sendResponse({ ok: true });
        return false;
    }
    if (message.type === 'atc-state-query') {
        const senderUrl =
            (_sender && (_sender.url || (_sender.tab && _sender.tab.url))) ||
            '';
        // This message may be the event that woke a cold worker:
        // stateCache is empty until loadStateCache() resolves, so
        // answering synchronously would drop the persisted
        // last-known snapshot entirely. Wait for the restore — the
        // channel stays open via the `true` return.
        const answer = () => {
            try {
                if (senderUrl.startsWith('chrome-extension://')) {
                    // Extension pages (popup/options) are the explicit
                    // all-projects selection surface.
                    const projectId =
                        typeof message.projectId === 'string'
                            ? message.projectId
                            : null;
                    stateQuery(sendResponse, projectId);
                } else {
                    const scope = senderScope(senderUrl);
                    if (!scope) {
                        // Non-contest AtCoder pages (or non-AtCoder
                        // senders) get an empty scope — never the full
                        // projection.
                        sendResponse({ ok: true, scope: null, entries: [] });
                    } else {
                        scopedStateQuery(sendResponse, scope);
                    }
                }
            } catch {
                sendResponse({ ok: false });
            }
        };
        stateCacheReady.then(answer, answer);
        return true;
    }
    return false;
});

if (chrome.alarms) {
    try {
        chrome.alarms.create(KEEPALIVE_ALARM, { periodInMinutes: 1 });
        chrome.alarms.onAlarm.addListener((alarm) => {
            if (alarm && alarm.name === KEEPALIVE_ALARM) {
                startServicePolling();
                return;
            }
            // Auth-badge restore backup: `atc-badge-<tabId>` fires
            // even if the worker died before its setTimeout ran.
            const m = alarm && /^atc-badge-(\d+)$/.exec(alarm.name || '');
            if (m) {
                badgeFor(Number(m[1]));
            }
        });
    } catch (error) {
        console.warn('[atc-service] cannot create keepalive alarm', error);
    }
}
chrome.runtime.onStartup?.addListener?.(startServicePolling);
chrome.runtime.onInstalled?.addListener?.(startServicePolling);
// Restoring the persisted snapshot is async; `atc-state-query`
// awaits this before reading stateCache so a message that woke the
// worker cannot observe the pre-restore empty map.
const stateCacheReady = loadStateCache();
stateCacheReady.then(startServicePolling);
