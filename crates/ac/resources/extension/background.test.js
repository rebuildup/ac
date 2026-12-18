// Contract tests for the ac AtCoder session bridge background worker
// (ADR-0018). Run with `bun test crates/ac/resources/extension/`.
//
// The chrome.* surface is mocked before import so the worker's top-level
// listener registration and pairing state machine can be driven
// deterministically. These tests pin the expiry boundary: pairing state
// must stop handling the REVEL_SESSION cookie once the bridge is gone.

'use strict';

const pairingStore = new Map();
const messageListeners = [];
const cookieChangeListeners = [];
let cookieReads = 0;
let cookieValue = 'session-cookie-value';
let cookieSerial = 0;
let fetchImpl = async () => {
    throw new TypeError('unreachable');
};

globalThis.chrome = {
    storage: {
        session: {
            get: async (key) => ({ [key]: pairingStore.get(key) }),
            set: async (entries) => {
                for (const [key, value] of Object.entries(entries)) {
                    pairingStore.set(key, value);
                }
            },
            remove: async (key) => {
                pairingStore.delete(key);
            },
        },
    },
    cookies: {
        get: async () => {
            cookieReads += 1;
            return cookieValue ? { value: cookieValue } : null;
        },
        onChanged: {
            addListener: (fn) => cookieChangeListeners.push(fn),
        },
    },
    runtime: {
        onMessage: {
            addListener: (fn) => messageListeners.push(fn),
        },
    },
};

globalThis.fetch = (...args) => fetchImpl(...args);

await import('./background.js');

const PAIRING_KEY = 'ac.login.pairing';
const TOKEN = 'a'.repeat(48);

function sendMessage(message) {
    for (const listener of messageListeners) {
        listener(message, {}, () => {});
    }
}

function flush() {
    return new Promise((resolve) => setTimeout(resolve, 0));
}

async function pair(overrides = {}) {
    sendMessage({
        type: 'ac-login-pairing',
        port: 43123,
        token: TOKEN,
        ...overrides,
    });
    await flush();
    await flush();
}

function storedPairing() {
    return pairingStore.get(PAIRING_KEY);
}

function rejectCandidate() {
    fetchImpl = async () =>
        new Response(JSON.stringify({ accepted: false, reason: 'session rejected' }), {
            status: 200,
        });
}

beforeEach(() => {
    pairingStore.clear();
    cookieReads = 0;
    // The worker dedupes delivered cookie values in memory; a fresh value
    // per test keeps deliveries independent.
    cookieSerial += 1;
    cookieValue = `session-cookie-value-${cookieSerial}`;
    fetchImpl = async () => {
        throw new TypeError('unreachable');
    };
});

describe('pairing state lifetime', () => {
    test('CLI-issued expiresAt is stored verbatim (capped by receipt TTL)', async () => {
        rejectCandidate();
        const expiresAt = Date.now() + 10 * 60 * 1000;
        await pair({ expiresAt });
        expect(storedPairing().expiresAt).toBe(expiresAt);
    });

    test('missing expiresAt falls back to the bounded receipt TTL', async () => {
        rejectCandidate();
        const before = Date.now();
        await pair({ expiresAt: undefined });
        const expiresAt = storedPairing().expiresAt;
        expect(expiresAt).toBeGreaterThan(before + 14 * 60 * 1000);
        expect(expiresAt).toBeLessThanOrEqual(Date.now() + 15 * 60 * 1000);
    });

    test('an already-expired expiresAt is never revived by the TTL fallback', async () => {
        rejectCandidate();
        await pair({ expiresAt: Date.now() - 1000 });
        // readPairing treats it as dead and clears it rather than
        // extending lifetime via the receipt-TTL fallback.
        expect(storedPairing()).toBeUndefined();
    });
});

describe('secret handling stops when the bridge ends', () => {
    test('unreachable bridge revokes pairing so later cookie changes read nothing', async () => {
        await pair({ expiresAt: Date.now() + 10 * 60 * 1000 });
        // The hello report hit the dead port and revoked pairing
        // before the cookie store was ever read.
        expect(cookieReads).toBe(0);
        expect(storedPairing()).toBeUndefined();
        // A later cookie change must not touch the cookie store at all.
        for (const listener of cookieChangeListeners) {
            listener({
                cookie: {
                    name: 'REVEL_SESSION',
                    domain: '.atcoder.jp',
                    value: 'rotated',
                },
            });
        }
        await flush();
        await flush();
        expect(cookieReads).toBe(0);
        expect(storedPairing()).toBeUndefined();
    });

    test('accepted:false keeps pairing for the next cookie change', async () => {
        rejectCandidate();
        await pair({ expiresAt: Date.now() + 10 * 60 * 1000 });
        expect(storedPairing()).toBeDefined();
    });

    test('accepted handoff clears pairing', async () => {
        fetchImpl = async () =>
            new Response(JSON.stringify({ accepted: true }), { status: 200 });
        await pair({ expiresAt: Date.now() + 10 * 60 * 1000 });
        expect(storedPairing()).toBeUndefined();
    });
});
