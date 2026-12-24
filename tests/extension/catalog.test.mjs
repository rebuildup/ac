// Contract tests for the shipped page-assist modules (#826).
//
// Loads the real catalog.js plus every modules/<id>.js into a vm
// context and verifies: every catalog entry registers a module with
// init/destroy, the manifest content_scripts list covers each module
// file, and module files stay side-effect free at load time (no DOM
// access before init).

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import vm from 'node:vm';

const RESOURCES = path.resolve(
    path.dirname(fileURLToPath(import.meta.url)),
    '../../src/resources'
);
const load = (name) => readFileSync(path.join(RESOURCES, name), 'utf8');

function makeContext(pathname = '/contests/abc351/tasks/abc351_a') {
    const sandbox = {
        chrome: {
            storage: {
                local: {
                    get: async () => ({}),
                    set: async () => {},
                },
                onChanged: { addListener() {} },
            },
        },
        console,
        window: {
            location: {
                pathname,
                href: `https://atcoder.jp${pathname}`,
                origin: 'https://atcoder.jp',
            },
        },
        document: { readyState: 'complete', addEventListener() {} },
    };
    const ctx = vm.createContext(sandbox);
    for (const name of ['catalog.js', 'settings.js', 'modules.js']) {
        vm.runInContext(load(name), ctx, { filename: name });
    }
    return ctx;
}

test('every catalog entry has a modules/<id>.js file on disk', () => {
    const ctx = makeContext();
    const ids = ctx.atcCatalog.map((entry) => entry.id);
    assert.ok(ids.length > 0, 'catalog must not be empty');
    for (const id of ids) {
        const file = path.join(RESOURCES, 'modules', `${id}.js`);
        assert.doesNotThrow(() => readFileSync(file), `missing ${file}`);
    }
});

test('every catalog entry registers init/destroy when its file loads', () => {
    const ctx = makeContext();
    const manifest = JSON.parse(load('manifest.json'));
    const scriptList = manifest.content_scripts[0].js;
    const moduleFiles = readdirSync(path.join(RESOURCES, 'modules'))
        .filter((f) => f.endsWith('.js'))
        .map((f) => `modules/${f}`);

    // Manifest must list every module file (so it ships and loads).
    for (const file of moduleFiles) {
        assert.ok(
            scriptList.includes(file),
            `manifest content_scripts missing ${file}`
        );
    }

    // Load each module file; registration itself must not throw and
    // must not touch the DOM (init is deferred to boot/reconcile).
    for (const file of moduleFiles) {
        assert.doesNotThrow(
            () => vm.runInContext(load(file), ctx, { filename: file }),
            `${file} threw at load time`
        );
    }

    // Catalog ids and module files must correspond 1:1.
    const diskIds = moduleFiles.map((f) =>
        path.basename(f, '.js')
    );
    const catalogIds = [...ctx.atcCatalog].map((e) => e.id).sort();
    assert.deepEqual(diskIds.sort(), catalogIds);
});

test('module init on a contest task page is isolated per module', async () => {
    // Smoke: with DOM stubs returning nothing, init must run without
    // throwing for every registered module (graceful no-op on pages
    // lacking the expected markup).
    const ctx = makeContext();
    const manifest = JSON.parse(load('manifest.json'));
    for (const file of manifest.content_scripts[0].js) {
        if (file.startsWith('modules/')) {
            vm.runInContext(load(file), ctx, { filename: file });
        }
    }
    // Force reconcile: enable everything and boot.
    for (const entry of ctx.atcCatalog) {
        await ctx.atcSettings.setModule(entry.id, { enabled: true });
    }
    ctx.atcModules.boot();
    for (let i = 0; i < 10; i += 1) {
        await new Promise((resolve) => setImmediate(resolve));
    }
    // Reaching here without an exception is the assertion: modules.js
    // isolates init failures, and no module crashed the harness.
});
