// Contract tests for the shipped page-assist modules (#826, #827).
//
// Loads the real catalog.js plus every modules/<id>.js into a vm
// context and verifies: every catalog entry maps to a behavior file
// (modules/ for isolated-world, main/ for MAIN-world), the manifest
// content_scripts list covers each isolated module file, MAIN-world
// files stay out of content_scripts, and module files stay
// side-effect free at load time (no DOM access before init/boot).

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync, existsSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import vm from 'node:vm';

const RESOURCES = path.resolve(
    path.dirname(fileURLToPath(import.meta.url)),
    '../../src/resources'
);
const load = (name) => readFileSync(path.join(RESOURCES, name), 'utf8');

function entryFile(entry) {
    return entry.world === 'main'
        ? `main/${entry.id}.js`
        : `modules/${entry.id}.js`;
}

function makeContext(pathname = '/contests/abc351/tasks/abc351_a', stored) {
    const sandbox = {
        chrome: {
            storage: {
                local: {
                    get: async (key) =>
                        key === 'atc.settings' && stored !== undefined
                            ? { [key]: stored }
                            : {},
                    set: async () => {},
                },
                onChanged: { addListener() {} },
            },
            runtime: { sendMessage: async () => ({}) },
        },
        console,
        window: {
            location: {
                pathname,
                href: `https://atcoder.jp${pathname}`,
                origin: 'https://atcoder.jp',
                search: '',
            },
            addEventListener() {},
            removeEventListener() {},
        },
        document: {
            readyState: 'complete',
            addEventListener() {},
            getElementById: () => null,
            querySelector: () => null,
            querySelectorAll: () => [],
        },
        // Modules may legitimately arm poll timers at init; unref them
        // so a booted module cannot hold the test process open.
        setTimeout: (...a) => {
            const t = setTimeout(...a);
            t.unref?.();
            return t;
        },
        clearTimeout,
        setInterval: (...a) => {
            const t = setInterval(...a);
            t.unref?.();
            return t;
        },
        clearInterval,
        URLSearchParams,
        localStorage: { getItem: () => null, setItem() {} },
    };
    const ctx = vm.createContext(sandbox);
    for (const name of ['catalog.js', 'settings.js', 'modules.js']) {
        vm.runInContext(load(name), ctx, { filename: name });
    }
    return ctx;
}

test('every catalog entry has a behavior file on disk', () => {
    const ctx = makeContext();
    const ids = ctx.atcCatalog.map((entry) => entry.id);
    assert.ok(ids.length > 0, 'catalog must not be empty');
    for (const entry of ctx.atcCatalog) {
        const file = path.join(RESOURCES, entryFile(entry));
        assert.doesNotThrow(() => readFileSync(file), `missing ${file}`);
    }
});

test('every catalog entry declares a purpose group', () => {
    const ctx = makeContext();
    for (const entry of ctx.atcCatalog) {
        assert.equal(
            typeof entry.group,
            'string',
            `${entry.id} must declare a group for the options page`
        );
        assert.ok(entry.group.length > 0, `${entry.id} group must not be empty`);
    }
});

test('catalog ids and behavior files correspond 1:1', () => {
    const ctx = makeContext();
    const diskIds = [
        ...readdirSync(path.join(RESOURCES, 'modules'))
            .filter((f) => f.endsWith('.js'))
            .map((f) => `modules/${f}`),
        ...readdirSync(path.join(RESOURCES, 'main'))
            .filter((f) => f.endsWith('.js'))
            .map((f) => `main/${f}`),
    ]
        .map((f) => path.basename(f, '.js'))
        .sort();
    const catalogIds = Array.from(ctx.atcCatalog, (e) => e.id).sort();
    assert.deepEqual(diskIds, catalogIds);
});

test('every module declares an explicit page scope', () => {
    // Audit #858: an empty urlPrefixes means "every atcoder.jp page"
    // and produced over-broad injection (ac-predictor estimator on the
    // contests index/login, result-notifier everywhere). Every module
    // must name the path prefixes it may run under.
    const ctx = makeContext();
    for (const entry of ctx.atcCatalog) {
        assert.ok(
            Array.isArray(entry.urlPrefixes) && entry.urlPrefixes.length > 0,
            `${entry.id} must declare non-empty urlPrefixes`
        );
        for (const prefix of entry.urlPrefixes) {
            assert.ok(
                typeof prefix === 'string' && prefix.startsWith('/'),
                `${entry.id} urlPrefix must be a path prefix, got ${prefix}`
            );
        }
    }
});

test('manifest content_scripts covers isolated modules only', () => {
    const manifest = JSON.parse(load('manifest.json'));
    const scriptList = manifest.content_scripts[0].js;
    const isolatedFiles = readdirSync(path.join(RESOURCES, 'modules'))
        .filter((f) => f.endsWith('.js'))
        .map((f) => `modules/${f}`);
    const mainFiles = readdirSync(path.join(RESOURCES, 'main'))
        .filter((f) => f.endsWith('.js'))
        .map((f) => `main/${f}`);

    for (const file of isolatedFiles) {
        assert.ok(
            scriptList.includes(file),
            `manifest content_scripts missing ${file}`
        );
    }
    // MAIN-world files are injected by background.js, never listed
    // as content scripts (they would run in the wrong world).
    for (const file of mainFiles) {
        assert.ok(
            !scriptList.includes(file),
            `manifest content_scripts must not include MAIN-world ${file}`
        );
    }
    // MAIN-world files are injected via chrome.scripting.executeScript,
    // which does not require web_accessible_resources (that is only for
    // page-initiated loads). They must stay out of WAR.
    const war = manifest.web_accessible_resources || [];
    const warFiles = war.flatMap((entry) => entry.resources || []);
    for (const file of mainFiles) {
        assert.ok(
            !warFiles.includes(file),
            `web_accessible_resources must not list MAIN-world ${file}`
        );
    }
});

test('background MAIN_MODULE_IDS matches catalog world:main entries', () => {
    const ctx = makeContext();
    const mainIds = Array.from(ctx.atcCatalog, (e) => String(e.id))
        .filter((_, i) => ctx.atcCatalog[i].world === 'main')
        .sort();
    const bg = load('background.js');
    const manifest = JSON.parse(load('manifest.json'));
    const m = bg.match(/MAIN_MODULE_FILES\s*=\s*\{([^}]*)\}/);
    assert.ok(m, 'background.js must declare MAIN_MODULE_FILES');
    const allowed = [...m[1].matchAll(/'([^']+)'\s*:/g)].map((x) => x[1]).sort();
    assert.deepEqual(allowed, mainIds);
    // Each mapped file must exist under src/resources and stay out of
    // the content-script and manifest surfaces.
    for (const [, , file] of m[1].matchAll(/'([^']+)'\s*:\s*'([^']+)'/g)) {
        assert.ok(existsSync(path.join(RESOURCES, file)), `${file} missing`);
        assert.ok(!manifest.content_scripts[0].js.includes(file));
    }
    // MAIN_MODULE_SCOPES must mirror each world:'main' entry's catalog
    // urlPrefixes so background.js enforces the same page scope.
    const sm = bg.match(/MAIN_MODULE_SCOPES\s*=\s*\{([^}]*)\}/);
    assert.ok(sm, 'background.js must declare MAIN_MODULE_SCOPES');
    for (const entry of ctx.atcCatalog) {
        if (entry.world !== 'main') continue;
        const em = sm[1].match(
            new RegExp(`'${entry.id}'\\s*:\\s*\\[([^\\]]*)\\]`)
        );
        assert.ok(em, `MAIN_MODULE_SCOPES missing ${entry.id}`);
        const prefixes = [...em[1].matchAll(/'([^']+)'/g)].map((x) => x[1]);
        const expected = Array.isArray(entry.urlPrefixes)
            ? entry.urlPrefixes.map(String)
            : [];
        assert.equal(
            prefixes.join('\n'),
            expected.join('\n'),
            `${entry.id} scope drift`
        );
    }
});

test('release workflow ships THIRD_PARTY_LICENSES.txt in every archive', () => {
    const yml = readFileSync(
        path.resolve(RESOURCES, '../../.github/workflows/release.yml'),
        'utf8'
    );
    // Both package steps must stage the notice into the archive.
    assert.match(
        yml,
        /cp src\/resources\/THIRD_PARTY_LICENSES\.txt stage\//,
        'unix package step must copy the notice into stage/'
    );
    assert.match(
        yml,
        /tar -czf "atc-\$\{TAG\}-\$\{\{ matrix\.target \}\}\.tar\.gz" -C stage atc THIRD_PARTY_LICENSES\.txt/,
        'tar.gz archive must contain the notice'
    );
    assert.match(
        yml,
        /Copy-Item src\/resources\/THIRD_PARTY_LICENSES\.txt stage\//,
        'windows package step must copy the notice into stage/'
    );
    assert.match(
        yml,
        /Compress-Archive -Path stage\/atc\.exe, stage\/THIRD_PARTY_LICENSES\.txt/,
        'zip archive must contain the notice'
    );
    // The notice itself must exist where both steps read it.
    assert.ok(
        existsSync(path.join(RESOURCES, 'THIRD_PARTY_LICENSES.txt')),
        'THIRD_PARTY_LICENSES.txt missing from resources'
    );
});

test('every behavior file registers or stays side-effect free at load', () => {
    const ctx = makeContext();
    const manifest = JSON.parse(load('manifest.json'));
    const files = [
        ...manifest.content_scripts[0].js.filter((f) => f.startsWith('modules/')),
        ...readdirSync(path.join(RESOURCES, 'main'))
            .filter((f) => f.endsWith('.js'))
            .map((f) => `main/${f}`),
    ];
    for (const file of files) {
        assert.doesNotThrow(
            () => vm.runInContext(load(file), ctx, { filename: file }),
            `${file} threw at load time`
        );
    }

    // Isolated-world modules must register via atcModules; MAIN-world
    // files must register via window.__atcMainModules and must not
    // touch atcModules or chrome.* APIs.
    const registry = new Set();
    const origRegister = ctx.atcModules.register;
    ctx.atcModules.register = (id, def) => {
        registry.add(id);
        return origRegister(id, def);
    };
    for (const file of files) {
        if (file.startsWith('modules/')) {
            vm.runInContext(load(file), ctx, { filename: file });
        }
    }
    const catalogIds = ctx.atcCatalog.map((e) => e.id);
    for (const id of catalogIds) {
        const entry = ctx.atcCatalog.find((e) => e.id === id);
        if (entry.world === 'main') {
            assert.ok(
                !registry.has(id),
                `MAIN-world module ${id} must not use atcModules`
            );
            const src = load(entryFile(entry));
            assert.ok(
                src.includes('__atcMainModules'),
                `MAIN-world module ${id} must register __atcMainModules`
            );
            assert.ok(
                !/chrome\.(runtime|storage|scripting)/.test(src),
                `MAIN-world module ${id} must not use chrome.* APIs`
            );
        } else {
            assert.ok(
                registry.has(id),
                `isolated module ${id} did not call atcModules.register`
            );
        }
    }
});

test('legacy dropdown-tasks/all-open settings migrate to problem-nav', async () => {
    // #859: the two retired modules merged into problem-nav. Stored
    // legacy flags map onto the new entry once, then the unknown ids
    // are dropped like any other stale key.
    const ctx = makeContext('/contests/abc351', {
        version: 1,
        modules: {
            'dropdown-tasks': { enabled: true },
            'all-open': { enabled: true },
        },
    });
    const settings = await ctx.atcSettings.load();
    // Values cross the vm realm boundary, so compare fields rather
    // than deepStrictEqual on the foreign-prototype object.
    assert.equal(settings.modules['problem-nav'].enabled, true);
    assert.equal(settings.modules['problem-nav'].mode, 'list-open');
    assert.equal(settings.modules['dropdown-tasks'], undefined);
    assert.equal(settings.modules['all-open'], undefined);

    const ctx2 = makeContext('/contests/abc351', {
        version: 1,
        modules: {
            'dropdown-tasks': { enabled: false },
            'all-open': { enabled: false },
        },
    });
    const settings2 = await ctx2.atcSettings.load();
    assert.equal(settings2.modules['problem-nav'].enabled, false);
    assert.equal(settings2.modules['problem-nav'].mode, 'list');

    // A missing legacy key means "never touched", i.e. the old
    // defaultEnabled: true — dropdown off + all-open absent still
    // migrates to an enabled list-open nav.
    const ctx2b = makeContext('/contests/abc351', {
        version: 1,
        modules: {
            'dropdown-tasks': { enabled: false },
        },
    });
    const settings2b = await ctx2b.atcSettings.load();
    assert.equal(settings2b.modules['problem-nav'].enabled, true);
    assert.equal(settings2b.modules['problem-nav'].mode, 'list-open');

    // An explicit problem-nav choice is never overwritten by stale
    // legacy keys.
    const ctx3 = makeContext('/contests/abc351', {
        version: 1,
        modules: {
            'problem-nav': { enabled: false, mode: 'list' },
            'all-open': { enabled: true },
        },
    });
    const settings3 = await ctx3.atcSettings.load();
    assert.equal(settings3.modules['problem-nav'].enabled, false);
    assert.equal(settings3.modules['problem-nav'].mode, 'list');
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
