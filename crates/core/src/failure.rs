//! Why something failed, in a form a front end can put in its user's language.
//!
//! An [`Error`] says it in English, with what a report needs: the address, the
//! status, the path. Its kind is what a person needs: what went wrong and what
//! to do. The front end words the kind (`text.rs` in the window) and keeps the
//! detail at hand; the queue keeps both.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::Error;

/// Stored with a failed episode by these names: add, do not rename. A name
/// this build does not know reads as `Other`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureKind {
    /// No answer from the server at all.
    Network,
    NotFound,
    /// 401, 403, 410: a signature that lapsed, or a sign-in missing.
    Refused,
    /// 408, 425, 429, 5xx.
    Busy,
    Http,
    Playlist,
    /// A pasted playlist whose pieces have no address of their own.
    PastedRelative,
    Drm,
    Key,
    DiskFull,
    WebPage,
    TooLarge,
    LocalNetwork,
    NeedsFfmpeg,
    NeedsYtDlp,
    NoVideo,
    /// As above, and yt-dlp, which might find it, is not installed.
    NoVideoNoYtDlp,
    SignIn,
    /// Asked to sign in even with the imported cookies.
    CookiesRefused,
    /// There is a video, but only in a form reelgene does not download (a
    /// DASH manifest's pieces, RTMP).
    OtherFormat,
    YtDlp,
    Site,
    Unsupported,
    Untrusted,
    /// The queue cannot be read or written.
    Queue,
    NewerQueue,
    QueueSetAside,
    /// A file or folder of the user's.
    File,
    Bug,
    CookieFile,
    CookieJar,
    NameTaken,
    Gone,
    FfmpegArchive,
    FfmpegChanged,
    FfmpegOld,
    FfmpegBroken,
    /// Settings name a yt-dlp of their own, so reelgene fetches none.
    OwnYtDlp,
    WrongSystem,
    SettingsReset,
    SettingsFfmpeg,
    /// As above, and that setting has been cleared.
    SettingsFfmpegCleared,
    SettingsYtDlp,
    SettingsTools,
    SettingsProxy,
    NoBrowser,
    Running,
    Other,
}

impl FailureKind {
    pub(crate) fn name(self) -> String {
        match serde_json::to_value(self) {
            Ok(serde_json::Value::String(s)) => s,
            _ => String::new(),
        }
    }

    pub(crate) fn parse(name: Option<String>) -> Self {
        name.and_then(|n| serde_json::from_value(n.into()).ok())
            .unwrap_or(Self::Other)
    }
}

/// Shown as its detail, which is what logs, reports and the terminal say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub kind: FailureKind,
    pub detail: String,
}

impl Failure {
    pub fn new(kind: FailureKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }

    pub fn file(path: &std::path::Path, e: &std::io::Error) -> Self {
        Self::new(FailureKind::File, format!("{}: {e}", path.display()))
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.detail)
    }
}

impl From<&Error> for Failure {
    fn from(e: &Error) -> Self {
        Self::new(e.kind(), e.to_string())
    }
}

impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        Self::from(&e)
    }
}

/// For the terminal, whose commands fail with a line of text.
impl From<Failure> for String {
    fn from(f: Failure) -> Self {
        f.detail
    }
}

impl From<String> for Failure {
    fn from(detail: String) -> Self {
        Self::new(FailureKind::Other, detail)
    }
}

impl From<&str> for Failure {
    fn from(detail: &str) -> Self {
        detail.to_owned().into()
    }
}

impl Error {
    pub fn kind(&self) -> FailureKind {
        use FailureKind as K;
        match self {
            Error::Network(_) => K::Network,
            Error::Status { status, .. } => match status {
                404 => K::NotFound,
                401 | 403 | 410 => K::Refused,
                _ if self.is_transient() => K::Busy,
                _ => K::Http,
            },
            Error::Playlist(_) => K::Playlist,
            Error::Drm(_) => K::Drm,
            Error::Unsupported(_) => K::Unsupported,
            Error::Resolver { .. } => K::Site,
            Error::Decrypt(_) => K::Key,
            Error::Store(_) | Error::StoreDamaged(_) => K::Queue,
            Error::Io { source, .. } if source.kind() == std::io::ErrorKind::StorageFull => {
                K::DiskFull
            }
            Error::Io { .. } => K::File,
            Error::NotMedia(_) => K::WebPage,
            Error::DiskFull { .. } => K::DiskFull,
            Error::TooLarge(_) => K::TooLarge,
            Error::Missing(_) => K::NeedsYtDlp,
            Error::NeedsFfmpeg => K::NeedsFfmpeg,
            Error::Untrusted(_) => K::Untrusted,
            Error::Explained(kind, _) => *kind,
            Error::Cancelled | Error::Invalid(_) => K::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_is_told_apart_by_what_to_do_about_it() {
        let kind = |status| {
            Error::Status {
                status,
                url: "https://cdn.example/x".into(),
                retry_after: None,
            }
            .kind()
        };
        assert_eq!(kind(404), FailureKind::NotFound);
        assert_eq!(kind(403), FailureKind::Refused);
        assert_eq!(kind(410), FailureKind::Refused);
        assert_eq!(kind(429), FailureKind::Busy);
        assert_eq!(kind(503), FailureKind::Busy);
        assert_eq!(kind(416), FailureKind::Http);
    }

    #[test]
    fn a_kind_is_kept_by_name_and_an_unknown_one_reads_as_other() {
        assert_eq!(FailureKind::NoVideoNoYtDlp.name(), "no-video-no-yt-dlp");
        for kind in [FailureKind::Drm, FailureKind::NoVideoNoYtDlp] {
            assert_eq!(FailureKind::parse(Some(kind.name())), kind);
        }
        assert_eq!(
            FailureKind::parse(Some("from-a-newer-build".into())),
            FailureKind::Other
        );
        assert_eq!(FailureKind::parse(None), FailureKind::Other);
    }
}
