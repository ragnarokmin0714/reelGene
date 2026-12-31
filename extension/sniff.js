// What counts as a video link among the requests a page makes. Pure
// functions, so they run under `node --test` as well as in the browser.

// The native host reelgene registers (`reelgene browser install`).
export const HOST = "io.github.ragnarokmin0714.reelgene";

const PLAYLIST_TYPES = [
  "application/vnd.apple.mpegurl",
  "application/x-mpegurl",
  "audio/mpegurl",
  "audio/x-mpegurl",
];
const VIDEO_TYPES = [
  "video/mp4",
  "video/webm",
  "video/x-matroska",
  "video/quicktime",
  "video/x-flv",
  "video/x-m4v",
];
const VIDEO_EXTS = ["mp4", "m4v", "webm", "mov", "mkv", "flv"];
// A video file smaller than this is a preview, an advert's loop or a
// fragment, not what the page is about.
export const MIN_VIDEO_BYTES = 1024 * 1024;
// Links kept for one tab; the oldest go first.
export const MAX_PER_TAB = 50;
// reelgene refuses a link longer than this (`handoff.rs`), and with it every
// link sent in the same message, so such a link is never kept.
export const MAX_URL = 4096;
// A page title is cut to this; reelgene cuts it there too (`browser.rs`).
export const MAX_TITLE = 200;

/// A page's title, no longer than a message brings, cut between characters
/// and never inside one: half an emoji is no text, and reelgene refuses the
/// whole message with it.
export function cutTitle(title) {
  return [...title].slice(0, MAX_TITLE).join("").toWellFormed();
}
// reelgene reads a message of at most 64 KiB (`browser::MAX_MESSAGE`) and
// passes it on in one of at most 64 KiB (`handoff::MAX_REQUEST`).
export const MESSAGE_BUDGET = 60 * 1024;

/// `"playlist"`, `"video"`, or `null` for anything else.
///
/// `status` is the HTTP status, `type` the Content-Type, `size` the whole
/// file's length when the response tells it (else `null`).
export function classify({ url, status, type, size }) {
  if (status < 200 || status > 299) return null;
  if (url.length > MAX_URL) return null;
  let u;
  try {
    u = new URL(url);
  } catch {
    return null;
  }
  if (u.protocol !== "http:" && u.protocol !== "https:") return null;
  const mime = (type || "").split(";")[0].trim().toLowerCase();
  const ext = extension(u.pathname);
  if (ext === "m3u8" || PLAYLIST_TYPES.includes(mime)) return "playlist";
  // Pieces of a stream, never whole videos.
  if (mime === "video/mp2t" || ext === "ts" || ext === "m4s") return null;
  const looks =
    VIDEO_TYPES.includes(mime) ||
    (VIDEO_EXTS.includes(ext) && (mime === "" || mime === "application/octet-stream"));
  if (!looks) return null;
  if (size !== null && size !== undefined && size < MIN_VIDEO_BYTES) return null;
  return "video";
}

/// The whole file's length from response headers: the total of a
/// Content-Range (a player asks for pieces), else Content-Length.
export function sizeOf(headers) {
  const get = (name) =>
    headers.find((h) => h.name.toLowerCase() === name)?.value ?? null;
  const range = get("content-range");
  if (range) {
    const total = range.split("/")[1];
    return total && total !== "*" ? Number(total) || null : null;
  }
  const length = get("content-length");
  return length === null ? null : Number(length) || null;
}

/// The same video asked for again (a signed link renewed, a range request)
/// is one entry: links are told apart without their query string.
export function keyOf(url) {
  const u = new URL(url);
  return u.origin + u.pathname;
}

/// The last useful part of the path: `…/ep01/index.m3u8` is `ep01`.
export function nameOf(url) {
  const parts = new URL(url).pathname.split("/").filter(Boolean).map(decode);
  const generic = /^(index|master|playlist|main|video|prog_index)$/i;
  for (let i = parts.length - 1; i >= 0; i--) {
    const stem = parts[i].replace(/\.[^.]*$/, "");
    if (stem && !generic.test(stem)) return parts[i];
  }
  return parts.at(-1) || new URL(url).hostname;
}

/// Add `entry` to a tab's list: a link seen before moves to the end with its
/// newest URL. A page's videos are listed only while it has no playlist:
/// with a playlist around, video files are its pieces.
export function remember(list, entry) {
  const next = list.filter((e) => e.key !== entry.key);
  next.push(entry);
  const streamed = new Set(next.filter((e) => e.kind === "playlist").map((e) => e.page));
  return next.filter((e) => e.kind === "playlist" || !streamed.has(e.page)).slice(-MAX_PER_TAB);
}

/// A page's address as links are grouped by: without its fragment, which
/// never reaches the server, and no longer than a link may be, so a page
/// cannot fill the extension's storage with its address.
export function pageOf(url) {
  try {
    const u = new URL(url);
    u.hash = "";
    return u.href.slice(0, MAX_URL);
  } catch {
    return "";
  }
}

/// The links of the page the tab shows now (`here`), and those of pages it
/// showed before (`earlier`): a site that plays another episode without
/// loading a new page only changes its address. When nothing was found at the
/// tab's address but the newest finds were made at the same path with
/// another query (a site tidying its address after the player loaded), those
/// are this page's.
export function byPage(links, tabUrl) {
  const page = pageOf(tabUrl);
  let current = page;
  if (!links.some((l) => l.page === page) && links.length > 0) {
    const newest = links.at(-1).page;
    if (samePath(newest, page)) current = newest;
  }
  // Links kept before pages were told apart belong to no page in particular.
  const here = (l) => !l.page || l.page === current;
  return { here: links.filter(here), earlier: links.filter((l) => !here(l)) };
}

function samePath(a, b) {
  try {
    const [x, y] = [new URL(a), new URL(b)];
    return x.origin === y.origin && x.pathname === y.pathname;
  } catch {
    return false;
  }
}

/// A frame that loads another page (the player's frame going to another
/// episode) takes its links with it, and those of the frames inside it.
export function withoutFrame(list, frameId) {
  return list.filter((e) => e.frame !== frameId && e.parent !== frameId);
}

/// The newest of `links` that fit in one message to reelgene, in their
/// order; the oldest are left out first.
export function fitting(links, budget = MESSAGE_BUDGET) {
  const bytes = (v) => new TextEncoder().encode(JSON.stringify(v)).length + 1;
  let used = 0;
  let from = links.length;
  while (from > 0 && used + bytes(links[from - 1]) <= budget) {
    used += bytes(links[from - 1]);
    from--;
  }
  return links.slice(from);
}

/// Only where the request came from, never who made it: cookies and
/// authorization stay in the browser.
export function originHeaders(headers) {
  const out = {};
  for (const h of headers || []) {
    const name = h.name.toLowerCase();
    if ((name === "referer" || name === "origin") && h.value.length <= MAX_URL) out[name] = h.value;
  }
  return out;
}

function extension(path) {
  const last = path.split("/").pop() || "";
  const dot = last.lastIndexOf(".");
  return dot < 0 ? "" : last.slice(dot + 1).toLowerCase();
}

function decode(s) {
  try {
    return decodeURIComponent(s);
  } catch {
    return s;
  }
}

/// The list as the popup shows it, once reelgene has judged the playlists
/// (`judged[i]` for `links[i]`, or missing; a version's `of` is an index in
/// `links` too): the videos first, the one playing first (the player went on
/// to read one of its qualities, which is a version of it), then longest
/// first; then whatever was not judged, newest first; and apart, the ones
/// that look like adverts, previews or another version of the video.
export function arrange(links, judged = []) {
  const rows = links.map((link, i) => ({ link, judged: judged[i] || null, i }));
  const verdict = (r) => r.judged?.verdict || "unknown";
  const aside = (r) => ["short", "advert", "version"].includes(verdict(r));
  const newest = (a, b) => b.i - a.i;
  const playing = new Set(rows.filter((r) => verdict(r) === "version").map((r) => r.judged.of));
  const first = (r) => (playing.has(r.i) ? 1 : 0);
  const videos = rows
    .filter((r) => verdict(r) === "video")
    .sort(
      (a, b) =>
        first(b) - first(a) || (b.judged.secs || 0) - (a.judged.secs || 0) || newest(a, b),
    );
  const rest = rows.filter((r) => verdict(r) !== "video" && !aside(r)).sort(newest);
  return { main: [...videos, ...rest], aside: rows.filter(aside).sort(newest) };
}

/// `1:02:03`, `24:13`, `0:30`.
export function clock(secs) {
  const s = Math.round(secs);
  const [h, m, r] = [Math.floor(s / 3600), Math.floor((s % 3600) / 60), s % 60];
  const two = (n) => String(n).padStart(2, "0");
  return h ? `${h}:${two(m)}:${two(r)}` : `${m}:${two(r)}`;
}

// A page reelgene opened and waits for carries `reelgene-<token>` in its
// fragment (reelgene's `awaiting.rs`); a fragment never reaches the server.
const MARK = /(?:^|&)reelgene-([0-9a-f]{32})(?=&|$)/;

/// The token in a tab's address, or `null` for every tab reelgene did not
/// open: those are never sent anywhere by themselves.
export function awaitedToken(url) {
  try {
    const hash = new URL(url).hash.slice(1);
    return hash.match(MARK)?.[1] ?? null;
  } catch {
    return null;
  }
}

/// The address of the page a tab shows, for reelgene to read as one pasted
/// into it, or `null` where there is none to hand over: the browser's own
/// pages, an address longer than reelgene takes. The token of a page
/// reelgene opened is no part of the site's address.
export function pageToRead(tabUrl) {
  let u;
  try {
    u = new URL(tabUrl);
  } catch {
    return null;
  }
  if (u.protocol !== "http:" && u.protocol !== "https:") return null;
  if (awaitedToken(u.href)) u.hash = u.hash.slice(1).replace(MARK, "");
  return u.href.length > MAX_URL ? null : u.href;
}

// How long a tab is offered from after reelgene opened it; reelgene stops
// waiting then too.
export const AWAIT_MS = 30 * 60 * 1000;
// Offers one tab makes at most, as its player loads more.
export const MAX_OFFERS = 20;
// Links one offer holds: the newest the tab found.
export const MAX_OFFER_LINKS = 12;

/// The message that hands a waited-for tab's links back to reelgene: the
/// newest ones, each with only the Referer and Origin it was sent with.
export function offerMessage(token, title, links) {
  return {
    v: 1,
    cmd: "offer",
    token,
    title: title ? cutTitle(title) : undefined,
    links: fitting(
      links.slice(-MAX_OFFER_LINKS).map((l) => ({
        url: l.url,
        referer: l.referer,
        origin: l.origin,
      })),
    ),
  };
}

/// The folder of a program's path, written the Windows or the Unix way: where
/// the popup says reelgene was last started from, once the browser cannot
/// find it there (moved).
export function folderOf(path) {
  const cut = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
  if (cut < 0) return path;
  const dir = path.slice(0, cut);
  // A drive's or the system's root keeps its separator.
  return dir === "" || dir.endsWith(":") ? path.slice(0, cut + 1) : dir;
}

/// What a failure to reach reelgene says, from the browser's own words:
/// `"missing"` when it knows no reelgene to start (never set up, or the
/// program it was told of is gone, moved elsewhere: Chrome "Specified native
/// messaging host not found", Firefox "No such native application"),
/// `"unstarted"` when it could not start it or it ended before answering
/// ("Failed to start native messaging host", "Native host has exited"), else
/// `null`.
export function hostTrouble(text) {
  if (/not found|no such native application/i.test(text)) return "missing";
  if (/failed to start|host has exited/i.test(text)) return "unstarted";
  return null;
}

/// What the popup says once reelgene took a link (`add`'s answer), under the
/// button: a word for it and what comes next. reelgene's window names the video
/// first, open now, starting for it, or the next time it opens; a program
/// built without the window (or older than this) queues it instead.
export function sent(reply) {
  if (reply.waiting !== undefined) {
    return ["added", reply.starting || reply.running ? "startingNote" : "waitingNote"];
  }
  return reply.running ? ["added", "openedNote"] : ["queued", "queuedNote"];
}

/// As `sent`, for a page's address: an open reelgene has the page to read
/// before it has anything to show, and may find no video there.
export function sentPage(reply) {
  const [word, note] = sent(reply);
  return [word, note === "openedNote" ? "readingNote" : note];
}

// Pictures one post may bring (`handoff::MAX_PICTURES`).
export const MAX_PICTURES = 100;

/// The message that hands a post's picked pictures to reelgene, or `null`
/// when they are more than one message holds: all of them, or none, as a
/// post with some left out unsaid would pass for whole.
export function postMessage(page, title, pictures) {
  const links = pictures.map((p) => ({ url: p.url, referer: p.referer }));
  if (links.length > MAX_PICTURES || fitting(links).length < links.length) return null;
  return { cmd: "post", page, title: title ? cutTitle(title) : undefined, links };
}

/// As `sent`, for a post's pictures: the window shows them before they are
/// queued.
export function sentPost(reply) {
  const [word, note] = sent(reply);
  return [word, note === "openedNote" ? "postOpenedNote" : note];
}

// reelgene's version as the manifest spells it (`browser::extension_version`):
// a release candidate's number fourth, any other suffix dropped. The popup
// compares it with its own, to tell an extension left unreloaded after
// reelgene was updated.
export function extensionVersion(program) {
  const dash = program.indexOf("-");
  if (dash < 0) return program;
  const core = program.slice(0, dash);
  const rc = program.slice(dash + 1).split(".").pop();
  return /^\d+$/.test(rc) && Number(rc) <= 65535 ? `${core}.${Number(rc)}` : core;
}
