// ac bridge content script (runs on https://atcoder.jp/*).
//
//  1. Login pairing: URL hash `#ac-login=<port>.<token>.<expiresAtMs>`
//     → read REVEL_SESSION via chrome.cookies and POST /auth/import.
//  2. Turnstile relay: poll /auth/turnstile/poll and answer pending
//     mint requests with a rendered Turnstile widget.
//
// Bridge credentials persist in chrome.storage.local; fetches go
// through the service worker (ac-bridge-fetch) so they carry the
// extension origin.

const STORAGE_KEY = "acBridge";
const POLL_MS = 1500;

async function loadBridge() {
  const stored = await chrome.storage.local.get(STORAGE_KEY);
  const creds = stored[STORAGE_KEY];
  if (!creds || !creds.port || !creds.token) return null;
  if (creds.expiresAtMs && Date.now() > creds.expiresAtMs) return null;
  return creds;
}

async function saveBridge(creds) {
  await chrome.storage.local.set({ [STORAGE_KEY]: creds });
}

function bridgeFetch(creds, path, options = {}) {
  const url = `http://127.0.0.1:${creds.port}${path}`;
  const headers = {
    ...(options.headers || {}),
    authorization: `Bearer ${creds.token}`,
  };
  return new Promise((resolve) => {
    chrome.runtime.sendMessage(
      { type: "ac-bridge-fetch", url, options: { ...options, headers } },
      (response) => resolve(response || { ok: false }),
    );
  });
}

async function postJson(creds, path, body) {
  return bridgeFetch(creds, path, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
}

async function handlePairing() {
  const hash = location.hash || "";
  const marker = "ac-login=";
  const at = hash.indexOf(marker);
  if (at < 0) return;
  const value = hash.slice(at + marker.length).split("&")[0];
  const [port, token, expires] = value.split(".");
  if (!port || !token) return;
  const creds = {
    port: Number(port),
    token,
    expiresAtMs: Number(expires) || 0,
  };
  await saveBridge(creds);
  history.replaceState(null, "", location.pathname + location.search);

  const cookie = await chrome.cookies.get({
    url: "https://atcoder.jp/",
    name: "REVEL_SESSION",
  });
  if (!cookie || !cookie.value) return;
  const deliver = () =>
    postJson(creds, "/auth/import", { session: cookie.value });
  let response = await deliver();
  if (!response.ok || response.status >= 400) {
    await new Promise((r) => setTimeout(r, 1500));
    response = await deliver();
  }
}

// --- Turnstile relay -------------------------------------------------

let turnstileBusy = false;

async function pollTurnstile(creds) {
  if (turnstileBusy) return;
  const response = await bridgeFetch(creds, "/auth/turnstile/poll");
  if (!response.ok || response.status === 204) return;
  let data = null;
  try {
    data = JSON.parse(response.body);
  } catch {
    return;
  }
  if (!data || !data.id) return;
  turnstileBusy = true;
  try {
    const token = await mintTurnstile(data.id);
    if (token) {
      await postJson(creds, "/auth/turnstile/result", {
        id: data.id,
        token,
      });
    }
  } finally {
    turnstileBusy = false;
  }
}

function mintTurnstile(_requestId) {
  return new Promise((resolve) => {
    const sitekey = document
      .querySelector("[data-sitekey]")
      ?.getAttribute("data-sitekey");
    if (!sitekey) {
      resolve(null);
      return;
    }
    const container = document.createElement("div");
    container.style.display = "none";
    document.body.appendChild(container);
    const timer = setTimeout(() => done(null), 60_000);
    function done(token) {
      clearTimeout(timer);
      container.remove();
      resolve(token || null);
    }
    const script = document.createElement("script");
    script.src =
      "https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit";
    script.async = true;
    script.onload = () => {
      window.turnstile.render(container, {
        sitekey,
        callback: done,
        "error-callback": () => done(null),
        "timeout-callback": () => done(null),
      });
    };
    script.onerror = () => {
      clearTimeout(timer);
      container.remove();
      resolve(null);
    };
    document.head.appendChild(script);
  });
}

async function main() {
  await handlePairing();
  const creds = await loadBridge();
  if (!creds) return;
  setInterval(async () => {
    const current = await loadBridge();
    if (current) pollTurnstile(current);
  }, POLL_MS);
}

main().catch(() => {});
