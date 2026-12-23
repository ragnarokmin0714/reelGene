//! The log file: what happened, for when something went wrong.
//!
//! One file a day in `<data>/logs/`, kept for two weeks and at most
//! `DAY_CAP` each. Everything written is
//! safe to share: the core only ever logs redacted URLs, the queue's events
//! carry redacted sources and already-redacted errors, and nothing from the
//! clipboard is logged at all.

use log::{Level, LevelFilter, Log, Metadata, Record};
use reelgene_core::engine::{Engine, Event, Status};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};
use tokio::sync::broadcast::error::RecvError;

const KEEP: Duration = Duration::from_secs(14 * 24 * 3600);
/// A day's file stops growing here, so a loop that logs every turn cannot
/// fill the disk: a busy day of downloads writes some tens of KiB.
const DAY_CAP: u64 = 10 * 1024 * 1024;
const QUEUE: &str = "reelgene::queue";

struct FileLog {
    dir: PathBuf,
    cap: u64,
    /// Today's file, reopened when the date changes.
    open: Mutex<Option<Today>>,
}

struct Today {
    day: String,
    file: File,
    /// Its size, as far as this process knows: native hosts append too.
    written: u64,
}

impl Log for FileLog {
    fn enabled(&self, m: &Metadata) -> bool {
        // Our own crates at info; the window toolkit only when something is wrong.
        if m.target().starts_with("reelgene") {
            m.level() <= Level::Info
        } else {
            m.level() <= Level::Warn
        }
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let now = jiff::Zoned::now();
        let day = now.strftime("%Y-%m-%d").to_string();
        let line = format!(
            "{} {:<5} {}: {}\n",
            // The date too: a problem report joins several days.
            now.strftime("%Y-%m-%d %H:%M:%S"),
            record.level(),
            record.target(),
            record.args()
        );
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if open.as_ref().is_none_or(|t| t.day != day) {
            // A window left open for weeks starts new days without starting
            // again, and `init` prunes only at start.
            prune(&self.dir, SystemTime::now());
            let path = self.dir.join(format!("reelgene-{day}.log"));
            *open = OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .ok()
                .map(|file| Today {
                    written: file.metadata().map_or(0, |m| m.len()),
                    day,
                    file,
                });
        }
        let Some(today) = open.as_mut() else {
            return;
        };
        if today.written >= self.cap {
            return;
        }
        let line = if today.written + line.len() as u64 > self.cap {
            today.written = self.cap;
            format!(
                "{} WARN  reelgene::log: today's log is full ({} MiB): nothing more is written until tomorrow\n",
                now.strftime("%Y-%m-%d %H:%M:%S"),
                self.cap / (1024 * 1024)
            )
        } else {
            today.written += line.len() as u64;
            line
        };
        let _ = today.file.write_all(line.as_bytes());
    }

    fn flush(&self) {
        if let Some(today) = self
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            let _ = today.file.flush();
        }
    }
}

pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join("logs")
}

/// Start logging to `<data_dir>/logs`. Once per process; later calls only prune.
pub fn init(data_dir: &Path) {
    let dir = dir(data_dir);
    let _ = std::fs::create_dir_all(&dir);
    prune(&dir, SystemTime::now());
    let logger = FileLog {
        dir,
        cap: DAY_CAP,
        open: Mutex::new(None),
    };
    if log::set_boxed_logger(Box::new(logger)).is_ok() {
        log::set_max_level(LevelFilter::Info);
        log_panics();
    }
}

/// A panic's message goes to stderr, which nobody sees: a browser keeps none
/// of it, and a window on Windows has none. Without this the window was just
/// gone, and a problem report said nothing of it.
fn log_panics() {
    let shown = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        log::error!("crashed ({}): {info}", thread.name().unwrap_or("unnamed"));
        log::logger().flush();
        shown(info);
    }));
}

fn log_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("reelgene-") && n.ends_with(".log"))
        })
        .collect();
    files.sort(); // the date in the name sorts them
    files
}

fn prune(dir: &Path, now: SystemTime) {
    for file in log_files(dir) {
        let old = std::fs::metadata(&file)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age > KEEP);
        if old {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// The last `n` lines that `keep` picks from all the log files (two weeks'),
/// oldest first.
pub fn recent_matching(dir: &Path, n: usize, keep: impl Fn(&str) -> bool) -> Vec<String> {
    let mut lines = VecDeque::with_capacity(n + 1);
    for file in log_files(dir) {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        for line in text.lines().filter(|l| keep(l)) {
            lines.push_back(line.to_owned());
            if lines.len() > n {
                lines.pop_front();
            }
        }
    }
    lines.into()
}

/// The last `n` lines of the newest log files, oldest first.
pub fn recent(dir: &Path, n: usize) -> Vec<String> {
    let mut lines = VecDeque::with_capacity(n + 1);
    let files = log_files(dir);
    for file in files.iter().skip(files.len().saturating_sub(3)) {
        let Ok(text) = std::fs::read_to_string(file) else {
            continue;
        };
        for line in text.lines() {
            lines.push_back(line.to_owned());
            if lines.len() > n {
                lines.pop_front();
            }
        }
    }
    lines.into()
}

/// Write the queue's events to the log for as long as the engine runs.
/// Call inside the tokio runtime.
pub fn follow(engine: &Engine) {
    let mut events = engine.subscribe();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(e) => record(&e),
                Err(RecvError::Lagged(n)) => log::warn!(target: QUEUE, "{n} events not logged"),
                Err(RecvError::Closed) => break,
            }
        }
    });
}

fn record(event: &Event) {
    match event {
        Event::Added(job) => log::info!(
            target: QUEUE,
            "job {} queued: {} ({} episodes) from {}",
            job.id.0,
            job.title,
            job.episodes.len(),
            job.source
        ),
        Event::Status {
            job,
            episode,
            status,
        } => {
            let who = format!("job {} episode {}", job.0, episode.0);
            match status {
                Status::Done { output } => {
                    log::info!(target: QUEUE, "{who}: done, {}", output.display())
                }
                Status::Failed { error } => log::warn!(target: QUEUE, "{who}: failed: {error}"),
                Status::Waiting { retry_in, error } => {
                    log::info!(target: QUEUE, "{who}: {error}; trying again in {retry_in:?}")
                }
                Status::Paused => log::info!(target: QUEUE, "{who}: paused"),
                // Queued, resolving, downloading, assembling: every few seconds.
                _ => {}
            }
        }
        Event::Notice {
            job,
            episode,
            notice,
        } => {
            log::info!(target: QUEUE, "job {} episode {}: {notice:?}", job.0, episode.0)
        }
        Event::Removed { job, episode } => {
            log::info!(target: QUEUE, "job {} episode {}: removed", job.0, episode.0)
        }
        Event::Renamed {
            job,
            episode,
            output,
            ..
        } => log::info!(
            target: QUEUE,
            "job {} episode {}: renamed to {}",
            job.0,
            episode.0,
            output.display()
        ),
        Event::Running(on) => {
            log::info!(target: QUEUE, "queue {}", if *on { "started" } else { "stopped" })
        }
        Event::Held(on) => log::info!(
            target: QUEUE,
            "{}",
            if *on {
                "outside the download hours: holding"
            } else {
                "download hours: released"
            }
        ),
        Event::Idle { done, failed } => {
            log::info!(target: QUEUE, "batch over: {done} done, {failed} failed")
        }
        // The engine logged it, with the episode.
        Event::NotSaved { .. } => {}
        Event::Progress(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("reelgene-logs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn recent_lines_come_from_the_newest_files_in_order() {
        let dir = scratch("recent");
        std::fs::write(dir.join("reelgene-2026-10-17.log"), "a\nb\n").unwrap();
        std::fs::write(dir.join("reelgene-2026-10-18.log"), "c\nd\n").unwrap();
        std::fs::write(dir.join("other.txt"), "x\n").unwrap();
        assert_eq!(recent(&dir, 3), ["b", "c", "d"]);
        assert_eq!(recent(&dir, 10), ["a", "b", "c", "d"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_crash_is_in_the_log() {
        let data = scratch("crash");
        init(&data);
        let crashed = std::thread::Builder::new()
            .name("window".into())
            .spawn(|| panic!("no such row"))
            .unwrap()
            .join();
        assert!(crashed.is_err());
        let text = recent(&dir(&data), 100).join("\n");
        assert!(
            text.contains("crashed (window)") && text.contains("no such row"),
            "{text}"
        );
        assert!(text.contains("logging.rs:"), "and where: {text}");
    }

    fn write(logger: &FileLog, text: &str) {
        logger.log(
            &Record::builder()
                .args(format_args!("{text}"))
                .level(Level::Info)
                .target("reelgene::test")
                .build(),
        );
    }

    #[test]
    fn a_day_stops_at_its_cap_and_a_new_day_prunes() {
        let dir = scratch("cap");
        let old = dir.join("reelgene-2026-01-01.log");
        std::fs::write(&old, "old\n").unwrap();
        File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(SystemTime::now() - KEEP - Duration::from_secs(3600))
            .unwrap();
        let logger = FileLog {
            dir: dir.clone(),
            cap: 300,
            open: Mutex::new(None),
        };
        // The first line opens today's file, which prunes as a new day does.
        write(&logger, "first");
        assert!(!old.exists(), "older than two weeks");
        for n in 0..20 {
            write(&logger, &format!("line {n} of a loop that logs every turn"));
        }
        logger.flush();
        let files = log_files(&dir);
        assert_eq!(files.len(), 1, "{files:?}");
        let text = std::fs::read_to_string(&files[0]).unwrap();
        assert!(text.len() <= 300 + 200, "{} bytes", text.len());
        assert_eq!(text.matches("today's log is full").count(), 1, "{text}");
        assert!(
            text.contains("first") && !text.contains("line 19"),
            "{text}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn only_old_log_files_are_pruned() {
        let dir = scratch("prune");
        std::fs::write(dir.join("reelgene-2026-10-18.log"), "x").unwrap();
        std::fs::write(dir.join("notes.txt"), "keep").unwrap();
        prune(&dir, SystemTime::now());
        assert_eq!(log_files(&dir).len(), 1, "fresh files stay");
        prune(&dir, SystemTime::now() + KEEP + Duration::from_secs(60));
        assert!(log_files(&dir).is_empty(), "two-week-old files go");
        assert!(dir.join("notes.txt").exists(), "nothing else is touched");
        std::fs::remove_dir_all(&dir).ok();
    }
}
