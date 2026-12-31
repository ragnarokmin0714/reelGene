import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { sent, sentPage, sentPost } from "../sniff.js";

const read = (name) => readFileSync(new URL(`../${name}`, import.meta.url), "utf8");
const messages = (lang) => JSON.parse(read(`_locales/${lang}/messages.json`));

test("every language has every message, with the same places to fill in", () => {
  const [en, zh] = [messages("en"), messages("zh_TW")];
  assert.deepEqual(Object.keys(zh).sort(), Object.keys(en).sort());
  const places = (m) => (m.message.match(/\$\w+\$/g) || []).sort();
  for (const key of Object.keys(en)) {
    assert.deepEqual(places(zh[key]), places(en[key]), key);
    // An unknown one is shown as it is written, dollars and all.
    const known = Object.keys(en[key].placeholders || {}).map((p) => `$${p.toUpperCase()}$`);
    assert.deepEqual(places(en[key]), known.sort(), key);
  }
});

test("every message the popup asks for exists", () => {
  const known = messages("en");
  const scripts = read("popup.js") + read("pictures.js");
  const asked = [
    ...[...scripts.matchAll(/\bt\("(\w+)"/g)].map((m) => m[1]),
    ...[...read("popup.html").matchAll(/data-i18n="(\w+)"/g)].map((m) => m[1]),
    ...[...read("manifest.json").matchAll(/__MSG_(\w+)__/g)].map((m) => m[1]),
  ];
  assert.ok(asked.length > 25, `${asked.length} found`);
  for (const reply of [{ running: true }, { running: false }, { waiting: 1 }, { waiting: 1, starting: true }]) {
    asked.push(...sent(reply), ...sentPage(reply), ...sentPost(reply));
  }
  for (const key of asked) assert.ok(known[key], key);
});
