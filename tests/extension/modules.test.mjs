// Contract tests for the atc extension module framework.
//
// Loads the real catalog.js / settings.js / modules.js into a vm
// context with a fake chrome.storage and verifies the lifecycle
// contract from issue #829: per-module independent settings,
// persistence across "reloads" (a fresh context on the same storage),
// re-apply on settings change, URL scope, and failure isolation.

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import vm from 'node:vm';

const RESOURCES = path.resolve(
    path.dirname(fileURLToPath(import.meta.url)),
    '../../src/resources'
);
const load = (name) => readFileSync(path.join(RESOURCES, name), 'utf8');

const CATALOG = [
    {
        id: 'mod-a',
        title: 'Module A',
        defaultEnabled: true,
        urlPrefixes: ['/contests/'],
    },
    {
        id: 'mod-b',
        title: 'Module B',
        defaultEnabled: false,
        urlPrefixes: ['/contests/'],
    },
    {
        id: 'mod-c',
        title: 'Module C',
        defaultEnabled: true,
        urlPrefixes: ['/users/'],
    },
    {
        id: 'mod-m',
        title: 'Module M',
        defaultEnabled: true,
        modes: [
            { id: 'full', label: 'Full' },
            { id: 'minimal', label: 'Minimal' },
        ],
    },
];

function makeChrome() {
    const local = new Map();
    const listeners = [];
    return {
        storage: {
            local: {
                get: async (key) => ({ [key]: local.get(key) }),
                set: async (obj) => {
                    for (const [key, value] of Object.entries(obj)) {
                        local.set(key, value);
                    }
                },
                remove: async (key) => {
                    local.delete(key);
                },
            },
            onChanged: {
                addListener: (fn) => listeners.push(fn),
            },
        },
        _local: local,
        _fire: (changes, area = 'local') => {
            for (const fn of listeners) fn(changes, area);
        },
    };
}

function makeContext(chrome, pathname = '/contests/abc351/tasks/a') {
    const sandbox = {
        chrome,
        console,
        window: { location: { pathname, href: `https://atcoder.jp${pathname}` } },
        document: { readyState: 'complete', addEventListener() {} },
    };
    const ctx = vm.createContext(sandbox);
    for (const name of ['catalog.js', 'settings.js', 'modules.js']) {
        vm.runInContext(load(name), ctx, { filename: name });
    }
    ctx.atcCatalog = CATALOG;
    return ctx;
}

async function flush(rounds = 10) {
    for (let i = 0; i < rounds; i += 1) {
        await new Promise((resolve) => setImmediate(resolve));
    }
}

async function fireSettings(chrome) {
    chrome._fire({ 'atc.settings': { newValue: chrome._local.get('atc.settings') } });
    await flush();
}

test('only enabled in-scope modules initialize', async () => {
    const chrome = makeChrome();
    const ctx = makeContext(chrome);
    const calls = { a: 0, b: 0, c: 0, m: 0 };
    ctx.atcModules.register('mod-a', { init: () => { calls.a += 1; } });
    ctx.atcModules.register('mod-b', { init: () => { calls.b += 1; } });
    ctx.atcModules.register('mod-c', { init: () => { calls.c += 1; } });
    ctx.atcModules.register('mod-m', { init: () => { calls.m += 1; } });
    ctx.atcModules.boot();
    await flush();
    assert.equal(calls.a, 1, 'default-enabled in-scope module runs');
    assert.equal(calls.b, 0, 'default-disabled module stays off');
    assert.equal(calls.c, 0, 'out-of-scope module does not run');
    assert.equal(calls.m, 1, 'module without urlPrefixes runs everywhere');
});

test('enabling a module persists and applies on settings change', async () => {
    const chrome = makeChrome();
    const ctx = makeContext(chrome);
    const calls = { a: 0, b: 0 };
    ctx.atcModules.register('mod-a', { init: () => { calls.a += 1; } });
    ctx.atcModules.register('mod-b', { init: () => { calls.b += 1; } });
    ctx.atcModules.boot();
    await flush();
    assert.equal(calls.b, 0);

    await ctx.atcSettings.setModule('mod-b', { enabled: true });
    await fireSettings(chrome);
    assert.equal(calls.b, 1, 'newly enabled module initializes');

    const stored = chrome._local.get('atc.settings');
    assert.equal(stored.modules['mod-b'].enabled, true, 'choice persisted');
    assert.equal(stored.modules['mod-a'].enabled, true, 'other module untouched');
});

test('settings survive a reload (fresh context, same storage)', async () => {
    const chrome = makeChrome();
    chrome._local.set('atc.settings', {
        version: 1,
        modules: {
            'mod-b': { enabled: true },
            ghost: { enabled: true },
        },
    });
    const ctx = makeContext(chrome);
    const calls = { a: 0, b: 0 };
    ctx.atcModules.register('mod-a', { init: () => { calls.a += 1; } });
    ctx.atcModules.register('mod-b', { init: () => { calls.b += 1; } });
    ctx.atcModules.boot();
    await flush();
    assert.equal(calls.b, 1, 'stored opt-in applies after reload');
    assert.equal(calls.a, 1, 'default still applies after reload');

    const settings = await ctx.atcSettings.load();
    assert.equal(settings.modules.ghost, undefined, 'unknown ids dropped');
});

test('disabling a module destroys it', async () => {
    const chrome = makeChrome();
    const ctx = makeContext(chrome);
    let destroyed = 0;
    ctx.atcModules.register('mod-a', {
        init: () => {},
        destroy: () => { destroyed += 1; },
    });
    ctx.atcModules.boot();
    await flush();
    await ctx.atcSettings.setModule('mod-a', { enabled: false });
    await fireSettings(chrome);
    assert.equal(destroyed, 1, 'destroy runs exactly once');
});

test('a failing module does not block the others', async () => {
    const chrome = makeChrome();
    const ctx = makeContext(chrome);
    let bInit = 0;
    ctx.atcModules.register('mod-a', {
        init: () => { throw new Error('boom'); },
        destroy: () => { throw new Error('boom'); },
    });
    ctx.atcModules.register('mod-b', { init: () => { bInit += 1; } });
    await ctx.atcSettings.setModule('mod-b', { enabled: true });
    ctx.atcModules.boot();
    await flush();
    assert.equal(bInit, 1, 'healthy module still initializes');
});

test('exclusive modes reject unknown values', async () => {
    const chrome = makeChrome();
    const ctx = makeContext(chrome);
    await ctx.atcSettings.setModule('mod-m', { mode: 'bogus' });
    let settings = await ctx.atcSettings.load();
    assert.equal(settings.modules['mod-m'].mode, 'full');
    await ctx.atcSettings.setModule('mod-m', { mode: 'minimal' });
    settings = await ctx.atcSettings.load();
    assert.equal(settings.modules['mod-m'].mode, 'minimal');
});

test('invalid stored mode falls back to the catalog default', async () => {
    const chrome = makeChrome();
    chrome._local.set('atc.settings', {
        version: 1,
        modules: { 'mod-m': { enabled: true, mode: 'bogus' } },
    });
    const ctx = makeContext(chrome);
    const modes = [];
    ctx.atcModules.register('mod-m', {
        init: (c) => modes.push(c.settings.mode),
    });
    ctx.atcModules.boot();
    await flush();
    const settings = await ctx.atcSettings.load();
    assert.equal(settings.modules['mod-m'].mode, 'full');
    assert.deepEqual(modes, ['full'], 'init sees the normalized mode');
});

test('a mode change is a full destroy + init', async () => {
    const chrome = makeChrome();
    const ctx = makeContext(chrome);
    const events = [];
    ctx.atcModules.register('mod-m', {
        init: (c) => events.push(`init:${c.settings.mode}`),
        destroy: () => events.push('destroy'),
    });
    ctx.atcModules.boot();
    await flush();
    assert.deepEqual(events, ['init:full']);

    await ctx.atcSettings.setModule('mod-m', { mode: 'minimal' });
    await fireSettings(chrome);
    assert.deepEqual(events, ['init:full', 'destroy', 'init:minimal']);

    // Re-selecting the same mode must not churn the module.
    await ctx.atcSettings.setModule('mod-m', { mode: 'minimal' });
    await fireSettings(chrome);
    assert.deepEqual(events, ['init:full', 'destroy', 'init:minimal']);
});

test('destroy waits for an in-flight async init', async () => {
    const chrome = makeChrome();
    const ctx = makeContext(chrome);
    const events = [];
    let releaseInit;
    ctx.atcModules.register('mod-a', {
        init: () =>
            new Promise((resolve) => {
                releaseInit = () => {
                    events.push('init-done');
                    resolve();
                };
            }),
        destroy: () => events.push('destroy'),
    });
    ctx.atcModules.boot();
    await flush();
    await ctx.atcSettings.setModule('mod-a', { enabled: false });
    await fireSettings(chrome);
    assert.deepEqual(events, [], 'destroy must not run before init settles');
    releaseInit();
    await flush();
    assert.deepEqual(events, ['init-done', 'destroy']);
});
