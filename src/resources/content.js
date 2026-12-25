// atc bridge content script (runs on https://atcoder.jp/*).
//
// Relays URL fragments to the service worker, which owns cookies,
// bridge fetches, and Turnstile minting:
//
//  - `atc-login=<port>.<token>.<expiresAtMs>`  one-time session pairing
//  - `atc-service=<port>.<token>`             persistent Turnstile pairing
//  - `atc-turnstile=<port>.<token>`            wake-up ping for `atc submit`
//
// Page feedback is deliberately minimal: no permanent status element
// is rendered. A transient toast appears only while a bridge operation
// is actually running (Turnstile mint) and disappears on its own, so
// idle, unpaired, or disconnected states never masquerade as page
// content. Persistent state lives in the action popup and badge.

'use strict';

const TOAST_LABELS = {
    challenging: 'atc: Turnstile 認証中…',
    done: 'atc: Turnstile 完了（閉じてOK）',
    error: 'atc: エラー',
};
const TOAST_DISMISS_MS = 8000;

let toast = null;
let toastTimer = null;

function showToast(state) {
    const label = TOAST_LABELS[state];
    if (!label) {
        hideToast();
        return;
    }
    if (!toast && document.documentElement) {
        toast = document.createElement('div');
        toast.id = 'atc-status-toast';
        toast.setAttribute('role', 'status');
        toast.style.cssText =
            'position:fixed;left:50%;bottom:16px;transform:translateX(-50%);' +
            'z-index:2147483647;padding:6px 14px;border-radius:14px;' +
            'font:13px/1.5 system-ui,sans-serif;pointer-events:none;' +
            'background:#1f2328;color:#f0f6fc;opacity:.92;' +
            'box-shadow:0 2px 8px rgba(0,0,0,.25);';
        (document.body || document.documentElement).appendChild(toast);
    }
    if (!toast) return;
    toast.textContent = label;
    toast.style.background =
        state === 'error' ? '#cf222e' : state === 'done' ? '#1a7f37' : '#1f2328';
    if (toastTimer !== null) {
        clearTimeout(toastTimer);
        toastTimer = null;
    }
    // Terminal states dismiss themselves; 'challenging' stays until
    // the operation resolves (done/error) or the page unloads.
    if (state !== 'challenging') {
        toastTimer = setTimeout(hideToast, TOAST_DISMISS_MS);
    }
}

function hideToast() {
    if (toastTimer !== null) {
        clearTimeout(toastTimer);
        toastTimer = null;
    }
    if (toast) {
        toast.remove();
        toast = null;
    }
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
        showToast(message.state);
    }
});

captureFragments();
window.addEventListener('hashchange', captureFragments);
window.addEventListener('load', captureFragments);

// Page-assist modules (catalog.js / settings.js / modules.js) boot
// independently of the bridge pairing flow: they work without login,
// without the bridge running, and without a contest workspace.
if (globalThis.atcModules && typeof globalThis.atcModules.boot === 'function') {
    globalThis.atcModules.boot();
}
