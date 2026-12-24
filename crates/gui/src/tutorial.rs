//! The tutorial: one web page with its pictures in it, built into the
//! program, since Windows users get the executable alone. The window writes
//! it out and opens it in the browser; it needs no network, and is always
//! the program's own version.

use std::io;
use std::path::{Component, Path, PathBuf};

/// In Traditional Chinese only, which the English window says.
const PAGE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../docs/tutorial.html"
));
const FILE: &str = "reelgene-tutorial.html";

/// Write the page out, unless it is there already, and say where.
pub fn write(data_dir: &Path, downloads: &Path) -> io::Result<PathBuf> {
    let dir = folder(data_dir, downloads);
    std::fs::create_dir_all(dir)?;
    let file = dir.join(FILE);
    if std::fs::read(&file).ok().as_deref() != Some(PAGE) {
        std::fs::write(&file, PAGE)?;
    }
    // A portable copy's folder is a verbatim `\\?\` path on Windows, which
    // Explorer does not open.
    reelgene_app::browser::program_path(&file)
}

/// The data folder, unless it is hidden, as on Linux (`~/.local/share`):
/// a browser installed as a snap, Ubuntu's Firefox, may not read hidden
/// folders of the home folder. The download folder then.
fn folder<'a>(data_dir: &'a Path, downloads: &'a Path) -> &'a Path {
    let hidden = |p: &Path| {
        p.components().any(
            |c| matches!(c, Component::Normal(name) if name.to_string_lossy().starts_with('.')),
        )
    };
    if hidden(data_dir) && !hidden(downloads) {
        downloads
    } else {
        data_dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What stands between `before` and the next quote, everywhere in `text`.
    fn values<'a>(text: &'a str, before: &'a str) -> impl Iterator<Item = &'a str> {
        text.split(before)
            .skip(1)
            .map(|rest| rest.split('"').next().unwrap_or_default())
    }

    #[test]
    fn the_page_needs_nothing_from_outside_and_its_links_lead_somewhere() {
        let page = std::str::from_utf8(PAGE).unwrap();
        assert!(!page.contains("<link") && !page.contains("@import") && !page.contains("url("));
        let pictures: Vec<_> = values(page, " src=\"").collect();
        assert!(pictures.len() > 10, "{} pictures", pictures.len());
        for src in pictures {
            assert!(
                src.starts_with("data:image/webp;base64,"),
                "{}",
                &src[..src.len().min(60)]
            );
        }
        for href in values(page, " href=\"") {
            let id = href.strip_prefix('#').expect("a place in the page");
            assert!(page.contains(&format!(" id=\"{id}\"")), "no place {id}");
        }
    }

    #[test]
    fn a_hidden_folder_is_left_to_the_download_folder() {
        let at = |data: &str, downloads: &str| {
            folder(Path::new(data), Path::new(downloads))
                .to_str()
                .unwrap()
                .to_owned()
        };
        let videos = "/home/me/Downloads/reelgene";
        assert_eq!(at("/home/me/.local/share/reelgene", videos), videos);
        assert_eq!(at("/media/stick/data", videos), "/media/stick/data");
        assert_eq!(
            at("/home/me/.local/share/reelgene", "/home/me/.videos"),
            "/home/me/.local/share/reelgene"
        );
    }

    #[test]
    fn an_older_page_is_replaced() {
        let dir = std::env::temp_dir().join(format!("reelgene-tutorial-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(FILE), "an older version's").unwrap();
        let file = write(&dir, &dir.join("downloads")).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), PAGE);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
