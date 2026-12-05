//! Telling the video a page is about from its adverts and previews.
//!
//! A page's scripts and its network traffic name more playlists than the one
//! the user came for: pre-rolls, mid-rolls, a trailer, a hover preview. What
//! gives them away, strongest first:
//!
//! 1. **Length.** Each playlist is fetched (a few KB, never the video) and
//!    its segments added up. Adverts run 15 to 60 seconds and previews a
//!    minute or two. Anything under half the longest and no longer than
//!    three minutes is called short: a ten-minute video beside a longer one
//!    is a video too.
//! 2. **Sameness.** The video and its other versions play for the same time,
//!    and say so in their addresses: a master names its qualities, a mirror
//!    has the same path on another host, a quality list differs from its
//!    sibling only in a word such as `720p` or `hd`. Of those, one is kept,
//!    a master playlist first because it carries the quality choice. Two
//!    playlists that only run as long (two episodes of a series) both stay.
//! 3. **The address.** Advert networks' hosts, and whole words such as `ads`,
//!    `preroll` or `trailer` in the host or path (never the query, which
//!    holds signatures). `upload` does not contain the word `ad`. A word does
//!    not outweigh a length no advert runs: a playlist longer than three
//!    minutes is not set apart for a word in its address.
//!
//! Live playlists are not judged by length: their segment list is a window,
//! not the programme.

use crate::error::Result;
use crate::hls::{self, Playlist};
use crate::http::Http;
use tokio_util::sync::CancellationToken;
use url::Url;

/// Below this share of the longest, a playlist is an advert or a preview...
const SHORT: f64 = 0.5;
/// ...when it runs no longer than this; and a word in an address only marks
/// a playlist this short (or of unknown length) as one.
const SHORT_MAX: f64 = 180.0;
/// Playlists this close in length, whose addresses say so, are versions of
/// one video.
const SAME_SECS: f64 = 2.0;
const SAME_SHARE: f64 = 0.01;

/// Words in a host or path that mark an advert or a preview.
const WORDS: [&str; 19] = [
    "ad",
    "ads",
    "adv",
    "advert",
    "adverts",
    "advertising",
    "adserver",
    "preroll",
    "midroll",
    "postroll",
    "vast",
    "vmap",
    "trailer",
    "trailers",
    "preview",
    "previews",
    "teaser",
    "promo",
    "sponsor",
];

/// Advert networks that serve video, by host suffix.
const HOSTS: [&str; 18] = [
    "doubleclick.net",
    "googlesyndication.com",
    "googleadservices.com",
    "imasdk.googleapis.com",
    "adnxs.com",
    "adsrvr.org",
    "springserve.com",
    "spotxchange.com",
    "spotx.tv",
    "pubmatic.com",
    "rubiconproject.com",
    "teads.tv",
    "exoclick.com",
    "trafficjunky.net",
    "juicyads.com",
    "adsterra.com",
    "propellerads.com",
    "popads.net",
];

/// The advert network serving a link, by its host.
pub fn advert_network(url: &Url) -> Option<&'static str> {
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    HOSTS
        .iter()
        .find(|h| host == **h || host.ends_with(&format!(".{h}")))
        .copied()
}

/// The word in a link's host or path that reads as an advert's or a
/// preview's.
pub fn advert_word(url: &Url) -> Option<&'static str> {
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let path = url.path().to_ascii_lowercase();
    host.split('.')
        .chain(path.split(|c: char| !c.is_ascii_alphanumeric()))
        .find_map(|word| WORDS.iter().find(|w| **w == word).copied())
}

/// What gave a link away as an advert or a preview: its network's host, else
/// the word in its address.
pub fn advert_mark(url: &Url) -> Option<&'static str> {
    advert_network(url).or_else(|| advert_word(url))
}

/// What fetching a playlist told about it.
#[derive(Debug, Clone, PartialEq)]
pub struct Measured {
    /// How long it plays.
    pub secs: f64,
    /// A master playlist, with qualities to choose from.
    pub master: bool,
    /// No end yet: `secs` is the window, not the programme.
    pub live: bool,
    /// The playlists a master names: its qualities and its sound.
    pub variants: Vec<Url>,
}

/// Fetch a playlist and say how long it plays: a media playlist by its
/// segments, a master by its first variant (every variant plays as long).
/// `headers` are what the page's player sent (its Referer).
pub async fn measure(
    http: &Http,
    url: &Url,
    headers: &[(String, String)],
    cancel: &CancellationToken,
) -> Result<Measured> {
    let text = http.get_text(url, headers, cancel).await?;
    match hls::parse(&text, url)? {
        Playlist::Media(media) => Ok(Measured {
            secs: media.duration(),
            master: false,
            live: !media.is_vod,
            variants: Vec::new(),
        }),
        Playlist::Master(master) => {
            let Some(first) = master.variants.first() else {
                return Err(crate::error::Error::Invalid(
                    "a master playlist with no variants".into(),
                ));
            };
            // The engine's guard, before the engine sees it.
            if !crate::net::may_follow(url, &first.url) {
                return Err(crate::error::Error::Invalid(
                    "a public playlist names one on the local network".into(),
                ));
            }
            let text = http.get_text(&first.url, headers, cancel).await?;
            let variants = (master.variants.iter().map(|v| v.url.clone()))
                .chain(master.audio.iter().filter_map(|a| a.url.clone()))
                .collect();
            match hls::parse(&text, &first.url)? {
                Playlist::Media(media) => Ok(Measured {
                    secs: media.duration(),
                    master: true,
                    live: !media.is_vod,
                    variants,
                }),
                Playlist::Master(_) => Err(crate::error::Error::Invalid(
                    "a master playlist names another master".into(),
                )),
            }
        }
    }
}

/// What a link is, among the ones found together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The video, or one of them.
    Video,
    /// Plays as long as the video at this index, and its address says it is
    /// another version of it.
    Version(usize),
    /// Under half the longest, and a few minutes at most: an advert or a
    /// preview.
    Short,
    /// Served by an advert network; or a word in its address reads as an
    /// advert's or a preview's, and it is not known to run longer than one.
    Advert,
    /// Its length is not known (it could not be read).
    Unknown,
}

/// Judge links found together, each with its length if it was measured.
/// When nothing passes as the video, the longest measured one is kept
/// anyway: a page is about something, and a wrong word in an address must
/// not lose the video.
pub fn judge(found: &[(&Url, Option<Measured>)]) -> Vec<Verdict> {
    let measured = |i: usize| found[i].1.as_ref();
    // Known to run longer than adverts and previews do.
    let long = |i: usize| measured(i).is_some_and(|m| !m.live && m.secs > SHORT_MAX);
    let mut verdicts: Vec<Verdict> = (0..found.len())
        .map(|i| {
            let url = found[i].0;
            if advert_network(url).is_some() || (advert_word(url).is_some() && !long(i)) {
                Verdict::Advert
            } else if measured(i).is_none() {
                Verdict::Unknown
            } else {
                Verdict::Video
            }
        })
        .collect();
    let finished = |i: usize| {
        measured(i)
            .filter(|m| !m.live && verdicts[i] == Verdict::Video)
            .is_some()
    };
    let secs = |i: usize| measured(i).map_or(0.0, |m| m.secs);
    let longest = (0..found.len())
        .filter(|&i| finished(i))
        .map(secs)
        .fold(0.0, f64::max);
    // Masters first, then in the order found, so the kept version is the one
    // with the most to choose from.
    let mut order: Vec<usize> = (0..found.len()).filter(|&i| finished(i)).collect();
    order.sort_by_key(|&i| (!measured(i).is_some_and(|m| m.master), i));
    let mut kept: Vec<usize> = Vec::new();
    for i in order {
        if secs(i) < longest * SHORT && secs(i) <= SHORT_MAX {
            verdicts[i] = Verdict::Short;
        } else if let Some(&of) = kept.iter().find(|&&k| {
            (secs(k) - secs(i)).abs() <= SAME_SECS.max(secs(k) * SAME_SHARE)
                && versions(&found[k], &found[i])
        }) {
            verdicts[i] = Verdict::Version(of);
        } else {
            kept.push(i);
        }
    }
    let any_video = verdicts.contains(&Verdict::Video);
    if !any_video {
        let longest_any = (0..found.len())
            .filter_map(|i| measured(i).map(|m| (i, m.secs)))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((i, _)) = longest_any {
            verdicts[i] = Verdict::Video;
        }
    }
    verdicts
}

/// Whether two playlists that run as long say they are one video: a master
/// naming the other, the same path on two hosts (a mirror), or paths that
/// differ only in words naming a quality (`720p/` and `1080p/`). Two
/// episodes (`ep01/` and `ep02/`) do not.
fn versions(a: &(&Url, Option<Measured>), b: &(&Url, Option<Measured>)) -> bool {
    let names = |m: &(&Url, Option<Measured>), u: &Url| {
        m.1.as_ref()
            .is_some_and(|m| m.variants.iter().any(|v| same_file(v, u)))
    };
    if names(a, b.0) || names(b, a.0) {
        return true;
    }
    let words = |u: &Url| -> Vec<String> {
        u.path()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_ascii_lowercase)
            .collect()
    };
    let (x, y) = (words(a.0), words(b.0));
    x.len() == y.len()
        && x.iter()
            .zip(&y)
            .all(|(p, q)| p == q || (quality_word(p) && quality_word(q)))
}

/// The same file, whatever its query says (signed links are signed anew).
fn same_file(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
        && a.path() == b.path()
}

/// A word naming a quality, a bit rate or a codec: `720p`, `1080`, `hd`,
/// `1280x720`, `800k`, `hevc`.
fn quality_word(w: &str) -> bool {
    const HEIGHTS: [&str; 17] = [
        "144", "240", "270", "360", "432", "480", "540", "576", "640", "720", "960", "1080",
        "1280", "1440", "1920", "2160", "4320",
    ];
    const NAMED: [&str; 26] = [
        "sd", "hd", "fhd", "uhd", "qhd", "hq", "lq", "low", "mid", "medium", "high", "best",
        "source", "origin", "original", "2k", "4k", "8k", "h264", "h265", "hevc", "avc", "av1",
        "vp9", "audio", "video",
    ];
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    HEIGHTS.contains(&w.strip_suffix('p').unwrap_or(w))
        || NAMED.contains(&w)
        || w.split_once('x')
            .is_some_and(|(a, b)| digits(a) && digits(b))
        || ["kbps", "k"]
            .iter()
            .any(|unit| w.strip_suffix(unit).is_some_and(digits))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn vod(secs: f64) -> Option<Measured> {
        Some(Measured {
            secs,
            master: false,
            live: false,
            variants: Vec::new(),
        })
    }

    fn master(secs: f64, variants: &[&Url]) -> Option<Measured> {
        Some(Measured {
            secs,
            master: true,
            live: false,
            variants: variants.iter().map(|v| (*v).clone()).collect(),
        })
    }

    #[test]
    fn advert_addresses_are_told_by_whole_words_and_networks() {
        for (advert, mark) in [
            ("https://cdn.example/ads/spot1/index.m3u8", "ads"),
            ("https://cdn.example/v/preroll-30s.m3u8", "preroll"),
            ("https://ads.example.com/x.m3u8", "ads"),
            ("https://cdn.example/trailer/master.m3u8", "trailer"),
            (
                "https://pubads.g.doubleclick.net/video.m3u8",
                "doubleclick.net",
            ),
            ("https://s.exoclick.com/v/1.m3u8", "exoclick.com"),
        ] {
            assert_eq!(advert_mark(&u(advert)), Some(mark), "{advert}");
        }
        for video in [
            "https://cdn.example/upload/2026/master.m3u8",
            "https://cdn.example/hls/download/index.m3u8",
            "https://cdn.example/v/index.m3u8?ad=1&preview=1",
            "https://loads.example.com/shadow/index.m3u8",
            "https://badnet.example/x.m3u8",
        ] {
            assert_eq!(advert_mark(&u(video)), None, "{video}");
        }
    }

    #[test]
    fn the_video_is_kept_and_adverts_previews_and_versions_are_not() {
        let (video, other, ad, preview, named, unread) = (
            u("https://cdn.example/v/720.m3u8"),
            u("https://cdn.example/v/master.m3u8"),
            u("https://cdn.example/s/30.m3u8"),
            u("https://cdn.example/p/hover.m3u8"),
            u("https://cdn.example/ads/spot.m3u8"),
            u("https://cdn.example/x/y.m3u8"),
        );
        let found = [
            (&video, vod(1500.0)),
            (&other, master(1501.0, &[&video])),
            (&ad, vod(30.0)),
            (&preview, vod(120.0)),
            (&named, vod(45.0)),
            (&unread, None),
        ];
        assert_eq!(
            judge(&found),
            [
                Verdict::Version(1),
                Verdict::Video,
                Verdict::Short,
                Verdict::Short,
                Verdict::Advert,
                Verdict::Unknown,
            ]
        );
    }

    #[test]
    fn two_videos_of_different_lengths_both_stay() {
        let (a, b) = (u("https://c.example/1.m3u8"), u("https://c.example/2.m3u8"));
        let found = [(&a, vod(1500.0)), (&b, vod(1200.0))];
        assert_eq!(judge(&found), [Verdict::Video, Verdict::Video]);
    }

    #[test]
    fn a_video_of_some_minutes_beside_a_longer_one_is_not_short() {
        let (clip, film) = (
            u("https://c.example/clip/index.m3u8"),
            u("https://c.example/film/index.m3u8"),
        );
        let found = [(&clip, vod(600.0)), (&film, vod(5400.0))];
        assert_eq!(judge(&found), [Verdict::Video, Verdict::Video]);
    }

    #[test]
    fn episodes_that_run_as_long_are_not_versions_of_each_other() {
        let (one, two) = (
            u("https://c.example/show/ep01/index.m3u8"),
            u("https://c.example/show/ep02/index.m3u8"),
        );
        let found = [(&one, vod(1420.0)), (&two, vod(1421.0))];
        assert_eq!(judge(&found), [Verdict::Video, Verdict::Video]);

        let (m1, m2) = (
            u("https://c.example/hls/88123/master.m3u8"),
            u("https://c.example/hls/88124/master.m3u8"),
        );
        let found = [(&m1, master(1420.0, &[])), (&m2, master(1420.0, &[]))];
        assert_eq!(judge(&found), [Verdict::Video, Verdict::Video]);
    }

    #[test]
    fn qualities_mirrors_and_a_masters_own_lists_are_versions() {
        let (hd, full) = (
            u("https://c.example/v/abc/720p/index.m3u8?sig=1"),
            u("https://c.example/v/abc/1080p/index.m3u8?sig=2"),
        );
        assert_eq!(
            judge(&[(&hd, vod(1500.0)), (&full, vod(1500.4))]),
            [Verdict::Video, Verdict::Version(0)]
        );
        let (a, b) = (
            u("https://line1.example/v/abc/index.m3u8"),
            u("https://line2.example/v/abc/index.m3u8"),
        );
        assert_eq!(
            judge(&[(&a, vod(1500.0)), (&b, vod(1500.0))]),
            [Verdict::Video, Verdict::Version(0)]
        );
        // The player asked for the master's second list, under its signature.
        let (top, listed, asked) = (
            u("https://c.example/v/abc/master.m3u8"),
            u("https://c.example/v/abc/index_1.m3u8"),
            u("https://c.example/v/abc/index_1.m3u8?token=9"),
        );
        assert_eq!(
            judge(&[(&asked, vod(1499.0)), (&top, master(1500.0, &[&listed]))]),
            [Verdict::Version(1), Verdict::Video]
        );
    }

    #[test]
    fn a_word_does_not_set_apart_what_runs_longer_than_an_advert() {
        let (video, ad) = (
            u("https://promo.example/v/abc/index.m3u8"),
            u("https://c.example/s/spot.m3u8"),
        );
        assert_eq!(
            judge(&[(&video, vod(1500.0)), (&ad, vod(30.0))]),
            [Verdict::Video, Verdict::Short]
        );
        // Unmeasured, a word is all there is to go by.
        let unread = u("https://c.example/ads/x.m3u8");
        assert_eq!(judge(&[(&unread, None)]), [Verdict::Advert]);
    }

    #[test]
    fn something_is_always_kept_and_live_is_not_judged_by_length() {
        let a = u("https://c.example/preview/full.m3u8");
        let b = u("https://c.example/ads/30.m3u8");
        let found = [(&a, vod(150.0)), (&b, vod(30.0))];
        assert_eq!(judge(&found), [Verdict::Video, Verdict::Advert]);

        let live = Some(Measured {
            secs: 24.0,
            master: false,
            live: true,
            variants: Vec::new(),
        });
        let (l, v) = (
            u("https://c.example/live.m3u8"),
            u("https://c.example/vod.m3u8"),
        );
        assert_eq!(
            judge(&[(&l, live), (&v, vod(600.0))]),
            [Verdict::Video, Verdict::Video]
        );
    }

    #[test]
    fn quality_words_are_told_from_other_words() {
        for w in [
            "720p", "1080", "hd", "1280x720", "800k", "2500kbps", "hevc", "4k",
        ] {
            assert!(quality_word(w), "{w}");
        }
        for w in ["ep01", "01", "88123", "index", "master", "k", "x", "p"] {
            assert!(!quality_word(w), "{w}");
        }
    }
}
