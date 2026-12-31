//! Choosing in the terminal: which videos of a link, and in which qualities.
//!
//! A link given alone (`reelgene URL`) asks; `get` does not unless told to
//! (`--ask`), so a script that uses it never waits for an answer. An answer
//! is typed as numbers and Enter, which every terminal takes: no keys read
//! one by one, no escape codes.

use reelgene_app::places::Places;
use reelgene_app::settings::Settings;
use reelgene_app::{format, platform};
use reelgene_core::engine::QualityOption;
use reelgene_core::resolver::{Discovered, Items};
use std::io::{self, BufRead, IsTerminal, Write};

/// A longer list shows its start and its end; the numbers between still work.
const LISTED: usize = 40;
const HEAD: usize = 25;
const TAIL: usize = 5;

/// What is said while asking, in one language.
pub struct Words {
    pub chinese: bool,
    reading: fn(&str) -> String,
    several: fn(usize, Items) -> String,
    between: fn(usize) -> String,
    which: &'static str,
    qualities: fn(usize) -> String,
    size: fn(&str, bool) -> String,
    default: &'static str,
    which_quality: &'static str,
    unknown: fn(&str) -> String,
    skipped: &'static str,
    /// The link went to the reelgene that runs already.
    pub handed: &'static str,
    close: &'static str,
}

static EN: Words = Words {
    chinese: false,
    reading: |link| format!("reading {link}…"),
    several: |n, items| match items {
        Items::Episodes => format!("{n} videos:"),
        Items::Pictures => format!("{n} pictures:"),
        Items::Mixed => format!("{n} items:"),
    },
    between: |n| format!("… {n} more, not listed; their numbers work too"),
    which: "Which ones? For example 1,3 or 1-5; Enter for all, q to skip: ",
    qualities: |n| format!("{n} qualities:"),
    size: |size, several| {
        let first = if several { " for the first" } else { "" };
        format!("about {size}{first}")
    },
    default: " (default)",
    which_quality: "Which qualities? For example 1,3; Enter for the default, q to skip: ",
    unknown: |typed| format!("There is no {typed} in the list."),
    skipped: "skipped, nothing queued",
    handed: "reelgene is open already and has the link now: choose in its window",
    close: "Press Enter to close this window.",
};

static ZH_TW: Words = Words {
    chinese: true,
    reading: |link| format!("正在讀取 {link}…"),
    several: |n, items| match items {
        Items::Episodes => format!("有 {n} 部影片："),
        Items::Pictures => format!("有 {n} 張圖片："),
        Items::Mixed => format!("有 {n} 個項目："),
    },
    between: |n| format!("… 中間還有 {n} 個沒有列出，一樣可以輸入號碼"),
    which: "要下載哪些？可複選，例如 1,3 或 1-5。直接按 Enter 全部下載，q 跳過：",
    qualities: |n| format!("有 {n} 種畫質："),
    size: |size, several| {
        let first = if several { "第一部" } else { "" };
        format!("{first}約 {size}")
    },
    default: "（預設）",
    which_quality: "要哪些畫質？可複選，例如 1,3。直接按 Enter 選預設的，q 跳過：",
    unknown: |typed| format!("清單裡沒有「{typed}」。"),
    skipped: "已跳過，沒有加入佇列",
    handed: "reelgene 已經開著，網址交給它了：請在它的視窗裡選",
    close: "按 Enter 關閉這個視窗。",
};

/// The words of the language the window uses, else the system's.
pub fn words() -> &'static Words {
    let set = Places::detect()
        .ok()
        .and_then(|p| Settings::peek_language(&p.settings_file()));
    if platform::speaks_chinese(set.as_deref()) {
        &ZH_TW
    } else {
        &EN
    }
}

/// Someone is there to answer: a terminal at both ends.
pub fn answerable() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// Keep a console this program opened for its questions (`own_console`)
/// until what it says at the end has been read.
pub fn leave() {
    if platform::has_own_console() {
        println!("\n{}", words().close);
        let _ = io::stdin().lock().read_line(&mut String::new());
    }
}

pub struct Asker<'a> {
    input: Box<dyn BufRead + 'a>,
    out: Box<dyn Write + 'a>,
    words: &'static Words,
}

/// What was typed at a question.
#[derive(Debug, PartialEq)]
enum Typed {
    /// Enter alone.
    Default,
    /// `q`, or no more input.
    Skip,
    Numbers(Vec<i64>),
}

impl Asker<'static> {
    pub fn terminal() -> Self {
        Self {
            input: Box::new(io::stdin().lock()),
            out: Box::new(io::stdout()),
            words: words(),
        }
    }
}

impl Asker<'_> {
    /// Said before a page is read, which can take a while.
    pub fn reading(&mut self, link: &str) {
        let _ = writeln!(self.out, "{}", (self.words.reading)(link));
    }

    pub fn skipped(&mut self) {
        let _ = writeln!(self.out, "{}", self.words.skipped);
    }

    /// The numbers of the videos to take, as `--episodes` counts them;
    /// `None` to skip the link.
    pub fn episodes(&mut self, found: &Discovered) -> io::Result<Option<Vec<i64>>> {
        platform::own_console("reelgene");
        let all = &found.episodes;
        let head = (self.words.several)(all.len(), Items::of(all));
        writeln!(self.out, "\n{}\n{head}", found.title)?;
        let width = all.iter().map(|e| e.index.to_string().len()).max();
        let width = width.unwrap_or(1);
        let hidden = match all.len() {
            n if n > LISTED => HEAD..n - TAIL,
            n => n..n,
        };
        for (i, ep) in all.iter().enumerate() {
            if i == hidden.start && !hidden.is_empty() {
                writeln!(self.out, "  {}", (self.words.between)(hidden.len()))?;
            }
            if !hidden.contains(&i) {
                writeln!(self.out, "  {:>width$}) {}", ep.index, ep.title)?;
            }
        }
        let known: Vec<i64> = all.iter().map(|e| e.index).collect();
        Ok(match self.typed(self.words.which, &known)? {
            Typed::Default => Some(known),
            Typed::Skip => None,
            Typed::Numbers(n) => Some(n),
        })
    }

    /// Which of `options` to take, `default` when only Enter is pressed.
    /// With `several` videos, their sizes are the first one's.
    pub fn qualities(
        &mut self,
        title: Option<&str>,
        options: &[QualityOption],
        default: usize,
        several: bool,
    ) -> io::Result<Option<Vec<QualityOption>>> {
        platform::own_console("reelgene");
        writeln!(self.out)?;
        if let Some(title) = title {
            writeln!(self.out, "{title}")?;
        }
        writeln!(self.out, "{}", (self.words.qualities)(options.len()))?;
        for (i, q) in options.iter().enumerate() {
            let height = format!("{}p", q.height);
            let mut line = format!("  {}) {height:<6}", i + 1);
            if let Some(size) = q.size {
                line.push_str(&(self.words.size)(&format::bytes(size as f64), several));
            }
            if i == default {
                line = format!("{}{}", line.trim_end(), self.words.default);
            }
            writeln!(self.out, "{}", line.trim_end())?;
        }
        let known: Vec<i64> = (1..).take(options.len()).collect();
        let numbers = match self.typed(self.words.which_quality, &known)? {
            Typed::Default => return Ok(options.get(default).cloned().map(|q| vec![q])),
            Typed::Skip => return Ok(None),
            Typed::Numbers(n) => n,
        };
        let picked = known
            .iter()
            .zip(options)
            .filter(|(n, _)| numbers.contains(n))
            .map(|(_, q)| q.clone());
        Ok(Some(picked.collect()))
    }

    /// Ask until the answer is one.
    fn typed(&mut self, question: &str, known: &[i64]) -> io::Result<Typed> {
        loop {
            write!(self.out, "{question}")?;
            self.out.flush()?;
            let mut line = String::new();
            if self.input.read_line(&mut line)? == 0 {
                writeln!(self.out)?;
                return Ok(Typed::Skip);
            }
            match read(&line, known) {
                Ok(typed) => return Ok(typed),
                Err(part) => writeln!(self.out, "{}", (self.words.unknown)(&part))?,
            }
        }
    }
}

/// `1,3`, `1 3`, `2-5`, `4-` or `all`, also as a Chinese keyboard types them;
/// `known` are the numbers there are. The error is the part that names none.
fn read(line: &str, known: &[i64]) -> Result<Typed, String> {
    let line: String = line.trim().chars().map(plain).collect();
    match line.to_ascii_lowercase().as_str() {
        "" => return Ok(Typed::Default),
        "q" => return Ok(Typed::Skip),
        "a" | "all" | "全部" => return Ok(Typed::Numbers(known.to_vec())),
        _ => {}
    }
    let mut chosen = Vec::new();
    for part in line.split(',').flat_map(parts) {
        let end = |t: &str, open: i64| match t {
            "" => Some(open),
            t => t.parse::<i64>().ok(),
        };
        let range = match part.split_once('-') {
            _ if part == "-" => None,
            Some((a, b)) => end(a, i64::MIN).zip(end(b, i64::MAX)),
            None => part.parse().ok().map(|n: i64| (n, n)),
        };
        let named = |n: &&i64| range.is_some_and(|(a, b)| (a..=b).contains(*n));
        let before = chosen.len();
        chosen.extend(known.iter().filter(named));
        if chosen.len() == before {
            return Err(part);
        }
    }
    if chosen.is_empty() {
        return Err(line);
    }
    // In the list's order, each once.
    let picked = known.iter().filter(|n| chosen.contains(n));
    Ok(Typed::Numbers(picked.copied().collect()))
}

/// A range may have spaces around its dash; otherwise spaces part numbers.
fn parts(text: &str) -> Vec<String> {
    let mut joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for (spaced, tight) in [(" -", "-"), ("- ", "-")] {
        joined = joined.replace(spaced, tight);
    }
    joined
        .split(' ')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The plain form of what a Chinese keyboard types for it.
fn plain(c: char) -> char {
    match c {
        '，' | '、' | '；' | ';' => ',',
        '～' | '~' | '–' | '—' => '-',
        '\u{3000}' => ' ',
        // The full-width forms of ASCII, in its order.
        '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
        c => c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reelgene_core::hls::Quality;
    use reelgene_core::resolver::{EpisodeRef, ItemKind};

    fn numbers(line: &str, known: &[i64]) -> Vec<i64> {
        match read(line, known) {
            Ok(Typed::Numbers(n)) => n,
            other => panic!("{line:?}: {other:?}"),
        }
    }

    #[test]
    fn an_answer_is_read_however_it_is_typed() {
        let known = [1, 2, 3, 4, 5];
        for (line, want) in [
            ("1,3\n", &[1, 3][..]),
            ("3 1\r\n", &[1, 3]),
            (" 2-4 ", &[2, 3, 4]),
            ("2 - 4, 1", &[1, 2, 3, 4]),
            ("4-", &[4, 5]),
            ("-2", &[1, 2]),
            ("1,1,1-2", &[1, 2]),
            ("１，３", &[1, 3]),
            ("1、3", &[1, 3]),
            ("2～3", &[2, 3]),
            ("ALL", &known),
            ("全部", &known),
        ] {
            assert_eq!(numbers(line, &known), want, "{line:?}");
        }
        assert_eq!(read("\r\n", &known), Ok(Typed::Default));
        assert_eq!(read("Q\n", &known), Ok(Typed::Skip));
        for (line, part) in [
            ("9", "9"),
            ("1,9", "9"),
            ("-", "-"),
            (",", ","),
            ("5-2", "5-2"),
            ("720p", "720p"),
        ] {
            assert_eq!(read(line, &known), Err(part.to_owned()), "{line:?}");
        }
        // As a site numbers them, not by their place.
        assert_eq!(numbers("10-12", &[8, 10, 12]), [10, 12]);
    }

    fn asked<T>(
        typed: &str,
        words: &'static Words,
        f: impl FnOnce(&mut Asker) -> T,
    ) -> (T, String) {
        let mut out = Vec::new();
        let mut asker = Asker {
            input: Box::new(typed.as_bytes()),
            out: Box::new(&mut out),
            words,
        };
        let got = f(&mut asker);
        drop(asker);
        (got, String::from_utf8(out).unwrap())
    }

    fn series(count: i64) -> Discovered {
        Discovered {
            title: "大劇".into(),
            spec: serde_json::Value::Null,
            episodes: (1..=count)
                .map(|index| EpisodeRef {
                    index,
                    title: format!("第{index}集"),
                    hint: serde_json::Value::Null,
                    kind: ItemKind::Video,
                })
                .collect(),
        }
    }

    #[test]
    fn a_wrong_answer_is_asked_again() {
        let (got, said) = asked("9\n1-2\n", &ZH_TW, |a| a.episodes(&series(3)).unwrap());
        assert_eq!(got, Some(vec![1, 2]));
        assert!(said.contains("大劇\n有 3 部影片：\n  1) 第1集\n"), "{said}");
        assert!(said.contains("清單裡沒有「9」。"), "{said}");
        assert_eq!(said.matches(ZH_TW.which).count(), 2, "{said}");
        // Enter takes them all; `q`, or a terminal that closed, none.
        assert_eq!(
            asked("\n", &EN, |a| a.episodes(&series(3)).unwrap()).0,
            Some(vec![1, 2, 3])
        );
        assert_eq!(
            asked("q\n", &EN, |a| a.episodes(&series(3)).unwrap()).0,
            None
        );
        assert_eq!(asked("", &EN, |a| a.episodes(&series(3)).unwrap()).0, None);
    }

    #[test]
    fn a_long_list_shows_its_ends_and_takes_every_number() {
        let (got, said) = asked("60\n", &EN, |a| a.episodes(&series(120)).unwrap());
        assert_eq!(got, Some(vec![60]));
        assert!(said.contains("\n   25) 第25集\n  … 90 more, "), "{said}");
        assert!(said.contains("too\n  116) 第116集\n"), "{said}");
        assert!(!said.contains("第60集"), "{said}");
        let (_, said) = asked("\n", &EN, |a| a.episodes(&series(LISTED as i64)).unwrap());
        assert!(said.contains("第30集") && !said.contains("more,"), "{said}");
    }

    #[test]
    fn several_qualities_can_be_taken() {
        let option = |height: u32, size| QualityOption {
            quality: Quality::Height(height),
            height,
            bitrate: 0,
            size,
        };
        let options = [
            option(1080, Some(3_000_000_000)),
            option(720, Some(1_800_000_000)),
            option(360, None),
        ];
        let heights = |got: Option<Vec<QualityOption>>| {
            got.map(|v| v.iter().map(|q| q.height).collect::<Vec<_>>())
        };
        let ask = |typed: &str| {
            let (got, said) = asked(typed, &ZH_TW, |a| {
                a.qualities(Some("片名"), &options, 1, false).unwrap()
            });
            (heights(got), said)
        };
        let (got, said) = ask("3,1\n");
        assert_eq!(got, Some(vec![1080, 360]));
        let list = "\n片名\n有 3 種畫質：\n  1) 1080p 約 3.0 GB\n  2) 720p  約 1.8 GB（預設）\n  3) 360p\n";
        assert!(said.starts_with(list), "{said}");
        assert_eq!(ask("\n").0, Some(vec![720]), "the default");
        assert_eq!(ask("q\n").0, None);
        let (_, said) = asked("\n", &EN, |a| a.qualities(None, &options, 0, true).unwrap());
        assert!(
            said.contains("  1) 1080p about 3.0 GB for the first (default)\n"),
            "{said}"
        );
    }
}
