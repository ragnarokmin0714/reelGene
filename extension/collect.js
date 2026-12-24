// Gathers the pictures of the post a tab shows. The popup puts this into the
// page when the user asks for its pictures, never before; it reads what the
// browser has loaded already, asks the site for nothing, and tells only the
// popup. A carousel keeps just a few of its pictures in the page at a time,
// so it goes on watching, and the list grows as the user goes through them.
//
// Not a module: the browser injects plain scripts only. Its functions are on
// `reelgenePictures`, in the extension's own world, which the page cannot
// see; under `node --test` there is no document and nothing starts.

globalThis.reelgenePictures ??= (() => {
  const PICTURE = /\.(?:jpe?g|png|webp|avif|gif)$/i;
  // reelgene refuses a longer link (`handoff.rs`), and more pictures than
  // this in one post.
  const MAX_URL = 4096;
  const MAX_PICTURES = 100;
  // How long a page is watched after the user last asked.
  const WATCH_MS = 30 * 60 * 1000;

  /// A `srcset`'s candidates: an address up to the next space (it may have
  /// commas inside), then `640w` or `2x`.
  function candidates(srcset) {
    const out = [];
    let rest = srcset || "";
    for (;;) {
      rest = rest.replace(/^[\s,]+/, "");
      if (!rest) return out;
      const [address] = rest.match(/^\S+/);
      rest = rest.slice(address.length);
      const url = address.replace(/,+$/, "");
      let size = "";
      if (url === address) {
        [size] = rest.match(/^[^,]*/);
        rest = rest.slice(size.length);
      }
      const [, n, unit] = size.trim().match(/^([\d.]+)([wx])$/) || [];
      out.push({ url, w: unit === "w" ? Number(n) : 0, x: unit === "x" ? Number(n) : 1 });
    }
  }

  const larger = (a, b) => (b.w - a.w || b.x - a.x) > 0;

  /// The largest picture `sets` name; the first of equals, so the `<img>`'s
  /// own goes before a `<source>` in a newer format.
  function widest(sets) {
    let best = null;
    for (const c of sets.flatMap(candidates)) if (!best || larger(best, c)) best = c;
    return best;
  }

  function parse(url, base) {
    try {
      const u = new URL(url, base);
      return u.protocol === "http:" || u.protocol === "https:" ? u : null;
    } catch {
      return null;
    }
  }

  /// A post's address without the part that only says which of its pictures
  /// is shown: `/post/7/photo/2`, `?slide=2`.
  function postOf(url) {
    const u = parse(url);
    if (!u) return "";
    const path = u.pathname
      .replace(/\/(?:photo|image|img|picture|pic|slide|media)s?\/\d+\/?$/i, "")
      .replace(/\/+$/, "");
    const params = [...u.searchParams].filter(([k]) => !/index|slide|idx/i.test(k));
    return u.origin + path + (params.length ? `?${new URLSearchParams(params)}` : "");
  }

  /// Whether a picture's link leads to another page: a thumbnail of another
  /// post. One to its own post, or to a part of it, does not.
  function leadsAway(link, page) {
    const [to, here] = [parse(link, page), parse(page)];
    if (!to || !here) return false;
    if (to.origin !== here.origin) return true;
    const [a, b] = [postOf(to.href), postOf(here.href)];
    const within = (x, y) => new URL(y).pathname !== "/" && x.startsWith(`${y}/`);
    return !(a === b || within(a, b) || within(b, a));
  }

  /// The same picture in another size or from another edge of the CDN is one
  /// entry. A name with a number long enough to be one of a kind is enough;
  /// else the address counts, but for what only sets a size.
  function keyOf(url) {
    const u = new URL(url);
    const name = u.pathname.split("/").pop();
    if (PICTURE.test(name) && /\d/.test(name) && name.replace(PICTURE, "").length >= 8) {
      return u.pathname;
    }
    const size = /^(?:w|h|s|q|width|height|size|name|quality|dpr|fit|resize)$/i;
    const params = [...u.searchParams].filter(([k]) => !size.test(k)).sort();
    return `${u.origin}${u.pathname}?${new URLSearchParams(params)}`;
  }

  /// The Referer the browser sent for a picture, by the policy in force: a
  /// CDN that checks it expects that one, or none.
  function refererFor(policy, page, url) {
    const [from, to] = [parse(page), parse(url)];
    if (!from || !to || policy === "no-referrer") return undefined;
    from.hash = "";
    const same = from.origin === to.origin;
    if (policy === "unsafe-url") return from.href;
    if (from.protocol === "https:" && to.protocol === "http:") return undefined;
    if (policy === "same-origin") return same ? from.href : undefined;
    if (policy === "origin" || policy === "strict-origin") return `${from.origin}/`;
    if (policy === "no-referrer-when-downgrade") return from.href;
    return same ? from.href : `${from.origin}/`;
  }

  /// Large enough to be a post's picture, not an avatar, an icon or a strip
  /// of an advert. One a carousel hides has no size on the page.
  function big({ box, natural }) {
    if (box.w > 0 && box.h > 0) return Math.max(box.w, box.h) >= 200 && Math.min(box.w, box.h) >= 100;
    return Math.min(natural.w, natural.h) >= 400;
  }

  /// What the popup lists for an `<img>` as read off the page (`read`), or
  /// `null` when it is none of the post's kind.
  function picture(facts, page) {
    if (!big(facts)) return null;
    const best = widest(facts.sets);
    const own = parse(facts.src, facts.base);
    let url = (best && parse(best.url, facts.base)) || own;
    // A small picture that opens the full one.
    const link = facts.link && parse(facts.link, facts.base);
    const file = link && PICTURE.test(link.pathname) && !link.pathname.split("/").pop().includes(":");
    if (file) url = link;
    if (!url || url.href.length > MAX_URL) return null;
    // Unknown for a file not loaded. No height: the browser tells it only for
    // the size shown, rounded.
    const width = file ? 0 : Math.round(best?.w || facts.natural.w * (best?.x || 1));
    const small = facts.sets.flatMap(candidates).filter((c) => c.w >= 200);
    small.sort((a, b) => a.w - b.w);
    const thumb = (small[0] && parse(small[0].url, facts.base)) || own || url;
    return {
      key: keyOf(url.href),
      url: url.href,
      thumb: thumb.href,
      width,
      aside: Boolean(facts.link) && !file && leadsAway(facts.link, page),
      referer: refererFor(facts.policy, page, url.href),
    };
  }

  /// `now`, in the page's order, added to what is `known` in the post's: a
  /// new one goes next to its neighbours. Of one seen twice the larger
  /// stays; of two equals the newer, whose signature lasts longer.
  function merge(known, now) {
    const list = [...known];
    const at = (p) => list.findIndex((k) => k.key === p.key);
    let last = -1;
    now.forEach((p, i) => {
      const old = at(p);
      if (old >= 0) {
        const keep = list[old].width > p.width ? list[old] : p;
        list[old] = { ...keep, aside: list[old].aside && p.aside };
        last = old;
        return;
      }
      let to = last + 1;
      if (last < 0) {
        const next = now.slice(i + 1).map(at).find((n) => n >= 0);
        to = next ?? list.length;
      }
      list.splice(to, 0, p);
      last = to;
    });
    return list;
  }

  // ---- In the page ----

  function read(img) {
    const box = img.getBoundingClientRect();
    const inside = img.parentElement?.tagName === "PICTURE" ? [...img.parentElement.children] : [];
    const sources = inside.filter(
      (s) => s.tagName === "SOURCE" && (!s.media || matchMedia(s.media).matches),
    );
    const wide = Math.min(box.right, innerWidth) - Math.max(box.left, 0);
    const high = Math.min(box.bottom, innerHeight) - Math.max(box.top, 0);
    return {
      src: img.currentSrc || img.src,
      sets: [img.srcset, ...sources.map((s) => s.srcset)],
      base: document.baseURI,
      link: img.closest("a[href]")?.href,
      policy:
        img.referrerPolicy || document.querySelector('meta[name="referrer"]')?.content || "",
      box: { w: box.width, h: box.height },
      natural: { w: img.naturalWidth, h: img.naturalHeight },
      seen: Math.max(0, wide) * Math.max(0, high),
    };
  }

  /// The pictures in a part of the page, each once.
  function within(place) {
    const found = [];
    let seen = 0;
    for (const img of place.querySelectorAll("img")) {
      const facts = read(img);
      const p = picture(facts, location.href);
      if (!p) continue;
      if (!p.aside) seen += facts.seen;
      found.push(p);
    }
    return { place, seen, own: found.some((p) => !p.aside), pictures: merge([], found) };
  }

  /// Where the post is: in a dialog opened over the page, else the article
  /// most in view, else anywhere. Articles that only hold links to other
  /// pages are cards, not the post.
  function post() {
    const parts = (what) => [...document.querySelectorAll(what)].map(within).filter((p) => p.own);
    const dialogs = parts('dialog[open], [role="dialog"], [aria-modal="true"]');
    if (dialogs.length) return dialogs.at(-1);
    const articles = parts("article").sort((a, b) => b.seen - a.seen);
    return articles[0] || within(document.body);
  }

  let shown = "";
  let place = null;
  let known = [];
  // Of the post shown before: taken for this one's only while the page still
  // shows them, as it may change its address first and its pictures after.
  let before = new Set();
  let observer = null;
  let watched = 0;
  let pending = 0;

  function look(asked = true) {
    if (postOf(location.href) !== shown) {
      shown = postOf(location.href);
      before = new Set(known.map((p) => p.key));
      place = null;
      known = [];
    }
    const found = post();
    // Another post of the same page, scrolled to: a new list when the user
    // asks, and until then none of it. The post drawn anew, or opened in a
    // dialog, has pictures already known.
    const moved = place?.isConnected && place !== found.place;
    const same = found.pictures.some((p) => known.some((k) => k.key === p.key));
    if (moved && !same && known.length) {
      if (!asked) return null;
      known = [];
    }
    place = found.place;
    const now = new Set(found.pictures.map((p) => p.key));
    known = merge(known, found.pictures)
      .filter((p) => !before.has(p.key) || now.has(p.key))
      .slice(0, MAX_PICTURES);
    if (asked) watch();
    const page = parse(location.href);
    if (page) page.hash = "";
    return { page: page?.href, title: document.title, pictures: known };
  }

  function watch() {
    watched = Date.now();
    if (observer) return;
    observer = new MutationObserver(() => {
      if (Date.now() - watched > WATCH_MS) {
        observer.disconnect();
        observer = null;
        return;
      }
      // A little later, not once it is quiet: a quick swipe is never quiet.
      pending ||= setTimeout(() => {
        pending = 0;
        look(false);
      }, 120);
    });
    observer.observe(document.documentElement, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ["src", "srcset"],
    });
  }

  return { candidates, widest, postOf, leadsAway, keyOf, refererFor, picture, merge, look };
})();

// The script's last value is what the popup gets.
typeof document === "undefined" ? null : globalThis.reelgenePictures.look();
