// ac AtCoder session bridge — first-party companion extension.
//
// Scope contract (ADR-0018): this extension reads exactly one cookie,
// `REVEL_SESSION` on `https://atcoder.jp/`, and POSTs it — together with
// the one-time pairing token delivered through the page URL fragment —
// to the short-lived `ac login` loopback bridge. It never reads other
// cookies, other origins, or storage outside `chrome.storage.session`.
//
// Pairing lifetime is bound to the bridge, not to a fixed receipt TTL:
// the CLI stamps an absolute `expiresAt` derived from the bridge
// deadline, and the first unreachable-bridge response revokes pairing
// immediately, so cancel/timeout/failure cannot leave secret handling
// alive. `PAIRING_TTL_MS` remains only as a cap for transports that do
// not send an expiry.

'use strict';

const PAIRING_KEY = 'ac.login.pairing';
const COOKIE_URL = 'https://atcoder.jp/';
const COOKIE_NAME = 'REVEL_SESSION';
const COOKIE_DOMAIN_SUFFIX = 'atcoder.jp';
// Cap on pairing lifetime measured from receipt. The CLI-issued
// `expiresAt` (bridge deadline + grace) is always tighter; this bound
// only applies when a transport sends no expiry at all.
const PAIRING_TTL_MS = 15 * 60 * 1000;

const sentCookies = new Set();

async function readPairing() {
    try {
        const stored = await chrome.storage.session.get(PAIRING_KEY);
        const pairing = stored[PAIRING_KEY];
        if (
            pairing &&
            Number.isInteger(pairing.port) &&
            typeof pairing.token === 'string' &&
            Number.isFinite(pairing.expiresAt)
        ) {
            if (pairing.expiresAt > Date.now()) {
                return pairing;
            }
            await clearPairing();
        }
    } catch (error) {
        console.warn('[ac-login] cannot read pairing state', error);
    }
    return null;
}

async function storePairing(pairing) {
    try {
        const now = Date.now();
        // A finite CLI-issued expiry wins (capped at the receipt TTL);
        // transports without one fall back to the bounded receipt TTL.
        const expiresAt = Number.isFinite(pairing.expiresAt)
            ? Math.min(pairing.expiresAt, now + PAIRING_TTL_MS)
            : now + PAIRING_TTL_MS;
        await chrome.storage.session.set({
            [PAIRING_KEY]: {
                port: pairing.port,
                token: pairing.token,
                expiresAt,
            },
        });
    } catch (error) {
        console.warn('[ac-login] cannot store pairing state', error);
    }
}

async function clearPairing() {
    try {
        await chrome.storage.session.remove(PAIRING_KEY);
    } catch (error) {
        console.warn('[ac-login] cannot clear pairing state', error);
    }
}

async function deliver(cookie, pairing) {
    if (sentCookies.has(cookie)) {
        return;
    }
    sentCookies.add(cookie);
    try {
        const response = await fetch(
            `http://127.0.0.1:${pairing.port}/auth/import`,
            {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ token: pairing.token, cookie }),
            }
        );
        if (!response.ok) {
            console.warn(`[ac-login] bridge rejected request with HTTP ${response.status}`);
            return;
        }
        const report = await response.json().catch(() => null);
        if (report && report.accepted === false) {
            // Rejected candidate (e.g. still anonymous) or a duplicate of
            // an earlier attempt: keep pairing so a later cookie change
            // can still deliver the verified session.
            return;
        }
        await clearPairing();
        console.info('[ac-login] session accepted by ac');
    } catch (error) {
        // A rejected fetch means the loopback bridge is unreachable:
        // the login attempt has ended (success elsewhere, cancel,
        // timeout, or failure), so pairing must stop handling the
        // cookie on later changes instead of waiting out its expiry.
        await clearPairing();
        console.warn('[ac-login] bridge unreachable; pairing cleared', error);
    }
}

// Reports to the bridge that this extension stored the pairing and
// can reach it. Carries the pairing token only — never cookie
// material — so `ac login` can distinguish "extension installed" from
// "still waiting for setup". Unreachable or rejected hellos revoke
// pairing under the same contract as cookie delivery.
async function announceHello(pairing) {
    try {
        const response = await fetch(
            `http://127.0.0.1:${pairing.port}/auth/hello`,
            {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ token: pairing.token }),
            }
        );
        if (!response.ok) {
            console.warn(`[ac-login] bridge rejected hello with HTTP ${response.status}`);
            await clearPairing();
        }
    } catch (error) {
        await clearPairing();
        console.warn('[ac-login] bridge unreachable during hello; pairing cleared', error);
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
        console.warn('[ac-login] cannot read cookies', error);
    }
}

chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
    if (!message || typeof message !== 'object') {
        return false;
    }
    if (message.type === 'ac-login-pairing') {
        const port = Number(message.port);
        const token = typeof message.token === 'string' ? message.token : '';
        if (Number.isInteger(port) && port >= 1 && port <= 65535 && /^[0-9a-f]+$/i.test(token)) {
            storePairing({
                port,
                token: token.toLowerCase(),
                expiresAt: Number(message.expiresAt),
            }).then(async () => {
                const stored = await readPairing();
                if (stored) {
                    // Awaited so a dead bridge revokes pairing before
                    // the cookie is ever read.
                    await announceHello(stored);
                }
                attemptDelivery();
            });
        }
        sendResponse({ ok: true });
        return false;
    }
    if (message.type === 'ac-login-attempt') {
        attemptDelivery();
        sendResponse({ ok: true });
        return false;
    }
    return false;
});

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

// --- Turnstile service channel (issue #494) --------------------------
//
// Separate from the one-time login pairing: service pairings persist in
// `chrome.storage.local` and authorize Turnstile token requests only —
// they can never deliver cookie material. Each pairing long-polls the
// project daemon's `/auth/turnstile/poll`; a pending submit request is
// minted inside an atcoder.jp tab by the content script and returned via
// `/auth/turnstile/result`.

const SERVICE_PAIRINGS_KEY = 'ac.service.pairings';
const POLL_WAIT_MS = 20000;
const POLL_ERROR_BACKOFF_MS = 5000;
const KEEPALIVE_ALARM = 'ac-service-keepalive';
const activePolls = new Set();

function sleep(ms) {
    return new Promise((resolve) => setTimeout(resolve, ms));
}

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
        console.warn('[ac-service] cannot read pairings', error);
        return [];
    }
}

async function storeServicePairing(port, token) {
    const pairings = await readServicePairings();
    if (pairings.some((p) => p.port === port && p.token === token)) {
        return;
    }
    pairings.push({ port, token });
    try {
        await chrome.storage.local.set({ [SERVICE_PAIRINGS_KEY]: pairings });
    } catch (error) {
        console.warn('[ac-service] cannot store pairing', error);
        return;
    }
    startServicePolling();
}

async function removeServicePairing(port) {
    const pairings = await readServicePairings();
    const kept = pairings.filter((p) => p.port !== port);
    if (kept.length === pairings.length) {
        return;
    }
    try {
        await chrome.storage.local.set({ [SERVICE_PAIRINGS_KEY]: kept });
    } catch (error) {
        console.warn('[ac-service] cannot remove pairing', error);
    }
}

async function pollLoop(pairing) {
    if (activePolls.has(pairing.port)) {
        return;
    }
    activePolls.add(pairing.port);
    try {
        for (;;) {
            const current = await readServicePairings();
            if (!current.some((p) => p.port === pairing.port && p.token === pairing.token)) {
                return;
            }
            let job = null;
            try {
                const response = await fetch(
                    `http://127.0.0.1:${pairing.port}/auth/turnstile/poll?wait_ms=${POLL_WAIT_MS}&token=${pairing.token}`
                );
                if (response.status === 200) {
                    job = await response.json().catch(() => null);
                } else if (response.status === 403) {
                    // The daemon rotated its service token; this pairing
                    // is stale and can never succeed — drop it so a fresh
                    // `ac submit` re-pairs.
                    await removeServicePairing(pairing.port);
                    return;
                } else if (response.status !== 204) {
                    await sleep(POLL_ERROR_BACKOFF_MS);
                    continue;
                }
            } catch {
                // Daemon down or restarting: keep the pairing and retry.
                await sleep(POLL_ERROR_BACKOFF_MS);
                continue;
            }
            if (job && Number.isInteger(job.request_id) && typeof job.sitekey === 'string') {
                await handleChallenge(pairing, job);
            }
        }
    } finally {
        activePolls.delete(pairing.port);
    }
}

function startServicePolling() {
    readServicePairings().then((pairings) => {
        for (const pairing of pairings) {
            pollLoop(pairing);
        }
    });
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
// `window.__acTurnstileMints`; the reader collects it on a later call.
// Both functions must stay self-contained — they are serialized.
function pageStartTurnstileMint(sitekey, requestId) {
    window.__acTurnstileMints = window.__acTurnstileMints || {};
    const store = window.__acTurnstileMints;
    if (store[requestId]) {
        return;
    }
    store[requestId] = { status: 'pending' };
    const finish = (payload) => {
        store[requestId] = Object.assign({ status: 'done' }, payload);
    };
    const containerId = 'ac-ts-' + requestId;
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
    const entry = (window.__acTurnstileMints || {})[requestId];
    if (!entry || entry.status !== 'done') {
        return null;
    }
    delete window.__acTurnstileMints[requestId];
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
    const minted =
        tabId === undefined
            ? { error: 'could not open an atcoder.jp tab for the challenge' }
            : await mintInTab(tabId, job.sitekey, job.request_id);
    const body = {
        token: pairing.token,
        request_id: job.request_id,
    };
    if (minted.token) {
        body.turnstile_token = minted.token;
    } else {
        body.error = minted.error || 'turnstile mint failed';
    }
    try {
        await fetch(`http://127.0.0.1:${pairing.port}/auth/turnstile/result`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(body),
        });
    } catch (error) {
        console.warn('[ac-service] cannot deliver challenge result', error);
    }
}

chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
    if (message && message.type === 'ac-service-pairing') {
        const port = Number(message.port);
        const token = typeof message.token === 'string' ? message.token : '';
        if (
            Number.isInteger(port) &&
            port >= 1 &&
            port <= 65535 &&
            /^[0-9a-f]+$/i.test(token)
        ) {
            storeServicePairing(port, token.toLowerCase());
        }
        sendResponse({ ok: true });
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
        console.warn('[ac-service] cannot create keepalive alarm', error);
    }
}
chrome.runtime.onStartup?.addListener?.(startServicePolling);
chrome.runtime.onInstalled?.addListener?.(startServicePolling);
startServicePolling();
