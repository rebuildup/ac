// ac AtCoder session bridge — first-party companion extension.
//
// Scope contract (ADR-0018): this extension reads exactly one cookie,
// `REVEL_SESSION` on `https://atcoder.jp/`, and POSTs it — together with
// the one-time pairing token delivered through the page URL fragment —
// to the short-lived `ac login` loopback bridge. It never reads other
// cookies, other origins, or storage outside `chrome.storage.session`,
// and pairing state expires so a stale fragment cannot keep handling
// secrets after the login attempt ends.

'use strict';

const PAIRING_KEY = 'ac.login.pairing';
const COOKIE_URL = 'https://atcoder.jp/';
const COOKIE_NAME = 'REVEL_SESSION';
const COOKIE_DOMAIN_SUFFIX = 'atcoder.jp';
// The CLI bridge waits at most 10 minutes; keep pairing state slightly
// longer so a just-accepted handoff is never cut short, but bound it so
// an abandoned `ac login` cannot retain a usable token indefinitely.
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
        await chrome.storage.session.set({
            [PAIRING_KEY]: {
                port: pairing.port,
                token: pairing.token,
                expiresAt: Date.now() + PAIRING_TTL_MS,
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
        // The bridge may already have exited after accepting the session
        // in another delivery path; the TTL still bounds stale state.
        console.warn('[ac-login] bridge request failed', error);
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
            storePairing({ port, token: token.toLowerCase() }).then(() => {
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
