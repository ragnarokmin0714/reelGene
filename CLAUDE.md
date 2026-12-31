# reelgene

Portable video downloader for Windows and Linux, in Rust: clipboard link
detection, a resumable queue, HLS and direct downloads, whole series at once,
an egui window and a CLI over one engine. User-facing docs are in
`README.md`; what comes next is in `ROADMAP.md`. This file holds the rules and
the decisions that are not obvious from the code.

## Status

v0.1 was built on 2026-10-18 in four steps — core foundations, engine and
store, CLI, window — and is tested headless, including the
engine against a fake CDN, the real binary against a local server, and the
window clicked through its accessibility tree (kittest). The rest of
v0.1.0 (hand-off, disk space, notifications, proxy, speed limit, download
hours, yt-dlp) followed on 2026-10-19. A whole-project audit on 2026-12-25
found 17 things, all fixed the same day; over 430 tests by then. What is
held back for later is in `ROADMAP.md`.

**Not yet verified, and the first things to check:**
- **Windows is never built here.** The development machine has no MSVC
  tools: `cfg(windows)` code (tray-icon, PlaySound, console attach, locale,
  reduced motion, Mark of the Web, the hand-off pipe, toasts, explorer
  `/select`) is type-checked by a Windows-target clippy with a stub C
  compiler and tested by CI. Roger has used the release candidates on
  Windows since rc.12 (2026-11-14). His Chrome's "Error when communicating
  with the native messaging host" (2026-11-29) was the host manifest's
  verbatim `\\?\` path, which cmd.exe cannot start (found 2026-12-05 from
  an rc.22 report: registrations all "this program", no host lines ever);
  fixed in rc.23 and seen to work on his machine with rc.27 (2026-12-06).
- **The window is seen in pictures, not on a desktop.** The kittest
  screenshots (`--features screenshots`) and, on 2026-12-05, the real
  binary on a private Xvfb display (Mesa EGL, software GL) with Chinese
  titles. The tray (since 2026-12-23) and display scales from 1x to 3x
  (2026-12-24) run in a container (`tests/desktop/run.sh`): Xfce on X11,
  sway with waybar on Wayland, with software drawing. Never seen: a
  person's own desktop (GNOME, KDE), sounds; nor a real mouse click on the
  icon, since the test sends what the panel sends on one.
- The browser extension ran in a real Chromium 141 (Playwright's arm64
  build) on 2026-11-10: found an HLS playlist with its Referer, the popup
  sent it over Native Messaging, and `reelgene run` downloaded it from a CDN
  that refuses requests without one. On 2026-11-16 the popup there listed a
  page's video first with its length and folded its pre-roll and preview
  away; and Playwright's Firefox 142 loaded it as a temporary add-on (over
  the remote debugging protocol: Playwright cannot open `moz-extension://`
  pages), sniffed the playlists with their Referer and measured them
  through Native Messaging. In Chrome itself, on Windows, Roger has used it
  since rc.27 (2026-12-06); never in Edge or a release Firefox.
- The ffmpeg remux path runs against a real ffmpeg only when
  `REELGENE_TEST_FFMPEG` names one (`mux::tests::a_real_ffmpeg_…`): CI's
  Linux installs Ubuntu's and fails without it; its Windows has none, so
  there only the arguments are tested.

## Commands

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings   # exactly what CI runs
cargo fmt --all
cargo deny check
tests/desktop/run.sh  # the tray and display scales, in a container (podman)
```

## Hard rules

1. **Never name a specific video site** in anything that reaches this
   repository: code, comments, docs, test data, commit messages, branch
   names. reelgene is a general-purpose downloader. Site resolvers live on a
   private branch that changes only `crates/core/src/resolver/extra.rs`
   and adds its own modules, so it rebases onto `main` without conflicts:
   `main` never edits `extra.rs` beyond its placeholder.
2. **No watermark, logo or overlay removal; no DRM circumvention.** DRM is
   detected at parse time and refused with the system's name (`hls::check_key`).
3. **`reelgene-core` has no UI dependencies** — no egui, tray, or terminal
   progress bars. The window and the CLI are equal consumers of its API.
4. **Site changes touch only `resolver/`.** If a site fix needs the engine,
   the store or `hls.rs` changed, the abstraction leaked; that is the bug.
5. **Nothing shown or logged carries a query string** (`net::redact`):
   signed URLs keep their credential there.
6. **External programs** (ffmpeg, sound players, xdg-open, explorer, gsettings)
   are run by absolute path found in absolute `PATH` entries, with an
   argument array, never through a shell, never from the current directory.

## Load-bearing decisions

**Recipes, not URLs.** A job stores `resolver` + `spec` (+ each episode's
`hint`), never a media URL: signed CDN URLs expire in minutes. `resolve()`
runs before every attempt, every resume and every re-resolve after a
401/403/410 (at most three per attempt; for files, three without progress).
`discover()` runs once, when a link is added.

**Fallbacks, in turn, for links the user adds that nobody claims**
(`Registry::fallbacks`): first `resolver/page.rs`, the video the page names
itself (`<video>`/`<source>` src, `og:video`; a small tag scanner, not an
HTML parser, that never fails), then yt-dlp. A DRM refusal ends the chain:
nothing protected is fetched by another route. With no player in the
markup, `page.rs` reads absolute `.m3u8` links anywhere in the page (JSON's
`\/` and `\u002F` undone), at most 12, each passing `net::may_follow`, and
lets `sift.rs` pick: every one is fetched with the page as Referer and its
length added up (a master by its first variant, keeping the lists it
names); under half the longest *and* at most 3 minutes is an advert or
preview (`SHORT_MAX`: a 10-minute video beside a film is a video); within
2 s / 1 % of a kept one is another version only when the addresses say so
too (`versions`: a master naming it, the same path on another host, or
paths differing only in quality words such as `720p`, `hd`, `800k`), so two
episodes of one length both stay (masters kept first); advert networks'
hosts always mark adverts, while whole words (`ads`, `preroll`, `trailer`,
…) in host or path mark only what is unmeasured or no longer than
`SHORT_MAX`; the longest measured is kept even so, so a wrong word never
loses the video. Roger, 2026-12-06: some videos were misjudged; the
episode-length and word cases above were the likely ones. Such an episode's
hint holds the link without its query (`path`), since signatures change;
older hints by position still work. The extension's popup asks the same
judge (`measure` message) and folds what is not the video away.

**yt-dlp is a fallback, not a resolver of sites** (`resolver/ytdlp.rs`). It
claims nothing (`matches` is false), so clipboard links never reach an
external program; `Engine::discover` turns to `Registry::fallback` only for
a link the user added that nobody claims. It answers facts only (`-J`):
discovery lists entries, `resolve` asks for a fresh link every attempt like
any resolver, and the engine downloads, so the guards all apply (a public
page's video on a private address is refused, tested). Run with `--ignore-config` (a config could add
downloads or `--exec`), the link after `--`, a timeout, capped output. It is
asked for one file with picture and sound, else any HLS video *for its master
playlist* (`manifest_url`): such masters list the sound as audio renditions,
which the engine already fetches and joins. Files for picture and sound each
are read from its list of formats (next entry), and so are DASH pieces (the
one after). Only RTMP, live DASH and the like left:
`FailureKind::OtherFormat`.
The engine does not fetch that master again: `ytdlp::master` rebuilds it from
the formats yt-dlp read there and hands it on (`Whole.master`). Sites give it
to yt-dlp and answer reelgene 403, one of them only most of the time, though
the playlists it names are open (Roger, 2026-12-30). Asking first and falling
back was tried and dropped: a yes was followed by a no, and a resume that took
the other way had another plan and started over. It is `None`, and the master
asked for as before, where the formats leave a guess: sounds in several
languages or by several names (only the master marks the usual one), pictures
that may or may not have sound, no bitrate, DRM.
It knows sites by how links look, so a language in one (`/zh-Hans/…`) hid a
site it knows (Roger, 2026-12-26): a link it only guesses at (`Generic`) is
asked about once more without its language, and that answer taken only from a
site's own extractor (`facts`). A guess that is a web page (`ext` html, the
player named in `og:video`) is no video: said when added, not after three tries.
The proxy in settings reaches it through the environment (`go_through`),
not an argument, which everyone on the machine can read.

**Picture and sound as two files** (Roger, 2026-12-23: how many large sites
serve). The engine asks `Resolver::offer`, whose default wraps `resolve`, so
other resolvers, the private branch's too, are unchanged. An `Offer` holds
the whole video (one file or a playlist), the files apart, or both; a
resolver lists files apart beside a whole one only for pictures *taller*
than it. `Offer::pick` decides, once ffmpeg's presence is known: no ffmpeg
takes the whole one, else the sound is saved beside (`AudioSeparate`), as
for HLS. `Engine::qualities` lists by the same rule, so what is told is what
is downloaded. yt-dlp's list gives one picture a height: SDR first, then
H.264, VP9, AV1, HEVC (`plays`; about twice AV1's size, but it plays
everywhere), then bitrate; the sound yt-dlp ranks best, as AAC when the same
language has it at half the bitrate or 96 kbit/s. Both files download side by
side (`Worker::fetch_files`, which a single file uses too), one progress and
one disk check for the two plus the MP4; one failing stops the other. The
plan is the two format ids and exact sizes, as each file's ETag is its own
(`episode.audio_validator`, schema 6). `MediaFile::chunk` passes on yt-dlp's
`http_chunk_size`: CDNs slow a request for a whole film to playing speed but
not one for 10 MiB, so `download_to` asks range by range. Each range checks
the link's signature again, so for files the three re-resolves count only
those in a row without a new byte. Tried on a real site on 2026-12-23: killed
once, stopped once, the MP4 equal by SHA-256 to one downloaded in one go.

**DASH pieces are a playlist** (2026-12-24). yt-dlp's `http_dash_segments`
formats list `fragments`; `ytdlp::pieces` turns them into a
`MediaPlaylist`, carried by `Whole.pieces` / `MediaFile.pieces`, and
`Worker::segments` downloads them as it does HLS: resume per piece, keyed by
plan and not by address, since links are signed anew. The fragment without a
duration is the init section, a second one a new period (a discontinuity). Files are
preferred, as simpler; pieces only for a taller picture than the files have.
Not taken: live, no init section, one address twice (byte ranges, which
yt-dlp does not pass on: every piece would be the whole file). An init
section marked encrypted is refused as DRM whatever the list said
(`mux::is_encrypted_init`), and WebM that changes encoding partway before
anything downloads, as nothing here can join it.

**Only an official yt-dlp runs** (`tools.rs`, `pgp.rs`). yt-dlp signs each
release's `SHA2-256SUMS` with its OpenPGP key, built in as `yt-dlp.asc`. Before
every run the file is hashed: the checksum recorded when it last passed
(`<data>/yt-dlp-checked.json`) lets it run; otherwise the latest release's list
is fetched, its signature checked, and the file must be in it. Unofficial
builds run only with `yt_dlp_unofficial`, unchecked. A list signed earlier
than the recorded one is refused, so an old signed release cannot be replayed.
A key set in settings (`yt_dlp_key`) replaces the built-in one; if it cannot
be read nothing passes, rather than falling back. "Get yt-dlp" /
`reelgene yt-dlp` downloads the release file for this system into the tools
folder, checks it before the rename, and records it. The resolver is
registered even with no yt-dlp present (`Error::Missing`), so fetching one
needs no restart; `Engine::discover` then keeps the page's own reason and
adds the hint. `pgp.rs` parses packets only (v4 RSA key and detached v4
signature over a binary file, SHA-256/384/512, unknown critical subpackets
refused); SHA and RSA are aws-lc-rs, already in the build through rustls:
hand-written RSA that is wrong accepts forgeries. Tests sign with a key made
on the spot (`tests/support/signer.rs`) and check the real release of
2026-10-21 (`tests/data/`).

**Cookies, for signing in** (`cookies.rs`, `app/seal.rs`). The user
imports a Netscape `cookies.txt`; it is checked (not text, JSON, no cookie,
all expired: refused; 1 MiB cap) and kept as `<data>/cookies.sealed`: a
`reelgene-cookies 1 <seal> <imported>` line, then the text sealed by DPAPI
on Windows (user scope, no UI) or plain in an owner-only file elsewhere.
Another seal's file is "import again", never a crash. yt-dlp runs without
cookies first; only when its error asks to sign in (`asks_to_sign_in`: its
`--cookies` hint, "sign in to confirm", …) and cookies were imported does it
run once more with `--cookies <copy>`, a 0600 copy beside the jar removed on
drop; what yt-dlp writes back is kept if it still reads as cookies and the
jar was not replaced or removed meanwhile. Crash leftovers are swept in
`App::open`, under the instance lock. Resolvers get the same jar
(`EngineConfig::cookies` → `Ctx::cookies`) only through
`Ctx::cookie_header(url)`: the cookies a browser would send that address
(`cookies_for`: host or allowed parent domain, path prefix on a `/`
boundary, secure over https only, unexpired), for the resolver's own
requests to that site, never in `Resolved::headers` (they reach CDNs);
reqwest drops `Cookie` on a cross-host redirect, whatever the policy
(`remove_sensitive_headers` in `on_request`). The page resolver asks only
when the page named no video without them and records `signed_in: true` in
the spec, never a value; `resolve` then reads the page signed in while the
cookies last. Cookies never reach the queue, logs or the report; summaries
show counts and domains only. Import and removal act at once, not on Save.

**Telling, and choosing, qualities.** `Engine::qualities` resolves the first
episode and lists its master playlist's variants, one per height (the
richest, which is what `Quality::Height` then picks), sized from
`AVERAGE-BANDWIDTH` (else `BANDWIDTH`) times the length of one variant's
playlist. Every link read is looked up this way, and `engine::choose` (the
same choice the download makes) picks the one the settings' quality gets;
its height and size are stored with the job (`QualityNote`, schema 2:
`job.height`, `job.size`) only to be told — the toast, the picker, a badge
beside the series (dropped when the row is too narrow; the title's tooltip
keeps it), `reelgene add`/`list`. Asking is off by default since settings
version 2 (Roger, 2026-11-09: choosing felt redundant, being told did not);
a version-1 file's `ask_quality: true` was the old written-out default and is
turned off on load (`Settings::upgraded`). With it on, a link the user adds
that offers two or more opens the picker even for one episode; one job per
quality ticked, and with several the template gains ` [720p]` so the files
stay apart.

**Resume granularity.** Series per episode (scheduler), playlist per segment,
single file per byte (`Range` + `If-Range` with the stored ETag or
Last-Modified, so a changed remote file is downloaded whole, not spliced).
A segment's identity is its media sequence number. Stored progress carries a
playlist fingerprint (variant, segment count, first sequence, init section,
duration); any change discards the episode's progress — splicing two encodes
makes a file that plays for 40 seconds and breaks. Workers read resume state
from the store, never from the scheduler's copy (which never sees what a
worker wrote; this was a real bug).

**Commands in, events out.** One scheduler task owns all episode state and is
its only writer; workers report back with a message. Pausing cancels a
worker's token and keeps everything finished; nothing about "running" is
persisted, so after a crash running episodes are simply queued. A temporary
failure is tried again by itself a few times (`retry_delays`), and those tries
come back once the episode has more on disk than ever before (`Slot::reached`):
they are for one outage, and a long film sits through several. Download
hours are a second switch, `Command::Hold`, apart from the user's
Start/Stop: a queue started outside the hours waits for them, one the user
stopped stays stopped when they come. The engine has no clock; the app's
`schedule.rs` checks local time every half minute (and at once when the
hours change). Pacing (`EngineConfig::pace`, `Command::SetPace`) is per site,
keyed by the job's source host: one item a site at a time, and a random
pause in `[least, most]` seconds after each before the next starts (a
`Msg::Tick` wakes the scheduler). Items start with their resolver asking the
site, so that is paced too; segments from the CDN are not. Events go out on a
broadcast channel (1024 deep; a lagging receiver takes a new snapshot and asks
`Engine::switches`, as a Start, Stop or Hold may be among those lost). Progress
is throttled to about ten updates a second per episode, with a trailing flush
so a stalled segment does not hide the real count. `Event::Idle` marks the
end of a batch: the moment for the "done" sound.

**The store** is SQLite on one thread behind a channel, WAL mode, schema
version in `PRAGMA user_version`; a database from a newer build is refused,
not touched. A damaged one (`Error::StoreDamaged`) is renamed to
`queue.db.bad` and an empty queue started, with a warning: refusing to open
left no way out. One job that cannot be read is left out and logged, and
stays in the file. A write that fails is told once until one succeeds
(`Event::NotSaved`); the scheduler's copy is right meanwhile. One process per data folder, enforced by an OS file lock
(`instance.rs`), because the scheduler keeps the queue in memory.

**Handing over** (`handoff.rs`). A second reelgene that finds the lock taken
does not just refuse: started bare it asks the running one to show its
window; `get`/`add URL` pass the links with their `--title` and `-H`
headers (`take`; plain links still go as `add`, which older instances
understand); other options would be lost on the way, so those refuse. The
window and `reelgene get`/`run` listen.
One JSON line each way over a Unix socket in a 0700 directory
(`$XDG_RUNTIME_DIR`, else the data folder; peer uid checked) or a named pipe
that rejects remote clients; never a localhost port, which any web page can
reach. The endpoint name is an FNV-1a hash of the data folder, stable across
versions. Requests are untrusted: capped at 64 KiB, timed out, http(s) only.
A handler answers at once and reads the links in the background, so
`drive` keeps going while handed links are still being read, and decides it
is finished from a queue snapshot, not only from `Event::Idle`, which may
have gone by before the handed job's message arrived.

**A link alone** (`reelgene URL`; Roger, 2026-12-31) is `get` with questions:
`Cli::read` puts the word in and marks it (`GetArgs::bare`), and `ask.rs`
lists the videos and the qualities where there is a choice. `get` itself
never asks (`--ask` makes it), since nothing tells a batch file in a console
from someone typing there. Numbers and Enter, not arrow keys: every terminal
takes them, and a Chinese keyboard's `１，３` is read too. The released
Windows program is a GUI one, which a shell does not wait for: both would
read the keyboard, so `platform::own_console` trades the shell's console for
a new window before the first question, and `ask::leave` keeps it until the
end was read. Only a build that borrowed its console (`attach_console`) does
that; the tests' own build is a console program, so the window is tried by a
Windows-only test that types into it, and by Roger. With a window open the
link goes as `Request::Download`, whose window then offers every quality,
for a series too. `-h` is clap's page put in Chinese by `help.rs`; its test
fails for a command or option without its Chinese.

**The browser extension** (`extension/`, `app/browser.rs`, `src/native.rs`).
An MV3 extension for Chromium browsers watches `webRequest` for playlists
(`.m3u8` or an mpegurl type) and video files (by type or extension, 1 MiB
or more, and only while their page has no playlist: with one, they are its
pieces), keeps a list per tab in `storage.session`, and the popup sends one
over Native Messaging. A list starts anew when a page *commits* in the
tab (`webNavigation.onCommitted`, frame 0: a reload, another address, one
back from the cache), not when its request starts: until the commit the
page being left still plays and fetches, and up to rc.24 its links came
back after a reload (Roger, 2026-12-06; reproduced in Chromium, a reload
listed the old and the new link). A frame that commits another page drops
the links of that frame and its child frames (a player frame switching
episodes); requests of prerendered, unloading or bfcached documents
(`documentLifecycle`) are not taken; a prerender's commit clears nothing.
Each link keeps the tab's address when found (`page`, no fragment), and
`byPage` gives the popup this page's links and folds the earlier pages'
(a site switching episodes by `pushState`); only this page's playlists are
measured, and the badge counts them. The playing video leads the popup
(`arrange`: a video another link is a version of, as the player read its
quality list), then the longest. Links over 4096 characters (what
`handoff` refuses, failing the whole message) and longer Referers are not
kept, titles are cut to 200 characters (`cutTitle`: never inside an emoji,
as half of one is no text and the host then refuses the whole message),
and `measure` and `offer` messages keep the
newest links that fit 60 KiB (`fitting`), under the 64 KiB caps. Measuring
is asked by opening the popup, not by a click, so `browser::may_measure`
skips a local-network link whose Referer is public (`net::may_follow`);
Download, which the user clicked, is not limited so. The popup's **Let
reelgene read this page** (`readPage`, `pageToRead`; Roger, 2026-12-31)
sends the tab's address through the same `add`, with no title and no
headers, so it is read exactly as a pasted one: a site whose master playlist
refuses reelgene has its picture and sound listed as two videos that nothing
in them ties together, and one that plays `.m4s` pieces lists nothing, while
yt-dlp, asked by the page, knows both. Not guessed from equal lengths: two
episodes can run as long. A button that sent something offers it again
(`sends`; Roger, 2026-12-31): it used to lock as "Sent" until the popup was
opened anew, so a window closed by mistake seemed lost. What was sent is said
in the note under it (`took`), and for a second it takes no press, as a double
click would open two windows. Never a localhost port. Only the request's `Referer`
and `Origin` travel with it (read with `extraHeaders`), never cookies or
`Authorization`: those would be session credentials stored in the queue,
and replaying a site's sign-in is not reelgene's business. The extension's
ID is fixed by the public key in its manifest (the private key was thrown
away; a store version would get its own ID); `allowed_origins` names only
it and `native::run` checks the origin argument again. The browser starts
the very executable with that origin as its first argument (Chrome and
Edge on Windows through `%COMSPEC% /d /c`, in the program's folder, unless
the `NativeHostsExecutablesLaunchDirectly` policy is set; direct launch is
behind an off-by-default flag); Firefox passes
the host manifest's path and the extension's ID instead
(`browser::called_by_extension`; `main` checks before parsing a command
line, and attaches no console: stdout is the message pipe, which is why
`cli::add` reports through a callback). The browser reports a host that
misbehaves only as "Error when communicating with the native messaging
host" (a bad length on stdout, its write meeting a closed pipe, a read
error), so `native::run` logs its start (version, program path, arguments,
process), each message with its outcome (`describe`/`outcome`: links
redacted, no titles), read and write failures and panics. The release
workflow runs `the_shipped_program_answers_the_browser` against the
Windows exe it is about to publish (`REELGENE_SHIPPED`; a release build is
a GUI program there, the tests' debug build is not), one process a
message, as Chrome does: through cmd.exe by the path its manifest would
name (`as_chrome_starts`, which every host test on Windows CI uses), and
once directly; a failure stops the release. Every push runs it too,
against the tests' own build: run only on tags, it went stale unseen and
stopped rc.25 and rc.26 (its measured link broke `may_measure`'s rule).
That path is
`browser::program_path`: canonical, so copies compare equal, but never the
verbatim `\\?\C:\…` form `canonicalize` returns on Windows, which cmd.exe
cannot start: up to rc.22 it took the pipes, failed, and Chrome said only
the error above, with no host line in the log. `platform::plain` keeps a path
verbatim only where the plain form would name something else (past
MAX_PATH, trailing dots or spaces, reserved names); an old registration
naming this copy verbatim (`names_this`) is rewritten by `refresh`, not
reported as another copy. Firefox knows the extension by
`browser_specific_settings.gecko.id` (`FIREFOX_ID`, `allowed_extensions`),
reads hosts from `~/.mozilla/native-messaging-hosts/` or
`HKCU\Software\Mozilla\NativeMessagingHosts\<host>` (its own manifest file,
`<host>.firefox.json`), runs `background.scripts` where Chrome runs the
`service_worker`, and gets its own manifest (`manifest.firefox.json`,
written to `firefox/` in the extension's folder): Chrome 159 lists
`background.scripts` as an error on the card in Developer mode, though it
works, so each manifest holds only its browser's keys and a test keeps the
rest equal. Firefox shows Referer
without `extraHeaders` and refuses that option, so the scripts test for
it; both use `globalThis.browser ?? chrome` with promises. A
message is a native-endian u32 length and JSON, capped at 64 KiB; `hello`
says whether a reelgene runs, `add` hands the links to it or, with none
running, keeps them for its window and starts it (Roger, 2026-12-06, my
recommendation taken over queueing under the page title): `to_name` writes
one file a link to `<data>/to-name/` (temp name + rename, a per-process
counter in the name; at most 50, a week old at most, re-checked with
`handoff::check_link` when read), and `platform::start_apart` starts this
very program with no arguments, null stdio, its own process group on Unix,
and on Windows `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP |
CREATE_BREAKAWAY_FROM_JOB` (again without breakaway when the job refuses
it) after clearing the inherit flag of the std handles, which are the
browser's pipes (Windows hands a child every inheritable handle). The
answer says `waiting` and `starting`, and the popup words them through
`sent` (sniff.js). The window reads the folder once its hand-off server
listens and on every `Show` (what a reelgene started while one is starting
asks), each file once a run (`Desktop::kept_read`), and opens each as a
Download; the file goes when the window it opened closes (`Action::Close`:
added or cancelled; the picker, for a series or a post) or, opening none (a
failed read), once read.
A reelgene quit before naming shows it again. A host that finds a reelgene
holding the lock but not listening yet keeps the links without starting
another. `REELGENE_NO_START` keeps them and starts nothing: every test's
`Home` sets it, so no test leaves a window open. The terminal's `run`
queues kept links as it starts (and `drive` waits for them rather than
saying "nothing to download"); a program built without the window still
queues them as `reelgene add` would. Verified on the box under Xvfb: the
host answered at once and the started window opened the Download window
on the link; a real Windows run is owed. To a running one it sends
`handoff::Request::Download` (Roger, 2026-12-05: the popup's Download
showed nothing and named nothing): the window comes forward (`TrayCmd::Show`,
which also opens one where none is open), reads the link
(`Desktop::read_link(.., true)`) and, for one video, opens the pasted
playlist's window on it (`paste::ToName`, `PasteForm::for_link`): title and
episode from the page title through `resolver::page_episode` (the same
splitter page discovery uses; a page sent with no title was split there
already, and its one episode has the number), else the last video's title when the page
title contains it, else the page title whole; the episode counted as for a
paste; a quality choice (all of `Engine::qualities`, `engine::choose`'s
first), no Referer field and no Check (the browser was playing it). The
job is made one video named so, whatever the page called its part
(`template_for(true)`). Several such windows wait in `Waiting::Name`, each
built when it opens so it counts on from the one added before; a series
still goes to the picker. Nothing is queued before Add. A window older than
the request answers `handoff::NOT_A_REQUEST`, and the host then sends
`take` as before; the terminal's `reelgene run` queues a Download as it
comes, having nowhere to name it. The extension's files
are built into the program (`browser::extension()`, `include_bytes!`) and
written to `<data>/browser-extension` by `install`, so the two are always
one version: the manifests are written with the program's version
(`extension_version`: one to four numbers, an rc's number fourth, so
`0.1.0-rc.22` is `0.1.0.22`; Chrome's also gets `version_name`, which it
shows on the card and Firefox does not know), and the popup compares
`hello`'s version through `extensionVersion` (`sniff.js`, the same cases
tested on both sides) and asks for a reload when they differ, since a
browser keeps running the files it loaded; the user loads that folder
unpacked once (Firefox: its `firefox/manifest.json`). Host manifests go to
`~/.config/<browser>/NativeMessagingHosts/` on Linux (only for browsers
whose folder exists; Chromium really reads `<profile dir>/NativeMessagingHosts`,
and the default profile is that folder) and on Windows to
`<data>/<host>.json`, named by a key per browser,
`HKCU\Software\<vendor>\<browser>\NativeMessagingHosts\<host>`.
At window start `browser::refresh` rewrites the extension if it differs and
re-points registrations whose program is gone (a moved portable folder),
leaving ones that start another existing copy alone; those it returns
(`browser::others`), and the window says so in a long toast
(`Msg::BrowserOthers`), since an older copy left in a downloads folder
keeps answering the extension unseen otherwise (the likeliest cause of
Roger's error, 2026-12-05; only Settings → Browser said it before). Until
a moved reelgene's window opens in its new place the browser cannot start
it; the popup tells that apart (`hostTrouble`, sniff.js; Roger asked how
a moved program is found, 2026-12-06): Chromium 159 says "Specified
native messaging host not found." for a manifest naming a program that
is gone (checked in a real browser), shown as *reelgene not found* with
the moving hint first, and "Native host has exited." / "Failed to
start…" as *reelgene did not start*; neither points at the log, which a
host that never ran did not write. *Not found* also shows where reelgene
was last started from (`hello`'s `program`, kept in the browser's
`storage.local`; `folderOf`) and says to search for it. Roger asked for a
way to pick the program from the popup (2026-12-06): no extension can, as
a file input gives no path and the registration is out of its reach; only
reelgene opened from its new place mends it. On Windows the key names a
host file in the data folder, which a portable copy carries along: such a
key reads `Lost` and is pointed here like a gone program (up to rc.27 it
read as not set up, and nothing mended it). When the program came from a
place that is gone and the extension's folder is inside its own folder,
the folder the browser loaded went too: `refresh` returns `reload_from`
and the window says to load the extension again from there
(`Msg::BrowserMoved`). The
problem report has a *browser extension* section (this program, the
extension folder, each browser's registration) and the native host's
lines from every day's log (`logging::recent_matching`).

**When reelgene finds no video on a page, the user's browser looks**
(Roger, 2026-11-29, chosen over a headless browser inside reelgene, which
would run every site's scripts and adverts on the user's machine and break
"reelgene never runs page code"). A page link whose reading fails (not for
DRM) is listed as a `PageWait`; **Open in browser** opens it with
`#reelgene-<token>` (`awaiting.rs`: 16 bytes from the OS generator, kept
30 minutes, at most 32). The fragment never reaches the server. The
extension's background notes a tab whose address carries a token, and
offers that tab's finds by itself (`offer`, 3 s after its requests settle,
again as more come, at most 20, the newest 12 links); a tab that offered
and then went to another host stops, and so does one whose offer was
refused (a page can write a made-up token into its own address; each try
then costs it a refused offer, not twenty). The host passes the offer to the
running window (`handoff::Request::Offer`; the terminal refuses it), which
checks the token, measures the playlists as the popup does (`sift`), and
lists them among the detected links with the page's title, adverts set
apart and left out of Add all. Nothing is queued unasked: a page can read
its own fragment, and the worst it can do with the token is put links in
that list. No other tab is ever sent by itself. Headers given to a
direct link are put in its spec by `Discovery::give_headers` before the
quality lookup, which fetches the playlist with them.

**Pasted playlists** (`resolver/pasted.rs`, `gui/paste.rs`). A playlist's
text, as a browser's developer tools show it, can be added instead of a
link: the text is the recipe (`spec.text`, capped at 4 MiB, plus a Referer
the user gives in `spec.headers`, as for a direct link). `Resolver` gained
one method with a default, `playlist_text`, so that the worker and
`Engine::qualities` take the playlist from the recipe instead of fetching
`Resolved::url` (`engine::playlist_text`); `Resolved` itself is unchanged,
so the private branch's resolvers still build. `Resolved::url` and the job's
source are the folder of the first piece (or quality), without the query.
Only absolute links pass `pasted::read`: it parses against a `relative:/`
base and refuses whatever stays in that scheme, since a pasted copy no
longer knows where it came from. Its signatures cannot be renewed: a lapsed
one fails after the usual re-resolves and the user pastes a fresh copy.
`pasted::check` (the window's Check) tries what a download starts with —
the quality the settings get, its key, the first piece fetched, decrypted
and checked by `mux::looks_like_media` (TS sync bytes at 0/188/376, ISO BMFF
box types, ID3, two ADTS frames in a row) — and names the stage that failed.
The window checks unasked as soon as a text is read (`Gui::check_when_ready`),
and names the file `Title-3` from a title and an optional episode (a plain
number, no leading zeros: Roger, 2026-12-05; `03` typed becomes `3`), the
next window starting with the same title. Its episode is filled in until one
is typed, `paste::FIRST` (1) when nothing gives one, by
`Settings::paste_episodes`: `folder` (default)
is one past the highest of that title among the download folder's media
files and the queue's unfinished single videos there (`paste::find`: the
single-video naming filled in with `title-<digits>`, compared without case,
as Windows does, so a gap never brings a number back), with the missing ones
offered; `previous` is one past the last added (`paste::Last`, kept for the
session). The file name is shown whole and can be typed over; a name of
one's own stays until Default, and a taken episode or name is said. A
taken name asks, each time (Roger, 2026-12-05; `PasteForm::replace` is
never saved): keep both (default, the engine's `unique_path` adds ` (2)`)
or replace, which sets `NewJob::replace_existing` (store column
`replace_existing`, migration 3; older jobs are false). The worker's
`finish` then renames over the target; if that fails (a file held open on
Windows) it saves beside it and sends `Notice::NotReplaced`, so nothing is
lost. A taken episode also offers `Found::next`. `Resolver::links_expire` (only
`pasted`) makes the scheduler start such jobs before the rest of the queue
and, when every place
is taken, in one place over `max`: a signature can lapse while a long
download holds the only place. The clipboard watcher reports a copied
playlist as `Copied::Playlist`, one row, never its text or its pieces;
Ctrl+V of one into the link field is taken from the input events before the
one-line field flattens it. Only links the user's browser received are used,
with no cookies: the same line as the extension.

**HTTP policy** (`http.rs`): reqwest's own retry only covers protocol NACKs,
so reelgene retries transient failures itself (network, 408/425/429/5xx) with
exponential backoff and equal jitter, honours `Retry-After` (seconds or HTTP
date; longer than two minutes goes back to the scheduler), and backs off a
whole host on 429/503. A per-host semaphore caps connections (default 6).
Timeouts are per read, not per request. Bodies held in memory are capped;
files stream to disk. A failure counts against the retry budget only if no
bytes arrived since the last one. The proxy (`http::Proxy`) is the system's
by default, `none`, or an http(s)/socks5(h) URL that replaces the system's;
one that does not parse stops the engine from starting rather than silently
going direct, and its password is never shown (`Display`, the report, error
messages that do not echo the input). The speed limit is one `Limiter` per
client, shared by every transfer: a clock that each chunk moves forward by
its size at the allowed rate, idle time earning at most half a second of
burst; changing it takes effect with the next chunk of every running
transfer.

**The local network.** `net::is_private` decides from the URL alone (no DNS).
Auto-detected private links are listed, never fetched by themselves. A public
source may not lead into private addresses: redirects (reqwest policy),
variant, segment and key URLs, and a resolver's output are all checked with
`net::may_follow`. A link the user adds to their own NAS may go anywhere.

**A post's pictures** (2026-12-24, my proposal, Roger's go-ahead). The
extension lists them, not a resolver: the browser has the post open, signed in
or not, so reelgene needs no session and no page reader per site. Nothing is
crawled: one open page, asked for by the user, no scrolling or paging for
them, no profile. `collect.js` is injected by the popup (`scripting`), a plain
script (the browser injects no modules) whose pure functions `node --test`
reads off `globalThis.reelgenePictures`. It stays in the page with a
`MutationObserver`, as a carousel holds about three pictures at a time, and
`merge` puts new ones beside their neighbours. The post is the topmost
dialog with pictures, else the `<article>` most in view, else the page; a
picture whose link leads to another page is a thumbnail (`leadsAway`),
except where the link is a picture file, which is then taken. `keyOf`
makes sizes and CDN edges of one picture one entry; `postOf` ignores what
only counts slides; a site may change its address before its pictures, so
the last post's are kept only while still shown (`before`). `refererFor`
gives the Referer the browser sent by the policy in force, never more. The
message is `post`, whole or refused (`postMessage`: some left out unsaid
would pass for all), handed on as `handoff::Request::Post`; an older window
says `NOT_A_REQUEST`, and the popup says so instead of queueing a hundred
downloads. The window opens the picker; a closed reelgene keeps the post in
`to_name` (`Keep`). `resolver/post.rs` holds each address in the item's hint.
It is `links_expire` and `gentle`: one item a site at a time with 1–4 s
between (the user's own pacing goes first), and a refusal (401, 403, 410,
429) is neither resolved again nor followed by the job's other items. Items
are titled `<post> #<n>` and renamed with it (`retitle`). Run in Chromium
147 on made-up pages on 2026-12-24 (carousel, address changes, 40 pictures
without an `<article>`, the files byte for byte); never on a real site nor
in Firefox.

**Checking what is saved.** A segment or file whose first bytes are a web
page, JSON or XML (`mux::looks_like_text`; only clear text, since every media
container starts with binary) is `Error::NotMedia`. It counts as an expired
URL, because CDNs commonly answer a refused signature with an error page and
status 200: re-resolve, at most three times, then fail with that message.
A single file keeps its link's extension only from `FILE_EXTS` or
`detect::PICTURE_EXTS` (no SVG: a document with scripts), else `.mp4`;
a picture is named by its first bytes (`picture_format`: JPEG, PNG, GIF,
WebP, AVIF by the ISO brand) whatever its link says. A resolver marks a
post's pictures `EpisodeRef::kind = ItemKind::Picture`; the job keeps
`Items` (episodes, pictures, mixed; store column `items`) so the window
and the CLI count and name them as a post ("選擇圖片", "加入 3 張圖片",
「貼文名稱」, no quality line). The private resolver branch has to add
`kind` to its `EpisodeRef`s when it next rebases. The
check runs before decryption, or an encrypted segment's error page would show
up as a decryption failure. A key that does not fit is found on the first
segment (`Error::Decrypt`), which ends the episode at once: neither the
padding nor the content looks right. Some servers leave the padding out:
such a segment is kept as decrypted, never decrypted again. The joined file must be exactly the recorded
parts (else the episode is downloaded again: something changed them on disk),
an ffmpeg MP4 replaces its source only when it passes `remux_problem`
(else the source is kept, `Notice::KeptTs` saying why): at least half the
input's size, a readable `moov` (`mux::mp4_streams`: `mvhd` length, `hdlr`
track kinds, found by walking top-level boxes, so before or after the media),
a picture and sound wherever the source had them (`mux::ts_streams`, PES
stream ids in the head and tail), and, without a discontinuity, at least
90% of the source's length. ffmpeg exiting 0 says nothing of these. A TS
file playing far shorter than its playlist (`mux::ts_duration`, first and
last video PTS) gets `Notice::ShortDuration` but is kept. The log says which
ffmpeg is used and where it was found (settings, tools folder, PATH), and
each MP4 it made.

**A video whose encoding changes partway** has several init sections
(`#EXT-X-MAP`). Writing each before its run in one MP4 does not play (270
decoder errors in a real test): each run becomes MPEG-TS through ffmpeg,
the TS files are joined, and that becomes the MP4. Without ffmpeg it fails
before the download (`Error::NeedsFfmpeg`). The plan names the init sections
only when there are several, so older progress still matches.

**Disk space** is checked before the disk is full, not when it is
(`Worker::check_space`, `Error::DiskFull`, not transient). A file is checked
once the server states its size, before the body; a playlist after three
segments, estimated from their real sizes track by track (separate audio is a
tenth of the video's bitrate), because a variant's `BANDWIDTH` is a peak and
a bare media playlist has no size at all. The need counts the parts still to
come, the joined copy and, with ffmpeg, the MP4, plus 256 MiB of headroom. A file
whose size the server does not state is looked at every 64 MiB instead
(`Files::look`). A part that cannot be written ends the episode at once: up to
rc.31 all the others were still fetched first.
`EngineConfig::free_space` is a function so tests can fill the disk.

**Failures, said to a person** (`core/failure.rs`, `gui/why.rs`). `Error`
stays English and says what a report needs (address, status, path). Its
`FailureKind` says what a person needs, and the window words it: the cause
first, as a row shows little more, then what to do; the English detail is
on hover and under a toast. The queue keeps both (`episode.error_kind`,
schema 5; names are stored, so add kinds, never rename one). A message with
no kind of its own but worth telling apart is `Error::Explained(kind,
text)`. `why.rs` matches without a wildcard, so a new kind does not compile
until both languages have it; `None` means the detail says it best. The
terminal, logs and reports show the detail only.

**Logging.** `log` facade; the program writes one file a day to
`<data>/logs/`, kept 14 days (pruned at start and at each new day, as a
window may stay open for weeks), each stopping at `DAY_CAP` (10 MiB) with
one line saying so: `reelgene*` targets at info, everything else
only at warn. The core logs what events do not show (retries, host backoff,
re-resolves, restarts, refused pages); `logging::follow` writes the queue's
events. Lines carry only redacted URLs and never clipboard content. A
panic of any front end is written there too (`log_panics`): a window started
by a click has no other place for it. The
problem report (`report.rs`) adds settings, the queue, the browser
registrations with the native host's lines, and the last 400 log lines,
with the home folder masked as `~`.

**Verbatim paths on Windows.** `Places::detect` takes the `\\?\` off the
program's own folder (`platform::plain_path`), from which a portable copy's
data, tools and download folders come. Up to rc.29 it stayed on: Explorer
opened Documents instead of the folder, Settings showed it, and paths are
compared as text, so a tools folder among the downloads passed as elsewhere.
Queues keep the paths of their time, so `reveal` puts them right too
(`for_explorer`), and opens the nearest folder for a path too long for
Explorer. Not seen on a real Windows yet.

**Files.** Every name from a website goes through `paths::sanitize_component`
(separators, control characters, Windows device names, trailing dots, a
200-byte cap at a character boundary); the template renders component by
component; `output_path` refuses anything that leaves the download folder.
Choosing a free name and moving the file there happen under one lock
(`Shared::naming`): two videos of one name ending together both took the
same free name, and one was lost. A file that cannot be deleted keeps its
row (`Notice::NotDeleted`): it was forgotten while still on the disk.
Partial files live in `<download folder>/.reelgene/<episode id>-<random>/` so
the final rename never crosses filesystems. The random part (`episode.parts`,
schema 7; without one, from before, the id alone) keeps two queues apart that
save to one folder, a portable copy beside an installed one: both count from
1, and wrote into each other's files (seen 2026-12-30). Single files keep only media
extensions. A single video (`NewJob::is_single`: one episode in all, whose
title only repeats the job's) is named by `single_template`, `{title}` by
default, so it gets no folder of its own (Roger, 2026-11-21); an episode a
page title was split from (`劇名 第5集`) stays under its series, as does one
episode picked from many. The template is chosen when the job is made
(`Settings::template_for`) and stored with it, like the series one. Naming a
single video (`retitle`: `--title`, the extension's page title, the picker)
renames its episode too, or the file would keep the name guessed from its
link. A finished file is renamed through the engine (`Engine::rename`, the
row's pencil; Roger, 2026-11-28), which owns the queue's record of it: same
folder, same extension, the name sanitised, never over another file
(`rename_to_free`: a change of case alone passes unless a file of exactly
that name is listed, which only a case-sensitive disk can hold); the
episode's title follows, and a single video's job title too, by the same
rule as `is_single`; `Event::Renamed` tells the window.

**ffmpeg** is not bundled (size, security updates, GPL obligations) and is
optional, but separate sound is only joined with it, and some sites never
offer picture and sound together. "Get ffmpeg" / `reelgene ffmpeg`
(`tools/ffmpeg.rs`) fetches BtbN's static LGPL build of the newest release
branch from the rolling `latest` release, checks the archive against
`checksums.sha256` (unsigned: integrity, not origin; nobody signs ffmpeg
builds, and BtbN prunes old builds, so a hash pinned in reelgene would break),
and copies out only `…/bin/ffmpeg(.exe)`, capped at 1 GiB; the archive is
deleted. zip and tar.xz are read with pure-Rust crates. The tools folder's
ffmpeg — fetched or dropped in — has its SHA-256 recorded on first use
(`<data>/ffmpeg-checked.json`); a changed file is not run until "Check again"
(`find_ffmpeg(.., accept)`) or `reelgene ffmpeg --accept`. One set in settings
or on PATH is not watched: the user's or the system's. "Check again" probes
and hands it to the engine (`Engine::set_ffmpeg`) without a restart.
`convert_mp4` off keeps TS even with ffmpeg present. It only ever gets
absolute local paths with a `file:` prefix, `-protocol_whitelist file`
before every input, `-c copy`, `-nostdin`, and is killed on cancel or when its
output has not grown for two minutes and a second a megabyte
(`untouched_for`; a limit on the whole run stopped big films on slow drives).
`-format_whitelist` (`mux::INPUT_FORMATS`: mpegts, mov, matroska,
bare audio) is there because on ffmpeg 9.0 a ".ts" that was really an
ffconcat script read another local file into the MP4; no codec whitelist,
since stream probing opens decoders and a missed codec would break real
downloads. Without ffmpeg, TS stays TS and separate audio is saved beside the
video. A real ffmpeg 9.0 joined a 720p VP9 video with AAC sound on
2026-10-24. "Import ffmpeg…" / `reelgene ffmpeg --from` takes a build's
zip or tar.xz (only `bin/ffmpeg`, read to the end so a `-shared` build is
refused by its `avcodec` libraries; .7z is not read) or the program; the
old one is set aside as `.old` and put back unless the new one probes as
ffmpeg. ffmpeg's source code (GitHub's "Source code" zip, the site's
tarballs: `configure` and `libavcodec/` at the top) is refused by that
name, not as "no bin/ffmpeg". An archive is never the ffmpeg program
(`tools::is_archive`): picked with the program's Browse… it is imported,
typed it cannot be saved, and one already in settings (saved by an older
version) is cleared at start with a warning, once (`drop_archived_ffmpeg`),
rather than run (Windows answered "not a valid Win32 application"). A dated snapshot build (`Ffmpeg::built`, BtbN's `-20261023`
suffix) over 183 days old gets a warning (`app::ffmpeg_age_warning`);
undated release and distribution builds are not judged, as distributions
patch their own.

**Getting yt-dlp other ways.** "Import yt-dlp…" / `reelgene yt-dlp --from`
checks a downloaded file against the latest signed list, as a fetch does,
and it must fit this system (`fits_this_system`: its own release file, any
.exe on Windows, the Python `yt-dlp` elsewhere); the copy is hashed again
before the rename. `yt_dlp_source` replaces GitHub with a mirror folder
(`app::yt_dlp_source`: http(s), no query, a trailing slash added): safe
because the signature and the no-going-back rule still decide.

**The tools folder** (`app::tools_dirs`) is `tools` beside a portable
program (before rc.6 it was the program's own folder, still searched, never
written), else `<data>/tools`, or `Settings::tools_dir`. `tools_dir_problem`
refuses one inside the download folder or the system's Downloads folder
(`Places::user_downloads`): downloaded files must never land beside the
programs, as Windows loads a program's DLLs from its own folder first. A
refused folder in settings falls back to the default with a warning; the
window will not save one. The window shows folders in use in their fields
(not as grey hints, which cannot be edited) and saves one equal to the
default as `None`, so a portable copy keeps following its own folder; a
relative or file path cannot be saved (it used to be dropped silently).
Changing the tools folder moves ffmpeg and yt-dlp along unless unticked
(`app::move_tools`, copy-and-remove across disks, never over a file
already there); their records go by checksum, so they still pass, and
program paths in settings that pointed into the old folder follow
(`app::moved_path`). A program path in settings that is the tools folder's
own copy (`ToolsDirs::own`; picked there with Browse…) counts as none set,
in the engine and in the form: it is reelgene's to fetch and watch, and
"Get yt-dlp" used to refuse it as "a yt-dlp of their own".

**How it looks.** When stability, performance and compatibility are close,
appearance decides (Roger, 2026-10-19). All colours, spacing and type live in
`gui/theme.rs` — one palette for dark and one for light, both following the
system — and the small pieces in `gui/widgets.rs`: painter-drawn icons
(egui 0.37 bundles no icon font), icon buttons, filled buttons, badges, the
slim progress bar and the card frame. Every clickable widget names itself
through `WidgetInfo`, which tooltips, screen readers and kittest all rely on.
The typeface is Inter (Regular and SemiBold, `assets/fonts/`): egui ships one
light weight, and without bold there is no hierarchy. Font licences are in
`assets/licenses/`, printed by `reelgene licenses` and attached to releases.

**The tutorial** (`docs/tutorial.html`, `tutorial.rs`; Roger, 2026-12-24) is
one file with its pictures inside as WebP, built into the program because
Windows users get the executable alone, and written out when asked for. A
picture that shows a changed screen has to be taken again; a test keeps the
page free of anything fetched and of links that lead nowhere. It goes to the
data folder, or the download folder where that one is hidden (Linux): a snap
browser may not read `~/.local`.

**Seeing the window on a machine without a display.**
`cargo test -p reelgene-gui --features screenshots -- --ignored screens`
renders the main states (empty, queue in both themes and both languages,
detected links, picker, settings, a narrow window) to `target/screens/*.png`
through wgpu on Mesa's software renderer. Look at them after any visual
change. The feature is the only way wgpu enters a build; the program uses
glow, and cargo-deny keeps wgpu out of the default graph.

**The window** (`gui/`): eframe/egui 0.37 with glow (smaller than wgpu, works
in VMs). The minor version is pinned because egui breaks its API between
minors: upgrade in a commit of its own. `model.rs` turns events into rows and
effects (sounds, toasts, time left) with no egui in it, so it is unit-tested; drawing
collects `Action`s and `Gui::act` carries them out afterwards. Only the rows
in sight are drawn (`in_sight`; a card out of sight keeps the height it last
had), as every row on every frame made a queue of thousands crawl: a row's
height must stay `ROW_H`. CJK comes from
eframe's system font fallback; egui 0.37 bundles no symbol font, so the check
and info marks are painted. The initial Start/Stop state comes from how the
engine was started, not from settings. Strings live in `gui/text.rs`, one
struct per language, so a missing translation is a compile error. eframe
persists only the window's size and place (`<data>/window.ron`, so portable
installs keep it beside them); `persist_egui_memory` is off because stale UI
state survives updates and hides layout changes. Folder and file pickers are
`rfd` (the desktop portal on Linux, no GTK), run on a thread of their own
because the dialog blocks its thread until it closes. Whatever greys
Settings' Save is marked on its tab and named above the button with a way
there (`SettingsForm::blocked_tabs`): a Save greyed on one page for a field
on another looked like saving was broken (Roger, 2026-11-28).

**Dialogs in a small window.** A dialog is centred, so one taller than the
window lost both ends, Save among them (480x320 is the least size, and a
1366x768 screen at 150 % leaves about 900x440). One part in the middle of
each long dialog shrinks and scrolls (`dialogs::Middle`), measured from the
last frame's rest, and the buttons stay; below its least height the whole
dialog scrolls. egui gives a new area 600x400 and a scroll area keeps to
it, hence `set_max_size` in `show`. The `small-*` and `laptop-*` screenshots
show it.

**Windows that come and go.** Wayland cannot hide a window, so there
closing to the tray really closes it: `run` loops over `run_native`, and with
no window open `Desktop::wait_for_tray` carries out tray commands until one
asks for a window again. Everything that must outlive a window lives in
`gui/desktop.rs`: the clipboard watcher, sounds (decided from engine events,
not from the window), links being read (a single video is queued from the
background task itself), and the message queue to the window. A closing
`Gui` hands its unfinished business (detected links, series waiting for the
picker) to the stash, and the next one takes it. On Windows and X11 the
window hides instead; Windows could not reopen anyway, because its tray's
clicks arrive through the window's message loop.

**Desktop glue.** Clipboard: a thread polls once a second, ignores what was
there at startup, and passes on only links that some resolver claims, so
copying ordinary pages adds nothing. Copied links are only listed, never
read or queued by themselves, and not at all when that very link is queued
(`net::fingerprint`, the query included: on many sites it alone says which
video): copying is not asking, and the old "queue
detected links by themselves" switch was taken out as dangerous (Roger,
2026-11-21; an old file's `auto_add` is read past). A `.ts` link gets a
"few seconds" badge (`detect::looks_like_piece`). reelgene never guesses a
piece's neighbours: CDN signatures cover each file's own path, so the rest
come only from the playlist. Tray: `ksni` (D-Bus, no GTK) on Linux,
`tray-icon` on Windows (created on the window's thread). Closing goes to the
tray only if a tray actually registered. Sounds are synthesised WAVs played with PlaySound or
`pw-play`/`paplay`/`aplay`: linking an audio library would need ALSA on Linux
and stop reelgene from starting at all where it is missing.
Notifications (`notify.rs`) come when a batch ends and the window is not in
front: D-Bus `Notify` through the zbus ksni already brings (tested against a
private `dbus-daemon` with a stand-in service), a WinRT toast on Windows
through the `windows` crate eframe already brings. Windows drops toasts from
a program it does not know, so the app id is registered under
`HKCU\Software\Classes\AppUserModelId\reelgene` first — the one trace
reelgene leaves in the registry.

## Layout

Four packages, each depending only on the ones below it in this picture. The
program is the root package; the three libraries it is built from are under
`crates/` (their package names keep the `reelgene-` prefix):

```
src/                    package `reelgene`: the executable
  main.rs cli.rs term.rs  start-up, the command line
  ask.rs help.rs        its questions; `-h`, in the window's language
  native.rs             started by a browser: the extension's native host
extension/              the browser extension (MV3), built into the program
  sniff.js              what counts as a video link (node --test: test/)
docs/tutorial.html      the tutorial, built into the window
tests/cli.rs            the real binary against a local server
tests/desktop/          the real binary's tray and scales, on two desktops
crates/core/            package `reelgene-core`: the engine, no UI
  src/error.rs          one typed error; is_transient / is_expired_url
  src/failure.rs        its kind, for a front end to word
  src/net.rs            redact, is_private, may_follow
  src/hls.rs crypto.rs  M3U8 parsing, AES-128 (from reelhold)
  src/date.rs           dates as day counts
  src/pgp.rs            OpenPGP signature check
  src/cookies.rs        imported cookies: check, seal, lend to yt-dlp
  src/tools/            yt_dlp.rs (official only), ffmpeg.rs (fetch, watch)
  src/http.rs           the one client: retries, backoff, ranges, resume
  src/paths.rs          safe names and the naming template
  src/detect.rs         links in clipboard text
  src/resolver/         the site seam: mod.rs, direct.rs, page.rs, ytdlp.rs, extra.rs
  src/sift.rs           the video among adverts and previews: measure, judge
  src/store.rs          SQLite actor
  src/engine/           scheduler (mod.rs), worker.rs, meter.rs
  src/mux.rs            concat, ffmpeg, media checks, Mark of the Web
  tests/                http.rs, engine.rs, support/ (fake CDN)
crates/app/             package `reelgene-app`: what the front ends share, no UI
  src/app.rs            App::open (places, lock, settings, ffmpeg, log) and the engine
  src/places.rs settings.rs instance.rs handoff.rs logging.rs report.rs format.rs
  src/platform.rs       which, reveal, console attach, locale, reduced motion
  src/browser.rs        the extension's host: registration, messages
  src/seal.rs           how cookies are kept: DPAPI on Windows
crates/gui/             package `reelgene-gui`: the window; the only one that knows egui
  src/gui/              mod (Gui, run), desktop, model, view, dialogs, text,
                        why (failures in words), theme, widgets, tests
  src/tray.rs sound.rs notify.rs clipboard.rs icon.rs tutorial.rs
  assets/               Inter fonts; font licences
```

The rest of the program reaches the window only through `reelgene_gui::run`,
so the toolkit can be replaced (or a second one tried) without touching the
CLI, the settings or the engine. `cargo build -p reelgene --no-default-features`
builds the command line alone, without any window toolkit; CI keeps it
compiling, because features the window turns on for the whole graph (once:
`log`'s `std`) are missing there.

## Testing

The engine is tested against `tests/support`, a hand-rolled HTTP/1.1 server
with scripted faults (status codes with `Retry-After`, dropped connections,
stalls). Every behaviour — resume, expiry, pause, shutdown and restart,
changed playlists, DRM, the local-network guard — has an end-to-end test
there. GUI tests use English strings (the test context has no CJK fonts; the
one Chinese test allows missing glyphs) and must give every input widget an
accessible name, which kittest checks.

**On a desktop** (`tests/desktop/`): the tray needs a panel that shows tray
icons and the window a display that can be scaled, which neither CI's tests
nor Xvfb alone have, so it runs by hand: after touching `tray.rs`, `run`'s
window loop, closing, or upgrading eframe or ksni. `run.sh` starts the
program in rootless podman containers and `inside.py` drives it: X11 and
Wayland, `tray` and `scaling`, side by side, in about half a minute; look at
the screenshots in `target/desktop/`. The containers get no network, home
folder, display or D-Bus of the host, and give their results back as a tar on
stdout.

*Tray*, over D-Bus: the icon drawn, closing to the tray and back, a second
start, Start/Stop, Quit, a restarted panel, Chinese, the setting switched
off, no tray at all. Its first run found that on Wayland, with the window
closed, Stop stayed "Stop" and could not be undone from the tray: only the
window told the menu. On Linux the menu now follows the queue itself
(`Desktop::watch_running`).

*Scaling*, measured on a picture of the screen: the window's size in points,
the Add button's in pixels, and how many edges are sharp (a stretched picture
has none); the size remembered between starts at different scales; a screen
smaller than the window; a click (X11's test pointer; sway without a mouse
gives windows no pointer). Changing the scale of an open window is right on
Wayland and wrong on X11, in winit 0.30.13: `refresh_dpi_for_monitor` resizes
the window but leaves `last_monitor`, so `scale_factor()` stays the old one
and the next configure event resizes it again. Not worked around: rare, the
next start draws right, and only the size is left to set by hand. Look again
when winit is upgraded.

## Conventions

- Conventional Commits; a body only for what the diff cannot say, as terse
  bullets.
- Comments say why. Match the surrounding code's density.
- Before every commit, grep for site names (rule 1).

## Releases

A `v*` tag runs `.github/workflows/release.yml`: Windows x86-64 built
natively, Linux x86-64 and ARM64 with `cargo zigbuild` against glibc 2.31, all
published as a release with SHA-256 checksums, as gamegene does. The files are
`reelgene-windows-x64.exe`, `reelgene-linux-x64` and `reelgene-linux-arm64`
(Roger, 2026-12-30; before, `reelgene.exe` said nothing of the system), never
with a version: a new file replaces the old one, and the browser's
registration names the program by its path. The release
waits for `ci.yml` on the tagged commit, for the Windows exe to answer the
browser and for both Linux files to start on Debian 11; a new advisory
(`cargo deny`) stops it too. Actions are pinned by commit, Zig and
cargo-zigbuild by version: what they run ends up in people's downloads. A tag with
a `-` (`v0.1.0-rc.1`) is a pre-release: downloadable for trying on real
machines, never shown as the latest; the plain tag follows once it passes.
