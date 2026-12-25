// Options page for the atc extension.
//
// Renders catalog.js entries grouped by user-facing purpose
// (entry.group): contest operations, analysis/prediction, and
// post-contest review. Changes go straight to atcSettings
// (chrome.storage.local), so they persist across reloads and reach
// already-open AtCoder tabs via storage.onChanged -> modules.js
// reconcile.

'use strict';

const GROUPS = [
    { id: 'contest', title: 'コンテスト中の操作', desc: '問題の移動・一括オープン・提出・判定通知' },
    { id: 'analysis', title: '分析・予測', desc: '難易度・レート予測・順位表分析・グラフ（非公式推定を含む）' },
    { id: 'review', title: '提出後の振り返り', desc: '色分け・解説のまとめ読み' },
];

const SCOPE_LABELS = [
    ['/contests/', 'コンテストページ'],
    ['/users/', 'ユーザーページ'],
    ['/settings', '設定ページ'],
];

function element(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
}

function scopeText(entry) {
    const prefixes = Array.isArray(entry.urlPrefixes) ? entry.urlPrefixes : [];
    if (prefixes.length === 0) return 'すべての AtCoder ページ';
    const labels = [];
    for (const prefix of prefixes) {
        const hit = SCOPE_LABELS.find(([p]) => prefix === p || prefix.startsWith(p));
        const label = hit ? hit[1] : prefix;
        if (!labels.includes(label)) labels.push(label);
    }
    return labels.join('・');
}

function moduleCard(entry, state) {
    const card = element('section', 'module');
    card.appendChild(element('h3', null, entry.title || entry.id));
    if (entry.description) {
        card.appendChild(element('p', null, entry.description));
    }
    card.appendChild(element('p', 'scope', `動作ページ: ${scopeText(entry)}`));

    const toggle = document.createElement('input');
    toggle.type = 'checkbox';
    toggle.checked = state.enabled === true;
    toggle.addEventListener('change', () => {
        atcSettings.setModule(entry.id, { enabled: toggle.checked });
    });
    const toggleLabel = element('label', null);
    toggleLabel.appendChild(toggle);
    toggleLabel.appendChild(document.createTextNode('有効にする'));
    card.appendChild(toggleLabel);

    if (Array.isArray(entry.modes) && entry.modes.length > 0) {
        const modes = element('div', 'modes');
        for (const mode of entry.modes) {
            const radio = document.createElement('input');
            radio.type = 'radio';
            radio.name = `atc-mode-${entry.id}`;
            radio.value = mode.id;
            radio.checked = state.mode === mode.id;
            radio.addEventListener('change', () => {
                if (radio.checked) {
                    atcSettings.setModule(entry.id, { mode: mode.id });
                }
            });
            const label = element('label');
            label.appendChild(radio);
            label.appendChild(document.createTextNode(mode.label || mode.id));
            modes.appendChild(label);
        }
        card.appendChild(modes);
    }

    if (entry.requiresPermission === true) {
        card.appendChild(
            element('p', 'note-warn', 'この機能は追加のブラウザ権限を必要とします。')
        );
    }
    return card;
}

async function render() {
    const settings = await atcSettings.load();
    const manifest = chrome.runtime.getManifest();
    document.getElementById('version').textContent =
        `バージョン ${manifest.version}`;
    const container = document.getElementById('modules');
    container.textContent = '';
    const catalog = Array.isArray(globalThis.atcCatalog) ? globalThis.atcCatalog : [];
    if (catalog.length === 0) {
        container.appendChild(
            element('p', null, 'ページ補助モジュールは今後の更新で追加されます。')
        );
        return;
    }

    const byGroup = new Map();
    for (const entry of catalog) {
        if (!entry || typeof entry.id !== 'string') continue;
        const group = typeof entry.group === 'string' ? entry.group : 'other';
        if (!byGroup.has(group)) byGroup.set(group, []);
        byGroup.get(group).push(entry);
    }

    for (const group of GROUPS) {
        const entries = byGroup.get(group.id);
        if (!entries || entries.length === 0) continue;
        const heading = element('h2', 'group', group.title);
        container.appendChild(heading);
        container.appendChild(element('p', 'group-desc', group.desc));
        for (const entry of entries) {
            container.appendChild(moduleCard(entry, settings.modules[entry.id] || {}));
        }
        byGroup.delete(group.id);
    }
    // Unknown groups still render so a catalog addition is never
    // silently hidden from the user.
    for (const [groupId, entries] of byGroup) {
        container.appendChild(element('h2', 'group', groupId));
        for (const entry of entries) {
            container.appendChild(moduleCard(entry, settings.modules[entry.id] || {}));
        }
    }
}

document.addEventListener('DOMContentLoaded', () => {
    render().catch((error) => console.warn('[atc-options] render failed', error));
});
