// Watches the requests pages make for playlists and video files, and keeps
// a list per tab for the popup. Links go to reelgene when the user picks one
// in the popup, and by themselves from one tab only: a page reelgene opened
// itself, whose address carries reelgene's token (`awaitedToken`). reelgene
// lists those for the user and queues nothing by itself.

import {
  AWAIT_MS,
  awaitedToken,
  byPage,
  classify,
  HOST,
  keyOf,
  MAX_OFFERS,
  MAX_TITLE,
  nameOf,
  offerMessage,
  originHeaders,
  pageOf,
  remember,
  sizeOf,
  withoutFrame,
} from "./sniff.js";

// Firefox's `browser` returns promises everywhere; Chrome's `chrome` does in
// Manifest V3.
const api = globalThis.browser ?? chrome;

// Requests a player makes; pages, scripts and pictures never hold a video.
const TYPES = ["xmlhttprequest", "media", "other"];
const ALL = { urls: ["<all_urls>"] };

// Where each pending request came from, until its response arrives. In
// memory only: a service worker that sleeps mid-request loses a Referer, no
// more. Requests that never end are forgotten past this many.
const origins = new Map();
const MAX_PENDING = 1000;

// Requests made by a page that is not the one the tab shows: one being
// prerendered, one being left, one kept in the back/forward cache. Chrome
// says which (`documentLifecycle`); Firefox does not, and is taken as is.
const elsewhere = (d) => ["prerender", "pending_deletion", "cached"].includes(d.documentLifecycle);

// Chrome hides Referer and Origin from listeners without extraHeaders;
// Firefox shows them, and refuses the option it does not know.
const EXTRA = api.webRequest.OnBeforeSendHeadersOptions?.EXTRA_HEADERS ? ["extraHeaders"] : [];

api.webRequest.onBeforeSendHeaders.addListener(
  (d) => {
    if (d.tabId < 0) return;
    const headers = originHeaders(d.requestHeaders);
    if (!headers.referer && !headers.origin) return;
    origins.set(d.requestId, headers);
    if (origins.size > MAX_PENDING) origins.delete(origins.keys().next().value);
  },
  { ...ALL, types: TYPES },
  ["requestHeaders", ...EXTRA],
);

api.webRequest.onHeadersReceived.addListener(
  (d) => {
    const headers = origins.get(d.requestId) || {};
    origins.delete(d.requestId);
    if (d.tabId < 0 || elsewhere(d)) return;
    const response = d.responseHeaders || [];
    const type = response.find((h) => h.name.toLowerCase() === "content-type")?.value;
    const kind = classify({ url: d.url, status: d.statusCode, type, size: sizeOf(response) });
    // The frame it came from, and that frame's parent, go when the frame
    // loads another page (`withoutFrame`).
    const frame = { frame: d.frameId, parent: d.parentFrameId };
    if (kind) found(d.tabId, { kind, url: d.url, ...headers, ...frame });
  },
  { ...ALL, types: TYPES },
  ["responseHeaders"],
);

api.webRequest.onErrorOccurred.addListener((d) => origins.delete(d.requestId), ALL);

// A page that takes the tab's place starts a new list: another address, the
// same one reloaded, one back from the cache. Only once it is there: until
// then the page being left still plays and fetches, and what it finds would
// outlive it. A page prerendered in the background takes nothing's place.
api.webNavigation.onCommitted.addListener((d) => {
  if (d.tabId < 0 || d.documentLifecycle === "prerender") return;
  if (d.frameId === 0) {
    forget(d.tabId);
    leave(d.tabId, d.url);
  } else {
    forgetFrame(d.tabId, d.frameId);
  }
});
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
  if (!info.url) return;
  change(tabId, () => watch(tabId, info.url));
  // Another address without a new page: its count is of other links.
  change(tabId, () => recount(tabId));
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
    // Refused: a token reelgene never issued (a page can write one into its
    // own address) or no longer waits for. Asking again would not change
    // that, so the tab stops offering.
    if (reply && !reply.ok) {
      console.warn("reelgene did not take the offer:", reply.error);
      await api.storage.session.remove(aKey);
    }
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
      page: pageOf(tab.url || ""),
      title: (tab.title || "").slice(0, MAX_TITLE),
      at: Date.now(),
    };
    const next = remember(list, entry);
    await api.storage.session.set({ [key]: next });
    await badge(tabId, byPage(next, tab.url || "").here.length);
    await offerSoon(tabId);
  });
}

function forgetFrame(tabId, frameId) {
  change(tabId, async () => {
    const key = tabKey(tabId);
    const list = (await api.storage.session.get(key))[key] || [];
    const next = withoutFrame(list, frameId);
    if (next.length === list.length) return;
    await api.storage.session.set({ [key]: next });
    await recount(tabId);
  });
}

/// The badge counts the links of the page the tab shows (`byPage`).
async function recount(tabId) {
  const key = tabKey(tabId);
  const list = (await api.storage.session.get(key))[key] || [];
  const tab = await api.tabs.get(tabId).catch(() => null);
  if (tab) await badge(tabId, byPage(list, tab.url || "").here.length);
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
