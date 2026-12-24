// atc bridge content script (runs on https://atcoder.jp/*).
//
// Relays URL fragments to the service worker, which owns cookies,
// bridge fetches, and Turnstile minting:
//
//  - `atc-login=<port>.<token>.<expiresAtMs>`  one-time session pairing
//  - `atc-service=<port>.<token>`             persistent Turnstile pairing
//  - `atc-turnstile=<port>.<token>`            wake-up ping for `atc submit`
//
// Also renders a minimal in-page status pill (待機 / 連携済み / 完了 /
// エラー) driven by `atc-status` messages from the service worker.

'use strict';

const STATUS_LABELS = {
    waiting: '待機',
    connected: '連携済み',
    challenging: 'Turnstile 認証中…',
    done: 'Turnstile 完了（閉じてOK）',
    error: 'エラー',
};

let pill = null;

function ensurePill() {
    if (pill || !document.documentElement) return pill;
    pill = document.createElement('div');
    pill.id = 'atc-status-pill';
    pill.style.cssText =
        'position:fixed;right:12px;bottom:12px;z-index:2147483647;' +
        'padding:4px 10px;border-radius:12px;font:12px/1.4 sans-serif;' +
        'background:#1f2328;color:#f0f6fc;opacity:.85;pointer-events:none;';
    (document.body || document.documentElement).appendChild(pill);
    return pill;
}

function setStatus(state) {
    const el = ensurePill();
    if (!el) return;
    el.textContent = `atc: ${STATUS_LABELS[state] || state}`;
    el.style.background =
        state === 'error' ? '#cf222e' : state === 'done' ? '#1a7f37' : '#1f2328';
}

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

function captureFragments() {
    const hash = window.location.hash || '';
    const login = parseFragment(hash, 'atc-login');
    if (login) {
        send({
            type: 'atc-login-pairing',
            port: login.port,
            token: login.token,
            expiresAt: login.expiresAt,
        });
        send({ type: 'atc-login-attempt' });
    }
    const service = parseFragment(hash, 'atc-service') || parseFragment(hash, 'atc-turnstile');
    if (service) {
        // Also serves as the Service Worker wake-up: any runtime message
        // revives it, and storing the pairing (re)starts its poll loop.
        send({ type: 'atc-service-pairing', port: service.port, token: service.token });
    }
}

chrome.runtime.onMessage.addListener((message) => {
    if (message && message.type === 'atc-status' && typeof message.state === 'string') {
        setStatus(message.state);
    }
});

setStatus('waiting');
captureFragments();
window.addEventListener('hashchange', captureFragments);
window.addEventListener('load', captureFragments);

// Page-assist modules (catalog.js / settings.js / modules.js) boot
// independently of the bridge pairing flow: they work without login,
// without the bridge running, and without a contest workspace.
if (globalThis.atcModules && typeof globalThis.atcModules.boot === 'function') {
    globalThis.atcModules.boot();
}
