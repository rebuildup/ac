// atc bridge content script (runs on https://atcoder.jp/*).
//
// Relays URL fragments to the service worker, which owns cookies,
// bridge fetches, and Turnstile minting:
//
//  - `atc-login=<port>.<token>.<expiresAtMs>`  one-time session pairing
//  - `atc-trial=<hex>`                         per-attempt import capability
//  - `atc-service=<port>.<token>`             persistent Turnstile pairing
//  - `atc-state=<port>.<token>`               read-only `/state` pairing
//  - `atc-turnstile=<port>.<token>`            wake-up ping for `atc submit`
//
// Page feedback is deliberately absent: no status element is
// rendered at all. Auth-operation progress is shown on the tab
// badge (a toolbar surface that can never cover official UI) and
// persistent state lives in the action popup. Official clock, nav,
// forms, and layout are never touched.

'use strict';

function send(message) {
    try {
        chrome.runtime.sendMessage(message, () => void chrome.runtime.lastError);
    } catch {
        // Extension context invalidated (reload/update): ignore.
    }
}

function parseFragment(hash, name) {
    const match = new RegExp(`(?:^|[#&])${name}=(\\d+)\\.([0-9a-f]+)(?:\\.(\\d+))?`, 'i').exec(
        hash || ''
    );
    if (!match) return null;
    const port = Number.parseInt(match[1], 10);
    if (!Number.isInteger(port) || port < 1 || port > 65535) return null;
    const expiresAt = match[3] === undefined ? NaN : Number.parseInt(match[3], 10);
    return { port, token: match[2].toLowerCase(), expiresAt };
}

// Bare `name=<value>` fragment (no port.token shape) — used for the
// per-attempt login trial id.
function parseBareFragment(hash, name) {
    const match = new RegExp(`(?:^|[#&])${name}=([0-9a-z]+)`, 'i').exec(hash || '');
    return match ? match[1].toLowerCase() : null;
}

function captureFragments() {
    const hash = window.location.hash || '';
    const login = parseFragment(hash, 'atc-login');
    if (login) {
        send({
            type: 'atc-login-pairing',
            port: login.port,
            token: login.token,
            expiresAt: login.expiresAt,
            trial: parseBareFragment(hash, 'atc-trial'),
        });
        send({ type: 'atc-login-attempt' });
    }
    const service = parseFragment(hash, 'atc-service') || parseFragment(hash, 'atc-turnstile');
    if (service) {
        // Also serves as the Service Worker wake-up: any runtime message
        // revives it, and storing the pairing (re)starts its poll loop.
        send({ type: 'atc-service-pairing', port: service.port, token: service.token });
    }
    const state = parseFragment(hash, 'atc-state');
    if (state) {
        send({ type: 'atc-state-pairing', port: state.port, token: state.token });
    }
}

captureFragments();
window.addEventListener('hashchange', captureFragments);
window.addEventListener('load', captureFragments);

// Page-assist modules (catalog.js / settings.js / modules.js) boot
// independently of the bridge pairing flow: they work without login,
// without the bridge running, and without a contest workspace.
if (globalThis.atcModules && typeof globalThis.atcModules.boot === 'function') {
    globalThis.atcModules.boot();
}
