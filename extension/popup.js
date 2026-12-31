// The list of video links found in the current tab, each with a button that
// hands it to reelgene through Native Messaging. reelgene measures the
// playlists of the page the tab shows, so its video comes first and adverts,
// previews and other versions of it are set apart (`arrange`); links found
// on pages the tab showed before are set apart too (`byPage`). The page's own
// address can be handed over instead (`readPage`), for what its requests do
// not tell.

import { pictures } from "./pictures.js";
import {
  arrange,
  awaitedToken,
  byPage,
  clock,
  extensionVersion,
  fitting,
  folderOf,
  HOST,
  hostTrouble,
  pageToRead,
  sent,
  sentPage,
} from "./sniff.js";

// Firefox's `browser` returns promises everywhere; Chrome's `chrome` does in
// Manifest V3.
const api = globalThis.browser ?? chrome;

const t = (key, ...subs) => api.i18n.getMessage(key, subs) || key;
/// Where reelgene answered from last (`hello`'s `program`), kept in the
/// browser's storage on this machine: told once the browser cannot find it.
const LAST_PROGRAM = "lastProgram";
const $ = (id) => document.getElementById(id);

for (const el of document.querySelectorAll("[data-i18n]")) {
  el.textContent = t(el.dataset.i18n);
}

/// One message to reelgene, one reply back. A reelgene the browser cannot
/// find or start (`hostTrouble`) needs setting up, or opening once where it
/// was moved to, not retrying; and it logged nothing, never having run. Any
/// other failure of the browser's own ("Error when communicating with the
/// native messaging host") says nothing more: reelgene's log does, so point
/// there.
async function ask(message) {
  try {
    const reply = await api.runtime.sendNativeMessage(HOST, { v: 1, ...message });
    if (!reply) return { ok: false, error: t("noReply") };
    // Its own reason is in English, as in its log.
    return reply.ok ? reply : { ...reply, error: t("refused", reply.error || "") };
  } catch (err) {
    const text = String(err?.message || err);
    const trouble = hostTrouble(text);
    const help = { missing: "setUpHelp", unstarted: "unstartedHelp" }[trouble];
    return { ok: false, trouble, error: help ? t(help) : `${text} ${t("seeLog")}` };
  }
}

function showStatus(hello) {
  const status = $("status");
  const help = $("help");
  if (hello.ok) {
    if (typeof hello.program === "string" && hello.program) {
      api.storage.local.set({ [LAST_PROGRAM]: hello.program });
    }
    status.className = hello.running ? "status on" : "status";
    status.textContent = t(hello.running ? "open" : "closed");
    // reelgene rewrites these files when it is updated, but the browser
    // keeps running the ones it loaded until the extension is reloaded.
    if (hello.version && extensionVersion(hello.version) !== api.runtime.getManifest().version) {
      help.textContent = t("reloadNote", hello.version);
      help.hidden = false;
    }
    return;
  }
  status.className = "status off";
  status.textContent = t({ missing: "notSetUp", unstarted: "hostUnstarted" }[hello.trouble] || "hostError");
  help.textContent = hello.error;
  help.hidden = false;
  if (hello.trouble === "missing") showLastPlace();
}

/// Where reelgene was before it moved: a name to search for, a place to
/// remember by. No extension can pick a program or tell the browser where
/// it went; only reelgene opened from its new place can.
async function showLastPlace() {
  const last = (await api.storage.local.get(LAST_PROGRAM))[LAST_PROGRAM];
  if (typeof last !== "string" || !last) return;
  const where = $("where");
  where.textContent = t("lastPlace", folderOf(last));
  where.hidden = false;
}

/// Playlists reelgene is asked to measure: the newest ones.
const MAX_MEASURE = 20;

/// How long a button that sent something cannot be pressed again: the second
/// click of a double one would open a second window.
const PAUSE = 1000;

/// What reelgene took, in the note under its button: the button itself offers
/// to send again, so the word for it (Sent, Queued) stands out here.
function took(note, word, more) {
  const mark = document.createElement("b");
  mark.textContent = `✓ ${t(word)}`;
  note.className = "note";
  note.replaceChildren(mark, ` ${t(more)}`);
  note.hidden = false;
}

/// Hand `link` to reelgene when `button` is pressed, and say in `note` how
/// that went (`said`: the words for reelgene's answer). It then reads `again`
/// and works once more: reelgene's window can be closed by mistake, or the
/// button pressed by one, and nothing is downloaded before that window is
/// confirmed.
function sends(button, note, link, said, again) {
  button.addEventListener("click", async () => {
    const label = button.textContent;
    button.disabled = true;
    button.textContent = t("sending");
    const reply = await ask({ cmd: "add", links: [link] });
    if (reply.ok) {
      button.className = "done";
      button.textContent = again;
      took(note, ...said(reply));
      setTimeout(() => { button.disabled = false; }, PAUSE);
    } else {
      button.disabled = false;
      button.textContent = label;
      note.className = "note bad";
      note.textContent = reply.error;
      note.hidden = false;
    }
  });
}

/// The page itself, read by reelgene as an address pasted into it is. A site
/// that serves picture and sound in playlists of their own lists them here
/// as two videos, and one that plays pieces lists nothing; the page tells
/// what belongs together. The tab's title stays here: reelgene reads the
/// video's own.
function readPage(tabUrl) {
  const url = pageToRead(tabUrl);
  if (!url) return;
  sends($("read-page"), $("page-note"), { url }, sentPage, t("readAgain"));
  $("page").hidden = false;
}

function row(link, judged) {
  const li = document.createElement("li");
  const kind = document.createElement("span");
  kind.className = "kind";
  kind.textContent = t(link.kind);
  const what = document.createElement("div");
  what.className = "what";
  const name = document.createElement("div");
  name.className = "name";
  name.textContent = link.name;
  // Never the query string: signed links carry their credential there.
  name.title = link.key;
  const where = document.createElement("div");
  where.className = "where";
  const facts = [new URL(link.url).host];
  if (judged?.live) facts.push(t("live"));
  else if (judged?.secs) facts.push(clock(judged.secs));
  if (judged?.verdict === "version") facts.push(t("versionNote"));
  if (judged?.verdict === "short") facts.push(t("shortNote"));
  // What gave it away: an advert network's host, or a word in the address.
  if (judged?.verdict === "advert") facts.push(judged.why ? t("advertWhy", judged.why) : t("advertNote"));
  where.textContent = facts.join(" · ");
  what.append(name, where);
  const button = document.createElement("button");
  button.textContent = t("download");
  const note = document.createElement("div");
  note.className = "note";
  note.hidden = true;
  const { url, title, referer, origin } = link;
  sends(button, note, { url, title, referer, origin }, sent, t("downloadAgain"));
  li.append(kind, what, button, note);
  return li;
}

function show(links, judged) {
  const { main, aside } = arrange(links, judged);
  $("list").replaceChildren(...main.map((r) => row(r.link, r.judged)));
  $("aside-list").replaceChildren(...aside.map((r) => row(r.link, r.judged)));
  $("aside-title").textContent = t("asideTitle", String(aside.length));
  $("aside").hidden = aside.length === 0;
}

/// Links found on pages the tab showed before, newest first and not judged:
/// they are not what the page shows now.
function showEarlier(links) {
  const newest = [...links].reverse();
  $("earlier-list").replaceChildren(...newest.map((link) => row(link, null)));
  $("earlier-title").textContent = t("earlierTitle", String(links.length));
  $("earlier").hidden = links.length === 0;
}

async function main() {
  const [tab] = await api.tabs.query({ active: true, currentWindow: true });
  const key = `tab:${tab?.id}`;
  const found = tab ? (await api.storage.session.get(key))[key] || [] : [];
  const { here: links, earlier } = byPage(found, tab?.url || "");
  // A tab reelgene opened sends what it finds by itself.
  $("awaiting").hidden = !(tab?.url && awaitedToken(tab.url));
  // Newest first until reelgene has judged them: the video playing now is
  // the last one found.
  show(links);
  showEarlier(earlier);
  $("empty").hidden = links.length > 0;
  readPage(tab?.url || "");
  pictures({ api, t, ask, tab, took, PAUSE }).catch(console.error);
  const hello = await ask({ cmd: "hello" });
  showStatus(hello);
  const newest = links
    .map((link, i) => ({ link, i, ask: { url: link.url, referer: link.referer, origin: link.origin } }))
    .filter((p) => p.link.kind === "playlist")
    .slice(-MAX_MEASURE);
  // As many of the newest as one message to reelgene holds.
  const fit = fitting(newest.map((p) => p.ask));
  const playlists = newest.slice(newest.length - fit.length);
  if (!hello.ok || playlists.length < 2) return;
  $("measuring").hidden = false;
  const reply = await ask({ cmd: "measure", links: fit });
  $("measuring").hidden = true;
  if (!reply.ok || !Array.isArray(reply.measured)) return;
  // reelgene numbers them as asked; the list numbers them among all links.
  const judged = [];
  playlists.forEach((p, n) => {
    const m = reply.measured[n];
    judged[p.i] = m && { ...m, of: playlists[m.of]?.i };
  });
  show(links, judged);
}

main();
