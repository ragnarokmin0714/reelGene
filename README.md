# reelgene

A portable video downloader for Windows and Linux. Copy a link and it shows
up; pick episodes; the downloads survive closing the program, losing the
network or leaving it overnight, and pick up where they stopped.

> **Status: v0.1.0, the first release.** About 400 automated tests run on
> Windows and Linux for every change. The release candidates have been used
> on a real Windows machine since November 2026; on Linux the program has run
> on Xfce (X11) and sway (Wayland) in a container, not yet on GNOME or KDE.
> What comes next is in [`ROADMAP.md`](ROADMAP.md).

## What it does

- **Watches the clipboard** (on by default, one switch to turn off). Copy a
  link anywhere and it is listed, ready to add; nothing is fetched until you
  add it. Ordinary web pages are ignored; only links reelgene can download
  appear. A `.ts` link is marked as what it nearly always is, a few seconds
  of a video: the whole video comes through its `.m3u8` playlist or the
  browser extension.
- **Finds what a page plays**: the browser extension lists the playlists
  and video files the page you are watching loads, and sends the one you
  pick to reelgene with the page's title and the Referer its server checks
  (see [The browser extension](#the-browser-extension)).
- **The pictures of a post**: open the post, and the extension lists its
  pictures at their largest, a carousel's as you go through it. Tick the
  ones you want; they are saved in one folder, in the post's order (see
  [A post's pictures](#a-posts-pictures)).
- **Pages that name their video**: give reelgene the page's address. A
  video in the page's player is found directly; one named only in the
  page's scripts is found too, after each playlist there is measured, and
  adverts and previews (short ones, advert networks) are left out. Pages
  that build the address while playing go to yt-dlp, or use the extension.
- **HLS playlists and direct video links**: `.m3u8` (AES-128 encrypted
  included, fMP4 or MPEG-TS, separate audio tracks) and plain files such as
  `.mp4`.
- **Pictures**: a link to a JPEG, PNG, WebP, AVIF or GIF picture is saved as
  one, named by what the file turns out to be, whatever its link says. A
  post of several pictures (or pictures and videos) from a site that has
  them is counted in pictures or items, and saved in a folder named after
  the post.
- **Series in one go**: when a link holds many episodes, tick the ones you
  want — all, none, or a range like `1-10,15` — and they queue together.
- **Resumes everything**: a playlist resumes segment by segment, a file byte
  by byte. Signed links that expire are fetched again by themselves. If the
  video changed on the server in the meantime, the episode starts over
  instead of splicing two versions into a broken file.
- **A queue you control**: pause, resume, retry, remove, rename what is
  finished; how many episodes
  at once; how many connections per site (kept low by default, which also
  keeps accounts from looking like abuse). Rate limits from servers are
  respected, and a temporary failure retries by itself later.
- **Checks what it saves**: a server that answers with an error page
  instead of video is caught (after trying fresh links) rather than saved as
  a broken file; so is a decryption key that does not fit; a file that plays
  far shorter than its playlist says is flagged.
- **Says what went wrong and what to do about it**, in the window's language,
  with the technical detail on hover.
- **File names you choose**: `{series}/{index} {title}` by default, so
  episodes sort and each series gets a folder; a single video that is not
  part of a series is just `{title}`, straight in the download folder.
- **A window and a command line**, the same engine underneath. The window
  has a tray icon, English and Traditional Chinese, optional animations that
  follow the system's reduce-motion setting, and two optional sounds — one
  when the whole batch is done, one when something fails — with quiet hours.
- **Portable**: one executable, no installer.

## What it will not do

- **DRM**: content protected by Widevine, PlayReady or FairPlay is detected
  and refused with that name. reelgene does not break protection.
- **Watermarks**: reelgene never removes watermarks, logos or other marks
  that identify the rights holder.
- Many sites' terms forbid downloading, and downloading a lot with a logged-in
  account can get it suspended. reelgene is a tool for personal use; what you
  download is your responsibility.

## Getting it

Download from the releases page:

| System | File |
|---|---|
| Windows 10/11 (x86-64) | `reelgene-windows-x64.exe` |
| Linux x86-64 / ARM64 | `reelgene-linux-x64`, `reelgene-linux-arm64` |

The names stay the same from one version to the next: put the new file in
place of the old one. Up to 0.1.0-rc.35 they were `reelgene.exe` and
`reelgene-x86_64-linux` or `reelgene-aarch64-linux`; delete such a file, or
the browser goes on starting it.

Each release lists SHA-256 checksums. The Linux builds run on any
distribution with glibc 2.31 or newer (Ubuntu 20.04+, Debian 11+, RHEL and
Rocky 9+); servers without a desktop can still use the command line.

**Portable mode**: put an empty file named `reelgene.portable` next to the
executable, and settings, the queue and downloads all live beside it.

**Windows**: the executable is not code-signed yet, so SmartScreen may warn
the first time. A program that watches the clipboard and downloads files can
also look suspicious to antivirus software; the source is here to check.

**Linux**: the tray icon needs a desktop that shows StatusNotifierItem icons
— KDE, Xfce and most others do; GNOME needs the AppIndicator extension.
Without a tray, closing the window quits. Sounds play through `pw-play`,
`paplay` or `aplay`, whichever is installed.

## The window

**Tutorial**, in the status bar and in the middle of an empty queue, opens a
guide with pictures in the browser, in Traditional Chinese: one page built
into the program ([`docs/tutorial.html`](docs/tutorial.html); download it to
read it without reelgene), which needs no network.

Run `reelgene` with no arguments. Paste a link in the box at the top — Ctrl+V,
the **Paste link** button (which reads it at once), or the box's right-click
menu — or just copy one anywhere, and it is read and queued; a series opens
the episode picker first. **Start** and **Stop** run or hold the whole queue; each series
and episode has its own pause, resume, retry, remove and open-folder buttons,
and a finished one can be renamed in place (the pencil): it stays in its
folder, keeps its extension, and is never given another file's name.
**Settings** covers the download folder, file names, quality, how much runs
at once, ffmpeg, the clipboard, sounds, animations and language, and can
export a problem report; it is split into pages (downloads, connections,
look and sounds, behaviour), and the theme can follow the system or stay
light or dark — the sun/moon button switches at once. reelgene takes the
quality set in Settings → Downloads (the best, by default) from those the
video comes in, and says which it got and about how big: in the message when
it is added, in the episode picker, and beside the series in the queue
(`reelgene add` and `list` say it too). To choose yourself each time, turn on
**Ask which quality when a video comes in several** (Settings → Behaviour):
reelgene then lists them with their estimated sizes; tick one, or several to
get each (**All qualities** ticks them all). The window shows its version in the title bar and
remembers its size and place. Starting
reelgene again while it runs brings the window back instead of opening a
second one. When a batch ends while the window is closed or in the
background, a system notification says how it went (Settings can turn it
off).

## The command line

```sh
reelgene "https://example.com/watch/42"                    # choose what to take, then download
```

A link alone is enough. When it holds several videos, or comes in several
qualities, reelgene lists them with their numbers: type `1,3` or `1-5` to take
those, Enter for all of the videos or the default quality, `q` to skip the
link. Several qualities of one video get theirs in the file name. With
`--quality` or `--episodes`, or with nobody at a terminal to answer, it asks
nothing. While reelgene's window is open the link goes there, and the window
asks.

```sh
reelgene -h                                                # every command, with examples
reelgene get https://example.com/show/index.m3u8          # download now, never asking: for scripts
reelgene get URL --episodes 1-5,8 --quality 720 -o ~/Videos
reelgene add URL -H "Referer: https://example.com/"       # queue for later
reelgene run [--limit 2M]                                  # work through the queue
reelgene list                                              # what is queued, done, failed
reelgene resume [JOB]                                      # queue failed or paused again
reelgene pause [JOB]
reelgene rm JOB [--delete-files]
reelgene doctor                                            # where things are, ffmpeg, resolvers
reelgene ffmpeg [--accept | --from FILE]                   # fetch ffmpeg, checked, or import one
reelgene yt-dlp [--check | --from FILE]                    # fetch the official yt-dlp, or import one
reelgene cookies [import FILE | remove]                    # cookies for videos that need signing in
reelgene browser [install | remove]                        # the browser extension: set up, undo
reelgene report                                            # a problem report, in this folder
reelgene licenses                                          # reelgene's and its fonts' licences
```

`Ctrl-C` stops cleanly; `reelgene run` continues later. The exit code is 0
when everything finished, 1 when something failed. Only one reelgene runs per
data folder. While one runs (the window, or `reelgene get` / `run`),
`reelgene get URL` and `reelgene add URL` pass their links to it and return,
with `--title` and `-H` headers; other options such as `-o` cannot be passed
that way, and other commands wait for it to close (`doctor` always works).

`-h` after a command lists its options (`reelgene get -h`), in Chinese when
reelgene's window is. Put links in quotes: most shells give a `&` in one a
meaning of its own.
The videos of a post are downloaded from the post's address; its pictures only
through [the browser extension](#a-posts-pictures), or each by its own link.

Headers given with `-H` are saved with the job, because a resume needs them
too; do not pass anything you would not keep on disk.

On Windows the release build is a GUI program, which a terminal does not wait
for: run from one, it prints there, but the prompt may return before the
output ends. So that an answer reaches reelgene and not the shell, it opens a
console window of its own when it has something to ask, and goes on there.

## ffmpeg (optional)

reelgene downloads and joins everything itself. With
[ffmpeg](https://ffmpeg.org) available it also turns `.ts` into `.mp4`
(copying the streams, not re-encoding: seconds, no quality loss) and merges
separate audio into the video. Without it you get `.ts`, and separate audio
is saved next to the video.

reelgene does not include ffmpeg. **Settings → Tools → Get ffmpeg** (or
`reelgene ffmpeg`) fetches one into reelgene's tools folder; no restart
needed. The "ffmpeg not found" badge in the status bar leads there.

- ffmpeg's developers publish source only, and nobody signs builds. reelgene
  fetches [BtbN's](https://github.com/BtbN/FFmpeg-Builds) static LGPL build
  of the newest release branch (about 120–170 MB) and checks it against the
  checksum published with it. That proves the download is intact, not who
  made it: weaker than yt-dlp's signature, and enough for a program that here
  only copies streams between local files reelgene wrote.
- Or download a build yourself and press **Import ffmpeg…** (`reelgene
  ffmpeg --from FILE`): pick the build's `.zip` or `.tar.xz` as it came, and
  reelgene takes out only `bin/ffmpeg`, or pick `ffmpeg.exe` itself. It must
  run as ffmpeg, or the one there before stays. Cloning ffmpeg's GitHub
  repository or taking its "Download ZIP" gives source code, with no
  `ffmpeg.exe` in it: take a build instead, such as BtbN's
  `ffmpeg-nX.Y-latest-win64-lgpl-X.Y.zip`. Builds with `-shared` in the name
  are refused: their `ffmpeg.exe` does not start without the DLLs beside it.
  `.7z` archives are not read; unpack them and pick the `ffmpeg.exe`.
- Putting `ffmpeg.exe` (Windows) or `ffmpeg` in the tools folder yourself
  and pressing **Check again** works too. reelgene also finds ffmpeg at the
  path set in Settings, or on `PATH` (never in the current folder); on Linux
  your distribution's package is a good choice.
- The ffmpeg in the tools folder has its checksum recorded the first time it
  is used. If the file changes afterwards it is not run until you press
  **Check again** (`reelgene ffmpeg --accept`), or fetch it again.
- A snapshot build that says when it was built (BtbN's do) gets a reminder
  once it is over half a year old: **Update ffmpeg** brings its security
  fixes. Release and distribution builds carry no date and are left alone.

**Convert to MP4** can be switched off to keep downloads as they came.
ffmpeg is only ever given local files: reelgene does all the networking
itself. It may read them only as the media formats a download can be (TS,
MP4, WebM, bare audio), so a "segment" that is really a playlist or a script
cannot make it read other files on your disk.

## The tools folder

ffmpeg and yt-dlp are fetched to, and looked for first in, the tools folder:
`tools` beside the program in portable mode, else `tools` in reelgene's data
folder (`reelgene doctor` prints it). Settings → Tools shows the folder in
use and can name another one (the round arrow puts the default back), but
not one inside the download folder or your Downloads folder: downloaded
files must never land beside the programs (Windows loads a program's DLLs
from its own folder first). When you change it, **Move ffmpeg and yt-dlp
here** (on unless you untick it) takes them along, so nothing is fetched
again; one already in the new folder is kept. Portable installs from before
`tools` existed kept these beside the program, and they are still found
there.

The download folder in Settings → Downloads works the same way: the folder
in use is in the field, ready to edit, and a folder that does not exist yet
is made with the first download. A path that is not a full one, or is a
file, cannot be saved.

## The browser extension

A page that plays a video loads it from somewhere: a playlist (`.m3u8`) or a
video file. The reelgene extension for Chrome, Edge and Firefox (Brave,
Vivaldi and Chromium work too) watches for those requests and lists them
under its toolbar button, with a count on it. reelgene measures the
playlists, so the video comes first with its length, and short ones (adverts,
previews), ones served by advert networks and other qualities of it are
folded away below, each saying why; they can still be downloaded. Two
videos that only run as long (this episode and the next one the site loads
ahead) both stay in the list, the one playing first. Reloading the page
starts a new list; on a site that goes to another episode without loading
a new page, what was found before is folded away under the current
episode's links. Click **Download** beside one and reelgene's window comes to
the front with a **Download** window, as for a pasted playlist: the title
and episode are taken from the page's title when it names one
(`《劇名》第5集`, `Show - Episode 5`), the episode is otherwise counted on
from the folder (or the last video), the file name can be typed over, and a
video in several qualities offers them, the settings' choice first. Nothing
is downloaded until **Add to the queue**. Closed that window by mistake? The
button now says **Download again** and opens it once more. The `Referer` and
`Origin` the browser sent go with it, which servers often check before they
hand out a video. If reelgene is closed, the extension starts it, and the
same **Download** window opens; should it not start, the window opens the
next time you open reelgene. Nothing is queued before you add it there.

**Let reelgene read this page**, under the list, hands over the page's
address instead, the same as pasting it into reelgene. Use it when a site
serves picture and sound in playlists of their own (they are listed as two
videos, and each is only the one or the other), or plays a video in pieces
that are not listed at all. reelgene then finds the video and its qualities
itself and joins picture and sound. Many such sites need yt-dlp, and joining
needs ffmpeg (both in Settings → Tools). Only the address goes along: for a
video that needs signing in, import its cookies.

Setting it up, once:

1. In reelgene, **Settings → Browser → Set up** (or `reelgene browser
   install`). This writes the extension into reelgene's data folder and lets
   the browsers start reelgene for it.
2. In the browser, open its Extensions page (`chrome://extensions`,
   `edge://extensions`), turn on **Developer mode**, choose **Load unpacked**
   and pick that folder (Settings shows it, and **Open extension folder**
   opens it). In Firefox, open `about:debugging#/runtime/this-firefox`,
   choose **Load Temporary Add-on…** and pick `manifest.json` in its
   `firefox` folder. Firefox forgets such an add-on when it closes, so this
   is done again after each restart until a signed version is published.

The extension comes with reelgene and is updated with it: reelgene rewrites
its folder when it starts, and the card in the browser's Extensions page
shows the version loaded. The browser keeps running the files it loaded,
so after updating reelgene press the reload button on that card (Firefox:
load it again); until then the extension's popup says so. A reelgene moved
to another folder is found again the next time its window opens there;
until then the browser cannot start it, and the popup says **reelgene not
found**, where it was last started from, and how to mend it. A portable
copy carries its extension folder along: its window then says to load the
extension again from the new place.
**Remove** in Settings (or `reelgene browser remove`) undoes step 1; remove
the extension in the browser yourself.

**When the extension says "Error when communicating with the native
messaging host".** The browser tells no more than that, so reelgene writes
down each time a browser starts it, what it was asked and how that went,
links without their secrets. **Settings → Export a problem report** puts
those lines in one text file with the rest, under *native host log*, with
which program each browser starts under *browser extension*. If a browser
starts another reelgene (an older copy left in another folder), the window
says so when it opens, and the report says *starts ANOTHER reelgene*:
press **Set up again** in Settings → Browser of the reelgene you use, then
reload the extension. If there are no host lines at the time of the error,
the browser started some other program too. Up to 0.1.0-rc.22 on Windows,
that was always so: Chrome and Edge start the program through cmd.exe,
which could not start the path reelgene gave them; 0.1.0-rc.23 gives a
plain one and corrects the old registration when its window opens.

**When reelgene finds no video on a page.** Some players build the video's
address in scripts, which only a browser runs, so reelgene cannot see it.
Such a page stays in the detected links as *No video found here*, with
**Open in browser**: reelgene opens it in your default browser, with a
one-time token in the address's `#` part (which never reaches the site).
Press play there; the extension sees the token and sends what that tab
plays back to reelgene by itself, a few seconds after the requests settle.
The finds join the detected links with the page's title and their length,
adverts marked and kept out of **Add all**. Nothing is queued until you
press **+**. Other tabs are never sent; reelgene takes only tokens it gave
out in the last half hour; with reelgene closed, nothing happens.

What it does not do: from any other tab it sends nothing until you click,
keeps its list only in the browser's memory for the open tab, and never
passes cookies or sign-in headers, so a video that needs your session
cannot be downloaded this way.
Signed links can expire within minutes: send a link while the page is
playing. DRM-protected video is refused, as everywhere in reelgene.

### A post's pictures

Open the post itself, click the extension's button and choose **List this
post's pictures**. It lists what the page has loaded, each at the largest
size the page names; avatars and other small pictures are left out, and
pictures that lead to other posts are folded away, unticked. Many carousels
load only the next picture or two: go through the post on the page, then
click the button again, and those you passed have been added in order. Tick
the ones you want and choose **Download pictures**. reelgene comes to the
front with their names and folder; nothing is downloaded until you add them
there.

The extension reads one page, the one you have open, and only after you ask;
it does not scroll, turn pages or open others, and reelgene never signs in
for it. The pictures download one at a time with a pause of one to four
seconds (or the pause set in Settings → Connections), and before other
waiting downloads, since their links expire. If the site refuses one, the
rest of that post is not asked for: go back to the post and list its pictures
again. Videos in a post are found as any video is, by playing them. Many
sites' terms do not allow saving what others posted, or automated downloads:
keep to what you may keep.

## Pages without a resolver

Add a video page that no resolver knows, and reelgene first reads the page
itself, as a browser would: many sites write the video's address into the
page (`<video>`, `<source>`, or the `og:video` tag for link previews). The
page is read again before every attempt, so signed links stay fresh. Only
links you add are read this way, never what the clipboard picks up.

## A playlist's text

Sometimes all there is to copy is the playlist itself: the text a browser's
developer tools show for it, starting with `#EXTM3U`. Paste it into the link
field (or use **Paste playlist text…** in its right-click menu, or open a
saved `.m3u8` file) and it opens in a window of its own; copied while
reelgene watches the clipboard, it shows up among the detected links as one
row, not as every piece in it. The window tells how many pieces and how long
it is, and whether it is encrypted. **Check** does what the download would
start with: it fetches the key and the first piece, decrypts the piece and
looks at what came out, and says where it stopped if it did (the key refused,
the piece refused, or a key or IV that does not fit); it runs by itself as
soon as a playlist is pasted. Give it a **Title** and, for a series, an
**Episode**: `3` saves it as `Title-3`, the number as it is, with no
leading zeros (left empty, the title is the playlist's folder name). The
episode is filled in for you, `1` when there is none of that title yet. The
next playlist pasted starts with the same title and the next episode, counted
one of two ways, picked beside it:
**After the folder's newest** (the default) takes the highest episode of
that title in the download folder and the queue and adds one, so a missing
episode never makes two files the same number, and names the missing ones,
a click away; **After the last one added** counts on from the video added
before, until reelgene closes. An episode that is there already is said to
be. **File name** shows the whole name the file gets; type over it for a
name of your own, which then stays as typed until **Default** puts the
title-and-episode one back. When the name is taken, by a file there or a
video in the queue, the window asks what to do, each time, never
remembering it: **Keep both** (the default) saves the new one as
`Name (2)`, **Replace** puts it in place of the old file once it has
finished downloading (if the old one is open somewhere and cannot be
replaced, the new one is kept as `Name (2)` and you are told), and a taken
episode also offers the next free one. **Add to the queue** then downloads it as one
video, ahead of anything waiting in the queue and, if every place is taken,
in one more beside them, so that its links do not lapse while it waits. A
web page can be given for servers that check the Referer.

Its links must be absolute: a relative one meant "beside wherever the
playlist came from", which a pasted copy no longer knows; for those, add the
playlist's own link or send it from the browser extension. The links are
signed and expire, and nothing can renew them from the text, so paste and
add while the video is playing; if they lapse mid-download, copy the
playlist again and add it again. DRM-protected playlists are refused, as
everywhere.

## yt-dlp (optional)

A page that names no video in its HTML (the player loads it by script) can
still be added with [yt-dlp](https://github.com/yt-dlp/yt-dlp): reelgene asks
it what the page holds and where the video is, then downloads with its own
engine, so resume, the speed limit and the local-network guard apply as
usual. Only links you add yourself go to yt-dlp, never what the clipboard
picks up. It is run with `--ignore-config`, and DRM-protected videos are
refused.

Many large sites keep picture and sound in **two separate files**. reelgene
downloads both at once, each resumed where it stopped, and joins them with
[ffmpeg](#ffmpeg-optional) without re-encoding. It does so when the site has
nothing else, or when its complete file or HLS playlist stops at a lower
quality. Without ffmpeg it takes the complete one if there is one, else it
saves the sound beside the video. Of several encodes of one height it takes
H.264, which plays everywhere, though newer ones are smaller. Where a site
cuts both into many small pieces (a DASH manifest), they download like the
segments of an HLS video: several at once, going on from the pieces already
on disk. A live DASH stream does not work; reelgene says so.

**Only the official yt-dlp runs.** yt-dlp signs every release: a list of its
files' SHA-256 checksums, with an OpenPGP signature from yt-dlp's release
key, which reelgene has built in (fingerprint
`AC0C BBE6 848D 6A87 3464  AF4E 57CF 6593 3B5A 7581`). Before yt-dlp runs,
reelgene checks that its checksum is in the latest release's list and that
the list is signed by that key; after that, only that the file has not
changed since. A copy someone altered — on the way, on a mirror or on disk —
never runs.

- **Settings → Tools → Get yt-dlp** (or `reelgene yt-dlp`) fetches the
  latest official build into the tools folder, checked before it is put
  there. Press it again to update; yt-dlp needs updating often, as sites
  change.
- **Import yt-dlp…** (`reelgene yt-dlp --from FILE`) takes one you
  downloaded yourself, checked the same way: it must be the latest official
  build, and one for this system.
- **Download source** (`yt_dlp_source`) fetches from a mirror of yt-dlp's
  releases instead of GitHub: the folder address holding `SHA2-256SUMS` and
  the release files. Any mirror is safe, since what comes from it must still
  carry yt-dlp's signature, and an older release than the one checked before
  is refused.
- A yt-dlp of your own is found like ffmpeg (`yt_dlp` in `settings.json`, the
  tools folder, or `PATH`) and checked the same way, so it must be the latest
  official release. One from pip or a distribution package cannot be
  checked: allow it with **Run unofficial builds without checking them**
  (`yt_dlp_unofficial`), knowing a changed copy would then run too.
- Should yt-dlp ever change its key, point **Signing key**
  (`yt_dlp_key`) at the new `public.key` from yt-dlp's own repository, after
  comparing its fingerprint with the one yt-dlp announces. A key from anyone
  else lets their builds through.

### Videos that need signing in

Some videos are shown only to someone signed in: age-restricted or
members-only ones. yt-dlp then fails with "Sign in to confirm…" or a hint to
use cookies. Give reelgene the cookies of a signed-in browser once, and it
hands them to yt-dlp for such videos, and reads with them a page that shows
its player only to someone signed in:

1. Make a **separate account** for this, not your main one (for
   age-restricted videos, an adult one). Downloading with cookies can break a
   site's terms of use, and the account may be locked.
2. Open a **private window** and sign in with that account. Allow your
   cookie export add-on to run in private windows.
3. Export that site's cookies as `cookies.txt`, in the Netscape format.
4. **Close the private window at once** and do not browse with it again.
   Sites renew cookies as you browse, and the exported ones would stop
   working.
5. Import the file in **Settings → Tools → Import cookies.txt…** (or
   `reelgene cookies import FILE`), then delete the exported file: reelgene
   keeps its own copy.

When videos ask to sign in again, export and import anew (**Import
again…**). **Remove cookies** (`reelgene cookies remove`) forgets them;
`reelgene cookies` and `reelgene doctor` show what is imported, as a count
and the sites, never the values.

- yt-dlp gets the cookies **only after it said a video needs signing in**,
  for that one run, in a file only you can read that is deleted afterwards.
  Cookies the site renewed during the run are kept.
- A page reelgene reads itself gets them **only after it showed no video
  without them**, and only that site's, as your browser would send them;
  reelgene then reads that page signed in each time it fetches the video's
  link again. The video file and the playlists themselves never get them,
  nor any other site the page sends reelgene to.
- They go nowhere else: not into the queue, the log or a problem report.
- On Windows they are kept encrypted for your Windows account (DPAPI):
  another account or computer cannot read them, so after moving a portable
  copy to another computer, import them again. On Linux they are kept in a
  file only your account can read (as browsers keep theirs); in portable
  mode that file travels with the program, so keep such a copy on a disk
  only you use.

## Where files live

| | Settings | Queue | Downloads |
|---|---|---|---|
| Portable | `data/` beside the executable | `data/` | `downloads/` |
| Windows | `%APPDATA%\reelgene` | `%LOCALAPPDATA%\reelgene` | `Downloads\reelgene` |
| Linux | `~/.config/reelgene` | `~/.local/share/reelgene` | your Downloads folder `/reelgene` |

`REELGENE_HOME` puts everything in one folder instead. `settings.json` is
written on first run with every option spelled out. A log file a day goes in
`logs/` next to the queue and is kept for two weeks; a day's file stops at
10 MiB (a busy day writes some tens of KiB), so the logs never take more
than about 140 MiB.

When something goes wrong, **Settings → Export a problem report** (or
`reelgene report`) writes one text file with the settings, the queue, which
program each browser starts for the extension, and the recent log. Links in it have their query strings removed and your home
folder appears as `~`; read it before sending it anyway.

## Privacy and security

- **Clipboard**: only well-formed http(s) links are taken from it; the rest
  of what you copy is never stored, logged or sent anywhere.
- **Local network**: links to your own machine or network (a router's admin
  page, `localhost`) are listed but never opened without a click, and a link
  from the internet may not lead reelgene into your network, by redirect or
  by playlist.
- **Signed links stay private**: anything reelgene shows or logs has the
  query string removed, where such links carry their credentials.
- **Files**: names from websites are cleaned so nothing can escape the
  download folder or collide with Windows device names; a file download keeps
  only video, sound and picture extensions, so no `.exe` can land in your
  downloads (nor an SVG, which can carry scripts). On Windows,
  downloaded files are marked as coming from the internet, as browsers do.
- **Handing links over** between two reelgenes uses a private channel only
  your account can open (a Unix socket in a folder of yours; a named pipe
  closed to the network on Windows), never a network port that a web page
  could reach.
- **The browser extension** talks to reelgene through the browser's Native
  Messaging (the browser starts reelgene and passes messages over a pipe),
  which only this extension may use; never a local network port. It sends a
  link, the page's title, and the `Referer` and `Origin` of the request, and
  only when you click; cookies and sign-in headers stay in the browser. It
  reads a page's pictures only after you ask for them there, and goes on
  noting new ones in that page for half an hour.
- **Cookies** you import are kept like passwords and used only when a
  video asks to sign in: by yt-dlp, or for the page of that site (see
  [Videos that need signing in](#videos-that-need-signing-in)).
- **TLS** certificate checks cannot be turned off. No code is loaded at run
  time: everything is compiled in.

## Building

Rust 1.95 or newer:

```sh
cargo build --release          # target/release/reelgene
cargo test --workspace
cargo build --release -p reelgene --no-default-features   # command line only, no window
```

Linux release builds use [`cargo zigbuild`](https://github.com/rust-cross/cargo-zigbuild)
to target glibc 2.31. The design rules and the reasons behind them are in
[`CLAUDE.md`](CLAUDE.md).

Support for particular websites (listing a series' episodes from its page)
is not part of this repository; `resolver/extra.rs` is where a build adds its
own.

## License

MIT or Apache-2.0, at your option: [`LICENSE-MIT`](LICENSE-MIT),
[`LICENSE-APACHE`](LICENSE-APACHE).

The window uses the [Inter](https://rsms.me/inter/) typeface (SIL Open Font
License 1.1) and egui's built-in fonts; their licences are in
`crates/gui/assets/licenses/`, come with each release as
`THIRD-PARTY-NOTICES.txt`, and are shown by `reelgene licenses`.
