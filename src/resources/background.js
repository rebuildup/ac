// ac bridge service worker.
//
// - Badge status on atcoder.jp tabs (session present / anonymous).
// - Loopback relay: content scripts ask the worker to fetch the local
//   bridge so requests carry the extension origin (host_permissions
//   cover http://127.0.0.1/*).
// - Wakes on atcoder.jp tab activity for immediate badge updates.

const BADGE = {
  synced: { text: "AC", color: "#2da44e" },
  anonymous: { text: "--", color: "#6e7781" },
  unknown: { text: "?", color: "#bf8700" },
};

async function badgeFor(tabId) {
  try {
    const cookies = await chrome.cookies.getAll({
      domain: "atcoder.jp",
      name: "REVEL_SESSION",
    });
    const state = cookies.length > 0 ? "synced" : "anonymous";
    await chrome.action.setBadgeText({ tabId, text: BADGE[state].text });
    await chrome.action.setBadgeBackgroundColor({
      tabId,
      color: BADGE[state].color,
    });
  } catch {
    await chrome.action.setBadgeText({ tabId, text: BADGE.unknown.text });
    await chrome.action.setBadgeBackgroundColor({
      tabId,
      color: BADGE.unknown.color,
    });
  }
}

chrome.tabs.onUpdated.addListener((tabId, changeInfo, tab) => {
  if (changeInfo.status !== "complete") return;
  if (tab.url && tab.url.startsWith("https://atcoder.jp/")) {
    badgeFor(tabId);
  }
});

chrome.tabs.onActivated.addListener(({ tabId }) => {
  chrome.tabs.get(tabId, (tab) => {
    if (tab.url && tab.url.startsWith("https://atcoder.jp/")) {
      badgeFor(tabId);
    }
  });
});

// Loopback fetch relay for content scripts.
chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
  if (!message || message.type !== "ac-bridge-fetch") return false;
  const { url, options } = message;
  fetch(url, options)
    .then(async (response) => {
      const text = await response.text();
      sendResponse({
        ok: true,
        status: response.status,
        body: text,
      });
    })
    .catch((error) => {
      sendResponse({ ok: false, error: String(error) });
    });
  return true; // async response
});
