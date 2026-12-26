// Regression tests for scripts/check-js.sh (#848): every
// *.js file under the scanned directory must be syntax-checked.
// `node --check` inspects only its first file argument, so the old
// `xargs -0 node --check` pipeline silently skipped later files.
// Fixtures are created in tmp dirs; the script sorts matches so the
// valid files always precede the invalid one and a first-argument-only
// check would pass.

import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, writeFileSync, mkdirSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const SCRIPT = path.join(ROOT, 'scripts/check-js.sh');

function fixture(files) {
    const dir = mkdtempSync(path.join(tmpdir(), 'atc-jscheck-'));
    for (const [name, content] of Object.entries(files)) {
        const p = path.join(dir, name);
        mkdirSync(path.dirname(p), { recursive: true });
        writeFileSync(p, content);
    }
    return dir;
}

function run(dir) {
    try {
        execFileSync('bash', [SCRIPT, dir], { stdio: 'pipe' });
        return 0;
    } catch (error) {
        return error.status ?? 1;
    }
}

const VALID = 'const ok = 1;\n';
const INVALID = 'const broken = ;\n';

test('all valid files (including names with spaces) exit 0', () => {
    const dir = fixture({
        'a-valid.js': VALID,
        'with space.js': VALID,
        'nested/deep file.js': VALID,
    });
    try {
        assert.equal(run(dir), 0);
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
});

test('invalid file after valid files exits non-zero', () => {
    const files = {};
    for (let i = 0; i < 8; i += 1) files[`a-valid-${i}.js`] = VALID;
    files['z-broken.js'] = INVALID;
    const dir = fixture(files);
    try {
        assert.notEqual(run(dir), 0);
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
});

test('invalid file whose name contains spaces exits non-zero', () => {
    const dir = fixture({
        'a-valid.js': VALID,
        'bad name.js': INVALID,
    });
    try {
        assert.notEqual(run(dir), 0);
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
});

test('directory with no js files exits 0', () => {
    const dir = fixture({ 'readme.txt': 'not js\n' });
    try {
        assert.equal(run(dir), 0);
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
});

test('missing directory exits non-zero', () => {
    const dir = fixture({ 'a.js': VALID });
    try {
        assert.notEqual(run(path.join(dir, 'missing')), 0);
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
});
