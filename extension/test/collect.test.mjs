import { test } from "node:test";
import assert from "node:assert/strict";
import { MAX_PICTURES, postMessage, sentPost } from "../sniff.js";
import "../collect.js";

const { candidates, widest, postOf, leadsAway, keyOf, refererFor, picture, merge } =
  globalThis.reelgenePictures;

test("a srcset is read with commas inside its addresses", () => {
  const set = "https://cdn.example/w_300,h_200/a.jpg 300w, /b.jpg 1080w,c.jpg 2x, d.jpg";
  assert.deepEqual(
    candidates(set).map((c) => [c.url, c.w, c.x]),
    [
      ["https://cdn.example/w_300,h_200/a.jpg", 300, 1],
      ["/b.jpg", 1080, 1],
      ["c.jpg", 0, 2],
      ["d.jpg", 0, 1],
    ],
  );
  assert.equal(widest([set]).url, "/b.jpg");
  assert.equal(widest(["", null]), null);
  // The <img>'s own before a <source>'s of the same size.
  assert.equal(widest(["a.jpg 640w", "a.avif 640w"]).url, "a.jpg");
});

test("a post's address stays the same from one of its pictures to the next", () => {
  const post = "https://site.example/p/abc/";
  assert.equal(postOf(post), postOf("https://site.example/p/abc/?img_index=3#top"));
  assert.equal(postOf("https://site.example/u/7/photo/1"), postOf("https://site.example/u/7"));
  assert.notEqual(postOf(post), postOf("https://site.example/p/abd/"));
  assert.notEqual(postOf("https://site.example/v?id=1"), postOf("https://site.example/v?id=2"));
});

test("a picture that opens another page is told from the post's own", () => {
  const page = "https://site.example/u/status/7";
  const away = (link, from = page) => leadsAway(link, from);
  assert.equal(away("https://site.example/u/status/7/photo/2"), false);
  assert.equal(away("https://site.example/u/status/7#x"), false);
  assert.equal(away("https://site.example/u/status/8"), true);
  assert.equal(away("https://other.example/u/status/7"), true);
  assert.equal(away("https://site.example/"), true);
  assert.equal(away("https://site.example/p/1", "https://site.example/"), true);
  assert.equal(away("javascript:void(0)"), false);
});

test("one picture in several sizes is one, two under one name are two", () => {
  const same = (a, b) => keyOf(a) === keyOf(b);
  const [a, b] = ["https://a.cdn.example/v/45_678_n.jpg?s=1", "https://b.cdn.example/v/45_678_n.jpg?s=2"];
  assert.ok(same(a, b));
  assert.ok(same("https://c.example/m/Xy?format=jpg&name=small", "https://c.example/m/Xy?format=jpg&name=large"));
  assert.ok(!same("https://c.example/image?id=1", "https://c.example/image?id=2"));
  assert.ok(!same("https://c.example/1.jpg", "https://d.example/1.jpg"));
});

test("the Referer is the one the browser sent", () => {
  const page = "https://site.example/p/1#x";
  const [cdn, own] = ["https://cdn.example/a.jpg", "https://site.example/a.jpg"];
  assert.equal(refererFor("", page, cdn), "https://site.example/");
  assert.equal(refererFor("", page, own), "https://site.example/p/1");
  assert.equal(refererFor("no-referrer", page, cdn), undefined);
  assert.equal(refererFor("same-origin", page, cdn), undefined);
  assert.equal(refererFor("unsafe-url", page, cdn), "https://site.example/p/1");
  assert.equal(refererFor("", page, "http://cdn.example/a.jpg"), undefined);
});

const facts = (more) => ({
  src: "https://cdn.example/small.jpg",
  sets: [""],
  base: "https://site.example/p/1",
  policy: "",
  box: { w: 470, h: 588 },
  natural: { w: 1080, h: 1350 },
  ...more,
});
const PAGE = "https://site.example/p/1";

test("a picture is taken at its largest, small ones not at all", () => {
  const p = picture(facts({ sets: ["https://cdn.example/a.jpg 640w, https://cdn.example/b.jpg 1440w"] }), PAGE);
  assert.equal(p.url, "https://cdn.example/b.jpg");
  assert.equal(p.thumb, "https://cdn.example/a.jpg");
  assert.deepEqual([p.width, p.aside], [1440, false]);
  assert.equal(picture(facts({ box: { w: 150, h: 150 } }), PAGE), null, "an avatar");
  assert.equal(picture(facts({ box: { w: 728, h: 90 } }), PAGE), null, "a strip");
  assert.equal(picture(facts({ src: "data:image/gif;base64,xx" }), PAGE), null);
  assert.ok(picture(facts({ box: { w: 0, h: 0 } }), PAGE), "hidden by its carousel");
});

test("a small picture that opens the full one gives the full one", () => {
  const link = (href) => picture(facts({ link: href }), PAGE);
  assert.equal(link("https://site.example/full/1.jpg").url, "https://site.example/full/1.jpg");
  assert.equal(link("https://site.example/full/1.jpg").aside, false);
  // A page about a file, named like one.
  assert.equal(link("https://site.example/wiki/File:1.jpg").url, "https://cdn.example/small.jpg");
  assert.equal(link("https://site.example/p/2").aside, true);
});

const pic = (key, width = 1080, url = key) => ({ key, url, width, aside: false });
const order = (list) => list.map((p) => p.key).join("");

test("a carousel's pictures end up in the post's order", () => {
  let known = merge([], [pic("a"), pic("b")]);
  known = merge(known, [pic("b"), pic("c"), pic("d")]);
  assert.equal(order(known), "abcd");
  // Started in the middle and went back.
  assert.equal(order(merge([pic("c"), pic("d")], [pic("a"), pic("b"), pic("c")])), "abcd");
  // Nothing in common: after what is there.
  assert.equal(order(merge([pic("a")], [pic("x"), pic("y")])), "axy");
});

test("of one picture the larger stays, and the newer of equals", () => {
  const [small, large] = [pic("a", 640, "small"), pic("a", 1440, "large")];
  assert.equal(merge([small], [large])[0].url, "large");
  assert.equal(merge([large], [small])[0].url, "large");
  assert.equal(merge([pic("a", 640, "old")], [pic("a", 640, "new")])[0].url, "new");
});

test("a post goes to reelgene whole or not at all", () => {
  const list = (n, long = 10) =>
    Array.from({ length: n }, (_, i) => ({ url: `https://cdn.example/${i}?${"s".repeat(long)}`, referer: "https://site.example/", key: "k" }));
  const message = postMessage(PAGE, "T".repeat(500), list(2));
  assert.equal(message.cmd, "post");
  assert.equal(message.title.length, 200);
  assert.deepEqual(Object.keys(message.links[0]), ["url", "referer"]);
  assert.ok(postMessage(PAGE, `${"T".repeat(199)}🎬`, list(1)).title.endsWith("T🎬"));
  assert.ok(postMessage(PAGE, "", list(MAX_PICTURES)));
  assert.equal(postMessage(PAGE, "", list(MAX_PICTURES + 1)), null);
  assert.equal(postMessage(PAGE, "", list(60, 2000)), null);
});

test("the popup says the window shows a post's pictures first", () => {
  assert.deepEqual(sentPost({ running: true }), ["added", "postOpenedNote"]);
  assert.deepEqual(sentPost({ running: false, waiting: 1, starting: true }), ["added", "startingNote"]);
});
