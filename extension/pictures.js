// The popup's list of a post's pictures. Nothing is read off the page until
// the user asks for them here; `collect.js` then keeps watching that page, so
// opening the popup again shows what a carousel brought meanwhile.

import { postMessage, sentPost } from "./sniff.js";

const $ = (id) => document.getElementById(id);

export async function pictures({ api, t, ask, tab, took, PAUSE }) {
  if (!/^https?:/.test(tab?.url || "")) return;
  const run = async (what) => {
    const [got] = await api.scripting.executeScript({ target: { tabId: tab.id }, ...what });
    return got?.result ?? null;
  };
  let found;
  try {
    found = await run({ func: () => globalThis.reelgenePictures?.look() ?? null });
  } catch {
    // A page no extension may read: the browser's own, its store.
    return;
  }
  $("pictures").hidden = false;
  $("find-pictures").addEventListener("click", async () => {
    try {
      const got = await run({ files: ["collect.js"] });
      if (got) show(got);
    } catch (err) {
      say(String(err?.message || err), true);
    }
  });
  $("send-pictures").addEventListener("click", send);
  $("tick-pictures").addEventListener("click", () => {
    const all = ticked().length === 0;
    for (const p of rows.filter((r) => !r.picture.aside)) p.box.checked = all;
    count();
  });

  let post = null;
  let rows = [];

  const ticked = () => rows.filter((r) => r.box.checked);

  function say(text, bad = false) {
    const note = $("picture-note");
    note.className = bad ? "note bad" : "note";
    note.textContent = text;
    note.hidden = !text;
  }

  function show(got) {
    post = got;
    rows = got.pictures.map(row);
    const [own, aside] = [rows.filter((r) => !r.picture.aside), rows.filter((r) => r.picture.aside)];
    $("find-pictures").hidden = true;
    $("picture-panel").hidden = false;
    $("picture-list").replaceChildren(...own.map((r) => r.el));
    $("picture-aside-list").replaceChildren(...aside.map((r) => r.el));
    $("picture-aside-title").textContent = t("pictureAside", String(aside.length));
    $("picture-aside").hidden = aside.length === 0;
    $("picture-help").textContent = t(own.length ? "picturesHelp" : "picturesNone");
    $("picture-actions").hidden = rows.length === 0;
    if (rows.length) $("empty").hidden = true;
    say("");
    count();
  }

  function row(picture) {
    const el = document.createElement("li");
    const label = document.createElement("label");
    const box = document.createElement("input");
    box.type = "checkbox";
    box.checked = !picture.aside;
    const img = document.createElement("img");
    img.referrerPolicy = "no-referrer";
    img.src = picture.thumb;
    img.alt = "";
    const number = document.createElement("span");
    number.className = "number";
    const size = document.createElement("span");
    size.className = "size";
    size.textContent = picture.width ? `${picture.width} px` : "";
    label.append(box, img, number, size);
    el.append(label);
    box.addEventListener("change", count);
    return { el, box, number, picture };
  }

  /// The number each gets in the file names, in the order listed.
  function count() {
    const chosen = ticked();
    rows.forEach((r) => {
      const n = chosen.indexOf(r) + 1;
      r.number.textContent = n ? String(n) : "";
      r.box.setAttribute("aria-label", t("pictureLabel", String(rows.indexOf(r) + 1)));
    });
    const button = $("send-pictures");
    // "Sent" was said of the pictures ticked then.
    if (button.className === "done") say("");
    button.className = "";
    button.disabled = chosen.length === 0;
    button.textContent = t("downloadPictures", String(chosen.length));
    $("tick-pictures").textContent = t(chosen.length ? "tickNone" : "tickAll");
  }

  async function send() {
    const chosen = ticked().map((r) => r.picture);
    const message = postMessage(post.page, post.title, chosen);
    if (!message) return say(t("tooManyPictures"), true);
    const button = $("send-pictures");
    button.disabled = true;
    button.textContent = t("sending");
    const reply = await ask(message);
    count();
    if (!reply.ok) return say(reply.error, true);
    took($("picture-note"), ...sentPost(reply));
    // Others ticked while it was sent: not what "again" would send.
    const now = ticked();
    if (now.length !== chosen.length || now.some((r, i) => r.picture !== chosen[i])) return;
    button.className = "done";
    button.textContent = t("downloadPicturesAgain", String(chosen.length));
    button.disabled = true;
    setTimeout(() => { button.disabled = ticked().length === 0; }, PAUSE);
  }

  if (found) show(found);
}
