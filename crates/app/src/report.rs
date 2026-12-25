//! A problem report: one text file with what someone helping needs, and
//! nothing they should not see. URLs are already redacted everywhere, and the
//! home folder (which names the user) becomes `~`.

use crate::places::Places;
use crate::settings::Settings;
use reelgene_core::engine::{JobView, Status};
use reelgene_core::resolver::Registry;
use std::fmt::Write;
use std::path::{Path, PathBuf};

const LOG_LINES: usize = 400;

pub fn build(
    places: &Places,
    settings: &Settings,
    ffmpeg: Option<&str>,
    jobs: &[JobView],
) -> String {
    let mut out = String::new();
    let now = jiff::Zoned::now();
    let _ = writeln!(out, "reelgene problem report");
    let _ = writeln!(out, "created    {}", now.strftime("%Y-%m-%d %H:%M:%S %:z"));
    let _ = writeln!(
        out,
        "version    {} ({} {})",
        crate::VERSION,
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let _ = writeln!(
        out,
        "mode       {}",
        if places.portable {
            "portable"
        } else {
            "installed"
        }
    );
    let _ = writeln!(out, "settings   {}", places.settings_file().display());
    let _ = writeln!(out, "queue      {}", places.queue_db().display());
    let _ = writeln!(out, "ffmpeg     {}", ffmpeg.unwrap_or("not found"));
    let resolvers: Vec<_> = Registry::new().ids().collect();
    let _ = writeln!(out, "resolvers  {}", resolvers.join(", "));

    let _ = writeln!(out, "\n== settings");
    let _ = writeln!(
        out,
        "{}",
        serde_json::to_string_pretty(&shareable(settings)).unwrap_or_default()
    );

    let _ = writeln!(out, "\n== queue ({} jobs)", jobs.len());
    for job in jobs {
        let _ = writeln!(out, "[{}] {}  from {}", job.id.0, job.title, job.source);
        for ep in &job.episodes {
            let status = match &ep.status {
                Status::Failed { error } => format!("Failed: {error}"),
                Status::Done { .. } => "Done".into(),
                Status::Waiting { error, .. } => format!("Waiting: {error}"),
                other => format!("{other:?}"),
            };
            let _ = writeln!(out, "    #{:02} {status}", ep.index);
        }
    }

    browser_section(&mut out, &places.data_dir);

    let _ = writeln!(out, "\n== log (last {LOG_LINES} lines)");
    for line in crate::logging::recent(&crate::logging::dir(&places.data_dir), LOG_LINES) {
        let _ = writeln!(out, "{line}");
    }
    mask_home(&out, home().as_deref())
}

/// The native host's own lines, shown apart from the log's last lines.
const HOST_LINES: usize = 60;

/// Which program each browser starts for the extension, and what the
/// native host logged: "Error when communicating with the native messaging
/// host" is all a browser says.
fn browser_section(out: &mut String, data_dir: &Path) {
    use crate::browser::{self, Registration};
    let _ = writeln!(out, "\n== browser extension");
    let exe = browser::this_program();
    match &exe {
        Ok(exe) => {
            let _ = writeln!(out, "this program  {}", exe.display());
        }
        Err(e) => {
            let _ = writeln!(out, "this program  unknown: {e}");
        }
    }
    let this = |p: &Path| exe.as_ref().is_ok_and(|exe| browser::names_this(p, exe));
    match browser::status(data_dir) {
        Ok(status) => {
            let _ = writeln!(
                out,
                "extension     {} ({})",
                status.extension_dir.display(),
                if status.extension_current {
                    "this version"
                } else {
                    "OUT OF DATE or missing"
                }
            );
            for (name, r) in &status.browsers {
                let what = match r {
                    Registration::NoBrowser => continue,
                    Registration::Absent => "not set up".to_owned(),
                    Registration::Here => "starts this program".to_owned(),
                    Registration::Elsewhere(p) if this(p) => format!(
                        "starts this program by a \\\\?\\ path, which cmd.exe cannot start \
                         (rewritten at the window's next start): {}",
                        p.display()
                    ),
                    Registration::Elsewhere(p) if p.exists() => {
                        format!("starts ANOTHER reelgene: {}", p.display())
                    }
                    Registration::Elsewhere(p) => {
                        format!("starts a program that is GONE: {}", p.display())
                    }
                    Registration::Lost(f) => format!(
                        "names a host file that is GONE (a moved portable folder; \
                         pointed here at the window's next start): {}",
                        f.display()
                    ),
                };
                let _ = writeln!(out, "{name:<13} {what}");
            }
        }
        Err(e) => {
            let _ = writeln!(out, "cannot read the registrations: {e}");
        }
    }
    // From every day's file, not just the last lines: the window's own
    // lines soon bury the host's.
    let host = crate::logging::recent_matching(&crate::logging::dir(data_dir), HOST_LINES, |l| {
        l.contains(" reelgene::native: ")
    });
    let _ = writeln!(out, "\n== native host log (last {HOST_LINES} lines)");
    if host.is_empty() {
        // The host logs from 0.1.0-rc.21 on, and every start: none means
        // no browser started this reelgene, or an older one did.
        let _ = writeln!(out, "(none: no browser has started this program)");
    }
    for line in &host {
        let _ = writeln!(out, "{line}");
    }
}

/// `reelgene-report-20261019-140322.txt` in `dir`.
pub fn write(dir: &Path, text: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let name = jiff::Zoned::now()
        .strftime("reelgene-report-%Y%m%d-%H%M%S.txt")
        .to_string();
    let path = dir.join(name);
    std::fs::write(&path, text)?;
    Ok(path)
}

fn home() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

fn mask_home(text: &str, home: Option<&Path>) -> String {
    let Some(home) = home
        .map(|h| h.display().to_string())
        .filter(|h| h.len() > 1)
    else {
        return text.to_owned();
    };
    let mut masked = text.replace(&home, "~");
    // Settings JSON escapes backslashes in Windows paths.
    let escaped = home.replace('\\', "\\\\");
    if escaped != home {
        masked = masked.replace(&escaped, "~");
    }
    masked
}

/// Settings fit to share: a proxy's password stays home.
fn shareable(settings: &Settings) -> Settings {
    let proxy = match settings.proxy.parse::<reelgene_core::http::Proxy>() {
        Ok(p) => p.to_string(),
        Err(_) => "(not a proxy address)".to_owned(),
    };
    Settings {
        proxy,
        ..settings.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reelgene_core::engine::{EpisodeId, EpisodeView, JobId};

    fn places(root: &Path) -> Places {
        Places {
            portable: false,
            config_dir: root.join("cfg"),
            data_dir: root.join("data"),
            downloads: root.join("dl"),
            exe_dir: None,
            user_downloads: None,
        }
    }

    #[test]
    fn the_report_has_settings_queue_and_log_without_the_home_folder() {
        let root = std::env::temp_dir().join(format!("reelgene-report-{}", std::process::id()));
        let p = places(&root);
        let logs = crate::logging::dir(&p.data_dir);
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(
            logs.join("reelgene-2026-10-18.log"),
            "2026-10-18 09:00:00 INFO  reelgene::native: started: reelgene 0.1.0\n",
        )
        .unwrap();
        std::fs::write(
            logs.join("reelgene-2026-10-19.log"),
            "2026-10-19 11:59:00 WARN  reelgene::native: cannot answer the browser: broken pipe\n\
             2026-10-19 12:00:00 INFO  reelgene::queue: queue started\n",
        )
        .unwrap();
        let jobs = vec![JobView {
            note: Default::default(),
            items: reelgene_core::resolver::Items::Episodes,
            id: JobId(3),
            title: "劇".into(),
            source: "https://site.example/drama/1?…".into(),
            source_id: 1,
            out_dir: root.join("dl"),
            episodes: vec![EpisodeView {
                id: EpisodeId(7),
                index: 2,
                title: "第2集".into(),
                status: Status::Failed {
                    error: "HTTP 404 from https://cdn.example/a.ts".into(),
                },
            }],
        }];
        let text = build(&p, &Settings::default(), Some("ffmpeg 7.1"), &jobs);
        assert!(text.contains("ffmpeg     ffmpeg 7.1"));
        assert!(text.contains("\"episodes\": 2"), "settings are included");
        assert!(text.contains("[3] 劇  from https://site.example/drama/1?…"));
        assert!(text.contains("#02 Failed: HTTP 404"));
        assert!(text.contains("queue started"), "log lines are included");
        assert!(
            text.contains("== browser extension\nthis program  "),
            "{text}"
        );
        let host = text
            .split("== native host log")
            .nth(1)
            .and_then(|s| s.split("\n== ").next())
            .unwrap();
        assert!(
            host.contains("2026-10-18 09:00:00 INFO  reelgene::native: started")
                && host.contains("2026-10-19 11:59:00 WARN  reelgene::native: cannot answer"),
            "the host's lines, from every day: {host}"
        );
        assert!(!host.contains("queue started"), "{host}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_proxy_password_never_leaves_in_a_report() {
        let root = std::env::temp_dir().join(format!("reelgene-report-px-{}", std::process::id()));
        let settings = Settings {
            proxy: "socks5h://roger:hunter2@10.0.0.2:1080".into(),
            ..Settings::default()
        };
        let text = build(&places(&root), &settings, None, &[]);
        assert!(
            !text.contains("hunter2") && !text.contains("roger:"),
            "{text}"
        );
        assert!(
            text.contains("socks5h://10.0.0.2:1080"),
            "where it goes is useful"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_home_folder_is_masked_in_both_spellings() {
        let text = "a /home/roger/Videos b";
        assert_eq!(
            mask_home(text, Some(Path::new("/home/roger"))),
            "a ~/Videos b"
        );
        let win = r#"C:\Users\roger\Downloads and "C:\\Users\\roger\\x""#;
        let masked = mask_home(win, Some(Path::new(r"C:\Users\roger")));
        assert!(!masked.contains("roger"), "{masked}");
        assert_eq!(mask_home(text, None), text);
    }
}
