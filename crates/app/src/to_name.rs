//! Links the browser extension sent while no reelgene was running, kept
//! until a window opens to name them, as it does for one sent while it runs
//! (`handoff::Request::Download`), and posts' pictures (`Request::Post`).
//!
//! One small file a link or post in `<data>/to-name/`, written whole under a
//! temporary name and then renamed, so a window reading the folder never sees
//! half of one and two links sent at once never share a file. The native host
//! writes them and starts reelgene; the window reads them when it starts and
//! again whenever it is asked to come forward (a reelgene started while one
//! is still starting asks that), and removes each once its naming window
//! closes, added or cancelled. A reelgene quit before that shows it again.
//! The terminal's `reelgene run` queues them as they are, having nowhere to
//! name them.

use crate::handoff::{self, Given, GivenPost, Link, Post};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DIR: &str = "to-name";
/// A link kept longer than this has long stopped working: signed links last
/// hours.
const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Links kept at most; the oldest go first.
pub const MAX_KEPT: usize = 50;
/// A half-written file older than this was left by a host that stopped.
const STALE_PART: Duration = Duration::from_secs(60 * 60);

/// Links this process kept so far, for unique names.
static KEPT: AtomicU64 = AtomicU64::new(0);

/// What one file keeps, told apart by its fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Keep {
    Post(GivenPost),
    Link(Given),
}

/// The same, read back and checked.
#[derive(Debug, Clone, PartialEq)]
pub enum Kept {
    Post(Post),
    Link(Link),
}

pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join(DIR)
}

/// Keep `sent` to be named when a window opens.
pub fn keep(data_dir: &Path, sent: &[Keep]) -> io::Result<()> {
    let dir = dir(data_dir);
    std::fs::create_dir_all(&dir)?;
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    for one in sent {
        // In the order sent: the time first, then this process and its count,
        // so no two links share a name even within one millisecond.
        let n = KEPT.fetch_add(1, Ordering::Relaxed);
        let name = format!("{millis:015}-{:010}-{n:06}", std::process::id());
        let part = dir.join(format!(".{name}.part"));
        std::fs::write(&part, serde_json::to_vec(one).map_err(io::Error::other)?)?;
        std::fs::rename(&part, dir.join(format!("{name}.json")))?;
    }
    Ok(())
}

/// The links waiting, oldest first, each with its file for `done`. A file
/// too old, past `MAX_KEPT`, or holding nothing the hand-off would take is
/// removed instead.
pub fn waiting(data_dir: &Path) -> Vec<(PathBuf, Kept)> {
    let Ok(entries) = std::fs::read_dir(dir(data_dir)) else {
        return Vec::new();
    };
    let age = |path: &Path| {
        std::fs::metadata(path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .unwrap_or_default()
    };
    let mut files = Vec::new();
    for path in entries.filter_map(Result::ok).map(|e| e.path()) {
        match path.extension().and_then(|e| e.to_str()) {
            Some("json") => files.push(path),
            Some("part") if age(&path) > STALE_PART => done(&path),
            _ => {}
        }
    }
    files.sort();
    let excess = files.len().saturating_sub(MAX_KEPT);
    let mut out = Vec::new();
    for (i, path) in files.into_iter().enumerate() {
        match read(&path).filter(|_| i >= excess && age(&path) <= MAX_AGE) {
            Some(kept) => out.push((path, kept)),
            None => {
                log::warn!(
                    "dropped a link waiting to be named (too old, too many or unreadable): {}",
                    path.display()
                );
                done(&path);
            }
        }
    }
    out
}

fn read(path: &Path) -> Option<Kept> {
    let bytes = std::fs::read(path)
        .ok()
        .filter(|b| b.len() <= handoff::MAX_REQUEST)?;
    match serde_json::from_slice(&bytes).ok()? {
        Keep::Post(post) => handoff::check_post(post).ok().map(Kept::Post),
        Keep::Link(link) => handoff::check_link(link).ok().map(Kept::Link),
    }
}

/// The link in `path` was named, cancelled or dropped: it waits no more.
pub fn done(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("cannot remove {}: {e}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("reelgene-to-name-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn given(url: &str) -> Keep {
        Keep::Link(Given {
            url: url.into(),
            title: Some("《劇名》第5集".into()),
            headers: vec![("Referer".into(), "https://site.example/watch".into())],
        })
    }

    fn link(kept: &Kept) -> &Link {
        match kept {
            Kept::Link(link) => link,
            Kept::Post(post) => panic!("{post:?}"),
        }
    }

    #[test]
    fn a_post_is_kept_whole() {
        let home = home("post");
        let picture = |n| Given::plain(format!("https://cdn.example/{n}.jpg"));
        let post = GivenPost {
            page: "https://site.example/p/1".into(),
            title: Some("Spring".into()),
            pictures: vec![picture(2), picture(1)],
        };
        keep(&home, &[Keep::Post(post.clone())]).unwrap();
        let found = waiting(&home);
        assert_eq!(found[0].1, Kept::Post(handoff::check_post(post).unwrap()));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn links_wait_in_the_order_sent_until_done() {
        let home = home("order");
        assert!(waiting(&home).is_empty());
        keep(
            &home,
            &[
                given("https://cdn.example/1.m3u8"),
                given("https://cdn.example/2.m3u8"),
            ],
        )
        .unwrap();
        keep(&home, &[given("https://cdn.example/3.m3u8")]).unwrap();
        let found = waiting(&home);
        let urls: Vec<&str> = found.iter().map(|(_, l)| link(l).url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://cdn.example/1.m3u8",
                "https://cdn.example/2.m3u8",
                "https://cdn.example/3.m3u8"
            ]
        );
        assert_eq!(link(&found[0].1).title.as_deref(), Some("《劇名》第5集"));
        assert_eq!(
            link(&found[0].1).headers,
            [(
                "Referer".to_owned(),
                "https://site.example/watch".to_owned()
            )]
        );
        // Read again until done: a window quit before naming shows it again.
        assert_eq!(waiting(&home).len(), 3);
        done(&found[1].0);
        done(&found[1].0);
        assert_eq!(waiting(&home).len(), 2);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn what_the_hand_off_would_refuse_or_too_many_are_dropped() {
        let home = home("dropped");
        keep(&home, &[given("file:///etc/passwd")]).unwrap();
        std::fs::write(dir(&home).join("0-junk.json"), b"not json").unwrap();
        std::fs::write(dir(&home).join(".1-half.part"), b"{").unwrap();
        assert!(waiting(&home).is_empty());
        let left: Vec<_> = std::fs::read_dir(dir(&home)).unwrap().collect();
        assert_eq!(left.len(), 1, "only the fresh half-written file stays");

        let many: Vec<Keep> = (0..MAX_KEPT + 3)
            .map(|i| given(&format!("https://cdn.example/{i}.m3u8")))
            .collect();
        keep(&home, &many).unwrap();
        let found = waiting(&home);
        assert_eq!(found.len(), MAX_KEPT);
        assert_eq!(link(&found[0].1).url.as_str(), "https://cdn.example/3.m3u8");
        let _ = std::fs::remove_dir_all(&home);
    }
}
