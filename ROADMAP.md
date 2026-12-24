# Roadmap

## v0.1.0 — the first release

Clipboard detection, the queue (add, pause, resume, retry, remove; survives
restarts), HLS and direct downloads (AES-128, fMP4, byte ranges, separate
audio), series with an episode picker, naming templates, the window (tray,
animations, sounds, notifications, English and Traditional Chinese), the
CLI, portable mode; single-instance hand-off (starting reelgene again
brings the window back; `reelgene get/add URL` passes its links to the one
running); a free-space check; a proxy (the system's, none, or HTTP/SOCKS); a
speed limit changeable while downloads run; download hours; pacing (one
item a site at a time, with a random pause between); for pages without a
resolver, the video the page names in its HTML, then the user's own yt-dlp,
with episodes added one page at a time filed under their series; choosing
among qualities, with sizes, one or several; settings in pages; a light/dark
switch; the version shown in the window; a tools folder for ffmpeg, with
directions in Settings and no restart needed; yt-dlp fetched and checked
against the signature on its official release, before every run; ffmpeg
fetched and checked against its build's checksum, and watched for changes;
a tools folder of its own, never among downloads, that takes its tools
along when moved; ffmpeg and yt-dlp imported from files downloaded by hand,
yt-dlp from a mirror, always checked; cookies for videos that need signing
in; ffmpeg limited to media formats, and a reminder when it gets old; a
browser extension (Chrome, Edge, Firefox and other Chromium browsers) that
finds the playlists and videos a page plays and hands them over through
Native Messaging, with the page's title and Referer, the video listed first
and adverts set apart; playlists named only in a page's scripts found, with
adverts and previews left out.

Release candidates (`v0.1.0-rc.N`) are published as pre-releases to try;
`v0.1.0` follows once these pass:
- (done 2026-12-06, rc.27: the extension's **Download** in Chrome on
  Windows, with reelgene closed too, which it then starts.)
- (done 2026-12-24: a desktop's display scaling on Linux, 1x to 3x, on Xfce
  under X11 and sway under Wayland, in a container:
  `tests/desktop/run.sh`. One flaw is winit's: on X11, a scale changed
  while the window is open makes it too large and draws it at the old scale
  until reelgene is started again, and the size has to be set right by
  hand.)
- (done 2026-12-23: the tray on Linux, on Xfce's panel under X11 and on
  waybar under Wayland, in the same container. Not on GNOME, which needs an
  extension to show tray icons, nor on KDE.)
- (done since 2026-11-14: the Windows executable used on a real Windows
  machine, rc.12 to rc.20: the window, settings, downloads, ffmpeg
  imported, the extension set up.)
- (done 2026-12-05: the window on a real X server, a virtual one with
  software OpenGL: it starts, draws the Traditional Chinese interface and
  Chinese titles, and shows a finished and a waiting video.)
- (done 2026-10-22/24: a real yt-dlp, fetched and checked, read a 1080p
  video in HLS with separate sound; a fetched ffmpeg 9.0 joined picture and
  sound into one MP4.)

## Next

- **Picture posts** from sites: a site resolver that finds a post's
  pictures. What they need is in place (2026-12-05): `ItemKind::Picture` on
  each item, pictures saved by their bytes' format, posts called pictures
  or items and named as posts in the window and the command line.
- **Cookies for resolvers**: done 2026-12-05 (`Ctx::cookie_header`; the
  page resolver reads a page signed in when it shows no video without). On
  Linux the jar is a file only the user can read; the system keyring
  (Secret Service) would be better where one runs.
- The resolvers that find such posts live on the private branch, as all
  site resolvers do.

## Held

Not needed for reelgene to work; each waits for something only a person can
supply (a browser to test in, real samples, a site to try).

- **A Rust TS → MP4 remuxer** (H.264/H.265 + AAC, about 1,500 lines), so the
  common case needs no ffmpeg. CI compares it against ffmpeg on the same
  samples with ffprobe (duration, frame count, A/V sync); unusual streams
  fall back to ffmpeg, then to `.ts`.
- **`reelgene doctor` resolver checks**: one real request per resolver, to
  tell which ones a site change has broken.
- **A fresh copy for a pasted playlist that lapsed mid-download**: paste it
  into the failed job, keep the pieces already fetched (matched by path
  without the query), fetch the rest. Waits for a download that actually
  outlived its signatures: pasted jobs start first now, and a 5-minute
  video took 14 s (2026-11-28).

## Later

- **DASH manifests whose picture and sound come in many small pieces**
  (yt-dlp's `http_dash_segments`): said to be unsupported now. The pieces
  are an init section and fragments, as in an fMP4 playlist, so the HLS path
  could take them.
- **A signed Firefox add-on.** Firefox runs the extension now, but only as
  a temporary add-on that it forgets on restart; release Firefox installs
  only add-ons Mozilla has signed. Unlisted signing on addons.mozilla.org
  is automatic: the release workflow could sign the folder with `web-ext
  sign` and attach the `.xpi`, given an AMO API key as a repository secret.
- The extension in the Chrome Web Store, so Developer mode is not needed
  (the store's ID joins `allowed_origins`).

- Auto-update, only with signed updates (minisign).
- Code signing for the Windows executable.
