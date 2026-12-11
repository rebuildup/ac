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
