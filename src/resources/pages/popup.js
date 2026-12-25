// Action popup for the atc extension.
//
// Shows the persistent bridge state (AtCoder session cookie visible to
// the browser, service pairing stored) plus how many page-assist
// modules are enabled. All values are read-only snapshots; settings
// are changed on the options page, never here.

'use strict';

const COOKIE_LABELS = {
    synced: ['連携済み', 'state-ok'],
    anonymous: ['未ログイン', 'state-off'],
    unknown: ['不明', 'state-warn'],
};

const PAIR_LABELS = {
    true: ['設定済み', 'state-ok'],
    false: ['未設定（atc submit 時に自動連携）', 'state-off'],
};

function setState(id, text, cls) {
    const el = document.getElementById(id);
    if (!el) return;
    el.textContent = text;
    el.className = cls || '';
}

function sendRuntime(message) {
    return new Promise((resolve) => {
        try {
            chrome.runtime.sendMessage(message, (response) => {
                void chrome.runtime.lastError;
                resolve(response || null);
            });
        } catch {
            resolve(null);
        }
    });
}

async function render() {
    const manifest = chrome.runtime.getManifest();
    const versionEl = document.getElementById('version');
    if (versionEl) versionEl.textContent = `バージョン ${manifest.version}`;

    const state = await sendRuntime({ type: 'atc-popup-state' });
    const cookie = state && state.cookieState ? state.cookieState : 'unknown';
    const [cookieText, cookieCls] = COOKIE_LABELS[cookie] || COOKIE_LABELS.unknown;
    setState('cookie-state', cookieText, cookieCls);

    const paired = !!(state && state.servicePaired === true);
    const [pairText, pairCls] = PAIR_LABELS[String(paired)];
    setState('pair-state', pairText, pairCls);

    let enabled = 0;
    let total = 0;
    try {
        const settings = await atcSettings.load();
        const catalog = Array.isArray(globalThis.atcCatalog) ? globalThis.atcCatalog : [];
        total = catalog.length;
        enabled = catalog.filter(
            (entry) => entry && settings.modules[entry.id] && settings.modules[entry.id].enabled === true
        ).length;
    } catch (error) {
        console.warn('[atc-popup] settings unavailable', error);
    }
    setState(
        'module-state',
        total > 0 ? `${enabled}/${total} 件が有効` : 'なし',
        enabled > 0 ? 'state-ok' : 'state-off'
    );
    const note = document.getElementById('module-note');
    if (note) {
        note.textContent =
            'ページ補助はグローバル設定です。各機能は対応するページでのみ動作します。';
    }
}

document.addEventListener('DOMContentLoaded', () => {
    render().catch((error) => console.warn('[atc-popup] render failed', error));
    const button = document.getElementById('open-options');
    if (button) {
        button.addEventListener('click', () => {
            try {
                chrome.runtime.openOptionsPage();
            } catch {
                // Options page unavailable; nothing else to do.
            }
        });
    }
});
