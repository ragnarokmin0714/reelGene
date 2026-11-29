// Watches the requests pages make for playlists and video files, and keeps
// a list per tab for the popup. Links go to reelgene when the user picks one
// in the popup, and by themselves from one tab only: a page reelgene opened
// itself, whose address carries reelgene's token (`awaitedToken`). reelgene
// lists those for the user and queues nothing by itself.

import {
  AWAIT_MS,
  awaitedToken,
  classify,
  HOST,
  keyOf,
  MAX_OFFERS,
  nameOf,
  offerMessage,
  originHeaders,
  remember,
  sizeOf,
} from "./sniff.js";

// Firefox's `browser` returns promises everywhere; Chrome's `chrome` does in
// Manifest V3.
const api = globalThis.browser ?? chrome;

// Requests a player makes; pages, scripts and pictures never hold a video.
const TYPES = ["xmlhttprequest", "media", "other"];
const ALL = { urls: ["<all_urls>"] };

// Where each pending request came from, until its response arrives. In
// memory only: a service worker that sleeps mid-request loses a Referer, no
// more.
const origins = new Map();

// Chrome hides Referer and Origin from listeners without extraHeaders;
// Firefox shows them, and refuses the option it does not know.
const EXTRA = api.webRequest.OnBeforeSendHeadersOptions?.EXTRA_HEADERS ? ["extraHeaders"] : [];

api.webRequest.onBeforeSendHeaders.addListener(
  (d) => {
    if (d.tabId < 0) return;
    const headers = originHeaders(d.requestHeaders);
    if (headers.referer || headers.origin) origins.set(d.requestId, headers);
  },
  { ...ALL, types: TYPES },
  ["requestHeaders", ...EXTRA],
);

api.webRequest.onHeadersReceived.addListener(
  (d) => {
    const headers = origins.get(d.requestId) || {};
    origins.delete(d.requestId);
    if (d.tabId < 0) return;
    const response = d.responseHeaders || [];
    const type = response.find((h) => h.name.toLowerCase() === "content-type")?.value;
    const kind = classify({ url: d.url, status: d.statusCode, type, size: sizeOf(response) });
    if (kind) found(d.tabId, { kind, url: d.url, ...headers });
  },
  { ...ALL, types: TYPES },
  ["responseHeaders"],
);

api.webRequest.onErrorOccurred.addListener((d) => origins.delete(d.requestId), ALL);

// A new web page in the tab starts a new list.
api.webRequest.onBeforeRequest.addListener(
  (d) => {
    forget(d.tabId);
    leave(d.tabId, d.url);
  },
  { urls: ["http://*/*", "https://*/*"], types: ["main_frame"] },
);
api.tabs.onRemoved.addListener((tabId) => {
  forget(tabId);
  change(tabId, () => api.storage.session.remove(awaitKey(tabId)));
});

// A tab reelgene opened: its token, read from the address it was opened at
// (a fragment never reaches the web server).
const awaitKey = (tabId) => `await:${tabId}`;
api.tabs.onCreated.addListener((tab) => {
  const url = tab.pendingUrl || tab.url;
  if (url) change(tab.id, () => watch(tab.id, url));
});
api.tabs.onUpdated.addListener((tabId, info) => {
  if (info.url) change(tabId, () => watch(tabId, info.url));
});

async function watch(tabId, url) {
  const token = awaitedToken(url);
  if (!token) return;
  const key = awaitKey(tabId);
  const waited = (await api.storage.session.get(key))[key];
  if (waited?.token === token) return;
  const host = new URL(url).host;
  await api.storage.session.set({ [key]: { token, host, at: Date.now(), offers: 0 } });
}

// Once it has offered, a tab that goes on to another site is the user
// browsing on: that is not sent. Before, the page may still be redirecting.
function leave(tabId, url) {
  if (tabId < 0) return;
  change(tabId, async () => {
    const key = awaitKey(tabId);
    const waited = (await api.storage.session.get(key))[key];
    if (waited && waited.offers > 0 && new URL(url).host !== waited.host) {
      await api.storage.session.remove(key);
    }
  });
}

// A player loads its advert, then the video: one offer once its requests
// settle, another if more come.
const OFFER_DELAY_MS = 3000;
const timers = new Map();

async function offerSoon(tabId) {
  const key = awaitKey(tabId);
  const waited = (await api.storage.session.get(key))[key];
  if (!waited || Date.now() - waited.at > AWAIT_MS || waited.offers >= MAX_OFFERS) return;
  clearTimeout(timers.get(tabId));
  timers.set(
    tabId,
    setTimeout(() => change(tabId, () => offer(tabId)), OFFER_DELAY_MS),
  );
}

async function offer(tabId) {
  timers.delete(tabId);
  const [aKey, lKey] = [awaitKey(tabId), tabKey(tabId)];
  const got = await api.storage.session.get([aKey, lKey]);
  const waited = got[aKey];
  const links = got[lKey] || [];
  if (!waited || links.length === 0) return;
  await api.storage.session.set({ [aKey]: { ...waited, offers: waited.offers + 1 } });
  const tab = await api.tabs.get(tabId).catch(() => null);
  try {
    const reply = await api.runtime.sendNativeMessage(
      HOST,
      offerMessage(waited.token, tab?.title, links),
    );
    if (!reply?.ok) console.warn("reelgene did not take the offer:", reply?.error);
  } catch (err) {
    console.warn("reelgene could not be reached:", err);
  }
}

// One change at a time per tab, so two links found together both stay.
const queues = new Map();
function change(tabId, fn) {
  const next = (queues.get(tabId) || Promise.resolve()).then(fn).catch(console.error);
  queues.set(tabId, next);
  return next;
}

export const tabKey = (tabId) => `tab:${tabId}`;

function found(tabId, link) {
  change(tabId, async () => {
    const tab = await api.tabs.get(tabId).catch(() => null);
    if (!tab) return;
    const key = tabKey(tabId);
    const list = (await api.storage.session.get(key))[key] || [];
    const entry = {
      ...link,
      key: keyOf(link.url),
      name: nameOf(link.url),
      title: tab.title || "",
      at: Date.now(),
    };
    const next = remember(list, entry);
    await api.storage.session.set({ [key]: next });
    await badge(tabId, next.length);
    await offerSoon(tabId);
  });
}

function forget(tabId) {
  if (tabId < 0) return;
  change(tabId, async () => {
    await api.storage.session.remove(tabKey(tabId));
    await badge(tabId, 0);
  });
}

async function badge(tabId, count) {
  try {
    await api.action.setBadgeBackgroundColor({ tabId, color: "#2563EB" });
    await api.action.setBadgeText({ tabId, text: count ? String(count) : "" });
  } catch {
    // The tab closed meanwhile.
  }
}
