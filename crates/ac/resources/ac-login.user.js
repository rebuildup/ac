// ==UserScript==
// @name         ac AtCoder session bridge
// @namespace    https://github.com/rebuildup/ac
// @version      0.1.0
// @description  Sends only REVEL_SESSION to a short-lived local ac login bridge.
// @match        https://atcoder.jp/*
// @noframes
// @run-at       document-start
// @grant        GM_cookie
// @grant        GM_xmlhttpRequest
// @grant        GM_getValue
// @grant        GM_setValue
// @grant        GM_deleteValue
// @connect      127.0.0.1
// ==/UserScript==

(() => {
    'use strict';

    const PAIRING_KEY = 'ac.login.pairing';
    const COOKIE_URL = 'https://atcoder.jp/';
    const COOKIE_NAME = 'REVEL_SESSION';
    // Cap on pairing lifetime measured from receipt. The CLI-issued
    // `expiresAt` (bridge deadline + grace) is always tighter; this
    // bound only applies when no expiry is delivered at all.
    const PAIRING_TTL_MS = 15 * 60 * 1000;
    const sentCookies = new Set();

    function parsePairing(hash) {
        const match = /(?:^|[#&])ac-login=(\d+)\.([0-9a-f]+)(?:\.(\d+))?/i.exec(hash || '');
        if (!match) {
            return null;
        }
        const port = Number.parseInt(match[1], 10);
        if (!Number.isInteger(port) || port < 1 || port > 65535) {
            return null;
        }
        const expiresAt = match[3] === undefined ? NaN : Number.parseInt(match[3], 10);
        return { port, token: match[2].toLowerCase(), expiresAt };
    }

    function readPairing() {
        try {
            const value = GM_getValue(PAIRING_KEY, null);
            if (
                value &&
                Number.isInteger(value.port) &&
                typeof value.token === 'string' &&
                Number.isFinite(value.expiresAt)
            ) {
                if (value.expiresAt > Date.now()) {
                    return value;
                }
                clearPairing();
            }
        } catch (error) {
            console.warn('[ac-login] cannot read pairing state', error);
        }
        return null;
    }

    function storePairing(pairing) {
        try {
            const now = Date.now();
            const expiresAt = Number.isFinite(pairing.expiresAt)
                ? Math.min(pairing.expiresAt, now + PAIRING_TTL_MS)
                : now + PAIRING_TTL_MS;
            GM_setValue(PAIRING_KEY, {
                port: pairing.port,
                token: pairing.token,
                expiresAt,
            });
        } catch (error) {
            console.warn('[ac-login] cannot store pairing state', error);
        }
    }

    function clearPairing() {
        try {
            GM_deleteValue(PAIRING_KEY);
        } catch (error) {
            console.warn('[ac-login] cannot clear pairing state', error);
        }
    }

    function importCookie(cookie, pairing) {
        GM_xmlhttpRequest({
            method: 'POST',
            url: `http://127.0.0.1:${pairing.port}/auth/import`,
            headers: {
                'Content-Type': 'application/json',
            },
            data: JSON.stringify({ token: pairing.token, cookie }),
            timeout: 10000,
            onload(response) {
                if (response.status !== 200) {
                    console.warn(`[ac-login] bridge rejected request with HTTP ${response.status}`);
                    return;
                }
                let report = null;
                try {
                    report = JSON.parse(response.responseText || '{}');
                } catch {
                    report = null;
                }
                if (report && report.accepted === false) {
                    return;
                }
                clearPairing();
                console.info('[ac-login] session accepted by ac');
            },
            onerror() {
                // The bridge is unreachable, so the login attempt has
                // ended; stop handling the cookie on later changes.
                clearPairing();
                console.warn('[ac-login] bridge unreachable; pairing cleared');
            },
            ontimeout() {
                // No response within the request budget: treat the
                // attempt as over rather than keep a usable pairing.
                clearPairing();
                console.warn('[ac-login] bridge request timed out; pairing cleared');
            },
        });
    }

    function attemptImport() {
        const pairing = readPairing();
        if (!pairing) {
            return;
        }
        GM_cookie.list({ url: COOKIE_URL }, (cookies, error) => {
            if (error) {
                console.warn('[ac-login] cannot read cookies', error);
                return;
            }
            const cookie = (cookies || []).find((entry) => entry.name === COOKIE_NAME)?.value;
            if (!cookie) {
                return;
            }
            if (sentCookies.has(cookie)) {
                return;
            }
            sentCookies.add(cookie);
            importCookie(cookie, pairing);
        });
    }

    function capturePairing() {
        const pairing = parsePairing(window.location.hash);
        if (pairing) {
            storePairing(pairing);
        }
        attemptImport();
    }

    capturePairing();
    window.addEventListener('hashchange', capturePairing);
    window.addEventListener('load', attemptImport);
})();
