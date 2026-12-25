//! One episode, from recipe to finished file.
//!
//! Resume works at three granularities: a series per episode (the scheduler),
//! a playlist per segment (keyed by media sequence number, the only identity
//! that survives a URL being re-signed), and a single file per byte.

use super::meter::Meter;
use super::{Event, Notice, Progress, Shared, Status};
use crate::crypto;
use crate::detect;
use crate::error::{Error, Result};
use crate::failure::FailureKind;
use crate::hls::{self, ByteRange, KeyInfo, MediaPlaylist, Playlist};
use crate::http::{FileDownload, Transfer};
use crate::mux;
use crate::net;
use crate::paths::{self, NameVars};
use crate::resolver::{Ctx, MediaFile, MediaKind, Pick, Resolved, Resolver, Whole};
use crate::store::{EpisodeId, EpisodeRecord, JobRecord, Track};
use futures::StreamExt;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio_util::sync::CancellationToken;
use url::Url;

/// Partial files live under the download folder, so the final rename never
/// crosses filesystems.
const PARTS_DIR: &str = ".reelgene";

/// How many times one attempt re-resolves after a signed URL expires. A file
/// that got further before its own link expired starts the count again: a
/// film of hours outlives more links than this on a slow line.
const MAX_REFRESH: u32 = 3;

/// Room left free beyond an episode's estimated size: the queue database, the
/// log and every other program on the machine need some too.
const HEADROOM: u64 = 256 << 20;
/// How often the disk is looked at while a file of unknown size grows: well
/// under the headroom, so it is seen filling up before it is full.
const LOOK: u64 = 64 << 20;

/// Segments downloaded before a playlist's size is estimated from them.
const SAMPLE: usize = 3;

/// Upper bound on how stale a throttled progress update can get.
const FLUSH: std::time::Duration = std::time::Duration::from_millis(250);

/// Single files keep their extension only if it is a media type: a resolver
/// or server must not be able to drop an `.exe` into the download folder.
/// Pictures are `detect::PICTURE_EXTS`.
const FILE_EXTS: [&str; 10] = [
    "mp4", "m4v", "mov", "mkv", "webm", "ts", "flv", "m4a", "mp3", "aac",
];

pub(super) fn part_dir(out_dir: &Path, ep: EpisodeId) -> PathBuf {
    out_dir.join(PARTS_DIR).join(ep.0.to_string())
}

pub(super) async fn remove_parts(out_dir: &Path, ep: EpisodeId) {
    let _ = tokio::fs::remove_dir_all(part_dir(out_dir, ep)).await;
    // Only succeeds once empty, which is the guard while siblings download.
    let _ = tokio::fs::remove_dir(out_dir.join(PARTS_DIR)).await;
}

pub(super) async fn run(
    sh: &Shared,
    job: &JobRecord,
    ep: &EpisodeRecord,
    cancel: &CancellationToken,
    reached: &AtomicU64,
) -> Result<PathBuf> {
    let resolver = sh
        .registry
        .get(&job.resolver)
        .ok_or_else(|| Error::resolver(&job.resolver, "this build does not include it"))?;
    let stored = sh.store.episode(ep.id).await?.unwrap_or_else(|| ep.clone());
    let mut w = Worker {
        sh,
        job,
        ep,
        cancel,
        dir: part_dir(&job.out_dir, ep.id),
        plan: stored.plan,
        kind: stored.kind,
        validator: stored.validator,
        audio_validator: stored.audio_validator,
        furthest: [0; 2],
        refreshed: 0,
        reached,
    };
    loop {
        w.status(Status::Resolving);
        // Every attempt starts from the recipe: yesterday's URL is dead.
        let offer = resolver
            .offer(
                &job.spec,
                &ep.hint,
                Ctx {
                    http: &sh.http,
                    cancel,
                    cookies: sh.cookies.as_ref(),
                },
            )
            .await?;
        let result = match offer.pick(job.quality, sh.ffmpeg().is_some()) {
            Some(Pick::Whole(mut whole)) => {
                w.follow(&job.source, &whole.from.url)?;
                match (whole.pieces.take(), whole.from.kind) {
                    (Some(pieces), _) => w.whole_pieces(whole, pieces).await,
                    (None, MediaKind::Hls) => w.playlist(&whole.from, resolver).await,
                    (None, MediaKind::File) => w.file(&whole).await,
                }
            }
            Some(Pick::Apart {
                mut picture,
                mut sound,
            }) => {
                w.follow(&job.source, &picture.url)?;
                w.follow(&job.source, &sound.url)?;
                match (picture.pieces.take(), sound.pieces.take()) {
                    (Some(p), Some(s)) => w.apart_pieces((picture, p), (sound, s)).await,
                    (None, None) => w.apart(&picture, &sound).await,
                    _ => return Err(Error::resolver(&job.resolver, "it mixes files and pieces")),
                }
            }
            None => return Err(Error::resolver(&job.resolver, "it offers no video")),
        };
        match result {
            // There is no newer link, and the no was meant.
            Err(e) if e.is_refusal() && resolver.gentle().is_some() => return Err(e),
            Err(e) if e.is_expired_url() && w.refreshed < MAX_REFRESH => {
                w.refreshed += 1;
                log::info!(
                    "episode {}: {e}; resolving again ({}/{MAX_REFRESH})",
                    ep.id.0,
                    w.refreshed
                );
                w.notice(Notice::UrlExpired {
                    attempt: w.refreshed,
                });
            }
            other => return other,
        }
    }
}

struct Worker<'a> {
    sh: &'a Shared,
    job: &'a JobRecord,
    ep: &'a EpisodeRecord,
    cancel: &'a CancellationToken,
    dir: PathBuf,
    /// As last written to the store.
    plan: Option<String>,
    kind: Option<MediaKind>,
    validator: Option<String>,
    audio_validator: Option<String>,
    /// The most bytes each file, by its `Track`, has had on disk in this
    /// attempt.
    furthest: [u64; 2],
    refreshed: u32,
    /// The most bytes the episode has had on disk, for the scheduler: one
    /// that got further than ever before earned its automatic retries back.
    reached: &'a AtomicU64,
}

/// One file of an episode: all of it, its picture or its sound.
struct Part<'a> {
    track: Track,
    url: &'a Url,
    headers: &'a [(String, String)],
    path: PathBuf,
    chunk: Option<u64>,
}

/// How far an episode's files are, all together.
struct Files {
    at: Vec<Transfer>,
    meter: Meter,
    /// The disk was checked, once every size was known.
    sized: bool,
    /// Until then: the bytes at which to look at the disk again.
    look: u64,
    full: Option<Error>,
}

impl Files {
    fn bytes(&self) -> u64 {
        self.at.iter().map(|t| t.bytes).sum()
    }

    fn total(&self) -> Option<u64> {
        self.at.iter().map(|t| t.total).sum()
    }
}

/// What stored segment progress belongs to. Any difference after
/// re-resolving means a different encode, and the progress is discarded.
#[derive(Serialize)]
struct Plan {
    variant: Option<String>,
    main: TrackPlan,
    audio: Option<TrackPlan>,
}

#[derive(Serialize)]
struct TrackPlan {
    segments: usize,
    first: Option<u64>,
    init: bool,
    /// Written only when there are several, so that a plan stored before
    /// they were counted still matches and its progress is kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    inits: Option<usize>,
    duration_ms: u64,
}

impl TrackPlan {
    fn of(m: &MediaPlaylist) -> Self {
        Self {
            segments: m.segments.len(),
            first: m.segments.first().map(|s| s.seq),
            init: !m.inits.is_empty(),
            inits: (m.inits.len() > 1).then_some(m.inits.len()),
            duration_ms: (m.duration() * 1000.0).round() as u64,
        }
    }
}

/// One track of a video that comes in segments.
struct Stream {
    track: Track,
    list: MediaPlaylist,
    headers: Vec<(String, String)>,
    /// Where the segments were listed.
    from: Url,
    /// What they make when joined.
    ext: &'static str,
}

/// An init section as fetched.
struct Init {
    path: PathBuf,
    body: Vec<u8>,
}

/// Segments in a row that one init section decodes (none for MPEG-TS).
struct Run<'a> {
    init: Option<&'a Init>,
    segments: Vec<&'a hls::Segment>,
}

/// Told apart by the init sections' bytes: some playlists give the same one
/// another address after every break.
fn runs<'a>(m: &'a MediaPlaylist, inits: &'a [Init]) -> Vec<Run<'a>> {
    let mut runs: Vec<Run> = Vec::new();
    for segment in &m.segments {
        let init = segment.init.and_then(|i| inits.get(i));
        match runs.last_mut() {
            Some(run) if run.init.map(|i| &i.body) == init.map(|i| &i.body) => {
                run.segments.push(segment);
            }
            _ => runs.push(Run {
                init,
                segments: vec![segment],
            }),
        }
    }
    runs
}

type KeyCache = Mutex<HashMap<Url, [u8; 16]>>;

impl Worker<'_> {
    async fn playlist(&mut self, r: &Resolved, resolver: &dyn Resolver) -> Result<PathBuf> {
        let http = &self.sh.http;
        let headers = &r.headers;
        let text = super::playlist_text(resolver, &self.job.spec, r, http, self.cancel).await?;
        let (main, audio, variant) = match hls::parse(&text, &r.url)? {
            Playlist::Media(m) => (*m, None, None),
            Playlist::Master(master) => {
                let v = hls::select_variant(&master.variants, self.job.quality).clone();
                self.follow(&r.url, &v.url)?;
                let main = self.media(&v.url, headers).await?;
                let audio = match hls::audio_for(&master, &v).and_then(|a| a.url.clone()) {
                    Some(url) => {
                        self.follow(&r.url, &url)?;
                        Some(self.media(&url, headers).await?)
                    }
                    None => None,
                };
                let label = format!("{}p/{}", v.height.unwrap_or(0), v.bandwidth);
                (main, audio, Some(label))
            }
        };
        let stream = |track, list: MediaPlaylist, ext| Stream {
            track,
            list,
            headers: headers.clone(),
            from: r.url.clone(),
            ext,
        };
        let ext = if main.inits.is_empty() { "ts" } else { "mp4" };
        let audio = audio.map(|a| {
            let ext = audio_ext(&a);
            stream(Track::Audio, a, ext)
        });
        self.segments(stream(Track::Main, main, ext), audio, variant)
            .await
    }

    /// Picture and sound in pieces of their own (DASH).
    async fn apart_pieces(
        &mut self,
        (picture, main): (MediaFile, MediaPlaylist),
        (sound, audio): (MediaFile, MediaPlaylist),
    ) -> Result<PathBuf> {
        let variant = format!("{}+{}", picture.id, sound.id);
        let stream = |track, file: MediaFile, list, other| Stream {
            track,
            list,
            ext: known_ext(&file.ext, other),
            headers: file.headers,
            from: file.url,
        };
        let main = stream(Track::Main, picture, main, "mp4");
        let audio = stream(Track::Audio, sound, audio, "m4a");
        self.segments(main, Some(audio), Some(variant)).await
    }

    /// One track in pieces: a picture without sound, or both in each piece.
    async fn whole_pieces(&mut self, whole: Whole, list: MediaPlaylist) -> Result<PathBuf> {
        let grade = whole.grade;
        let variant = format!("{}p/{}", grade.height.unwrap_or(0), grade.bitrate);
        let main = Stream {
            track: Track::Main,
            ext: match list.inits.first() {
                Some(init) => known_ext(&file_ext(&init.url), "mp4"),
                None => "ts",
            },
            list,
            headers: whole.from.headers,
            from: whole.from.url,
        };
        self.segments(main, None, Some(variant)).await
    }

    /// Download a video's segments, join each track's, and make one file.
    async fn segments(
        &mut self,
        main: Stream,
        audio: Option<Stream>,
        variant: Option<String>,
    ) -> Result<PathBuf> {
        let streams: Vec<&Stream> = std::iter::once(&main).chain(&audio).collect();
        for s in &streams {
            let m = &s.list;
            if m.segments.is_empty() {
                return Err(Error::Playlist("the playlist lists no segments".into()));
            }
            let init = m.inits.iter().map(|i| (&i.url, i.key.as_ref()));
            let segs = m.segments.iter().map(|s| (&s.url, s.key.as_ref()));
            for (url, key) in init.chain(segs) {
                self.follow(&s.from, url)?;
                if let Some(k) = key {
                    self.follow(&s.from, &k.uri)?;
                }
            }
        }
        if !main.list.is_vod {
            self.notice(Notice::NotVod);
        }

        let plan = serde_json::to_string(&Plan {
            variant,
            main: TrackPlan::of(&main.list),
            audio: audio.as_ref().map(|a| TrackPlan::of(&a.list)),
        })
        .map_err(|e| Error::Invalid(e.to_string()))?;
        if self.plan.as_ref().is_some_and(|p| *p != plan) {
            self.sh.store.clear_progress(self.ep.id).await?;
            let _ = tokio::fs::remove_dir_all(&self.dir).await;
            log::warn!(
                "episode {}: the playlist changed; starting over",
                self.ep.id.0
            );
            self.notice(Notice::Restarted);
        }
        if self.plan.as_ref() != Some(&plan) || self.kind != Some(MediaKind::Hls) {
            self.sh
                .store
                .set_plan(self.ep.id, MediaKind::Hls, Some(plan.clone()))
                .await?;
            self.plan = Some(plan);
            self.kind = Some(MediaKind::Hls);
        }
        tokio::fs::create_dir_all(&self.dir)
            .await
            .map_err(|e| Error::io(&self.dir, e))?;

        // What is already on disk. The filesystem has the last word: a part
        // file that is gone or the wrong size is fetched again.
        let total: usize = streams.iter().map(|s| s.list.segments.len()).sum();
        let mut room = Room::new(&streams);
        let (mut bytes, mut done) = (0u64, 0usize);
        // Bytes per part, to check the joined file against.
        let mut sizes: HashMap<(Track, u64), u64> = HashMap::new();
        let mut todo = Vec::new();
        for s in &streams {
            let track = s.track;
            let recorded = self.sh.store.segments(self.ep.id, track).await?;
            for seg in &s.list.segments {
                let path = self.segment_path(track, seg.seq);
                match recorded.get(&seg.seq) {
                    Some(&n) if file_len(&path).await == Some(n) => {
                        bytes += n;
                        done += 1;
                        sizes.insert((track, seg.seq), n);
                        room.saw(track, seg.duration, n);
                    }
                    // Owned: borrowed items in a buffered stream trip up `Send`.
                    _ => todo.push((track, seg.clone())),
                }
            }
        }

        let keys = KeyCache::default();
        // Small and without a sequence number, so fetched every time; and
        // first, as they decide how the parts can be joined.
        let mut inits: HashMap<Track, Vec<Init>> = HashMap::new();
        for s in &streams {
            inits.insert(s.track, self.inits(s, &keys).await?);
        }
        let main_runs = runs(&main.list, &inits[&Track::Main]);
        let audio_runs = audio.as_ref().map(|a| runs(&a.list, &inits[&Track::Audio]));
        let several = main_runs.len() > 1 || audio_runs.as_ref().is_some_and(|r| r.len() > 1);
        if several && streams.iter().any(|s| s.ext == "webm") {
            return Err(Error::Explained(
                FailureKind::OtherFormat,
                "a WebM video whose encoding changes partway, which cannot be joined".into(),
            ));
        }
        if several && self.sh.ffmpeg().is_none() {
            return Err(Error::NeedsFfmpeg);
        }

        // Joining copies every part once more, and remuxing copies the result.
        let copies = if several {
            3
        } else if self.sh.ffmpeg().is_some() && (main.ext == "ts" || audio.is_some()) {
            2
        } else {
            1
        };
        let guess = |room: &Room, bytes: u64, done: usize| {
            room.estimate(done == total)
                .map(|size| size.saturating_sub(bytes) + copies * size)
        };
        if let Some(needed) = guess(&room, bytes, done) {
            room.checked = true;
            self.check_space(needed)?;
        }

        self.status(Status::Downloading);
        self.reached.fetch_max(bytes, Ordering::Relaxed);
        let mut meter = Meter::new();
        self.progress(&mut meter, bytes, Some((done, total)), true);

        let this = &*self;
        let main_headers = &main.headers;
        let audio_headers = audio.as_ref().map_or(main_headers, |a| &a.headers);
        let mut results = futures::stream::iter(todo)
            .map(|(track, seg): (Track, hls::Segment)| {
                let keys = &keys;
                let headers = match track {
                    Track::Main => main_headers,
                    Track::Audio => audio_headers,
                };
                let secs = seg.duration;
                async move {
                    let body = this
                        .fetch(
                            &seg.url,
                            seg.byterange,
                            seg.key.as_ref(),
                            Some(seg.seq),
                            headers,
                            keys,
                        )
                        .await?;
                    write_atomic(&this.segment_path(track, seg.seq), &body).await?;
                    // Recorded only once the bytes are in place: a crash can
                    // lose work, never claim work that was not done.
                    let n = body.len() as u64;
                    this.sh
                        .store
                        .mark_segment(this.ep.id, track, seg.seq, n)
                        .await?;
                    Ok::<_, Error>((track, seg.seq, n, secs))
                }
            })
            .buffer_unordered(this.sh.segments);
        let mut first_error = None;
        // Throttled updates are flushed shortly after, so a stalled segment
        // does not leave the count shown several segments behind.
        let mut flush = tokio::time::interval(FLUSH);
        flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut pending = false;
        loop {
            tokio::select! {
                result = results.next() => match result {
                    None => break,
                    Some(Ok((track, seq, n, secs))) => {
                        bytes += n;
                        done += 1;
                        this.reached.fetch_max(bytes, Ordering::Relaxed);
                        sizes.insert((track, seq), n);
                        room.saw(track, secs, n);
                        if !room.checked && let Some(needed) = guess(&room, bytes, done) {
                            room.checked = true;
                            // Dropping the stream stops the segments in flight.
                            this.check_space(needed)?;
                        }
                        pending = !this.progress(&mut meter, bytes, Some((done, total)), done == total);
                    }
                    // Every other segment would hit the same expired signature.
                    Some(Err(e)) if e.is_expired_url() => return Err(e),
                    // Nor does a key that does not fit one fit the others.
                    Some(Err(e @ Error::Decrypt(_))) => return Err(e),
                    // Nor does a disk that takes no more (a drive pulled out,
                    // the folder gone) take the next one: the rest would be
                    // fetched only to be thrown away.
                    Some(Err(
                        e @ (Error::Io { .. } | Error::Store(_) | Error::StoreDamaged(_)),
                    )) => return Err(e),
                    // Keep going: the rest is saved, and a retry only needs this one.
                    Some(Err(e)) => {
                        first_error.get_or_insert(e);
                    }
                },
                _ = flush.tick(), if pending => {
                    pending = !this.progress(&mut meter, bytes, Some((done, total)), true);
                }
            }
        }
        drop(results);
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if let Some(e) = first_error {
            return Err(e);
        }

        self.status(Status::Assembling);
        let (main_file, main_ext) = self.join(&main, &main_runs, &sizes).await?;
        let audio_file = match audio.as_ref().zip(audio_runs) {
            Some((a, runs)) => Some(self.join(a, &runs, &sizes).await?.0),
            None => None,
        };
        // Across a discontinuity the timestamps start over: no length to read.
        let continuous = !several && !main.list.segments.iter().any(|s| s.discontinuity);
        if main_ext == "ts" && continuous {
            self.check_duration(&main_file, main.list.duration()).await;
        }
        self.assemble(main_file, main_ext, audio_file, continuous)
            .await
    }

    /// Fetch a track's init sections.
    async fn inits(&self, stream: &Stream, keys: &KeyCache) -> Result<Vec<Init>> {
        let inits = &stream.list.inits;
        let mut out: Vec<Init> = Vec::with_capacity(inits.len());
        for (i, init) in inits.iter().enumerate() {
            let key = init.key.as_ref();
            let body = self
                .fetch(&init.url, init.byterange, key, None, &stream.headers, keys)
                .await?;
            // Whatever the list said, or left out.
            if mux::is_encrypted_init(&body) {
                return Err(Error::Drm("Common Encryption".into()));
            }
            let name = stream.track.as_str();
            let path = self.dir.join(format!("{name}-init{i}.part"));
            write_atomic(&path, &body).await?;
            out.push(Init { path, body });
        }
        Ok(out)
    }

    /// Join a track's parts into one file, and say what it is. A video
    /// encoded one way throughout is joined as it is. One that changes
    /// partway is joined run by run, each made MPEG-TS first: players take
    /// an MP4's first init section for the whole of it, so with the film's
    /// after an advert's, everything past the advert came out broken.
    async fn join(
        &self,
        stream: &Stream,
        runs: &[Run<'_>],
        sizes: &HashMap<(Track, u64), u64>,
    ) -> Result<(PathBuf, &'static str)> {
        let (track, native) = (stream.track, stream.ext);
        let name = track.as_str();
        let mut joined = Vec::new();
        for (i, run) in runs.iter().enumerate() {
            let file = match runs.len() {
                1 => self.dir.join(format!("{name}.{native}")),
                _ => self.dir.join(format!("{name}-run{i}.part")),
            };
            let init = run.init.map(|i| i.path.clone());
            let segments = run.segments.iter().map(|s| self.segment_path(track, s.seq));
            let parts: Vec<PathBuf> = init.into_iter().chain(segments).collect();
            let expected = run.init.map_or(0, |i| i.body.len() as u64)
                + run
                    .segments
                    .iter()
                    .map(|s| sizes.get(&(track, s.seq)).copied().unwrap_or(0))
                    .sum::<u64>();
            let wrote = mux::concat(&parts, &file).await?;
            self.check_joined(wrote, expected).await?;
            joined.push(file);
        }
        if let [file] = &joined[..] {
            return Ok((file.clone(), native));
        }
        let ffmpeg = self.sh.ffmpeg().ok_or(Error::NeedsFfmpeg)?;
        let mut pieces = Vec::new();
        for file in joined {
            let ts = file.with_extension("ts");
            ffmpeg.to_ts(&file, &ts, self.cancel).await?;
            let _ = tokio::fs::remove_file(&file).await;
            pieces.push(ts);
        }
        let whole = self.dir.join(format!("{name}.ts"));
        mux::concat(&pieces, &whole).await?;
        for piece in pieces {
            let _ = tokio::fs::remove_file(&piece).await;
        }
        log::info!(
            "episode {}: {name} joined from {} runs encoded differently",
            self.ep.id.0,
            runs.len()
        );
        Ok((whole, "ts"))
    }

    async fn media(&self, url: &Url, headers: &[(String, String)]) -> Result<MediaPlaylist> {
        let text = self.sh.http.get_text(url, headers, self.cancel).await?;
        match hls::parse(&text, url)? {
            Playlist::Media(m) => Ok(*m),
            Playlist::Master(_) => Err(Error::Playlist(
                "a variant playlist is itself a master playlist".into(),
            )),
        }
    }

    async fn fetch(
        &self,
        url: &Url,
        range: Option<ByteRange>,
        key: Option<&KeyInfo>,
        seq: Option<u64>,
        headers: &[(String, String)],
        keys: &KeyCache,
    ) -> Result<Vec<u8>> {
        let http = &self.sh.http;
        let mut body = http.get_bytes(url, headers, range, self.cancel).await?;
        if body.is_empty() {
            return Err(Error::Network(format!(
                "{} came back empty",
                net::redact(url)
            )));
        }
        // Checked before decrypting: an error page for an encrypted segment
        // would otherwise surface as a puzzling decryption failure.
        if mux::looks_like_text(&body) {
            log::warn!("{} sent text instead of media", net::redact(url));
            return Err(Error::NotMedia(net::redact(url)));
        }
        let Some(k) = key else { return Ok(body) };
        if !k.method.eq_ignore_ascii_case("AES-128") {
            return Err(Error::Unsupported(format!(
                "encryption method {}",
                k.method
            )));
        }
        let cached = keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&k.uri)
            .copied();
        let key = match cached {
            Some(key) => key,
            None => {
                let key = http.get_key(&k.uri, headers, self.cancel).await?;
                keys.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(k.uri.clone(), key);
                key
            }
        };
        // RFC 8216 §5.2: no IV means the media sequence number. An encrypted
        // init section has no sequence number, so it must carry an IV.
        let iv =
            k.iv.or_else(|| seq.map(crypto::iv_from_sequence))
                .ok_or_else(|| Error::Playlist("an encrypted init section has no IV".into()))?;
        crypto::decrypt_aes128(&key, &iv, &mut body)?;
        Ok(body)
    }

    /// Turn the joined parts into the final file: through ffmpeg when it is
    /// there and helps, as they are otherwise.
    /// `continuous`: no discontinuity, so the source's length can be read.
    async fn assemble(
        &self,
        main: PathBuf,
        main_ext: &str,
        audio: Option<PathBuf>,
        continuous: bool,
    ) -> Result<PathBuf> {
        let mut problem = None;
        if main_ext == "ts" || audio.is_some() {
            match &self.sh.ffmpeg() {
                Some(ff) => {
                    let out = self.dir.join("out.mp4");
                    match ff.remux(&main, audio.as_deref(), &out, self.cancel).await {
                        Ok(()) => {
                            match remux_problem(&main, audio.as_deref(), &out, continuous).await {
                                None => {
                                    let output = self.finish(&out, "mp4").await?;
                                    log::info!(
                                        "episode {}: converted to MP4 with ffmpeg {}",
                                        self.ep.id.0,
                                        ff.version()
                                    );
                                    remove_parts(&self.job.out_dir, self.ep.id).await;
                                    return Ok(output);
                                }
                                // Keep the source: it plays, the MP4 may not.
                                Some(p) => problem = Some(p),
                            }
                        }
                        Err(Error::Cancelled) => return Err(Error::Cancelled),
                        Err(e) => problem = Some(e.to_string()),
                    }
                    if let Some(p) = &problem {
                        log::warn!("episode {}: remux failed: {p}", self.ep.id.0);
                    }
                }
                None => problem = Some("ffmpeg was not found".to_owned()),
            }
        }
        let reason = problem.unwrap_or_default();
        let output = self.finish(&main, main_ext).await?;
        if main_ext == "ts" {
            self.notice(Notice::KeptTs {
                reason: reason.clone(),
            });
        }
        if let Some(audio) = audio {
            let ext = audio.extension().unwrap_or_default().to_string_lossy();
            let _naming = self.sh.naming.lock().await;
            let path = mux::unique_path(&output.with_extension(format!("audio.{ext}")));
            tokio::fs::rename(&audio, &path)
                .await
                .map_err(|e| Error::io(&path, e))?;
            mux::mark_of_the_web(&path, &self.job.source);
            self.notice(Notice::AudioSeparate { path, reason });
        }
        remove_parts(&self.job.out_dir, self.ep.id).await;
        Ok(output)
    }

    async fn file(&mut self, whole: &Whole) -> Result<PathBuf> {
        self.plan_files(None).await?;
        let from = &whole.from;
        let part = self.dir.join("download.part");
        let parts = [Part {
            track: Track::Main,
            url: &from.url,
            headers: &from.headers,
            path: part.clone(),
            chunk: whole.chunk,
        }];
        self.fetch_files(&parts, 0).await?;
        // A picture is named by what it is: its link may say nothing
        // (`…/image?id=7`) or something else.
        let ext = match picture_ext(&part).await {
            Some(ext) => ext.to_owned(),
            None => file_ext(&from.url),
        };
        let output = self.finish(&part, &ext).await?;
        remove_parts(&self.job.out_dir, self.ep.id).await;
        Ok(output)
    }

    /// Picture and sound as a file each: both downloaded, then joined.
    async fn apart(&mut self, picture: &MediaFile, sound: &MediaFile) -> Result<PathBuf> {
        let plan = serde_json::json!({ "picture": picture.id, "sound": sound.id });
        self.plan_files(Some(plan.to_string())).await?;
        let part = |track: Track, file: &MediaFile, other| {
            let name = format!("{}.{}", track.as_str(), known_ext(&file.ext, other));
            self.dir.join(name)
        };
        let video = part(Track::Main, picture, "mp4");
        let audio = part(Track::Audio, sound, "m4a");
        let parts = [
            (Track::Main, picture, &video),
            (Track::Audio, sound, &audio),
        ]
        .map(|(track, file, path)| Part {
            track,
            url: &file.url,
            headers: &file.headers,
            path: path.clone(),
            chunk: file.chunk,
        });
        // Joining writes all of it once more.
        let copies = u64::from(self.sh.ffmpeg().is_some());
        self.fetch_files(&parts, copies).await?;
        self.status(Status::Assembling);
        let ext = known_ext(&picture.ext, "mp4");
        self.assemble(video, ext, Some(audio), true).await
    }

    /// Note what the files on disk belong to; those of anything else go.
    async fn plan_files(&mut self, plan: Option<String>) -> Result<()> {
        let kind = Some(MediaKind::File);
        if self.kind == kind && self.plan == plan {
            return Ok(());
        }
        if self.kind.is_some() {
            self.sh.store.clear_progress(self.ep.id).await?;
            let _ = tokio::fs::remove_dir_all(&self.dir).await;
            (self.validator, self.audio_validator) = (None, None);
            log::warn!(
                "episode {}: the site offers other files now; starting over",
                self.ep.id.0
            );
            self.notice(Notice::Restarted);
        }
        self.sh
            .store
            .set_plan(self.ep.id, MediaKind::File, plan.clone())
            .await?;
        (self.kind, self.plan) = (kind, plan);
        Ok(())
    }

    fn validator(&mut self, track: Track) -> &mut Option<String> {
        match track {
            Track::Main => &mut self.validator,
            Track::Audio => &mut self.audio_validator,
        }
    }

    /// Download an episode's files side by side, each resumed by the byte.
    /// `copies`: how many times all of it is written again afterwards.
    async fn fetch_files(&mut self, parts: &[Part<'_>], copies: u64) -> Result<()> {
        tokio::fs::create_dir_all(&self.dir)
            .await
            .map_err(|e| Error::io(&self.dir, e))?;
        self.status(Status::Downloading);
        let mut at = Vec::new();
        let mut stored = Vec::new();
        for part in parts {
            let bytes = file_len(&part.path).await.unwrap_or(0);
            let furthest = &mut self.furthest[part.track as usize];
            *furthest = bytes.max(*furthest);
            at.push(Transfer {
                bytes,
                ..Transfer::default()
            });
            stored.push(self.validator(part.track).clone());
        }
        let files = Files {
            at,
            meter: Meter::new(),
            sized: false,
            look: 0,
            full: None,
        };
        let files = Mutex::new(files);
        // One that fails stops the other: it could not be used alone.
        let stop = self.cancel.child_token();
        let this = &*self;
        let runs = parts
            .iter()
            .zip(stored)
            .enumerate()
            .map(|(i, (part, old))| {
                let (files, stop) = (&files, &stop);
                async move {
                    let mut validator = old.clone();
                    let mut on_progress = |t: &Transfer| {
                        if t.validator != validator {
                            // Stored at once: a resume after a crash must know it.
                            validator.clone_from(&t.validator);
                            let store = &this.sh.store;
                            store.set_validator(this.ep.id, part.track, t.validator.clone());
                        }
                        let mut files = files.lock().unwrap_or_else(|e| e.into_inner());
                        files.at[i].clone_from(t);
                        this.files_moved(&mut files, copies, stop);
                    };
                    let download = FileDownload {
                        url: part.url,
                        headers: part.headers,
                        path: &part.path,
                        validator: old.as_deref(),
                        chunk: part.chunk,
                    };
                    let http = &this.sh.http;
                    let result = http.download_to(download, stop, &mut on_progress).await;
                    if result.is_err() {
                        stop.cancel();
                    }
                    (validator, result)
                }
            });
        let results = futures::future::join_all(runs).await;

        let files = files.into_inner().unwrap_or_else(|e| e.into_inner());
        let mut error = None;
        // Whether those that failed by themselves had got further. One that
        // was only stopped does not count: it moves a little on every try,
        // and would keep a link that never works being asked for.
        let mut further = true;
        for ((part, at), (validator, result)) in parts.iter().zip(&files.at).zip(results) {
            *self.validator(part.track) = validator;
            let Err(e) = result else { continue };
            if !matches!(e, Error::Cancelled) {
                further &= at.bytes > self.furthest[part.track as usize];
            }
            // One stopped by the other's failure says less than that one.
            if let None | Some(Error::Cancelled) = error {
                error = Some(e);
            }
        }
        if let Some(e) = files.full {
            return Err(e);
        }
        for part in parts {
            if file_head_is_text(&part.path).await {
                // Gone, so the next try starts clean instead of resuming the page.
                let _ = tokio::fs::remove_file(&part.path).await;
                self.sh.store.set_validator(self.ep.id, part.track, None);
                *self.validator(part.track) = None;
                let url = net::redact(part.url);
                log::warn!("{url} sent text instead of media");
                error = Some(Error::NotMedia(url));
            }
        }
        match error {
            Some(e @ Error::NotMedia(_)) => return Err(e),
            Some(e) => {
                if further {
                    self.refreshed = 0;
                }
                return Err(e);
            }
            None => {}
        }
        self.sh.emit(Event::Progress(Progress {
            job: self.job.id,
            episode: self.ep.id,
            bytes: files.bytes(),
            total: files.total(),
            segments: None,
            speed: files.meter.speed(),
        }));
        Ok(())
    }

    /// Some bytes of one of the files arrived.
    fn files_moved(&self, files: &mut Files, copies: u64, stop: &CancellationToken) {
        let (bytes, total) = (files.bytes(), files.total());
        self.reached.fetch_max(bytes, Ordering::Relaxed);
        // The sizes are known once the servers answer: stop there if they
        // cannot fit. A server that does not say is watched instead: what
        // is there will be written again, and the rest is anyone's guess.
        let needed = match total {
            _ if files.sized => None,
            Some(total) => {
                files.sized = true;
                Some(total.saturating_sub(bytes) + copies * total)
            }
            None if bytes >= files.look => {
                files.look = bytes + LOOK;
                Some(copies * bytes)
            }
            None => None,
        };
        if let Some(Err(e)) = needed.map(|n| self.check_space(n)) {
            files.full = Some(e);
            stop.cancel();
        }
        if let Some(speed) = files.meter.tick(bytes) {
            self.sh.emit(Event::Progress(Progress {
                job: self.job.id,
                episode: self.ep.id,
                bytes,
                total,
                segments: None,
                speed,
            }));
        }
    }

    /// Move a finished file to its name from the naming template.
    async fn finish(&self, file: &Path, ext: &str) -> Result<PathBuf> {
        let rel = paths::render_template(
            &self.job.template,
            &NameVars {
                series: &self.job.title,
                title: &self.ep.title,
                index: self.ep.index,
                count: self.job.episode_count,
            },
        );
        let target = paths::output_path(&self.job.out_dir, &rel, ext).ok_or_else(|| {
            Error::Invalid("the naming template produced an unusable path".into())
        })?;
        if let Some(dir) = target.parent() {
            tokio::fs::create_dir_all(dir)
                .await
                .map_err(|e| Error::io(dir, e))?;
        }
        // Held from finding a free name to the file being there: two videos
        // of one name ending together found the same one free, and the second
        // replaced the first.
        let _naming = self.sh.naming.lock().await;
        if self.job.replace_existing && !target.is_dir() {
            // A rename replaces the file in one step, on Windows too, so
            // the old one stays whole until the new one takes its place.
            let existed = target.exists();
            match tokio::fs::rename(file, &target).await {
                Ok(()) => {
                    if existed {
                        log::info!("episode {}: replaced {}", self.ep.id.0, target.display());
                    }
                    mux::mark_of_the_web(&target, &self.job.source);
                    return Ok(target);
                }
                Err(e) => {
                    let beside = mux::unique_path(&target);
                    log::warn!(
                        "episode {}: cannot replace {}: {e}; saving as {}",
                        self.ep.id.0,
                        target.display(),
                        beside.display()
                    );
                    tokio::fs::rename(file, &beside)
                        .await
                        .map_err(|e| Error::io(&beside, e))?;
                    self.notice(Notice::NotReplaced {
                        path: beside.clone(),
                        reason: e.to_string(),
                    });
                    mux::mark_of_the_web(&beside, &self.job.source);
                    return Ok(beside);
                }
            }
        }
        let target = mux::unique_path(&target);
        tokio::fs::rename(file, &target)
            .await
            .map_err(|e| Error::io(&target, e))?;
        mux::mark_of_the_web(&target, &self.job.source);
        Ok(target)
    }

    /// The joined file must hold exactly the parts that were recorded. A
    /// part changed on disk since (antivirus, a disk error, a hand) means the
    /// episode is downloaded again rather than saved broken.
    /// Refuse to start (or go on) when `needed` more bytes, plus headroom, do
    /// not fit. A filesystem that cannot say is let through.
    fn check_space(&self, needed: u64) -> Result<()> {
        let needed = needed + HEADROOM;
        match (self.sh.free_space)(&self.dir) {
            Ok(free) if free < needed => {
                log::warn!(
                    "episode {}: needs about {needed} bytes, {free} free",
                    self.ep.id.0
                );
                Err(Error::DiskFull {
                    path: self.job.out_dir.clone(),
                    needed,
                    free,
                })
            }
            Ok(_) => Ok(()),
            Err(e) => {
                log::warn!("cannot tell the free space in {}: {e}", self.dir.display());
                Ok(())
            }
        }
    }

    async fn check_joined(&self, joined: u64, expected: u64) -> Result<()> {
        if joined == expected {
            return Ok(());
        }
        log::warn!(
            "episode {}: joined {joined} bytes, expected {expected}; downloading again",
            self.ep.id.0
        );
        self.sh.store.clear_progress(self.ep.id).await?;
        let _ = tokio::fs::remove_dir_all(&self.dir).await;
        Err(Error::Network(
            "downloaded parts changed on disk before they were joined".into(),
        ))
    }

    /// Far shorter than the playlist says means content went missing, though
    /// every segment arrived: worth saying, not worth refusing the file.
    async fn check_duration(&self, file: &Path, expected: f64) {
        let Some(actual) = mux::ts_duration(file).await else {
            return;
        };
        if actual < expected * 0.9 - 2.0 {
            log::warn!(
                "episode {}: plays {actual:.0}s, the playlist says {expected:.0}s",
                self.ep.id.0
            );
            self.notice(Notice::ShortDuration { expected, actual });
        }
    }

    fn segment_path(&self, track: Track, seq: u64) -> PathBuf {
        self.dir.join(format!("{}-{seq:010}.part", track.as_str()))
    }

    /// A public page may not lead into the local network (see `net::may_follow`).
    fn follow(&self, from: &Url, to: &Url) -> Result<()> {
        if net::may_follow(from, to) {
            Ok(())
        } else {
            Err(Error::Explained(
                FailureKind::LocalNetwork,
                format!(
                    "refusing to follow {} from a public address into the local network",
                    net::redact(to)
                ),
            ))
        }
    }

    fn status(&self, status: Status) {
        self.sh.emit(Event::Status {
            job: self.job.id,
            episode: self.ep.id,
            status,
        });
    }

    fn notice(&self, notice: Notice) {
        self.sh.emit(Event::Notice {
            job: self.job.id,
            episode: self.ep.id,
            notice,
        });
    }

    /// Whether an update went out; `false` means it was throttled.
    fn progress(
        &self,
        meter: &mut Meter,
        bytes: u64,
        segments: Option<(usize, usize)>,
        force: bool,
    ) -> bool {
        let speed = match meter.tick(bytes) {
            Some(s) => s,
            None if force => meter.speed(),
            None => return false,
        };
        self.sh.emit(Event::Progress(Progress {
            job: self.job.id,
            episode: self.ep.id,
            bytes,
            total: None,
            segments,
            speed,
        }));
        true
    }
}

/// An episode's size, guessed from the segments seen so far, track by track:
/// video and separate audio differ tenfold in bitrate.
struct Room {
    /// Per track: seconds in the playlist, then seconds and bytes seen.
    tracks: HashMap<Track, (f64, f64, u64)>,
    seen: usize,
    checked: bool,
}

impl Room {
    fn new(streams: &[&Stream]) -> Self {
        let tracks = streams
            .iter()
            .map(|s| (s.track, (s.list.duration(), 0.0, 0)))
            .collect();
        Self {
            tracks,
            seen: 0,
            checked: false,
        }
    }

    fn saw(&mut self, track: Track, secs: f64, bytes: u64) {
        if let Some((_, s, b)) = self.tracks.get_mut(&track) {
            *s += secs;
            *b += bytes;
            self.seen += 1;
        }
    }

    /// Once `SAMPLE` segments are in (or all are) and every track has some.
    fn estimate(&self, all: bool) -> Option<u64> {
        if self.seen < SAMPLE && !all {
            return None;
        }
        self.tracks
            .values()
            .map(|&(total, secs, bytes)| {
                (secs > 0.0).then(|| (bytes as f64 * total.max(secs) / secs) as u64)
            })
            .sum()
    }
}

/// `ext` when it is a media type (`FILE_EXTS`), else `other`.
fn known_ext(ext: &str, other: &'static str) -> &'static str {
    let known = FILE_EXTS.iter().find(|e| **e == ext);
    known.copied().unwrap_or(other)
}

fn audio_ext(m: &MediaPlaylist) -> &'static str {
    if !m.inits.is_empty() {
        "m4a"
    } else if m.segments[0]
        .url
        .path()
        .to_ascii_lowercase()
        .ends_with(".aac")
    {
        "aac"
    } else {
        "ts"
    }
}

fn file_ext(url: &Url) -> String {
    let path = url.path().to_ascii_lowercase();
    path.rsplit_once('.')
        .map(|(_, e)| e)
        .filter(|e| FILE_EXTS.contains(e) || detect::PICTURE_EXTS.contains(e))
        .unwrap_or("mp4")
        .to_owned()
}

/// The picture format a file's first bytes announce, if any.
async fn picture_ext(path: &Path) -> Option<&'static str> {
    use tokio::io::AsyncReadExt;
    let mut f = tokio::fs::File::open(path).await.ok()?;
    let mut head = [0; 16];
    let n = f.read(&mut head).await.ok()?;
    picture_format(&head[..n])
}

fn picture_format(head: &[u8]) -> Option<&'static str> {
    match head {
        [0xFF, 0xD8, 0xFF, ..] => Some("jpg"),
        [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, ..] => Some("png"),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some("gif"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some("webp"),
        // An ISO media file whose brand is a still AVIF; MP4s share the box.
        [
            _,
            _,
            _,
            _,
            b'f',
            b't',
            b'y',
            b'p',
            b'a',
            b'v',
            b'i',
            b'f' | b's',
            ..,
        ] => Some("avif"),
        _ => None,
    }
}

/// Why the MP4 ffmpeg wrote cannot stand in for what went in, if it cannot.
/// Stream copy keeps every picture and sound as they were, so a much smaller
/// file, a picture or sound gone missing, or a much shorter length is a
/// conversion gone wrong, with an exit code that said nothing of it.
async fn remux_problem(
    main: &Path,
    audio: Option<&Path>,
    out: &Path,
    continuous: bool,
) -> Option<String> {
    let input = file_len(main).await.unwrap_or(0)
        + match audio {
            Some(a) => file_len(a).await.unwrap_or(0),
            None => 0,
        };
    if file_len(out).await.is_none_or(|n| n < input / 2) {
        return Some("ffmpeg's MP4 came out far smaller than its input".into());
    }
    let Some(made) = mux::mp4_streams(out).await else {
        return Some("ffmpeg's file is not a readable MP4".into());
    };
    let source = if main.extension().is_some_and(|e| e == "ts") {
        mux::ts_streams(main).await
    } else {
        mux::mp4_streams(main).await
    };
    // With its sound apart, the main one is picture (a WebM's is not read).
    if (audio.is_some() || source.is_some_and(|s| s.video)) && !made.video {
        return Some("ffmpeg's MP4 has no picture".into());
    }
    if (audio.is_some() || source.is_some_and(|s| s.audio)) && !made.audio {
        return Some("ffmpeg's MP4 has no sound".into());
    }
    if let (true, Some(want), Some(got)) = (continuous, source.and_then(|s| s.secs), made.secs)
        && got < want * 0.9 - 2.0
    {
        return Some(format!("ffmpeg's MP4 plays {got:.0}s of {want:.0}s"));
    }
    None
}

async fn file_head_is_text(path: &Path) -> bool {
    use tokio::io::AsyncReadExt;
    let Ok(mut f) = tokio::fs::File::open(path).await else {
        return false;
    };
    let mut head = vec![0; 512];
    let n = f.read(&mut head).await.unwrap_or(0);
    mux::looks_like_text(&head[..n])
}

async fn file_len(path: &Path) -> Option<u64> {
    tokio::fs::metadata(path).await.ok().map(|m| m.len())
}

/// Temp file and rename: a part file is either absent or complete.
async fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    tokio::fs::write(&tmp, bytes)
        .await
        .map_err(|e| Error::io(&tmp, e))?;
    tokio::fs::rename(&tmp, path)
        .await
        .map_err(|e| Error::io(path, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media(segments: usize, secs: f64) -> MediaPlaylist {
        let mut text = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:10\n");
        for i in 0..segments {
            text.push_str(&format!("#EXTINF:{secs},\ns{i}.ts\n"));
        }
        text.push_str("#EXT-X-ENDLIST\n");
        match hls::parse(&text, &Url::parse("https://cdn.example/x.m3u8").unwrap()).unwrap() {
            Playlist::Media(m) => *m,
            Playlist::Master(_) => unreachable!(),
        }
    }

    #[test]
    fn the_size_is_guessed_per_track_from_real_segments() {
        let stream = |track| Stream {
            track,
            list: media(25, 4.0),
            headers: Vec::new(),
            from: Url::parse("https://cdn.example/x.m3u8").unwrap(),
            ext: "ts",
        };
        let mut room = Room::new(&[&stream(Track::Main), &stream(Track::Audio)]);
        room.saw(Track::Main, 4.0, 1_000_000);
        room.saw(Track::Main, 4.0, 1_000_000);
        room.saw(Track::Main, 4.0, 1_000_000);
        assert_eq!(room.estimate(false), None, "no audio seen yet: no guess");
        room.saw(Track::Audio, 4.0, 64_000);
        // 100 s of each: 25 MB of video, 1.6 MB of audio -- not 50 MB.
        assert_eq!(room.estimate(false), Some(25_000_000 + 1_600_000));
    }

    #[test]
    fn a_picture_is_known_by_its_first_bytes() {
        assert_eq!(picture_format(b"\xFF\xD8\xFF\xE0\0\x10JFIF"), Some("jpg"));
        assert_eq!(picture_format(b"\x89PNG\r\n\x1a\n\0\0"), Some("png"));
        assert_eq!(picture_format(b"GIF89a\x01\0"), Some("gif"));
        assert_eq!(picture_format(b"RIFF\x10\0\0\0WEBPVP8 "), Some("webp"));
        assert_eq!(picture_format(b"\0\0\0\x1cftypavif\0\0"), Some("avif"));
        // An MP4 shares the box, with a video brand; a WAV shares RIFF.
        assert_eq!(picture_format(b"\0\0\0\x18ftypisom\0\0"), None);
        assert_eq!(picture_format(b"RIFF\x10\0\0\0WAVEfmt "), None);
        assert_eq!(picture_format(b"<svg xmlns="), None);
        assert_eq!(picture_format(b""), None);
    }

    #[test]
    fn only_media_extensions_survive() {
        let ext = |s: &str| file_ext(&Url::parse(s).unwrap());
        assert_eq!(ext("https://cdn.example/a/clip.WEBM?x=1"), "webm");
        assert_eq!(ext("https://cdn.example/a/setup.exe"), "mp4");
        assert_eq!(ext("https://cdn.example/a/noext"), "mp4");
        assert_eq!(ext("https://cdn.example/a/cat.PNG"), "png");
        assert_eq!(ext("https://cdn.example/a/logo.svg"), "mp4");
    }
}
