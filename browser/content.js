// ac AtCoder session bridge — content script.
//
// Runs on atcoder.jp only. It relays the one-time `ac-login=<port>.<token>`
// URL fragment to the extension background worker and asks it to attempt
// delivery. It never touches cookies itself; HttpOnly `REVEL_SESSION`
// stays inside `chrome.cookies` in the background worker.

'use strict';

function parsePairing(hash) {
    const match = /(?:^|[#&])ac-login=(\d+)\.([0-9a-f]+)\b/i.exec(hash || '');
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
    const pairing = parsePairing(window.location.hash);
    if (pairing) {
        chrome.runtime.sendMessage({
            type: 'ac-login-pairing',
            port: pairing.port,
            token: pairing.token,
        });
    }
    chrome.runtime.sendMessage({ type: 'ac-login-attempt' });
}

capturePairing();
window.addEventListener('hashchange', capturePairing);
window.addEventListener('load', capturePairing);
