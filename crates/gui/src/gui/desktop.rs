//! What keeps running whether or not a window is open: the tray's commands,
//! the clipboard watcher, sounds, links being read, and messages on their way
//! to a window.
//!
//! Wayland cannot hide a window, so there "close to the tray" really closes
//! it and the tray opens a new one later. Anything a window must not lose
//! therefore lives here, and a closing window hands its unfinished business
//! (detected links, series waiting for the episode picker) back to the stash
//! for the next one.

use super::{Grabbed, Msg};
use crate::clipboard::{Copied, Watcher};
use crate::notify::{self, Note};
use crate::sound::{Cue, Player};
use crate::tray::TrayCmd;
use eframe::egui;
use reelgene_app::browser;
use reelgene_app::handoff::{self, Reply, Valid};
use reelgene_app::places::Places;
use reelgene_app::schedule::Schedule;
use reelgene_app::settings::Settings;
use reelgene_app::to_name::Kept;
use reelgene_core::cookies::{self, Summary};
use reelgene_core::detect::{self, Link, LinkKind};
use reelgene_core::engine::{Discovery, Engine, EpisodeId, Event, Status};
use reelgene_core::failure::{Failure, FailureKind};
use reelgene_core::store::NewJob;
use reelgene_core::tools::{self, YtDlpTool};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak, mpsc};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use url::Url;

/// A link read, waiting for the window to be free.
pub(crate) enum Waiting {
    /// A series, for the episode picker.
    Pick(Box<super::dialogs::ToPick>),
    /// A video the browser extension sent, to be named before it is queued.
    Name(Box<super::paste::ToName>),
}

/// What the settings window shows about yt-dlp.
#[derive(Debug, Clone, Default)]
pub(crate) struct YtState {
    /// `None` until the file has been looked for and hashed.
    pub status: Option<tools::Status>,
    pub busy: Option<YtTask>,
    /// Why the last fetch or check failed.
    pub error: Option<Failure>,
}

/// What the settings window shows about ffmpeg beyond what was found.
#[derive(Debug, Clone, Default)]
pub(crate) struct FfState {
    pub fetching: bool,
    /// Why none is used: refused, broken, or the last fetch failed.
    pub warning: Option<Failure>,
}

/// What the settings window shows about imported cookies: `None` until
/// looked at, then what `CookieJar::summary` said.
#[derive(Debug, Clone, Default)]
pub(crate) struct CookieState {
    pub summary: Option<Option<Result<Summary, Failure>>>,
}

/// What the settings window shows about the browser extension: `None` until
/// looked at; `busy` while setting it up or removing it.
#[derive(Debug, Clone, Default)]
pub(crate) struct BrowserState {
    pub status: Option<Result<browser::Status, Failure>>,
    pub busy: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum YtTask {
    Fetching,
    Checking,
    /// A file the user picked, checked like a fetched one.
    Importing,
}

/// A window's unfinished business, kept while no window is open.
#[derive(Default)]
pub(crate) struct Stash {
    pub grabbed: Vec<Grabbed>,
    pub pages: Vec<super::PageWait>,
    /// The clipboard took a playlist's text.
    pub playlist: bool,
    pub waiting: VecDeque<Waiting>,
    /// Shown once, by the first window.
    pub warnings: Vec<Failure>,
}

pub(crate) struct Desktop {
    pub rt: tokio::runtime::Handle,
    pub engine: Engine,
    pub places: Places,
    /// The ffmpeg found, used or not (`Settings::convert_mp4`).
    ffmpeg: Mutex<Option<reelgene_core::mux::Ffmpeg>>,
    ff_state: Mutex<FfState>,
    /// Shared with the engine's resolver: settings reach both.
    pub yt_dlp: YtDlpTool,
    yt_state: Mutex<YtState>,
    cookie_state: Mutex<CookieState>,
    browser_state: Mutex<BrowserState>,
    /// Write settings to `places.settings_file()` when they change.
    pub save_settings: bool,
    pub reduced_motion: bool,
    settings: Mutex<Settings>,
    /// To whichever window is open; queued while none is.
    pub tx: mpsc::Sender<Msg>,
    rx: Mutex<mpsc::Receiver<Msg>>,
    tray_tx: mpsc::Sender<TrayCmd>,
    tray_rx: Mutex<mpsc::Receiver<TrayCmd>>,
    /// The open window, to wake it when something arrives.
    window: Mutex<Option<egui::Context>>,
    stash: Mutex<Stash>,
    clipboard: Mutex<Option<Watcher>>,
    sound: Mutex<Option<Player>>,
    /// Off in tests, like the sounds.
    notifies: bool,
    /// Holds the queue outside the download hours; set once started.
    schedule: Mutex<Option<Schedule>>,
    reading: AtomicUsize,
    /// Pages opened in the browser for the extension to look at.
    awaiting: Mutex<reelgene_app::awaiting::Awaiting>,
    /// Links kept while reelgene was closed (`to_name`) read this run, so
    /// reading the folder again opens no second window for one.
    kept_read: Mutex<HashSet<PathBuf>>,
    running: watch::Sender<bool>,
    /// Outside the download hours, as the engine last said.
    held: AtomicBool,
    /// The window closed into the tray rather than for good.
    pub closed_to_tray: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Desktop {
    /// `desktop`: watch the clipboard and make sounds (off in tests).
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        rt: tokio::runtime::Handle,
        engine: Engine,
        settings: Settings,
        places: Places,
        save_settings: bool,
        ffmpeg: Option<reelgene_core::mux::Ffmpeg>,
        ffmpeg_warning: Option<Failure>,
        yt_dlp: YtDlpTool,
        warnings: Vec<Failure>,
        running: bool,
        desktop: bool,
    ) -> Arc<Self> {
        let (tx, rx) = mpsc::channel();
        let (tray_tx, tray_rx) = mpsc::channel();
        let sound = desktop.then(|| Player::new(&settings, places.data_dir.join("sounds")));
        let watch = settings.clipboard;
        let me = Arc::new(Self {
            rt,
            engine,
            places,
            ffmpeg: Mutex::new(ffmpeg),
            ff_state: Mutex::new(FfState {
                fetching: false,
                warning: ffmpeg_warning,
            }),
            yt_dlp,
            yt_state: Mutex::default(),
            cookie_state: Mutex::default(),
            browser_state: Mutex::default(),
            save_settings,
            reduced_motion: desktop && reelgene_app::platform::reduced_motion(),
            settings: Mutex::new(settings),
            tx,
            rx: Mutex::new(rx),
            tray_tx,
            tray_rx: Mutex::new(tray_rx),
            window: Mutex::new(None),
            notifies: desktop,
            schedule: Mutex::new(None),
            stash: Mutex::new(Stash {
                warnings,
                ..Stash::default()
            }),
            clipboard: Mutex::new(None),
            sound: Mutex::new(sound),
            reading: AtomicUsize::new(0),
            awaiting: Mutex::default(),
            kept_read: Mutex::default(),
            running: watch::Sender::new(running),
            held: AtomicBool::new(false),
            closed_to_tray: AtomicBool::new(false),
        });
        listen(&me);
        me.refresh_yt_dlp();
        me.refresh_cookies();
        if desktop {
            // Once set up, the extension follows this program's version and
            // a moved portable folder.
            let me2 = Arc::clone(&me);
            me.rt
                .spawn_blocking(move || match browser::refresh(&me2.places.data_dir) {
                    Ok(found) => {
                        for (name, path) in &found.others {
                            log::warn!("{name} starts another reelgene: {}", path.display());
                        }
                        if let Some(dir) = &found.reload_from {
                            log::warn!(
                                "reelgene moved with its extension's folder: load it again from {}",
                                dir.display()
                            );
                        }
                        if !found.others.is_empty() {
                            let _ = me2.tx.send(Msg::BrowserOthers(found.others));
                        }
                        if let Some(dir) = found.reload_from {
                            let _ = me2.tx.send(Msg::BrowserMoved(dir));
                        }
                        me2.wake();
                    }
                    Err(e) => log::warn!("cannot bring the browser extension up to date: {e}"),
                });
        }
        let weak = Arc::downgrade(&me);
        let schedule = Schedule::follow(&me.rt, &me.engine, move || {
            weak.upgrade().and_then(|d| d.settings().schedule)
        });
        *lock(&me.schedule) = Some(schedule);
        if desktop {
            let weak = Arc::downgrade(&me);
            let watcher = Watcher::start(watch, move |copied| {
                if let Some(me) = weak.upgrade() {
                    match copied {
                        Copied::Links(links) => me.links(links),
                        Copied::Playlist => {
                            let _ = me.tx.send(Msg::PlaylistCopied);
                            me.wake();
                        }
                    }
                }
            });
            *lock(&me.clipboard) = Some(watcher);
        }
        me
    }

    pub fn settings(&self) -> Settings {
        lock(&self.settings).clone()
    }

    /// New settings from the window: the clipboard and sounds follow at once.
    pub fn configure(&self, settings: &Settings) {
        *lock(&self.settings) = settings.clone();
        if let Some(c) = lock(&self.clipboard).as_ref() {
            c.set_enabled(settings.clipboard);
        }
        if let Some(p) = lock(&self.sound).as_mut() {
            p.configure(settings);
        }
        if let Some(s) = lock(&self.schedule).as_ref() {
            s.changed();
        }
        let (config, warnings) = reelgene_app::app::yt_dlp_config(settings, &self.places);
        self.yt_dlp.configure(config);
        lock(&self.yt_state).error = warnings.into_iter().next();
    }

    pub fn ffmpeg(&self) -> Option<reelgene_core::mux::Ffmpeg> {
        lock(&self.ffmpeg).clone()
    }

    pub fn ff_state(&self) -> FfState {
        lock(&self.ff_state).clone()
    }

    /// Look for ffmpeg again — put in the tools folder, or set in settings —
    /// and use it from the next episode on; the window hears the outcome.
    /// `accept`: the user's word for a changed one in the tools folder.
    pub fn recheck_ffmpeg(self: &Arc<Self>, accept: bool) {
        let me = Arc::clone(self);
        self.rt.spawn(async move {
            let found = me.find_ffmpeg(accept).await;
            let _ = me.tx.send(Msg::Ffmpeg(found));
            me.wake();
        });
    }

    async fn find_ffmpeg(&self, accept: bool) -> Result<String, Failure> {
        let settings = self.settings();
        let (found, warning) =
            reelgene_app::app::find_ffmpeg(&settings, &self.places, accept).await;
        *lock(&self.ffmpeg) = found.clone();
        lock(&self.ff_state).warning.clone_from(&warning);
        self.engine
            .set_ffmpeg(found.clone().filter(|_| settings.convert_mp4));
        match (found, warning) {
            (Some(ff), _) => Ok(ff.version().to_owned()),
            (None, Some(why)) => Err(why),
            (None, None) => Err("".into()),
        }
    }

    /// Fetch ffmpeg into the tools folder, or import it from a file the
    /// user downloaded (`from`), then use it.
    pub fn fetch_ffmpeg(self: &Arc<Self>, from: Option<PathBuf>) {
        {
            let mut state = lock(&self.ff_state);
            if state.fetching {
                return;
            }
            state.fetching = true;
            state.warning = None;
        }
        let me = Arc::clone(self);
        self.rt.spawn(async move {
            let fetch = reelgene_app::app::ffmpeg_fetch(&me.settings(), &me.places);
            let fetched = match &from {
                Some(file) => fetch.import(file).await,
                None => {
                    fetch
                        .install(me.engine.http(), &CancellationToken::new())
                        .await
                }
            }
            .map_err(Failure::from);
            let result = match fetched {
                Ok(_) => me.find_ffmpeg(false).await,
                Err(e) => {
                    lock(&me.ff_state).warning = Some(e.clone());
                    Err(e)
                }
            };
            lock(&me.ff_state).fetching = false;
            let _ = me.tx.send(Msg::FfmpegFetched(result));
            me.wake();
        });
    }

    pub fn yt_state(&self) -> YtState {
        lock(&self.yt_state).clone()
    }

    /// Look for yt-dlp and hash it, off the window's thread.
    pub fn refresh_yt_dlp(self: &Arc<Self>) {
        let me = Arc::clone(self);
        self.rt.spawn_blocking(move || {
            let status = me.yt_dlp.status();
            lock(&me.yt_state).status = Some(status);
            me.wake();
        });
    }

    /// Fetch the latest yt-dlp (`fetch`) or check the one there against its
    /// signed release; the window hears the outcome.
    pub fn yt_dlp_task(self: &Arc<Self>, task: YtTask) {
        self.yt_dlp_run(task, None);
    }

    /// Import a yt-dlp the user downloaded, checked against the release.
    pub fn yt_dlp_import(self: &Arc<Self>, file: PathBuf) {
        self.yt_dlp_run(YtTask::Importing, Some(file));
    }

    fn yt_dlp_run(self: &Arc<Self>, task: YtTask, file: Option<PathBuf>) {
        {
            let mut state = lock(&self.yt_state);
            if state.busy.is_some() {
                return;
            }
            state.busy = Some(task);
            state.error = None;
        }
        let me = Arc::clone(self);
        self.rt.spawn(async move {
            let cancel = CancellationToken::new();
            let http = me.engine.http();
            let result = match (task, &file) {
                (YtTask::Importing, Some(file)) => me.yt_dlp.import(file, http, &cancel).await,
                (YtTask::Fetching | YtTask::Importing, _) => me.yt_dlp.install(http, &cancel).await,
                (YtTask::Checking, _) => me.yt_dlp.check(http, &cancel).await,
            };
            let tool = me.yt_dlp.clone();
            let status = tokio::task::spawn_blocking(move || tool.status())
                .await
                .ok();
            {
                let mut state = lock(&me.yt_state);
                state.busy = None;
                state.status = status;
                state.error = result.as_ref().err().map(Failure::from);
            }
            let _ = me.tx.send(Msg::YtDlp(
                task,
                result.map(|(_, v)| v.date()).map_err(Failure::from),
            ));
            me.wake();
        });
    }

    /// Move ffmpeg and yt-dlp to the tools folder chosen, then look for
    /// them again; the window hears the outcome.
    pub fn move_tools(self: &Arc<Self>, from: PathBuf, to: PathBuf) {
        let me = Arc::clone(self);
        self.rt.spawn(async move {
            let (a, b) = (from.clone(), to.clone());
            let moved = tokio::task::spawn_blocking(move || reelgene_app::app::move_tools(&a, &b))
                .await
                .unwrap_or_else(|e| Err(e.to_string().into()));
            let _ = me.find_ffmpeg(false).await;
            me.refresh_yt_dlp();
            let result = moved.map(|_| to.display().to_string());
            let _ = me.tx.send(Msg::ToolsMoved(result));
            me.wake();
        });
    }

    pub fn cookie_state(&self) -> CookieState {
        lock(&self.cookie_state).clone()
    }

    /// Read what was imported, off the window's thread (unsealing it).
    pub fn refresh_cookies(self: &Arc<Self>) {
        let me = Arc::clone(self);
        self.rt.spawn_blocking(move || me.load_cookies());
    }

    pub(crate) fn load_cookies(&self) {
        let summary = self
            .yt_dlp
            .config()
            .cookies
            .and_then(|jar| jar.summary(cookies::now()))
            .map(|s| s.map_err(Failure::from));
        lock(&self.cookie_state).summary = Some(summary);
        self.wake();
    }

    pub fn browser_state(&self) -> BrowserState {
        lock(&self.browser_state).clone()
    }

    #[cfg(test)]
    pub(crate) fn set_browser_state(&self, state: BrowserState) {
        *lock(&self.browser_state) = state;
    }

    /// Look at what is registered, off the window's thread.
    pub fn refresh_browser(self: &Arc<Self>) {
        let me = Arc::clone(self);
        self.rt.spawn_blocking(move || me.load_browser());
    }

    fn load_browser(&self) {
        let status = browser::status(&self.places.data_dir).map_err(|e| browser_failure(&e));
        lock(&self.browser_state).status = Some(status);
        self.wake();
    }

    /// Set up the extension (`true`: the browsers it was set up for) or undo
    /// it; the window hears the outcome.
    pub fn browser(self: &Arc<Self>, install: bool) {
        lock(&self.browser_state).busy = true;
        let me = Arc::clone(self);
        self.rt.spawn_blocking(move || {
            let data = &me.places.data_dir;
            let result = match install {
                true => browser::install(data).map(Some),
                false => browser::remove(data).map(|_| None),
            };
            let _ = me
                .tx
                .send(Msg::Browser(result.map_err(|e| browser_failure(&e))));
            lock(&me.browser_state).busy = false;
            me.load_browser();
        });
    }

    /// Import a cookies.txt (`Some`) or remove the imported one; the window
    /// hears the outcome.
    pub fn cookies(self: &Arc<Self>, import: Option<&Path>) {
        let me = Arc::clone(self);
        let file = import.map(Path::to_path_buf);
        self.rt.spawn_blocking(move || {
            let Some(jar) = me.yt_dlp.config().cookies else {
                return;
            };
            let result = match &file {
                Some(file) => jar.import(file, cookies::now()).map(|_| true),
                None => jar.remove().map(|()| false),
            };
            let _ = me.tx.send(Msg::Cookies(result.map_err(Failure::from)));
            me.refresh_cookies();
        });
    }

    /// The window is open, shown and focused: the user can see the queue.
    fn in_front(&self) -> bool {
        lock(&self.window)
            .as_ref()
            .is_some_and(|ctx| ctx.input(|i| i.viewport().focused == Some(true)))
    }

    pub fn held(&self) -> bool {
        self.held.load(Ordering::Relaxed)
    }

    pub fn running(&self) -> bool {
        *self.running.borrow()
    }

    /// Keeps the follower of the engine's events (`listen`) from the next one.
    #[cfg(test)]
    pub(crate) fn hold_events(&self) -> impl Drop + '_ {
        lock(&self.settings)
    }

    /// For the tray's menu, which has to know with no window open as well.
    pub fn watch_running(&self) -> watch::Receiver<bool> {
        self.running.subscribe()
    }

    /// Links being read right now.
    pub fn reading(&self) -> usize {
        self.reading.load(Ordering::Relaxed)
    }

    /// A window opened: wake it from now on, and hand it the stash.
    pub fn attach(&self, ctx: &egui::Context) -> Stash {
        *lock(&self.window) = Some(ctx.clone());
        std::mem::take(&mut *lock(&self.stash))
    }

    /// The window is going: keep what it had not finished.
    pub fn detach(&self, stash: Stash) {
        *lock(&self.window) = None;
        let mut kept = lock(&self.stash);
        kept.grabbed.extend(stash.grabbed);
        kept.pages.extend(stash.pages);
        kept.playlist |= stash.playlist;
        kept.waiting.extend(stash.waiting);
        kept.warnings.extend(stash.warnings);
    }

    pub fn wake(&self) {
        if let Some(ctx) = lock(&self.window).as_ref() {
            ctx.request_repaint();
        }
    }

    /// Messages waiting for the window.
    pub fn messages(&self) -> Vec<Msg> {
        lock(&self.rx).try_iter().collect()
    }

    /// For the tray's callback.
    pub fn tray_sender(self: &Arc<Self>) -> crate::tray::Notify {
        let (tx, weak) = (self.tray_tx.clone(), Arc::downgrade(self));
        Arc::new(move |cmd| {
            let _ = tx.send(cmd);
            if let Some(me) = weak.upgrade() {
                me.wake();
            }
        })
    }

    /// For a second reelgene: links it was given are read as if pasted, and
    /// starting it again brings this window forward (or back from the tray).
    pub fn handoff(self: &Arc<Self>) -> handoff::Handler {
        let (show, weak) = (self.tray_sender(), Arc::downgrade(self));
        Arc::new(move |request| match request {
            // Also what a reelgene the extension started asks of one that
            // was starting already: the links it kept are read here.
            Valid::Show => {
                show(TrayCmd::Show);
                if let Some(me) = weak.upgrade() {
                    me.read_kept();
                }
                Reply::ok()
            }
            Valid::Add(links) => match weak.upgrade() {
                Some(me) => {
                    links.into_iter().for_each(|link| me.read_as(link));
                    Reply::ok()
                }
                None => Reply::refused("it is closing"),
            },
            // The extension's Download: the window comes forward (or back
            // from the tray) and asks for the name, as for a pasted playlist.
            Valid::Download(links) => match weak.upgrade() {
                Some(me) => {
                    show(TrayCmd::Show);
                    links
                        .into_iter()
                        .for_each(|link| me.read_link(link, true, None));
                    Reply::ok()
                }
                None => Reply::refused("it is closing"),
            },
            Valid::Post(post) => match weak.upgrade() {
                Some(me) => {
                    show(TrayCmd::Show);
                    me.pick_pictures(post, None);
                    Reply::ok()
                }
                None => Reply::refused("it is closing"),
            },
            Valid::Offer(offer) => match weak.upgrade() {
                Some(me) => me.offered(offer),
                None => Reply::refused("it is closing"),
            },
        })
    }

    /// A post's pictures, already picked in the browser: to the window's
    /// picker, to be named and placed before they are queued.
    fn pick_pictures(&self, post: handoff::Post, kept: Option<PathBuf>) {
        let (url, found) = post.discovery();
        let _ = self.tx.send(Msg::ToPick(Box::new(super::dialogs::ToPick {
            url,
            found,
            qualities: Vec::new(),
            kept,
        })));
        self.wake();
    }

    /// Wait for `page` (`awaiting.rs`): the link to open in the browser,
    /// whose fragment carries the token the extension sends back.
    pub fn await_page(&self, page: &Url) -> Result<Url, String> {
        lock(&self.awaiting).open(page, std::time::Instant::now())
    }

    /// The extension's finds on an awaited page: measured as the popup's are,
    /// then listed in the window. A token not issued here, or too old, is
    /// refused, and nothing it brought is looked at.
    fn offered(self: &Arc<Self>, offer: handoff::Offer) -> Reply {
        let Some(page) = lock(&self.awaiting).page(&offer.token, std::time::Instant::now()) else {
            return Reply::refused("reelgene is not waiting for that page");
        };
        let me = Arc::clone(self);
        self.rt.spawn(async move {
            let found = found(me.engine.http(), offer.links).await;
            let _ = me.tx.send(Msg::Offered {
                page,
                title: offer.title,
                found,
            });
            me.wake();
        });
        Reply::ok()
    }

    pub fn tray_commands(&self) -> Vec<TrayCmd> {
        lock(&self.tray_rx).try_iter().collect()
    }

    /// With no window open: carry out tray commands until one asks for the
    /// window back (`true`) or to quit (`false`).
    pub fn wait_for_tray(&self) -> bool {
        let rx = lock(&self.tray_rx);
        loop {
            match rx.recv() {
                Ok(TrayCmd::Show) => return true,
                Ok(TrayCmd::Quit) | Err(_) => return false,
                Ok(TrayCmd::Start) => self.engine.send(reelgene_core::engine::Command::Start),
                Ok(TrayCmd::Stop) => self.engine.send(reelgene_core::engine::Command::Stop),
            }
        }
    }

    /// Links the clipboard turned up, only listed: copying a link is not
    /// asking for it, so nothing is fetched until the user adds one (Roger,
    /// 2026-11-21: queueing them by themselves was dangerous). Only ones a
    /// resolver claims are worth listing.
    pub fn links(&self, links: Vec<Link>) {
        let listed: Vec<Link> = links
            .into_iter()
            .filter(|link| self.engine.claims(&link.url).is_some())
            .collect();
        if !listed.is_empty() {
            let _ = self.tx.send(Msg::Links(listed));
        }
        self.wake();
    }

    /// Rename a finished file; the answer comes back as `Msg::Renamed`.
    pub fn rename(self: &Arc<Self>, ep: EpisodeId, name: String) {
        let me = Arc::clone(self);
        self.rt.spawn(async move {
            let result = me.engine.rename(ep, &name).await.map_err(Failure::from);
            let _ = me.tx.send(Msg::Renamed(ep, result));
            me.wake();
        });
    }

    /// Try a pasted playlist off the window's thread, the way its download
    /// would start (`pasted::check`); the window hears how it went.
    pub fn check_pasted(self: &Arc<Self>, run: u64, text: String, headers: Vec<(String, String)>) {
        let me = Arc::clone(self);
        let quality = self.settings().quality();
        self.rt.spawn(async move {
            let cancel = CancellationToken::new();
            let result = reelgene_core::resolver::pasted::check(
                &text,
                quality,
                &headers,
                me.engine.http(),
                &cancel,
            )
            .await;
            let _ = me.tx.send(Msg::Checked(run, result));
            me.wake();
        });
    }

    /// Read what is behind a link, in the background. A single video is
    /// queued right away; a series goes to the window for the episode picker.
    /// It may ask which episodes, and which qualities.
    pub fn read(self: &Arc<Self>, url: Url) {
        self.read_as(url.into());
    }

    /// A handed-over link may bring its name and the headers it needs.
    pub(crate) fn read_as(self: &Arc<Self>, link: handoff::Link) {
        self.read_link(link, false, None);
    }

    /// The links the extension sent while reelgene was closed
    /// (`to_name`), each opened in the window to be named, as one sent now
    /// is. Each file goes when the window it opened, for naming or picking,
    /// closes; one that opens none (a link that cannot be read) goes once
    /// read, what came of it shown in the window.
    pub fn read_kept(self: &Arc<Self>) {
        let kept = reelgene_app::to_name::waiting(&self.places.data_dir);
        let new: Vec<_> = {
            let mut read = lock(&self.kept_read);
            kept.into_iter()
                .filter(|(file, _)| read.insert(file.clone()))
                .collect()
        };
        if new.is_empty() {
            return;
        }
        log::info!(
            "{} link(s) the extension sent while reelgene was closed",
            new.len()
        );
        let _ = self.tray_tx.send(TrayCmd::Show);
        // One after another, so their windows open in the order sent and
        // each counts on from the one before.
        self.reading.fetch_add(new.len(), Ordering::Relaxed);
        let me = Arc::clone(self);
        self.rt.spawn(async move {
            for (file, kept) in new {
                match kept {
                    Kept::Link(link) => me.read_now(link, true, Some(file)).await,
                    Kept::Post(post) => {
                        me.pick_pictures(post, Some(file));
                        me.reading.fetch_sub(1, Ordering::Relaxed);
                    }
                }
            }
        });
    }

    /// `name_first`: a single video goes to the window to be named (the
    /// extension's Download), with the page's title to start from, rather
    /// than straight into the queue. `kept`: the file it was kept in while
    /// reelgene was closed (`read_kept`).
    pub(crate) fn read_link(
        self: &Arc<Self>,
        link: handoff::Link,
        name_first: bool,
        kept: Option<PathBuf>,
    ) {
        self.reading.fetch_add(1, Ordering::Relaxed);
        let me = Arc::clone(self);
        self.rt
            .spawn(async move { me.read_now(link, name_first, kept).await });
    }

    /// `read_link`'s work, its count in `reading` already taken.
    async fn read_now(
        self: &Arc<Self>,
        link: handoff::Link,
        name_first: bool,
        kept: Option<PathBuf>,
    ) {
        let settings = self.settings();
        let url = link.url;
        let msg = match self.engine.discover(&url, None).await {
            Ok(mut d) if name_first && d.found.episodes.len() == 1 => {
                d.give_headers(&link.headers);
                // All of them: the window offers the choice.
                let qualities = self.engine.qualities(&url, &d).await.unwrap_or_default();
                Msg::ToName(Box::new(super::paste::ToName {
                    url,
                    page_title: link.title,
                    found: d,
                    qualities,
                    kept: kept.clone(),
                }))
            }
            Ok(mut d) => {
                d.give_headers(&link.headers);
                if let Some(title) = link.title {
                    d.found.retitle(title);
                }
                // Looked up either way, to tell which quality it gets and
                // how big; a failed look is no reason to stop.
                let mut qualities = self.engine.qualities(&url, &d).await.unwrap_or_default();
                let choose = (name_first || settings.ask_quality) && qualities.len() > 1;
                if !choose {
                    // Only the one the settings get: told, not asked.
                    let chosen = reelgene_core::engine::choose(&qualities, settings.quality());
                    qualities = chosen.cloned().into_iter().collect();
                }
                if d.found.episodes.len() == 1 && !choose {
                    let mut job = job(&settings, &self.places, url.clone(), d);
                    job.note = qualities.first().map(|q| q.note()).unwrap_or_default();
                    self.added(url, job).await
                } else {
                    Msg::ToPick(Box::new(super::dialogs::ToPick {
                        url,
                        found: d,
                        qualities,
                        kept: kept.clone(),
                    }))
                }
            }
            // A page's player may build its playlist's link in scripts,
            // which only a browser runs; no route gets past DRM.
            Err(e)
                if detect::classify(&url) == LinkKind::Page
                    && !matches!(e, reelgene_core::error::Error::Drm(_)) =>
            {
                Msg::NoVideo {
                    url,
                    error: e.into(),
                }
            }
            Err(e) => Msg::NotRead {
                url,
                error: e.into(),
            },
        };
        if !matches!(msg, Msg::ToName(_) | Msg::ToPick(_))
            && let Some(file) = &kept
        {
            reelgene_app::to_name::done(file);
        }
        self.reading.fetch_sub(1, Ordering::Relaxed);
        let _ = self.tx.send(msg);
        self.wake();
    }

    pub fn add(self: &Arc<Self>, job: NewJob) {
        let me = Arc::clone(self);
        self.rt.spawn(async move {
            let url = job.source.clone();
            let msg = me.added(url, job).await;
            let _ = me.tx.send(msg);
            me.wake();
        });
    }

    async fn added(&self, url: Url, job: NewJob) -> Msg {
        let told = (job.title.clone(), job.note);
        let result = self
            .engine
            .add(job)
            .await
            .map(|_| told)
            .map_err(Failure::from);
        Msg::Added { url, result }
    }
}

/// Setting up the extension: no browser there, or a file that cannot be written.
fn browser_failure(e: &std::io::Error) -> Failure {
    let kind = match e.kind() {
        std::io::ErrorKind::NotFound => FailureKind::NoBrowser,
        _ => FailureKind::File,
    };
    Failure::new(kind, e.to_string())
}

pub(crate) fn download_dir(settings: &Settings, places: &Places) -> PathBuf {
    settings
        .download_dir
        .clone()
        .unwrap_or_else(|| places.downloads.clone())
}

/// A job from a discovery, with the naming and quality the settings ask for.
pub(crate) fn job(settings: &Settings, places: &Places, url: Url, d: Discovery) -> NewJob {
    let mut job = d.into_job(url, download_dir(settings, places));
    job.quality = settings.quality();
    job.template = settings.template_for(job.is_single()).to_owned();
    job
}

/// Follow the engine for as long as the desktop lives: wake the window,
/// remember whether the queue runs, and make the sounds — also with no window.
fn listen(me: &Arc<Desktop>) {
    let mut events = me.engine.subscribe();
    let weak: Weak<Desktop> = Arc::downgrade(me);
    me.rt.spawn(async move {
        let mut cues = Cues::default();
        loop {
            let event = match events.recv().await {
                Ok(e) => e,
                Err(RecvError::Lagged(_)) => {
                    // A switch may be among the events missed.
                    let Some(me) = weak.upgrade() else { break };
                    if let Ok(now) = me.engine.switches().await {
                        me.running.send_replace(now.running);
                        me.held.store(now.held, Ordering::Relaxed);
                    }
                    me.wake();
                    continue;
                }
                Err(RecvError::Closed) => break,
            };
            let Some(me) = weak.upgrade() else { break };
            match event {
                Event::Running(on) => {
                    me.running.send_replace(on);
                }
                Event::Held(on) => me.held.store(on, Ordering::Relaxed),
                _ => {}
            }
            if let Some(cue) = cues.on(&event)
                && let Some(player) = lock(&me.sound).as_mut()
            {
                player.play(cue);
            }
            let settings = me.settings();
            if me.notifies
                && settings.notify
                && !me.in_front()
                && let Some(note) =
                    batch_note(super::text::pick(settings.language.as_deref()), &event)
            {
                notify::show(&me.rt, note);
            }
            me.wake();
        }
    });
}

/// What to tell someone not looking at the window: how a batch that did
/// anything ended.
fn batch_note(t: &super::text::Text, event: &Event) -> Option<Note> {
    match *event {
        Event::Idle { done, failed } if done + failed > 0 => Some(Note {
            title: t.notify_title.to_owned(),
            body: (t.notify_body)(done, failed),
        }),
        _ => None,
    }
}

/// Which events deserve a sound: an episode failing for good (once), and a
/// batch that finished with nothing failed. Never one per episode.
#[derive(Default)]
struct Cues {
    failed: HashSet<EpisodeId>,
}

impl Cues {
    fn on(&mut self, event: &Event) -> Option<Cue> {
        match event {
            Event::Status {
                episode,
                status: Status::Failed { .. },
                ..
            } => self.failed.insert(*episode).then_some(Cue::Failed),
            Event::Status { episode, .. } | Event::Removed { episode, .. } => {
                self.failed.remove(episode);
                None
            }
            Event::Idle { done, failed } if *done > 0 && *failed == 0 => Some(Cue::Done),
            _ => None,
        }
    }
}

/// A link the extension found on an awaited page, measured.
#[derive(Debug, Clone)]
pub(crate) struct Found {
    pub link: handoff::Link,
    pub secs: Option<f64>,
    pub live: bool,
    /// An advert, a preview or another version, by `sift`.
    pub aside: bool,
}

/// Playlists are measured together, as the popup has them measured; video
/// files are taken as they come.
async fn found(http: &reelgene_core::http::Http, links: Vec<handoff::Link>) -> Vec<Found> {
    let playlists: Vec<handoff::Link> = links
        .iter()
        .filter(|l| detect::classify(&l.url) == LinkKind::Playlist)
        .cloned()
        .collect();
    let judged = if playlists.is_empty() {
        Vec::new()
    } else {
        reelgene_app::browser::measure(http, &playlists).await
    };
    let mut judged = playlists
        .iter()
        .map(|l| &l.url)
        .zip(judged)
        .collect::<Vec<_>>();
    links
        .into_iter()
        .map(|link| {
            let at = judged.iter().position(|(url, _)| **url == link.url);
            let judge = at.map(|i| judged.remove(i).1);
            Found {
                secs: judge.as_ref().and_then(|j| j.secs),
                live: judge.as_ref().is_some_and(|j| j.live),
                aside: judge
                    .as_ref()
                    .is_some_and(|j| matches!(j.verdict, "version" | "short" | "advert")),
                link,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_batch_that_did_something_is_told_and_an_empty_one_is_not() {
        let t = &crate::gui::text::EN;
        let note = |done, failed| batch_note(t, &Event::Idle { done, failed }).map(|n| n.body);
        assert_eq!(note(3, 0).as_deref(), Some("3 done"));
        assert_eq!(note(2, 1).as_deref(), Some("2 done, 1 failed"));
        assert_eq!(note(0, 0), None, "stopping an empty queue is not news");
        assert!(batch_note(t, &Event::Running(false)).is_none());
    }
    use reelgene_core::engine::JobId;

    fn status(ep: i64, status: Status) -> Event {
        Event::Status {
            job: JobId(1),
            episode: EpisodeId(ep),
            status,
        }
    }

    #[test]
    fn one_sound_per_failure_and_one_for_a_clean_batch() {
        let mut cues = Cues::default();
        let failed = || status(1, Status::Failed { error: "x".into() });
        assert_eq!(cues.on(&failed()), Some(Cue::Failed));
        assert_eq!(cues.on(&failed()), None, "the same failure reported again");
        assert_eq!(cues.on(&status(1, Status::Queued)), None);
        assert_eq!(
            cues.on(&failed()),
            Some(Cue::Failed),
            "failing again after a retry"
        );
        assert_eq!(
            cues.on(&status(
                2,
                Status::Done {
                    output: "/x".into()
                }
            )),
            None,
            "no sound per episode"
        );
        assert_eq!(
            cues.on(&Event::Idle { done: 3, failed: 0 }),
            Some(Cue::Done)
        );
        assert_eq!(
            cues.on(&Event::Idle { done: 3, failed: 1 }),
            None,
            "the failure already sounded"
        );
        assert_eq!(
            cues.on(&Event::Idle { done: 0, failed: 0 }),
            None,
            "nothing happened"
        );
    }
}
