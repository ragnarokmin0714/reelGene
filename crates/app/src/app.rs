//! What every front end needs: places, settings, the instance lock, ffmpeg,
//! and an engine built from them.

use crate::instance::{Instance, LockError};
use crate::places::Places;
use crate::settings::Settings;
use reelgene_core::Error;
use reelgene_core::engine::{Engine, EngineConfig};
use reelgene_core::failure::{Failure, FailureKind};
use reelgene_core::http::HttpConfig;
use reelgene_core::mux::{self, Ffmpeg};
use reelgene_core::pgp::PublicKey;
use reelgene_core::resolver::Registry;
use reelgene_core::resolver::ytdlp::{self, YtDlp};
use reelgene_core::store::Store;
use reelgene_core::tools::{self, FfmpegFetch, Seen, YtDlpConfig, YtDlpTool};
use std::path::{Path, PathBuf};

/// ffmpeg older than this still works for `-c copy`, but has had demuxer bugs
/// fixed since; worth a warning, not a refusal.
const FFMPEG_MIN_MAJOR: u32 = 5;
/// A dated snapshot build older than this has missed security fixes that
/// "Update ffmpeg" would bring. Release builds carry no date, and
/// distributions patch theirs, so only dated builds are judged.
const FFMPEG_STALE_DAYS: i64 = 183;

pub struct App {
    pub places: Places,
    pub settings: Settings,
    pub ffmpeg: Option<Ffmpeg>,
    /// Why no ffmpeg is used, when one was found but refused.
    pub ffmpeg_warning: Option<Failure>,
    /// Reads pages no resolver handles, once checked against its releases.
    pub yt_dlp: YtDlpTool,
    /// Things the user should hear about, for the front end to show.
    pub warnings: Vec<Failure>,
    _instance: Instance,
}

/// Why `App::open` failed. `Running` carries the data folder, so the caller
/// can hand its work to the reelgene that is (`handoff.rs`).
#[derive(Debug)]
pub enum OpenError {
    Running(PathBuf),
    Other(Failure),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Running(_) => LockError::Running.fmt(f),
            Self::Other(e) => e.fmt(f),
        }
    }
}

impl From<OpenError> for String {
    fn from(e: OpenError) -> Self {
        e.to_string()
    }
}

impl App {
    pub async fn open() -> Result<Self, OpenError> {
        let places =
            Places::detect().map_err(|e| OpenError::Other(Failure::new(FailureKind::File, e)))?;
        let instance = match Instance::acquire(&places.data_dir) {
            Ok(i) => i,
            Err(LockError::Running) => return Err(OpenError::Running(places.data_dir)),
            Err(LockError::Other(e)) => return Err(OpenError::Other(e)),
        };
        crate::logging::init(&places.data_dir);
        log::info!(
            "reelgene {} starting ({}), data in {}",
            crate::VERSION,
            if places.portable {
                "portable"
            } else {
                "installed"
            },
            places.data_dir.display()
        );
        let file = places.settings_file();
        let (mut settings, warning) = Settings::load(&file);
        let mut warnings: Vec<Failure> = warning.into_iter().collect();
        if let Some(note) = drop_archived_ffmpeg(&mut settings) {
            let detail = match settings.save(&file) {
                Ok(()) => note,
                Err(e) => format!("{note}, but cannot write {}: {e}", file.display()),
            };
            warnings.push(Failure::new(FailureKind::SettingsFfmpegCleared, detail));
        }
        if !file.exists() {
            // Gives people a file to edit, with every option spelled out.
            if let Err(e) = settings.save(&file) {
                warnings.push(Failure::file(&file, &e));
            }
        }
        warnings.extend(tools_dirs(&settings, &places).warning);
        let (ffmpeg, ffmpeg_warning) = find_ffmpeg(&settings, &places, false).await;
        warnings.extend(ffmpeg_warning.clone());
        let (yt_dlp, yt_warning) = yt_dlp_config(&settings, &places);
        warnings.extend(yt_warning);
        if let Some(jar) = &yt_dlp.cookies {
            // Copies lent to a yt-dlp that a crash cut short; none can be in
            // use now, under the instance lock.
            jar.sweep();
        }
        let yt_dlp = YtDlpTool::new(yt_dlp);
        for w in &warnings {
            log::warn!("{w}");
        }
        Ok(Self {
            warnings,
            places,
            settings,
            ffmpeg,
            ffmpeg_warning,
            yt_dlp,
            _instance: instance,
        })
    }

    pub fn download_dir(&self) -> PathBuf {
        self.settings
            .download_dir
            .clone()
            .unwrap_or_else(|| self.places.downloads.clone())
    }

    /// The engine, and a warning for the user when the queue was damaged and
    /// had to be set aside: reelgene that does not open at all, with nothing
    /// but "file is not a database", leaves no way out.
    pub async fn engine(&self, autostart: bool) -> Result<(Engine, Option<Failure>), Failure> {
        let queue = self.places.queue_db();
        let mut warning = None;
        let engine = match Engine::start(self.engine_config(autostart)?).await {
            Err(Error::StoreDamaged(why)) => {
                let aside = Store::set_aside(&queue).map_err(|e| {
                    let detail = format!("{} is damaged ({why}): {e}", queue.display());
                    Failure::new(FailureKind::Queue, detail)
                })?;
                let text = format!(
                    "the queue was damaged ({why}): it was moved to {}, and an empty one started. \
                     Videos already downloaded are not affected",
                    aside.display()
                );
                log::error!("{text}");
                warning = Some(Failure::new(FailureKind::QueueSetAside, text));
                Engine::start(self.engine_config(autostart)?).await
            }
            other => other,
        };
        let engine = engine.map_err(|e| {
            let detail = format!("cannot open the queue ({}): {e}", queue.display());
            Failure::new(e.kind(), detail)
        })?;
        crate::logging::follow(&engine);
        Ok((engine, warning))
    }

    fn engine_config(&self, autostart: bool) -> Result<EngineConfig, Failure> {
        Ok(EngineConfig {
            db_path: Some(self.places.queue_db()),
            http: http_config(&self.settings)?,
            episodes: self.settings.episodes,
            segments: self.settings.segments,
            ffmpeg: self.ffmpeg.clone().filter(|_| self.settings.convert_mp4),
            autostart,
            held: crate::schedule::held_now(self.settings.schedule),
            registry: registry(self.yt_dlp.clone()),
            pace: self.settings.pace,
            cookies: self.yt_dlp.config().cookies,
            ..EngineConfig::default()
        })
    }

    /// "ffmpeg 7.1", for status lines and the problem report.
    pub fn ffmpeg_label(&self) -> Option<String> {
        self.ffmpeg
            .as_ref()
            .map(|f| format!("ffmpeg {}", f.version()))
    }
}

/// Requests as the settings want them: proxy, speed limit, user agent.
pub fn http_config(settings: &Settings) -> Result<HttpConfig, Failure> {
    let mut http = HttpConfig {
        per_host: settings.per_host,
        speed_limit: settings.speed_limit.saturating_mul(1000),
        ..HttpConfig::default()
    };
    if let Some(ua) = &settings.user_agent {
        http.user_agent.clone_from(ua);
    }
    // A proxy that does not parse stops here: going direct instead would
    // be a surprise to someone who set one.
    http.proxy = settings.proxy.parse().map_err(|e: reelgene_core::Error| {
        Failure::new(FailureKind::SettingsProxy, format!("settings: {e}"))
    })?;
    Ok(http)
}

/// This build's resolvers, with yt-dlp for pages none of them handles. It is
/// there even before yt-dlp is, so fetching it needs no restart.
pub fn registry(yt_dlp: YtDlpTool) -> Registry {
    let mut registry = Registry::new();
    registry.add(Box::new(YtDlp::new(yt_dlp)));
    registry.add_fallback(ytdlp::ID);
    registry
}

/// How yt-dlp is found and checked, from the settings: the yt-dlp set there,
/// else one in the tools folder, else PATH; the key set there, else the
/// built-in one.
pub fn yt_dlp_config(settings: &Settings, places: &Places) -> (YtDlpConfig, Vec<Failure>) {
    let tools = tools_dirs(settings, places);
    let mut config = YtDlpConfig::new(
        tools.own(settings.yt_dlp.as_deref(), "yt-dlp"),
        tools.dir,
        places.data_dir.join("yt-dlp-checked.json"),
    );
    config.also = tools.also;
    config.allow_unofficial = settings.yt_dlp_unofficial;
    config.cookies = Some(crate::seal::cookie_jar(&places.data_dir));
    let mut warnings: Vec<String> = config
        .configured
        .as_ref()
        .filter(|p| !(p.is_absolute() && p.is_file()))
        .map(|p| format!("the yt-dlp set in settings ({}) was not found", p.display()))
        .into_iter()
        .collect();
    if let Some(source) = settings.yt_dlp_source.as_deref() {
        match yt_dlp_source(source) {
            Ok(url) => config.source = url,
            Err(e) => warnings.push(format!(
                "the yt-dlp download source in settings ({source}) {e}; using yt-dlp's own"
            )),
        }
    }
    if let Some(file) = &settings.yt_dlp_key {
        config.key = std::fs::read(file)
            .map_err(|e| format!("cannot read {}: {e}", file.display()))
            .and_then(|data| {
                PublicKey::parse(&data).map_err(|e| format!("{}: {e}", file.display()))
            });
        if let Err(e) = &config.key {
            warnings.push(format!("the yt-dlp signing key in settings: {e}"));
        }
    }
    let warnings = warnings
        .into_iter()
        .map(|w| Failure::new(FailureKind::SettingsYtDlp, w))
        .collect();
    (config, warnings)
}

/// A yt-dlp download source as typed: an http(s) folder URL. A trailing
/// slash is added, so the release files resolve inside it.
pub fn yt_dlp_source(typed: &str) -> Result<url::Url, String> {
    let mut url = url::Url::parse(typed.trim()).map_err(|_| "is not a web address".to_owned())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("is not an http(s) address".into());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("must be a plain folder address".into());
    }
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url)
}

/// Why a folder is no place for the programs reelgene runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolsDirProblem {
    NotAbsolute,
    /// Downloaded files could land beside the programs, and Windows loads a
    /// program's DLLs from its own folder first.
    InDownloadFolder,
    InDownloads,
}

impl std::fmt::Display for ToolsDirProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotAbsolute => "is not a full path",
            Self::InDownloadFolder => "is inside the download folder",
            Self::InDownloads => "is inside your Downloads folder",
        })
    }
}

pub fn tools_dir_problem(
    dir: &Path,
    settings: &Settings,
    places: &Places,
) -> Option<ToolsDirProblem> {
    // Windows paths compare without regard to case.
    let key = |p: &Path| {
        let s = p.to_string_lossy().replace('\\', "/");
        PathBuf::from(if cfg!(windows) { s.to_lowercase() } else { s })
    };
    let inside = |outer: &Path| key(dir).starts_with(key(outer));
    let downloads = settings.download_dir.as_ref().unwrap_or(&places.downloads);
    if !dir.is_absolute() {
        Some(ToolsDirProblem::NotAbsolute)
    } else if inside(downloads) {
        Some(ToolsDirProblem::InDownloadFolder)
    } else if places.user_downloads.as_deref().is_some_and(inside) {
        Some(ToolsDirProblem::InDownloads)
    } else {
        None
    }
}

/// The tools folder in use, and older places still searched after it.
pub struct ToolsDirs {
    pub dir: PathBuf,
    pub also: Vec<PathBuf>,
    /// Why the folder set in settings is not used.
    pub warning: Option<Failure>,
}

impl ToolsDirs {
    pub fn search(&self) -> Vec<PathBuf> {
        std::iter::once(self.dir.clone())
            .chain(self.also.iter().cloned())
            .collect()
    }

    /// A program set in settings, unless it is the very file reelgene keeps
    /// in the tools folder (picked there with Browse…, say): that one is
    /// reelgene's to fetch and watch, not the user's own.
    pub fn own(&self, configured: Option<&Path>, name: &str) -> Option<PathBuf> {
        let p = configured?;
        let ours = self.dir.join(if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_owned()
        });
        // Windows paths ignore case, and a picker may spell them otherwise.
        let same = if cfg!(windows) {
            p.to_string_lossy().to_lowercase() == ours.to_string_lossy().to_lowercase()
        } else {
            p == ours
        };
        (!same).then(|| p.to_path_buf())
    }
}

pub fn tools_dirs(settings: &Settings, places: &Places) -> ToolsDirs {
    let default = places.tools_dir();
    let (dir, warning) = match &settings.tools_dir {
        Some(dir) => match tools_dir_problem(dir, settings, places) {
            None => (dir.clone(), None),
            Some(why) => {
                let warning = format!(
                    "the tools folder in settings ({}) {why}; using {} instead",
                    dir.display(),
                    default.display()
                );
                let warning = Failure::new(FailureKind::SettingsTools, warning);
                (default.clone(), Some(warning))
            }
        },
        None => (default.clone(), None),
    };
    let also = [Some(default), places.old_tools_dir()]
        .into_iter()
        .flatten()
        .filter(|d| *d != dir)
        .collect();
    ToolsDirs { dir, also, warning }
}

/// The programs reelgene keeps in a tools folder, as they are named there.
fn tool_names() -> [&'static str; 2] {
    if cfg!(windows) {
        ["ffmpeg.exe", "yt-dlp.exe"]
    } else {
        ["ffmpeg", "yt-dlp"]
    }
}

/// ffmpeg and yt-dlp in `dir`, those that are there.
pub fn tools_in(dir: &Path) -> Vec<PathBuf> {
    tool_names()
        .iter()
        .map(|n| dir.join(n))
        .filter(|p| p.is_file())
        .collect()
}

/// Move ffmpeg and yt-dlp from `from` to `to`, for a tools folder that
/// changed. One already in `to` stays and the old one is left where it
/// was. Their check records go by checksum, so they still pass there.
/// Returns what was moved.
pub fn move_tools(from: &Path, to: &Path) -> Result<Vec<PathBuf>, Failure> {
    let mut moved = Vec::new();
    for src in tools_in(from) {
        let dst = to.join(src.file_name().unwrap_or_default());
        if dst.exists() {
            continue;
        }
        std::fs::create_dir_all(to).map_err(|e| Failure::file(to, &e))?;
        // Across disks a rename fails: copy (permissions too), then remove.
        if std::fs::rename(&src, &dst).is_err() {
            let part = dst.with_extension("part");
            std::fs::copy(&src, &part)
                .and_then(|_| std::fs::rename(&part, &dst))
                .map_err(|e| {
                    let _ = std::fs::remove_file(&part);
                    Failure::file(&dst, &e)
                })?;
            let _ = std::fs::remove_file(&src);
        }
        moved.push(dst);
    }
    Ok(moved)
}

/// A program path in settings that pointed into the old tools folder,
/// pointed at the new one.
pub fn moved_path(path: &Option<PathBuf>, from: &Path, to: &Path) -> Option<PathBuf> {
    let p = path.as_ref()?;
    match (p.parent(), p.file_name()) {
        (Some(dir), Some(name)) if dir == from => Some(to.join(name)),
        _ => Some(p.clone()),
    }
}

/// Fetching ffmpeg into the tools folder.
pub fn ffmpeg_fetch(settings: &Settings, places: &Places) -> FfmpegFetch {
    FfmpegFetch::new(tools_dirs(settings, places).dir, ffmpeg_record(places))
}

fn ffmpeg_record(places: &Places) -> PathBuf {
    places.data_dir.join("ffmpeg-checked.json")
}

/// The configured ffmpeg, else one in the tools folder, else PATH. One from
/// the tools folder runs only if it is the one used before (`ffmpeg_seen`),
/// or with `accept`: the user's word for a changed one.
pub async fn find_ffmpeg(
    settings: &Settings,
    places: &Places,
    accept: bool,
) -> (Option<Ffmpeg>, Option<Failure>) {
    let dirs = tools_dirs(settings, places);
    let set = dirs.own(settings.ffmpeg.as_deref(), "ffmpeg");
    let tools = dirs.search();
    // An archive is never a program: running one only gets the system's
    // "not a valid application". Say what it is and look elsewhere, so an
    // ffmpeg imported since is used.
    let (configured, archive_note) = match set.as_deref() {
        Some(p) if tools::is_archive(p) => (None, Some(archive_set(p))),
        other => (other, None),
    };
    let set_wrong = |detail: String| Failure::new(FailureKind::SettingsFfmpeg, detail);
    let with_note = |warning: Option<Failure>| match (&archive_note, warning) {
        (Some(note), Some(w)) => Some(set_wrong(format!("{note}\n{w}"))),
        (note, w) => w.or_else(|| note.clone().map(set_wrong)),
    };
    let Some(path) = mux::locate(configured, &tools) else {
        log::info!("no ffmpeg found: playlists are kept as .ts");
        let warning = configured.map(|p| {
            set_wrong(format!(
                "the ffmpeg set in settings ({}) was not found",
                p.display()
            ))
        });
        return (None, with_note(warning));
    };
    // Said in the log, so that a problem report shows which one made the MP4s.
    let from = if configured.is_some() {
        "set in settings"
    } else if tools.iter().any(|d| path.parent() == Some(d)) {
        "in the tools folder"
    } else {
        "on PATH"
    };
    let shown = path.display().to_string();
    let (found, warning) = probe_found(path, configured.is_none(), &tools, places, accept).await;
    match &found {
        Some(ff) => log::info!("ffmpeg {} {from}: {shown}", ff.version()),
        None => log::info!("ffmpeg {from} not used: {shown}"),
    }
    (found, with_note(warning))
}

/// An archive saved as the ffmpeg program by a version that let one be
/// saved. It can never run, and kept it would only repeat the same warning
/// at every start: cleared, so the ffmpeg found by itself is used.
fn drop_archived_ffmpeg(settings: &mut Settings) -> Option<String> {
    let set = settings.ffmpeg.take_if(|p| tools::is_archive(p))?;
    Some(format!(
        "the ffmpeg set in settings ({}) was an archive, not a program, so it is \
         cleared and ffmpeg is looked for by itself; Get ffmpeg in Settings fetches one",
        set.display()
    ))
}

/// Said of an archive set as the ffmpeg program in settings.
fn archive_set(path: &Path) -> String {
    let exe = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    let looks_like_source = path
        .file_name()
        .is_some_and(|n| n.to_string_lossy().to_lowercase().starts_with("ffmpeg-n"));
    let what = if looks_like_source {
        format!(" (by its name, ffmpeg's source code, which has no {exe} in it)")
    } else {
        String::new()
    };
    format!(
        "the ffmpeg set in settings ({}) is an archive{what}, not a program, so it is not \
         used: clear that field, then press Get ffmpeg, or Import ffmpeg… with a build's zip",
        path.display()
    )
}

/// Check the ffmpeg found and probe it. `unset`: none named in settings.
async fn probe_found(
    path: PathBuf,
    unset: bool,
    tools: &[PathBuf],
    places: &Places,
    accept: bool,
) -> (Option<Ffmpeg>, Option<Failure>) {
    // One named in settings is the user's, one on PATH the system's.
    let in_tools = unset && tools.iter().any(|d| path.parent() == Some(d));
    if in_tools {
        let (file, record) = (path.clone(), ffmpeg_record(places));
        let seen = tokio::task::spawn_blocking(move || {
            if accept {
                tools::accept_ffmpeg(&file, &record).map(|()| Seen::First)
            } else {
                tools::ffmpeg_seen(&file, &record)
            }
        })
        .await;
        match seen {
            Ok(Ok(Seen::Changed)) => {
                let warning = format!(
                    "{} has changed since reelgene last used it, so it is not run: if you \
                     replaced it yourself, press Check again (or `reelgene ffmpeg --accept`); \
                     if not, press Get ffmpeg",
                    path.display()
                );
                return (
                    None,
                    Some(Failure::new(FailureKind::FfmpegChanged, warning)),
                );
            }
            Ok(Err(e)) => return (None, Some(e.into())),
            _ => {}
        }
    }
    match Ffmpeg::probe(&path).await {
        Ok(ff) => {
            let warning = ffmpeg_age_warning(ff.major(), ff.built(), reelgene_core::cookies::now());
            (
                Some(ff),
                warning.map(|w| Failure::new(FailureKind::FfmpegOld, w)),
            )
        }
        Err(e) => (
            None,
            Some(Failure::new(
                FailureKind::FfmpegBroken,
                format!("{} does not work as ffmpeg: {e}", path.display()),
            )),
        ),
    }
}

/// Why the ffmpeg found should be updated, if it should: from its major
/// version and the day it was built (`Ffmpeg::built`).
fn ffmpeg_age_warning(major: Option<u32>, built: Option<i64>, now: u64) -> Option<String> {
    if let Some(m) = major.filter(|m| *m < FFMPEG_MIN_MAJOR) {
        return Some(format!(
            "ffmpeg {m} is old; version {FFMPEG_MIN_MAJOR} or newer is recommended"
        ));
    }
    let built = built?;
    let today = i64::try_from(now / 86_400).ok()?;
    (today - built > FFMPEG_STALE_DAYS).then(|| {
        // A calendar day, not an instant: no time zone may shift it.
        let day = jiff::Timestamp::from_second(built * 86_400)
            .map(|t| {
                t.to_zoned(jiff::tz::TimeZone::UTC)
                    .strftime("%Y-%m-%d")
                    .to_string()
            })
            .unwrap_or_default();
        format!(
            "this ffmpeg was built on {day}, over half a year ago: Update ffmpeg \
             (Settings → Tools, or `reelgene ffmpeg`) for its security fixes"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An absolute path on this system: Windows wants a drive.
    fn a(path: &str) -> PathBuf {
        PathBuf::from(if cfg!(windows) {
            format!("C:{path}")
        } else {
            path.to_owned()
        })
    }

    fn places() -> Places {
        Places {
            portable: false,
            config_dir: a("/home/u/.config/reelgene"),
            data_dir: a("/home/u/.local/share/reelgene"),
            downloads: a("/home/u/Downloads/reelgene"),
            exe_dir: Some(a("/opt/reelgene")),
            user_downloads: Some(a("/home/u/Downloads")),
        }
    }

    #[test]
    fn a_yt_dlp_mirror_is_a_folder_address_and_a_bad_one_falls_back() {
        let u = yt_dlp_source(" https://mirror.example/yt-dlp/latest ").unwrap();
        assert_eq!(u.as_str(), "https://mirror.example/yt-dlp/latest/");
        assert_eq!(
            u.join("SHA2-256SUMS").unwrap().path(),
            "/yt-dlp/latest/SHA2-256SUMS"
        );
        assert!(
            yt_dlp_source("http://192.168.1.2/yt/").is_ok(),
            "a NAS of one's own"
        );
        assert!(yt_dlp_source("ftp://mirror.example/").is_err());
        assert!(yt_dlp_source("mirror.example").is_err());
        assert!(yt_dlp_source("https://mirror.example/?token=1").is_err());

        let settings = Settings {
            yt_dlp_source: Some("not a url".into()),
            ..Settings::default()
        };
        let (config, warnings) = yt_dlp_config(&settings, &places());
        assert_eq!(config.source.as_str(), tools::YT_DLP_RELEASES);
        assert!(
            warnings
                .iter()
                .any(|w| w.detail.contains("download source")),
            "{warnings:?}"
        );
    }

    #[tokio::test]
    async fn an_archive_set_as_ffmpeg_is_explained_not_run() {
        let root = std::env::temp_dir().join(format!("reelgene-ff-archive-{}", std::process::id()));
        let archive = root.join("tools/FFmpeg-n8.1.3.zip");
        std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
        std::fs::write(&archive, "PK").unwrap();
        let places = Places {
            portable: false,
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            downloads: root.join("downloads"),
            exe_dir: None,
            user_downloads: None,
        };
        let settings = Settings {
            ffmpeg: Some(archive.clone()),
            tools_dir: Some(root.join("empty")),
            ..Settings::default()
        };
        let (_, warning) = find_ffmpeg(&settings, &places, false).await;
        let warning = warning.unwrap();
        assert!(warning.detail.contains("is an archive"), "{warning}");
        assert!(warning.detail.contains("source code"), "{warning}");
        assert!(
            !warning.detail.contains("does not work as ffmpeg"),
            "{warning}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_archive_saved_as_ffmpeg_is_cleared_and_said_once() {
        let zip = PathBuf::from("/tools/FFmpeg-n8.1.3.zip");
        let mut settings = Settings {
            ffmpeg: Some(zip.clone()),
            ..Settings::default()
        };
        let note = drop_archived_ffmpeg(&mut settings).unwrap();
        assert!(note.contains(&zip.display().to_string()), "{note}");
        assert_eq!(settings.ffmpeg, None);
        assert_eq!(drop_archived_ffmpeg(&mut settings), None, "said once");
        let program = PathBuf::from("/tools/ffmpeg");
        settings.ffmpeg = Some(program.clone());
        assert_eq!(drop_archived_ffmpeg(&mut settings), None);
        assert_eq!(settings.ffmpeg, Some(program), "a program stays");
    }

    #[test]
    fn tools_move_with_their_folder_and_never_over_one_there() {
        let root = std::env::temp_dir().join(format!("reelgene-move-tools-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (from, to) = (root.join("old"), root.join("new/tools"));
        std::fs::create_dir_all(&from).unwrap();
        let [ff, yt] = tool_names();
        std::fs::write(from.join(ff), "ffmpeg").unwrap();
        std::fs::write(from.join(yt), "old yt-dlp").unwrap();
        std::fs::write(from.join("notes.txt"), "mine").unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(to.join(yt), "new yt-dlp").unwrap();

        assert_eq!(tools_in(&from).len(), 2);
        let moved = move_tools(&from, &to).unwrap();
        assert_eq!(moved, [to.join(ff)]);
        assert_eq!(std::fs::read_to_string(to.join(ff)).unwrap(), "ffmpeg");
        assert!(!from.join(ff).exists());
        assert_eq!(
            std::fs::read_to_string(to.join(yt)).unwrap(),
            "new yt-dlp",
            "the one there stays"
        );
        assert!(from.join(yt).exists() && from.join("notes.txt").exists());
        assert!(!to.join("notes.txt").exists(), "only the tools move");

        let set = Some(from.join(ff));
        assert_eq!(moved_path(&set, &from, &to), Some(to.join(ff)));
        let elsewhere = Some(root.join("bin").join(ff));
        assert_eq!(moved_path(&elsewhere, &from, &to), elsewhere);
        assert_eq!(moved_path(&None, &from, &to), None);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_old_ffmpeg_is_worth_a_word_and_an_undated_new_one_is_not() {
        let day = |y, m, d| mux::days_from_civil(y, m, d);
        let now = (day(2026, 11, 8) * 86_400) as u64;
        assert!(
            ffmpeg_age_warning(Some(4), None, now)
                .unwrap()
                .contains("ffmpeg 4 is old")
        );
        assert_eq!(
            ffmpeg_age_warning(Some(9), Some(day(2026, 10, 23)), now),
            None
        );
        let stale = ffmpeg_age_warning(Some(8), Some(day(2026, 3, 1)), now).unwrap();
        assert!(
            stale.contains("2026-03-01") && stale.contains("Update ffmpeg"),
            "{stale}"
        );
        assert_eq!(
            ffmpeg_age_warning(Some(6), None, now),
            None,
            "a distribution's build is patched by it"
        );
    }

    #[test]
    fn programs_stay_out_of_download_folders() {
        let p = places();
        let s = Settings {
            download_dir: Some(a("/media/videos")),
            ..Settings::default()
        };
        let problem = |dir: &str| {
            let dir = if dir.starts_with('/') {
                a(dir)
            } else {
                dir.into()
            };
            tools_dir_problem(&dir, &s, &p)
        };
        assert_eq!(problem("/opt/tools"), None);
        assert_eq!(problem("tools"), Some(ToolsDirProblem::NotAbsolute));
        assert_eq!(
            problem("/media/videos"),
            Some(ToolsDirProblem::InDownloadFolder)
        );
        assert_eq!(
            problem("/media/videos/tools"),
            Some(ToolsDirProblem::InDownloadFolder)
        );
        assert_eq!(
            problem("/home/u/Downloads/bin"),
            Some(ToolsDirProblem::InDownloads)
        );
        // A folder that merely starts with the same letters is another folder.
        assert_eq!(problem("/media/videos2"), None);
    }

    #[test]
    fn a_yt_dlp_set_to_the_tools_folders_own_is_reelgenes_to_fetch() {
        let p = places();
        let exe = if cfg!(windows) {
            "yt-dlp.exe"
        } else {
            "yt-dlp"
        };
        let ours = p.tools_dir().join(exe);
        let s = Settings {
            yt_dlp: Some(ours.clone()),
            ..Settings::default()
        };
        let (config, warnings) = yt_dlp_config(&s, &p);
        assert_eq!(config.configured, None);
        assert!(warnings.is_empty(), "{warnings:?}");
        let theirs = a("/opt/bin").join(exe);
        let s = Settings {
            yt_dlp: Some(theirs.clone()),
            ..Settings::default()
        };
        assert_eq!(yt_dlp_config(&s, &p).0.configured, Some(theirs));
        if cfg!(windows) {
            let shouted = PathBuf::from(ours.display().to_string().to_uppercase());
            assert_eq!(tools_dirs(&s, &p).own(Some(&shouted), "yt-dlp"), None);
        }
    }

    #[test]
    fn a_tools_folder_refused_falls_back_with_a_warning() {
        let p = places();
        let s = Settings {
            tools_dir: Some(a("/home/u/Downloads/reelgene/tools")),
            ..Settings::default()
        };
        let t = tools_dirs(&s, &p);
        assert_eq!(t.dir, a("/home/u/.local/share/reelgene/tools"));
        assert!(
            t.warning
                .unwrap()
                .detail
                .contains("inside the download folder")
        );

        let s = Settings {
            tools_dir: Some(a("/opt/tools")),
            ..Settings::default()
        };
        let t = tools_dirs(&s, &p);
        assert_eq!(t.dir, a("/opt/tools"));
        assert_eq!(
            t.search()[1],
            p.tools_dir(),
            "the default is still searched"
        );
    }

    #[test]
    fn a_portable_install_keeps_tools_in_their_own_folder_and_finds_old_ones() {
        let p = Places {
            portable: true,
            exe_dir: Some(a("/usb/reelgene")),
            downloads: a("/usb/reelgene/downloads"),
            user_downloads: None,
            ..places()
        };
        let t = tools_dirs(&Settings::default(), &p);
        assert_eq!(t.dir, a("/usb/reelgene/tools"));
        assert_eq!(t.also, [a("/usb/reelgene")]);
    }
}
