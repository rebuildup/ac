// TTL contract tests for the ac-predictor Cache class (#847).
// The class lives inside runAcPredictor() and is not exported, so the
// test extracts the exact `class Cache { ... }` source from the shipped
// module file and evaluates it — a drift in the real code changes what
// is tested. Time is controlled by stubbing Date.now.

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import vm from 'node:vm';

const MODULE = path.resolve(
    path.dirname(fileURLToPath(import.meta.url)),
    '../../src/resources/modules/ac-predictor.js'
);

function loadCacheClass() {
    const src = readFileSync(MODULE, 'utf8');
    const match = src.match(/class Cache \{[\s\S]*?\n\}/);
    assert.ok(match, 'Cache class not found in ac-predictor.js');
    const context = vm.createContext({ Date, Map });
    return vm.runInContext(`${match[0]}; Cache`, context);
}

function withNow(now, fn) {
    const original = Date.now;
    Date.now = () => now;
    try {
        return fn();
    } finally {
        Date.now = original;
    }
}

test('unregistered key: has() false, get() returns undefined, maps stay empty', () => {
    const Cache = loadCacheClass();
    const cache = new Cache(1000);
    assert.equal(cache.has('missing'), false);
    assert.equal(cache.get('missing'), undefined);
    assert.equal(cache.cacheExpires.size, 0);
    assert.equal(cache.cacheData.size, 0);
});

test('fresh entry: has() true and get() returns the stored value', () => {
    const Cache = loadCacheClass();
    const cache = new Cache(1000);
    withNow(5000, () => cache.set('k', { v: 1 }));
    withNow(5999, () => {
        assert.equal(cache.has('k'), true);
        assert.deepEqual(cache.get('k'), { v: 1 });
    });
});

test('boundary: entry is still valid exactly at the expiry instant', () => {
    const Cache = loadCacheClass();
    const cache = new Cache(1000);
    withNow(5000, () => cache.set('k', 'v'));
    // expire = 6000; Date.now() <= expire keeps the entry valid.
    withNow(6000, () => {
        assert.equal(cache.has('k'), true);
        assert.equal(cache.get('k'), 'v');
    });
});

test('expiry between has() and get() returns undefined instead of throwing', () => {
    const Cache = loadCacheClass();
    const cache = new Cache(1000);
    withNow(5000, () => cache.set('k', 'v'));
    withNow(5999, () => assert.equal(cache.has('k'), true));
    withNow(6001, () => assert.equal(cache.get('k'), undefined));
});

test('expired entry: has() false, get() returns undefined, both maps evict the key', () => {
    const Cache = loadCacheClass();
    const cache = new Cache(1000);
    withNow(5000, () => cache.set('k', 'old'));
    withNow(6001, () => {
        assert.equal(cache.has('k'), false);
        assert.equal(cache.get('k'), undefined);
        assert.equal(cache.cacheExpires.has('k'), false);
        assert.equal(cache.cacheData.has('k'), false);
    });
});

test('after re-set: has() true again with the new value and extended expiry', () => {
    const Cache = loadCacheClass();
    const cache = new Cache(1000);
    withNow(5000, () => cache.set('k', 'old'));
    withNow(6001, () => {
        assert.equal(cache.has('k'), false);
        cache.set('k', 'new');
        assert.equal(cache.has('k'), true);
        assert.equal(cache.get('k'), 'new');
    });
    // New expiry is 7001 — still valid at 7000, expired at 7002.
    withNow(7000, () => assert.equal(cache.has('k'), true));
    withNow(7002, () => assert.equal(cache.has('k'), false));
});

test('every cache fetch path reads through get() so expired entries refetch', () => {
    const src = readFileSync(MODULE, 'utf8');
    const names = [...src.matchAll(/const (cache\$?\d*) = new Cache\(/g)].map(
        (m) => m[1]
    );
    assert.ok(names.length >= 4, `expected >=4 Cache instances, got ${names.length}`);
    for (const name of names) {
        const start = src.indexOf(`let data = ${name}.get(`);
        assert.notEqual(start, -1, `${name} fetch path must read through get()`);
        const block = src.slice(start, start + 800);
        assert.match(block, /if \(data === undefined\)/, `${name} must refetch on a cache miss`);
        assert.match(block, /await fetch\(/, `${name} must fetch on a cache miss`);
    }
});

test('expired keys in sibling caches do not affect live entries', () => {
    const Cache = loadCacheClass();
    const a = new Cache(100);
    const b = new Cache(100);
    withNow(0, () => {
        a.set('k', 'a0');
        b.set('k', 'b0');
    });
    withNow(50, () => {
        a.set('k', 'a1'); // refreshes only a's expiry to 150
    });
    withNow(120, () => {
        assert.equal(a.has('k'), true);
        assert.equal(a.get('k'), 'a1');
        assert.equal(b.has('k'), false); // b expired at 100
        assert.equal(b.get('k'), undefined);
    });
});
