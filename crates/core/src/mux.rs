//! Turning downloaded parts into the file the user keeps.
//!
//! Both containers HLS uses are byte-concatenable by construction: MPEG-TS is
//! a stream of 188-byte packets, and fMP4 is an init section followed by
//! self-contained fragments. So joining needs no demuxer, and ffmpeg is an
//! optional extra that buys two things: TS → MP4 (seeks well, plays
//! everywhere) and merging a separate audio rendition.
//!
//! ffmpeg parses untrusted media, so it is run on a short leash:
//!
//! * it only ever sees local files — reelgene did all the networking — and
//!   `-protocol_whitelist file` enforces that even if a file says otherwise;
//! * it reads them only as the media formats a download can be
//!   (`-format_whitelist`): a "segment" that is really a playlist or a concat
//!   script would otherwise make it read other local files into the MP4;
//! * `-c copy` only: no decoders, so the attack surface is the demuxers;
//! * absolute paths with a `file:` prefix, so no name can be read as an option
//!   or a protocol; an argument array, never a shell;
//! * `-nostdin`, killed on cancel and when it stops writing;
//! * the binary itself is an absolute path, never looked up in the current
//!   directory (on Windows that is how a planted `ffmpeg.exe` gets run).

use crate::error::{Error, Result};
use std::ffi::OsString;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufWriter};
use tokio_util::sync::CancellationToken;
use url::Url;

/// Append `parts` in order into `out`, replacing it. Returns the bytes written.
pub async fn concat(parts: &[PathBuf], out: &Path) -> Result<u64> {
    let file = tokio::fs::File::create(out)
        .await
        .map_err(|e| Error::io(out, e))?;
    let mut w = BufWriter::with_capacity(1 << 20, file);
    let mut buf = vec![0; 256 << 10];
    let mut total = 0;
    for p in parts {
        let mut part = tokio::fs::File::open(p)
            .await
            .map_err(|e| Error::io(p, e))?;
        // By hand, not `io::copy`: its error does not say which of the two
        // files it was, and a full disk is about the one being written.
        loop {
            let n = part.read(&mut buf).await.map_err(|e| Error::io(p, e))?;
            if n == 0 {
                break;
            }
            w.write_all(&buf[..n])
                .await
                .map_err(|e| Error::io(out, e))?;
            total += n as u64;
        }
    }
    w.flush().await.map_err(|e| Error::io(out, e))?;
    w.into_inner()
        .sync_all()
        .await
        .map_err(|e| Error::io(out, e))?;
    Ok(total)
}

/// Whether bytes that should be media are a web page, JSON or XML instead —
/// what some CDNs send with status 200 when they refuse a request. Only clear
/// text is rejected: every media container starts with binary.
pub fn looks_like_text(head: &[u8]) -> bool {
    let head = &head[..head.len().min(512)];
    let head = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let start = head.iter().position(|b| !b.is_ascii_whitespace());
    let Some(start) = start else { return false };
    matches!(head[start], b'<' | b'{' | b'[')
        && head[start..]
            .iter()
            .all(|&b| b >= 0x20 || matches!(b, b'\t' | b'\n' | b'\r') || b >= 0x80)
}

/// Whether bytes start like media that reelgene joins: MPEG-TS (a sync byte
/// every 188), ISO BMFF (fMP4 and CMAF boxes), or packed audio (ID3, ADTS
/// frames). A wrong key turns a piece into noise, which starts like none of
/// these; each check looks at more than one byte so that noise rarely does.
pub fn looks_like_media(head: &[u8]) -> bool {
    let ts = head.first() == Some(&0x47)
        && head.len() > 188
        && (188..head.len().min(189 * 3))
            .step_by(188)
            .all(|i| head[i] == 0x47);
    let bmff = head.len() >= 8
        && matches!(
            &head[4..8],
            b"ftyp" | b"styp" | b"moof" | b"moov" | b"sidx" | b"emsg" | b"prft"
        );
    ts || bmff || head.starts_with(b"ID3") || adts(head)
}

/// Whether an init section says its samples are encrypted: `encv` or `enca`
/// where the codec's name goes, followed by the six zeros every such entry
/// starts with. That is Common Encryption, which the DRM systems share.
pub fn is_encrypted_init(init: &[u8]) -> bool {
    init.windows(10)
        .any(|w| matches!(&w[..4], b"encv" | b"enca") && w[4..] == [0; 6])
}

/// Two ADTS frames in a row: a sync word, a frame length that lands on the
/// next sync word.
fn adts(head: &[u8]) -> bool {
    let sync = |b: &[u8]| b.len() >= 6 && b[0] == 0xFF && b[1] & 0xF6 == 0xF0;
    if !sync(head) {
        return false;
    }
    let len =
        ((head[3] as usize & 0x03) << 11) | ((head[4] as usize) << 3) | (head[5] as usize >> 5);
    len >= 7 && head.get(len..).is_some_and(sync)
}

/// What a media file holds, as far as checking a conversion goes: its length
/// and whether it has picture and sound.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Streams {
    /// `None` when the file does not say.
    pub secs: Option<f64>,
    pub video: bool,
    pub audio: bool,
}

/// Rough length of an MPEG-TS file in seconds: the last video timestamp minus
/// the first (PTS, 90 kHz), read from the head and tail only. `None` when no
/// timestamps are found — not TS, or an unusual layout.
pub async fn ts_duration(path: &Path) -> Option<f64> {
    ts_streams(path).await?.secs
}

/// An MPEG-TS file's picture and sound and its rough length, read from the
/// head and tail only. `None` when no timestamps are found at all.
pub async fn ts_streams(path: &Path) -> Option<Streams> {
    const WINDOW: u64 = 2 << 20;
    let mut f = tokio::fs::File::open(path).await.ok()?;
    let len = f.metadata().await.ok()?.len();
    let mut head = vec![0; WINDOW.min(len) as usize];
    f.read_exact(&mut head).await.ok()?;
    let mut tail = vec![0; WINDOW.min(len) as usize];
    f.seek(SeekFrom::Start(len - tail.len() as u64))
        .await
        .ok()?;
    f.read_exact(&mut tail).await.ok()?;
    let (head, tail) = (timestamps(&head), timestamps(&tail));
    let video = !head.video.is_empty() || !tail.video.is_empty();
    let audio = !head.audio.is_empty() || !tail.audio.is_empty();
    if !video && !audio {
        return None;
    }
    // The length is the picture's while there is one.
    let of = |p: Pes| if video { p.video } else { p.audio };
    let first = of(head).into_iter().min();
    let last = of(tail).into_iter().max();
    let secs = first.zip(last).map(|(first, last)| {
        // PTS is 33 bits and wraps after about 26.5 hours.
        let span = if last >= first {
            last - first
        } else {
            last + (1 << 33) - first
        };
        span as f64 / 90_000.0
    });
    Some(Streams { secs, video, audio })
}

/// PTS of the PES headers in a run of TS packets, by kind.
struct Pes {
    video: Vec<u64>,
    audio: Vec<u64>,
}

fn timestamps(buf: &[u8]) -> Pes {
    const PACKET: usize = 188;
    let mut found = Pes {
        video: Vec::new(),
        audio: Vec::new(),
    };
    let Some(sync) = (0..PACKET.min(buf.len()))
        .find(|&k| buf.get(k) == Some(&0x47) && buf.get(k + PACKET).is_none_or(|b| *b == 0x47))
    else {
        return found;
    };
    let (packets, _) = buf[sync..].as_chunks::<PACKET>();
    for p in packets {
        if p[0] != 0x47 || p[1] & 0x40 == 0 {
            continue; // not a sync byte, or no PES starts here
        }
        let mut at = 4;
        if p[3] & 0x20 != 0 {
            at += 1 + p[4] as usize; // adaptation field
        }
        let Some(pes) = p
            .get(at..)
            .filter(|pes| pes.len() >= 14 && pes[..3] == [0, 0, 1])
        else {
            continue;
        };
        if pes[7] & 0x80 == 0 {
            continue; // no PTS
        }
        let b = &pes[9..14];
        let pts = (u64::from(b[0] >> 1) & 0x07) << 30
            | u64::from(b[1]) << 22
            | u64::from(b[2] >> 1) << 15
            | u64::from(b[3]) << 7
            | u64::from(b[4] >> 1);
        match pes[3] {
            0xE0..=0xEF => found.video.push(pts),
            0xC0..=0xDF => found.audio.push(pts),
            _ => {}
        }
    }
    found
}

/// An MP4's tracks and length, from its `moov` box alone, wherever in the
/// file it is. `None` without one: not an MP4, or one cut short before its
/// index was written.
pub async fn mp4_streams(path: &Path) -> Option<Streams> {
    // Hours of video index in a few MB; more is not an MP4 worth reading.
    const MOOV_MAX: u64 = 256 << 20;
    let mut f = tokio::fs::File::open(path).await.ok()?;
    let len = f.metadata().await.ok()?.len();
    let mut at = 0;
    while len - at >= 8 {
        let mut head = [0; 16];
        let n = (len - at).min(16) as usize;
        f.seek(SeekFrom::Start(at)).await.ok()?;
        f.read_exact(&mut head[..n]).await.ok()?;
        let (size, header) = box_size(&head[..n], len - at)?;
        if head[4..8] == *b"moov" {
            let body = size - header;
            if body > MOOV_MAX {
                return None;
            }
            let mut moov = vec![0; body as usize];
            f.seek(SeekFrom::Start(at + header)).await.ok()?;
            f.read_exact(&mut moov).await.ok()?;
            return Some(moov_streams(&moov));
        }
        at += size;
    }
    None
}

/// A box's size and header length from its first bytes, if it fits in the
/// `room` left from where it starts.
fn box_size(head: &[u8], room: u64) -> Option<(u64, u64)> {
    let size = u64::from(u32::from_be_bytes(head.get(..4)?.try_into().ok()?));
    let (size, header) = match size {
        0 => (room, 8), // runs to the end
        1 => (u64::from_be_bytes(head.get(8..16)?.try_into().ok()?), 16),
        n => (n, 8),
    };
    (size >= header && size <= room).then_some((size, header))
}

/// The boxes inside a box's body, as (type, body).
fn boxes(mut body: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let (size, header) = box_size(body, body.len() as u64)?;
        let kind = body.get(4..8)?.try_into().ok()?;
        let (this, rest) = body.split_at(size as usize);
        body = rest;
        Some((kind, &this[header as usize..]))
    })
}

fn moov_streams(moov: &[u8]) -> Streams {
    let mut found = Streams {
        secs: None,
        video: false,
        audio: false,
    };
    for (kind, body) in boxes(moov) {
        match &kind {
            b"mvhd" => found.secs = mvhd_secs(body),
            b"trak" => {
                let handler = boxes(body)
                    .filter(|(k, _)| k == b"mdia")
                    .flat_map(|(_, mdia)| boxes(mdia))
                    .find(|(k, _)| k == b"hdlr")
                    .and_then(|(_, hdlr)| hdlr.get(8..12));
                match handler {
                    Some(b"vide") => found.video = true,
                    Some(b"soun") => found.audio = true,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    found
}

/// The movie's length from its header; `None` for a fragmented MP4, whose
/// header says 0 (or "unknown") and whose length is in the fragments.
fn mvhd_secs(body: &[u8]) -> Option<f64> {
    let be32 = |at: usize| Some(u32::from_be_bytes(body.get(at..at + 4)?.try_into().ok()?));
    let (scale, duration) = match body.first()? {
        0 => (
            be32(12)?,
            Some(be32(16)?).filter(|d| *d != u32::MAX).map(u64::from)?,
        ),
        1 => (
            be32(20)?,
            u64::from_be_bytes(body.get(24..32)?.try_into().ok()?),
        ),
        _ => return None,
    };
    (scale > 0 && duration > 0 && duration != u64::MAX).then(|| duration as f64 / f64::from(scale))
}

/// `path`, or `path (2)`, `path (3)`… — the first that does not exist yet.
/// Only a look: whoever saves under it holds `Shared::naming` meanwhile.
pub fn unique_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (2u64..)
        .map(|n| path.with_file_name(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .unwrap_or_else(|| path.to_path_buf())
}

/// Tell Windows the file came from the internet (`Zone.Identifier`, "Mark of
/// the Web"), as browsers do. A no-op elsewhere; failures are ignored because
/// some filesystems (FAT, network shares) cannot store it.
pub fn mark_of_the_web(path: &Path, source: &Url) {
    #[cfg(windows)]
    {
        let mut ads = path.as_os_str().to_owned();
        ads.push(":Zone.Identifier");
        let mut host = source.clone();
        host.set_query(None);
        host.set_fragment(None);
        let _ = host.set_username("");
        let _ = host.set_password(None);
        let _ = std::fs::write(
            ads,
            format!("[ZoneTransfer]\r\nZoneId=3\r\nHostUrl={host}\r\n"),
        );
    }
    #[cfg(not(windows))]
    let _ = (path, source);
}

/// Where to find ffmpeg: the configured path, else reelgene's tools folders,
/// else `PATH` — absolute entries only, so the current directory is never
/// searched. A configured path that does not exist gives `None` rather than
/// silently using some other ffmpeg.
pub fn locate(configured: Option<&Path>, tools_dirs: &[PathBuf]) -> Option<PathBuf> {
    locate_program("ffmpeg", configured, tools_dirs)
}

/// The same search for any program reelgene may run (ffmpeg, yt-dlp).
pub fn locate_program(
    name: &str,
    configured: Option<&Path>,
    tools_dirs: &[PathBuf],
) -> Option<PathBuf> {
    let exe = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    if let Some(p) = configured {
        return (p.is_absolute() && p.is_file()).then(|| p.to_path_buf());
    }
    if let Some(p) = tools_dirs
        .iter()
        .map(|d| d.join(&exe))
        .find(|p| p.is_file())
    {
        return Some(p);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(&exe))
        .find(|p| p.is_file())
}

/// The exit code Windows gives a program whose DLLs are missing, as a
/// "shared" ffmpeg build copied without its DLLs. Unix codes never reach it.
const STATUS_DLL_NOT_FOUND: i32 = 0xC000_0135_u32 as i32;

#[derive(Debug, Clone)]
pub struct Ffmpeg {
    path: PathBuf,
    version: String,
}

impl Ffmpeg {
    /// Check that `path` runs and is ffmpeg. It must be absolute.
    pub async fn probe(path: &Path) -> Result<Self> {
        if !path.is_absolute() {
            return Err(Error::Invalid(format!(
                "the ffmpeg path must be absolute: {}",
                path.display()
            )));
        }
        let mut cmd = command(path);
        cmd.arg("-version").stdout(Stdio::piped());
        let out = tokio::time::timeout(Duration::from_secs(10), cmd.output())
            .await
            .map_err(|_| Error::Unsupported("ffmpeg -version did not answer".into()))?
            .map_err(|e| Error::io(path, e))?;
        if out.status.code() == Some(STATUS_DLL_NOT_FOUND) {
            return Err(Error::Invalid(
                "it cannot start without the DLLs a \"shared\" build comes with; take a zip \
                 without \"-shared\" in its name and copy only bin\\ffmpeg.exe"
                    .into(),
            ));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let version = text
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("ffmpeg version "))
            .and_then(|v| v.split_whitespace().next())
            .ok_or_else(|| Error::Unsupported(format!("{} is not ffmpeg", path.display())))?
            .to_owned();
        Ok(Self {
            path: path.to_path_buf(),
            version,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// As ffmpeg prints it: `7.1`, `n6.1.1`, `6.1.1-3ubuntu5`, `N-12345-g…`.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The major version, when the version string has one (git builds do not).
    pub fn major(&self) -> Option<u32> {
        let v = self.version.trim_start_matches('n');
        v.split(['.', '-']).next()?.parse().ok()
    }

    /// The day it was built, as days since 1970, when the version says:
    /// snapshot builds end in `-20261023` or start with `2026-10-23`.
    pub fn built(&self) -> Option<i64> {
        let parts: Vec<&str> = self.version.split('-').collect();
        let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
        let (y, m, d) = match parts[..] {
            [.., last] if digits(last, 8) => (&last[..4], &last[4..6], &last[6..]),
            [y, m, d, ..] if digits(y, 4) && digits(m, 2) && digits(d, 2) => (y, m, d),
            _ => return None,
        };
        let (y, m, d): (i64, u32, u32) = (y.parse().ok()?, m.parse().ok()?, d.parse().ok()?);
        ((2000..=2200).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d))
            .then(|| days_from_civil(y, m, d))
    }

    /// Stream-copy `video` (plus `audio`, if the rendition was separate) into
    /// an MP4 at `out`. No re-encoding: lossless and I/O-bound.
    pub async fn remux(
        &self,
        video: &Path,
        audio: Option<&Path>,
        out: &Path,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let size = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
        let bytes = size(video) + audio.map_or(0, size);
        self.copy(remux_args(video, audio, out)?, out, bytes, cancel)
            .await
    }

    /// Stream-copy one run of a video whose encoding changes partway into
    /// MPEG-TS, which can be joined to the next: TS repeats what a decoder
    /// needs to know, where an MP4 says it once, at the start.
    pub async fn to_ts(&self, input: &Path, out: &Path, cancel: &CancellationToken) -> Result<()> {
        let bytes = std::fs::metadata(input).map_or(0, |m| m.len());
        self.copy(ts_args(input, out)?, out, bytes, cancel).await
    }

    /// Run ffmpeg on `args`, which copy about `bytes` into `out`.
    async fn copy(
        &self,
        args: Vec<OsString>,
        out: &Path,
        bytes: u64,
        cancel: &CancellationToken,
    ) -> Result<()> {
        // Not a limit on the whole of it: a big film on a slow network drive
        // takes as long as it takes, while a stuck ffmpeg writes nothing.
        // Generous, as `+faststart` moves the whole file along at the end,
        // which not every system shows from outside.
        let quiet = Duration::from_secs(120 + bytes / 1_000_000);

        let mut cmd = command(&self.path);
        cmd.args(args).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| Error::io(&self.path, e))?;
        let mut stderr = child.stderr.take();
        let run = async {
            let mut log = Vec::new();
            if let Some(s) = stderr.as_mut() {
                let _ = (&mut *s).take(16 * 1024).read_to_end(&mut log).await;
                // Keep draining, or a chatty ffmpeg blocks on a full pipe.
                let _ = tokio::io::copy(s, &mut tokio::io::sink()).await;
            }
            (child.wait().await, log)
        };
        let (status, log) = tokio::select! {
            r = run => r,
            _ = untouched_for(out, quiet) => {
                return Err(Error::Unsupported(format!(
                    "ffmpeg wrote nothing for {}s",
                    quiet.as_secs()
                )));
            }
            _ = cancel.cancelled() => return Err(Error::Cancelled),
        };
        let status = status.map_err(|e| Error::io(&self.path, e))?;
        if status.success() {
            return Ok(());
        }
        let log = String::from_utf8_lossy(&log);
        if log.contains("not on whitelist") {
            return Err(Error::Unsupported(
                "ffmpeg was refused a part that is not audio or video (a playlist or script \
                 in its place?)"
                    .into(),
            ));
        }
        let last = log
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        Err(Error::Unsupported(format!(
            "ffmpeg failed ({status}): {last}"
        )))
    }
}

/// Returns once nothing was written to `file` for `quiet`.
async fn untouched_for(file: &Path, quiet: Duration) {
    const LOOK: Duration = Duration::from_secs(5);
    let mut seen = None;
    let mut since = tokio::time::Instant::now();
    while since.elapsed() < quiet {
        tokio::time::sleep(LOOK).await;
        let now = tokio::fs::metadata(file)
            .await
            .ok()
            .map(|m| (m.len(), m.modified().ok()));
        if now != seen {
            seen = now;
            since = tokio::time::Instant::now();
        }
    }
}

/// `kill_on_drop` covers cancel and timeout: dropping the future kills the
/// program (ffmpeg, yt-dlp).
pub(crate) fn command(program: &Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(program);
    cmd.stdin(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    {
        // No console window flashing up behind the GUI.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn local_file(path: &Path) -> Result<OsString> {
    if !path.is_absolute() {
        return Err(Error::Invalid(format!(
            "ffmpeg is only given absolute paths, not {}",
            path.display()
        )));
    }
    let mut arg = OsString::from("file:");
    arg.push(path.as_os_str());
    Ok(arg)
}

/// Days since 1970-01-01 of a date (H. Hinnant's algorithm).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = i64::from((m + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// What a downloaded part can be: TS, (f)MP4, Matroska/WebM, or bare
/// audio. Demuxer names; `mov` covers MP4 and M4A, `matroska` WebM.
const INPUT_FORMATS: &str = "mpegts,mov,matroska,aac,mp3,ac3,eac3,ogg,flac,wav";

/// What every run of ffmpeg starts with.
fn quiet() -> Vec<OsString> {
    ["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]
        .into_iter()
        .map(OsString::from)
        .collect()
}

/// One input, on its leash. Per-input options: they must precede each `-i`.
fn push_input(args: &mut Vec<OsString>, path: &Path) -> Result<()> {
    args.extend(
        [
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            INPUT_FORMATS,
            "-i",
        ]
        .map(OsString::from),
    );
    args.push(local_file(path)?);
    Ok(())
}

/// `?`: a stream that is absent is fine; data and subtitle streams that MP4
/// cannot hold are left out.
const PICTURE_AND_SOUND: [&str; 4] = ["-map", "0:v?", "-map", "0:a?"];

fn remux_args(video: &Path, audio: Option<&Path>, out: &Path) -> Result<Vec<OsString>> {
    let mut args = quiet();
    push_input(&mut args, video)?;
    let maps = match audio {
        Some(a) => {
            push_input(&mut args, a)?;
            ["-map", "0:v:0", "-map", "1:a:0"]
        }
        None => PICTURE_AND_SOUND,
    };
    args.extend(maps.map(OsString::from));
    args.extend(["-c", "copy", "-movflags", "+faststart", "-f", "mp4"].map(OsString::from));
    args.push(local_file(out)?);
    Ok(args)
}

fn ts_args(input: &Path, out: &Path) -> Result<Vec<OsString>> {
    let mut args = quiet();
    push_input(&mut args, input)?;
    args.extend(PICTURE_AND_SOUND.map(OsString::from));
    args.extend(["-c", "copy", "-f", "mpegts"].map(OsString::from));
    args.push(local_file(out)?);
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("reelgene-mux-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A paused clock: the hours here take no time.
    #[tokio::test(start_paused = true)]
    async fn a_slow_ffmpeg_is_left_to_work_and_a_stuck_one_is_not() {
        let out = scratch("quiet").join("out.mp4");
        let quiet = Duration::from_secs(120);
        let start = tokio::time::Instant::now();
        let slow = async {
            for i in 1..=60 {
                tokio::time::sleep(Duration::from_secs(60)).await;
                std::fs::write(&out, vec![0; i]).unwrap();
            }
            std::future::pending::<()>().await;
        };
        tokio::select! {
            _ = slow => unreachable!(),
            _ = untouched_for(&out, quiet) => {}
        }
        let took = start.elapsed();
        let hour = Duration::from_secs(3600);
        assert!(took >= hour + quiet, "given up while it wrote: {took:?}");
        assert!(took < hour + quiet * 2, "stuck, and still waited: {took:?}");

        // Never made at all: ffmpeg hangs before it opens its output.
        let start = tokio::time::Instant::now();
        untouched_for(Path::new("/nonexistent/out.mp4"), quiet).await;
        assert!(start.elapsed() < quiet * 2);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_full_disk_is_said_of_the_file_being_written() {
        let part = scratch("concat").join("part.ts");
        std::fs::write(&part, vec![1; 3 << 20]).unwrap();
        // Every write to it says the disk is full.
        let out = Path::new("/dev/full");
        match concat(&[part], out).await {
            Err(Error::Io { path, source }) => {
                assert_eq!(path, out);
                assert_eq!(source.kind(), std::io::ErrorKind::StorageFull);
            }
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[test]
    fn media_is_told_from_noise() {
        let mut ts = vec![0u8; 188 * 3];
        for i in [0, 188, 376] {
            ts[i] = 0x47;
        }
        assert!(looks_like_media(&ts));
        ts[188] = 0x00;
        assert!(!looks_like_media(&ts), "one sync byte is not enough");
        assert!(looks_like_media(b"\0\0\0\x18styp....moof"));
        assert!(looks_like_media(b"ID3\x04\0\0\0\0\0\0"));
        // Two ADTS frames of 9 bytes each.
        let frame = [0xFF, 0xF1, 0x50, 0x80, 0x01, 0x20, 0, 0, 0];
        assert!(looks_like_media(&[frame, frame].concat()));
        assert!(!looks_like_media(&frame[..6]), "no second frame to land on");
        // What a wrong key makes of a piece.
        let noise: Vec<u8> = (0..2048u32)
            .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
            .collect();
        assert!(!looks_like_media(&noise));
        assert!(!looks_like_media(b""));
    }

    #[tokio::test]
    async fn concat_joins_parts_in_order() {
        let dir = scratch("concat");
        let mut parts = Vec::new();
        for (i, chunk) in ["aaa", "bbb", "ccc"].iter().enumerate() {
            let p = dir.join(format!("{i}.part"));
            std::fs::write(&p, chunk).unwrap();
            parts.push(p);
        }
        let out = dir.join("joined.ts");
        std::fs::write(&out, "stale content from a crashed run").unwrap();
        assert_eq!(concat(&parts, &out).await.unwrap(), 9);
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "aaabbbccc");

        let err = concat(&[dir.join("nope.part")], &out).await.unwrap_err();
        assert!(matches!(err, Error::Io { .. }));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A TS packet starting a PES with this PTS on `stream`.
    pub(crate) fn pes_packet(stream: u8, pts: u64) -> Vec<u8> {
        let mut p = vec![0x47, 0x41, 0x00, 0x10, 0, 0, 1, stream, 0, 0, 0x80, 0x80, 5];
        p.extend([
            0x21 | ((pts >> 29) & 0x0E) as u8,
            (pts >> 22) as u8,
            (((pts >> 14) & 0xFE) | 1) as u8,
            (pts >> 7) as u8,
            (((pts << 1) & 0xFE) | 1) as u8,
        ]);
        p.resize(188, 0xFF);
        p
    }

    #[tokio::test]
    async fn ts_duration_spans_the_first_and_last_video_timestamps() {
        let dir = scratch("tsdur");
        let mut ts = Vec::new();
        ts.extend(pes_packet(0xC0, 80_000)); // audio, ignored while there is video
        ts.extend(pes_packet(0xE0, 90_000));
        for _ in 0..50 {
            let mut filler = vec![0x47, 0x01, 0x00, 0x10];
            filler.resize(188, 0xFF);
            ts.extend(filler);
        }
        ts.extend(pes_packet(0xE0, 90_000 * 41));
        let path = dir.join("a.ts");
        std::fs::write(&path, &ts).unwrap();
        assert_eq!(ts_duration(&path).await, Some(40.0));

        std::fs::write(&path, b"not a transport stream at all").unwrap();
        assert_eq!(ts_duration(&path).await, None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn web_pages_are_told_apart_from_media() {
        assert!(looks_like_text(
            b"<!DOCTYPE html><html><body>Access denied</body></html>"
        ));
        assert!(looks_like_text(b"  {\"code\": 403, \"msg\": \"expired\"}"));
        assert!(looks_like_text(
            b"\xEF\xBB\xBF<?xml version=\"1.0\"?><Error/>"
        ));
        assert!(
            !looks_like_text(&pes_packet(0xE0, 0)),
            "TS starts with 0x47"
        );
        assert!(!looks_like_text(b"\x00\x00\x00\x18ftypmp42"), "MP4");
        assert!(!looks_like_text(b"ID3\x04\x00"), "packed audio");
        assert!(
            !looks_like_text(b"<\x00\x01binary"),
            "binary after a '<' is not text"
        );
        assert!(!looks_like_text(b""));
    }

    #[tokio::test]
    async fn sound_alone_is_told_from_picture_and_sound() {
        let dir = scratch("tsstreams");
        let path = dir.join("a.ts");
        let mut ts = pes_packet(0xC0, 90_000);
        ts.extend(pes_packet(0xC0, 90_000 * 11));
        std::fs::write(&path, &ts).unwrap();
        let s = ts_streams(&path).await.unwrap();
        assert_eq!((s.video, s.audio, s.secs), (false, true, Some(10.0)));
        ts.extend(pes_packet(0xE0, 90_000 * 3));
        std::fs::write(&path, &ts).unwrap();
        let s = ts_streams(&path).await.unwrap();
        assert!(s.video && s.audio);
        std::fs::remove_dir_all(&dir).ok();
    }

    fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut b = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        b.extend(kind);
        b.extend(body);
        b
    }

    fn mvhd(scale: u32, duration: u32) -> Vec<u8> {
        let mut body = vec![0; 12];
        body.extend(scale.to_be_bytes());
        body.extend(duration.to_be_bytes());
        body.resize(100, 0);
        mp4_box(b"mvhd", &body)
    }

    fn trak(handler: &[u8; 4]) -> Vec<u8> {
        let mut hdlr = vec![0; 8];
        hdlr.extend(handler);
        hdlr.resize(25, 0);
        let mdia = [mp4_box(b"mdhd", &[0; 24]), mp4_box(b"hdlr", &hdlr)].concat();
        mp4_box(
            b"trak",
            &[mp4_box(b"tkhd", &[0; 84]), mp4_box(b"mdia", &mdia)].concat(),
        )
    }

    #[tokio::test]
    async fn an_mp4s_picture_sound_and_length_are_read_from_its_index() {
        let dir = scratch("mp4streams");
        let path = dir.join("a.mp4");
        let read = |bytes: Vec<u8>| {
            std::fs::write(&path, bytes).unwrap();
            mp4_streams(&path)
        };
        let ftyp = mp4_box(b"ftyp", b"isom\0\0\x02\0isomiso2avc1mp41");
        let moov = mp4_box(
            b"moov",
            &[mvhd(1000, 289_030), trak(b"vide"), trak(b"soun")].concat(),
        );
        let mdat = mp4_box(b"mdat", &[0x5A; 4096]);
        let both = Streams {
            secs: Some(289.03),
            video: true,
            audio: true,
        };
        // At the front, as ffmpeg's +faststart puts it, or after the media.
        assert_eq!(read([&ftyp[..], &moov, &mdat].concat()).await, Some(both));
        assert_eq!(read([&ftyp[..], &mdat, &moov].concat()).await, Some(both));
        // Media over 4 GB is sized in 64 bits.
        let mut large = vec![0, 0, 0, 1];
        large.extend(b"mdat");
        large.extend(20u64.to_be_bytes());
        large.extend([0; 4]);
        assert_eq!(read([&ftyp[..], &large, &moov].concat()).await, Some(both));
        // Picture alone.
        let picture = mp4_box(b"moov", &[mvhd(90_000, 180_000), trak(b"vide")].concat());
        let s = read([&ftyp[..], &picture].concat()).await.unwrap();
        assert_eq!((s.video, s.audio, s.secs), (true, false, Some(2.0)));
        // Fragmented: the header has no length.
        let fragmented = mp4_box(b"moov", &[mvhd(1000, 0), trak(b"vide")].concat());
        assert_eq!(
            read([&ftyp[..], &fragmented].concat()).await.unwrap().secs,
            None
        );
        // Cut short before its index, a box running past the end, TS.
        assert_eq!(read([&ftyp[..], &mdat].concat()).await, None);
        assert_eq!(read([&ftyp[..], &moov[..40]].concat()).await, None);
        assert_eq!(read(pes_packet(0xE0, 0)).await, None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unique_path_counts_up_without_touching_existing_files() {
        let dir = scratch("unique");
        let p = dir.join("01 片名.mp4");
        assert_eq!(unique_path(&p), p);
        std::fs::write(&p, "x").unwrap();
        assert_eq!(unique_path(&p), dir.join("01 片名 (2).mp4"));
        std::fs::write(dir.join("01 片名 (2).mp4"), "x").unwrap();
        assert_eq!(unique_path(&p), dir.join("01 片名 (3).mp4"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_snapshot_builds_date_is_read_from_its_version() {
        let ff = |v: &str| Ffmpeg {
            path: PathBuf::from("/ffmpeg"),
            version: v.into(),
        };
        let day = days_from_civil(2026, 10, 23);
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(ff("n9.0.2-35-g9a9b70bb8c-20261023").built(), Some(day));
        assert_eq!(
            ff("2026-10-23-git-1234abcd-essentials_build").built(),
            Some(day)
        );
        assert_eq!(ff("8.0-essentials_build-www.gyan.dev").built(), None);
        assert_eq!(ff("6.1.1-3ubuntu5").built(), None);
        assert_eq!(ff("n9.0-12345678").built(), None, "not a date");
    }

    #[test]
    fn common_encryption_is_known_by_its_sample_entry() {
        let entry = |name: &[u8]| [b"\0\0\0\x99", name, &[0, 0, 0, 0, 0, 0, 0, 1]].concat();
        assert!(is_encrypted_init(&entry(b"encv")));
        assert!(is_encrypted_init(&entry(b"enca")));
        assert!(!is_encrypted_init(&entry(b"avc1")));
        assert!(!is_encrypted_init(
            b"\0\0\0\x20udta\0\0 un verano encantado"
        ));
        assert!(!is_encrypted_init(b"enca"));
    }

    /// With `REELGENE_TEST_FFMPEG` naming a real ffmpeg: it joins what
    /// downloads are, and refuses a "segment" that is a concat script.
    #[tokio::test]
    async fn a_real_ffmpeg_joins_media_and_refuses_a_disguised_script() {
        let Some(path) = std::env::var_os("REELGENE_TEST_FFMPEG").map(PathBuf::from) else {
            return;
        };
        let ff = Ffmpeg::probe(&path).await.unwrap();
        let dir = scratch("real");
        let make = |args: &[&str]| {
            let ok = std::process::Command::new(&path)
                .args(["-v", "error", "-y"])
                .args(args)
                .current_dir(&dir)
                .status()
                .unwrap()
                .success();
            assert!(ok, "{args:?}");
        };
        make(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc=d=2:s=160x120",
            "-c:v",
            "mpeg2video",
            "-f",
            "mpegts",
            "v.ts",
        ]);
        make(&[
            "-f", "lavfi", "-i", "sine=d=2", "-c:a", "aac", "-f", "adts", "a.aac",
        ]);
        make(&[
            "-f", "lavfi", "-i", "sine=d=2", "-c:a", "aac", "-f", "mp4", "a.m4a",
        ]);
        let cancel = CancellationToken::new();
        for audio in [None, Some("a.aac"), Some("a.m4a")] {
            let out = dir.join("out.mp4");
            let audio = audio.map(|a| dir.join(a));
            ff.remux(&dir.join("v.ts"), audio.as_deref(), &out, &cancel)
                .await
                .unwrap();
            assert!(std::fs::metadata(&out).unwrap().len() > 1000);
            let made = mp4_streams(&out).await.unwrap();
            assert!(made.video && made.audio == audio.is_some(), "{made:?}");
            assert!(
                made.secs.is_some_and(|s| (1.5..2.5).contains(&s)),
                "{made:?}"
            );
        }
        // Two sizes, as an advert before a film: joined through TS, whole.
        let mut runs = Vec::new();
        for size in ["160x120", "320x240"] {
            let source = format!("testsrc=d=2:s={size}");
            let (mp4, ts) = (format!("{size}.mp4"), dir.join(format!("{size}.ts")));
            make(&["-f", "lavfi", "-i", &source, "-c:v", "mpeg2video", &mp4]);
            ff.to_ts(&dir.join(&mp4), &ts, &cancel).await.unwrap();
            runs.push(ts);
        }
        let (whole, out) = (dir.join("whole.ts"), dir.join("whole.mp4"));
        concat(&runs, &whole).await.unwrap();
        ff.remux(&whole, None, &out, &cancel).await.unwrap();
        let made = mp4_streams(&out).await.unwrap();
        assert!(
            made.secs.is_some_and(|s| (3.5..4.5).contains(&s)),
            "{made:?}"
        );
        std::fs::write(dir.join("evil.ts"), "ffconcat version 1.0\nfile v.ts\n").unwrap();
        let e = ff
            .remux(&dir.join("evil.ts"), None, &dir.join("evil.mp4"), &cancel)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("not audio or video"), "{e}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn ffmpeg_gets_only_absolute_local_files_and_copy_mode() {
        let root = if cfg!(windows) { "C:\\d" } else { "/d" };
        let p = |n: &str| Path::new(root).join(n);
        let args: Vec<String> = remux_args(&p("-evil.ts"), None, &p("out.mp4"))
            .unwrap()
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let joined = args.join(" ");
        assert!(joined.starts_with("-nostdin "));
        assert!(joined.contains(&format!(
            "-protocol_whitelist file -format_whitelist {INPUT_FORMATS} -i file:"
        )));
        assert!(
            !INPUT_FORMATS.contains("hls") && !INPUT_FORMATS.contains("concat"),
            "nothing that reads other files"
        );
        assert!(joined.contains("-c copy"));
        assert!(
            args.iter().all(|a| !a.starts_with("-evil")),
            "a hostile name is never an option"
        );
        assert!(args.last().unwrap().starts_with("file:"));

        let merged = remux_args(&p("v.mp4"), Some(&p("a.m4a")), &p("o.mp4")).unwrap();
        let whitelists = merged
            .iter()
            .filter(|a| *a == "-protocol_whitelist")
            .count();
        assert_eq!(whitelists, 2, "every input is restricted");
        assert!(merged.iter().any(|a| a == "1:a:0"));

        assert!(remux_args(Path::new("relative.ts"), None, &p("o.mp4")).is_err());
    }

    #[test]
    fn version_parsing_tolerates_distro_and_git_builds() {
        let f = |v: &str| Ffmpeg {
            path: PathBuf::new(),
            version: v.into(),
        };
        assert_eq!(f("7.1").major(), Some(7));
        assert_eq!(f("n6.1.1").major(), Some(6));
        assert_eq!(f("4.4.2-0ubuntu0.22.04.1").major(), Some(4));
        assert_eq!(f("N-112345-gabcdef").major(), None);
    }

    #[test]
    fn a_missing_configured_ffmpeg_is_not_silently_replaced() {
        let missing = std::env::temp_dir().join("reelgene-no-such-ffmpeg");
        assert_eq!(locate(Some(&missing), &[]), None);
        assert_eq!(
            locate(Some(Path::new("ffmpeg")), &[]),
            None,
            "relative paths are refused"
        );
    }

    #[tokio::test]
    async fn probe_refuses_relative_paths_and_non_ffmpeg_programs() {
        assert!(Ffmpeg::probe(Path::new("ffmpeg")).await.is_err());
        #[cfg(unix)]
        {
            // `true` runs and prints nothing: not ffmpeg.
            if let Some(t) = ["/usr/bin/true", "/bin/true"]
                .iter()
                .map(Path::new)
                .find(|p| p.exists())
            {
                assert!(matches!(Ffmpeg::probe(t).await, Err(Error::Unsupported(_))));
            }
        }
    }
}
