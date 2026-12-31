//! The window for a playlist's text: pasted from the browser's developer
//! tools or opened from a saved file, checked, and added as one video.

use super::dialogs::Field;
use super::text::Text;
use super::widgets::{self, Icon, Kind};
use super::{Action, theme};
use eframe::egui::{self, RichText};
use reelgene_app::places::Places;
use reelgene_app::settings::Settings;
use reelgene_core::engine::{Discovery, QualityOption};
use reelgene_core::failure::Failure;
use reelgene_core::hls::Playlist;
use reelgene_core::paths::{NameVars, render_template};
use reelgene_core::resolver::page_episode;
use reelgene_core::resolver::pasted::{self, Checked, Failed};
use reelgene_core::store::NewJob;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use url::Url;

/// What a download can end as: the files that count as episodes there.
const MEDIA: &[&str] = &[
    "mp4", "m4v", "mkv", "webm", "mov", "ts", "m4a", "mp3", "flv", "avi",
];
/// Files read from a download folder at most: enough for any series.
const MAX_LISTED: usize = 20_000;
/// Missing episodes named at most.
const MAX_MISSING: usize = 8;

pub(crate) enum Check {
    Idle,
    Running,
    Passed(Checked),
    Failed(Failed),
}

/// What the last video added from this window was called: the next one is
/// most often the same series' next episode.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Last {
    pub(crate) title: String,
    pub(crate) episode: String,
}

/// A video the browser extension sent with Download, read already: the
/// window names it as it names a pasted playlist, from the page's title.
#[derive(Clone)]
pub(crate) struct ToName {
    pub(crate) url: Url,
    /// The tab's title, as the page names its video.
    pub(crate) page_title: Option<String>,
    /// One episode, its headers given.
    pub(crate) found: Discovery,
    /// Best first; empty when there is nothing to choose.
    pub(crate) qualities: Vec<QualityOption>,
    /// The file it waited in while reelgene was closed (`to_name`), removed
    /// when this window closes.
    pub(crate) kept: Option<std::path::PathBuf>,
}

pub(crate) struct PasteForm {
    /// Never shown whole: a long video's playlist runs to hundreds of KB.
    text: String,
    /// Instead of a text: the video the extension sent, and which of its
    /// qualities is chosen.
    link: Option<(Box<ToName>, usize)>,
    /// What reading it found, or why it cannot be used.
    read: Result<String, String>,
    /// The series' or the video's name; left empty, the folder's.
    pub(crate) title: String,
    /// The playlist's folder name, the name when none is typed.
    auto_title: String,
    /// Optional: `3` names the file `Title-03`.
    pub(crate) episode: String,
    /// The episode was filled in here, not typed: it moves with the title.
    episode_auto: bool,
    /// The file's name as shown. Made of title and episode until typed
    /// over (`own_name`); then it stays as typed until set back.
    file_name: String,
    own_name: bool,
    /// With the name taken: replace that file rather than keep both. Asked
    /// each time, never remembered.
    replace: bool,
    pub(crate) referer: String,
    pub(crate) check: Check,
    /// Bumped with every new text and every check, so that a late answer
    /// about an earlier one is dropped.
    pub(crate) run: u64,
    /// The video added before from this window, to count on from.
    last: Option<Last>,
    /// The folder the video goes to and its media files' names, lowercased
    /// and without extensions; read once per folder.
    listed: Option<(PathBuf, Vec<String>)>,
    /// The same of what the queue is still to save there.
    queued: Vec<String>,
    /// Bumped when either changes.
    seen: u64,
    /// The title's episodes already there, and the title, the counting and
    /// the `seen` they were worked out for.
    found: Found,
    found_for: Option<(String, bool, u64)>,
}

/// One title's episode numbers in the folder and the queue, however they
/// are written there (`05` and `5` are both 5).
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Found(BTreeSet<u32>);

impl Found {
    /// The newest: `5`.
    fn latest(&self) -> Option<String> {
        self.0.last().map(u32::to_string)
    }

    /// The one after the newest: `5` → `6`.
    fn next(&self) -> Option<String> {
        self.0.last().map(|n| (n + 1).to_string())
    }

    /// Numbers below the newest that are not there: the first few.
    fn missing(&self) -> Vec<u32> {
        let Some(&newest) = self.0.last() else {
            return Vec::new();
        };
        (1..newest)
            .filter(|n| !self.0.contains(n))
            .take(MAX_MISSING)
            .collect()
    }

    fn has(&self, episode: &str) -> bool {
        number(episode.trim()).is_some_and(|n| self.0.contains(&n))
    }

    fn count(&self) -> usize {
        self.0.len()
    }
}

impl PasteForm {
    /// `last`: the video added before, whose title is kept and whose
    /// episode is counted on by one.
    pub(crate) fn new(t: &Text, text: Option<String>, last: Option<&Last>) -> Self {
        let mut form = Self {
            text: String::new(),
            link: None,
            read: Err(t.paste_none.to_owned()),
            title: last.map(|l| l.title.clone()).unwrap_or_default(),
            auto_title: String::new(),
            episode: last.map_or_else(|| FIRST.to_owned(), |l| next_episode(&l.episode)),
            episode_auto: true,
            file_name: String::new(),
            own_name: false,
            replace: false,
            referer: String::new(),
            check: Check::Idle,
            run: 0,
            last: last.cloned(),
            listed: None,
            queued: Vec::new(),
            seen: 0,
            found: Found::default(),
            found_for: None,
        };
        if let Some(text) = text {
            form.set_text(t, text);
        }
        form
    }

    /// The window for a video the extension sent. A page title that names
    /// its episode (`劇名 第5集`) gives the title and the episode, and so does
    /// a page reelgene read itself, which comes split already; one that
    /// goes on with the last video's title keeps that title and counts on;
    /// any other is the title as it stands, to be shortened by hand.
    pub(crate) fn for_link(
        t: &Text,
        link: ToName,
        last: Option<&Last>,
        settings: &Settings,
    ) -> Self {
        let mut form = Self::new(t, None, last);
        let found = &link.found.found;
        let given = link
            .page_title
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty());
        let page = given.unwrap_or(&found.title).to_owned();
        let named = match (given, found.episodes.as_slice()) {
            (None, [ep]) if !found.is_single() => Some((page.clone(), ep.index)),
            _ => page_episode(&page),
        };
        form.auto_title.clone_from(&page);
        form.title = match (named, last) {
            (Some((series, n)), _) => {
                form.episode = n.to_string();
                form.episode_auto = false;
                series
            }
            (None, Some(l)) if !l.title.is_empty() && contains_ignoring_case(&page, &l.title) => {
                l.title.clone()
            }
            _ => page,
        };
        let host = link.url.host_str().unwrap_or_default().to_owned();
        form.read = Ok((t.download_from)(&host));
        let chosen = reelgene_core::engine::choose(&link.qualities, settings.quality())
            .and_then(|q| link.qualities.iter().position(|o| o == q))
            .unwrap_or(0);
        form.link = Some((Box::new(link), chosen));
        form
    }

    /// Back to what it was opened with, when the window closes meanwhile.
    pub(crate) fn into_link(self) -> Option<Box<ToName>> {
        self.link.map(|(link, _)| link)
    }

    /// The file the video waited in while reelgene was closed, if it did.
    pub(crate) fn kept(&self) -> Option<&std::path::Path> {
        self.link
            .as_ref()
            .and_then(|(link, _)| link.kept.as_deref())
    }

    /// Opened for a video the extension sent, not for a playlist's text.
    pub(crate) fn is_link(&self) -> bool {
        self.link.is_some()
    }

    pub(crate) fn set_text(&mut self, t: &Text, text: String) {
        self.run += 1;
        self.check = Check::Idle;
        self.read = match pasted::read(&text) {
            Ok(read) => {
                self.auto_title = read.title;
                Ok(summary(t, &read.playlist))
            }
            Err(_) if !pasted::looks_like_playlist(&text) => Err(t.paste_not_playlist.to_owned()),
            Err(e) => Err(t.failure(&e.into()).to_owned()),
        };
        self.text = text;
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// The Referer and Origin of the page typed in; `None` when what was
    /// typed is not a web address.
    pub(crate) fn headers(&self) -> Option<Vec<(String, String)>> {
        let typed = self.referer.trim();
        if typed.is_empty() {
            return Some(Vec::new());
        }
        let page = Url::parse(typed)
            .ok()
            .filter(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())?;
        Some(vec![
            ("Referer".to_owned(), page.as_str().to_owned()),
            ("Origin".to_owned(), page.origin().ascii_serialization()),
        ])
    }

    fn usable(&self) -> bool {
        self.read.is_ok() && self.headers().is_some()
    }

    /// Whether to check it now, unasked: read, and not checked yet. A video
    /// the extension sent was found playing in the browser, and measured.
    pub(crate) fn ready_to_check(&self) -> bool {
        self.link.is_none() && self.usable() && matches!(self.check, Check::Idle)
    }

    /// The title typed, or else the playlist folder's name.
    fn title_or_auto(&self) -> &str {
        match self.title.trim() {
            "" => self.auto_title.as_str(),
            typed => typed,
        }
    }

    /// `Title-03`, `Title`, or the folder's name.
    fn made_name(&self) -> String {
        let title = self.title_or_auto();
        match episode_label(&self.episode) {
            Some(episode) => format!("{title}-{episode}"),
            None => title.to_owned(),
        }
    }

    /// The video's name: as typed in the file name, or else made of title
    /// and episode.
    pub(crate) fn name(&self) -> String {
        match self.file_name.trim() {
            typed if self.own_name && !typed.is_empty() => typed.to_owned(),
            _ => self.made_name(),
        }
    }

    /// Look again at what is there of the title, in the download folder
    /// (read once per folder) and in the queue (`queued`: the names of the
    /// single videos it is still to save there), and count the episode on
    /// unless one was typed.
    pub(crate) fn refresh(&mut self, settings: &Settings, places: &Places, queued: &[String]) {
        let relative = relative(settings, &self.name());
        let dir = super::desktop::download_dir(settings, places)
            .join(relative.parent().unwrap_or(Path::new("")));
        if self.listed.as_ref().is_none_or(|(d, _)| *d != dir) {
            let stems = media_stems(&dir);
            self.listed = Some((dir, stems));
            self.seen += 1;
        }
        let queued: Vec<String> = queued
            .iter()
            .map(|name| stem_key(&self::relative(settings, name)))
            .collect();
        if queued != self.queued {
            self.queued = queued;
            self.seen += 1;
        }
        let key = (
            self.title_or_auto().to_owned(),
            settings.episodes_from_folder(),
            self.seen,
        );
        if self.found_for.as_ref() == Some(&key) {
            return;
        }
        let listed = self.listed.iter().flat_map(|(_, stems)| stems);
        self.found = find(settings, &key.0, listed.chain(&self.queued));
        if self.episode_auto {
            self.episode = if key.1 {
                self.found.next()
            } else {
                self.last.as_ref().map(|l| next_episode(&l.episode))
            }
            .unwrap_or_else(|| FIRST.to_owned());
        }
        self.found_for = Some(key);
    }

    /// Whether a file or a queued video there has this name already.
    fn name_taken(&self, settings: &Settings) -> bool {
        let key = stem_key(&relative(settings, &self.name()));
        self.queued.contains(&key)
            || self
                .listed
                .as_ref()
                .is_some_and(|(_, stems)| stems.contains(&key))
    }

    /// What to start the next video's window with.
    pub(crate) fn last(&self) -> Last {
        Last {
            title: self.title.trim().to_owned(),
            episode: self.episode.trim().to_owned(),
        }
    }

    /// The job to add; `None` until there is something that can be.
    pub(crate) fn job(&self, settings: &Settings, places: &Places) -> Option<NewJob> {
        if !self.usable() {
            return None;
        }
        let mut job = match &self.link {
            Some((link, chosen)) => {
                let mut job =
                    super::desktop::job(settings, places, link.url.clone(), link.found.clone());
                if let Some(q) = link.qualities.get(*chosen) {
                    job.quality = q.quality;
                    job.note = q.note();
                }
                // One video, named here, whatever the page called its part:
                // saved as the single-video naming says, as the window shows.
                for ep in &mut job.episodes {
                    ep.title = self.name();
                }
                job.template = settings.template_for(true).to_owned();
                job
            }
            None => {
                let (source, mut d) = pasted::discovery(&self.text).ok()?;
                d.give_headers(&self.headers()?);
                super::desktop::job(settings, places, source, d)
            }
        };
        job.retitle(self.name());
        job.replace_existing = self.replace && self.name_taken(settings);
        Some(job)
    }
}

/// The quality the video is saved in: a choice when it comes in several,
/// the settings' pick first; told when it comes in one.
fn quality_row(t: &Text, qualities: &[QualityOption], chosen: &mut usize, ui: &mut egui::Ui) {
    let label = |q: &QualityOption| {
        super::note_text(t, q.note(), None).unwrap_or_else(|| format!("{}p", q.height))
    };
    match qualities {
        [] => {}
        [only] => {
            ui.label(t.download_quality);
            ui.label(label(only));
            ui.end_row();
        }
        many => {
            ui.label(t.download_quality);
            let shown = many.get(*chosen).map(label).unwrap_or_default();
            egui::ComboBox::from_id_salt("download-quality")
                .selected_text(shown)
                .show_ui(ui, |ui| {
                    for (i, q) in many.iter().enumerate() {
                        ui.selectable_value(chosen, i, label(q));
                    }
                })
                .response
                .on_hover_text(t.download_quality_help);
            ui.end_row();
        }
    }
}

/// Whether `text` has `part` in it, compared without case.
fn contains_ignoring_case(text: &str, part: &str) -> bool {
    text.to_lowercase().contains(&part.to_lowercase())
}

/// Where a single video named `name` is saved, within the download folder
/// and without its extension: the settings' single-video naming filled in.
fn relative(settings: &Settings, name: &str) -> PathBuf {
    render_template(
        &settings.single_template,
        &NameVars {
            series: name,
            title: name,
            index: 1,
            count: 1,
        },
    )
}

/// `path.ext`, a dot in the name or not (`Ep.1` → `Ep.1.mp4`).
fn with_ext(path: PathBuf, ext: &str) -> PathBuf {
    let mut path = path.into_os_string();
    path.push(".");
    path.push(ext);
    path.into()
}

/// A file name compared as Windows does: without regard to case.
fn stem_key(relative: &Path) -> String {
    relative
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// The media files in `dir`: their names, lowercased, without extensions.
fn media_stems(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .take(MAX_LISTED)
        .filter_map(|e| {
            let path = e.path();
            let ext = path.extension()?.to_string_lossy().to_lowercase();
            (MEDIA.contains(&ext.as_str()) && path.is_file())
                .then(|| path.file_stem().map(|s| s.to_string_lossy().to_lowercase()))
                .flatten()
        })
        .collect()
}

/// Which of `stems` (lowercased) are episodes of `title`: the naming filled
/// in with `title-` and digits, as many as written.
fn find<'a>(
    settings: &Settings,
    title: &str,
    stems: impl IntoIterator<Item = &'a String>,
) -> Found {
    const MARK: &str = "4815162342";
    let mut found = Found::default();
    if title.trim().is_empty() {
        return found;
    }
    let probe = stem_key(&relative(settings, &format!("{title}-{MARK}")));
    let Some(at) = probe.find(MARK) else {
        // Cut short to fit a path: there is no telling where digits go.
        return found;
    };
    let (prefix, suffix) = (&probe[..at], &probe[at + MARK.len()..]);
    for stem in stems {
        let Some(digits) = stem
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(suffix))
        else {
            continue;
        };
        if digits.len() <= 6
            && let Some(n) = number(digits)
        {
            found.0.insert(n);
        }
    }
    found
}

/// An episode as it goes in a name: a number as it is, with no leading
/// zeros (`03` → `3`, Roger's choice, 2026-12-05); anything else (`SP`) as
/// typed.
fn episode_label(typed: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return None;
    }
    Some(match number(typed) {
        Some(n) => n.to_string(),
        None => typed.to_owned(),
    })
}

/// The episode after `typed`: `9` → `10`; the first one after one that is
/// no number.
fn next_episode(typed: &str) -> String {
    number(typed).map_or_else(|| FIRST.to_owned(), |n| (n + 1).to_string())
}

/// The episode filled in when nothing gives one: no episode of the title in
/// the folder, no video added before.
const FIRST: &str = "1";

fn number(typed: &str) -> Option<u32> {
    typed
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| typed.parse().ok())
        .flatten()
}

/// "3 pieces · 0:15 · AES-128 encrypted", or a master's qualities.
fn summary(t: &Text, playlist: &Playlist) -> String {
    match playlist {
        Playlist::Media(m) => (t.paste_read)(
            m.segments.len(),
            &clock(m.duration()),
            m.segments.iter().any(|s| s.key.is_some()),
        ),
        Playlist::Master(m) => (t.paste_read_master)(m.variants.len()),
    }
}

/// `1:02:03`, `24:13`, `0:15`.
pub(super) fn clock(secs: f64) -> String {
    let s = secs.round() as u64;
    let (h, m, s) = (s / 3600, s % 3600 / 60, s % 60);
    match h {
        0 => format!("{m}:{s:02}"),
        _ => format!("{h}:{m:02}:{s:02}"),
    }
}

/// A line with a mark before it: done, wrong, or just said.
fn line(ui: &mut egui::Ui, icon: Option<Icon>, color: egui::Color32, text: &str) {
    ui.horizontal_top(|ui| {
        if let Some(icon) = icon {
            widgets::icon(ui, icon, 16.0, color);
        }
        ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
    });
}

/// `ext`: what the file will end in, `mp4` with ffmpeg and `ts` without.
/// `queued`: the names of the single videos the queue is still to save.
#[allow(clippy::too_many_arguments)]
pub(super) fn ui(
    t: &Text,
    form: &mut PasteForm,
    settings: &Settings,
    places: &Places,
    queued: &[String],
    ext: &str,
    ui: &mut egui::Ui,
    actions: &mut Vec<Action>,
) {
    form.refresh(settings, places, queued);
    let p = theme::palette(ui);
    super::dialogs::fit_width(ui, 480.0);
    let middle = super::dialogs::Middle::new(ui, "paste", 80.0..=600.0);
    let link = form.is_link();
    let (title, about) = if link {
        (t.download_title, t.download_about)
    } else {
        (t.paste_title, t.paste_about)
    };
    ui.heading(title);
    ui.add(egui::Label::new(RichText::new(about).color(p.weak).size(12.0)).wrap());
    ui.add_space(8.0);
    if !link {
        ui.horizontal(|ui| {
            if widgets::button(
                ui,
                Kind::Secondary,
                Some(Icon::Paste),
                t.paste_from_clipboard,
            )
            .clicked()
            {
                actions.push(Action::PasteInto);
            }
            if widgets::button(ui, Kind::Secondary, Some(Icon::Folder), t.paste_open_file).clicked()
            {
                actions.push(Action::Browse(Field::Playlist));
            }
        });
    }
    ui.add_space(4.0);
    match &form.read {
        Ok(summary) => line(ui, Some(Icon::Check), p.text, summary),
        Err(why) if form.text.is_empty() => line(ui, None, p.weak, why),
        Err(why) => line(ui, Some(Icon::Warning), p.danger, why),
    }
    ui.add_space(8.0);
    let fields = egui::ScrollArea::vertical()
        .max_height(middle.height)
        .show(ui, |ui| {
            egui::Grid::new("paste-fields")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label(t.paste_name);
                    ui.add(
                        egui::TextEdit::singleline(&mut form.title)
                            .hint_text(&form.auto_title)
                            .desired_width(330.0),
                    )
                    .on_hover_text(t.paste_name);
                    ui.end_row();
                    ui.label(t.paste_episode);
                    ui.horizontal(|ui| {
                        let typed = ui
                            .add(
                                egui::TextEdit::singleline(&mut form.episode)
                                    .hint_text(t.paste_optional)
                                    .desired_width(80.0),
                            )
                            .on_hover_text(t.paste_episode_help);
                        if typed.changed() {
                            form.episode_auto = false;
                        }
                        let mut from_folder = settings.episodes_from_folder();
                        let picked = egui::ComboBox::from_id_salt("paste-count")
                            .selected_text(if from_folder {
                                t.paste_count_folder
                            } else {
                                t.paste_count_previous
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut from_folder, true, t.paste_count_folder)
                                    .changed()
                                    | ui.selectable_value(
                                        &mut from_folder,
                                        false,
                                        t.paste_count_previous,
                                    )
                                    .changed()
                            });
                        picked.response.on_hover_text(t.paste_count_help);
                        if picked.inner == Some(true) {
                            actions.push(Action::PasteCount(from_folder));
                        }
                    });
                    ui.end_row();
                    if let Some(latest) = form.found.latest() {
                        ui.label("");
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let weak = |text: &str| RichText::new(text).color(p.weak).size(12.0);
                            ui.label(weak(&(t.paste_found)(form.found.count(), &latest)));
                            let missing = form.found.missing();
                            if !missing.is_empty() {
                                ui.label(weak(t.paste_missing));
                                for n in missing {
                                    let label = n.to_string();
                                    if ui
                                        .link(RichText::new(&label).size(12.0))
                                        .on_hover_text(t.paste_missing_help)
                                        .clicked()
                                    {
                                        form.episode = label;
                                        form.episode_auto = false;
                                    }
                                }
                            }
                        });
                        ui.end_row();
                    }
                    ui.label(t.paste_file_name);
                    let made = form.made_name();
                    if !form.own_name {
                        form.file_name.clone_from(&made);
                    }
                    ui.horizontal(|ui| {
                        let typed = ui
                            .add(
                                egui::TextEdit::singleline(&mut form.file_name)
                                    .hint_text(&made)
                                    .desired_width(230.0),
                            )
                            .on_hover_text(t.paste_file_help);
                        if typed.changed() {
                            form.own_name = true;
                        }
                        ui.label(RichText::new(format!(".{ext}")).color(p.weak));
                        ui.add_enabled_ui(form.own_name, |ui| {
                            if widgets::button(
                                ui,
                                Kind::Secondary,
                                Some(Icon::Retry),
                                t.paste_file_default,
                            )
                            .on_hover_text(t.paste_file_default_help)
                            .clicked()
                            {
                                form.own_name = false;
                                form.file_name.clone_from(&made);
                            }
                        });
                    });
                    ui.end_row();
                    // The notes go on a row of their own so the label stays level
                    // with the field, not centred on everything below it.
                    let episode_taken = !form.own_name && form.found.has(&form.episode);
                    let name_taken = form.name_taken(settings);
                    // The naming setting or the file system changed it: say how.
                    let saved = with_ext(relative(settings, &form.name()), ext);
                    let renamed = saved != Path::new(&format!("{}.{ext}", form.name()));
                    if form.own_name || episode_taken || name_taken || renamed {
                        ui.label("");
                        ui.vertical(|ui| {
                            let note = |ui: &mut egui::Ui, text: &str, color| {
                                ui.add(
                                    egui::Label::new(RichText::new(text).color(color).size(12.0))
                                        .wrap(),
                                );
                            };
                            if form.own_name {
                                note(ui, t.paste_file_own, p.weak);
                            }
                            if episode_taken {
                                let episode = episode_label(&form.episode).unwrap_or_default();
                                note(ui, &(t.paste_episode_taken)(&episode), p.danger);
                            } else if name_taken {
                                note(ui, t.paste_name_taken, p.danger);
                            }
                            if name_taken {
                                let stem = relative(settings, &form.name());
                                let stem = stem.file_name().unwrap_or_default().to_string_lossy();
                                let beside = (t.paste_taken_keep)(&format!("{stem} (2).{ext}"));
                                let replace = (t.paste_taken_replace)(&format!("{stem}.{ext}"));
                                ui.radio_value(&mut form.replace, false, beside);
                                ui.radio_value(&mut form.replace, true, replace);
                            }
                            if episode_taken
                                && let Some(next) = form.found.next()
                                && widgets::button(
                                    ui,
                                    Kind::Secondary,
                                    None,
                                    &(t.paste_taken_next)(&next),
                                )
                                .clicked()
                            {
                                form.episode = next;
                                form.episode_auto = true;
                            }
                            if renamed {
                                note(
                                    ui,
                                    &(t.paste_saves_as)(&saved.display().to_string()),
                                    p.weak,
                                );
                            }
                        });
                        ui.end_row();
                    }
                    if let Some((found, chosen)) = &mut form.link {
                        // The page it came from travels with it, as the extension
                        // saw it: nothing to type.
                        quality_row(t, &found.qualities, chosen, ui);
                        return;
                    }
                    ui.label(t.paste_referer);
                    ui.add(
                        egui::TextEdit::singleline(&mut form.referer)
                            .hint_text("https://")
                            .desired_width(330.0),
                    )
                    .on_hover_text(t.paste_referer_help);
                    ui.end_row();
                    ui.label("");
                    let note = match form.headers() {
                        Some(_) => RichText::new(t.paste_referer_help).color(p.weak),
                        None => RichText::new(t.paste_referer_bad).color(p.danger),
                    };
                    ui.label(note.size(12.0));
                    ui.end_row();
                });
        });
    ui.add_space(8.0);
    let running = matches!(form.check, Check::Running);
    if !link {
        ui.add_enabled_ui(form.usable() && !running, |ui| {
            if widgets::button(ui, Kind::Secondary, Some(Icon::Check), t.paste_check).clicked() {
                actions.push(Action::CheckPasted);
            }
        });
    }
    match &form.check {
        Check::Idle => {}
        Check::Running => {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(14.0));
                ui.label(RichText::new(t.paste_checking).color(p.weak));
            });
        }
        Check::Passed(c) => line(
            ui,
            Some(Icon::Check),
            p.success,
            (t.paste_passed)(c.encrypted),
        ),
        Check::Failed(f) => {
            let failure = Failure::from(&f.error);
            let mut text = if f.error.is_expired_url() {
                format!("{}\n{failure}", t.paste_expired)
            } else {
                t.failure_full(&failure)
            };
            text.insert_str(0, &format!("{} — ", (t.paste_stage)(f.stage)));
            line(ui, Some(Icon::Warning), p.danger, &text);
        }
    }
    ui.add_space(14.0);
    let job = form.job(settings, places);
    ui.horizontal(|ui| {
        ui.add_enabled_ui(job.is_some(), |ui| {
            if widgets::button(ui, Kind::Primary, Some(Icon::Plus), t.paste_add).clicked()
                && let Some(job) = job
            {
                actions.push(Action::AddPasted(Box::new(job), form.last()));
            }
        });
        if widgets::button(ui, Kind::Secondary, None, t.cancel).clicked() {
            actions.push(Action::Close);
        }
    });
    middle.done(ui, fields.inner_rect.height());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_episode_is_a_plain_number_and_counts_on() {
        assert_eq!(episode_label(" 3 ").as_deref(), Some("3"));
        assert_eq!(episode_label("12").as_deref(), Some("12"));
        assert_eq!(episode_label("003").as_deref(), Some("3"));
        assert_eq!(episode_label("SP").as_deref(), Some("SP"));
        assert_eq!(episode_label("  "), None);
        assert_eq!(next_episode("03"), "4");
        assert_eq!(next_episode("9"), "10");
        // Nothing to count on from: the first.
        assert_eq!(next_episode("SP"), "1");
        assert_eq!(next_episode(""), "1");
    }

    fn stems(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_lowercase()).collect()
    }

    #[test]
    fn episodes_there_are_found_by_title_whatever_the_case_or_width() {
        let settings = Settings::default();
        let there = stems(&[
            "My Show-01",
            "my show-02",
            "My Show-05",
            "My Show 2-07",
            "My Show-SP",
            "My Show",
            "Other-09",
        ]);
        let found = find(&settings, "My Show", &there);
        assert_eq!(found.count(), 3);
        assert_eq!(found.latest().as_deref(), Some("5"));
        assert_eq!(
            found.next().as_deref(),
            Some("6"),
            "after the newest, not the count"
        );
        assert_eq!(found.missing(), vec![3, 4]);
        assert!(found.has("2") && found.has("02") && !found.has("3"));
        // However wide the old ones were written, the next one is plain.
        let found = find(&settings, "Long", &stems(&["Long-009", "Long-10"]));
        assert_eq!(found.next().as_deref(), Some("11"));
        assert_eq!(find(&settings, "", &there), Found::default());
        assert_eq!(find(&settings, "Nothing", &there).next(), None);
    }

    #[test]
    fn the_naming_setting_is_followed_when_finding_episodes() {
        let settings = Settings {
            single_template: "Videos/{title} [hd]".into(),
            ..Settings::default()
        };
        assert_eq!(
            relative(&settings, "Show-03"),
            Path::new("Videos").join("Show-03 [hd]")
        );
        let found = find(&settings, "Show", &stems(&["Show-03 [hd]", "Show-04"]));
        assert_eq!(found.latest().as_deref(), Some("3"));
        // Characters a file name cannot hold are changed alike.
        let settings = Settings::default();
        let name = relative(&settings, "A: B-01");
        let found = find(&settings, "A: B", &[stem_key(&name)]);
        assert_eq!(found.latest().as_deref(), Some("1"));
    }

    #[test]
    fn a_name_with_a_dot_keeps_it_before_the_extension() {
        assert_eq!(with_ext("Ep.1".into(), "mp4"), PathBuf::from("Ep.1.mp4"));
    }

    #[test]
    fn lengths_read_as_a_clock() {
        assert_eq!(clock(15.0), "0:15");
        assert_eq!(clock(1453.4), "24:13");
        assert_eq!(clock(3723.0), "1:02:03");
    }
}
