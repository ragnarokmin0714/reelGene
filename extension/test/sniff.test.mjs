import { test } from "node:test";
import assert from "node:assert/strict";
import {
  arrange,
  awaitedToken,
  byPage,
  classify,
  clock,
  cutTitle,
  extensionVersion,
  fitting,
  folderOf,
  hostTrouble,
  keyOf,
  MAX_OFFER_LINKS,
  MAX_PER_TAB,
  MAX_TITLE,
  MAX_URL,
  MESSAGE_BUDGET,
  MIN_VIDEO_BYTES,
  nameOf,
  offerMessage,
  originHeaders,
  pageOf,
  pageToRead,
  remember,
  sent,
  sentPage,
  sizeOf,
  withoutFrame,
} from "../sniff.js";

const ok = (url, type = "", size = null) => classify({ url, status: 200, type, size });

test("playlists by name or by type", () => {
  assert.equal(ok("https://cdn.example/v/index.m3u8?sig=1"), "playlist");
  assert.equal(ok("https://cdn.example/play", "application/vnd.apple.mpegurl"), "playlist");
  assert.equal(ok("https://cdn.example/play", "audio/x-mpegURL; charset=utf-8"), "playlist");
  assert.equal(classify({ url: "https://cdn.example/a.m3u8", status: 403, type: "" }), null);
});

test("a link reelgene would refuse for its length is not kept", () => {
  const long = `https://cdn.example/a.m3u8?sig=${"x".repeat(MAX_URL)}`;
  assert.equal(ok(long), null);
  const referer = `https://site.example/${"x".repeat(MAX_URL)}`;
  assert.deepEqual(originHeaders([{ name: "Referer", value: referer }]), {});
});

test("whole videos, but not stream pieces or previews", () => {
  assert.equal(ok("https://cdn.example/movie.mp4", "video/mp4", 50e6), "video");
  assert.equal(ok("https://cdn.example/movie.webm", "application/octet-stream"), "video");
  assert.equal(ok("https://cdn.example/seg1.ts", "video/mp2t"), null);
  assert.equal(ok("https://cdn.example/seg1.m4s", "video/mp4"), null);
  assert.equal(ok("https://cdn.example/loop.mp4", "video/mp4", MIN_VIDEO_BYTES - 1), null);
  assert.equal(ok("https://cdn.example/page.html", "text/html"), null);
  assert.equal(ok("https://cdn.example/clip.mp4", "text/html"), null, "an error page");
  assert.equal(ok("blob:https://site.example/abc", "video/mp4"), null);
});

test("sizes from ranges and lengths", () => {
  assert.equal(sizeOf([{ name: "Content-Range", value: "bytes 0-1023/987654" }]), 987654);
  assert.equal(sizeOf([{ name: "content-range", value: "bytes 0-1023/*" }]), null);
  assert.equal(sizeOf([{ name: "Content-Length", value: "2048" }]), 2048);
  assert.equal(sizeOf([]), null);
});

test("names skip generic parts and keys drop the query", () => {
  assert.equal(nameOf("https://cdn.example/show/ep01/index.m3u8"), "ep01");
  assert.equal(nameOf("https://cdn.example/a/%E7%AC%AC1%E9%9B%86.mp4"), "第1集.mp4");
  assert.equal(nameOf("https://cdn.example/master.m3u8"), "master.m3u8");
  assert.equal(keyOf("https://cdn.example/a.m3u8?sig=1&t=2"), "https://cdn.example/a.m3u8");
});

test("a tab's list: renewed links move, playlists push videos out, capped", () => {
  const e = (key, kind = "playlist") => ({ key, kind, url: key });
  let list = remember([], e("a"));
  list = remember(list, e("b"));
  list = remember(list, e("a"));
  assert.deepEqual(list.map((x) => x.key), ["b", "a"]);
  list = remember([e("v1", "video")], e("v2", "video"));
  assert.equal(list.length, 2);
  list = remember(list, e("p"));
  assert.deepEqual(list.map((x) => x.key), ["p"]);
  for (let i = 0; i < MAX_PER_TAB + 5; i++) list = remember(list, e(`k${i}`));
  assert.equal(list.length, MAX_PER_TAB);
  assert.equal(list.at(-1).key, `k${MAX_PER_TAB + 4}`);
  // Another page's playlist leaves this page's video files be.
  const on = (key, kind, page) => ({ ...e(key, kind), page });
  list = remember([on("p", "playlist", "https://s.example/1")], on("v", "video", "https://s.example/2"));
  assert.deepEqual(list.map((x) => x.key), ["p", "v"]);
});

test("links are told apart by the page the tab showed when they were found", () => {
  const at = (key, page) => ({ key, page });
  const links = [at("ep1", "https://s.example/watch?ep=1"), at("ep2", "https://s.example/watch?ep=2")];
  const keys = ({ here, earlier }) => [here.map((l) => l.key), earlier.map((l) => l.key)];
  assert.deepEqual(keys(byPage(links, "https://s.example/watch?ep=2#t=30")), [["ep2"], ["ep1"]]);
  assert.deepEqual(keys(byPage(links, "https://s.example/watch?ep=1")), [["ep1"], ["ep2"]]);
  // The site tidied its address after the player loaded: the newest finds.
  assert.deepEqual(keys(byPage(links, "https://s.example/watch?ep=2&from=home")), [["ep2"], ["ep1"]]);
  // Another page altogether, whose player has found nothing yet.
  assert.deepEqual(keys(byPage(links, "https://s.example/other")), [[], ["ep1", "ep2"]]);
  assert.deepEqual(keys(byPage([{ key: "old" }], "https://s.example/")), [["old"], []]);
  assert.equal(pageOf("https://s.example/a?b=1#c"), "https://s.example/a?b=1");
  assert.equal(pageOf("not a page"), "");
  assert.equal(pageOf(`https://s.example/${"x".repeat(2 * MAX_URL)}`).length, MAX_URL);
});

test("a frame that loads another page takes its links and its frames' with it", () => {
  const at = (key, frame, parent) => ({ key, frame, parent });
  const list = [at("top", 0, -1), at("player", 3, 0), at("inner", 7, 3), at("ad", 5, 0)];
  assert.deepEqual(withoutFrame(list, 3).map((l) => l.key), ["top", "ad"]);
});

test("a message keeps the newest links that fit reelgene's limit", () => {
  const links = Array.from({ length: 30 }, (_, i) => ({ url: `https://c.example/${i}/${"x".repeat(4000)}` }));
  const fit = fitting(links);
  assert.ok(fit.length > 0 && fit.length < links.length);
  assert.equal(fit.at(-1), links.at(-1), "the newest kept");
  assert.ok(new TextEncoder().encode(JSON.stringify(fit)).length <= MESSAGE_BUDGET);
  assert.deepEqual(fitting(links.slice(0, 3)), links.slice(0, 3));
});

test("only where a request came from, never credentials", () => {
  const got = originHeaders([
    { name: "Referer", value: "https://site.example/watch" },
    { name: "Origin", value: "https://site.example" },
    { name: "Cookie", value: "session=secret" },
    { name: "Authorization", value: "Bearer secret" },
  ]);
  assert.deepEqual(got, { referer: "https://site.example/watch", origin: "https://site.example" });
});

test("the video first, adverts and other versions apart", () => {
  const link = (name, kind = "playlist") => ({ kind, url: `https://cdn.example/${name}` });
  const links = [link("ad.m3u8"), link("main.m3u8"), link("alt.m3u8"), link("odd.m3u8"), link("ep2.m3u8")];
  const judged = [
    { verdict: "short", secs: 30 },
    { verdict: "video", secs: 1500 },
    { verdict: "version", secs: 1500, of: 1 },
    { verdict: "unknown" },
    { verdict: "video", secs: 1800 },
  ];
  const names = (rows) => rows.map((r) => r.link.url.split("/").pop());
  const { main, aside } = arrange(links, judged);
  // The player read main's other quality: main is the one playing.
  assert.deepEqual(names(main), ["main.m3u8", "ep2.m3u8", "odd.m3u8"]);
  assert.deepEqual(names(aside), ["alt.m3u8", "ad.m3u8"]);
  // Otherwise the longest leads.
  const unplayed = judged.map((j) => (j.verdict === "version" ? { verdict: "video", secs: 1500 } : j));
  assert.deepEqual(names(arrange(links, unplayed).main), ["ep2.m3u8", "alt.m3u8", "main.m3u8", "odd.m3u8"]);
  // Before an answer, or without one: everything, newest first.
  assert.deepEqual(names(arrange(links).main), ["ep2.m3u8", "odd.m3u8", "alt.m3u8", "main.m3u8", "ad.m3u8"]);
  assert.deepEqual(arrange(links).aside, []);
});

test("lengths read as a clock", () => {
  assert.equal(clock(30), "0:30");
  assert.equal(clock(1453.4), "24:13");
  assert.equal(clock(3723), "1:02:03");
});

test("only a tab reelgene opened carries its token", () => {
  const token = "0123456789abcdef0123456789abcdef";
  assert.equal(awaitedToken(`https://video.example/watch/42#reelgene-${token}`), token);
  assert.equal(awaitedToken(`https://video.example/watch#t=30&reelgene-${token}`), token);
  assert.equal(awaitedToken("https://video.example/watch/42"), null);
  assert.equal(awaitedToken(`https://video.example/watch?reelgene-${token}`), null, "not in the query");
  assert.equal(awaitedToken("https://video.example/#reelgene-0123"), null, "not a token");
  assert.equal(awaitedToken(`https://video.example/#xreelgene-${token}`), null);
  assert.equal(awaitedToken("not a url"), null);
});

test("the page itself is handed over as the site addresses it", () => {
  const token = "0123456789abcdef0123456789abcdef";
  for (const [tab, page] of [
    ["https://video.example/watch/42?v=1&t=2", "https://video.example/watch/42?v=1&t=2"],
    // Some sites tell their videos apart there.
    ["https://video.example/#/watch/42", "https://video.example/#/watch/42"],
    [`https://video.example/watch#reelgene-${token}`, "https://video.example/watch"],
    [`https://video.example/watch#t=30&reelgene-${token}`, "https://video.example/watch#t=30"],
    ["chrome://extensions/", null],
    ["file:///home/r/a.html", null],
    ["about:blank", null],
    ["", null],
  ]) {
    assert.equal(pageToRead(tab), page, tab);
  }
  // Cut short it would be another page.
  const start = "https://video.example/";
  assert.equal(pageToRead(start + "a".repeat(MAX_URL - start.length)).length, MAX_URL);
  assert.equal(pageToRead(start + "a".repeat(MAX_URL - start.length + 1)), null);
});

test("an offer holds the newest links, with no more than where they came from", () => {
  const token = "0123456789abcdef0123456789abcdef";
  const links = Array.from({ length: MAX_OFFER_LINKS + 3 }, (_, i) => ({
    url: `https://cdn.example/${i}.m3u8?sig=x`,
    referer: "https://video.example/w",
    origin: "https://video.example",
    kind: "playlist",
    name: `${i}`,
    cookie: "never",
  }));
  const message = offerMessage(token, "A video", links);
  assert.equal(message.cmd, "offer");
  assert.equal(message.token, token);
  assert.equal(message.title, "A video");
  assert.equal(message.links.length, MAX_OFFER_LINKS);
  assert.equal(message.links.at(-1).url, links.at(-1).url, "the newest kept");
  assert.deepEqual(Object.keys(message.links[0]).sort(), ["origin", "referer", "url"]);
  assert.equal(offerMessage(token, "t".repeat(MAX_TITLE + 50), links).title.length, MAX_TITLE);
  const cut = offerMessage(token, `${"t".repeat(MAX_TITLE - 1)}🎬🎬`, links).title;
  assert.equal(cut, `${"t".repeat(MAX_TITLE - 1)}🎬`);
});

test("a title is cut between characters, never inside one", () => {
  // Half an emoji is no text: reelgene refused the whole message.
  for (let before = MAX_TITLE - 3; before <= MAX_TITLE + 1; before++) {
    const title = cutTitle(`${"劇".repeat(before)}🎬🎬🎬`);
    assert.ok(title.isWellFormed(), `${before} before it`);
    assert.equal([...title].length, MAX_TITLE);
  }
  assert.equal(cutTitle("片名 🎬"), "片名 🎬");
  assert.equal(cutTitle("cut by the page \ud83c"), "cut by the page \ufffd");
});

test("the extension's version is reelgene's, in numbers", () => {
  // The same cases as `browser::extension_version`.
  for (const [program, extension] of [
    ["0.1.0", "0.1.0"],
    ["0.1.0-rc.22", "0.1.0.22"],
    ["0.2.0-rc.07", "0.2.0.7"],
    ["0.1.0-dev", "0.1.0"],
    ["0.1.0-rc.70000", "0.1.0"],
  ]) {
    assert.equal(extensionVersion(program), extension, program);
  }
});

test("what the popup says once reelgene took a link", () => {
  assert.deepEqual(sent({ ok: true, running: true, queued: 1 }), ["added", "openedNote"]);
  assert.deepEqual(sent({ ok: true, running: false, waiting: 1, starting: true }), ["added", "startingNote"]);
  assert.deepEqual(sent({ ok: true, running: false, waiting: 1, starting: false }), ["added", "waitingNote"]);
  // Running but not listening yet: kept for its window, which is starting.
  assert.deepEqual(sent({ ok: true, running: true, waiting: 1, starting: false }), ["added", "startingNote"]);
  assert.deepEqual(sent({ ok: true, running: false, queued: 1 }), ["queued", "queuedNote"]);
});

test("a page takes reelgene a while to read, which the popup says", () => {
  assert.deepEqual(sentPage({ ok: true, running: true, queued: 1 }), ["added", "readingNote"]);
  assert.deepEqual(sentPage({ ok: true, running: false, waiting: 1, starting: true }), ["added", "startingNote"]);
  assert.deepEqual(sentPage({ ok: true, running: false, queued: 1 }), ["queued", "queuedNote"]);
});

test("a reelgene the browser cannot find or start is told apart", () => {
  assert.equal(hostTrouble("Specified native messaging host not found."), "missing");
  assert.equal(hostTrouble("No such native application io.github.ragnarokmin0714.reelgene"), "missing");
  assert.equal(hostTrouble("Failed to start native messaging host."), "unstarted");
  assert.equal(hostTrouble("Native host has exited."), "unstarted");
  assert.equal(hostTrouble("Error when communicating with the native messaging host."), null);
});

test("where reelgene was is told by its folder", () => {
  assert.equal(folderOf("C:\\Users\\r\\Apps\\reelgene\\reelgene.exe"), "C:\\Users\\r\\Apps\\reelgene");
  assert.equal(folderOf("/home/r/apps/reelgene/reelgene"), "/home/r/apps/reelgene");
  assert.equal(folderOf("D:\\reelgene.exe"), "D:\\");
  assert.equal(folderOf("/reelgene"), "/");
  assert.equal(folderOf("reelgene"), "reelgene");
});
