// Options page for the atc extension.
//
// Renders one card per catalog.js entry with an enable toggle and,
// for modules that declare exclusive `modes`, a mode picker. Changes
// go straight to atcSettings (chrome.storage.local), so they persist
// across reloads and reach already-open AtCoder tabs via
// storage.onChanged -> modules.js reconcile.

'use strict';

function element(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
}

function moduleCard(entry, state) {
    const card = element('section', 'module');
    card.appendChild(element('h2', null, entry.title || entry.id));
    if (entry.description) {
        card.appendChild(element('p', null, entry.description));
    }

    const toggle = document.createElement('input');
    toggle.type = 'checkbox';
    toggle.checked = state.enabled === true;
    toggle.addEventListener('change', () => {
        atcSettings.setModule(entry.id, { enabled: toggle.checked });
    });
    const toggleLabel = element('label', null);
    toggleLabel.appendChild(toggle);
    toggleLabel.appendChild(document.createTextNode('このページで有効にする'));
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
            element('p', 'note', 'この機能は追加のブラウザ権限を必要とします。')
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
    for (const entry of catalog) {
        if (!entry || typeof entry.id !== 'string') continue;
        container.appendChild(moduleCard(entry, settings.modules[entry.id] || {}));
    }
}

document.addEventListener('DOMContentLoaded', () => {
    render().catch((error) => console.warn('[atc-options] render failed', error));
});
