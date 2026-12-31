//! `settings.json`: one file for the CLI and the window.
//!
//! Missing fields take their defaults, so an older file keeps working after an
//! update, and `version` leaves room for real migrations. A file that cannot
//! be read is set aside as `settings.json.bad` rather than overwritten, and
//! saving goes through a temporary file, so a crash never leaves half a file.

use reelgene_core::failure::{Failure, FailureKind};
use reelgene_core::hls::Quality;
use reelgene_core::paths::{DEFAULT_TEMPLATE, SINGLE_TEMPLATE};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// 2: `ask_quality` became off by default (see `upgraded`).
pub const VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub version: u32,
    /// `None`: the platform's download folder (see `Places::downloads`).
    pub download_dir: Option<PathBuf>,
    /// See `reelgene_core::paths::render_template`.
    pub template: String,
    /// The same for a single video, one that is not an episode of a series
    /// (`NewJob::is_single`). By default just its name, with no folder of
    /// its own (Roger, 2026-11-21).
    pub single_template: String,
    /// `best`, `worst`, or a height such as `720`.
    pub quality: String,
    /// Episodes downloading at once.
    pub episodes: usize,
    /// Segments in flight per episode.
    pub segments: usize,
    /// KB/s (1000 bytes) over all downloads together; 0 for no limit.
    pub speed_limit: u64,
    /// Connections to one site at once. Low on purpose: it keeps accounts
    /// from looking like abuse.
    pub per_host: usize,
    /// Turn TS into MP4 after a download; needs ffmpeg.
    pub convert_mp4: bool,
    /// Where ffmpeg and yt-dlp are fetched to and looked for first; `None`:
    /// `tools` beside a portable program, else in the data folder.
    pub tools_dir: Option<PathBuf>,
    /// `None`: look in the tools folder, then on PATH.
    pub ffmpeg: Option<PathBuf>,
    /// For pages no resolver handles; found like ffmpeg.
    pub yt_dlp: Option<PathBuf>,
    /// A key file to check yt-dlp's releases with instead of the built-in
    /// one, should yt-dlp ever change keys.
    pub yt_dlp_key: Option<PathBuf>,
    /// Run a yt-dlp that is not an official build (pip, a distribution
    /// package): it is then not checked at all.
    pub yt_dlp_unofficial: bool,
    /// Where yt-dlp's releases are fetched from: a folder URL holding
    /// `SHA2-256SUMS`, its `.sig` and the release files, as a mirror of
    /// yt-dlp's `releases/latest/download/` does. `None`: yt-dlp's own.
    /// Whatever the source, what comes must carry yt-dlp's signature.
    pub yt_dlp_source: Option<String>,
    /// Continue the queue as soon as reelgene starts.
    pub autostart: bool,
    /// Watch the clipboard for links.
    pub clipboard: bool,
    /// `None`: follow the system's reduce-motion setting.
    pub animations: Option<bool>,
    /// `system`, `light` or `dark`.
    pub theme: String,
    pub sound: bool,
    /// 0.0 – 1.0.
    pub volume: f32,
    /// No sound between these hours, e.g. `[23, 8]`.
    pub quiet_hours: Option<[u8; 2]>,
    /// Download only between these hours, e.g. `[1, 7]`; `None`: any time.
    pub schedule: Option<[u8; 2]>,
    /// A random pause in seconds, `[least, most]`, before the next item from
    /// the same site, one item a site at a time; `None`: no pacing.
    pub pace: Option<[u8; 2]>,
    /// `None`: a current browser's.
    pub user_agent: Option<String>,
    /// `system`, `none`, or a proxy URL such as `socks5h://127.0.0.1:1080`
    /// (see `reelgene_core::http::Proxy`).
    pub proxy: String,
    /// `en` or `zh-TW`; `None`: the system's language.
    pub language: Option<String>,
    /// Closing the window keeps reelgene running in the tray, if there is one.
    pub close_to_tray: bool,
    /// When a video comes in several qualities, ask which (one or more)
    /// rather than take `quality`, which is then only told.
    pub ask_quality: bool,
    /// A system notification when a batch ends and the window is not in front.
    pub notify: bool,
    /// How the playlist window counts the next episode: `folder`, on from
    /// the newest of that title in the download folder and the queue, or
    /// `previous`, on from the one added last in this session.
    pub paste_episodes: String,
}

/// `Settings::paste_episodes` values.
pub const EPISODES_FROM_FOLDER: &str = "folder";
pub const EPISODES_FROM_PREVIOUS: &str = "previous";

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: VERSION,
            download_dir: None,
            template: DEFAULT_TEMPLATE.to_owned(),
            single_template: SINGLE_TEMPLATE.to_owned(),
            quality: "best".to_owned(),
            episodes: 2,
            segments: 4,
            speed_limit: 0,
            per_host: 6,
            convert_mp4: true,
            tools_dir: None,
            ffmpeg: None,
            yt_dlp: None,
            yt_dlp_key: None,
            yt_dlp_unofficial: false,
            yt_dlp_source: None,
            autostart: true,
            clipboard: true,
            animations: None,
            theme: "system".to_owned(),
            sound: true,
            volume: 0.8,
            quiet_hours: None,
            schedule: None,
            pace: None,
            user_agent: None,
            proxy: "system".to_owned(),
            language: None,
            close_to_tray: true,
            ask_quality: false,
            notify: true,
            paste_episodes: EPISODES_FROM_FOLDER.to_owned(),
        }
    }
}

impl Settings {
    /// Defaults when there is no file yet, and a warning for the user when
    /// one could not be used: it is set aside, or the next save would write
    /// over what may only need a small repair.
    pub fn load(path: &Path) -> (Self, Option<Failure>) {
        let why = match std::fs::read(path) {
            Ok(bytes) => {
                // Windows' Notepad may put a byte order mark first.
                let json = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
                match serde_json::from_slice::<Self>(json) {
                    Ok(s) => return (s.upgraded().sanitized(), None),
                    Err(e) => format!("{} is not valid ({e})", path.display()),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Self::default(), None),
            Err(e) => format!("cannot read {}: {e}", path.display()),
        };
        let bad = reelgene_core::mux::unique_path(&path.with_extension("json.bad"));
        let warning = match std::fs::rename(path, &bad) {
            Ok(()) => format!("{why}; moved it to {} and using defaults", bad.display()),
            Err(e) => format!("{why}; using defaults (it could not be set aside: {e})"),
        };
        (
            Self::default(),
            Some(Failure::new(FailureKind::SettingsReset, warning)),
        )
    }

    /// The language set in the file, read and nothing more: `load` sets a
    /// broken one aside, and says so to whoever loads it to use it.
    pub fn peek_language(path: &Path) -> Option<String> {
        let bytes = std::fs::read(path).ok()?;
        let json = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
        let file: serde_json::Value = serde_json::from_slice(json).ok()?;
        Some(file.get("language")?.as_str()?.to_owned())
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(&tmp, text + "\n")?;
        std::fs::rename(&tmp, path)
    }

    /// A file from an older version, brought to this one. Version 1 wrote
    /// every option out, so its `ask_quality: true` was the old default, not
    /// a choice: asking is off now (Roger, 2026-11-09), for those files too.
    fn upgraded(mut self) -> Self {
        if self.version < 2 {
            self.ask_quality = false;
        }
        self.version = self.version.max(VERSION);
        self
    }

    /// Values a hand-edited file can get wrong, pulled back into range.
    fn sanitized(mut self) -> Self {
        let d = Self::default();
        self.episodes = self.episodes.clamp(1, 8);
        self.segments = self.segments.clamp(1, 16);
        self.per_host = self.per_host.clamp(1, 16);
        self.volume = if self.volume.is_finite() {
            self.volume.clamp(0.0, 1.0)
        } else {
            d.volume
        };
        if self.template.trim().is_empty() {
            self.template = d.template;
        }
        if self.single_template.trim().is_empty() {
            self.single_template = d.single_template;
        }
        if self.quality.parse::<Quality>().is_err() {
            self.quality = d.quality;
        }
        if self.quiet_hours.is_some_and(|[a, b]| a > 23 || b > 23) {
            self.quiet_hours = None;
        }
        if ![EPISODES_FROM_FOLDER, EPISODES_FROM_PREVIOUS].contains(&self.paste_episodes.as_str()) {
            self.paste_episodes = d.paste_episodes;
        }
        self.version = VERSION;
        self
    }

    /// Whether the playlist window counts episodes on from the folder's.
    pub fn episodes_from_folder(&self) -> bool {
        self.paste_episodes != EPISODES_FROM_PREVIOUS
    }

    pub fn quality(&self) -> Quality {
        self.quality.parse().unwrap_or_default()
    }

    /// The naming a job gets: a single video's or a series'.
    pub fn template_for(&self, single: bool) -> &str {
        if single {
            &self.single_template
        } else {
            &self.template
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_version_file_stops_asking_for_quality_and_a_choice_since_stays() {
        let dir = std::env::temp_dir().join(format!("reelgene-settings-v1-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            r#"{"version": 1, "ask_quality": true, "quality": "720"}"#,
        )
        .unwrap();
        let (s, warning) = Settings::load(&path);
        assert_eq!(warning, None);
        assert!(!s.ask_quality, "the old default, not a choice");
        assert_eq!(
            (s.version, s.quality.as_str()),
            (VERSION, "720"),
            "the rest kept"
        );
        std::fs::write(&path, r#"{"version": 2, "ask_quality": true}"#).unwrap();
        assert!(
            Settings::load(&path).0.ask_quality,
            "chosen after the change"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("reelgene-settings-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_missing_file_means_defaults_without_a_warning() {
        let (s, warning) = Settings::load(Path::new("/nonexistent/reelgene/settings.json"));
        assert_eq!(s, Settings::default());
        assert!(warning.is_none());
    }

    #[test]
    fn save_and_load_round_trip_and_old_files_gain_new_fields() {
        let dir = scratch("roundtrip");
        let path = dir.join("settings.json");
        let s = Settings {
            episodes: 3,
            quiet_hours: Some([23, 8]),
            ..Settings::default()
        };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path).0, s);

        std::fs::write(&path, r#"{ "version": 1, "episodes": 4 }"#).unwrap();
        let (s, warning) = Settings::load(&path);
        assert!(warning.is_none());
        assert_eq!(s.episodes, 4);
        assert!(
            s.clipboard,
            "fields the file does not mention take their defaults"
        );
        assert_eq!(s.single_template, SINGLE_TEMPLATE);

        // Links copied are never queued by themselves any more: an old
        // file's switch for that is read past, not an error.
        std::fs::write(&path, r#"{ "version": 2, "auto_add": true }"#).unwrap();
        let (s, warning) = Settings::load(&path);
        assert!(warning.is_none());
        assert_eq!(s, Settings::default());
        s.save(&path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("auto_add"), "{saved}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_broken_file_is_set_aside_not_overwritten() {
        let dir = scratch("broken");
        let path = dir.join("settings.json");
        std::fs::write(&path, "{ not json").unwrap();
        let (s, warning) = Settings::load(&path);
        assert_eq!(s, Settings::default());
        assert!(warning.unwrap().detail.contains("settings.json.bad"));
        assert_eq!(
            std::fs::read_to_string(dir.join("settings.json.bad")).unwrap(),
            "{ not json"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// An editor may save another encoding; each file set aside stays.
    #[test]
    fn whatever_cannot_be_read_is_set_aside_too() {
        let dir = scratch("encodings");
        let path = dir.join("settings.json");
        let json = r#"{ "version": 2, "episodes": 5, "download_dir": "D:\\影片" }"#;
        let utf16: Vec<u8> = json.encode_utf16().flat_map(u16::to_le_bytes).collect();
        std::fs::write(&path, &utf16).unwrap();
        let (s, warning) = Settings::load(&path);
        assert_eq!(s, Settings::default());
        assert!(warning.unwrap().detail.contains("settings.json.bad"));
        assert_eq!(std::fs::read(dir.join("settings.json.bad")).unwrap(), utf16);
        // The next save has nothing to write over.
        s.save(&path).unwrap();

        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let (_, warning) = Settings::load(&path);
        let detail = warning.unwrap().detail;
        assert!(detail.contains("settings.json (2).bad"), "{detail}");
        assert!(dir.join("settings.json (2).bad").is_dir() && !path.exists());

        std::fs::write(&path, format!("\u{feff}{json}")).unwrap();
        let (s, warning) = Settings::load(&path);
        assert!(warning.is_none(), "{warning:?}");
        assert_eq!(s.episodes, 5, "a byte order mark is no reason to refuse");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn hand_edited_values_are_pulled_into_range() {
        let s = Settings {
            episodes: 0,
            per_host: 500,
            volume: f32::NAN,
            template: " ".into(),
            quality: "8k please".into(),
            quiet_hours: Some([25, 8]),
            ..Settings::default()
        }
        .sanitized();
        assert_eq!((s.episodes, s.per_host), (1, 16));
        assert_eq!(s.volume, Settings::default().volume);
        assert_eq!(s.template, DEFAULT_TEMPLATE);
        assert_eq!(s.quality, "best");
        assert_eq!(s.quiet_hours, None);
    }
}
