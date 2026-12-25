//! The window: a view onto the engine, like the CLI.
//!
//! Engine events come in on a broadcast receiver and are drained every frame.
//! Everything that must outlive the window — the tray's commands, clipboard
//! watching, sounds, links being read — lives in [`desktop::Desktop`], which
//! also wakes the window when there is news, hidden or not.

mod desktop;
mod dialogs;
pub mod model;
mod paste;
#[cfg(test)]
mod tests;
pub mod text;
mod theme;
mod view;
mod why;
mod widgets;

use crate::tray::{Tray, TrayCmd};
use desktop::{Desktop, Stash};
use eframe::egui;
use model::{Effect, Model};
use reelgene_app::app::{App, OpenError};
use reelgene_app::handoff::{self, Reply, Request};
use reelgene_app::settings::Settings;
use reelgene_core::detect::{self, Link};
use reelgene_core::engine::{Command, EpisodeId, Event, Target};
use reelgene_core::failure::{Failure, FailureKind};
use reelgene_core::net;
use reelgene_core::store::NewJob;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use text::Text;
use tokio::sync::broadcast::{self, error::TryRecvError};
use url::Url;

/// How long a toast stays.
const TOAST_SECS: f64 = 5.0;
/// For what asks something of the user: long enough to read twice.
const LONG_TOAST_SECS: f64 = 15.0;

/// What background work sends to the window.
pub(crate) enum Msg {
    /// Browsers whose extension starts another reelgene, found at start-up.
    BrowserOthers(Vec<(&'static str, PathBuf)>),
    /// A portable copy moved: the browser starts it here now, but has to
    /// load the extension again from this folder (`browser::Refreshed`).
    BrowserMoved(PathBuf),
    /// A series, for the episode picker.
    ToPick(Box<dialogs::ToPick>),
    /// Why a link could not be read.
    NotRead {
        url: Url,
        error: Failure,
    },
    /// A video the extension sent, read, for the window to name.
    ToName(Box<paste::ToName>),
    /// A job queued (its title, and what it was told about its quality),
    /// or why not.
    Added {
        url: Url,
        result: Result<(String, reelgene_core::store::QualityNote), Failure>,
    },
    Links(Vec<Link>),
    /// A web page whose video could not be found from here; the browser
    /// may find it (not said for DRM, which no route gets past).
    NoVideo {
        url: Url,
        error: Failure,
    },
    /// What the extension found on a page opened for it, measured.
    Offered {
        page: Url,
        title: Option<String>,
        found: Vec<desktop::Found>,
    },
    /// The clipboard took a playlist's text.
    PlaylistCopied,
    /// A pasted playlist checked: for the try numbered so.
    Checked(
        u64,
        Result<reelgene_core::resolver::pasted::Checked, reelgene_core::resolver::pasted::Failed>,
    ),
    /// A finished file renamed: where it is now, or why not.
    Renamed(EpisodeId, Result<PathBuf, Failure>),
    /// A path chosen in the system's file dialog.
    Picked(dialogs::Field, PathBuf),
    /// ffmpeg looked for again: its version, or why none is used (empty:
    /// none found).
    Ffmpeg(Result<String, Failure>),
    /// ffmpeg fetched: its version, or why not.
    FfmpegFetched(Result<String, Failure>),
    /// yt-dlp fetched or checked: its release date, or why not.
    YtDlp(desktop::YtTask, Result<String, Failure>),
    /// Cookies imported (`true`) or removed, or why not.
    Cookies(Result<bool, Failure>),
    /// The browser extension set up (for these browsers) or removed, or why not.
    Browser(Result<Option<Vec<&'static str>>, Failure>),
    /// ffmpeg and yt-dlp moved to a new tools folder (its path), or why not.
    ToolsMoved(Result<String, Failure>),
}

pub(crate) struct Grabbed {
    pub link: Link,
    /// Being read right now.
    pub busy: bool,
    /// Sent back by the browser extension from a page reelgene opened.
    pub from_browser: Option<FromBrowser>,
}

/// What the extension said of a link, and what measuring it found.
pub(crate) struct FromBrowser {
    /// The tab's title: the video's name, as the page gives it.
    pub title: Option<String>,
    /// The Referer and Origin its requests carried.
    pub headers: Vec<(String, String)>,
    pub secs: Option<f64>,
    pub live: bool,
    /// An advert, a preview or another version of the video, by `sift`.
    pub aside: bool,
}

/// A page reelgene found no video on: it can be opened in the browser,
/// where the extension sees what its player loads.
pub(crate) struct PageWait {
    pub url: Url,
    pub error: Failure,
    /// Opened, and waited for (`awaiting.rs`).
    pub opened: bool,
}

pub(crate) enum Dialog {
    Pick(Box<dialogs::Pick>),
    Settings(Box<dialogs::SettingsForm>),
    Paste(Box<paste::PasteForm>),
    Remove {
        target: Target,
        label: String,
        delete_files: bool,
    },
    Rename(Box<dialogs::Rename>),
}

pub(crate) struct Toast {
    pub text: String,
    pub error: bool,
    pub until: f64,
}

/// What to tell about a job's quality: "1080p · about 63 MB", per episode
/// (or picture) for a series (`Some`); `None` when nothing is known.
pub(crate) fn note_text(
    t: &Text,
    note: reelgene_core::store::QualityNote,
    series: Option<reelgene_core::resolver::Items>,
) -> Option<String> {
    let size = note.size.map(|b| reelgene_app::format::bytes(b as f64));
    (t.quality_note)(note.height, size.as_deref(), series)
}

/// What a click asks for; collected while drawing and carried out after, so
/// drawing only ever reads the state.
pub(crate) enum Action {
    Engine(Command),
    Read(Url),
    Grab(usize),
    GrabAll,
    Dismiss(usize),
    DismissAll,
    Reveal(PathBuf),
    Open(Dialog),
    Close,
    /// Queue what the open window chose, one job a quality, and close it:
    /// one action for all of them, as each close opens the next window waiting.
    Add(Vec<NewJob>),
    /// Open a page no video was found on in the browser, and wait for it.
    OpenInBrowser(usize),
    DismissPage(usize),
    /// Ask for a finished file's new name.
    OpenRename(EpisodeId, PathBuf),
    /// Rename it as the open window says.
    Rename,
    /// Added from the pasted playlist's window, which remembers its name.
    AddPasted(Box<NewJob>, paste::Last),
    /// Count pasted videos' episodes on from the folder's newest, or from
    /// the last one added.
    PasteCount(bool),
    /// The settings, and whether ffmpeg and yt-dlp go along to a new tools
    /// folder.
    SaveSettings(Box<Settings>, bool),
    /// Open the system's folder or file dialog for a field.
    Browse(dialogs::Field),
    Report,
    /// The tutorial, in the browser.
    Tutorial,
    /// The folder ffmpeg and yt-dlp go in, made if missing, in the file manager.
    OpenTools,
    /// Look for ffmpeg again, accepting a changed one in the tools folder.
    RecheckFfmpeg,
    FetchFfmpeg,
    /// The settings window, on this page.
    OpenSettings(dialogs::Tab),
    YtDlp(desktop::YtTask),
    RemoveCookies,
    /// Set the browser extension up (`true`) or undo it.
    Browser(bool),
    /// The extension's folder in the file manager, to load it in the browser.
    OpenExtension,
    /// The clipboard's text into the link field (`read`: and read the
    /// links in it at once, as the paste button does).
    Paste {
        read: bool,
    },
    ClearInput,
    /// The window for a playlist's text, with this text or the clipboard's.
    OpenPasted(Option<String>),
    /// The clipboard's playlist into that window.
    PasteInto,
    CheckPasted,
    /// The copied playlist the detected links mention: open it, or forget it.
    OpenCopied,
    DismissCopied,
}

pub struct Gui {
    desktop: Arc<Desktop>,
    tray: Option<Rc<Tray>>,
    events: broadcast::Receiver<Event>,
    pub(crate) model: Model,
    pub(crate) t: &'static Text,
    pub(crate) settings: Settings,
    settings_path: Option<PathBuf>,
    pub(crate) input: String,
    pub(crate) grabbed: Vec<Grabbed>,
    /// The clipboard took a playlist's text, said among the detected links.
    pub(crate) copied_playlist: bool,
    /// Pages with no video found, to open in the browser.
    pub(crate) pages: Vec<PageWait>,
    /// The browser, replaced in tests.
    pub(crate) open_url: fn(&str),
    /// The name of the video last added from a pasted playlist.
    pub(crate) last_paste: Option<paste::Last>,
    pub(crate) dialog: Option<Dialog>,
    /// Multi-episode discoveries waiting for the picker to be free.
    waiting: VecDeque<desktop::Waiting>,
    pub(crate) toasts: Vec<Toast>,
    ctx: egui::Context,
    default_animation_time: f32,
    pub(crate) animate: bool,
    quitting: bool,
    pub(crate) restart_note: bool,
    /// Where pasting reads from: the system clipboard; tests set their own.
    pub(crate) read_clipboard: fn() -> Result<String, String>,
}

impl Gui {
    pub(crate) fn new(ctx: &egui::Context, desktop: Arc<Desktop>, tray: Option<Rc<Tray>>) -> Self {
        theme::install(ctx);
        let settings = desktop.settings();
        ctx.set_theme(theme::preference(&settings.theme));
        let t = text::pick(settings.language.as_deref());
        let events = desktop.engine.subscribe();
        let mut model = Model {
            running: desktop.running(),
            held: desktop.held(),
            ..Model::default()
        };
        if let Ok(jobs) = desktop.rt.block_on(desktop.engine.snapshot()) {
            model.load(jobs, ctx.input(|i| i.time));
        }
        let stash = desktop.attach(ctx);
        let mut gui = Self {
            settings_path: desktop
                .save_settings
                .then(|| desktop.places.settings_file()),
            desktop,
            tray,
            events,
            model,
            t,
            settings,
            input: String::new(),
            grabbed: stash.grabbed,
            copied_playlist: stash.playlist,
            pages: stash.pages,
            open_url: reelgene_app::platform::open_url,
            last_paste: None,
            dialog: None,
            waiting: stash.waiting,
            toasts: Vec::new(),
            ctx: ctx.clone(),
            default_animation_time: ctx.global_style().animation_time,
            animate: true,
            quitting: false,
            restart_note: false,
            read_clipboard: crate::clipboard::read_text,
        };
        gui.apply_motion();
        for w in stash.warnings {
            gui.toast_failure(&w);
        }
        gui.next_pick();
        gui
    }

    /// One frame: take in what happened, then draw. Tests drive this.
    #[cfg(test)]
    pub fn frame(&mut self, ui: &mut egui::Ui) {
        self.tick(&ui.ctx().clone());
        view::draw(self, ui);
    }

    pub(crate) fn reading(&self) -> usize {
        self.desktop.reading()
    }

    /// The ffmpeg found, used or not: version and path.
    pub(crate) fn desktop_ffmpeg(&self) -> Option<(String, PathBuf)> {
        self.desktop
            .ffmpeg()
            .map(|f| (f.version().to_owned(), f.path().to_path_buf()))
    }

    /// The tools folder in use, from the settings saved (not the form).
    pub(crate) fn tools_dir(&self) -> PathBuf {
        reelgene_app::app::tools_dirs(&self.settings, &self.desktop.places).dir
    }

    /// "ffmpeg 7.1" when MP4s are made, else `None`.
    pub(crate) fn ffmpeg(&self) -> Option<String> {
        self.desktop
            .ffmpeg()
            .filter(|_| self.settings.convert_mp4)
            .map(|f| format!("ffmpeg {}", f.version()))
    }

    fn tick(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        let running = self.model.running;
        loop {
            match self.events.try_recv() {
                Ok(event) => {
                    if let Some(effect) = self.model.apply(event, now) {
                        self.effect(effect, now);
                    }
                }
                Err(TryRecvError::Lagged(_)) => self.effect(Effect::Resync, now),
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            }
        }
        if self.model.running != running
            && let Some(tray) = &self.tray
        {
            tray.set_running(self.model.running);
        }
        for msg in self.desktop.messages() {
            self.message(msg);
        }
        for cmd in self.desktop.tray_commands() {
            self.tray_command(cmd, ctx);
        }
        let closing = ctx.input(|i| i.viewport().close_requested());
        if closing && !self.quitting && self.tray.is_some() && self.settings.close_to_tray {
            if can_hide() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            } else {
                // Let it close: the tray opens a new one (see `run`).
                self.desktop.closed_to_tray.store(true, Ordering::Relaxed);
            }
        }
        self.toasts.retain(|t| t.until > now);
        if let Some(next) = self.toasts.iter().map(|t| t.until).reduce(f64::min) {
            ctx.request_repaint_after(Duration::from_secs_f64((next - now).max(0.05)));
        }
    }

    fn effect(&mut self, effect: Effect, now: f64) {
        match effect {
            Effect::BatchDone { done, failed } => {
                if done + failed > 0 {
                    self.toast((self.t.batch_done)(done, failed), failed > 0);
                }
            }
            Effect::Say(notice) => self.toast_for(self.t.notice(&notice), true, LONG_TOAST_SECS),
            Effect::NotSaved => self.toast_for(self.t.not_saved.to_owned(), true, LONG_TOAST_SECS),
            Effect::Resync => {
                let engine = &self.desktop.engine;
                if let Ok(jobs) = self.desktop.rt.block_on(engine.snapshot()) {
                    self.model.load(jobs, now);
                }
                if let Ok(switches) = self.desktop.rt.block_on(engine.switches()) {
                    self.model.running = switches.running;
                    self.model.held = switches.held;
                }
            }
        }
    }

    fn message(&mut self, msg: Msg) {
        match msg {
            Msg::ToPick(found) => {
                self.grabbed.retain(|g| g.link.url != found.url);
                self.waiting.push_back(desktop::Waiting::Pick(found));
            }
            Msg::NotRead { url, error } => {
                self.grabbed.retain(|g| g.link.url != url);
                let detail = format!("{}: {error}", net::redact(&url));
                self.toast_failure(&Failure::new(error.kind, detail));
            }
            Msg::ToName(link) => {
                self.grabbed.retain(|g| g.link.url != link.url);
                self.waiting.push_back(desktop::Waiting::Name(link));
            }
            Msg::Added { url, result } => {
                self.grabbed.retain(|g| g.link.url != url);
                match result {
                    Ok((title, note)) => {
                        let text = match note_text(self.t, note, None) {
                            Some(told) => (self.t.added_told)(&title, &told),
                            None => (self.t.added)(&title),
                        };
                        self.toast(text, false);
                    }
                    Err(e) => self.toast_failure(&e),
                }
            }
            Msg::NoVideo { url, error } => {
                self.grabbed.retain(|g| g.link.url != url);
                // Whether the extension is set up, to say so on the row.
                self.desktop.refresh_browser();
                match self.pages.iter_mut().find(|p| p.url == url) {
                    Some(page) => page.error = error,
                    None => self.pages.push(PageWait {
                        url,
                        error,
                        opened: false,
                    }),
                }
            }
            Msg::Offered { page, title, found } => self.offered(&page, title, found),
            Msg::Links(links) => {
                for link in links {
                    let known = self.model.has_source(&net::redact(&link.url))
                        || self.grabbed.iter().any(|g| g.link.url == link.url);
                    if !known {
                        self.grabbed.push(Grabbed {
                            link,
                            busy: false,
                            from_browser: None,
                        });
                    }
                }
            }
            Msg::Ffmpeg(found) | Msg::FfmpegFetched(found) => match found {
                Ok(v) => self.toast((self.t.ffmpeg_ready)(&v), false),
                Err(why) if why.detail.is_empty() => {
                    let dir = self.tools_dir();
                    self.toast(
                        (self.t.ffmpeg_still_missing)(&dir.display().to_string()),
                        true,
                    );
                }
                Err(why) => self.toast_failure(&why),
            },
            Msg::YtDlp(task, result) => match result {
                Ok(date) => {
                    let done = match task {
                        desktop::YtTask::Fetching | desktop::YtTask::Importing => self.t.yt_fetched,
                        desktop::YtTask::Checking => self.t.yt_checked,
                    };
                    self.toast(done(&date), false);
                }
                Err(e) => self.toast_failure(&e),
            },
            Msg::ToolsMoved(result) => match result {
                Ok(to) => self.toast((self.t.tools_moved)(&to), false),
                Err(e) => self.toast_failure(&e),
            },
            Msg::Cookies(result) => match result {
                Ok(imported) => {
                    let t = self.t;
                    let done = if imported {
                        t.cookies_imported
                    } else {
                        t.cookies_removed
                    };
                    self.toast(done.to_owned(), false);
                }
                Err(e) => self.toast_failure(&e),
            },
            Msg::BrowserOthers(others) => {
                for (name, path) in others {
                    let text = (self.t.browser_other_start)(name, &path.display().to_string());
                    // Long enough to read: it explains an error the
                    // browser shows without a reason.
                    self.toast_for(text, true, 20.0);
                }
            }
            Msg::BrowserMoved(dir) => {
                let text = (self.t.browser_moved)(&dir.display().to_string());
                self.toast_for(text, true, 30.0);
            }
            Msg::Browser(result) => match result {
                Ok(Some(names)) => self.toast((self.t.browser_done)(&names), false),
                Ok(None) => self.toast(self.t.browser_removed.to_owned(), false),
                Err(e) => self.toast_failure(&e),
            },
            Msg::Picked(dialogs::Field::Cookies, path) => self.desktop.cookies(Some(&path)),
            Msg::Picked(dialogs::Field::FfmpegFile, path) => self.desktop.fetch_ffmpeg(Some(path)),
            // A build's zip picked as the program: what Import is for.
            Msg::Picked(dialogs::Field::Ffmpeg, path)
                if reelgene_core::tools::is_archive(&path) =>
            {
                self.desktop.fetch_ffmpeg(Some(path));
            }
            Msg::Picked(dialogs::Field::YtDlpFile, path) => self.desktop.yt_dlp_import(path),
            Msg::Picked(dialogs::Field::Playlist, path) => {
                if let Some(Dialog::Paste(form)) = &mut self.dialog {
                    match read_playlist_file(&path) {
                        Ok(text) => {
                            form.set_text(self.t, text);
                            self.check_when_ready();
                        }
                        Err(e) => self.toast_failure(&e),
                    }
                }
            }
            Msg::PlaylistCopied => self.copied_playlist = true,
            Msg::Renamed(ep, result) => {
                let open = matches!(&mut self.dialog, Some(Dialog::Rename(f)) if f.ep == ep);
                match result {
                    Ok(path) => {
                        if open {
                            self.act(Action::Close);
                        }
                        let name = path.file_name().unwrap_or_default().to_string_lossy();
                        self.toast((self.t.renamed)(&name), false);
                    }
                    Err(e) => match &mut self.dialog {
                        Some(Dialog::Rename(form)) if open => {
                            form.busy = false;
                            form.error = Some(e);
                        }
                        _ => self.toast_failure(&e),
                    },
                }
            }
            Msg::Checked(run, result) => {
                if let Some(Dialog::Paste(form)) = &mut self.dialog
                    && form.run == run
                {
                    form.check = match result {
                        Ok(c) => paste::Check::Passed(c),
                        Err(f) => paste::Check::Failed(f),
                    };
                }
            }
            Msg::Picked(field, path) => match (&mut self.dialog, field) {
                (Some(Dialog::Pick(pick)), dialogs::Field::PickFolder) => pick.set_folder(&path),
                (Some(Dialog::Settings(form)), field) => form.set(field, &path),
                _ => {}
            },
        }
        self.next_pick();
    }

    fn tray_command(&mut self, cmd: TrayCmd, ctx: &egui::Context) {
        match cmd {
            TrayCmd::Show => show(ctx),
            TrayCmd::Start => self.desktop.engine.send(Command::Start),
            TrayCmd::Stop => self.desktop.engine.send(Command::Stop),
            TrayCmd::Quit => {
                self.quitting = true;
                show(ctx);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    /// Open the episode picker for the next series waiting, or the naming
    /// window for the next video the extension sent, if the window is free.
    fn next_pick(&mut self) {
        if self.dialog.is_some() {
            return;
        }
        self.dialog = match self.waiting.pop_front() {
            Some(desktop::Waiting::Pick(found)) => {
                let pick = dialogs::Pick::new(*found, &self.settings, self.download_dir());
                Some(Dialog::Pick(Box::new(pick)))
            }
            Some(desktop::Waiting::Name(link)) => {
                // Opened now, not when it came: one added meanwhile is the
                // episode this one counts on from.
                let form = paste::PasteForm::for_link(
                    self.t,
                    *link,
                    self.last_paste.as_ref(),
                    &self.settings,
                );
                Some(Dialog::Paste(Box::new(form)))
            }
            None => None,
        };
    }

    pub(crate) fn act(&mut self, action: Action) {
        match action {
            Action::Engine(cmd) => self.desktop.engine.send(cmd),
            Action::Read(url) => self.desktop.read(url),
            Action::Grab(i) => {
                if let Some(g) = self.grabbed.get_mut(i).filter(|g| !g.busy) {
                    g.busy = true;
                    match &g.from_browser {
                        // With the page's name and the headers its CDN wants.
                        Some(b) => self.desktop.read_as(reelgene_app::handoff::Link {
                            url: g.link.url.clone(),
                            title: b.title.clone(),
                            headers: b.headers.clone(),
                        }),
                        None => self.desktop.read(g.link.url.clone()),
                    }
                }
            }
            Action::OpenInBrowser(i) => {
                if let Some(page) = self.pages.get_mut(i) {
                    match self.desktop.await_page(&page.url) {
                        Ok(marked) => {
                            page.opened = true;
                            (self.open_url)(marked.as_str());
                        }
                        Err(e) => self.toast_failure(&e.into()),
                    }
                }
            }
            Action::DismissPage(i) => {
                if i < self.pages.len() {
                    self.pages.remove(i);
                }
            }
            Action::GrabAll => {
                for i in 0..self.grabbed.len() {
                    // Not what the browser's finds set aside as adverts.
                    let aside = self.grabbed[i]
                        .from_browser
                        .as_ref()
                        .is_some_and(|b| b.aside);
                    if !aside {
                        self.act(Action::Grab(i));
                    }
                }
            }
            Action::Dismiss(i) => {
                if i < self.grabbed.len() {
                    self.grabbed.remove(i);
                }
            }
            Action::DismissAll => {
                self.grabbed.retain(|g| g.busy);
                self.pages.clear();
                self.copied_playlist = false;
            }
            Action::Reveal(path) => reelgene_app::platform::reveal(&path),
            Action::Open(dialog) => {
                if matches!(dialog, Dialog::Settings(_)) {
                    // Imported or removed from the command line meanwhile.
                    self.desktop.refresh_cookies();
                    self.desktop.refresh_browser();
                }
                self.dialog = Some(dialog);
            }
            Action::Close => {
                // Added or cancelled: what was kept while reelgene was closed
                // waits no more.
                let kept = match &self.dialog {
                    Some(Dialog::Paste(form)) => form.kept(),
                    Some(Dialog::Pick(pick)) => pick.kept(),
                    _ => None,
                };
                if let Some(file) = kept {
                    reelgene_app::to_name::done(file);
                }
                self.dialog = None;
                self.next_pick();
            }
            Action::Add(jobs) => {
                for job in jobs {
                    self.desktop.add(job);
                }
                self.act(Action::Close);
            }
            Action::OpenRename(ep, output) => {
                let form = dialogs::Rename::new(ep, &output);
                self.act(Action::Open(Dialog::Rename(Box::new(form))));
            }
            Action::Rename => {
                if let Some(Dialog::Rename(form)) = &mut self.dialog
                    && form.usable()
                {
                    form.busy = true;
                    form.error = None;
                    self.desktop.rename(form.ep, form.name.trim().to_owned());
                }
            }
            Action::AddPasted(job, last) => {
                self.last_paste = Some(last);
                self.act(Action::Add(vec![*job]));
            }
            Action::PasteCount(from_folder) => {
                let mut new = self.settings.clone();
                new.paste_episodes = if from_folder {
                    reelgene_app::settings::EPISODES_FROM_FOLDER
                } else {
                    reelgene_app::settings::EPISODES_FROM_PREVIOUS
                }
                .to_owned();
                self.save_settings(new, false);
            }
            Action::SaveSettings(new, carry) => {
                self.save_settings(*new, carry);
                self.act(Action::Close);
            }
            Action::Browse(field) => self.browse(field),
            Action::Report => self.report(),
            Action::Tutorial => self.tutorial(),
            Action::OpenTools => {
                let dir = self.tools_dir();
                if let Err(e) = std::fs::create_dir_all(&dir) {
                    self.toast(format!("{}: {e}", dir.display()), true);
                }
                reelgene_app::platform::reveal(&dir);
            }
            Action::RecheckFfmpeg => self.desktop.recheck_ffmpeg(true),
            Action::FetchFfmpeg => self.desktop.fetch_ffmpeg(None),
            Action::OpenSettings(tab) => {
                let mut form = self.settings_form();
                form.tab = tab;
                self.desktop.refresh_cookies();
                self.desktop.refresh_browser();
                self.dialog = Some(Dialog::Settings(Box::new(form)));
            }
            Action::YtDlp(task) => self.desktop.yt_dlp_task(task),
            Action::RemoveCookies => self.desktop.cookies(None),
            Action::Browser(install) => self.desktop.browser(install),
            Action::OpenExtension => {
                let dir = self
                    .desktop
                    .places
                    .data_dir
                    .join(reelgene_app::browser::EXTENSION_DIR);
                reelgene_app::platform::reveal(&dir);
            }
            Action::Paste { read } => self.paste(read),
            Action::ClearInput => self.input.clear(),
            Action::OpenPasted(text) => {
                let text = text.or_else(|| self.clipboard_playlist());
                let form = paste::PasteForm::new(self.t, text, self.last_paste.as_ref());
                self.act(Action::Open(Dialog::Paste(Box::new(form))));
                self.check_when_ready();
            }
            Action::PasteInto => match (self.clipboard_playlist(), &mut self.dialog) {
                (Some(text), Some(Dialog::Paste(form))) => {
                    form.set_text(self.t, text);
                    self.check_when_ready();
                }
                (None, _) => self.toast(self.t.paste_not_playlist.to_owned(), true),
                _ => {}
            },
            Action::CheckPasted => {
                if let Some(Dialog::Paste(form)) = &mut self.dialog
                    && let Some(headers) = form.headers()
                {
                    form.run += 1;
                    form.check = paste::Check::Running;
                    let text = form.text().to_owned();
                    self.desktop.check_pasted(form.run, text, headers);
                }
            }
            Action::OpenCopied => {
                self.copied_playlist = false;
                match self.clipboard_playlist() {
                    Some(text) => self.act(Action::OpenPasted(Some(text))),
                    None => self.toast(self.t.playlist_gone.to_owned(), true),
                }
            }
            Action::DismissCopied => self.copied_playlist = false,
        }
    }

    /// The extension's finds for a page: listed with the detected links,
    /// the video first, adverts and other versions after it. Never queued
    /// by themselves: a page could have read its own token and sent these.
    /// A tab offers again as it finds more; what is listed already stays.
    fn offered(&mut self, page: &Url, title: Option<String>, found: Vec<desktop::Found>) {
        self.pages.retain(|p| p.url != *page);
        let mut new = 0;
        for f in found {
            if let Some(g) = self.grabbed.iter_mut().find(|g| g.link.url == f.link.url) {
                if let Some(b) = &mut g.from_browser {
                    (b.secs, b.live, b.aside) = (f.secs, f.live, f.aside);
                }
                continue;
            }
            new += 1;
            let url = f.link.url;
            self.grabbed.push(Grabbed {
                link: Link {
                    kind: detect::classify(&url),
                    private: net::is_private(&url),
                    url,
                },
                busy: false,
                from_browser: Some(FromBrowser {
                    title: f.link.title.or_else(|| title.clone()),
                    headers: f.link.headers,
                    secs: f.secs,
                    live: f.live,
                    aside: f.aside,
                }),
            });
        }
        // The video ahead of what was set aside; otherwise as found.
        self.grabbed
            .sort_by_key(|g| g.from_browser.as_ref().is_some_and(|b| b.aside));
        if new > 0 {
            self.toast((self.t.browser_found)(new), false);
        }
    }

    /// A pasted playlist is checked as soon as it is read, unasked: its
    /// links expire, and the check is what says whether it can be added.
    fn check_when_ready(&mut self) {
        if let Some(Dialog::Paste(form)) = &self.dialog
            && form.ready_to_check()
        {
            self.act(Action::CheckPasted);
        }
    }

    /// The system dialog blocks its thread until it closes: neither the
    /// window's thread nor the runtime's, so a separate one.
    fn browse(&self, field: dialogs::Field) {
        let start = self.download_dir();
        let desktop = Arc::clone(&self.desktop);
        std::thread::spawn(move || {
            let dialog = rfd::FileDialog::new().set_directory(&start);
            let picked = match field {
                dialogs::Field::Ffmpeg
                | dialogs::Field::YtDlp
                | dialogs::Field::YtDlpKey
                | dialogs::Field::Cookies
                | dialogs::Field::FfmpegFile
                | dialogs::Field::YtDlpFile => dialog.pick_file(),
                dialogs::Field::Playlist => dialog
                    .add_filter("M3U8", &["m3u8", "m3u", "txt"])
                    .add_filter("*", &["*"])
                    .pick_file(),
                dialogs::Field::PickFolder | dialogs::Field::Folder | dialogs::Field::Tools => {
                    dialog.pick_folder()
                }
            };
            if let Some(path) = picked {
                let _ = desktop.tx.send(Msg::Picked(field, path));
                desktop.wake();
            }
        });
    }

    /// Write a problem report into the download folder and show it.
    fn report(&mut self) {
        let d = &self.desktop;
        let jobs = d.rt.block_on(d.engine.snapshot()).unwrap_or_default();
        let text =
            reelgene_app::report::build(&d.places, &self.settings, self.ffmpeg().as_deref(), &jobs);
        match reelgene_app::report::write(&self.download_dir(), &text) {
            Ok(path) => {
                reelgene_app::platform::reveal(&path);
                let msg = (self.t.report_saved)(&path.display().to_string());
                self.toast(msg, false);
            }
            Err(e) => self.toast(e.to_string(), true),
        }
    }

    /// Said with where the page is, for a system where no browser comes up.
    fn tutorial(&mut self) {
        match crate::tutorial::write(&self.desktop.places.data_dir, &self.download_dir()) {
            Ok(page) => {
                let page = page.display().to_string();
                (self.open_url)(&page);
                self.toast((self.t.tutorial_opened)(&page), false);
            }
            Err(e) => self.toast(e.to_string(), true),
        }
    }

    pub(crate) fn download_dir(&self) -> PathBuf {
        desktop::download_dir(&self.settings, &self.desktop.places)
    }

    /// Paste what the clipboard holds: with `read`, links in it are read at
    /// once and anything else lands in the field to look at; without, it is
    /// added to what the field holds.
    fn paste(&mut self, read: bool) {
        let text = match (self.read_clipboard)() {
            Ok(text) if !text.trim().is_empty() => text,
            Ok(_) => return self.toast(self.t.clipboard_empty.to_owned(), true),
            Err(e) => return self.toast(e, true),
        };
        // A playlist's text, not links: its own window, not each piece.
        if reelgene_core::resolver::pasted::looks_like_playlist(&text) {
            return self.act(Action::OpenPasted(Some(text)));
        }
        if !read {
            self.input.push_str(text.trim());
            return;
        }
        let links = detect::find_links(&text);
        if links.is_empty() {
            self.input = text.trim().to_owned();
            self.toast(format!("{}?", self.input), true);
            return;
        }
        // Pasted by the user: local-network links are theirs to read.
        for link in links {
            self.act(Action::Read(link.url));
        }
    }

    /// The clipboard's text, if it is a playlist.
    fn clipboard_playlist(&self) -> Option<String> {
        (self.read_clipboard)()
            .ok()
            .filter(|text| reelgene_core::resolver::pasted::looks_like_playlist(text))
    }

    /// The settings window's form for the settings in use.
    pub(crate) fn settings_form(&self) -> dialogs::SettingsForm {
        let places = &self.desktop.places;
        dialogs::SettingsForm::new(&self.settings, &places.downloads, &places.tools_dir())
    }

    /// `carry`: take ffmpeg and yt-dlp along if the tools folder changed.
    fn save_settings(&mut self, mut new: Settings, carry: bool) {
        let places = &self.desktop.places;
        let (from, to) = (
            reelgene_app::app::tools_dirs(&self.settings, places).dir,
            reelgene_app::app::tools_dirs(&new, places).dir,
        );
        let carry = carry && from != to;
        if carry {
            // Where they will be once moved; the move itself runs off the
            // window's thread and looks for them again when done.
            new.ffmpeg = reelgene_app::app::moved_path(&new.ffmpeg, &from, &to);
            new.yt_dlp = reelgene_app::app::moved_path(&new.yt_dlp, &from, &to);
        }
        let old = std::mem::replace(&mut self.settings, new);
        if let Some(path) = self.settings_path.clone()
            && let Err(e) = self.settings.save(&path)
        {
            self.toast(format!("{}: {e}", path.display()), true);
        }
        self.desktop.configure(&self.settings);
        let s = &self.settings;
        if s.pace != old.pace {
            self.desktop.engine.send(Command::SetPace(s.pace));
        }
        if s.ffmpeg != old.ffmpeg
            || s.convert_mp4 != old.convert_mp4
            || s.tools_dir != old.tools_dir
        {
            self.desktop.recheck_ffmpeg(false);
        }
        if s.yt_dlp != old.yt_dlp || s.tools_dir != old.tools_dir {
            self.desktop.refresh_yt_dlp();
        }
        if s.speed_limit != old.speed_limit {
            self.desktop
                .engine
                .set_speed_limit(s.speed_limit.saturating_mul(1000));
        }
        if s.episodes != old.episodes {
            self.desktop
                .engine
                .send(Command::SetConcurrency(s.episodes));
        }
        self.restart_note |= s.segments != old.segments
            || s.per_host != old.per_host
            || s.user_agent != old.user_agent
            || s.proxy != old.proxy
            || (self.tray.is_some() && s.language != old.language);
        self.t = text::pick(s.language.as_deref());
        self.ctx.set_theme(theme::preference(&s.theme));
        self.apply_motion();
        if carry {
            self.desktop.move_tools(from, to);
        }
    }

    fn apply_motion(&mut self) {
        self.animate = self
            .settings
            .animations
            .unwrap_or(!self.desktop.reduced_motion);
        let time = if self.animate {
            self.default_animation_time
        } else {
            0.0
        };
        self.ctx.all_styles_mut(|s| s.animation_time = time);
    }

    pub(crate) fn toast(&mut self, text: String, error: bool) {
        self.toast_for(text, error, TOAST_SECS);
    }

    /// What went wrong and what to do: longer to read than "done".
    pub(crate) fn toast_failure(&mut self, failure: &Failure) {
        self.toast_for(self.t.failure_full(failure), true, LONG_TOAST_SECS);
    }

    pub(crate) fn toast_for(&mut self, text: String, error: bool, secs: f64) {
        let now = self.ctx.input(|i| i.time);
        self.toasts.push(Toast {
            text,
            error,
            until: now + secs,
        });
        self.ctx.request_repaint();
    }
}

/// A saved playlist, no bigger than one can be.
fn read_playlist_file(path: &Path) -> Result<String, Failure> {
    use reelgene_core::resolver::pasted::MAX_BYTES;
    let failed = |e: std::io::Error| Failure::file(path, &e);
    let size = std::fs::metadata(path).map_err(failed)?.len();
    if size > MAX_BYTES as u64 {
        let detail = format!(
            "{}: over {} MB, more than any playlist",
            path.display(),
            MAX_BYTES >> 20
        );
        return Err(Failure::new(FailureKind::Playlist, detail));
    }
    std::fs::read_to_string(path).map_err(failed)
}

/// The next window carries on with whatever this one had not finished.
impl Drop for Gui {
    fn drop(&mut self) {
        let mut waiting = std::mem::take(&mut self.waiting);
        match self.dialog.take() {
            Some(Dialog::Pick(pick)) => waiting.push_front(pick.into_waiting()),
            Some(Dialog::Paste(form)) => {
                if let Some(link) = form.into_link() {
                    waiting.push_front(desktop::Waiting::Name(link));
                }
            }
            _ => {}
        }
        self.desktop.detach(Stash {
            grabbed: std::mem::take(&mut self.grabbed),
            pages: std::mem::take(&mut self.pages),
            playlist: self.copied_playlist,
            waiting,
            warnings: Vec::new(),
        });
    }
}

impl eframe::App for Gui {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.tick(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        view::draw(self, ui);
    }

    /// Only the window's size and place are remembered, not egui's UI state:
    /// stale UI state survives updates and hides layout changes.
    fn persist_egui_memory(&self) -> bool {
        false
    }
}

/// Whether a window can be hidden and shown again. Wayland has no way to:
/// there the window closes and a new one opens from the tray.
fn can_hide() -> bool {
    !(cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some())
}

fn show(ctx: &egui::Context) {
    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
}

/// Open the window and run until it is closed for good.
pub fn run(rt: tokio::runtime::Runtime) -> ExitCode {
    let app = match rt.block_on(App::open()) {
        Ok(app) => app,
        Err(OpenError::Running(data_dir)) => return bring_forward(&rt, &data_dir),
        Err(OpenError::Other(e)) => return error_window(&e, None),
    };
    let (engine, damaged) = match rt.block_on(app.engine(app.settings.autostart)) {
        Ok(started) => started,
        Err(e) => return error_window(&e, app.settings.language.as_deref()),
    };
    let desktop = Desktop::start(
        rt.handle().clone(),
        engine.clone(),
        app.settings.clone(),
        app.places.clone(),
        true,
        app.ffmpeg.clone(),
        app.ffmpeg_warning.clone(),
        app.yt_dlp.clone(),
        app.warnings.iter().cloned().chain(damaged).collect(),
        app.settings.autostart,
        true,
    );
    match handoff::endpoint(&app.places.data_dir) {
        Some(endpoint) => {
            if let Err(e) = handoff::serve(rt.handle(), &endpoint, desktop.handoff()) {
                log::warn!("a second reelgene cannot hand its links to this one: {e}");
            }
        }
        None => log::warn!("a second reelgene cannot hand its links to this one: path too long"),
    }
    // Once listening: a link kept after this read reaches the window through
    // the reelgene started for it, which asks this one to come forward.
    desktop.read_kept();
    // Created here, on the thread that runs the window: Windows delivers the
    // tray's clicks through that thread's message loop.
    let t = text::pick(app.settings.language.as_deref());
    let tray = Tray::spawn(
        rt.handle(),
        t,
        desktop.watch_running(),
        desktop.tray_sender(),
    )
    .map(Rc::new);
    let remember = app.places.data_dir.join("window.ron");
    let result = loop {
        desktop.closed_to_tray.store(false, Ordering::Relaxed);
        let (d, tray) = (Arc::clone(&desktop), tray.clone());
        let result = eframe::run_native(
            "reelgene",
            native_options([860.0, 600.0], Some(remember.clone())),
            Box::new(move |cc| Ok(Box::new(Gui::new(&cc.egui_ctx, d, tray)))),
        );
        if result.is_err() || !desktop.closed_to_tray.load(Ordering::Relaxed) {
            break result;
        }
        // No window now; the tray brings one back, or quits.
        if !desktop.wait_for_tray() {
            break result;
        }
    };
    // Workers flush what they have; the next start continues from there.
    rt.block_on(async {
        let _ = tokio::time::timeout(Duration::from_secs(10), engine.shutdown()).await;
    });
    drop(app);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Started again while running: bring the running window forward instead.
fn bring_forward(rt: &tokio::runtime::Runtime, data_dir: &Path) -> ExitCode {
    let running = OpenError::Running(data_dir.to_owned()).to_string();
    let failed = |why: &str| {
        let detail = match why {
            "" => running.clone(),
            _ => format!("{running}\n({why})"),
        };
        error_window(&Failure::new(FailureKind::Running, detail), None)
    };
    let Some(endpoint) = handoff::endpoint(data_dir) else {
        return failed("");
    };
    match rt.block_on(handoff::send(&endpoint, &Request::Show)) {
        Ok(Reply { ok: true, .. }) => ExitCode::SUCCESS,
        Ok(Reply { error, .. }) => failed(&error.unwrap_or_default()),
        Err(e) => failed(&e),
    }
}

/// `remember`: where the window's size and place are kept between runs.
fn native_options(size: [f32; 2], remember: Option<PathBuf>) -> eframe::NativeOptions {
    let icon = egui::IconData {
        rgba: crate::icon::rgba(64),
        width: 64,
        height: 64,
    };
    eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("reelgene {}", reelgene_app::VERSION))
            .with_app_id("reelgene")
            .with_inner_size(size)
            .with_min_inner_size([480.0, 320.0])
            .with_icon(Arc::new(icon)),
        persist_window: remember.is_some(),
        persistence_path: remember,
        ..Default::default()
    }
}

/// When the window cannot open properly (already running, unreadable data
/// folder), say why in a small window: a GUI program has no console to print to.
fn error_window(failure: &Failure, language: Option<&str>) -> ExitCode {
    eprintln!("error: {failure}");
    let t = text::pick(language);
    let message = t.failure_full(failure);
    let _ = eframe::run_native(
        "reelgene",
        native_options([420.0, 160.0], None),
        Box::new(move |_| Ok(Box::new(ErrorWindow { t, message }) as Box<dyn eframe::App>)),
    );
    ExitCode::FAILURE
}

struct ErrorWindow {
    t: &'static Text,
    message: String,
}

impl eframe::App for ErrorWindow {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default_margins().show(ui, |ui| {
            ui.heading(self.t.cannot_start);
            ui.label(&self.message);
            ui.add_space(8.0);
            if ui.button(self.t.ok).clicked() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
    }
}
