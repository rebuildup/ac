// Contract tests for run-status matching/labeling (#857 re-audit):
// a problem is claimed through results AND live activities, two
// projects claiming the same problem is ambiguous (render nothing),
// unreachable projects never produce page chips, live jobs and
// completed results stay separate, and the official verdict is
// labeled as atc's record — never confused with a submission id.

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import vm from 'node:vm';

const SRC = readFileSync(
    path.resolve(
        path.dirname(fileURLToPath(import.meta.url)),
        '../../src/resources/modules/run-status.js'
    ),
    'utf8'
);

function loadModule() {
    const sandbox = {
        console,
        atcModules: { register() {} },
        document: {},
        window: { location: { pathname: '/contests/abc350/tasks' } },
        chrome: {},
        setInterval: () => 0,
        clearInterval: () => {},
    };
    sandbox.globalThis = sandbox;
    vm.createContext(sandbox);
    vm.runInContext(SRC, sandbox, { filename: 'run-status.js' });
    return sandbox.__atcRunStatus;
}

const rs = loadModule();

function entry(overrides = {}) {
    return {
        projectId: 'p1',
        account: 'user_a',
        reachable: true,
        dataAt: Date.now(),
        problems: [],
        activities: [],
        ...overrides,
    };
}

function result(problem, overrides = {}) {
    const [contest, task] = problem.split('/');
    return {
        problem,
        contest,
        task,
        updated_at_ms: Date.now(),
        test: null,
        submits: [],
        ...overrides,
    };
}

function activity(problem, overrides = {}) {
    return {
        pid: 1,
        seq: 0,
        kind: 'test',
        problem,
        stage: 'running_cases',
        progress: { done: 1, total: 3 },
        active: true,
        live: true,
        started_at_ms: Date.now(),
        updated_at_ms: Date.now(),
        source: 'cli',
        route: null,
        submission_id: null,
        failed: false,
        ...overrides,
    };
}

test('a live activity alone claims its problem (no result record needed)', () => {
    const byProblem = rs.collectMatches({
        entries: [entry({ activities: [activity('abc350/abc350_a')] })],
    });
    const m = byProblem.get('abc350/abc350_a');
    assert.ok(m);
    assert.equal(m.ambiguous, false);
    assert.equal(m.activities.length, 1);
    assert.equal(m.result, null);
});

test('two projects claiming the same problem is ambiguous', () => {
    const byProblem = rs.collectMatches({
        entries: [
            entry({
                projectId: 'p1',
                problems: [result('abc350/abc350_a')],
            }),
            entry({
                projectId: 'p2',
                activities: [activity('abc350/abc350_a')],
            }),
        ],
    });
    const m = byProblem.get('abc350/abc350_a');
    assert.ok(m);
    assert.equal(m.ambiguous, true);
    // Ambiguity must also poison the signature so a previously
    // rendered chip is removed rather than left stale.
    const sig = rs.snapshotSignature(byProblem);
    assert.ok(!sig.includes('abc350/abc350_a'));
});

test('unreachable projects never produce page matches', () => {
    const byProblem = rs.collectMatches({
        entries: [
            entry({
                reachable: false,
                problems: [result('abc350/abc350_a')],
                activities: [activity('abc350/abc350_a')],
            }),
        ],
    });
    assert.equal(byProblem.size, 0);
});

test('live jobs and completed results render as separate parts', () => {
    const byProblem = rs.collectMatches({
        entries: [
            entry({
                problems: [
                    result('abc350/abc350_a', {
                        test: {
                            all_pass: true,
                            updated_at_ms: Date.now(),
                            cases: [{ case: 1, verdict: 'AC', pass: true, elapsed_ms: 3 }],
                        },
                        submits: [
                            {
                                submission_id: '12345',
                                verdict: 'AC',
                                exec_ms: 12,
                                route: 'extension_turnstile',
                                language: 'Rust',
                                url: null,
                                elapsed_ms: 5,
                                at_ms: Date.now(),
                            },
                        ],
                    }),
                ],
                activities: [activity('abc350/abc350_a', { kind: 'submit' })],
            }),
        ],
    });
    const parts = rs.problemParts(byProblem.get('abc350/abc350_a'));
    assert.ok(parts.some((p) => p.includes('実行中')));
    assert.ok(parts.some((p) => p.includes('サンプル')));
    assert.ok(parts.some((p) => p.includes('最終判定 AC')));
    // The submission id itself is never presented as a verdict.
    assert.ok(!parts.some((p) => p.includes('12345')));
});

test('signature is stable across no-op polls but changes on real state', () => {
    const live = {
        entries: [entry({ activities: [activity('abc350/abc350_a')] })],
    };
    const s1 = rs.snapshotSignature(rs.collectMatches(live));
    // A fresh dataAt (every successful poll advances it) must not
    // change the signature — otherwise open details/focus die.
    const live2 = {
        entries: [
            entry({
                dataAt: Date.now() + 60_000,
                activities: [activity('abc350/abc350_a')],
            }),
        ],
    };
    const s2 = rs.snapshotSignature(rs.collectMatches(live2));
    assert.equal(s1, s2);
    // Progress advancing IS a real change.
    const live3 = {
        entries: [
            entry({
                activities: [
                    activity('abc350/abc350_a', {
                        progress: { done: 2, total: 3 },
                    }),
                ],
            }),
        ],
    };
    const s3 = rs.snapshotSignature(rs.collectMatches(live3));
    assert.notEqual(s1, s3);
    // Job going non-live disappears from the signature.
    const done = {
        entries: [
            entry({
                activities: [activity('abc350/abc350_a', { live: false, active: false })],
            }),
        ],
    };
    const s4 = rs.snapshotSignature(rs.collectMatches(done));
    assert.notEqual(s3, s4);
});
