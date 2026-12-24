// Content-script module bootstrap for the atc extension.
//
// Feature modules register behavior via atcModules.register(id, def);
// catalog.js supplies metadata (title, defaults, URL scope, modes)
// and settings.js persists user choices. boot() runs once per page:
// it initializes every enabled module whose URL scope matches, and
// re-reconciles when settings change in another context (the options
// page). Module init/destroy failures are isolated per module so one
// broken feature cannot block the bridge or the other modules.

'use strict';

globalThis.atcModules = (() => {
    const registry = new Map(); // id -> { init, destroy }
    const active = new Map();   // id -> def whose init ran
    let booted = false;

    function catalog() {
        return Array.isArray(globalThis.atcCatalog) ? globalThis.atcCatalog : [];
    }

    function entryFor(id) {
        return catalog().find((entry) => entry && entry.id === id) || null;
    }

    function urlAllowed(entry) {
        const prefixes = Array.isArray(entry.urlPrefixes) ? entry.urlPrefixes : [];
        if (prefixes.length === 0) return true;
        const path = window.location.pathname || '';
        return prefixes.some(
            (prefix) => typeof prefix === 'string' && path.startsWith(prefix)
        );
    }

    function safeCall(fn, id, phase) {
        try {
            fn();
        } catch (error) {
            console.warn(`[atc-module:${id}] ${phase} failed`, error);
        }
    }

    function activate(entry, state) {
        const def = registry.get(entry.id);
        if (!def || typeof def.init !== 'function' || active.has(entry.id)) return;
        active.set(entry.id, def);
        safeCall(() => def.init({ id: entry.id, settings: state }), entry.id, 'init');
    }

    function deactivate(id) {
        const def = active.get(id);
        if (!def) return;
        active.delete(id);
        safeCall(() => {
            if (typeof def.destroy === 'function') def.destroy();
        }, id, 'destroy');
    }

    async function reconcile() {
        const settings = await atcSettings.load();
        const wanted = new Set();
        for (const entry of catalog()) {
            if (!entry || typeof entry.id !== 'string' || !registry.has(entry.id)) {
                continue;
            }
            const state = settings.modules[entry.id];
            if (state && state.enabled === true && urlAllowed(entry)) {
                wanted.add(entry.id);
            }
        }
        for (const id of [...active.keys()]) {
            if (!wanted.has(id)) deactivate(id);
        }
        for (const id of wanted) {
            if (!active.has(id)) {
                activate(entryFor(id), settings.modules[id]);
            }
        }
    }

    function register(id, def) {
        if (typeof id !== 'string' || !def || typeof def !== 'object') return;
        registry.set(id, def);
    }

    function boot() {
        if (booted) return;
        booted = true;
        const start = () => {
            reconcile().catch((error) =>
                console.warn('[atc-modules] reconcile failed', error)
            );
        };
        if (document.readyState === 'loading') {
            document.addEventListener('DOMContentLoaded', start, { once: true });
        } else {
            start();
        }
        atcSettings.onChanged(() => start());
    }

    return { register, boot };
})();
