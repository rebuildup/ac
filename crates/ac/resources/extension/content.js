// ac AtCoder session bridge — content script.
//
// Runs on atcoder.jp only. It relays the one-time
// `ac-login=<port>.<token>.<expiresAtMs>` URL fragment to the extension
// background worker and asks it to attempt delivery, and captures the
// persistent `ac-service=<port>.<token>` pairing fragment for the
// daemon's Turnstile bridge (issue #494). Turnstile tokens are minted
// by the background worker via `chrome.scripting` in the page's main
// world — content scripts cannot see `window.turnstile` and page CSP
// blocks inline script injection. This script never touches cookies;
// HttpOnly `REVEL_SESSION` stays inside `chrome.cookies` in the
// background worker.

'use strict';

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

function parseServicePairing(hash) {
    const match = /(?:^|[#&])ac-service=(\d+)\.([0-9a-f]+)/i.exec(hash || '');
    if (!match) {
        return null;
    }
    const port = Number.parseInt(match[1], 10);
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
        return null;
    }
    return { port, token: match[2].toLowerCase() };
}

function capturePairing() {
    const hash = window.location.hash;
    const pairing = parsePairing(hash);
    if (pairing) {
        chrome.runtime.sendMessage({
            type: 'ac-login-pairing',
            port: pairing.port,
            token: pairing.token,
            expiresAt: pairing.expiresAt,
        });
    }
    const service = parseServicePairing(hash);
    if (service) {
        chrome.runtime.sendMessage({
            type: 'ac-service-pairing',
            port: service.port,
            token: service.token,
        });
    }
    chrome.runtime.sendMessage({ type: 'ac-login-attempt' });
}

capturePairing();
window.addEventListener('hashchange', capturePairing);
window.addEventListener('load', capturePairing);
