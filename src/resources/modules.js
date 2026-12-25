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
    const active = new Map();   // id -> { def, mode } whose init ran
    let booted = false;
    // Reconciles and per-module init/destroy are serialized through
    // this chain so a stale settings snapshot can never interleave
    // with a newer one, and destroy() always runs after init()
    // settles (init may be async).
    let queue = Promise.resolve();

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

    async function activateNow(entry, state, mode) {
        const def = registry.get(entry.id);
        if (!def || typeof def.init !== 'function' || active.has(entry.id)) return;
        active.set(entry.id, { def, mode });
        try {
            await def.init({ id: entry.id, settings: state });
        } catch (error) {
            console.warn(`[atc-module:${entry.id}] init failed`, error);
        }
    }

    async function deactivateNow(id) {
        const rec = active.get(id);
        if (!rec) return;
        active.delete(id);
        try {
            if (typeof rec.def.destroy === 'function') {
                await rec.def.destroy();
            }
        } catch (error) {
            console.warn(`[atc-module:${id}] destroy failed`, error);
        }
    }

    function enqueue(task) {
        queue = queue.then(task, task);
        return queue;
    }

    // Catalog entries with `world: 'main'` run in the page MAIN world
    // (they need page globals such as Vue instances or CreateJS). The
    // content script cannot host them, so it only reports the desired
    // state; background.js injects main/<id>.js via
    // chrome.scripting.executeScript and pushes config updates.
    function notifyMainModule(id, enabled, mode) {
        try {
            const pending = chrome.runtime.sendMessage({
                type: 'atc-main-module',
                id,
                enabled,
                mode,
            });
            if (pending && typeof pending.catch === 'function') {
                pending.catch(() => {});
            }
        } catch {
            // Service worker unreachable (e.g. torn down mid-navigation);
            // the next reconcile or page load retries.
        }
    }

    async function doReconcile() {
        let settings;
        try {
            settings = await atcSettings.load();
        } catch (error) {
            console.warn('[atc-modules] reconcile failed', error);
            return;
        }
        // id -> { state, mode } the page should be running right now.
        const wanted = new Map();
        for (const entry of catalog()) {
            if (!entry || typeof entry.id !== 'string') {
                continue;
            }
            const state = settings.modules[entry.id];
            const allowed =
                state && state.enabled === true && urlAllowed(entry);
            if (entry.world === 'main') {
                notifyMainModule(
                    entry.id,
                    allowed === true,
                    state && state.mode
                );
                continue;
            }
            if (!registry.has(entry.id)) {
                continue;
            }
            if (allowed) {
                wanted.set(entry.id, {
                    state,
                    mode: state && state.mode,
                });
            }
        }
        // Tear down modules that were disabled, left the URL scope, or
        // whose mode changed (mode is part of the init contract, so a
        // mode switch is a full destroy + init, never an in-place
        // update).
        for (const id of [...active.keys()]) {
            const want = wanted.get(id);
            const rec = active.get(id);
            if (!want || want.mode !== rec.mode) {
                await deactivateNow(id);
            }
        }
        for (const [id, want] of wanted) {
            const rec = active.get(id);
            if (!rec || rec.mode !== want.mode) {
                const entry = entryFor(id);
                await activateNow(entry, want.state, want.mode);
            }
        }
    }

    function reconcile() {
        return enqueue(doReconcile);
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
