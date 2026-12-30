//! The browser extension's other half: registering reelgene as its native
//! messaging host, and the messages the two exchange.
//!
//! Chromium browsers (Chrome, Edge, Brave, Vivaldi, Chromium) start the
//! program a host manifest names, with the calling extension's origin as its
//! first argument; Firefox passes the manifest's path and then the
//! extension's ID. Both talk over stdin and stdout: each message is a 32-bit
//! length in native byte order, then that much JSON. Only our extension may
//! call (`allowed_origins`, whose ID is fixed by the public key in its
//! manifest; Firefox's `allowed_extensions`, by the ID the manifest states),
//! and the program checks what it is given as well. Never a local HTTP
//! port: any web page can call one (see `handoff.rs`).
//!
//! The extension's files are built into the program and written out by
//! `install`, so the extension is always the program's own version; loading
//! it is the user's one step in the browser ("Load unpacked"). Each browser
//! gets a manifest with only the keys it knows: Chrome flags a Firefox key
//! such as `background.scripts` as an error on the extension's card, though
//! it works. Chrome's copy is the folder itself, Firefox's is in `firefox/`.
//!
//! From the browser come only a link, the page's title, and the Referer and
//! Origin its request carried: never cookies or authorization, which stay in
//! the browser and out of the queue.

use crate::handoff::{self, Given, GivenPost};
use crate::platform::{plain, plain_path};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use url::Url;

/// The host name the extension asks for (`HOST` in `extension/sniff.js`).
pub const HOST: &str = "io.github.ragnarokmin0714.reelgene";
/// Derived from the public key in `extension/manifest.json` (Chrome's).
pub const EXTENSION_ID: &str = "fdhdafcfibgpogbnmablonggapohkggm";
/// Firefox's name for the extension: `browser_specific_settings.gecko.id`
/// in `extension/manifest.firefox.json`.
pub const FIREFOX_ID: &str = "reelgene@ragnarokmin0714.github.io";
/// Where the extension's files are written, in the data folder.
pub const EXTENSION_DIR: &str = "browser-extension";
/// Firefox's copy, within that folder.
pub const FIREFOX_DIR: &str = "firefox";

/// What the browser passes as the first argument when it starts a host.
pub fn origin() -> String {
    format!("chrome-extension://{EXTENSION_ID}/")
}

macro_rules! embed {
    ($path:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../extension/",
            $path
        ))
    };
}

/// Chrome's manifest, which Edge, Brave, Vivaldi and Chromium read too.
const MANIFEST: &[u8] = embed!("manifest.json");
/// Firefox's manifest: the same extension, its own keys.
const FIREFOX_MANIFEST: &[u8] = embed!("manifest.firefox.json");

/// The extension's other files, the same for every browser: path within its
/// folder, bytes.
const FILES: &[(&str, &[u8])] = &[
    ("background.js", embed!("background.js")),
    ("sniff.js", embed!("sniff.js")),
    ("collect.js", embed!("collect.js")),
    ("pictures.js", embed!("pictures.js")),
    ("popup.html", embed!("popup.html")),
    ("popup.css", embed!("popup.css")),
    ("popup.js", embed!("popup.js")),
    (
        "_locales/en/messages.json",
        embed!("_locales/en/messages.json"),
    ),
    (
        "_locales/zh_TW/messages.json",
        embed!("_locales/zh_TW/messages.json"),
    ),
    ("icons/16.png", embed!("icons/16.png")),
    ("icons/32.png", embed!("icons/32.png")),
    ("icons/48.png", embed!("icons/48.png")),
    ("icons/128.png", embed!("icons/128.png")),
];

/// Everything written into the extension's folder: path within it, bytes.
/// Chrome's copy first, then Firefox's in `FIREFOX_DIR`.
pub fn extension() -> impl Iterator<Item = (String, Cow<'static, [u8]>)> {
    let files = |dir: String| {
        FILES
            .iter()
            .map(move |(path, bytes)| (format!("{dir}{path}"), Cow::Borrowed(*bytes)))
    };
    std::iter::once((
        "manifest.json".to_owned(),
        Cow::Owned(stamped(MANIFEST, Family::Chromium)),
    ))
    .chain(files(String::new()))
    .chain(std::iter::once((
        format!("{FIREFOX_DIR}/manifest.json"),
        Cow::Owned(stamped(FIREFOX_MANIFEST, Family::Firefox)),
    )))
    .chain(files(format!("{FIREFOX_DIR}/")))
}

/// The version both manifests hold in the source, replaced when written.
const VERSION_IN_SOURCE: &str = r#""version": "0.1.0","#;

/// A manifest as written: this program's version in it, so the browser's
/// Extensions page shows which one is loaded (Chrome shows `version_name`,
/// which Firefox does not know), and the popup can tell an extension left
/// unreloaded after an update (`extensionVersion` in `sniff.js`).
fn stamped(manifest: &[u8], family: Family) -> Vec<u8> {
    let text = std::str::from_utf8(manifest).expect("a UTF-8 manifest");
    let mut version = format!(r#""version": "{}","#, extension_version(crate::VERSION));
    if family == Family::Chromium {
        version.push_str(&format!("\n  \"version_name\": \"{}\",", crate::VERSION));
    }
    text.replacen(VERSION_IN_SOURCE, &version, 1).into_bytes()
}

/// This program's version as a manifest may spell it, one to four numbers:
/// a release candidate's number comes fourth (`0.1.0-rc.22` is
/// `0.1.0.22`), any other suffix is dropped. `extensionVersion` in
/// `extension/sniff.js` is its twin.
pub fn extension_version(program: &str) -> String {
    let Some((core, pre)) = program.split_once('-') else {
        return program.to_owned();
    };
    match pre.rsplit('.').next().and_then(|n| n.parse::<u16>().ok()) {
        Some(n) => format!("{core}.{n}"),
        None => core.to_owned(),
    }
}

/// Which kind of host manifest a browser reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Chromium,
    Firefox,
}

/// A browser reelgene can register with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Browser {
    pub name: &'static str,
    pub family: Family,
    /// Its folder on Linux: under `~/.config` for Chromium browsers, under
    /// the home folder for Firefox.
    #[cfg_attr(windows, allow(dead_code))]
    config: &'static str,
    /// Its key under `HKEY_CURRENT_USER` on Windows.
    #[cfg_attr(not(windows), allow(dead_code))]
    key: &'static str,
}

pub const BROWSERS: [Browser; 6] = [
    Browser {
        name: "Chrome",
        family: Family::Chromium,
        config: "google-chrome",
        key: r"Software\Google\Chrome",
    },
    Browser {
        name: "Edge",
        family: Family::Chromium,
        config: "microsoft-edge",
        key: r"Software\Microsoft\Edge",
    },
    Browser {
        name: "Firefox",
        family: Family::Firefox,
        config: ".mozilla",
        key: r"Software\Mozilla",
    },
    Browser {
        name: "Brave",
        family: Family::Chromium,
        config: "BraveSoftware/Brave-Browser",
        key: r"Software\BraveSoftware\Brave-Browser",
    },
    Browser {
        name: "Vivaldi",
        family: Family::Chromium,
        config: "vivaldi",
        key: r"Software\Vivaldi",
    },
    Browser {
        name: "Chromium",
        family: Family::Chromium,
        config: "chromium",
        key: r"Software\Chromium",
    },
];

/// Whether a browser would start this program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Registration {
    /// The browser is not there (no profile folder or key).
    NoBrowser,
    Absent,
    /// It starts this very program.
    Here,
    /// It starts another program: another copy of reelgene, or one that
    /// moved (a portable folder carried elsewhere).
    Elsewhere(PathBuf),
    /// Windows: the browser's key names a host file that is gone. reelgene
    /// writes that file to its data folder, which a portable copy carries
    /// along when it moves; the browser then says only "not found".
    Lost(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub extension_dir: PathBuf,
    /// The folder holds exactly this program's extension.
    pub extension_current: bool,
    pub browsers: Vec<(&'static str, Registration)>,
}

impl Status {
    pub fn any_registered(&self) -> bool {
        self.browsers.iter().any(|(_, r)| {
            matches!(
                r,
                Registration::Here | Registration::Elsewhere(_) | Registration::Lost(_)
            )
        })
    }
}

/// The host manifest naming `exe`, as a browser of `family` reads it.
pub fn manifest(exe: &Path, family: Family) -> String {
    let mut json = serde_json::json!({
        "name": HOST,
        "description": "reelgene: takes the video links the extension found",
        "path": exe,
        "type": "stdio",
    });
    match family {
        Family::Chromium => json["allowed_origins"] = serde_json::json!([origin()]),
        Family::Firefox => json["allowed_extensions"] = serde_json::json!([FIREFOX_ID]),
    }
    serde_json::to_string_pretty(&json).expect("plain JSON")
}

/// Whether the browser that started this program did so for our extension:
/// `args` are the program's arguments after its own name. Chromium passes
/// the extension's origin; Firefox the host manifest's path and the
/// extension's ID.
pub fn called_by_extension(args: &[String]) -> Option<&str> {
    match args {
        [origin, ..] if origin.starts_with("chrome-extension://") => Some(origin),
        [manifest, id, ..] if manifest.ends_with(".json") && id.contains('@') => Some(id),
        _ => None,
    }
}

/// Whether `caller` (`called_by_extension`) is our extension.
pub fn is_ours(caller: &str) -> bool {
    caller == origin() || caller == FIREFOX_ID
}

/// Write the extension's files into `dir`, replacing older ones.
pub fn write_extension(dir: &Path) -> io::Result<()> {
    for (path, bytes) in extension() {
        let to = dir.join(path);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if std::fs::read(&to).ok().as_deref() != Some(&*bytes) {
            std::fs::write(&to, &bytes)?;
        }
    }
    Ok(())
}

fn extension_current(dir: &Path) -> bool {
    extension().all(|(path, bytes)| std::fs::read(dir.join(path)).ok().as_deref() == Some(&*bytes))
}

/// This program, as a browser should start it.
pub fn this_program() -> io::Result<PathBuf> {
    program_path(&std::env::current_exe()?)
}

/// `exe` as browsers are told to start it: canonical, so two spellings of
/// one copy compare equal, but never in the verbatim `\\?\` form
/// `canonicalize` gives on Windows. Chrome and Edge start a host through
/// cmd.exe (unless a policy says otherwise), and cmd.exe cannot start such
/// a path: it took the pipes, failed, and the browser said only "Error when
/// communicating with the native messaging host" (up to 0.1.0-rc.22).
pub fn program_path(exe: &Path) -> io::Result<PathBuf> {
    Ok(plain_path(exe.canonicalize()?))
}

/// What is registered now, for this program in `data_dir`.
pub fn status(data_dir: &Path) -> io::Result<Status> {
    let exe = this_program()?;
    let extension_dir = data_dir.join(EXTENSION_DIR);
    Ok(Status {
        extension_current: extension_current(&extension_dir),
        extension_dir,
        browsers: os::registrations(&exe)?,
    })
}

/// Write the extension and register this program with every browser that is
/// there; the browsers it was registered with.
pub fn install(data_dir: &Path) -> io::Result<Vec<&'static str>> {
    let exe = this_program()?;
    write_extension(&data_dir.join(EXTENSION_DIR))?;
    let done = os::register(data_dir, &exe, |_| true)?;
    if done.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no Chrome, Edge or Firefox (nor Brave, Vivaldi or Chromium) found for this user: open the browser once, then try again",
        ));
    }
    Ok(done)
}

/// Undo `install` for every browser that starts this program (or one that is
/// gone), and remove the extension's folder.
pub fn remove(data_dir: &Path) -> io::Result<Vec<&'static str>> {
    let exe = this_program()?;
    let done = os::unregister(data_dir, &exe)?;
    let dir = data_dir.join(EXTENSION_DIR);
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    Ok(done)
}

/// What `refresh` found to tell.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Refreshed {
    /// Browsers that start another reelgene that is still there (`others`).
    pub others: Vec<(&'static str, PathBuf)>,
    /// The extension's folder, when the browser has to load it again from
    /// there: registrations were moved here from a program or host file
    /// that is gone, and the folder lives inside this program's folder, so
    /// the one the browser loaded went with the old place (a portable copy
    /// moved).
    pub reload_from: Option<PathBuf>,
}

/// At start-up: once set up, keep it working. The extension's files follow
/// this program's version, and a registration whose program or host file
/// is gone (a portable folder that moved) or that names this one by the
/// verbatim path older versions wrote (`program_path`) is pointed here
/// (`stale`). One that starts another program that still exists is left
/// alone: that copy is someone's choice. Those are returned, for the window
/// to say so: an older copy left in a downloads folder keeps answering the
/// extension otherwise, unseen.
pub fn refresh(data_dir: &Path) -> io::Result<Refreshed> {
    let exe = this_program()?;
    let status = status(data_dir)?;
    if !status.any_registered() {
        return Ok(Refreshed::default());
    }
    if !status.extension_current {
        write_extension(&status.extension_dir)?;
    }
    let repoint: Vec<&str> = status
        .browsers
        .iter()
        .filter(|(_, r)| stale(r, &exe))
        .map(|(name, _)| *name)
        .collect();
    if !repoint.is_empty() {
        os::register(data_dir, &exe, |b| repoint.contains(&b.name))?;
    }
    Ok(Refreshed {
        others: others(&status, &exe),
        reload_from: carried(&status, &exe).then(|| status.extension_dir.clone()),
    })
}

/// A registration `refresh` points at this program.
fn stale(r: &Registration, exe: &Path) -> bool {
    match r {
        Registration::Elsewhere(p) => !p.exists() || names_this(p, exe),
        Registration::Lost(_) => true,
        Registration::NoBrowser | Registration::Absent | Registration::Here => false,
    }
}

/// Whether this program came from a place that is gone, with the extension's
/// folder inside its own folder: then the folder the browser loaded the
/// extension from is gone too. Not when only the program's name changed.
fn carried(status: &Status, exe: &Path) -> bool {
    let moved = status.browsers.iter().any(|(_, r)| match r {
        Registration::Elsewhere(p) => {
            let place = plain_path(p.clone());
            !p.exists() && !names_this(p, exe) && place.parent() != exe.parent()
        }
        Registration::Lost(_) => true,
        _ => false,
    });
    moved
        && exe
            .parent()
            .is_some_and(|dir| status.extension_dir.starts_with(dir))
}

/// What a browser's key that names the host file `file` is (Windows keeps
/// the file apart from the key): `Lost` when the file is gone.
#[cfg(any(windows, test))]
fn named_file(file: &Path, exe: &Path) -> Registration {
    match std::fs::read_to_string(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Registration::Lost(file.to_path_buf()),
        read => registration(read.ok(), exe),
    }
}

/// The browsers that start another reelgene that is still there.
pub fn others(status: &Status, exe: &Path) -> Vec<(&'static str, PathBuf)> {
    status
        .browsers
        .iter()
        .filter_map(|(name, r)| match r {
            Registration::Elsewhere(p) if p.exists() && !names_this(p, exe) => {
                Some((*name, p.clone()))
            }
            _ => None,
        })
        .collect()
}

/// Whether a manifest's `path` is `exe` in another spelling: the verbatim
/// one older versions wrote.
pub fn names_this(path: &Path, exe: &Path) -> bool {
    path.to_str()
        .and_then(plain)
        .is_some_and(|p| Path::new(&p) == exe)
}

/// The program a host manifest names, if it reads as ours.
fn manifest_program(text: &str) -> Option<PathBuf> {
    let json: serde_json::Value = serde_json::from_str(text).ok()?;
    (json["name"] == HOST).then(|| json["path"].as_str().map(PathBuf::from))?
}

fn registration(manifest: Option<String>, exe: &Path) -> Registration {
    match manifest.as_deref().and_then(manifest_program) {
        None => Registration::Absent,
        Some(p) if p == exe => Registration::Here,
        Some(p) => Registration::Elsewhere(p),
    }
}

#[cfg(not(windows))]
mod os {
    //! Linux: one manifest file per browser in its profile folder.

    use super::*;

    pub fn registrations(exe: &Path) -> io::Result<Vec<(&'static str, Registration)>> {
        registrations_in(&Roots::here()?, exe)
    }

    pub fn register(
        _data_dir: &Path,
        exe: &Path,
        which: impl Fn(&Browser) -> bool,
    ) -> io::Result<Vec<&'static str>> {
        register_in(&Roots::here()?, exe, which)
    }

    pub fn unregister(_data_dir: &Path, exe: &Path) -> io::Result<Vec<&'static str>> {
        unregister_in(&Roots::here()?, exe)
    }

    /// Where browsers keep their profiles: Chromium's under the config
    /// folder, Firefox's under the home folder.
    pub(super) struct Roots {
        pub config: PathBuf,
        pub home: PathBuf,
    }

    impl Roots {
        fn here() -> io::Result<Self> {
            let abs = |k: &str| {
                std::env::var_os(k)
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
            };
            let home = abs("HOME")
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home folder"))?;
            Ok(Self {
                config: abs("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config")),
                home,
            })
        }

        /// The browser's own folder, there once it has run.
        fn profile(&self, b: &Browser) -> PathBuf {
            match b.family {
                Family::Chromium => self.config.join(b.config),
                Family::Firefox => self.home.join(b.config),
            }
        }

        fn file(&self, b: &Browser) -> PathBuf {
            let dir = match b.family {
                Family::Chromium => "NativeMessagingHosts",
                Family::Firefox => "native-messaging-hosts",
            };
            self.profile(b).join(dir).join(format!("{HOST}.json"))
        }
    }

    pub(super) fn registrations_in(
        roots: &Roots,
        exe: &Path,
    ) -> io::Result<Vec<(&'static str, Registration)>> {
        Ok(BROWSERS
            .iter()
            .map(|b| {
                let state = if roots.profile(b).is_dir() {
                    registration(std::fs::read_to_string(roots.file(b)).ok(), exe)
                } else {
                    Registration::NoBrowser
                };
                (b.name, state)
            })
            .collect())
    }

    pub(super) fn register_in(
        roots: &Roots,
        exe: &Path,
        which: impl Fn(&Browser) -> bool,
    ) -> io::Result<Vec<&'static str>> {
        let mut done = Vec::new();
        for b in BROWSERS.iter().filter(|b| which(b)) {
            if !roots.profile(b).is_dir() {
                continue;
            }
            let to = roots.file(b);
            std::fs::create_dir_all(to.parent().expect("has a parent"))?;
            std::fs::write(&to, manifest(exe, b.family))?;
            done.push(b.name);
        }
        Ok(done)
    }

    pub(super) fn unregister_in(roots: &Roots, exe: &Path) -> io::Result<Vec<&'static str>> {
        let mut done = Vec::new();
        for (b, (_, state)) in BROWSERS.iter().zip(registrations_in(roots, exe)?) {
            let ours = match state {
                Registration::Here => true,
                Registration::Elsewhere(p) => !p.exists(),
                Registration::Lost(_) => true,
                Registration::Absent | Registration::NoBrowser => false,
            };
            if ours {
                std::fs::remove_file(roots.file(b))?;
                done.push(b.name);
            }
        }
        Ok(done)
    }
}

#[cfg(windows)]
mod os {
    //! Windows: one manifest file in the data folder, named by a key per
    //! browser under HKEY_CURRENT_USER.

    use super::*;
    use windows_registry::CURRENT_USER;

    fn key(b: &Browser) -> String {
        format!(r"{}\NativeMessagingHosts\{HOST}", b.key)
    }

    /// One file per family: Firefox reads another key than Chromium.
    fn manifest_file(data_dir: &Path, family: Family) -> PathBuf {
        match family {
            Family::Chromium => data_dir.join(format!("{HOST}.json")),
            Family::Firefox => data_dir.join(format!("{HOST}.firefox.json")),
        }
    }

    fn installed(b: &Browser) -> bool {
        CURRENT_USER.open(b.key).is_ok()
    }

    fn named(b: &Browser) -> Option<PathBuf> {
        CURRENT_USER
            .open(key(b))
            .and_then(|k| k.get_string(""))
            .ok()
            .map(PathBuf::from)
    }

    pub fn registrations(exe: &Path) -> io::Result<Vec<(&'static str, Registration)>> {
        Ok(BROWSERS
            .iter()
            .map(|b| {
                let state = match named(b) {
                    Some(file) => named_file(&file, exe),
                    None if installed(b) => Registration::Absent,
                    None => Registration::NoBrowser,
                };
                (b.name, state)
            })
            .collect())
    }

    pub fn register(
        data_dir: &Path,
        exe: &Path,
        which: impl Fn(&Browser) -> bool,
    ) -> io::Result<Vec<&'static str>> {
        std::fs::create_dir_all(data_dir)?;
        let mut done = Vec::new();
        for b in BROWSERS.iter().filter(|b| which(b) && installed(b)) {
            let file = manifest_file(data_dir, b.family);
            std::fs::write(&file, manifest(exe, b.family))?;
            CURRENT_USER
                .create(key(b))
                .and_then(|k| k.set_string("", file.to_string_lossy()))
                .map_err(io::Error::other)?;
            done.push(b.name);
        }
        Ok(done)
    }

    pub fn unregister(data_dir: &Path, exe: &Path) -> io::Result<Vec<&'static str>> {
        let mut done = Vec::new();
        for (b, (_, state)) in BROWSERS.iter().zip(registrations(exe)?) {
            let ours = match state {
                Registration::Here => true,
                Registration::Elsewhere(p) => !p.exists(),
                Registration::Lost(_) => true,
                Registration::Absent | Registration::NoBrowser => false,
            };
            if ours {
                CURRENT_USER.remove_tree(key(b)).map_err(io::Error::other)?;
                done.push(b.name);
            }
        }
        // A file goes once no browser names it any more.
        let left = registrations(exe)?;
        for family in [Family::Chromium, Family::Firefox] {
            let named = BROWSERS
                .iter()
                .zip(&left)
                .any(|(b, (_, r))| b.family == family && *r == Registration::Here);
            if !named {
                let _ = std::fs::remove_file(manifest_file(data_dir, family));
            }
        }
        Ok(done)
    }
}

// ---- Messages ----

/// Messages from the extension are a few links; anything larger is not ours.
pub const MAX_MESSAGE: usize = 64 * 1024;
/// A page title longer than this is cut: it only names the download.
const MAX_TITLE: usize = 200;
/// A post's page often has the whole caption for a title, and the title
/// names a folder and every picture in it.
const MAX_POST_TITLE: usize = 60;

/// One message, or `None` when the browser closed the pipe between messages.
pub fn read_message(r: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_ne_bytes(len) as usize;
    if len > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "message too large",
        ));
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    Ok(Some(body))
}

pub fn write_message(w: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    let body = serde_json::to_vec(value).map_err(io::Error::other)?;
    let len = u32::try_from(body.len()).map_err(io::Error::other)?;
    w.write_all(&len.to_ne_bytes())?;
    w.write_all(&body)?;
    w.flush()
}

#[derive(Deserialize)]
struct Envelope {
    v: u32,
    #[serde(flatten)]
    ask: Ask,
}

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "lowercase")]
enum Ask {
    Hello,
    Add {
        links: Vec<Seen>,
    },
    Measure {
        links: Vec<Seen>,
    },
    Post {
        page: String,
        #[serde(default)]
        title: Option<String>,
        links: Vec<Seen>,
    },
    Offer {
        token: String,
        #[serde(default)]
        title: Option<String>,
        links: Vec<Seen>,
    },
}

/// A link as the extension saw it.
#[derive(Deserialize)]
struct Seen {
    url: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    referer: Option<String>,
    #[serde(default)]
    origin: Option<String>,
}

/// A message that passed the checks.
#[derive(Debug, Clone, PartialEq)]
pub enum Asked {
    /// Is reelgene there, and running?
    Hello,
    /// Download these.
    Add(Vec<Given>),
    /// How long do these playlists play, and which look like adverts?
    Measure(Vec<handoff::Link>),
    /// Download these pictures of one post, as one job.
    Post(GivenPost),
    /// What a tab reelgene opened turned up (`awaiting.rs`), sent by
    /// itself: only for a tab whose address carries reelgene's token.
    Offer(handoff::Offer),
}

/// Playlists measured at once: the popup asks for the ones it lists.
pub const MAX_MEASURE: usize = 20;

pub fn parse(message: &[u8]) -> Result<Asked, String> {
    let envelope: Envelope =
        serde_json::from_slice(message).map_err(|_| "not a reelgene message".to_owned())?;
    if envelope.v != 1 {
        return Err(format!("unsupported message version {}", envelope.v));
    }
    match envelope.ask {
        Ask::Hello => Ok(Asked::Hello),
        Ask::Add { links } => {
            if links.is_empty() || links.len() > handoff::MAX_URLS {
                return Err("no links, or too many".into());
            }
            let links: Vec<Given> = links.into_iter().map(given).collect();
            // The hand-off's own checks, so a link refused there is refused here
            // too, before anything is queued.
            for link in &links {
                handoff::check_link(link.clone())?;
            }
            Ok(Asked::Add(links))
        }
        Ask::Measure { links } => {
            if links.is_empty() || links.len() > MAX_MEASURE {
                return Err("no links, or too many".into());
            }
            let links = links
                .into_iter()
                .map(|seen| handoff::check_link(given(seen)))
                .collect::<Result<_, _>>()?;
            Ok(Asked::Measure(links))
        }
        Ask::Post { page, title, links } => {
            let title = title.map(|t| {
                let short: String = one_line(&t).trim().chars().take(MAX_POST_TITLE).collect();
                short.trim_end().to_owned()
            });
            let post = GivenPost {
                page,
                title,
                pictures: links.into_iter().map(given).collect(),
            };
            handoff::check_post(post.clone())?;
            Ok(Asked::Post(post))
        }
        Ask::Offer {
            token,
            title,
            links,
        } => {
            let title = title.as_deref().map(short_title);
            let links = links.into_iter().map(given).collect();
            handoff::check_offer(token, title, links).map(Asked::Offer)
        }
    }
}

/// What reelgene makes of one playlist the extension found (`sift`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Judged {
    /// How long it plays, when it could be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secs: Option<f64>,
    pub live: bool,
    /// `video`, `version`, `short`, `advert` or `unknown`.
    pub verdict: &'static str,
    /// For a version: the index of the link it is a version of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub of: Option<usize>,
    /// For an advert: what gave it away, its network's host or a word in
    /// its address.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<&'static str>,
}

/// One playlist read takes no longer than this: the popup is waiting.
const MEASURE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

/// Fetch each playlist with the headers its page sent, and judge them
/// together as a page's scripts are judged.
pub async fn measure(http: &reelgene_core::http::Http, links: &[handoff::Link]) -> Vec<Judged> {
    use reelgene_core::sift::{self, Verdict};
    let cancel = tokio_util::sync::CancellationToken::new();
    let measured = futures::future::join_all(links.iter().map(|l| async {
        if !may_measure(l) {
            return None;
        }
        let read = sift::measure(http, &l.url, &l.headers, &cancel);
        tokio::time::timeout(MEASURE_TIMEOUT, read)
            .await
            .ok()
            .and_then(Result::ok)
    }))
    .await;
    let pairs: Vec<_> = links.iter().map(|l| &l.url).zip(measured).collect();
    sift::judge(&pairs)
        .into_iter()
        .zip(&pairs)
        .map(|(verdict, (url, m))| {
            let (verdict, of, why) = match verdict {
                Verdict::Video => ("video", None, None),
                Verdict::Version(of) => ("version", Some(of), None),
                Verdict::Short => ("short", None, None),
                Verdict::Advert => ("advert", None, sift::advert_mark(url)),
                Verdict::Unknown => ("unknown", None, None),
            };
            Judged {
                secs: m.as_ref().map(|m| m.secs),
                live: m.as_ref().is_some_and(|m| m.live),
                verdict,
                of,
                why,
            }
        })
        .collect()
}

/// Whether a link is fetched to be measured. Nobody clicked anything for
/// that, so a public page's word never sends reelgene into the local network
/// (the engine's guard, `net::may_follow`): a link on it with a public
/// Referer is left unmeasured.
fn may_measure(link: &handoff::Link) -> bool {
    link.headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("referer"))
        .and_then(|(_, value)| Url::parse(value).ok())
        .is_none_or(|from| reelgene_core::net::may_follow(&from, &link.url))
}

fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// A page's title as the hand-off takes it.
fn short_title(title: &str) -> String {
    one_line(title).chars().take(MAX_TITLE).collect()
}

fn given(seen: Seen) -> Given {
    let web = |raw: &str| {
        Url::parse(raw)
            .ok()
            .filter(|u| matches!(u.scheme(), "http" | "https") && u.host().is_some())
    };
    let mut headers = Vec::new();
    if let Some(mut referer) = seen.referer.as_deref().and_then(web) {
        referer.set_fragment(None);
        headers.push(("Referer".to_owned(), referer.to_string()));
    }
    // An Origin is a scheme, host and port, nothing more ("null" is dropped).
    if let Some(raw) = seen.origin.as_deref()
        && web(raw).is_some_and(|u| u.path() == "/" && u.query().is_none())
    {
        headers.push(("Origin".to_owned(), raw.trim_end_matches('/').to_owned()));
    }
    Given {
        url: seen.url,
        title: seen.title.as_deref().map(short_title),
        headers,
    }
}

/// The reply to every message.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Answer {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<&'static str>,
    /// Where this program is, for the popup to remember and show once the
    /// browser can no longer find it (moved). It stays on this machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// A reelgene was running (and took the links), or not (they were kept
    /// for its window, or queued where it has none).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running: Option<bool>,
    /// Links queued: in a terminal's reelgene, or for its next start in a
    /// program built without the window.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued: Option<usize>,
    /// Links kept to be named when the window opens (`to_name`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting: Option<usize>,
    /// The window was started for them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub starting: Option<bool>,
    /// Answers `measure`, one for each link, in order.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measured: Option<Vec<Judged>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Answer {
    pub fn refused(why: impl Into<String>) -> Self {
        Self {
            error: Some(why.into()),
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_extension_and_the_program_agree() {
        let manifest: serde_json::Value = serde_json::from_slice(MANIFEST).unwrap();
        // Chromium's extension ID: the first 128 bits of the key's SHA-256,
        // written with the letters a to p.
        let key = base64(manifest["key"].as_str().unwrap());
        let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &key);
        let id: String = digest.as_ref()[..16]
            .iter()
            .flat_map(|b| [b >> 4, b & 15])
            .map(|n| char::from(b'a' + n))
            .collect();
        assert_eq!(id, EXTENSION_ID);
        let firefox: serde_json::Value = serde_json::from_slice(FIREFOX_MANIFEST).unwrap();
        assert_eq!(
            firefox["browser_specific_settings"]["gecko"]["id"],
            FIREFOX_ID
        );
        let sniff =
            std::str::from_utf8(FILES.iter().find(|(p, _)| *p == "sniff.js").unwrap().1).unwrap();
        assert!(
            sniff.contains(&format!("\"{HOST}\"")),
            "the extension asks for HOST"
        );
        // Every file built in is one of the extension's, and the pages the
        // manifests name are among them.
        for (path, _) in FILES {
            assert!(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../extension")
                    .join(path)
                    .is_file()
            );
        }
        for page in ["background.js", "popup.html"] {
            assert!(FILES.iter().any(|(p, _)| *p == page));
        }
        let written: Vec<String> = extension().map(|(path, _)| path).collect();
        assert!(written.contains(&"manifest.json".to_owned()));
        assert!(written.contains(&format!("{FIREFOX_DIR}/manifest.json")));
        assert!(written.contains(&format!("{FIREFOX_DIR}/background.js")));
    }

    /// The two manifests are one extension: they differ only in the keys a
    /// single browser reads, and each has no key meant for the other, which
    /// Chrome shows as an error on the extension's card.
    #[test]
    fn the_manifests_differ_only_by_browser() {
        let mut chrome: serde_json::Value = serde_json::from_slice(MANIFEST).unwrap();
        let mut firefox: serde_json::Value = serde_json::from_slice(FIREFOX_MANIFEST).unwrap();
        assert_eq!(
            chrome["background"],
            serde_json::json!({ "service_worker": "background.js", "type": "module" })
        );
        assert_eq!(
            firefox["background"],
            serde_json::json!({ "scripts": ["background.js"], "type": "module" })
        );
        let chrome = chrome.as_object_mut().unwrap();
        let firefox = firefox.as_object_mut().unwrap();
        for key in ["background", "key", "minimum_chrome_version"] {
            chrome.remove(key);
        }
        for key in ["background", "browser_specific_settings"] {
            firefox.remove(key);
        }
        assert_eq!(chrome, firefox);
    }

    fn base64(s: &str) -> Vec<u8> {
        const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let (mut out, mut acc, mut bits) = (Vec::new(), 0u32, 0);
        for c in s.bytes().filter(|c| *c != b'=') {
            let v = ABC.iter().position(|a| *a == c).expect("base64") as u32;
            acc = (acc << 6) | v;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
                acc &= (1 << bits) - 1;
            }
        }
        out
    }

    #[test]
    fn a_post_brings_its_pictures_under_a_short_name() {
        let message = |title: &str| {
            serde_json::to_vec(&serde_json::json!({
                "v": 1, "cmd": "post",
                "page": "https://site.example/p/1",
                "title": title,
                "links": [{
                    "url": "https://cdn.example/1.jpg?sig=a",
                    "referer": "https://site.example/",
                }],
            }))
            .unwrap()
        };
        let read = |title: &str| match parse(&message(title)) {
            Ok(Asked::Post(post)) => post,
            other => panic!("{other:?}"),
        };
        let post = read("Spring\nin Kyoto");
        assert_eq!(post.title.as_deref(), Some("Spring in Kyoto"));
        assert_eq!(post.pictures[0].headers[0].0, "Referer");
        // The whole caption, as such pages are titled.
        let long = read(&"春".repeat(200)).title.unwrap();
        assert_eq!(long.chars().count(), MAX_POST_TITLE);
    }

    #[test]
    fn messages_are_framed_by_their_length() {
        let mut pipe = Vec::new();
        write_message(&mut pipe, &Answer::refused("no")).unwrap();
        let mut r = pipe.as_slice();
        let body = read_message(&mut r).unwrap().unwrap();
        assert_eq!(body, br#"{"ok":false,"error":"no"}"#);
        assert_eq!(
            read_message(&mut r).unwrap(),
            None,
            "closed between messages"
        );

        let mut huge = ((MAX_MESSAGE + 1) as u32).to_ne_bytes().to_vec();
        huge.extend([0; 16]);
        assert!(read_message(&mut huge.as_slice()).is_err());
        let cut = [5u32.to_ne_bytes().as_slice(), b"{}"].concat();
        assert!(
            read_message(&mut cut.as_slice()).is_err(),
            "cut mid-message"
        );
    }

    #[test]
    fn only_where_a_request_came_from_gets_through() {
        let asked = parse(
            br#"{"v":1,"cmd":"add","links":[{"url":"https://cdn.example/a.m3u8?sig=x",
                "title":"Show\n- Ep 1","referer":"https://site.example/watch#t=10",
                "origin":"https://site.example","cookie":"session=1"}]}"#,
        )
        .unwrap();
        let Asked::Add(links) = asked else {
            panic!("{asked:?}")
        };
        assert_eq!(links[0].title.as_deref(), Some("Show - Ep 1"));
        assert_eq!(
            links[0].headers,
            [
                (
                    "Referer".to_owned(),
                    "https://site.example/watch".to_owned()
                ),
                ("Origin".to_owned(), "https://site.example".to_owned()),
            ]
        );
        let odd = parse(
            br#"{"v":1,"cmd":"add","links":[{"url":"https://cdn.example/a.m3u8",
                "referer":"javascript:alert(1)","origin":"null"}]}"#,
        )
        .unwrap();
        assert_eq!(
            odd,
            Asked::Add(vec![Given::plain("https://cdn.example/a.m3u8")])
        );
        assert_eq!(parse(br#"{"v":1,"cmd":"hello"}"#), Ok(Asked::Hello));
        let Ok(Asked::Measure(links)) = parse(
            br#"{"v":1,"cmd":"measure","links":[{"url":"https://cdn.example/a.m3u8","referer":"https://site.example/w","cookie":"x"}]}"#,
        ) else {
            panic!("a measure message");
        };
        assert_eq!(
            links[0].headers,
            [("Referer".to_owned(), "https://site.example/w".to_owned())]
        );
        let many = format!(
            r#"{{"v":1,"cmd":"measure","links":[{}]}}"#,
            vec![r#"{"url":"https://cdn.example/a.m3u8"}"#; MAX_MEASURE + 1].join(",")
        );
        assert!(parse(many.as_bytes()).is_err());
        // An offer: its links become headers as any other's, never cookies.
        let token = "0123456789abcdef0123456789abcdef";
        let offer = format!(
            r#"{{"v":1,"cmd":"offer","token":"{token}","title":"A video","links":[{{"url":"https://cdn.example/a.m3u8","referer":"https://site.example/w","cookie":"x"}}]}}"#
        );
        let Ok(Asked::Offer(offer)) = parse(offer.as_bytes()) else {
            panic!("an offer");
        };
        assert_eq!(offer.token, token);
        assert_eq!(
            offer.links[0].headers,
            [("Referer".to_owned(), "https://site.example/w".to_owned())]
        );
        // Its title is a page's: whatever that holds, the links come through.
        let long = "字".repeat(MAX_TITLE + 200);
        for (sent, title) in [(r"two\nlines\t", "two lines"), (&long, &long[..600])] {
            let offer = format!(
                r#"{{"v":1,"cmd":"offer","token":"{token}","title":"{sent}","links":[{{"url":"https://cdn.example/a.m3u8"}}]}}"#
            );
            let Ok(Asked::Offer(offer)) = parse(offer.as_bytes()) else {
                panic!("an offer with the title {sent}");
            };
            assert_eq!(offer.title.as_deref(), Some(title));
        }
        assert!(
            parse(br#"{"v":1,"cmd":"measure","links":[{"url":"file:///etc/passwd"}]}"#).is_err()
        );
        for bad in [
            &br#"{"v":1,"cmd":"add","links":[{"url":"file:///etc/passwd"}]}"#[..],
            br#"{"v":1,"cmd":"add","links":[]}"#,
            br#"{"v":2,"cmd":"hello"}"#,
            br#"{"v":1,"cmd":"offer","token":"guessed","links":[{"url":"https://cdn.example/a.m3u8"}]}"#,
            br#"{"v":1,"cmd":"rm"}"#,
        ] {
            assert!(parse(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
    }

    /// Measuring is asked for by opening the popup, not by a click on a
    /// link: a public page cannot have reelgene fetch from the local network
    /// that way, while a page on it can.
    #[tokio::test]
    async fn a_public_page_never_has_the_local_network_measured() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", server.local_addr().unwrap());
        let asked = std::sync::Arc::new(AtomicUsize::new(0));
        let count = std::sync::Arc::clone(&asked);
        tokio::spawn(async move {
            while let Ok((mut conn, _)) = server.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = conn.read(&mut buf).await;
                let body = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\na.ts\n#EXT-X-ENDLIST\n";
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = conn.write_all(reply.as_bytes()).await;
            }
        });
        let link = |referer: &str| handoff::Link {
            url: Url::parse(&format!("{at}/v/index.m3u8")).unwrap(),
            title: None,
            headers: vec![("Referer".to_owned(), referer.to_owned())],
        };
        let http =
            reelgene_core::http::Http::new(reelgene_core::http::HttpConfig::default()).unwrap();
        let public = measure(&http, &[link("https://site.example/watch")]).await;
        assert_eq!((public[0].verdict, public[0].secs), ("unknown", None));
        assert_eq!(asked.load(Ordering::SeqCst), 0);
        let local = measure(&http, &[link(&format!("{at}/watch"))]).await;
        assert_eq!((local[0].verdict, local[0].secs), ("video", Some(6.0)));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_manifest_names_this_program_for_our_extension_only() {
        let exe = Path::new("/opt/reelgene/reelgene");
        let firefox: serde_json::Value =
            serde_json::from_str(&manifest(exe, Family::Firefox)).unwrap();
        assert_eq!(
            firefox["allowed_extensions"],
            serde_json::json!([FIREFOX_ID])
        );
        assert!(firefox.get("allowed_origins").is_none());
        let text = manifest(exe, Family::Chromium);
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["type"], "stdio");
        assert_eq!(json["allowed_origins"], serde_json::json!([origin()]));
        assert!(json.get("allowed_extensions").is_none());
        assert_eq!(manifest_program(&text).as_deref(), Some(exe));
        assert_eq!(registration(Some(text.clone()), exe), Registration::Here);
        assert_eq!(
            registration(Some(text), Path::new("/elsewhere/reelgene")),
            Registration::Elsewhere(exe.to_path_buf())
        );
        assert_eq!(registration(Some("{}".into()), exe), Registration::Absent);
    }

    /// A portable copy carries its data folder, and with it the host file
    /// Windows' key names: the key is ours and dead, pointed here at the
    /// next start, and the extension's folder went with the old place.
    #[test]
    fn a_host_file_carried_away_is_pointed_here_again() {
        let root = std::env::temp_dir().join(format!("rg-lost-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let here = root.join("new").join("reelgene.exe");
        let file = root.join("old").join("data").join(format!("{HOST}.json"));
        assert_eq!(named_file(&file, &here), Registration::Lost(file.clone()));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, manifest(&here, Family::Chromium)).unwrap();
        assert_eq!(named_file(&file, &here), Registration::Here);
        std::fs::write(&file, "not ours").unwrap();
        assert_eq!(named_file(&file, &here), Registration::Absent);

        let lost = Registration::Lost(file.clone());
        let gone = Registration::Elsewhere(root.join("old").join("reelgene.exe"));
        std::fs::write(root.join("other.exe"), "").unwrap();
        let other = Registration::Elsewhere(root.join("other.exe"));
        assert!(stale(&lost, &here) && stale(&gone, &here));
        assert!(!stale(&other, &here), "another copy is someone's choice");
        assert!(!stale(&Registration::Here, &here) && !stale(&Registration::Absent, &here));

        let status = |extension_dir: PathBuf, r: &Registration| Status {
            extension_dir,
            extension_current: true,
            browsers: vec![("Chrome", r.clone()), ("Firefox", Registration::NoBrowser)],
        };
        let beside = root.join("new").join("data").join(EXTENSION_DIR);
        assert!(status(beside.clone(), &lost).any_registered());
        assert!(carried(&status(beside.clone(), &lost), &here));
        assert!(carried(&status(beside.clone(), &gone), &here));
        // Data kept apart from the program (not portable): the folder the
        // browser loaded did not move.
        let apart = root.join("appdata").join(EXTENSION_DIR);
        assert!(!carried(&status(apart, &gone), &here));
        assert!(!carried(&status(beside.clone(), &other), &here));
        assert!(!carried(
            &status(beside.clone(), &Registration::Here),
            &here
        ));
        // Renamed where it is: pointed here, and the folder is still there.
        let renamed = Registration::Elsewhere(here.with_file_name("reelgene-windows-x64.exe"));
        assert!(stale(&renamed, &here));
        assert!(!carried(&status(beside, &renamed), &here));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(not(windows))]
    #[test]
    fn registering_writes_only_where_a_browser_is() {
        let root = std::env::temp_dir().join(format!("rg-browser-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let config = root.join("config");
        let roots = os::Roots {
            config: config.clone(),
            home: root.join("home"),
        };
        std::fs::create_dir_all(config.join("google-chrome")).unwrap();
        std::fs::create_dir_all(config.join("BraveSoftware/Brave-Browser")).unwrap();
        std::fs::create_dir_all(roots.home.join(".mozilla/firefox")).unwrap();
        let exe = root.join("reelgene");
        std::fs::write(&exe, "").unwrap();

        let done = os::register_in(&roots, &exe, |_| true).unwrap();
        assert_eq!(done, ["Chrome", "Firefox", "Brave"]);
        assert!(
            !config.join("microsoft-edge").exists(),
            "no browser, no folder"
        );
        let firefox = roots
            .home
            .join(format!(".mozilla/native-messaging-hosts/{HOST}.json"));
        let text = std::fs::read_to_string(&firefox).unwrap();
        assert!(text.contains(FIREFOX_ID), "{text}");
        let states = os::registrations_in(&roots, &exe).unwrap();
        assert_eq!(states[0], ("Chrome", Registration::Here));
        assert_eq!(states[1], ("Edge", Registration::NoBrowser));
        assert_eq!(states[2], ("Firefox", Registration::Here));

        // Another copy that still exists is left alone; a moved one is not.
        let other = root.join("other-reelgene");
        std::fs::write(&other, "").unwrap();
        let states = os::registrations_in(&roots, &other).unwrap();
        assert_eq!(states[0], ("Chrome", Registration::Elsewhere(exe.clone())));
        assert!(os::unregister_in(&roots, &other).unwrap().is_empty());
        std::fs::remove_file(&exe).unwrap();
        assert_eq!(
            os::unregister_in(&roots, &other).unwrap(),
            ["Chrome", "Firefox", "Brave"]
        );
        assert!(!firefox.exists());
        let states = os::registrations_in(&roots, &other).unwrap();
        assert_eq!(states[0], ("Chrome", Registration::Absent));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn only_another_copy_that_still_exists_is_told() {
        let root = std::env::temp_dir().join(format!("rg-others-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let old = root.join("old-reelgene");
        std::fs::write(&old, "").unwrap();
        let status = Status {
            extension_dir: root.clone(),
            extension_current: true,
            browsers: vec![
                ("Chrome", Registration::Elsewhere(old.clone())),
                ("Edge", Registration::Elsewhere(root.join("moved-away"))),
                ("Firefox", Registration::Here),
                ("Brave", Registration::Absent),
                ("Vivaldi", Registration::NoBrowser),
            ],
        };
        let exe = root.join("reelgene");
        assert_eq!(others(&status, &exe), [("Chrome", old)]);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_extension_carries_the_program_version_as_numbers() {
        for source in [MANIFEST, FIREFOX_MANIFEST] {
            let text = std::str::from_utf8(source).unwrap();
            assert_eq!(text.matches(VERSION_IN_SOURCE).count(), 1, "{text}");
        }
        // The same cases as `extensionVersion` in extension/test.
        for (program, extension) in [
            ("0.1.0", "0.1.0"),
            ("0.1.0-rc.22", "0.1.0.22"),
            ("0.2.0-rc.07", "0.2.0.7"),
            ("0.1.0-dev", "0.1.0"),
            ("0.1.0-rc.70000", "0.1.0"),
        ] {
            assert_eq!(extension_version(program), extension, "{program}");
        }
    }

    #[test]
    fn an_old_verbatim_registration_is_this_copy() {
        let exe = Path::new(r"C:\Users\r\reelgene.exe");
        assert!(names_this(Path::new(r"\\?\C:\Users\r\reelgene.exe"), exe));
        assert!(!names_this(
            Path::new(r"\\?\C:\Users\r\old\reelgene.exe"),
            exe
        ));
        assert!(!names_this(exe, exe), "the same spelling is Here, not this");
    }

    #[test]
    fn the_extension_is_written_out_and_kept_current() {
        let dir = std::env::temp_dir().join(format!("rg-ext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!extension_current(&dir));
        write_extension(&dir).unwrap();
        assert!(extension_current(&dir));
        let manifest = |path: &str| -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(dir.join(path)).unwrap()).unwrap()
        };
        let (chrome, firefox) = (manifest("manifest.json"), manifest("firefox/manifest.json"));
        let version = extension_version(crate::VERSION);
        assert_eq!(chrome["version"], version.as_str());
        assert_eq!(chrome["version_name"], crate::VERSION);
        assert_eq!(
            chrome["key"],
            serde_json::from_slice::<serde_json::Value>(MANIFEST).unwrap()["key"]
        );
        assert_eq!(firefox["version"], version.as_str());
        assert!(
            firefox.get("version_name").is_none(),
            "Firefox does not know it"
        );
        assert!(dir.join("firefox/_locales/zh_TW/messages.json").is_file());
        std::fs::write(dir.join("popup.js"), "old").unwrap();
        assert!(!extension_current(&dir));
        write_extension(&dir).unwrap();
        assert!(extension_current(&dir));
        std::fs::remove_dir_all(&dir).ok();
    }
}
