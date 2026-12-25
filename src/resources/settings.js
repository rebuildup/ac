// Shared settings store for the atc extension.
//
// Persists per-module toggles and options under `atc.settings` in
// chrome.storage.local so choices survive reloads and browser
// restarts. Used by both the content-script bootstrap (modules.js)
// and the options page (options.js); catalog.js must be loaded first.
//
// Stored shape:
//   { version: 1, modules: { "<id>": { enabled: bool, mode?: string } } }
// Unknown module ids and malformed values are dropped on load, and
// every catalog entry is merged with its declared defaults so older
// or partial writes still produce a complete state.

'use strict';

const ATC_SETTINGS_KEY = 'atc.settings';

globalThis.atcSettings = (() => {
    let cache = null;
    const listeners = new Set();

    function catalog() {
        return Array.isArray(globalThis.atcCatalog) ? globalThis.atcCatalog : [];
    }

    function entryFor(id) {
        return catalog().find((entry) => entry && entry.id === id) || null;
    }

    function defaultModuleState(entry) {
        const state = { enabled: entry.defaultEnabled === true };
        if (Array.isArray(entry.modes) && entry.modes.length > 0) {
            state.mode = entry.modes[0].id;
        }
        return state;
    }

    function normalize(stored) {
        const base = { version: 1, modules: {} };
        const storedModules =
            stored && typeof stored === 'object' && stored.modules &&
            typeof stored.modules === 'object'
                ? stored.modules
                : {};
        // One-time migration (#859): the retired dropdown-tasks and
        // all-open modules merged into problem-nav. Their enabled
        // flags map onto the new entry — nav on when either was on,
        // list-open mode only when all-open was on — then the legacy
        // keys are dropped like any unknown id.
        const legacyNav =
            storedModules['dropdown-tasks'] &&
            typeof storedModules['dropdown-tasks'] === 'object'
                ? storedModules['dropdown-tasks']
                : null;
        const legacyOpen =
            storedModules['all-open'] &&
            typeof storedModules['all-open'] === 'object'
                ? storedModules['all-open']
                : null;
        if ((legacyNav || legacyOpen) && !storedModules['problem-nav']) {
            // Nav is on when either legacy module was on (dropdown
            // defaults ON, all-open only counts when explicitly on);
            // the bulk-open action survives only as list-open mode.
            const ddOn = !legacyNav || legacyNav.enabled !== false;
            // all-open also defaulted ON: a stored entry whose
            // `enabled` is missing or non-boolean means "never
            // touched", i.e. on — same convention as legacyNav.
            const aoOn = !!legacyOpen && legacyOpen.enabled !== false;
            storedModules['problem-nav'] = {
                enabled: ddOn || aoOn,
                mode: aoOn ? 'list-open' : 'list',
            };
        }
        for (const entry of catalog()) {
            if (!entry || typeof entry.id !== 'string') continue;
            const current = storedModules[entry.id];
            const merged = defaultModuleState(entry);
            if (current && typeof current === 'object') {
                if (typeof current.enabled === 'boolean') {
                    merged.enabled = current.enabled;
                }
                if (
                    typeof current.mode === 'string' &&
                    (!Array.isArray(entry.modes) ||
                        entry.modes.length === 0 ||
                        entry.modes.some((mode) => mode && mode.id === current.mode))
                ) {
                    merged.mode = current.mode;
                }
            }
            base.modules[entry.id] = merged;
        }
        return base;
    }

    async function load() {
        if (cache) return cache;
        try {
            const stored = await chrome.storage.local.get(ATC_SETTINGS_KEY);
            cache = normalize(stored[ATC_SETTINGS_KEY]);
        } catch (error) {
            console.warn('[atc-settings] cannot read settings', error);
            cache = normalize(null);
        }
        return cache;
    }

    async function save() {
        try {
            await chrome.storage.local.set({ [ATC_SETTINGS_KEY]: cache });
        } catch (error) {
            console.warn('[atc-settings] cannot write settings', error);
        }
    }

    async function setModule(id, patch) {
        await load();
        const entry = entryFor(id);
        if (!entry) return false;
        const next = { ...(cache.modules[id] || defaultModuleState(entry)) };
        if (patch && typeof patch === 'object') {
            if (typeof patch.enabled === 'boolean') next.enabled = patch.enabled;
            if (typeof patch.mode === 'string') next.mode = patch.mode;
        }
        if (Array.isArray(entry.modes) && entry.modes.length > 0 &&
            !entry.modes.some((mode) => mode && mode.id === next.mode)) {
            next.mode = entry.modes[0].id;
        }
        cache.modules[id] = next;
        await save();
        return true;
    }

    function onChanged(listener) {
        listeners.add(listener);
        return () => listeners.delete(listener);
    }

    if (chrome.storage && chrome.storage.onChanged) {
        chrome.storage.onChanged.addListener((changes, area) => {
            if (area !== 'local' || !changes[ATC_SETTINGS_KEY]) return;
            cache = null;
            load().then((state) => {
                for (const listener of listeners) {
                    try {
                        listener(state);
                    } catch (error) {
                        console.warn('[atc-settings] listener failed', error);
                    }
                }
            });
        });
    }

    return { load, setModule, onChanged, STORAGE_KEY: ATC_SETTINGS_KEY };
})();
