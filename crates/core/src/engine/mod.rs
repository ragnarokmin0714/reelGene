//! The download engine: commands in, events out.
//!
//! ```text
//! GUI / CLI ──Command──▶ scheduler ──spawns──▶ episode workers
//!     ▲                      │                       │
//!     └──────── Event (broadcast) ◀──────────────────┘
//! ```
//!
//! One scheduler task owns the queue: which episodes run, wait, or are
//! paused. It is the only writer of episode state, so there are no locks
//! around it. Each running episode is a worker task with its own cancellation
//! token: pausing cancels the worker and keeps everything it finished;
//! resuming queues it again. Events go out on a broadcast channel; the window
//! and the CLI are two equal subscribers, and a terminal progress bar is just
//! one way of drawing them.

mod meter;
mod worker;

use crate::error::{Error, Result};
use crate::failure::{Failure, FailureKind};
use crate::http::{Http, HttpConfig};
use crate::mux::Ffmpeg;
use crate::net;
use crate::paths;
use crate::resolver::{Ctx, Discovered, MediaKind, Registry, Resolver};
use crate::store::{EpisodeRecord, EpisodeState, JobRecord, NewJob, Store};
use futures::FutureExt;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use url::Url;

pub use crate::store::{EpisodeId, JobId};

/// Bytes this user may still write on the filesystem holding a path. A
/// parameter so tests can fill the disk without filling it.
pub type FreeSpace = Arc<dyn Fn(&Path) -> std::io::Result<u64> + Send + Sync>;

pub struct EngineConfig {
    /// The queue database; `None` keeps it in memory.
    pub db_path: Option<PathBuf>,
    pub http: HttpConfig,
    pub registry: Registry,
    /// Episodes downloading at once.
    pub episodes: usize,
    /// Segments in flight per episode.
    pub segments: usize,
    /// For TS → MP4 and merging separate audio. Without it, TS stays TS.
    pub ffmpeg: Option<Ffmpeg>,
    /// Work through the queue as soon as the engine starts.
    pub autostart: bool,
    /// Start held (see `Command::Hold`): outside the download hours.
    pub held: bool,
    /// A random pause of so many seconds, `[least, most]`, before the next
    /// item from a site whose last one just ended; one item from a site at a
    /// time. Each item starts with its resolver asking the site, so this
    /// paces those requests too. `None`: no pacing.
    pub pace: Option<[u8; 2]>,
    /// When an episode fails for a transient reason (network down, server
    /// overloaded), wait this long and try again, once per entry; then fail.
    pub retry_delays: Vec<Duration>,
    pub free_space: FreeSpace,
    /// The cookies the user imported (yt-dlp's jar), offered to resolvers
    /// for their own requests to a site (`Ctx::cookie_header`).
    pub cookies: Option<crate::cookies::CookieJar>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            db_path: None,
            http: HttpConfig::default(),
            registry: Registry::new(),
            episodes: 2,
            segments: 4,
            ffmpeg: None,
            autostart: true,
            held: false,
            pace: None,
            retry_delays: [60, 300, 900].map(Duration::from_secs).to_vec(),
            free_space: Arc::new(|p: &Path| fs4::available_space(p)),
            cookies: None,
        }
    }
}

/// One quality a video comes in, for the user to choose from.
#[derive(Debug, Clone, PartialEq)]
pub struct QualityOption {
    /// What to store in the job to get exactly this one.
    pub quality: crate::hls::Quality,
    pub height: u32,
    /// Bits a second: the playlist's average when it gives one, else its peak.
    pub bitrate: u64,
    /// Bytes for the first episode, from bitrate and length; an estimate.
    pub size: Option<u64>,
}

/// Which of `options` (best first, as `Engine::qualities` lists them) the
/// quality `want` gets: the same choice the download makes.
pub fn choose(options: &[QualityOption], want: crate::hls::Quality) -> Option<&QualityOption> {
    use crate::hls::Quality;
    match want {
        Quality::Best => options.first(),
        Quality::Worst => options.last(),
        Quality::Height(h) => options
            .iter()
            .find(|q| q.height <= h)
            .or_else(|| options.last()),
    }
}

/// The qualities of a video whose picture and sound are files of their own.
fn apart_options(apart: &crate::resolver::Apart) -> Vec<QualityOption> {
    let sound = apart.sound.grade;
    let mut options: Vec<_> = apart
        .pictures
        .iter()
        .filter_map(|p| {
            let option = QualityOption::of(&p.grade)?;
            Some(QualityOption {
                bitrate: option.bitrate + sound.bitrate,
                size: option.size.zip(sound.size).map(|(p, s)| p + s),
                ..option
            })
        })
        .collect();
    options.sort_by_key(|o| std::cmp::Reverse(o.height));
    options
}

impl QualityOption {
    /// `job` in this quality. With `several` of one video, the quality in the
    /// files' names keeps them apart.
    pub fn job(&self, mut job: NewJob, several: bool) -> NewJob {
        job.quality = self.quality;
        job.note = self.note();
        if several {
            job.template = format!("{} [{}p]", job.template, self.height);
        }
        job
    }

    /// `None` without a height, which is what a quality is told by.
    fn of(grade: &crate::resolver::Grade) -> Option<Self> {
        let height = grade.height?;
        Some(Self {
            quality: crate::hls::Quality::Height(height),
            height,
            bitrate: grade.bitrate,
            size: grade.size,
        })
    }

    /// What to tell the user about a job that gets this one.
    pub fn note(&self) -> crate::store::QualityNote {
        crate::store::QualityNote {
            height: Some(self.height),
            size: self.size,
        }
    }
}

/// What a resolver found behind a link, before the user picks episodes.
#[derive(Debug, Clone)]
pub struct Discovery {
    pub resolver: String,
    pub found: Discovered,
}

impl Discovery {
    /// A job for every discovered episode, default naming and best quality.
    /// Filter `episodes` or change the other fields before adding it.
    pub fn into_job(self, source: Url, out_dir: PathBuf) -> NewJob {
        let template = if self.found.is_single() {
            paths::SINGLE_TEMPLATE
        } else {
            paths::DEFAULT_TEMPLATE
        };
        NewJob {
            note: Default::default(),
            title: self.found.title,
            source,
            resolver: self.resolver,
            spec: self.found.spec,
            episode_count: self.found.episodes.len(),
            episodes: self.found.episodes,
            out_dir,
            template: template.to_owned(),
            quality: Default::default(),
            replace_existing: false,
        }
    }

    /// Headers the link needs, such as the Referer a browser sent with it:
    /// kept in the recipe, so every resolve and every resume sends them.
    /// Only direct links and pasted playlists take them (a site resolver sets
    /// its own); `false`
    /// when this one does not. Give them before `Engine::qualities`, which
    /// fetches the playlist with them.
    pub fn give_headers(&mut self, headers: &[(String, String)]) -> bool {
        if headers.is_empty() {
            return true;
        }
        use crate::resolver::{direct, pasted};
        let takes = matches!(self.resolver.as_str(), direct::ID | pasted::ID);
        match self.found.spec.as_object_mut().filter(|_| takes) {
            Some(spec) => {
                spec.insert("headers".into(), serde_json::json!(headers));
                true
            }
            None => false,
        }
    }
}

/// The playlist a resolve led to: read by the resolver already, held in the
/// recipe (a pasted one), else fetched from where it points.
pub(crate) async fn playlist(
    resolver: &dyn Resolver,
    spec: &serde_json::Value,
    whole: &crate::resolver::Whole,
    http: &Http,
    cancel: &CancellationToken,
) -> Result<crate::hls::Playlist> {
    use crate::hls::{Playlist, parse};
    let from = &whole.from;
    match (&whole.master, resolver.playlist_text(spec)) {
        (Some(master), _) if !master.variants.is_empty() => Ok(Playlist::Master(master.clone())),
        (_, Some(text)) => parse(text, &from.url),
        _ => parse(
            &http.get_text(&from.url, &from.headers, cancel).await?,
            &from.url,
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    All,
    Job(JobId),
    Episode(EpisodeId),
}

#[derive(Debug, Clone)]
pub enum Command {
    /// Start working through the queue.
    Start,
    /// Stop everything that is running; it stays queued, progress is kept.
    Stop,
    Pause(Target),
    /// Queue paused or failed episodes again.
    Resume(Target),
    /// Partial files always go; finished files only with `delete_output`.
    Remove {
        target: Target,
        delete_output: bool,
    },
    /// Episodes downloading at once.
    SetConcurrency(usize),
    /// Pacing (`EngineConfig::pace`), changed while running.
    SetPace(Option<[u8; 2]>),
    /// Outside the download hours: what runs stops (progress kept, still
    /// queued) and nothing starts until released. Separate from Start and
    /// Stop, which are the user's: a queue started outside the hours waits
    /// for them, and one the user stopped stays stopped when they come.
    Hold(bool),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Queued,
    /// Failed for a transient reason; tries again by itself.
    Waiting {
        retry_in: Duration,
        error: Failure,
    },
    Resolving,
    Downloading,
    Assembling,
    Paused,
    Done {
        output: PathBuf,
    },
    Failed {
        error: Failure,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Notice {
    /// The signed URL expired mid-download; a fresh one is being fetched.
    UrlExpired { attempt: u32 },
    /// The playlist no longer matches the stored progress (re-encoded,
    /// different quality): the episode starts over rather than splice.
    Restarted,
    /// No `#EXT-X-ENDLIST`: a live or still-growing playlist. What is listed
    /// now is downloaded.
    NotVod,
    /// Kept as `.ts`: no ffmpeg, or ffmpeg failed.
    KeptTs { reason: String },
    /// The sound came as a separate rendition and could not be merged.
    AudioSeparate { path: PathBuf, reason: String },
    /// The saved file plays much shorter than the playlist says, in seconds.
    ShortDuration { expected: f64, actual: f64 },
    /// It was to replace the file under its name, which could not be (open
    /// in a player, read-only): saved beside it instead, as `path`.
    NotReplaced { path: PathBuf, reason: String },
    /// It was to be removed along with its file, which could not be deleted
    /// (open in a player, usually): both stay, so it can be tried again.
    NotDeleted { path: PathBuf, reason: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    pub job: JobId,
    pub episode: EpisodeId,
    pub bytes: u64,
    pub total: Option<u64>,
    /// Done and total segments, for playlists.
    pub segments: Option<(usize, usize)>,
    /// Bytes per second, smoothed.
    pub speed: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Added(JobView),
    Status {
        job: JobId,
        episode: EpisodeId,
        status: Status,
    },
    /// At most about ten a second per episode.
    Progress(Progress),
    Notice {
        job: JobId,
        episode: EpisodeId,
        notice: Notice,
    },
    Removed {
        job: JobId,
        episode: EpisodeId,
    },
    /// A finished episode's file was renamed (`Engine::rename`); a single
    /// video's job took the name too.
    Renamed {
        job: JobId,
        episode: EpisodeId,
        title: String,
        job_title: Option<String>,
        output: PathBuf,
    },
    Running(bool),
    /// Held by the download hours, or released.
    Held(bool),
    /// The queue could not be written (a full disk, usually). Downloads go
    /// on, but what changed since may be forgotten by the next start. Sent
    /// once, until a write succeeds again.
    NotSaved {
        reason: String,
    },
    /// Nothing queued, running or waiting any more: the batch is over. Counts
    /// are since the queue last became busy. This is the moment for a sound.
    Idle {
        done: usize,
        failed: usize,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct JobView {
    pub id: JobId,
    pub title: String,
    /// The quality it was added with, and its size, as told to the user.
    pub note: crate::store::QualityNote,
    /// Episodes, pictures, or both mixed: what to call them.
    pub items: crate::resolver::Items,
    /// Redacted: no query string.
    pub source: String,
    /// Of the whole link (`net::fingerprint`): on many sites the query says
    /// which video it is.
    pub source_id: u64,
    pub out_dir: PathBuf,
    pub episodes: Vec<EpisodeView>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EpisodeView {
    pub id: EpisodeId,
    pub index: i64,
    pub title: String,
    pub status: Status,
}

/// The queue's two switches: the user's Start/Stop, and the download hours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Switches {
    pub running: bool,
    pub held: bool,
}

/// Shared by the scheduler, the workers and the handle.
struct Shared {
    http: Http,
    registry: Registry,
    store: Store,
    segments: usize,
    /// Changeable while running (`Engine::set_ffmpeg`): found or turned off
    /// from the settings without a restart.
    ffmpeg: std::sync::Mutex<Option<Ffmpeg>>,
    free_space: FreeSpace,
    cookies: Option<crate::cookies::CookieJar>,
    /// Held while a finished file takes its name (`mux::unique_path`).
    naming: tokio::sync::Mutex<()>,
    events: broadcast::Sender<Event>,
}

impl Shared {
    fn ffmpeg(&self) -> Option<Ffmpeg> {
        self.ffmpeg
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn emit(&self, event: Event) {
        // An error only means nobody is listening right now.
        let _ = self.events.send(event);
    }
}

/// A handle to a running engine. Cheap to clone.
#[derive(Clone)]
pub struct Engine {
    tx: mpsc::UnboundedSender<Msg>,
    shared: Arc<Shared>,
}

impl Engine {
    /// Open the queue and start the scheduler. Call inside a tokio runtime.
    pub async fn start(cfg: EngineConfig) -> Result<Self> {
        let store = match &cfg.db_path {
            Some(p) => Store::open(p)?,
            None => Store::open_in_memory()?,
        };
        let (events, _) = broadcast::channel(1024);
        let shared = Arc::new(Shared {
            http: Http::new(cfg.http)?,
            registry: cfg.registry,
            store,
            segments: cfg.segments.max(1),
            ffmpeg: std::sync::Mutex::new(cfg.ffmpeg),
            free_space: cfg.free_space,
            cookies: cfg.cookies,
            naming: tokio::sync::Mutex::new(()),
            events,
        });
        let loaded = shared.store.load().await?;
        let (tx, rx) = mpsc::unbounded_channel();
        let scheduler = Scheduler {
            sh: shared.clone(),
            jobs: BTreeMap::new(),
            slots: BTreeMap::new(),
            running: cfg.autostart,
            held: cfg.held,
            pace: cfg.pace,
            next_start: HashMap::new(),
            max: cfg.episodes.max(1),
            retry_delays: cfg.retry_delays,
            batch: Batch::default(),
            unsaved: false,
            tx: tx.downgrade(),
            stopping: Vec::new(),
        }
        .with(loaded);
        tokio::spawn(scheduler.run(rx));
        Ok(Self { tx, shared })
    }

    /// Subscribe before taking a [`snapshot`](Self::snapshot), then apply
    /// events on top of it. A receiver that falls more than 1024 events behind
    /// gets `Lagged`; take a fresh snapshot, and [`switches`](Self::switches),
    /// then.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.shared.events.subscribe()
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(Msg::Command(cmd));
    }

    /// The ffmpeg for episodes that finish from now on; `None` keeps TS.
    pub fn set_ffmpeg(&self, ffmpeg: Option<Ffmpeg>) {
        *self
            .shared
            .ffmpeg
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = ffmpeg;
    }

    /// Bytes per second over all downloads together; 0 lifts the limit.
    /// Applies at once, to downloads already running too.
    pub fn set_speed_limit(&self, bytes_per_sec: u64) {
        self.shared.http.set_speed_limit(bytes_per_sec);
    }

    /// The resolvers in this build, by id.
    pub fn resolvers(&self) -> Vec<&'static str> {
        self.shared.registry.ids().collect()
    }

    /// The resolver that would take `url`, if any. Offline and cheap: it is
    /// how the clipboard watcher decides whether a copied link is worth showing.
    pub fn claims(&self, url: &Url) -> Option<&'static str> {
        self.shared.registry.find(url).map(|r| r.id())
    }

    /// The engine's client: its proxy, limits and backoff, for requests of
    /// the front ends' own (fetching yt-dlp).
    pub fn http(&self) -> &Http {
        &self.shared.http
    }

    /// Ask a resolver what is behind `url`, without queueing anything. With
    /// `resolver`, that one is used even if it does not claim the link.
    pub async fn discover(&self, url: &Url, resolver: Option<&str>) -> Result<Discovery> {
        let registry = &self.shared.registry;
        // The resolver named, else the one claiming the link, else the
        // fallbacks in turn (the page's own video, then yt-dlp).
        let candidates: Vec<&dyn Resolver> = match resolver {
            Some(id) => vec![
                registry
                    .get(id)
                    .ok_or_else(|| Error::Invalid(format!("no resolver called {id:?}")))?,
            ],
            None => match registry.find(url) {
                Some(r) => vec![r],
                None => registry.fallbacks().collect(),
            },
        };
        let cancel = CancellationToken::new();
        let cx = Ctx {
            http: &self.shared.http,
            cancel: &cancel,
            cookies: self.shared.cookies.as_ref(),
        };
        let mut last = None;
        let mut missing = None;
        for r in candidates {
            match r.discover(url, cx).await {
                Ok(found) if !found.episodes.is_empty() => {
                    return Ok(Discovery {
                        resolver: r.id().to_owned(),
                        found,
                    });
                }
                Ok(_) => last = Some(Error::resolver(r.id(), "found no episodes")),
                // Final: what DRM protects is not fetched by another route.
                Err(e @ (Error::Drm(_) | Error::Cancelled)) => return Err(e),
                // The page's own reason says more than "yt-dlp is missing".
                Err(Error::Missing(program)) => missing = Some(program),
                Err(e) => last = Some(e),
            }
        }
        Err(match (last, missing) {
            (Some(e), Some(program)) => Error::Explained(
                match e.kind() {
                    FailureKind::NoVideo => FailureKind::NoVideoNoYtDlp,
                    kind => kind,
                },
                format!("{e} (with {program} installed, reelgene tries pages like this too)"),
            ),
            (Some(e), None) => e,
            (None, Some(program)) => Error::Missing(program),
            (None, None) => Error::Unsupported(format!("no resolver handles {}", net::redact(url))),
        })
    }

    /// The qualities the first episode of `found` comes in, best first, with
    /// estimated sizes: one per height, the richest of each, which is what
    /// `Quality::Height` then picks. Empty when there is nothing to choose:
    /// a single file, a playlist of one quality, or heights not given.
    pub async fn qualities(&self, source: &Url, found: &Discovery) -> Result<Vec<QualityOption>> {
        let r =
            self.shared.registry.get(&found.resolver).ok_or_else(|| {
                Error::Invalid(format!("no resolver called {:?}", found.resolver))
            })?;
        let Some(ep) = found.found.episodes.first() else {
            return Ok(Vec::new());
        };
        let cancel = CancellationToken::new();
        let http = &self.shared.http;
        let cx = Ctx {
            http,
            cancel: &cancel,
            cookies: self.shared.cookies.as_ref(),
        };
        let offer = r.offer(&found.found.spec, &ep.hint, cx).await?;
        // As the download will choose (`Offer::pick`).
        let can_join = self.shared.ffmpeg().is_some();
        let apart = offer.apart.filter(|_| can_join || offer.whole.is_none());
        let mut options = apart.map(|a| apart_options(&a)).unwrap_or_default();
        if let Some(whole) = offer.whole {
            let more = match whole.from.kind {
                MediaKind::Hls if whole.pieces.is_none() => {
                    self.variants(source, r, found, &whole).await?
                }
                // One thing by itself leaves nothing to choose.
                _ if options.is_empty() => Vec::new(),
                _ => QualityOption::of(&whole.grade).into_iter().collect(),
            };
            // Best first, and every picture apart is taller than the whole.
            options.extend(more);
        }
        Ok(options)
    }

    /// The qualities in a master playlist.
    async fn variants(
        &self,
        source: &Url,
        r: &dyn Resolver,
        found: &Discovery,
        whole: &crate::resolver::Whole,
    ) -> Result<Vec<QualityOption>> {
        use crate::hls::{self, Playlist, Quality};
        let resolved = &whole.from;
        if !net::may_follow(source, &resolved.url) {
            return Ok(Vec::new());
        }
        let http = &self.shared.http;
        let cancel = CancellationToken::new();
        let list = playlist(r, &found.found.spec, whole, http, &cancel).await?;
        let Playlist::Master(master) = list else {
            return Ok(Vec::new());
        };
        if master.variants.iter().any(|v| v.height.is_none()) {
            return Ok(Vec::new());
        }
        // All variants share the length: read it from one.
        let first = &master.variants[0];
        let secs = match net::may_follow(source, &first.url) {
            true => match http.get_text(&first.url, &resolved.headers, &cancel).await {
                Ok(text) => match hls::parse(&text, &first.url) {
                    Ok(Playlist::Media(m)) => Some(m.duration()),
                    _ => None,
                },
                Err(_) => None,
            },
            false => None,
        };
        let mut best: BTreeMap<u32, &hls::Variant> = BTreeMap::new();
        for v in &master.variants {
            let h = v.height.unwrap_or(0);
            if best.get(&h).is_none_or(|b| v.bandwidth > b.bandwidth) {
                best.insert(h, v);
            }
        }
        Ok(best
            .into_iter()
            .rev()
            .map(|(height, v)| {
                let bitrate = v.average_bandwidth.unwrap_or(v.bandwidth);
                QualityOption {
                    quality: Quality::Height(height),
                    height,
                    bitrate,
                    size: secs.map(|s| (bitrate as f64 * s / 8.0) as u64),
                }
            })
            .collect())
    }

    pub async fn add(&self, job: NewJob) -> Result<JobId> {
        if self.shared.registry.get(&job.resolver).is_none() {
            return Err(Error::Invalid(format!(
                "no resolver called {:?}",
                job.resolver
            )));
        }
        if job.episodes.is_empty() {
            return Err(Error::Invalid("no episodes selected".into()));
        }
        if !job.out_dir.is_absolute() {
            return Err(Error::Invalid(format!(
                "the download folder must be an absolute path: {}",
                job.out_dir.display()
            )));
        }
        self.ask(|reply| Msg::Add(Box::new(job), reply)).await?
    }

    pub async fn snapshot(&self) -> Result<Vec<JobView>> {
        self.ask(Msg::Snapshot).await
    }

    /// What [`Event::Running`] and [`Event::Held`] last said.
    pub async fn switches(&self) -> Result<Switches> {
        self.ask(Msg::Switches).await
    }

    /// Rename a finished episode's file in its folder, keeping its
    /// extension: `name` is the part before it. Refused when another file
    /// has that name. Returns the new path.
    pub async fn rename(&self, ep: EpisodeId, name: &str) -> Result<PathBuf> {
        let name = name.to_owned();
        self.ask(|reply| Msg::Rename(ep, name, reply)).await?
    }

    /// Stop all work and wait until every download has flushed what it has.
    /// Running episodes stay queued for next time.
    pub async fn shutdown(&self) {
        let _ = self.ask(Msg::Shutdown).await;
    }

    async fn ask<T>(&self, msg: impl FnOnce(oneshot::Sender<T>) -> Msg) -> Result<T> {
        let stopped = || Error::Invalid("the engine has stopped".into());
        let (tx, rx) = oneshot::channel();
        self.tx.send(msg(tx)).map_err(|_| stopped())?;
        rx.await.map_err(|_| stopped())
    }
}

enum Msg {
    Command(Command),
    Add(Box<NewJob>, oneshot::Sender<Result<JobId>>),
    Snapshot(oneshot::Sender<Vec<JobView>>),
    Switches(oneshot::Sender<Switches>),
    Rename(EpisodeId, String, oneshot::Sender<Result<PathBuf>>),
    Shutdown(oneshot::Sender<()>),
    /// How it ended, and the most bytes it had on disk (`Slot::reached`).
    Finished(EpisodeId, Result<PathBuf>, u64),
    Wake(EpisodeId),
    /// A paced site may start its next item.
    Tick,
}

struct Slot {
    rec: EpisodeRecord,
    run: Run,
    /// Automatic retries used since the user last touched it, or since it
    /// last got further.
    retries: usize,
    /// The most bytes of it that were ever on disk.
    reached: u64,
}

impl Slot {
    fn idle(rec: EpisodeRecord) -> Self {
        Self {
            rec,
            run: Run::Idle,
            retries: 0,
            reached: 0,
        }
    }
}

enum Run {
    Idle,
    Running {
        cancel: CancellationToken,
        then: Then,
    },
    Waiting {
        cancel: CancellationToken,
        retry_in: Duration,
        error: Failure,
    },
}

/// What to do once a cancelled worker has stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Then {
    Finish,
    Requeue,
    Pause,
    Remove { delete_output: bool },
}

#[derive(Default)]
struct Batch {
    busy: bool,
    done: usize,
    failed: usize,
}

struct Scheduler {
    sh: Arc<Shared>,
    jobs: BTreeMap<JobId, JobRecord>,
    /// Ordered by id, which is insertion order: the queue is FIFO.
    slots: BTreeMap<EpisodeId, Slot>,
    running: bool,
    held: bool,
    pace: Option<[u8; 2]>,
    /// When each paced site may start its next item.
    next_start: HashMap<String, tokio::time::Instant>,
    max: usize,
    retry_delays: Vec<Duration>,
    batch: Batch,
    /// The last write of the queue failed, and that was said.
    unsaved: bool,
    /// Weak, so the scheduler ends once every handle and worker is gone.
    tx: mpsc::WeakUnboundedSender<Msg>,
    /// Shutdown requests waiting for the workers to stop.
    stopping: Vec<oneshot::Sender<()>>,
}

impl Scheduler {
    fn with(mut self, loaded: Vec<(JobRecord, Vec<EpisodeRecord>)>) -> Self {
        for (job, episodes) in loaded {
            for rec in episodes {
                self.slots.insert(rec.id, Slot::idle(rec));
            }
            self.jobs.insert(job.id, job);
        }
        self
    }

    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Msg>) {
        self.fill();
        while let Some(msg) = rx.recv().await {
            match msg {
                Msg::Command(cmd) => self.command(cmd).await,
                Msg::Add(job, reply) => {
                    let _ = reply.send(self.add(*job).await);
                }
                Msg::Snapshot(reply) => {
                    let _ = reply.send(self.views());
                }
                Msg::Switches(reply) => {
                    let _ = reply.send(Switches {
                        running: self.running,
                        held: self.held,
                    });
                }
                Msg::Rename(ep, name, reply) => {
                    let _ = reply.send(self.rename(ep, &name).await);
                }
                Msg::Shutdown(reply) => {
                    self.stopping.push(reply);
                    self.running = false;
                    for slot in self.slots.values_mut() {
                        stop(slot, Then::Requeue);
                    }
                }
                Msg::Finished(id, result, reached) => self.finished(id, result, reached).await,
                Msg::Tick => {}
                Msg::Wake(id) => {
                    if let Some(slot) = self.slots.get_mut(&id)
                        && matches!(slot.run, Run::Waiting { .. })
                    {
                        slot.run = Run::Idle;
                        let (job, status) = (slot.rec.job, status_of(slot));
                        self.status(job, id, status);
                    }
                }
            }
            if !self.stopping.is_empty() {
                if self.active() == 0 {
                    for reply in self.stopping.drain(..) {
                        let _ = reply.send(());
                    }
                    return;
                }
                continue;
            }
            self.fill();
            self.check_idle();
        }
    }

    async fn command(&mut self, cmd: Command) {
        match cmd {
            Command::Start => {
                if !self.running {
                    self.running = true;
                    self.sh.emit(Event::Running(true));
                }
            }
            Command::Stop => {
                if self.running {
                    self.running = false;
                    for (id, slot) in &mut self.slots {
                        if let Run::Waiting { cancel, .. } = &slot.run {
                            cancel.cancel();
                            slot.run = Run::Idle;
                            let _ = self.sh.events.send(Event::Status {
                                job: slot.rec.job,
                                episode: *id,
                                status: Status::Queued,
                            });
                        }
                        stop(slot, Then::Requeue);
                    }
                    self.sh.emit(Event::Running(false));
                }
            }
            Command::Hold(on) if on != self.held => {
                self.held = on;
                if on {
                    for slot in self.slots.values_mut() {
                        stop(slot, Then::Requeue);
                    }
                }
                self.sh.emit(Event::Held(on));
            }
            Command::Hold(_) => {}
            Command::SetPace(pace) => {
                self.pace = pace;
                if pace.is_none() {
                    self.next_start.clear();
                }
            }
            Command::Pause(target) => {
                for id in self.matching(target) {
                    let slot = self.slots.get_mut(&id).expect("matching returns live ids");
                    if slot.rec.state != EpisodeState::Queued {
                        continue;
                    }
                    match &slot.run {
                        Run::Running { .. } => stop(slot, Then::Pause),
                        Run::Waiting { cancel, .. } => {
                            cancel.cancel();
                            slot.run = Run::Idle;
                            self.set_state(id, EpisodeState::Paused, None).await;
                        }
                        Run::Idle => self.set_state(id, EpisodeState::Paused, None).await,
                    }
                }
            }
            Command::Resume(target) => {
                for id in self.matching(target) {
                    let slot = self.slots.get_mut(&id).expect("matching returns live ids");
                    slot.retries = 0;
                    match (&mut slot.run, slot.rec.state) {
                        (Run::Running { then, .. }, _) if *then == Then::Pause => {
                            *then = Then::Finish
                        }
                        (Run::Idle, EpisodeState::Paused | EpisodeState::Failed) => {
                            self.set_state(id, EpisodeState::Queued, None).await;
                        }
                        _ => {}
                    }
                }
            }
            Command::Remove {
                target,
                delete_output,
            } => {
                for id in self.matching(target) {
                    let slot = self.slots.get_mut(&id).expect("matching returns live ids");
                    match &slot.run {
                        Run::Running { .. } => stop(slot, Then::Remove { delete_output }),
                        Run::Waiting { cancel, .. } => {
                            cancel.cancel();
                            self.remove(id, delete_output).await;
                        }
                        Run::Idle => self.remove(id, delete_output).await,
                    }
                }
            }
            Command::SetConcurrency(n) => self.max = n.max(1),
        }
    }

    async fn rename(&mut self, id: EpisodeId, name: &str) -> Result<PathBuf> {
        let slot = self.slots.get(&id).ok_or_else(|| {
            Error::Explained(
                FailureKind::Gone,
                "that download is no longer in the queue".into(),
            )
        })?;
        let (EpisodeState::Done, Some(output)) = (slot.rec.state, slot.rec.output.clone()) else {
            return Err(Error::Invalid(
                "only a finished download can be renamed".into(),
            ));
        };
        if name.trim().is_empty() {
            return Err(Error::Invalid("the new name is empty".into()));
        }
        let title = paths::sanitize_component(name.trim());
        let mut file = std::ffi::OsString::from(&title);
        if let Some(ext) = output.extension() {
            file.push(".");
            file.push(ext);
        }
        let target = output.with_file_name(file);
        if target != output {
            let _naming = self.sh.naming.lock().await;
            rename_to_free(&output, &target).await?;
        }
        let job = slot.rec.job;
        // A single video's card shows the job's title; an episode of a
        // series (even the only one picked) leaves the series' name alone.
        let single = self
            .jobs
            .get(&job)
            .is_some_and(|j| j.episode_count <= 1 && j.title == slot.rec.title);
        self.sh
            .store
            .rename_done(id, target.clone(), title.clone(), single.then_some(job))
            .await?;
        if let Some(slot) = self.slots.get_mut(&id) {
            slot.rec.output = Some(target.clone());
            slot.rec.title.clone_from(&title);
        }
        if single && let Some(j) = self.jobs.get_mut(&job) {
            j.title.clone_from(&title);
        }
        self.sh.emit(Event::Renamed {
            job,
            episode: id,
            title: title.clone(),
            job_title: single.then_some(title),
            output: target.clone(),
        });
        Ok(target)
    }

    async fn add(&mut self, job: NewJob) -> Result<JobId> {
        let (record, episodes) = self.sh.store.add_job(job).await?;
        let id = record.id;
        for rec in episodes {
            self.slots.insert(rec.id, Slot::idle(rec));
        }
        self.jobs.insert(id, record);
        if let Some(view) = self.view(id) {
            self.sh.emit(Event::Added(view));
        }
        Ok(id)
    }

    async fn finished(&mut self, id: EpisodeId, result: Result<PathBuf>, reached: u64) {
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        let then = match std::mem::replace(&mut slot.run, Run::Idle) {
            Run::Running { then, .. } => then,
            other => {
                slot.run = other;
                return;
            }
        };
        let (job, gentle) = (slot.rec.job, self.gentle(id));
        if let Some([least, most]) = self.pace.or(gentle)
            && let Some(site) = self.site(id)
        {
            let (least, most) = (least.min(most), least.max(most));
            let secs = f64::from(least) + f64::from(most - least) * crate::http::jitter();
            let at = tokio::time::Instant::now() + Duration::from_secs_f64(secs);
            self.next_start.insert(site, at);
        }
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        // The retries are for one outage: a film that takes all night can
        // sit through several. Further than ever before, not just further
        // than this time began: a server that cannot resume starts from
        // nothing on every try, and would be tried for ever.
        if reached > slot.reached {
            slot.reached = reached;
            slot.retries = 0;
        }
        match (then, result) {
            (Then::Remove { delete_output }, result) => {
                if let Ok(output) = result {
                    slot.rec.output = Some(output);
                }
                self.remove(id, delete_output).await;
            }
            (_, Ok(output)) => {
                self.batch.done += 1;
                self.set_done(id, output).await;
            }
            (Then::Pause, Err(_)) => self.set_state(id, EpisodeState::Paused, None).await,
            (Then::Requeue, Err(_)) | (Then::Finish, Err(Error::Cancelled)) => {
                self.status(job, id, Status::Queued);
            }
            // The site said no: its answer to the job's other items too,
            // which are not asked for (`Resolver::gentle`).
            (Then::Finish, Err(e)) if gentle.is_some() && e.is_refusal() => {
                let why = Failure::from(&e);
                let mut refused = vec![id];
                refused.extend(self.matching(Target::Job(job)).into_iter().filter(|other| {
                    let s = &self.slots[other];
                    *other != id
                        && s.rec.state == EpisodeState::Queued
                        && matches!(s.run, Run::Idle)
                }));
                for id in refused {
                    self.batch.failed += 1;
                    self.set_state(id, EpisodeState::Failed, Some(why.clone()))
                        .await;
                }
            }
            (Then::Finish, Err(e)) => {
                let delay = self.retry_delays.get(slot.retries).copied();
                match delay.filter(|_| e.is_transient()) {
                    Some(delay) => {
                        slot.retries += 1;
                        let retry_in = match &e {
                            Error::Status {
                                retry_after: Some(d),
                                ..
                            } => (*d).min(Duration::from_secs(3600)),
                            _ => delay,
                        };
                        self.wait(id, retry_in, (&e).into());
                    }
                    None => {
                        self.batch.failed += 1;
                        self.set_state(id, EpisodeState::Failed, Some((&e).into()))
                            .await;
                    }
                }
            }
        }
    }

    /// Start queued episodes while there is room.
    fn fill(&mut self) {
        if !self.running || self.held || !self.stopping.is_empty() {
            return;
        }
        let active = self.active();
        let mut room = self.max.saturating_sub(active);
        // Links that expire may take one place over the limit: waiting for
        // a long download to end can outlast their signatures.
        let mut room_urgent = (self.max + 1).saturating_sub(active);
        let now = tokio::time::Instant::now();
        // Paced sites with an item running wait for it.
        let mut busy: HashSet<String> = self
            .slots
            .iter()
            .filter(|(id, s)| matches!(s.run, Run::Running { .. }) && self.paced(**id))
            .filter_map(|(id, _)| self.site(*id))
            .collect();
        let mut ready = Vec::new();
        let mut earliest: Option<tokio::time::Instant> = None;
        // Links that expire first, then the order they were added in.
        let mut waiting: Vec<(EpisodeId, bool)> = self
            .slots
            .iter()
            .filter(|(_, s)| s.rec.state == EpisodeState::Queued && matches!(s.run, Run::Idle))
            .map(|(id, _)| (*id, self.resolver(*id).is_some_and(|r| r.links_expire())))
            .collect();
        waiting.sort_by_key(|&(id, urgent)| (!urgent, id));
        for (id, urgent) in waiting {
            if room_urgent == 0 || (!urgent && room == 0) {
                break;
            }
            if self.paced(id)
                && let Some(site) = self.site(id)
            {
                if busy.contains(&site) {
                    continue;
                }
                if let Some(&at) = self.next_start.get(&site).filter(|at| **at > now) {
                    earliest = Some(earliest.map_or(at, |e| e.min(at)));
                    continue;
                }
                busy.insert(site);
            }
            ready.push(id);
            room = room.saturating_sub(1);
            room_urgent -= 1;
        }
        for id in ready {
            self.spawn(id);
        }
        if let Some(at) = earliest
            && let Some(tx) = self.tx.upgrade()
        {
            tokio::spawn(async move {
                tokio::time::sleep_until(at).await;
                let _ = tx.send(Msg::Tick);
            });
        }
    }

    fn job_of(&self, id: EpisodeId) -> Option<&JobRecord> {
        self.jobs.get(&self.slots.get(&id)?.rec.job)
    }

    fn resolver(&self, id: EpisodeId) -> Option<&dyn Resolver> {
        self.sh.registry.get(&self.job_of(id)?.resolver)
    }

    /// The pause its resolver wants with none set (`Resolver::gentle`).
    fn gentle(&self, id: EpisodeId) -> Option<[u8; 2]> {
        self.resolver(id)?.gentle()
    }

    fn paced(&self, id: EpisodeId) -> bool {
        self.pace.is_some() || self.gentle(id).is_some()
    }

    /// What pacing goes by: the host the job came from.
    fn site(&self, id: EpisodeId) -> Option<String> {
        net::host_key(&self.job_of(id)?.source)
    }

    fn spawn(&mut self, id: EpisodeId) {
        let Some(tx) = self.tx.upgrade() else { return };
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        let Some(job) = self.jobs.get(&slot.rec.job).cloned() else {
            return;
        };
        let ep = slot.rec.clone();
        let cancel = CancellationToken::new();
        slot.run = Run::Running {
            cancel: cancel.clone(),
            then: Then::Finish,
        };
        self.batch.busy = true;
        let sh = self.sh.clone();
        tokio::spawn(async move {
            let reached = AtomicU64::new(0);
            let work = worker::run(&sh, &job, &ep, &cancel, &reached);
            // A bug in a resolver must not leave the episode "running" forever.
            let result = AssertUnwindSafe(work)
                .catch_unwind()
                .await
                .unwrap_or_else(|_| {
                    Err(Error::Explained(
                        FailureKind::Bug,
                        "internal error while downloading (a bug; please report it)".into(),
                    ))
                });
            let _ = tx.send(Msg::Finished(ep.id, result, reached.into_inner()));
        });
    }

    fn wait(&mut self, id: EpisodeId, retry_in: Duration, error: Failure) {
        let Some(tx) = self.tx.upgrade() else { return };
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        tokio::spawn(async move {
            if token
                .run_until_cancelled(tokio::time::sleep(retry_in))
                .await
                .is_some()
            {
                let _ = tx.send(Msg::Wake(id));
            }
        });
        slot.run = Run::Waiting {
            cancel,
            retry_in,
            error: error.clone(),
        };
        let job = slot.rec.job;
        self.status(job, id, Status::Waiting { retry_in, error });
    }

    async fn remove(&mut self, id: EpisodeId, delete_output: bool) {
        let output = self
            .slots
            .get(&id)
            .and_then(|s| s.rec.output.clone())
            .filter(|_| delete_output);
        if let Some(path) = output
            && let Err(e) = tokio::fs::remove_file(&path).await
            && e.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("episode {}: cannot delete {}: {e}", id.0, path.display());
            if self.slots[&id].rec.state != EpisodeState::Done {
                // It finished just as it was removed: a file by now, not
                // something to download again.
                self.set_done(id, path.clone()).await;
            }
            self.sh.emit(Event::Notice {
                job: self.slots[&id].rec.job,
                episode: id,
                notice: Notice::NotDeleted {
                    path,
                    reason: e.to_string(),
                },
            });
            return;
        }
        let Some(slot) = self.slots.remove(&id) else {
            return;
        };
        let job = slot.rec.job;
        if let Some(record) = self.jobs.get(&job) {
            worker::remove_parts(&record.out_dir, &slot.rec).await;
        }
        let result = self.sh.store.remove_episode(id).await;
        self.saved(id, result);
        if !self.slots.values().any(|s| s.rec.job == job) {
            self.jobs.remove(&job);
        }
        self.sh.emit(Event::Removed { job, episode: id });
    }

    async fn set_state(&mut self, id: EpisodeId, state: EpisodeState, error: Option<Failure>) {
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        slot.rec.state = state;
        slot.rec.error = error.clone();
        let (job, status) = (slot.rec.job, status_of(slot));
        let result = self.sh.store.set_state(id, state, error).await;
        self.saved(id, result);
        self.status(job, id, status);
    }

    async fn set_done(&mut self, id: EpisodeId, output: PathBuf) {
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        slot.rec.state = EpisodeState::Done;
        slot.rec.output = Some(output.clone());
        slot.rec.error = None;
        let job = slot.rec.job;
        let result = self.sh.store.finish(id, output.clone()).await;
        self.saved(id, result);
        self.status(job, id, Status::Done { output });
    }

    /// How writing the queue went. The scheduler's own copy is right either
    /// way, so nothing stops; but the next start reads the file.
    fn saved(&mut self, id: EpisodeId, result: Result<()>) {
        let Err(e) = result else {
            self.unsaved = false;
            return;
        };
        log::error!("episode {}: the queue was not saved: {e}", id.0);
        if !std::mem::replace(&mut self.unsaved, true) {
            self.sh.emit(Event::NotSaved {
                reason: e.to_string(),
            });
        }
    }

    fn status(&self, job: JobId, episode: EpisodeId, status: Status) {
        self.sh.emit(Event::Status {
            job,
            episode,
            status,
        });
    }

    fn active(&self) -> usize {
        self.slots
            .values()
            .filter(|s| matches!(s.run, Run::Running { .. }))
            .count()
    }

    /// The batch is over when nothing is queued, running or waiting.
    fn check_idle(&mut self) {
        let busy = self
            .slots
            .values()
            .any(|s| s.rec.state == EpisodeState::Queued || !matches!(s.run, Run::Idle));
        if self.batch.busy && !busy {
            let batch = std::mem::take(&mut self.batch);
            self.sh.emit(Event::Idle {
                done: batch.done,
                failed: batch.failed,
            });
        }
    }

    fn matching(&self, target: Target) -> Vec<EpisodeId> {
        self.slots
            .iter()
            .filter(|(id, s)| match target {
                Target::All => true,
                Target::Job(j) => s.rec.job == j,
                Target::Episode(e) => **id == e,
            })
            .map(|(id, _)| *id)
            .collect()
    }

    fn views(&self) -> Vec<JobView> {
        self.jobs.keys().filter_map(|id| self.view(*id)).collect()
    }

    fn view(&self, id: JobId) -> Option<JobView> {
        let job = self.jobs.get(&id)?;
        Some(JobView {
            id,
            title: job.title.clone(),
            note: job.note,
            items: job.items,
            source: net::redact(&job.source),
            source_id: net::fingerprint(&job.source),
            out_dir: job.out_dir.clone(),
            episodes: self
                .slots
                .values()
                .filter(|s| s.rec.job == id)
                .map(|s| EpisodeView {
                    id: s.rec.id,
                    index: s.rec.index,
                    title: s.rec.title.clone(),
                    status: status_of(s),
                })
                .collect(),
        })
    }
}

/// Rename `from` to `to` unless another file has that name. A change of
/// case alone is let through: on a case-insensitive disk the name "taken"
/// is the file's own, but a file listed under exactly that name is another.
async fn rename_to_free(from: &Path, to: &Path) -> Result<()> {
    let same_but_case = from.file_name().zip(to.file_name()).is_some_and(|(a, b)| {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    });
    let listed = |dir: &Path, name: &std::ffi::OsStr| {
        std::fs::read_dir(dir)
            .map(|entries| entries.flatten().any(|e| e.file_name() == name))
            .unwrap_or(false)
    };
    let taken = match (to.parent(), to.file_name()) {
        (Some(dir), Some(name)) if same_but_case => listed(dir, name),
        _ => tokio::fs::try_exists(to).await.unwrap_or(true),
    };
    if taken {
        return Err(Error::Explained(
            FailureKind::NameTaken,
            format!(
                "{} already exists",
                to.file_name().unwrap_or_default().to_string_lossy()
            ),
        ));
    }
    tokio::fs::rename(from, to).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound && !from.exists() {
            Error::Explained(
                FailureKind::Gone,
                format!("the file is no longer at {}", from.display()),
            )
        } else {
            Error::io(to, e)
        }
    })
}

/// Cancel a running worker and decide what happens when it has stopped. A
/// pending removal is never downgraded to a pause or a requeue, nor a pause
/// to a requeue: one paused just before Stop or Quit was queued again.
fn stop(slot: &mut Slot, next: Then) {
    if let Run::Running { cancel, then } = &mut slot.run {
        let kept = match then {
            Then::Remove { .. } => true,
            Then::Pause => next == Then::Requeue,
            Then::Finish | Then::Requeue => false,
        };
        if !kept {
            *then = next;
        }
        cancel.cancel();
    }
}

/// The site an episode comes from, for pacing: its job's source host.
fn status_of(slot: &Slot) -> Status {
    match &slot.run {
        Run::Running { .. } => Status::Downloading,
        Run::Waiting {
            retry_in, error, ..
        } => Status::Waiting {
            retry_in: *retry_in,
            error: error.clone(),
        },
        Run::Idle => match slot.rec.state {
            EpisodeState::Queued => Status::Queued,
            EpisodeState::Paused => Status::Paused,
            EpisodeState::Done => Status::Done {
                output: slot.rec.output.clone().unwrap_or_default(),
            },
            EpisodeState::Failed => Status::Failed {
                error: slot.rec.error.clone().unwrap_or_else(|| "".into()),
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_change_of_case_alone_never_replaces_another_file() {
        let dir = std::env::temp_dir().join(format!("reelgene-rename-case-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (lower, upper) = (dir.join("abc.ts"), dir.join("ABC.ts"));
        std::fs::write(&lower, "mine").unwrap();
        // On a case-sensitive disk the other case can be another file.
        if !upper.exists() {
            std::fs::write(&upper, "other").unwrap();
            let e = rename_to_free(&lower, &upper).await.unwrap_err();
            assert!(e.to_string().contains("ABC.ts already exists"), "{e}");
            assert_eq!(std::fs::read(&upper).unwrap(), b"other");
            std::fs::remove_file(&upper).unwrap();
        }
        rename_to_free(&lower, &upper).await.unwrap();
        assert_eq!(std::fs::read(&upper).unwrap(), b"mine");
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["ABC.ts"], "renamed, not copied");
        let gone = rename_to_free(&dir.join("gone.ts"), &dir.join("new.ts")).await;
        assert!(gone.unwrap_err().to_string().contains("no longer at"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_quality_chosen_is_the_one_the_download_takes() {
        use crate::hls::Quality;
        let options: Vec<QualityOption> = [1080, 720, 360]
            .map(|height| QualityOption {
                quality: Quality::Height(height),
                height,
                bitrate: 1,
                size: None,
            })
            .to_vec();
        let pick = |want| choose(&options, want).map(|q| q.height);
        assert_eq!(pick(Quality::Best), Some(1080));
        assert_eq!(pick(Quality::Worst), Some(360));
        assert_eq!(pick(Quality::Height(720)), Some(720));
        assert_eq!(
            pick(Quality::Height(800)),
            Some(720),
            "the best not above it"
        );
        assert_eq!(pick(Quality::Height(240)), Some(360), "else the smallest");
        assert_eq!(choose(&[], Quality::Best), None);
    }

    #[test]
    fn only_direct_links_take_headers() {
        let referer = [("Referer".to_owned(), "https://site.example/".to_owned())];
        let found = |resolver: &str| Discovery {
            resolver: resolver.into(),
            found: Discovered {
                title: "t".into(),
                spec: serde_json::json!({ "url": "https://cdn.example/a.m3u8" }),
                episodes: Vec::new(),
            },
        };
        let mut direct = found("direct");
        assert!(direct.give_headers(&referer));
        assert_eq!(
            direct.found.spec["headers"],
            serde_json::json!([["Referer", "https://site.example/"]])
        );
        let mut site = found("page");
        assert!(!site.give_headers(&referer));
        assert!(site.found.spec.get("headers").is_none());
        assert!(site.give_headers(&[]), "nothing to give is no refusal");
    }
}
